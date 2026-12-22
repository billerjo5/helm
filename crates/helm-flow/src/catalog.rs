use std::collections::{HashMap, HashSet, VecDeque};

use helm_core::{
    BlockDefinition, BlockInputField, BlockPort, BlockSelectOption, FlowGraph, FlowNode,
    FlowRecord, HwAccelPreference, MediaEngine, NodeCapabilities, TranscodeProfile,
};
use helm_media::profile_uses_gpu;
use regex::RegexBuilder;
use serde_json::json;

pub const MAX_SUBFLOW_DEPTH: usize = 8;

fn opt(value: &str, label: &str) -> BlockSelectOption {
    BlockSelectOption {
        value: value.to_string(),
        label: label.to_string(),
    }
}

fn port(id: &str, label: &str, tone: &str) -> BlockPort {
    BlockPort {
        id: id.to_string(),
        label: label.to_string(),
        tone: tone.to_string(),
    }
}

fn text_field(key: &str, label: &str, default: &str, placeholder: &str, help: Option<&str>) -> BlockInputField {
    BlockInputField {
        key: key.to_string(),
        label: label.to_string(),
        input_type: "text".to_string(),
        default_value: json!(default),
        placeholder: Some(placeholder.to_string()),
        help: help.map(str::to_string),
        options: vec![],
    }
}

fn number_field(key: &str, label: &str, default: f64, help: Option<&str>) -> BlockInputField {
    BlockInputField {
        key: key.to_string(),
        label: label.to_string(),
        input_type: "number".to_string(),
        default_value: json!(default),
        placeholder: None,
        help: help.map(str::to_string),
        options: vec![],
    }
}

fn switch_field(key: &str, label: &str, default: bool, help: Option<&str>) -> BlockInputField {
    BlockInputField {
        key: key.to_string(),
        label: label.to_string(),
        input_type: "switch".to_string(),
        default_value: json!(default),
        placeholder: None,
        help: help.map(str::to_string),
        options: vec![],
    }
}

fn select_field(
    key: &str,
    label: &str,
    default: &str,
    options: Vec<BlockSelectOption>,
    help: Option<&str>,
) -> BlockInputField {
    BlockInputField {
        key: key.to_string(),
        label: label.to_string(),
        input_type: "select".to_string(),
        default_value: json!(default),
        placeholder: None,
        help: help.map(str::to_string),
        options,
    }
}

fn flow_select_field(key: &str, label: &str, help: Option<&str>) -> BlockInputField {
    BlockInputField {
        key: key.to_string(),
        label: label.to_string(),
        input_type: "flow_select".to_string(),
        default_value: json!(""),
        placeholder: Some("Select a saved Flow...".to_string()),
        help: help.map(str::to_string),
        options: vec![],
    }
}

pub fn builtin_blocks() -> Vec<BlockDefinition> {
    vec![
        // ── Entry & Control ─────────────────────────────────────────────────
        BlockDefinition {
            block_type: "input_file".into(),
            name: "Input File".into(),
            category: "entry".into(),
            description: "Flow entry point receiving the queued media file and its ffprobe metadata.".into(),
            has_input: false,
            inputs: vec![],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "stop_skip".into(),
            name: "Stop / Skip File".into(),
            category: "control".into(),
            description: "End the flow cleanly without modifying the original file (marks file Skipped).".into(),
            has_input: true,
            inputs: vec![text_field(
                "reason",
                "Reason Note",
                "Already matches target criteria",
                "Why this branch skipped the file",
                None,
            )],
            outputs: vec![],
        },
        BlockDefinition {
            block_type: "fail_flow".into(),
            name: "Fail Flow".into(),
            category: "control".into(),
            description: "Abort the flow with an error message (marks file Error).".into(),
            has_input: true,
            inputs: vec![text_field(
                "message",
                "Error Message",
                "Flow condition failed",
                "Error summary recorded on the job",
                None,
            )],
            outputs: vec![],
        },
        BlockDefinition {
            block_type: "comment".into(),
            name: "Comment / Passthrough".into(),
            category: "control".into(),
            description: "Annotate a flow section and pass execution straight through.".into(),
            has_input: true,
            inputs: vec![BlockInputField {
                key: "note".into(),
                label: "Note".into(),
                input_type: "textarea".into(),
                default_value: json!(""),
                placeholder: Some("Document this branch...".to_string()),
                help: None,
                options: vec![],
            }],
            outputs: vec![port("out", "Next", "slate")],
        },
        BlockDefinition {
            block_type: "sub_flow".into(),
            name: "Call Sub-Flow".into(),
            category: "control".into(),
            description: "Invoke another saved Flow as a reusable stage. Chains the current working file (or resets to the original source) and branches on Completed, Skipped, or Error.".into(),
            has_input: true,
            inputs: vec![
                flow_select_field(
                    "flowId",
                    "Target Sub-Flow",
                    Some("Select another saved Flow to invoke. Self-calls and recursive cycles are blocked."),
                ),
                select_field(
                    "inputSource",
                    "Input File Passed to Sub-Flow",
                    "working",
                    vec![
                        opt("working", "Current Working File (Chain Stages)"),
                        opt("original", "Original Library Source (Fresh Start)"),
                    ],
                    Some("Chain stages by passing the current working file, or start fresh from the original source."),
                ),
                switch_field(
                    "propagateCommit",
                    "Propagate Replace / Stage action to parent",
                    false,
                    Some("When off (default), sub-flow commits return to the parent so you can chain further stages."),
                ),
            ],
            outputs: vec![
                port("done", "Completed", "emerald"),
                port("skipped", "Skipped", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "retry_sub_flow".into(),
            name: "Bounded Retry / Step-Down Loop".into(),
            category: "control".into(),
            description: "Run a Sub-Flow up to N times from the pre-loop file snapshot (zero generational loss), optionally stepping CRF/CQ quality on each retry until it passes.".into(),
            has_input: true,
            inputs: vec![
                flow_select_field(
                    "flowId",
                    "Target Sub-Flow",
                    Some("Sub-Flow to attempt repeatedly. Succeeds when the sub-flow completes without Fail Flow or unhandled error."),
                ),
                number_field(
                    "maxAttempts",
                    "Max Attempts (1–10)",
                    3.0,
                    Some("Hard upper bound on loop iterations."),
                ),
                number_field(
                    "qualityStep",
                    "Quality Step per Retry (CRF/CQ delta)",
                    -2.0,
                    Some("Added to FFmpeg/HandBrake quality on each retry (e.g. -2 lowers CRF/CQ for higher quality; 0 = plain retry)."),
                ),
                number_field(
                    "minQuality",
                    "Min Quality Floor (0–51)",
                    14.0,
                    Some("Lower bound clamp for adjusted CRF/CQ."),
                ),
                number_field(
                    "maxQuality",
                    "Max Quality Ceiling (0–51)",
                    36.0,
                    Some("Upper bound clamp for adjusted CRF/CQ."),
                ),
                switch_field(
                    "retryOnSkip",
                    "Retry when Sub-Flow hits Stop / Skip",
                    false,
                    Some("When off, Stop / Skip exits the loop immediately via the Skipped port."),
                ),
                switch_field(
                    "propagateCommit",
                    "Propagate Replace / Stage action to parent",
                    false,
                    Some("When on, a winning attempt's Replace/Stage action is carried into the parent flow."),
                ),
            ],
            outputs: vec![
                port("pass", "Passed", "emerald"),
                port("skipped", "Skipped", "amber"),
                port("exhausted", "Exhausted / Failed", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "repeat_until_stable".into(),
            name: "Repeat Sub-Flow Until Compliant".into(),
            category: "control".into(),
            description: "Repeatedly run a Sub-Flow on the evolving working file until it completes with no change or skips, up to a finite cycle cap.".into(),
            has_input: true,
            inputs: vec![
                flow_select_field(
                    "flowId",
                    "Target Sub-Flow",
                    Some("Sub-Flow ruleset rechecked each cycle until compliant or maxCycles is reached."),
                ),
                number_field(
                    "maxCycles",
                    "Max Cycles (1–10)",
                    4.0,
                    Some("Finite upper bound on compliance cycles."),
                ),
                switch_field(
                    "stopOnSkip",
                    "Converge when Sub-Flow hits Stop / Skip",
                    true,
                    Some("Treat Stop / Skip inside a cycle as compliant and exit via Converged."),
                ),
                switch_field(
                    "stopOnNoChange",
                    "Converge when cycle makes no file change",
                    true,
                    Some("Exit via Converged when a full cycle completes without modifying the working file."),
                ),
                switch_field(
                    "stopAfterFirstChange",
                    "Stop immediately after first modifying cycle",
                    false,
                    Some("Break out of the cycle loop as soon as one cycle produces a modified working file."),
                ),
                switch_field(
                    "propagateCommit",
                    "Propagate Replace / Stage action to parent",
                    false,
                    None,
                ),
            ],
            outputs: vec![
                port("converged", "Compliant / Converged", "emerald"),
                port("max_cycles", "Max Cycles Reached", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "reset_working_file".into(),
            name: "Reset Working File to Original".into(),
            category: "control".into(),
            description: "Restore the working file reference back to the original library source on a normal path so a second leg can start from the original hash.".into(),
            has_input: true,
            inputs: vec![],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "check_processing_state".into(),
            name: "Check Processing State".into(),
            category: "control".into(),
            description: "Branch depending on whether the working file has already been modified in this flow or an earlier compliance cycle.".into(),
            has_input: true,
            inputs: vec![],
            outputs: vec![
                port("processed", "Already Processed", "emerald"),
                port("unprocessed", "Not Yet Processed", "amber"),
            ],
        },
        // ── Conditions ──────────────────────────────────────────────────────
        BlockDefinition {
            block_type: "check_video_codec".into(),
            name: "Check Video Codec".into(),
            category: "condition".into(),
            description: "Branch based on whether the current working file's video stream(s) match any listed codec.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "codecs",
                    "Codecs (comma-separated)",
                    "hevc, av1",
                    "hevc, h264, av1, vp9, mpeg2video",
                    Some("Aliases like h265/hevc and h264/avc are normalized automatically."),
                ),
                select_field(
                    "streamScope",
                    "Video Stream Scope",
                    "any",
                    vec![
                        opt("any", "Any Video Stream"),
                        opt("primary", "Primary Video Stream Only"),
                        opt("all", "All Video Streams"),
                    ],
                    Some("Controls how multi-angle files with multiple video streams are evaluated."),
                ),
            ],
            outputs: vec![port("match", "Match", "emerald"), port("other", "Other", "amber")],
        },
        BlockDefinition {
            block_type: "check_resolution".into(),
            name: "Check Resolution".into(),
            category: "condition".into(),
            description: "Compare video height/width against a threshold or classify named resolution tiers (distinguishing UHD vs DCI 4K).".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "mode",
                    "Check Mode",
                    "height_threshold",
                    vec![
                        opt("height_threshold", "Height Threshold (px)"),
                        opt("width_threshold", "Width Threshold (px)"),
                        opt("resolution_class", "Named Resolution Class (480p..DCI4K/8K)"),
                    ],
                    None,
                ),
                select_field(
                    "operator",
                    "Operator",
                    "gte",
                    vec![
                        opt("gte", ">= (At least)"),
                        opt("gt", "> (Greater than)"),
                        opt("lte", "<= (At most)"),
                        opt("lt", "< (Less than)"),
                        opt("eq", "== (Equal to)"),
                    ],
                    None,
                ),
                number_field("height", "Height (px)", 1080.0, Some("Common heights: 2160, 1440, 1080, 720")),
                number_field("width", "Width (px, for Width mode)", 1920.0, None),
                text_field(
                    "resolutionClasses",
                    "Resolution Classes (comma-separated)",
                    "4KUHD",
                    "480p, 576p, 720p, 1080p, 1440p, 4KUHD, DCI4K, 8KUHD, DCI8K",
                    Some("Used in Named Resolution Class mode; distinguishes 3840x2160 (4KUHD) from 4096x2160 (DCI4K)."),
                ),
            ],
            outputs: vec![port("true", "True", "emerald"), port("false", "False", "amber")],
        },
        BlockDefinition {
            block_type: "check_hdr".into(),
            name: "Check HDR / Dolby Vision".into(),
            category: "condition".into(),
            description: "Branch on HDR format (Dolby Vision Profile 5/7/8, HDR10+, HDR10, HLG), dynamic HDR metadata, or 10-bit+ video.".into(),
            has_input: true,
            inputs: vec![select_field(
                "mode",
                "Match Mode",
                "any_hdr",
                vec![
                    opt("any_hdr", "Any HDR (DV / HDR10+ / HDR10 / HLG)"),
                    opt("dv_or_hdr10_plus", "Any Dynamic HDR (Dolby Vision or HDR10+)"),
                    opt("dolby_vision", "Dolby Vision (Any Profile)"),
                    opt("dv_profile_5", "Dolby Vision Profile 5 (No HDR10 Fallback)"),
                    opt("dv_profile_7", "Dolby Vision Profile 7 (UHD Blu-ray FEL/MEL)"),
                    opt("dv_profile_8", "Dolby Vision Profile 8 (HDR10/HLG Compatible)"),
                    opt("hdr10_plus", "HDR10+ Dynamic Metadata (ST 2094-40)"),
                    opt("hdr10", "HDR10 (PQ / SMPTE 2084)"),
                    opt("hlg", "HLG (Hybrid Log-Gamma)"),
                    opt("10bit_plus", "10-bit or higher"),
                    opt("sdr", "SDR only"),
                ],
                None,
            )],
            outputs: vec![port("true", "True", "emerald"), port("false", "False", "amber")],
        },
        BlockDefinition {
            block_type: "check_video_properties".into(),
            name: "Check Video Properties".into(),
            category: "condition".into(),
            description: "Inspect interlacing, frame rate (FPS), duration, video-stream bitrate, bit depth, BT.2020 color space, pixel format, chapters, or embedded attachments.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "mode",
                    "Property Check",
                    "is_interlaced",
                    vec![
                        opt("is_interlaced", "Video Is Interlaced (field_order tt/bb/tb/bt)"),
                        opt("fps_gt", "Frame Rate (FPS) > Threshold"),
                        opt("fps_lt", "Frame Rate (FPS) < Threshold"),
                        opt("duration_gt", "Duration (Minutes) > Threshold"),
                        opt("duration_lt", "Duration (Minutes) < Threshold"),
                        opt("video_bitrate_gt", "Video Stream Bitrate (Mbps) > Threshold"),
                        opt("video_bitrate_lt", "Video Stream Bitrate (Mbps) < Threshold"),
                        opt("bit_depth_gte", "Video Bit Depth >= Threshold"),
                        opt("color_space_bt2020", "Color Primaries / Space Is BT.2020"),
                        opt("has_chapters", "Has Chapter Markers"),
                        opt("has_attachments", "Has Embedded Cover Art / Attachments"),
                        opt("pix_fmt_match", "Pixel Format Contains Substring"),
                        opt("video_stream_count_gt", "Video Stream Count > Threshold"),
                    ],
                    None,
                ),
                number_field(
                    "threshold",
                    "Threshold (FPS / Mins / Mbps / Bits / Streams)",
                    30.0,
                    Some("Used for FPS, Duration (minutes), Video Bitrate (Mbps), Bit Depth, or Video Stream Count checks."),
                ),
                text_field(
                    "matchText",
                    "Match Substring (for Pixel Format)",
                    "yuv420p10",
                    "yuv420p10, yuv444p, yuv422",
                    None,
                ),
                select_field(
                    "onUnknown",
                    "When Video Bitrate Is Unknown",
                    "false",
                    vec![
                        opt("false", "Route to False"),
                        opt("error", "Fail Flow (Error)"),
                    ],
                    Some("Controls behavior when no video stream reports bitrate metadata."),
                ),
            ],
            outputs: vec![port("true", "True", "emerald"), port("false", "False", "amber")],
        },
        BlockDefinition {
            block_type: "check_hw_encoder".into(),
            name: "Check Hardware Encoder".into(),
            category: "condition".into(),
            description: "Branch dynamically based on the executing node's verified GPU/hardware encoders (e.g. av1_nvenc, hevc_nvenc, hevc_qsv, hevc_vaapi).".into(),
            has_input: true,
            inputs: vec![select_field(
                "encoder",
                "Required Hardware Encoder",
                "any_hevc_hw",
                vec![
                    opt("any_gpu", "Any Verified GPU Encoder"),
                    opt("any_hevc_hw", "Any HEVC Hardware Encoder"),
                    opt("any_av1_hw", "Any AV1 Hardware Encoder"),
                    opt("any_h264_hw", "Any H.264 Hardware Encoder"),
                    opt("hevc_nvenc", "NVIDIA HEVC NVENC (hevc_nvenc)"),
                    opt("av1_nvenc", "NVIDIA AV1 NVENC (av1_nvenc)"),
                    opt("h264_nvenc", "NVIDIA H.264 NVENC (h264_nvenc)"),
                    opt("hevc_vaapi", "Linux HEVC VAAPI (hevc_vaapi)"),
                    opt("av1_vaapi", "Linux AV1 VAAPI (av1_vaapi)"),
                    opt("h264_vaapi", "Linux H.264 VAAPI (h264_vaapi)"),
                    opt("hevc_qsv", "Intel HEVC QSV (hevc_qsv)"),
                    opt("av1_qsv", "Intel AV1 QSV (av1_qsv)"),
                    opt("h264_qsv", "Intel H.264 QSV (h264_qsv)"),
                    opt("hevc_amf", "AMD HEVC AMF (hevc_amf)"),
                    opt("av1_amf", "AMD AV1 AMF (av1_amf)"),
                    opt("hevc_videotoolbox", "Apple HEVC VideoToolbox"),
                ],
                None,
            )],
            outputs: vec![
                port("available", "Available", "emerald"),
                port("unavailable", "Unavailable", "amber"),
            ],
        },
        BlockDefinition {
            block_type: "check_container".into(),
            name: "Check Container".into(),
            category: "condition".into(),
            description: "Branch based on the current file extension / container.".into(),
            has_input: true,
            inputs: vec![text_field(
                "containers",
                "Extensions (comma-separated)",
                "mkv",
                "mkv, mp4, mov",
                None,
            )],
            outputs: vec![port("match", "Match", "emerald"), port("other", "Other", "amber")],
        },
        BlockDefinition {
            block_type: "check_audio_codec".into(),
            name: "Check Audio Codec / Stream".into(),
            category: "condition".into(),
            description: "Branch if audio stream(s) match optional codec, per-track bitrate range, exact channel count, and language together.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "codecs",
                    "Audio Codecs (comma-separated, blank = any)",
                    "dts, truehd, dca",
                    "aac, ac3, eac3, dts, truehd, opus, flac",
                    None,
                ),
                number_field(
                    "minBitrateKbps",
                    "Min Track Bitrate (kbps, 0 = off)",
                    0.0,
                    Some("Per-stream audio bitrate lower bound in kbps."),
                ),
                number_field(
                    "maxBitrateKbps",
                    "Max Track Bitrate (kbps, 0 = off)",
                    0.0,
                    Some("Per-stream audio bitrate upper bound in kbps."),
                ),
                number_field(
                    "exactChannels",
                    "Exact Channel Count (0 = any)",
                    0.0,
                    Some("Match a specific channel count on the same stream (e.g. 2 for stereo, 6 for 5.1)."),
                ),
                text_field(
                    "languages",
                    "Languages (ISO 639, blank = any)",
                    "",
                    "eng, jpn",
                    None,
                ),
                select_field(
                    "matchMode",
                    "Stream Match Mode",
                    "any",
                    vec![
                        opt("any", "Any Audio Stream Matches"),
                        opt("all", "All Audio Streams Match"),
                    ],
                    None,
                ),
            ],
            outputs: vec![port("match", "Has Match", "emerald"), port("other", "No Match", "amber")],
        },
        BlockDefinition {
            block_type: "check_audio_tracks".into(),
            name: "Check Audio Tracks".into(),
            category: "condition".into(),
            description: "Inspect audio stream channels, per-stream bitrate, commentary/descriptive tracks, unwanted languages, track count, or missing compatibility tracks.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "mode",
                    "Check Mode",
                    "missing_compat_stereo",
                    vec![
                        opt("missing_compat_stereo", "Missing Stereo Compat Track (for >2ch / lossless)"),
                        opt("missing_compat_51", "Missing AC3/EAC3 5.1 Compat Track"),
                        opt("max_channels_gt", "Max Audio Channels > Threshold"),
                        opt("has_exact_channels", "Has Audio Track With Exact Channels == Threshold"),
                        opt("bitrate_gt", "Any Audio Track Bitrate (kbps) > Threshold"),
                        opt("bitrate_lt", "Any Audio Track Bitrate (kbps) < Threshold"),
                        opt("has_commentary", "Has Commentary / Descriptive Audio"),
                        opt("has_unwanted_language", "Has Audio Outside Keep Languages"),
                        opt("track_count_gt", "Audio Track Count > Threshold"),
                    ],
                    None,
                ),
                number_field(
                    "threshold",
                    "Threshold (Channels / Tracks / kbps)",
                    2.0,
                    Some("Used for Max/Exact Audio Channels, Track Count, or Per-Track Bitrate (kbps)."),
                ),
                text_field(
                    "keepLanguages",
                    "Preferred / Keep Languages (ISO 639)",
                    "eng, und",
                    "eng, jpn, und",
                    Some("Accepts 2- or 3-letter codes (en/eng, fr/fre/fra, ja/jpn)."),
                ),
            ],
            outputs: vec![port("match", "Match", "emerald"), port("other", "Other", "amber")],
        },
        BlockDefinition {
            block_type: "check_streams_count".into(),
            name: "Check Stream Count".into(),
            category: "condition".into(),
            description: "Compare the number of streams of a given media type (video, audio, subtitle, data, attachment, or all) against a count.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "streamType",
                    "Stream Type",
                    "video",
                    vec![
                        opt("video", "Video Streams (excluding cover art)"),
                        opt("audio", "Audio Streams"),
                        opt("subtitle", "Subtitle Streams"),
                        opt("data", "Data Streams"),
                        opt("attachment", "Attachments / Cover Art"),
                        opt("all", "All Streams"),
                    ],
                    None,
                ),
                select_field(
                    "operator",
                    "Operator",
                    "gt",
                    vec![
                        opt("eq", "== Equal to"),
                        opt("gt", "> Greater than"),
                        opt("gte", ">= At least"),
                        opt("lt", "< Less than"),
                        opt("lte", "<= At most"),
                    ],
                    None,
                ),
                number_field("count", "Count", 1.0, None),
            ],
            outputs: vec![port("true", "True", "emerald"), port("false", "False", "amber")],
        },
        BlockDefinition {
            block_type: "check_media_property".into(),
            name: "Check Media / Stream Property".into(),
            category: "condition".into(),
            description: "Inspect any ffprobe stream field, codec tag string (FourCC), custom stream tag, or format property by dot-path.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "scope",
                    "Target Scope",
                    "any_stream",
                    vec![
                        opt("any_stream", "Any Stream"),
                        opt("all_streams", "All Streams"),
                        opt("video_stream", "Video Streams"),
                        opt("audio_stream", "Audio Streams"),
                        opt("subtitle_stream", "Subtitle Streams"),
                        opt("data_stream", "Data Streams"),
                        opt("attachment_stream", "Attachment Streams"),
                        opt("format", "Container / Format Properties"),
                    ],
                    None,
                ),
                text_field(
                    "property",
                    "Property Path",
                    "codec_tag_string",
                    "codec_tag_string, tags.language, tags.custom_key, format_name",
                    Some("Dot-separated path into the stream or format JSON object."),
                ),
                select_field(
                    "operator",
                    "Operator",
                    "equals",
                    vec![
                        opt("equals", "Equals"),
                        opt("not_equals", "Not Equals"),
                        opt("contains", "Contains"),
                        opt("not_contains", "Does Not Contain"),
                        opt("in_list", "In Comma-Separated List"),
                        opt("regex", "Matches Regex"),
                        opt("exists", "Exists (non-empty)"),
                        opt("gt", "> Greater Than (numeric)"),
                        opt("gte", ">= At Least (numeric)"),
                        opt("lt", "< Less Than (numeric)"),
                        opt("lte", "<= At Most (numeric)"),
                    ],
                    None,
                ),
                text_field(
                    "value",
                    "Expected Value",
                    "",
                    "avc1, avc3",
                    Some("Supports {{...}} template interpolation; ignored for 'exists'."),
                ),
                switch_field("caseSensitive", "Case Sensitive", false, None),
                select_field(
                    "matchMode",
                    "Multi-Stream Mode",
                    "any",
                    vec![opt("any", "Any Stream in Scope"), opt("all", "All Streams in Scope")],
                    None,
                ),
            ],
            outputs: vec![port("match", "Match", "emerald"), port("other", "Other", "amber")],
        },
        BlockDefinition {
            block_type: "check_file_age".into(),
            name: "Check File Modification Age".into(),
            category: "condition".into(),
            description: "Compare the file's filesystem modification timestamp (mtime) against an age threshold.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "target",
                    "File to Inspect",
                    "source",
                    vec![
                        opt("source", "Original Source File"),
                        opt("working", "Current Working File"),
                    ],
                    None,
                ),
                select_field(
                    "operator",
                    "Condition",
                    "older_than",
                    vec![
                        opt("older_than", "Modified Older Than Threshold"),
                        opt("newer_than", "Modified Newer Than Threshold"),
                    ],
                    None,
                ),
                number_field("threshold", "Age Threshold", 30.0, None),
                select_field(
                    "unit",
                    "Time Unit",
                    "days",
                    vec![
                        opt("seconds", "Seconds"),
                        opt("minutes", "Minutes"),
                        opt("hours", "Hours"),
                        opt("days", "Days"),
                    ],
                    None,
                ),
            ],
            outputs: vec![port("true", "True", "emerald"), port("false", "False", "amber")],
        },
        BlockDefinition {
            block_type: "check_media_type".into(),
            name: "Check Media Type & Exclusions".into(),
            category: "condition".into(),
            description: "Route video files and audio-only files separately while enforcing optional codec and file-size exclusions.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "excludeVideoCodecs",
                    "Exclude Video Codecs (comma-separated)",
                    "",
                    "hevc, av1",
                    None,
                ),
                text_field(
                    "excludeAudioCodecs",
                    "Exclude Audio-Only Codecs (comma-separated)",
                    "",
                    "mp3, flac",
                    None,
                ),
                number_field("minSizeMb", "Min Size (MB, 0 = off)", 0.0, None),
                number_field("maxSizeMb", "Max Size (MB, 0 = off)", 0.0, None),
            ],
            outputs: vec![
                port("video", "Video", "cyan"),
                port("audio", "Audio Only", "emerald"),
                port("skip", "Excluded / Skip", "amber"),
            ],
        },
        BlockDefinition {
            block_type: "check_subtitle_codec".into(),
            name: "Check Subtitle Tracks".into(),
            category: "condition".into(),
            description: "Branch based on bitmap/image subtitles (PGS/VobSub), SDH/commentary tracks, unwanted languages, or specific subtitle codecs.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "mode",
                    "Check Mode",
                    "has_image_subs",
                    vec![
                        opt("has_image_subs", "Has Image/Bitmap Subs (PGS / VobSub / DVB)"),
                        opt("has_sdh", "Has SDH / Hearing-Impaired Subs"),
                        opt("has_commentary", "Has Commentary Subs"),
                        opt("has_unwanted_language", "Has Subs Outside Keep Languages"),
                        opt("has_codec", "Has Specific Subtitle Codec"),
                        opt("has_any", "Has Any Subtitle Track"),
                    ],
                    None,
                ),
                text_field(
                    "codecs",
                    "Subtitle Codecs (for Has Codec mode)",
                    "pgs, vobsub",
                    "pgs, vobsub, subrip, ass, mov_text",
                    None,
                ),
                text_field(
                    "keepLanguages",
                    "Keep Languages (for Unwanted Language mode)",
                    "eng, und",
                    "eng, jpn, und",
                    None,
                ),
            ],
            outputs: vec![port("match", "Match", "emerald"), port("other", "Other", "amber")],
        },
        BlockDefinition {
            block_type: "file_hash".into(),
            name: "Calculate File Hash".into(),
            category: "control".into(),
            description: "Stream the original or working file through a digest and store lowercase hex in a Flow variable.".into(),
            has_input: true,
            inputs: vec![
                text_field("key", "Variable", "digest", "digest", None),
                select_field("algorithm","Algorithm","sha256",vec![opt("sha256","SHA-256"),opt("sha512","SHA-512")],None),
                switch_field("original", "Read original source", false, None),
            ],
            outputs: vec![port("out","Next","cyan")],
        },
        BlockDefinition {
            block_type: "check_file_changed".into(),
            name: "Check Working File Change".into(),
            category: "condition".into(),
            description: "Compare the current working path and byte size with the original input.".into(),
            has_input: true,
            inputs: vec![select_field("mode","Compare","either",vec![opt("either","Path or size"),opt("path","Path only"),opt("size","Size only")],None)],
            outputs: vec![port("true","Changed","emerald"),port("false","Unchanged","amber")],
        },
        BlockDefinition {
            block_type: "check_medium".into(),
            name: "Check Media Type".into(),
            category: "condition".into(),
            description: "Route by playable streams. Attached cover images do not count as video.".into(),
            has_input: true, inputs: vec![],
            outputs: vec![port("video","Video","emerald"),port("audio","Audio only","cyan"),port("other","Other","amber")],
        },
        BlockDefinition {
            block_type: "check_sibling".into(),
            name: "Check Companion File".into(),
            category: "condition".into(),
            description: "Look beside the original input for a regular file with the same stem and a chosen suffix. Optionally require an exact video height.".into(),
            has_input: true,
            inputs: vec![
                text_field("suffix","Suffix",".en.srt",".720p.mkv",None),
                number_field("height","Required video height",0.0,Some("Zero checks existence only.")),
            ],
            outputs: vec![port("true","Found","emerald"),port("false","Missing or unmatched","amber")],
        },
        BlockDefinition {
            block_type: "workspace_copy".into(),
            name: "Copy to Workspace".into(),
            category: "control".into(),
            description: "Create an isolated, byte-for-byte copy in this job's cache and use it as the next working file.".into(),
            has_input: true, inputs: vec![],
            outputs: vec![port("out","Next","cyan")],
        },
        BlockDefinition {
            block_type: "workspace_reset".into(),
            name: "Return to Original".into(),
            category: "control".into(),
            description: "Switch back to the source. Optionally clear intermediate files created by this Flow invocation.".into(),
            has_input: true,
            inputs: vec![switch_field("clear","Clear this step sequence's cache files",false,None)],
            outputs: vec![port("out","Next","cyan")],
        },
        BlockDefinition {
            block_type: "check_file_size".into(),
            name: "Check File Size".into(),
            category: "condition".into(),
            description: "Compare current working file size (MB) against a threshold.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "operator",
                    "Operator",
                    "gt",
                    vec![opt("gt", "> Greater than"), opt("lt", "< Less than")],
                    None,
                ),
                number_field("sizeMb", "Size (MB)", 500.0, None),
            ],
            outputs: vec![port("true", "True", "emerald"), port("false", "False", "amber")],
        },
        BlockDefinition {
            block_type: "check_bitrate".into(),
            name: "Check Bitrate".into(),
            category: "condition".into(),
            description: "Compare total media bitrate (kbps) against a threshold.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "operator",
                    "Operator",
                    "gt",
                    vec![opt("gt", "> Greater than"), opt("lt", "< Less than")],
                    None,
                ),
                number_field("bitrateKbps", "Bitrate (kbps)", 8000.0, None),
            ],
            outputs: vec![port("true", "True", "emerald"), port("false", "False", "amber")],
        },
        BlockDefinition {
            block_type: "check_path_regex".into(),
            name: "Check Path / Filename Regex".into(),
            category: "condition".into(),
            description: "Match a regular expression against the file's relative path or name.".into(),
            has_input: true,
            inputs: vec![
                text_field("pattern", "Regex Pattern", "(?i)remux|bluray", "(?i)2160p|4k", None),
                switch_field("filenameOnly", "Match filename only", false, None),
                switch_field("working", "Use current working path", false, None),
            ],
            outputs: vec![port("match", "Match", "emerald"), port("other", "No Match", "amber")],
        },
        BlockDefinition {
            block_type: "compare_output_duration".into(),
            name: "Compare Output Duration".into(),
            category: "condition".into(),
            description: "Compare working duration with the original. Both percentage limits are inclusive. Earlier output safety checks still apply.".into(),
            has_input: true,
            inputs: vec![
                number_field("minDurationPct", "Minimum duration (% of original)", 95.0, None),
                number_field("maxDurationPct", "Maximum duration (% of original)", 105.0, None),
            ],
            outputs: vec![
                port("short", "Too short", "rose"),
                port("pass", "Within range", "emerald"),
                port("long", "Too long", "amber"),
                port("unknown", "Missing duration", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "compare_output_size".into(),
            name: "Compare New vs Original Size".into(),
            category: "condition".into(),
            description: "Verify the transcoded working file achieved the desired size reduction vs. the original.".into(),
            has_input: true,
            inputs: vec![
                number_field(
                    "maxSizePct",
                    "Max Allowed Output Size (% of Original)",
                    99.0,
                    Some("99 = must be smaller than original; 90 = must save at least 10%."),
                ),
                number_field(
                    "minSizePct",
                    "Min Allowed Output Size (% of Original)",
                    5.0,
                    Some("Guardrail against truncated or overly-compressed encodes."),
                ),
            ],
            outputs: vec![port("pass", "Within Range", "emerald"), port("fail", "Out of Range", "rose")],
        },
        BlockDefinition {
            block_type: "check_quality_metric".into(),
            name: "Check Quality Metric".into(),
            category: "condition".into(),
            description: "Branch based on a measured perceptual quality metric (VMAF NEG, SSIMULACRA2, SSIM, or CAMBI) from an upstream Measure Video Quality block.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "metric",
                    "Metric",
                    "vmaf_neg",
                    vec![
                        opt("vmaf_neg", "VMAF NEG (0–100, higher better)"),
                        opt("ssimulacra2", "SSIMULACRA2 (0–100, higher better)"),
                        opt("ssim", "SSIM (0–1, higher better)"),
                        opt("cambi", "CAMBI Banding (0–24, lower better)"),
                    ],
                    None,
                ),
                select_field(
                    "stat",
                    "Statistic",
                    "mean",
                    vec![
                        opt("mean", "Mean (Average)"),
                        opt("p5", "5th Percentile (Low tail)"),
                        opt("min", "Minimum (Worst frame)"),
                        opt("p95", "95th Percentile (High tail / CAMBI)"),
                        opt("max", "Maximum (Peak / CAMBI)"),
                    ],
                    Some("Use mean/p5/min with >= for VMAF/SSIM/SSIMULACRA2; use mean/p95/max with <= for CAMBI."),
                ),
                select_field(
                    "operator",
                    "Operator",
                    "gte",
                    vec![
                        opt("gte", ">= (At least)"),
                        opt("gt", "> (Greater than)"),
                        opt("lte", "<= (At most)"),
                        opt("lt", "< (Less than)"),
                    ],
                    None,
                ),
                number_field(
                    "threshold",
                    "Threshold",
                    93.0,
                    Some("Typical targets: VMAF NEG >= 93, SSIMULACRA2 >= 75, SSIM >= 0.98, CAMBI <= 5."),
                ),
            ],
            outputs: vec![port("pass", "Pass", "emerald"), port("fail", "Fail", "rose")],
        },
        // ── Composable FFmpeg Pipeline ──────────────────────────────────────
        BlockDefinition {
            block_type: "ffmpeg_begin".into(),
            name: "FFmpeg Command Begin".into(),
            category: "ffmpeg".into(),
            description: "Start a composable FFmpeg command with container, hardware acceleration, container conformance, and data-stream preservation options.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "container",
                    "Target Container",
                    "mkv",
                    vec![
                        opt("mkv", "MKV (Matroska)"),
                        opt("mp4", "MP4"),
                        opt("webm", "WebM"),
                        opt("mov", "MOV"),
                        opt("original", "Keep Original Container"),
                        opt("mp3", "MP3 (Audio Only)"),
                        opt("flac", "FLAC (Audio Only)"),
                        opt("m4a", "M4A / AAC (Audio Only)"),
                        opt("opus", "Opus / OGG (Audio Only)"),
                    ],
                    None,
                ),
                select_field(
                    "hwAccel",
                    "Hardware Acceleration",
                    "auto",
                    vec![
                        opt("auto", "Auto (NVENC -> VAAPI -> QSV -> CPU)"),
                        opt("nvenc", "NVIDIA NVENC"),
                        opt("vaapi", "Linux VAAPI"),
                        opt("qsv", "Intel QSV"),
                        opt("amf", "AMD AMF"),
                        opt("videotoolbox", "Apple VideoToolbox"),
                        opt("cpu", "CPU Software Only"),
                    ],
                    None,
                ),
                switch_field(
                    "forceConform",
                    "Force Container Conformance (drop/convert incompatible streams)",
                    false,
                    Some("When enabled, automatically converts or drops streams incompatible with the target container (e.g. bitmap subs or attachments in MP4)."),
                ),
                switch_field(
                    "preserveDataStreams",
                    "Preserve Data Streams (when container supports)",
                    false,
                    Some("Explicitly maps and copies container data streams alongside video, audio, subtitles, and attachments."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_video".into(),
            name: "FFmpeg Set Video".into(),
            category: "ffmpeg".into(),
            description: "Configure video codec (HEVC, AV1, H.264, VP9, Copy), quality or bitrate control, scaling mode, framerate cap, and B-frames.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "codec",
                    "Video Codec",
                    "hevc",
                    vec![
                        opt("hevc", "HEVC (H.265)"),
                        opt("av1", "AV1"),
                        opt("h264", "H.264 (AVC)"),
                        opt("vp9", "VP9"),
                        opt("copy", "Copy (Stream Remux)"),
                    ],
                    None,
                ),
                number_field("quality", "Quality (CRF / CQ)", 24.0, Some("Lower = higher quality (typical 18–28).")),
                number_field(
                    "gpuQuality",
                    "GPU Quality Override (0 = use Quality)",
                    0.0,
                    Some("Optional distinct CQ/QP value when a hardware encoder is selected."),
                ),
                text_field("preset", "Encoder Preset", "medium", "medium / p5 / slow", None),
                select_field(
                    "rateControl",
                    "Rate Control Mode",
                    "quality",
                    vec![
                        opt("quality", "Constant Quality (CRF / CQ)"),
                        opt("fixed_bitrate", "Fixed Target Bitrate (kbps)"),
                        opt("source_multiplier", "Source-Relative Bitrate (% + Fallback)"),
                    ],
                    None,
                ),
                number_field(
                    "targetBitrateKbps",
                    "Target / Fallback Bitrate (kbps)",
                    0.0,
                    Some("Used for Fixed Bitrate or as fallback when source bitrate is unknown in Source-Relative mode."),
                ),
                number_field(
                    "bitrateMultiplierPct",
                    "Source Bitrate Multiplier (%)",
                    50.0,
                    Some("Percentage of source bitrate in Source-Relative mode (e.g. 50 = half source bitrate)."),
                ),
                number_field("minBitrateKbps", "Min Bitrate Floor (kbps, 0 = off)", 0.0, None),
                number_field("maxBitrateKbps", "Max Bitrate Ceiling (kbps, 0 = off)", 0.0, None),
                select_field(
                    "scaleMode",
                    "Resolution Scaling Mode",
                    "downscale_only",
                    vec![
                        opt("downscale_only", "Downscale Only (never upscale)"),
                        opt("exact_height", "Scale to Exact Height (up or down, keep aspect)"),
                        opt("fit_box", "Fit Within Width x Height Box (keep aspect)"),
                    ],
                    None,
                ),
                number_field(
                    "maxHeight",
                    "Target / Max Height (px, 0 = keep original)",
                    0.0,
                    Some("Downscales or scales to this height depending on Scale Mode."),
                ),
                number_field(
                    "targetWidth",
                    "Target Width (px, for Fit Box mode)",
                    0.0,
                    None,
                ),
                number_field(
                    "maxFps",
                    "Max Frame Rate Cap (fps, 0 = unchanged)",
                    0.0,
                    Some("Limits frame rate only when source exceeds this FPS; never raises lower frame rates."),
                ),
                number_field(
                    "bFrames",
                    "B-Frames (-1 = encoder default)",
                    -1.0,
                    None,
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_audio".into(),
            name: "FFmpeg Set Audio".into(),
            category: "ffmpeg".into(),
            description: "Configure audio copy, preset conversion, selective per-codec conversion, standardization, DRC downmix, or custom codec/rate settings.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "audioMode",
                    "Audio Mode",
                    "copy",
                    vec![
                        opt("copy", "Copy Original Audio"),
                        opt("aac_stereo", "AAC Stereo (192k)"),
                        opt("aac_stereo_drc", "AAC Stereo + Dynamic Range Compression"),
                        opt("aac_51", "AAC 5.1 (384k)"),
                        opt("ac3", "AC3 (Dolby Digital)"),
                        opt("eac3", "EAC3 (Dolby Digital Plus)"),
                        opt("opus", "Opus (160k)"),
                        opt("mp3", "MP3 (192k)"),
                        opt("flac", "FLAC (Lossless)"),
                        opt("standardize_codec", "Standardize Codec (preserve channels & bitrate)"),
                        opt("custom", "Custom Codec / Channels / Bitrate"),
                    ],
                    None,
                ),
                select_field(
                    "targetCodec",
                    "Target Codec (Standardize / Custom)",
                    "aac",
                    vec![
                        opt("aac", "AAC"),
                        opt("ac3", "AC3"),
                        opt("eac3", "EAC3"),
                        opt("opus", "Opus"),
                        opt("mp3", "MP3"),
                        opt("flac", "FLAC"),
                    ],
                    None,
                ),
                text_field(
                    "onlySourceCodecs",
                    "Only Convert Source Codecs (blank = all)",
                    "",
                    "dts, truehd",
                    Some("Comma-separated source audio codecs to convert; all other audio tracks are stream-copied untouched."),
                ),
                select_field(
                    "channels",
                    "Channels Override",
                    "keep",
                    vec![
                        opt("keep", "Keep Per-Stream Channels"),
                        opt("1", "Mono (1.0)"),
                        opt("2", "Stereo (2.0)"),
                        opt("6", "5.1 Surround (6ch)"),
                        opt("8", "7.1 Surround (8ch)"),
                    ],
                    None,
                ),
                number_field(
                    "bitrateKbps",
                    "Bitrate (kbps, 0 = auto/preserve)",
                    0.0,
                    None,
                ),
                number_field(
                    "sampleRate",
                    "Sample Rate (Hz, 0 = preserve)",
                    0.0,
                    Some("e.g. 48000 or 44100."),
                ),
                switch_field(
                    "applyDrc",
                    "Apply Dynamic Range Compression (acompressor)",
                    false,
                    None,
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_ensure_audio".into(),
            name: "FFmpeg Ensure / Synthesize Audio".into(),
            category: "ffmpeg".into(),
            description: "Ensure a specific audio codec/channel/language/sample-rate variant exists (idempotent), add beside matching tracks, or replace matching tracks.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "mode",
                    "Synthesis Mode",
                    "ensure_once",
                    vec![
                        opt("ensure_once", "Ensure Once (Idempotent if Variant Exists)"),
                        opt("add_per_source", "Add Variant Beside Each Eligible Source Track"),
                        opt("replace_matching", "Replace Eligible Source Tracks In-Place"),
                    ],
                    None,
                ),
                select_field(
                    "codec",
                    "Target Audio Codec",
                    "aac",
                    vec![
                        opt("aac", "AAC"),
                        opt("ac3", "AC3"),
                        opt("eac3", "EAC3"),
                        opt("opus", "Opus"),
                        opt("mp3", "MP3"),
                        opt("flac", "FLAC"),
                    ],
                    None,
                ),
                number_field("channels", "Target Channels (1–8)", 2.0, None),
                text_field(
                    "language",
                    "Target Language (ISO 639, blank = any)",
                    "",
                    "eng",
                    Some("Supports {{...}} template interpolation."),
                ),
                number_field("bitrateKbps", "Bitrate (kbps, 0 = auto)", 0.0, None),
                number_field("sampleRate", "Sample Rate (Hz, 0 = preserve)", 0.0, None),
                number_field(
                    "onlyIfSourceChannelsGte",
                    "Only From Sources With Channels >=",
                    0.0,
                    Some("e.g. 6 to synthesize only from surround tracks."),
                ),
                text_field(
                    "onlyIfSourceCodecs",
                    "Only From Source Codecs (blank = any)",
                    "",
                    "dts, truehd, flac",
                    None,
                ),
                select_field(
                    "placement",
                    "Track Placement",
                    "after_primary",
                    vec![
                        opt("after_primary", "After Primary Audio"),
                        opt("first_default", "First / Default Audio"),
                        opt("after_source", "Directly After Each Source Track"),
                        opt("end", "Append After Existing Audio"),
                    ],
                    None,
                ),
                text_field(
                    "titleTemplate",
                    "Title Policy (blank = auto, 'preserve_source' = keep)",
                    "",
                    "preserve_source",
                    None,
                ),
                switch_field(
                    "fallbackAnyLanguage",
                    "Fallback to highest-channel track if target language absent",
                    true,
                    None,
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_subtitles".into(),
            name: "FFmpeg Set Subtitles".into(),
            category: "ffmpeg".into(),
            description: "Keep or strip subtitle tracks on the active FFmpeg command.".into(),
            has_input: true,
            inputs: vec![switch_field("stripSubtitles", "Strip all subtitle streams", false, None)],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_audio_tracks".into(),
            name: "FFmpeg Filter / Reorder Audio".into(),
            category: "ffmpeg".into(),
            description: "Filter audio tracks by language/commentary/codec, reorder by language priority, set default flag, and optionally synthesize a Stereo or 5.1 compatibility track alongside lossless audio.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "keepLanguages",
                    "Keep Languages (blank = keep all)",
                    "eng, und",
                    "eng, jpn, und",
                    Some("ISO 639-1/639-2 codes in priority order (e.g. en, ja, und)."),
                ),
                switch_field(
                    "fallbackKeepOriginal",
                    "Fallback to original audio if filter matches none",
                    true,
                    Some("Prevents silent output when none of the tracks match Keep Languages."),
                ),
                switch_field("removeCommentary", "Remove commentary audio tracks", false, None),
                switch_field("removeDescriptive", "Remove audio description (AD) tracks", false, None),
                text_field(
                    "removeCodecs",
                    "Drop Audio Codecs (optional)",
                    "",
                    "truehd, dts",
                    Some("Comma-separated audio codecs to drop if other tracks remain."),
                ),
                switch_field(
                    "reorderByLanguage",
                    "Reorder tracks by language & channels",
                    true,
                    Some("Orders kept tracks in Keep Languages order with highest-channel main tracks first."),
                ),
                switch_field(
                    "setDefaultFirst",
                    "Set first output audio track as Default",
                    true,
                    Some("Marks track 0 default and clears default flag on remaining audio tracks."),
                ),
                select_field(
                    "addCompatTrack",
                    "Add Compatibility Audio Track",
                    "none",
                    vec![
                        opt("none", "None"),
                        opt("aac_stereo", "AAC Stereo 2.0 (192k) if missing"),
                        opt("aac_51", "AAC 5.1 (384k) if missing"),
                        opt("ac3_51", "AC3 5.1 (640k) if missing"),
                        opt("eac3_51", "EAC3 5.1 (768k) if missing"),
                    ],
                    Some("Synthesizes a compatibility track from the primary audio alongside the original (idempotent if one already exists)."),
                ),
                select_field(
                    "compatPlacement",
                    "Compatibility Track Position",
                    "after_primary",
                    vec![
                        opt("after_primary", "After Primary Track (Track 2)"),
                        opt("first_default", "First / Default Track (Track 1)"),
                    ],
                    None,
                ),
                switch_field(
                    "keepUnlistedLanguages",
                    "Keep unlisted languages (order preferred first without dropping others)",
                    false,
                    Some("When on, Keep Languages ranks preferred languages first while retaining unlisted languages."),
                ),
                text_field(
                    "removeChannels",
                    "Drop Channel Counts (comma-separated)",
                    "",
                    "1",
                    Some("Remove audio tracks matching these exact channel counts (e.g. 1 to drop mono)."),
                ),
                text_field(
                    "removeMatchCodecs",
                    "Combined Drop: Codecs",
                    "",
                    "aac",
                    Some("Drop only tracks matching ALL non-empty Combined Drop fields together."),
                ),
                number_field(
                    "removeMatchChannels",
                    "Combined Drop: Exact Channels (0 = any)",
                    0.0,
                    None,
                ),
                text_field(
                    "removeMatchLanguages",
                    "Combined Drop: Languages (ISO 639)",
                    "",
                    "eng",
                    None,
                ),
                switch_field(
                    "keepOneOnly",
                    "Keep only single best matching audio track",
                    false,
                    None,
                ),
                number_field(
                    "keepExactChannels",
                    "Prefer/Require Exact Channels (0 = any)",
                    0.0,
                    None,
                ),
                number_field(
                    "defaultChannels",
                    "Set Default Track by Channel Count (0 = off)",
                    0.0,
                    Some("When > 0 (e.g. 6), makes the first track with this channel count the only default audio track."),
                ),
                text_field(
                    "tagMissingLanguage",
                    "Tag Missing/Undefined Language (ISO 639)",
                    "",
                    "eng",
                    Some("Assigns this language tag to surviving audio tracks that have no language or 'und'."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_subtitle_tracks".into(),
            name: "FFmpeg Filter / Clean Subtitles".into(),
            category: "ffmpeg".into(),
            description: "Filter subtitle tracks by language, codec, bitmap/SDH/commentary flags, retag missing languages, strip closed captions, and normalize Default dispositions.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "keepLanguages",
                    "Keep Languages (blank = keep all)",
                    "eng, und",
                    "eng, jpn, und",
                    Some("ISO 639-1/639-2 codes in priority order. Supports {{...}} templates."),
                ),
                switch_field(
                    "keepUnlistedLanguages",
                    "Keep unlisted languages (order preferred first without dropping others)",
                    false,
                    None,
                ),
                text_field(
                    "removeCodecs",
                    "Drop Subtitle Codecs (comma-separated)",
                    "",
                    "ass, webvtt, pgs",
                    None,
                ),
                switch_field(
                    "removeImageSubs",
                    "Remove image/bitmap subs (PGS / VobSub / DVB)",
                    false,
                    Some("Enable this to discard bitmap subtitles for MP4. Choose MKV to keep them."),
                ),
                switch_field("removeSdh", "Remove SDH / Hearing-Impaired subs", false, None),
                switch_field("removeCommentary", "Remove commentary subs", false, None),
                switch_field("keepForced", "Keep Forced / Signs & Songs tracks", true, None),
                switch_field("reorderByLanguage", "Reorder by language (Forced first)", true, None),
                select_field(
                    "defaultMode",
                    "Default Subtitle Flag",
                    "clear_all",
                    vec![
                        opt("preserve", "Preserve Existing Default Flags"),
                        opt("clear_all", "Clear Default on All Subtitles (keeps Forced)"),
                        opt("first_forced", "Set Default Only on First Forced Track"),
                        opt("first", "Set Default on First Kept Subtitle"),
                    ],
                    Some("Always preserves the Forced disposition flag on forced subtitle tracks."),
                ),
                select_field(
                    "convertTextTo",
                    "Text Subtitle Output Codec",
                    "copy",
                    vec![
                        opt("copy", "Copy Original Codec"),
                        opt("srt", "Convert Text Subs to SRT (SubRip)"),
                        opt("mov_text", "Convert Text Subs to mov_text (MP4)"),
                    ],
                    Some("MP4 uses mov_text for text subtitles. If bitmap subtitles remain, encoding stops. Enable Remove image/bitmap subs or choose MKV."),
                ),
                text_field(
                    "tagMissingLanguage",
                    "Tag Missing/Undefined Subtitle Language",
                    "",
                    "eng",
                    None,
                ),
                switch_field(
                    "removeClosedCaptions",
                    "Remove Embedded Closed Captions (CEA-608/708 SEI)",
                    false,
                    Some("Strips embedded H.264/HEVC closed-caption SEI data while preserving unrelated metadata."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_remove_streams".into(),
            name: "FFmpeg Remove Streams".into(),
            category: "ffmpeg".into(),
            description: "Drop streams matching an arbitrary ffprobe property/tag, or drop data streams or unwanted artwork/MJPEG image streams while preserving fonts and real video angles.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "scope",
                    "Stream Scope",
                    "any",
                    vec![
                        opt("any", "Any Stream"),
                        opt("video", "Video Streams"),
                        opt("audio", "Audio Streams"),
                        opt("subtitle", "Subtitle Streams"),
                        opt("data", "Data Streams"),
                        opt("attachment", "Attachment Streams"),
                    ],
                    None,
                ),
                text_field(
                    "property",
                    "Property Path (optional)",
                    "",
                    "tags.custom_tag, codec_name, channels",
                    Some("Dot-path into stream JSON. Leave blank when using Data/Image stream toggles alone."),
                ),
                select_field(
                    "operator",
                    "Operator",
                    "equals",
                    vec![
                        opt("equals", "Equals"),
                        opt("not_equals", "Not Equals"),
                        opt("contains", "Contains"),
                        opt("in_list", "In List"),
                        opt("regex", "Regex"),
                        opt("exists", "Exists"),
                    ],
                    None,
                ),
                text_field("value", "Match Value", "", "commentary", None),
                switch_field("caseSensitive", "Case Sensitive", false, None),
                switch_field(
                    "removeDataStreams",
                    "Remove Data Streams (preserve attachments/fonts, chapters, audio, subs)",
                    false,
                    None,
                ),
                switch_field(
                    "removeImageStreams",
                    "Remove Image/Artwork Video Streams (MJPEG/PNG cover art, keep real angles & fonts)",
                    false,
                    None,
                ),
                switch_field(
                    "keepLastAudio",
                    "Never drop the last remaining audio stream",
                    true,
                    None,
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_reorder_streams".into(),
            name: "FFmpeg Reorder All Streams".into(),
            category: "ffmpeg".into(),
            description: "Sort all streams deterministically on configurable keys (stream type, language priority, channel order, codec priority) while preserving attachments and data streams.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "streamTypeOrder",
                    "Stream Type Order",
                    "video, audio, subtitle, attachment, data",
                    "video, audio, subtitle, attachment, data",
                    None,
                ),
                text_field(
                    "sortKeys",
                    "Sort Keys Priority",
                    "type, language, channels, codec",
                    "type, language, channels, codec",
                    None,
                ),
                text_field(
                    "languageOrder",
                    "Preferred Language Order (ISO 639)",
                    "",
                    "eng, jpn",
                    Some("Unlisted languages follow in original order without being dropped."),
                ),
                select_field(
                    "channelOrder",
                    "Channel Count Order",
                    "desc",
                    vec![
                        opt("desc", "Highest Channels First (7.1 -> 5.1 -> 2.0)"),
                        opt("asc", "Lowest Channels First (2.0 -> 5.1 -> 7.1)"),
                        opt("custom", "Custom Channel Order"),
                    ],
                    None,
                ),
                text_field(
                    "customChannelOrder",
                    "Custom Channel Priority (for Custom mode)",
                    "",
                    "6, 2, 8",
                    None,
                ),
                text_field(
                    "codecOrder",
                    "Codec Priority (comma-separated)",
                    "",
                    "truehd, eac3, ac3, aac",
                    None,
                ),
                switch_field("preserveDataStreams", "Preserve Data Streams", true, None),
                switch_field("preserveAttachments", "Preserve Attachments / Fonts", true, None),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_metadata".into(),
            name: "FFmpeg Clean Metadata / Titles".into(),
            category: "ffmpeg".into(),
            description: "Strip noisy release-group container/stream titles (optionally by regex match), chapters, or container tags, and optionally generate clean audio track titles.".into(),
            has_input: true,
            inputs: vec![
                switch_field(
                    "stripContainerTitle",
                    "Clear container Title tag",
                    true,
                    Some("Removes scene/release title tags while preserving language & chapter metadata."),
                ),
                switch_field(
                    "stripAllContainerMeta",
                    "Strip all container-level metadata (-map_metadata -1)",
                    false,
                    None,
                ),
                switch_field("stripVideoTitles", "Clear video stream title", false, None),
                switch_field("stripAudioTitles", "Clear audio stream titles", false, None),
                switch_field("stripSubtitleTitles", "Clear subtitle stream titles", false, None),
                switch_field("stripChapters", "Strip chapter markers (-map_chapters -1)", false, None),
                switch_field(
                    "normalizeAudioTitles",
                    "Normalize audio titles (e.g. 'English 5.1 (EAC3)')",
                    false,
                    Some("Overrides Strip Audio Titles with clean language/channel/codec labels."),
                ),
                text_field(
                    "cleanTitlePattern",
                    "Clear Titles Matching Pattern (regex, optional)",
                    "",
                    "(?i)rarbg|yts|releasegroup",
                    Some("When set, clears only container/stream titles matching this pattern and leaves unrelated titles intact."),
                ),
                select_field(
                    "cleanTitleScope",
                    "Pattern Clean Scope",
                    "all",
                    vec![
                        opt("all", "Container & All Streams"),
                        opt("container", "Container Title Only"),
                        opt("streams", "Stream Titles Only"),
                    ],
                    None,
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_hdr_options".into(),
            name: "FFmpeg HDR, Color & Deinterlace".into(),
            category: "ffmpeg".into(),
            description: "Fine-tune HDR metadata preservation, Dolby Vision RPU stripping (HEVC copy), HDR-to-SDR tone mapping, 10-bit pixel format, deinterlacing, and encoder tuning.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "hdrMode",
                    "HDR / Dolby Vision Handling",
                    "preserve_hdr",
                    vec![
                        opt("none", "None (Default FFmpeg Behavior)"),
                        opt("preserve_hdr", "Preserve HDR10/HLG Color Tags & 10-Bit"),
                        opt("strip_dv_to_hdr10", "Strip Dolby Vision RPU (HEVC Copy -> HDR10 Base)"),
                        opt("tonemap_sdr", "Tone-Map HDR to BT.709 SDR (zscale + tonemap)"),
                    ],
                    Some("Strip DV RPU only applies to HEVC stream copy and refuses Dolby Vision Profile 5 (which lacks an HDR10 base layer)."),
                ),
                select_field(
                    "tonemapAlgo",
                    "Tone-Mapping Algorithm (for SDR Tone-Map)",
                    "hable",
                    vec![
                        opt("hable", "Hable (Filmic — Balanced)"),
                        opt("mobius", "Mobius (High Detail Retention)"),
                        opt("reinhard", "Reinhard (Natural Brightness)"),
                        opt("clip", "Clip (Hard Peak)"),
                    ],
                    None,
                ),
                select_field(
                    "deinterlace",
                    "Deinterlacing",
                    "off",
                    vec![
                        opt("off", "Off"),
                        opt("auto_if_interlaced", "Auto bwdif (Only If Probed Interlaced)"),
                        opt("force_bwdif", "Always Apply bwdif"),
                        opt("force_yadif", "Always Apply yadif"),
                    ],
                    None,
                ),
                select_field(
                    "tenBitPolicy",
                    "Output Bit Depth Policy",
                    "auto",
                    vec![
                        opt("auto", "Auto (10-bit when source is HDR / >=10-bit)"),
                        opt("force_10bit", "Force 10-Bit (HEVC / AV1 anti-banding)"),
                        opt("force_8bit", "Force 8-Bit (yuv420p / nv12)"),
                    ],
                    None,
                ),
                select_field(
                    "tune",
                    "Encoder Tune (Software x264 / x265 / SVT-AV1)",
                    "none",
                    vec![
                        opt("none", "None"),
                        opt("film", "Film"),
                        opt("animation", "Animation"),
                        opt("grain", "Grain Preservation"),
                        opt("fastdecode", "Fast Decode"),
                    ],
                    Some("Applied automatically on compatible encoders (safely skipped when unsupported by the active hardware encoder)."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_loudnorm".into(),
            name: "FFmpeg Audio Loudness Normalization".into(),
            category: "ffmpeg".into(),
            description: "Normalize audio loudness to EBU R128 targets (supports true two-pass linear loudnorm with automatic audio re-encoding when audio mode is copy).".into(),
            has_input: true,
            inputs: vec![
                number_field(
                    "targetI",
                    "Target Integrated Loudness (LUFS)",
                    -16.0,
                    Some("Recommended: -16 LUFS (streaming/mobile) or -23 LUFS (EBU R128 broadcast). Range: -70 to -5."),
                ),
                number_field(
                    "targetTp",
                    "Target True Peak (dBTP)",
                    -1.5,
                    Some("Maximum true peak ceiling (e.g. -1.5 dBTP). Range: -9 to 0."),
                ),
                number_field(
                    "targetLra",
                    "Target Loudness Range (LU)",
                    11.0,
                    Some("Desired dynamic loudness range (typically 7–11 LU). Range: 1 to 20."),
                ),
                switch_field(
                    "dualPass",
                    "Two-Pass Linear Loudnorm",
                    true,
                    Some("Measures source loudness first for linear gain adjustment; falls back gracefully to single-pass if measurement cannot complete."),
                ),
                select_field(
                    "fallbackAudioMode",
                    "Audio Codec When Mode Is Copy",
                    "aac_51",
                    vec![
                        opt("aac_51", "AAC Multi-Channel (up to 5.1, 384 kbps)"),
                        opt("aac_stereo", "AAC Stereo (2.0, 192 kbps)"),
                        opt("opus", "Opus (160 kbps)"),
                    ],
                    Some("FFmpeg cannot apply loudnorm with stream copy; used automatically if FFmpeg Audio is still set to copy."),
                ),
                number_field(
                    "maxGainDb",
                    "Max Gain Cap (dB, 0 = uncapped)",
                    0.0,
                    Some("Limits positive gain boost on quiet speech so loudness rises by at most this many dB while respecting true peak."),
                ),
                select_field(
                    "streamScope",
                    "Target Audio Streams",
                    "all",
                    vec![
                        opt("all", "All Output Audio Streams"),
                        opt("first_only", "Primary Audio Stream Only (copy others)"),
                    ],
                    None,
                ),
                switch_field(
                    "tagNormalized",
                    "Tag normalized streams & skip on rerun (idempotent)",
                    false,
                    Some("Writes HELM_LOUDNORM=done on normalized streams and skips them on subsequent passes."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_auto_crop".into(),
            name: "FFmpeg Auto Black-Bar Crop".into(),
            category: "ffmpeg".into(),
            description: "Sample multiple timestamps with FFmpeg cropdetect to compute a conservative even-aligned crop rectangle and remove letterbox/pillarbox black bars.".into(),
            has_input: true,
            inputs: vec![
                number_field(
                    "limit",
                    "Black-Level Threshold (0–255)",
                    24.0,
                    Some("Pixel intensity below which bars are treated as black (FFmpeg cropdetect default: 24)."),
                ),
                number_field(
                    "minCropPx",
                    "Minimum Total Pixels Removed",
                    16.0,
                    Some("Skip cropping when total horizontal and vertical bar removal is smaller than this threshold."),
                ),
                number_field(
                    "sampleCount",
                    "Timestamps to Sample (1–10)",
                    5.0,
                    Some("Number of spread timestamps sampled across the file to prevent dark scenes from over-cropping."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_live_size_guard".into(),
            name: "FFmpeg Live Output Size Guard".into(),
            category: "ffmpeg".into(),
            description: "Monitor growing output file size during FFmpeg encoding and abort early if actual or projected size falls outside the configured percentage band of source size.".into(),
            has_input: true,
            inputs: vec![
                number_field(
                    "maxRatioPct",
                    "Max Output Size (% of Source)",
                    100.0,
                    Some("Abort encode immediately when output exceeds this % of source size, or once projected size exceeds it past Min Progress %."),
                ),
                number_field(
                    "minRatioPct",
                    "Min Projected Output Size (% of Source, 0 = off)",
                    0.0,
                    Some("Abort encode once projected output falls below this % of source size past Min Progress %."),
                ),
                number_field(
                    "minProgressPct",
                    "Min Progress Before Projection (%)",
                    25.0,
                    Some("Wait until this % of the file is encoded before projecting final size (hard ceiling still aborts immediately). Range: 5–95."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_custom_args".into(),
            name: "FFmpeg Custom Input / Output Args".into(),
            category: "ffmpeg".into(),
            description: "Insert extra FFmpeg pre-input arguments (before -i) and/or output arguments (after -i).".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "inputArgs",
                    "Pre-Input Args (before -i)",
                    "",
                    "-fflags +genpts -hwaccel auto",
                    Some("Placed directly before -i; split on whitespace with no shell expansion."),
                ),
                text_field(
                    "args",
                    "Output Args (before output)",
                    "",
                    "-pix_fmt yuv420p10le -g 240",
                    Some("Split on whitespace; no shell expansion is performed."),
                ),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "ffmpeg_execute".into(),
            name: "FFmpeg Execute".into(),
            category: "ffmpeg".into(),
            description: "Run the built FFmpeg command into cache and verify the output with ffprobe.".into(),
            has_input: true,
            inputs: vec![number_field(
                "durationTolerancePct",
                "Duration Tolerance (%)",
                5.0,
                Some("Rejects encode if output duration diverges beyond this percentage."),
            )],
            outputs: vec![
                port("success", "Success", "emerald"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "ffmpeg_quality_stepdown".into(),
            name: "FFmpeg Adaptive Quality Step-Down".into(),
            category: "ffmpeg".into(),
            description: "Execute the active FFmpeg builder in a bounded retry loop (always encoding from the pre-loop input with zero generational loss), measuring perceptual quality and stepping CRF/CQ until the target metric passes.".into(),
            has_input: true,
            inputs: vec![
                number_field(
                    "startQuality",
                    "Start Quality (0 = use FFmpeg Set Video)",
                    0.0,
                    Some("Leave 0 to start from the upstream FFmpeg Set Video quality, or set 1–51 explicitly."),
                ),
                number_field(
                    "qualityStep",
                    "Quality Step per Attempt (non-zero)",
                    -2.0,
                    Some("Negative lowers CRF/CQ (higher quality, e.g. 26 -> 24 -> 22); positive raises CRF/CQ (smaller files)."),
                ),
                number_field(
                    "minQuality",
                    "Min Quality Floor (0–51)",
                    16.0,
                    Some("Stops stepping lower once this CRF/CQ floor is reached."),
                ),
                number_field(
                    "maxQuality",
                    "Max Quality Ceiling (0–51)",
                    34.0,
                    Some("Stops stepping higher once this CRF/CQ ceiling is reached."),
                ),
                number_field(
                    "maxAttempts",
                    "Max Attempts (1–10)",
                    4.0,
                    Some("Hard upper bound on encode + quality measurement iterations."),
                ),
                select_field(
                    "metric",
                    "Target Quality Metric",
                    "vmaf_neg",
                    vec![
                        opt("vmaf_neg", "VMAF NEG (0–100, higher better)"),
                        opt("ssimulacra2", "SSIMULACRA2 (Built-in Rust, 0–100)"),
                        opt("ssim", "SSIM (0–1, higher better)"),
                        opt("cambi", "CAMBI Banding (0–24, lower better)"),
                    ],
                    None,
                ),
                select_field(
                    "stat",
                    "Statistic",
                    "mean",
                    vec![
                        opt("mean", "Mean (Average)"),
                        opt("p5", "5th Percentile (Low tail)"),
                        opt("min", "Minimum (Worst frame)"),
                        opt("p95", "95th Percentile (High tail / CAMBI)"),
                        opt("max", "Maximum (Peak / CAMBI)"),
                    ],
                    None,
                ),
                select_field(
                    "operator",
                    "Operator",
                    "gte",
                    vec![
                        opt("gte", ">= (At least)"),
                        opt("gt", "> (Greater than)"),
                        opt("lte", "<= (At most)"),
                        opt("lt", "< (Less than)"),
                    ],
                    None,
                ),
                number_field(
                    "threshold",
                    "Quality Threshold",
                    93.0,
                    Some("Typical: VMAF NEG >= 93, SSIMULACRA2 >= 75, SSIM >= 0.98, CAMBI <= 5."),
                ),
                number_field(
                    "maxSizePct",
                    "Max Output Size (% of Original, 0 = off)",
                    99.0,
                    Some("Require output to also stay at or below this percentage of original file size (0 disables)."),
                ),
                select_field(
                    "samplingMode",
                    "Quality Sampling Mode",
                    "segments",
                    vec![
                        opt("segments", "Representative Segments (Fastest)"),
                        opt("subsample", "Every Nth Frame"),
                        opt("full", "Full Video (Slowest)"),
                    ],
                    None,
                ),
                number_field("sampleSegments", "Segments Count", 5.0, Some("Evenly spaced clips (1–20).")),
                number_field("segmentSecs", "Seconds per Segment", 5.0, Some("Clip duration in seconds (1–60).")),
                number_field("subsampleN", "Frame Step N (Subsample)", 10.0, None),
                number_field("ssimulacra2Stride", "SSIMULACRA2 Stride", 5.0, None),
                select_field(
                    "vmafModel",
                    "VMAF NEG Model",
                    "auto",
                    vec![
                        opt("auto", "Auto (4K if >= 2160p, else 1080p)"),
                        opt("1080p", "1080p (vmaf_v0.6.1neg)"),
                        opt("4k", "4K (vmaf_4k_v0.6.1neg)"),
                    ],
                    None,
                ),
                number_field("durationTolerancePct", "Duration Tolerance (%)", 5.0, None),
                switch_field(
                    "keepBestOnExhaust",
                    "Keep best-scoring encode when exhausted",
                    false,
                    Some("When on, keeps the closest-scoring attempt on the Exhausted branch (e.g. to route to Staging)."),
                ),
            ],
            outputs: vec![
                port("pass", "Quality Passed", "emerald"),
                port("exhausted", "Exhausted", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        // ── Other Media Runners & Health ────────────────────────────────────
        BlockDefinition {
            block_type: "handbrake_encode".into(),
            name: "HandBrakeCLI Encode".into(),
            category: "media".into(),
            description: "Transcode the working file with HandBrakeCLI using preset, codec, quality, audio & subtitle settings.".into(),
            has_input: true,
            inputs: vec![
                text_field("preset", "HandBrake Preset", "Fast 1080p30", "Fast 1080p30", None),
                select_field(
                    "codec",
                    "Video Codec",
                    "hevc",
                    vec![opt("hevc", "HEVC (H.265)"), opt("av1", "AV1"), opt("h264", "H.264")],
                    None,
                ),
                select_field(
                    "container",
                    "Container",
                    "mkv",
                    vec![opt("mkv", "MKV"), opt("mp4", "MP4")],
                    None,
                ),
                select_field(
                    "hwAccel",
                    "Hardware Acceleration",
                    "auto",
                    vec![
                        opt("auto", "Auto"),
                        opt("nvenc", "NVIDIA NVENC"),
                        opt("qsv", "Intel QSV"),
                        opt("amf", "AMD AMF"),
                        opt("videotoolbox", "Apple VideoToolbox"),
                        opt("cpu", "CPU Software Only"),
                    ],
                    None,
                ),
                number_field("quality", "Quality (RF)", 24.0, None),
                select_field(
                    "audioMode",
                    "Audio Mode",
                    "copy",
                    vec![
                        opt("copy", "Copy Original Audio"),
                        opt("aac_stereo", "AAC Stereo (192k)"),
                        opt("aac_51", "AAC 5.1 (384k)"),
                        opt("opus", "Opus (160k)"),
                    ],
                    None,
                ),
                switch_field("stripSubtitles", "Strip all subtitle tracks", false, None),
                text_field(
                    "customArgs",
                    "Custom HandBrake CLI Args (optional)",
                    "",
                    "--rate 30 --pfr",
                    Some("Space-separated extra arguments appended safely without shell expansion."),
                ),
                BlockInputField {
                    key: "presetJson".into(),
                    label: "Inline HandBrake Preset JSON (optional)".into(),
                    input_type: "textarea".into(),
                    default_value: json!(""),
                    placeholder: Some("{\"PresetList\": [{\"PresetName\": \"Custom\"}]}".to_string()),
                    help: Some("Imported via --preset-import-file on HandBrakeCLI workers.".to_string()),
                    options: vec![],
                },
                number_field(
                    "liveMaxRatioPct",
                    "Live Size Guard Max (% of Source, 0 = off)",
                    0.0,
                    None,
                ),
                number_field(
                    "liveMinRatioPct",
                    "Live Size Guard Min (% of Source, 0 = off)",
                    0.0,
                    None,
                ),
                number_field(
                    "liveMinProgressPct",
                    "Live Size Guard Grace Progress (%)",
                    25.0,
                    None,
                ),
            ],
            outputs: vec![
                port("success", "Success", "emerald"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "mkvtoolnix_remux".into(),
            name: "MKVToolNix Remux / Filter".into(),
            category: "media".into(),
            description: "Lossless remux to MKV via mkvmerge with optional language filtering and subtitle stripping.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "keepLanguages",
                    "Keep Languages (ISO 639-2, comma-separated)",
                    "",
                    "eng, jpn, und",
                    Some("Leave blank to keep all languages."),
                ),
                switch_field("stripSubtitles", "Strip all subtitle tracks", false, None),
            ],
            outputs: vec![
                port("success", "Success", "emerald"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "mkvpropedit_edit".into(),
            name: "MKVPropEdit Header & Tags".into(),
            category: "media".into(),
            description: "Instant zero-remux Matroska (.mkv) header, title, default flag, XML tag, and track statistics updates via mkvpropedit.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "editMode",
                    "Edit Safety Mode",
                    "working_copy",
                    vec![
                        opt("working_copy", "Working Copy in Cache (Safe for Staging / Output Dir / Remote)"),
                        opt("in_place_source", "Direct In-Place on Source MKV (Instant, Embedded Only, No Staging)"),
                    ],
                    Some("Working Copy always edits an isolated cache candidate (safe for Staging, remote nodes, sub-flow rollbacks, and error branches). Direct In-Place edits the source MKV directly on embedded non-staged libraries."),
                ),
                select_field(
                    "segmentTitleMode",
                    "Segment Title",
                    "delete",
                    vec![
                        opt("keep", "Keep Existing"),
                        opt("delete", "Delete Segment Title"),
                        opt("from_filename", "Set From Filename Stem"),
                        opt("custom", "Set Custom Title"),
                    ],
                    None,
                ),
                text_field(
                    "customTitle",
                    "Custom Segment Title (for Custom mode)",
                    "",
                    "My Clean Movie Title",
                    None,
                ),
                switch_field(
                    "clearTrackTitles",
                    "Clear Track Names (Video / Audio / Subtitles)",
                    false,
                    Some("Deletes release-group per-track name headers on all streams."),
                ),
                switch_field(
                    "stripGlobalTags",
                    "Strip Global XML Tags (--tags global:)",
                    false,
                    None,
                ),
                switch_field(
                    "stripAllTags",
                    "Strip All XML Tags (--tags all:)",
                    false,
                    None,
                ),
                switch_field(
                    "addTrackStatisticsTags",
                    "Write Track Statistics Tags (--add-track-statistics-tags)",
                    true,
                    Some("Computes accurate per-stream BPS/DURATION/NUMBER_OF_FRAMES tags for Plex/Jellyfin/Emby."),
                ),
                switch_field(
                    "deleteTrackStatisticsTags",
                    "Delete Track Statistics Tags",
                    false,
                    None,
                ),
                text_field(
                    "defaultAudioLanguage",
                    "Set Default Audio Track Language (ISO 639)",
                    "",
                    "eng (leave blank to keep)",
                    Some("Marks the first audio track matching this language default=1 and others default=0."),
                ),
                select_field(
                    "defaultSubtitleMode",
                    "Default Subtitle Flags",
                    "keep",
                    vec![
                        opt("keep", "Keep Existing"),
                        opt("clear_all_default", "Clear Default Flag on All Subtitles"),
                        opt("forced_only", "Default Only Forced Subtitles"),
                    ],
                    None,
                ),
                BlockInputField {
                    key: "chaptersXml".into(),
                    label: "Replace Chapters XML (optional)".into(),
                    input_type: "textarea".into(),
                    default_value: json!(""),
                    placeholder: Some("<Chapters>...</Chapters>".to_string()),
                    help: Some("Replaces Matroska chapters via --chapters using inline XML.".to_string()),
                    options: vec![],
                },
                switch_field(
                    "deleteChapters",
                    "Delete Existing Chapters",
                    false,
                    None,
                ),
            ],
            outputs: vec![
                port("success", "Success", "emerald"),
                port("skipped", "Not MKV / No-Op", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "extract_subtitles".into(),
            name: "Extract Subtitles to Sidecar SRT".into(),
            category: "media".into(),
            description: "Export matching embedded text subtitle streams to language-tagged .srt sidecars and optionally remove the extracted embedded tracks. Staged subtitles stay private until approval.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "languages",
                    "Languages to Extract (ISO 639, blank = all)",
                    "",
                    "eng, jpn",
                    None,
                ),
                switch_field(
                    "removeEmbedded",
                    "Remove extracted embedded subtitle streams from working file",
                    false,
                    None,
                ),
                switch_field(
                    "overwriteExisting",
                    "Overwrite existing sidecar .srt files",
                    false,
                    Some("Approval refuses to overwrite subtitles changed since extraction. Requeue to review the new version."),
                ),
                switch_field(
                    "failOnBitmap",
                    "Fail if matching subtitle is bitmap/image-based",
                    false,
                    Some("When off, bitmap subtitles (PGS/VobSub) are safely skipped with a log notice."),
                ),
            ],
            outputs: vec![
                port("extracted", "Extracted", "emerald"),
                port("none", "No Matching Subs", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "import_subtitles".into(),
            name: "Import Sidecar Subtitles".into(),
            category: "media".into(),
            description: "Discover language-tagged subtitle sidecars (.srt/.ass/.vtt) beside the source file and mux them into the working file with language and forced tags.".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "languages",
                    "Filter Sidecar Languages (ISO 639, blank = all)",
                    "",
                    "eng, jpn",
                    None,
                ),
                switch_field(
                    "skipDuplicateLanguage",
                    "Skip sidecars whose language & forced flag already exist",
                    true,
                    None,
                ),
                select_field(
                    "container",
                    "Output Container",
                    "keep",
                    vec![
                        opt("keep", "Keep Current Container"),
                        opt("mkv", "MKV"),
                        opt("mp4", "MP4"),
                    ],
                    None,
                ),
            ],
            outputs: vec![
                port("imported", "Imported", "emerald"),
                port("none", "No Sidecars Found", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "lookup_original_language".into(),
            name: "Lookup Original Language".into(),
            category: "control".into(),
            description: "Query an external media manager HTTP JSON API to resolve a title's original language into a flow variable (e.g. {{var.original_language}}).".into(),
            has_input: true,
            inputs: vec![
                text_field(
                    "url",
                    "Metadata API URL (supports {{...}})",
                    "",
                    "http://localhost:7878/api/v3/movie?term={{file.stem}}",
                    Some("Use a fixed HTTP or HTTPS host. Variables are allowed in the path and query."),
                ),
                text_field("apiKeyHeader", "API Key Header", "X-Api-Key", "X-Api-Key", None),
                text_field("apiKey", "API Key (supports {{...}})", "", "{{global.radarr_key}}", None),
                text_field(
                    "jsonPath",
                    "JSON Language Field Path (blank = auto)",
                    "",
                    "originalLanguage.name",
                    Some("Auto-detects originalLanguage.name, original_language, or language."),
                ),
                text_field(
                    "outputVar",
                    "Destination Flow Variable",
                    "original_language",
                    "original_language",
                    None,
                ),
                text_field(
                    "fallbackLanguage",
                    "Fallback Language (optional ISO 639)",
                    "",
                    "eng",
                    None,
                ),
                number_field("timeoutSecs", "Timeout (secs)", 10.0, None),
            ],
            outputs: vec![
                port("found", "Resolved", "emerald"),
                port("error", "Lookup Failed", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "health_check".into(),
            name: "Health Check".into(),
            category: "media".into(),
            description: "Validate the working file via quick ffprobe inspection or thorough full-frame FFmpeg decode (CPU or GPU hardware decode).".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "mode",
                    "Check Mode",
                    "quick",
                    vec![
                        opt("quick", "Quick (container & stream validation)"),
                        opt("thorough", "Thorough (Full FFmpeg decode)"),
                        opt("both", "Both (Quick scan, then Thorough FFmpeg decode)"),
                    ],
                    None,
                ),
                select_field(
                    "quickEngine",
                    "Quick Scan Engine",
                    "ffprobe",
                    vec![
                        opt("ffprobe", "FFprobe (container & stream probe)"),
                        opt("handbrake", "HandBrakeCLI (--scan)"),
                    ],
                    Some("Used when Quick or Both mode is selected, independently of the transcode engine."),
                ),
                select_field(
                    "gpuMode",
                    "Hardware Decode (Thorough mode)",
                    "off",
                    vec![
                        opt("off", "CPU Software Decode"),
                        opt("auto", "Auto Detect Node GPU Decoder"),
                        opt("cuda", "NVIDIA CUDA"),
                        opt("qsv", "Intel QSV"),
                        opt("vaapi", "Linux VAAPI"),
                        opt("d3d11va", "Windows D3D11VA"),
                        opt("videotoolbox", "Apple VideoToolbox"),
                        opt("rkmpp", "Rockchip RKMPP"),
                    ],
                    Some("Selects hardware-accelerated decoding for thorough checks on capable workers."),
                ),
                switch_field(
                    "gpuFallbackToCpu",
                    "Allow CPU Fallback on GPU Failure",
                    true,
                    Some("Disable to strictly enforce hardware decode without falling back to CPU."),
                ),
            ],
            outputs: vec![
                port("healthy", "Healthy", "emerald"),
                port("corrupted", "Corrupted", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "measure_quality".into(),
            name: "Measure Video Quality".into(),
            category: "media".into(),
            description: "Compute perceptual quality metrics (VMAF NEG, SSIMULACRA2, CAMBI, SSIM) comparing the current working file against the original source.".into(),
            has_input: true,
            inputs: vec![
                switch_field(
                    "vmafNeg",
                    "VMAF NEG (0–100, higher better)",
                    true,
                    Some("Uses standalone vmaf CLI with vmaf_v0.6.1neg / vmaf_4k_v0.6.1neg."),
                ),
                switch_field(
                    "cambi",
                    "CAMBI Banding (0–24, lower better)",
                    true,
                    Some("Netflix banding artifact detector via vmaf CLI."),
                ),
                switch_field(
                    "ssim",
                    "SSIM (0–1, higher better)",
                    true,
                    Some("Structural Similarity via vmaf float_ssim (or FFmpeg fallback)."),
                ),
                switch_field(
                    "ssimulacra2",
                    "SSIMULACRA2 (Built-in Rust, 0–100)",
                    false,
                    Some("Pure-Rust perceptual metric (XYB color space); stride-sampled for speed."),
                ),
                select_field(
                    "samplingMode",
                    "Sampling Mode",
                    "segments",
                    vec![
                        opt("segments", "Representative Segments (Fastest)"),
                        opt("subsample", "Every Nth Frame"),
                        opt("full", "Full Video (Slowest)"),
                    ],
                    Some("Segments scores K evenly spaced clips across 10%–90% of duration."),
                ),
                number_field(
                    "sampleSegments",
                    "Segments Count (Segments mode)",
                    5.0,
                    Some("Number of evenly spaced clips (1–20)."),
                ),
                number_field(
                    "segmentSecs",
                    "Seconds per Segment",
                    5.0,
                    Some("Clip duration in seconds (1–60)."),
                ),
                number_field(
                    "subsampleN",
                    "Frame Step N (Subsample mode)",
                    10.0,
                    Some("Score every Nth frame (e.g. 10 = 10% of frames)."),
                ),
                number_field(
                    "ssimulacra2Stride",
                    "SSIMULACRA2 Frame Stride",
                    5.0,
                    Some("Within segments/full, score every Kth frame with SSIMULACRA2 (1 = all frames)."),
                ),
                select_field(
                    "vmafModel",
                    "VMAF NEG Model",
                    "auto",
                    vec![
                        opt("auto", "Auto (4K if >= 2160p, else 1080p)"),
                        opt("1080p", "1080p (vmaf_v0.6.1neg)"),
                        opt("4k", "4K (vmaf_4k_v0.6.1neg)"),
                    ],
                    None,
                ),
            ],
            outputs: vec![
                port("done", "Measured", "emerald"),
                port("error", "Error", "rose"),
            ],
        },
        // ── Outputs & Notifications ─────────────────────────────────────────
        BlockDefinition {
            block_type: "replace_original".into(),
            name: "Replace Original / Commit Output".into(),
            category: "output".into(),
            description: "Verify source unchanged and atomically commit the working file (or write to library Output Directory).".into(),
            has_input: true,
            inputs: vec![],
            outputs: vec![port("done", "After Commit", "emerald")],
        },
        BlockDefinition {
            block_type: "stage_for_approval".into(),
            name: "Hold in Staging Queue".into(),
            category: "output".into(),
            description: "Hold the verified working file in cache for manual Approve / Reject in the Staging Queue.".into(),
            has_input: true,
            inputs: vec![],
            outputs: vec![port("done", "After Stage", "amber")],
        },
        BlockDefinition {
            block_type: "http_webhook".into(),
            name: "HTTP Webhook Notify".into(),
            category: "output".into(),
            description: "POST a JSON event summary (file name, status, sizes, codec) to an http(s) webhook endpoint.".into(),
            has_input: true,
            inputs: vec![
                text_field("url", "Webhook URL", "", "https://hooks.example.com/helm", Some("Must start with http:// or https://.")),
                text_field("eventName", "Event Label", "helm.flow.completed", "helm.flow.completed", None),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "notify_integration".into(),
            name: "Notify Integration".into(),
            category: "output".into(),
            description: "Trigger a configured Helm Integration (Sonarr, Radarr, Plex, Jellyfin, Autoscan, Apprise, Discord, Slack, or signed Webhook) after commit/stage.".into(),
            has_input: true,
            inputs: vec![
                text_field("integrationName", "Integration Name or ID", "", "Plex Main", Some("Matches an enabled Integration configured under Integrations.")),
                text_field("eventName", "Event Label", "helm.flow.completed", "helm.flow.completed", None),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "web_request".into(),
            name: "Web Request (HTTP)".into(),
            category: "output".into(),
            description: "Execute a custom HTTP request (GET/POST/PUT/PATCH/DELETE) and branch on expected status code match vs alternate response.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "method",
                    "HTTP Method",
                    "GET",
                    vec![
                        opt("GET", "GET"),
                        opt("POST", "POST"),
                        opt("PUT", "PUT"),
                        opt("PATCH", "PATCH"),
                        opt("DELETE", "DELETE"),
                        opt("HEAD", "HEAD"),
                    ],
                    None,
                ),
                text_field("url", "Request URL (supports {{...}})", "", "http://127.0.0.1:8080/api/check", Some("Must start with http:// or https://.")),
                text_field("headersJson", "Headers JSON", "{}", "{\"Authorization\":\"Bearer ...\"}", Some("Optional JSON object of HTTP request headers.")),
                text_field("body", "Request Body (supports {{...}})", "", "", Some("Optional body payload for POST/PUT/PATCH.")),
                text_field("expectedStatus", "Expected Status Code(s)", "200-299", "200-299", Some("Exact status, comma list (200,204), or range (200-299). Unmatched responses route to Alternate.")),
                number_field("timeoutSecs", "Timeout (secs)", 15.0, None),
                text_field("saveStatusVar", "Save Status Code Variable", "", "http_status", Some("Optional flow variable name for the HTTP status code.")),
                text_field("saveResponseVar", "Save Response Body Variable", "", "http_body", Some("Optional flow variable name for the response body.")),
            ],
            outputs: vec![
                port("success", "Expected Status", "emerald"),
                port("alternate", "Alternate Status", "amber"),
                port("error", "Request Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "notify_radarr_sonarr".into(),
            name: "Notify Radarr / Sonarr".into(),
            category: "output".into(),
            description: "Look up matching movie or multi-episode series in Radarr/Sonarr, trigger refresh, and optionally unmonitor all matched items.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "arr",
                    "Service",
                    "sonarr",
                    vec![opt("sonarr", "Sonarr"), opt("radarr", "Radarr")],
                    None,
                ),
                text_field("host", "Base URL", "", "http://127.0.0.1:8989", Some("Radarr or Sonarr base URL.")),
                text_field("apiKey", "API Key", "", "{{global.sonarr_api_key}}", Some("Supports {{global.*}} variable templates.")),
                switch_field("refresh", "Trigger Refresh Command", true, None),
                switch_field("unmonitor", "Unmonitor Matched Item(s)", false, Some("Unmonitors matched movie or all matched episodes on multi-episode files.")),
                text_field("filePath", "File Path Override (optional)", "", "", Some("Defaults to current media file path if empty.")),
            ],
            outputs: vec![
                port("out", "Notified", "emerald"),
                port("not_found", "No Match", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "add_to_radarr".into(),
            name: "Add Movie to Radarr".into(),
            category: "output".into(),
            description: "Look up a movie title in Radarr and add it if not already present.".into(),
            has_input: true,
            inputs: vec![
                text_field("host", "Radarr URL", "", "http://127.0.0.1:7878", None),
                text_field("apiKey", "Radarr API Key", "", "{{global.radarr_api_key}}", None),
                text_field("term", "Lookup Term (default file stem)", "", "{{file.stem}}", None),
                text_field("rootFolderPath", "Root Folder Path", "/movies", "/movies", None),
                number_field("qualityProfileId", "Quality Profile ID", 1.0, None),
                switch_field("monitored", "Monitored", true, None),
                switch_field("searchForMovie", "Search Immediately", false, None),
            ],
            outputs: vec![
                port("out", "Added", "emerald"),
                port("exists", "Already Exists", "amber"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "apprise".into(),
            name: "Apprise Notify".into(),
            category: "output".into(),
            description: "Send a notification via an Apprise HTTP API endpoint or local apprise CLI.".into(),
            has_input: true,
            inputs: vec![
                text_field("appriseApiUrl", "Apprise HTTP API URL (optional)", "", "http://127.0.0.1:8000/notify", Some("If empty, uses local apprise CLI or treats urls as an HTTP endpoint.")),
                text_field("urls", "Apprise Target URL(s)", "", "discord://webhook_id/webhook_token", Some("Comma or newline separated Apprise URLs.")),
                text_field("title", "Notification Title", "Helm Media Ops", "Helm Media Ops", None),
                text_field("body", "Message Body (supports {{...}})", "Finished {{file.name}}", "Finished {{file.name}}", None),
                select_field(
                    "notifyType",
                    "Severity",
                    "info",
                    vec![
                        opt("info", "Info"),
                        opt("success", "Success"),
                        opt("warning", "Warning"),
                        opt("failure", "Failure"),
                    ],
                    None,
                ),
            ],
            outputs: vec![
                port("out", "Sent", "emerald"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "plex_refresh".into(),
            name: "Plex Refresh (Translated Path)".into(),
            category: "output".into(),
            description: "Trigger a Plex section refresh with optional server-to-Plex storage prefix translation.".into(),
            has_input: true,
            inputs: vec![
                text_field("host", "Plex Base URL", "", "http://127.0.0.1:32400", None),
                text_field("token", "X-Plex-Token", "", "{{global.plex_token}}", None),
                text_field("sectionId", "Section ID", "all", "1", None),
                text_field("sourcePrefix", "Helm Storage Prefix", "", "/mnt/media", None),
                text_field("targetPrefix", "Plex Storage Prefix", "", "/data/media", None),
            ],
            outputs: vec![
                port("out", "Refreshed", "emerald"),
                port("error", "Error", "rose"),
            ],
        },
        BlockDefinition {
            block_type: "autoscan_notify".into(),
            name: "Autoscan / Plex Autoscan".into(),
            category: "output".into(),
            description: "Send a per-file path notification to Autoscan (Basic Auth/API key) or Plex Autoscan with optional path translation.".into(),
            has_input: true,
            inputs: vec![
                select_field(
                    "mode",
                    "Protocol",
                    "autoscan",
                    vec![
                        opt("autoscan", "Autoscan (/triggers/manual)"),
                        opt("plex_autoscan", "Plex Autoscan (POST JSON)"),
                    ],
                    None,
                ),
                text_field("host", "Autoscan Base URL", "", "http://127.0.0.1:3030", None),
                text_field("username", "Username (Autoscan Basic Auth)", "", "", None),
                text_field("secret", "Password / Webhook Key", "", "{{global.autoscan_secret}}", None),
                text_field("sourcePrefix", "Helm Storage Prefix", "", "/mnt/media", None),
                text_field("targetPrefix", "Target Storage Prefix", "", "/data/media", None),
            ],
            outputs: vec![
                port("out", "Notified", "emerald"),
                port("error", "Error", "rose"),
            ],
        },
        // ── Variables & Error Recovery ──────────────────────────────────────
        BlockDefinition {
            block_type: "on_flow_error".into(),
            name: "On Flow Error".into(),
            category: "entry".into(),
            description: "Flow-wide error handler triggered when an unhandled failure occurs. Exposes {{error.message}} and can notify integrations, run a fallback path, or skip/fail.".into(),
            has_input: false,
            inputs: vec![
                switch_field(
                    "resetWorkingFile",
                    "Reset Working File to Source",
                    true,
                    Some("Restore the working file reference back to the original source before running recovery blocks."),
                ),
            ],
            outputs: vec![port("out", "On Error", "rose")],
        },
        BlockDefinition {
            block_type: "set_variable".into(),
            name: "Set Variable".into(),
            category: "control".into(),
            description: "Set a flow-scoped variable usable in downstream blocks via {{var.key}}. Supports templating like {{file.stem}} or {{lib.profile}}.".into(),
            has_input: true,
            inputs: vec![
                text_field("key", "Variable Key", "", "target_tag", Some("Name of the variable (referenced downstream as {{var.target_tag}}).")),
                text_field("value", "Value (supports {{...}})", "", "{{file.codec}}-{{lib.tier}}", Some("Supports {{var.*}}, {{lib.*}}, {{global.*}}, {{file.*}}, {{library.*}}, {{error.message}}.")),
            ],
            outputs: vec![port("out", "Next", "cyan")],
        },
        BlockDefinition {
            block_type: "check_variable".into(),
            name: "Check Variable".into(),
            category: "condition".into(),
            description: "Compare a flow, library, or global variable against an expected value and branch on match.".into(),
            has_input: true,
            inputs: vec![
                text_field("key", "Variable Key", "", "encode_profile", Some("Resolves flow variable, then library variable, then global variable.")),
                select_field(
                    "operator",
                    "Operator",
                    "equals",
                    vec![
                        opt("equals", "Equals"),
                        opt("not_equals", "Not Equals"),
                        opt("contains", "Contains"),
                        opt("exists", "Exists (non-empty)"),
                        opt("gt", "Greater Than (numeric)"),
                        opt("lt", "Less Than (numeric)"),
                    ],
                    None,
                ),
                text_field("value", "Expected Value", "", "archive", Some("Ignored when operator is 'exists'. Supports {{...}} templates.")),
            ],
            outputs: vec![
                port("true", "Matches", "emerald"),
                port("false", "No Match", "amber"),
            ],
        },
        BlockDefinition {
            block_type: "require_node_tag".into(),
            name: "Require Node Tag / Handoff".into(),
            category: "control".into(),
            description: "Require the executing worker node to have specific tag(s) (or be the embedded server). If the current worker does not match, pauses and hands off the working file mid-flow to a matching worker.".into(),
            has_input: true,
            inputs: vec![
                text_field("tags", "Required Node Tags", "", "gpu-4k, nvenc", Some("Comma-separated worker tags required to continue (e.g. 'cpu-vmaf' or 'gpu-nvenc').")),
                switch_field("requireEmbedded", "Require Embedded Server Node", false, Some("Hand back to the embedded server (preserves server-only handling of integration credentials and external plugins).")),
            ],
            outputs: vec![port("out", "Continue on Matching Node", "cyan")],
        },
        // ── External Plugins ────────────────────────────────────────────────
        BlockDefinition {
            block_type: "external_plugin".into(),
            name: "Run External Plugin".into(),
            category: "plugin".into(),
            description: "Invoke an installed process-isolated plugin (Python/Bash/Node/Classic filter/Executable) via JSON stdin/stdout and branch on pass/alt/fail.".into(),
            has_input: true,
            inputs: vec![
                text_field("pluginSlug", "Plugin Slug", "", "size-gate", Some("Slug of an enabled plugin configured in the Plugins tab.")),
                text_field("configJson", "Plugin Config JSON", "{}", "{\"minMb\": 100}", Some("Optional JSON object passed under input.config.")),
                number_field("timeoutSecs", "Timeout (secs)", 60.0, Some("Maximum execution time (1-600s) before killing the plugin process.")),
            ],
            outputs: vec![
                port("pass", "Pass", "emerald"),
                port("alt", "Alt / False", "amber"),
                port("fail", "Error", "rose"),
                port("1", "Output 1", "cyan"),
                port("2", "Output 2", "cyan"),
                port("3", "Output 3", "cyan"),
                port("4", "Output 4", "cyan"),
                port("5", "Output 5", "cyan"),
                port("6", "Output 6", "cyan"),
                port("7", "Output 7", "cyan"),
                port("8", "Output 8", "cyan"),
            ],
        },
    ]
}

pub fn find_block(block_type: &str) -> Option<BlockDefinition> {
    builtin_blocks()
        .into_iter()
        .find(|b| b.block_type == block_type)
}

/// Validate a FlowGraph before saving or executing:
/// - Exactly one `input_file` entry node
/// - Unique node IDs, all block types registered in catalog
/// - All edges reference valid node IDs and valid output port IDs
/// - Acyclic DAG (no loops)
/// - Valid regex patterns & webhook URLs
pub fn validate_flow_graph(graph: &FlowGraph) -> Result<(), String> {
    let catalog: HashMap<String, BlockDefinition> = builtin_blocks()
        .into_iter()
        .map(|b| (b.block_type.clone(), b))
        .collect();

    if graph.nodes.is_empty() {
        return Err("Flow must contain at least an Input File node".to_string());
    }

    let mut node_map: HashMap<&str, &helm_core::FlowNode> = HashMap::new();
    let mut input_nodes = 0usize;
    let mut error_handler_nodes = 0usize;

    for node in &graph.nodes {
        if node.id.trim().is_empty() {
            return Err("Flow node has empty id".to_string());
        }
        if node_map.insert(node.id.as_str(), node).is_some() {
            return Err(format!("Duplicate node id '{}'", node.id));
        }
        if !catalog.contains_key(&node.block_type) {
            return Err(format!("Unknown block type '{}'", node.block_type));
        }
        if node.block_type == "input_file" {
            input_nodes += 1;
        }
        if node.block_type == "on_flow_error" {
            error_handler_nodes += 1;
        }
        if node.block_type == "set_variable" || node.block_type == "check_variable" {
            let key = node
                .config
                .get("key")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if key.is_empty() {
                return Err(format!("Node '{}' requires a non-empty variable key", node.label));
            }
        }
        if node.block_type == "require_node_tag" {
            let raw_tags = node
                .config
                .get("tags")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let tags = helm_core::normalize_node_tags(vec![raw_tags.to_string()]);
            let req_emb = node
                .config
                .get("requireEmbedded")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if tags.is_empty() && !req_emb {
                return Err(format!(
                    "Node '{}' (Require Node Tag) requires at least one tag or requireEmbedded=true",
                    node.label
                ));
            }
        }

        // Validate block-specific inputs
        if node.block_type == "file_hash" {
            let key=node.config.get("key").and_then(|v|v.as_str()).unwrap_or("digest");
            if key.trim().is_empty() {
                return Err(format!("Node '{}' needs a hash variable name",node.label));
            }
        }
        if node.block_type == "check_path_regex" {
            let pat = node
                .config
                .get("pattern")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if pat.is_empty() {
                return Err(format!("Node '{}' requires a non-empty regex pattern", node.label));
            }
            RegexBuilder::new(pat)
                .size_limit(1 << 20)
                .build()
                .map_err(|e| format!("Invalid regex in node '{}': {e}", node.label))?;
        }
        if node.block_type == "http_webhook" {
            let url = node
                .config
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !url.is_empty()
                && !url.starts_with("http://")
                && !url.starts_with("https://")
                && !url.contains("{{")
            {
                return Err(format!(
                    "Webhook URL in node '{}' must start with http:// or https:// (or use a {{var.*}} template)",
                    node.label
                ));
            }
        }
        if node.block_type == "handbrake_encode" {
            let codec = node
                .config
                .get("codec")
                .and_then(|v| v.as_str())
                .unwrap_or("hevc");
            if codec.eq_ignore_ascii_case("copy") {
                return Err(format!(
                    "Node '{}' (HandBrakeCLI) does not support video stream copy",
                    node.label
                ));
            }
            if let Some(raw_json) = node
                .config
                .get("presetJson")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                helm_core::validate_handbrake_preset_json(raw_json)
                    .map_err(|e| format!("Invalid presetJson in node '{}': {e}", node.label))?;
            }
        }
        if node.block_type == "lookup_original_language" {
            let url = node
                .config
                .get("url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let authority = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))
                .and_then(|rest| rest.split(['/', '?', '#']).next()).unwrap_or("");
            if authority.is_empty() || authority.contains(['{', '}', '@', '\\']) {
                return Err(format!(
                    "Lookup URL in node '{}' requires a fixed HTTP or HTTPS host. Use variables in the path or query.",
                    node.label
                ));
            }
        }
        if node.block_type == "ffmpeg_metadata" {
            if let Some(pat) = node
                .config
                .get("cleanTitlePattern")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                RegexBuilder::new(pat)
                    .size_limit(1 << 20)
                    .build()
                    .map_err(|e| format!("Invalid cleanTitlePattern regex in node '{}': {e}", node.label))?;
            }
        }
        if node.block_type == "check_media_property" {
            let prop = node
                .config
                .get("property")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if prop.is_empty() {
                return Err(format!(
                    "Node '{}' (Check Media / Stream Property) requires a non-empty property path",
                    node.label
                ));
            }
            if node
                .config
                .get("operator")
                .and_then(|v| v.as_str())
                == Some("regex")
            {
                let pat = node.config.get("value").and_then(|v| v.as_str()).unwrap_or("");
                if !pat.contains("{{") {
                    RegexBuilder::new(pat)
                        .size_limit(1 << 20)
                        .build()
                        .map_err(|e| format!("Invalid regex in node '{}': {e}", node.label))?;
                }
            }
        }
        if node.block_type == "ffmpeg_remove_streams" {
            if node
                .config
                .get("operator")
                .and_then(|v| v.as_str())
                == Some("regex")
            {
                let pat = node.config.get("value").and_then(|v| v.as_str()).unwrap_or("");
                if !pat.is_empty() && !pat.contains("{{") {
                    RegexBuilder::new(pat)
                        .size_limit(1 << 20)
                        .build()
                        .map_err(|e| format!("Invalid regex in node '{}': {e}", node.label))?;
                }
            }
        }
        if node.block_type == "external_plugin" {
            let slug = node
                .config
                .get("pluginSlug")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if slug.is_empty() {
                return Err(format!("Node '{}' requires a non-empty pluginSlug", node.label));
            }
            helm_core::validate_plugin_slug(slug)
                .map_err(|e| format!("Invalid pluginSlug in node '{}': {e}", node.label))?;
            let cfg_raw = node
                .config
                .get("configJson")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if !cfg_raw.is_empty() {
                let parsed: serde_json::Value = serde_json::from_str(cfg_raw)
                    .map_err(|e| format!("Invalid configJson in node '{}': {e}", node.label))?;
                if !parsed.is_object() {
                    return Err(format!(
                        "configJson in node '{}' must be a JSON object",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "notify_integration" {
            let target = node
                .config
                .get("integrationName")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if target.is_empty() {
                return Err(format!(
                    "Node '{}' requires an integrationName (or integration ID)",
                    node.label
                ));
            }
        }
        if node.block_type == "mkvpropedit_edit" {
            let edit_mode = node
                .config
                .get("editMode")
                .and_then(|v| v.as_str())
                .unwrap_or("working_copy");
            if !matches!(edit_mode, "working_copy" | "in_place_source") {
                return Err(format!(
                    "Node '{}' has invalid editMode '{edit_mode}' (expected 'working_copy' or 'in_place_source')",
                    node.label
                ));
            }
            let title_mode = node
                .config
                .get("segmentTitleMode")
                .and_then(|v| v.as_str())
                .unwrap_or("delete");
            if !matches!(title_mode, "keep" | "delete" | "from_filename" | "custom") {
                return Err(format!(
                    "Node '{}' has invalid segmentTitleMode '{title_mode}'",
                    node.label
                ));
            }
            if title_mode == "custom" {
                let ct = node
                    .config
                    .get("customTitle")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if ct.is_empty() {
                    return Err(format!(
                        "Node '{}' requires a non-empty customTitle when segmentTitleMode is 'custom'",
                        node.label
                    ));
                }
            }
            let add_stats = node
                .config
                .get("addTrackStatisticsTags")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let del_stats = node
                .config
                .get("deleteTrackStatisticsTags")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if add_stats && del_stats {
                return Err(format!(
                    "Node '{}' cannot enable both addTrackStatisticsTags and deleteTrackStatisticsTags",
                    node.label
                ));
            }
            let sub_mode = node
                .config
                .get("defaultSubtitleMode")
                .and_then(|v| v.as_str())
                .unwrap_or("keep");
            if !matches!(sub_mode, "keep" | "clear_all_default" | "forced_only") {
                return Err(format!(
                    "Node '{}' has invalid defaultSubtitleMode '{sub_mode}'",
                    node.label
                ));
            }
            if edit_mode == "in_place_source" {
                let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
                for e in &graph.edges {
                    adj.entry(e.source.as_str())
                        .or_default()
                        .push(e.target.as_str());
                }
                let node_by_id: HashMap<&str, &FlowNode> =
                    graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
                let mut seen: HashSet<&str> = HashSet::new();
                let mut q: VecDeque<&str> = VecDeque::new();
                for e in &graph.edges {
                    if e.source == node.id && matches!(e.source_handle.as_str(), "success" | "error") {
                        q.push_back(e.target.as_str());
                    }
                }
                while let Some(cur) = q.pop_front() {
                    if !seen.insert(cur) {
                        continue;
                    }
                    if let Some(dn) = node_by_id.get(cur) {
                        let is_working_copy_propedit = dn.block_type == "mkvpropedit_edit"
                            && dn
                                .config
                                .get("editMode")
                                .and_then(|v| v.as_str())
                                .unwrap_or("working_copy")
                                != "in_place_source";
                        if is_working_copy_propedit
                            || matches!(
                                dn.block_type.as_str(),
                                "stage_for_approval" | "workspace_copy" | "workspace_reset"
                                    | "ffmpeg_execute"
                                    | "ffmpeg_quality_stepdown"
                                    | "handbrake_encode"
                                    | "mkvtoolnix_remux"
                            )
                        {
                            return Err(format!(
                                "Node '{}' uses Direct In-Place Source mode, which cannot feed into '{}'; switch editMode to 'Working Copy in Cache'",
                                node.label, dn.label
                            ));
                        }
                    }
                    if let Some(nxts) = adj.get(cur) {
                        for &nxt in nxts {
                            q.push_back(nxt);
                        }
                    }
                }
            }
        }
        if node.block_type == "ffmpeg_hdr_options" {
            let hdr_mode = node
                .config
                .get("hdrMode")
                .and_then(|v| v.as_str())
                .unwrap_or("preserve_hdr");
            if !matches!(
                hdr_mode,
                "none" | "preserve_hdr" | "strip_dv_to_hdr10" | "tonemap_sdr"
            ) {
                return Err(format!(
                    "Node '{}' has invalid hdrMode '{hdr_mode}'",
                    node.label
                ));
            }
            let tm_algo = node
                .config
                .get("tonemapAlgo")
                .and_then(|v| v.as_str())
                .unwrap_or("hable");
            if !matches!(tm_algo, "hable" | "mobius" | "reinhard" | "clip") {
                return Err(format!(
                    "Node '{}' has invalid tonemapAlgo '{tm_algo}'",
                    node.label
                ));
            }
            let deint = node
                .config
                .get("deinterlace")
                .and_then(|v| v.as_str())
                .unwrap_or("off");
            if !matches!(
                deint,
                "off" | "auto_if_interlaced" | "force_bwdif" | "force_yadif"
            ) {
                return Err(format!(
                    "Node '{}' has invalid deinterlace mode '{deint}'",
                    node.label
                ));
            }
            let bit_pol = node
                .config
                .get("tenBitPolicy")
                .and_then(|v| v.as_str())
                .unwrap_or("auto");
            if !matches!(bit_pol, "auto" | "force_10bit" | "force_8bit") {
                return Err(format!(
                    "Node '{}' has invalid tenBitPolicy '{bit_pol}'",
                    node.label
                ));
            }
            let tune = node
                .config
                .get("tune")
                .and_then(|v| v.as_str())
                .unwrap_or("none");
            if !matches!(tune, "none" | "film" | "animation" | "grain" | "fastdecode") {
                return Err(format!(
                    "Node '{}' has invalid tune '{tune}'",
                    node.label
                ));
            }
        }
        if node.block_type == "ffmpeg_loudnorm" {
            let ti = node.config.get("targetI").and_then(|v| v.as_f64()).unwrap_or(-16.0);
            if !ti.is_finite() || !(-70.0..=-5.0).contains(&ti) {
                return Err(format!(
                    "Node '{}' targetI must be between -70 and -5 LUFS",
                    node.label
                ));
            }
            let tp = node.config.get("targetTp").and_then(|v| v.as_f64()).unwrap_or(-1.5);
            if !tp.is_finite() || !(-9.0..=0.0).contains(&tp) {
                return Err(format!(
                    "Node '{}' targetTp must be between -9 and 0 dBTP",
                    node.label
                ));
            }
            let lra = node.config.get("targetLra").and_then(|v| v.as_f64()).unwrap_or(11.0);
            if !lra.is_finite() || !(1.0..=20.0).contains(&lra) {
                return Err(format!(
                    "Node '{}' targetLra must be between 1 and 20 LU",
                    node.label
                ));
            }
            let fb = node
                .config
                .get("fallbackAudioMode")
                .and_then(|v| v.as_str())
                .unwrap_or("aac_51");
            if !matches!(fb, "aac_51" | "aac_stereo" | "opus") {
                return Err(format!(
                    "Node '{}' has invalid fallbackAudioMode '{fb}'",
                    node.label
                ));
            }
        }
        if node.block_type == "ffmpeg_auto_crop" {
            let lim = node.config.get("limit").and_then(|v| v.as_f64()).unwrap_or(24.0);
            if !lim.is_finite() || !(0.0..=255.0).contains(&lim) {
                return Err(format!(
                    "Node '{}' limit must be between 0 and 255",
                    node.label
                ));
            }
            let min_px = node.config.get("minCropPx").and_then(|v| v.as_f64()).unwrap_or(16.0);
            if !min_px.is_finite() || !(2.0..=1080.0).contains(&min_px) {
                return Err(format!(
                    "Node '{}' minCropPx must be between 2 and 1080",
                    node.label
                ));
            }
            let samples = node.config.get("sampleCount").and_then(|v| v.as_f64()).unwrap_or(5.0);
            if !samples.is_finite() || !(1.0..=10.0).contains(&samples) {
                return Err(format!(
                    "Node '{}' sampleCount must be between 1 and 10",
                    node.label
                ));
            }
        }
        if node.block_type == "ffmpeg_live_size_guard" {
            let ratio = node
                .config
                .get("maxRatioPct")
                .and_then(|v| v.as_f64())
                .unwrap_or(100.0);
            if !ratio.is_finite() || !(10.0..=500.0).contains(&ratio) {
                return Err(format!(
                    "Node '{}' maxRatioPct must be between 10 and 500",
                    node.label
                ));
            }
            let min_ratio = node
                .config
                .get("minRatioPct")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0);
            if !min_ratio.is_finite() || !(0.0..=500.0).contains(&min_ratio) || (min_ratio > 0.0 && min_ratio >= ratio) {
                return Err(format!(
                    "Node '{}' minRatioPct must be 0 or less than maxRatioPct",
                    node.label
                ));
            }
            let min_p = node
                .config
                .get("minProgressPct")
                .and_then(|v| v.as_f64())
                .unwrap_or(25.0);
            if !min_p.is_finite() || !(5.0..=95.0).contains(&min_p) {
                return Err(format!(
                    "Node '{}' minProgressPct must be between 5 and 95",
                    node.label
                ));
            }
        }
        if node.block_type == "measure_quality" {
            let vmaf_neg = node.config.get("vmafNeg").and_then(|v| v.as_bool()).unwrap_or(true);
            let cambi = node.config.get("cambi").and_then(|v| v.as_bool()).unwrap_or(true);
            let ssim = node.config.get("ssim").and_then(|v| v.as_bool()).unwrap_or(true);
            let ssim2 = node
                .config
                .get("ssimulacra2")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !vmaf_neg && !cambi && !ssim && !ssim2 {
                return Err(format!(
                    "Node '{}' must enable at least one quality metric (VMAF NEG, CAMBI, SSIM, or SSIMULACRA2)",
                    node.label
                ));
            }
            if let Some(raw_mode) = node.config.get("samplingMode") {
                let valid = raw_mode
                    .as_str()
                    .is_some_and(|s| matches!(s, "segments" | "subsample" | "full"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid samplingMode (expected 'segments', 'subsample', or 'full')",
                        node.label
                    ));
                }
            }
            if let Some(raw_model) = node.config.get("vmafModel") {
                let valid = raw_model
                    .as_str()
                    .is_some_and(|s| matches!(s, "auto" | "1080p" | "4k"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid vmafModel (expected 'auto', '1080p', or '4k')",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "check_quality_metric" {
            if let Some(raw_metric) = node.config.get("metric") {
                let valid = raw_metric
                    .as_str()
                    .is_some_and(|s| matches!(s, "vmaf_neg" | "ssimulacra2" | "ssim" | "cambi"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid metric (expected 'vmaf_neg', 'ssimulacra2', 'ssim', or 'cambi')",
                        node.label
                    ));
                }
            }
            if let Some(raw_stat) = node.config.get("stat") {
                let valid = raw_stat
                    .as_str()
                    .is_some_and(|s| matches!(s, "mean" | "min" | "p5" | "p95" | "max"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid stat (expected 'mean', 'min', 'p5', 'p95', or 'max')",
                        node.label
                    ));
                }
            }
            if let Some(raw_op) = node.config.get("operator") {
                let valid = raw_op
                    .as_str()
                    .is_some_and(|s| matches!(s, "gte" | "gt" | "lte" | "lt"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid operator (expected 'gte', 'gt', 'lte', or 'lt')",
                        node.label
                    ));
                }
            }
            if let Some(raw) = node.config.get("threshold") {
                let valid = raw
                    .as_f64()
                    .or_else(|| raw.as_str().and_then(|s| s.parse::<f64>().ok()))
                    .is_some_and(|v| v.is_finite());
                if !valid {
                    return Err(format!(
                        "Node '{}' requires a finite numeric threshold",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "check_audio_tracks" {
            if let Some(raw_mode) = node.config.get("mode") {
                let valid = raw_mode.as_str().is_some_and(|s| {
                    matches!(
                        s,
                        "missing_compat_stereo"
                            | "missing_compat_51"
                            | "max_channels_gt"
                            | "has_exact_channels"
                            | "bitrate_gt"
                            | "bitrate_lt"
                            | "has_commentary"
                            | "has_unwanted_language"
                            | "track_count_gt"
                    )
                });
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid check_audio_tracks mode",
                        node.label
                    ));
                }
            }
            if let Some(raw) = node.config.get("threshold") {
                let valid = raw
                    .as_f64()
                    .or_else(|| raw.as_str().and_then(|s| s.parse::<f64>().ok()))
                    .is_some_and(|v| v.is_finite() && v >= 0.0);
                if !valid {
                    return Err(format!(
                        "Node '{}' requires a non-negative finite numeric threshold",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "check_subtitle_codec" {
            if let Some(raw_mode) = node.config.get("mode") {
                let valid = raw_mode.as_str().is_some_and(|s| {
                    matches!(
                        s,
                        "has_image_subs"
                            | "has_sdh"
                            | "has_commentary"
                            | "has_unwanted_language"
                            | "has_codec"
                            | "has_any"
                    )
                });
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid check_subtitle_codec mode",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "ffmpeg_audio_tracks" {
            if let Some(raw) = node.config.get("addCompatTrack") {
                let valid = raw
                    .as_str()
                    .is_some_and(|s| helm_media::CompatTrackMode::from_str_strict(s).is_ok());
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid addCompatTrack mode",
                        node.label
                    ));
                }
            }
            if let Some(raw) = node.config.get("compatPlacement") {
                let valid = raw
                    .as_str()
                    .is_some_and(|s| helm_media::CompatPlacement::from_str_strict(s).is_ok());
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid compatPlacement mode",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "ffmpeg_subtitle_tracks" {
            if let Some(raw) = node.config.get("defaultMode") {
                let valid = raw
                    .as_str()
                    .is_some_and(|s| helm_media::SubtitleDefaultMode::from_str_strict(s).is_ok());
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid defaultMode",
                        node.label
                    ));
                }
            }
            if let Some(raw) = node.config.get("convertTextTo") {
                let valid = raw
                    .as_str()
                    .is_some_and(|s| matches!(s, "copy" | "srt" | "mov_text"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid convertTextTo (expected 'copy', 'srt', or 'mov_text')",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "sub_flow" {
            let fid = node
                .config
                .get("flowId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if fid.is_empty() {
                return Err(format!(
                    "Node '{}' (Call Sub-Flow) requires a target flowId",
                    node.label
                ));
            }
            if let Some(raw_src) = node.config.get("inputSource") {
                let valid = raw_src
                    .as_str()
                    .is_some_and(|s| matches!(s, "working" | "original"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid inputSource (expected 'working' or 'original')",
                        node.label
                    ));
                }
            }
        }
        if node.block_type == "repeat_until_stable" {
            let fid = node
                .config
                .get("flowId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if fid.is_empty() {
                return Err(format!(
                    "Node '{}' (Repeat Sub-Flow Until Compliant) requires a target flowId",
                    node.label
                ));
            }
            let max_cycles = parse_cfg_num(node, "maxCycles", 4.0);
            if !max_cycles.is_finite()
                || max_cycles.fract() != 0.0
                || !(1.0..=10.0).contains(&max_cycles)
            {
                return Err(format!(
                    "Node '{}' requires integer maxCycles between 1 and 10",
                    node.label
                ));
            }
        }
        if node.block_type == "retry_sub_flow" {
            let fid = node
                .config
                .get("flowId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if fid.is_empty() {
                return Err(format!(
                    "Node '{}' (Bounded Retry Loop) requires a target flowId",
                    node.label
                ));
            }
            let max_attempts = parse_cfg_num(node, "maxAttempts", 3.0);
            if !max_attempts.is_finite()
                || max_attempts.fract() != 0.0
                || !(1.0..=10.0).contains(&max_attempts)
            {
                return Err(format!(
                    "Node '{}' requires integer maxAttempts between 1 and 10",
                    node.label
                ));
            }
            let step = parse_cfg_num(node, "qualityStep", -2.0);
            if !step.is_finite() || step.fract() != 0.0 || !(-20.0..=20.0).contains(&step) {
                return Err(format!(
                    "Node '{}' requires integer qualityStep between -20 and 20",
                    node.label
                ));
            }
            let min_q = parse_cfg_num(node, "minQuality", 14.0);
            let max_q = parse_cfg_num(node, "maxQuality", 36.0);
            if !min_q.is_finite()
                || !max_q.is_finite()
                || min_q.fract() != 0.0
                || max_q.fract() != 0.0
                || !(0.0..=51.0).contains(&min_q)
                || !(0.0..=51.0).contains(&max_q)
                || min_q > max_q
            {
                return Err(format!(
                    "Node '{}' requires integer minQuality <= maxQuality within 0..=51",
                    node.label
                ));
            }
        }
        if node.block_type == "ffmpeg_quality_stepdown" {
            let start_q = parse_cfg_num(node, "startQuality", 0.0);
            if !start_q.is_finite()
                || start_q.fract() != 0.0
                || !(0.0..=51.0).contains(&start_q)
            {
                return Err(format!(
                    "Node '{}' requires integer startQuality within 0..=51",
                    node.label
                ));
            }
            let step = parse_cfg_num(node, "qualityStep", -2.0);
            if !step.is_finite()
                || step.fract() != 0.0
                || step == 0.0
                || !(-20.0..=20.0).contains(&step)
            {
                return Err(format!(
                    "Node '{}' requires non-zero integer qualityStep between -20 and 20",
                    node.label
                ));
            }
            let min_q = parse_cfg_num(node, "minQuality", 16.0);
            let max_q = parse_cfg_num(node, "maxQuality", 34.0);
            if !min_q.is_finite()
                || !max_q.is_finite()
                || min_q.fract() != 0.0
                || max_q.fract() != 0.0
                || !(0.0..=51.0).contains(&min_q)
                || !(0.0..=51.0).contains(&max_q)
                || min_q > max_q
            {
                return Err(format!(
                    "Node '{}' requires integer minQuality <= maxQuality within 0..=51",
                    node.label
                ));
            }
            let max_attempts = parse_cfg_num(node, "maxAttempts", 4.0);
            if !max_attempts.is_finite()
                || max_attempts.fract() != 0.0
                || !(1.0..=10.0).contains(&max_attempts)
            {
                return Err(format!(
                    "Node '{}' requires integer maxAttempts between 1 and 10",
                    node.label
                ));
            }
            if let Some(raw_metric) = node.config.get("metric") {
                let valid = raw_metric
                    .as_str()
                    .is_some_and(|s| matches!(s, "vmaf_neg" | "ssimulacra2" | "ssim" | "cambi"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid metric (expected 'vmaf_neg', 'ssimulacra2', 'ssim', or 'cambi')",
                        node.label
                    ));
                }
            }
            if let Some(raw_stat) = node.config.get("stat") {
                let valid = raw_stat
                    .as_str()
                    .is_some_and(|s| matches!(s, "mean" | "min" | "p5" | "p95" | "max"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid stat (expected 'mean', 'min', 'p5', 'p95', or 'max')",
                        node.label
                    ));
                }
            }
            if let Some(raw_op) = node.config.get("operator") {
                let valid = raw_op
                    .as_str()
                    .is_some_and(|s| matches!(s, "gte" | "gt" | "lte" | "lt"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid operator (expected 'gte', 'gt', 'lte', or 'lt')",
                        node.label
                    ));
                }
            }
            let threshold = parse_cfg_num(node, "threshold", 93.0);
            if !threshold.is_finite() {
                return Err(format!(
                    "Node '{}' requires a finite numeric threshold",
                    node.label
                ));
            }
            let max_size_pct = parse_cfg_num(node, "maxSizePct", 99.0);
            if !max_size_pct.is_finite() || max_size_pct < 0.0 {
                return Err(format!(
                    "Node '{}' requires a non-negative finite maxSizePct",
                    node.label
                ));
            }
            let tol = parse_cfg_num(node, "durationTolerancePct", 5.0);
            if !tol.is_finite() || tol <= 0.0 {
                return Err(format!(
                    "Node '{}' requires a positive finite durationTolerancePct",
                    node.label
                ));
            }
            if let Some(raw_mode) = node.config.get("samplingMode") {
                let valid = raw_mode
                    .as_str()
                    .is_some_and(|s| matches!(s, "segments" | "subsample" | "full"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid samplingMode (expected 'segments', 'subsample', or 'full')",
                        node.label
                    ));
                }
            }
            if let Some(raw_model) = node.config.get("vmafModel") {
                let valid = raw_model
                    .as_str()
                    .is_some_and(|s| matches!(s, "auto" | "1080p" | "4k"));
                if !valid {
                    return Err(format!(
                        "Node '{}' has invalid vmafModel (expected 'auto', '1080p', or '4k')",
                        node.label
                    ));
                }
            }
        }
    }

    if input_nodes != 1 {
        return Err(format!(
            "Flow must contain exactly 1 Input File node (found {input_nodes})"
        ));
    }
    if error_handler_nodes > 1 {
        return Err(format!(
            "Flow may contain at most 1 On Flow Error node (found {error_handler_nodes})"
        ));
    }

    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut seen_source_ports: HashSet<(&str, &str)> = HashSet::new();

    for edge in &graph.edges {
        let Some(src_node) = node_map.get(edge.source.as_str()) else {
            return Err(format!("Edge '{}' references missing source '{}'", edge.id, edge.source));
        };
        let Some(dst_node) = node_map.get(edge.target.as_str()) else {
            return Err(format!("Edge '{}' references missing target '{}'", edge.id, edge.target));
        };
        if edge.source == edge.target {
            return Err(format!("Self-loop detected on node '{}'", src_node.label));
        }
        let src_def = &catalog[&src_node.block_type];
        if !src_def.outputs.iter().any(|p| p.id == edge.source_handle) {
            return Err(format!(
                "Edge '{}' references invalid output port '{}' on node '{}'",
                edge.id, edge.source_handle, src_node.label
            ));
        }
        let dst_def = &catalog[&dst_node.block_type];
        if !dst_def.has_input {
            return Err(format!(
                "Edge '{}' cannot connect into entry node '{}'",
                edge.id, dst_node.label
            ));
        }
        if !seen_source_ports.insert((edge.source.as_str(), edge.source_handle.as_str())) {
            return Err(format!(
                "Output port '{}' on node '{}' can only have one outgoing edge",
                edge.source_handle, src_node.label
            ));
        }
        adj.entry(edge.source.as_str())
            .or_default()
            .push(edge.target.as_str());
    }

    // Cycle detection via 3-color DFS (0 = unvisited, 1 = visiting, 2 = done)
    let mut color: HashMap<&str, u8> = HashMap::new();
    for id in node_map.keys() {
        if color.get(id).copied().unwrap_or(0) == 0 && has_cycle(id, &adj, &mut color) {
            return Err("Flow contains a cycle; flows must be directed acyclic graphs (DAGs)".to_string());
        }
    }

    // Validate that `require_node_tag` handoff boundaries are never placed inside an unfinished
    // FFmpeg builder sequence or after a terminal commit/stage block (since handoff checkpoints
    // transfer the working file + variables, not partial in-flight builder/commit state).
    let mut visited_states: HashSet<(&str, bool, bool)> = HashSet::new();
    let mut state_stack: Vec<(&str, bool, bool)> = Vec::new();
    for n in &graph.nodes {
        if n.block_type == "input_file" || n.block_type == "on_flow_error" {
            state_stack.push((n.id.as_str(), false, false));
        }
    }
    while let Some((nid, mut builder_active, mut committed)) = state_stack.pop() {
        if !visited_states.insert((nid, builder_active, committed)) {
            continue;
        }
        let Some(node) = node_map.get(nid) else {
            continue;
        };
        match node.block_type.as_str() {
            "ffmpeg_begin"
            | "ffmpeg_video"
            | "ffmpeg_audio"
            | "ffmpeg_ensure_audio"
            | "ffmpeg_subtitles"
            | "ffmpeg_audio_tracks"
            | "ffmpeg_subtitle_tracks"
            | "ffmpeg_remove_streams"
            | "ffmpeg_reorder_streams"
            | "ffmpeg_metadata"
            | "ffmpeg_hdr_options"
            | "ffmpeg_loudnorm"
            | "ffmpeg_auto_crop"
            | "ffmpeg_live_size_guard"
            | "ffmpeg_custom_args" => {
                builder_active = true;
            }
            "ffmpeg_execute" | "ffmpeg_quality_stepdown" | "reset_working_file" => {
                builder_active = false;
            }
            "replace_original" | "stage_for_approval" => {
                committed = true;
            }
            "require_node_tag" => {
                if builder_active {
                    return Err(format!(
                        "Node '{}' (require_node_tag) cannot be placed inside an unfinished FFmpeg builder sequence; place it before ffmpeg_begin or after ffmpeg_execute",
                        node.label
                    ));
                }
                if committed {
                    return Err(format!(
                        "Node '{}' (require_node_tag) cannot be placed after replace_original or stage_for_approval",
                        node.label
                    ));
                }
            }
            _ => {}
        }
        if let Some(nexts) = adj.get(nid) {
            for &next_id in nexts {
                state_stack.push((next_id, builder_active, committed));
            }
        }
    }

    Ok(())
}

fn has_cycle<'a>(
    u: &'a str,
    adj: &HashMap<&'a str, Vec<&'a str>>,
    color: &mut HashMap<&'a str, u8>,
) -> bool {
    color.insert(u, 1);
    if let Some(neighbors) = adj.get(u) {
        for &v in neighbors {
            match color.get(v).copied().unwrap_or(0) {
                1 => return true,
                0 => {
                    if has_cycle(v, adj, color) {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    color.insert(u, 2);
    false
}

fn parse_cfg_num(node: &FlowNode, key: &str, default: f64) -> f64 {
    match node.config.get(key) {
        None => default,
        Some(v) => v
            .as_f64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<f64>().ok()))
            .unwrap_or(f64::NAN),
    }
}

/// Return all distinct target Flow IDs referenced by `sub_flow` or `retry_sub_flow` blocks in `graph`.
pub fn referenced_sub_flow_ids(graph: &FlowGraph) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for node in &graph.nodes {
        if matches!(
            node.block_type.as_str(),
            "sub_flow" | "retry_sub_flow" | "repeat_until_stable"
        ) {
            if let Some(fid) = node
                .config
                .get("flowId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if seen.insert(fid.to_string()) {
                    out.push(fid.to_string());
                }
            }
        }
    }
    out
}

/// Rewrite `config.flowId` on all `sub_flow`, `retry_sub_flow`, and `repeat_until_stable` nodes according to `id_map`.
pub fn remap_sub_flow_ids(graph: &mut FlowGraph, id_map: &HashMap<String, String>) {
    for node in &mut graph.nodes {
        if matches!(
            node.block_type.as_str(),
            "sub_flow" | "retry_sub_flow" | "repeat_until_stable"
        ) {
            if let Some(fid) = node
                .config
                .get("flowId")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
            {
                if let Some(mapped) = id_map.get(&fid) {
                    node.config.insert(
                        "flowId".to_string(),
                        serde_json::Value::String(mapped.clone()),
                    );
                }
            }
        }
    }
}

/// Collect unique `pluginSlug` values referenced by `external_plugin` nodes in `graph`.
pub fn referenced_plugin_slugs(graph: &FlowGraph) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for node in &graph.nodes {
        if node.block_type == "external_plugin" {
            if let Some(slug) = node
                .config
                .get("pluginSlug")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if seen.insert(slug.to_string()) {
                    out.push(slug.to_string());
                }
            }
        }
    }
    out
}

/// Validate cross-flow references for a flow being created (`self_flow_id = None`) or updated
/// (`self_flow_id = Some(id)`):
/// - Every referenced `flowId` exists in `all_flows`
/// - No self-invocation or multi-flow recursion cycle (`A -> B -> A`)
/// - Maximum sub-flow nesting depth does not exceed `MAX_SUBFLOW_DEPTH`
pub fn validate_flow_references(
    self_flow_id: Option<&str>,
    graph: &FlowGraph,
    all_flows: &HashMap<String, FlowRecord>,
) -> Result<(), String> {
    // Check direct references first for clear error messages.
    for node in &graph.nodes {
        if matches!(
            node.block_type.as_str(),
            "sub_flow" | "retry_sub_flow" | "repeat_until_stable"
        ) {
            let fid = node
                .config
                .get("flowId")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            if fid.is_empty() {
                return Err(format!("Node '{}' requires a target Sub-Flow", node.label));
            }
            if self_flow_id.is_some_and(|sid| sid == fid) {
                return Err(format!(
                    "Node '{}' cannot call its own flow recursively",
                    node.label
                ));
            }
            if !all_flows.contains_key(fid) {
                return Err(format!(
                    "Node '{}' references unknown sub-flow '{fid}'",
                    node.label
                ));
            }
        }
    }

    // Linear O(V + E) memoized 3-color DFS over the flow call graph to detect any cycle and
    // compute the maximum nesting depth from every flow (including callers of an updated flow).
    const NEW_SENTINEL: &str = "__candidate_new_flow__";
    let root_key = self_flow_id.unwrap_or(NEW_SENTINEL);

    #[derive(Clone, Copy)]
    enum VisitState {
        Visiting,
        Done(usize), // max sub-flow chain depth rooted at this node
    }

    fn dfs_memo(
        curr: &str,
        root_key: &str,
        root_graph: &FlowGraph,
        all_flows: &HashMap<String, FlowRecord>,
        memo: &mut HashMap<String, VisitState>,
    ) -> Result<usize, String> {
        if let Some(&state) = memo.get(curr) {
            return match state {
                VisitState::Visiting => {
                    let name = all_flows
                        .get(curr)
                        .map(|f| f.name.as_str())
                        .unwrap_or(curr);
                    Err(format!("Recursive sub-flow cycle detected involving '{name}'"))
                }
                VisitState::Done(d) => Ok(d),
            };
        }

        memo.insert(curr.to_string(), VisitState::Visiting);

        let g = if curr == root_key {
            root_graph
        } else if let Some(rec) = all_flows.get(curr) {
            &rec.graph
        } else {
            memo.insert(curr.to_string(), VisitState::Done(0));
            return Ok(0);
        };

        let mut max_child_depth = 0usize;
        for target in referenced_sub_flow_ids(g) {
            let child_depth = dfs_memo(&target, root_key, root_graph, all_flows, memo)?;
            let candidate_depth = child_depth + 1;
            if candidate_depth > MAX_SUBFLOW_DEPTH {
                return Err(format!(
                    "Sub-flow nesting depth exceeds maximum of {MAX_SUBFLOW_DEPTH}"
                ));
            }
            if candidate_depth > max_child_depth {
                max_child_depth = candidate_depth;
            }
        }

        memo.insert(curr.to_string(), VisitState::Done(max_child_depth));
        Ok(max_child_depth)
    }

    let mut memo: HashMap<String, VisitState> = HashMap::new();
    // 1. Validate outgoing sub-flow call chains from the candidate flow.
    dfs_memo(root_key, root_key, graph, all_flows, &mut memo)?;

    // 2. If updating an existing flow, ensure no existing caller now forms a cycle or exceeds
    //    MAX_SUBFLOW_DEPTH through this updated flow. Shared subgraphs are memoized in O(V + E).
    if self_flow_id.is_some() {
        for fid in all_flows.keys() {
            if fid == root_key {
                continue;
            }
            dfs_memo(fid, root_key, graph, all_flows, &mut memo)?;
        }
    }

    // 3. Cross-subflow Direct In-Place MKVPropEdit safety check:
    //    - A `retry_sub_flow` loop may never invoke a sub-flow that mutates the source in place.
    //    - No path (across sub-flows) may run `mkvpropedit_edit (in_place_source)` followed by
    //      `stage_for_approval` or any cache-producing encode/remux/working_copy block.
    fn is_in_place_propedit(node: &FlowNode) -> bool {
        node.block_type == "mkvpropedit_edit"
            && node
                .config
                .get("editMode")
                .and_then(|v| v.as_str())
                .unwrap_or("working_copy")
                == "in_place_source"
    }

    fn is_cache_or_stage_block(node: &FlowNode) -> bool {
        let is_working_copy_propedit = node.block_type == "mkvpropedit_edit"
            && node
                .config
                .get("editMode")
                .and_then(|v| v.as_str())
                .unwrap_or("working_copy")
                != "in_place_source";
        is_working_copy_propedit
            || matches!(
                node.block_type.as_str(),
                "stage_for_approval" | "workspace_copy" | "workspace_reset"
                    | "ffmpeg_execute"
                    | "ffmpeg_quality_stepdown"
                    | "handbrake_encode"
                    | "mkvtoolnix_remux"
                    | "extract_subtitles"
                    | "import_subtitles"
                    | "reset_working_file"
            )
    }

    fn flow_summary(
        fid: &str,
        root_key: &str,
        root_graph: &FlowGraph,
        all_flows: &HashMap<String, FlowRecord>,
        cache: &mut HashMap<String, (bool, bool)>,
    ) -> (bool, bool) {
        if let Some(&res) = cache.get(fid) {
            return res;
        }
        let g = if fid == root_key {
            root_graph
        } else if let Some(rec) = all_flows.get(fid) {
            &rec.graph
        } else {
            return (false, false);
        };
        let mut has_in_place = false;
        let mut has_cache_or_stage = false;
        for n in &g.nodes {
            if is_in_place_propedit(n) {
                has_in_place = true;
            }
            if is_cache_or_stage_block(n) {
                has_cache_or_stage = true;
            }
            if matches!(
                n.block_type.as_str(),
                "sub_flow" | "retry_sub_flow" | "repeat_until_stable"
            ) {
                if let Some(child_id) = n
                    .config
                    .get("flowId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let (ci, cc) = flow_summary(child_id, root_key, root_graph, all_flows, cache);
                    has_in_place |= ci;
                    has_cache_or_stage |= cc;
                }
            }
        }
        cache.insert(fid.to_string(), (has_in_place, has_cache_or_stage));
        (has_in_place, has_cache_or_stage)
    }

    fn validate_cross_subflow_in_place(
        fid: &str,
        root_key: &str,
        root_graph: &FlowGraph,
        all_flows: &HashMap<String, FlowRecord>,
        cache: &mut HashMap<String, (bool, bool)>,
    ) -> Result<(), String> {
        let g = if fid == root_key {
            root_graph
        } else if let Some(rec) = all_flows.get(fid) {
            &rec.graph
        } else {
            return Ok(());
        };
        let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
        for e in &g.edges {
            adj.entry(e.source.as_str())
                .or_default()
                .push(e.target.as_str());
        }
        let node_by_id: HashMap<&str, &FlowNode> =
            g.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

        for node in &g.nodes {
            if matches!(
                node.block_type.as_str(),
                "retry_sub_flow" | "repeat_until_stable"
            ) {
                if let Some(child_id) = node
                    .config
                    .get("flowId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let (child_in_place, _) =
                        flow_summary(child_id, root_key, root_graph, all_flows, cache);
                    if child_in_place {
                        return Err(format!(
                            "Retry loop '{}' cannot invoke a sub-flow containing Direct In-Place MKVPropEdit; switch editMode to 'Working Copy in Cache'",
                            node.label
                        ));
                    }
                }
            }

            let node_mutates_in_place = is_in_place_propedit(node)
                || (node.block_type == "sub_flow"
                    && node
                        .config
                        .get("flowId")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some_and(|cid| {
                            flow_summary(cid, root_key, root_graph, all_flows, cache).0
                        }));
            if !node_mutates_in_place {
                continue;
            }

            let mut seen: HashSet<&str> = HashSet::new();
            let mut q: VecDeque<&str> = VecDeque::new();
            for e in &g.edges {
                if e.source == node.id {
                    if is_in_place_propedit(node) && e.source_handle == "skipped" {
                        continue;
                    }
                    q.push_back(e.target.as_str());
                }
            }
            while let Some(cur) = q.pop_front() {
                if !seen.insert(cur) {
                    continue;
                }
                if let Some(dn) = node_by_id.get(cur) {
                    let downstream_produces_cache_or_stage = is_cache_or_stage_block(dn)
                        || (matches!(
                            dn.block_type.as_str(),
                            "sub_flow" | "retry_sub_flow" | "repeat_until_stable"
                        )
                            && dn
                                .config
                                .get("flowId")
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .is_some_and(|cid| {
                                    flow_summary(cid, root_key, root_graph, all_flows, cache).1
                                }));
                    if downstream_produces_cache_or_stage {
                        return Err(format!(
                            "Node '{}' performs Direct In-Place MKVPropEdit and cannot feed into '{}'; switch editMode to 'Working Copy in Cache'",
                            node.label, dn.label
                        ));
                    }
                }
                if let Some(nxts) = adj.get(cur) {
                    for &nxt in nxts {
                        q.push_back(nxt);
                    }
                }
            }
        }
        Ok(())
    }

    let mut summary_cache: HashMap<String, (bool, bool)> = HashMap::new();
    validate_cross_subflow_in_place(root_key, root_key, graph, all_flows, &mut summary_cache)?;
    if self_flow_id.is_some() {
        for fid in all_flows.keys() {
            if fid == root_key {
                continue;
            }
            validate_cross_subflow_in_place(fid, root_key, graph, all_flows, &mut summary_cache)?;
        }
    }

    Ok(())
}

/// Transitively collect all `FlowRecord`s referenced by `sub_flow` / `retry_sub_flow` nodes in
/// `root_graph` via BFS (shortest depth first), up to `MAX_SUBFLOW_DEPTH`.
pub fn collect_sub_flow_snapshots(
    root_graph: &FlowGraph,
    all_flows: &HashMap<String, FlowRecord>,
) -> HashMap<String, FlowRecord> {
    let mut collected: HashMap<String, FlowRecord> = HashMap::new();
    let mut queue: VecDeque<(&FlowGraph, usize)> = VecDeque::new();
    queue.push_back((root_graph, 0));

    while let Some((g, depth)) = queue.pop_front() {
        if depth >= MAX_SUBFLOW_DEPTH {
            continue;
        }
        for fid in referenced_sub_flow_ids(g) {
            if collected.contains_key(&fid) {
                continue;
            }
            if let Some(rec) = all_flows.get(&fid) {
                collected.insert(fid.clone(), rec.clone());
                queue.push_back((&rec.graph, depth + 1));
            }
        }
    }
    collected
}

/// Walk all reachable paths from `input_file` with exact execution builder defaults to predict
/// whether any reachable FFmpeg or HandBrake encode in this flow can invoke a GPU encoder.
pub fn flow_uses_gpu(graph: &FlowGraph, caps: &NodeCapabilities) -> bool {
    flow_uses_gpu_with_subflows(graph, &HashMap::new(), caps)
}

fn node_passes_require_node_tag(
    node: &FlowNode,
    node_tags: &[String],
    is_embedded: bool,
) -> bool {
    let raw_tags = node
        .config
        .get("tags")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let req_tags = helm_core::normalize_node_tags(vec![raw_tags.to_string()]);
    let req_emb = node
        .config
        .get("requireEmbedded")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    (!req_emb || is_embedded) && helm_core::node_matches_required_tags(node_tags, &req_tags)
}

pub fn flow_uses_gpu_with_subflows(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    caps: &NodeCapabilities,
) -> bool {
    let mut active_stack = HashSet::new();
    let mut memo: HashMap<(String, usize), bool> = HashMap::new();
    let (uses_gpu, _) = flow_uses_gpu_inner(
        graph,
        sub_flows,
        caps,
        None,
        None,
        &mut active_stack,
        &mut memo,
        0,
    );
    uses_gpu
}

/// Leg-aware variant of [`flow_uses_gpu_with_subflows`]: starts traversal at `start_node_id`
/// (or `input_file` when `None`) and stops at any top-level `require_node_tag` boundary (other
/// than `start_node_id`) that the target node does not satisfy, because execution will hand off
/// there instead of running downstream blocks on this node.
pub fn flow_uses_gpu_for_node(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    caps: &NodeCapabilities,
    node_tags: &[String],
    is_embedded: bool,
    start_node_id: Option<&str>,
) -> bool {
    let mut active_stack = HashSet::new();
    let mut memo: HashMap<(String, usize), bool> = HashMap::new();
    let (uses_gpu, _) = flow_uses_gpu_inner(
        graph,
        sub_flows,
        caps,
        Some((node_tags, is_embedded)),
        start_node_id,
        &mut active_stack,
        &mut memo,
        0,
    );
    uses_gpu
}

fn flow_uses_gpu_inner(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    caps: &NodeCapabilities,
    node_ctx: Option<(&[String], bool)>,
    start_node_id: Option<&str>,
    active_stack: &mut HashSet<String>,
    memo: &mut HashMap<(String, usize), bool>,
    depth: usize,
) -> (bool, bool) {
    if depth > MAX_SUBFLOW_DEPTH {
        return (false, false);
    }
    let node_map: HashMap<&str, &helm_core::FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let entry_id = if let Some(sid) = start_node_id {
        if !node_map.contains_key(sid) {
            return (false, false);
        }
        sid
    } else {
        let Some(entry) = graph.nodes.iter().find(|n| n.block_type == "input_file") else {
            return (false, false);
        };
        entry.id.as_str()
    };
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &graph.edges {
        if node_map.contains_key(edge.source.as_str()) && node_map.contains_key(edge.target.as_str())
        {
            adj.entry(edge.source.as_str())
                .or_default()
                .push(edge.target.as_str());
        }
    }

    // Track (node_id, active_ff_hw_accel, active_ff_codec) along each reachable branch
    let mut visited: HashSet<(&str, &'static str, String)> = HashSet::new();
    let mut stack: Vec<(&str, HwAccelPreference, String)> =
        vec![(entry_id, HwAccelPreference::Auto, "hevc".to_string())];
    if depth == 0 {
        if let Some(err_entry) = graph.nodes.iter().find(|n| n.block_type == "on_flow_error") {
            stack.push((
                err_entry.id.as_str(),
                HwAccelPreference::Auto,
                "hevc".to_string(),
            ));
        }
    }
    let mut hit_cycle = false;

    while let Some((nid, mut ff_hw, mut ff_codec)) = stack.pop() {
        let hw_key = hw_pref_key(ff_hw);
        if !visited.insert((nid, hw_key, ff_codec.clone())) {
            continue;
        }
        let Some(node) = node_map.get(nid) else {
            continue;
        };

        match node.block_type.as_str() {
            "ffmpeg_begin" => {
                ff_hw = node
                    .config
                    .get("hwAccel")
                    .and_then(|v| v.as_str())
                    .map(parse_hw_pref)
                    .unwrap_or(HwAccelPreference::Auto);
                // Match engine.rs FfmpegBuilderState::default() reset on ffmpeg_begin
                ff_codec = "hevc".to_string();
            }
            "ffmpeg_video" => {
                ff_codec = node
                    .config
                    .get("codec")
                    .and_then(|v| v.as_str())
                    .unwrap_or("hevc")
                    .to_string();
            }
            "ffmpeg_execute" | "ffmpeg_quality_stepdown" => {
                let profile = TranscodeProfile {
                    engine: MediaEngine::Ffmpeg,
                    target_codec: ff_codec.clone(),
                    hw_accel: ff_hw,
                    ..Default::default()
                };
                if profile_uses_gpu(&profile, caps) {
                    return (true, hit_cycle);
                }
            }
            "handbrake_encode" => {
                let codec = node
                    .config
                    .get("codec")
                    .and_then(|v| v.as_str())
                    .unwrap_or("hevc");
                let hw = node
                    .config
                    .get("hwAccel")
                    .and_then(|v| v.as_str())
                    .map(parse_hw_pref)
                    .unwrap_or(HwAccelPreference::Auto);
                let profile = TranscodeProfile {
                    engine: MediaEngine::Handbrake,
                    target_codec: codec.to_string(),
                    hw_accel: hw,
                    ..Default::default()
                };
                if profile_uses_gpu(&profile, caps) {
                    return (true, hit_cycle);
                }
            }
            "health_check" => {
                let mode = node
                    .config
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("quick");
                let gpu_mode = node
                    .config
                    .get("gpuMode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("off");
                if (mode.eq_ignore_ascii_case("thorough") || mode.eq_ignore_ascii_case("both"))
                    && !gpu_mode.eq_ignore_ascii_case("off")
                {
                    if gpu_mode.eq_ignore_ascii_case("auto") {
                        if helm_media::select_hwaccel_for_health_decode(caps).is_some() {
                            return (true, hit_cycle);
                        }
                    } else {
                        return (true, hit_cycle);
                    }
                }
            }
            "sub_flow" | "retry_sub_flow" | "repeat_until_stable" => {
                if let Some(fid) = node
                    .config
                    .get("flowId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                {
                    if let Some(sub) = sub_flows.get(fid) {
                        let key = (fid.to_string(), depth + 1);
                        if let Some(&cached) = memo.get(&key) {
                            if cached {
                                return (true, hit_cycle);
                            }
                        } else if active_stack.insert(fid.to_string()) {
                            let (child_gpu, child_cycle) = flow_uses_gpu_inner(
                                &sub.graph,
                                sub_flows,
                                caps,
                                node_ctx,
                                None,
                                active_stack,
                                memo,
                                depth + 1,
                            );
                            active_stack.remove(fid);
                            if child_cycle {
                                hit_cycle = true;
                            } else {
                                memo.insert(key, child_gpu);
                            }
                            if child_gpu {
                                return (true, hit_cycle);
                            }
                        } else {
                            hit_cycle = true;
                        }
                    }
                }
            }
            "require_node_tag"
                if depth == 0
                    && start_node_id != Some(nid)
                    && node_ctx.is_some_and(|(tags, emb)| !node_passes_require_node_tag(node, tags, emb)) =>
            {
                continue;
            }
            "stop_skip" | "fail_flow" => continue,
            _ => {}
        }

        if let Some(nexts) = adj.get(nid) {
            for &nxt in nexts {
                stack.push((nxt, ff_hw, ff_codec.clone()));
            }
        }
    }
    (false, hit_cycle)
}

fn hw_pref_key(pref: HwAccelPreference) -> &'static str {
    match pref {
        HwAccelPreference::Auto => "auto",
        HwAccelPreference::Nvenc => "nvenc",
        HwAccelPreference::Vaapi => "vaapi",
        HwAccelPreference::Qsv => "qsv",
        HwAccelPreference::Amf => "amf",
        HwAccelPreference::Videotoolbox => "videotoolbox",
        HwAccelPreference::Cpu => "cpu",
    }
}

pub fn parse_hw_pref(s: &str) -> HwAccelPreference {
    match s.to_lowercase().as_str() {
        "nvenc" => HwAccelPreference::Nvenc,
        "vaapi" => HwAccelPreference::Vaapi,
        "qsv" => HwAccelPreference::Qsv,
        "amf" => HwAccelPreference::Amf,
        "videotoolbox" => HwAccelPreference::Videotoolbox,
        "cpu" => HwAccelPreference::Cpu,
        _ => HwAccelPreference::Auto,
    }
}

/// Returns `true` when `caps` has every external binary required by reachable media blocks
/// in `graph` (`ffmpeg`, `ffprobe`, `HandBrakeCLI`, `mkvmerge`, `vmaf`).
pub fn flow_node_has_required_tools(graph: &FlowGraph, caps: &NodeCapabilities) -> bool {
    flow_node_has_required_tools_with_subflows(graph, &HashMap::new(), caps)
}

pub fn flow_node_has_required_tools_with_subflows(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    caps: &NodeCapabilities,
) -> bool {
    let mut active_stack = HashSet::new();
    let mut memo: HashMap<(String, usize), bool> = HashMap::new();
    let (ok, _) = flow_node_has_required_tools_inner(
        graph,
        sub_flows,
        caps,
        None,
        None,
        &mut active_stack,
        &mut memo,
        0,
    );
    ok
}

/// Leg-aware variant of [`flow_node_has_required_tools_with_subflows`]: starts traversal at
/// `start_node_id` (or `input_file` when `None`) and stops at any top-level `require_node_tag`
/// boundary (other than `start_node_id`) that the target node does not satisfy.
pub fn flow_node_has_required_tools_for_node(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    caps: &NodeCapabilities,
    node_tags: &[String],
    is_embedded: bool,
    start_node_id: Option<&str>,
) -> bool {
    let mut active_stack = HashSet::new();
    let mut memo: HashMap<(String, usize), bool> = HashMap::new();
    let (ok, _) = flow_node_has_required_tools_inner(
        graph,
        sub_flows,
        caps,
        Some((node_tags, is_embedded)),
        start_node_id,
        &mut active_stack,
        &mut memo,
        0,
    );
    ok
}

fn flow_node_has_required_tools_inner(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    caps: &NodeCapabilities,
    node_ctx: Option<(&[String], bool)>,
    start_node_id: Option<&str>,
    active_stack: &mut HashSet<String>,
    memo: &mut HashMap<(String, usize), bool>,
    depth: usize,
) -> (bool, bool) {
    if depth > MAX_SUBFLOW_DEPTH {
        return (true, false);
    }
    let node_map: HashMap<&str, &FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let entry_id = if let Some(sid) = start_node_id {
        if !node_map.contains_key(sid) {
            return (false, false);
        }
        sid
    } else {
        let Some(entry) = graph.nodes.iter().find(|n| n.block_type == "input_file") else {
            return (false, false);
        };
        entry.id.as_str()
    };

    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &graph.edges {
        if node_map.contains_key(edge.source.as_str())
            && node_map.contains_key(edge.target.as_str())
        {
            adj.entry(edge.source.as_str())
                .or_default()
                .push(edge.target.as_str());
        }
    }

    let mut visited: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = vec![entry_id];
    if depth == 0 {
        if let Some(err_entry) = graph.nodes.iter().find(|n| n.block_type == "on_flow_error") {
            stack.push(err_entry.id.as_str());
        }
    }
    let mut hit_cycle = false;

    while let Some(nid) = stack.pop() {
        if !visited.insert(nid) {
            continue;
        }
        let Some(node) = node_map.get(nid) else {
            continue;
        };

        match node.block_type.as_str() {
            "ffmpeg_execute" | "extract_subtitles" | "import_subtitles" => {
                if caps.ffmpeg_version.is_none() || caps.ffprobe_version.is_none() {
                    return (false, hit_cycle);
                }
            }
            "health_check" => {
                let mode = node
                    .config
                    .get("mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("quick");
                let quick_engine = node
                    .config
                    .get("quickEngine")
                    .and_then(|v| v.as_str())
                    .unwrap_or("ffprobe");
                let runs_quick = mode.eq_ignore_ascii_case("quick")
                    || mode.eq_ignore_ascii_case("both");
                let runs_thorough = mode.eq_ignore_ascii_case("thorough")
                    || mode.eq_ignore_ascii_case("both");
                if runs_quick && quick_engine.eq_ignore_ascii_case("handbrake") {
                    if caps.handbrake_version.is_none() {
                        return (false, hit_cycle);
                    }
                } else if runs_quick && caps.ffprobe_version.is_none() {
                    return (false, hit_cycle);
                }
                if runs_thorough
                    && (caps.ffmpeg_version.is_none() || caps.ffprobe_version.is_none())
                {
                    return (false, hit_cycle);
                }
            }
            "ffmpeg_loudnorm" | "ffmpeg_auto_crop" => {
                if caps.ffmpeg_version.is_none() {
                    return (false, hit_cycle);
                }
            }
            "ffmpeg_quality_stepdown" => {
                if caps.ffmpeg_version.is_none() || caps.ffprobe_version.is_none() {
                    return (false, hit_cycle);
                }
                let metric = node
                    .config
                    .get("metric")
                    .and_then(|v| v.as_str())
                    .unwrap_or("vmaf_neg");
                if matches!(metric, "vmaf_neg" | "cambi") && caps.vmaf_version.is_none() {
                    return (false, hit_cycle);
                }
            }
            "handbrake_encode" => {
                if caps.handbrake_version.is_none() || caps.ffprobe_version.is_none() {
                    return (false, hit_cycle);
                }
            }
            "mkvtoolnix_remux" => {
                if caps.mkvmerge_version.is_none() || caps.ffprobe_version.is_none() {
                    return (false, hit_cycle);
                }
            }
            "mkvpropedit_edit" => {
                if caps.mkvpropedit_version.is_none() || caps.ffprobe_version.is_none() {
                    return (false, hit_cycle);
                }
            }
            "measure_quality" => {
                if caps.ffmpeg_version.is_none() || caps.ffprobe_version.is_none() {
                    return (false, hit_cycle);
                }
                let vmaf_neg = node.config.get("vmafNeg").and_then(|v| v.as_bool()).unwrap_or(true);
                let cambi = node.config.get("cambi").and_then(|v| v.as_bool()).unwrap_or(true);
                if (vmaf_neg || cambi) && caps.vmaf_version.is_none() {
                    return (false, hit_cycle);
                }
            }
            "sub_flow" | "retry_sub_flow" | "repeat_until_stable" => {
                if let Some(fid) = node
                    .config
                    .get("flowId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                {
                    if let Some(sub) = sub_flows.get(fid) {
                        let key = (fid.to_string(), depth + 1);
                        if let Some(&cached) = memo.get(&key) {
                            if !cached {
                                return (false, hit_cycle);
                            }
                        } else if active_stack.insert(fid.to_string()) {
                            let (ok, child_cycle) = flow_node_has_required_tools_inner(
                                &sub.graph,
                                sub_flows,
                                caps,
                                node_ctx,
                                None,
                                active_stack,
                                memo,
                                depth + 1,
                            );
                            active_stack.remove(fid);
                            if child_cycle {
                                hit_cycle = true;
                            } else {
                                memo.insert(key, ok);
                            }
                            if !ok {
                                return (false, hit_cycle);
                            }
                        } else {
                            hit_cycle = true;
                        }
                    }
                }
            }
            "require_node_tag"
                if depth == 0
                    && start_node_id != Some(nid)
                    && node_ctx.is_some_and(|(tags, emb)| !node_passes_require_node_tag(node, tags, emb)) =>
            {
                continue;
            }
            "stop_skip" | "fail_flow" => continue,
            _ => {}
        }

        if let Some(nexts) = adj.get(nid) {
            for &nxt in nexts {
                stack.push(nxt);
            }
        }
    }

    (true, hit_cycle)
}

#[derive(Debug, Clone)]
pub struct FlowOutputVerificationSpec {
    pub allowed_containers: HashSet<String>,
    pub duration_tolerance_pct: f64,
    pub allows_replace: bool,
    pub allows_stage: bool,
    /// A remote node can only omit content when the dispatched graph permits it.
    pub return_checks: crate::return_checks::ReturnChecks,
}

/// Extract all output containers, permitted terminal actions, and the maximum duration tolerance
/// configured across reachable blocks in `graph` so server-side remote verification validates
/// against the Flow's actual output expectations rather than the library's unused quick profile.
pub fn flow_output_verification_spec(graph: &FlowGraph) -> FlowOutputVerificationSpec {
    flow_output_verification_spec_with_subflows(graph, &HashMap::new())
}

pub fn flow_output_verification_spec_with_subflows(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
) -> FlowOutputVerificationSpec {
    let mut active_stack = HashSet::new();
    let mut memo: HashMap<(String, usize), FlowOutputVerificationSpec> = HashMap::new();
    let (spec, _) =
        flow_output_verification_spec_inner(graph, sub_flows, &mut active_stack, &mut memo, 0);
    spec
}

fn flow_output_verification_spec_inner(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    active_stack: &mut HashSet<String>,
    memo: &mut HashMap<(String, usize), FlowOutputVerificationSpec>,
    depth: usize,
) -> (FlowOutputVerificationSpec, bool) {
    let mut allowed_containers = HashSet::new();
    let mut max_tol = 5.0_f64;
    let mut allows_replace = false;
    let mut allows_stage = false;
    let mut return_checks = crate::return_checks::ReturnChecks::new(graph);

    if depth > MAX_SUBFLOW_DEPTH {
        return (
            FlowOutputVerificationSpec {
                allowed_containers,
                duration_tolerance_pct: max_tol,
                allows_replace,
                allows_stage,
                return_checks,
            },
            false,
        );
    }

    let node_map: HashMap<&str, &FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let Some(entry) = graph.nodes.iter().find(|n| n.block_type == "input_file") else {
        return (
            FlowOutputVerificationSpec {
                allowed_containers,
                duration_tolerance_pct: max_tol,
                allows_replace,
                allows_stage,
                return_checks,
            },
            false,
        );
    };

    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &graph.edges {
        if node_map.contains_key(edge.source.as_str())
            && node_map.contains_key(edge.target.as_str())
        {
            adj.entry(edge.source.as_str())
                .or_default()
                .push(edge.target.as_str());
        }
    }

    let mut visited: HashSet<(&str, String)> = HashSet::new();
    let mut stack: Vec<(&str, String)> = vec![(entry.id.as_str(), "mkv".to_string())];
    if let Some(err_entry) = graph.nodes.iter().find(|n| n.block_type == "on_flow_error") {
        stack.push((err_entry.id.as_str(), "mkv".to_string()));
    }
    let mut hit_cycle = false;

    while let Some((nid, mut ff_container)) = stack.pop() {
        if !visited.insert((nid, ff_container.clone())) {
            continue;
        }
        let Some(node) = node_map.get(nid) else {
            continue;
        };

        match node.block_type.as_str() {
            "ffmpeg_begin" => {
                ff_container = node
                    .config
                    .get("container")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "mkv".to_string());
            }
            "ffmpeg_execute" | "ffmpeg_quality_stepdown" => {
                allowed_containers.insert(ff_container.clone());
                if let Some(tol) = node
                    .config
                    .get("durationTolerancePct")
                    .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                {
                    if tol.is_finite() && tol > 0.0 {
                        max_tol = max_tol.max(tol);
                    }
                }
            }
            "handbrake_encode" => {
                let c = node
                    .config
                    .get("container")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "mkv".to_string());
                allowed_containers.insert(c);
            }
            "mkvtoolnix_remux" | "mkvpropedit_edit" => {
                allowed_containers.insert("mkv".to_string());
            }
            "import_subtitles" => {
                let c = node
                    .config
                    .get("container")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().trim_start_matches('.').to_lowercase())
                    .unwrap_or_default();
                if !c.is_empty() && c != "keep" && c != "original" {
                    allowed_containers.insert(c);
                }
            }
            "replace_original" => {
                allows_replace = true;
            }
            "stage_for_approval" => {
                allows_stage = true;
            }
            "sub_flow" | "retry_sub_flow" | "repeat_until_stable" => {
                let propagate = node
                    .config
                    .get("propagateCommit")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if let Some(fid) = node
                    .config
                    .get("flowId")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                {
                    if let Some(sub) = sub_flows.get(fid) {
                        let key = (fid.to_string(), depth + 1);
                        let child_spec_opt = if let Some(cached) = memo.get(&key) {
                            Some(cached.clone())
                        } else if active_stack.insert(fid.to_string()) {
                            let (spec, child_cycle) = flow_output_verification_spec_inner(
                                &sub.graph,
                                sub_flows,
                                active_stack,
                                memo,
                                depth + 1,
                            );
                            active_stack.remove(fid);
                            if child_cycle {
                                hit_cycle = true;
                            } else {
                                memo.insert(key, spec.clone());
                            }
                            Some(spec)
                        } else {
                            hit_cycle = true;
                            None
                        };
                        if let Some(child_spec) = child_spec_opt {
                            allowed_containers.extend(child_spec.allowed_containers);
                            max_tol = max_tol.max(child_spec.duration_tolerance_pct);
                            return_checks.add_child(fid, child_spec.return_checks);
                            if propagate {
                                allows_replace |= child_spec.allows_replace;
                                allows_stage |= child_spec.allows_stage;
                            }
                        }
                    }
                }
            }
            "stop_skip" | "fail_flow" => continue,
            _ => {}
        }

        if let Some(nexts) = adj.get(nid) {
            for &nxt in nexts {
                stack.push((nxt, ff_container.clone()));
            }
        }
    }

    (
        FlowOutputVerificationSpec {
            allowed_containers,
            duration_tolerance_pct: max_tol,
            allows_replace,
            allows_stage,
            return_checks,
        },
        hit_cycle,
    )
}

/// Returns `true` if any reachable block in `graph` requires server-local resources (external
/// plugins or integration credentials) and therefore must execute on the embedded node rather
/// than a remote worker node.
pub fn flow_requires_embedded_node(graph: &FlowGraph) -> bool {
    flow_requires_embedded_node_with_subflows(graph, &HashMap::new())
}

pub fn flow_requires_embedded_node_with_subflows(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
) -> bool {
    flow_requires_embedded_node_from(graph, sub_flows, None)
}

/// Returns `true` if executing `graph` starting from `start_node_id` (or `input_file` if `None`)
/// can reach a server-only block (`external_plugin`, `notify_integration`, `in_place_source`)
/// before crossing a `require_node_tag` handoff boundary with `requireEmbedded=true`.
pub fn flow_requires_embedded_node_from(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    start_node_id: Option<&str>,
) -> bool {
    let mut active_stack = HashSet::new();
    let mut memo: HashMap<(String, usize), bool> = HashMap::new();
    let (req, _) = flow_requires_embedded_node_inner(
        graph,
        sub_flows,
        start_node_id,
        &mut active_stack,
        &mut memo,
        0,
    );
    req
}

fn flow_requires_embedded_node_inner(
    graph: &FlowGraph,
    sub_flows: &HashMap<String, FlowRecord>,
    start_node_id: Option<&str>,
    active_stack: &mut HashSet<String>,
    memo: &mut HashMap<(String, usize), bool>,
    depth: usize,
) -> (bool, bool) {
    if depth > MAX_SUBFLOW_DEPTH {
        return (false, false);
    }
    let node_map: HashMap<&str, &FlowNode> =
        graph.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let entry_id = if let Some(sid) = start_node_id {
        if !node_map.contains_key(sid) {
            return (false, false);
        }
        sid
    } else {
        let Some(entry) = graph.nodes.iter().find(|n| n.block_type == "input_file") else {
            return (false, false);
        };
        entry.id.as_str()
    };
    let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
    for edge in &graph.edges {
        if node_map.contains_key(edge.source.as_str())
            && node_map.contains_key(edge.target.as_str())
        {
            adj.entry(edge.source.as_str())
                .or_default()
                .push(edge.target.as_str());
        }
    }
    let mut visited: HashSet<&str> = HashSet::new();
    let mut stack: Vec<&str> = vec![entry_id];
    if depth == 0 {
        if let Some(err_entry) = graph.nodes.iter().find(|n| n.block_type == "on_flow_error") {
            stack.push(err_entry.id.as_str());
        }
    }
    let mut hit_cycle = false;
    while let Some(nid) = stack.pop() {
        if !visited.insert(nid) {
            continue;
        }
        if let Some(node) = node_map.get(nid) {
            match node.block_type.as_str() {
                // Sidecars need the source filesystem. Dynamic stream selections need
                // the live planner's exact counts, which remote return checks cannot infer.
                "lookup_original_language" | "extract_subtitles" | "import_subtitles" | "ffmpeg_ensure_audio"
                | "ffmpeg_remove_streams" | "ffmpeg_reorder_streams" => return (true, hit_cycle),
                "ffmpeg_begin" if node.config.get("forceConform").and_then(|v| v.as_bool()) == Some(true)
                    || node.config.get("container").and_then(|v| v.as_str())
                        .is_some_and(crate::flow_ffmpeg::is_audio_only_container) => return (true, hit_cycle),
                "ffmpeg_audio_tracks" | "ffmpeg_subtitle_tracks"
                    if node.config.get("keepLanguages").and_then(|v| v.as_str()).is_some_and(|s| s.contains("{{"))
                        || (node.block_type == "ffmpeg_audio_tracks" && crate::flow_ffmpeg::parse_audio_track_extras(node).is_active())
                        || (node.block_type == "ffmpeg_subtitle_tracks" && crate::flow_ffmpeg::parse_subtitle_track_extras(node).is_active()) =>
                {
                    return (true, hit_cycle);
                }
                "check_sibling" | "external_plugin" | "notify_integration" => return (true, hit_cycle),
                "require_node_tag"
                    if depth == 0
                        && start_node_id != Some(nid)
                        && node
                            .config
                            .get("requireEmbedded")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false) =>
                {
                    // Execution will hand off to the embedded server at this block before any
                    // downstream integration/plugin blocks run; stop traversing past this handoff.
                    continue;
                }
                "mkvpropedit_edit"
                    if node
                        .config
                        .get("editMode")
                        .and_then(|v| v.as_str())
                        == Some("in_place_source") =>
                {
                    return (true, hit_cycle);
                }
                "sub_flow" | "retry_sub_flow" | "repeat_until_stable" => {
                    if let Some(fid) = node
                        .config
                        .get("flowId")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                    {
                        if let Some(sub) = sub_flows.get(fid) {
                            let key = (fid.to_string(), depth + 1);
                            if let Some(&cached) = memo.get(&key) {
                                if cached {
                                    return (true, hit_cycle);
                                }
                            } else if active_stack.insert(fid.to_string()) {
                                let (child_req, child_cycle) = flow_requires_embedded_node_inner(
                                    &sub.graph,
                                    sub_flows,
                                    None,
                                    active_stack,
                                    memo,
                                    depth + 1,
                                );
                                active_stack.remove(fid);
                                if child_cycle {
                                    hit_cycle = true;
                                } else {
                                    memo.insert(key, child_req);
                                }
                                if child_req {
                                    return (true, hit_cycle);
                                }
                            } else {
                                hit_cycle = true;
                            }
                        }
                    }
                }
                "stop_skip" | "fail_flow" => continue,
                _ => {}
            }
        }
        if let Some(nexts) = adj.get(nid) {
            stack.extend(nexts.iter().copied());
        }
    }
    (false, hit_cycle)
}
