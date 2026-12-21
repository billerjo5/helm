//! Derive expectations from the live input, before the encoder can change it.
//! A successful probe alone says nothing about omitted tracks or lost subtitle fonts.
use std::path::Path;

use anyhow::{anyhow, ensure, Result};
use helm_core::{
    canonical_audio_codec, BasicCommandMode, MediaEngine, NodeCapabilities, TranscodeProfile,
};
use serde_json::Value;

use crate::{
    build_ffmpeg_command_with_tracks, build_transcode_command, normalize_language_code,
    parse_track_inventory, resolve_track_mapping, tracks::stream_tag, verify_output_file,
    BuiltCommand, MediaProbeSummary, TrackInventory, TrackProcessingPlan, VerifiedOutput,
};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Attachment {
    name: String,
    mime: String,
    title: Option<String>,
    hash: String,
}

fn attachments(raw: &Value) -> Result<Vec<Attachment>> {
    let mut result = Vec::new();
    for stream in raw["streams"].as_array().into_iter().flatten() {
        let cover = stream["disposition"]["attached_pic"] == 1;
        if !cover && stream["codec_type"] != "attachment" {
            continue;
        }
        let name = stream_tag(stream, "filename").unwrap_or_default();
        let hash = stream[if cover {
            "helm_cover_hash"
        } else {
            "extradata_hash"
        }]
        .as_str()
        .and_then(|s| s.strip_prefix("SHA256:"))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            anyhow!("Cannot verify attachment '{name}': missing SHA-256 payload hash")
        })?;
        result.push(Attachment {
            name,
            mime: stream_tag(stream, "mimetype")
                .unwrap_or_default()
                .to_ascii_lowercase(),
            title: stream_tag(stream, "title"),
            hash: hash.to_owned(),
        });
    }
    // Muxers may reorder attachments. Keep duplicates significant.
    result.sort();
    Ok(result)
}

fn chapters(raw: &Value) -> usize {
    raw["chapters"].as_array().map_or(0, Vec::len)
}

/// Shared by the local pipeline and the server when a direct or relay job returns.
pub fn verify_preservation(
    input: &MediaProbeSummary,
    output: &MediaProbeSummary,
    strip_attachments: bool,
    strip_chapters: bool,
) -> Result<()> {
    let count = |probe: &MediaProbeSummary| {
        probe.raw_json["streams"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["codec_type"] == "video" && s["disposition"]["attached_pic"] != 1)
            .count()
    };
    let (videos, out_videos) = (count(input), count(output));
    ensure!(
        videos == out_videos,
        "Video count mismatch: expected {videos}, found {out_videos}"
    );
    let expected = if strip_attachments {
        vec![]
    } else {
        attachments(&input.raw_json)?
    };
    let actual = attachments(&output.raw_json)?;
    if actual != expected {
        let first = expected
            .iter()
            .zip(&actual)
            .take_while(|(a, b)| a == b)
            .count();
        let mismatch = expected.get(first).or_else(|| actual.get(first)).unwrap();
        return Err(anyhow!(
            "Attachment mismatch at '{}': expected {} attachment(s), found {}. Check filenames, MIME types, titles and payload hashes.",
            mismatch.name, expected.len(), actual.len()
        ));
    }
    let want = if strip_chapters {
        0
    } else {
        chapters(&input.raw_json)
    };
    let got = chapters(&output.raw_json);
    ensure!(
        want == got,
        "Chapter count mismatch: expected {want}, found {got}"
    );
    Ok(())
}

/// All decisions for one operation use the same input probe and filtering policy.
pub struct OutputPlan<'a> {
    input: &'a MediaProbeSummary,
    profile: &'a TranscodeProfile,
    tracks: &'a TrackProcessingPlan,
    inventory: TrackInventory,
    episode: Option<crate::episode::EpisodePlan<'a>>,
}

impl<'a> OutputPlan<'a> {
    pub fn new(
        input: &'a MediaProbeSummary,
        profile: &'a TranscodeProfile,
        tracks: &'a TrackProcessingPlan,
    ) -> Result<Self> {
        profile.validate().map_err(anyhow::Error::msg)?;
        let inventory = parse_track_inventory(&input.raw_json);
        let is_custom_or_preset = profile.command_mode != BasicCommandMode::Structured;
        let is_audio_only =
            inventory.video.iter().all(|v| v.attached_pic) && !inventory.audio.is_empty();
        if profile.engine == MediaEngine::Ffmpeg && !is_custom_or_preset {
            for (i, arg) in profile.extra_args.iter().enumerate() {
                let key = arg.split(':').next().unwrap_or_default();
                let explicit_font_map = !profile.strip_attachments
                    && arg == "-map"
                    && matches!(
                        profile.extra_args.get(i + 1).map(String::as_str),
                        Some("0:t" | "0:t?")
                    );
                if explicit_font_map
                    || arg == "-c:t" && profile.extra_args.get(i + 1).is_some_and(|v| v == "copy")
                {
                    continue;
                }
                ensure!(!matches!(key, "-map" | "-map_chapters" | "-an" | "-sn" | "-vn" | "-c" | "-codec" | "-ac" | "-acodec" | "-vcodec" | "-scodec" | "-disposition" | "-attach"),
                    "FFmpeg option '{arg}' overrides the verified track plan. Use the profile or Flow track settings instead.");
            }
        }
        if !profile.strip_attachments && !is_custom_or_preset {
            if let Some(first) = attachments(&input.raw_json)?.first() {
                ensure!(
                    profile.target_container.eq_ignore_ascii_case("mkv")
                        && profile.engine != MediaEngine::Handbrake,
                    "Cannot preserve attachment '{}' with {:?} to {}. Choose FFmpeg or MKVToolNix with MKV, or explicitly strip attachments.",
                    first.name, profile.engine, profile.target_container
                );
            }
            ensure!(
                !inventory.video.iter().any(|v| v.attached_pic)
                    || profile.engine == MediaEngine::Mkvtoolnix
                    || (is_audio_only && profile.audio_policy.enabled),
                "Source has embedded cover art. Use MKVToolNix to preserve it or explicitly strip attachments."
            );
        }
        if profile.engine == MediaEngine::Ffmpeg
            && !is_custom_or_preset
            && !is_audio_only
            && !profile.strip_subtitles
            && profile.target_container.eq_ignore_ascii_case("mp4")
        {
            // Resolve before the implicit MP4 bitmap exclusion so only explicit removals pass.
            let kept = resolve_track_mapping(&inventory, tracks, "mkv", false);
            ensure!(
                !kept.subtitle_outputs.iter().any(|s| s.is_image_based),
                "Cannot preserve bitmap subtitles in MP4. Enable Remove image/bitmap subs or choose MKV."
            );
        }
        Ok(Self {
            input,
            profile,
            tracks,
            inventory,
            episode: profile
                .bilingual_episode
                .then(|| crate::episode::EpisodePlan::new(input))
                .transpose()?,
        })
    }

    pub fn command(
        &self,
        src: &Path,
        dst: &Path,
        caps: &NodeCapabilities,
    ) -> Result<(BuiltCommand, Vec<String>)> {
        if let Some(episode) = &self.episode {
            return Ok((episode.command(src, dst)?, Vec::new()));
        }
        if self.profile.engine == MediaEngine::Ffmpeg {
            return Ok(build_ffmpeg_command_with_tracks(
                src,
                dst,
                self.profile,
                caps,
                Some(&self.inventory),
                Some(self.tracks),
            ));
        }
        Ok((
            build_transcode_command(src, dst, self.profile, caps)?,
            Vec::new(),
        ))
    }

    pub async fn verify(&self, dst: &Path, original_size: i64) -> Result<VerifiedOutput> {
        let verified =
            verify_output_file(dst, original_size, self.input.duration_secs, self.profile).await?;
        self.check_layout(&verified.probe)?;
        Ok(verified)
    }

    pub fn check_layout(&self, output: &MediaProbeSummary) -> Result<()> {
        let p = self.profile;
        let meta = self.tracks.metadata.as_ref();
        verify_preservation(
            self.input,
            output,
            p.strip_attachments,
            meta.is_some_and(|m| m.strip_chapters),
        )?;
        if let Some(episode) = &self.episode {
            return episode.verify(output);
        }
        let got = parse_track_inventory(&output.raw_json);
        let standalone_audio = p.audio_policy.enabled
            && self.inventory.video.iter().all(|v| v.attached_pic)
            && !self.inventory.audio.is_empty();
        let custom = p.command_mode != BasicCommandMode::Structured;
        if standalone_audio || custom || p.engine != MediaEngine::Ffmpeg {
            // A preset can choose codecs, but dropping tracks still needs explicit permission.
            let keep = |lang: &String| {
                standalone_audio
                    || custom
                    || p.engine != MediaEngine::Mkvtoolnix
                    || p.mkv_keep_languages.is_empty()
                    || p.mkv_keep_languages
                        .iter()
                        .any(|l| normalize_language_code(l) == *lang)
            };
            let audio = self
                .inventory
                .audio
                .iter()
                .map(|a| a.normalized_language())
                .filter(keep);
            let subs = self
                .inventory
                .subtitles
                .iter()
                .map(|s| s.normalized_language())
                .filter(|l| !p.strip_subtitles && keep(l));
            ensure!(
                audio.eq(got.audio.iter().map(|a| a.normalized_language())),
                "Audio count, language or order changed during {:?}",
                p.engine
            );
            ensure!(
                subs.eq(got.subtitles.iter().map(|s| s.normalized_language())),
                "Subtitle count, language or order changed during {:?}",
                p.engine
            );
            if standalone_audio && !p.audio_policy.custom_args_only {
                let target = canonical_audio_codec(&p.audio_policy.target_codec);
                for (src, dst) in self.inventory.audio.iter().zip(&got.audio) {
                    let expected = if target == "copy" {
                        canonical_audio_codec(&src.codec)
                    } else {
                        target.clone()
                    };
                    ensure!(
                        canonical_audio_codec(&dst.codec) == expected,
                        "Audio codec mismatch: expected {expected}, found {}",
                        dst.codec
                    );
                }
            }
            return Ok(());
        }
        let mkv = p.target_container.eq_ignore_ascii_case("mkv");
        let mapping = resolve_track_mapping(
            &self.inventory,
            self.tracks,
            &p.target_container,
            p.strip_subtitles,
        );
        let video = self
            .inventory
            .video
            .iter()
            .filter(|v| !v.attached_pic)
            .collect::<Vec<_>>();
        ensure!(
            video.len() == got.video.len(),
            "Video count mismatch: expected {}, found {}",
            video.len(),
            got.video.len()
        );
        for (i, (src, dst)) in video.iter().zip(&got.video).enumerate() {
            let codec = if i > 0 { "copy" } else { &p.target_codec };
            let expected = match codec {
                "h265" | "x265" => "hevc",
                "avc" | "x264" => "h264",
                "copy" => &src.codec,
                other => other,
            };
            ensure!(
                !dst.attached_pic && dst.codec == expected,
                "Video {i}: expected {expected}, found {}",
                dst.codec
            );
            ensure!(
                !mkv || src.is_default == dst.is_default,
                "Video {i}: default flag changed"
            );
            if codec == "copy" {
                ensure!(
                    (src.width, src.height) == (dst.width, dst.height),
                    "Video {i}: copied dimensions changed"
                );
            }
        }

        ensure!(
            mapping.audio_outputs.len() == got.audio.len(),
            "Audio count mismatch: expected {}, found {}",
            mapping.audio_outputs.len(),
            got.audio.len()
        );
        for (i, (src, dst)) in mapping.audio_outputs.iter().zip(&got.audio).enumerate() {
            let lang = normalize_language_code(src.source_language.as_deref().unwrap_or("und"));
            ensure!(
                lang == dst.normalized_language(),
                "Audio {i}: expected {lang}, found {}",
                dst.normalized_language()
            );
            ensure!(
                !mkv || src.is_default == dst.is_default,
                "Audio {i}: default flag changed"
            );
            if mkv && !meta.is_some_and(|m| m.normalize_audio_titles || m.strip_audio_titles) {
                ensure!(src.source_title == dst.title, "Audio {i}: title changed");
            }
            let (codec, channels) = src.encoded_format(&p.audio_mode, self.tracks.is_active());
            ensure!(
                dst.codec == codec && (channels == 0 || dst.channels == channels),
                "Audio {i}: expected {codec} with {channels} channels, found {} with {}",
                dst.codec,
                dst.channels
            );
        }

        ensure!(
            mapping.subtitle_outputs.len() == got.subtitles.len(),
            "Subtitle count mismatch: expected {}, found {}",
            mapping.subtitle_outputs.len(),
            got.subtitles.len()
        );
        for (i, (src, dst)) in mapping
            .subtitle_outputs
            .iter()
            .zip(&got.subtitles)
            .enumerate()
        {
            let original = self
                .inventory
                .subtitles
                .iter()
                .find(|s| s.index == src.source_stream_index)
                .ok_or_else(|| anyhow!("Unknown subtitle source {}", src.source_stream_index))?;
            ensure!(
                original.normalized_language() == dst.normalized_language(),
                "Subtitle {i}: language or order changed"
            );
            let forced = if self.tracks.subtitles.is_some() {
                src.is_forced // Track selection emits an explicit disposition.
            } else {
                original.forced_disposition
            };
            ensure!(
                !mkv || (src.is_default, forced) == (dst.is_default, dst.forced_disposition),
                "Subtitle {i}: default or forced flag changed"
            );
            if mkv && !meta.is_some_and(|m| m.strip_subtitle_titles) {
                ensure!(original.title == dst.title, "Subtitle {i}: title changed");
            }
            let convert = self
                .tracks
                .subtitles
                .as_ref()
                .map(|s| s.convert_text_to.as_str());
            let codec = match convert {
                _ if p.target_container.eq_ignore_ascii_case("mp4") => "mov_text",
                _ if src.is_image_based => &src.source_codec,
                Some("srt" | "subrip") => "subrip",
                Some("mov_text") => "mov_text",
                _ => &src.source_codec,
            };
            ensure!(
                dst.codec == codec,
                "Subtitle {i}: expected {codec}, found {}",
                dst.codec
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{probe_file, AudioTrackFilterConfig, MetadataCleanupConfig};
    use serde_json::json;
    use std::fs;
    use tokio::process::Command;

    fn copy_profile() -> TranscodeProfile {
        TranscodeProfile {
            target_codec: "copy".into(),
            reject_if_larger: false,
            ..Default::default()
        }
    }

    async fn fixture(dir: &Path) -> (std::path::PathBuf, MediaProbeSummary) {
        let path = dir.join("source.mkv");
        fs::write(
            dir.join("captions.srt"),
            "1\n00:00:00,050 --> 00:00:00,700\nExample\n",
        )
        .unwrap();
        fs::write(
            dir.join("chapters"),
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=800\ntitle=Intro\n",
        )
        .unwrap();
        // Synthetic payload avoids a dependency on a particular OS font collection.
        fs::write(dir.join("subtitle.ttf"), b"test font bytes").unwrap();
        let status = Command::new("ffmpeg")
            .current_dir(dir)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=duration=1:size=96x64:rate=10",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-i",
                "captions.srt",
                "-i",
                "chapters",
                "-map",
                "0",
                "-map",
                "0",
                "-map",
                "1",
                "-map",
                "1",
                "-map",
                "2",
                "-map_chapters",
                "3",
                "-c:v",
                "libx264",
                "-c:a",
                "aac",
                "-c:s",
                "ass",
                "-metadata:s:a:0",
                "language=eng",
                "-metadata:s:a:1",
                "language=jpn",
                "-metadata:s:s",
                "language=enm",
                "-metadata:s:s",
                "title=English Forced",
                "-disposition:a:0",
                "0",
                "-disposition:a:1",
                "0",
                "-disposition:s:0",
                "forced",
                "-attach",
                "subtitle.ttf",
                "-metadata:s:t",
                "mimetype=application/x-truetype-font",
                "source.mkv",
            ])
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let probe = probe_file(&path).await.unwrap();
        assert_eq!(attachments(&probe.raw_json).unwrap().len(), 1);
        assert_eq!(chapters(&probe.raw_json), 1);
        (path, probe)
    }

    async fn encode(plan: &OutputPlan<'_>, src: &Path, dst: &Path) -> MediaProbeSummary {
        let (cmd, _) = plan
            .command(src, dst, &NodeCapabilities::default())
            .unwrap();
        let out = Command::new(&cmd.binary)
            .args(&cmd.args)
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "{}\n{}",
            cmd.preview,
            String::from_utf8_lossy(&out.stderr)
        );
        plan.verify(dst, fs::metadata(src).unwrap().len() as i64)
            .await
            .unwrap()
            .probe
    }

    #[tokio::test]
    async fn custom_encodes_still_require_all_source_tracks_attachments_and_chapters() {
        let dir = tempfile::tempdir().unwrap();
        let (_, input) = fixture(dir.path()).await;
        let profile = TranscodeProfile {
            command_mode: BasicCommandMode::CustomArgs,
            extra_args: vec!["-c".into(), "copy".into()],
            ..copy_profile()
        };
        let tracks = TrackProcessingPlan::default();
        let plan = OutputPlan::new(&input, &profile, &tracks).unwrap();
        plan.check_layout(&input).unwrap();
        let mut missing = input.clone();
        missing.raw_json["chapters"] = json!([]);
        assert!(plan.check_layout(&missing).is_err());
        for kind in ["attachment", "audio", "subtitle", "video"] {
            let mut missing = input.clone();
            missing.raw_json["streams"]
                .as_array_mut()
                .unwrap()
                .retain(|s| s["codec_type"] != kind);
            assert!(plan.check_layout(&missing).is_err(), "missing {kind}");
        }
    }

    #[tokio::test]
    async fn default_mapping_preserves_font_and_alternate_video_and_rejects_substitution() {
        let dir = tempfile::tempdir().unwrap();
        let (path, source) = fixture(dir.path()).await;
        let original = fs::read(&path).unwrap();
        let profile = copy_profile();
        let tracks = TrackProcessingPlan::default();
        let plan = OutputPlan::new(&source, &profile, &tracks).unwrap();
        let mut output = encode(&plan, &path, &dir.path().join("full.mkv")).await;
        let inv = parse_track_inventory(&output.raw_json);
        assert_eq!(inv.video.len(), 2);
        assert!(inv.audio.iter().all(|a| !a.is_default));
        assert_eq!(inv.subtitles[0].title.as_deref(), Some("English Forced"));
        assert!(inv.subtitles[0].is_forced);
        let mut wrong = output.clone();
        wrong.raw_json["streams"][4]["disposition"]["forced"] = json!(0);
        assert!(plan
            .check_layout(&wrong)
            .unwrap_err()
            .to_string()
            .contains("forced"));
        wrong = output.clone();
        wrong.raw_json["chapters"] = json!([]);
        assert!(plan
            .check_layout(&wrong)
            .unwrap_err()
            .to_string()
            .contains("Chapter"));
        let font = output.raw_json["streams"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|s| s["codec_type"] == "attachment")
            .unwrap();
        font["extradata_hash"] = json!(format!("SHA256:{}", "0".repeat(64)));
        assert!(plan
            .check_layout(&output)
            .unwrap_err()
            .to_string()
            .contains("subtitle.ttf"));

        let stripped = TranscodeProfile {
            strip_attachments: true,
            ..profile.clone()
        };
        let missing = encode(
            &OutputPlan::new(&source, &stripped, &tracks).unwrap(),
            &path,
            &dir.path().join("stripped.mkv"),
        )
        .await;
        assert!(plan
            .check_layout(&missing)
            .unwrap_err()
            .to_string()
            .contains("subtitle.ttf"));
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[tokio::test]
    async fn filtered_primary_keeps_alternate_and_conflicting_overrides_fail_early() {
        let dir = tempfile::tempdir().unwrap();
        let (path, source) = fixture(dir.path()).await;
        let tracks = TrackProcessingPlan::default();
        let mut profile = TranscodeProfile {
            target_codec: "h264".into(),
            hw_accel: helm_core::HwAccelPreference::Cpu,
            extra_args: vec!["-vf".into(), "scale=64:48".into()],
            ..copy_profile()
        };
        let plan = OutputPlan::new(&source, &profile, &tracks).unwrap();
        let output = encode(&plan, &path, &dir.path().join("filtered.mkv")).await;
        let videos = parse_track_inventory(&output.raw_json).video;
        assert_eq!((videos[0].width, videos[1].width), (64, 96));
        for arg in ["-sn", "-c:a", "-map_chapters"] {
            profile.extra_args = vec![arg.into()];
            assert!(OutputPlan::new(&source, &profile, &tracks).is_err());
        }
    }

    #[tokio::test]
    async fn verifies_the_intended_flow_selection_and_refuses_unrequested_loss() {
        let dir = tempfile::tempdir().unwrap();
        let (path, input) = fixture(dir.path()).await;
        let tracks = TrackProcessingPlan {
            audio: Some(AudioTrackFilterConfig {
                keep_languages: vec!["jpn".into(), "eng".into()],
                reorder_by_language: true,
                set_default_first: true,
                ..Default::default()
            }),
            metadata: Some(MetadataCleanupConfig {
                strip_chapters: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let profile = TranscodeProfile {
            strip_subtitles: true,
            ..copy_profile()
        };
        let plan = OutputPlan::new(&input, &profile, &tracks).unwrap();
        let out = encode(&plan, &path, &dir.path().join("filtered.mkv")).await;
        let inv = parse_track_inventory(&out.raw_json);
        assert!(inv.subtitles.is_empty());
        assert_eq!(inv.audio[0].normalized_language(), "jpn");
        assert!(inv.audio[0].is_default);
        assert_eq!(chapters(&out.raw_json), 0);
        let mut wrong = out.clone();
        wrong.raw_json["streams"][2]["disposition"]["default"] = json!(0);
        assert!(plan
            .check_layout(&wrong)
            .unwrap_err()
            .to_string()
            .contains("default flag"));
        let mut wrong = out.clone();
        wrong.raw_json["streams"].as_array_mut().unwrap().swap(2, 3);
        assert!(plan
            .check_layout(&wrong)
            .unwrap_err()
            .to_string()
            .contains("Audio 0"));
        let mut wrong = out.clone();
        wrong.raw_json["streams"]
            .as_array_mut()
            .unwrap()
            .push(input.raw_json["streams"][4].clone());
        assert!(plan
            .check_layout(&wrong)
            .unwrap_err()
            .to_string()
            .contains("Subtitle count"));
    }

    #[test]
    fn incompatible_container_requires_explicit_removal_before_encoding() {
        let src = MediaProbeSummary {
            raw_json: json!({"streams":[
                {"index":0,"codec_type":"video","codec_name":"h264"},
                {"index":1,"codec_type":"subtitle","codec_name":"hdmv_pgs_subtitle"},
                {"index":2,"codec_type":"attachment","tags":{"filename":"a.ttf"},"extradata_hash":format!("SHA256:{}","1".repeat(64))}
            ]}),
            ..Default::default()
        };
        let tracks = TrackProcessingPlan::default();
        let mut p = TranscodeProfile {
            target_container: "mp4".into(),
            ..copy_profile()
        };
        assert!(OutputPlan::new(&src, &p, &tracks)
            .err()
            .unwrap()
            .to_string()
            .contains("a.ttf"));
        p.strip_attachments = true;
        assert!(OutputPlan::new(&src, &p, &tracks)
            .err()
            .unwrap()
            .to_string()
            .contains("Remove image/bitmap subs"));
        let remove_bitmaps = TrackProcessingPlan {
            subtitles: Some(crate::SubtitleTrackFilterConfig {
                remove_image_subs: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(OutputPlan::new(&src, &p, &remove_bitmaps).is_ok());
        p.strip_subtitles = true;
        assert!(OutputPlan::new(&src, &p, &tracks).is_ok());
    }
}
