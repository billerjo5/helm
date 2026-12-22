use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, ensure, Context, Result};
use helm_core::{MediaEngine, NodeCapabilities, TranscodeProfile};
use helm_media::subtitles::{PendingSubtitle, PendingSubtitles, MAX_SRT_BYTES};
use helm_media::{
    build_handbrake_command_with_preset_file, build_mkvpropedit_command, parse_language_list,
    run_transcode, verify_output_file, verify_preservation, BuiltCommand, MediaProbeSummary,
    MkvPropEditOptions, RunProgress, VerifiedOutput,
};
use serde_json::Value;
use tokio::fs;
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::flow_conditions::{
    lookup_json_path, normalize_language_name_or_code, value_as_comparable_string,
};
use crate::flow_ffmpeg::parse_raw_streams;

// ── Live Size Band Guard (Upper + Lower Bounds on FFmpeg & HandBrake) ────────

#[derive(Debug, Clone)]
pub struct LiveSizeBandGuard {
    pub output_path: PathBuf,
    pub source_size_bytes: i64,
    /// Upper bound (% of source size). 0 disables upper bound.
    pub max_ratio_pct: f64,
    /// Lower bound (% of source size). 0 disables lower bound.
    pub min_ratio_pct: f64,
    /// Grace period (% of encode progress) before projected upper/lower checks activate.
    pub min_progress_pct: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SizeBandBreachKind {
    ActualAboveMax,
    ProjectedAboveMax,
    ProjectedBelowMin,
}

#[derive(Debug, Clone)]
pub struct LiveSizeBandExceeded {
    pub kind: SizeBandBreachKind,
    pub actual_bytes: u64,
    pub projected_bytes: u64,
    pub source_size_bytes: i64,
    pub max_ratio_pct: f64,
    pub min_ratio_pct: f64,
    pub progress_pct: f64,
}

impl std::fmt::Display for LiveSizeBandExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            SizeBandBreachKind::ActualAboveMax => write!(
                f,
                "Live output-size upper bound exceeded at {:.1}% progress: actual {} bytes > {:.1}% of {} byte source",
                self.progress_pct, self.actual_bytes, self.max_ratio_pct, self.source_size_bytes
            ),
            SizeBandBreachKind::ProjectedAboveMax => write!(
                f,
                "Live output-size projected upper bound exceeded at {:.1}% progress: projected {} bytes (actual {}) > {:.1}% of {} byte source",
                self.progress_pct, self.projected_bytes, self.actual_bytes, self.max_ratio_pct, self.source_size_bytes
            ),
            SizeBandBreachKind::ProjectedBelowMin => write!(
                f,
                "Live output-size projected lower bound breached at {:.1}% progress: projected {} bytes (actual {}) < {:.1}% of {} byte source",
                self.progress_pct, self.projected_bytes, self.actual_bytes, self.min_ratio_pct, self.source_size_bytes
            ),
        }
    }
}

impl std::error::Error for LiveSizeBandExceeded {}

pub fn is_live_size_band_exceeded(err: &anyhow::Error) -> bool {
    err.downcast_ref::<LiveSizeBandExceeded>().is_some()
}

pub fn evaluate_size_band_guard(
    guard: &LiveSizeBandGuard,
    actual_bytes: u64,
    progress_pct: f64,
) -> Option<LiveSizeBandExceeded> {
    if guard.source_size_bytes <= 0 {
        return None;
    }
    let has_max = guard.max_ratio_pct.is_finite() && guard.max_ratio_pct > 0.0;
    let has_min = guard.min_ratio_pct.is_finite() && guard.min_ratio_pct > 0.0;
    if !has_max && !has_min {
        return None;
    }

    let max_bytes = (guard.source_size_bytes as f64) * (guard.max_ratio_pct / 100.0);
    let min_bytes = (guard.source_size_bytes as f64) * (guard.min_ratio_pct / 100.0);

    // Hard ceiling check triggers immediately even before grace period
    if has_max && (actual_bytes as f64) > max_bytes {
        return Some(LiveSizeBandExceeded {
            kind: SizeBandBreachKind::ActualAboveMax,
            actual_bytes,
            projected_bytes: actual_bytes,
            source_size_bytes: guard.source_size_bytes,
            max_ratio_pct: guard.max_ratio_pct,
            min_ratio_pct: guard.min_ratio_pct,
            progress_pct,
        });
    }

    let grace_pct = guard.min_progress_pct.clamp(1.0, 95.0);
    if progress_pct >= grace_pct && progress_pct < 100.0 {
        let projected = (actual_bytes as f64) / (progress_pct / 100.0);
        if has_max && projected > max_bytes {
            return Some(LiveSizeBandExceeded {
                kind: SizeBandBreachKind::ProjectedAboveMax,
                actual_bytes,
                projected_bytes: projected.round() as u64,
                source_size_bytes: guard.source_size_bytes,
                max_ratio_pct: guard.max_ratio_pct,
                min_ratio_pct: guard.min_ratio_pct,
                progress_pct,
            });
        }
        if has_min && projected < min_bytes {
            return Some(LiveSizeBandExceeded {
                kind: SizeBandBreachKind::ProjectedBelowMin,
                actual_bytes,
                projected_bytes: projected.round() as u64,
                source_size_bytes: guard.source_size_bytes,
                max_ratio_pct: guard.max_ratio_pct,
                min_ratio_pct: guard.min_ratio_pct,
                progress_pct,
            });
        }
    }

    None
}

/// Run FFmpeg or HandBrakeCLI while monitoring live output file size against both upper and lower
/// bounds, cancelling the child process cleanly if a breach occurs.
pub async fn run_transcode_with_size_band(
    cmd: &BuiltCommand,
    engine: MediaEngine,
    duration_secs: Option<f64>,
    size_guard: Option<LiveSizeBandGuard>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<helm_media::RunOutcome> {
    let Some(guard) = size_guard else {
        return run_transcode(cmd, engine, duration_secs, progress_tx, log_tx, cancel_rx).await;
    };

    let (proxy_ptx, mut proxy_prx) = mpsc::unbounded_channel::<RunProgress>();
    let (child_cancel_tx, child_cancel_rx) = watch::channel(*cancel_rx.borrow());
    let breach_slot: Arc<Mutex<Option<LiveSizeBandExceeded>>> = Arc::new(Mutex::new(None));

    // Forward parent cancellations to child cancel channel
    let mut parent_rx = cancel_rx.clone();
    let cancel_fwd_tx = child_cancel_tx.clone();
    let fwd_task = tokio::spawn(async move {
        while parent_rx.changed().await.is_ok() {
            if *parent_rx.borrow() {
                let _ = cancel_fwd_tx.send(true);
                break;
            }
        }
    });

    // Monitor progress events and evaluate output size band
    let breach_monitor = Arc::clone(&breach_slot);
    let guard_cancel_tx = child_cancel_tx.clone();
    let log_mon = log_tx.clone();
    let mon_task = tokio::spawn(async move {
        while let Some(prog) = proxy_prx.recv().await {
            let _ = progress_tx.send(prog.clone());
            if let Ok(meta) = fs::metadata(&guard.output_path).await {
                if let Some(breach) =
                    evaluate_size_band_guard(&guard, meta.len(), prog.progress_pct)
                {
                    let _ = log_mon.send(format!("[helm:guard] {breach}"));
                    if let Ok(mut slot) = breach_monitor.lock() {
                        *slot = Some(breach);
                    }
                    let _ = guard_cancel_tx.send(true);
                    break;
                }
            }
        }
    });

    let run_res = run_transcode(
        cmd,
        engine,
        duration_secs,
        proxy_ptx,
        log_tx,
        child_cancel_rx,
    )
    .await;

    fwd_task.abort();
    let _ = mon_task.await;

    if let Ok(mut slot) = breach_slot.lock() {
        if let Some(breach) = slot.take() {
            return Err(anyhow::Error::new(breach));
        }
    }

    run_res
}

// ── HandBrake Custom Args & Inline JSON Preset Support ───────────────────────

pub(crate) fn validate_and_tokenize_handbrake_args<F>(
    raw: &str,
    mut render_fn: F,
) -> Result<Vec<String>>
where
    F: FnMut(&str) -> String,
{
    let mut out = Vec::new();
    for tok in raw.split_whitespace() {
        if matches!(tok, "-i" | "--input" | "-o" | "--output") {
            return Err(anyhow!(
                "HandBrake custom arguments do not permit overriding '{tok}'"
            ));
        }
        let rendered = if tok.contains("{{") {
            let v = render_fn(tok);
            if v.contains('\0') {
                return Err(anyhow!("Interpolated HandBrake arg contains NUL byte"));
            }
            if !tok.starts_with('-') && v.trim_start().starts_with('-') {
                return Err(anyhow!(
                    "Interpolated variable value '{v}' cannot introduce a new HandBrake flag"
                ));
            }
            v
        } else {
            tok.to_string()
        };
        if !rendered.is_empty() {
            out.push(rendered);
        }
    }
    Ok(out)
}

pub(crate) async fn build_handbrake_command_extended(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
    caps: &NodeCapabilities,
    preset_json: Option<&str>,
    cache_dir: &Path,
    created_cache_files: &mut Vec<PathBuf>,
) -> Result<BuiltCommand> {
    let mut prof = profile.clone();
    let mut path = None;
    if let Some(raw_json) = preset_json.map(str::trim).filter(|s| !s.is_empty()) {
        let name =
            helm_core::validate_handbrake_preset_json(raw_json).map_err(anyhow::Error::msg)?;
        if prof
            .handbrake_preset
            .as_deref()
            .is_none_or(|p| p.trim().is_empty() || p == "Fast 1080p30")
        {
            prof.handbrake_preset = name;
        }
        prof.handbrake_preset_json = Some(raw_json.to_string());
        let preset_path =
            cache_dir.join(format!("helm-hb-preset-{}.json", Uuid::new_v4().simple()));
        let mut preset = fs::File::create_new(&preset_path).await?;
        created_cache_files.push(preset_path.clone());
        use tokio::io::AsyncWriteExt;
        preset.write_all(raw_json.as_bytes()).await?;
        preset.flush().await?;
        path = Some(preset_path);
    }
    build_handbrake_command_with_preset_file(input, output, &prof, caps, path.as_deref())
}

// ── MKVPropEdit Chapter XML Support ──────────────────────────────────────────

pub(crate) async fn build_mkvpropedit_command_with_chapters(
    target: &Path,
    display_file_name: &str,
    opts: &MkvPropEditOptions,
    inventory: Option<&helm_media::TrackInventory>,
    chapters_xml: Option<&str>,
    delete_chapters: bool,
    cache_dir: &Path,
    created_cache_files: &mut Vec<PathBuf>,
) -> Result<Option<(BuiltCommand, Vec<String>)>> {
    let mut notes = Vec::new();
    let has_chapter_op = delete_chapters || chapters_xml.is_some_and(|s| !s.trim().is_empty());

    let mut built = match build_mkvpropedit_command(target, display_file_name, opts, inventory)? {
        Some(cmd) => cmd,
        None => {
            if !has_chapter_op {
                return Ok(None);
            }
            BuiltCommand {
                binary: "mkvpropedit".into(),
                args: vec![target.to_string_lossy().to_string()],
                preview: String::new(),
                uses_gpu: false,
            }
        }
    };

    if delete_chapters {
        built.args.extend(["--chapters".into(), String::new()]);
        notes.push("Deleting Matroska chapters".into());
    } else if let Some(xml) = chapters_xml.map(str::trim).filter(|s| !s.is_empty()) {
        ensure!(
            xml.starts_with('<'),
            "MKVPropEdit chaptersXml must be valid XML starting with '<'"
        );
        let xml_path = cache_dir.join(format!("helm-chapters-{}.xml", Uuid::new_v4().simple()));
        fs::write(&xml_path, xml)
            .await
            .with_context(|| format!("failed writing chapters XML to {}", xml_path.display()))?;
        created_cache_files.push(xml_path.clone());
        built
            .args
            .extend(["--chapters".into(), xml_path.to_string_lossy().to_string()]);
        notes.push("Replacing Matroska chapters from XML".into());
    }

    built.preview = format!("mkvpropedit {}", built.args.join(" "));
    Ok(Some((built, notes)))
}

// ── Subtitle Sidecar Extraction (SRT) ────────────────────────────────────────

#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct ExtractedSidecarsResult {
    pub subtitles: PendingSubtitles,
    pub extracted_count: usize,
    pub skipped_bitmap_count: usize,
    pub new_working_output: Option<(PathBuf, VerifiedOutput)>,
}

fn verify_sidecar_remux(
    input: &MediaProbeSummary,
    output: &MediaProbeSummary,
    removed: usize,
    added: usize,
) -> Result<()> {
    // Probe codec summaries deduplicate codecs, so count actual streams instead.
    let before = helm_media::parse_track_inventory(&input.raw_json);
    let after = helm_media::parse_track_inventory(&output.raw_json);

    ensure!(
        before.audio.len() == after.audio.len()
            && before
                .audio
                .iter()
                .zip(&after.audio)
                .all(|(a, b)| a.codec == b.codec
                    && a.normalized_language() == b.normalized_language())
            && before.subtitles.len() + added == after.subtitles.len() + removed,
        "Unexpected track loss during subtitle remux"
    );
    Ok(())
}

pub(crate) async fn extract_subtitles_to_srt(
    working_path: &Path,
    source_path: &Path,
    input_probe: &MediaProbeSummary,
    languages_raw: &str,
    remove_embedded: bool,
    overwrite_existing: bool,
    fail_on_bitmap: bool,
    pending: &PendingSubtitles,
    cache_dir: &Path,
    created_cache_files: &mut Vec<PathBuf>,
    log_tx: &mpsc::UnboundedSender<String>,
) -> Result<ExtractedSidecarsResult> {
    let streams = parse_raw_streams(&input_probe.raw_json);
    let wanted_langs = parse_language_list(languages_raw);

    let mut targets = Vec::new();
    let mut skipped_bitmap_count = 0usize;

    for s in streams.iter().filter(|s| s.codec_type == "subtitle") {
        let lang = s.normalized_language();
        if !wanted_langs.is_empty() && !wanted_langs.contains(&lang) {
            continue;
        }
        if s.is_image_sub {
            if fail_on_bitmap {
                return Err(anyhow!(
                    "Cannot export bitmap subtitle stream 0:{} ({}) to SRT",
                    s.index,
                    s.codec_name
                ));
            }
            skipped_bitmap_count += 1;
            let _ = log_tx.send(format!(
                "[helm:subs] Skipping bitmap subtitle stream 0:{} ({}) during SRT extraction",
                s.index, s.codec_name
            ));
            continue;
        }
        targets.push(s.clone());
    }

    if targets.is_empty() {
        return Ok(ExtractedSidecarsResult {
            subtitles: pending.clone(),
            extracted_count: 0,
            skipped_bitmap_count,
            new_working_output: None,
        });
    }

    let out_dir = source_path.parent()
        .ok_or_else(|| anyhow!("Cannot resolve output directory for subtitle sidecars"))?;
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Invalid source filename stem for subtitle sidecars"))?;

    let mut subtitles = pending.clone();
    let mut used_names: HashSet<String> = HashSet::new();
    let mut extracted_indices: HashSet<usize> = HashSet::new();

    for (ord, s) in targets.iter().enumerate() {
        let lang = s.normalized_language();
        ensure!(
            lang.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'),
            "Invalid sidecar language"
        );
        let forced_tag = if s.is_forced { ".forced" } else { "" };
        let base = format!("{stem}.{lang}{forced_tag}");
        let mut candidate_name = format!("{base}.srt");
        if used_names.contains(&candidate_name) {
            candidate_name = format!("{base}.{}.srt", ord + 1);
        }
        used_names.insert(candidate_name.clone());

        let dest = out_dir.join(&candidate_name);
        let previous = subtitles.files.iter().position(|sub| sub.name == candidate_name);
        let mut sub = match previous {
            Some(index) if overwrite_existing => subtitles.files.remove(index),
            Some(_) => continue,
            None => {
                let target = dest.clone();
                let captured = tokio::task::spawn_blocking(move ||
                    PendingSubtitle::capture(&target, overwrite_existing)).await??;
                let Some(sub) = captured else {
                    let _ = log_tx.send(format!(
                        "[helm:subs] Keeping existing sidecar and embedded subtitle at {}",
                        dest.display()
                    ));
                    continue;
                };
                sub
            }
        };
        // FFmpeg writes only to an anonymous scratch file. A failed extraction or
        // remux drops this entire batch without touching the library.
        let temp = tempfile::tempfile_in(cache_dir)?;
        let output = Command::new("ffmpeg")
            .args([
                "-y",
                "-hide_banner",
                "-nostdin",
                "-i",
                &working_path.to_string_lossy(),
                "-map",
                &format!("0:{}", s.index),
                "-c:s",
                "srt",
                "-f",
                "srt",
                "pipe:1",
            ])
            .stdout(temp.try_clone()?)
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?
            .wait_with_output()
            .await
            .context("failed spawning ffmpeg for subtitle extraction")?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(anyhow!(
                "FFmpeg failed extracting subtitle 0:{} to {}: {}",
                s.index,
                dest.display(),
                stderr.lines().last().unwrap_or("unknown error")
            ));
        }

        let len = temp.metadata()?.len();
        let prior_bytes: u64 = subtitles.files.iter().map(|s| s.text.len() as u64).sum();
        ensure!(len > 0, "Subtitle extraction produced an empty sidecar");
        ensure!(len <= MAX_SRT_BYTES.saturating_sub(prior_bytes), "Extracted subtitles exceed 16 MiB per file");
        let mut reader = tokio::fs::File::from_std(temp);
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        reader.rewind().await?;
        sub.text.clear();
        reader.read_to_string(&mut sub.text).await?;
        ensure!(sub.text.len() as u64 == len, "Subtitle extraction changed during read");
        subtitles.files.push(sub);
        let _ = log_tx.send(format!(
            "[helm:subs] Prepared subtitle stream 0:{} ({lang}) for {}",
            s.index, dest.display()
        ));
        extracted_indices.insert(s.index);
    }

    let mut new_working_output = None;
    if remove_embedded && !extracted_indices.is_empty() {
        let ext = working_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mkv")
            .to_ascii_lowercase();
        let remux_path = cache_dir.join(format!("helm-substrip-{}.{ext}", Uuid::new_v4().simple()));
        created_cache_files.push(remux_path.clone());

        let mut args = vec![
            "-y".to_string(),
            "-hide_banner".to_string(),
            "-nostdin".to_string(),
            "-i".to_string(),
            working_path.to_string_lossy().to_string(),
        ];
        for s in &streams {
            if extracted_indices.contains(&s.index) {
                continue;
            }
            args.extend(["-map".into(), format!("0:{}", s.index)]);
        }
        args.extend(["-c".into(), "copy".into()]);
        if ext == "mp4" || ext == "mov" {
            args.extend(["-movflags".into(), "+faststart".into()]);
        }
        args.push(remux_path.to_string_lossy().to_string());

        let out = Command::new("ffmpeg")
            .args(&args)
            .output()
            .await
            .context("failed spawning ffmpeg to remove extracted embedded subtitles")?;
        if !out.status.success() {
            let _ = fs::remove_file(&remux_path).await;
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(anyhow!(
                "FFmpeg failed removing extracted subtitles: {}",
                stderr.lines().last().unwrap_or("unknown error")
            ));
        }

        let mut dummy = TranscodeProfile::default();
        dummy.target_container = ext.clone();
        dummy.reject_if_larger = false;
        let orig_size = fs::metadata(working_path)
            .await
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        let verified =
            verify_output_file(&remux_path, orig_size, input_probe.duration_secs, &dummy).await?;
        verify_preservation(input_probe, &verified.probe, false, false)?;
        verify_sidecar_remux(input_probe, &verified.probe, extracted_indices.len(), 0)?;
        new_working_output = Some((remux_path, verified));
    }

    Ok(ExtractedSidecarsResult {
        subtitles,
        extracted_count: extracted_indices.len(),
        skipped_bitmap_count,
        new_working_output,
    })
}

// ── Subtitle Sidecar Import ──────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub(crate) struct DiscoveredSidecar {
    pub path: PathBuf,
    pub language: String,
    pub forced: bool,
    pub sdh: bool,
}

pub(crate) fn discover_matching_sidecars(
    source_path: &Path,
    dir_override: Option<&Path>,
    wanted_langs: &[String],
) -> Result<Vec<DiscoveredSidecar>> {
    let dir = dir_override
        .map(Path::to_path_buf)
        .or_else(|| source_path.parent().map(Path::to_path_buf))
        .ok_or_else(|| anyhow!("Cannot determine directory for subtitle sidecar import"))?;
    let stem = source_path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Invalid source filename stem"))?;

    let mut found = Vec::new();
    let entries = match std::fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return Ok(found),
    };

    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type()?.is_file() {
            continue;
        }
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !matches!(ext.as_str(), "srt" | "ass" | "ssa" | "vtt") {
            continue;
        }
        let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let without_ext = &fname[..fname.len().saturating_sub(ext.len() + 1)];
        let suffix = if without_ext == stem {
            ""
        } else if let Some(rest) = without_ext.strip_prefix(&format!("{stem}.")) {
            rest
        } else {
            continue;
        };

        let mut lang = "und".to_string();
        let mut forced = false;
        let mut sdh = false;
        for part in suffix.split('.').filter(|p| !p.is_empty()) {
            let pl = part.to_ascii_lowercase();
            match pl.as_str() {
                "forced" => forced = true,
                "sdh" | "hi" | "cc" => sdh = true,
                "default" => {}
                other => {
                    if other.chars().all(|c| c.is_ascii_alphabetic())
                        && (other.len() == 2 || other.len() == 3 || other.len() >= 4)
                    {
                        let norm = normalize_language_name_or_code(other);
                        if norm.len() == 3 && norm != "und" {
                            lang = norm;
                        }
                    }
                }
            }
        }

        if !wanted_langs.is_empty() && !wanted_langs.contains(&lang) {
            continue;
        }
        found.push(DiscoveredSidecar {
            path,
            language: lang,
            forced,
            sdh,
        });
    }

    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

pub(crate) async fn import_subtitle_sidecars(
    working_path: &Path,
    source_path: &Path,
    input_probe: &MediaProbeSummary,
    languages_raw: &str,
    skip_duplicate_language: bool,
    target_container_cfg: &str,
    pending: &PendingSubtitles,
    cache_dir: &Path,
    created_cache_files: &mut Vec<PathBuf>,
    log_tx: &mpsc::UnboundedSender<String>,
) -> Result<Option<(PathBuf, String, VerifiedOutput, usize)>> {
    let wanted_langs = parse_language_list(languages_raw);
    let mut sidecars = discover_matching_sidecars(source_path, None, &wanted_langs)?;
    // Later import blocks see pending exports, including replacements, without
    // making them visible in the source directory.
    let _overlay = if !pending.is_empty() {
        let dir = tempfile::tempdir_in(cache_dir)?;
        for sub in &pending.files {
            sidecars.retain(|sc| sc.path.file_name() != Some(sub.name.as_ref()));
            fs::write(dir.path().join(&sub.name), &sub.text).await?;
        }
        sidecars.extend(discover_matching_sidecars(source_path, Some(dir.path()), &wanted_langs)?);
        sidecars.sort_by(|a,b| a.path.file_name().cmp(&b.path.file_name()));
        Some(dir)
    } else { None };
    if sidecars.is_empty() {
        return Ok(None);
    }

    let streams = parse_raw_streams(&input_probe.raw_json);
    let existing_subs: Vec<_> = streams
        .iter()
        .filter(|s| s.codec_type == "subtitle")
        .collect();

    if skip_duplicate_language {
        let existing_keys: HashSet<(String, bool)> = existing_subs
            .iter()
            .map(|s| (s.normalized_language(), s.is_forced))
            .collect();
        sidecars.retain(|sc| !existing_keys.contains(&(sc.language.clone(), sc.forced)));
    }
    if sidecars.is_empty() {
        return Ok(None);
    }

    let src_ext = working_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("mkv")
        .to_ascii_lowercase();
    let out_ext = match target_container_cfg.trim().to_ascii_lowercase().as_str() {
        "" | "keep" | "original" => src_ext.clone(),
        other => other.trim_start_matches('.').to_string(),
    };
    let out_path = cache_dir.join(format!(
        "helm-subimport-{}.{out_ext}",
        Uuid::new_v4().simple()
    ));
    created_cache_files.push(out_path.clone());

    let mut args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-nostdin".to_string(),
        "-i".to_string(),
        working_path.to_string_lossy().to_string(),
    ];
    for sc in &sidecars {
        args.extend(["-i".into(), sc.path.to_string_lossy().to_string()]);
    }

    // Map all existing streams from input 0
    for s in &streams {
        if out_ext != "mkv" && (s.codec_type == "attachment" || s.codec_type == "data") {
            return Err(anyhow!(
                "Cannot preserve {} stream 0:{} when importing subtitles into '{out_ext}'; choose MKV",
                s.codec_type,
                s.index
            ));
        }
        args.extend(["-map".into(), format!("0:{}", s.index)]);
    }
    // Map each sidecar
    for idx in 0..sidecars.len() {
        args.extend(["-map".into(), format!("{}:0", idx + 1)]);
    }

    args.extend(["-c:v".into(), "copy".into(), "-c:a".into(), "copy".into()]);
    if out_ext == "mkv" {
        args.extend(["-c:t".into(), "copy".into()]);
    }

    // Existing subtitle codecs
    for (i, s) in existing_subs.iter().enumerate() {
        if out_ext == "mp4" || out_ext == "mov" {
            ensure!(
                !s.is_image_sub,
                "Cannot preserve bitmap subtitle 0:{} when importing sidecars into '{out_ext}'",
                s.index
            );
            args.extend([format!("-c:s:{i}"), "mov_text".into()]);
        } else {
            args.extend([format!("-c:s:{i}"), "copy".into()]);
        }
    }

    // Imported sidecar codecs, languages, and dispositions
    let base_s = existing_subs.len();
    for (offset, sc) in sidecars.iter().enumerate() {
        let s_idx = base_s + offset;
        let codec = if out_ext == "mp4" || out_ext == "mov" {
            "mov_text"
        } else {
            "srt"
        };
        args.extend([format!("-c:s:{s_idx}"), codec.into()]);
        args.extend([
            format!("-metadata:s:s:{s_idx}"),
            format!("language={}", sc.language),
        ]);
        let mut disps = Vec::new();
        if sc.forced {
            disps.push("forced");
        }
        if sc.sdh {
            disps.push("hearing_impaired");
        }
        if !disps.is_empty() {
            args.extend([format!("-disposition:s:{s_idx}"), disps.join("+")]);
        }
        let _ = log_tx.send(format!(
            "[helm:subs] Importing sidecar {} (lang={}, forced={}, sdh={})",
            sc.path.display(),
            sc.language,
            sc.forced,
            sc.sdh
        ));
    }

    if out_ext == "mp4" || out_ext == "mov" {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }
    args.push(out_path.to_string_lossy().to_string());

    let out = Command::new("ffmpeg")
        .args(&args)
        .output()
        .await
        .context("failed spawning ffmpeg for subtitle import")?;
    if !out.status.success() {
        let _ = fs::remove_file(&out_path).await;
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(anyhow!(
            "FFmpeg failed importing subtitle sidecars: {}",
            stderr.lines().last().unwrap_or("unknown error")
        ));
    }

    let mut dummy = TranscodeProfile::default();
    dummy.target_container = out_ext.clone();
    dummy.reject_if_larger = false;
    let orig_size = fs::metadata(working_path)
        .await
        .map(|m| m.len() as i64)
        .unwrap_or(0);
    let verified =
        verify_output_file(&out_path, orig_size, input_probe.duration_secs, &dummy).await?;
    verify_preservation(input_probe, &verified.probe, false, false)?;

    verify_sidecar_remux(input_probe, &verified.probe, 0, sidecars.len())?;
    Ok(Some((out_path, out_ext, verified, sidecars.len())))
}

// ── External Metadata Original-Language Resolver ─────────────────────────────

pub(crate) async fn lookup_original_language(
    url: &str,
    api_key_header: &str,
    api_key: &str,
    json_path: &str,
    fallback_language: &str,
    timeout_secs: u64,
) -> Result<String> {
    let trimmed_url = url.trim();
    ensure!(
        trimmed_url.starts_with("http://") || trimmed_url.starts_with("https://"),
        "Metadata lookup URL must start with http:// or https://"
    );

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(timeout_secs.clamp(1, 60)))
        .build()?;
    let mut req = client.get(trimmed_url);
    if !api_key.trim().is_empty() {
        let hdr = if api_key_header.trim().is_empty() {
            "X-Api-Key"
        } else {
            api_key_header.trim()
        };
        req = req.header(hdr, api_key.trim());
    }

    let mut resp = req
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("metadata lookup request failed")?;
    ensure!(
        resp.status().is_success(),
        "Metadata lookup returned HTTP {}",
        resp.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(reqwest::Error::without_url)? {
        ensure!(
            bytes.len() + chunk.len() <= 4 * 1024 * 1024,
            "Metadata response exceeds 4 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let body: Value =
        serde_json::from_slice(&bytes).context("metadata lookup response was not valid JSON")?;

    let item = if let Some(arr) = body.as_array() {
        arr.first().unwrap_or(&body)
    } else {
        &body
    };

    let candidate_paths: Vec<&str> = if !json_path.trim().is_empty() {
        vec![json_path.trim()]
    } else {
        vec![
            "originalLanguage.name",
            "originalLanguage.code",
            "originalLanguage",
            "original_language",
            "language.name",
            "language",
        ]
    };

    for path in candidate_paths {
        if let Some(val) = lookup_json_path(item, path) {
            let text = value_as_comparable_string(val);
            let norm = normalize_language_name_or_code(&text);
            if !norm.is_empty() && norm != "und" {
                return Ok(norm);
            }
        }
    }

    let fb = normalize_language_name_or_code(fallback_language);
    if !fb.is_empty() {
        return Ok(fb);
    }
    Err(anyhow!(
        "Metadata lookup response did not contain a recognizable original language"
    ))
}
