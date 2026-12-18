//! Claim a single directory entry before unlinking. If a replacement wins
//! the rename race, put it back without overwriting another new arrival.
use crate::safety::pin_dir;
use anyhow::{ensure, Context, Result};
use std::path::Path;

#[cfg(unix)]
pub fn cache_identity(meta: &std::fs::Metadata) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    (meta.is_file() && meta.nlink() == 1).then(|| {
        format!(
            "{}:{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec()
        )
    })
}

#[cfg(not(unix))]
pub fn cache_identity(_: &std::fs::Metadata) -> Option<String> {
    None
}

pub fn discard_cache_entry(path: &Path, expected: &str) -> Result<()> {
    let (_guard, dir) = pin_dir(path.parent().context("Missing cache root")?, false)?;
    let target = dir.join(path.file_name().context("Missing cache filename")?);
    let matches = |p: &Path| {
        std::fs::symlink_metadata(p)
            .ok()
            .and_then(|m| cache_identity(&m))
            .as_deref()
            == Some(expected)
    };
    ensure!(matches(&target), "Cache entry changed");
    let private = tempfile::Builder::new()
        .prefix(".helm-discard-")
        .tempdir_in(&dir)?
        .keep();
    let payload = private.join("payload");
    let result = (|| -> Result<()> {
        std::fs::rename(&target, &payload)?;
        if !matches(&payload) || std::fs::remove_file(&payload).is_err() {
            let mut reserved = tempfile::TempPath::try_from_path(&payload)?;
            reserved.disable_cleanup(true);
            reserved
                .persist_noclobber(&target)
                .map_err(|err| err.error)
                .with_context(|| {
                    format!(
                        "Name occupied. Recover the preserved entry in {:?}",
                        private.file_name()
                    )
                })?;
            anyhow::bail!("Cache entry changed or could not be removed");
        }
        Ok(())
    })();
    let _ = std::fs::remove_dir(&private);
    result
}
