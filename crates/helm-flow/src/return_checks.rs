//! Independently replay permitted track changes against the server's source probe.
//! The worker validates the exact executed path. The server has the dispatched
//! graph, but cannot know which condition branches the worker took.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use anyhow::{ensure, Result};
use helm_core::{FlowGraph, FlowNode};
use helm_media::{
    parse_language_list, parse_track_inventory, resolve_track_mapping, MediaProbeSummary,
    TrackInventory, TrackProcessingPlan,
};

use crate::engine::{
    cfg_bool, cfg_str, loudnorm_fallback, parse_audio_track_filter_node,
    parse_metadata_cleanup_node, parse_subtitle_track_filter_node,
};

#[derive(Debug, Clone)]
pub struct ReturnChecks {
    graph: Arc<FlowGraph>,
    children: HashMap<String, Arc<Self>>,
}

// Missing edges are meaningful: an unconnected condition output completes
// the graph, while an unhandled operation error fails it. Use the same ports
// as Flow validation so multi-output conditions need no separate allowlist.
static PORTS: LazyLock<HashMap<String, Vec<String>>> = LazyLock::new(|| {
    crate::builtin_blocks()
        .into_iter()
        .map(|block| {
            (
                block.block_type,
                block.outputs.into_iter().map(|port| port.id).collect(),
            )
        })
        .collect()
});

#[derive(Default)]
struct Outcomes {
    completed: HashSet<Layout>,
    skipped: bool,
    failed: bool,
}

fn fails_when_unconnected(kind: &str, port: &str) -> bool {
    matches!(
        (kind, port),
        (_, "error")
            | ("health_check", "corrupted")
            | ("external_plugin", "fail")
            | ("retry_sub_flow", "exhausted")
    )
}

// Only the most recent setting of each kind since ffmpeg_begin applies.
// Use node IDs so equivalent pending plans at branch joins can be deduplicated.
#[derive(Clone, Copy, Default, Hash, PartialEq, Eq)]
struct Builder<'a> {
    audio: Option<&'a str>,
    subtitles: Option<&'a str>,
    metadata: Option<&'a str>,
    audio_mode: Option<&'a str>,
    loudnorm: Option<&'static str>,
    strip_subtitles: bool,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Layout {
    tracks: Arc<TrackInventory>,
    chapters_removed: bool,
    edited_headers: bool,
    modified: bool,
    pending_commit: bool,
}

impl Layout {
    fn encoded(&self, plan: &TrackProcessingPlan, mode: &str, strip_subtitles: bool) -> Self {
        // A container choice alone never authorizes implicit bitmap removal.
        let mapping = resolve_track_mapping(&self.tracks, plan, "mkv", strip_subtitles);
        let tracks = mapping.output_inventory(&self.tracks, plan, mode);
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
    ) -> Result<Outcomes> {
        let nodes: HashMap<_, _> = self
            .graph
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n))
            .collect();
        let edges: HashMap<_, _> = self
            .graph
            .edges
            .iter()
            .map(|edge| {
                (
                    (edge.source.as_str(), edge.source_handle.as_str()),
                    edge.target.as_str(),
                )
            })
            .collect();
        let mut results = Outcomes::default();
        let Some(entry) = self
            .graph
            .nodes
            .iter()
            .find(|n| n.block_type == "input_file")
        else {
            results.completed.insert(initial.clone());
            return Ok(results);
        };
        let handler = self
            .graph
            .nodes
            .iter()
            .find(|n| n.block_type == "on_flow_error");
        let mut start = initial.clone();
        start.pending_commit = false;
        let mut work = vec![(entry.id.as_str(), Builder::default(), start, false)];
        let mut seen = HashSet::new();
        while let Some((id, mut builder, layout, recovering)) = work.pop() {
            if !seen.insert((id, builder, layout.clone(), recovering)) {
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
            let mut skipped = true;
            let mut failed = true;
            match kind {
                "ffmpeg_begin" => builder = Builder::default(),
                "ffmpeg_audio_tracks" => builder.audio = Some(id),
                "ffmpeg_subtitle_tracks" => builder.subtitles = Some(id),
                "ffmpeg_metadata" => builder.metadata = Some(id),
                "ffmpeg_audio" => builder.audio_mode = Some(cfg_str(node, "audioMode", "copy")),
                "ffmpeg_loudnorm" => {
                    builder.loudnorm =
                        (!layout.tracks.audio.is_empty()).then(|| loudnorm_fallback(node));
                }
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
                    let mode = builder
                        .audio_mode
                        .filter(|m| !m.eq_ignore_ascii_case("copy"))
                        .or(builder.loudnorm)
                        .unwrap_or("copy");
                    next[0] = layout.encoded(&plan, mode, builder.strip_subtitles);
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
                    if cfg_bool(node, "deleteChapters", false) {
                        next[0].chapters_removed = true;
                    }
                    next[0].modified = true;
                }
                "reset_working_file" => {
                    builder = Builder::default();
                    let mut reset_layout = original.clone();
                    reset_layout.pending_commit = layout.pending_commit;
                    next[0] = reset_layout;
                }
                "repeat_until_stable" => {
                    next.clear();
                    skipped = false;
                    if let Some(child) = self.children.get(cfg_str(node, "flowId", "").trim()) {
                        let max_cycles = crate::engine::cfg_f64(node, "maxCycles", 4.0)
                            .clamp(1.0, 10.0) as usize;
                        let propagate = cfg_bool(node, "propagateCommit", false);
                        let mut frontier: HashSet<Layout> = HashSet::new();
                        let mut reachable: HashSet<Layout> = HashSet::new();
                        frontier.insert(layout.clone());
                        reachable.insert(layout.clone());
                        let mut any_failed = false;

                        for _ in 0..max_cycles {
                            let mut next_frontier: HashSet<Layout> = HashSet::new();
                            for state in &frontier {
                                let outcomes = child.layouts(original, state, false, budget)?;
                                any_failed |= outcomes.failed;
                                for mut output in outcomes.completed {
                                    let commit = state.pending_commit
                                        || (output.pending_commit && propagate);
                                    output.pending_commit = commit;
                                    if reachable.insert(output.clone()) {
                                        next_frontier.insert(output);
                                    }
                                }
                            }
                            if next_frontier.is_empty() {
                                break;
                            }
                            frontier = next_frontier;
                        }
                        failed = any_failed;
                        next.extend(reachable);
                    }
                }
                "sub_flow" | "retry_sub_flow" => {
                    next.clear();
                    skipped = false;
                    if let Some(child) = self.children.get(cfg_str(node, "flowId", "").trim()) {
                        let reset = kind == "sub_flow"
                            && cfg_str(node, "inputSource", "working") == "original";
                        let input = if reset { original } else { &layout };
                        let outcomes = child.layouts(original, input, false, budget)?;
                        let retry_skip =
                            kind == "retry_sub_flow" && cfg_bool(node, "retryOnSkip", false);
                        skipped = outcomes.skipped && !retry_skip;
                        failed = outcomes.failed || (outcomes.skipped && retry_skip);
                        for mut output in outcomes.completed {
                            let commit = layout.pending_commit
                                || (output.pending_commit
                                    && cfg_bool(node, "propagateCommit", false));
                            if reset && !output.modified {
                                output = layout.clone();
                            }
                            output.pending_commit = commit;
                            next.push(output);
                        }
                    }
                }
                "require_node_tag" if root => {
                    results.completed.insert(layout.clone());
                }
                "replace_original" | "stage_for_approval" => next[0].pending_commit = true,
                "stop_skip" => {
                    if layout.pending_commit {
                        results.completed.insert(layout);
                    } else {
                        results.skipped = true;
                    }
                    continue;
                }
                _ => {}
            }

            let ports = PORTS
                .get(kind)
                .ok_or_else(|| anyhow::anyhow!("Unknown Flow block '{kind}'"))?;
            let mut unhandled = kind == "fail_flow";
            for port in ports {
                let port = port.as_str();
                let failure = fails_when_unconnected(kind, port);
                if (failure && !failed) || (port == "skipped" && !skipped) {
                    continue;
                }
                let target = edges.get(&(id, port)).copied();
                if failure && target.is_none() {
                    unhandled = true;
                    continue;
                }
                let mut route = |candidate: &Layout| {
                    if let Some(target) = target {
                        work.push((target, builder, candidate.clone(), recovering));
                    } else if !root || candidate.pending_commit {
                        results.completed.insert(candidate.clone());
                    }
                };
                if failure || matches!(port, "skipped" | "exhausted") {
                    route(&layout);
                    // A step-down may have no usable candidate even with keepBest.
                    if !(kind == "ffmpeg_quality_stepdown"
                        && port == "exhausted"
                        && cfg_bool(node, "keepBestOnExhaust", false))
                    {
                        continue;
                    }
                }
                for candidate in &next {
                    route(candidate);
                }
            }
            if unhandled {
                // execute_flow_with_context invokes the root handler once. The
                // failed operation never installed its candidate working file.
                if let Some(handler) = handler.filter(|_| root && !recovering) {
                    let mut input = if cfg_bool(handler, "resetWorkingFile", true) {
                        original.clone()
                    } else {
                        layout
                    };
                    input.pending_commit = false;
                    work.push((handler.id.as_str(), Builder::default(), input, true));
                } else {
                    results.failed = true;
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
            pending_commit: false,
        };
        let actual = parse_track_inventory(&output.raw_json);
        let mkv = container.eq_ignore_ascii_case("mkv");
        // Bound work across branch combinations and nested sub-flows, including
        // malformed snapshots. Never fall back to accepting unchecked output.
        let mut budget = 16_384;
        let candidates = self.layouts(&initial, &initial, true, &mut budget)?;
        let matches = candidates
            .completed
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
    fn title_cleanup_reclassifies_tracks_but_preserves_actual_dispositions() {
        let input = probe(json!([
            {"index":0,"codec_type":"audio","tags":{"language":"eng","title":"Commentary"}},
            {"index":1,"codec_type":"audio","tags":{"language":"eng"},"disposition":{"comment":1}},
            {"index":2,"codec_type":"audio","tags":{"language":"jpn"}},
            {"index":3,"codec_type":"subtitle","tags":{"language":"eng","title":"SDH"}},
            {"index":4,"codec_type":"subtitle","tags":{"language":"eng"},"disposition":{"hearing_impaired":1}},
            {"index":5,"codec_type":"subtitle","tags":{"language":"jpn"}}
        ]));
        let flow = graph(&[
            ("input_file", json!({})),
            (
                "ffmpeg_metadata",
                json!({"stripAudioTitles":true,"stripSubtitleTitles":true}),
            ),
            ("ffmpeg_execute", json!({})),
            ("ffmpeg_begin", json!({})),
            (
                "ffmpeg_audio_tracks",
                json!({"keepLanguages":"","removeCommentary":true,"setDefaultFirst":false}),
            ),
            (
                "ffmpeg_subtitle_tracks",
                json!({"keepLanguages":"","removeSdh":true}),
            ),
            ("ffmpeg_execute", json!({})),
            ("stage_for_approval", json!({})),
        ]);
        let expected = probe(json!([
            {"codec_type":"audio","tags":{"language":"eng"}},
            {"codec_type":"audio","tags":{"language":"jpn"}},
            {"codec_type":"subtitle","tags":{"language":"eng"}},
            {"codec_type":"subtitle","tags":{"language":"jpn"}}
        ]));
        let checks = ReturnChecks::new(&flow);
        checks.verify(&input, &expected, "mkv", false).unwrap();
        assert!(checks.verify(&input, &input, "mkv", false).is_err());
    }

    #[test]
    fn loudnorm_changes_the_codec_seen_by_later_filters() {
        let input =
            probe(json!([{"codec_type":"audio","codec_name":"ac3","tags":{"language":"eng"}}]));
        let mut flow = graph(&[
            ("input_file", json!({})),
            ("ffmpeg_loudnorm", json!({"fallbackAudioMode":"opus"})),
            ("ffmpeg_execute", json!({})),
            ("ffmpeg_begin", json!({})),
            (
                "ffmpeg_audio_tracks",
                json!({"removeCodecs":"opus","fallbackKeepOriginal":false,"setDefaultFirst":false}),
            ),
            ("ffmpeg_execute", json!({})),
            ("stage_for_approval", json!({})),
        ]);
        let empty = probe(json!([]));
        ReturnChecks::new(&flow)
            .verify(&input, &empty, "mkv", false)
            .unwrap();
        flow.nodes[1].config.clear();
        assert!(ReturnChecks::new(&flow)
            .verify(&input, &empty, "mkv", false)
            .is_err());
    }

    #[test]
    fn unconnected_condition_output_completes_the_child_with_its_working_file() {
        let input = probe(json!([
            {"codec_type":"audio","tags":{"language":"eng"}},
            {"codec_type":"audio","tags":{"language":"jpn"}}
        ]));
        let mut child = graph(&[
            ("input_file", json!({})),
            (
                "ffmpeg_audio_tracks",
                json!({"keepLanguages":"eng","setDefaultFirst":false}),
            ),
            ("ffmpeg_execute", json!({})),
            ("check_variable", json!({"key":"skip"})),
            ("stop_skip", json!({})),
        ]);
        child.edges[3].source_handle = "true".into();
        let parent = graph(&[
            ("input_file", json!({})),
            ("sub_flow", json!({"flowId":"child"})),
            ("stage_for_approval", json!({})),
        ]);
        let mut checks = ReturnChecks::new(&parent);
        checks.add_child("child", ReturnChecks::new(&child));
        let english = probe(json!([input.raw_json["streams"][0]]));
        checks.verify(&input, &english, "mkv", false).unwrap();
        let mut other = child.edges[3].clone();
        other.id = "other".into();
        other.source_handle = "false".into();
        child.edges.push(other);
        checks.add_child("child", ReturnChecks::new(&child));
        assert!(checks.verify(&input, &english, "mkv", false).is_err());
    }

    #[test]
    fn recovery_restarts_with_the_selected_file_and_a_fresh_builder() {
        let input = probe(json!([
            {"codec_type":"audio","tags":{"language":"eng"}},
            {"codec_type":"audio","tags":{"language":"jpn"}}
        ]));
        let mut flow = graph(&[
            ("input_file", json!({})),
            (
                "ffmpeg_audio_tracks",
                json!({"keepLanguages":"eng","setDefaultFirst":false}),
            ),
            ("ffmpeg_execute", json!({})),
            ("fail_flow", json!({})),
            ("on_flow_error", json!({"resetWorkingFile":false})),
            ("ffmpeg_execute", json!({})),
            ("stage_for_approval", json!({})),
        ]);
        flow.edges.remove(3);
        let english = probe(json!([input.raw_json["streams"][0]]));
        ReturnChecks::new(&flow)
            .verify(&input, &english, "mkv", false)
            .unwrap();
        flow.nodes[4].config.clear();
        let checks = ReturnChecks::new(&flow);
        checks.verify(&input, &input, "mkv", false).unwrap();
        assert!(checks.verify(&input, &english, "mkv", false).is_err());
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
