use super::{atomic_write, Completed, Episode, Receipt};
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::json;
use std::{collections::BTreeMap, fmt::Write, fs::File, path::Path};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Previous {
    episode: String,
    bytes: i64,
    elapsed_seconds: Option<f64>,
}

type Baseline = BTreeMap<String, Previous>;

pub(super) fn baseline(path: Option<&Path>) -> Result<Baseline> {
    #[derive(Deserialize)]
    struct Status {
        done: Vec<Previous>,
    }
    let mut out = Baseline::new();
    if let Some(path) = path {
        let status: Status = serde_json::from_reader(File::open(path)?)?;
        for row in status.done {
            ensure!(
                row.bytes > 0
                    && row
                        .elapsed_seconds
                        .is_none_or(|s| s.is_finite() && s >= 0.0),
                "Invalid baseline measurements"
            );
            ensure!(
                out.insert(row.episode.clone(), row).is_none(),
                "Duplicate baseline episode"
            );
        }
    }
    Ok(out)
}

#[derive(Default)]
pub(super) struct Results {
    pub done: Vec<Completed>,
    pub errors: BTreeMap<String, String>,
}

fn csv_name(s: &str) -> String {
    let prefix = if s.trim_start().starts_with(['=', '+', '-', '@']) {
        "'"
    } else {
        ""
    };
    format!("\"{prefix}{}\"", s.replace('"', "\"\""))
}

fn markdown(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace(['\r', '\n'], " ")
        .replace('|', "\\|")
}

fn ratio(a: f64, b: f64) -> f64 {
    if b > 0.0 {
        a / b
    } else {
        0.0
    }
}

#[derive(Default)]
struct Totals {
    count: usize,
    source: f64,
    output: i64,
    duration: f64,
    elapsed: f64,
}

impl Totals {
    fn add(&mut self, r: &Receipt) -> Result<()> {
        self.count += 1;
        self.source += r.source_bytes as f64;
        self.output = self
            .output
            .checked_add(r.bytes)
            .context("Batch exceeds supported byte count")?;
        self.duration += r.source_seconds;
        self.elapsed += r.elapsed_seconds;
        Ok(())
    }
    fn line(&self, name: &str, total: usize) -> String {
        format!(
            "| {} | {}/{} | {:.6} | {:.6} | {:.2}% | {:.3} | {:.4} | {:.3} | {:.2}% |\n",
            markdown(name),
            self.count,
            total,
            self.source / 1e9,
            self.output as f64 / 1e9,
            100.0 * ratio(self.source - self.output as f64, self.source),
            ratio(self.output as f64, self.count as f64) / 1e6,
            self.elapsed / 3600.0,
            ratio(self.elapsed, self.count as f64) / 60.0,
            100.0 * ratio(self.elapsed, self.duration)
        )
    }
}

impl Results {
    pub fn save(&self, root: &Path, episodes: &[Episode], prior: &Baseline) -> Result<()> {
        let mut all = Totals::default();
        let mut seasons = BTreeMap::new();
        for ep in episodes {
            let (n, _) = seasons
                .entry(ep.season.as_str())
                .or_insert((0, Totals::default()));
            *n += 1;
        }
        let mut csv = String::from(concat!(
            "Episode,Source MB,Output MB,Source minutes,",
            "Elapsed minutes including verification,FFmpeg-only minutes,Elapsed vs runtime\n"
        ));
        let mut log = String::new();
        let mut md = String::from(concat!(
            "# Season comparison\n\n",
            "| Season | Verified | Source GB | Output GB | Reduction | Mean MB |",
            " Elapsed hours | Mean minutes | Time/runtime |\n",
            "|---|---:|---:|---:|---:|---:|---:|---:|---:|\n"
        ));
        let mut pairs = 0;
        let mut timed = 0;
        let (mut old_bytes, mut new_bytes) = (0_i64, 0_i64);
        let (mut old_secs, mut new_secs) = (0.0, 0.0);
        for row in &self.done {
            let r = &row.receipt;
            all.add(r)?;
            let (season, _) = r.episode.split_once('/').unwrap();
            seasons.get_mut(season).unwrap().1.add(r)?;
            writeln!(
                csv,
                "{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.4}",
                csv_name(&r.episode),
                r.source_bytes as f64 / 1e6,
                r.bytes as f64 / 1e6,
                r.source_seconds / 60.0,
                r.elapsed_seconds / 60.0,
                r.encode_seconds / 60.0,
                r.elapsed_seconds / r.source_seconds
            )?;
            writeln!(
                log,
                "{} {} -> {}",
                if row.already_complete {
                    "Reverified"
                } else {
                    "Staged"
                },
                r.episode,
                row.destination.display()
            )?;
            if let Some(old) = prior.get(&r.episode) {
                pairs += 1;
                old_bytes = old_bytes
                    .checked_add(old.bytes)
                    .context("Baseline exceeds supported byte count")?;
                new_bytes += r.bytes;
                if let Some(secs) = old.elapsed_seconds.filter(|s| *s > 0.0) {
                    timed += 1;
                    old_secs += secs;
                    new_secs += r.elapsed_seconds;
                }
            }
        }
        for (name, (n, stats)) in seasons {
            md.push_str(&stats.line(name, n));
        }
        md.push_str(&all.line("All", episodes.len()));
        let summary = json!({
            "verifiedEpisodes":all.count, "totalEpisodes":episodes.len(),
            "totalOutputBytes":all.output, "totalOutputMB":all.output as f64/1e6,
            "meanOutputMB":ratio(all.output as f64,all.count as f64)/1e6,
            "timedEpisodes":all.count, "meanElapsedMinutes":ratio(all.elapsed,all.count as f64)/60.0,
            "totalElapsedHours":all.elapsed/3600.0, "elapsedToRuntime":ratio(all.elapsed,all.duration),
        });
        let change = |now: f64, old: f64| (old > 0.0).then(|| 100.0 * (now - old) / old);
        let size_change = change(new_bytes as f64, old_bytes as f64);
        let time_change = change(new_secs, old_secs);
        let comparison = json!({"matchedEpisodes":pairs,"previousBytes":old_bytes,"currentBytes":new_bytes,
            "sizeChangePct":size_change,"timedPairs":timed,"previousHours":old_secs/3600.0,
            "currentHours":new_secs/3600.0,"timeChangePct":time_change});
        if !prior.is_empty() {
            writeln!(md, "\n## Previous run\n\n{pairs} matching episodes.")?;
            if let Some(change) = size_change {
                writeln!(
                    md,
                    "\nOutput changed from {old_bytes} to {new_bytes} bytes ({change:+.2}%)."
                )?;
            }
            if let Some(change) = time_change {
                writeln!(md,"\nAcross {timed} timed pairs, elapsed time changed from {:.5} to {:.5} hours ({change:+.2}%).",old_secs/3600.0,new_secs/3600.0)?;
            }
        }
        let rows = self.done.iter().map(|r| &r.receipt);
        md.push('\n');
        for (label, row) in [
            ("Smallest", rows.clone().min_by_key(|r| r.bytes)),
            ("Largest", rows.clone().max_by_key(|r| r.bytes)),
            (
                "Fastest",
                rows.clone()
                    .min_by(|a, b| a.elapsed_seconds.total_cmp(&b.elapsed_seconds)),
            ),
            (
                "Slowest",
                rows.max_by(|a, b| a.elapsed_seconds.total_cmp(&b.elapsed_seconds)),
            ),
        ] {
            if let Some(r) = row {
                writeln!(
                    md,
                    "- {label} — {} ({:.3} MB, {:.3} min)",
                    markdown(&r.episode),
                    r.bytes as f64 / 1e6,
                    r.elapsed_seconds / 60.0
                )?;
            }
        }
        if !self.errors.is_empty() {
            md.push_str("\n## Errors\n\n");
        }
        for (key, message) in &self.errors {
            writeln!(md, "- {} — {}", markdown(key), markdown(message))?;
            writeln!(log, "Failed {key} — {message}")?;
        }
        let status = json!({"done":self.done,"errors":self.errors,"summary":summary,"comparison":comparison});
        atomic_write(&root.join("Episode measurements.csv"), csv.as_bytes())?;
        atomic_write(&root.join("Season comparison.md"), md.as_bytes())?;
        atomic_write(&root.join("Batch log.txt"), log.as_bytes())?;
        atomic_write(
            &root.join("Batch status.json"),
            &serde_json::to_vec_pretty(&status)?,
        )?;
        Ok(())
    }
}
