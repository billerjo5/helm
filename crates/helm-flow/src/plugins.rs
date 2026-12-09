use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use helm_core::{
    validate_plugin_slug, MediaFile, PluginRecord, PluginRuntime, PluginTestResult,
};
use serde::{Deserialize, Serialize};
use tokio::fs;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::watch;

const MAX_PLUGIN_STREAM_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginFileContext {
    pub id: String,
    pub file_name: String,
    pub abs_path: String,
    pub relative_path: String,
    pub extension: String,
    pub size_bytes: i64,
    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub video_width: Option<i64>,
    pub video_height: Option<i64>,
    pub video_bit_depth: Option<i64>,
    pub hdr_format: Option<String>,
    pub audio_codecs: Vec<String>,
    pub subtitle_codecs: Vec<String>,
    pub duration_secs: Option<f64>,
    pub bitrate_bps: Option<i64>,
}

impl From<&MediaFile> for PluginFileContext {
    fn from(f: &MediaFile) -> Self {
        Self {
            id: f.id.clone(),
            file_name: f.file_name.clone(),
            abs_path: f.abs_path.clone(),
            relative_path: f.relative_path.clone(),
            extension: f.extension.clone(),
            size_bytes: f.size_bytes,
            container: f.container.clone(),
            video_codec: f.video_codec.clone(),
            video_width: f.video_width,
            video_height: f.video_height,
            video_bit_depth: f.video_bit_depth,
            hdr_format: f.hdr_format.clone(),
            audio_codecs: f.audio_codecs.clone(),
            subtitle_codecs: f.subtitle_codecs.clone(),
            duration_secs: f.duration_secs,
            bitrate_bps: f.bitrate_bps,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginExecutionInput {
    pub protocol_version: u32,
    pub plugin_id: String,
    pub plugin_slug: String,
    pub config: serde_json::Value,
    pub file: PluginFileContext,
    pub working_path: String,
    pub cache_dir: String,
    #[serde(default)]
    pub variables: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPluginOutput {
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    new_working_path: Option<String>,
    #[serde(default)]
    variables: Option<serde_json::Map<String, serde_json::Value>>,
}

async fn read_bounded<R: AsyncRead + Unpin>(mut reader: R, limit: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let mut truncated = false;
    loop {
        match reader.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if out.len() < limit {
                    let take = (limit - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                    if take < n {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(_) => break,
        }
    }
    if truncated {
        out.extend_from_slice(b"\n...[truncated]");
    }
    out
}

/// Resolve and materialize the executable invocation for `plugin` strictly inside
/// `<plugins_root>/<slug>/`.
async fn prepare_plugin_command(
    plugin: &PluginRecord,
    plugins_root: &Path,
) -> Result<(String, Vec<String>, PathBuf)> {
    validate_plugin_slug(&plugin.slug).map_err(|e| anyhow!(e))?;
    fs::create_dir_all(plugins_root).await?;
    let canon_root = std::fs::canonicalize(plugins_root)
        .with_context(|| format!("canonicalize plugins root {}", plugins_root.display()))?;

    let plugin_dir = canon_root.join(&plugin.slug);
    fs::create_dir_all(&plugin_dir).await?;
    let canon_plugin_dir = std::fs::canonicalize(&plugin_dir)?;
    if !canon_plugin_dir.starts_with(&canon_root) {
        return Err(anyhow!("Plugin directory escaped plugins root"));
    }

    match plugin.runtime {
        PluginRuntime::Executable => {
            let entry = plugin
                .entrypoint
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow!(
                        "Executable plugin '{}' requires an entrypoint filename inside {}",
                        plugin.slug,
                        canon_plugin_dir.display()
                    )
                })?;
            if entry.contains('/') || entry.contains('\\') || entry.contains("..") {
                return Err(anyhow!(
                    "Plugin entrypoint must be a filename directly inside the plugin directory"
                ));
            }
            let target = canon_plugin_dir.join(entry);
            let canon_target = std::fs::canonicalize(&target).with_context(|| {
                format!("Executable plugin entrypoint not found: {}", target.display())
            })?;
            if !canon_target.starts_with(&canon_plugin_dir) || !canon_target.is_file() {
                return Err(anyhow!(
                    "Plugin entrypoint must resolve to a file inside {}",
                    canon_plugin_dir.display()
                ));
            }
            Ok((
                canon_target.to_string_lossy().to_string(),
                Vec::new(),
                canon_plugin_dir,
            ))
        }
        PluginRuntime::Python3 | PluginRuntime::Bash | PluginRuntime::Node => {
            if plugin.script_content.trim().is_empty() {
                return Err(anyhow!("Plugin '{}' has empty script content", plugin.slug));
            }
            let ext = plugin.runtime.script_extension();
            let script_path = canon_plugin_dir.join(format!("run.{ext}"));
            let tmp_path = canon_plugin_dir.join(format!(".run.{ext}.tmp.{}", uuid::Uuid::new_v4()));
            fs::write(&tmp_path, plugin.script_content.as_bytes()).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o700)).await;
            }
            if let Err(e) = fs::rename(&tmp_path, &script_path).await {
                let _ = fs::remove_file(&tmp_path).await;
                return Err(e.into());
            }
            let interpreter = match plugin.runtime {
                PluginRuntime::Python3 => {
                    if cfg!(windows) {
                        "python"
                    } else {
                        "python3"
                    }
                }
                PluginRuntime::Bash => "bash",
                PluginRuntime::Node => "node",
                PluginRuntime::Executable => unreachable!(),
            };
            Ok((
                interpreter.to_string(),
                vec![script_path.to_string_lossy().to_string()],
                canon_plugin_dir,
            ))
        }
    }
}

/// Execute an external plugin using Helm's versioned JSON-over-stdin/stdout protocol.
/// Enforces process isolation, bounded stdout/stderr capture, timeout, cancellation, and strict
/// `cache_dir` containment for any returned `newWorkingPath`.
pub async fn run_external_plugin(
    plugin: &PluginRecord,
    plugins_root: &Path,
    input: &PluginExecutionInput,
    timeout_override_secs: Option<u64>,
    cancel_rx: &watch::Receiver<bool>,
) -> Result<PluginTestResult> {
    if *cancel_rx.borrow() {
        return Err(anyhow!("Job cancelled by user"));
    }

    let (program, args, work_dir) = prepare_plugin_command(plugin, plugins_root).await?;
    let timeout_secs = timeout_override_secs
        .unwrap_or(plugin.timeout_secs)
        .clamp(1, 600);
    let payload_bytes = serde_json::to_vec(input)?;

    let started = Instant::now();
    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .current_dir(&work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("HELM_PLUGIN_PROTOCOL", "1")
        .env("HELM_PLUGIN_SLUG", &plugin.slug)
        .env("HELM_CACHE_DIR", &input.cache_dir);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning plugin '{}' via '{}'", plugin.slug, program))?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload_bytes).await;
        let _ = stdin.shutdown().await;
    }

    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Failed to capture plugin stdout"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Failed to capture plugin stderr"))?;

    let stdout_task = tokio::spawn(read_bounded(stdout_pipe, MAX_PLUGIN_STREAM_BYTES));
    let stderr_task = tokio::spawn(read_bounded(stderr_pipe, MAX_PLUGIN_STREAM_BYTES));

    let mut cancel = cancel_rx.clone();
    let wait_status = tokio::select! {
        res = child.wait() => Ok(res?),
        _ = tokio::time::sleep(Duration::from_secs(timeout_secs)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(anyhow!("Plugin '{}' timed out after {timeout_secs}s", plugin.slug))
        }
        _ = async {
            loop {
                if *cancel.borrow() {
                    return;
                }
                if cancel.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        } => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(anyhow!("Job cancelled by user"))
        }
    };

    let status = match wait_status {
        Ok(s) => s,
        Err(e) => {
            stdout_task.abort();
            stderr_task.abort();
            return Err(e);
        }
    };

    let stdout_raw = stdout_task.await.unwrap_or_default();
    let stderr_raw = stderr_task.await.unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_raw).trim().to_string();
    let stderr = String::from_utf8_lossy(&stderr_raw).trim().to_string();
    let exit_code = status.code();
    let duration_ms = started.elapsed().as_millis() as u64;

    // Parse full stdout as JSON, or fall back to the last non-empty JSON line
    let parsed: Option<RawPluginOutput> = serde_json::from_str::<RawPluginOutput>(&stdout)
        .ok()
        .or_else(|| {
            stdout
                .lines()
                .rev()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .find_map(|line| serde_json::from_str::<RawPluginOutput>(line).ok())
        });

    let (branch, message, raw_new_path, variables) = if let Some(out) = parsed {
        let b = match out
            .branch
            .as_deref()
            .unwrap_or(if status.success() { "pass" } else { "fail" })
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "pass" | "ok" | "true" | "yes" | "out" => "pass",
            "alt" | "false" | "no" | "skip" => "alt",
            _ => "fail",
        };
        let msg = out.message.unwrap_or_else(|| {
            if status.success() {
                format!("Plugin '{}' finished ({b})", plugin.slug)
            } else {
                format!(
                    "Plugin '{}' exited with status {:?}",
                    plugin.slug, exit_code
                )
            }
        });
        (
            b.to_string(),
            msg,
            out.new_working_path.filter(|s| !s.trim().is_empty()),
            out.variables.unwrap_or_default(),
        )
    } else if status.success() {
        (
            "pass".to_string(),
            if stdout.is_empty() {
                format!("Plugin '{}' exited 0 (no JSON output)", plugin.slug)
            } else {
                stdout.lines().last().unwrap_or("ok").chars().take(240).collect()
            },
            None,
            serde_json::Map::new(),
        )
    } else {
        let err_hint = if !stderr.is_empty() {
            stderr.lines().last().unwrap_or("Plugin error").chars().take(240).collect()
        } else {
            format!("Plugin '{}' failed with exit code {:?}", plugin.slug, exit_code)
        };
        (
            "fail".to_string(),
            err_hint,
            None,
            serde_json::Map::new(),
        )
    };

    // Enforce strict cache_dir containment if the plugin produced a new working file
    let validated_new_path = if let Some(candidate) = raw_new_path {
        let cand_path = PathBuf::from(&candidate);
        let cache_root = PathBuf::from(&input.cache_dir);
        let canon_cache = std::fs::canonicalize(&cache_root).with_context(|| {
            format!("cache directory {} is unavailable", cache_root.display())
        })?;
        let canon_cand = std::fs::canonicalize(&cand_path).with_context(|| {
            format!(
                "Plugin '{}' returned newWorkingPath that does not exist: {}",
                plugin.slug, candidate
            )
        })?;
        if !canon_cand.starts_with(&canon_cache) || !canon_cand.is_file() {
            return Err(anyhow!(
                "Plugin '{}' returned newWorkingPath outside cache directory: {}",
                plugin.slug,
                candidate
            ));
        }
        Some(canon_cand.to_string_lossy().to_string())
    } else {
        None
    };

    Ok(PluginTestResult {
        ok: status.success() && branch != "fail",
        branch,
        message,
        new_working_path: validated_new_path,
        variables,
        stdout,
        stderr,
        exit_code,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use helm_core::{FileStatus, HealthStatus};
    use tempfile::TempDir;

    fn sample_media_file(size_bytes: i64) -> MediaFile {
        MediaFile {
            id: "file-1".into(),
            library_id: "lib-1".into(),
            abs_path: "/media/Movie.mkv".into(),
            relative_path: "Movie.mkv".into(),
            file_name: "Movie.mkv".into(),
            extension: "mkv".into(),
            size_bytes,
            original_size_bytes: size_bytes,
            mtime_ms: 1000,
            status: FileStatus::Queued,
            health_status: HealthStatus::Healthy,
            container: Some("mkv".into()),
            video_codec: Some("h264".into()),
            video_width: Some(1920),
            video_height: Some(1080),
            video_bit_depth: Some(8),
            hdr_format: None,
            audio_codecs: vec!["aac".into()],
            subtitle_codecs: vec![],
            duration_secs: Some(120.0),
            bitrate_bps: Some(5_000_000),
            probe_json: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            output_path: None,
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[tokio::test]
    async fn bash_plugin_reads_stdin_json_and_branches() {
        let dir = TempDir::new().unwrap();
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        fs::create_dir_all(&cache_dir).await.unwrap();

        let plugin = PluginRecord {
            id: "p1".into(),
            slug: "echo-branch".into(),
            name: "Echo Branch".into(),
            description: String::new(),
            runtime: PluginRuntime::Bash,
            script_content: r#"#!/usr/bin/env bash
set -euo pipefail
payload="$(cat)"
if echo "$payload" | grep -q '"videoCodec":"h264"'; then
  echo '{"branch":"pass","message":"Detected H.264","variables":{"needsEncode":true}}'
else
  echo '{"branch":"alt","message":"Already modern codec"}'
fi
"#
            .into(),
            entrypoint: None,
            timeout_secs: 15,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        let input = PluginExecutionInput {
            protocol_version: 1,
            plugin_id: plugin.id.clone(),
            plugin_slug: plugin.slug.clone(),
            config: serde_json::json!({ "minMb": 50 }),
            file: PluginFileContext::from(&sample_media_file(100_000_000)),
            working_path: "/media/Movie.mkv".into(),
            cache_dir: cache_dir.to_string_lossy().to_string(),
            variables: serde_json::Map::new(),
        };

        let (_tx, rx) = watch::channel(false);
        let res = run_external_plugin(&plugin, &plugins_root, &input, None, &rx)
            .await
            .unwrap();
        assert!(res.ok);
        assert_eq!(res.branch, "pass");
        assert_eq!(res.message, "Detected H.264");
        assert_eq!(
            res.variables.get("needsEncode"),
            Some(&serde_json::json!(true))
        );
    }

    #[tokio::test]
    async fn plugin_rejects_new_working_path_outside_cache_dir() {
        let dir = TempDir::new().unwrap();
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        fs::create_dir_all(&cache_dir).await.unwrap();
        let outside = dir.path().join("secret.txt");
        fs::write(&outside, b"nope").await.unwrap();

        let plugin = PluginRecord {
            id: "p2".into(),
            slug: "escape-test".into(),
            name: "Escape Test".into(),
            description: String::new(),
            runtime: PluginRuntime::Bash,
            script_content: format!(
                "#!/usr/bin/env bash\necho '{{\"branch\":\"pass\",\"newWorkingPath\":\"{}\"}}'\n",
                outside.display()
            ),
            entrypoint: None,
            timeout_secs: 10,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        let input = PluginExecutionInput {
            protocol_version: 1,
            plugin_id: plugin.id.clone(),
            plugin_slug: plugin.slug.clone(),
            config: serde_json::json!({}),
            file: PluginFileContext::from(&sample_media_file(1000)),
            working_path: "/media/Movie.mkv".into(),
            cache_dir: cache_dir.to_string_lossy().to_string(),
            variables: serde_json::Map::new(),
        };

        let (_tx, rx) = watch::channel(false);
        let err = run_external_plugin(&plugin, &plugins_root, &input, None, &rx)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("outside cache directory"));
    }
}
