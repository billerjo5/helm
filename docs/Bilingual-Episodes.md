# Bilingual episodes

Use **Libraries → Quick Profile → Apply Quick Preset → Bilingual episode** to stage MKV outputs for manual review. Clear any assigned Flow first. Applying this preset enables staging and disables auto-expiry. Finish active jobs and pending Flow handoffs and review staged files before switching into or out of the preset. While the preset is active, the scheduler rejects Flow automation items for this library, including items queued before the switch. Choose a different preset to edit encoder settings.

Start with copies. In a library, **Approve** can replace the source or publish to the configured output directory. **Reject** discards the staged candidate. To roll back a trial, pause processing, reject the trial outputs, restore the previous library settings and check the source hashes before resuming.

## What the preset keeps

- One video at its original dimensions, encoded with CPU libx265 at medium, CRF 14, 10-bit 4:2:0, AQ mode 3, SAO off and deblock −1/−1. Allow room for output growth.
- Japanese and English audio in source order (ja/jpn and en/eng), encoded to AAC at a target of 192 kb/s per track with channel counts preserved. The first Japanese track is the default, falling back to the first English track. Audio titles become Japanese AAC or English AAC. Other audio flags are cleared.
- English subtitles (en/eng) and enm subtitles whose title contains the standalone word “English”, ignoring case. Subtitle codecs, titles and flags are preserved.
- Chapters and attachments, including subtitle fonts.

Other audio and subtitles are dropped. Check the selected tracks before approval. Inputs need a positive duration and at least one matching audio track. Multiple video streams and embedded cover art are unsupported. Verification checks the container, video format and dimensions, ordered audio and subtitle signatures, flags, chapter count, attachment hashes and a maximum duration difference of one second. Encoder options such as CRF and target audio bitrate describe the command. Actual bitrates vary.

## Offline batch

The standalone command uses the same recipe and checks. It writes candidates and reports only. It has no approval step, never replaces an input and needs no running server. Install FFmpeg with 10-bit libx265 and ffprobe.

Create a JSON manifest. Each entry specifies a path, exact byte count and duration in seconds. Relative paths resolve from the manifest directory. The final directory name and filename form the unique episode key.

```json
[
  {"file":"Season 01/E01.mkv","size":850000000,"duration":1440.25},
  {"file":"Season 01/E02.mkv","size":870000000,"duration":1442.50}
]
```

Choose a dedicated empty output directory outside watched folders on a filesystem supporting hard links and file locks. Keep the manifest, inputs and optional baseline outside that directory.

```sh
helm batch --manifest episodes.json --output trial --max-new 1
helm batch --manifest episodes.json --output trial --ssim
helm batch --manifest episodes.json --output comparison --baseline "trial/Batch status.json"
```

Run the same command again after interruption. Helm locks the directory, checks the recipe and manifest, recomputes SHA-256 for source and output and verifies the staged media. It reconstructs reports from verified episode records even if a previous report write was interrupted. A missing or damaged output gets a fresh filename. Older candidates remain available for inspection. A changed manifest needs a new directory. Keep the directory private and leave the hidden marker, episode folders and verification records intact.

`--max-new` limits new encode attempts per invocation. A partial run can succeed. Compare verified and total counts to confirm completion. Failed episodes are recorded and the command exits with an error after processing the other episodes. `--ssim` adds a sampled video similarity measurement, including for previously verified episodes. It does not affect approval or the recorded encode time.

## Reports

Helm regenerates these files in the output directory. Copy them elsewhere before editing.

- **Batch status.json** contains the current verified rows, output paths, hashes, timings, optional SSIM, errors, totals and comparison data.
- **Episode measurements.csv** has one row per verified episode, in manifest order. Sizes use decimal MB. Elapsed time includes verification and excludes optional SSIM. Resume preserves the original measurements.
- **Season comparison.md** groups completed measurements by season and reports overall totals, extremes and errors. An optional earlier status file needs a `done` array with `episode`, `bytes` and optional `elapsedSeconds`. Only matching episode keys contribute to size comparisons. Time comparisons use matched pairs with measured times.
- **Batch log.txt** lists staging, reuse and errors for the current invocation.
