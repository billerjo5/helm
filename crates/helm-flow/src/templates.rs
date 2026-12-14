use helm_core::{CreateFlowRequest, FlowEdge, FlowGraph, FlowNode, FlowPosition};
use serde_json::{json, Map, Value};

fn node(id: &str, block_type: &str, label: &str, x: f64, y: f64, cfg: Value) -> FlowNode {
    let config = match cfg {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    FlowNode {
        id: id.to_string(),
        block_type: block_type.to_string(),
        label: label.to_string(),
        position: FlowPosition { x, y },
        config,
    }
}

fn edge(id: &str, source: &str, source_handle: &str, target: &str) -> FlowEdge {
    FlowEdge {
        id: id.to_string(),
        source: source.to_string(),
        source_handle: source_handle.to_string(),
        target: target.to_string(),
        target_handle: "in".to_string(),
    }
}

/// A curated clean-room starter flow template paired with its stable, permanent identifier.
#[derive(Debug, Clone)]
pub struct StarterFlowTemplate {
    pub key: &'static str,
    pub request: CreateFlowRequest,
}

/// All curated starter flow templates with stable identifiers for fresh seeding and
/// explicit missing-template recovery on upgraded installations.
pub fn starter_flow_templates() -> Vec<StarterFlowTemplate> {
    let keys: [&'static str; 9] = [
        "hevc-gpu-auto-staged",
        "av1-high-efficiency-replace",
        "mkv-remux-cleanup",
        "thorough-health-check",
        "hevc-quality-gated-vmaf",
        "plex-jellyfin-track-cleanup",
        "adaptive-hevc-quality-stepdown",
        "dolby-vision-hdr10-safe-10bit",
        "zero-remux-mkv-header-cleanup",
    ];
    let templates = default_flow_templates();
    debug_assert_eq!(keys.len(), templates.len());
    keys.into_iter()
        .zip(templates)
        .map(|(key, request)| StarterFlowTemplate { key, request })
        .collect()
}

/// Curated clean-room starter flow templates seeded into fresh Helm installations.
pub fn default_flow_templates() -> Vec<CreateFlowRequest> {
    vec![
        CreateFlowRequest {
            name: "HEVC GPU / Auto Transcode (Staged)".into(),
            description: "Skips files already in HEVC/AV1, transcodes others to HEVC MKV using best available GPU (or CPU fallback), checks size savings, and holds in Staging for approval.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 180.0, json!({})),
                    node("n2", "check_video_codec", "Already HEVC or AV1?", 320.0, 180.0, json!({"codecs": "hevc, av1"})),
                    node("n3", "stop_skip", "Skip (Already Efficient)", 620.0, 40.0, json!({"reason": "Already HEVC or AV1"})),
                    node("n4", "ffmpeg_begin", "FFmpeg Begin (MKV / Auto HW)", 620.0, 260.0, json!({"container": "mkv", "hwAccel": "auto"})),
                    node("n5", "ffmpeg_video", "HEVC CQ 24", 900.0, 260.0, json!({"codec": "hevc", "quality": 24, "preset": "medium", "maxHeight": 0})),
                    node("n6", "ffmpeg_audio", "Copy Audio", 1180.0, 260.0, json!({"audioMode": "copy"})),
                    node("n7", "ffmpeg_execute", "Execute FFmpeg", 1460.0, 260.0, json!({"durationTolerancePct": 5})),
                    node("n8", "compare_output_size", "Smaller Than Original?", 1740.0, 220.0, json!({"maxSizePct": 99, "minSizePct": 5})),
                    node("n9", "stage_for_approval", "Hold in Staging Queue", 2040.0, 140.0, json!({})),
                    node("n10", "stop_skip", "Skip (Not Smaller)", 2040.0, 320.0, json!({"reason": "Transcoded output did not save space"})),
                    node("n11", "fail_flow", "Transcode Failed", 1740.0, 420.0, json!({"message": "FFmpeg transcode or verification failed"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "match", "n3"),
                    edge("e3", "n2", "other", "n4"),
                    edge("e4", "n4", "out", "n5"),
                    edge("e5", "n5", "out", "n6"),
                    edge("e6", "n6", "out", "n7"),
                    edge("e7", "n7", "success", "n8"),
                    edge("e8", "n7", "error", "n11"),
                    edge("e9", "n8", "pass", "n9"),
                    edge("e10", "n8", "fail", "n10"),
                ],
            },
        },
        CreateFlowRequest {
            name: "AV1 High-Efficiency Pipeline (Auto Replace)".into(),
            description: "Skips AV1 files, encodes others to AV1 + Opus in MKV, requires at least 10% space savings, and atomically replaces the original.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 180.0, json!({})),
                    node("n2", "check_video_codec", "Already AV1?", 320.0, 180.0, json!({"codecs": "av1"})),
                    node("n3", "stop_skip", "Skip (Already AV1)", 620.0, 40.0, json!({"reason": "Already encoded in AV1"})),
                    node("n4", "ffmpeg_begin", "FFmpeg Begin (MKV / Auto)", 620.0, 260.0, json!({"container": "mkv", "hwAccel": "auto"})),
                    node("n5", "ffmpeg_video", "AV1 CRF 28", 900.0, 260.0, json!({"codec": "av1", "quality": 28, "preset": "6", "maxHeight": 0})),
                    node("n6", "ffmpeg_audio", "Opus 160k Audio", 1180.0, 260.0, json!({"audioMode": "opus"})),
                    node("n7", "ffmpeg_execute", "Execute FFmpeg", 1460.0, 260.0, json!({"durationTolerancePct": 5})),
                    node("n8", "compare_output_size", "Saved >= 10%?", 1740.0, 220.0, json!({"maxSizePct": 90, "minSizePct": 5})),
                    node("n9", "replace_original", "Replace Original", 2040.0, 140.0, json!({})),
                    node("n10", "stop_skip", "Skip (< 10% Savings)", 2040.0, 320.0, json!({"reason": "Output saved less than 10%"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "match", "n3"),
                    edge("e3", "n2", "other", "n4"),
                    edge("e4", "n4", "out", "n5"),
                    edge("e5", "n5", "out", "n6"),
                    edge("e6", "n6", "out", "n7"),
                    edge("e7", "n7", "success", "n8"),
                    edge("e8", "n8", "pass", "n9"),
                    edge("e9", "n8", "fail", "n10"),
                ],
            },
        },
        CreateFlowRequest {
            name: "MKV Remux & Cleanup (MKVToolNix)".into(),
            description: "Fast lossless remux of non-MKV containers into Matroska via mkvmerge without re-encoding video or audio.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 160.0, json!({})),
                    node("n2", "check_container", "Already MKV?", 320.0, 160.0, json!({"containers": "mkv"})),
                    node("n3", "stop_skip", "Skip (Already MKV)", 620.0, 40.0, json!({"reason": "Already in MKV container"})),
                    node("n4", "mkvtoolnix_remux", "MKVToolNix Remux", 620.0, 240.0, json!({"keepLanguages": "", "stripSubtitles": false})),
                    node("n5", "replace_original", "Replace Original", 920.0, 240.0, json!({})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "match", "n3"),
                    edge("e3", "n2", "other", "n4"),
                    edge("e4", "n4", "success", "n5"),
                ],
            },
        },
        CreateFlowRequest {
            name: "Thorough Health Check".into(),
            description: "Runs a full-frame FFmpeg decode check across the file and fails the job if any stream corruption is detected.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 160.0, json!({})),
                    node("n2", "health_check", "Thorough Decode Check", 340.0, 160.0, json!({"mode": "thorough"})),
                    node("n3", "stop_skip", "Healthy (No Changes)", 660.0, 60.0, json!({"reason": "Thorough health check passed"})),
                    node("n4", "fail_flow", "Mark Corrupted", 660.0, 260.0, json!({"message": "File failed thorough decode health check"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "healthy", "n3"),
                    edge("e3", "n2", "corrupted", "n4"),
                ],
            },
        },
        CreateFlowRequest {
            name: "HEVC Quality-Gated (VMAF NEG + SSIMULACRA2)".into(),
            description: "Transcodes non-HEVC/AV1 files to HEVC MKV, measures VMAF NEG, CAMBI, SSIM & built-in SSIMULACRA2 across representative segments, and only stages outputs with VMAF NEG >= 93.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 180.0, json!({})),
                    node("n2", "check_video_codec", "Already HEVC or AV1?", 320.0, 180.0, json!({"codecs": "hevc, av1"})),
                    node("n3", "stop_skip", "Skip (Already Efficient)", 620.0, 40.0, json!({"reason": "Already HEVC or AV1"})),
                    node("n4", "ffmpeg_begin", "FFmpeg Begin (MKV / Auto HW)", 620.0, 260.0, json!({"container": "mkv", "hwAccel": "auto"})),
                    node("n5", "ffmpeg_video", "HEVC CQ 22", 900.0, 260.0, json!({"codec": "hevc", "quality": 22, "preset": "medium", "maxHeight": 0})),
                    node("n6", "ffmpeg_audio", "Copy Audio", 1180.0, 260.0, json!({"audioMode": "copy"})),
                    node("n7", "ffmpeg_execute", "Execute FFmpeg", 1460.0, 260.0, json!({"durationTolerancePct": 5})),
                    node("n8", "measure_quality", "Measure Quality (4 Metrics)", 1740.0, 220.0, json!({"vmafNeg": true, "cambi": true, "ssim": true, "ssimulacra2": true, "samplingMode": "segments", "sampleSegments": 5, "segmentSecs": 5, "subsampleN": 10, "ssimulacra2Stride": 5, "vmafModel": "auto"})),
                    node("n9", "check_quality_metric", "VMAF NEG >= 93?", 2040.0, 180.0, json!({"metric": "vmaf_neg", "stat": "mean", "operator": "gte", "threshold": 93.0})),
                    node("n10", "stage_for_approval", "Hold in Staging Queue", 2340.0, 100.0, json!({})),
                    node("n11", "fail_flow", "Quality Below Threshold", 2340.0, 280.0, json!({"message": "Encoded output fell below VMAF NEG quality threshold"})),
                    node("n12", "fail_flow", "Encode / Metric Failed", 1740.0, 440.0, json!({"message": "FFmpeg transcode or quality measurement failed"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "match", "n3"),
                    edge("e3", "n2", "other", "n4"),
                    edge("e4", "n4", "out", "n5"),
                    edge("e5", "n5", "out", "n6"),
                    edge("e6", "n6", "out", "n7"),
                    edge("e7", "n7", "success", "n8"),
                    edge("e8", "n7", "error", "n12"),
                    edge("e9", "n8", "done", "n9"),
                    edge("e10", "n8", "error", "n12"),
                    edge("e11", "n9", "pass", "n10"),
                    edge("e12", "n9", "fail", "n11"),
                ],
            },
        },
        CreateFlowRequest {
            name: "Plex / Jellyfin Track Cleanup & Stereo Compat (Lossless Remux)".into(),
            description: "Losslessly remuxes video while keeping English/undefined audio, removing commentary & unwanted languages, adding an AAC Stereo compatibility track alongside surround/lossless audio, cleaning SDH/image subtitles, and stripping noisy container titles.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 180.0, json!({})),
                    node("n2", "ffmpeg_begin", "FFmpeg Begin (MKV)", 320.0, 180.0, json!({"container": "mkv", "hwAccel": "cpu"})),
                    node("n3", "ffmpeg_video", "Copy Video (Lossless)", 580.0, 180.0, json!({"codec": "copy", "quality": 24, "preset": "medium", "maxHeight": 0})),
                    node("n4", "ffmpeg_audio_tracks", "Audio: Eng + AAC Stereo Compat", 860.0, 180.0, json!({"keepLanguages": "eng, und", "fallbackKeepOriginal": true, "removeCommentary": true, "removeDescriptive": true, "removeCodecs": "", "reorderByLanguage": true, "setDefaultFirst": true, "addCompatTrack": "aac_stereo", "compatPlacement": "after_primary"})),
                    node("n5", "ffmpeg_subtitle_tracks", "Subs: Eng Clean (Clear Default)", 1160.0, 180.0, json!({"keepLanguages": "eng, und", "removeImageSubs": false, "removeSdh": true, "removeCommentary": true, "keepForced": true, "reorderByLanguage": true, "defaultMode": "clear_all", "convertTextTo": "copy"})),
                    node("n6", "ffmpeg_metadata", "Clean Titles & Metadata", 1460.0, 180.0, json!({"stripContainerTitle": true, "stripAllContainerMeta": false, "stripVideoTitles": false, "stripAudioTitles": false, "stripSubtitleTitles": false, "stripChapters": false, "normalizeAudioTitles": true})),
                    node("n7", "ffmpeg_execute", "Execute FFmpeg Remux", 1740.0, 180.0, json!({"durationTolerancePct": 5})),
                    node("n8", "stage_for_approval", "Hold in Staging Queue", 2020.0, 120.0, json!({})),
                    node("n9", "fail_flow", "Remux Failed", 2020.0, 280.0, json!({"message": "FFmpeg track cleanup remux failed"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "out", "n3"),
                    edge("e3", "n3", "out", "n4"),
                    edge("e4", "n4", "out", "n5"),
                    edge("e5", "n5", "out", "n6"),
                    edge("e6", "n6", "out", "n7"),
                    edge("e7", "n7", "success", "n8"),
                    edge("e8", "n7", "error", "n9"),
                ],
            },
        },
        CreateFlowRequest {
            name: "Adaptive HEVC Quality Step-Down (VMAF NEG >= 93)".into(),
            description: "Skips HEVC/AV1 files, then encodes in a bounded quality step-down loop (CQ 26 -> 24 -> 22 -> 20, always from the original source with zero generational loss) until VMAF NEG >= 93 and output is smaller than original, holding passing encodes in Staging.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 180.0, json!({})),
                    node("n2", "check_video_codec", "Already HEVC or AV1?", 320.0, 180.0, json!({"codecs": "hevc, av1"})),
                    node("n3", "stop_skip", "Skip (Already Efficient)", 620.0, 40.0, json!({"reason": "Already HEVC or AV1"})),
                    node("n4", "ffmpeg_begin", "FFmpeg Begin (MKV / Auto HW)", 620.0, 260.0, json!({"container": "mkv", "hwAccel": "auto"})),
                    node("n5", "ffmpeg_video", "HEVC Start CQ 26", 900.0, 260.0, json!({"codec": "hevc", "quality": 26, "preset": "medium", "maxHeight": 0})),
                    node("n6", "ffmpeg_audio", "Copy Audio", 1180.0, 260.0, json!({"audioMode": "copy"})),
                    node(
                        "n7",
                        "ffmpeg_quality_stepdown",
                        "Step-Down Loop (VMAF >= 93)",
                        1460.0,
                        260.0,
                        json!({
                            "startQuality": 0,
                            "qualityStep": -2,
                            "minQuality": 18,
                            "maxQuality": 30,
                            "maxAttempts": 4,
                            "metric": "vmaf_neg",
                            "stat": "mean",
                            "operator": "gte",
                            "threshold": 93.0,
                            "maxSizePct": 99.0,
                            "samplingMode": "segments",
                            "sampleSegments": 5,
                            "segmentSecs": 5,
                            "subsampleN": 10,
                            "ssimulacra2Stride": 5,
                            "vmafModel": "auto",
                            "durationTolerancePct": 5.0,
                            "keepBestOnExhaust": false
                        }),
                    ),
                    node("n8", "stage_for_approval", "Hold in Staging Queue", 1780.0, 120.0, json!({})),
                    node("n9", "stop_skip", "Skip (Target Unreachable)", 1780.0, 280.0, json!({"reason": "Could not meet VMAF NEG >= 93 within size budget after 4 step-down attempts"})),
                    node("n10", "fail_flow", "Step-Down Failed", 1780.0, 440.0, json!({"message": "FFmpeg adaptive quality step-down encountered an error"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "match", "n3"),
                    edge("e3", "n2", "other", "n4"),
                    edge("e4", "n4", "out", "n5"),
                    edge("e5", "n5", "out", "n6"),
                    edge("e6", "n6", "out", "n7"),
                    edge("e7", "n7", "pass", "n8"),
                    edge("e8", "n7", "exhausted", "n9"),
                    edge("e9", "n7", "error", "n10"),
                ],
            },
        },
        CreateFlowRequest {
            name: "Dolby Vision / HDR10+ Safe 10-Bit Pipeline".into(),
            description: "Skips Dolby Vision Profile 5 untouched (no HDR10 fallback), skips already HEVC/AV1 files, routes dynamically on verified GPU HEVC encoders, preserves HDR10/HLG metadata in 10-bit with auto deinterlacing, and holds smaller outputs in Staging.".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 40.0, 220.0, json!({})),
                    node("n2", "check_hdr", "Dolby Vision Profile 5?", 280.0, 220.0, json!({"mode": "dv_profile_5"})),
                    node("n3", "stop_skip", "Skip (Preserve DV Profile 5)", 560.0, 40.0, json!({"reason": "Dolby Vision Profile 5 has no HDR10 fallback; preserved untouched"})),
                    node("n4", "check_video_codec", "Already HEVC or AV1?", 560.0, 260.0, json!({"codecs": "hevc, av1"})),
                    node("n5", "stop_skip", "Skip (Already Efficient)", 860.0, 100.0, json!({"reason": "Already HEVC or AV1"})),
                    node("n6", "check_hw_encoder", "GPU HEVC Encoder Available?", 860.0, 300.0, json!({"encoder": "any_hevc_hw"})),
                    node("n7", "ffmpeg_begin", "FFmpeg Begin (GPU Auto)", 1160.0, 200.0, json!({"container": "mkv", "hwAccel": "auto"})),
                    node("n8", "ffmpeg_video", "GPU HEVC 10-Bit CQ 22", 1420.0, 200.0, json!({"codec": "hevc", "quality": 22, "preset": "medium", "maxHeight": 0})),
                    node("n9", "ffmpeg_begin", "FFmpeg Begin (CPU)", 1160.0, 400.0, json!({"container": "mkv", "hwAccel": "cpu"})),
                    node("n10", "ffmpeg_video", "CPU x265 10-Bit CRF 20", 1420.0, 400.0, json!({"codec": "hevc", "quality": 20, "preset": "slow", "maxHeight": 0})),
                    node("n11", "ffmpeg_hdr_options", "Preserve HDR & 10-Bit + Auto Deinterlace", 1700.0, 300.0, json!({"hdrMode": "preserve_hdr", "tonemapAlgo": "hable", "deinterlace": "auto_if_interlaced", "tenBitPolicy": "force_10bit", "tune": "none"})),
                    node("n12", "ffmpeg_audio", "Copy Audio", 2000.0, 300.0, json!({"audioMode": "copy"})),
                    node("n13", "ffmpeg_execute", "Execute FFmpeg", 2260.0, 300.0, json!({"durationTolerancePct": 5})),
                    node("n14", "compare_output_size", "Smaller Than Original?", 2540.0, 240.0, json!({"maxSizePct": 99, "minSizePct": 5})),
                    node("n15", "stage_for_approval", "Hold in Staging Queue", 2840.0, 160.0, json!({})),
                    node("n16", "stop_skip", "Skip (Not Smaller)", 2840.0, 340.0, json!({"reason": "Transcoded output did not save space"})),
                    node("n17", "fail_flow", "Encode Failed", 2540.0, 440.0, json!({"message": "FFmpeg HDR-safe encode failed"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "true", "n3"),
                    edge("e3", "n2", "false", "n4"),
                    edge("e4", "n4", "match", "n5"),
                    edge("e5", "n4", "other", "n6"),
                    edge("e6", "n6", "available", "n7"),
                    edge("e7", "n6", "unavailable", "n9"),
                    edge("e8", "n7", "out", "n8"),
                    edge("e9", "n8", "out", "n11"),
                    edge("e10", "n9", "out", "n10"),
                    edge("e11", "n10", "out", "n11"),
                    edge("e12", "n11", "out", "n12"),
                    edge("e13", "n12", "out", "n13"),
                    edge("e14", "n13", "success", "n14"),
                    edge("e15", "n13", "error", "n17"),
                    edge("e16", "n14", "pass", "n15"),
                    edge("e17", "n14", "fail", "n16"),
                ],
            },
        },
        CreateFlowRequest {
            name: "Zero-Remux MKV Header & Stats Cleanup (MKVPropEdit)".into(),
            description: "Strips noisy segment/global tags, normalizes default English audio and forced-only subtitle flags, and refreshes Matroska track statistics tags without remuxing. Uses safe cache working copy by default (switch to Direct In-Place for instant zero-copy edits on non-staged local libraries).".into(),
            is_template: true,
            graph: FlowGraph {
                nodes: vec![
                    node("n1", "input_file", "Input File", 60.0, 180.0, json!({})),
                    node("n2", "check_container", "Is MKV?", 320.0, 180.0, json!({"containers": "mkv"})),
                    node("n3", "stop_skip", "Skip (Not MKV)", 620.0, 40.0, json!({"reason": "MKVPropEdit only applies to Matroska (.mkv) files"})),
                    node(
                        "n4",
                        "mkvpropedit_edit",
                        "MKVPropEdit Cleanup & Stats",
                        620.0,
                        240.0,
                        json!({
                            "editMode": "working_copy",
                            "segmentTitleMode": "delete",
                            "customTitle": "",
                            "clearTrackTitles": false,
                            "stripGlobalTags": true,
                            "stripAllTags": false,
                            "addTrackStatisticsTags": true,
                            "deleteTrackStatisticsTags": false,
                            "defaultAudioLanguage": "eng",
                            "defaultSubtitleMode": "forced_only"
                        }),
                    ),
                    node("n5", "stage_for_approval", "Hold in Staging Queue", 960.0, 120.0, json!({})),
                    node("n6", "stop_skip", "Skip (No-Op)", 960.0, 260.0, json!({"reason": "No MKV header or tag updates needed"})),
                    node("n7", "fail_flow", "MKVPropEdit Failed", 960.0, 400.0, json!({"message": "MKVPropEdit header update failed"})),
                ],
                edges: vec![
                    edge("e1", "n1", "out", "n2"),
                    edge("e2", "n2", "other", "n3"),
                    edge("e3", "n2", "match", "n4"),
                    edge("e4", "n4", "success", "n5"),
                    edge("e5", "n4", "skipped", "n6"),
                    edge("e6", "n4", "error", "n7"),
                ],
            },
        },
    ]
}
