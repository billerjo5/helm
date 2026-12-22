use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use chrono::Utc;
use helm_core::{
    default_container_filter, default_schedule, FileStatus, FlowEdge, FlowGraph, FlowNode,
    FlowPosition, FlowRecord, HealthCheckMode, HealthStatus, Library, MediaFile, NodeCapabilities,
    StagingExpireAction, TranscodeProfile,
};
use helm_flow::{
    evaluate_size_band_guard, execute_flow_with_context,
    flow_output_verification_spec_with_subflows, simulate_flow_with_subflows, validate_flow_graph,
    validate_flow_references, FlowExecutionOutcome, FlowRuntimeContext, LiveSizeBandGuard,
    SizeBandBreachKind,
};
use helm_media::probe_file;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

fn node(id: &str, block_type: &str, config: Value) -> FlowNode {
    FlowNode {
        id: id.into(),
        block_type: block_type.into(),
        label: id.into(),
        position: FlowPosition { x: 0.0, y: 0.0 },
        config: config.as_object().cloned().unwrap_or_default(),
    }
}

fn edge(src: &str, handle: &str, dst: &str) -> FlowEdge {
    FlowEdge {
        id: format!("{src}-{handle}-{dst}"),
        source: src.into(),
        source_handle: handle.into(),
        target: dst.into(),
        target_handle: "in".into(),
    }
}

fn flow_rec(id: &str, name: &str, graph: FlowGraph) -> FlowRecord {
    FlowRecord {
        id: id.into(),
        name: name.into(),
        description: String::new(),
        is_template: false,
        template_key: None,
        graph,
        version: 1,
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    }
}

fn test_library(source_dir: &Path, cache_dir: &Path) -> Library {
    Library {
        id: "lib-test".into(),
        name: "Test Library".into(),
        source_paths: vec![source_dir.to_string_lossy().into_owned()],
        cache_dir: cache_dir.to_string_lossy().into_owned(),
        output_dir: None,
        container_filter: default_container_filter(),
        exclude_patterns: vec![],
        folder_watch: false,
        scan_interval_secs: 3600,
        intake_delay_secs: 0,
        skip_hardlinks: false,
        scan_on_start: false,
        scanner_threads: 4,
        paused: false,
        staging_mode: false,
        max_staged_files: 0,
        min_cache_free_mib: 0,
        staging_auto_expire_hours: 0,
        staging_expire_action: StagingExpireAction::Reject,
        quarantine_dir: None,
        auto_quarantine_corrupted: false,
        schedule: default_schedule(),
        health_check_mode: HealthCheckMode::Off,
        health_check_gpu: false,
        health_check_policy: None,
        transcode_profile: TranscodeProfile::default(),
        flow_id: Some("flow-test".into()),
        priority: 0,
        queue_order: None,
        required_node_tags: vec![],
        variables: BTreeMap::new(),
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    }
}

fn test_caps() -> NodeCapabilities {
    NodeCapabilities {
        cpu_cores: 4,
        ffmpeg_version: Some("6.1".into()),
        ffprobe_version: Some("6.1".into()),
        handbrake_version: Some("1.7".into()),
        mkvmerge_version: Some("82.0".into()),
        mkvpropedit_version: Some("82.0".into()),
        vmaf_version: None,
        hw_encoders: vec![
            "hevc_nvenc".into(),
            "h264_nvenc".into(),
            "hevc_vaapi".into(),
        ],
        ..Default::default()
    }
}

fn make_media_file(
    abs_path: String,
    file_name: String,
    ext: String,
    size_bytes: i64,
    probe: helm_media::MediaProbeSummary,
) -> MediaFile {
    MediaFile {
        staged_reviewed_at: None,
        id: format!("file-{}", uuid::Uuid::new_v4().simple()),
        library_id: "lib-test".into(),
        abs_path,
        relative_path: file_name.clone(),
        file_name,
        extension: ext,
        size_bytes,
        original_size_bytes: size_bytes,
        mtime_ms: 1000,
        status: FileStatus::Queued,
        health_status: HealthStatus::Queued,
        container: probe.container,
        video_codec: probe.video_codec,
        video_width: probe.video_width,
        video_height: probe.video_height,
        video_bit_depth: probe.video_bit_depth,
        hdr_format: probe.hdr_format,
        audio_codecs: probe.audio_codecs,
        audio_languages: vec![],
        max_audio_channels: None,
        has_closed_captions: false,
        subtitle_codecs: probe.subtitle_codecs,
        queue_priority: 0,
        duration_secs: probe.duration_secs,
        bitrate_bps: probe.bitrate_bps,
        probe_json: Some(probe.raw_json),
        intake: None,
        staged_cache_path: None,
        staged_size_bytes: None,
        staged_source_size_bytes: None,
        staged_source_mtime_ms: None,
        staged_at: None,
        staged_quality_metrics: None,
        output_path: None,
        quarantined_path: None,
        quarantined_at: None,
        quarantine_reason: None,
        last_error: None,
        created_at: Utc::now().to_rfc3339(),
        updated_at: Utc::now().to_rfc3339(),
    }
}

async fn media_file_from_disk(path: &Path) -> MediaFile {
    let probe = probe_file(path).await.expect("probe synthetic media");
    let size_bytes = std::fs::metadata(path).expect("stat media").len() as i64;
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("clip.mkv")
        .to_string();
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("mkv")
        .to_lowercase();
    make_media_file(
        path.to_string_lossy().into_owned(),
        file_name,
        ext,
        size_bytes,
        probe,
    )
}

fn synthetic_media_file(probe_json: Value, size_bytes: i64, ext: &str) -> MediaFile {
    let probe = helm_media::parse_probe_json(probe_json).expect("parse synthetic probe");
    make_media_file(
        format!("/tmp/nonexistent-synth.{ext}"),
        format!("clip.{ext}"),
        ext.into(),
        size_bytes,
        probe,
    )
}

fn run_ffmpeg(args: &[&str]) {
    let status = StdCommand::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(args)
        .status()
        .expect("spawn ffmpeg");
    assert!(status.success(), "ffmpeg failed for args: {args:?}");
}

async fn run_live_flow(
    graph: &FlowGraph,
    file: &MediaFile,
    lib: &Library,
    _cache_dir: &Path,
    sub_flows: HashMap<String, FlowRecord>,
) -> anyhow::Result<(FlowExecutionOutcome, Vec<String>)> {
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, mut lrx) = mpsc::unbounded_channel();
    let (_ctx, crx) = watch::channel(false);
    let mut rctx = FlowRuntimeContext::default();
    rctx.sub_flows = sub_flows;
    rctx.allow_in_place_source_edits = false;
    let res = execute_flow_with_context(
        "job-test",
        graph,
        file,
        lib,
        file.size_bytes,
        &test_caps(),
        &rctx,
        ptx,
        ltx,
        crx,
    )
    .await;
    let mut logs = Vec::new();
    while let Ok(line) = lrx.try_recv() {
        logs.push(line);
    }
    res.map(|o| (o, logs))
}

// ── 1. Conditional Rules: Multi-video, Audio, Properties, Resolution, Age ────

#[test]
fn conditions_multi_video_orders_hdr_10bit_bitrate_and_resolution_classes() {
    let h264_sdr = json!({
        "index": 0, "codec_type": "video", "codec_name": "h264", "codec_tag_string": "avc1",
        "width": 3840, "height": 2160, "pix_fmt": "yuv420p", "bits_per_raw_sample": "8",
        "color_transfer": "bt709", "disposition": {"attached_pic": 0}
    });
    let hevc_10bit_hlg = json!({
        "index": 1, "codec_type": "video", "codec_name": "hevc", "codec_tag_string": "hvc1",
        "width": 3840, "height": 2160, "pix_fmt": "yuv420p10le", "bits_per_raw_sample": "10",
        "color_transfer": "arib-std-b67", "bit_rate": "12000000",
        "disposition": {"attached_pic": 0}
    });

    for streams in [
        vec![h264_sdr.clone(), hevc_10bit_hlg.clone()],
        vec![hevc_10bit_hlg.clone(), h264_sdr.clone()],
    ] {
        let probe =
            json!({"format": {"format_name": "matroska", "duration": "60.0"}, "streams": streams});
        let f = synthetic_media_file(probe, 50_000_000, "mkv");

        let g_codec = FlowGraph {
            nodes: vec![
                node("in", "input_file", json!({})),
                node("c", "check_video_codec", json!({"codecs": "hevc"})),
                node("s", "stop_skip", json!({"reason": "matched"})),
                node("f", "fail_flow", json!({"message": "missed"})),
            ],
            edges: vec![
                edge("in", "out", "c"),
                edge("c", "match", "s"),
                edge("c", "other", "f"),
            ],
        };
        let sim = simulate_flow_with_subflows(&g_codec, &f, "/tmp", &test_caps(), &HashMap::new())
            .unwrap();
        assert_eq!(sim.final_outcome, "skip");

        for mode in ["hlg", "10bit_plus", "any_hdr"] {
            let g_hdr = FlowGraph {
                nodes: vec![
                    node("in", "input_file", json!({})),
                    node("h", "check_hdr", json!({"mode": mode})),
                    node("s", "stop_skip", json!({"reason": "ok"})),
                    node("f", "fail_flow", json!({"message": "no"})),
                ],
                edges: vec![
                    edge("in", "out", "h"),
                    edge("h", "true", "s"),
                    edge("h", "false", "f"),
                ],
            };
            let sim =
                simulate_flow_with_subflows(&g_hdr, &f, "/tmp", &test_caps(), &HashMap::new())
                    .unwrap();
            assert_eq!(
                sim.final_outcome, "skip",
                "mode {mode} should match in both orders"
            );
        }

        let g_vbr = FlowGraph {
            nodes: vec![
                node("in", "input_file", json!({})),
                node(
                    "p",
                    "check_video_properties",
                    json!({"mode": "video_bitrate_gt", "threshold": 8.0}),
                ),
                node("s", "stop_skip", json!({"reason": "ok"})),
                node("f", "fail_flow", json!({"message": "no"})),
            ],
            edges: vec![
                edge("in", "out", "p"),
                edge("p", "true", "s"),
                edge("p", "false", "f"),
            ],
        };
        let sim =
            simulate_flow_with_subflows(&g_vbr, &f, "/tmp", &test_caps(), &HashMap::new()).unwrap();
        assert_eq!(sim.final_outcome, "skip");

        let g_cnt = FlowGraph {
            nodes: vec![
                node("in", "input_file", json!({})),
                node(
                    "cnt",
                    "check_streams_count",
                    json!({"streamType": "video", "operator": "eq", "count": 2}),
                ),
                node("s", "stop_skip", json!({"reason": "two_angles"})),
                node("f", "fail_flow", json!({"message": "wrong"})),
            ],
            edges: vec![
                edge("in", "out", "cnt"),
                edge("cnt", "true", "s"),
                edge("cnt", "false", "f"),
            ],
        };
        let sim =
            simulate_flow_with_subflows(&g_cnt, &f, "/tmp", &test_caps(), &HashMap::new()).unwrap();
        assert_eq!(sim.final_outcome, "skip");
    }

    // Unknown video bitrate with onUnknown="error" fails explicitly
    let no_br = synthetic_media_file(
        json!({"format": {"format_name": "matroska"}, "streams": [h264_sdr]}),
        10_000_000,
        "mkv",
    );
    let g_err = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "p",
                "check_video_properties",
                json!({"mode": "video_bitrate_gt", "threshold": 5.0, "onUnknown": "error"}),
            ),
        ],
        edges: vec![edge("in", "out", "p")],
    };
    assert!(
        simulate_flow_with_subflows(&g_err, &no_br, "/tmp", &test_caps(), &HashMap::new()).is_err()
    );

    // Named resolution classes distinguish 3840x2160 (4KUHD) vs 4096x2160 (DCI4K)
    let uhd = synthetic_media_file(
        json!({"format": {"format_name": "matroska"}, "streams": [{"index": 0, "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160}]}),
        10_000,
        "mkv",
    );
    let dci = synthetic_media_file(
        json!({"format": {"format_name": "matroska"}, "streams": [{"index": 0, "codec_type": "video", "codec_name": "hevc", "width": 4096, "height": 2160}]}),
        10_000,
        "mkv",
    );
    let g_dci = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "r",
                "check_resolution",
                json!({"mode": "resolution_class", "resolutionClasses": "DCI4K"}),
            ),
            node("s", "stop_skip", json!({"reason": "dci"})),
            node("f", "fail_flow", json!({"message": "not_dci"})),
        ],
        edges: vec![
            edge("in", "out", "r"),
            edge("r", "true", "s"),
            edge("r", "false", "f"),
        ],
    };
    assert_eq!(
        simulate_flow_with_subflows(&g_dci, &dci, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "skip"
    );
    assert_eq!(
        simulate_flow_with_subflows(&g_dci, &uhd, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "fail"
    );
}

#[test]
fn conditions_audio_bitrate_channels_combined_property_tags_media_type_and_file_age() {
    let aac_96 = synthetic_media_file(
        json!({
            "format": {"format_name": "mp4", "tags": {"encoder": "Lavf60"}},
            "streams": [
                {"index": 0, "codec_type": "video", "codec_name": "h264", "codec_tag_string": "avc1", "width": 1920, "height": 1080},
                {"index": 1, "codec_type": "audio", "codec_name": "aac", "channels": 2, "bit_rate": "96000", "tags": {"language": "eng"}},
                {"index": 2, "codec_type": "audio", "codec_name": "ac3", "channels": 6, "bit_rate": "320000", "tags": {"language": "eng", "custom_role": "main_mix"}}
            ]
        }),
        20_000_000,
        "mp4",
    );
    let aac_320 = synthetic_media_file(
        json!({
            "format": {"format_name": "mp4", "tags": {"encoder": "OtherEnc"}},
            "streams": [
                {"index": 0, "codec_type": "video", "codec_name": "h264", "codec_tag_string": "avc3", "width": 1920, "height": 1080},
                {"index": 1, "codec_type": "audio", "codec_name": "aac", "channels": 6, "bit_rate": "320000", "tags": {"language": "eng"}}
            ]
        }),
        20_000_000,
        "mp4",
    );

    // Separate AAC@320 from AAC@96 and AC3@320
    let g_aac_hi = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "c",
                "check_audio_codec",
                json!({"codecs": "aac", "minBitrateKbps": 192}),
            ),
            node("s", "stop_skip", json!({"reason": "matched"})),
            node("f", "fail_flow", json!({"message": "other"})),
        ],
        edges: vec![
            edge("in", "out", "c"),
            edge("c", "match", "s"),
            edge("c", "other", "f"),
        ],
    };
    assert_eq!(
        simulate_flow_with_subflows(&g_aac_hi, &aac_320, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "skip"
    );
    assert_eq!(
        simulate_flow_with_subflows(&g_aac_hi, &aac_96, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "fail"
    );

    // Exact channel count: stereo in mixed stereo+5.1 vs 5.1-only
    let g_stereo = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "c",
                "check_audio_tracks",
                json!({"mode": "has_exact_channels", "threshold": 2}),
            ),
            node("s", "stop_skip", json!({"reason": "has_stereo"})),
            node("f", "fail_flow", json!({"message": "no_stereo"})),
        ],
        edges: vec![
            edge("in", "out", "c"),
            edge("c", "match", "s"),
            edge("c", "other", "f"),
        ],
    };
    assert_eq!(
        simulate_flow_with_subflows(&g_stereo, &aac_96, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "skip"
    );
    assert_eq!(
        simulate_flow_with_subflows(&g_stereo, &aac_320, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "fail"
    );

    // Combined codec + channels in `any` vs `all` mode when only one track matches
    for (mode, expected) in [("any", "skip"), ("all", "fail")] {
        let g_combo = FlowGraph {
            nodes: vec![
                node("in", "input_file", json!({})),
                node(
                    "c",
                    "check_audio_codec",
                    json!({"codecs": "ac3", "exactChannels": 6, "languages": "eng", "matchMode": mode}),
                ),
                node("s", "stop_skip", json!({"reason": "ok"})),
                node("f", "fail_flow", json!({"message": "no"})),
            ],
            edges: vec![
                edge("in", "out", "c"),
                edge("c", "match", "s"),
                edge("c", "other", "f"),
            ],
        };
        assert_eq!(
            simulate_flow_with_subflows(&g_combo, &aac_96, "/tmp", &test_caps(), &HashMap::new())
                .unwrap()
                .final_outcome,
            expected
        );
    }

    // FourCC codec_tag_string (avc1 vs avc3) + custom stream tag + format tag
    let g_tag = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "p1",
                "check_media_property",
                json!({"scope": "video_stream", "property": "codec_tag_string", "operator": "equals", "value": "avc1"}),
            ),
            node(
                "p2",
                "check_media_property",
                json!({"scope": "audio_stream", "property": "tags.custom_role", "operator": "equals", "value": "main_mix"}),
            ),
            node(
                "p3",
                "check_media_property",
                json!({"scope": "format", "property": "tags.encoder", "operator": "contains", "value": "Lavf"}),
            ),
            node("s", "stop_skip", json!({"reason": "all_props_matched"})),
            node("f", "fail_flow", json!({"message": "prop_mismatch"})),
        ],
        edges: vec![
            edge("in", "out", "p1"),
            edge("p1", "match", "p2"),
            edge("p1", "other", "f"),
            edge("p2", "match", "p3"),
            edge("p2", "other", "f"),
            edge("p3", "match", "s"),
            edge("p3", "other", "f"),
        ],
    };
    assert_eq!(
        simulate_flow_with_subflows(&g_tag, &aac_96, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "skip"
    );
    assert_eq!(
        simulate_flow_with_subflows(&g_tag, &aac_320, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "fail"
    );

    // check_media_type routes audio-only vs video with independent exclusions
    let audio_only = synthetic_media_file(
        json!({"format": {"format_name": "wav"}, "streams": [{"index": 0, "codec_type": "audio", "codec_name": "pcm_s16le", "channels": 2}]}),
        5_000_000,
        "wav",
    );
    let audio_excl = synthetic_media_file(
        json!({"format": {"format_name": "mp3"}, "streams": [{"index": 0, "codec_type": "audio", "codec_name": "mp3", "channels": 2}]}),
        5_000_000,
        "mp3",
    );
    let g_kind = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "m",
                "check_media_type",
                json!({"excludeVideoCodecs": "hevc", "excludeAudioCodecs": "mp3"}),
            ),
            node(
                "sv",
                "set_variable",
                json!({"key": "route", "value": "video"}),
            ),
            node(
                "sa",
                "set_variable",
                json!({"key": "route", "value": "audio"}),
            ),
            node("sk", "stop_skip", json!({"reason": "excluded"})),
            node("endv", "replace_original", json!({})),
            node("enda", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "m"),
            edge("m", "video", "sv"),
            edge("sv", "out", "endv"),
            edge("m", "audio", "sa"),
            edge("sa", "out", "enda"),
            edge("m", "skip", "sk"),
        ],
    };
    assert_eq!(
        simulate_flow_with_subflows(&g_kind, &aac_96, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .visited_steps[1]
            .branch_taken
            .as_deref(),
        Some("video")
    );
    assert_eq!(
        simulate_flow_with_subflows(&g_kind, &audio_only, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .visited_steps[1]
            .branch_taken
            .as_deref(),
        Some("audio")
    );
    assert_eq!(
        simulate_flow_with_subflows(&g_kind, &audio_excl, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .visited_steps[1]
            .branch_taken
            .as_deref(),
        Some("skip")
    );

    // check_file_age compares filesystem modification times
    let td = tempfile::tempdir().unwrap();
    let old_file = td.path().join("old.mkv");
    let new_file = td.path().join("new.mkv");
    std::fs::write(&old_file, b"old").unwrap();
    std::fs::write(&new_file, b"new").unwrap();
    let st = StdCommand::new("touch")
        .args(["-d", "45 days ago", old_file.to_str().unwrap()])
        .status()
        .expect("touch old file");
    assert!(st.success());

    let mut f_old = aac_96.clone();
    f_old.abs_path = old_file.to_string_lossy().into_owned();
    let mut f_new = aac_96.clone();
    f_new.abs_path = new_file.to_string_lossy().into_owned();

    let g_age = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "a",
                "check_file_age",
                json!({"operator": "older_than", "threshold": 30, "unit": "days"}),
            ),
            node("s", "stop_skip", json!({"reason": "old"})),
            node("f", "fail_flow", json!({"message": "recent"})),
        ],
        edges: vec![
            edge("in", "out", "a"),
            edge("a", "true", "s"),
            edge("a", "false", "f"),
        ],
    };
    assert_eq!(
        simulate_flow_with_subflows(&g_age, &f_old, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "skip"
    );
    assert_eq!(
        simulate_flow_with_subflows(&g_age, &f_new, "/tmp", &test_caps(), &HashMap::new())
            .unwrap()
            .final_outcome,
        "fail"
    );
}

// ── 2. Compliance Cycles, Break-If-Processed & Reset Working File ───────────

#[tokio::test]
async fn live_compliance_cycles_break_if_processed_and_reset_working_file() {
    let td = tempfile::tempdir().unwrap();
    let src_dir = td.path().join("src");
    let cache_dir = td.path().join("cache");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();

    let clip = src_dir.join("cycle_sample.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:a",
        "aac",
        clip.to_str().unwrap(),
    ]);
    let mf = media_file_from_disk(&clip).await;
    let lib = test_library(&src_dir, &cache_dir);

    let child_graph = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node("chk", "check_video_codec", json!({"codecs": "hevc"})),
            node("sk", "stop_skip", json!({"reason": "already_hevc"})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node(
                "v",
                "ffmpeg_video",
                json!({"codec": "hevc", "quality": 30, "preset": "ultrafast"}),
            ),
            node(
                "ex",
                "ffmpeg_execute",
                json!({"durationTolerancePct": 15.0}),
            ),
        ],
        edges: vec![
            edge("in", "out", "chk"),
            edge("chk", "match", "sk"),
            edge("chk", "other", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "ex"),
        ],
    };
    let parent_graph = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "rep",
                "repeat_until_stable",
                json!({"flowId": "child-hevc", "maxCycles": 4, "stopOnSkip": true, "stopOnNoChange": true}),
            ),
            node("com", "replace_original", json!({})),
            node("fail", "fail_flow", json!({"message": "did_not_converge"})),
        ],
        edges: vec![
            edge("in", "out", "rep"),
            edge("rep", "converged", "com"),
            edge("rep", "max_cycles", "fail"),
            edge("rep", "error", "fail"),
        ],
    };
    validate_flow_graph(&parent_graph).unwrap();
    let mut sub_map = HashMap::new();
    sub_map.insert(
        "child-hevc".into(),
        flow_rec("child-hevc", "Ensure HEVC", child_graph),
    );
    validate_flow_references(Some("parent"), &parent_graph, &sub_map).unwrap();

    let (outcome, logs) = run_live_flow(&parent_graph, &mf, &lib, &cache_dir, sub_map.clone())
        .await
        .unwrap();
    match outcome {
        FlowExecutionOutcome::Replace {
            cache_file, probe, ..
        } => {
            assert_eq!(probe.video_codec.as_deref(), Some("hevc"));
            let spec = flow_output_verification_spec_with_subflows(&parent_graph, &sub_map);
            let src_probe = probe_file(&clip).await.unwrap();
            spec.return_checks
                .verify(&src_probe, &probe, "mkv", false)
                .unwrap();
            assert!(cache_file.exists());
        }
        other => panic!("expected Replace after convergence, got {other:?}"),
    }
    assert!(logs.iter().any(|l| l.contains("Starting cycle 2/4")));
    assert!(!logs.iter().any(|l| l.contains("Starting cycle 3/4")));

    // Break stack if processed: pass 1 processes (unprocessed), pass 2 sees processed and skips!
    let break_child = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node("ps", "check_processing_state", json!({})),
            node("sk", "stop_skip", json!({"reason": "already_processed"})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "ex",
                "ffmpeg_execute",
                json!({"durationTolerancePct": 15.0}),
            ),
        ],
        edges: vec![
            edge("in", "out", "ps"),
            edge("ps", "processed", "sk"),
            edge("ps", "unprocessed", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "ex"),
        ],
    };
    let mut sub_break = HashMap::new();
    sub_break.insert(
        "child-break".into(),
        flow_rec("child-break", "Break Once", break_child),
    );
    let break_parent = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "rep",
                "repeat_until_stable",
                json!({"flowId": "child-break", "maxCycles": 3}),
            ),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![edge("in", "out", "rep"), edge("rep", "converged", "com")],
    };
    let (out_break, break_logs) = run_live_flow(&break_parent, &mf, &lib, &cache_dir, sub_break)
        .await
        .unwrap();
    assert!(matches!(out_break, FlowExecutionOutcome::Replace { .. }));
    assert!(break_logs.iter().any(|l| l.contains("Cycle 2/3 skipped")));

    // reset_working_file: encode copy A (MP4), reset back to original MKV source, then remux copy B (MKV)
    let reset_graph = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b1",
                "ffmpeg_begin",
                json!({"container": "mp4", "hwAccel": "cpu"}),
            ),
            node("v1", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "e1",
                "ffmpeg_execute",
                json!({"durationTolerancePct": 15.0}),
            ),
            node("rst", "reset_working_file", json!({})),
            node("chk", "check_container", json!({"containers": "mkv"})),
            node(
                "b2",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v2", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "e2",
                "ffmpeg_execute",
                json!({"durationTolerancePct": 15.0}),
            ),
            node("com", "replace_original", json!({})),
            node("fail", "fail_flow", json!({"message": "reset_failed"})),
        ],
        edges: vec![
            edge("in", "out", "b1"),
            edge("b1", "out", "v1"),
            edge("v1", "out", "e1"),
            edge("e1", "success", "rst"),
            edge("rst", "out", "chk"),
            edge("chk", "match", "b2"),
            edge("chk", "other", "fail"),
            edge("b2", "out", "v2"),
            edge("v2", "out", "e2"),
            edge("e2", "success", "com"),
        ],
    };
    let (out_reset, _) = run_live_flow(&reset_graph, &mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    match out_reset {
        FlowExecutionOutcome::Replace {
            target_container, ..
        } => assert_eq!(target_container, "mkv"),
        other => panic!("expected Replace after reset leg, got {other:?}"),
    }
}

// ── 3. Live FFmpeg Stream Selection, Reordering, Encoding & Safety Refusal ──

#[tokio::test]
async fn live_ffmpeg_fps_scale_vp9_audio_only_conform_and_stream_rules() {
    let td = tempfile::tempdir().unwrap();
    let src_dir = td.path().join("src");
    let cache_dir = td.path().join("cache");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let lib = test_library(&src_dir, &cache_dir);

    // 3a. FPS cap: 60 fps -> 30 fps, while 24 fps stays 24 fps + pre-input & output custom args
    let clip60 = src_dir.join("fps60.mkv");
    let clip24 = src_dir.join("fps24.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=60:duration=1",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        clip60.to_str().unwrap(),
    ]);
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=1",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        clip24.to_str().unwrap(),
    ]);
    let g_fps = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node(
                "v",
                "ffmpeg_video",
                json!({"codec": "h264", "quality": 28, "preset": "ultrafast", "maxFps": 30}),
            ),
            node(
                "c",
                "ffmpeg_custom_args",
                json!({"inputArgs": "-fflags +genpts", "args": "-g 60"}),
            ),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "c"),
            edge("c", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out60, _) = run_live_flow(
        &g_fps,
        &media_file_from_disk(&clip60).await,
        &lib,
        &cache_dir,
        HashMap::new(),
    )
    .await
    .unwrap();
    if let FlowExecutionOutcome::Replace {
        probe,
        last_command,
        ..
    } = out60
    {
        let cmd = last_command.unwrap();
        let i_pos = cmd.find(" -i ").unwrap();
        let genpts_pos = cmd.find("-fflags +genpts").unwrap();
        let g_pos = cmd.find("-g 60").unwrap();
        assert!(
            genpts_pos < i_pos && g_pos > i_pos,
            "inputArgs before -i, output args after -i: {cmd}"
        );
        let fps = helm_media::inspect_video_metadata(Some(&probe.raw_json))
            .frame_rate
            .unwrap();
        assert!((fps - 30.0).abs() < 1.5, "expected ~30fps, got {fps}");
    } else {
        panic!("expected Replace for clip60");
    }
    let (out24, _) = run_live_flow(
        &g_fps,
        &media_file_from_disk(&clip24).await,
        &lib,
        &cache_dir,
        HashMap::new(),
    )
    .await
    .unwrap();
    if let FlowExecutionOutcome::Replace {
        probe,
        last_command,
        ..
    } = out24
    {
        let cmd = last_command.unwrap();
        assert!(
            !cmd.contains("fps=30"),
            "24fps clip must not be forced to 30fps: {cmd}"
        );
        let fps = helm_media::inspect_video_metadata(Some(&probe.raw_json))
            .frame_rate
            .unwrap();
        assert!(
            (fps - 24.0).abs() < 1.5,
            "expected ~24fps unchanged, got {fps}"
        );
    } else {
        panic!("expected Replace for clip24");
    }

    // 3b. Exact height scaling (upscale 120p -> 240p) + VP9 encoding
    let g_scale_vp9 = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "webm", "hwAccel": "cpu"}),
            ),
            node(
                "v",
                "ffmpeg_video",
                json!({"codec": "vp9", "quality": 34, "scaleMode": "exact_height", "maxHeight": 240}),
            ),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out_vp9, _) = run_live_flow(
        &g_scale_vp9,
        &media_file_from_disk(&clip24).await,
        &lib,
        &cache_dir,
        HashMap::new(),
    )
    .await
    .unwrap();
    if let FlowExecutionOutcome::Replace {
        probe,
        target_container,
        ..
    } = out_vp9
    {
        assert_eq!(target_container, "webm");
        assert_eq!(probe.video_codec.as_deref(), Some("vp9"));
        assert_eq!(probe.video_height, Some(240));
        assert_eq!(probe.video_width, Some(320));
    } else {
        panic!("expected Replace for VP9 upscale");
    }

    // 3c. Source-relative bitrate multiplier (50%) vs unknown-bitrate fallback
    let known_br_file = synthetic_media_file(
        json!({"format": {"format_name": "matroska", "bit_rate": "4000000"}, "streams": [{"index": 0, "codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080, "bit_rate": "4000000"}]}),
        50_000_000,
        "mkv",
    );
    let unknown_br_file = synthetic_media_file(
        json!({"format": {"format_name": "matroska"}, "streams": [{"index": 0, "codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080}]}),
        50_000_000,
        "mkv",
    );
    let g_br_mult = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node(
                "v",
                "ffmpeg_video",
                json!({"codec": "hevc", "rateControl": "source_multiplier", "bitrateMultiplierPct": 50, "targetBitrateKbps": 2800}),
            ),
            node("e", "ffmpeg_execute", json!({})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let sim_known = simulate_flow_with_subflows(
        &g_br_mult,
        &known_br_file,
        "/tmp",
        &test_caps(),
        &HashMap::new(),
    )
    .unwrap();
    let known_cmd = sim_known
        .visited_steps
        .iter()
        .find_map(|s| s.command_preview.as_deref())
        .unwrap();
    assert!(
        known_cmd.contains("-b:v 2000k"),
        "50% of 4000k should be 2000k: {known_cmd}"
    );

    let sim_unk = simulate_flow_with_subflows(
        &g_br_mult,
        &unknown_br_file,
        "/tmp",
        &test_caps(),
        &HashMap::new(),
    )
    .unwrap();
    let unk_cmd = sim_unk
        .visited_steps
        .iter()
        .find_map(|s| s.command_preview.as_deref())
        .unwrap();
    assert!(
        unk_cmd.contains("-b:v 2800k"),
        "unknown source bitrate should fall back to 2800k: {unk_cmd}"
    );

    // 3d. Unsupported conversion refused safely: H.264 into WebM must fail
    let g_bad_webm = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "webm", "hwAccel": "cpu"}),
            ),
            node(
                "v",
                "ffmpeg_video",
                json!({"codec": "h264", "quality": 28, "preset": "ultrafast"}),
            ),
            node("e", "ffmpeg_execute", json!({})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let bad_res = run_live_flow(
        &g_bad_webm,
        &media_file_from_disk(&clip24).await,
        &lib,
        &cache_dir,
        HashMap::new(),
    )
    .await;
    assert!(bad_res.is_err(), "H.264 -> WebM must be refused safely");

    // 3e. Audio-only transcode to MP3 and FLAC (and refusal on video-only input with no audio)
    let wav_clip = src_dir.join("tone.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1",
        wav_clip.to_str().unwrap(),
    ]);
    let wav_mf = media_file_from_disk(&wav_clip).await;
    for target in ["mp3", "flac"] {
        let g_aud = FlowGraph {
            nodes: vec![
                node("in", "input_file", json!({})),
                node(
                    "b",
                    "ffmpeg_begin",
                    json!({"container": target, "hwAccel": "cpu"}),
                ),
                node("a", "ffmpeg_audio", json!({"audioMode": target})),
                node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
                node("com", "replace_original", json!({})),
            ],
            edges: vec![
                edge("in", "out", "b"),
                edge("b", "out", "a"),
                edge("a", "out", "e"),
                edge("e", "success", "com"),
            ],
        };
        let (out_a, _) = run_live_flow(&g_aud, &wav_mf, &lib, &cache_dir, HashMap::new())
            .await
            .unwrap();
        if let FlowExecutionOutcome::Replace {
            probe,
            target_container,
            ..
        } = out_a
        {
            assert_eq!(target_container, target);
            assert!(probe.video_codec.is_none());
            assert_eq!(probe.audio_codecs, vec![target.to_string()]);
        } else {
            panic!("expected Replace for {target}");
        }
        // Video-only clip with no audio must fail safely for audio-only container!
        assert!(
            run_live_flow(
                &g_aud,
                &media_file_from_disk(&clip24).await,
                &lib,
                &cache_dir,
                HashMap::new()
            )
            .await
            .is_err(),
            "audio-only {target} must fail safely when input has no audio"
        );
    }

    // 3f. Multi-angle video + MJPEG artwork + font -> removeImageStreams drops ONLY artwork, keeps BOTH real angles & font!
    let img_jpg = td.path().join("cover.jpg");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=blue:s=64x64:d=1",
        "-frames:v",
        "1",
        img_jpg.to_str().unwrap(),
    ]);
    let font_dummy = td.path().join("font.ttf");
    std::fs::write(&font_dummy, b"DUMMY_FONT_DATA_123456").unwrap();
    let multi_angle_mkv = src_dir.join("angles_and_art.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=1",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=1",
        "-i",
        img_jpg.to_str().unwrap(),
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1",
        "-map",
        "0:v:0",
        "-map",
        "1:v:0",
        "-map",
        "2:v:0",
        "-map",
        "3:a:0",
        "-attach",
        font_dummy.to_str().unwrap(),
        "-metadata:s:t:0",
        "mimetype=application/x-truetype-font",
        "-c:v:0",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:v:1",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:v:2",
        "mjpeg",
        "-c:a:0",
        "aac",
        multi_angle_mkv.to_str().unwrap(),
    ]);
    let ma_mf = media_file_from_disk(&multi_angle_mkv).await;
    let g_rm_img = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "rm",
                "ffmpeg_remove_streams",
                json!({"removeImageStreams": true, "removeDataStreams": true}),
            ),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "rm"),
            edge("rm", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out_ma, _) = run_live_flow(&g_rm_img, &ma_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    if let FlowExecutionOutcome::Replace { probe, .. } = out_ma {
        let streams = probe.raw_json["streams"].as_array().unwrap();
        let real_v: Vec<_> = streams
            .iter()
            .filter(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)
            .collect();
        assert_eq!(
            real_v.len(),
            2,
            "both real video angles must survive, MJPEG artwork removed"
        );
        assert!(real_v.iter().all(|v| v["codec_name"] == "h264"));
        let atts = streams
            .iter()
            .filter(|s| s["codec_type"] == "attachment")
            .count();
        assert_eq!(atts, 1, "font attachment must survive");
    } else {
        panic!("expected Replace for multi-angle image removal");
    }

    // 3g. Rich MKV: custom tag drop, mono drop, missing-lang retag, default by 6ch, selective AC3->AAC, ensure_audio idempotence, multi-key reorder, regex title clean, closed-caption BSF, forceConform MP4!
    let srt_en = td.path().join("en.srt");
    std::fs::write(&srt_en, "1\n00:00:00,000 --> 00:00:00,900\nHello world\n").unwrap();
    let rich_mkv = src_dir.join("rich.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1", // a:0 mono eng (drop by channel)
        "-f",
        "lavfi",
        "-i",
        "anoisesrc=duration=1:amplitude=0.05", // a:1 stereo jpn ac3 (convert ac3->aac, keep title)
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:duration=1", // a:2 5.1 untagged (retag eng + default)
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:duration=1", // a:3 stereo eng tagged custom_drop=yes
        "-i",
        srt_en.to_str().unwrap(),
        "-map",
        "0:v:0",
        "-map",
        "1:a:0",
        "-map",
        "2:a:0",
        "-map",
        "3:a:0",
        "-map",
        "4:a:0",
        "-map",
        "5:s:0",
        "-attach",
        font_dummy.to_str().unwrap(),
        "-metadata:s:t:0",
        "mimetype=application/x-truetype-font",
        "-metadata",
        "title=Movie.2025.ReleaseGrp",
        "-metadata",
        "comment=KeepUnrelatedMeta",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:a:0",
        "aac",
        "-ac:a:0",
        "1",
        "-metadata:s:a:0",
        "language=eng",
        "-metadata:s:a:0",
        "title=Mono Track",
        "-c:a:1",
        "ac3",
        "-ac:a:1",
        "2",
        "-metadata:s:a:1",
        "language=jpn",
        "-metadata:s:a:1",
        "title=KeepMe Title",
        "-c:a:2",
        "aac",
        "-ac:a:2",
        "6",
        "-metadata:s:a:2",
        "title=Bad ReleaseGrp Track",
        "-c:a:3",
        "aac",
        "-ac:a:3",
        "2",
        "-metadata:s:a:3",
        "language=eng",
        "-metadata:s:a:3",
        "custom_drop=yes",
        "-c:s:0",
        "srt",
        "-metadata:s:s:0",
        "language=eng",
        rich_mkv.to_str().unwrap(),
    ]);
    let rich_mf = media_file_from_disk(&rich_mkv).await;

    let g_rich = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "rm",
                "ffmpeg_remove_streams",
                json!({"scope": "audio", "property": "tags.custom_drop", "operator": "equals", "value": "yes"}),
            ),
            node(
                "at",
                "ffmpeg_audio_tracks",
                json!({
                    "keepLanguages": "eng",
                    "keepUnlistedLanguages": true,
                    "removeChannels": "1",
                    "defaultChannels": 6,
                    "tagMissingLanguage": "eng",
                    "reorderByLanguage": false,
                    "setDefaultFirst": false
                }),
            ),
            node(
                "st",
                "ffmpeg_subtitle_tracks",
                json!({"keepLanguages": "eng", "removeClosedCaptions": true}),
            ),
            node(
                "au",
                "ffmpeg_audio",
                json!({"audioMode": "standardize_codec", "targetCodec": "aac", "onlySourceCodecs": "ac3"}),
            ),
            node(
                "ea",
                "ffmpeg_ensure_audio",
                json!({"mode": "ensure_once", "codec": "aac", "channels": 2, "language": "eng", "sampleRate": 44100, "placement": "end"}),
            ),
            node(
                "ro",
                "ffmpeg_reorder_streams",
                json!({"streamTypeOrder": "video, audio, subtitle, attachment", "sortKeys": "type, language, channels", "languageOrder": "eng, jpn", "channelOrder": "desc"}),
            ),
            node(
                "md",
                "ffmpeg_metadata",
                json!({"stripContainerTitle": false, "cleanTitlePattern": "ReleaseGrp", "cleanTitleScope": "all"}),
            ),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "rm"),
            edge("rm", "out", "at"),
            edge("at", "out", "st"),
            edge("st", "out", "au"),
            edge("au", "out", "ea"),
            edge("ea", "out", "ro"),
            edge("ro", "out", "md"),
            edge("md", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out_rich, _) = run_live_flow(&g_rich, &rich_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    let rich_out_path: PathBuf = match out_rich {
        FlowExecutionOutcome::Replace {
            cache_file,
            probe,
            last_command,
            ..
        } => {
            let cmd = last_command.unwrap();
            assert!(
                cmd.contains("filter_units=remove_types=6"),
                "closed caption BSF missing: {cmd}"
            );
            let inv = helm_media::parse_track_inventory(&probe.raw_json);
            assert_eq!(inv.audio.len(), 3, "audio tracks: {:?}", inv.audio);
            assert_eq!(inv.audio[0].normalized_language(), "eng");
            assert_eq!(inv.audio[0].channels, 6);
            assert!(inv.audio[0].is_default, "6ch track must be default");
            assert!(
                inv.audio[0].title.is_none(),
                "ReleaseGrp title must be cleared"
            );
            assert_eq!(inv.audio[1].normalized_language(), "eng");
            assert_eq!(inv.audio[1].channels, 2);
            assert!(!inv.audio[1].is_default);
            assert_eq!(inv.audio[2].normalized_language(), "jpn");
            assert_eq!(inv.audio[2].codec, "aac");
            assert_eq!(inv.audio[2].title.as_deref(), Some("KeepMe Title"));
            let att_count = probe.raw_json["streams"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|s| s["codec_type"] == "attachment")
                .count();
            assert_eq!(att_count, 1, "font attachment must survive");
            assert!(
                !inv.has_container_title,
                "container ReleaseGrp title should be cleared"
            );
            assert_eq!(
                probe.raw_json["format"]["tags"]["COMMENT"]
                    .as_str()
                    .or_else(|| probe.raw_json["format"]["tags"]["comment"].as_str()),
                Some("KeepUnrelatedMeta")
            );
            cache_file
        }
        other => panic!("expected Replace for rich_mkv, got {other:?}"),
    };

    // Re-run ensure_audio -> idempotent (still 3 audio tracks, no duplicate!)
    let rich_out_mf = media_file_from_disk(&rich_out_path).await;
    let g_ensure_again = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "ea",
                "ffmpeg_ensure_audio",
                json!({"mode": "ensure_once", "codec": "aac", "channels": 2, "language": "eng", "sampleRate": 44100}),
            ),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "ea"),
            edge("ea", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out_idem, _) = run_live_flow(
        &g_ensure_again,
        &rich_out_mf,
        &lib,
        &cache_dir,
        HashMap::new(),
    )
    .await
    .unwrap();
    if let FlowExecutionOutcome::Replace { probe, .. } = out_idem {
        let inv = helm_media::parse_track_inventory(&probe.raw_json);
        assert_eq!(
            inv.audio.len(),
            3,
            "ensure_audio must be idempotent without duplicating tracks"
        );
    } else {
        panic!("expected Replace on idempotent ensure_audio");
    }

    // Combined codec+channels+language drop + DRC stereo downmix + keepOneOnly
    let g_drc = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "at",
                "ffmpeg_audio_tracks",
                json!({
                    "keepLanguages": "",
                    "removeMatchCodecs": "aac",
                    "removeMatchChannels": 2,
                    "removeMatchLanguages": "eng",
                    "keepOneOnly": true,
                    "keepExactChannels": 6
                }),
            ),
            node("au", "ffmpeg_audio", json!({"audioMode": "aac_stereo_drc"})),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "at"),
            edge("at", "out", "au"),
            edge("au", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out_drc, _) = run_live_flow(&g_drc, &rich_out_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    if let FlowExecutionOutcome::Replace {
        probe,
        last_command,
        ..
    } = out_drc
    {
        let cmd = last_command.unwrap();
        assert!(
            cmd.contains("acompressor="),
            "DRC filter should be applied: {cmd}"
        );
        let inv = helm_media::parse_track_inventory(&probe.raw_json);
        assert_eq!(inv.audio.len(), 1);
        assert_eq!(inv.audio[0].channels, 2);
    } else {
        panic!("expected Replace for DRC downmix");
    }

    // Force-conform MP4 vs refusal without forceConform on MKV with font attachment
    let g_mp4_strict = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mp4", "hwAccel": "cpu", "forceConform": false}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    assert!(
        run_live_flow(&g_mp4_strict, &rich_mf, &lib, &cache_dir, HashMap::new())
            .await
            .is_err(),
        "MP4 without forceConform must refuse dropping font attachment"
    );

    let g_mp4_conform = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mp4", "hwAccel": "cpu", "forceConform": true}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out_mp4, _) = run_live_flow(&g_mp4_conform, &rich_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    if let FlowExecutionOutcome::Replace {
        probe,
        target_container,
        ..
    } = out_mp4
    {
        assert_eq!(target_container, "mp4");
        assert_eq!(probe.subtitle_codecs, vec!["mov_text".to_string()]);
    } else {
        panic!("expected Replace for forceConform MP4");
    }
}

// ── 4. Sidecars, MKVPropEdit Chapters, Loudnorm Cap & Tags, Guard, Lookup ───

#[tokio::test]
async fn live_sidecars_chapters_loudnorm_cap_tags_band_guard_and_language_lookup() {
    let td = tempfile::tempdir().unwrap();
    let src_dir = td.path().join("src");
    let cache_dir = td.path().join("cache");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&cache_dir).unwrap();
    let lib = test_library(&src_dir, &cache_dir);

    // 4a. Extract subtitles (both retention modes) & Import sidecars
    let srt_en = td.path().join("e.srt");
    let srt_ja = td.path().join("j.srt");
    std::fs::write(&srt_en, "1\n00:00:00,100 --> 00:00:00,900\nEnglish line\n").unwrap();
    std::fs::write(&srt_ja, "1\n00:00:00,100 --> 00:00:00,900\nJapanese line\n").unwrap();
    let sub_mkv = src_dir.join("movie.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1",
        "-i",
        srt_en.to_str().unwrap(),
        "-i",
        srt_ja.to_str().unwrap(),
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:s",
        "-map",
        "3:s",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:a",
        "aac",
        "-c:s",
        "srt",
        "-metadata:s:s:0",
        "language=eng",
        "-metadata:s:s:1",
        "language=jpn",
        sub_mkv.to_str().unwrap(),
    ]);
    let sub_mf = media_file_from_disk(&sub_mkv).await;

    // Extract & remove embedded
    let g_ext = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "ex",
                "extract_subtitles",
                json!({"languages": "eng, jpn", "removeEmbedded": true, "overwriteExisting": true}),
            ),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![edge("in", "out", "ex"), edge("ex", "extracted", "com")],
    };
    assert!(helm_flow::flow_requires_embedded_node(&g_ext));
    let existing = src_dir.join("movie.eng.srt");
    std::fs::write(&existing, "Unrelated translation").unwrap();
    // Neither a new file nor an explicit overwrite may be visible during review.
    for strip in [false, true] {
        let mut staged = g_ext.clone();
        staged.nodes[1].config.insert("removeEmbedded".into(), json!(strip));
        staged.nodes[2].block_type = "stage_for_approval".into();
        let (outcome, _) = run_live_flow(&staged, &sub_mf, &lib, &cache_dir, HashMap::new())
            .await.unwrap();
        let FlowExecutionOutcome::Stage { subtitles, cache_file, .. } = outcome else {
            panic!("expected staged subtitles");
        };
        assert_eq!(subtitles.subtitles_only, !strip);
        assert_eq!(subtitles.files.len(), 2);
        assert!(subtitles.files[0].text.contains("English line"));
        assert_ne!(cache_file, sub_mkv);
        std::fs::remove_file(cache_file).unwrap();
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "Unrelated translation");
        assert!(!src_dir.join("movie.jpn.srt").exists());
    }

    // Child reads the original and only exports Japanese. The parent keeps
    // the stripped video, so its pending English export must survive too.
    let child = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node("ex", "extract_subtitles", json!({"languages": "jpn"})),
        ],
        edges: vec![edge("in", "out", "ex")],
    };
    let mut parent = g_ext.clone();
    parent.nodes[1].config.insert("languages".into(), json!("eng"));
    parent.nodes[2].block_type = "stage_for_approval".into();
    parent.nodes.push(node("call", "sub_flow", json!({"flowId": "child", "inputSource": "original"})));
    parent.edges[1] = edge("ex", "extracted", "call");
    parent.edges.push(edge("call", "done", "com"));
    let children = HashMap::from([("child".into(), flow_rec("child", "Japanese", child))]);
    let (outcome, _) = run_live_flow(&parent, &sub_mf, &lib, &cache_dir, children).await.unwrap();
    let FlowExecutionOutcome::Stage { subtitles, probe, cache_file, .. } = outcome else {
        panic!("expected staged parent video");
    };
    assert_eq!(probe.subtitle_codecs.len(), 1);
    assert_eq!(subtitles.files.len(), 2);
    assert!(subtitles.files[0].text.contains("English line"));
    assert!(subtitles.files[1].text.contains("Japanese line"));
    std::fs::remove_file(cache_file).unwrap();

    let mut protected = g_ext.clone();
    protected.nodes[1]
        .config
        .insert("overwriteExisting".into(), json!(false));
    let (result, _) = run_live_flow(&protected, &sub_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    let FlowExecutionOutcome::Replace { probe, .. } = result else {
        panic!("expected partial extraction")
    };
    assert_eq!(probe.subtitle_codecs.len(), 1);
    assert_eq!(
        std::fs::read_to_string(&existing).unwrap(),
        "Unrelated translation"
    );
    let (out_ext, _) = run_live_flow(&g_ext, &sub_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    match out_ext {
        FlowExecutionOutcome::Replace {
            cache_file, probe, subtitles, ..
        } => {
            assert!(
                probe.subtitle_codecs.is_empty(),
                "embedded subs must be removed"
            );
            let collision = src_dir.join("unowned.mkv");
            std::fs::write(&collision, "unrelated video").unwrap();
            let err = helm_media::publish_file_with_subtitles(
                &sub_mkv, &cache_file, &collision, false, None, false, None, subtitles.clone(),
            ).await.err().unwrap();
            assert!(err.to_string().contains("Destination already exists"));
            assert_eq!(std::fs::read_to_string(&existing).unwrap(), "Unrelated translation");
            assert!(!src_dir.join("movie.jpn.srt").exists());
            helm_media::publish_file_with_subtitles(
                &sub_mkv, &cache_file, &sub_mkv, true, None, false, None, subtitles,
            ).await.unwrap();
            let eng_srt = std::fs::read_to_string(src_dir.join("movie.eng.srt")).unwrap();
            let jpn_srt = std::fs::read_to_string(src_dir.join("movie.jpn.srt")).unwrap();
            assert!(eng_srt.contains("English line") && eng_srt.contains("-->"));
            assert!(jpn_srt.contains("Japanese line") && jpn_srt.contains("-->"));
        }
        other => panic!("expected Replace from extract_subtitles, got {other:?}"),
    };

    // Import those sidecars back into the stripped MKV
    let clean_mf = media_file_from_disk(&sub_mkv).await;
    let g_imp = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "im",
                "import_subtitles",
                json!({"skipDuplicateLanguage": true, "container": "mkv"}),
            ),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![edge("in", "out", "im"), edge("im", "imported", "com")],
    };
    let (out_imp, _) = run_live_flow(&g_imp, &clean_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    match out_imp {
        FlowExecutionOutcome::Replace { probe, .. } => {
            let inv = helm_media::parse_track_inventory(&probe.raw_json);
            let langs: Vec<String> = inv
                .subtitles
                .iter()
                .map(|s| s.normalized_language())
                .collect();
            assert_eq!(langs, vec!["eng".to_string(), "jpn".to_string()]);
        }
        other => panic!("expected Replace from import_subtitles, got {other:?}"),
    }

    // 4b. MKVPropEdit track statistics + custom chapter XML
    let chapters_xml = r#"<?xml version="1.0"?>
<!DOCTYPE Chapters SYSTEM "matroskachapters.dtd">
<Chapters>
  <EditionEntry>
    <ChapterAtom>
      <ChapterTimeStart>00:00:00.000000000</ChapterTimeStart>
      <ChapterDisplay>
        <ChapterString>Opening Scene</ChapterString>
        <ChapterLanguage>eng</ChapterLanguage>
      </ChapterDisplay>
    </ChapterAtom>
  </EditionEntry>
</Chapters>"#;
    let g_chap = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "mp",
                "mkvpropedit_edit",
                json!({
                    "editMode": "working_copy",
                    "segmentTitleMode": "delete",
                    "addTrackStatisticsTags": true,
                    "chaptersXml": chapters_xml
                }),
            ),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![edge("in", "out", "mp"), edge("mp", "success", "com")],
    };
    let (out_chap, _) = run_live_flow(&g_chap, &clean_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    match out_chap {
        FlowExecutionOutcome::Replace { probe, .. } => {
            let chaps = probe.raw_json["chapters"]
                .as_array()
                .expect("chapters array");
            assert_eq!(chaps.len(), 1);
            assert_eq!(chaps[0]["tags"]["title"].as_str(), Some("Opening Scene"));
        }
        other => panic!("expected Replace from mkvpropedit_edit chapters, got {other:?}"),
    }

    // 4c. Live size band guard: upper & lower bounds
    let guard = LiveSizeBandGuard {
        output_path: PathBuf::from("/tmp/out.mkv"),
        source_size_bytes: 1_000_000,
        max_ratio_pct: 90.0,
        min_ratio_pct: 20.0,
        min_progress_pct: 25.0,
    };
    assert!(evaluate_size_band_guard(&guard, 10_000, 10.0).is_none());
    assert_eq!(
        evaluate_size_band_guard(&guard, 950_000, 10.0)
            .unwrap()
            .kind,
        SizeBandBreachKind::ActualAboveMax
    );
    assert_eq!(
        evaluate_size_band_guard(&guard, 300_000, 30.0)
            .unwrap()
            .kind,
        SizeBandBreachKind::ProjectedAboveMax
    );
    assert_eq!(
        evaluate_size_band_guard(&guard, 30_000, 30.0).unwrap().kind,
        SizeBandBreachKind::ProjectedBelowMin
    );
    assert!(evaluate_size_band_guard(&guard, 150_000, 30.0).is_none());

    // 4d. External metadata original-language lookup with mocked HTTP server + template keepLanguages
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        for lang_name in ["Japanese", "French"] {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf).await;
            let body = format!(r#"{{"originalLanguage":{{"name":"{lang_name}"}}}}"#);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
        }
    });

    let multi_lang = src_dir.join("langs.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=550:duration=1",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:duration=1",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-map",
        "3:a",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:a",
        "aac",
        "-metadata:s:a:0",
        "language=eng",
        "-metadata:s:a:1",
        "language=jpn",
        "-metadata:s:a:2",
        "language=fre",
        multi_lang.to_str().unwrap(),
    ]);
    let ml_mf = media_file_from_disk(&multi_lang).await;

    let g_lookup = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "lk",
                "lookup_original_language",
                json!({
                    "url": format!("http://{addr}/api/v3/movie?term={{{{file.stem}}}}"),
                    "outputVar": "orig_lang"
                }),
            ),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "at",
                "ffmpeg_audio_tracks",
                json!({"keepLanguages": "{{var.orig_lang}}, eng"}),
            ),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "lk"),
            edge("lk", "found", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "at"),
            edge("at", "out", "e"),
            edge("e", "success", "com"),
        ],
    };

    for expected_native in ["jpn", "fre"] {
        let (out_lk, _) = run_live_flow(&g_lookup, &ml_mf, &lib, &cache_dir, HashMap::new())
            .await
            .unwrap();
        match out_lk {
            FlowExecutionOutcome::Replace { probe, .. } => {
                let inv = helm_media::parse_track_inventory(&probe.raw_json);
                let langs: Vec<String> =
                    inv.audio.iter().map(|a| a.normalized_language()).collect();
                assert_eq!(langs, vec![expected_native.to_string(), "eng".to_string()]);
            }
            other => panic!("expected Replace from lookup flow, got {other:?}"),
        }
    }
    let _ = srv.await;

    // 4e. Loudnorm: 5 tracks with first_only + tagNormalized + maxGainDb cap + idempotent rerun
    let five_tr = src_dir.join("five_tracks.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x120:rate=24:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:duration=2,volume=-35dB",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=500:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=560:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=620:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=680:duration=2",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-map",
        "3:a",
        "-map",
        "4:a",
        "-map",
        "5:a",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-c:a",
        "aac",
        five_tr.to_str().unwrap(),
    ]);
    let five_mf = media_file_from_disk(&five_tr).await;
    let g_ln = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "b",
                "ffmpeg_begin",
                json!({"container": "mkv", "hwAccel": "cpu"}),
            ),
            node("v", "ffmpeg_video", json!({"codec": "copy"})),
            node(
                "ln",
                "ffmpeg_loudnorm",
                json!({
                    "targetI": -16.0, "targetTp": -1.5, "targetLra": 11.0,
                    "dualPass": true, "maxGainDb": 6.0,
                    "streamScope": "first_only", "tagNormalized": true,
                    "fallbackAudioMode": "aac_stereo"
                }),
            ),
            node("e", "ffmpeg_execute", json!({"durationTolerancePct": 20.0})),
            node("com", "replace_original", json!({})),
        ],
        edges: vec![
            edge("in", "out", "b"),
            edge("b", "out", "v"),
            edge("v", "out", "ln"),
            edge("ln", "out", "e"),
            edge("e", "success", "com"),
        ],
    };
    let (out_ln1, logs_ln1) = run_live_flow(&g_ln, &five_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    let ln1_path = match out_ln1 {
        FlowExecutionOutcome::Replace {
            cache_file,
            probe,
            last_command,
            ..
        } => {
            let cmd = last_command.unwrap();
            assert!(
                cmd.contains("-filter:a:0"),
                "only track 0 should be filtered: {cmd}"
            );
            assert!(
                !cmd.contains("-filter:a:1"),
                "tracks 1..4 should not be filtered: {cmd}"
            );
            assert!(
                cmd.contains("HELM_LOUDNORM=done"),
                "should tag normalized stream: {cmd}"
            );
            assert!(
                logs_ln1.iter().any(|l| l.contains("Capped loudnorm gain")),
                "should cap quiet boost: {logs_ln1:?}"
            );
            let a0 = probe.raw_json["streams"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["codec_type"] == "audio")
                .unwrap();
            assert_eq!(a0["tags"]["HELM_LOUDNORM"].as_str(), Some("done"));
            cache_file
        }
        other => panic!("expected Replace from loudnorm pass 1, got {other:?}"),
    };
    let ln1_mf = media_file_from_disk(&ln1_path).await;
    let (out_ln2, logs_ln2) = run_live_flow(&g_ln, &ln1_mf, &lib, &cache_dir, HashMap::new())
        .await
        .unwrap();
    if let FlowExecutionOutcome::Replace { last_command, .. } = out_ln2 {
        let cmd = last_command.unwrap();
        assert!(
            !cmd.contains("-filter:a:0"),
            "already-tagged track 0 must be skipped on rerun: {cmd}"
        );
        assert!(logs_ln2
            .iter()
            .any(|l| l.contains("already carries HELM_LOUDNORM=done")));
    } else {
        panic!("expected Replace on loudnorm rerun");
    }

    // 4f. HandBrake presetJson validation
    let bad_hb = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "hb",
                "handbrake_encode",
                json!({"presetJson": "{not-valid-json"}),
            ),
        ],
        edges: vec![edge("in", "out", "hb")],
    };
    assert!(validate_flow_graph(&bad_hb).is_err());
    let good_hb = FlowGraph {
        nodes: vec![
            node("in", "input_file", json!({})),
            node(
                "hb",
                "handbrake_encode",
                json!({
                    "preset": "Custom",
                    "customArgs": "--rate 30 --pfr",
                    "presetJson": "{\"PresetList\":[{\"PresetName\":\"Custom\"}]}"
                }),
            ),
        ],
        edges: vec![edge("in", "out", "hb")],
    };
    assert!(validate_flow_graph(&good_hb).is_ok());
}
