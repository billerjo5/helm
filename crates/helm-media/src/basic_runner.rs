use std::path::Path;

use anyhow::{anyhow, Result};
use helm_core::{
    canonical_audio_codec, custom_args_require_gpu, AudioTranscodePolicy, BasicCommandMode,
    NodeCapabilities, TranscodeProfile,
};

use crate::runner::{resolve_handbrake_video_encoder, shell_join, BuiltCommand};

pub fn resolve_ffmpeg_audio_encoder(target_codec: &str) -> Result<(&'static str, bool)> {
    match canonical_audio_codec(target_codec).as_str() {
        "aac" => Ok(("aac", true)),
        "opus" => Ok(("libopus", true)),
        "mp3" => Ok(("libmp3lame", true)),
        "flac" => Ok(("flac", false)),
        "alac" => Ok(("alac", false)),
        "vorbis" => Ok(("libvorbis", true)),
        "ac3" => Ok(("ac3", true)),
        "eac3" => Ok(("eac3", true)),
        "pcm_s16le" | "wav" => Ok(("pcm_s16le", false)),
        "copy" => Ok(("copy", false)),
        other => Err(anyhow!(
            "Unsupported audio target codec '{other}' for FFmpeg audio policy"
        )),
    }
}

/// Build an FFmpeg command for standalone audio-only processing.
pub fn build_ffmpeg_audio_command(
    input: &Path,
    output: &Path,
    policy: &AudioTranscodePolicy,
) -> Result<BuiltCommand> {
    policy.validate().map_err(|msg| anyhow!(msg))?;

    let mut args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-nostdin".to_string(),
        "-progress".to_string(),
        "pipe:1".to_string(),
        "-stats_period".to_string(),
        "0.5".to_string(),
    ];

    for inp in &policy.input_args {
        if !inp.trim().is_empty() {
            args.push(inp.clone());
        }
    }

    args.extend(["-i".to_string(), input.to_string_lossy().to_string()]);

    if policy.custom_args_only {
        for extra in &policy.extra_args {
            if !extra.trim().is_empty() {
                args.push(extra.clone());
            }
        }
    } else {
        let (encoder, is_lossy) = resolve_ffmpeg_audio_encoder(&policy.target_codec)?;
        args.extend([
            "-vn".to_string(),
            "-map".to_string(),
            "0:a".to_string(),
            "-c:a".to_string(),
            encoder.to_string(),
        ]);

        if is_lossy {
            if let Some(bitrate) = policy
                .bitrate
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                args.extend(["-b:a".to_string(), bitrate.to_string()]);
            }
        }

        if encoder != "copy" {
            if let Some(ch) = policy.channels {
                args.extend(["-ac".to_string(), ch.to_string()]);
            }
            if let Some(sr) = policy.sample_rate {
                args.extend(["-ar".to_string(), sr.to_string()]);
            }
        }

        for extra in &policy.extra_args {
            if !extra.trim().is_empty() {
                args.push(extra.clone());
            }
        }
    }

    args.push(output.to_string_lossy().to_string());

    let preview = format!("ffmpeg {}", shell_join(&args));
    Ok(BuiltCommand {
        binary: "ffmpeg".to_string(),
        args,
        preview,
        uses_gpu: false,
    })
}

/// Build a HandBrakeCLI command with optional materialized JSON preset file and command mode support
/// (Structured, PresetOnly without overrides, or CustomArgs without generated defaults).
pub fn build_handbrake_command_with_preset_file(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
    caps: &NodeCapabilities,
    preset_file: Option<&Path>,
) -> Result<BuiltCommand> {
    let mut args = vec![
        "--json".to_string(),
        "-i".to_string(),
        input.to_string_lossy().to_string(),
        "-o".to_string(),
        output.to_string_lossy().to_string(),
    ];

    if let Some(pf) = preset_file {
        args.extend([
            "--preset-import-file".to_string(),
            pf.to_string_lossy().to_string(),
        ]);
    }

    let container = profile.target_container.trim().trim_start_matches('.');
    let extra_has_format = profile
        .extra_args
        .iter()
        .any(|a| matches!(a.trim(), "-f" | "--format"));

    let append_container_flag = |out: &mut Vec<String>| {
        if extra_has_format {
            return;
        }
        if container.eq_ignore_ascii_case("mkv") {
            out.extend(["-f".to_string(), "av_mkv".to_string()]);
        } else if container.eq_ignore_ascii_case("mp4") || container.eq_ignore_ascii_case("m4v") {
            out.extend(["-f".to_string(), "av_mp4".to_string()]);
        } else if container.eq_ignore_ascii_case("webm") {
            out.extend(["-f".to_string(), "av_webm".to_string()]);
        }
    };

    let uses_gpu = match profile.command_mode {
        BasicCommandMode::PresetOnly => {
            let preset_name = profile.effective_handbrake_preset_name().ok_or_else(|| {
                anyhow!("HandBrake preset_only mode requires a preset name or imported preset JSON")
            })?;
            args.extend(["--preset".to_string(), preset_name]);
            append_container_flag(&mut args);
            for extra in &profile.extra_args {
                if !extra.trim().is_empty() {
                    args.push(extra.clone());
                }
            }
            custom_args_require_gpu(profile)
        }
        BasicCommandMode::CustomArgs => {
            for extra in &profile.extra_args {
                if !extra.trim().is_empty() {
                    args.push(extra.clone());
                }
            }
            custom_args_require_gpu(profile)
        }
        BasicCommandMode::Structured => {
            let (encoder, enc_gpu) =
                resolve_handbrake_video_encoder(&profile.target_codec, profile.hw_accel, caps)?;

            if let Some(preset) = profile.effective_handbrake_preset_name() {
                args.extend(["--preset".to_string(), preset]);
            }

            args.extend([
                "-e".to_string(),
                encoder,
                "-q".to_string(),
                profile.quality.to_string(),
            ]);

            append_container_flag(&mut args);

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

            enc_gpu || custom_args_require_gpu(profile)
        }
    };

    let preview = format!("HandBrakeCLI {}", shell_join(&args));
    Ok(BuiltCommand {
        binary: "HandBrakeCLI".to_string(),
        args,
        preview,
        uses_gpu,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use helm_core::{
        AudioTranscodePolicy, BasicCommandMode, HwAccelPreference, MediaEngine, NodeCapabilities,
        TranscodeProfile,
    };
    use tempfile::tempdir;
    use tokio::process::Command;

    use super::*;
    use crate::{
        build_ffmpeg_command_with_tracks, parse_track_inventory, probe_file, profile_uses_gpu,
        verify_output_file,
    };

    #[test]
    fn handbrake_preset_only_omits_generated_overrides_and_includes_json_import() {
        let caps = NodeCapabilities::default();
        let profile = TranscodeProfile {
            engine: MediaEngine::Handbrake,
            command_mode: BasicCommandMode::PresetOnly,
            handbrake_preset: None,
            handbrake_preset_json: Some(
                r#"{"PresetList":[{"PresetName":"Archive 1080p","VideoEncoder":"x265"}]}"#
                    .to_string(),
            ),
            target_container: "mkv".to_string(),
            ..Default::default()
        };

        let built = build_handbrake_command_with_preset_file(
            Path::new("/in.mkv"),
            Path::new("/out.mkv"),
            &profile,
            &caps,
            Some(Path::new("/cache/preset.json")),
        )
        .unwrap();

        assert!(built.args.contains(&"--preset-import-file".to_string()));
        assert!(built.args.contains(&"/cache/preset.json".to_string()));
        assert!(built.args.contains(&"--preset".to_string()));
        assert!(built.args.contains(&"Archive 1080p".to_string()));
        assert!(!built.args.contains(&"-e".to_string()));
        assert!(!built.args.contains(&"-q".to_string()));
        assert!(!built.args.contains(&"-E".to_string()));
        assert!(!built.args.contains(&"--all-audio".to_string()));
        assert!(!built.uses_gpu);
    }

    #[test]
    fn handbrake_custom_args_avoids_duplicate_defaults_and_detects_gpu() {
        let caps = NodeCapabilities::default();
        let profile = TranscodeProfile {
            engine: MediaEngine::Handbrake,
            command_mode: BasicCommandMode::CustomArgs,
            hw_accel: HwAccelPreference::Cpu,
            extra_args: vec![
                "-Z".to_string(),
                "Fast 1080p30".to_string(),
                "-e".to_string(),
                "nvenc_h265".to_string(),
                "-a".to_string(),
                "1".to_string(),
            ],
            ..Default::default()
        };

        let built = build_handbrake_command_with_preset_file(
            Path::new("/in.mkv"),
            Path::new("/out.mkv"),
            &profile,
            &caps,
            None,
        )
        .unwrap();

        assert_eq!(built.args.iter().filter(|a| *a == "-e").count(), 1);
        assert!(!built.args.contains(&"--all-audio".to_string()));
        assert!(built.uses_gpu);
        assert!(profile_uses_gpu(&profile, &caps));
    }

    #[test]
    fn ffmpeg_input_args_precede_input_and_custom_args_mode_has_no_generated_codec_flags() {
        let caps = NodeCapabilities::default();
        let profile = TranscodeProfile {
            engine: MediaEngine::Ffmpeg,
            command_mode: BasicCommandMode::CustomArgs,
            hw_accel: HwAccelPreference::Cpu,
            input_args: vec!["-threads".to_string(), "2".to_string()],
            extra_args: vec![
                "-c:v".to_string(),
                "libx265".to_string(),
                "-crf".to_string(),
                "28".to_string(),
                "-c:a".to_string(),
                "copy".to_string(),
            ],
            ..Default::default()
        };

        let (built, _) = build_ffmpeg_command_with_tracks(
            Path::new("/in.mp4"),
            Path::new("/out.mkv"),
            &profile,
            &caps,
            None,
            None,
        );

        let threads_idx = built.args.iter().position(|a| a == "-threads").unwrap();
        let input_idx = built.args.iter().position(|a| a == "-i").unwrap();
        let cv_idx = built.args.iter().position(|a| a == "-c:v").unwrap();
        assert!(
            threads_idx < input_idx,
            "input_args must appear before -i: {:?}",
            built.args
        );
        assert!(
            cv_idx > input_idx,
            "extra_args must appear after -i: {:?}",
            built.args
        );
        assert!(!built.args.contains(&"-map".to_string()));
        assert!(!built.uses_gpu);
    }

    #[tokio::test]
    async fn real_ffmpeg_transcodes_audio_only_and_custom_container_and_pre_input_args() {
        let dir = tempdir().unwrap();
        let src_wav = dir.path().join("tone.wav");
        let out_ogg = dir.path().join("tone.ogg");

        // Synthesize a 2-second stereo audio-only WAV fixture
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-ac",
                "2",
                src_wav.to_str().unwrap(),
            ])
            .output()
            .await
            .expect("ffmpeg must be installed for fixture generation");
        assert!(gen.status.success(), "ffmpeg wav fixture failed: {:?}", gen);

        let policy = AudioTranscodePolicy {
            enabled: true,
            target_codec: "opus".to_string(),
            target_container: "ogg".to_string(),
            bitrate: Some("96k".to_string()),
            channels: Some(2),
            sample_rate: Some(48_000),
            skip_if_already_target_codec: true,
            custom_args_only: false,
            input_args: vec!["-threads".to_string(), "1".to_string()],
            extra_args: vec!["-metadata".to_string(), "artist=HelmTest".to_string()],
        };
        let built = build_ffmpeg_audio_command(&src_wav, &out_ogg, &policy).unwrap();
        let threads_idx = built.args.iter().position(|a| a == "-threads").unwrap();
        let input_idx = built.args.iter().position(|a| a == "-i").unwrap();
        assert!(threads_idx < input_idx);

        let run = Command::new(&built.binary)
            .args(&built.args)
            .output()
            .await
            .unwrap();
        assert!(
            run.status.success(),
            "audio encode failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );

        let mut verify_prof = TranscodeProfile::default();
        verify_prof.target_container = "ogg".to_string();
        verify_prof.reject_if_larger = false;
        let verified = verify_output_file(&out_ogg, 0, Some(2.0), &verify_prof)
            .await
            .unwrap();
        assert!(verified.probe.video_codec.is_none());
        assert_eq!(verified.probe.audio_codecs, vec!["opus".to_string()]);

        // Also test audio-only input through ordinary structured build_ffmpeg_command_with_tracks
        let out_m4a = dir.path().join("tone_ordinary.m4a");
        let src_probe = probe_file(&src_wav).await.unwrap();
        let inv = parse_track_inventory(&src_probe.raw_json);
        let ordinary_prof = TranscodeProfile {
            engine: MediaEngine::Ffmpeg,
            target_codec: "hevc".to_string(),
            target_container: "m4a".to_string(),
            audio_mode: "aac_stereo".to_string(),
            reject_if_larger: false,
            ..Default::default()
        };
        let (ord_cmd, _) = build_ffmpeg_command_with_tracks(
            &src_wav,
            &out_m4a,
            &ordinary_prof,
            &NodeCapabilities::default(),
            Some(&inv),
            None,
        );
        assert!(!ord_cmd.args.contains(&"0:V".to_string()));
        let ord_run = Command::new(&ord_cmd.binary)
            .args(&ord_cmd.args)
            .output()
            .await
            .unwrap();
        assert!(
            ord_run.status.success(),
            "ordinary audio-only encode failed: {}",
            String::from_utf8_lossy(&ord_run.stderr)
        );
        let ord_verified = verify_output_file(&out_m4a, 0, Some(2.0), &ordinary_prof)
            .await
            .unwrap();
        assert!(ord_verified.probe.video_codec.is_none());
        assert_eq!(ord_verified.probe.audio_codecs, vec!["aac".to_string()]);

        // Also test custom video container (.ts) + pre-input & output args
        let src_mp4 = dir.path().join("clip.mp4");
        let out_ts = dir.path().join("clip.ts");
        let gen_vid = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=320x240:rate=24",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                src_mp4.to_str().unwrap(),
            ])
            .output()
            .await
            .unwrap();
        assert!(gen_vid.status.success());

        let ts_prof = TranscodeProfile {
            engine: MediaEngine::Ffmpeg,
            target_codec: "h264".to_string(),
            target_container: "ts".to_string(),
            hw_accel: HwAccelPreference::Cpu,
            quality: 28,
            preset: "ultrafast".to_string(),
            audio_mode: "copy".to_string(),
            reject_if_larger: false,
            input_args: vec!["-threads".to_string(), "1".to_string()],
            extra_args: vec!["-metadata".to_string(), "comment=custom_ts".to_string()],
            ..Default::default()
        };
        let (ts_cmd, _) = build_ffmpeg_command_with_tracks(
            &src_mp4,
            &out_ts,
            &ts_prof,
            &NodeCapabilities::default(),
            None,
            None,
        );
        let ts_run = Command::new(&ts_cmd.binary)
            .args(&ts_cmd.args)
            .output()
            .await
            .unwrap();
        assert!(
            ts_run.status.success(),
            "ts encode failed: {}",
            String::from_utf8_lossy(&ts_run.stderr)
        );
        let ts_verified = verify_output_file(&out_ts, 0, Some(1.0), &ts_prof)
            .await
            .unwrap();
        assert_eq!(ts_verified.probe.video_codec.as_deref(), Some("h264"));
    }

    #[tokio::test]
    async fn real_ffmpeg_preserves_original_container_for_mkv_and_mp4_and_writes_output_metadata() {
        let dir = tempdir().unwrap();
        let src_mkv = dir.path().join("sample.mkv");
        let src_mp4 = dir.path().join("sample.mp4");

        for dst in [&src_mkv, &src_mp4] {
            let gen = Command::new("ffmpeg")
                .args([
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=duration=1:size=320x240:rate=24",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=1",
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                    "-c:a",
                    "aac",
                    dst.to_str().unwrap(),
                ])
                .output()
                .await
                .unwrap();
            assert!(gen.status.success());
        }

        let base_profile = TranscodeProfile {
            engine: MediaEngine::Ffmpeg,
            target_codec: "hevc".to_string(),
            target_container: "original".to_string(),
            hw_accel: HwAccelPreference::Cpu,
            quality: 30,
            preset: "ultrafast".to_string(),
            audio_mode: "copy".to_string(),
            reject_if_larger: false,
            input_args: vec!["-threads".to_string(), "1".to_string()],
            extra_args: vec![
                "-metadata".to_string(),
                "comment=helm-tag-check".to_string(),
            ],
            ..Default::default()
        };

        for (src, expected_ext) in [(&src_mkv, "mkv"), (&src_mp4, "mp4")] {
            let resolved_ext = base_profile.resolve_target_container(expected_ext);
            assert_eq!(resolved_ext, expected_ext);
            let out = dir.path().join(format!("out.{resolved_ext}"));
            let mut eff = base_profile.clone();
            eff.target_container = resolved_ext.clone();

            let (built, _) = build_ffmpeg_command_with_tracks(
                src,
                &out,
                &eff,
                &NodeCapabilities::default(),
                None,
                None,
            );
            let run = Command::new(&built.binary)
                .args(&built.args)
                .output()
                .await
                .unwrap();
            assert!(
                run.status.success(),
                "encode to {resolved_ext} failed: {}",
                String::from_utf8_lossy(&run.stderr)
            );
            let verified = verify_output_file(&out, 0, Some(1.0), &eff).await.unwrap();
            assert_eq!(verified.probe.video_codec.as_deref(), Some("hevc"));
            let tags = &verified.probe.raw_json["format"]["tags"];
            let comment = tags
                .get("comment")
                .or_else(|| tags.get("COMMENT"))
                .and_then(|v| v.as_str());
            assert_eq!(comment, Some("helm-tag-check"));
        }
    }
}
