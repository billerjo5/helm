use super::*;
use serde_json::{json, Value};
use std::process::Command;

#[test]
fn reject_duplicate_keys_foreign_directories_and_concurrent_writers() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let list = root.join("manifest.json");
    let item = json!({"file":"first/season/file.mkv","size":12,"duration":1});
    let other = json!({"file":"second/season/file.mkv","size":12,"duration":1});
    fs::write(&list, json!([item, other]).to_string())?;
    assert!(manifest(&list).is_err());
    fs::write(&list, json!([item]).to_string())?;
    let mut entries = manifest(&list)?;
    assert!(claim(root, &entries).is_err());
    let out = root.join("out");
    directory(&out)?;
    let lock = claim(&out, &entries)?;
    assert!(claim(&out, &entries).is_err());
    drop(lock);
    entries[0].entry.size += 1;
    assert!(claim(&out, &entries).is_err());
    Ok(())
}

#[tokio::test]
async fn resume_after_publication_without_status_and_keep_damaged_candidates() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let dir = root.join("Season 1");
    directory(&dir)?;
    let src = dir.join("A,1.mkv");
    assert!(Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=s=128x96:r=8:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=1",
            "-c:v",
            "libx264",
            "-c:a",
            "aac",
            "-metadata:s:a:0",
            "language=eng"
        ])
        .arg(&src)
        .status()?
        .success());
    let original = fs::read(&src)?;
    let list = root.join("manifest.json");
    fs::write(
        &list,
        json!([{"file":"Season 1/A,1.mkv","size":original.len(),"duration":1}]).to_string(),
    )?;
    let baseline = root.join("previous.json");
    fs::write(&baseline,json!({"done":[{"episode":"Season 1/A,1.mkv","bytes":5000},{"episode":"other","bytes":8000,"elapsedSeconds":2}]}).to_string())?;
    let output = root.join("stage");
    let entries = manifest(&list)?;
    directory(&output)?;
    let lock = claim(&output, &entries)?;
    let mut attempts = 0;
    let finished = process(
        &entries[0],
        &output.join("episode-00001"),
        false,
        true,
        &mut attempts,
    )
    .await?
    .unwrap();
    drop(lock); // Interrupt here, before the first report write.
    let args = || BatchArgs {
        manifest: list.clone(),
        output: output.clone(),
        baseline: Some(baseline.clone()),
        max_new: None,
        ssim: false,
    };
    let status = || -> Result<Value> {
        Ok(serde_json::from_reader(File::open(
            output.join("Batch status.json"),
        )?)?)
    };
    run(args()).await?;
    let first = status()?;
    assert_eq!(first["done"][0]["alreadyComplete"], true);
    assert_eq!(first["done"][0]["id"], finished.receipt.id.to_string());
    assert_eq!(first["comparison"]["previousBytes"], 5000);
    assert_eq!(first["comparison"]["timedPairs"], 0);
    assert_eq!(
        first["comparison"]["currentBytes"],
        first["summary"]["totalOutputBytes"]
    );
    let csv = fs::read_to_string(output.join("Episode measurements.csv"))?;
    assert_eq!(csv.lines().count(), 2);
    assert!(csv.contains("\"Season 1/A,1.mkv\""));
    let mut damaged = fs::read(&finished.destination)?;
    damaged[0] ^= 1;
    fs::write(&finished.destination, &damaged)?;
    run(args()).await?;
    let second = status()?;
    assert_eq!(second["done"][0]["alreadyComplete"], false);
    assert_ne!(second["done"][0]["id"], first["done"][0]["id"]);
    assert_eq!(fs::read(finished.destination)?, damaged);
    assert_eq!(fs::read(src)?, original);
    Ok(())
}
