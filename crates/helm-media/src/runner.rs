use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use helm_core::{HealthCheckMode, HwAccelPreference, MediaEngine, NodeCapabilities, TranscodeProfile};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, watch};

use crate::probe::probe_file;
use crate::tracks::{
    append_track_and_metadata_ffmpeg_args, resolve_track_mapping, TrackInventory,
    TrackProcessingPlan,
};

#[derive(Debug, Clone)]
pub struct RunProgress {
    pub written_bytes: Option<u64>,
    pub progress_pct: f64,
    pub fps: f64,
    pub speed: f64,
    pub eta_secs: Option<f64>,
    pub step: String,
}

#[derive(Debug, Clone)]
pub struct BuiltCommand {
    pub binary: String,
    pub args: Vec<String>,
    pub preview: String,
    pub uses_gpu: bool,
}

#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub command_preview: String,
    pub exit_code: i32,
}

/// Select the best available FFmpeg video encoder for a target codec + hardware preference.
pub fn resolve_ffmpeg_video_encoder(
    target_codec: &str,
    hw_pref: HwAccelPreference,
    caps: &NodeCapabilities,
) -> (String, bool) {
    let codec = target_codec.to_lowercase();
    if codec == "copy" {
        return ("copy".to_string(), false);
    }

    let normalized = match codec.as_str() {
        "h265" | "hevc" | "x265" => "hevc",
        "av1" => "av1",
        _ => "h264",
    };

    let hw_candidates: Vec<&str> = match hw_pref {
        HwAccelPreference::Cpu => vec![],
        HwAccelPreference::Nvenc => vec!["nvenc"],
        HwAccelPreference::Vaapi => vec!["vaapi"],
        HwAccelPreference::Qsv => vec!["qsv"],
        HwAccelPreference::Amf => vec!["amf"],
        HwAccelPreference::Videotoolbox => vec!["videotoolbox"],
        HwAccelPreference::Auto => vec!["nvenc", "vaapi", "qsv", "amf", "videotoolbox"],
    };

    for backend in hw_candidates {
        let candidate = format!("{normalized}_{backend}");
        if caps.hw_encoders.iter().any(|e| e == &candidate) {
            return (candidate, true);
        }
    }

    let sw = match normalized {
        "hevc" => "libx265",
        "av1" => "libsvtav1",
        _ => "libx264",
    };
    (sw.to_string(), false)
}

pub fn resolve_handbrake_video_encoder(
    target_codec: &str,
    hw_pref: HwAccelPreference,
    caps: &NodeCapabilities,
) -> Result<(String, bool)> {
    let codec = target_codec.to_lowercase();
    if codec == "copy" {
        return Err(anyhow!(
            "HandBrakeCLI does not support video stream copy; select a codec or use FFmpeg/MKVToolNix"
        ));
    }

    let normalized = match codec.as_str() {
        "h265" | "hevc" | "x265" => "hevc",
        "av1" => "av1",
        _ => "h264",
    };

    let hw_candidates: Vec<&str> = match hw_pref {
        HwAccelPreference::Cpu => vec![],
        HwAccelPreference::Nvenc => vec!["nvenc"],
        HwAccelPreference::Vaapi => vec![], // HandBrake uses QSV/NVENC/VCE/VT, not generic VAAPI
        HwAccelPreference::Qsv => vec!["qsv"],
        HwAccelPreference::Amf => vec!["amf"],
        HwAccelPreference::Videotoolbox => vec!["videotoolbox"],
        HwAccelPreference::Auto => vec!["nvenc", "qsv", "amf", "videotoolbox"],
    };

    for backend in hw_candidates {
        let probe_key = format!("{normalized}_{backend}");
        if !caps.hw_encoders.iter().any(|e| e == &probe_key) {
            continue;
        }
        let hb_enc = match (normalized, backend) {
            ("hevc", "nvenc") => Some("nvenc_h265"),
            ("h264", "nvenc") => Some("nvenc_h264"),
            ("av1", "nvenc") => Some("nvenc_av1"),
            ("hevc", "qsv") => Some("qsv_h265"),
            ("h264", "qsv") => Some("qsv_h264"),
            ("av1", "qsv") => Some("qsv_av1"),
            ("hevc", "amf") => Some("vce_h265"),
            ("h264", "amf") => Some("vce_h264"),
            ("av1", "amf") => Some("vce_av1"),
            ("hevc", "videotoolbox") => Some("vt_h265"),
            ("h264", "videotoolbox") => Some("vt_h264"),
            _ => None,
        };
        if let Some(enc) = hb_enc {
            return Ok((enc.to_string(), true));
        }
    }

    let sw = match normalized {
        "hevc" => "x265",
        "av1" => "svt_av1",
        _ => "x264",
    };
    Ok((sw.to_string(), false))
}

/// Exact single source of truth for whether a transcode profile will run on GPU on a given node.
pub fn profile_uses_gpu(profile: &TranscodeProfile, caps: &NodeCapabilities) -> bool {
    match profile.engine {
        MediaEngine::Mkvtoolnix => false,
        MediaEngine::Ffmpeg => {
            resolve_ffmpeg_video_encoder(&profile.target_codec, profile.hw_accel, caps).1
        }
        MediaEngine::Handbrake => {
            resolve_handbrake_video_encoder(&profile.target_codec, profile.hw_accel, caps)
                .map(|(_, gpu)| gpu)
                .unwrap_or(false)
        }
    }
}

pub fn build_transcode_command(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
    caps: &NodeCapabilities,
) -> Result<BuiltCommand> {
    profile.validate().map_err(|msg| anyhow!(msg))?;
    match profile.engine {
        MediaEngine::Ffmpeg => Ok(build_ffmpeg_command(input, output, profile, caps)),
        MediaEngine::Handbrake => build_handbrake_command(input, output, profile, caps),
        MediaEngine::Mkvtoolnix => build_mkvmerge_command(input, output, profile),
    }
}

pub fn build_ffmpeg_command(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
    caps: &NodeCapabilities,
) -> BuiltCommand {
    build_ffmpeg_command_with_tracks(input, output, profile, caps, None, None).0
}

/// Build an FFmpeg command with optional track-level audio/subtitle filtering, reordering,
/// compatibility track synthesis, and metadata cleanup. Returns `(BuiltCommand, notes)`.
pub fn build_ffmpeg_command_with_tracks(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
    caps: &NodeCapabilities,
    inventory: Option<&TrackInventory>,
    track_plan: Option<&TrackProcessingPlan>,
) -> (BuiltCommand, Vec<String>) {
    let (vcodec, uses_gpu) =
        resolve_ffmpeg_video_encoder(&profile.target_codec, profile.hw_accel, caps);

    let mut args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-nostdin".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-stats_period".to_string(),
        "0.5".to_string(),
    ];

    if vcodec.ends_with("_vaapi") {
        args.extend(["-vaapi_device".to_string(), "/dev/dri/renderD128".to_string()]);
    }

    args.extend(["-i".to_string(), input.to_string_lossy().to_string()]);

    let use_track_plan = track_plan.is_some_and(TrackProcessingPlan::is_active) && inventory.is_some();
    let mut notes = Vec::new();

    if use_track_plan {
        let plan = track_plan.unwrap();
        let inv = inventory.unwrap();
        let resolved = resolve_track_mapping(
            inv,
            plan,
            &profile.target_container,
            profile.strip_subtitles,
        );
        notes = resolved.notes.clone();
        append_track_and_metadata_ffmpeg_args(
            &mut args,
            &resolved,
            plan,
            &profile.audio_mode,
            &profile.target_container,
        );
    } else {
        // Map all real video streams. Uppercase V excludes attached pictures.
        args.extend([
            "-map".to_string(),
            "0:V".to_string(),
            "-map".to_string(),
            "0:a?".to_string(),
        ]);
        if !profile.strip_subtitles {
            args.extend(["-map".to_string(), "0:s?".to_string()]);
        }
    }

    // Respect existing explicit font maps. A second -map would duplicate each attachment.
    if profile.target_container.eq_ignore_ascii_case("mkv") && !profile.strip_attachments {
        if !profile.extra_args.windows(2).any(|pair| {
            pair[0] == "-map" && matches!(pair[1].as_str(), "0:t" | "0:t?")
        }) {
            args.extend(["-map".into(), "0:t?".into()]);
        }
        args.extend(["-c:t".into(), "copy".into()]);
    }

    // Pre-scan extra_args so VAAPI merges software -vf chains and 10-bit p010 upload cleanly
    // into a single -vf flag instead of emitting conflicting duplicate -vf / -pix_fmt flags.
    let mut extra_vf_parts: Vec<String> = Vec::new();
    let mut vaapi_ten_bit = false;
    let mut filtered_extra: Vec<String> = Vec::with_capacity(profile.extra_args.len());
    if vcodec.ends_with("_vaapi") {
        let mut i = 0;
        while i < profile.extra_args.len() {
            let a = profile.extra_args[i].as_str();
            if (a == "-vf" || a == "-filter:v") && i + 1 < profile.extra_args.len() {
                let val = profile.extra_args[i + 1].trim();
                if !val.is_empty() {
                    extra_vf_parts.push(val.to_string());
                }
                i += 2;
                continue;
            }
            if a == "-pix_fmt" && i + 1 < profile.extra_args.len() {
                let val = profile.extra_args[i + 1].trim().to_ascii_lowercase();
                if val.contains("10") {
                    vaapi_ten_bit = true;
                }
                // VAAPI upload pixel format is controlled via `format=p010|nv12,hwupload`.
                i += 2;
                continue;
            }
            if !a.trim().is_empty() {
                filtered_extra.push(profile.extra_args[i].clone());
            }
            i += 1;
        }
        let vaapi_fmt = if vaapi_ten_bit { "p010" } else { "nv12" };
        let combined_vf = if extra_vf_parts.is_empty() {
            format!("format={vaapi_fmt},hwupload")
        } else {
            let joined = extra_vf_parts.join(",");
            if joined.contains("hwupload") {
                joined
            } else {
                format!("{joined},format={vaapi_fmt},hwupload")
            }
        };
        args.extend(["-vf".to_string(), combined_vf]);
    } else {
        for extra in &profile.extra_args {
            if !extra.trim().is_empty() {
                filtered_extra.push(extra.clone());
            }
        }
    }

    args.extend(["-c:v".to_string(), vcodec.clone()]);

    if vcodec != "copy" {
        let q = profile.quality.to_string();
        if vcodec.ends_with("_nvenc") {
            let preset = if profile.preset.starts_with('p') {
                profile.preset.clone()
            } else {
                "p5".to_string()
            };
            args.extend([
                "-preset".to_string(),
                preset,
                "-rc".to_string(),
                "vbr".to_string(),
                "-cq".to_string(),
                q,
                "-b:v".to_string(),
                "0".to_string(),
            ]);
        } else if vcodec.ends_with("_vaapi") {
            args.extend(["-qp".to_string(), q]);
        } else if vcodec.ends_with("_qsv") {
            args.extend(["-global_quality".to_string(), q]);
        } else if vcodec == "libsvtav1" {
            args.extend(["-crf".to_string(), q, "-preset".to_string(), "6".to_string()]);
        } else {
            let lower_preset = profile.preset.trim().to_lowercase();
            let sw_preset = match lower_preset.as_str() {
                "" | "p5" => "medium",
                "p1" | "p2" => "ultrafast",
                "p3" => "veryfast",
                "p4" => "fast",
                "p6" => "slow",
                "p7" => "slower",
                other => other,
            };
            args.extend([
                "-crf".to_string(),
                q,
                "-preset".to_string(),
                sw_preset.to_string(),
            ]);
        }
    }

    if !use_track_plan {
        match profile.audio_mode.as_str() {
            "aac_stereo" => {
                args.extend([
                    "-c:a".to_string(),
                    "aac".to_string(),
                    "-ac".to_string(),
                    "2".to_string(),
                    "-b:a".to_string(),
                    "192k".to_string(),
                ]);
            }
            "aac_51" => {
                args.extend([
                    "-c:a".to_string(),
                    "aac".to_string(),
                    "-ac".to_string(),
                    "6".to_string(),
                    "-b:a".to_string(),
                    "384k".to_string(),
                ]);
            }
            "opus" => {
                args.extend([
                    "-c:a".to_string(),
                    "libopus".to_string(),
                    "-b:a".to_string(),
                    "160k".to_string(),
                ]);
            }
            _ => {
                args.extend(["-c:a".to_string(), "copy".to_string()]);
            }
        }

        if !profile.strip_subtitles {
            if profile.target_container.eq_ignore_ascii_case("mp4") {
                args.extend(["-c:s".to_string(), "mov_text".to_string()]);
            } else {
                args.extend(["-c:s".to_string(), "copy".to_string()]);
            }
        }
    }

    if profile.target_container.eq_ignore_ascii_case("mp4") {
        args.extend(["-movflags".to_string(), "+faststart".to_string()]);
    }

    if let Some(inv) = inventory {
        // Encode the primary video only. Never silently drop an alternate angle.
        let mut videos = inv.video.iter().filter(|v| !v.attached_pic);
        let primary = videos.next();
        if videos.clone().next().is_some() {
            // Filters cannot be applied to stream-copied alternate angles.
            for arg in args.iter_mut().chain(&mut filtered_extra) {
                if matches!(arg.as_str(), "-vf" | "-filter:v") {
                    *arg = "-filter:v:0".into();
                }
            }
        }
        for (i, _) in videos.enumerate() {
            args.extend([format!("-c:v:{}", i + 1), "copy".into()]);
        }

        // With no explicit disposition FFmpeg may promote the first track to default.
        // A relative flag leaves commentary, forced and accessibility flags untouched.
        if profile.target_container.eq_ignore_ascii_case("mkv") {
            let mut preserve_default = |kind: &str, first_is_default| {
                let flag = if first_is_default { "+default" } else { "-default" };
                args.extend([format!("-disposition:{kind}:0"), flag.into()]);
            };
            if let Some(video) = primary {
                preserve_default("v", video.is_default);
            }
            if !track_plan.is_some_and(|p| p.audio.is_some()) {
                if let Some(audio) = inv.audio.first() {
                    preserve_default("a", audio.is_default);
                }
            }
            if !profile.strip_subtitles && !track_plan.is_some_and(|p| p.subtitles.is_some()) {
                if let Some(sub) = inv.subtitles.first() {
                    preserve_default("s", sub.is_default);
                }
            }
        }
    }
    args.extend(filtered_extra);

    args.push(output.to_string_lossy().to_string());

    let preview = format!("ffmpeg {}", shell_join(&args));
    (
        BuiltCommand {
            binary: "ffmpeg".to_string(),
            args,
            preview,
            uses_gpu,
        },
        notes,
    )
}

pub fn build_handbrake_command(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
    caps: &NodeCapabilities,
) -> Result<BuiltCommand> {
    let (encoder, uses_gpu) =
        resolve_handbrake_video_encoder(&profile.target_codec, profile.hw_accel, caps)?;

    let mut args = vec![
        "--json".to_string(),
        "-i".to_string(),
        input.to_string_lossy().to_string(),
        "-o".to_string(),
        output.to_string_lossy().to_string(),
    ];

    if let Some(preset) = &profile.handbrake_preset {
        if !preset.trim().is_empty() {
            args.extend(["--preset".to_string(), preset.clone()]);
        }
    }

    args.extend([
        "-e".to_string(),
        encoder,
        "-q".to_string(),
        profile.quality.to_string(),
    ]);

    if profile.target_container.eq_ignore_ascii_case("mkv") {
        args.extend(["-f".to_string(), "av_mkv".to_string()]);
    } else if profile.target_container.eq_ignore_ascii_case("mp4") {
        args.extend(["-f".to_string(), "av_mp4".to_string()]);
    }

    // Honor audio mode explicitly so presets do not silently override user selection
    match profile.audio_mode.as_str() {
        "aac_stereo" => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "av_aac".to_string(),
                "-6".to_string(),
                "stereo".to_string(),
                "-B".to_string(),
                "192".to_string(),
            ]);
        }
        "aac_51" => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "av_aac".to_string(),
                "-6".to_string(),
                "5point1".to_string(),
                "-B".to_string(),
                "384".to_string(),
            ]);
        }
        "opus" => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "opus".to_string(),
                "-B".to_string(),
                "160".to_string(),
            ]);
        }
        _ => {
            args.extend([
                "--all-audio".to_string(),
                "-E".to_string(),
                "copy".to_string(),
            ]);
        }
    }

    // Honor subtitle stripping explicitly
    if profile.strip_subtitles {
        args.extend(["--subtitle".to_string(), "none".to_string()]);
    } else {
        args.push("--all-subtitles".to_string());
    }

    for extra in &profile.extra_args {
        if !extra.trim().is_empty() {
            args.push(extra.clone());
        }
    }

    let preview = format!("HandBrakeCLI {}", shell_join(&args));
    Ok(BuiltCommand {
        binary: "HandBrakeCLI".to_string(),
        args,
        preview,
        uses_gpu,
    })
}

pub fn build_mkvmerge_command(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
) -> Result<BuiltCommand> {
    if !profile.target_container.eq_ignore_ascii_case("mkv") {
        return Err(anyhow!(
            "MKVToolNix only outputs Matroska (.mkv); refusing target container '{}'",
            profile.target_container
        ));
    }

    let mut args = vec!["-o".to_string(), output.to_string_lossy().to_string()];

    if profile.strip_attachments {
        args.push("--no-attachments".into());
    }
    if profile.strip_subtitles {
        args.push("--no-subtitles".to_string());
    }
    if !profile.mkv_keep_languages.is_empty() {
        let langs = profile.mkv_keep_languages.join(",");
        args.extend(["--audio-tracks".to_string(), langs.clone()]);
        if !profile.strip_subtitles {
            args.extend(["--subtitle-tracks".to_string(), langs]);
        }
    }

    for extra in &profile.extra_args {
        if !extra.trim().is_empty() {
            args.push(extra.clone());
        }
    }

    args.push(input.to_string_lossy().to_string());

    let preview = format!("mkvmerge {}", shell_join(&args));
    Ok(BuiltCommand {
        binary: "mkvmerge".to_string(),
        args,
        preview,
        uses_gpu: false,
    })
}

#[derive(Debug, Clone)]
pub struct LiveSizeGuard {
    pub output_path: PathBuf,
    pub source_size_bytes: i64,
    /// Abort encode when actual or projected output exceeds this percentage of source size (e.g. 95.0).
    pub max_ratio_pct: f64,
    /// Minimum encode progress % before projected-size cancellation activates (actual size > ceiling always aborts immediately).
    pub min_progress_pct: f64,
}

#[derive(Debug, Clone)]
pub struct LiveSizeLimitExceeded {
    pub actual_bytes: u64,
    pub projected_bytes: u64,
    pub source_size_bytes: i64,
    pub max_ratio_pct: f64,
    pub progress_pct: f64,
}

impl std::fmt::Display for LiveSizeLimitExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Live output-size limit exceeded at {:.1}% progress: actual {} bytes, projected {} bytes > {:.1}% of {} byte source",
            self.progress_pct,
            self.actual_bytes,
            self.projected_bytes,
            self.max_ratio_pct,
            self.source_size_bytes
        )
    }
}

impl std::error::Error for LiveSizeLimitExceeded {}

pub fn is_live_size_limit_exceeded(err: &anyhow::Error) -> bool {
    err.downcast_ref::<LiveSizeLimitExceeded>().is_some()
}

pub fn evaluate_live_size_guard(
    guard: &LiveSizeGuard,
    actual_bytes: u64,
    progress_pct: f64,
) -> Option<LiveSizeLimitExceeded> {
    if guard.source_size_bytes <= 0
        || !guard.max_ratio_pct.is_finite()
        || guard.max_ratio_pct <= 0.0
    {
        return None;
    }
    let limit_bytes = (guard.source_size_bytes as f64) * (guard.max_ratio_pct / 100.0);
    if (actual_bytes as f64) > limit_bytes {
        return Some(LiveSizeLimitExceeded {
            actual_bytes,
            projected_bytes: actual_bytes,
            source_size_bytes: guard.source_size_bytes,
            max_ratio_pct: guard.max_ratio_pct,
            progress_pct,
        });
    }
    let min_pct = guard.min_progress_pct.clamp(1.0, 95.0);
    if progress_pct >= min_pct && progress_pct < 100.0 {
        let projected = (actual_bytes as f64) / (progress_pct / 100.0);
        if projected > limit_bytes {
            return Some(LiveSizeLimitExceeded {
                actual_bytes,
                projected_bytes: projected.round() as u64,
                source_size_bytes: guard.source_size_bytes,
                max_ratio_pct: guard.max_ratio_pct,
                progress_pct,
            });
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CropRect {
    pub width: u32,
    pub height: u32,
    pub x: u32,
    pub y: u32,
}

impl CropRect {
    pub fn as_vf_filter(&self) -> String {
        format!("crop={}:{}:{}:{}", self.width, self.height, self.x, self.y)
    }
}

pub fn parse_cropdetect_line(line: &str) -> Option<CropRect> {
    let idx = line.find("crop=")?;
    let rest = &line[idx + 5..];
    let token = rest.split_whitespace().next()?;
    let parts: Vec<&str> = token.split(':').collect();
    if parts.len() != 4 {
        return None;
    }
    let w: u32 = parts[0].parse().ok()?;
    let h: u32 = parts[1].parse().ok()?;
    let x: u32 = parts[2].parse().ok()?;
    let y: u32 = parts[3].parse().ok()?;
    if w >= 16 && h >= 16 {
        Some(CropRect {
            width: w,
            height: h,
            x,
            y,
        })
    } else {
        None
    }
}

/// Sample multiple timestamps across `input` with FFmpeg `cropdetect`, compute a conservative
/// even-aligned union bounding box across sampled frames (preventing dark intro scenes from
/// over-cropping bright scenes), and return `Some(CropRect)` only if at least `min_crop_px`
/// total horizontal or vertical black bars are removed.
#[allow(clippy::too_many_arguments)]
pub async fn detect_black_bars_crop(
    input: &Path,
    duration_secs: Option<f64>,
    source_width: Option<u32>,
    source_height: Option<u32>,
    limit: u32,
    min_crop_px: u32,
    sample_count: u32,
    log_tx: &mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Option<CropRect>> {
    let samples = sample_count.clamp(1, 10);
    let dur = duration_secs.filter(|d| d.is_finite() && *d > 0.0).unwrap_or(0.0);
    let timestamps: Vec<f64> = if dur <= 4.0 || samples == 1 {
        vec![0.0]
    } else {
        (0..samples)
            .map(|i| {
                let frac = 0.12 + 0.76 * (i as f64) / ((samples - 1).max(1) as f64);
                (dur * frac).max(0.0)
            })
            .collect()
    };

    let lim = limit.clamp(0, 255);
    let mut all_rects: Vec<CropRect> = Vec::new();

    for ts in timestamps {
        if *cancel_rx.borrow() {
            return Err(anyhow!("Job cancelled by user"));
        }
        let mut args = vec!["-v".to_string(), "info".to_string(), "-nostdin".to_string()];
        if ts > 0.5 {
            args.push("-ss".to_string());
            args.push(format!("{ts:.2}"));
        }
        args.extend([
            "-i".to_string(),
            input.to_string_lossy().to_string(),
            "-t".to_string(),
            "2".to_string(),
            "-vf".to_string(),
            format!("cropdetect=limit={lim}:round=2:reset=0"),
            "-an".to_string(),
            "-sn".to_string(),
            "-f".to_string(),
            "null".to_string(),
            "-".to_string(),
        ]);
        let mut child = crate::process_priority::media_command("ffmpeg")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("failed to spawn ffmpeg for cropdetect")?;
        let _tracked = crate::process_registry::track_child(child.id(), "ffmpeg", "ffmpeg cropdetect");
        let stderr = child.stderr.take().expect("stderr piped");
        let stderr_task = tokio::spawn(async move {
            let mut found = Vec::new();
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if let Some(rect) = parse_cropdetect_line(&line) {
                    found.push(rect);
                }
            }
            found
        });

        let wait_res = tokio::select! {
            res = child.wait() => res?,
            _ = wait_for_cancel(&mut cancel_rx) => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                let _ = stderr_task.await;
                return Err(anyhow!("Job cancelled by user"));
            }
        };
        let found = stderr_task.await.unwrap_or_default();
        if wait_res.success() {
            all_rects.extend(found);
        }
    }

    if all_rects.is_empty() {
        let _ = log_tx.send("[helm:crop] cropdetect found no crop rectangles".to_string());
        return Ok(None);
    }

    // Union bounding box across all sampled active frames so dark scenes never over-crop bright ones
    let min_x = all_rects.iter().map(|r| r.x).min().unwrap_or(0) & !1;
    let min_y = all_rects.iter().map(|r| r.y).min().unwrap_or(0) & !1;
    let max_x2 = all_rects
        .iter()
        .map(|r| r.x.saturating_add(r.width))
        .max()
        .unwrap_or(0);
    let max_y2 = all_rects
        .iter()
        .map(|r| r.y.saturating_add(r.height))
        .max()
        .unwrap_or(0);
    let mut w = max_x2.saturating_sub(min_x) & !1;
    let mut h = max_y2.saturating_sub(min_y) & !1;
    if let Some(sw) = source_width {
        w = w.min(sw.saturating_sub(min_x) & !1);
    }
    if let Some(sh) = source_height {
        h = h.min(sh.saturating_sub(min_y) & !1);
    }
    if w < 64 || h < 64 {
        let _ = log_tx.send(format!(
            "[helm:crop] Ignoring implausibly small detected crop ({w}x{h})"
        ));
        return Ok(None);
    }

    let removed_w = source_width.map(|sw| sw.saturating_sub(w)).unwrap_or(0);
    let removed_h = source_height.map(|sh| sh.saturating_sub(h)).unwrap_or(0);
    if source_width.is_some()
        && source_height.is_some()
        && removed_w < min_crop_px
        && removed_h < min_crop_px
    {
        let _ = log_tx.send(format!(
            "[helm:crop] No meaningful black bars detected (removed {removed_w}px W, {removed_h}px H < {min_crop_px}px threshold)"
        ));
        return Ok(None);
    }

    let rect = CropRect {
        width: w,
        height: h,
        x: min_x,
        y: min_y,
    };
    let _ = log_tx.send(format!(
        "[helm:crop] Detected black-bar crop: {} (from {} sample hit(s))",
        rect.as_vf_filter(),
        all_rects.len()
    ));
    Ok(Some(rect))
}

#[derive(Debug, Clone)]
pub struct LoudnormParams {
    pub target_i: f64,
    pub target_tp: f64,
    pub target_lra: f64,
    pub dual_pass: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoudnormMeasurement {
    pub input_i: String,
    pub input_tp: String,
    pub input_lra: String,
    pub input_thresh: String,
    pub target_offset: String,
}

pub fn build_loudnorm_filter(
    params: &LoudnormParams,
    measured: Option<&LoudnormMeasurement>,
) -> String {
    let i = params.target_i.clamp(-70.0, -5.0);
    let tp = params.target_tp.clamp(-9.0, 0.0);
    let lra = params.target_lra.clamp(1.0, 20.0);
    if let Some(m) = measured {
        let valid_nums = [
            &m.input_i,
            &m.input_tp,
            &m.input_lra,
            &m.input_thresh,
            &m.target_offset,
        ]
        .iter()
        .all(|s| s.parse::<f64>().is_ok_and(f64::is_finite));
        if valid_nums {
            return format!(
                "loudnorm=I={i:.1}:TP={tp:.1}:LRA={lra:.1}:measured_I={}:measured_TP={}:measured_LRA={}:measured_thresh={}:offset={}:linear=true",
                m.input_i, m.input_tp, m.input_lra, m.input_thresh, m.target_offset
            );
        }
    }
    format!("loudnorm=I={i:.1}:TP={tp:.1}:LRA={lra:.1}")
}

/// Run pass-1 EBU R128 loudness analysis on the primary audio stream (`0:a:0`) via FFmpeg `loudnorm`.
pub async fn measure_loudnorm_pass1(
    input: &Path,
    params: &LoudnormParams,
    log_tx: &mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<Option<LoudnormMeasurement>> {
    measure_loudnorm_pass1_stream(input, "0:a:0?", params, log_tx, cancel_rx).await
}

/// Run pass-1 EBU R128 loudness analysis on a specific FFmpeg input stream specifier (e.g. `0:a:0?` or `0:2`).
pub async fn measure_loudnorm_pass1_stream(
    input: &Path,
    stream_spec: &str,
    params: &LoudnormParams,
    log_tx: &mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<Option<LoudnormMeasurement>> {
    let i = params.target_i.clamp(-70.0, -5.0);
    let tp = params.target_tp.clamp(-9.0, 0.0);
    let lra = params.target_lra.clamp(1.0, 20.0);
    let args = vec![
        "-v".to_string(),
        "info".to_string(),
        "-nostdin".to_string(),
        "-i".to_string(),
        input.to_string_lossy().to_string(),
        "-map".to_string(),
        stream_spec.to_string(),
        "-vn".to_string(),
        "-sn".to_string(),
        "-af".to_string(),
        format!("loudnorm=I={i:.1}:TP={tp:.1}:LRA={lra:.1}:print_format=json"),
        "-f".to_string(),
        "null".to_string(),
        "-".to_string(),
    ];
    let _ = log_tx.send(format!(
        "[helm:loudnorm] Pass 1 measurement ({stream_spec}): $ ffmpeg {}",
        shell_join(&args)
    ));

    let mut child = crate::process_priority::media_command("ffmpeg")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn ffmpeg for loudnorm pass-1")?;
    let _tracked = crate::process_registry::track_child(child.id(), "ffmpeg", "ffmpeg loudnorm pass-1");
    let stderr = child.stderr.take().expect("stderr piped");
    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            buf.push_str(&line);
            buf.push('\n');
        }
        buf
    });

    let status = tokio::select! {
        res = child.wait() => res?,
        _ = wait_for_cancel(&mut cancel_rx) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stderr_task.await;
            return Err(anyhow!("Job cancelled by user"));
        }
    };
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Ok(None);
    }

    // Extract the last `{ ... }` JSON block printed by loudnorm
    let Some(end_idx) = stderr_text.rfind('}') else {
        return Ok(None);
    };
    let Some(start_idx) = stderr_text[..end_idx].rfind('{') else {
        return Ok(None);
    };
    let json_slice = &stderr_text[start_idx..=end_idx];
    let parsed: serde_json::Value = match serde_json::from_str(json_slice) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let get_s = |k: &str| {
        parsed
            .get(k)
            .and_then(|v| v.as_str().map(str::to_string).or_else(|| v.as_f64().map(|f| f.to_string())))
    };
    let (Some(input_i), Some(input_tp), Some(input_lra), Some(input_thresh), Some(target_offset)) = (
        get_s("input_i"),
        get_s("input_tp"),
        get_s("input_lra"),
        get_s("input_thresh"),
        get_s("target_offset"),
    ) else {
        return Ok(None);
    };
    let m = LoudnormMeasurement {
        input_i,
        input_tp,
        input_lra,
        input_thresh,
        target_offset,
    };
    let _ = log_tx.send(format!(
        "[helm:loudnorm] Measured I={} LUFS, TP={} dBTP, LRA={} LU, offset={}",
        m.input_i, m.input_tp, m.input_lra, m.target_offset
    ));
    Ok(Some(m))
}

pub async fn run_transcode(
    built: &BuiltCommand,
    engine: MediaEngine,
    duration_secs: Option<f64>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<RunOutcome> {
    run_transcode_with_guard(built, engine, duration_secs, None, progress_tx, log_tx, cancel_rx)
        .await
}

pub async fn run_transcode_with_guard(
    built: &BuiltCommand,
    engine: MediaEngine,
    duration_secs: Option<f64>,
    size_guard: Option<LiveSizeGuard>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<RunOutcome> {
    let _ = log_tx.send(format!("$ {}", built.preview));

    let mut child = crate::process_priority::media_command(&built.binary)
        .args(&built.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn {}", built.binary))?;
    let _tracked = crate::process_registry::track_child(child.id(), &built.binary, &built.preview);

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let (guard_tx, mut guard_rx) = watch::channel::<Option<LiveSizeLimitExceeded>>(None);

    let log_tx_err = log_tx.clone();
    let stderr_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let _ = log_tx_err.send(trimmed.to_string());
            }
        }
    });

    let prog_tx = progress_tx.clone();
    let log_tx_out = log_tx.clone();
    let guard_for_out = size_guard.clone();
    let guard_tx_out = guard_tx.clone();
    let stdout_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout).lines();
        let mut ff_state = FfmpegProgressState::default();
        let mut hb_buf = String::new();
        let mut hb_in_json = false;
        let mut last_size_check = Instant::now() - Duration::from_secs(5);

        let check_guard = |pct: f64, last_check: &mut Instant| {
            if let Some(ref g) = guard_for_out {
                if last_check.elapsed() >= Duration::from_millis(500) {
                    *last_check = Instant::now();
                    if let Ok(meta) = std::fs::metadata(&g.output_path) {
                        if let Some(exceeded) = evaluate_live_size_guard(g, meta.len(), pct) {
                            let _ = guard_tx_out.send(Some(exceeded));
                        }
                    }
                }
            }
        };

        while let Ok(Some(line)) = reader.next_line().await {
            match engine {
                MediaEngine::Ffmpeg => {
                    if let Some(p) = ff_state.feed_line(&line, duration_secs, "Transcoding (FFmpeg)") {
                        check_guard(p.progress_pct, &mut last_size_check);
                        let _ = prog_tx.send(p);
                    }
                }
                MediaEngine::Handbrake => {
                    if line.starts_with("Progress: {") {
                        hb_in_json = true;
                        hb_buf.clear();
                        hb_buf.push('{');
                    } else if hb_in_json {
                        hb_buf.push_str(&line);
                        if line.trim() == "}" {
                            hb_in_json = false;
                            if let Some(p) = parse_handbrake_progress_json(&hb_buf) {
                                check_guard(p.progress_pct, &mut last_size_check);
                                let _ = prog_tx.send(p);
                            }
                        }
                    } else if !line.trim().is_empty() {
                        let _ = log_tx_out.send(line);
                    }
                }
                MediaEngine::Mkvtoolnix => {
                    if let Some(pct) = parse_mkvmerge_progress_line(&line) {
                        check_guard(pct, &mut last_size_check);
                        let _ = prog_tx.send(RunProgress {
                            written_bytes: None,
                            progress_pct: pct,
                            fps: 0.0,
                            speed: 0.0,
                            eta_secs: None,
                            step: "Remuxing (MKVToolNix)".to_string(),
                        });
                    } else if !line.trim().is_empty() {
                        let _ = log_tx_out.send(line);
                    }
                }
            }
        }
    });

    let wait_for_guard = async {
        loop {
            if let Some(ex) = guard_rx.borrow().clone() {
                return ex;
            }
            if guard_rx.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    };

    let status = tokio::select! {
        res = child.wait() => res?,
        exceeded = wait_for_guard => {
            let _ = log_tx.send(format!("[helm:guard] Aborting encode early: {exceeded}"));
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(exceeded.into());
        }
        _ = wait_for_cancel(&mut cancel_rx) => {
            let _ = log_tx.send("[helm] Cancellation requested — terminating worker process...".to_string());
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(anyhow!("Job cancelled by user"));
        }
    };

    let _ = stdout_task.await;
    let _ = stderr_task.await;

    // Also catch a final violation raised right before EOF or on ultra-fast encodes
    if let Some(exceeded) = guard_rx.borrow().clone() {
        return Err(exceeded.into());
    }
    if let Some(ref g) = size_guard {
        if let Ok(meta) = std::fs::metadata(&g.output_path) {
            if let Some(exceeded) = evaluate_live_size_guard(g, meta.len(), 100.0) {
                return Err(exceeded.into());
            }
        }
    }

    let code = status.code().unwrap_or(-1);
    if !status.success() {
        return Err(anyhow!("{} exited with code {}", built.binary, code));
    }

    Ok(RunOutcome {
        command_preview: built.preview.clone(),
        exit_code: code,
    })
}

/// Typed health-check error distinguishing confirmed media corruption from operational/storage
/// errors (such as missing files, unreadable mounts, or missing binaries) and cancellation.
#[derive(Debug)]
pub enum HealthCheckError {
    Corrupted(String),
    Operational(String),
    Cancelled,
}

impl std::fmt::Display for HealthCheckError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Corrupted(msg) => write!(f, "{msg}"),
            Self::Operational(msg) => write!(f, "{msg}"),
            Self::Cancelled => write!(f, "Health check cancelled by user"),
        }
    }
}

impl std::error::Error for HealthCheckError {}

/// Returns `true` only when a health-check failure represents confirmed stream/container
/// corruption (never for spawn failures, storage/mount errors, or cancellation).
pub fn is_confirmed_health_corruption(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<HealthCheckError>(),
        Some(HealthCheckError::Corrupted(_))
    )
}

/// Returns `true` when a health-check failure was caused by user cancellation.
pub fn is_health_check_cancelled(err: &anyhow::Error) -> bool {
    matches!(
        err.downcast_ref::<HealthCheckError>(),
        Some(HealthCheckError::Cancelled)
    )
}

// Unknown process failures (including unsupported codecs) must never trigger a move.
fn has_decode_corruption(summary: &str) -> bool {
    let msg = summary.to_ascii_lowercase();
    !["input/output error", "no such file", "permission denied", "stale file handle",
      "transport endpoint", "cannot allocate memory", "decoder not found"]
        .iter().any(|s| msg.contains(s))
        && ["invalid data found when processing input", "corrupt decoded frame",
            "packet corrupt", "invalid nal unit", "error while decoding mb", "crc mismatch",
            "file ended prematurely", "invalid frame header"]
            .iter().any(|s| msg.contains(s))
}

/// Select a verified FFmpeg `-hwaccel` decode backend for GPU-backed thorough health checks.
pub fn select_hwaccel_for_health_decode(caps: &NodeCapabilities) -> Option<&'static str> {
    if caps.hw_encoders.iter().any(|e| e.ends_with("_nvenc")) {
        Some("cuda")
    } else if caps.hw_encoders.iter().any(|e| e.ends_with("_qsv")) {
        Some("qsv")
    } else if caps.hw_encoders.iter().any(|e| e.ends_with("_vaapi")) {
        Some("vaapi")
    } else if caps.hw_encoders.iter().any(|e| e.ends_with("_videotoolbox")) {
        Some("videotoolbox")
    } else if caps.hw_encoders.iter().any(|e| e.ends_with("_amf")) {
        Some("d3d11va")
    } else {
        None
    }
}

pub async fn run_health_check(
    input: &Path,
    mode: HealthCheckMode,
    duration_secs: Option<f64>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    run_health_check_with_hwaccel(input, mode, None, duration_secs, progress_tx, log_tx, cancel_rx)
        .await
}

pub async fn run_health_check_with_hwaccel(
    input: &Path,
    mode: HealthCheckMode,
    hwaccel: Option<&str>,
    duration_secs: Option<f64>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    let _ = log_tx.send(format!(
        "[helm] Running {:?} health check{} on {}",
        mode,
        hwaccel
            .map(|h| format!(" (GPU decode: {h})"))
            .unwrap_or_default(),
        input.display()
    ));

    // Verify file accessibility before probing so storage/mount outages are classified as
    // operational errors rather than media corruption.
    if let Err(err) = tokio::fs::File::open(input).await {
        return Err(HealthCheckError::Operational(format!(
            "Source file inaccessible for health check ({}): {err}",
            input.display()
        ))
        .into());
    }

    let probed = probe_file(input).await;
    if *cancel_rx.borrow() {
        return Err(HealthCheckError::Cancelled.into());
    }
    let probe = match probed {
        Ok(p) => p,
        Err(err) => {
            let msg = err.to_string();
            if err.is::<crate::probe::InvalidMediaData>() {
                return Err(HealthCheckError::Corrupted(msg).into());
            }
            return Err(HealthCheckError::Operational(msg).into());
        }
    };
    if probe.video_codec.is_none() && probe.audio_codecs.is_empty() {
        return Err(HealthCheckError::Corrupted(
            "No playable video or audio streams found".to_string(),
        )
        .into());
    }

    if matches!(mode, HealthCheckMode::Quick | HealthCheckMode::Off) {
        let _ = progress_tx.send(RunProgress {
            written_bytes: None,
            progress_pct: 100.0,
            fps: 0.0,
            speed: 0.0,
            eta_secs: Some(0.0),
            step: "Quick probe passed".to_string(),
        });
        let _ = log_tx.send("[helm] Quick health check passed (valid streams & container)".to_string());
        return Ok(());
    }

    if let Some(hw) = hwaccel.filter(|s| !s.trim().is_empty()) {
        match run_thorough_decode_pass(
            input,
            Some(hw),
            duration_secs,
            progress_tx.clone(),
            log_tx.clone(),
            cancel_rx.clone(),
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(err) if is_health_check_cancelled(&err) || is_confirmed_health_corruption(&err) => {
                return Err(err);
            }
            Err(err) => {
                // Hardware decoder unsupported for codec/pixel format or GPU busy: fall back to
                // CPU thorough decode so healthy files are never falsely flagged as corrupted.
                let _ = log_tx.send(format!(
                    "[helm] GPU health decode ({hw}) failed operationally ({err}); falling back to CPU thorough decode"
                ));
            }
        }
    }

    run_thorough_decode_pass(input, None, duration_secs, progress_tx, log_tx, cancel_rx).await
}

async fn run_thorough_decode_pass(
    input: &Path,
    hwaccel: Option<&str>,
    duration_secs: Option<f64>,
    progress_tx: mpsc::UnboundedSender<RunProgress>,
    log_tx: mpsc::UnboundedSender<String>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<()> {
    let mut args = vec![
        "-v".to_string(),
        "error".to_string(),
        "-nostdin".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-stats_period".to_string(),
        "0.5".to_string(),
    ];
    if let Some(hw) = hwaccel {
        args.push("-hwaccel".to_string());
        args.push(hw.to_string());
    }
    args.extend([
        "-i".to_string(),
        input.to_string_lossy().to_string(),
        "-f".to_string(),
        "null".to_string(),
        "-".to_string(),
    ]);
    let _ = log_tx.send(format!("$ ffmpeg {}", shell_join(&args)));

    let mut child = crate::process_priority::media_command("ffmpeg")
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            anyhow::Error::from(HealthCheckError::Operational(format!(
                "failed to spawn ffmpeg for thorough health check: {e}"
            )))
        })?;
    let _tracked = crate::process_registry::track_child(child.id(), "ffmpeg", format!("ffmpeg health-check {}", input.display()));

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let log_tx_err = log_tx.clone();
    let stderr_task = tokio::spawn(async move {
        let mut errors = Vec::new();
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let _ = log_tx_err.send(format!("[decode error] {trimmed}"));
                if errors.len() < 10 {
                    errors.push(trimmed.to_string());
                }
            }
        }
        errors
    });

    let step_label = match hwaccel {
        Some(hw) => format!("Health check (GPU {hw} decode)"),
        None => "Health check (full decode)".to_string(),
    };
    let stdout_task = tokio::spawn(async move {
        let mut reader = BufReader::new(stdout).lines();
        let mut state = FfmpegProgressState::default();
        while let Ok(Some(line)) = reader.next_line().await {
            if let Some(p) = state.feed_line(&line, duration_secs, &step_label) {
                let _ = progress_tx.send(p);
            }
        }
    });

    let status = tokio::select! {
        res = child.wait() => res.map_err(|e| {
            anyhow::Error::from(HealthCheckError::Operational(format!("wait on ffmpeg failed: {e}")))
        })?,
        _ = wait_for_cancel(&mut cancel_rx) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            let _ = stdout_task.await;
            let _ = stderr_task.await;
            return Err(HealthCheckError::Cancelled.into());
        }
    };

    let _ = stdout_task.await;
    let errors = stderr_task.await.unwrap_or_default();

    if !status.success() || !errors.is_empty() {
        let summary = if errors.is_empty() {
            format!("ffmpeg exited with {}", status.code().unwrap_or(-1))
        } else {
            errors.join(" | ")
        };
        if status.code().is_none() || !has_decode_corruption(&summary)
            || tokio::fs::File::open(input).await.is_err()
        {
            return Err(HealthCheckError::Operational(format!(
                "Could not complete health check: {summary}"
            )).into());
        }
        return Err(HealthCheckError::Corrupted(format!(
            "Health check failed: {summary}"
        ))
        .into());
    }

    let _ = log_tx.send(format!(
        "[helm] Thorough health check{} passed with zero decode errors",
        hwaccel
            .map(|h| format!(" (GPU {h})"))
            .unwrap_or_default()
    ));
    Ok(())
}

async fn wait_for_cancel(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
    std::future::pending::<()>().await;
}

#[derive(Default)]
pub struct FfmpegProgressState {
    pub written_bytes: Option<u64>,
    pub fps: f64,
    pub speed: f64,
    pub out_time_us: i64,
}

impl FfmpegProgressState {
    pub fn feed_line(
        &mut self,
        line: &str,
        duration_secs: Option<f64>,
        step: &str,
    ) -> Option<RunProgress> {
        let (k, v) = line.split_once('=')?;
        let val = v.trim();
        match k.trim() {
            "fps" => {
                if let Ok(n) = val.parse::<f64>() {
                    self.fps = n;
                }
            }
            "speed" => {
                let clean = val.trim_end_matches('x');
                if let Ok(n) = clean.parse::<f64>() {
                    self.speed = n;
                }
            }
            "total_size" => self.written_bytes = val.parse().ok(),
            "out_time_us" | "out_time_ms" => {
                if let Ok(n) = val.parse::<i64>() {
                    self.out_time_us = n;
                }
            }
            "progress" => {
                let elapsed_media_secs = (self.out_time_us as f64 / 1_000_000.0).max(0.0);
                let (pct, eta) = if val == "end" {
                    (100.0, Some(0.0))
                } else if let Some(dur) = duration_secs.filter(|d| *d > 0.0) {
                    let pct = ((elapsed_media_secs / dur) * 100.0).clamp(0.0, 99.9);
                    let eta = if self.speed > 0.01 {
                        Some(((dur - elapsed_media_secs).max(0.0)) / self.speed)
                    } else {
                        None
                    };
                    (pct, eta)
                } else {
                    (0.0, None)
                };

                return Some(RunProgress {
                    written_bytes: self.written_bytes,
                    progress_pct: pct,
                    fps: self.fps,
                    speed: self.speed,
                    eta_secs: eta,
                    step: step.to_string(),
                });
            }
            _ => {}
        }
        None
    }
}

pub fn parse_handbrake_progress_json(raw: &str) -> Option<RunProgress> {
    let v: serde_json::Value = serde_json::from_str(raw).ok()?;
    let working = v.get("Working")?;
    let frac = working.get("Progress").and_then(|p| p.as_f64())?;
    let fps = working
        .get("Rate")
        .and_then(|r| r.as_f64())
        .unwrap_or(0.0);
    let eta = working.get("ETASeconds").and_then(|e| e.as_f64());
    Some(RunProgress {
        written_bytes: None,
        progress_pct: (frac * 100.0).clamp(0.0, 100.0),
        fps,
        speed: 0.0,
        eta_secs: eta,
        step: "Transcoding (HandBrakeCLI)".to_string(),
    })
}

pub fn parse_mkvmerge_progress_line(line: &str) -> Option<f64> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("Progress:")?.trim();
    let num = rest.strip_suffix('%')?.trim();
    num.parse::<f64>().ok().map(|p| p.clamp(0.0, 100.0))
}

fn shell_join(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.contains(' ') || a.contains('"') || a.contains('\'') {
                format!("\"{}\"", a.replace('"', "\\\""))
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn health_check_distinguishes_bad_input_from_operational_failures() {
        assert!(!has_decode_corruption("ffmpeg exited with 1"));
        assert!(!has_decode_corruption("Decoder not found"));
        assert!(!has_decode_corruption("Input/output error | Packet corrupt"));
        assert!(has_decode_corruption("Packet corrupt"));
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("broken.mkv");
        for exists in [false, true] {
            if exists {
                std::fs::write(&path, b"not a video").unwrap();
            }
            let (_tx, rx) = watch::channel(false);
            let err = run_health_check(&path, HealthCheckMode::Quick, None,
                mpsc::unbounded_channel().0, mpsc::unbounded_channel().0, rx).await.unwrap_err();
            assert_eq!(is_confirmed_health_corruption(&err), exists, "{err}");
        }
    }

    #[test]
    fn resolves_nvenc_over_cpu_when_available() {
        let caps = NodeCapabilities {
            hw_encoders: vec!["hevc_nvenc".into(), "h264_nvenc".into()],
            ..Default::default()
        };
        let (enc, gpu) = resolve_ffmpeg_video_encoder("hevc", HwAccelPreference::Auto, &caps);
        assert_eq!(enc, "hevc_nvenc");
        assert!(gpu);

        let (enc_cpu, gpu_cpu) = resolve_ffmpeg_video_encoder("hevc", HwAccelPreference::Cpu, &caps);
        assert_eq!(enc_cpu, "libx265");
        assert!(!gpu_cpu);
    }

    #[test]
    fn parses_ffmpeg_progress_blocks() {
        let mut st = FfmpegProgressState::default();
        assert!(st.feed_line("fps=120.5", Some(100.0), "enc").is_none());
        assert!(st.feed_line("speed=4.0x", Some(100.0), "enc").is_none());
        assert!(st.feed_line("out_time_us=50000000", Some(100.0), "enc").is_none());
        let p = st.feed_line("progress=continue", Some(100.0), "enc").unwrap();
        assert!((p.progress_pct - 50.0).abs() < 0.1);
        assert!((p.fps - 120.5).abs() < 0.01);
        assert!((p.eta_secs.unwrap() - 12.5).abs() < 0.1);
    }

    #[test]
    fn parses_handbrake_and_mkvmerge_progress() {
        let hb = r#"{ "State": "WORKING", "Working": { "Progress": 0.425, "Rate": 64.2, "ETASeconds": 31 } }"#;
        let p = parse_handbrake_progress_json(hb).unwrap();
        assert!((p.progress_pct - 42.5).abs() < 0.01);
        assert!((p.fps - 64.2).abs() < 0.01);
        assert_eq!(p.eta_secs, Some(31.0));

        assert_eq!(parse_mkvmerge_progress_line("Progress: 73%"), Some(73.0));
        assert_eq!(parse_mkvmerge_progress_line("Multiplexing took 2s"), None);
    }

    #[test]
    fn handbrake_honors_audio_subtitles_and_rejects_copy() {
        let caps = NodeCapabilities::default();
        let mut prof = TranscodeProfile {
            engine: MediaEngine::Handbrake,
            target_codec: "copy".into(),
            ..Default::default()
        };
        assert!(build_transcode_command(Path::new("a.mp4"), Path::new("b.mkv"), &prof, &caps).is_err());

        prof.target_codec = "hevc".into();
        prof.audio_mode = "aac_stereo".into();
        prof.strip_subtitles = true;
        let built = build_transcode_command(Path::new("a.mp4"), Path::new("b.mkv"), &prof, &caps).unwrap();
        assert!(built.args.contains(&"av_aac".to_string()));
        assert!(built.args.contains(&"stereo".to_string()));
        assert!(built.args.contains(&"--subtitle".to_string()));
        assert!(built.args.contains(&"none".to_string()));
    }

    #[test]
    fn mkvtoolnix_rejects_mp4_target() {
        let prof = TranscodeProfile {
            engine: MediaEngine::Mkvtoolnix,
            target_container: "mp4".into(),
            ..Default::default()
        };
        assert!(build_transcode_command(
            Path::new("a.mp4"),
            Path::new("b.mp4"),
            &prof,
            &NodeCapabilities::default()
        )
        .is_err());
    }

    #[test]
    fn vaapi_merges_software_vf_chain_and_uses_p010_for_10bit() {
        let caps = NodeCapabilities {
            hw_encoders: vec!["hevc_vaapi".into()],
            ..Default::default()
        };
        let prof = TranscodeProfile {
            engine: MediaEngine::Ffmpeg,
            target_codec: "hevc".into(),
            target_container: "mkv".into(),
            hw_accel: HwAccelPreference::Vaapi,
            extra_args: vec![
                "-vf".into(),
                "bwdif=mode=send_frame:parity=auto:deint=all,scale=-2:1080".into(),
                "-pix_fmt".into(),
                "yuv420p10le".into(),
            ],
            ..Default::default()
        };
        let built = build_ffmpeg_command(Path::new("in.mkv"), Path::new("out.mkv"), &prof, &caps);
        let vf_indices: Vec<usize> = built
            .args
            .iter()
            .enumerate()
            .filter_map(|(i, a)| if a == "-vf" { Some(i) } else { None })
            .collect();
        assert_eq!(vf_indices.len(), 1, "VAAPI must emit exactly one merged -vf: {:?}", built.args);
        assert_eq!(
            built.args[vf_indices[0] + 1],
            "bwdif=mode=send_frame:parity=auto:deint=all,scale=-2:1080,format=p010,hwupload"
        );
        assert!(
            !built.args.iter().any(|a| a == "-pix_fmt"),
            "VAAPI must strip raw -pix_fmt flags that conflict with hwupload: {:?}",
            built.args
        );

        let prof_8bit = TranscodeProfile {
            extra_args: vec!["-pix_fmt".into(), "yuv420p".into()],
            ..prof
        };
        let built_8 = build_ffmpeg_command(Path::new("in.mkv"), Path::new("out.mkv"), &prof_8bit, &caps);
        let vf_pos = built_8.args.iter().position(|a| a == "-vf").unwrap();
        assert_eq!(built_8.args[vf_pos + 1], "format=nv12,hwupload");
    }

    #[test]
    fn cropdetect_parser_and_loudnorm_and_size_guard_helpers() {
        let parsed = parse_cropdetect_line(
            "[Parsed_cropdetect_0 @ 0x55] x1:0 x2:1919 y1:140 y2:939 w:1920 h:800 x:0 y:140 pts:12000 crop=1920:800:0:140",
        )
        .expect("cropdetect line should parse");
        assert_eq!(
            parsed,
            CropRect {
                width: 1920,
                height: 800,
                x: 0,
                y: 140
            }
        );
        assert_eq!(parsed.as_vf_filter(), "crop=1920:800:0:140");
        assert!(parse_cropdetect_line("unrelated stderr output").is_none());

        let lp = LoudnormParams {
            target_i: -16.0,
            target_tp: -1.5,
            target_lra: 11.0,
            dual_pass: true,
        };
        assert_eq!(
            build_loudnorm_filter(&lp, None),
            "loudnorm=I=-16.0:TP=-1.5:LRA=11.0"
        );
        let m = LoudnormMeasurement {
            input_i: "-23.4".into(),
            input_tp: "-2.1".into(),
            input_lra: "6.5".into(),
            input_thresh: "-34.0".into(),
            target_offset: "0.3".into(),
        };
        let dual = build_loudnorm_filter(&lp, Some(&m));
        assert!(dual.contains("measured_I=-23.4"));
        assert!(dual.contains("linear=true"));

        // Non-finite silent measurement falls back cleanly to single-pass loudnorm
        let silent = LoudnormMeasurement {
            input_i: "-inf".into(),
            ..m
        };
        assert_eq!(
            build_loudnorm_filter(&lp, Some(&silent)),
            "loudnorm=I=-16.0:TP=-1.5:LRA=11.0"
        );

        let guard = LiveSizeGuard {
            output_path: PathBuf::from("/tmp/dummy.mkv"),
            source_size_bytes: 1_000_000,
            max_ratio_pct: 90.0,
            min_progress_pct: 25.0,
        };
        // Below min_progress_pct and below actual ceiling -> allowed
        assert!(evaluate_live_size_guard(&guard, 400_000, 10.0).is_none());
        // Actual size exceeds ceiling even at 10% progress -> immediate abort
        let immediate = evaluate_live_size_guard(&guard, 950_000, 10.0).expect("hard ceiling abort");
        assert_eq!(immediate.actual_bytes, 950_000);
        // Past min_progress_pct (50%) with 500KB -> projected 1MB > 900KB ceiling -> projected abort
        let projected = evaluate_live_size_guard(&guard, 500_000, 50.0).expect("projected abort");
        assert_eq!(projected.projected_bytes, 1_000_000);
        // Past min_progress_pct (50%) with 300KB -> projected 600KB <= 900KB -> allowed
        assert!(evaluate_live_size_guard(&guard, 300_000, 50.0).is_none());
    }
}
