#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use helm_core::{
    HealthCheckPolicy, HealthHwBackend, NodeCapabilities, NodeHealthCheckConfig, QuickHealthEngine,
};
use helm_media::{
    is_confirmed_health_corruption, resolve_health_hw_decoder, run_health_check_with_options,
    HealthCheckRunOptions, HealthDecodePath, HealthHwResolution, HealthHwSource,
};
use tokio::sync::{mpsc, watch};

fn generate_h264_clip(path: &Path, pix_fmt: &str, duration_secs: u32, faststart: bool) {
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-y",
        "-f",
        "lavfi",
        "-i",
        &format!("testsrc2=duration={duration_secs}:size=320x240:rate=24"),
        "-c:v",
        "libx264",
        "-pix_fmt",
        pix_fmt,
    ]);
    if faststart {
        cmd.args(["-movflags", "+faststart"]);
    }
    cmd.arg(path);
    let status = cmd.status().expect("ffmpeg should be available");
    assert!(
        status.success(),
        "failed to generate test clip {}",
        path.display()
    );
}

fn write_corrupt_tail_copy(src: &Path, dst: &Path, tail_ratio: f64) {
    let mut bytes = std::fs::read(src).unwrap();
    let start = ((bytes.len() as f64) * (1.0 - tail_ratio)) as usize;
    let end = bytes.len().saturating_sub(8);
    for b in &mut bytes[start..end] {
        *b ^= 0xAA;
    }
    std::fs::write(dst, bytes).unwrap();
}

fn write_truncated_copy(src: &Path, dst: &Path, keep_ratio: f64) {
    let bytes = std::fs::read(src).unwrap();
    let keep = ((bytes.len() as f64) * keep_ratio) as usize;
    std::fs::write(dst, &bytes[..keep]).unwrap();
}

fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

async fn collect_logs(mut rx: mpsc::UnboundedReceiver<String>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(line) = rx.try_recv() {
        out.push(line);
    }
    out
}

#[tokio::test]
async fn quick_thorough_and_both_modes_on_clean_damaged_header_corrupt_tail_and_truncated_media() {
    let tmp = tempfile::tempdir().unwrap();
    let clean_mp4 = tmp.path().join("clean.mp4");
    let corrupt_tail_mp4 = tmp.path().join("corrupt_tail.mp4");
    let clean_mkv = tmp.path().join("clean.mkv");
    let truncated_mkv = tmp.path().join("truncated.mkv");
    let corrupt_tail_mkv = tmp.path().join("corrupt_tail.mkv");
    let damaged_header = tmp.path().join("damaged_header.mkv");

    generate_h264_clip(&clean_mp4, "yuv420p", 2, true);
    write_corrupt_tail_copy(&clean_mp4, &corrupt_tail_mp4, 0.25);
    generate_h264_clip(&clean_mkv, "yuv420p", 2, false);
    write_truncated_copy(&clean_mkv, &truncated_mkv, 0.70);
    write_corrupt_tail_copy(&clean_mkv, &corrupt_tail_mkv, 0.25);
    std::fs::write(
        &damaged_header,
        b"corrupted header bytes not a media container",
    )
    .unwrap();

    // 1. Quick ffprobe: passes clean & corrupt-tail faststart MP4, fails damaged header as Corrupted
    let quick_policy = HealthCheckPolicy {
        enabled: true,
        quick_enabled: true,
        thorough_enabled: false,
        quick_engine: QuickHealthEngine::Ffprobe,
        allow_cpu_workers: true,
        allow_gpu_workers: false,
        gpu_fallback_to_cpu: true,
    };

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, lrx) = mpsc::unbounded_channel();
    let res = run_health_check_with_options(
        &clean_mp4,
        HealthCheckRunOptions {
            policy: quick_policy.clone(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap();
    assert!(res.quick_ran && !res.thorough_ran);
    assert_eq!(res.quick_engine, Some(QuickHealthEngine::Ffprobe));
    let logs = collect_logs(lrx).await;
    assert!(logs
        .iter()
        .any(|l| l.contains("Quick health check (ffprobe) passed")));

    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let bad_hdr_err = run_health_check_with_options(
        &damaged_header,
        HealthCheckRunOptions {
            policy: quick_policy.clone(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        is_confirmed_health_corruption(&bad_hdr_err),
        "{bad_hdr_err}"
    );

    // Quick ffprobe passes corrupt-tail faststart MP4 because moov header is intact
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    run_health_check_with_options(
        &corrupt_tail_mp4,
        HealthCheckRunOptions {
            policy: quick_policy,
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .expect("quick probe should pass intact faststart header");

    // 2. Thorough CPU decode: passes clean, catches corrupt-tail MP4, corrupt-tail MKV, and truncated MKV
    let thorough_policy = HealthCheckPolicy {
        enabled: true,
        quick_enabled: false,
        thorough_enabled: true,
        quick_engine: QuickHealthEngine::Ffprobe,
        allow_cpu_workers: true,
        allow_gpu_workers: false,
        gpu_fallback_to_cpu: true,
    };

    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let ok = run_health_check_with_options(
        &clean_mp4,
        HealthCheckRunOptions {
            policy: thorough_policy.clone(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap();
    assert!(!ok.quick_ran && ok.thorough_ran);
    assert_eq!(ok.decode_path, HealthDecodePath::Cpu);

    for bad_path in [&corrupt_tail_mp4, &corrupt_tail_mkv, &truncated_mkv] {
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let err = run_health_check_with_options(
            bad_path,
            HealthCheckRunOptions {
                policy: thorough_policy.clone(),
                ..Default::default()
            },
            ptx,
            ltx,
            cancel_rx.clone(),
        )
        .await
        .unwrap_err();
        assert!(
            is_confirmed_health_corruption(&err),
            "expected confirmed corruption for {}, got: {err}",
            bad_path.display()
        );
    }

    // 3. Both (Quick + Thorough) mode: runs both stages on clean clip and catches tail corruption
    let both_policy = HealthCheckPolicy {
        enabled: true,
        quick_enabled: true,
        thorough_enabled: true,
        quick_engine: QuickHealthEngine::Ffprobe,
        allow_cpu_workers: true,
        allow_gpu_workers: false,
        gpu_fallback_to_cpu: true,
    };
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, lrx) = mpsc::unbounded_channel();
    let both_ok = run_health_check_with_options(
        &clean_mp4,
        HealthCheckRunOptions {
            policy: both_policy.clone(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap();
    assert!(both_ok.quick_ran && both_ok.thorough_ran);
    assert_eq!(both_ok.decode_path, HealthDecodePath::Cpu);
    let logs = collect_logs(lrx).await;
    assert!(logs
        .iter()
        .any(|l| l.contains("Quick health check (ffprobe) passed")));
    assert!(logs
        .iter()
        .any(|l| l.contains("Thorough health check (CPU) passed")));

    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let both_bad = run_health_check_with_options(
        &corrupt_tail_mp4,
        HealthCheckRunOptions {
            policy: both_policy,
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx,
    )
    .await
    .unwrap_err();
    assert!(is_confirmed_health_corruption(&both_bad), "{both_bad}");
}

#[tokio::test]
async fn handbrake_quick_scan_clean_corrupt_and_operational_with_stub_cli() {
    let tmp = tempfile::tempdir().unwrap();
    let clean = tmp.path().join("clean.mkv");
    let bad = tmp.path().join("bad.mkv");
    std::fs::write(&clean, b"fake valid media").unwrap();
    std::fs::write(&bad, b"corrupt header").unwrap();

    let args_log = tmp.path().join("hb_args.txt");
    let fake_hb = write_exec_script(
        tmp.path(),
        "fake_handbrake",
        &format!(
            r#"printf '%s\n' "$@" > "{}"
case "$*" in
  *clean.mkv*)
    echo "libhb: scan thread found 1 valid title(s)" >&2
    echo "+ title 1:" >&2
    exit 0
    ;;
  *bad.mkv*)
    echo "libhb: scan thread found 0 valid title(s)" >&2
    echo "No title found." >&2
    exit 0
    ;;
  *)
    echo "Input/output error" >&2
    exit 1
    ;;
esac"#,
            args_log.display()
        ),
    );

    let hb_policy = HealthCheckPolicy {
        enabled: true,
        quick_enabled: true,
        thorough_enabled: false,
        quick_engine: QuickHealthEngine::Handbrake,
        allow_cpu_workers: true,
        allow_gpu_workers: false,
        gpu_fallback_to_cpu: true,
    };

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let ok = run_health_check_with_options(
        &clean,
        HealthCheckRunOptions {
            policy: hb_policy.clone(),
            handbrake_bin: fake_hb.to_string_lossy().to_string(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap();
    assert!(ok.quick_ran && !ok.thorough_ran);
    assert_eq!(ok.quick_engine, Some(QuickHealthEngine::Handbrake));
    let recorded = std::fs::read_to_string(&args_log).unwrap();
    assert!(recorded.contains("--scan"));
    assert!(recorded.contains("-i"));

    // Corrupt header caught even when HandBrake exits 0 with 0 valid titles
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let corrupt_err = run_health_check_with_options(
        &bad,
        HealthCheckRunOptions {
            policy: hb_policy.clone(),
            handbrake_bin: fake_hb.to_string_lossy().to_string(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        is_confirmed_health_corruption(&corrupt_err),
        "{corrupt_err}"
    );

    // A valid file that HandBrake cannot scan must never be quarantined.
    generate_h264_clip(&bad, "yuv420p", 2, false);
    let (ptx, _) = mpsc::unbounded_channel();
    let (ltx, _) = mpsc::unbounded_channel();
    let unsupported = run_health_check_with_options(
        &bad,
        HealthCheckRunOptions {
            policy: hb_policy.clone(),
            handbrake_bin: fake_hb.to_string_lossy().to_string(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap_err();
    assert!(!is_confirmed_health_corruption(&unsupported));

    if Command::new("HandBrakeCLI")
        .arg("--version")
        .output()
        .is_ok()
    {
        let named = tmp.path().join("not-corrupt.mp4");
        generate_h264_clip(&named, "yuv420p", 3, false);
        let (ptx, _) = mpsc::unbounded_channel();
        let (ltx, _) = mpsc::unbounded_channel();
        let scan = run_health_check_with_options(
            &named,
            HealthCheckRunOptions {
                policy: hb_policy.clone(),
                ..Default::default()
            },
            ptx,
            ltx,
            cancel_rx.clone(),
        )
        .await
        .unwrap();
        assert!(scan.quick_ran);
    }

    // Missing HandBrake binary is Operational, never Corrupted
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let op_err = run_health_check_with_options(
        &clean,
        HealthCheckRunOptions {
            policy: hb_policy,
            handbrake_bin: tmp.path().join("missing-hb").to_string_lossy().to_string(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx,
    )
    .await
    .unwrap_err();
    assert!(!is_confirmed_health_corruption(&op_err), "{op_err}");
}

#[tokio::test]
async fn per_node_cpu_gpu_options_and_hardware_backends_strict_vs_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let clip = tmp.path().join("sample.mp4");
    generate_h264_clip(&clip, "yuv420p", 1, true);

    let log_file = tmp.path().join("invocations.log");
    let fake_ffmpeg = write_exec_script(
        tmp.path(),
        "fake_ffmpeg",
        &format!(
            r#"echo "ARGS:$*" >> "{}"
case "$*" in
  *"-hwaccel qsv"*)
    echo "[verbose] Selecting decoder 'h264' because of requested hwaccel method qsv" >&2
    echo "[h264 @ 0x1] [verbose] Reinit context to 320x240, pix_fmt: qsv" >&2
    echo "progress=end"
    exit 0
    ;;
  *"-hwaccel vaapi"*)
    echo "[verbose] Selecting decoder 'h264' because of requested hwaccel method vaapi" >&2
    echo "[h264 @ 0x1] [verbose] Reinit context to 320x240, pix_fmt: vaapi" >&2
    echo "progress=end"
    exit 0
    ;;
  *"-hwaccel d3d11va"*)
    echo "[verbose] Selecting decoder 'h264' because of requested hwaccel method d3d11va" >&2
    echo "[h264 @ 0x1] [verbose] Reinit context to 320x240, pix_fmt: d3d11" >&2
    echo "progress=end"
    exit 0
    ;;
  *"-hwaccel videotoolbox"*)
    echo "[verbose] Selecting decoder 'h264' because of requested hwaccel method videotoolbox" >&2
    echo "[h264 @ 0x1] [verbose] Reinit context to 320x240, pix_fmt: videotoolbox_vld" >&2
    echo "progress=end"
    exit 0
    ;;
  *"-hwaccel rkmpp"*)
    echo "[verbose] Selecting decoder 'h264' because of requested hwaccel method rkmpp" >&2
    echo "[h264_rkmpp @ 0x1] [verbose] Reinit context to 320x240, pix_fmt: drm_prime" >&2
    echo "progress=end"
    exit 0
    ;;
  *"-hwaccel cuda"*)
    echo "[AVHWDeviceContext @ 0x1] [error] Cannot load libcuda.so.1" >&2
    exit 1
    ;;
  *)
    echo "progress=end"
    exit 0
    ;;
esac"#,
            log_file.display()
        ),
    );

    let node_cfg = NodeHealthCheckConfig {
        cpu_input_args: vec!["-err_detect".into(), "aggressive".into()],
        cpu_output_args: vec!["-map".into(), "0:v:0".into()],
        gpu_input_args: vec!["-extra_hw_frames".into(), "4".into()],
        gpu_output_args: vec!["-an".into()],
        vaapi_device: Some("/dev/dri/renderD129".into()),
        hwaccel_backend: HealthHwBackend::Auto,
    };

    let (_cancel_tx, cancel_rx) = watch::channel(false);

    // 1. Verify QSV, VAAPI (+ explicit render device), D3D11VA, VideoToolbox, and RKMPP under strict GPU policy
    for (backend, hwaccel, vaapi_dev) in [
        (HealthHwBackend::Qsv, "qsv", None),
        (
            HealthHwBackend::Vaapi,
            "vaapi",
            Some("/dev/dri/renderD129".to_string()),
        ),
        (HealthHwBackend::D3d11va, "d3d11va", None),
        (HealthHwBackend::Videotoolbox, "videotoolbox", None),
        (HealthHwBackend::Rkmpp, "rkmpp", None),
    ] {
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, lrx) = mpsc::unbounded_channel();
        let outcome = run_health_check_with_options(
            &clip,
            HealthCheckRunOptions {
                policy: HealthCheckPolicy {
                    enabled: true,
                    quick_enabled: false,
                    thorough_enabled: true,
                    allow_cpu_workers: false,
                    allow_gpu_workers: true,
                    gpu_fallback_to_cpu: false,
                    ..Default::default()
                },
                node_config: node_cfg.clone(),
                use_gpu: true,
                hw_resolution: Some(HealthHwResolution {
                    backend,
                    hwaccel,
                    vaapi_device: vaapi_dev.clone(),
                    source: HealthHwSource::VerifiedEncoder,
                }),
                ffmpeg_bin: fake_ffmpeg.to_string_lossy().to_string(),
                ..Default::default()
            },
            ptx,
            ltx,
            cancel_rx.clone(),
        )
        .await
        .unwrap_or_else(|e| panic!("strict GPU pass failed for {hwaccel}: {e}"));

        assert_eq!(outcome.decode_path, HealthDecodePath::GpuHardware(backend));
        assert!(outcome.hw_decode_confirmed);
        assert_eq!(outcome.selected_decoder.as_deref(), Some("h264"));
        let cmd = outcome.commands.last().unwrap();
        assert!(
            cmd.contains("-extra_hw_frames 4"),
            "missing GPU input args: {cmd}"
        );
        assert!(cmd.contains("-an"), "missing GPU output args: {cmd}");
        assert!(
            !cmd.contains("-err_detect"),
            "CPU input args leaked into GPU pass: {cmd}"
        );
        assert!(
            !cmd.contains("-map"),
            "CPU output args leaked into GPU pass: {cmd}"
        );
        if let Some(dev) = vaapi_dev {
            assert!(
                cmd.contains(&format!("-hwaccel_device {dev}")),
                "missing VAAPI device: {cmd}"
            );
        }
        let logs = collect_logs(lrx).await;
        assert!(logs.iter().any(|l| l.contains("hardware decode confirmed")));
    }

    // 2. Operational GPU failure: refused when gpu_fallback_to_cpu=false, retried on CPU with CPU args when true
    let cuda_res = HealthHwResolution {
        backend: HealthHwBackend::Cuda,
        hwaccel: "cuda",
        vaapi_device: None,
        source: HealthHwSource::GpuDiscovery,
    };

    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let refused = run_health_check_with_options(
        &clip,
        HealthCheckRunOptions {
            policy: HealthCheckPolicy {
                enabled: true,
                quick_enabled: false,
                thorough_enabled: true,
                allow_cpu_workers: false,
                allow_gpu_workers: true,
                gpu_fallback_to_cpu: false,
                ..Default::default()
            },
            node_config: node_cfg.clone(),
            use_gpu: true,
            hw_resolution: Some(cuda_res.clone()),
            ffmpeg_bin: fake_ffmpeg.to_string_lossy().to_string(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap_err();
    assert!(!is_confirmed_health_corruption(&refused));
    assert!(
        refused
            .to_string()
            .contains("CPU fallback is disabled by policy"),
        "{refused}"
    );

    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let fallback_ok = run_health_check_with_options(
        &clip,
        HealthCheckRunOptions {
            policy: HealthCheckPolicy {
                enabled: true,
                quick_enabled: false,
                thorough_enabled: true,
                allow_cpu_workers: true,
                allow_gpu_workers: true,
                gpu_fallback_to_cpu: true,
                ..Default::default()
            },
            node_config: node_cfg,
            use_gpu: true,
            hw_resolution: Some(cuda_res),
            ffmpeg_bin: fake_ffmpeg.to_string_lossy().to_string(),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx,
    )
    .await
    .unwrap();
    assert_eq!(
        fallback_ok.decode_path,
        HealthDecodePath::GpuFallbackToCpu(HealthHwBackend::Cuda)
    );
    let cpu_cmd = fallback_ok.commands.last().unwrap();
    assert!(
        cpu_cmd.contains("-err_detect aggressive"),
        "fallback CPU pass missing CPU input args: {cpu_cmd}"
    );
    assert!(
        cpu_cmd.contains("-map 0:v:0"),
        "fallback CPU pass missing CPU output args: {cpu_cmd}"
    );
    assert!(
        !cpu_cmd.contains("-extra_hw_frames"),
        "GPU input args leaked into CPU fallback: {cpu_cmd}"
    );
    assert!(
        !cpu_cmd.contains("-an"),
        "GPU output args leaked into CPU fallback: {cpu_cmd}"
    );
}

#[tokio::test]
async fn live_nvidia_cuda_strict_hardware_decode_and_unsupported_stream_fallback() {
    // Only exercise live CUDA decode when nvidia-smi reports a local NVIDIA GPU.
    let smi = Command::new("nvidia-smi")
        .args(["--query-gpu=name", "--format=csv,noheader"])
        .output();
    let Ok(smi_out) = smi else { return };
    if !smi_out.status.success() {
        return;
    }
    let gpu_name = String::from_utf8_lossy(&smi_out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if gpu_name.is_empty() {
        return;
    }

    // Simulate failed encoder probing (empty hw_encoders) with nvidia-smi GPU discovery
    let caps = NodeCapabilities {
        ffmpeg_version: Some("ffmpeg".into()),
        ffprobe_version: Some("ffprobe".into()),
        hw_encoders: vec![],
        gpus: vec![gpu_name],
        ..Default::default()
    };
    let hw = resolve_health_hw_decoder(&caps, &NodeHealthCheckConfig::default())
        .expect("NVIDIA GPU discovery should resolve CUDA even when hw_encoders is empty");
    assert_eq!(hw.backend, HealthHwBackend::Cuda);
    assert_eq!(hw.source, HealthHwSource::GpuDiscovery);

    let tmp = tempfile::tempdir().unwrap();
    let h264_8bit = tmp.path().join("h264_8bit.mp4");
    let h264_10bit = tmp.path().join("h264_10bit.mp4");
    let corrupt_tail = tmp.path().join("h264_corrupt_tail.mp4");
    generate_h264_clip(&h264_8bit, "yuv420p", 2, true);
    generate_h264_clip(&h264_10bit, "yuv420p10le", 1, true);
    write_corrupt_tail_copy(&h264_8bit, &corrupt_tail, 0.25);

    let (_cancel_tx, cancel_rx) = watch::channel(false);

    // Strict CUDA decode (no CPU fallback) on 8-bit H.264 clip
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, lrx) = mpsc::unbounded_channel();
    let strict_ok = run_health_check_with_options(
        &h264_8bit,
        HealthCheckRunOptions {
            policy: HealthCheckPolicy {
                enabled: true,
                quick_enabled: false,
                thorough_enabled: true,
                allow_cpu_workers: false,
                allow_gpu_workers: true,
                gpu_fallback_to_cpu: false,
                ..Default::default()
            },
            use_gpu: true,
            hw_resolution: Some(hw.clone()),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .expect("8-bit H.264 clip should pass strict CUDA hardware decode");
    assert_eq!(
        strict_ok.decode_path,
        HealthDecodePath::GpuHardware(HealthHwBackend::Cuda)
    );
    assert!(strict_ok.hw_decode_confirmed);
    assert_eq!(strict_ok.selected_decoder.as_deref(), Some("h264"));
    let logs = collect_logs(lrx).await;
    assert!(
        logs.iter().any(|l| l.contains("hardware decode confirmed")),
        "{logs:?}"
    );

    // A GPU failure alone cannot trigger quarantine. A CPU retry can confirm corruption.
    for fallback in [false, true] {
        let (ptx, _prx) = mpsc::unbounded_channel();
        let (ltx, _lrx) = mpsc::unbounded_channel();
        let bad_err = run_health_check_with_options(
            &corrupt_tail,
            HealthCheckRunOptions {
                policy: HealthCheckPolicy {
                    enabled: true,
                    quick_enabled: false,
                    thorough_enabled: true,
                    allow_cpu_workers: false,
                    allow_gpu_workers: true,
                    gpu_fallback_to_cpu: fallback,
                    ..Default::default()
                },
                use_gpu: true,
                hw_resolution: Some(hw.clone()),
                ..Default::default()
            },
            ptx,
            ltx,
            cancel_rx.clone(),
        )
        .await
        .unwrap_err();
        assert_eq!(
            is_confirmed_health_corruption(&bad_err),
            fallback,
            "{bad_err}"
        );
    }

    // Unsupported 10-bit H.264 on NVDEC:
    // - Strict policy refuses silent CPU fallback
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let refused_10bit = run_health_check_with_options(
        &h264_10bit,
        HealthCheckRunOptions {
            policy: HealthCheckPolicy {
                enabled: true,
                quick_enabled: false,
                thorough_enabled: true,
                allow_cpu_workers: false,
                allow_gpu_workers: true,
                gpu_fallback_to_cpu: false,
                ..Default::default()
            },
            use_gpu: true,
            hw_resolution: Some(hw.clone()),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx.clone(),
    )
    .await
    .unwrap_err();
    assert!(
        !is_confirmed_health_corruption(&refused_10bit),
        "{refused_10bit}"
    );
    assert!(
        refused_10bit
            .to_string()
            .contains("CPU fallback refused by policy"),
        "{refused_10bit}"
    );

    // - Fallback-enabled policy completes cleanly via software fallback
    let (ptx, _prx) = mpsc::unbounded_channel();
    let (ltx, _lrx) = mpsc::unbounded_channel();
    let fallback_10bit = run_health_check_with_options(
        &h264_10bit,
        HealthCheckRunOptions {
            policy: HealthCheckPolicy {
                enabled: true,
                quick_enabled: false,
                thorough_enabled: true,
                allow_cpu_workers: true,
                allow_gpu_workers: true,
                gpu_fallback_to_cpu: true,
                ..Default::default()
            },
            use_gpu: true,
            hw_resolution: Some(hw),
            ..Default::default()
        },
        ptx,
        ltx,
        cancel_rx,
    )
    .await
    .expect("10-bit H.264 should pass when CPU fallback is enabled");
    assert_eq!(
        fallback_10bit.decode_path,
        HealthDecodePath::GpuSoftwareFallback(HealthHwBackend::Cuda)
    );
}
