//! Server-cache admission control shared by embedded, direct and relay transcodes.
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;
use tokio::sync::Mutex;

use anyhow::Result;
use futures_util::{stream, StreamExt};
use helm_core::Library;
use helm_db::Database;
use serde::Serialize;

use crate::WorkerManager;

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheCapacity {
    pub cache_dir: String,
    pub library_ids: Vec<String>,
    pub max_staged_files: u32,
    pub min_cache_free_mib: u32,
    pub available_bytes: Option<u64>,
    pub staged: i64,
    pub processing: i64,
    pub blocked_reason: Option<&'static str>,
}

impl CacheCapacity {
    fn update_reason(&mut self) {
        self.blocked_reason = if self.max_staged_files > 0
            && self.staged + self.processing >= i64::from(self.max_staged_files)
        {
            Some("Pending output limit reached")
        } else if self.min_cache_free_mib > 0 {
            match self.available_bytes {
                None => Some("Cannot read cache free space"),
                Some(bytes) if bytes <= u64::from(self.min_cache_free_mib) * 1_048_576 => {
                    Some("Cache free space at or below reserve")
                }
                _ => None,
            }
        } else {
            None
        };
    }
}

fn enabled(lib: &Library) -> bool {
    lib.max_staged_files != 0 || lib.min_cache_free_mib != 0
}

#[derive(Default)]
pub(super) struct CacheSamples(HashMap<String, (PathBuf, Option<u64>)>);

// The cache may be created by the first job. Measure its nearest existing parent
// and resolve the remaining components without creating directories on a read.
fn cache_sample(path: &Path) -> std::io::Result<(PathBuf, u64)> {
    let absolute = std::path::absolute(path)?;
    for ancestor in absolute.ancestors() {
        match std::fs::canonicalize(ancestor) {
            Ok(mut key) => {
                if !key.is_dir() {
                    return Err(std::io::ErrorKind::NotADirectory.into());
                }
                let mut volume = key.clone();
                for part in absolute.strip_prefix(ancestor).unwrap().components() {
                    match part {
                        Component::Normal(name) => key.push(name),
                        Component::ParentDir => {
                            key.pop();
                            if !key.starts_with(&volume) {
                                volume = key.clone();
                            }
                        }
                        _ => {}
                    }
                }
                return Ok((key, fs2::available_space(&volume)?));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if std::fs::symlink_metadata(ancestor).is_ok() {
                    return Err(err);
                }
            }
            Err(err) => return Err(err),
        }
    }
    Err(std::io::ErrorKind::NotFound.into())
}

#[derive(Default)]
pub(super) struct CacheSampler {
    paths: Mutex<HashMap<String, Weak<Mutex<()>>>>,
}

impl CacheSampler {
    async fn sample(&self, path: String) -> std::io::Result<(PathBuf, u64)> {
        let lock = {
            let mut paths = self.paths.lock().await;
            paths.retain(|_, weak| weak.strong_count() > 0);
            let entry = paths.entry(path.clone()).or_default();
            entry.upgrade().unwrap_or_else(|| {
                let lock = Arc::new(Mutex::new(()));
                *entry = Arc::downgrade(&lock);
                lock
            })
        };
        // A timeout does not interrupt statvfs. Keep the permit inside the blocking
        // operation so repeated dashboard reads and dispatch ticks cannot pile up.
        let guard = lock.lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            cache_sample(Path::new(&path))
        })
        .await?
    }

    pub async fn read(&self, libraries: &[Library]) -> CacheSamples {
        if !libraries.iter().any(enabled) {
            return CacheSamples::default();
        }
        let paths: HashSet<_> = libraries.iter().map(|l| l.cache_dir.clone()).collect();
        let mut reads = stream::iter(paths)
            .map(|path| async move {
                let read = self.sample(path.clone());
                let sample = match tokio::time::timeout(Duration::from_secs(2), read).await {
                    Ok(Ok((key, free))) => (key, Some(free)),
                    _ => (PathBuf::from(&path), None),
                };
                (path, sample)
            })
            .buffer_unordered(8);
        let mut samples = CacheSamples::default();
        while let Some((path, sample)) = reads.next().await {
            samples.0.insert(path, sample);
        }
        samples
    }
}

#[derive(Default)]
pub(super) struct Capacity {
    by_library: HashMap<String, usize>,
    caches: Vec<CacheCapacity>,
}

impl Capacity {
    pub async fn build(
        db: &Database,
        libraries: &[Library],
        samples: &CacheSamples,
    ) -> Result<Self> {
        let mut plan = Self::default();
        if !libraries.iter().any(enabled) {
            return Ok(plan);
        }
        let mut indices = HashMap::new();
        for lib in libraries {
            let Some((path, free)) = samples.0.get(&lib.cache_dir) else {
                // A new cache was configured during the filesystem read. Defer transcodes
                // until the next tick can account for all aliases of its directory.
                return Ok(Self {
                    by_library: libraries.iter().map(|l| (l.id.clone(), 0)).collect(),
                    caches: vec![CacheCapacity {
                        blocked_reason: Some("Refreshing cache settings"),
                        ..Default::default()
                    }],
                });
            };
            let index = *indices.entry(path).or_insert_with(|| {
                plan.caches.push(CacheCapacity {
                    cache_dir: path.to_string_lossy().into_owned(),
                    available_bytes: *free,
                    ..Default::default()
                });
                plan.caches.len() - 1
            });
            let cache = &mut plan.caches[index];
            cache.library_ids.push(lib.id.clone());
            plan.by_library.insert(lib.id.clone(), index);
            if lib.max_staged_files > 0
                && (cache.max_staged_files == 0 || lib.max_staged_files < cache.max_staged_files)
            {
                cache.max_staged_files = lib.max_staged_files;
            }
            cache.min_cache_free_mib = cache.min_cache_free_mib.max(lib.min_cache_free_mib);
            cache.available_bytes = cache.available_bytes.zip(*free).map(|(a, b)| a.min(b));
        }
        for (id, staged, processing) in db.staging_load().await? {
            if let Some(&i) = plan.by_library.get(&id) {
                plan.caches[i].staged += staged;
                plan.caches[i].processing += processing;
            }
        }
        for cache in &mut plan.caches {
            cache.update_reason();
        }
        Ok(plan)
    }

    pub fn allows(&self, id: &str) -> bool {
        self.by_library
            .get(id)
            .is_none_or(|&i| self.caches[i].blocked_reason.is_none())
    }

    // One shared budget across every node and both slot types in this dispatch tick.
    // The next tick recounts SQLite rows, including completions, failures and verdicts.
    pub fn reserve(&mut self, id: &str) {
        if let Some(&i) = self.by_library.get(id) {
            self.caches[i].processing += 1;
            self.caches[i].update_reason();
        }
    }
}

impl WorkerManager {
    pub async fn staging_capacity(&self) -> Result<Vec<CacheCapacity>> {
        let libs = self.db.list_libraries().await?;
        let samples = self.cache_sampler.read(&libs).await;
        let mut plan = Capacity::build(&self.db, &libs, &samples).await?;
        plan.caches
            .retain(|c| c.max_staged_files > 0 || c.min_cache_free_mib > 0);
        Ok(plan.caches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_is_inclusive_and_unreadable_space_fails_closed() {
        let mut cache = CacheCapacity {
            min_cache_free_mib: 1,
            ..Default::default()
        };
        for (free, blocked) in [
            (None, true),
            (Some(0), true),
            (Some(1_048_576), true),
            (Some(1_048_577), false),
        ] {
            cache.available_bytes = free;
            cache.update_reason();
            assert_eq!(cache.blocked_reason.is_some(), blocked);
        }
        cache.min_cache_free_mib = 0;
        cache.available_bytes = None;
        cache.update_reason();
        assert!(cache.blocked_reason.is_none());
    }

    #[tokio::test]
    async fn reservations_are_shared_across_aliases_and_isolated_from_other_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::connect(&tmp.path().join("db")).await.unwrap();
        let cache = tmp.path().join("cache");
        assert!(!cache.exists());
        assert_eq!(
            cache_sample(&cache).unwrap().0,
            cache_sample(&cache.join("../cache")).unwrap().0
        );
        let mut libs = Vec::new();
        for (name, path, limit) in [
            ("first", cache.clone(), 2),
            ("second", cache.join("../cache"), 1),
            ("third", tmp.path().join("other"), 0),
        ] {
            libs.push(
                db.create_library(
                    serde_json::from_value(serde_json::json!({
                        "name": name, "sourcePaths": [tmp.path()], "cacheDir": path,
                        "maxStagedFiles": limit, "minCacheFreeMib": 1
                    }))
                    .unwrap(),
                )
                .await
                .unwrap(),
            );
        }
        let samples = CacheSampler::default().read(&libs).await;
        let mut plan = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(plan.allows(&libs[0].id));
        plan.reserve(&libs[0].id);
        assert!(!plan.allows(&libs[0].id) && !plan.allows(&libs[1].id));
        assert!(plan.allows(&libs[2].id));
        let next = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(next.allows(&libs[1].id));
    }
}
