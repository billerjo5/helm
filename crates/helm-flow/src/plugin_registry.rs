use helm_core::{
    CuratedProfilePreset, HwAccelPreference, MediaEngine, PluginRuntime, RegistryPluginEntry,
    TranscodeProfile,
};
use serde_json::json;

/// Curated offline-ready plugin catalog bundled with Helm.
/// Every script adheres to the Helm External Plugin v1 JSON stdin/stdout protocol and
/// requires no third-party packages beyond the declared runtime's standard library.
pub fn curated_plugin_registry() -> Vec<RegistryPluginEntry> {
    vec![
        RegistryPluginEntry {
            slug: "size-codec-gate".into(),
            name: "Size & Codec Gate".into(),
            version: "1.0.0".into(),
            category: "routing".into(),
            tags: vec!["routing".into(), "size".into(), "hevc".into(), "av1".into()],
            description: "Routes large non-HEVC/AV1 files to 'pass' for transcoding and smaller or already-modern files to 'alt'.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Python3,
            timeout_secs: 15,
            sample_config: json!({
                "minMb": 500,
                "skipCodecs": ["hevc", "h265", "av1"]
            }),
            script: r#"import json, sys

payload = json.load(sys.stdin)
f = payload.get("file") or {}
cfg = payload.get("config") or {}
min_mb = float(cfg.get("minMb", 500))
skip_codecs = {str(c).strip().lower() for c in cfg.get("skipCodecs", ["hevc", "h265", "av1"])}

size_mb = float(f.get("sizeBytes") or 0) / (1024 * 1024)
codec = str(f.get("videoCodec") or "").strip().lower()

if codec in skip_codecs:
    out = {
        "branch": "alt",
        "message": f"Already modern codec ({codec})",
        "variables": {"sizeMb": round(size_mb, 1), "gateSkippedReason": "codec"},
    }
elif size_mb >= min_mb:
    out = {
        "branch": "pass",
        "message": f"{size_mb:.1f} MB >= {min_mb:.0f} MB ({codec or 'unknown'})",
        "variables": {"sizeMb": round(size_mb, 1)},
    }
else:
    out = {
        "branch": "alt",
        "message": f"Below threshold ({size_mb:.1f} MB < {min_mb:.0f} MB)",
        "variables": {"sizeMb": round(size_mb, 1), "gateSkippedReason": "size"},
    }

print(json.dumps(out))
"#.into(),
        },
        RegistryPluginEntry {
            slug: "release-tag-router".into(),
            name: "Release Tag Router".into(),
            version: "1.0.0".into(),
            category: "routing".into(),
            tags: vec!["routing".into(), "filename".into(), "remux".into(), "regex".into()],
            description: "Inspects fileName and relativePath for release markers (e.g. REMUX, 2160p, IMAX) and branches matching files to 'pass'.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Bash,
            timeout_secs: 10,
            sample_config: json!({
                "pattern": "REMUX|2160p|IMAX"
            }),
            script: r#"#!/usr/bin/env bash
set -euo pipefail
payload="$(cat)"
pattern="REMUX|2160p|IMAX"
target=""

if command -v python3 >/dev/null 2>&1; then
  extracted="$(printf '%s' "$payload" | python3 -c 'import json,sys; d=json.load(sys.stdin); print((d.get("config") or {}).get("pattern") or "")')"
  if [ -n "$extracted" ]; then
    pattern="$extracted"
  fi
  target="$(printf '%s' "$payload" | python3 -c 'import json,sys; f=(json.load(sys.stdin).get("file") or {}); print((f.get("relativePath") or "") + " " + (f.get("fileName") or ""))')"
elif command -v jq >/dev/null 2>&1; then
  extracted="$(printf '%s' "$payload" | jq -r '.config.pattern // empty')"
  if [ -n "$extracted" ]; then
    pattern="$extracted"
  fi
  target="$(printf '%s' "$payload" | jq -r '((.file.relativePath // "") + " " + (.file.fileName // ""))')"
elif command -v node >/dev/null 2>&1; then
  extracted="$(printf '%s' "$payload" | node -e 'const d=JSON.parse(require("fs").readFileSync(0,"utf8")); process.stdout.write(String((d.config&&d.config.pattern)||""));')"
  if [ -n "$extracted" ]; then
    pattern="$extracted"
  fi
  target="$(printf '%s' "$payload" | node -e 'const f=(JSON.parse(require("fs").readFileSync(0,"utf8")).file||{}); process.stdout.write((f.relativePath||"")+" "+(f.fileName||""));')"
else
  echo '{"branch":"fail","message":"release-tag-router requires python3, jq, or node to parse JSON input safely"}'
  exit 1
fi

if printf '%s' "$target" | grep -qiE -- "$pattern"; then
  echo '{"branch":"pass","message":"Matched high-value release tag","variables":{"releaseTagMatched":true}}'
else
  echo '{"branch":"alt","message":"Standard release tag","variables":{"releaseTagMatched":false}}'
fi
"#.into(),
        },
        RegistryPluginEntry {
            slug: "lossless-audio-audit".into(),
            name: "Lossless Audio Track Detector".into(),
            version: "1.0.0".into(),
            category: "audio".into(),
            tags: vec!["audio".into(), "dts".into(), "truehd".into(), "flac".into()],
            description: "Routes files containing true lossless audio tracks (TrueHD, DTS-HD MA, PCM, FLAC, MLP, ALAC) to 'pass' using stream profiles so lossy DTS core is not misclassified.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Node,
            timeout_secs: 15,
            sample_config: json!({
                "includeLossyDts": false
            }),
            script: r#"import fs from 'node:fs';

const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const cfg = input.config || {};
const includeLossyDts = Boolean(cfg.includeLossyDts);

const UNCONDITIONAL_LOSSLESS = ['truehd', 'flac', 'mlp', 'alac', 'wavpack', 'ape', 'tta'];
const isLosslessCodecAndProfile = (codecRaw, profileRaw) => {
  const codec = String(codecRaw || '').trim().toLowerCase();
  const profile = String(profileRaw || '').trim().toLowerCase();
  if (!codec) return false;
  if (codec.startsWith('pcm_') || codec === 'pcm') return true;
  if (UNCONDITIONAL_LOSSLESS.some((t) => codec === t || codec.includes(t))) return true;
  if (codec === 'dts' || codec === 'dca') {
    if (includeLossyDts) return true;
    // Only DTS-HD MA / Master Audio / DTS:X MA profiles are lossless; core DTS and DTS-HD HRA are lossy.
    return (
      profile.includes('ma') ||
      profile.includes('master audio') ||
      profile.includes('dts:x')
    );
  }
  return false;
};

const tracks = Array.isArray(input.file?.audioTracks) && input.file.audioTracks.length > 0
  ? input.file.audioTracks.map((t) => ({
      codec: String(t.codecName || '').trim(),
      profile: String(t.profile || '').trim(),
    }))
  : (input.file?.audioCodecs || []).map((c) => ({
      codec: String(c || '').trim(),
      profile: '',
    }));

const matched = tracks.filter((t) => isLosslessCodecAndProfile(t.codec, t.profile));
const hasLossless = matched.length > 0;
const formatTrack = (t) => (t.profile ? `${t.codec} (${t.profile})` : t.codec);

console.log(JSON.stringify({
  branch: hasLossless ? 'pass' : 'alt',
  message: hasLossless
    ? `Lossless audio detected: ${matched.map(formatTrack).join(', ')}`
    : `No lossless audio tracks (${tracks.map(formatTrack).join(', ') || 'none'})`,
  variables: {
    hasLossless,
    losslessTrackCount: matched.length,
  },
}));
"#.into(),
        },
        RegistryPluginEntry {
            slug: "hdr-dolby-vision-guard".into(),
            name: "HDR & Dolby Vision Guard".into(),
            version: "1.0.0".into(),
            category: "routing".into(),
            tags: vec!["hdr".into(), "dolby-vision".into(), "10-bit".into(), "safety".into()],
            description: "Detects Dolby Vision, HDR10/HDR10+, or 10-bit video so Flows can preserve HDR metadata or route SDR content to aggressive encodes.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Python3,
            timeout_secs: 15,
            sample_config: json!({
                "matchDolbyVision": true,
                "matchAnyHdr": true,
                "match10Bit": false
            }),
            script: r#"import json, sys

payload = json.load(sys.stdin)
f = payload.get("file") or {}
cfg = payload.get("config") or {}
match_dv = bool(cfg.get("matchDolbyVision", True))
match_hdr = bool(cfg.get("matchAnyHdr", True))
match_10bit = bool(cfg.get("match10Bit", False))

hdr_fmt = str(f.get("hdrFormat") or "").strip()
hdr_lower = hdr_fmt.lower()
bit_depth = int(f.get("videoBitDepth") or 8)

is_dv = "dolby" in hdr_lower or "dovi" in hdr_lower
is_hdr = bool(hdr_fmt)
is_10bit = bit_depth >= 10

triggered = (match_dv and is_dv) or (match_hdr and is_hdr) or (match_10bit and is_10bit)

print(json.dumps({
    "branch": "pass" if triggered else "alt",
    "message": (
        f"HDR/high-bit-depth protected ({hdr_fmt or f'{bit_depth}-bit'})"
        if triggered
        else f"SDR {bit_depth}-bit content"
    ),
    "variables": {
        "isDolbyVision": is_dv,
        "isHdr": is_hdr,
        "videoBitDepth": bit_depth,
    },
}))
"#.into(),
        },
        RegistryPluginEntry {
            slug: "bitrate-per-pixel-gate".into(),
            name: "Bits-Per-Pixel (BPP) Efficiency Gate".into(),
            version: "1.0.0".into(),
            category: "quality".into(),
            tags: vec!["quality".into(), "bitrate".into(), "bpp".into(), "efficiency".into()],
            description: "Calculates video-stream bits-per-pixel efficiency (preferring FFprobe video stream bitrate, then container bitrate minus audio tracks, with container-total fallback) and skips files below minBpp.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Python3,
            timeout_secs: 15,
            sample_config: json!({
                "minBpp": 0.08,
                "assumedFps": 23.976
            }),
            script: r#"import json, sys

payload = json.load(sys.stdin)
f = payload.get("file") or {}
cfg = payload.get("config") or {}
min_bpp = float(cfg.get("minBpp", 0.08))
fps = max(1.0, float(cfg.get("assumedFps", 23.976)))

w = int(f.get("videoWidth") or 0)
h = int(f.get("videoHeight") or 0)

bps = int(f.get("videoBitrateBps") or 0)
source = "video_stream"
if bps <= 0:
    container_bps = int(f.get("bitrateBps") or 0)
    if container_bps <= 0 and f.get("durationSecs") and f.get("sizeBytes"):
        dur = float(f["durationSecs"])
        if dur > 0:
            container_bps = int((float(f["sizeBytes"]) * 8.0) / dur)
    audio_bps = sum(
        int((t or {}).get("bitrateBps") or 0)
        for t in (f.get("audioTracks") or [])
        if isinstance(t, dict)
    )
    if container_bps > 0 and audio_bps > 0 and container_bps > audio_bps:
        bps = container_bps - audio_bps
        source = "container_minus_audio"
    else:
        bps = container_bps
        source = "container_total"

if w <= 0 or h <= 0 or bps <= 0:
    print(json.dumps({
        "branch": "alt",
        "message": "Insufficient probe metadata to compute BPP",
        "variables": {"bpp": None, "bitrateSource": source},
    }))
else:
    bpp = bps / (w * h * fps)
    high = bpp >= min_bpp
    print(json.dumps({
        "branch": "pass" if high else "alt",
        "message": f"BPP {bpp:.4f} ({'>=' if high else '<'} {min_bpp:.4f} at {w}x{h}, {source})",
        "variables": {"bpp": round(bpp, 5), "videoBitrateBps": bps, "bitrateSource": source},
    }))
"#.into(),
        },
        RegistryPluginEntry {
            slug: "subtitle-count-audit".into(),
            name: "Subtitle & Bitmap Track Audit".into(),
            version: "1.0.0".into(),
            category: "subtitles".into(),
            tags: vec!["subtitles".into(), "pgs".into(), "vobsub".into(), "cleanup".into()],
            description: "Routes files with excessive subtitle tracks or image-based bitmap subtitles (PGS/VobSub/DVB) to 'pass' for track filtering.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Python3,
            timeout_secs: 15,
            sample_config: json!({
                "maxSubtitles": 4,
                "flagBitmapSubs": true
            }),
            script: r#"import json, sys

payload = json.load(sys.stdin)
f = payload.get("file") or {}
cfg = payload.get("config") or {}
max_subs = int(cfg.get("maxSubtitles", 4))
flag_bitmap = bool(cfg.get("flagBitmapSubs", True))

tracks = f.get("subtitleTracks")
if isinstance(tracks, list) and len(tracks) > 0:
    subs = [str((t or {}).get("codecName") or "").strip().lower() for t in tracks]
else:
    subs = [str(s).strip().lower() for s in (f.get("subtitleCodecs") or [])]

bitmap_tokens = ("pgs", "hdmv_pgs", "dvd_subtitle", "vobsub", "dvb_subtitle", "xsub")
bitmap_count = sum(1 for s in subs if any(tok in s for tok in bitmap_tokens))
too_many = len(subs) > max_subs
needs_cleanup = too_many or (flag_bitmap and bitmap_count > 0)

print(json.dumps({
    "branch": "pass" if needs_cleanup else "alt",
    "message": f"{len(subs)} subtitle track(s), {bitmap_count} bitmap track(s)",
    "variables": {
        "subtitleCount": len(subs),
        "bitmapSubtitleCount": bitmap_count,
    },
}))
"#.into(),
        },
        RegistryPluginEntry {
            slug: "aspect-ratio-crop-detect".into(),
            name: "Letterbox Black-Bar Analyzer".into(),
            version: "1.0.0".into(),
            category: "quality".into(),
            tags: vec!["crop".into(), "letterbox".into(), "ffmpeg".into(), "video".into()],
            description: "Samples the video with FFmpeg cropdetect to detect letterbox black bars, sets 'detectedCrop' variable, and routes cropped candidates to 'pass'.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Python3,
            timeout_secs: 45,
            sample_config: json!({
                "sampleOffsetSecs": 120,
                "sampleDurationSecs": 5,
                "minBorderPx": 16
            }),
            script: r#"import json, os, re, subprocess, sys

payload = json.load(sys.stdin)
f = payload.get("file") or {}
cfg = payload.get("config") or {}
working = payload.get("workingPath") or f.get("absPath") or ""
offset = max(0, int(cfg.get("sampleOffsetSecs", 120)))
dur = max(1, min(15, int(cfg.get("sampleDurationSecs", 5))))
min_border = max(2, int(cfg.get("minBorderPx", 16)))
orig_w = int(f.get("videoWidth") or 0)
orig_h = int(f.get("videoHeight") or 0)

if not working or not os.path.isfile(working):
    print(json.dumps({
        "branch": "alt",
        "message": "Source file not present on local disk (dry/synthetic mode); skipping cropdetect",
        "variables": {"detectedCrop": None},
    }))
    sys.exit(0)

file_dur = float(f.get("durationSecs") or 0)
if file_dur > 0 and offset >= file_dur:
    offset = max(0, int(file_dur // 3))

cmd = [
    "ffmpeg", "-hide_banner", "-nostats",
    "-ss", str(offset), "-t", str(dur),
    "-i", working,
    "-vf", "cropdetect=24:2:0",
    "-f", "null", "-",
]
proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
matches = re.findall(r"crop=(\d+:\d+:\d+:\d+)", proc.stderr or "")
if not matches:
    print(json.dumps({
        "branch": "alt",
        "message": "No crop rectangle reported by ffmpeg cropdetect",
        "variables": {"detectedCrop": None},
    }))
    sys.exit(0)

# Most frequent detected crop
crop = max(set(matches), key=matches.count)
cw, ch, cx, cy = [int(x) for x in crop.split(":")]
trimmed_w = max(0, orig_w - cw) if orig_w > 0 else 0
trimmed_h = max(0, orig_h - ch) if orig_h > 0 else 0
has_bars = trimmed_w >= min_border or trimmed_h >= min_border

print(json.dumps({
    "branch": "pass" if has_bars else "alt",
    "message": f"Detected crop={crop} (trimmed {trimmed_w}x{trimmed_h} px)",
    "variables": {"detectedCrop": crop if has_bars else None},
}))
"#.into(),
        },
        RegistryPluginEntry {
            slug: "duration-episode-classifier".into(),
            name: "Movie vs Episode Duration Classifier".into(),
            version: "1.0.0".into(),
            category: "routing".into(),
            tags: vec!["routing".into(), "duration".into(), "movies".into(), "tv".into()],
            description: "Classifies feature-length movies (>= minMovieMins -> 'pass') versus TV episodes or short clips (< minMovieMins -> 'alt') and sets 'mediaClass'.".into(),
            author: "Helm Official".into(),
            runtime: PluginRuntime::Python3,
            timeout_secs: 10,
            sample_config: json!({
                "minMovieMins": 75,
                "maxShortSecs": 300
            }),
            script: r#"import json, sys

payload = json.load(sys.stdin)
f = payload.get("file") or {}
cfg = payload.get("config") or {}
min_movie_secs = float(cfg.get("minMovieMins", 75)) * 60.0
max_short_secs = float(cfg.get("maxShortSecs", 300))

dur = float(f.get("durationSecs") or 0.0)
if dur <= 0:
    media_class = "unknown"
    branch = "alt"
    msg = "Duration unknown"
elif dur >= min_movie_secs:
    media_class = "movie"
    branch = "pass"
    msg = f"Feature-length ({dur / 60.0:.1f} min >= {min_movie_secs / 60.0:.0f} min)"
elif dur <= max_short_secs:
    media_class = "short"
    branch = "alt"
    msg = f"Short clip ({dur:.0f}s <= {max_short_secs:.0f}s)"
else:
    media_class = "episode"
    branch = "alt"
    msg = f"Episode-length ({dur / 60.0:.1f} min)"

print(json.dumps({
    "branch": branch,
    "message": msg,
    "variables": {"mediaClass": media_class, "durationMins": round(dur / 60.0, 1)},
}))
"#.into(),
        },
        RegistryPluginEntry {
            slug: "hevc-recipes".into(),
            name: "10-bit HEVC · quality, size or bitrate".into(),
            version: "1.0.0".into(),
            category: "transcode".into(),
            tags: vec!["ffmpeg".into(), "video".into(), "hevc".into(), "mkv".into()],
            description: "Copy streams, chapters and fonts. Set recipe to medium-18, medium-12, medium-15, slow-15, slow-16, fast-800mb, medium-600mb or medium-2330k. Remove preview to encode.".into(),
            author: "Helm".into(),
            runtime: PluginRuntime::Python3,
            timeout_secs: 600,
            sample_config: json!({"recipe":"medium-18","preview":true}),
            script: include_str!("../../../scripts/hevc_recipes.py").into(),
        },
    ]
}

pub fn find_registry_plugin(slug: &str) -> Option<RegistryPluginEntry> {
    let needle = slug.trim();
    curated_plugin_registry()
        .into_iter()
        .find(|entry| entry.slug == needle)
}

/// Curated Quick Transcode Profile presets for 1-click library configuration & export.
pub fn curated_profile_presets() -> Vec<CuratedProfilePreset> {
    vec![
        CuratedProfilePreset {
            id: "bilingual-episode".into(),
            name: "Bilingual episode (JA/EN, manual review)".into(),
            category: "archival".into(),
            description: "10-bit HEVC MKV, Japanese and English AAC, English subtitles, chapters and attachments. Requires manual staging.".into(),
            profile: TranscodeProfile::bilingual_episode(),
        },
        CuratedProfilePreset {
            id: "hevc-balanced-4k".into(),
            name: "HEVC Balanced (Auto HW Accel, CQ 24)".into(),
            category: "general".into(),
            description: "High-quality H.265/HEVC in MKV with automatic GPU acceleration, passthrough audio, and size safety guard.".into(),
            profile: TranscodeProfile {
                enabled: true,
                engine: MediaEngine::Ffmpeg,
                target_codec: "hevc".into(),
                target_container: "mkv".into(),
                hw_accel: HwAccelPreference::Auto,
                quality: 24,
                preset: "medium".into(),
                audio_mode: "copy".into(),
                strip_subtitles: false,
                strip_attachments: false,
                skip_if_already_target_codec: true,
                reject_if_larger: true,
                duration_tolerance_pct: 2.0,
                duration_tolerance_secs: None,
                bilingual_episode: false,
                extra_args: vec![],
                handbrake_preset: None,
                mkv_keep_languages: vec![],
                ..Default::default()
            },
        },
        CuratedProfilePreset {
            id: "av1-space-saver".into(),
            name: "AV1 Space Saver (CQ 28 + Opus Audio)".into(),
            category: "compression".into(),
            description: "Maximum storage savings using AV1 video and Opus audio in MKV for TV archives and long-term libraries.".into(),
            profile: TranscodeProfile {
                enabled: true,
                engine: MediaEngine::Ffmpeg,
                target_codec: "av1".into(),
                target_container: "mkv".into(),
                hw_accel: HwAccelPreference::Auto,
                quality: 28,
                preset: "medium".into(),
                audio_mode: "opus".into(),
                strip_subtitles: false,
                strip_attachments: false,
                skip_if_already_target_codec: true,
                reject_if_larger: true,
                duration_tolerance_pct: 2.0,
                duration_tolerance_secs: None,
                bilingual_episode: false,
                extra_args: vec![],
                handbrake_preset: None,
                mkv_keep_languages: vec![],
                ..Default::default()
            },
        },
        CuratedProfilePreset {
            id: "direct-play-mp4".into(),
            name: "Direct-Play Universal H.264 MP4".into(),
            category: "compatibility".into(),
            description: "Broadest client compatibility across browsers, mobile devices, and older smart TVs with H.264 + AAC Stereo in MP4 (strips subtitles to prevent bitmap subtitle MP4 failures and always normalizes audio).".into(),
            profile: TranscodeProfile {
                enabled: true,
                engine: MediaEngine::Ffmpeg,
                target_codec: "h264".into(),
                target_container: "mp4".into(),
                hw_accel: HwAccelPreference::Auto,
                quality: 22,
                preset: "medium".into(),
                audio_mode: "aac_stereo".into(),
                strip_subtitles: true,
                strip_attachments: false,
                skip_if_already_target_codec: false,
                reject_if_larger: true,
                duration_tolerance_pct: 2.0,
                duration_tolerance_secs: None,
                bilingual_episode: false,
                extra_args: vec![],
                handbrake_preset: None,
                mkv_keep_languages: vec![],
                ..Default::default()
            },
        },
        CuratedProfilePreset {
            id: "mkv-lossless-remux".into(),
            name: "Lossless MKV Remux (MKVToolNix)".into(),
            category: "remux".into(),
            description: "Fast container remux into Matroska (.mkv) without re-encoding video or audio streams.".into(),
            profile: TranscodeProfile {
                enabled: true,
                engine: MediaEngine::Mkvtoolnix,
                target_codec: "copy".into(),
                target_container: "mkv".into(),
                hw_accel: HwAccelPreference::Cpu,
                quality: 24,
                preset: "medium".into(),
                audio_mode: "copy".into(),
                strip_subtitles: false,
                strip_attachments: false,
                skip_if_already_target_codec: true,
                reject_if_larger: false,
                duration_tolerance_pct: 2.0,
                duration_tolerance_secs: None,
                bilingual_episode: false,
                extra_args: vec![],
                handbrake_preset: None,
                mkv_keep_languages: vec![],
                ..Default::default()
            },
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::{
        run_external_plugin, PluginExecutionInput, PluginFileContext, PluginStreamInfo,
    };
    use chrono::Utc;
    use helm_core::{validate_plugin_slug, PluginRecord};
    use std::collections::HashSet;
    use tempfile::TempDir;
    use tokio::sync::watch;

    #[test]
    fn curated_registry_entries_and_profile_presets_are_valid() {
        let entries = curated_plugin_registry();
        assert_eq!(entries.len(), 9);
        let mut slugs = HashSet::new();
        for e in &entries {
            validate_plugin_slug(&e.slug).unwrap();
            assert!(slugs.insert(e.slug.clone()), "duplicate slug {}", e.slug);
            assert!(!e.name.trim().is_empty());
            assert!(!e.description.trim().is_empty());
            assert!(!e.script.trim().is_empty());
            assert!((1..=600).contains(&e.timeout_secs));
        }

        let presets = curated_profile_presets();
        assert_eq!(presets.len(), 5);
        let mut ids = HashSet::new();
        for p in &presets {
            assert!(ids.insert(p.id.clone()), "duplicate preset {}", p.id);
            p.profile
                .validate()
                .unwrap_or_else(|err| panic!("preset {} invalid: {err}", p.id));
        }
    }

    #[tokio::test]
    async fn curated_registry_plugins_execute_cleanly_with_v1_protocol() {
        let dir = TempDir::new().unwrap();
        let plugins_root = dir.path().join("plugins");
        let cache_dir = dir.path().join("cache");
        std::fs::create_dir_all(&plugins_root).unwrap();
        std::fs::create_dir_all(&cache_dir).unwrap();

        let sample_file = PluginFileContext {
            ff_probe_data: None,
            id: "f-sample".into(),
            file_name: "Blade.Runner.2049.2160p.REMUX.mkv".into(),
            abs_path: "/nonexistent/Blade.Runner.2049.2160p.REMUX.mkv".into(),
            relative_path: "Movies/Blade.Runner.2049.2160p.REMUX.mkv".into(),
            extension: "mkv".into(),
            size_bytes: 50_000_000_000,
            container: Some("mkv".into()),
            video_codec: Some("h264".into()),
            video_width: Some(3840),
            video_height: Some(2160),
            video_bit_depth: Some(10),
            video_bitrate_bps: Some(36_000_000),
            hdr_format: Some("Dolby Vision".into()),
            audio_codecs: vec!["truehd".into(), "aac".into()],
            subtitle_codecs: vec!["hdmv_pgs_subtitle".into(), "subrip".into()],
            audio_tracks: vec![
                PluginStreamInfo {
                    codec_name: "truehd".into(),
                    profile: None,
                    channels: Some(8),
                    bitrate_bps: Some(3_800_000),
                    language: Some("eng".into()),
                    title: None,
                },
                PluginStreamInfo {
                    codec_name: "aac".into(),
                    profile: Some("LC".into()),
                    channels: Some(2),
                    bitrate_bps: Some(192_000),
                    language: Some("eng".into()),
                    title: None,
                },
            ],
            subtitle_tracks: vec![
                PluginStreamInfo {
                    codec_name: "hdmv_pgs_subtitle".into(),
                    profile: None,
                    channels: None,
                    bitrate_bps: None,
                    language: Some("eng".into()),
                    title: None,
                },
                PluginStreamInfo {
                    codec_name: "subrip".into(),
                    profile: None,
                    channels: None,
                    bitrate_bps: None,
                    language: Some("eng".into()),
                    title: None,
                },
            ],
            duration_secs: Some(9800.0),
            bitrate_bps: Some(40_000_000),
        };

        let (_tx, cancel_rx) = watch::channel(false);
        for entry in curated_plugin_registry() {
            let rec = PluginRecord {
                id: format!("reg-{}", entry.slug),
                slug: entry.slug.clone(),
                name: entry.name.clone(),
                description: entry.description.clone(),
                runtime: entry.runtime,
                script_content: entry.script.clone(),
                entrypoint: None,
                timeout_secs: entry.timeout_secs,
                enabled: true,
                last_run_at: None,
                last_status: None,
                last_message: None,
                created_at: Utc::now().to_rfc3339(),
                updated_at: Utc::now().to_rfc3339(),
            };
            let input = PluginExecutionInput {
                protocol_version: 1,
                plugin_id: rec.id.clone(),
                plugin_slug: rec.slug.clone(),
                config: entry.sample_config.clone(),
                file: sample_file.clone(),
                working_path: sample_file.abs_path.clone(),
                cache_dir: cache_dir.to_string_lossy().to_string(),
                variables: serde_json::Map::new(),
            };

            let res = run_external_plugin(&rec, &plugins_root, &input, None, &cancel_rx)
                .await
                .unwrap_or_else(|e| panic!("plugin '{}' failed: {e}", entry.slug));
            assert!(
                res.ok,
                "plugin '{}' returned ok=false: {} (stderr: {})",
                entry.slug, res.message, res.stderr
            );
            assert!(
                matches!(res.branch.as_str(), "pass" | "alt"),
                "plugin '{}' returned unexpected branch '{}'",
                entry.slug,
                res.branch
            );
        }

        // Regression 1: subtitle-count-audit counts actual subtitleTracks (not deduplicated subtitleCodecs)
        let sub_entry = find_registry_plugin("subtitle-count-audit").unwrap();
        let sub_rec = PluginRecord {
            id: "reg-sub-test".into(),
            slug: sub_entry.slug.clone(),
            name: sub_entry.name.clone(),
            description: sub_entry.description.clone(),
            runtime: sub_entry.runtime,
            script_content: sub_entry.script.clone(),
            entrypoint: None,
            timeout_secs: sub_entry.timeout_secs,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        };
        let mut many_srt_file = sample_file.clone();
        many_srt_file.subtitle_codecs = vec!["subrip".into()]; // deduplicated
        many_srt_file.subtitle_tracks = (0..6)
            .map(|_| PluginStreamInfo {
                codec_name: "subrip".into(),
                profile: None,
                channels: None,
                bitrate_bps: None,
                language: Some("eng".into()),
                title: None,
            })
            .collect();
        let sub_res = run_external_plugin(
            &sub_rec,
            &plugins_root,
            &PluginExecutionInput {
                protocol_version: 1,
                plugin_id: sub_rec.id.clone(),
                plugin_slug: sub_rec.slug.clone(),
                config: json!({ "maxSubtitles": 4, "flagBitmapSubs": false }),
                file: many_srt_file,
                working_path: sample_file.abs_path.clone(),
                cache_dir: cache_dir.to_string_lossy().to_string(),
                variables: serde_json::Map::new(),
            },
            None,
            &cancel_rx,
        )
        .await
        .unwrap();
        assert_eq!(sub_res.branch, "pass");
        assert_eq!(
            sub_res.variables.get("subtitleCount").and_then(|v| v.as_i64()),
            Some(6)
        );

        // Regression 2: lossless-audio-audit distinguishes lossy DTS core from lossless DTS-HD MA
        let audio_entry = find_registry_plugin("lossless-audio-audit").unwrap();
        let audio_rec = PluginRecord {
            id: "reg-audio-test".into(),
            slug: audio_entry.slug.clone(),
            name: audio_entry.name.clone(),
            description: audio_entry.description.clone(),
            runtime: audio_entry.runtime,
            script_content: audio_entry.script.clone(),
            entrypoint: None,
            timeout_secs: audio_entry.timeout_secs,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        };
        let mut lossy_dts = sample_file.clone();
        lossy_dts.audio_codecs = vec!["dts".into()];
        lossy_dts.audio_tracks = vec![PluginStreamInfo {
            codec_name: "dts".into(),
            profile: Some("DTS".into()),
            channels: Some(6),
            bitrate_bps: Some(1_509_000),
            language: Some("eng".into()),
            title: None,
        }];
        let dts_core_res = run_external_plugin(
            &audio_rec,
            &plugins_root,
            &PluginExecutionInput {
                protocol_version: 1,
                plugin_id: audio_rec.id.clone(),
                plugin_slug: audio_rec.slug.clone(),
                config: json!({}),
                file: lossy_dts,
                working_path: sample_file.abs_path.clone(),
                cache_dir: cache_dir.to_string_lossy().to_string(),
                variables: serde_json::Map::new(),
            },
            None,
            &cancel_rx,
        )
        .await
        .unwrap();
        assert_eq!(dts_core_res.branch, "alt");
        assert_eq!(
            dts_core_res.variables.get("hasLossless").and_then(|v| v.as_bool()),
            Some(false)
        );

        let mut dts_ma = sample_file.clone();
        dts_ma.audio_codecs = vec!["dts".into()];
        dts_ma.audio_tracks = vec![PluginStreamInfo {
            codec_name: "dts".into(),
            profile: Some("DTS-HD MA".into()),
            channels: Some(8),
            bitrate_bps: Some(4_200_000),
            language: Some("eng".into()),
            title: None,
        }];
        let dts_ma_res = run_external_plugin(
            &audio_rec,
            &plugins_root,
            &PluginExecutionInput {
                protocol_version: 1,
                plugin_id: audio_rec.id.clone(),
                plugin_slug: audio_rec.slug.clone(),
                config: json!({}),
                file: dts_ma,
                working_path: sample_file.abs_path.clone(),
                cache_dir: cache_dir.to_string_lossy().to_string(),
                variables: serde_json::Map::new(),
            },
            None,
            &cancel_rx,
        )
        .await
        .unwrap();
        assert_eq!(dts_ma_res.branch, "pass");
        assert_eq!(
            dts_ma_res.variables.get("hasLossless").and_then(|v| v.as_bool()),
            Some(true)
        );

        // Regression 3: release-tag-router does NOT match its own config.pattern on ordinary filenames
        let tag_entry = find_registry_plugin("release-tag-router").unwrap();
        let tag_rec = PluginRecord {
            id: "reg-tag-test".into(),
            slug: tag_entry.slug.clone(),
            name: tag_entry.name.clone(),
            description: tag_entry.description.clone(),
            runtime: tag_entry.runtime,
            script_content: tag_entry.script.clone(),
            entrypoint: None,
            timeout_secs: tag_entry.timeout_secs,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        };
        let mut ordinary = sample_file.clone();
        ordinary.file_name = "Ordinary.Show.S01E01.1080p.mkv".into();
        ordinary.relative_path = "TV/Ordinary.Show.S01E01.1080p.mkv".into();
        let tag_res = run_external_plugin(
            &tag_rec,
            &plugins_root,
            &PluginExecutionInput {
                protocol_version: 1,
                plugin_id: tag_rec.id.clone(),
                plugin_slug: tag_rec.slug.clone(),
                config: json!({ "pattern": "REMUX|2160p|IMAX" }),
                file: ordinary,
                working_path: sample_file.abs_path.clone(),
                cache_dir: cache_dir.to_string_lossy().to_string(),
                variables: serde_json::Map::new(),
            },
            None,
            &cancel_rx,
        )
        .await
        .unwrap();
        assert_eq!(tag_res.branch, "alt");

        // Regression 4: bitrate-per-pixel-gate uses videoBitrateBps (not container bitrate inflated by lossless audio)
        let bpp_entry = find_registry_plugin("bitrate-per-pixel-gate").unwrap();
        let bpp_rec = PluginRecord {
            id: "reg-bpp-test".into(),
            slug: bpp_entry.slug.clone(),
            name: bpp_entry.name.clone(),
            description: bpp_entry.description.clone(),
            runtime: bpp_entry.runtime,
            script_content: bpp_entry.script.clone(),
            entrypoint: None,
            timeout_secs: bpp_entry.timeout_secs,
            enabled: true,
            last_run_at: None,
            last_status: None,
            last_message: None,
            created_at: Utc::now().to_rfc3339(),
            updated_at: Utc::now().to_rfc3339(),
        };
        let mut audio_heavy_1080p = sample_file.clone();
        audio_heavy_1080p.video_width = Some(1920);
        audio_heavy_1080p.video_height = Some(1080);
        audio_heavy_1080p.bitrate_bps = Some(6_000_000); // 2 Mbps video + 4 Mbps lossless audio
        audio_heavy_1080p.video_bitrate_bps = Some(2_000_000);
        let bpp_res = run_external_plugin(
            &bpp_rec,
            &plugins_root,
            &PluginExecutionInput {
                protocol_version: 1,
                plugin_id: bpp_rec.id.clone(),
                plugin_slug: bpp_rec.slug.clone(),
                config: json!({ "minBpp": 0.08, "assumedFps": 23.976 }),
                file: audio_heavy_1080p,
                working_path: sample_file.abs_path.clone(),
                cache_dir: cache_dir.to_string_lossy().to_string(),
                variables: serde_json::Map::new(),
            },
            None,
            &cancel_rx,
        )
        .await
        .unwrap();
        assert_eq!(bpp_res.branch, "alt");
        assert_eq!(
            bpp_res.variables.get("bitrateSource").and_then(|v| v.as_str()),
            Some("video_stream")
        );
    }
}
