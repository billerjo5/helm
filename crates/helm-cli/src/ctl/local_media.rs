use super::CtlOutput;
use anyhow::{ensure, Context, Result};
use helm_media::{build_mkvpropedit_command, probe_file, run_mkvpropedit, MkvPropEditOptions};
use std::path::{Path, PathBuf};
use tokio::{
    fs,
    sync::{mpsc, watch},
};

pub(super) async fn inspect(path: PathBuf, output: Option<PathBuf>) -> Result<CtlOutput> {
    let source = fs::canonicalize(&path)
        .await
        .with_context(|| format!("Cannot open {}", path.display()))?;
    ensure!(
        fs::metadata(&source).await?.is_file(),
        "Expected a regular local file"
    );
    let mut probe = probe_file(&source).await?;
    let mut displayed = source;
    if let Some(dest) = output {
        let mkv = |p: &Path| {
            p.extension()
                .and_then(|s| s.to_str())
                .is_some_and(|s| s.eq_ignore_ascii_case("mkv"))
        };
        ensure!(
            mkv(&displayed)
                && mkv(&dest)
                && probe
                    .container
                    .as_deref()
                    .is_some_and(|s| s.contains("matroska") || s == "mkv"),
            "Expected Matroska input and .mkv output"
        );
        ensure!(!fs::try_exists(&dest).await?, "Output already exists");
        let parent = dest
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let tmp = tempfile::Builder::new()
            .suffix(".mkv")
            .tempfile_in(fs::canonicalize(parent).await?)?;
        // Stream into the exclusively created handle, keeping its private permissions.
        let mut input = fs::File::open(&displayed).await?;
        let mut out = fs::File::from_std(tmp.reopen()?);
        tokio::io::copy(&mut input, &mut out).await?;
        out.sync_all().await?;
        drop(out);
        let options = MkvPropEditOptions {
            add_track_statistics_tags: true,
            ..Default::default()
        };
        let cmd = build_mkvpropedit_command(tmp.path(), "", &options, None)?
            .context("Missing statistics operation")?;
        let (log, _) = mpsc::unbounded_channel();
        let (_cancel, rx) = watch::channel(false);
        run_mkvpropedit(&cmd, true, log, rx).await?;
        probe = probe_file(tmp.path()).await?;
        let streams = probe.raw_json["streams"]
            .as_array()
            .context("No streams in edited file")?;
        ensure!(
            streams.iter().any(|s| s["tags"]
                .as_object()
                .is_some_and(|tags| tags.keys().any(|k| k == "BPS" || k.starts_with("BPS-")))),
            "No track statistics in output"
        );
        tmp.persist_noclobber(&dest)
            .context("Could not publish new file")?;
        displayed = dest;
        probe.raw_json["format"]["filename"] = serde_json::json!(displayed);
    }
    let human = format!(
        "{} · {} · video {} · audio {} · {} s",
        displayed.display(),
        probe.container.as_deref().unwrap_or("unknown"),
        probe.video_codec.as_deref().unwrap_or("none"),
        probe.audio_codecs.join(", "),
        probe
            .duration_secs
            .map(|s| s.to_string())
            .unwrap_or_else(|| "unknown".into())
    );
    Ok(CtlOutput {
        json: serde_json::to_value(probe)?,
        human,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn audio_only_refresh_preserves_original_and_refuses_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("audio.mkv");
        let output = dir.path().join("stats.mkv");
        assert!(tokio::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=duration=1",
                "-c:a",
                "aac"
            ])
            .arg(&input)
            .status()
            .await
            .unwrap()
            .success());
        let bytes = fs::read(&input).await.unwrap();
        let res = inspect(input.clone(), None).await.unwrap();
        assert!(res.json["videoCodec"].is_null());
        assert_eq!(res.json["audioCodecs"][0], "aac");
        let edited = inspect(input.clone(), Some(output.clone())).await.unwrap();
        assert_eq!(
            edited.json["rawJson"]["format"]["filename"],
            serde_json::json!(output)
        );
        let saved = fs::read(&output).await.unwrap();
        assert!(inspect(input.clone(), Some(output.clone())).await.is_err());
        assert_eq!(fs::read(input).await.unwrap(), bytes);
        assert_eq!(fs::read(output).await.unwrap(), saved);
    }
}
