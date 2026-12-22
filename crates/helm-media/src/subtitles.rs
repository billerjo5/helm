//! Pending SRTs live with the staged row, never at an untrusted cache path.
use crate::safety::{pin_dir, sync_parent_dir, DestinationReservation};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const MAX_SRT_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PendingSubtitle {
    pub name: String,
    pub text: String,
    // None requires a new destination, even if overwrite was checked.
    previous: Option<[u8; 32]>,
}

fn fingerprint(path: &Path) -> Result<Option<[u8; 32]>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        meta.is_file(),
        "Refusing non-regular subtitle {}",
        path.display()
    );
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let mut file = opts.open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "Subtitle is no longer a regular file"
    );
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    Ok(Some(hash.finalize().into()))
}

impl PendingSubtitle {
    pub fn capture(path: &Path, overwrite: bool) -> Result<Option<Self>> {
        let previous = fingerprint(path)?;
        if previous.is_some() && !overwrite {
            return Ok(None);
        }
        Ok(Some(Self {
            name: path
                .file_name()
                .and_then(|s| s.to_str())
                .context("Invalid subtitle name")?
                .to_owned(),
            previous,
            text: String::new(),
        }))
    }
}

#[derive(Clone, Default, Debug, Serialize, Deserialize)]
pub struct PendingSubtitles {
    pub files: Vec<PendingSubtitle>,
    /// Approval publishes only subtitles when the video itself was never modified.
    pub subtitles_only: bool,
}

impl PendingSubtitles {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Check the staged digest before touching subtitles. Keep the undo guard
    /// active until both video paths are rechecked after potentially slow SRT I/O.
    pub fn publish_checked(
        &self,
        source: &Path,
        preview: &Path,
        check: Option<crate::PublicationCheck>,
    ) -> Result<SubtitlePublication> {
        use crate::read_file_identity_blocking as identity;
        if self.is_empty() {
            if let Some(check) = check {
                check(preview)?;
            }
            return Ok(SubtitlePublication::default());
        }
        let before = (identity(source)?, identity(preview)?);
        if let Some(check) = check {
            check(preview)?;
        }
        let guard = self.publish(source)?;
        ensure!(
            before == (identity(source)?, identity(preview)?),
            "Source or prepared video changed during subtitle publication"
        );
        Ok(guard)
    }

    /// Called after media verification. Retain displaced files until the video commit succeeds.
    pub fn publish(&self, source: &Path) -> Result<SubtitlePublication> {
        if self.is_empty() {
            return Ok(SubtitlePublication::default());
        }
        let parent = source.parent().context("Missing subtitle directory")?;
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .context("Missing source stem")?;
        let (pin, dir) = pin_dir(parent, false)?;
        let mut guard = SubtitlePublication {
            _pin: Some(Box::new(pin)),
            changes: Vec::new(),
            _reservations: Vec::new(),
        };
        // Check the entire batch before the first write.
        for sub in &self.files {
            let suffix = sub
                .name
                .strip_prefix(stem)
                .and_then(|s| s.strip_prefix('.'))
                .and_then(|s| s.strip_suffix(".srt"))
                .context("Unexpected subtitle name")?;
            ensure!(
                !suffix.is_empty()
                    && suffix
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
                    && Path::new(&sub.name).file_name().and_then(|n| n.to_str())
                        == Some(sub.name.as_str())
                    && !sub.text.is_empty(),
                "Invalid pending subtitle"
            );
            guard
                ._reservations
                .push(DestinationReservation::acquire(&parent.join(&sub.name))?);
            ensure!(
                fingerprint(&dir.join(&sub.name))? == sub.previous,
                "Subtitle {} changed since extraction. Review and requeue.",
                sub.name
            );
        }
        for sub in &self.files {
            let path = dir.join(&sub.name);
            let mut temp = tempfile::Builder::new()
                .prefix(".helm-sub-")
                .tempfile_in(&dir)?;
            temp.write_all(sub.text.as_bytes())?;
            temp.as_file().sync_all()?;
            let backup = tempfile::Builder::new()
                .prefix(".helm-sub-backup-")
                .tempdir_in(&dir)?;
            let original = sub.previous.map(|_| backup.path().join(&sub.name));
            if let Some(prior) = &original {
                // Claim and recheck the displaced file. Never overwrite a racing writer.
                fs::rename(&path, prior)?;
            }
            guard.changes.push(Change {
                path,
                backup,
                original,
                written: None,
            });
            let change = guard.changes.last_mut().unwrap();
            if let Some(prior) = &change.original {
                ensure!(
                    fingerprint(prior)? == sub.previous,
                    "Subtitle changed during approval"
                );
                sync_parent_dir(change.backup.path())?;
            }
            temp.persist_noclobber(&change.path)?;
            change.written = Some(Sha256::digest(sub.text.as_bytes()).into());
        }
        sync_parent_dir(&dir)?;
        Ok(guard)
    }
}

struct Change {
    path: PathBuf,
    backup: tempfile::TempDir,
    original: Option<PathBuf>,
    written: Option<[u8; 32]>,
}

#[derive(Default)]
pub struct SubtitlePublication {
    changes: Vec<Change>,
    _reservations: Vec<DestinationReservation>,
    // Keep the directory pinned until all temporary backups have been removed.
    _pin: Option<Box<dyn Send>>,
}

impl SubtitlePublication {
    pub fn commit(mut self) {
        self.changes.clear();
    }
}

impl Drop for SubtitlePublication {
    fn drop(&mut self) {
        for change in self.changes.drain(..).rev() {
            // Claim the name before checking it. If another program substituted a
            // file, return it without clobbering a concurrent writer.
            let displaced = change.backup.path().join("rollback");
            let mut retain = false;
            if let Some(expected) = change.written {
                if fs::rename(&change.path, &displaced).is_ok()
                    && !fingerprint(&displaced).is_ok_and(|fp| fp == Some(expected))
                {
                    retain = restore(&displaced, &change.path).is_err();
                }
            }
            if let Some(original) = &change.original {
                retain |= restore(original, &change.path).is_err();
            }
            if retain {
                // Never discard a displaced file when the name is already taken.
                let _ = change.backup.keep();
            }
        }
    }
}

fn restore(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{renameat_with, RenameFlags, CWD};
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    fs::hard_link(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_video_or_preview_rolls_back_subtitles() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("movie.mkv");
        let preview = dir.path().join("preview.mkv");
        let old = source.with_extension("eng.srt");
        fs::write(&old, "original")?;
        let mut sub = PendingSubtitle::capture(&old, true)?.unwrap();
        sub.text = "approved".into();
        let batch = PendingSubtitles { files: vec![sub], subtitles_only: false };
        for target in [&source, &preview] {
            fs::write(&source, "video")?;
            fs::write(&preview, "cached")?;
            let path = target.clone();
            // Inject a change directly after verification, before the final recheck.
            let check: crate::PublicationCheck = Box::new(move |_| {
                fs::write(path, "external edit")?;
                Ok(())
            });
            let result = batch.publish_checked(&source, &preview, Some(check));
            assert!(result.is_err());
            assert_eq!(fs::read_to_string(&old)?, "original");
            assert_eq!(fs::read_to_string(target)?, "external edit");
        }
        Ok(())
    }

    #[test]
    fn rollback_restores_overwrites_and_removes_only_our_new_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("movie.mkv");
        let old = source.with_extension("eng.srt");
        let new = source.with_extension("ita.srt");
        fs::write(&old, "original")?;
        let mut pending = PendingSubtitles::default();
        for path in [&old, &new] {
            let mut sub = PendingSubtitle::capture(path, true)?.unwrap();
            sub.text = "pending".into();
            pending.files.push(sub);
        }
        drop(pending.publish(&source)?);
        assert_eq!(fs::read_to_string(&old)?, "original");
        assert!(!new.exists());
        let guard = pending.publish(&source)?;
        fs::write(&new, "external edit")?;
        drop(guard);
        assert_eq!(fs::read_to_string(&old)?, "original");
        assert_eq!(fs::read_to_string(&new)?, "external edit");
        assert!(pending.publish(&source).is_err());
        assert_eq!(fs::read_to_string(&old)?, "original");
        assert_eq!(fs::read_dir(dir.path())?.count(), 2);
        Ok(())
    }
}
