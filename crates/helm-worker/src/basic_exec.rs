use std::path::{Path, PathBuf};

use anyhow::Result;
use helm_core::{
    evaluate_basic_policy, BasicMediaInput, BasicPolicyDecision, MediaEngine, MediaFile,
    NodeCapabilities, TranscodeProfile,
};
use helm_media::{
    build_ffmpeg_audio_command, build_handbrake_command_with_preset_file, probe_file, BuiltCommand,
    MediaProbeSummary, OutputPlan, TrackProcessingPlan, VerifiedOutput,
};
use tokio::fs;

/// Guard for a temporary HandBrake JSON preset file materialized in the worker cache directory.
#[derive(Debug)]
pub struct TempPresetFile {
    path: Option<PathBuf>,
}

impl TempPresetFile {
    pub fn none() -> Self {
        Self { path: None }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub async fn cleanup(mut self) {
        if let Some(p) = self.path.take() {
            let _ = fs::remove_file(p).await;
        }
    }
}

impl Drop for TempPresetFile {
    fn drop(&mut self) {
        if let Some(p) = self.path.take() {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub async fn materialize_handbrake_preset(
    cache_dir: &Path,
    job_id: &str,
    profile: &TranscodeProfile,
) -> Result<TempPresetFile> {
    if profile.engine != MediaEngine::Handbrake {
        return Ok(TempPresetFile::none());
    }
    let Some(raw_json) = profile
        .handbrake_preset_json
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Ok(TempPresetFile::none());
    };
    fs::create_dir_all(cache_dir).await?;
    let safe_id: String = job_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    let path = cache_dir.join(format!(
        "helm-hb-preset-{safe_id}-{}.json",
        uuid::Uuid::new_v4()
    ));
    let mut file = fs::File::create_new(&path).await?;
    let guard = TempPresetFile { path: Some(path) };
    use tokio::io::AsyncWriteExt;
    file.write_all(raw_json.as_bytes()).await?;
    file.flush().await?;
    Ok(guard)
}

pub struct BasicRunPlan {
    pub engine: MediaEngine,
    pub target_container: String,
    pub cache_output: PathBuf,
    pub built: BuiltCommand,
    pub effective_profile: TranscodeProfile,
    pub use_audio_policy: bool,
    pub source_probe: MediaProbeSummary,
    pub temp_preset: TempPresetFile,
}

pub enum PreparedBasicRun {
    Skip { reason: String },
    Run(Box<BasicRunPlan>),
}

/// Evaluate basic processing eligibility rules, resolve container & standalone audio policy,
/// materialize any imported HandBrake JSON preset, and build the verified engine command.
pub async fn prepare_basic_run(
    job_id: &str,
    file: &MediaFile,
    source_path: &Path,
    cache_dir: &Path,
    profile: &TranscodeProfile,
    caps: &NodeCapabilities,
) -> Result<PreparedBasicRun> {
    let source_probe = probe_file(source_path).await?;
    // Indexed codecs and dimensions may predate a replacement or remote transfer.
    let eval_input = BasicMediaInput {
        file_name: file.file_name.clone(),
        extension: file.extension.clone(),
        size_bytes: fs::metadata(source_path).await?.len().try_into()?,
        video_codec: source_probe.video_codec.clone(),
        video_width: source_probe.video_width.and_then(|w| w.try_into().ok()),
        video_height: source_probe.video_height.and_then(|h| h.try_into().ok()),
        audio_codecs: source_probe.audio_codecs.clone(),
    };
    let decision = evaluate_basic_policy(&eval_input, profile);
    let (_is_audio_only, use_audio_policy, target_container) = match decision {
        BasicPolicyDecision::Skip { reason } => return Ok(PreparedBasicRun::Skip { reason }),
        BasicPolicyDecision::Process {
            is_audio_only,
            use_audio_policy,
            target_container,
        } => (is_audio_only, use_audio_policy, target_container),
    };

    fs::create_dir_all(cache_dir).await?;
    let ext = target_container.trim().trim_start_matches('.');
    let ext = if ext.is_empty() { "mkv" } else { ext };
    let cache_output = cache_dir.join(format!("helm-{job_id}.{ext}"));

    let mut effective_profile = profile.clone();
    effective_profile.target_container = ext.to_string();

    if use_audio_policy {
        let built = build_ffmpeg_audio_command(source_path, &cache_output, &profile.audio_policy)?;
        return Ok(PreparedBasicRun::Run(Box::new(BasicRunPlan {
            engine: MediaEngine::Ffmpeg,
            target_container: ext.to_string(),
            cache_output,
            built,
            effective_profile,
            use_audio_policy: true,
            source_probe,
            temp_preset: TempPresetFile::none(),
        })));
    }

    let tracks = TrackProcessingPlan::default();
    let output_plan = OutputPlan::new(&source_probe, &effective_profile, &tracks)?;
    let (built, temp_preset) = if effective_profile.engine == MediaEngine::Handbrake {
        let temp_preset =
            materialize_handbrake_preset(cache_dir, job_id, &effective_profile).await?;
        let built = build_handbrake_command_with_preset_file(
            source_path,
            &cache_output,
            &effective_profile,
            caps,
            temp_preset.path(),
        )?;
        (built, temp_preset)
    } else {
        let (built, _) = output_plan.command(source_path, &cache_output, caps)?;
        (built, TempPresetFile::none())
    };

    Ok(PreparedBasicRun::Run(Box::new(BasicRunPlan {
        engine: effective_profile.engine,
        target_container: ext.to_string(),
        cache_output,
        built,
        effective_profile,
        use_audio_policy: false,
        source_probe,
        temp_preset,
    })))
}

/// Verify output produced by a `BasicRunPlan` (handles both standalone audio policy and video/quick profile).
pub async fn verify_basic_run(plan: &BasicRunPlan, source_size: i64) -> Result<VerifiedOutput> {
    let tracks = TrackProcessingPlan::default();
    let output_plan = OutputPlan::new(&plan.source_probe, &plan.effective_profile, &tracks)?;
    output_plan.verify(&plan.cache_output, source_size).await
}

#[cfg(test)]
mod tests {
    use helm_core::{
        AudioTranscodePolicy, BasicCommandMode, CodecFilterMode, CodecFilterRule, FileStatus,
        HealthStatus, MediaEngine, MediaFile, NodeCapabilities, TranscodeProfile,
    };
    use tempfile::tempdir;
    use tokio::process::Command;

    use super::*;

    fn dummy_file(path: &Path, ext: &str, size_bytes: i64) -> MediaFile {
        MediaFile {
            staged_reviewed_at: None,
            id: "file-1".to_string(),
            library_id: "lib-1".to_string(),
            abs_path: path.to_string_lossy().to_string(),
            relative_path: format!("clip.{ext}"),
            file_name: format!("clip.{ext}"),
            extension: ext.to_string(),
            size_bytes,
            original_size_bytes: size_bytes,
            mtime_ms: 0,
            status: FileStatus::Queued,
            health_status: HealthStatus::Healthy,
            container: Some(ext.to_string()),
            video_codec: None,
            video_width: None,
            video_height: None,
            video_bit_depth: None,
            hdr_format: None,
            audio_codecs: Vec::new(),
            audio_languages: Vec::new(),
            max_audio_channels: None,
            has_closed_captions: false,
            subtitle_codecs: Vec::new(),
            queue_priority: 0,
            duration_secs: Some(1.0),
            bitrate_bps: None,
            probe_json: None,
            intake: None,
            staged_cache_path: None,
            staged_size_bytes: None,
            staged_source_size_bytes: None,
            staged_source_mtime_ms: None,
            staged_at: None,
            staged_quality_metrics: None,
            quarantined_path: None,
            quarantined_at: None,
            quarantine_reason: None,
            output_path: None,
            last_error: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[tokio::test]
    async fn prepare_basic_run_materializes_and_cleans_handbrake_json_preset() {
        let dir = tempdir().unwrap();
        let src = dir.path().join("clip.mp4");
        let cache = dir.path().join("cache");
        let gen = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=320x240:rate=24",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                src.to_str().unwrap(),
            ])
            .output()
            .await
            .unwrap();
        assert!(gen.status.success());

        let meta = std::fs::metadata(&src).unwrap();
        let file = dummy_file(&src, "mp4", meta.len() as i64);

        let profile = TranscodeProfile {
            engine: MediaEngine::Handbrake,
            command_mode: BasicCommandMode::PresetOnly,
            target_container: "original".to_string(),
            handbrake_preset: None,
            handbrake_preset_json: Some(
                r#"{"PresetList":[{"PresetName":"Portable Preset","VideoEncoder":"x265"}]}"#
                    .to_string(),
            ),
            ..Default::default()
        };

        let prep = prepare_basic_run(
            "job42",
            &file,
            &src,
            &cache,
            &profile,
            &NodeCapabilities::default(),
        )
        .await
        .unwrap();

        let preset_path = match prep {
            PreparedBasicRun::Run(plan) => {
                assert_eq!(plan.target_container, "mp4");
                let pf = plan.temp_preset.path().unwrap().to_path_buf();
                assert!(pf.exists(), "temp preset file must exist before cleanup");
                assert!(plan
                    .built
                    .args
                    .contains(&"--preset-import-file".to_string()));
                assert!(plan.built.args.contains(&"Portable Preset".to_string()));
                plan.temp_preset.cleanup().await;
                pf
            }
            PreparedBasicRun::Skip { reason } => panic!("unexpected skip: {reason}"),
        };
        assert!(!preset_path.exists(), "temp preset file must be cleaned up");
    }

    #[tokio::test]
    async fn prepare_basic_run_enforces_width_range_and_standalone_audio_policy() {
        let dir = tempdir().unwrap();
        let src_wide = dir.path().join("wide.mp4");
        let src_narrow = dir.path().join("narrow.mp4");
        let src_wav = dir.path().join("song.wav");
        let cache = dir.path().join("cache");

        for (path, size) in [(&src_wide, "640x360"), (&src_narrow, "480x360")] {
            let gen = Command::new("ffmpeg")
                .args([
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    &format!("testsrc=duration=1:size={size}:rate=24"),
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                    path.to_str().unwrap(),
                ])
                .output()
                .await
                .unwrap();
            assert!(gen.status.success());
        }

        let gen_wav = Command::new("ffmpeg")
            .args([
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                src_wav.to_str().unwrap(),
            ])
            .output()
            .await
            .unwrap();
        assert!(gen_wav.status.success());

        // Distinguish equal-height (360px) clips by width range [600, 700]
        let mut vid_profile = TranscodeProfile::default();
        vid_profile.filter.video_width_min = Some(600);
        vid_profile.filter.video_width_max = Some(700);
        vid_profile.skip_if_already_target_codec = false;

        let mut wide_file = dummy_file(
            &src_wide,
            "mp4",
            std::fs::metadata(&src_wide).unwrap().len() as i64,
        );
        wide_file.video_width = Some(128); // Stale index, live probe must win.
        wide_file.video_codec = Some("h264".into());
        let narrow_file = dummy_file(
            &src_narrow,
            "mp4",
            std::fs::metadata(&src_narrow).unwrap().len() as i64,
        );

        assert!(matches!(
            prepare_basic_run(
                "w1",
                &wide_file,
                &src_wide,
                &cache,
                &vid_profile,
                &NodeCapabilities::default()
            )
            .await
            .unwrap(),
            PreparedBasicRun::Run(_)
        ));
        assert!(matches!(
            prepare_basic_run(
                "w2",
                &narrow_file,
                &src_narrow,
                &cache,
                &vid_profile,
                &NodeCapabilities::default()
            )
            .await
            .unwrap(),
            PreparedBasicRun::Skip { .. }
        ));

        // Standalone audio policy with audio codec include/exclude + real encode & verify
        let mut audio_profile = TranscodeProfile::default();
        audio_profile.reject_if_larger = false;
        audio_profile.audio_policy = AudioTranscodePolicy {
            enabled: true,
            target_codec: "opus".to_string(),
            target_container: "ogg".to_string(),
            bitrate: Some("96k".to_string()),
            ..Default::default()
        };
        audio_profile.filter.audio_codecs_mode = CodecFilterMode::Include;
        audio_profile.filter.audio_codecs = vec![CodecFilterRule::new("pcm")];

        let wav_file = dummy_file(
            &src_wav,
            "wav",
            std::fs::metadata(&src_wav).unwrap().len() as i64,
        );
        let prep = prepare_basic_run(
            "a1",
            &wav_file,
            &src_wav,
            &cache,
            &audio_profile,
            &NodeCapabilities::default(),
        )
        .await
        .unwrap();

        match prep {
            PreparedBasicRun::Run(plan) => {
                assert!(plan.use_audio_policy);
                assert_eq!(plan.target_container, "ogg");
                let out = Command::new(&plan.built.binary)
                    .args(&plan.built.args)
                    .output()
                    .await
                    .unwrap();
                assert!(out.status.success());
                let verified = verify_basic_run(&plan, wav_file.size_bytes).await.unwrap();
                assert_eq!(verified.probe.audio_codecs, vec!["opus".to_string()]);
            }
            PreparedBasicRun::Skip { reason } => panic!("unexpected audio skip: {reason}"),
        }
    }
}
