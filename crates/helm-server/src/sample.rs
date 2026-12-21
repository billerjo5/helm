use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Path as AxumPath, State};
use axum::Json;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::process::Command;
use uuid::Uuid;

use crate::{ApiError, ApiResult, AppState};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSampleRequest {
    /// Sample clip duration in seconds (default: 30, 0.5..=300)
    #[serde(alias = "duration")]
    pub duration_secs: Option<f64>,
    /// Start offset in seconds (default: 0, 0..=86400)
    #[serde(alias = "start")]
    pub start_secs: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateSampleV2Request {
    #[serde(alias = "file_id", alias = "id")]
    pub file_id: String,
    #[serde(alias = "duration")]
    pub duration_secs: Option<f64>,
    #[serde(alias = "start")]
    pub start_secs: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SampleClipResponse {
    pub file_id: String,
    pub source_path: String,
    pub sample_path: String,
    pub file_name: String,
    pub requested_duration_secs: f64,
    pub start_secs: f64,
    pub actual_duration_secs: Option<f64>,
    pub size_bytes: u64,
    pub video_codec: Option<String>,
    pub container: Option<String>,
    pub stream_copied: bool,
    pub source_intact: bool,
    pub created_at: String,
}

fn sanitize_stem(path: &Path) -> String {
    let raw = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("sample");
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if cleaned.is_empty() {
        "sample".to_string()
    } else {
        cleaned
    }
}

fn safe_extension(path: &Path) -> String {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mkv")
        .to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "mkv" | "mov" | "webm" | "m4v" | "ts" | "avi" => ext,
        _ => "mkv".to_string(),
    }
}

async fn run_ffmpeg_sample(
    src: &Path,
    dst: &Path,
    start_secs: f64,
    duration_secs: f64,
    stream_copy: bool,
) -> Result<(), String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.kill_on_drop(true)
        .arg("-nostdin")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-n");
    if start_secs > 0.0 {
        cmd.arg("-ss").arg(format!("{start_secs:.3}"));
    }
    cmd.arg("-i")
        .arg(src)
        .arg("-t")
        .arg(format!("{duration_secs:.3}"));
    if stream_copy {
        cmd.arg("-map")
            .arg("0")
            .arg("-c")
            .arg("copy")
            .arg("-avoid_negative_ts")
            .arg("make_zero");
    } else {
        cmd.arg("-map")
            .arg("0:v:0?")
            .arg("-map")
            .arg("0:a:0?")
            .arg("-c:v")
            .arg("libx264")
            .arg("-preset")
            .arg("veryfast")
            .arg("-crf")
            .arg("23")
            .arg("-c:a")
            .arg("aac");
    }
    cmd.arg(dst);

    let out = tokio::time::timeout(Duration::from_secs(120), cmd.output())
        .await
        .map_err(|_| "FFmpeg sample generation timed out".to_string())?
        .map_err(|e| format!("Failed to spawn ffmpeg: {e}"))?;

    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("ffmpeg exited with status {}", out.status)
        } else {
            stderr
        })
    }
}

fn unchanged(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let identity = |m: &std::fs::Metadata| (m.dev(), m.ino(), m.ctime(), m.ctime_nsec());
        if identity(before) != identity(after) {
            return false;
        }
    }
    after.is_file()
        && after.len() == before.len()
        && before
            .modified()
            .is_ok_and(|t| Some(t) == after.modified().ok())
}

async fn render_clip(
    src: &Path,
    dest: &Path,
    start: f64,
    duration: f64,
    copy: bool,
) -> Result<helm_media::MediaProbeSummary, String> {
    run_ffmpeg_sample(src, dest, start, duration, copy).await?;
    let probe = tokio::time::timeout(Duration::from_secs(30), helm_media::probe_file(dest))
        .await
        .map_err(|_| "Sample verification timed out")?
        .map_err(|_| "Unreadable sample")?;
    if !probe
        .duration_secs
        .is_some_and(|len| len > 0. && len <= duration + 1.)
    {
        return Err("Sample duration could not be verified".into());
    }
    Ok(probe)
}

/// Core sample-clip generator used by both REST handlers and the MCP `helm_create_sample` tool.
/// Always writes into `<data_dir>/samples` and never modifies or removes the source file.
pub async fn generate_sample_for_file(
    state: &AppState,
    file_id: &str,
    duration_secs: Option<f64>,
    start_secs: Option<f64>,
) -> Result<SampleClipResponse, ApiError> {
    let file = state
        .db
        .get_file(file_id)
        .await?
        .ok_or_else(|| ApiError::not_found("File not found"))?;

    let src = PathBuf::from(&file.abs_path);
    let src_meta_before = fs::symlink_metadata(&src).await.map_err(|e| {
        ApiError::not_found(format!(
            "Source file is not accessible on disk ({}): {e}",
            src.display()
        ))
    })?;
    if !src_meta_before.is_file() {
        return Err(ApiError::bad_request("Source path is not a regular file"));
    }

    let dur = duration_secs.unwrap_or(30.0);
    if !(0.5..=300.0).contains(&dur) {
        return Err(ApiError::bad_request(
            "durationSecs must be a finite number between 0.5 and 300",
        ));
    }

    let start = start_secs.unwrap_or(0.0);
    if !(0.0..=86_400.0).contains(&start) {
        return Err(ApiError::bad_request(
            "startSecs must be a finite number between 0 and 86400",
        ));
    }

    if file
        .duration_secs
        .is_some_and(|len| len > 0.0 && start >= len)
    {
        return Err(ApiError::bad_request(
            "Sample starts beyond the end of the file",
        ));
    }
    static SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _slot = SLOTS
        .try_acquire()
        .map_err(|_| ApiError::conflict("Sample generation busy. Retry shortly."))?;
    let samples_dir = state.data_dir.join("samples");
    fs::create_dir_all(&samples_dir).await?;
    if !fs::symlink_metadata(&samples_dir).await?.is_dir() {
        return Err(ApiError::bad_request("Invalid samples directory"));
    }
    // Keep partial clips private, including when a request is cancelled.
    let staging = tempfile::Builder::new()
        .prefix(".clip-")
        .tempdir_in(&samples_dir)?;
    let ext = safe_extension(&src);
    let copy = staging.path().join(format!("copy.{ext}"));
    let encode = staging.path().join("encode.mkv");
    let (clip, probe, stream_copied) = match render_clip(&src, &copy, start, dur, true).await {
        Ok(probe) => (copy, probe, true),
        Err(_) => {
            let probe = render_clip(&src, &encode, start, dur, false)
                .await
                .map_err(ApiError::internal)?;
            (encode, probe, false)
        }
    };
    let out_meta = fs::metadata(&clip).await?;
    let after = fs::symlink_metadata(&src).await?;
    if !unchanged(&src_meta_before, &after) {
        return Err(ApiError::conflict(
            "Source file changed during sample generation",
        ));
    }
    let ext = if stream_copied { ext.as_str() } else { "mkv" };
    let file_name = format!("{}-sample-{}.{ext}", sanitize_stem(&src), Uuid::new_v4());
    let dst = samples_dir.join(&file_name);
    fs::hard_link(&clip, &dst).await?;

    Ok(SampleClipResponse {
        file_id: file.id,
        source_path: file.abs_path,
        sample_path: dst.display().to_string(),
        file_name,
        requested_duration_secs: dur,
        start_secs: start,
        actual_duration_secs: probe.duration_secs,
        size_bytes: out_meta.len(),
        video_codec: probe.video_codec,
        container: probe.container,
        stream_copied,
        source_intact: true,
        created_at: Utc::now().to_rfc3339(),
    })
}

/// `POST /api/v1/files/{id}/sample`
pub async fn create_file_sample(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<CreateSampleRequest>>,
) -> ApiResult<SampleClipResponse> {
    let req = body.map(|b| b.0).unwrap_or_default();
    let res = generate_sample_for_file(&state, &id, req.duration_secs, req.start_secs).await?;
    Ok(Json(res))
}

/// `POST /api/v2/create-sample` compatibility alias
pub async fn create_sample_v2(
    State(state): State<AppState>,
    Json(req): Json<CreateSampleV2Request>,
) -> ApiResult<SampleClipResponse> {
    let id = req.file_id.trim();
    if id.is_empty() {
        return Err(ApiError::bad_request("fileId is required"));
    }
    let res = generate_sample_for_file(&state, id, req.duration_secs, req.start_secs).await?;
    Ok(Json(res))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use helm_core::CreateLibraryRequest;
    use helm_db::Database;
    use helm_worker::WorkerManager;
    use std::sync::Arc;
    use std::time::Instant;
    use tempfile::TempDir;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    async fn test_state() -> (TempDir, AppState) {
        let dir = TempDir::new().unwrap();
        let db = Database::connect(&dir.path().join("helm.db"))
            .await
            .unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let watchers = crate::scanner::FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db,
            workers,
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: crate::auth::LoginRateLimiter::default(),
            backups: crate::BackupCoordinator::default(),
            oidc_states: crate::oidc::OidcStateStore::default(),
            auth_runtime: crate::auth::AuthRuntime::default(),
        };
        (dir, state)
    }

    #[tokio::test]
    async fn create_sample_generates_clip_and_leaves_source_intact() {
        // Skip only if ffmpeg is missing from host PATH
        if Command::new("ffmpeg")
            .arg("-version")
            .output()
            .await
            .is_err()
        {
            return;
        }
        let (dir, state) = test_state().await;
        let media_dir = dir.path().join("media");
        fs::create_dir_all(&media_dir).await.unwrap();
        let src_path = media_dir.join("clip.mp4");

        // Generate a 6-second synthetic test clip with 1s keyframes
        let status = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=6:size=160x120:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=6",
                "-c:v",
                "libx264",
                "-g",
                "24",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                src_path.to_str().unwrap(),
            ])
            .status()
            .await
            .unwrap();
        assert!(status.success(), "ffmpeg synthetic clip generation failed");

        let original_bytes = fs::read(&src_path).await.unwrap();

        let lib_req: CreateLibraryRequest = serde_json::from_value(serde_json::json!({
            "name": "SampleLib",
            "sourcePaths": [media_dir.display().to_string()],
            "cacheDir": dir.path().join("cache").display().to_string(),
            "folderWatch": false
        }))
        .unwrap();
        let lib = state.db.create_library(lib_req).await.unwrap();
        state.watchers.scan_library(&lib.id, false).await.unwrap();
        let files = state
            .db
            .list_files(helm_db::FileQuery {
                library_id: Some(lib.id.clone()),
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(files.items.len(), 1);
        let file_id = files.items[0].id.clone();

        assert!(
            generate_sample_for_file(&state, &file_id, Some(1.), Some(15.))
                .await
                .is_err()
        );
        let app = crate::build_router(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/files/{file_id}/sample"))
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"durationSecs":2}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let sample: SampleClipResponse = serde_json::from_slice(&bytes).unwrap();
        assert!(sample.source_intact);
        assert!(sample.size_bytes > 0);
        assert!(Path::new(&sample.sample_path).exists());
        assert!(sample.sample_path.contains("samples"));
        if let Some(actual) = sample.actual_duration_secs {
            assert!(
                (1.0..=3.5).contains(&actual),
                "unexpected sample duration: {actual}"
            );
        }
        // Source file must remain byte-for-byte identical
        let after_bytes = fs::read(&src_path).await.unwrap();
        assert_eq!(original_bytes, after_bytes);
        fs::write(&src_path, b"invalid media").await.unwrap();
        assert!(generate_sample_for_file(&state, &file_id, None, None)
            .await
            .is_err());
        assert_eq!(
            std::fs::read_dir(state.data_dir.join("samples"))
                .unwrap()
                .count(),
            1
        );
        #[cfg(unix)]
        {
            fs::remove_file(&src_path).await.unwrap();
            std::os::unix::fs::symlink(&sample.sample_path, &src_path).unwrap();
            assert!(generate_sample_for_file(&state, &file_id, None, None)
                .await
                .is_err());
        }
    }
}
