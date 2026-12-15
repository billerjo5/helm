//! Standalone, stage-only batches. Reports are projections of per-episode receipts,
//! never the authority for deciding whether a media file is safe to reuse.
mod reports;
#[cfg(test)]
mod tests;

use anyhow::{ensure, Context, Result};
use clap::Args;
use helm_core::{MediaEngine, NodeCapabilities, TranscodeProfile};
use helm_media::{
    measure_video_quality, probe_file, run_transcode, OutputPlan, QualityMeasureOptions,
    TrackProcessingPlan,
};
use helm_worker::staged_identity::{compute_staged_fingerprint as fingerprint, read_file_identity};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

#[derive(Args)]
pub struct BatchArgs {
    /// JSON array of {file, size (bytes), duration (seconds)}. Paths are relative to the manifest.
    #[arg(long)]
    manifest: PathBuf,
    /// Empty directory, or a previous run of this manifest.
    #[arg(long)]
    output: PathBuf,
    /// Earlier Batch status.json to compare by season and filename.
    #[arg(long)]
    baseline: Option<PathBuf>,
    /// Stop after this many new attempts. Verified results do not count.
    #[arg(long)]
    max_new: Option<usize>,
    /// Measure sampled SSIM against the source and include it in the status.
    #[arg(long)]
    ssim: bool,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    file: PathBuf,
    size: i64,
    duration: f64,
}

struct Episode {
    entry: Entry,
    key: String,
    season: String,
}

fn manifest(path: &Path) -> Result<Vec<Episode>> {
    let path = path.canonicalize()?;
    let entries: Vec<Entry> = serde_json::from_reader(File::open(&path)?)?;
    ensure!(!entries.is_empty(), "Empty episode manifest");
    let mut keys = HashSet::new();
    entries
        .into_iter()
        .map(|mut entry| {
            ensure!(
                entry.size > 0 && entry.duration.is_finite() && entry.duration > 0.0,
                "Invalid size or duration"
            );
            entry.file = path.parent().unwrap().join(entry.file);
            let component = |p: &Path| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.chars().any(char::is_control))
                    .map(str::to_owned)
            };
            let season = entry
                .file
                .parent()
                .and_then(component)
                .context("Missing season directory")?;
            let key = format!(
                "{season}/{}",
                component(&entry.file).context("Missing filename")?
            );
            ensure!(keys.insert(key.clone()), "Duplicate episode {key}");
            Ok(Episode { entry, key, season })
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    episode: String,
    id: Uuid,
    source_sha256: String,
    output_sha256: String,
    source_bytes: i64,
    source_seconds: f64,
    bytes: i64,
    elapsed_seconds: f64,
    encode_seconds: f64,
    ssim: Option<f64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Completed {
    #[serde(flatten)]
    receipt: Receipt,
    destination: PathBuf,
    already_complete: bool,
}

fn atomic_write(path: &Path, data: &[u8]) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    f.write_all(data)?;
    f.as_file().sync_all()?;
    f.persist(path)?;
    Ok(())
}

fn directory(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        fs::create_dir_all(path)?;
    }
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "Expected a real directory at {}",
        path.display()
    );
    Ok(())
}

fn claim(root: &Path, episodes: &[Episode]) -> Result<File> {
    // Pin episode numbers and recipe revision. Lock the immutable marker, not a
    // status file that is replaced on every checkpoint.
    let marker = root.join(".helm-batch");
    let expected = serde_json::to_vec(&(
        "bilingual-episode-v1",
        episodes.iter().map(|e| &e.entry).collect::<Vec<_>>(),
    ))?;
    if !marker.try_exists()? {
        ensure!(
            fs::read_dir(root)?.next().is_none(),
            "Use an empty batch directory"
        );
        let mut f = File::create_new(&marker)?;
        f.write_all(&expected)?;
        f.sync_all()?;
    }
    ensure!(
        fs::symlink_metadata(&marker)?.is_file(),
        "Invalid batch marker"
    );
    let mut file = File::open(&marker)?;
    file.try_lock()
        .context("Cannot acquire exclusive batch lock")?;
    let mut stored = Vec::new();
    file.read_to_end(&mut stored)?;
    ensure!(
        stored == expected,
        "Manifest or recipe changed. Use a new output directory"
    );
    Ok(file)
}

async fn process(
    ep: &Episode,
    dir: &Path,
    measure: bool,
    allow_new: bool,
    attempts: &mut usize,
) -> Result<Option<Completed>> {
    let receipt_path = dir.join("verified.json");
    if !allow_new && !receipt_path.try_exists()? {
        return Ok(None);
    }
    let start = Instant::now();
    let src = &ep.entry.file;
    let source = fingerprint(src).await?;
    ensure!(
        source.identity.size_bytes == ep.entry.size,
        "Source size differs from manifest"
    );
    let probe = probe_file(src).await?;
    let duration = probe.duration_secs.context("Missing duration")?;
    ensure!(
        (duration - ep.entry.duration).abs() <= 1.0,
        "Source duration differs from manifest"
    );
    let profile = TranscodeProfile::bilingual_episode();
    let tracks = TrackProcessingPlan::default();
    let plan = OutputPlan::new(&probe, &profile, &tracks)?;
    let destination = |id: Uuid| dir.join(format!("{id}.mkv"));
    let mut reused = None;
    if receipt_path.try_exists()? {
        ensure!(
            fs::symlink_metadata(&receipt_path)?.is_file(),
            "Invalid receipt path"
        );
        let r: Receipt = serde_json::from_reader(File::open(&receipt_path)?)?;
        let path = destination(r.id);
        if r.episode == ep.key
            && r.source_sha256 == source.sha256
            && r.source_bytes == ep.entry.size
            && (r.source_seconds - duration).abs() < 0.000001
            && r.elapsed_seconds >= r.encode_seconds
            && r.encode_seconds > 0.0
            && path.try_exists()?
        {
            let actual = fingerprint(&path).await?;
            if actual.sha256 == r.output_sha256 && actual.identity.size_bytes == r.bytes {
                plan.verify(&path, ep.entry.size).await?;
                ensure!(
                    read_file_identity(&path).await? == actual.identity,
                    "Output changed during verification"
                );
                reused = Some(r);
            }
        }
    }
    let already_complete = reused.is_some();
    let (_cancel, rx) = watch::channel(false);
    let mut receipt = if let Some(r) = reused {
        r
    } else {
        if !allow_new {
            return Ok(None);
        }
        *attempts += 1;
        directory(dir)?;
        let temp = tempfile::tempdir_in(dir)?;
        let candidate = temp.path().join("candidate.mkv");
        let (cmd, _) = plan.command(src, &candidate, &NodeCapabilities::default())?;
        let encode = Instant::now();
        run_transcode(
            &cmd,
            MediaEngine::Ffmpeg,
            Some(duration),
            mpsc::unbounded_channel().0,
            mpsc::unbounded_channel().0,
            rx.clone(),
        )
        .await
        .with_context(|| cmd.preview)?;
        let encode_seconds = encode.elapsed().as_secs_f64();
        let before = read_file_identity(&candidate).await?;
        plan.verify(&candidate, ep.entry.size).await?;
        let output = fingerprint(&candidate).await?;
        ensure!(
            output.identity == before && fingerprint(src).await? == source,
            "Media changed during encoding or verification"
        );
        let r = Receipt {
            episode: ep.key.clone(),
            id: Uuid::new_v4(),
            source_sha256: source.sha256,
            output_sha256: output.sha256,
            source_bytes: ep.entry.size,
            source_seconds: duration,
            bytes: output.identity.size_bytes,
            elapsed_seconds: start.elapsed().as_secs_f64(),
            encode_seconds,
            ssim: None,
        };
        // Publish without replacing any path. A crash after the link but before
        // checkpointing the status leaves a fully verifiable receipt and output.
        File::options().write(true).open(&candidate)?.sync_all()?;
        atomic_write(&receipt_path, &serde_json::to_vec_pretty(&r)?)?;
        fs::hard_link(&candidate, destination(r.id))
            .context("Cannot publish staged file without overwriting")?;
        r
    };
    let path = destination(receipt.id);
    if measure && receipt.ssim.is_none() {
        let opts = QualityMeasureOptions {
            vmaf_neg: false,
            cambi: false,
            scratch_dir: Some(dir.to_owned()),
            ..Default::default()
        };
        let metrics = measure_video_quality(
            src,
            &path,
            &probe,
            &opts,
            mpsc::unbounded_channel().0,
            mpsc::unbounded_channel().0,
            rx,
        )
        .await?;
        receipt.ssim = Some(metrics.ssim.context("SSIM unavailable")?.mean);
        ensure!(
            fingerprint(&path).await?.sha256 == receipt.output_sha256,
            "Output changed during quality review"
        );
        atomic_write(&receipt_path, &serde_json::to_vec_pretty(&receipt)?)?;
    }
    ensure!(
        read_file_identity(src).await? == source.identity,
        "Source changed during review"
    );
    Ok(Some(Completed {
        receipt,
        destination: path,
        already_complete,
    }))
}

pub async fn run(args: BatchArgs) -> Result<()> {
    let episodes = manifest(&args.manifest)?;
    directory(&args.output)?;
    let root = args.output.canonicalize()?;
    for path in episodes
        .iter()
        .map(|e| &e.entry.file)
        .chain([&args.manifest])
        .chain(&args.baseline)
    {
        ensure!(
            !path
                .canonicalize()
                .unwrap_or_else(|_| path.clone())
                .starts_with(&root),
            "Inputs must be outside the batch directory"
        );
    }
    let prior = reports::baseline(args.baseline.as_deref())?;
    let _lock = claim(&root, &episodes)?;
    let mut results = reports::Results::default();
    let mut attempts = 0;
    for (i, ep) in episodes.iter().enumerate() {
        let dir = root.join(format!("episode-{:05}", i + 1));
        if dir.try_exists()? {
            directory(&dir)?;
        }
        let allow = args.max_new.is_none_or(|n| attempts < n);
        match process(ep, &dir, args.ssim, allow, &mut attempts).await {
            Ok(Some(result)) => {
                println!(
                    "{} {}",
                    if result.already_complete {
                        "Reverified"
                    } else {
                        "Staged"
                    },
                    ep.key
                );
                results.done.push(result);
            }
            Ok(None) => continue,
            Err(err) => {
                eprintln!("{}: {err:#}", ep.key);
                results.errors.insert(ep.key.clone(), format!("{err:#}"));
            }
        }
        if i + 1 < episodes.len() {
            results.save(&root, &episodes, &prior)?;
        }
    }
    results.save(&root, &episodes, &prior)?;
    println!(
        "Verified {} of {} episodes",
        results.done.len(),
        episodes.len()
    );
    ensure!(
        results.errors.is_empty(),
        "{} episode(s) failed. See Batch status.json",
        results.errors.len()
    );
    Ok(())
}
