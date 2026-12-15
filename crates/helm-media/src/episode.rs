//! Fixed Japanese/English episode recipe shared by Quick Profiles and offline batches.
use crate::{runner::shell_join, tracks::stream_tag, BuiltCommand, MediaProbeSummary};
use anyhow::{ensure, Context, Result};
use serde_json::Value;
use std::path::Path;

fn language(s: &Value) -> String {
    stream_tag(s, "language")
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn audio_title(s: &Value) -> Option<&'static str> {
    match language(s).as_str() {
        "jpn" | "ja" => Some("Japanese AAC"),
        "eng" | "en" => Some("English AAC"),
        _ => None,
    }
}

fn english_subtitle(s: &Value) -> bool {
    match language(s).as_str() {
        "eng" | "en" => true,
        "enm" => stream_tag(s, "title").is_some_and(|title| {
            title
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .any(|word| word.eq_ignore_ascii_case("English"))
        }),
        _ => false,
    }
}

fn disposition(s: &Value) -> String {
    let flags = s["disposition"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| **v == 1)
        .map(|(key, _)| key.as_str())
        .collect::<Vec<_>>();
    if flags.is_empty() {
        "0".into()
    } else {
        flags.join("+")
    }
}

pub(crate) struct EpisodePlan<'a> {
    video: &'a Value,
    audio: Vec<&'a Value>,
    default_audio: usize,
    subtitles: Vec<&'a Value>,
    attachments: Vec<&'a Value>,
}

impl<'a> EpisodePlan<'a> {
    pub fn new(probe: &'a MediaProbeSummary) -> Result<Self> {
        ensure!(
            probe
                .duration_secs
                .is_some_and(|s| s.is_finite() && s > 0.0),
            "Missing episode duration"
        );
        let streams = probe.raw_json["streams"]
            .as_array()
            .context("Missing streams")?;
        let mut video = streams.iter().filter(|s| s["codec_type"] == "video");
        let first = video.next().context("Missing episode video")?;
        ensure!(
            video.next().is_none() && first["disposition"]["attached_pic"] != 1,
            "Bilingual episodes require exactly one video without cover art"
        );
        let audio: Vec<_> = streams
            .iter()
            .filter(|s| s["codec_type"] == "audio" && audio_title(s).is_some())
            .collect();
        ensure!(!audio.is_empty(), "Expected Japanese or English audio");
        let default_audio = audio
            .iter()
            .position(|s| audio_title(s) == Some("Japanese AAC"))
            .unwrap_or(0);
        Ok(Self {
            video: first,
            audio,
            default_audio,
            subtitles: streams
                .iter()
                .filter(|s| s["codec_type"] == "subtitle" && english_subtitle(s))
                .collect(),
            attachments: streams
                .iter()
                .filter(|s| s["codec_type"] == "attachment")
                .collect(),
        })
    }

    fn audio_flags(&self, i: usize) -> &'static str {
        if self.default_audio == i {
            "default"
        } else {
            "0"
        }
    }

    pub fn command(&self, src: &Path, dst: &Path) -> Result<BuiltCommand> {
        let mut args = vec![
            "-nostdin".into(),
            "-n".into(),
            "-progress".into(),
            "pipe:1".into(),
            "-i".into(),
            src.to_str().context("Non-UTF8 source")?.into(),
        ];
        for s in std::iter::once(self.video).chain(
            self.audio
                .iter()
                .chain(&self.subtitles)
                .chain(&self.attachments)
                .copied(),
        ) {
            let index = s["index"].as_u64().context("Missing stream index")?;
            args.extend(["-map".into(), format!("0:{index}")]);
        }
        args.extend(
            [
                "-map_chapters",
                "0",
                "-c",
                "copy",
                "-c:v",
                "libx265",
                "-pix_fmt",
                "yuv420p10le",
                "-preset",
                "medium",
                "-x265-params",
                "aq-mode=3:sao=0:deblock=-1,-1:log-level=warning",
                "-crf",
                "14",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
                "-avoid_negative_ts",
                "disabled",
            ]
            .map(String::from),
        );
        for tag in [
            "BPS",
            "DURATION",
            "NUMBER_OF_FRAMES",
            "NUMBER_OF_BYTES",
            "_STATISTICS_WRITING_APP",
            "_STATISTICS_WRITING_DATE_UTC",
            "_STATISTICS_TAGS",
        ] {
            args.extend(["-metadata:s".into(), format!("{tag}=")]);
        }
        for (i, s) in self.audio.iter().enumerate() {
            args.extend([
                format!("-metadata:s:a:{i}"),
                format!("title={}", audio_title(s).unwrap()),
                format!("-disposition:a:{i}"),
                self.audio_flags(i).into(),
            ]);
        }
        for (i, s) in self.subtitles.iter().enumerate() {
            args.extend([format!("-disposition:s:{i}"), disposition(s)]);
        }
        args.push(dst.to_str().context("Non-UTF8 destination")?.into());
        Ok(BuiltCommand {
            binary: "ffmpeg".into(),
            preview: format!("ffmpeg {}", shell_join(&args)),
            args,
            uses_gpu: false,
        })
    }

    pub fn verify(&self, output: &MediaProbeSummary) -> Result<()> {
        let streams = output.raw_json["streams"]
            .as_array()
            .context("Missing output streams")?;
        ensure!(
            streams.len() == 1 + self.audio.len() + self.subtitles.len() + self.attachments.len(),
            "Episode stream count changed"
        );
        let mut iter = streams.iter();
        let v = iter.next().unwrap();
        ensure!(
            v["codec_type"] == "video"
                && v["codec_name"] == "hevc"
                && v["pix_fmt"] == "yuv420p10le"
                && v["width"] == self.video["width"]
                && v["height"] == self.video["height"],
            "Expected original dimensions and 10-bit 4:2:0 HEVC"
        );
        for (i, src) in self.audio.iter().enumerate() {
            let s = iter.next().unwrap();
            ensure!(
                s["codec_type"] == "audio"
                    && s["codec_name"] == "aac"
                    && s["channels"] == src["channels"]
                    && language(s) == language(src)
                    && stream_tag(s, "title").as_deref() == audio_title(src)
                    && disposition(s) == self.audio_flags(i),
                "Audio {i} differs from the expected track or default policy"
            );
        }
        for (i, src) in self.subtitles.iter().enumerate() {
            let s = iter.next().unwrap();
            ensure!(
                s["codec_type"] == "subtitle"
                    && s["codec_name"] == src["codec_name"]
                    && language(s) == language(src)
                    && stream_tag(s, "title") == stream_tag(src, "title")
                    && disposition(s) == disposition(src),
                "Subtitle {i} differs from the expected track or flags"
            );
        }
        for (src, s) in self.attachments.iter().zip(iter) {
            ensure!(
                s["codec_type"] == "attachment" && s["extradata_hash"] == src["extradata_hash"],
                "Episode attachment order changed"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn subtitle_policy_uses_whole_words_only_for_enm() {
        for (language, title, expected) in [
            ("en", "", true),
            ("ENG", "Signs", true),
            ("ENM", "[eNgLiSh] forced", true),
            ("enm", "NonEnglish", false),
            ("enm", "English_Signs", false),
            ("enm", "", false),
            ("jpn", "English", false),
        ] {
            assert_eq!(
                english_subtitle(&json!({"tags":{"LANGUAGE":language,"Title":title}})),
                expected
            );
        }
    }

    #[test]
    fn recipe_maps_in_source_order_and_checks_languages_titles_and_flags() -> Result<()> {
        let source = MediaProbeSummary {
            duration_secs: Some(3.0),
            raw_json: json!({"streams":[
                {"index":0,"codec_type":"video","width":128,"height":96},
                {"index":1,"codec_type":"audio","channels":2,"tags":{"language":"eng"}},
                {"index":2,"codec_type":"audio","channels":2,"tags":{"language":"fra"}},
                {"index":3,"codec_type":"audio","channels":6,"tags":{"language":"ja"}},
                {"index":4,"codec_type":"audio","channels":2,"tags":{"language":"jpn"}},
                {"index":5,"codec_type":"subtitle","codec_name":"ass","tags":{"language":"enm","title":"English [Signs]"},"disposition":{"forced":1}},
                {"index":6,"codec_type":"subtitle","codec_name":"ass","tags":{"language":"enm","title":"French"}}
            ]}),
            ..Default::default()
        };
        let plan = EpisodePlan::new(&source)?;
        let cmd = plan.command(Path::new("source.mkv"), Path::new("staged.mkv"))?;
        let opts = |k: &str| {
            cmd.args
                .windows(2)
                .filter(|w| w[0] == k)
                .map(|w| w[1].as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(opts("-map"), ["0:0", "0:1", "0:3", "0:4", "0:5"]);
        for (k, v) in [
            ("-pix_fmt", "yuv420p10le"),
            ("-c:v", "libx265"),
            ("-crf", "14"),
            ("-preset", "medium"),
            (
                "-x265-params",
                "aq-mode=3:sao=0:deblock=-1,-1:log-level=warning",
            ),
            ("-c:a", "aac"),
            ("-b:a", "192k"),
            ("-disposition:a:0", "0"),
            ("-disposition:a:1", "default"),
            ("-disposition:a:2", "0"),
            ("-disposition:s:0", "forced"),
        ] {
            assert_eq!(opts(k), [v]);
        }
        let output = MediaProbeSummary {
            raw_json: json!({"streams":[
                {"codec_type":"video","width":128,"height":96,"codec_name":"hevc","pix_fmt":"yuv420p10le"},
                {"codec_type":"audio","channels":2,"codec_name":"aac","tags":{"language":"eng","title":"English AAC"}},
                {"codec_type":"audio","channels":6,"codec_name":"aac","tags":{"language":"ja","title":"Japanese AAC"},"disposition":{"default":1}},
                {"codec_type":"audio","channels":2,"codec_name":"aac","tags":{"language":"jpn","title":"Japanese AAC"}},
                source.raw_json["streams"][5]
            ]}),
            ..Default::default()
        };
        plan.verify(&output)?;
        for (index, field, value) in [
            (0, "pix_fmt", json!("yuv420p")),
            (2, "disposition", json!({})),
            (3, "channels", json!(6)),
            (4, "disposition", json!({})),
            (4, "tags", json!({"language":"enm","title":"French"})),
        ] {
            let mut bad = output.clone();
            bad.raw_json["streams"][index][field] = value;
            assert!(plan.verify(&bad).is_err());
        }
        Ok(())
    }
}
