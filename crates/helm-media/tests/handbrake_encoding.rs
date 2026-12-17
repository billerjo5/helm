use helm_core::{BasicCommandMode, MediaEngine, NodeCapabilities, TranscodeProfile};
use helm_media::{build_handbrake_command_with_preset_file, probe_file};
use std::process::Command;

// Optional executable on CI. Exercise the real preset parser when installed.
#[tokio::test]
async fn handbrake_encodes_named_imported_and_custom_profiles() {
    if let Err(error) = Command::new("HandBrakeCLI").arg("--version").output() {
        if error.kind() == std::io::ErrorKind::NotFound {
            eprintln!("HandBrakeCLI unavailable. Skipping live encoding.");
            return;
        }
        panic!("{error}");
    }
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("sample.mkv");
    let preset = dir.path().join("preset.json");
    assert!(Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:duration=2",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=2",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac"
        ])
        .arg(&input)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("HandBrakeCLI")
        .args([
            "-Z",
            "Fast 1080p30",
            "--preset-export",
            "Helm fixture",
            "--preset-export-file"
        ])
        .arg(&preset)
        .output()
        .unwrap()
        .status
        .success());
    for mode in ["named", "imported", "custom"] {
        let mut profile = TranscodeProfile {
            engine: MediaEngine::Handbrake,
            command_mode: BasicCommandMode::PresetOnly,
            target_container: "mkv".into(),
            handbrake_preset: None,
            ..Default::default()
        };
        match mode {
            "named" => profile.handbrake_preset = Some("Fast 1080p30".into()),
            "imported" => {
                profile.handbrake_preset_json = Some(std::fs::read_to_string(&preset).unwrap())
            }
            _ => {
                profile.command_mode = BasicCommandMode::CustomArgs;
                profile.extra_args = [
                    "-e",
                    "x264",
                    "--encoder-preset",
                    "ultrafast",
                    "-f",
                    "av_mkv",
                ]
                .map(String::from)
                .to_vec();
            }
        }
        profile.normalize();
        profile.validate().unwrap();
        let output = dir.path().join(format!("{mode}.mkv"));
        let cmd = build_handbrake_command_with_preset_file(
            &input,
            &output,
            &profile,
            &NodeCapabilities::default(),
            (mode == "imported").then_some(preset.as_path()),
        )
        .unwrap();
        let result = Command::new(&cmd.binary).args(&cmd.args).output().unwrap();
        assert!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let source = probe_file(&input).await.unwrap();
        let tracks = helm_media::TrackProcessingPlan::default();
        let probe = probe_file(&output).await.unwrap();
        helm_media::OutputPlan::new(&source, &profile, &tracks)
            .unwrap()
            .check_layout(&probe)
            .unwrap();
        assert_eq!(probe.container.as_deref(), Some("matroska"), "{mode}");
        assert_eq!(probe.video_codec.as_deref(), Some("h264"), "{mode}");
        assert!(!probe.audio_codecs.is_empty());
        assert!((probe.duration_secs.unwrap() - 2.).abs() < 0.2);
    }
}
