//! Shared source checks for discovery, timed rechecks and the last check before dispatch.
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{ensure, Result};
use chrono::Utc;
use helm_core::{IntakeHold, JobType, Library, MediaFile};

use crate::WorkerManager;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceStamp {
    pub size: i64,
    pub mtime_ms: i64,
    pub hardlinks: Option<i64>,
}

impl SourceStamp {
    pub async fn read(path: &Path, check_links: bool) -> Result<Self> {
        let meta = tokio::fs::symlink_metadata(path).await?;
        ensure!(meta.is_file(), "Source is no longer a regular file");
        let hardlinks = if check_links {
            #[cfg(unix)]
            let count = std::os::unix::fs::MetadataExt::nlink(&meta);
            #[cfg(windows)]
            let count = {
                let file = tokio::fs::File::open(path).await?.into_std().await;
                winapi_util::file::information(&file)?.number_of_links()
            };
            #[cfg(not(any(unix, windows)))]
            let count = 0u64;
            ensure!(count > 0, "Could not determine source link count");
            (count > 1).then_some(count as i64)
        } else {
            None
        };
        Ok(Self {
            size: meta.len() as i64,
            mtime_ms: meta
                .modified()?
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0),
            hardlinks,
        })
    }

    pub fn matches(&self, file: &MediaFile) -> bool {
        self.size == file.size_bytes && self.mtime_ms == file.mtime_ms
    }

    pub fn wait(&self, previous: Option<&MediaFile>, delay: u32, now: i64) -> Option<IntakeHold> {
        let since_ms = match previous {
            Some(file) if self.matches(file) => match file.intake {
                Some(hold) => hold.since_ms,
                None if self.hardlinks.is_none() => return None,
                None => now,
            },
            _ => now,
        };
        let deadline = since_ms + i64::from(delay) * 1000;
        if self.hardlinks.is_none() && now >= deadline {
            return None;
        }
        Some(IntakeHold {
            since_ms,
            check_at_ms: if self.hardlinks.is_some() {
                now + 300_000
            } else {
                deadline
            },
            hardlinks: self.hardlinks,
            retry: false,
        })
    }
}

impl WorkerManager {
    // Called under the scheduler lock, before registering an embedded or remote job.
    pub(super) async fn intake_ready(
        &self,
        file: &MediaFile,
        lib: &Library,
        kind: JobType,
    ) -> Result<bool> {
        if lib.intake_delay_secs == 0 && !lib.skip_hardlinks {
            return Ok(true);
        }
        let stamp = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            SourceStamp::read(Path::new(&file.abs_path), lib.skip_hardlinks),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("Source metadata timed out")));
        let now = Utc::now().timestamp_millis();
        let (size, mtime, hold) = match stamp {
            Ok(stamp) => {
                let Some(hold) = stamp.wait(Some(file), lib.intake_delay_secs, now) else {
                    return Ok(true);
                };
                (stamp.size, stamp.mtime_ms, hold)
            }
            Err(err) => {
                tracing::warn!(file_id = %file.id, %err, "Source unavailable, deferring dispatch");
                (
                    file.size_bytes,
                    file.mtime_ms,
                    IntakeHold {
                        since_ms: now,
                        check_at_ms: now + 30_000,
                        hardlinks: None,
                        retry: true,
                    },
                )
            }
        };
        self.db
            .defer_intake(&file.id, size, mtime, hold, Some(kind))
            .await?;
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::{FileStatus, HealthStatus};
    use helm_db::{Database, UpsertScannedFile};

    #[tokio::test]
    async fn dispatch_restores_both_queue_intents_when_a_source_changes_after_scanning() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::connect(&tmp.path().join("db")).await.unwrap();
        let lib = db.create_library(serde_json::from_value(serde_json::json!({
            "name": "Dispatch", "sourcePaths": [tmp.path()], "cacheDir": tmp.path().join("cache"),
            "intakeDelaySecs": 300
        })).unwrap()).await.unwrap();
        let workers = WorkerManager::new(
            db.clone(),
            tokio::sync::broadcast::channel(32).0,
            tmp.path().to_owned(),
            "test".into(),
        )
        .await
        .unwrap();
        let ids = std::slice::from_ref(&lib.id);
        for (kind, name) in [
            (JobType::Transcode, "a.mp4"),
            (JobType::HealthCheck, "b.mp4"),
        ] {
            let path = tmp.path().join(name);
            std::fs::write(&path, b"changed").unwrap();
            let (file, _) = db
                .upsert_scanned_file(UpsertScannedFile {
                    library_id: lib.id.clone(),
                    abs_path: path.to_string_lossy().into_owned(),
                    relative_path: name.into(),
                    file_name: name.into(),
                    extension: "mp4".into(),
                    size_bytes: 1,
                    mtime_ms: 0,
                    initial_status: FileStatus::Queued,
                    initial_health_status: HealthStatus::Queued,
                    container: None,
                    video_codec: None,
                    video_width: None,
                    video_height: None,
                    video_bit_depth: None,
                    hdr_format: None,
                    audio_codecs: vec![],
                    subtitle_codecs: vec![],
                    duration_secs: None,
                    bitrate_bps: None,
                    probe_json: Some(serde_json::json!({})),
                })
                .await
                .unwrap();
            let claimed = match kind {
                JobType::Transcode => db.claim_next_transcode_file(ids, &[]).await,
                JobType::HealthCheck => db.claim_next_health_file(ids, &[]).await,
            }
            .unwrap()
            .unwrap();
            assert_eq!(claimed.id, file.id);
            assert!(!workers.intake_ready(&claimed, &lib, kind).await.unwrap());
            let pending = db.get_file(&file.id).await.unwrap().unwrap();
            assert_eq!(pending.status, FileStatus::Queued);
            assert_eq!(pending.health_status, HealthStatus::Queued);
            assert!(pending.intake.is_some());
            assert!(db
                .claim_next_transcode_file(ids, &[])
                .await
                .unwrap()
                .is_none());
            assert!(db.claim_next_health_file(ids, &[]).await.unwrap().is_none());
        }
    }
}
