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
use tokio::sync::{mpsc, watch};

const MAX_PLUGIN_STREAM_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginStreamInfo {
    pub codec_name: String,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub channels: Option<i64>,
    #[serde(default)]
    pub bitrate_bps: Option<i64>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginFileContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ff_probe_data: Option<serde_json::Value>,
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
    #[serde(default)]
    pub video_bitrate_bps: Option<i64>,
    pub hdr_format: Option<String>,
    pub audio_codecs: Vec<String>,
    pub subtitle_codecs: Vec<String>,
    #[serde(default)]
    pub audio_tracks: Vec<PluginStreamInfo>,
    #[serde(default)]
    pub subtitle_tracks: Vec<PluginStreamInfo>,
    pub duration_secs: Option<f64>,
    pub bitrate_bps: Option<i64>,
}

fn parse_stream_bitrate(s: &serde_json::Value) -> Option<i64> {
    let parse_val = |v: &serde_json::Value| -> Option<i64> {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|raw| raw.trim().parse::<i64>().ok()))
            .filter(|&n| n > 0)
    };
    if let Some(br) = s.get("bit_rate").and_then(parse_val) {
        return Some(br);
    }
    if let Some(tags) = s.get("tags").and_then(|v| v.as_object()) {
        for (k, v) in tags {
            if k.eq_ignore_ascii_case("bps") || k.to_ascii_lowercase().starts_with("bps-") {
                if let Some(br) = parse_val(v) {
                    return Some(br);
                }
            }
        }
    }
    None
}

fn extract_video_bitrate(probe_json: Option<&serde_json::Value>) -> Option<i64> {
    let streams = probe_json
        .and_then(|v| v.get("streams"))
        .and_then(|v| v.as_array())?;
    for s in streams {
        if s.get("codec_type").and_then(|v| v.as_str()) != Some("video") {
            continue;
        }
        let attached = s
            .get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if attached == 1 {
            continue;
        }
        return parse_stream_bitrate(s);
    }
    None
}

fn extract_plugin_streams(
    probe_json: Option<&serde_json::Value>,
    wanted_codec_type: &str,
) -> Vec<PluginStreamInfo> {
    let Some(streams) = probe_json
        .and_then(|v| v.get("streams"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for s in streams {
        if s.get("codec_type").and_then(|v| v.as_str()) != Some(wanted_codec_type) {
            continue;
        }
        let codec_name = s
            .get("codec_name")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if codec_name.is_empty() {
            continue;
        }
        let profile = s
            .get("profile")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        let channels = s.get("channels").and_then(|v| v.as_i64());
        let bitrate_bps = parse_stream_bitrate(s);
        let tags = s.get("tags").and_then(|v| v.as_object());
        let language = tags
            .and_then(|t| t.get("language").or_else(|| t.get("LANGUAGE")))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        let title = tags
            .and_then(|t| t.get("title").or_else(|| t.get("TITLE")))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        out.push(PluginStreamInfo {
            codec_name,
            profile,
            channels,
            bitrate_bps,
            language,
            title,
        });
    }
    out
}

impl PluginFileContext {
    pub fn for_runtime(file: &MediaFile, runtime: PluginRuntime) -> Self {
        let mut context = Self::from(file);
        if runtime.is_commonjs() {
            context.ff_probe_data = file.probe_json.clone();
        }
        context
    }
}

impl From<&MediaFile> for PluginFileContext {
    fn from(f: &MediaFile) -> Self {
        let video_bitrate_bps = extract_video_bitrate(f.probe_json.as_ref());
        let audio_tracks = extract_plugin_streams(f.probe_json.as_ref(), "audio");
        let subtitle_tracks = extract_plugin_streams(f.probe_json.as_ref(), "subtitle");
        Self {
            ff_probe_data: None,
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
            video_bitrate_bps,
            hdr_format: f.hdr_format.clone(),
            audio_codecs: f.audio_codecs.clone(),
            subtitle_codecs: f.subtitle_codecs.clone(),
            audio_tracks,
            subtitle_tracks,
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

type EventSink = (
    Option<mpsc::UnboundedSender<String>>,
    Option<mpsc::UnboundedSender<helm_media::RunProgress>>,
    String,
);

async fn read_bounded<R: AsyncRead + Unpin>(reader: R, limit: usize) -> Vec<u8> {
    read_stream(reader, limit, None).await
}

async fn read_plugin_events<R: AsyncRead + Unpin>(reader: R, events: Option<EventSink>) -> Vec<u8> {
    read_stream(reader, MAX_PLUGIN_STREAM_BYTES, events).await
}

async fn read_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    limit: usize,
    events: Option<EventSink>,
) -> Vec<u8> {
    let mut consumed = 0;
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
                    // Parse only the bounded copy so a verbose script cannot flood live channels.
                    if let Some((log, progress, slug)) = &events {
                        if let Some(last) = buf[..take].iter().rposition(|&b| b == b'\n') {
                            let end = out.len() - take + last + 1;
                            for line in String::from_utf8_lossy(&out[consumed..end]).lines() {
                                if let Some(num) = line.strip_prefix("HELM_PROGRESS ") {
                                    if let (Some(tx), Ok(pct)) = (progress, num.parse::<f64>()) {
                                        if (0.0..=100.0).contains(&pct) {
                                            let _ = tx.send(helm_media::RunProgress {
        written_bytes: None,
                                                progress_pct: pct,
                                                fps: 0.0,
                                                speed: 0.0,
                                                eta_secs: None,
                                                step: format!("Plugin {slug}"),
                                            });
                                        }
                                    }
                                } else if let Some(tx) = log {
                                    let _ = tx.send(format!("[helm:plugin:{slug}] {line}"));
                                }
                            }
                            consumed = end;
                        }
                    }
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
) -> Result<(String, Vec<String>, PathBuf, Option<tempfile::TempPath>)> {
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
                format!(
                    "Executable plugin entrypoint not found: {}",
                    target.display()
                )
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
                None,
            ))
        }
        PluginRuntime::Python3
        | PluginRuntime::Bash
        | PluginRuntime::Node
        | PluginRuntime::Classic
        | PluginRuntime::FlowJs => {
            if plugin.script_content.trim().is_empty() {
                return Err(anyhow!("Plugin '{}' has empty script content", plugin.slug));
            }
            let ext = plugin.runtime.script_extension();
            // Concurrent jobs can hold different revisions of the same slug. An
            // interpreter must open the exact script from this job's snapshot.
            let (script_file, script_path) = tempfile::Builder::new()
                .prefix(".run-")
                .suffix(&format!(".{ext}"))
                .tempfile_in(&canon_plugin_dir)?
                .into_parts();
            let mut script = fs::File::from_std(script_file);
            script.write_all(plugin.script_content.as_bytes()).await?;
            script.flush().await?;
            drop(script);
            let interpreter = match plugin.runtime {
                PluginRuntime::Python3 => {
                    if cfg!(windows) {
                        "python"
                    } else {
                        "python3"
                    }
                }
                PluginRuntime::Bash => "bash",
                PluginRuntime::Node | PluginRuntime::Classic | PluginRuntime::FlowJs => "node",
                PluginRuntime::Executable => unreachable!(),
            };
            let mut args = Vec::new();
            if plugin.runtime.is_commonjs() {
                args.extend(["-e".to_owned(), include_str!("commonjs.cjs").to_owned()]);
            }
            args.push(script_path.to_string_lossy().to_string());
            Ok((
                interpreter.to_string(),
                args,
                canon_plugin_dir,
                Some(script_path),
            ))
        }
    }
}

// An HTTP request or job future can be dropped before either select branch
// completes. kill_on_drop covers the child, this guard also covers Unix encoders.
struct PluginGroup(Option<u32>);

impl Drop for PluginGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(p) = self.0.take() {
            if let Ok(pgid) = i32::try_from(p) {
                if pgid > 0 {
                    // SAFETY: sending SIGKILL to the dedicated process group we created with
                    // `process_group(0)` cleanly terminates both the plugin and any descendants.
                    unsafe {
                        libc::kill(-pgid, libc::SIGKILL);
                    }
                }
            }
        }
    }
}

async fn kill_process_tree(child: &mut tokio::process::Child, group: &mut PluginGroup) {
    #[cfg(unix)]
    drop(PluginGroup(group.0.take()));
    #[cfg(windows)]
    if let Some(p) = group.0.take() {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &p.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
}

async fn absolutize_path(raw: &str, create_dir: bool) -> Result<PathBuf> {
    let p = PathBuf::from(raw);
    if create_dir {
        fs::create_dir_all(&p).await?;
    }
    if let Ok(canon) = std::fs::canonicalize(&p) {
        return Ok(canon);
    }
    if p.is_absolute() {
        Ok(p)
    } else {
        Ok(std::env::current_dir()?.join(p))
    }
}

/// Execute an external plugin using Helm's versioned JSON-over-stdin/stdout protocol.
/// Enforces process-group isolation, absolute path normalization, concurrent stdin/stdout/stderr
/// handling under a single deadline + cancellation scope, unconditional descendant cleanup, and
/// strict `cache_dir` containment for any returned `newWorkingPath`.
pub async fn run_external_plugin(
    plugin: &PluginRecord,
    plugins_root: &Path,
    input: &PluginExecutionInput,
    timeout_override_secs: Option<u64>,
    cancel_rx: &watch::Receiver<bool>,
) -> Result<PluginTestResult> {
    run_hosted_plugin(
        plugin,
        plugins_root,
        input,
        timeout_override_secs,
        cancel_rx,
        PluginHost::default(),
    )
    .await
}

#[derive(Default)]
pub struct PluginHost {
    pub context: serde_json::Value,
    pub log: Option<mpsc::UnboundedSender<String>>,
    pub progress: Option<mpsc::UnboundedSender<helm_media::RunProgress>>,
    pub describe: bool,
    pub script_launched: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

pub async fn run_hosted_plugin(
    plugin: &PluginRecord,
    plugins_root: &Path,
    input: &PluginExecutionInput,
    timeout_override_secs: Option<u64>,
    cancel_rx: &watch::Receiver<bool>,
    host: PluginHost,
) -> Result<PluginTestResult> {
    if *cancel_rx.borrow() {
        return Err(anyhow!("Job cancelled by user"));
    }

    let (program, args, work_dir, _script_guard) = prepare_plugin_command(plugin, plugins_root).await?;
    let timeout_secs = timeout_override_secs
        .unwrap_or(plugin.timeout_secs)
        .clamp(1, 600);

    // Because the plugin executes with `current_dir(&work_dir)` (its install directory), normalize
    // `cache_dir`, `working_path`, and `file.abs_path` to absolute paths before passing them to
    // the child process or setting `HELM_CACHE_DIR`.
    let abs_cache_dir = absolutize_path(&input.cache_dir, true).await?;
    let abs_working_path = absolutize_path(&input.working_path, false).await?;
    let abs_file_path = absolutize_path(&input.file.abs_path, false).await?;
    let mut normalized_input = input.clone();
    normalized_input.cache_dir = abs_cache_dir.to_string_lossy().to_string();
    normalized_input.working_path = abs_working_path.to_string_lossy().to_string();
    normalized_input.file.abs_path = abs_file_path.to_string_lossy().to_string();

    // Each CommonJS invocation can return only new outputs from its own workspace.
    // Drop the entire workspace (including partial encoder output) on every exit path.
    let workspace = if plugin.runtime.is_commonjs() {
        let dir = tempfile::Builder::new()
            .prefix(".helm-plugin-")
            .tempdir_in(&abs_cache_dir)?;
        normalized_input.cache_dir = dir.path().to_string_lossy().into_owned();
        Some(dir)
    } else {
        None
    };
    let payload_bytes = if workspace.is_some() {
        let mut payload = serde_json::to_value(&normalized_input)?;
        payload["runtime"] = serde_json::json!(plugin.runtime);
        payload["describe"] = serde_json::json!(host.describe);
        payload["host"] = host.context;
        serde_json::to_vec(&payload)?
    } else {
        serde_json::to_vec(&normalized_input)?
    };

    let started = Instant::now();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);

    let mut cmd = Command::new(&program);
    cmd.args(&args)
        .current_dir(&work_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .env("HELM_PLUGIN_PROTOCOL", "1")
        .env("HELM_PLUGIN_SLUG", &plugin.slug)
        .env("HELM_CACHE_DIR", &normalized_input.cache_dir);

    #[cfg(unix)]
    cmd.process_group(0);

    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning plugin '{}' via '{}'", plugin.slug, program))?;
    let mut group = PluginGroup(child.id());
    // A process start counts even if the script later fails or is cancelled.
    if plugin.runtime != PluginRuntime::Executable && !host.describe {
        if let Some(flag) = host.script_launched {
            flag.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    let stdin_pipe = child.stdin.take();
    let stdout_pipe = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("Failed to capture plugin stdout"))?;
    let stderr_pipe = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("Failed to capture plugin stderr"))?;

    // Write stdin and drain BOTH stdout and stderr in one joined task so:
    // 1. Large inputs or non-reading plugins never deadlock outside the deadline/cancel scope.
    // 2. If only one stream closes before timeout, we never double-poll a completed JoinHandle.
    let stdin_task = tokio::spawn(async move {
        if let Some(mut stdin) = stdin_pipe {
            let _ = stdin.write_all(&payload_bytes).await;
            let _ = stdin.shutdown().await;
        }
    });
    let live = if workspace.is_some() {
        Some((host.log, host.progress, plugin.slug.clone()))
    } else {
        None
    };
    let mut io_task = tokio::spawn(async move {
        tokio::join!(
            read_bounded(stdout_pipe, MAX_PLUGIN_STREAM_BYTES),
            read_plugin_events(stderr_pipe, live),
        )
    });

    let mut cancel = cancel_rx.clone();
    let wait_status = tokio::select! {
        res = child.wait() => Ok(res?),
        _ = tokio::time::sleep_until(deadline) => {
            kill_process_tree(&mut child, &mut group).await;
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
            kill_process_tree(&mut child, &mut group).await;
            let _ = child.wait().await;
            Err(anyhow!("Job cancelled by user"))
        }
    };

    let status = match wait_status {
        Ok(s) => s,
        Err(e) => {
            stdin_task.abort();
            io_task.abort();
            return Err(e);
        }
    };

    // Main plugin process exited; give stdout/stderr a brief window to flush, and ALWAYS clean up
    // the dedicated process group so detached background children (even those that redirected
    // stdout/stderr to /dev/null) cannot linger after the plugin completes.
    stdin_task.abort();
    let pipe_grace = Duration::from_millis(500)
        .min(deadline.saturating_duration_since(tokio::time::Instant::now()));
    let (stdout_raw, stderr_raw) = match tokio::time::timeout(pipe_grace, &mut io_task).await {
        Ok(Ok(pair)) => {
            kill_process_tree(&mut child, &mut group).await;
            pair
        }
        Ok(Err(_)) => {
            kill_process_tree(&mut child, &mut group).await;
            (Vec::new(), Vec::new())
        }
        Err(_) => {
            // `io_task` has not completed yet (at least one pipe is held open by a descendant).
            // Kill the process group so pipes hit EOF, then await `io_task` once more.
            kill_process_tree(&mut child, &mut group).await;
            match tokio::time::timeout(Duration::from_millis(500), &mut io_task).await {
                Ok(Ok(pair)) => pair,
                _ => {
                    io_task.abort();
                    (Vec::new(), Vec::new())
                }
            }
        }
    };

    let stdout = String::from_utf8_lossy(&stdout_raw).trim().to_string();
    let stderr = String::from_utf8_lossy(&stderr_raw).trim().to_string();
    let exit_code = status.code();
    let duration_ms = started.elapsed().as_millis() as u64;

    // CommonJS must emit exactly one complete protocol frame. Only legacy
    // scripts support mixed stdout containing a JSON line amid other text.
    let parsed: Option<RawPluginOutput> = serde_json::from_str::<RawPluginOutput>(&stdout)
        .ok()
        .filter(|output| workspace.is_none() || output.branch.is_some())
        .or_else(|| {
            if workspace.is_some() {
                return None;
            }
            stdout
                .lines()
                .rev()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .find_map(|line| serde_json::from_str::<RawPluginOutput>(line).ok())
        });

    // A non-zero exit status ALWAYS forces `fail` and discards any claimed `newWorkingPath` or
    // `variables` so a failing plugin can never follow the success branch or mutate working state.
    let (branch, message, raw_new_path, variables) = if !status.success() {
        let msg = parsed
            .and_then(|o| o.message)
            .filter(|m| !m.trim().is_empty())
            .unwrap_or_else(|| {
                if !stderr.is_empty() {
                    stderr
                        .lines()
                        .last()
                        .unwrap_or("Plugin error")
                        .chars()
                        .take(240)
                        .collect()
                } else {
                    format!(
                        "Plugin '{}' failed with exit code {:?}",
                        plugin.slug, exit_code
                    )
                }
            });
        ("fail".to_string(), msg, None, serde_json::Map::new())
    } else if let Some(out) = parsed {
        let b = match out
            .branch
            .as_deref()
            .unwrap_or("pass")
            .trim()
            .to_ascii_lowercase()
            .as_str()
        {
            "pass" | "ok" | "true" | "yes" | "out" => "pass",
            "alt" | "false" | "no" | "skip" => "alt",
            number @ ("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8")
                if plugin.runtime == PluginRuntime::FlowJs =>
            {
                number
            }
            _ => "fail",
        }
        .to_string();
        let msg = out
            .message
            .unwrap_or_else(|| format!("Plugin '{}' finished ({b})", plugin.slug));
        if b == "fail" {
            (b.to_string(), msg, None, serde_json::Map::new())
        } else {
            (
                b.to_string(),
                msg,
                out.new_working_path.filter(|s| !s.trim().is_empty()),
                out.variables.unwrap_or_default(),
            )
        }
    } else if workspace.is_some() {
        return Err(anyhow!(
            "Plugin '{}' returned malformed or oversized output",
            plugin.slug
        ));
    } else {
        (
            "pass".to_string(),
            if stdout.is_empty() {
                format!("Plugin '{}' exited 0 (no JSON output)", plugin.slug)
            } else {
                stdout
                    .lines()
                    .last()
                    .unwrap_or("ok")
                    .chars()
                    .take(240)
                    .collect()
            },
            None,
            serde_json::Map::new(),
        )
    };

    // Enforce strict cache_dir containment if the plugin produced a new working file
    let validated_new_path = if let Some(candidate) = raw_new_path {
        let cand_path = PathBuf::from(&candidate);
        let canon_cache = std::fs::canonicalize(&abs_cache_dir).with_context(|| {
            format!("cache directory {} is unavailable", abs_cache_dir.display())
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
        if let Some(dir) = &workspace {
            let canon_dir = fs::canonicalize(dir.path()).await?;
            if canon_dir != dir.path()
                || !canon_cand.starts_with(&canon_dir)
                || !fs::symlink_metadata(&cand_path).await?.is_file()
            {
                return Err(anyhow!(
                    "Returned file must be created in this invocation's cache"
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if fs::metadata(&canon_cand).await?.nlink() != 1 {
                    return Err(anyhow!("Returned file may not be a hard link"));
                }
            }
            let ext = canon_cand
                .extension()
                .and_then(|e| e.to_str())
                .filter(|e| {
                    !e.is_empty() && e.len() <= 10 && e.bytes().all(|b| b.is_ascii_alphanumeric())
                })
                .ok_or_else(|| anyhow!("Returned file requires a container extension"))?;
            let dest = canon_cache.join(format!("helm-plugin-{}.{ext}", uuid::Uuid::new_v4()));
            fs::rename(&canon_cand, &dest).await?;
            Some(dest.to_string_lossy().into_owned())
        } else {
            Some(canon_cand.to_string_lossy().to_string())
        }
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
            audio_languages: vec![],
            max_audio_channels: None,
            has_closed_captions: false,
            subtitle_codecs: vec![],
            queue_priority: 0,
            duration_secs: Some(120.0),
            bitrate_bps: Some(5_000_000),
            probe_json: None,
            intake: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            staged_at: None,
            staged_reviewed_at: None,
            staged_quality_metrics: None,
            quarantined_path: None,
            quarantined_at: None,
            quarantine_reason: None,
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

    #[tokio::test]
    async fn plugin_nonzero_exit_forces_fail_even_if_stdout_claims_pass() {
        let dir = TempDir::new().unwrap();
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        fs::create_dir_all(&cache_dir).await.unwrap();
        let fake_out = cache_dir.join("out.mkv");
        fs::write(&fake_out, b"partial").await.unwrap();

        let plugin = PluginRecord {
            id: "p3".into(),
            slug: "nonzero-pass".into(),
            name: "Nonzero Pass".into(),
            description: String::new(),
            runtime: PluginRuntime::Bash,
            script_content: format!(
                "#!/usr/bin/env bash\necho '{{\"branch\":\"pass\",\"newWorkingPath\":\"{}\",\"variables\":{{\"x\":1}}}}'\nexit 1\n",
                fake_out.display()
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
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let host = || PluginHost {
            script_launched: Some(flag.clone()),
            ..Default::default()
        };
        let mut invalid = plugin.clone();
        invalid.script_content.clear();
        assert!(run_hosted_plugin(&invalid, &plugins_root, &input, None, &rx, host()).await.is_err());
        assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));
        let res = run_hosted_plugin(&plugin, &plugins_root, &input, None, &rx, host())
            .await
            .unwrap();
        assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!res.ok);
        assert_eq!(res.branch, "fail");
        assert!(res.new_working_path.is_none());
        assert!(res.variables.is_empty());
    }

    #[tokio::test]
    async fn plugin_with_detached_descendant_and_large_stdin_does_not_hang() {
        let dir = TempDir::new().unwrap();
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        fs::create_dir_all(&cache_dir).await.unwrap();

        // Plugin ignores stdin completely AND spawns a detached child holding stdout/stderr open
        let plugin = PluginRecord {
            id: "p4".into(),
            slug: "orphan-holder".into(),
            name: "Orphan Holder".into(),
            description: String::new(),
            runtime: PluginRuntime::Bash,
            script_content: "#!/usr/bin/env bash\nsleep 60 &\necho '{\"branch\":\"pass\",\"message\":\"fast exit\"}'\n".into(),
            entrypoint: None,
            timeout_secs: 10,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        // Pass >128 KiB config (larger than default Linux pipe buffer of 64 KiB)
        let big = "x".repeat(140 * 1024);
        let input = PluginExecutionInput {
            protocol_version: 1,
            plugin_id: plugin.id.clone(),
            plugin_slug: plugin.slug.clone(),
            config: serde_json::json!({ "blob": big }),
            file: PluginFileContext::from(&sample_media_file(1000)),
            working_path: "/media/Movie.mkv".into(),
            cache_dir: cache_dir.to_string_lossy().to_string(),
            variables: serde_json::Map::new(),
        };

        let (_tx, rx) = watch::channel(false);
        let started = Instant::now();
        let res = run_external_plugin(&plugin, &plugins_root, &input, None, &rx)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(res.ok);
        assert_eq!(res.branch, "pass");
    }

    #[tokio::test]
    async fn plugin_partial_pipe_descendant_does_not_panic_and_reaps_stderr_holder() {
        let dir = TempDir::new().unwrap();
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        fs::create_dir_all(&cache_dir).await.unwrap();

        // Child closes stdout (so stdout hits EOF immediately) while holding stderr open.
        // Previously this triggered a JoinHandle double-poll panic on stdout_task.
        let plugin = PluginRecord {
            id: "p5".into(),
            slug: "stderr-only-orphan".into(),
            name: "Stderr Only Orphan".into(),
            description: String::new(),
            runtime: PluginRuntime::Bash,
            script_content: "#!/usr/bin/env bash\nsleep 60 >/dev/null &\necho '{\"branch\":\"pass\",\"message\":\"stdout closed early\"}'\n".into(),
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
        let started = Instant::now();
        let res = run_external_plugin(&plugin, &plugins_root, &input, None, &rx)
            .await
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(4));
        assert!(res.ok);
        assert_eq!(res.branch, "pass");
        assert_eq!(res.message, "stdout closed early");
    }

    #[tokio::test]
    async fn classic_filters_handle_defaults_and_reject_unsupported_operations() {
        if Command::new("node")
            .arg("--version")
            .output()
            .await
            .is_err()
        {
            return;
        }
        let dir = TempDir::new().unwrap();
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        fs::create_dir_all(&cache_dir).await.unwrap();

        let mut plugin = PluginRecord {
            id: "p1".into(),
            slug: "echo-branch".into(),
            name: "Echo Branch".into(),
            description: String::new(),
            runtime: PluginRuntime::Classic,
            script_content: r#"
                exports.details = () => ({ Operation: "Filter", Inputs: [{ name: "codec", defaultValue: "h264" }] });
                exports.plugin = async (file, lib, inputs) => {
                    console.log("checking", file.ffProbeData.streams[0].codec_name);
                    return {processFile: file.video_codec_name === inputs.codec, infoLog: "checked"};
                };
            "#.into(),
            entrypoint: None,
            timeout_secs: 15,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: String::new(),
            updated_at: String::new(),
        };

        let mut file = sample_media_file(100_000_000);
        file.probe_json = Some(serde_json::json!({"streams":[{"codec_name":"h264"}]}));
        let mut input = PluginExecutionInput {
            protocol_version: 1,
            plugin_id: plugin.id.clone(),
            plugin_slug: plugin.slug.clone(),
            config: serde_json::json!({}),
            file: PluginFileContext::for_runtime(&file, plugin.runtime),
            working_path: "/media/Movie.mkv".into(),
            cache_dir: cache_dir.to_string_lossy().to_string(),
            variables: serde_json::Map::new(),
        };

        let (_tx, rx) = watch::channel(false);
        for (config, branch) in [
            (serde_json::json!({}), "pass"),
            (serde_json::json!({"codec":"hevc"}), "alt"),
        ] {
            input.config = config;
            let res = run_external_plugin(&plugin, &plugins_root, &input, None, &rx)
                .await
                .unwrap();
            assert!(res.ok, "{}", res.message);
            assert_eq!(res.branch, branch);
            assert_eq!(res.message, "checked");
        }
        for result in [
            r#"{processFile: true, preset: "-c copy"}"#,
            r#"{processFile: "false"}"#,
        ] {
            plugin.script_content =
                format!("exports.details=()=>({{Operation:'Filter'}}); exports.plugin=()=>({result});");
            let res = run_external_plugin(&plugin, &plugins_root, &input, None, &rx)
                .await
                .unwrap();
            assert!(!res.ok);
            assert_eq!(res.branch, "fail");
        }
    }

    #[tokio::test]
    async fn commonjs_details_and_failed_outputs_do_not_leave_files() -> Result<()> {
        if Command::new("node")
            .arg("--version")
            .output()
            .await
            .is_err()
        {
            return Ok(());
        }
        let dir = TempDir::new()?;
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        let mut plugin = PluginRecord {
                id: "p1".into(), slug: "invalid-output".into(), name:"Temporary test".into(),
                description:String::new(),runtime:PluginRuntime::FlowJs,
                script_content:r#"
                  exports.details = () => ({outputs:[{number:1}],inputs:[{name:'format', defaultValue:'mkv', required:true,inputUI:{options:['mkv','mp4']}}]});
                  exports.plugin = async args => {
                    args.deps.fs.writeFileSync(args.cacheDir + '/partial.mkv','data');
                    return {outputNumber: args.inputs.port};
                  }
                "#.into(),
                entrypoint: None,timeout_secs: 15,enabled:true,last_run_at:None,last_status:None,last_message:None,
                created_at:String::new(),updated_at:String::new(),
            };
        let mut input = PluginExecutionInput {
            protocol_version: 1,
            plugin_id: plugin.id.clone(),
            plugin_slug: plugin.slug.clone(),
            config: serde_json::json!({}),
            file: PluginFileContext::from(&sample_media_file(1024)),
            working_path: "/media/Movie.mkv".into(),
            cache_dir: cache_dir.to_string_lossy().into_owned(),
            variables: serde_json::Map::new(),
        };
        let (_tx, rx) = watch::channel(false);
        let result = run_hosted_plugin(
            &plugin,
            &plugins_root,
            &input,
            None,
            &rx,
            PluginHost {
                describe: true,
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(
            result.variables["metadata"]["inputs"][0]["defaultValue"],
            "mkv"
        );
        for (cfg, success) in [
            (serde_json::json!({"port":1}), true),
            (serde_json::json!({"port":2}), false),
            (serde_json::json!({"port":1,"format":"invalid"}), false),
            (serde_json::json!({}), false),
        ] {
            input.config = cfg;
            let res = run_external_plugin(&plugin, &plugins_root, &input, None, &rx).await?;
            assert_eq!(res.ok, success, "{}", res.message);
            assert!(std::fs::read_dir(&cache_dir)?.next().is_none());
        }
        plugin.runtime = PluginRuntime::Classic;
        plugin.script_content=r#"
              exports.details = () => ({ Operation:'Transcode' });
              exports.plugin = (file,lib,inputs,host) => {
                host.deps.fs.writeFileSync(host.workDir+'/partial.mkv','data');
                return {processFile:true,container:'.mp4', FFmpegMode:!inputs.hb, handBrakeMode:inputs.hb, preset:inputs.preset};
              };
            "#.into();
        for (hb, preset) in [
            (false, "-i outside.mkv"),
            (false, "-map 0 outside.mkv"),
            (true, "-Z 'Fast 1080p30' -o outside.mp4"),
        ] {
            input.config = serde_json::json!({"hb":hb,"preset":preset});
            let res = run_external_plugin(&plugin, &plugins_root, &input, None, &rx).await?;
            assert!(!res.ok);
            assert!(res.message.contains("Unsupported"), "{}", res.message);
            assert!(std::fs::read_dir(&cache_dir)?.next().is_none());
        }
        Ok(())
    }
}
