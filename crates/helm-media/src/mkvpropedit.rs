use std::path::Path;
use std::process::Stdio;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};

use crate::runner::{BuiltCommand, RunOutcome};
use crate::tracks::{normalize_language_code, TrackInventory};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MkvPropEditOptions {
    /// `"keep"` | `"delete"` | `"from_filename"` | `"custom"`
    pub segment_title_mode: String,
    pub custom_title: Option<String>,
    pub clear_track_titles: bool,
    pub strip_global_tags: bool,
    pub strip_all_tags: bool,
    pub add_track_statistics_tags: bool,
    pub delete_track_statistics_tags: bool,
    /// Optional ISO 639-1/2 code (e.g. `"eng"`) to set `flag-default=1` on the first matching
    /// audio track and `flag-default=0` on all other audio tracks.
    pub default_audio_language: Option<String>,
    /// `"keep"` | `"clear_all_default"` | `"forced_only"`
    pub default_subtitle_mode: String,
}

fn shell_quote(arg: &str) -> String {
    if arg.is_empty()
        || arg
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '\\' | '$' | '`' | ';' | '|' | '&'))
    {
        format!("'{}'", arg.replace('\'', "'\\''"))
    } else {
        arg.to_string()
    }
}

/// Build an `mkvpropedit` command for in-place Matroska header, title, tag, flag, and track
/// statistics updates without remuxing cluster data.
///
/// Returns `Ok(None)` when the requested options result in zero actions (clean no-op).
pub fn build_mkvpropedit_command(
    target_path: &Path,
    display_file_name: &str,
    options: &MkvPropEditOptions,
    inventory: Option<&TrackInventory>,
) -> Result<Option<BuiltCommand>> {
    if options.add_track_statistics_tags && options.delete_track_statistics_tags {
        return Err(anyhow!(
            "Cannot enable both addTrackStatisticsTags and deleteTrackStatisticsTags"
        ));
    }

    let mut action_args: Vec<String> = Vec::new();

    // 1. Segment title
    match options.segment_title_mode.trim().to_ascii_lowercase().as_str() {
        "delete" => {
            action_args.extend([
                "--edit".to_string(),
                "info".to_string(),
                "--delete".to_string(),
                "title".to_string(),
            ]);
        }
        "from_filename" => {
            let stem = Path::new(display_file_name)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("Could not derive title from filename '{display_file_name}'"))?;
            action_args.extend([
                "--edit".to_string(),
                "info".to_string(),
                "--set".to_string(),
                format!("title={stem}"),
            ]);
        }
        "custom" => {
            let title = options
                .custom_title
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("customTitle is required when segmentTitleMode is 'custom'"))?;
            action_args.extend([
                "--edit".to_string(),
                "info".to_string(),
                "--set".to_string(),
                format!("title={title}"),
            ]);
        }
        "" | "keep" => {}
        other => {
            return Err(anyhow!("Unsupported segmentTitleMode '{other}'"));
        }
    }

    // 2. Track title cleanup (using exact 1-based Matroska type-relative selectors)
    if options.clear_track_titles {
        if let Some(inv) = inventory {
            for idx in 1..=inv.video.len() {
                action_args.extend([
                    "--edit".to_string(),
                    format!("track:v{idx}"),
                    "--delete".to_string(),
                    "name".to_string(),
                ]);
            }
            for idx in 1..=inv.audio.len() {
                action_args.extend([
                    "--edit".to_string(),
                    format!("track:a{idx}"),
                    "--delete".to_string(),
                    "name".to_string(),
                ]);
            }
            for idx in 1..=inv.subtitles.len() {
                action_args.extend([
                    "--edit".to_string(),
                    format!("track:s{idx}"),
                    "--delete".to_string(),
                    "name".to_string(),
                ]);
            }
        }
    }

    // 3. Default audio language flag
    if let Some(raw_lang) = options
        .default_audio_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(inv) = inventory {
            let wanted = normalize_language_code(raw_lang);
            if let Some(match_pos) = inv
                .audio
                .iter()
                .position(|a| normalize_language_code(a.language.as_deref().unwrap_or("")) == wanted)
            {
                for (i, _a) in inv.audio.iter().enumerate() {
                    let flag = if i == match_pos { "1" } else { "0" };
                    action_args.extend([
                        "--edit".to_string(),
                        format!("track:a{}", i + 1),
                        "--set".to_string(),
                        format!("flag-default={flag}"),
                    ]);
                }
            }
        }
    }

    // 4. Default subtitle flag policy
    match options.default_subtitle_mode.trim().to_ascii_lowercase().as_str() {
        "clear_all_default" => {
            if let Some(inv) = inventory {
                for (i, _s) in inv.subtitles.iter().enumerate() {
                    action_args.extend([
                        "--edit".to_string(),
                        format!("track:s{}", i + 1),
                        "--set".to_string(),
                        "flag-default=0".to_string(),
                    ]);
                }
            }
        }
        "forced_only" => {
            if let Some(inv) = inventory {
                for (i, s) in inv.subtitles.iter().enumerate() {
                    let flag = if s.is_forced { "1" } else { "0" };
                    action_args.extend([
                        "--edit".to_string(),
                        format!("track:s{}", i + 1),
                        "--set".to_string(),
                        format!("flag-default={flag}"),
                    ]);
                }
            }
        }
        "" | "keep" => {}
        other => {
            return Err(anyhow!("Unsupported defaultSubtitleMode '{other}'"));
        }
    }

    // 5. XML tags & track statistics
    if options.strip_all_tags {
        action_args.extend(["--tags".to_string(), "all:".to_string()]);
    } else if options.strip_global_tags {
        action_args.extend(["--tags".to_string(), "global:".to_string()]);
    }

    if options.add_track_statistics_tags {
        action_args.push("--add-track-statistics-tags".to_string());
    } else if options.delete_track_statistics_tags {
        action_args.push("--delete-track-statistics-tags".to_string());
    }

    if action_args.is_empty() {
        return Ok(None);
    }

    let mut args = vec![
        "--flush-on-close".to_string(),
        target_path.to_string_lossy().to_string(),
    ];
    args.extend(action_args);

    let preview = format!(
        "mkvpropedit {}",
        args.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ")
    );

    Ok(Some(BuiltCommand {
        binary: "mkvpropedit".to_string(),
        args,
        preview,
        uses_gpu: false,
    }))
}

/// Execute a built `mkvpropedit` command with target-aware cancellation and log streaming.
///
/// - When `allow_cancel_kill` is `true` (isolated cache candidate), cancellation immediately
///   kills the child process so the caller can discard the partial candidate.
/// - When `allow_cancel_kill` is `false` (direct in-place edit on the original source file),
///   cancellation is checked before spawning, but once editing begins the child is allowed
///   to finish cleanly so Matroska headers/seek-tables are never left half-written.
/// - Per MKVToolNix documentation, exit code `0` indicates clean success and exit code `1`
///   indicates modifications completed with warnings; exit code `2` (or other codes) fails.
pub async fn run_mkvpropedit(
    built: &BuiltCommand,
    allow_cancel_kill: bool,
    log_tx: mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<RunOutcome> {
    if *cancel_rx.borrow() {
        return Err(anyhow!("Job cancelled before mkvpropedit start"));
    }

    let _ = log_tx.send(format!("[helm:mkvpropedit] $ {}", built.preview));

    let resolved_bin = crate::tools::resolve_tool_by_name(&built.binary);
    let mut child = Command::new(&resolved_bin)
        .args(&built.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(allow_cancel_kill)
        .spawn()
        .with_context(|| format!("failed to spawn {}", resolved_bin))?;
    let _tracked = crate::process_registry::track_child(child.id(), &resolved_bin, &built.preview);

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let out_tx = log_tx.clone();
    let out_task = tokio::spawn(async move {
        let mut lines = Vec::new();
        if let Some(out) = stdout {
            let mut reader = BufReader::new(out).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if !line.trim().is_empty() {
                    let _ = out_tx.send(format!("[mkvpropedit] {line}"));
                    lines.push(line);
                }
            }
        }
        lines
    });

    let err_tx = log_tx.clone();
    let err_task = tokio::spawn(async move {
        let mut lines = Vec::new();
        if let Some(err) = stderr {
            let mut reader = BufReader::new(err).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if !line.trim().is_empty() {
                    let _ = err_tx.send(format!("[mkvpropedit:err] {line}"));
                    lines.push(line);
                }
            }
        }
        lines
    });

    let status = if allow_cancel_kill {
        tokio::select! {
            st = child.wait() => st.context("wait on mkvpropedit")?,
            _ = async {
                while !*cancel_rx.borrow() {
                    if cancel_rx.changed().await.is_err() {
                        break;
                    }
                }
            } => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(anyhow!("Job cancelled during mkvpropedit"));
            }
        }
    } else {
        // Direct in-place edit on the original source file: never SIGKILL mid-write.
        // Wait for clean completion so headers/seekhead stay consistent; the caller
        // checks `cancel_rx` after reconciling post-edit metadata.
        let mut wait_fut = std::pin::pin!(child.wait());
        let mut logged_cancel_defer = false;
        loop {
            tokio::select! {
                st = &mut wait_fut => break st.context("wait on mkvpropedit")?,
                changed = cancel_rx.changed(), if !logged_cancel_defer => {
                    if changed.is_ok() && *cancel_rx.borrow() {
                        logged_cancel_defer = true;
                        let _ = log_tx.send(
                            "[helm:mkvpropedit] Cancellation requested during in-place edit; waiting for mkvpropedit to finish safely before stopping".to_string()
                        );
                    } else if changed.is_err() {
                        logged_cancel_defer = true;
                    }
                }
            }
        }
    };

    let out_lines = out_task.await.unwrap_or_default();
    let err_lines = err_task.await.unwrap_or_default();
    let code = status.code().unwrap_or(-1);

    // MKVToolNix exit codes: 0 = OK, 1 = warnings (edits still completed), 2 = error.
    if code != 0 && code != 1 {
        let detail = err_lines
            .into_iter()
            .chain(out_lines)
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" | ");
        return Err(anyhow!("mkvpropedit exited with code {code}: {detail}"));
    }

    if code == 1 {
        let _ = log_tx.send(
            "[helm:mkvpropedit] Completed with warnings (exit code 1); verifying updated MKV"
                .to_string(),
        );
    }

    Ok(RunOutcome {
        command_preview: built.preview.clone(),
        exit_code: code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::probe_file;
    use crate::tracks::parse_track_inventory;
    use tempfile::TempDir;

    #[tokio::test]
    async fn mkvpropedit_edits_headers_flags_and_stats_in_place_without_remux() {
        let dir = TempDir::new().unwrap();
        let mkv = dir.path().join("Movie.2026.mkv");

        // Create a synthetic MKV with segment title, track title, 2 audio tracks (jpn default, eng non-default)
        let status = Command::new("ffmpeg")
            .args([
                "-v", "error", "-y",
                "-f", "lavfi", "-i", "color=c=blue:s=160x90:d=1",
                "-f", "lavfi", "-i", "sine=frequency=440:duration=1",
                "-f", "lavfi", "-i", "sine=frequency=880:duration=1",
                "-map", "0:v:0", "-map", "1:a:0", "-map", "2:a:0",
                "-c:v", "libx264", "-preset", "ultrafast",
                "-c:a", "aac",
                "-metadata", "title=Ugly.Release.Group.Title",
                "-metadata:s:v:0", "title=Encoded By Someone",
                "-metadata:s:a:0", "language=jpn",
                "-metadata:s:a:0", "title=Japanese Track",
                "-disposition:a:0", "default",
                "-metadata:s:a:1", "language=eng",
                "-metadata:s:a:1", "title=English Track",
                "-disposition:a:1", "0",
            ])
            .arg(&mkv)
            .status()
            .await
            .unwrap();
        assert!(status.success(), "ffmpeg synthetic mkv failed");

        let before = probe_file(&mkv).await.unwrap();
        let inv = parse_track_inventory(&before.raw_json);
        assert_eq!(inv.audio.len(), 2);

        let opts = MkvPropEditOptions {
            segment_title_mode: "delete".into(),
            custom_title: None,
            clear_track_titles: true,
            strip_global_tags: false,
            strip_all_tags: false,
            add_track_statistics_tags: true,
            delete_track_statistics_tags: false,
            default_audio_language: Some("en".into()), // ISO 639-1 normalized -> eng
            default_subtitle_mode: "keep".into(),
        };

        let built = build_mkvpropedit_command(&mkv, "Movie.2026.mkv", &opts, Some(&inv))
            .unwrap()
            .expect("expected mkvpropedit command");
        assert!(built.args.iter().any(|a| a == "--flush-on-close"));
        assert!(built.args.iter().any(|a| a == "--add-track-statistics-tags"));

        let (ltx, _lrx) = mpsc::unbounded_channel();
        let (_ctx, crx) = watch::channel(false);
        run_mkvpropedit(&built, true, ltx, crx).await.unwrap();

        let after = probe_file(&mkv).await.unwrap();
        // Segment title deleted
        let seg_title = after
            .raw_json
            .get("format")
            .and_then(|f| f.get("tags"))
            .and_then(|t| t.get("title"));
        assert!(seg_title.is_none(), "expected segment title deleted, got {seg_title:?}");

        // Track titles deleted & English audio became default while Japanese lost default
        let inv_after = parse_track_inventory(&after.raw_json);
        assert!(inv_after.video[0].title.is_none());
        assert!(inv_after.audio[0].title.is_none());
        assert!(inv_after.audio[1].title.is_none());
        assert!(!inv_after.audio[0].is_default, "jpn should no longer be default");
        assert!(inv_after.audio[1].is_default, "eng should now be default");

        // Track statistics tags written by mkvpropedit (BPS tag on video stream)
        let details = crate::probe::inspect_video_metadata(Some(&after.raw_json));
        assert!(
            details.video_bitrate_bps.is_some(),
            "expected BPS track statistics tag to populate video_bitrate_bps"
        );
    }
}
