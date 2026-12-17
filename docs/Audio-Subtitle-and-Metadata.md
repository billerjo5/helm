# Audio, Subtitle & Metadata Management

Helm provides granular, track-level stream inspection, filtering, reordering, compatibility audio synthesis, disposition normalization, and metadata cleanup directly inside the composable FFmpeg pipeline.

## Language Normalization

All track condition and filter blocks normalize ISO 639-1 (2-letter), ISO 639-2/T, and ISO 639-2/B codes to canonical 3-letter ISO 639-2/B tags automatically:
- `en`, `en-US`, `eng`, `english` → `eng`
- `fr`, `fre`, `fra` → `fre`
- `de`, `ger`, `deu` → `ger`
- `ja`, `jp`, `jpn` → `jpn`
- `zh`, `chi`, `zho` → `chi`
- Unlabeled streams normalize to `und`.

---

## FFmpeg Track & Metadata Blocks

Place any combination of these blocks between `ffmpeg_begin` and `ffmpeg_execute` (note: track filter blocks generate explicit `-map 0:<idx>` stream arguments and cannot be combined with manual `-map` tokens in `ffmpeg_custom_args`).

### 1. `ffmpeg_audio_tracks` — Filter, Reorder & Synthesize Compat Audio
| Option | Default | Behavior |
|---|---|---|
| `keepLanguages` | `"eng, und"` | Comma-separated languages in priority order (blank keeps all). |
| `fallbackKeepOriginal` | `true` | Safety guardrail: if filtering matches 0 tracks, preserves original audio tracks instead of creating a silent file. |
| `removeCommentary` | `false` | Drops commentary tracks (detected via `disposition.comment=1` or commentary title keywords). |
| `removeDescriptive` | `false` | Drops audio description tracks (`disposition.visual_impaired=1` or AD/descriptive title keywords). |
| `removeCodecs` | `""` | Optional comma-separated codecs to drop (e.g. `truehd, dts`). |
| `reorderByLanguage` | `true` | Sorts kept tracks in `keepLanguages` priority order, with main tracks before auxiliary tracks and highest channel count first. |
| `setDefaultFirst` | `true` | Marks output audio track `0` as `default` and clears `default` on all remaining audio tracks while preserving other dispositions (`original`, `comment`, etc.). |
| `addCompatTrack` | `"none"` | Synthesizes a compatibility track alongside lossless/surround audio if missing: `aac_stereo` (2.0 @ 192k), `aac_51` (5.1 @ 384k), `ac3_51` (5.1 @ 640k), or `eac3_51` (5.1 @ 768k). **Idempotent:** skips synthesis if a matching track in the primary language already exists. |
| `compatPlacement` | `"after_primary"` | `after_primary` places the compat track right after the primary surround track; `first_default` places it at Track 0 / Default (preserved on repeated cleanup passes). |

### 2. `ffmpeg_subtitle_tracks` — Filter & Clean Subtitles
| Option | Default | Behavior |
|---|---|---|
| `keepLanguages` | `"eng, und"` | Comma-separated languages in priority order (blank keeps all). |
| `removeImageSubs` | `false` | Strips bitmap/image subtitles (`hdmv_pgs_subtitle`, `dvd_subtitle`, `dvb_subtitle`, `xsub`) that cause burn-in video transcoding on web clients. |
| `removeSdh` | `false` | Strips hearing-impaired / SDH / CC subtitles (preserves forced tracks if `keepForced` is enabled). |
| `removeCommentary` | `false` | Strips commentary subtitle tracks. |
| `keepForced` | `true` | Keeps Forced / Signs & Songs tracks. |
| `reorderByLanguage` | `true` | Orders by `keepLanguages` priority with Forced tracks first, then normal, then SDH/commentary. |
| `defaultMode` | `"clear_all"` | `preserve`, `clear_all`, `first_forced`, or `first`. **Always preserves the `forced` disposition flag** even when clearing `default`. |
| `convertTextTo` | `"copy"` | `copy`, `srt` (`subrip`), or `mov_text`. MP4 uses `mov_text` for text subtitles. If any bitmap subtitles remain after filtering, Helm stops before encoding. Enable **Remove image/bitmap subs** (`removeImageSubs`) to discard them or choose MKV to keep them. |

### 3. `ffmpeg_metadata` — Clean Titles & Metadata
| Option | Default | Behavior |
|---|---|---|
| `stripContainerTitle` | `true` | Clears noisy container title tags (e.g. `Movie.2026.2160p.REMUX-GRP`) while keeping language/chapter tags intact. |
| `stripAllContainerMeta` | `false` | Passes `-map_metadata -1` to wipe all container-level tags. |
| `stripVideoTitles` | `false` | Clears the video stream title tag. |
| `stripAudioTitles` | `false` | Clears audio stream title tags. |
| `stripSubtitleTitles` | `false` | Clears subtitle stream title tags. |
| `stripChapters` | `false` | Passes `-map_chapters -1` to strip chapter markers. |
| `normalizeAudioTitles` | `false` | Generates clean Plex/Jellyfin audio labels such as `English 7.1 (TrueHD)` or `English Stereo (AAC)`. |

### 4. `ffmpeg_loudnorm` — EBU R128 Audio Loudness Normalization
| Option | Default | Behavior |
|---|---|---|
| `targetI` | `-16.0` | Target integrated loudness in LUFS (`-70` to `-5`; typical values: `-16` streaming/mobile, `-23` broadcast). |
| `targetTp` | `-1.5` | Maximum true peak in dBTP (`-9` to `0`). |
| `targetLra` | `11.0` | Target loudness range in LU (`1` to `20`). |
| `dualPass` | `true` | Runs pass-1 measurement on `0:a:0` and injects measured parameters with `linear=true` on pass 2 (gracefully falls back to single-pass if measurement is non-finite or unavailable). |
| `fallbackAudioMode` | `"aac_51"` | Automatically upgrades audio encoding from `copy` to `aac_51`, `aac_stereo`, or `opus` so `-af loudnorm=...` never collides with stream copy. |

---

## Track Condition Blocks

- **`check_audio_tracks`:** Branch (`match` / `other`) on `missing_compat_stereo`, `missing_compat_51`, `max_channels_gt`, `has_commentary`, `has_unwanted_language`, or `track_count_gt`. Uses the exact same primary-track language priority as `ffmpeg_audio_tracks` so cleanup always satisfies the condition.
- **`check_subtitle_codec`:** Branch (`match` / `other`) on `has_image_subs`, `has_sdh`, `has_commentary`, `has_unwanted_language`, `has_codec`, or `has_any`.

---

## File Inspector Track View

Click any file in **Files** to open the File Inspector slide-over. Whenever `ffprobe` metadata is present, Helm renders a structured **Audio & Subtitle Tracks** breakdown showing:
- Container title banner (if present)
- Every audio track (`#index`, language, codec, channels, title, `default` / `commentary` / `AD` badges)
- Every subtitle track (`#index`, language, codec, title, `default` / `forced` / `bitmap` / `SDH` / `commentary` badges)

## Inspect a file before indexing

Choose **Files → Probe file**, select a library and source folder, then enter a relative file path. Helm applies the library exclusions and reads the file without adding it to the index or queue. Expand the FFprobe result to see every stream. When available, MKVToolNix provides a second track listing for comparison.

The CLI can read a local path or use the same server endpoint as the Files page. Source folders are numbered from zero.

```sh
helm ctl files probe ./sample.mkv --json
helm ctl files probe --library "$LIBRARY_ID" --source-index 0 "Season 1/Episode 1.mkv" --json
helm ctl files refresh-tracks ./sample.mkv --output ./sample-with-statistics.mkv
```

The last command requires mkvpropedit and enough free space for a full local copy. It verifies the resulting track statistics with FFprobe and refuses an existing destination. The source stays unchanged.
