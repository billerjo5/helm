use std::path::PathBuf;

use anyhow::{anyhow, Context, Result};
use clap::{Args, Subcommand};
use helm_core::{
    canonical_audio_codec, canonical_video_codec, split_ffmpeg_io_args, split_shell_args,
    BasicCommandMode, CodecFilterMode, CodecFilterRule, HwAccelPreference, Library, MediaEngine,
};
use serde_json::json;

use super::{CtlOutput, HelmCtlClient};

#[derive(Subcommand, Debug, Clone)]
pub enum LibraryBasicCmd {
    /// Show basic processing policy, encoder, container, arguments, and bounds for a library
    Show {
        /// Library ID
        id: String,
    },
    /// Update basic processing encoder, container, arguments, codec modes, bounds, or audio policy
    Set(LibraryBasicSetArgs),
}

#[derive(Args, Debug, Clone, Default)]
pub struct LibraryBasicSetArgs {
    /// Library ID
    pub id: String,
    /// Enable or disable basic transcode profile
    #[arg(long)]
    pub enabled: Option<bool>,
    /// Processing engine: ffmpeg, handbrake, or mkvtoolnix
    #[arg(long, alias = "engine", value_parser = ["ffmpeg", "handbrake", "mkvtoolnix"])]
    pub encoder: Option<String>,
    /// Command mode: structured, preset_only, or custom_args
    #[arg(long, value_parser = ["structured", "preset_only", "custom_args"])]
    pub command_mode: Option<String>,
    /// Target video codec (e.g. hevc, h264, av1, copy)
    #[arg(long)]
    pub codec: Option<String>,
    /// Target output container extension (e.g. mkv, mp4, ts, mov, or original)
    #[arg(long)]
    pub container: Option<String>,
    /// Hardware acceleration preference
    #[arg(long, value_parser = ["auto", "nvenc", "vaapi", "qsv", "amf", "videotoolbox", "cpu"])]
    pub hw_accel: Option<String>,
    /// Video quality (CRF / CQ)
    #[arg(long)]
    pub quality: Option<u8>,
    /// Encoder preset (FFmpeg preset or HandBrake preset when encoder is handbrake)
    #[arg(long)]
    pub preset: Option<String>,
    /// Explicit HandBrake preset name
    #[arg(long)]
    pub handbrake_preset: Option<String>,
    /// Import a HandBrake JSON preset file into the library profile
    #[arg(long)]
    pub handbrake_preset_file: Option<PathBuf>,
    /// Remove any stored HandBrake JSON preset
    #[arg(long)]
    pub clear_handbrake_preset_json: bool,
    /// Structured audio mode: copy, aac_stereo, aac_51, or opus
    #[arg(long, value_parser = ["copy", "aac_stereo", "aac_51", "opus"])]
    pub audio_mode: Option<String>,
    /// Custom or output arguments (supports `<io>` split for FFmpeg input/output arguments)
    #[arg(long, allow_hyphen_values = true)]
    pub args: Option<String>,
    /// Explicit FFmpeg pre-input arguments (placed before `-i`)
    #[arg(long, allow_hyphen_values = true)]
    pub input_args: Option<String>,
    /// Clear output/custom arguments
    #[arg(long)]
    pub clear_args: bool,
    /// Clear FFmpeg pre-input arguments
    #[arg(long)]
    pub clear_input_args: bool,
    /// Video codec filter mode: exclude or include
    #[arg(long, value_parser = ["exclude", "include"])]
    pub video_codecs_mode: Option<String>,
    /// Audio codec filter mode: exclude or include
    #[arg(long, value_parser = ["exclude", "include"])]
    pub audio_codecs_mode: Option<String>,
    /// Minimum video file size in MiB (inclusive)
    #[arg(long)]
    pub video_size_min_mb: Option<f64>,
    /// Maximum video file size in MiB (inclusive)
    #[arg(long)]
    pub video_size_max_mb: Option<f64>,
    /// Clear video size bounds
    #[arg(long)]
    pub clear_video_size_bounds: bool,
    /// Minimum video height in pixels (inclusive)
    #[arg(long)]
    pub video_height_min: Option<u32>,
    /// Maximum video height in pixels (inclusive)
    #[arg(long)]
    pub video_height_max: Option<u32>,
    /// Clear video height bounds
    #[arg(long)]
    pub clear_video_height_bounds: bool,
    /// Minimum video width in pixels (inclusive)
    #[arg(long)]
    pub video_width_min: Option<u32>,
    /// Maximum video width in pixels (inclusive)
    #[arg(long)]
    pub video_width_max: Option<u32>,
    /// Clear video width bounds
    #[arg(long)]
    pub clear_video_width_bounds: bool,
    /// Minimum audio-only file size in MiB (inclusive)
    #[arg(long)]
    pub audio_size_min_mb: Option<f64>,
    /// Maximum audio-only file size in MiB (inclusive)
    #[arg(long)]
    pub audio_size_max_mb: Option<f64>,
    /// Clear audio-only size bounds
    #[arg(long)]
    pub clear_audio_size_bounds: bool,
    /// Enable or disable standalone basic audio policy for audio-only files
    #[arg(long)]
    pub audio_policy_enabled: Option<bool>,
    /// Standalone audio policy target codec (aac, opus, mp3, flac, alac, vorbis, ac3, eac3, pcm_s16le, copy)
    #[arg(long)]
    pub audio_codec: Option<String>,
    /// Standalone audio policy output container (e.g. m4a, mp3, opus, ogg, flac, wav, or original)
    #[arg(long)]
    pub audio_container: Option<String>,
    /// Standalone audio policy bitrate (e.g. 192k)
    #[arg(long)]
    pub audio_bitrate: Option<String>,
    /// Standalone audio policy channel count (1-8)
    #[arg(long)]
    pub audio_channels: Option<u8>,
    /// Standalone audio policy sample rate in Hz (e.g. 48000)
    #[arg(long)]
    pub audio_sample_rate: Option<u32>,
    /// Standalone audio policy custom/output arguments (supports `<io>` split)
    #[arg(long, allow_hyphen_values = true)]
    pub audio_args: Option<String>,
    /// Standalone audio policy pre-input FFmpeg arguments
    #[arg(long, allow_hyphen_values = true)]
    pub audio_input_args: Option<String>,
    /// Run standalone audio policy with custom arguments only
    #[arg(long)]
    pub audio_custom_args_only: Option<bool>,
    /// Skip files already matching target codec and container
    #[arg(long)]
    pub skip_if_target: Option<bool>,
    /// Reject output if larger than original
    #[arg(long)]
    pub reject_if_larger: Option<bool>,
    /// Strip subtitle tracks
    #[arg(long)]
    pub strip_subtitles: Option<bool>,
    /// Strip embedded attachments and cover art
    #[arg(long)]
    pub strip_attachments: Option<bool>,
}

#[derive(Subcommand, Debug, Clone)]
pub enum LibraryCodecCmd {
    /// List basic-mode video and/or audio codec rules for a library
    List {
        /// Library ID
        id: String,
        /// Filter list: all, video, or audio
        #[arg(long, default_value = "all", value_parser = ["all", "video", "audio"])]
        kind: String,
    },
    /// Add a codec rule to the library's basic video or audio codec list
    Add {
        /// Library ID
        id: String,
        /// Codec name (e.g. hevc, h264, av1, flac, aac, mp3, opus)
        codec: String,
        /// Rule list: video or audio
        #[arg(long, default_value = "video", value_parser = ["video", "audio"])]
        kind: String,
        /// Add the rule in disabled state while preserving its value
        #[arg(long)]
        disabled: bool,
        /// Optional comment describing this rule
        #[arg(long)]
        comment: Option<String>,
    },
    /// Remove a codec rule from the library's basic video or audio codec list
    Remove {
        /// Library ID
        id: String,
        /// Codec name to remove
        codec: String,
        /// Rule list: video or audio
        #[arg(long, default_value = "video", value_parser = ["video", "audio"])]
        kind: String,
    },
    /// Update activation state or comment of an existing codec rule
    Set {
        /// Library ID
        id: String,
        /// Codec name to update
        codec: String,
        /// Rule list: video or audio
        #[arg(long, default_value = "video", value_parser = ["video", "audio"])]
        kind: String,
        /// Explicitly set rule enabled state (true/false)
        #[arg(long)]
        enabled: Option<bool>,
        /// Enable the codec rule
        #[arg(long, conflicts_with_all = ["disable", "enabled"])]
        enable: bool,
        /// Disable the codec rule while preserving its value
        #[arg(long, conflicts_with_all = ["enable", "enabled"])]
        disable: bool,
        /// Update optional comment
        #[arg(long)]
        comment: Option<String>,
        /// Clear optional comment
        #[arg(long)]
        clear_comment: bool,
    },
}

async fn fetch_library(client: &HelmCtlClient, id: &str) -> Result<Library> {
    let raw = client
        .request_json(
            reqwest::Method::GET,
            &["api", "v1", "libraries", id],
            &[],
            None,
        )
        .await?;
    serde_json::from_value(raw).context("Failed to deserialize library response")
}

async fn save_library_profile(client: &HelmCtlClient, lib: &Library) -> Result<Library> {
    let body = json!({ "transcodeProfile": lib.transcode_profile });
    let raw = client
        .request_json(
            reqwest::Method::PATCH,
            &["api", "v1", "libraries", &lib.id],
            &[],
            Some(body),
        )
        .await?;
    serde_json::from_value(raw).context("Failed to deserialize updated library response")
}

fn parse_engine(raw: &str) -> Result<MediaEngine> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ffmpeg" => Ok(MediaEngine::Ffmpeg),
        "handbrake" => Ok(MediaEngine::Handbrake),
        "mkvtoolnix" => Ok(MediaEngine::Mkvtoolnix),
        other => Err(anyhow!(
            "Unsupported encoder '{other}' (expected ffmpeg, handbrake, or mkvtoolnix)"
        )),
    }
}

fn parse_hw_accel(raw: &str) -> Result<HwAccelPreference> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(HwAccelPreference::Auto),
        "nvenc" => Ok(HwAccelPreference::Nvenc),
        "vaapi" => Ok(HwAccelPreference::Vaapi),
        "qsv" => Ok(HwAccelPreference::Qsv),
        "amf" => Ok(HwAccelPreference::Amf),
        "videotoolbox" => Ok(HwAccelPreference::Videotoolbox),
        "cpu" => Ok(HwAccelPreference::Cpu),
        other => Err(anyhow!("Unsupported hw_accel '{other}'")),
    }
}

fn hw_accel_label(hw: HwAccelPreference) -> &'static str {
    match hw {
        HwAccelPreference::Auto => "auto",
        HwAccelPreference::Nvenc => "nvenc",
        HwAccelPreference::Vaapi => "vaapi",
        HwAccelPreference::Qsv => "qsv",
        HwAccelPreference::Amf => "amf",
        HwAccelPreference::Videotoolbox => "videotoolbox",
        HwAccelPreference::Cpu => "cpu",
    }
}

fn format_basic_summary(lib: &Library) -> String {
    let p = &lib.transcode_profile;
    let f = &p.filter;
    let a = &p.audio_policy;
    let mut lines = vec![
        format!("Library {} ({})", lib.name, lib.id),
        format!(
            "  Mode            : {} (flow={})",
            if p.enabled { "enabled" } else { "disabled" },
            lib.flow_id.as_deref().unwrap_or("none")
        ),
        format!(
            "  Encoder         : {} ({})",
            p.engine.as_str(),
            p.command_mode.as_str()
        ),
        format!(
            "  Video Target    : codec={} · container={} · hw={} · quality={} · preset={}",
            p.target_codec,
            p.target_container,
            hw_accel_label(p.hw_accel),
            p.quality,
            p.preset
        ),
        format!(
            "  Audio Mode      : {} · skipIfTarget={} · rejectIfLarger={}",
            p.audio_mode, p.skip_if_already_target_codec, p.reject_if_larger
        ),
        format!(
            "  Input Args      : {}",
            if p.input_args.is_empty() {
                "(none)".to_string()
            } else {
                p.input_args.join(" ")
            }
        ),
        format!(
            "  Output/Args     : {}",
            if p.extra_args.is_empty() {
                "(none)".to_string()
            } else {
                p.extra_args.join(" ")
            }
        ),
    ];
    if p.engine == MediaEngine::Handbrake
        || p.handbrake_preset.is_some()
        || p.handbrake_preset_json.is_some()
    {
        lines.push(format!(
            "  HandBrake Preset: {} (json={})",
            p.handbrake_preset.as_deref().unwrap_or("(none)"),
            if p.handbrake_preset_json.is_some() {
                "imported"
            } else {
                "none"
            }
        ));
    }
    lines.push(format!(
        "  Video Codecs    : mode={} · {} rule(s)",
        f.video_codecs_mode.as_str(),
        f.video_codecs.len()
    ));
    lines.push(format!(
        "  Video Bounds    : size={:?}..={:?} MiB · height={:?}..={:?}px · width={:?}..={:?}px",
        f.video_size_min_mb,
        f.video_size_max_mb,
        f.video_height_min,
        f.video_height_max,
        f.video_width_min,
        f.video_width_max
    ));
    lines.push(format!(
        "  Audio Codecs    : mode={} · {} rule(s) · size={:?}..={:?} MiB",
        f.audio_codecs_mode.as_str(),
        f.audio_codecs.len(),
        f.audio_size_min_mb,
        f.audio_size_max_mb
    ));
    lines.push(format!(
        "  Audio Policy    : {} · codec={} · container={} · bitrate={} · customOnly={}",
        if a.enabled { "enabled" } else { "disabled" },
        a.target_codec,
        a.target_container,
        a.bitrate.as_deref().unwrap_or("default"),
        a.custom_args_only
    ));
    lines.join("\n")
}

pub async fn run_library_basic(client: &HelmCtlClient, cmd: LibraryBasicCmd) -> Result<CtlOutput> {
    match cmd {
        LibraryBasicCmd::Show { id } => {
            let lib = fetch_library(client, &id).await?;
            Ok(CtlOutput {
                json: json!({
                    "libraryId": lib.id,
                    "libraryName": lib.name,
                    "flowId": lib.flow_id,
                    "transcodeProfile": lib.transcode_profile,
                }),
                human: format_basic_summary(&lib),
            })
        }
        LibraryBasicCmd::Set(args) => {
            let mut lib = fetch_library(client, &args.id).await?;
            let p = &mut lib.transcode_profile;

            if let Some(v) = args.enabled {
                p.enabled = v;
            }
            if let Some(enc) = args.encoder.as_deref() {
                p.engine = parse_engine(enc)?;
            }
            if let Some(mode) = args.command_mode.as_deref() {
                p.command_mode =
                    BasicCommandMode::from_str_strict(mode).map_err(anyhow::Error::msg)?;
            }
            if let Some(codec) = args.codec {
                p.target_codec = codec;
            }
            if let Some(container) = args.container {
                p.target_container = container;
            }
            if let Some(hw) = args.hw_accel.as_deref() {
                p.hw_accel = parse_hw_accel(hw)?;
            }
            if let Some(q) = args.quality {
                p.quality = q;
            }
            if let Some(preset) = args.preset {
                if p.engine == MediaEngine::Handbrake && args.handbrake_preset.is_none() {
                    p.handbrake_preset = Some(preset);
                } else {
                    p.preset = preset;
                }
            }
            if let Some(hb_preset) = args.handbrake_preset {
                p.handbrake_preset = Some(hb_preset);
            }
            if args.clear_handbrake_preset_json {
                p.handbrake_preset_json = None;
            }
            if let Some(path) = args.handbrake_preset_file {
                let raw = tokio::fs::read_to_string(&path).await.with_context(|| {
                    format!("Failed to read HandBrake preset JSON {}", path.display())
                })?;
                p.handbrake_preset_json = Some(raw);
            }
            if let Some(am) = args.audio_mode {
                p.audio_mode = am;
            }
            if args.clear_input_args {
                p.input_args.clear();
            }
            if args.clear_args {
                p.extra_args.clear();
            }
            if let Some(raw_args) = args.args.as_deref() {
                if p.engine == MediaEngine::Ffmpeg && raw_args.contains("<io>") {
                    let (inp, out) = split_ffmpeg_io_args(raw_args).map_err(anyhow::Error::msg)?;
                    p.input_args = inp;
                    p.extra_args = out;
                } else {
                    p.extra_args = split_shell_args(raw_args).map_err(anyhow::Error::msg)?;
                }
            }
            if let Some(raw_in) = args.input_args.as_deref() {
                p.input_args = split_shell_args(raw_in).map_err(anyhow::Error::msg)?;
            }
            if let Some(mode) = args.video_codecs_mode.as_deref() {
                p.filter.video_codecs_mode =
                    CodecFilterMode::from_str_strict(mode).map_err(anyhow::Error::msg)?;
            }
            if let Some(mode) = args.audio_codecs_mode.as_deref() {
                p.filter.audio_codecs_mode =
                    CodecFilterMode::from_str_strict(mode).map_err(anyhow::Error::msg)?;
            }
            if args.clear_video_size_bounds {
                p.filter.video_size_min_mb = None;
                p.filter.video_size_max_mb = None;
            }
            if let Some(v) = args.video_size_min_mb {
                p.filter.video_size_min_mb = Some(v);
            }
            if let Some(v) = args.video_size_max_mb {
                p.filter.video_size_max_mb = Some(v);
            }
            if args.clear_video_height_bounds {
                p.filter.video_height_min = None;
                p.filter.video_height_max = None;
            }
            if let Some(v) = args.video_height_min {
                p.filter.video_height_min = Some(v);
            }
            if let Some(v) = args.video_height_max {
                p.filter.video_height_max = Some(v);
            }
            if args.clear_video_width_bounds {
                p.filter.video_width_min = None;
                p.filter.video_width_max = None;
            }
            if let Some(v) = args.video_width_min {
                p.filter.video_width_min = Some(v);
            }
            if let Some(v) = args.video_width_max {
                p.filter.video_width_max = Some(v);
            }
            if args.clear_audio_size_bounds {
                p.filter.audio_size_min_mb = None;
                p.filter.audio_size_max_mb = None;
            }
            if let Some(v) = args.audio_size_min_mb {
                p.filter.audio_size_min_mb = Some(v);
            }
            if let Some(v) = args.audio_size_max_mb {
                p.filter.audio_size_max_mb = Some(v);
            }
            if let Some(v) = args.audio_policy_enabled {
                p.audio_policy.enabled = v;
            }
            if let Some(v) = args.audio_codec {
                p.audio_policy.target_codec = v;
            }
            if let Some(v) = args.audio_container {
                p.audio_policy.target_container = v;
            }
            if let Some(v) = args.audio_bitrate {
                p.audio_policy.bitrate = Some(v);
            }
            if let Some(v) = args.audio_channels {
                p.audio_policy.channels = Some(v);
            }
            if let Some(v) = args.audio_sample_rate {
                p.audio_policy.sample_rate = Some(v);
            }
            if let Some(raw_aargs) = args.audio_args.as_deref() {
                if raw_aargs.contains("<io>") {
                    let (inp, out) = split_ffmpeg_io_args(raw_aargs).map_err(anyhow::Error::msg)?;
                    p.audio_policy.input_args = inp;
                    p.audio_policy.extra_args = out;
                } else {
                    p.audio_policy.extra_args =
                        split_shell_args(raw_aargs).map_err(anyhow::Error::msg)?;
                }
            }
            if let Some(raw_ain) = args.audio_input_args.as_deref() {
                p.audio_policy.input_args =
                    split_shell_args(raw_ain).map_err(anyhow::Error::msg)?;
            }
            if let Some(v) = args.audio_custom_args_only {
                p.audio_policy.custom_args_only = v;
            }
            if let Some(v) = args.skip_if_target {
                p.skip_if_already_target_codec = v;
            }
            if let Some(v) = args.reject_if_larger {
                p.reject_if_larger = v;
            }
            if let Some(v) = args.strip_subtitles {
                p.strip_subtitles = v;
            }
            if let Some(v) = args.strip_attachments {
                p.strip_attachments = v;
            }

            p.normalize();
            p.validate().map_err(anyhow::Error::msg)?;

            let updated = save_library_profile(client, &lib).await?;
            Ok(CtlOutput {
                json: json!({
                    "libraryId": updated.id,
                    "libraryName": updated.name,
                    "transcodeProfile": updated.transcode_profile,
                }),
                human: format!(
                    "Updated basic processing policy:\n{}",
                    format_basic_summary(&updated)
                ),
            })
        }
    }
}

fn format_codec_list(lib: &Library, kind: &str) -> String {
    let f = &lib.transcode_profile.filter;
    let mut lines = vec![format!("Codec rules for {} ({})", lib.name, lib.id)];
    if kind == "all" || kind == "video" {
        lines.push(format!("  Video ({}):", f.video_codecs_mode.as_str()));
        if f.video_codecs.is_empty() {
            lines.push("    (none)".to_string());
        } else {
            for r in &f.video_codecs {
                let state = if r.enabled { "enabled" } else { "disabled" };
                let note = r
                    .comment
                    .as_deref()
                    .map(|c| format!(" — {c}"))
                    .unwrap_or_default();
                lines.push(format!("    - {} [{state}]{note}", r.codec));
            }
        }
    }
    if kind == "all" || kind == "audio" {
        lines.push(format!("  Audio ({}):", f.audio_codecs_mode.as_str()));
        if f.audio_codecs.is_empty() {
            lines.push("    (none)".to_string());
        } else {
            for r in &f.audio_codecs {
                let state = if r.enabled { "enabled" } else { "disabled" };
                let note = r
                    .comment
                    .as_deref()
                    .map(|c| format!(" — {c}"))
                    .unwrap_or_default();
                lines.push(format!("    - {} [{state}]{note}", r.codec));
            }
        }
    }
    lines.join("\n")
}

pub async fn run_library_codec(client: &HelmCtlClient, cmd: LibraryCodecCmd) -> Result<CtlOutput> {
    match cmd {
        LibraryCodecCmd::List { id, kind } => {
            let lib = fetch_library(client, &id).await?;
            let f = &lib.transcode_profile.filter;
            Ok(CtlOutput {
                json: json!({
                    "libraryId": lib.id,
                    "libraryName": lib.name,
                    "videoCodecsMode": f.video_codecs_mode,
                    "videoCodecs": f.video_codecs,
                    "audioCodecsMode": f.audio_codecs_mode,
                    "audioCodecs": f.audio_codecs,
                }),
                human: format_codec_list(&lib, &kind),
            })
        }
        LibraryCodecCmd::Add {
            id,
            codec,
            kind,
            disabled,
            comment,
        } => {
            let mut lib = fetch_library(client, &id).await?;
            let is_audio = kind == "audio";
            let norm = if is_audio {
                canonical_audio_codec(&codec)
            } else {
                canonical_video_codec(&codec)
            };
            if norm.is_empty() {
                return Err(anyhow!("Codec name cannot be empty"));
            }
            let list = if is_audio {
                &mut lib.transcode_profile.filter.audio_codecs
            } else {
                &mut lib.transcode_profile.filter.video_codecs
            };
            if list.iter().any(|r| r.codec == norm) {
                return Err(anyhow!(
                    "Codec rule '{norm}' already exists in {kind} codec list; use 'codec set' to modify it"
                ));
            }
            list.push(CodecFilterRule {
                codec: norm.clone(),
                enabled: !disabled,
                comment: comment
                    .map(|c| c.trim().to_string())
                    .filter(|c| !c.is_empty()),
            });
            lib.transcode_profile.normalize();
            lib.transcode_profile
                .validate()
                .map_err(anyhow::Error::msg)?;
            let updated = save_library_profile(client, &lib).await?;
            let f = &updated.transcode_profile.filter;
            Ok(CtlOutput {
                json: json!({
                    "libraryId": updated.id,
                    "kind": kind,
                    "added": norm,
                    "enabled": !disabled,
                    "videoCodecsMode": f.video_codecs_mode,
                    "videoCodecs": f.video_codecs,
                    "audioCodecsMode": f.audio_codecs_mode,
                    "audioCodecs": f.audio_codecs,
                }),
                human: format!(
                    "Added {kind} codec rule '{norm}' ({})\n{}",
                    if disabled { "disabled" } else { "enabled" },
                    format_codec_list(&updated, &kind)
                ),
            })
        }
        LibraryCodecCmd::Remove { id, codec, kind } => {
            let mut lib = fetch_library(client, &id).await?;
            let is_audio = kind == "audio";
            let norm = if is_audio {
                canonical_audio_codec(&codec)
            } else {
                canonical_video_codec(&codec)
            };
            let list = if is_audio {
                &mut lib.transcode_profile.filter.audio_codecs
            } else {
                &mut lib.transcode_profile.filter.video_codecs
            };
            let before = list.len();
            list.retain(|r| r.codec != norm);
            if list.len() == before {
                return Err(anyhow!(
                    "Codec rule '{norm}' not found in {kind} codec list"
                ));
            }
            let updated = save_library_profile(client, &lib).await?;
            let f = &updated.transcode_profile.filter;
            Ok(CtlOutput {
                json: json!({
                    "libraryId": updated.id,
                    "kind": kind,
                    "removed": norm,
                    "videoCodecsMode": f.video_codecs_mode,
                    "videoCodecs": f.video_codecs,
                    "audioCodecsMode": f.audio_codecs_mode,
                    "audioCodecs": f.audio_codecs,
                }),
                human: format!(
                    "Removed {kind} codec rule '{norm}'\n{}",
                    format_codec_list(&updated, &kind)
                ),
            })
        }
        LibraryCodecCmd::Set {
            id,
            codec,
            kind,
            enabled,
            enable,
            disable,
            comment,
            clear_comment,
        } => {
            let mut lib = fetch_library(client, &id).await?;
            let is_audio = kind == "audio";
            let norm = if is_audio {
                canonical_audio_codec(&codec)
            } else {
                canonical_video_codec(&codec)
            };
            let next_enabled = if let Some(v) = enabled {
                Some(v)
            } else if enable {
                Some(true)
            } else if disable {
                Some(false)
            } else {
                None
            };
            if next_enabled.is_none() && comment.is_none() && !clear_comment {
                return Err(anyhow!(
                    "Specify --enabled <true|false>, --enable, --disable, --comment, or --clear-comment"
                ));
            }
            let list = if is_audio {
                &mut lib.transcode_profile.filter.audio_codecs
            } else {
                &mut lib.transcode_profile.filter.video_codecs
            };
            let rule = list
                .iter_mut()
                .find(|r| r.codec == norm)
                .ok_or_else(|| anyhow!("Codec rule '{norm}' not found in {kind} codec list"))?;
            if let Some(v) = next_enabled {
                rule.enabled = v;
            }
            if clear_comment {
                rule.comment = None;
            }
            if let Some(c) = comment {
                rule.comment = Some(c.trim().to_string()).filter(|s| !s.is_empty());
            }
            let resulting_enabled = rule.enabled;
            let updated = save_library_profile(client, &lib).await?;
            let f = &updated.transcode_profile.filter;
            Ok(CtlOutput {
                json: json!({
                    "libraryId": updated.id,
                    "kind": kind,
                    "codec": norm,
                    "enabled": resulting_enabled,
                    "videoCodecsMode": f.video_codecs_mode,
                    "videoCodecs": f.video_codecs,
                    "audioCodecsMode": f.audio_codecs_mode,
                    "audioCodecs": f.audio_codecs,
                }),
                human: format!(
                    "Updated {kind} codec rule '{norm}' ({})\n{}",
                    if resulting_enabled {
                        "enabled"
                    } else {
                        "disabled"
                    },
                    format_codec_list(&updated, &kind)
                ),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use clap::Parser;
    use helm_core::CreateLibraryRequest;
    use helm_db::Database;
    use helm_server::auth::LoginRateLimiter;
    use helm_server::oidc::OidcStateStore;
    use helm_server::scanner::FolderWatchManager;
    use helm_server::{build_router, AppState, BackupCoordinator};
    use helm_worker::WorkerManager;
    use tempfile::tempdir;
    use tokio::sync::broadcast;

    use super::*;
    use crate::ctl::{execute_ctl, CtlAction, CtlArgs, LibrariesCmd};

    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        ctl: CtlArgs,
    }

    #[test]
    fn clap_parses_library_alias_and_reference_flags() {
        let parsed = TestCli::try_parse_from([
            "ctl",
            "--json",
            "library",
            "basic",
            "set",
            "lib-1",
            "--encoder",
            "ffmpeg",
            "--container",
            "original",
            "--args",
            "-hwaccel cuda <io> -c:v hevc_nvenc -cq 24",
            "--video-codecs-mode",
            "include",
            "--audio-codecs-mode",
            "exclude",
        ])
        .unwrap();
        assert!(parsed.ctl.json);
        match parsed.ctl.action {
            CtlAction::Libraries {
                cmd:
                    LibrariesCmd::Basic {
                        cmd: LibraryBasicCmd::Set(a),
                    },
            } => {
                assert_eq!(a.id, "lib-1");
                assert_eq!(a.encoder.as_deref(), Some("ffmpeg"));
                assert_eq!(a.container.as_deref(), Some("original"));
                assert_eq!(a.video_codecs_mode.as_deref(), Some("include"));
                assert_eq!(a.audio_codecs_mode.as_deref(), Some("exclude"));
            }
            other => panic!("unexpected parse: {other:?}"),
        }

        let parsed_codec = TestCli::try_parse_from([
            "ctl",
            "library",
            "codec",
            "set",
            "lib-1",
            "flac",
            "--kind",
            "audio",
            "--disable",
        ])
        .unwrap();
        assert!(matches!(
            parsed_codec.ctl.action,
            CtlAction::Libraries {
                cmd: LibrariesCmd::Codec {
                    cmd: LibraryCodecCmd::Set { disable: true, .. }
                }
            }
        ));
    }

    async fn spawn_disposable_server() -> (tempfile::TempDir, String, Library) {
        let dir = tempdir().unwrap();
        let src = dir.path().join("media");
        let cache = dir.path().join("cache");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&cache).unwrap();

        let db = Database::connect(&dir.path().join("helm.db"))
            .await
            .unwrap();
        let req: CreateLibraryRequest = serde_json::from_value(json!({
            "name": "Test Basic Lib",
            "sourcePaths": [src.to_string_lossy()],
            "cacheDir": cache.to_string_lossy(),
            "folderWatch": false,
            "paused": true,
            "stagingMode": true,
            "healthCheckMode": "off"
        }))
        .unwrap();
        let lib = db.create_library(req).await.unwrap();

        let (events_tx, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events_tx.clone(),
            dir.path().to_path_buf(),
            "test-library-basic".into(),
        )
        .await
        .unwrap();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events_tx.clone(),
            Arc::new(|| {}),
            workers.clone(),
        );
        let state = AppState {
            auth_runtime: Default::default(),
            runtime: helm_server::runtime::RuntimeContext::for_tests(dir.path()),
            db,
            workers,
            watchers,
            events: events_tx,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "test-library-basic".into(),
            login_limiter: LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: OidcStateStore::default(),
        };
        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (dir, format!("http://{addr}"), lib)
    }

    #[tokio::test]
    async fn cli_library_basic_and_codec_commands_end_to_end() {
        let (_dir, base, lib) = spawn_disposable_server().await;

        // 1. library basic show
        let shown = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Basic {
                    cmd: LibraryBasicCmd::Show { id: lib.id.clone() },
                },
            },
        })
        .await
        .unwrap();
        assert_eq!(shown.json["libraryId"], lib.id);
        assert_eq!(shown.json["transcodeProfile"]["engine"], "ffmpeg");
        assert!(shown.human.contains("Test Basic Lib"));

        // 2. library basic set with --encoder, --container, --args (<io>), --video-codecs-mode, --audio-codecs-mode, bounds, audio policy
        let updated = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Basic {
                    cmd: LibraryBasicCmd::Set(LibraryBasicSetArgs {
                        id: lib.id.clone(),
                        encoder: Some("ffmpeg".to_string()),
                        command_mode: Some("custom_args".to_string()),
                        container: Some("original".to_string()),
                        args: Some("-threads 2 <io> -c:v libx265 -crf 24 -c:a copy".to_string()),
                        video_codecs_mode: Some("include".to_string()),
                        audio_codecs_mode: Some("exclude".to_string()),
                        video_size_min_mb: Some(5.0),
                        video_size_max_mb: Some(500.0),
                        video_height_min: Some(720),
                        video_height_max: Some(1080),
                        video_width_min: Some(1280),
                        video_width_max: Some(1920),
                        audio_size_min_mb: Some(1.0),
                        audio_size_max_mb: Some(50.0),
                        audio_policy_enabled: Some(true),
                        audio_codec: Some("opus".to_string()),
                        audio_container: Some("ogg".to_string()),
                        audio_bitrate: Some("128k".to_string()),
                        ..Default::default()
                    }),
                },
            },
        })
        .await
        .unwrap();
        let tp = &updated.json["transcodeProfile"];
        assert_eq!(tp["commandMode"], "custom_args");
        assert_eq!(tp["targetContainer"], "original");
        assert_eq!(tp["inputArgs"], json!(["-threads", "2"]));
        assert_eq!(
            tp["extraArgs"],
            json!(["-c:v", "libx265", "-crf", "24", "-c:a", "copy"])
        );
        assert_eq!(tp["filter"]["videoCodecsMode"], "include");
        assert_eq!(tp["filter"]["audioCodecsMode"], "exclude");
        assert_eq!(tp["filter"]["videoWidthMin"], 1280);
        assert_eq!(tp["audioPolicy"]["enabled"], true);
        assert_eq!(tp["audioPolicy"]["targetCodec"], "opus");
        assert_eq!(tp["audioPolicy"]["targetContainer"], "ogg");

        // 3. library codec add (video + audio)
        let add_v1 = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Codec {
                    cmd: LibraryCodecCmd::Add {
                        id: lib.id.clone(),
                        codec: "h264".to_string(),
                        kind: "video".to_string(),
                        disabled: false,
                        comment: Some("Legacy AVC".to_string()),
                    },
                },
            },
        })
        .await
        .unwrap();
        assert_eq!(add_v1.json["added"], "h264");

        let _ = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Codec {
                    cmd: LibraryCodecCmd::Add {
                        id: lib.id.clone(),
                        codec: "vp9".to_string(),
                        kind: "video".to_string(),
                        disabled: false,
                        comment: None,
                    },
                },
            },
        })
        .await
        .unwrap();

        let add_a = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Codec {
                    cmd: LibraryCodecCmd::Add {
                        id: lib.id.clone(),
                        codec: "flac".to_string(),
                        kind: "audio".to_string(),
                        disabled: false,
                        comment: Some("Keep lossless".to_string()),
                    },
                },
            },
        })
        .await
        .unwrap();
        assert_eq!(add_a.json["added"], "flac");

        // 4. library codec set --disable preserves value
        let disabled_a = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Codec {
                    cmd: LibraryCodecCmd::Set {
                        id: lib.id.clone(),
                        codec: "flac".to_string(),
                        kind: "audio".to_string(),
                        enabled: None,
                        enable: false,
                        disable: true,
                        comment: None,
                        clear_comment: false,
                    },
                },
            },
        })
        .await
        .unwrap();
        assert_eq!(disabled_a.json["enabled"], false);
        assert_eq!(disabled_a.json["audioCodecs"][0]["codec"], "flac");
        assert_eq!(disabled_a.json["audioCodecs"][0]["enabled"], false);

        // 5. library codec remove
        let removed_v = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Codec {
                    cmd: LibraryCodecCmd::Remove {
                        id: lib.id.clone(),
                        codec: "vp9".to_string(),
                        kind: "video".to_string(),
                    },
                },
            },
        })
        .await
        .unwrap();
        assert_eq!(removed_v.json["removed"], "vp9");
        assert_eq!(removed_v.json["videoCodecs"].as_array().unwrap().len(), 1);

        // 6. library codec list
        let listed = execute_ctl(CtlArgs {
            ca_cert: None,
            server: Some(base.clone()),
            token: None,
            profile: None,
            config_file: None,
            timeout: None,
            verbose: false,
            output: None,
            yes: true,
            no_input: true,
            api_key: None,
            json: true,
            action: CtlAction::Libraries {
                cmd: LibrariesCmd::Codec {
                    cmd: LibraryCodecCmd::List {
                        id: lib.id.clone(),
                        kind: "all".to_string(),
                    },
                },
            },
        })
        .await
        .unwrap();
        assert_eq!(listed.json["videoCodecs"][0]["codec"], "h264");
        assert_eq!(listed.json["audioCodecs"][0]["codec"], "flac");
        assert_eq!(listed.json["audioCodecs"][0]["enabled"], false);
        assert!(listed.human.contains("flac [disabled]"));
    }
}
