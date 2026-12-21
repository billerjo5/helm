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

/// ffprobe reported AVERROR_INVALIDDATA, as distinct from an unavailable tool or media path.
#[derive(Debug)]
pub struct InvalidMediaData;

impl std::fmt::Display for InvalidMediaData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Invalid media data")
    }
}

impl std::error::Error for InvalidMediaData {}

pub async fn probe_file(path: &Path) -> Result<MediaProbeSummary> {
    let ffprobe_bin = crate::tools::resolve_tool(crate::tools::ToolKind::Ffprobe);
    let output = Command::new(&ffprobe_bin)
        .kill_on_drop(true)
        .args([
            "-v",
            "error",
            "-show_error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "-show_chapters",
            // Attachment payloads are codec extradata. Hash them without embedding the bytes.
            "-show_data_hash",
            "sha256",
        ])
        .arg(path)
        .output()
        .await
        .with_context(|| format!("failed to spawn ffprobe for {}", path.display()))?;

    if !output.status.success() {
        // FFmpeg defines AVERROR_INVALIDDATA as FFERRTAG('I', 'N', 'D', 'A').
        const INVALID_DATA: i64 = -(u32::from_le_bytes(*b"INDA") as i64);
        if serde_json::from_slice::<serde_json::Value>(&output.stdout)
            .ok()
            .and_then(|v| v["error"]["code"].as_i64()) == Some(INVALID_DATA)
        {
            return Err(InvalidMediaData).with_context(|| format!("ffprobe detected invalid media data in {}", path.display()));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "ffprobe failed ({}) for {}: {}",
            output.status,
            path.display(),
            stderr.trim()
        ));
    }

    let mut raw_json: serde_json::Value = serde_json::from_slice(&output.stdout)
        .with_context(|| format!("invalid ffprobe json for {}", path.display()))?;

    // FFmpeg represents cover art as a single video packet rather than codec
    // extradata. Limit this additional probe to the attached pictures at the head.
    // Scanning remains possible if unavailable. Preservation will require a hash.
    if let Some(streams) = raw_json["streams"].as_array_mut() {
        let covers = streams.iter().filter(|s| s["disposition"]["attached_pic"] == 1).count();
        if covers > 0 {
            if let Ok(out) = Command::new(&ffprobe_bin)
                .kill_on_drop(true)
                .args(["-v", "error", "-select_streams", "v", "-read_intervals",
                    &format!("%+#{covers}"), "-show_packets", "-show_entries",
                    "packet=stream_index,data_hash", "-show_data_hash", "sha256", "-of", "json"])
                .arg(path).output().await
            {
                if let Ok(data) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                    for packet in data["packets"].as_array().into_iter().flatten() {
                        if let Some(s) = streams.iter_mut().find(|s| {
                            s["disposition"]["attached_pic"] == 1 && s["index"] == packet["stream_index"]
                        }) {
                            s["helm_cover_hash"] = packet["data_hash"].clone();
                        }
                    }
                }
            }
        }
    }

    // HEVC/AV1 HDR10+ (ST 2094-40) and some Dolby Vision RPUs are exposed by FFmpeg as
    // decoded-frame side data rather than stream-level side data. For potentially HDR /
    // 10-bit+ video streams, run a fast bounded 3-frame side-data probe and store compact
    // deduplicated HDR side-data entries in `helm_frame_side_data`.
    if let Some(video_idx) = primary_video_stream_index_needing_frame_side_data(&raw_json) {
        let frame_side_data = probe_bounded_frame_side_data(path, video_idx).await;
        if let Some(obj) = raw_json.as_object_mut() {
            obj.insert(
                "helm_frame_side_data".to_string(),
                serde_json::Value::Array(frame_side_data),
            );
        }
    }

    parse_probe_json(raw_json)
}

fn primary_video_stream_index_needing_frame_side_data(
    raw_json: &serde_json::Value,
) -> Option<i64> {
    let streams = raw_json.get("streams")?.as_array()?;
    for (pos, s) in streams.iter().enumerate() {
        if s.get("codec_type").and_then(|v| v.as_str()) != Some("video") {
            continue;
        }
        let is_attached = s
            .get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            == 1;
        if is_attached {
            continue;
        }
        let transfer = s
            .get("color_transfer")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let primaries = s
            .get("color_primaries")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let pix_fmt = s
            .get("pix_fmt")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let bits = s
            .get("bits_per_raw_sample")
            .and_then(|v| v.as_str())
            .and_then(|b| b.parse::<i64>().ok())
            .unwrap_or(0);
        let maybe_hdr = transfer == "smpte2084"
            || transfer == "arib-std-b67"
            || primaries == "bt2020"
            || bits >= 10
            || pix_fmt.contains("10")
            || pix_fmt.contains("12");
        if maybe_hdr {
            return Some(s.get("index").and_then(|v| v.as_i64()).unwrap_or(pos as i64));
        }
        return None;
    }
    None
}

async fn probe_bounded_frame_side_data(
    path: &Path,
    stream_index: i64,
) -> Vec<serde_json::Value> {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;

    let sel = stream_index.to_string();
    let ffprobe_bin = crate::tools::resolve_tool(crate::tools::ToolKind::Ffprobe);
    let Ok(mut child) = Command::new(&ffprobe_bin)
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-select_streams",
            &sel,
            "-read_intervals",
            "%+#3",
            "-show_frames",
            "-show_entries",
            "frame=side_data_list",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
    else {
        return Vec::new();
    };

    let mut stdout = child.stdout.take();
    let read_and_wait = async {
        let mut buf = Vec::new();
        if let Some(ref mut out) = stdout {
            let _ = out.read_to_end(&mut buf).await;
        }
        let status = child.wait().await.ok()?;
        Some((status, buf))
    };

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), read_and_wait).await;
    let Some(Some((status, stdout_bytes))) = result.ok() else {
        // Timeout elapsed: explicitly terminate and reap the child process so slow/stalled
        // storage never leaks orphaned ffprobe processes or file descriptors.
        let _ = child.kill().await;
        let _ = child.wait().await;
        return Vec::new();
    };
    if !status.success() {
        return Vec::new();
    }
    let Ok(parsed) = serde_json::from_slice::<serde_json::Value>(&stdout_bytes) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen_types = std::collections::HashSet::new();
    if let Some(frames) = parsed.get("frames").and_then(|v| v.as_array()) {
        for frame in frames {
            if let Some(items) = frame.get("side_data_list").and_then(|v| v.as_array()) {
                for item in items {
                    let Some(stype) = item.get("side_data_type").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let lower = stype.to_ascii_lowercase();
                    let relevant = lower.contains("dovi")
                        || lower.contains("dolby vision")
                        || lower.contains("hdr dynamic metadata")
                        || lower.contains("2094-40")
                        || lower.contains("mastering display")
                        || lower.contains("content light level");
                    if relevant && seen_types.insert(lower) {
                        out.push(item.clone());
                    }
                }
            }
        }
    }
    out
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
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|d| d.is_finite() && *d >= 0.0);

    let bitrate_bps = format
        .and_then(|f| f.get("bit_rate"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok());

    let mut primary_seen = false;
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
                    if !primary_seen && !is_attached {
                        primary_seen = true;
                        video_codec = codec_name;
                        video_width = s.get("width").and_then(|v| v.as_i64());
                        video_height = s.get("height").and_then(|v| v.as_i64());
                        video_bit_depth = s
                            .get("bits_per_raw_sample")
                            .and_then(|v| v.as_str())
                            .and_then(|b| b.parse::<i64>().ok())
                            .filter(|b| *b > 0)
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
                        hdr_format = detect_hdr(s, &raw_json);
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

fn detect_hdr(stream: &serde_json::Value, raw_json: &serde_json::Value) -> Option<String> {
    let mut found_hdr10_plus = false;
    let check_items = |items: &[serde_json::Value], hdr10_plus: &mut bool| -> Option<String> {
        for item in items {
            if let Some(t) = item.get("side_data_type").and_then(|v| v.as_str()) {
                let lower = t.to_lowercase();
                if lower.contains("dovi") || lower.contains("dolby vision") {
                    return Some("Dolby Vision".to_string());
                }
                if lower.contains("hdr dynamic metadata") || lower.contains("2094-40") {
                    *hdr10_plus = true;
                }
            }
        }
        None
    };

    if let Some(side_data) = stream.get("side_data_list").and_then(|v| v.as_array()) {
        if let Some(dv) = check_items(side_data, &mut found_hdr10_plus) {
            return Some(dv);
        }
    }
    if let Some(frame_sd) = raw_json
        .get("helm_frame_side_data")
        .and_then(|v| v.as_array())
    {
        if let Some(dv) = check_items(frame_sd, &mut found_hdr10_plus) {
            return Some(dv);
        }
    }
    if let Some(frames) = raw_json.get("frames").and_then(|v| v.as_array()) {
        for f in frames {
            if let Some(items) = f.get("side_data_list").and_then(|v| v.as_array()) {
                if let Some(dv) = check_items(items, &mut found_hdr10_plus) {
                    return Some(dv);
                }
            }
        }
    }
    if found_hdr10_plus {
        return Some("HDR10+".to_string());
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

/// Detailed HDR, Dolby Vision, HDR10+, color space, interlacing, FPS, and container metadata
/// extracted from FFprobe JSON (selecting the same primary non-cover-art video stream as
/// `parse_probe_json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VideoMetadataDetails {
    pub has_dolby_vision: bool,
    pub dv_profile: Option<u8>,
    pub dv_bl_compat_id: Option<u8>,
    pub dv_rpu_present: bool,
    pub dv_el_present: bool,
    pub has_hdr10_plus: bool,
    pub has_hdr10: bool,
    pub has_hlg: bool,
    pub color_primaries: Option<String>,
    pub color_transfer: Option<String>,
    pub color_space: Option<String>,
    pub is_interlaced: bool,
    pub field_order: Option<String>,
    pub frame_rate: Option<f64>,
    pub video_bitrate_bps: Option<i64>,
    pub video_profile: Option<String>,
    pub pix_fmt: Option<String>,
    pub duration_secs: Option<f64>,
    pub has_chapters: bool,
    pub chapters_inspected: bool,
    pub frame_side_data_inspected: bool,
    pub has_attachments: bool,
}

impl VideoMetadataDetails {
    pub fn is_any_hdr(&self) -> bool {
        self.has_dolby_vision || self.has_hdr10_plus || self.has_hdr10 || self.has_hlg
    }

    pub fn is_dynamic_hdr(&self) -> bool {
        self.has_dolby_vision || self.has_hdr10_plus
    }
}

fn parse_ffprobe_rate(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0/0" {
        return None;
    }
    if let Some((num_s, den_s)) = trimmed.split_once('/') {
        let num = num_s.trim().parse::<f64>().ok()?;
        let den = den_s.trim().parse::<f64>().ok()?;
        if num > 0.0 && den > 0.0 {
            let fps = num / den;
            if fps.is_finite() && fps <= 1000.0 {
                return Some(fps);
            }
        }
        return None;
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|&v| v.is_finite() && v > 0.0 && v <= 1000.0)
}

fn parse_stream_bps(stream: &serde_json::Value) -> Option<i64> {
    let parse_val = |v: &serde_json::Value| -> Option<i64> {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            .filter(|&n| n > 0)
    };
    if let Some(br) = stream.get("bit_rate").and_then(parse_val) {
        return Some(br);
    }
    if let Some(tags) = stream.get("tags").and_then(|v| v.as_object()) {
        for (k, v) in tags {
            if k.eq_ignore_ascii_case("bps") || k.to_ascii_lowercase().starts_with("bps-") {
                if let Some(br) = parse_val(v) {
                    return Some(br);
                }
            }
        }
    }
    None
}

/// Inspect detailed HDR/DV/HDR10+ and video stream properties from raw FFprobe JSON.
pub fn inspect_video_metadata(probe_json: Option<&serde_json::Value>) -> VideoMetadataDetails {
    let Some(raw) = probe_json else {
        return VideoMetadataDetails::default();
    };

    let mut info = VideoMetadataDetails::default();
    info.duration_secs = raw
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0);

    if let Some(chapters) = raw.get("chapters").and_then(|v| v.as_array()) {
        info.chapters_inspected = true;
        info.has_chapters = !chapters.is_empty();
    }
    info.frame_side_data_inspected =
        raw.get("helm_frame_side_data").is_some() || raw.get("frames").is_some();

    let Some(streams) = raw.get("streams").and_then(|v| v.as_array()) else {
        return info;
    };

    let mut found_primary_video = false;
    for s in streams {
        let codec_type = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
        let is_attached = s
            .get("disposition")
            .and_then(|d| d.get("attached_pic"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            == 1;

        if codec_type == "attachment" || is_attached {
            info.has_attachments = true;
            continue;
        }

        if codec_type != "video" || found_primary_video {
            continue;
        }
        found_primary_video = true;

        info.color_primaries = s
            .get("color_primaries")
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty() && v != "unknown");
        info.color_transfer = s
            .get("color_transfer")
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty() && v != "unknown");
        info.color_space = s
            .get("color_space")
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty() && v != "unknown");

        if info.color_transfer.as_deref() == Some("smpte2084") {
            info.has_hdr10 = true;
        } else if info.color_transfer.as_deref() == Some("arib-std-b67") {
            info.has_hlg = true;
        }

        let scan_side_data = |info: &mut VideoMetadataDetails, items: &[serde_json::Value]| {
            for item in items {
                let stype = item
                    .get("side_data_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if stype.contains("dovi") || stype.contains("dolby vision") {
                    info.has_dolby_vision = true;
                    if let Some(p) = item.get("dv_profile").and_then(|v| v.as_u64()) {
                        info.dv_profile = u8::try_from(p).ok();
                    }
                    if let Some(cid) = item
                        .get("dv_bl_signal_compatibility_id")
                        .and_then(|v| v.as_u64())
                    {
                        info.dv_bl_compat_id = u8::try_from(cid).ok();
                    }
                    if item
                        .get("rpu_present_flag")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                        == 1
                    {
                        info.dv_rpu_present = true;
                    }
                    if item
                        .get("el_present_flag")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0)
                        == 1
                    {
                        info.dv_el_present = true;
                    }
                } else if stype.contains("hdr dynamic metadata") || stype.contains("2094-40") {
                    info.has_hdr10_plus = true;
                    info.has_hdr10 = true;
                } else if stype.contains("mastering display") || stype.contains("content light level")
                {
                    if info.color_transfer.as_deref() == Some("smpte2084") {
                        info.has_hdr10 = true;
                    }
                }
            }
        };

        if let Some(side_data) = s.get("side_data_list").and_then(|v| v.as_array()) {
            scan_side_data(&mut info, side_data);
        }
        if let Some(frame_sd) = raw.get("helm_frame_side_data").and_then(|v| v.as_array()) {
            scan_side_data(&mut info, frame_sd);
        }
        if let Some(frames) = raw.get("frames").and_then(|v| v.as_array()) {
            for f in frames {
                if let Some(items) = f.get("side_data_list").and_then(|v| v.as_array()) {
                    scan_side_data(&mut info, items);
                }
            }
        }

        let fo = s
            .get("field_order")
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty());
        if let Some(ref f) = fo {
            info.is_interlaced = matches!(f.as_str(), "tt" | "bb" | "tb" | "bt");
        }
        info.field_order = fo;

        info.frame_rate = s
            .get("avg_frame_rate")
            .and_then(|v| v.as_str())
            .and_then(parse_ffprobe_rate)
            .or_else(|| {
                s.get("r_frame_rate")
                    .and_then(|v| v.as_str())
                    .and_then(parse_ffprobe_rate)
            });

        info.video_bitrate_bps = parse_stream_bps(s);
        info.video_profile = s
            .get("profile")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string);
        info.pix_fmt = s
            .get("pix_fmt")
            .and_then(|v| v.as_str())
            .map(|v| v.trim().to_ascii_lowercase())
            .filter(|v| !v.is_empty());
    }

    info
}

#[cfg(test)]
mod tests {
    #[test]
    fn incomplete_primary_does_not_inherit_secondary_video_metadata() {
        let raw = serde_json::json!({
            "format":{"duration":"NaN"},
            "streams":[
                {"codec_type":"video","codec_name":"mjpeg","disposition":{"attached_pic":1}},
                {"codec_type":"video","width":1920,"pix_fmt":"yuv420p10le","bits_per_raw_sample":"0","color_transfer":"smpte2084"},
                {"codec_type":"video","width":320,"codec_name":"h264","pix_fmt":"yuv420p"}
            ]
        });
        let probe = super::parse_probe_json(raw).unwrap();
        assert!(probe.duration_secs.is_none());
        assert!(probe.video_codec.is_none());
        assert_eq!(probe.video_width, Some(1920));
        assert_eq!(probe.video_bit_depth, Some(10));
        assert_eq!(probe.hdr_format.as_deref(), Some("HDR10"));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn inspect_video_metadata_parses_hybrid_dv_profile7_hdr10_plus_and_attachments() {
        let probe = json!({
            "format": { "duration": "7200.5", "bit_rate": "55000000" },
            "chapters": [{ "id": 0 }],
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "profile": "Main 10",
                    "pix_fmt": "yuv420p10le",
                    "width": 3840,
                    "height": 2160,
                    "color_primaries": "bt2020",
                    "color_transfer": "smpte2084",
                    "color_space": "bt2020nc",
                    "field_order": "progressive",
                    "avg_frame_rate": "24000/1001",
                    "tags": { "BPS": "48000000" },
                    "side_data_list": [
                        {
                            "side_data_type": "DOVI configuration record",
                            "dv_profile": 7,
                            "dv_bl_signal_compatibility_id": 6,
                            "rpu_present_flag": 1,
                            "el_present_flag": 1
                        },
                        {
                            "side_data_type": "HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"
                        }
                    ]
                },
                {
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "disposition": { "attached_pic": 1 }
                }
            ]
        });

        let info = inspect_video_metadata(Some(&probe));
        assert!(info.has_dolby_vision);
        assert_eq!(info.dv_profile, Some(7));
        assert_eq!(info.dv_bl_compat_id, Some(6));
        assert!(info.dv_rpu_present);
        assert!(info.dv_el_present);
        assert!(info.has_hdr10_plus);
        assert!(info.has_hdr10);
        assert!(!info.has_hlg);
        assert!(!info.is_interlaced);
        assert!(info.has_chapters);
        assert!(info.has_attachments);
        assert_eq!(info.video_bitrate_bps, Some(48_000_000));
        assert!((info.frame_rate.unwrap() - 23.976).abs() < 0.01);
        assert_eq!(info.color_primaries.as_deref(), Some("bt2020"));
    }

    #[test]
    fn inspect_video_metadata_parses_dv_profile5_and_interlaced_sdr() {
        let dv5 = json!({
            "streams": [{
                "codec_type": "video",
                "codec_name": "hevc",
                "pix_fmt": "yuv420p10le",
                "side_data_list": [{
                    "side_data_type": "DOVI configuration record",
                    "dv_profile": 5,
                    "dv_bl_signal_compatibility_id": 0,
                    "rpu_present_flag": 1,
                    "el_present_flag": 0
                }]
            }]
        });
        let info5 = inspect_video_metadata(Some(&dv5));
        assert!(info5.has_dolby_vision);
        assert_eq!(info5.dv_profile, Some(5));
        assert!(!info5.has_hdr10);
        assert!(!info5.has_hdr10_plus);

        let interlaced = json!({
            "streams": [{
                "codec_type": "video",
                "codec_name": "mpeg2video",
                "field_order": "tt",
                "avg_frame_rate": "30000/1001"
            }]
        });
        let info_i = inspect_video_metadata(Some(&interlaced));
        assert!(info_i.is_interlaced);
        assert!(!info_i.is_any_hdr());
        assert!(!info_i.chapters_inspected);
        assert!((info_i.frame_rate.unwrap() - 29.97).abs() < 0.01);
    }

    #[tokio::test]
    async fn probe_file_detects_real_chapters_and_frame_level_hdr_side_data() {
        let dir = std::env::temp_dir().join(format!(
            "helm-probe-chapters-hdr-{}",
            std::process::id()
        ));
        let _ = tokio::fs::create_dir_all(&dir).await;
        let meta_path = dir.join("chapters.txt");
        let mkv_path = dir.join("hdr_chapters.mkv");

        tokio::fs::write(
            &meta_path,
            ";FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=500\ntitle=Intro\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=500\nEND=1000\ntitle=Main\n",
        )
        .await
        .unwrap();

        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-f", "lavfi", "-i", "testsrc=duration=1:size=160x120:rate=24",
                "-i", meta_path.to_str().unwrap(),
                "-map", "0:v:0",
                "-map_metadata", "1",
                "-c:v", "libx265",
                "-pix_fmt", "yuv420p10le",
                "-x265-params", "hdr-opt=1:repeat-headers=1:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc:master-display=G(13250,34500)B(7500,3000)R(34000,16000)WP(15635,16450)L(10000000,1):max-cll=1000,400:log-level=error",
            ])
            .arg(&mkv_path)
            .output()
            .await
            .unwrap();

        if !status.status.success() {
            let _ = tokio::fs::remove_dir_all(&dir).await;
            return;
        }

        let probed = probe_file(&mkv_path).await.unwrap();
        let meta = inspect_video_metadata(Some(&probed.raw_json));
        assert!(meta.chapters_inspected, "probe_file must include -show_chapters");
        assert!(meta.has_chapters, "real MKV chapters must be detected");
        assert!(
            meta.frame_side_data_inspected,
            "HDR10 HEVC stream must collect bounded frame side data"
        );
        assert!(meta.has_hdr10);
        assert_eq!(probed.hdr_format.as_deref(), Some("HDR10"));

        // Verify frame-level HDR10+ side data (as emitted by ffprobe -show_frames) is detected
        let mut with_hdr10_plus = probed.raw_json.clone();
        with_hdr10_plus["helm_frame_side_data"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "side_data_type": "HDR Dynamic Metadata SMPTE2094-40 (HDR10+)"
            }));
        let parsed_plus = parse_probe_json(with_hdr10_plus.clone()).unwrap();
        assert_eq!(parsed_plus.hdr_format.as_deref(), Some("HDR10+"));
        let meta_plus = inspect_video_metadata(Some(&with_hdr10_plus));
        assert!(meta_plus.has_hdr10_plus);
        assert!(meta_plus.is_dynamic_hdr());

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
