//! Independently replay permitted track changes against the server's source probe.
//! The worker validates the exact executed path. The server has the dispatched
//! graph, but cannot know which condition branches the worker took.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{ensure, Result};
use helm_core::{FlowGraph, FlowNode};
use helm_media::{
    parse_language_list, parse_track_inventory, resolve_track_mapping, AudioTrackInfo,
    MediaProbeSummary, TrackInventory, TrackProcessingPlan,
};

use crate::engine::{
    cfg_bool, cfg_str, parse_audio_track_filter_node, parse_metadata_cleanup_node,
    parse_subtitle_track_filter_node,
};

#[derive(Debug, Clone)]
pub struct ReturnChecks {
    graph: Arc<FlowGraph>,
    children: HashMap<String, Arc<Self>>,
}

// Only the most recent setting of each kind since ffmpeg_begin applies.
// Use node IDs so equivalent pending plans at branch joins can be deduplicated.
#[derive(Clone, Copy, Default, Hash, PartialEq, Eq)]
struct Builder<'a> {
    audio: Option<&'a str>,
    subtitles: Option<&'a str>,
    metadata: Option<&'a str>,
    audio_mode: &'a str,
    strip_subtitles: bool,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Layout {
    tracks: Arc<TrackInventory>,
    chapters_removed: bool,
    edited_headers: bool,
    modified: bool,
}

impl Layout {
    fn encoded(&self, plan: &TrackProcessingPlan, mode: &str, strip_subtitles: bool) -> Self {
        // A container choice alone never authorizes implicit bitmap removal.
        let mapping = resolve_track_mapping(&self.tracks, plan, "mkv", strip_subtitles);
        let mut tracks = TrackInventory::default();
        for (i, src) in mapping.audio_outputs.iter().enumerate() {
            let (codec, channels) = src.encoded_format(mode, plan.is_active());
            tracks.audio.push(AudioTrackInfo {
                index: i,
                audio_ordinal: i,
                codec: codec.into(),
                channels,
                language: src.source_language.clone(),
                title: src.source_title.clone(),
                is_default: src.is_default,
                is_original: src.is_original,
                is_commentary: src.is_commentary,
                is_descriptive: src.is_descriptive,
                is_hearing_impaired: src.is_hearing_impaired,
                ..Default::default()
            });
        }
        for (i, src) in mapping.subtitle_outputs.iter().enumerate() {
            let mut sub = self
                .tracks
                .subtitles
                .iter()
                .find(|s| s.index == src.source_stream_index)
                .expect("mapping references the inventory it was resolved from")
                .clone();
            sub.index = tracks.audio.len() + i;
            sub.sub_ordinal = i;
            sub.is_default = src.is_default;
            if plan.subtitles.is_some() {
                sub.forced_disposition = src.is_forced;
            }
            tracks.subtitles.push(sub);
        }
        Self {
            tracks: Arc::new(tracks),
            chapters_removed: self.chapters_removed
                || plan.metadata.as_ref().is_some_and(|m| m.strip_chapters),
            modified: true,
            ..self.clone()
        }
    }

    fn remux(&self, node: &FlowNode) -> Self {
        let languages = parse_language_list(cfg_str(node, "keepLanguages", ""));
        let mut result = self.clone();
        let tracks = Arc::make_mut(&mut result.tracks);
        if !languages.is_empty() {
            tracks
                .audio
                .retain(|a| languages.contains(&a.normalized_language()));
            tracks
                .subtitles
                .retain(|s| languages.contains(&s.normalized_language()));
        }
        if cfg_bool(node, "stripSubtitles", false) {
            tracks.subtitles.clear();
        }
        result.modified = true;
        result
    }

    fn matches(&self, actual: &TrackInventory, mkv: bool) -> bool {
        let expected = &self.tracks;
        expected.audio.len() == actual.audio.len()
            && expected.subtitles.len() == actual.subtitles.len()
            && expected.audio.iter().zip(&actual.audio).all(|(a, b)| {
                self.edited_headers
                    || (a.normalized_language() == b.normalized_language()
                        && (!mkv || a.is_default == b.is_default))
            })
            && expected
                .subtitles
                .iter()
                .zip(&actual.subtitles)
                .all(|(a, b)| {
                    self.edited_headers
                        || (a.normalized_language() == b.normalized_language()
                            && (!mkv
                                || (a.is_default, a.forced_disposition)
                                    == (b.is_default, b.forced_disposition)))
                })
    }
}

impl ReturnChecks {
    pub(crate) fn new(graph: &FlowGraph) -> Self {
        Self {
            graph: Arc::new(graph.clone()),
            children: HashMap::new(),
        }
    }

    pub(crate) fn add_child(&mut self, id: &str, child: Self) {
        self.children.insert(id.into(), Arc::new(child));
    }

    fn layouts(
        &self,
        original: &Layout,
        initial: &Layout,
        root: bool,
        budget: &mut usize,
    ) -> Result<HashSet<Layout>> {
        let nodes: HashMap<_, _> = self
            .graph
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n))
            .collect();
        let mut edges: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
        for edge in &self.graph.edges {
            edges
                .entry(&edge.source)
                .or_default()
                .push((&edge.source_handle, &edge.target));
        }
        if self.graph.nodes.is_empty() {
            return Ok(HashSet::from([initial.clone()]));
        }
        let mut work = Vec::new();
        for node in &self.graph.nodes {
            if node.block_type == "input_file" || (root && node.block_type == "on_flow_error") {
                work.push((node.id.as_str(), Builder::default(), initial.clone()));
            }
        }
        let mut seen = HashSet::new();
        let mut results = HashSet::new();
        while let Some((id, mut builder, layout)) = work.pop() {
            if !seen.insert((id, builder, layout.clone())) {
                continue;
            }
            ensure!(
                *budget > 0,
                "Too many distinct Flow paths to verify returned media safely"
            );
            *budget -= 1;
            let Some(&node) = nodes.get(id) else { continue };
            let kind = node.block_type.as_str();
            let mut next = vec![layout.clone()];
            match kind {
                "ffmpeg_begin" => builder = Builder::default(),
                "ffmpeg_audio_tracks" => builder.audio = Some(id),
                "ffmpeg_subtitle_tracks" => builder.subtitles = Some(id),
                "ffmpeg_metadata" => builder.metadata = Some(id),
                "ffmpeg_audio" => builder.audio_mode = cfg_str(node, "audioMode", "copy"),
                "ffmpeg_subtitles" => {
                    builder.strip_subtitles = cfg_bool(node, "stripSubtitles", false)
                }
                "ffmpeg_execute" | "ffmpeg_quality_stepdown" => {
                    let plan = TrackProcessingPlan {
                        audio: builder
                            .audio
                            .map(|key| parse_audio_track_filter_node(nodes[key]))
                            .transpose()?,
                        subtitles: builder
                            .subtitles
                            .map(|key| parse_subtitle_track_filter_node(nodes[key]))
                            .transpose()?,
                        metadata: builder
                            .metadata
                            .map(|key| parse_metadata_cleanup_node(nodes[key])),
                    };
                    next[0] = layout.encoded(&plan, builder.audio_mode, builder.strip_subtitles);
                }
                "handbrake_encode" => {
                    next[0] = layout.encoded(
                        &TrackProcessingPlan::default(),
                        cfg_str(node, "audioMode", "copy"),
                        cfg_bool(node, "stripSubtitles", false),
                    )
                }
                "mkvtoolnix_remux" => next[0] = layout.remux(node),
                "mkvpropedit_edit" => {
                    next[0].edited_headers = true;
                    next[0].modified = true;
                }
                "sub_flow" | "retry_sub_flow" => {
                    next.clear();
                    if let Some(child) = self.children.get(cfg_str(node, "flowId", "").trim()) {
                        let reset = kind == "sub_flow"
                            && cfg_str(node, "inputSource", "working") == "original";
                        let input = if reset { original } else { &layout };
                        for child_layout in child.layouts(original, input, false, budget)? {
                            next.push(if reset && !child_layout.modified {
                                layout.clone()
                            } else {
                                child_layout
                            });
                        }
                    }
                }
                "require_node_tag" if root => {
                    results.insert(layout.clone());
                }
                "stop_skip" | "fail_flow" => continue,
                _ => {}
            }
            let outgoing = edges.get(id).map(Vec::as_slice).unwrap_or_default();
            // A successful child may finish on an unconnected success port even
            // when it has a connected error handler.
            let success_port = match kind {
                "ffmpeg_execute" | "handbrake_encode" | "mkvtoolnix_remux" | "mkvpropedit_edit" => {
                    "success"
                }
                "ffmpeg_quality_stepdown" | "retry_sub_flow" => "pass",
                "sub_flow" => "done",
                _ => "out",
            };
            let child_exit = !root
                && !outgoing.iter().any(|(port, _)| *port == success_port)
                && (outgoing.is_empty() || success_port != "out");
            let propagated = matches!(kind, "sub_flow" | "retry_sub_flow")
                && cfg_bool(node, "propagateCommit", false);
            if child_exit || propagated || matches!(kind, "stage_for_approval" | "replace_original")
            {
                results.extend(next.iter().cloned());
            }
            for &(port, target) in outgoing {
                // Failed encodes and skipped sub-flows retain their input. A step-down
                // can exhaust without producing any usable candidate, even with keepBest.
                if matches!(port, "error" | "skipped" | "exhausted" | "fail") {
                    work.push((target, builder, layout.clone()));
                    if !(port == "exhausted"
                        && kind == "ffmpeg_quality_stepdown"
                        && cfg_bool(node, "keepBestOnExhaust", false))
                    {
                        continue;
                    }
                }
                for candidate in &next {
                    work.push((target, builder, candidate.clone()));
                }
            }
        }
        Ok(results)
    }

    pub fn verify(
        &self,
        input: &MediaProbeSummary,
        output: &MediaProbeSummary,
        container: &str,
        strip_attachments: bool,
    ) -> Result<()> {
        let has_chapters = input.raw_json["chapters"]
            .as_array()
            .is_some_and(|c| !c.is_empty());
        let removed = has_chapters
            && output.raw_json["chapters"]
                .as_array()
                .is_none_or(Vec::is_empty);
        helm_media::verify_preservation(input, output, strip_attachments, removed)?;
        let initial = Layout {
            tracks: Arc::new(parse_track_inventory(&input.raw_json)),
            edited_headers: false,
            chapters_removed: false,
            modified: false,
        };
        let actual = parse_track_inventory(&output.raw_json);
        let mkv = container.eq_ignore_ascii_case("mkv");
        // Bound work across branch combinations and nested sub-flows, including
        // malformed snapshots. Never fall back to accepting unchecked output.
        let mut budget = 16_384;
        let candidates = self.layouts(&initial, &initial, true, &mut budget)?;
        let matches = candidates
            .iter()
            .any(|c| (!has_chapters || c.chapters_removed == removed) && c.matches(&actual, mkv));
        ensure!(matches,
            "Remote audio, subtitle or chapter layout does not match a permitted path in the dispatched Flow");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn graph(blocks: &[(&str, serde_json::Value)]) -> FlowGraph {
        let mut graph = FlowGraph::default();
        for (i, (kind, cfg)) in blocks.iter().enumerate() {
            graph.nodes.push(helm_core::FlowNode {
                id: i.to_string(),
                label: kind.to_string(),
                block_type: kind.to_string(),
                position: helm_core::FlowPosition {
                    x: i as f64,
                    y: 0.0,
                },
                config: cfg.as_object().unwrap().clone(),
            });
            if i > 0 {
                let port = match blocks[i - 1].0 {
                    "ffmpeg_execute" | "mkvtoolnix_remux" => "success",
                    "ffmpeg_quality_stepdown" => "pass",
                    "sub_flow" => "done",
                    _ => "out",
                };
                graph.edges.push(helm_core::FlowEdge {
                    id: i.to_string(),
                    source: (i - 1).to_string(),
                    target: i.to_string(),
                    source_handle: port.into(),
                    target_handle: "in".into(),
                });
            }
        }
        graph
    }

    fn probe(streams: serde_json::Value) -> MediaProbeSummary {
        MediaProbeSummary {
            raw_json: json!({"streams":streams}),
            ..Default::default()
        }
    }

    #[test]
    fn chained_filters_use_the_previous_encode_and_keep_branches_separate() {
        let input = probe(json!([
            {"index":0,"codec_type":"audio","tags":{"language":"eng"}},
            {"index":1,"codec_type":"audio","tags":{"language":"eng","title":"Commentary"}},
            {"index":2,"codec_type":"audio","tags":{"language":"jpn"}}
        ]));
        let returned = probe(
            json!([{"index":0,"codec_type":"audio","tags":{"language":"eng"},"disposition":{"default":1}}]),
        );
        let mut flow = graph(&[
            ("input_file", json!({})),
            ("ffmpeg_begin", json!({})),
            (
                "ffmpeg_audio_tracks",
                json!({"keepLanguages":"","removeCommentary":true}),
            ),
            ("ffmpeg_execute", json!({})),
            ("ffmpeg_begin", json!({})),
            ("ffmpeg_audio_tracks", json!({"keepLanguages":"eng"})),
            ("ffmpeg_execute", json!({})),
            ("stage_for_approval", json!({})),
        ]);
        let checks = crate::flow_output_verification_spec(&flow).return_checks;
        checks.verify(&input, &returned, "mkv", false).unwrap();
        assert!(checks
            .verify(&input, &probe(json!([])), "mkv", false)
            .is_err());

        // The second encode is now reachable only if the first one failed.
        flow.edges[3].source_handle = "error".into();
        let mut success = flow.edges[3].clone();
        success.id = "success".into();
        success.source_handle = "success".into();
        success.target = "7".into();
        flow.edges.push(success);
        let checks = crate::flow_output_verification_spec(&flow).return_checks;
        assert!(checks.verify(&input, &returned, "mkv", false).is_err());
    }

    #[test]
    fn nested_subtitle_filters_apply_to_working_or_original_as_configured() {
        let input = probe(json!([
            {"index":0,"codec_type":"subtitle","codec_name":"ass","tags":{"language":"eng"}},
            {"index":1,"codec_type":"subtitle","codec_name":"dvd_subtitle","tags":{"language":"eng"}},
            {"index":2,"codec_type":"subtitle","codec_name":"ass","tags":{"language":"jpn"}}
        ]));
        let english = probe(json!([input.raw_json["streams"][0]]));
        let child = graph(&[
            ("input_file", json!({})),
            ("ffmpeg_begin", json!({})),
            ("ffmpeg_subtitle_tracks", json!({"keepLanguages":"eng"})),
            ("ffmpeg_quality_stepdown", json!({})),
        ]);
        let mut parent = graph(&[
            ("input_file", json!({})),
            ("ffmpeg_begin", json!({})),
            (
                "ffmpeg_subtitle_tracks",
                json!({"keepLanguages":"","removeImageSubs":true}),
            ),
            ("ffmpeg_execute", json!({})),
            ("sub_flow", json!({"flowId":"english"})),
            ("replace_original", json!({})),
        ]);
        let checks = |graph: &FlowGraph| {
            let mut checks = ReturnChecks::new(graph);
            checks.add_child("english", ReturnChecks::new(&child));
            checks
        };
        checks(&parent)
            .verify(&input, &english, "mkv", false)
            .unwrap();
        parent.nodes[4]
            .config
            .insert("inputSource".into(), json!("original"));
        assert!(checks(&parent)
            .verify(&input, &english, "mkv", false)
            .is_err());
    }

    #[test]
    fn an_overridden_filter_is_not_a_separate_encode() {
        let input = probe(json!([
            {"index":0,"codec_type":"audio","tags":{"language":"eng"}},
            {"index":1,"codec_type":"audio","tags":{"language":"jpn"}}
        ]));
        let flow = graph(&[
            ("input_file", json!({})),
            ("ffmpeg_begin", json!({})),
            (
                "ffmpeg_audio_tracks",
                json!({"keepLanguages":"eng","setDefaultFirst":false}),
            ),
            (
                "ffmpeg_audio_tracks",
                json!({"keepLanguages":"jpn","setDefaultFirst":false}),
            ),
            ("ffmpeg_execute", json!({})),
            ("stage_for_approval", json!({})),
        ]);
        let checks = crate::flow_output_verification_spec(&flow).return_checks;
        let only = |i: usize| probe(json!([input.raw_json["streams"][i]]));
        checks.verify(&input, &only(1), "mkv", false).unwrap();
        assert!(checks.verify(&input, &only(0), "mkv", false).is_err());
    }

    #[test]
    fn a_selection_block_does_not_authorize_arbitrary_loss_on_return() {
        let flow = graph(&[
            ("input_file", json!({})),
            (
                "ffmpeg_audio_tracks",
                json!({"keepLanguages":"jpn","setDefaultFirst":false}),
            ),
            ("ffmpeg_execute", json!({})),
            ("stage_for_approval", json!({})),
        ]);
        let checks = crate::flow_output_verification_spec(&flow).return_checks;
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
