//! A worker checks the exact executed plan. The server independently accepts only
//! layouts derivable from the dispatched graph, without trusting worker metadata.
use anyhow::{ensure, Result};
use helm_core::FlowNode;
use helm_media::{
    normalize_language_code, parse_language_list, parse_track_inventory, resolve_track_mapping,
    MediaProbeSummary, TrackProcessingPlan,
};

use crate::engine::{parse_audio_track_filter_node, parse_subtitle_track_filter_node};

#[derive(Debug, Default, Clone)]
pub struct ReturnChecks {
    filters: Vec<TrackProcessingPlan>,
    strip_subtitles: bool,
    strip_chapters: bool,
    edit_headers: bool,
}

impl ReturnChecks {
    pub(crate) fn include(&mut self, node: &FlowNode) {
        let enabled = |key: &str| {
            node.config
                .get(key)
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        };
        match node.block_type.as_str() {
            "ffmpeg_audio_tracks" => {
                if let Ok(audio) = parse_audio_track_filter_node(node) {
                    self.filters.push(TrackProcessingPlan {
                        audio: Some(audio),
                        ..Default::default()
                    });
                }
            }
            "ffmpeg_subtitle_tracks" => {
                if let Ok(subtitles) = parse_subtitle_track_filter_node(node) {
                    self.filters.push(TrackProcessingPlan {
                        subtitles: Some(subtitles),
                        ..Default::default()
                    });
                }
            }
            "ffmpeg_metadata" => self.strip_chapters |= enabled("stripChapters"),
            "ffmpeg_subtitles" | "handbrake_encode" | "mkvtoolnix_remux" => {
                self.strip_subtitles |= enabled("stripSubtitles");
                if node.block_type == "mkvtoolnix_remux" {
                    let languages = parse_language_list(
                        node.config
                            .get("keepLanguages")
                            .and_then(|v| v.as_str())
                            .unwrap_or(""),
                    );
                    if !languages.is_empty() {
                        self.filters.push(TrackProcessingPlan {
                            audio: Some(helm_media::AudioTrackFilterConfig {
                                keep_languages: languages.clone(),
                                fallback_keep_original: false,
                                ..Default::default()
                            }),
                            subtitles: Some(helm_media::SubtitleTrackFilterConfig {
                                keep_languages: languages,
                                keep_forced: true,
                                default_mode: helm_media::SubtitleDefaultMode::Preserve,
                                ..Default::default()
                            }),
                            ..Default::default()
                        });
                    }
                }
            }
            "mkvpropedit_edit" => self.edit_headers = true,
            _ => {}
        }
    }

    pub(crate) fn extend(&mut self, child: Self) {
        self.filters.extend(child.filters);
        self.strip_subtitles |= child.strip_subtitles;
        self.strip_chapters |= child.strip_chapters;
        self.edit_headers |= child.edit_headers;
    }

    pub fn verify(
        &self,
        input: &MediaProbeSummary,
        output: &MediaProbeSummary,
        container: &str,
        strip_attachments: bool,
    ) -> Result<()> {
        let stripped_chapters = self.strip_chapters
            && output.raw_json["chapters"]
                .as_array()
                .is_none_or(Vec::is_empty);
        helm_media::verify_preservation(input, output, strip_attachments, stripped_chapters)?;
        let before = parse_track_inventory(&input.raw_json);
        let after = parse_track_inventory(&output.raw_json);
        let mkv = container.eq_ignore_ascii_case("mkv");

        // Headers can be edited, but that never authorizes losing whole tracks.
        let mut audio_ok = false;
        let mut subs_ok = self.strip_subtitles && after.subtitles.is_empty();
        let unchanged = TrackProcessingPlan::default();
        for plan in std::iter::once(&unchanged).chain(&self.filters) {
            // Don't implicitly allow MP4 to drop bitmap subtitles.
            let expected = resolve_track_mapping(&before, plan, "mkv", false);
            audio_ok |= expected.audio_outputs.len() == after.audio.len()
                && expected
                    .audio_outputs
                    .iter()
                    .zip(&after.audio)
                    .all(|(src, dst)| {
                        self.edit_headers
                            || (normalize_language_code(
                                src.source_language.as_deref().unwrap_or("und"),
                            ) == dst.normalized_language()
                                && (!mkv || src.is_default == dst.is_default))
                    });
            subs_ok |= expected.subtitle_outputs.len() == after.subtitles.len()
                && expected
                    .subtitle_outputs
                    .iter()
                    .zip(&after.subtitles)
                    .all(|(src, dst)| {
                        let Some(original) = before
                            .subtitles
                            .iter()
                            .find(|s| s.index == src.source_stream_index)
                        else {
                            return false;
                        };
                        let forced = if plan.subtitles.is_some() && plan.audio.is_none() {
                            src.is_forced
                        } else {
                            original.forced_disposition
                        };
                        self.edit_headers
                            || (original.normalized_language() == dst.normalized_language()
                                && (!mkv
                                    || (src.is_default, forced)
                                        == (dst.is_default, dst.forced_disposition)))
                    });
            if audio_ok && subs_ok {
                break;
            }
        }
        ensure!(audio_ok, "Remote audio count, order, language or default flag does not match the dispatched Flow");
        ensure!(
            subs_ok,
            "Remote subtitle count, order, language or flags do not match the dispatched Flow"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_selection_block_does_not_authorize_arbitrary_loss_on_return() {
        let mut checks = ReturnChecks::default();
        checks.filters.push(TrackProcessingPlan {
            audio: Some(helm_media::AudioTrackFilterConfig {
                keep_languages: vec!["jpn".into()],
                ..Default::default()
            }),
            ..Default::default()
        });
        let input = MediaProbeSummary {
            raw_json: json!({"streams":[
                {"index":0,"codec_type":"video","codec_name":"h264"},
                {"index":1,"codec_type":"video","codec_name":"h264"},
                {"index":2,"codec_type":"audio","codec_name":"aac","tags":{"language":"eng"}},
                {"index":3,"codec_type":"audio","codec_name":"aac","tags":{"language":"jpn"}}
            ]}),
            ..Default::default()
        };
        let mut returned = input.clone();
        returned.raw_json["streams"]
            .as_array_mut()
            .unwrap()
            .remove(2);
        checks.verify(&input, &returned, "mkv", false).unwrap();
        for index in [1, 2] {
            let mut broken = returned.clone();
            broken.raw_json["streams"]
                .as_array_mut()
                .unwrap()
                .remove(index);
            assert!(checks.verify(&input, &broken, "mkv", false).is_err());
        }
        returned.raw_json["streams"][2]["tags"]["language"] = json!("fra");
        assert!(checks.verify(&input, &returned, "mkv", false).is_err());
    }
}
