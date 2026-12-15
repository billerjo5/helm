use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Normalize common ISO 639-1 (2-letter), ISO 639-2/T, and ISO 639-2/B language tags into
/// canonical lowercase 3-letter ISO 639-2/B tags (e.g. `"en"` -> `"eng"`, `"fr"` / `"fra"` -> `"fre"`).
pub fn normalize_language_code(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .to_lowercase()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_string();

    match cleaned.as_str() {
        "" | "und" | "unknown" | "none" => "und".to_string(),
        "en" | "eng" | "english" => "eng".to_string(),
        "ja" | "jp" | "jpn" | "japanese" => "jpn".to_string(),
        "es" | "spa" | "spanish" => "spa".to_string(),
        "fr" | "fre" | "fra" | "french" => "fre".to_string(),
        "de" | "ger" | "deu" | "german" => "ger".to_string(),
        "it" | "ita" | "italian" => "ita".to_string(),
        "pt" | "por" | "portuguese" => "por".to_string(),
        "ru" | "rus" | "russian" => "rus".to_string(),
        "zh" | "chi" | "zho" | "chinese" => "chi".to_string(),
        "ko" | "kor" | "korean" => "kor".to_string(),
        "hi" | "hin" | "hindi" => "hin".to_string(),
        "nl" | "dut" | "nld" | "dutch" => "dut".to_string(),
        "sv" | "swe" | "swedish" => "swe".to_string(),
        "no" | "nor" | "nob" | "nno" | "norwegian" => "nor".to_string(),
        "da" | "dan" | "danish" => "dan".to_string(),
        "fi" | "fin" | "finnish" => "fin".to_string(),
        "pl" | "pol" | "polish" => "pol".to_string(),
        "cs" | "cze" | "ces" | "czech" => "cze".to_string(),
        "ar" | "ara" | "arabic" => "ara".to_string(),
        "he" | "heb" | "hebrew" => "heb".to_string(),
        "tr" | "tur" | "turkish" => "tur".to_string(),
        "uk" | "ukr" | "ukrainian" => "ukr".to_string(),
        "el" | "gre" | "ell" | "greek" => "gre".to_string(),
        "hu" | "hun" | "hungarian" => "hun".to_string(),
        "ro" | "rum" | "ron" | "romanian" => "rum".to_string(),
        "th" | "tha" | "thai" => "tha".to_string(),
        "vi" | "vie" | "vietnamese" => "vie".to_string(),
        "id" | "ind" | "indonesian" => "ind".to_string(),
        other => other.to_string(),
    }
}

pub fn language_display_name(code: &str) -> &'static str {
    match normalize_language_code(code).as_str() {
        "eng" => "English",
        "jpn" => "Japanese",
        "spa" => "Spanish",
        "fre" => "French",
        "ger" => "German",
        "ita" => "Italian",
        "por" => "Portuguese",
        "rus" => "Russian",
        "chi" => "Chinese",
        "kor" => "Korean",
        "hin" => "Hindi",
        "dut" => "Dutch",
        "swe" => "Swedish",
        "nor" => "Norwegian",
        "dan" => "Danish",
        "fin" => "Finnish",
        "pol" => "Polish",
        "cze" => "Czech",
        "ara" => "Arabic",
        "heb" => "Hebrew",
        "tur" => "Turkish",
        "ukr" => "Ukrainian",
        "gre" => "Greek",
        "hun" => "Hungarian",
        "rum" => "Romanian",
        "tha" => "Thai",
        "vie" => "Vietnamese",
        "ind" => "Indonesian",
        _ => "Audio",
    }
}

pub fn parse_language_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize_language_code(trimmed);
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

pub fn normalize_audio_codec(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "dca" | "dts" | "dts-hd" | "dtshd" => "dts".to_string(),
        "ec3" | "eac3" | "e-ac-3" => "eac3".to_string(),
        "ac-3" | "ac3" => "ac3".to_string(),
        "truehd" | "mlp" => "truehd".to_string(),
        other => other.to_string(),
    }
}

pub fn normalize_subtitle_codec(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "pgs" | "pgssub" | "hdmv_pgs_subtitle" => "hdmv_pgs_subtitle".to_string(),
        "vobsub" | "dvdsub" | "dvd_subtitle" => "dvd_subtitle".to_string(),
        "dvbsub" | "dvb_subtitle" => "dvb_subtitle".to_string(),
        "srt" | "subrip" => "subrip".to_string(),
        "ssa" | "ass" => "ass".to_string(),
        "tx3g" | "mov_text" => "mov_text".to_string(),
        "vtt" | "webvtt" => "webvtt".to_string(),
        other => other.to_string(),
    }
}

pub fn is_image_subtitle_codec(codec: &str) -> bool {
    matches!(
        normalize_subtitle_codec(codec).as_str(),
        "hdmv_pgs_subtitle" | "dvd_subtitle" | "dvb_subtitle" | "xsub" | "hdmv_text_subtitle"
    )
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoTrackInfo {
    pub index: usize,
    pub video_ordinal: usize,
    pub codec: String,
    pub width: i64,
    pub height: i64,
    pub attached_pic: bool,
    pub is_default: bool,
    pub title: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AudioTrackInfo {
    pub index: usize,
    pub audio_ordinal: usize,
    pub codec: String,
    pub channels: i64,
    pub channel_layout: Option<String>,
    pub bitrate_bps: Option<i64>,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    pub is_original: bool,
    // Keep the actual bits separate from classifications inferred from titles.
    #[serde(default)]
    pub comment_disposition: bool,
    #[serde(default)]
    pub visual_impaired_disposition: bool,
    pub is_commentary: bool,
    pub is_descriptive: bool,
    pub is_hearing_impaired: bool,
}

impl AudioTrackInfo {
    pub fn normalized_language(&self) -> String {
        self.language
            .as_deref()
            .map(normalize_language_code)
            .unwrap_or_else(|| "und".to_string())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubtitleTrackInfo {
    pub index: usize,
    pub sub_ordinal: usize,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub is_default: bool,
    /// The actual disposition, independent of title-based selection heuristics.
    #[serde(default)]
    pub forced_disposition: bool,
    #[serde(default)]
    pub comment_disposition: bool,
    #[serde(default)]
    pub hearing_impaired_disposition: bool,
    pub is_forced: bool,
    pub is_sdh: bool,
    pub is_commentary: bool,
    pub is_image_based: bool,
}

impl SubtitleTrackInfo {
    pub fn normalized_language(&self) -> String {
        self.language
            .as_deref()
            .map(normalize_language_code)
            .unwrap_or_else(|| "und".to_string())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackInventory {
    pub video: Vec<VideoTrackInfo>,
    pub audio: Vec<AudioTrackInfo>,
    pub subtitles: Vec<SubtitleTrackInfo>,
    pub has_container_title: bool,
}

fn disp_flag(stream: &Value, key: &str) -> bool {
    stream
        .get("disposition")
        .and_then(|d| d.get(key))
        .and_then(|v| v.as_i64())
        .unwrap_or(0)
        == 1
}

pub(crate) fn stream_tag(stream: &Value, key: &str) -> Option<String> {
    let tags = stream.get("tags")?.as_object()?;
    for (k, v) in tags {
        if k.eq_ignore_ascii_case(key) {
            if let Some(s) = v.as_str() {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

fn title_has_commentary(title: Option<&str>) -> bool {
    let Some(t) = title else { return false };
    let lower = t.to_lowercase();
    lower.contains("commentary")
        || lower.contains("director's comment")
        || lower.contains("directors comment")
        || lower.contains("cast comment")
        || lower.contains("crew comment")
        || lower.contains("rifftrax")
}

fn title_has_descriptive(title: Option<&str>) -> bool {
    let Some(t) = title else { return false };
    let lower = t.to_lowercase();
    lower.contains("audio description")
        || lower.contains("descriptive")
        || lower.contains("visually impaired")
        || lower.contains("(ad)")
        || lower.contains("[ad]")
        || lower.contains("dvs")
}

fn title_has_sdh(title: Option<&str>) -> bool {
    let Some(t) = title else { return false };
    let lower = t.to_lowercase();
    lower.contains("sdh")
        || lower.contains("hearing impaired")
        || lower.contains("closed caption")
        || lower.contains("(cc)")
        || lower.contains("[cc]")
        || lower.contains("(hi)")
        || lower.contains("[hi]")
        || lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == "sdh")
}

fn title_has_forced(title: Option<&str>) -> bool {
    let Some(t) = title else { return false };
    let lower = t.to_lowercase();
    lower.contains("forced") || lower.contains("signs & songs") || lower.contains("signs/songs")
}

/// Extract structured video, audio, and subtitle track inventory from raw FFprobe JSON.
pub fn parse_track_inventory(raw_json: &Value) -> TrackInventory {
    let mut inv = TrackInventory::default();

    inv.has_container_title = raw_json
        .get("format")
        .and_then(|f| f.get("tags"))
        .and_then(|t| t.as_object())
        .is_some_and(|tags| {
            tags.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("title")
                    && v.as_str().is_some_and(|s| !s.trim().is_empty())
            })
        });

    let Some(streams) = raw_json.get("streams").and_then(|v| v.as_array()) else {
        return inv;
    };

    let mut v_ord = 0usize;
    let mut a_ord = 0usize;
    let mut s_ord = 0usize;

    for (pos, s) in streams.iter().enumerate() {
        let codec_type = s.get("codec_type").and_then(|v| v.as_str()).unwrap_or("");
        let codec = s
            .get("codec_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_lowercase();
        let index = s
            .get("index")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(pos);
        let title = stream_tag(s, "title");
        let language = stream_tag(s, "language");

        match codec_type {
            "video" => {
                inv.video.push(VideoTrackInfo {
                    index,
                    video_ordinal: v_ord,
                    codec,
                    width: s.get("width").and_then(|v| v.as_i64()).unwrap_or(0),
                    height: s.get("height").and_then(|v| v.as_i64()).unwrap_or(0),
                    attached_pic: disp_flag(s, "attached_pic"),
                    is_default: disp_flag(s, "default"),
                    title,
                });
                v_ord += 1;
            }
            "audio" => {
                let is_commentary = disp_flag(s, "comment") || title_has_commentary(title.as_deref());
                let is_descriptive =
                    disp_flag(s, "visual_impaired") || title_has_descriptive(title.as_deref());
                let is_hearing_impaired = disp_flag(s, "hearing_impaired");
                let channels = s.get("channels").and_then(|v| v.as_i64()).unwrap_or(2);
                let channel_layout = s
                    .get("channel_layout")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                let bitrate_bps = s
                    .get("bit_rate")
                    .and_then(|v| v.as_str())
                    .and_then(|b| b.parse::<i64>().ok());

                inv.audio.push(AudioTrackInfo {
                    index,
                    audio_ordinal: a_ord,
                    codec,
                    channels,
                    channel_layout,
                    bitrate_bps,
                    language,
                    title,
                    is_default: disp_flag(s, "default"),
                    is_original: disp_flag(s, "original"),
                    comment_disposition: disp_flag(s, "comment"),
                    visual_impaired_disposition: disp_flag(s, "visual_impaired"),
                    is_commentary,
                    is_descriptive,
                    is_hearing_impaired,
                });
                a_ord += 1;
            }
            "subtitle" => {
                let is_forced = disp_flag(s, "forced") || title_has_forced(title.as_deref());
                let is_sdh = disp_flag(s, "hearing_impaired") || title_has_sdh(title.as_deref());
                let is_commentary = disp_flag(s, "comment") || title_has_commentary(title.as_deref());
                let is_image_based = is_image_subtitle_codec(&codec);

                inv.subtitles.push(SubtitleTrackInfo {
                    index,
                    sub_ordinal: s_ord,
                    codec,
                    language,
                    title,
                    is_default: disp_flag(s, "default"),
                    forced_disposition: disp_flag(s, "forced"),
                    comment_disposition: disp_flag(s, "comment"),
                    hearing_impaired_disposition: disp_flag(s, "hearing_impaired"),
                    is_forced,
                    is_sdh,
                    is_commentary,
                    is_image_based,
                });
                s_ord += 1;
            }
            _ => {}
        }
    }

    inv
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompatTrackMode {
    #[default]
    None,
    AacStereo,
    Aac51,
    Ac351,
    Eac351,
}

impl CompatTrackMode {
    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        match s.trim().to_lowercase().as_str() {
            "none" | "" => Ok(Self::None),
            "aac_stereo" => Ok(Self::AacStereo),
            "aac_51" => Ok(Self::Aac51),
            "ac3_51" => Ok(Self::Ac351),
            "eac3_51" => Ok(Self::Eac351),
            other => Err(format!(
                "Invalid addCompatTrack '{other}' (expected 'none', 'aac_stereo', 'aac_51', 'ac3_51', or 'eac3_51')"
            )),
        }
    }

    pub fn codec(&self) -> &'static str {
        match self {
            Self::None => "copy",
            Self::AacStereo | Self::Aac51 => "aac",
            Self::Ac351 => "ac3",
            Self::Eac351 => "eac3",
        }
    }

    pub fn target_channels(&self) -> i64 {
        match self {
            Self::None => 0,
            Self::AacStereo => 2,
            Self::Aac51 | Self::Ac351 | Self::Eac351 => 6,
        }
    }

    pub fn bitrate(&self) -> &'static str {
        match self {
            Self::None => "",
            Self::AacStereo => "192k",
            Self::Aac51 => "384k",
            Self::Ac351 => "640k",
            Self::Eac351 => "768k",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::None => "",
            Self::AacStereo => "Stereo (AAC)",
            Self::Aac51 => "5.1 (AAC)",
            Self::Ac351 => "5.1 (AC3)",
            Self::Eac351 => "5.1 (EAC3)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CompatPlacement {
    #[default]
    AfterPrimary,
    FirstDefault,
}

impl CompatPlacement {
    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        match s.trim().to_lowercase().as_str() {
            "after_primary" | "" => Ok(Self::AfterPrimary),
            "first_default" => Ok(Self::FirstDefault),
            other => Err(format!(
                "Invalid compatPlacement '{other}' (expected 'after_primary' or 'first_default')"
            )),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct AudioTrackFilterConfig {
    pub keep_languages: Vec<String>,
    pub fallback_keep_original: bool,
    pub remove_commentary: bool,
    pub remove_descriptive: bool,
    pub remove_codecs: Vec<String>,
    pub reorder_by_language: bool,
    pub set_default_first: bool,
    pub add_compat_track: CompatTrackMode,
    pub compat_placement: CompatPlacement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleDefaultMode {
    #[default]
    Preserve,
    ClearAll,
    FirstForced,
    First,
}

impl SubtitleDefaultMode {
    pub fn from_str_strict(s: &str) -> Result<Self, String> {
        match s.trim().to_lowercase().as_str() {
            "preserve" | "" => Ok(Self::Preserve),
            "clear_all" => Ok(Self::ClearAll),
            "first_forced" => Ok(Self::FirstForced),
            "first" => Ok(Self::First),
            other => Err(format!(
                "Invalid defaultMode '{other}' (expected 'preserve', 'clear_all', 'first_forced', or 'first')"
            )),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SubtitleTrackFilterConfig {
    pub keep_languages: Vec<String>,
    pub remove_image_subs: bool,
    pub remove_sdh: bool,
    pub remove_commentary: bool,
    pub keep_forced: bool,
    pub reorder_by_language: bool,
    pub default_mode: SubtitleDefaultMode,
    /// `"copy"` | `"srt"` | `"mov_text"`
    pub convert_text_to: String,
}

#[derive(Debug, Clone, Default)]
pub struct MetadataCleanupConfig {
    pub strip_container_title: bool,
    pub strip_all_container_meta: bool,
    pub strip_video_titles: bool,
    pub strip_audio_titles: bool,
    pub strip_subtitle_titles: bool,
    pub strip_chapters: bool,
    pub normalize_audio_titles: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TrackProcessingPlan {
    pub audio: Option<AudioTrackFilterConfig>,
    pub subtitles: Option<SubtitleTrackFilterConfig>,
    pub metadata: Option<MetadataCleanupConfig>,
}

impl TrackProcessingPlan {
    pub fn is_active(&self) -> bool {
        self.audio.is_some() || self.subtitles.is_some() || self.metadata.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct PlannedAudioOutput {
    pub source_stream_index: usize,
    pub source_language: Option<String>,
    pub source_title: Option<String>,
    pub source_channels: i64,
    pub source_codec: String,
    pub is_default: bool,
    pub is_original: bool,
    pub is_commentary: bool,
    pub is_descriptive: bool,
    pub is_hearing_impaired: bool,
    /// When `Some`, this is a newly synthesized compatibility track encoded with this mode.
    pub synthesized_compat: Option<CompatTrackMode>,
}

impl PlannedAudioOutput {
    fn normalized_title(&self, audio_mode: &str) -> String {
        let lang_code = self
            .source_language
            .as_deref()
            .map(normalize_language_code)
            .unwrap_or_else(|| "und".to_string());
        let (eff_codec, eff_ch) = match audio_mode {
            "aac_stereo" => ("AAC".to_string(), 2),
            "aac_51" => ("AAC".to_string(), self.source_channels.clamp(1, 6)),
            "opus" => ("Opus".to_string(), self.source_channels),
            _ => (codec_display_name(&self.source_codec), self.source_channels),
        };
        let mut clean_title = format!(
            "{} {} ({})",
            language_display_name(&lang_code),
            channel_label(eff_ch),
            eff_codec
        );
        if self.is_commentary {
            clean_title.push_str(" - Commentary");
        } else if self.is_descriptive {
            clean_title.push_str(" - Audio Description");
        }
        clean_title
    }

    /// Codec and channels used by verification and by subsequent filters in a Flow.
    pub fn encoded_format(&self, audio_mode: &str, track_plan_active: bool) -> (&str, i64) {
        match (self.synthesized_compat, audio_mode) {
            (Some(mode), _) => (mode.codec(), self.source_channels),
            (_, "aac_stereo") => ("aac", 2),
            (_, "aac_51") if track_plan_active => ("aac", self.source_channels.clamp(1, 6)),
            (_, "aac_51") => ("aac", 6),
            (_, "opus") => ("opus", self.source_channels),
            _ => (self.source_codec.as_str(), self.source_channels),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlannedSubtitleOutput {
    pub source_stream_index: usize,
    pub source_codec: String,
    pub is_default: bool,
    pub is_forced: bool,
    pub is_sdh: bool,
    pub is_commentary: bool,
    pub is_image_based: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ResolvedTrackMapping {
    pub primary_video_stream_index: Option<usize>,
    pub additional_video_stream_indices: Vec<usize>,
    pub audio_outputs: Vec<PlannedAudioOutput>,
    pub subtitle_outputs: Vec<PlannedSubtitleOutput>,
    pub notes: Vec<String>,
}

fn channel_label(channels: i64) -> &'static str {
    match channels {
        1 => "Mono",
        2 => "Stereo",
        6 => "5.1",
        8 => "7.1",
        _ => "Surround",
    }
}

fn codec_display_name(codec: &str) -> String {
    match normalize_audio_codec(codec).as_str() {
        "aac" => "AAC".to_string(),
        "ac3" => "AC3".to_string(),
        "eac3" => "EAC3".to_string(),
        "truehd" => "TrueHD".to_string(),
        "dts" => "DTS".to_string(),
        "flac" => "FLAC".to_string(),
        "opus" => "Opus".to_string(),
        other => other.to_uppercase(),
    }
}

/// Check if an audio track already satisfies a desired compatibility track profile.
pub fn audio_matches_compat(track: &AudioTrackInfo, mode: CompatTrackMode) -> bool {
    if track.is_commentary || track.is_descriptive {
        return false;
    }
    let codec = normalize_audio_codec(&track.codec);
    match mode {
        CompatTrackMode::None => true,
        CompatTrackMode::AacStereo => track.channels <= 2 && matches!(codec.as_str(), "aac" | "mp3" | "opus" | "ac3" | "eac3"),
        CompatTrackMode::Aac51 => track.channels <= 6 && codec == "aac",
        CompatTrackMode::Ac351 => track.channels <= 6 && codec == "ac3",
        CompatTrackMode::Eac351 => track.channels <= 6 && matches!(codec.as_str(), "eac3" | "ac3"),
    }
}

/// Shared primary audio track selection used by both `is_missing_compat_track` and
/// `resolve_track_mapping` so condition checks and track cleanup always agree on the primary track.
fn select_primary_audio_track<'a>(
    tracks: &[&'a AudioTrackInfo],
    preferred_languages: &[String],
) -> Option<&'a AudioTrackInfo> {
    let main_candidates: Vec<&AudioTrackInfo> = tracks
        .iter()
        .copied()
        .filter(|a| !a.is_commentary && !a.is_descriptive)
        .collect();
    let pool: &[&AudioTrackInfo] = if main_candidates.is_empty() {
        tracks
    } else {
        &main_candidates
    };
    pool.iter().copied().min_by_key(|a| {
        let lang_rank = if preferred_languages.is_empty() {
            0usize
        } else {
            preferred_languages
                .iter()
                .position(|l| l == &a.normalized_language())
                .unwrap_or(preferred_languages.len())
        };
        let aux_rank = if a.is_commentary || a.is_descriptive {
            1u8
        } else {
            0u8
        };
        (
            lang_rank,
            aux_rank,
            std::cmp::Reverse(a.channels),
            a.audio_ordinal,
        )
    })
}

/// Determine whether a track inventory is missing a compatibility audio track for its primary audio.
pub fn is_missing_compat_track(
    inv: &TrackInventory,
    mode: CompatTrackMode,
    preferred_languages: &[String],
) -> bool {
    if mode == CompatTrackMode::None || inv.audio.is_empty() {
        return false;
    }
    let candidates: Vec<&AudioTrackInfo> = inv
        .audio
        .iter()
        .filter(|a| {
            !a.is_commentary
                && !a.is_descriptive
                && (preferred_languages.is_empty()
                    || preferred_languages.contains(&a.normalized_language()))
        })
        .collect();
    let Some(primary) = select_primary_audio_track(&candidates, preferred_languages) else {
        return false;
    };
    let primary_lang = primary.normalized_language();
    let needs_compat = match mode {
        CompatTrackMode::None => false,
        CompatTrackMode::AacStereo => primary.channels > 2 || !audio_matches_compat(primary, mode),
        CompatTrackMode::Aac51 | CompatTrackMode::Ac351 | CompatTrackMode::Eac351 => {
            !audio_matches_compat(primary, mode)
        }
    };
    if !needs_compat {
        return false;
    }
    !inv.audio
        .iter()
        .any(|a| a.normalized_language() == primary_lang && audio_matches_compat(a, mode))
}

/// Resolve concrete FFmpeg stream mappings, dispositions, and compatibility tracks from a
/// `TrackInventory` and a `TrackProcessingPlan`.
pub fn resolve_track_mapping(
    inv: &TrackInventory,
    plan: &TrackProcessingPlan,
    target_container: &str,
    strip_all_subtitles: bool,
) -> ResolvedTrackMapping {
    let mut resolved = ResolvedTrackMapping::default();

    // Pick first non-attached video stream so cover art is never selected as primary video.
    let mut videos = inv.video.iter().filter(|v| !v.attached_pic).map(|v| v.index);
    resolved.primary_video_stream_index = videos.next();
    resolved.additional_video_stream_indices = videos.collect();

    // ── Audio planning ────────────────────────────────────────────────────────
    if let Some(acfg) = &plan.audio {
        let remove_codecs: Vec<String> = acfg
            .remove_codecs
            .iter()
            .map(|c| normalize_audio_codec(c))
            .collect();

        let mut kept: Vec<&AudioTrackInfo> = inv
            .audio
            .iter()
            .filter(|a| {
                if !acfg.keep_languages.is_empty()
                    && !acfg.keep_languages.contains(&a.normalized_language())
                {
                    return false;
                }
                if acfg.remove_commentary && a.is_commentary {
                    return false;
                }
                if acfg.remove_descriptive && a.is_descriptive {
                    return false;
                }
                if !remove_codecs.is_empty()
                    && remove_codecs.contains(&normalize_audio_codec(&a.codec))
                {
                    return false;
                }
                true
            })
            .collect();

        if kept.is_empty() && !inv.audio.is_empty() && acfg.fallback_keep_original {
            resolved.notes.push(
                "Audio filter matched 0 tracks; fallbackKeepOriginal preserved original audio tracks"
                    .to_string(),
            );
            kept = inv.audio.iter().collect();
        }

        if acfg.reorder_by_language && !kept.is_empty() {
            kept.sort_by_key(|a| {
                let lang_rank = if acfg.keep_languages.is_empty() {
                    0usize
                } else {
                    acfg.keep_languages
                        .iter()
                        .position(|l| l == &a.normalized_language())
                        .unwrap_or(acfg.keep_languages.len())
                };
                // Within the same language: main tracks before commentary/descriptive, higher channels first, original order tie-breaker
                let aux_rank = if a.is_commentary || a.is_descriptive { 1u8 } else { 0u8 };
                (lang_rank, aux_rank, std::cmp::Reverse(a.channels), a.audio_ordinal)
            });
        }

        let mut outputs: Vec<PlannedAudioOutput> = kept
            .iter()
            .map(|a| PlannedAudioOutput {
                source_stream_index: a.index,
                source_language: a.language.clone(),
                source_title: a.title.clone(),
                source_channels: a.channels,
                source_codec: a.codec.clone(),
                is_default: a.is_default,
                is_original: a.is_original,
                is_commentary: a.is_commentary,
                is_descriptive: a.is_descriptive,
                is_hearing_impaired: a.is_hearing_impaired,
                synthesized_compat: None,
            })
            .collect();

        // Optional synthesized compatibility track (e.g. AAC Stereo or AC3 5.1 alongside TrueHD/DTS)
        if acfg.add_compat_track != CompatTrackMode::None && !kept.is_empty() {
            if let Some(primary) = select_primary_audio_track(&kept, &acfg.keep_languages) {
                let primary_lang = primary.normalized_language();
                let existing_compat_stream = kept
                    .iter()
                    .copied()
                    .find(|a| {
                        a.normalized_language() == primary_lang
                            && audio_matches_compat(a, acfg.add_compat_track)
                    })
                    .map(|a| a.index);

                if let Some(compat_stream_idx) = existing_compat_stream {
                    // Honor requested compatPlacement even on idempotent re-runs when a matching
                    // compatibility track already exists so FirstDefault stays first/default.
                    if acfg.compat_placement == CompatPlacement::FirstDefault {
                        if let Some(pos) = outputs
                            .iter()
                            .position(|o| o.source_stream_index == compat_stream_idx)
                        {
                            if pos != 0 {
                                let existing = outputs.remove(pos);
                                outputs.insert(0, existing);
                            }
                        }
                    }
                } else {
                    let target_ch = acfg
                        .add_compat_track
                        .target_channels()
                        .min(primary.channels.max(1));
                    let compat_title = format!(
                        "{} {}",
                        language_display_name(&primary_lang),
                        acfg.add_compat_track.label()
                    );
                    let compat_out = PlannedAudioOutput {
                        source_stream_index: primary.index,
                        source_language: primary.language.clone(),
                        source_title: Some(compat_title),
                        source_channels: target_ch,
                        source_codec: acfg.add_compat_track.codec().to_string(),
                        is_default: acfg.compat_placement == CompatPlacement::FirstDefault,
                        is_original: false,
                        is_commentary: false,
                        is_descriptive: false,
                        is_hearing_impaired: false,
                        synthesized_compat: Some(acfg.add_compat_track),
                    };
                    match acfg.compat_placement {
                        CompatPlacement::FirstDefault => outputs.insert(0, compat_out),
                        CompatPlacement::AfterPrimary => {
                            let primary_pos = outputs
                                .iter()
                                .position(|o| o.source_stream_index == primary.index)
                                .unwrap_or(0);
                            outputs.insert((primary_pos + 1).min(outputs.len()), compat_out);
                        }
                    }
                    resolved.notes.push(format!(
                        "Adding {} compatibility audio track from stream 0:{} ({})",
                        acfg.add_compat_track.label(),
                        primary.index,
                        primary_lang
                    ));
                }
            }
        }

        if acfg.set_default_first && !outputs.is_empty() {
            for (i, a) in outputs.iter_mut().enumerate() {
                a.is_default = i == 0;
            }
        }

        resolved.audio_outputs = outputs;
    } else {
        resolved.audio_outputs = inv
            .audio
            .iter()
            .map(|a| PlannedAudioOutput {
                source_stream_index: a.index,
                source_language: a.language.clone(),
                source_title: a.title.clone(),
                source_channels: a.channels,
                source_codec: a.codec.clone(),
                is_default: a.is_default,
                is_original: a.is_original,
                is_commentary: a.is_commentary,
                is_descriptive: a.is_descriptive,
                is_hearing_impaired: a.is_hearing_impaired,
                synthesized_compat: None,
            })
            .collect();
    }

    // ── Subtitle planning ─────────────────────────────────────────────────────
    if strip_all_subtitles {
        resolved.subtitle_outputs.clear();
    } else if let Some(scfg) = &plan.subtitles {
        let is_mp4 = target_container.eq_ignore_ascii_case("mp4");
        let mut kept: Vec<&SubtitleTrackInfo> = inv
            .subtitles
            .iter()
            .filter(|s| {
                if !scfg.keep_languages.is_empty()
                    && !scfg.keep_languages.contains(&s.normalized_language())
                {
                    return false;
                }
                if (scfg.remove_image_subs || is_mp4) && s.is_image_based {
                    if is_mp4 && !scfg.remove_image_subs {
                        resolved.notes.push(format!(
                            "Bitmap subtitle stream 0:{} ({}) blocks MP4 output. Enable Remove image/bitmap subs or choose MKV",
                            s.index, s.codec
                        ));
                    }
                    return false;
                }
                if scfg.remove_sdh && s.is_sdh && !(scfg.keep_forced && s.is_forced) {
                    return false;
                }
                if scfg.remove_commentary && s.is_commentary {
                    return false;
                }
                if !scfg.keep_forced && s.is_forced {
                    return false;
                }
                true
            })
            .collect();

        if scfg.reorder_by_language && !kept.is_empty() {
            kept.sort_by_key(|s| {
                let lang_rank = if scfg.keep_languages.is_empty() {
                    0usize
                } else {
                    scfg.keep_languages
                        .iter()
                        .position(|l| l == &s.normalized_language())
                        .unwrap_or(scfg.keep_languages.len())
                };
                // Put forced first, then normal, then SDH, then commentary
                let kind_rank = if s.is_forced {
                    0u8
                } else if !s.is_sdh && !s.is_commentary {
                    1u8
                } else if s.is_sdh {
                    2u8
                } else {
                    3u8
                };
                (lang_rank, kind_rank, s.sub_ordinal)
            });
        }

        let mut outputs: Vec<PlannedSubtitleOutput> = kept
            .iter()
            .map(|s| PlannedSubtitleOutput {
                source_stream_index: s.index,
                source_codec: s.codec.clone(),
                is_default: s.is_default,
                is_forced: s.is_forced,
                is_sdh: s.is_sdh,
                is_commentary: s.is_commentary,
                is_image_based: s.is_image_based,
            })
            .collect();

        match scfg.default_mode {
            SubtitleDefaultMode::Preserve => {}
            SubtitleDefaultMode::ClearAll => {
                for s in &mut outputs {
                    s.is_default = false;
                }
            }
            SubtitleDefaultMode::First => {
                for (i, s) in outputs.iter_mut().enumerate() {
                    s.is_default = i == 0;
                }
            }
            SubtitleDefaultMode::FirstForced => {
                let first_forced_idx = outputs.iter().position(|s| s.is_forced);
                for (i, s) in outputs.iter_mut().enumerate() {
                    s.is_default = first_forced_idx == Some(i);
                }
            }
        }

        resolved.subtitle_outputs = outputs;
    } else {
        let is_mp4 = target_container.eq_ignore_ascii_case("mp4");
        resolved.subtitle_outputs = inv
            .subtitles
            .iter()
            .filter(|s| !(is_mp4 && s.is_image_based))
            .map(|s| PlannedSubtitleOutput {
                source_stream_index: s.index,
                source_codec: s.codec.clone(),
                is_default: s.is_default,
                is_forced: s.is_forced,
                is_sdh: s.is_sdh,
                is_commentary: s.is_commentary,
                is_image_based: s.is_image_based,
            })
            .collect();
    }

    resolved
}

impl ResolvedTrackMapping {
    /// Model the tracks the next encode will probe. Cleanup can remove a title-only
    /// classification, whereas an explicit disposition survives title removal.
    pub fn output_inventory(
        &self,
        input: &TrackInventory,
        plan: &TrackProcessingPlan,
        audio_mode: &str,
    ) -> TrackInventory {
        let metadata = plan.metadata.as_ref();
        let mut out = TrackInventory::default();
        for (i, src) in self.audio_outputs.iter().enumerate() {
            let original = input.audio.iter().find(|a| a.index == src.source_stream_index)
                .expect("resolved audio stream belongs to the input");
            let (codec, channels) = src.encoded_format(audio_mode, plan.is_active());
            let title = if src.synthesized_compat.is_some() {
                src.source_title.clone()
            } else if metadata.is_some_and(|m| m.normalize_audio_titles) {
                Some(src.normalized_title(audio_mode))
            } else if metadata.is_some_and(|m| m.strip_audio_titles) {
                None
            } else {
                src.source_title.clone()
            };
            let (comment, descriptive) = if plan.audio.is_some() {
                (src.is_commentary, src.is_descriptive)
            } else {
                (original.comment_disposition, original.visual_impaired_disposition)
            };
            out.audio.push(AudioTrackInfo {
                index: i,
                audio_ordinal: i,
                codec: codec.into(),
                channels,
                language: src.source_language.clone(),
                is_default: src.is_default,
                is_original: src.is_original,
                comment_disposition: comment,
                visual_impaired_disposition: descriptive,
                is_commentary: comment || title_has_commentary(title.as_deref()),
                is_descriptive: descriptive || title_has_descriptive(title.as_deref()),
                is_hearing_impaired: src.is_hearing_impaired,
                title,
                ..Default::default()
            });
        }
        for (i, src) in self.subtitle_outputs.iter().enumerate() {
            let mut sub = input.subtitles.iter().find(|s| s.index == src.source_stream_index)
                .expect("resolved subtitle stream belongs to the input").clone();
            sub.index = out.audio.len() + i;
            sub.sub_ordinal = i;
            sub.is_default = src.is_default;
            if plan.subtitles.is_some() {
                sub.forced_disposition = src.is_forced;
                sub.comment_disposition = src.is_commentary;
                sub.hearing_impaired_disposition = src.is_sdh;
            }
            if metadata.is_some_and(|m| m.strip_subtitle_titles) {
                sub.title = None;
            }
            sub.is_forced = sub.forced_disposition || title_has_forced(sub.title.as_deref());
            sub.is_commentary = sub.comment_disposition || title_has_commentary(sub.title.as_deref());
            sub.is_sdh = sub.hearing_impaired_disposition || title_has_sdh(sub.title.as_deref());
            out.subtitles.push(sub);
        }
        out
    }
}

fn compose_audio_disposition(a: &PlannedAudioOutput) -> String {
    let mut flags: Vec<&'static str> = Vec::new();
    if a.is_default {
        flags.push("default");
    }
    if a.is_original {
        flags.push("original");
    }
    if a.is_commentary {
        flags.push("comment");
    }
    if a.is_descriptive {
        flags.push("visual_impaired");
    }
    if a.is_hearing_impaired {
        flags.push("hearing_impaired");
    }
    if flags.is_empty() {
        "0".to_string()
    } else {
        flags.join("+")
    }
}

fn compose_subtitle_disposition(s: &PlannedSubtitleOutput) -> String {
    let mut flags: Vec<&'static str> = Vec::new();
    if s.is_default {
        flags.push("default");
    }
    if s.is_forced {
        flags.push("forced");
    }
    if s.is_sdh {
        flags.push("hearing_impaired");
    }
    if s.is_commentary {
        flags.push("comment");
    }
    if flags.is_empty() {
        "0".to_string()
    } else {
        flags.join("+")
    }
}

/// Append explicit stream mapping (`-map`), per-stream audio/subtitle codecs, dispositions, and
/// metadata cleanup flags to an FFmpeg argument vector.
pub fn append_track_and_metadata_ffmpeg_args(
    args: &mut Vec<String>,
    resolved: &ResolvedTrackMapping,
    plan: &TrackProcessingPlan,
    audio_mode: &str,
    target_container: &str,
) {
    // 1. Video mapping
    if let Some(v_idx) = resolved.primary_video_stream_index {
        args.extend(["-map".to_string(), format!("0:{v_idx}")]);
    } else {
        args.extend(["-map".to_string(), "0:V".to_string()]);
    }

    for index in &resolved.additional_video_stream_indices {
        args.extend(["-map".into(), format!("0:{index}")]);
    }

    // 2. Audio mappings
    for a in &resolved.audio_outputs {
        args.extend(["-map".to_string(), format!("0:{}", a.source_stream_index)]);
    }

    // 3. Subtitle mappings
    for s in &resolved.subtitle_outputs {
        args.extend(["-map".to_string(), format!("0:{}", s.source_stream_index)]);
    }

    // 4. Container-level metadata / chapter stripping (must come BEFORE stream-specific -metadata overrides)
    if let Some(mcfg) = &plan.metadata {
        if mcfg.strip_all_container_meta {
            args.extend(["-map_metadata".to_string(), "-1".to_string()]);
        } else if mcfg.strip_container_title {
            args.extend(["-metadata".to_string(), "title=".to_string()]);
        }
        if mcfg.strip_chapters {
            args.extend(["-map_chapters".to_string(), "-1".to_string()]);
        }
        if mcfg.strip_video_titles {
            args.extend(["-metadata:s:v:0".to_string(), "title=".to_string()]);
        }
    }

    // 5. Per-stream audio codecs, dispositions, and titles
    let norm_titles = plan
        .metadata
        .as_ref()
        .is_some_and(|m| m.normalize_audio_titles);
    let strip_audio_titles = plan
        .metadata
        .as_ref()
        .is_some_and(|m| m.strip_audio_titles);

    for (out_idx, a) in resolved.audio_outputs.iter().enumerate() {
        if let Some(compat) = a.synthesized_compat {
            args.extend([
                format!("-c:a:{out_idx}"),
                compat.codec().to_string(),
                format!("-ac:a:{out_idx}"),
                a.source_channels.max(1).to_string(),
                format!("-b:a:{out_idx}"),
                compat.bitrate().to_string(),
            ]);
            if let Some(lang) = &a.source_language {
                args.extend([format!("-metadata:s:a:{out_idx}"), format!("language={lang}")]);
            }
            if let Some(title) = &a.source_title {
                args.extend([format!("-metadata:s:a:{out_idx}"), format!("title={title}")]);
            }
        } else {
            match audio_mode {
                "aac_stereo" => {
                    args.extend([
                        format!("-c:a:{out_idx}"),
                        "aac".to_string(),
                        format!("-ac:a:{out_idx}"),
                        "2".to_string(),
                        format!("-b:a:{out_idx}"),
                        "192k".to_string(),
                    ]);
                }
                "aac_51" => {
                    args.extend([
                        format!("-c:a:{out_idx}"),
                        "aac".to_string(),
                        format!("-ac:a:{out_idx}"),
                        a.source_channels.clamp(1, 6).to_string(),
                        format!("-b:a:{out_idx}"),
                        "384k".to_string(),
                    ]);
                }
                "opus" => {
                    args.extend([
                        format!("-c:a:{out_idx}"),
                        "libopus".to_string(),
                        format!("-b:a:{out_idx}"),
                        "160k".to_string(),
                    ]);
                }
                _ => {
                    args.extend([format!("-c:a:{out_idx}"), "copy".to_string()]);
                }
            }
            if norm_titles {
                let clean_title = a.normalized_title(audio_mode);
                args.extend([
                    format!("-metadata:s:a:{out_idx}"),
                    format!("title={clean_title}"),
                ]);
            } else if strip_audio_titles {
                args.extend([format!("-metadata:s:a:{out_idx}"), "title=".to_string()]);
            }
        }

        if plan.audio.is_some() {
            args.extend([
                format!("-disposition:a:{out_idx}"),
                compose_audio_disposition(a),
            ]);
        }
    }

    // 6. Per-stream subtitle codecs, dispositions, and titles
    let strip_sub_titles = plan
        .metadata
        .as_ref()
        .is_some_and(|m| m.strip_subtitle_titles);
    let convert_text = plan
        .subtitles
        .as_ref()
        .map(|s| s.convert_text_to.as_str())
        .unwrap_or("copy");
    let is_mp4 = target_container.eq_ignore_ascii_case("mp4");

    for (out_idx, s) in resolved.subtitle_outputs.iter().enumerate() {
        let sub_codec = if is_mp4 {
            "mov_text"
        } else if s.is_image_based {
            "copy"
        } else {
            match convert_text {
                "srt" | "subrip" => "subrip",
                "mov_text" => "mov_text",
                _ => "copy",
            }
        };
        args.extend([format!("-c:s:{out_idx}"), sub_codec.to_string()]);

        if plan.subtitles.is_some() {
            args.extend([
                format!("-disposition:s:{out_idx}"),
                compose_subtitle_disposition(s),
            ]);
        }
        if strip_sub_titles {
            args.extend([format!("-metadata:s:s:{out_idx}"), "title=".to_string()]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_probe_json() -> Value {
        json!({
            "format": {
                "format_name": "matroska,webm",
                "tags": { "title": "Movie.2026.2160p.REMUX-GRP" }
            },
            "streams": [
                {
                    "index": 0,
                    "codec_type": "video",
                    "codec_name": "mjpeg",
                    "width": 600,
                    "height": 900,
                    "disposition": { "attached_pic": 1 }
                },
                {
                    "index": 1,
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 3840,
                    "height": 2160,
                    "disposition": { "default": 1, "attached_pic": 0 }
                },
                {
                    "index": 2,
                    "codec_type": "audio",
                    "codec_name": "truehd",
                    "channels": 8,
                    "tags": { "language": "eng", "title": "TrueHD Atmos 7.1" },
                    "disposition": { "default": 1 }
                },
                {
                    "index": 3,
                    "codec_type": "audio",
                    "codec_name": "ac3",
                    "channels": 2,
                    "tags": { "language": "eng", "title": "Director's Commentary" },
                    "disposition": { "default": 0, "comment": 1 }
                },
                {
                    "index": 4,
                    "codec_type": "audio",
                    "codec_name": "eac3",
                    "channels": 6,
                    "tags": { "language": "fra", "title": "French 5.1" },
                    "disposition": { "default": 0 }
                },
                {
                    "index": 5,
                    "codec_type": "subtitle",
                    "codec_name": "hdmv_pgs_subtitle",
                    "tags": { "language": "eng", "title": "English PGS" },
                    "disposition": { "default": 1, "forced": 0 }
                },
                {
                    "index": 6,
                    "codec_type": "subtitle",
                    "codec_name": "subrip",
                    "tags": { "language": "en", "title": "English (SDH)" },
                    "disposition": { "default": 0, "forced": 0 }
                },
                {
                    "index": 7,
                    "codec_type": "subtitle",
                    "codec_name": "subrip",
                    "tags": { "language": "eng", "title": "Forced" },
                    "disposition": { "default": 0, "forced": 1 }
                },
                {
                    "index": 8,
                    "codec_type": "subtitle",
                    "codec_name": "subrip",
                    "tags": { "language": "spa", "title": "Spanish" },
                    "disposition": { "default": 0, "forced": 0 }
                }
            ]
        })
    }

    #[test]
    fn normalizes_iso_639_1_and_2_languages() {
        assert_eq!(normalize_language_code("en-US"), "eng");
        assert_eq!(normalize_language_code("fra"), "fre");
        assert_eq!(normalize_language_code("fr"), "fre");
        assert_eq!(normalize_language_code("deu"), "ger");
        assert_eq!(normalize_language_code("ja"), "jpn");
        assert_eq!(parse_language_list("en, fr, eng"), vec!["eng", "fre"]);
    }

    #[test]
    fn filters_reorders_and_synthesizes_compat_audio_while_preserving_forced_sub_flag() {
        let inv = parse_track_inventory(&sample_probe_json());
        assert!(inv.has_container_title);
        assert_eq!(inv.audio.len(), 3);
        assert_eq!(inv.subtitles.len(), 4);
        assert!(inv.audio[1].is_commentary);
        assert!(inv.subtitles[0].is_image_based);
        assert!(inv.subtitles[1].is_sdh);
        assert!(inv.subtitles[2].is_forced);

        let plan = TrackProcessingPlan {
            audio: Some(AudioTrackFilterConfig {
                keep_languages: vec!["eng".into()],
                fallback_keep_original: true,
                remove_commentary: true,
                remove_descriptive: true,
                remove_codecs: vec![],
                reorder_by_language: true,
                set_default_first: true,
                add_compat_track: CompatTrackMode::AacStereo,
                compat_placement: CompatPlacement::AfterPrimary,
            }),
            subtitles: Some(SubtitleTrackFilterConfig {
                keep_languages: vec!["eng".into()],
                remove_image_subs: true,
                remove_sdh: true,
                remove_commentary: true,
                keep_forced: true,
                reorder_by_language: true,
                default_mode: SubtitleDefaultMode::ClearAll,
                convert_text_to: "copy".into(),
            }),
            metadata: Some(MetadataCleanupConfig {
                strip_container_title: true,
                normalize_audio_titles: true,
                ..Default::default()
            }),
        };

        let resolved = resolve_track_mapping(&inv, &plan, "mkv", false);
        // Primary video skips attached cover art at index 0 -> chooses index 1
        assert_eq!(resolved.primary_video_stream_index, Some(1));
        // Audio: TrueHD 7.1 (stream 2) + synthesized AAC Stereo (from stream 2), commentary & French dropped
        assert_eq!(resolved.audio_outputs.len(), 2);
        assert_eq!(resolved.audio_outputs[0].source_stream_index, 2);
        assert!(resolved.audio_outputs[0].synthesized_compat.is_none());
        assert!(resolved.audio_outputs[0].is_default);
        assert_eq!(resolved.audio_outputs[1].source_stream_index, 2);
        assert_eq!(resolved.audio_outputs[1].synthesized_compat, Some(CompatTrackMode::AacStereo));
        assert!(!resolved.audio_outputs[1].is_default);

        // Subtitles: only English Forced (stream 7) survives; PGS, SDH, Spanish dropped!
        assert_eq!(resolved.subtitle_outputs.len(), 1);
        assert_eq!(resolved.subtitle_outputs[0].source_stream_index, 7);
        assert!(!resolved.subtitle_outputs[0].is_default);
        assert!(resolved.subtitle_outputs[0].is_forced);

        let mut args = Vec::new();
        append_track_and_metadata_ffmpeg_args(&mut args, &resolved, &plan, "copy", "mkv");
        let joined = args.join(" ");
        assert!(joined.contains("-map 0:1"), "args: {joined}");
        assert!(joined.contains("-c:a:0 copy"), "args: {joined}");
        assert!(joined.contains("-c:a:1 aac -ac:a:1 2 -b:a:1 192k"), "args: {joined}");
        assert!(joined.contains("-disposition:a:0 default"), "args: {joined}");
        assert!(joined.contains("-disposition:a:1 0"), "args: {joined}");
        // Forced flag MUST be preserved even when defaultMode = clear_all!
        assert!(joined.contains("-disposition:s:0 forced"), "args: {joined}");
        assert!(joined.contains("-metadata title="), "args: {joined}");
    }

    #[test]
    fn fallback_keep_original_prevents_silent_output() {
        let inv = parse_track_inventory(&sample_probe_json());
        let plan = TrackProcessingPlan {
            audio: Some(AudioTrackFilterConfig {
                keep_languages: vec!["jpn".into()],
                fallback_keep_original: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let resolved = resolve_track_mapping(&inv, &plan, "mkv", false);
        assert_eq!(resolved.audio_outputs.len(), 3);
        assert!(!resolved.notes.is_empty());
    }

    #[test]
    fn compat_track_is_idempotent_when_stereo_already_exists() {
        let raw = json!({
            "streams": [
                { "index": 0, "codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080 },
                { "index": 1, "codec_type": "audio", "codec_name": "truehd", "channels": 8, "tags": { "language": "eng" } },
                { "index": 2, "codec_type": "audio", "codec_name": "aac", "channels": 2, "tags": { "language": "eng" } }
            ]
        });
        let inv = parse_track_inventory(&raw);
        assert!(!is_missing_compat_track(&inv, CompatTrackMode::AacStereo, &["eng".into()]));

        let plan = TrackProcessingPlan {
            audio: Some(AudioTrackFilterConfig {
                keep_languages: vec!["eng".into()],
                add_compat_track: CompatTrackMode::AacStereo,
                ..Default::default()
            }),
            ..Default::default()
        };
        let resolved = resolve_track_mapping(&inv, &plan, "mkv", false);
        assert_eq!(resolved.audio_outputs.len(), 2);
        assert!(resolved.audio_outputs.iter().all(|a| a.synthesized_compat.is_none()));
    }

    #[test]
    fn first_default_placement_is_preserved_for_existing_compat_track_on_rerun() {
        let raw = json!({
            "streams": [
                { "index": 0, "codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080 },
                { "index": 1, "codec_type": "audio", "codec_name": "aac", "channels": 2, "tags": { "language": "eng" }, "disposition": { "default": 1 } },
                { "index": 2, "codec_type": "audio", "codec_name": "truehd", "channels": 8, "tags": { "language": "eng" }, "disposition": { "default": 0 } }
            ]
        });
        let inv = parse_track_inventory(&raw);
        let plan = TrackProcessingPlan {
            audio: Some(AudioTrackFilterConfig {
                keep_languages: vec!["eng".into()],
                reorder_by_language: true,
                set_default_first: true,
                add_compat_track: CompatTrackMode::AacStereo,
                compat_placement: CompatPlacement::FirstDefault,
                ..Default::default()
            }),
            ..Default::default()
        };
        let resolved = resolve_track_mapping(&inv, &plan, "mkv", false);
        assert_eq!(resolved.audio_outputs.len(), 2);
        // Existing AAC stereo compat track must stay first and default on second cleanup pass.
        assert_eq!(resolved.audio_outputs[0].source_stream_index, 1);
        assert!(resolved.audio_outputs[0].is_default);
        assert_eq!(resolved.audio_outputs[1].source_stream_index, 2);
        assert!(!resolved.audio_outputs[1].is_default);
    }

    #[test]
    fn missing_compat_check_and_resolver_agree_on_language_priority() {
        let raw = json!({
            "streams": [
                { "index": 0, "codec_type": "video", "codec_name": "hevc", "width": 1920, "height": 1080 },
                { "index": 1, "codec_type": "audio", "codec_name": "aac", "channels": 2, "tags": { "language": "eng" } },
                { "index": 2, "codec_type": "audio", "codec_name": "truehd", "channels": 8, "tags": { "language": "und" } }
            ]
        });
        let inv = parse_track_inventory(&raw);
        let langs = vec!["eng".into(), "und".into()];
        // English is highest-priority language and already has AAC stereo, so check must NOT claim
        // a missing compat track when cleanup would also pick English and add nothing.
        assert!(!is_missing_compat_track(&inv, CompatTrackMode::AacStereo, &langs));
    }
}
