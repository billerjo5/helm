use std::path::Path;

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaProbeSummary {
    pub container: Option<String>,
    pub video_codec: Option<String>,
    pub video_width: Option<i64>,
    pub video_height: Option<i64>,
    pub video_bit_depth: Option<i64>,
    pub hdr_format: Option<String>,
    pub audio_codecs: Vec<String>,
    pub subtitle_codecs: Vec<String>,
    pub duration_secs: Option<f64>,
    pub bitrate_bps: Option<i64>,
    pub raw_json: serde_json::Value,
}

pub async fn probe_file(path: &Path) -> Result<MediaProbeSummary> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .await
        .with_context(|| format!("failed to spawn ffprobe for {}", path.display()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "ffprobe failed ({}) for {}: {}",
            output.status,
            path.display(),
            stderr.trim()
        ));
    }

    let raw_json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("invalid ffprobe json for {}", path.display()))?;

    parse_probe_json(raw_json)
}

pub fn parse_probe_json(raw_json: serde_json::Value) -> Result<MediaProbeSummary> {
    let format = raw_json.get("format");
    let container = format
        .and_then(|f| f.get("format_name"))
        .and_then(|v| v.as_str())
        .map(|s| s.split(',').next().unwrap_or(s).to_string());

    let duration_secs = format
        .and_then(|f| f.get("duration"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok());

    let bitrate_bps = format
        .and_then(|f| f.get("bit_rate"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok());

    let mut video_codec = None;
    let mut video_width = None;
    let mut video_height = None;
    let mut video_bit_depth = None;
    let mut hdr_format = None;
    let mut audio_codecs = Vec::new();
    let mut subtitle_codecs = Vec::new();

    if let Some(streams) = raw_json.get("streams").and_then(|v| v.as_array()) {
        for s in streams {
            let codec_type = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
            let codec_name = s
                .get("codec_name")
                .and_then(|v| v.as_str())
                .map(|c| c.to_lowercase());

            match codec_type {
                "video" => {
                    // Skip attached cover art pictures (mjpeg/png with attached_pic=1)
                    let is_attached = s
                        .get("disposition")
                        .and_then(|d| d.get("attached_pic"))
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0)
                        == 1;
                    if video_codec.is_none() && !is_attached {
                        video_codec = codec_name;
                        video_width = s.get("width").and_then(|v| v.as_i64());
                        video_height = s.get("height").and_then(|v| v.as_i64());
                        video_bit_depth = s
                            .get("bits_per_raw_sample")
                            .and_then(|v| v.as_str())
                            .and_then(|b| b.parse::<i64>().ok())
                            .or_else(|| {
                                s.get("pix_fmt").and_then(|v| v.as_str()).map(|pf| {
                                    if pf.contains("12") {
                                        12
                                    } else if pf.contains("10") {
                                        10
                                    } else {
                                        8
                                    }
                                })
                            });
                        hdr_format = detect_hdr(s);
                    }
                }
                "audio" => {
                    if let Some(c) = codec_name {
                        if !audio_codecs.contains(&c) {
                            audio_codecs.push(c);
                        }
                    }
                }
                "subtitle" => {
                    if let Some(c) = codec_name {
                        if !subtitle_codecs.contains(&c) {
                            subtitle_codecs.push(c);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    Ok(MediaProbeSummary {
        container,
        video_codec,
        video_width,
        video_height,
        video_bit_depth,
        hdr_format,
        audio_codecs,
        subtitle_codecs,
        duration_secs,
        bitrate_bps,
        raw_json,
    })
}

fn detect_hdr(stream: &serde_json::Value) -> Option<String> {
    if let Some(side_data) = stream.get("side_data_list").and_then(|v| v.as_array()) {
        for item in side_data {
            if let Some(t) = item.get("side_data_type").and_then(|v| v.as_str()) {
                let lower = t.to_lowercase();
                if lower.contains("dovi") || lower.contains("dolby vision") {
                    return Some("Dolby Vision".to_string());
                }
                if lower.contains("hdr dynamic metadata") {
                    return Some("HDR10+".to_string());
                }
            }
        }
    }
    let transfer = stream
        .get("color_transfer")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    match transfer {
        "smpte2084" => Some("HDR10".to_string()),
        "arib-std-b67" => Some("HLG".to_string()),
        _ => None,
    }
}
