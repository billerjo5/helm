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
pub(super) struct CacheSamples {
    identities: HashMap<String, PathBuf>,
    available: HashMap<PathBuf, u64>,
}

// The cache may be created by the first job. Measure its nearest existing parent
// and resolve the remaining components without creating directories on a read.
fn cache_location(path: &Path) -> std::io::Result<(PathBuf, PathBuf)> {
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
                return Ok((key, volume));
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
struct PathReads {
    paths: Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>,
}

impl PathReads {
    async fn read<T: Send + 'static>(
        &self,
        path: PathBuf,
        probe: fn(&Path) -> std::io::Result<T>,
    ) -> Option<T> {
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
        // A timeout does not interrupt a filesystem syscall. Keep the permit in
        // the blocking operation so dispatch ticks and dashboard reads cannot pile up.
        tokio::time::timeout(Duration::from_secs(2), async move {
            let guard = lock.lock_owned().await;
            tokio::task::spawn_blocking(move || {
                let _guard = guard;
                probe(&path)
            })
            .await?
        })
        .await
        .ok()?
        .ok()
    }
}

#[derive(Default)]
pub(super) struct CacheSampler {
    // A stuck free-space check must never prevent resolving the next tick's aliases.
    locations: PathReads,
    space: PathReads,
}

impl CacheSampler {
    pub async fn read(&self, libraries: &[Library]) -> CacheSamples {
        if !libraries.iter().any(enabled) {
            return CacheSamples::default();
        }
        let paths: HashSet<_> = libraries.iter().map(|l| l.cache_dir.clone()).collect();
        let mut reads = stream::iter(paths)
            .map(|path| async move {
                let location = self
                    .locations
                    .read(PathBuf::from(&path), cache_location)
                    .await;
                (path, location)
            })
            .buffer_unordered(8);
        let mut samples = CacheSamples::default();
        let mut volumes = HashMap::new();
        while let Some((path, location)) = reads.next().await {
            if let Some((key, volume)) = location {
                samples.identities.insert(path, key.clone());
                volumes.insert(key, volume);
            }
        }

        // Probe each resolved cache once. A failed probe leaves its identity intact.
        let mut reads = stream::iter(volumes)
            .map(|(key, volume)| async move {
                (
                    key,
                    self.space
                        .read(volume, |path| fs2::available_space(path))
                        .await,
                )
            })
            .buffer_unordered(8);
        while let Some((key, free)) = reads.next().await {
            if let Some(free) = free {
                samples.available.insert(key, free);
            }
        }
        samples
    }
}

#[derive(Default)]
pub(super) struct Capacity {
    by_library: HashMap<String, usize>,
    caches: Vec<CacheCapacity>,
    global: Option<CacheCapacity>,
}

impl Capacity {
    pub async fn build(
        db: &Database,
        libraries: &[Library],
        samples: &CacheSamples,
    ) -> Result<Self> {
        let mut plan = Self::default();
        let limit = db
            .get_setting("max_pending_outputs")
            .await?
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or_default();
        let local = libraries.iter().any(enabled);
        if !local && limit == 0 {
            return Ok(plan);
        }
        if limit > 0 {
            plan.global = Some(CacheCapacity {
                cache_dir: "All library caches".into(),
                library_ids: libraries.iter().map(|lib| lib.id.clone()).collect(),
                max_staged_files: limit,
                ..Default::default()
            });
        }
        let mut indices = HashMap::new();
        for lib in libraries.iter().filter(|_| local) {
            let Some(path) = samples.identities.get(&lib.cache_dir) else {
                // An unresolved or newly configured path could alias any other cache.
                // Wait for a complete snapshot before granting any transcode slots.
                return Ok(Self {
                    global: None,
                    by_library: libraries.iter().map(|l| (l.id.clone(), 0)).collect(),
                    caches: vec![CacheCapacity {
                        cache_dir: lib.cache_dir.clone(),
                        library_ids: libraries.iter().map(|l| l.id.clone()).collect(),
                        blocked_reason: Some("Cannot identify shared cache directories"),
                        ..Default::default()
                    }],
                });
            };
            let index = *indices.entry(path).or_insert_with(|| {
                plan.caches.push(CacheCapacity {
                    cache_dir: path.to_string_lossy().into_owned(),
                    available_bytes: samples.available.get(path).copied(),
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
        }
        for (id, staged, processing) in db.staging_load().await? {
            if let Some(global) = &mut plan.global {
                global.processing += processing;
                global.staged += staged;
            }
            if let Some(&i) = plan.by_library.get(&id) {
                plan.caches[i].staged += staged;
                plan.caches[i].processing += processing;
            }
        }
        for cache in plan.caches.iter_mut().chain(&mut plan.global) {
            cache.update_reason();
        }
        Ok(plan)
    }

    // A pending-file override may never bypass a disk-space reserve.
    pub fn allows_automation(&self, id: &str, bypass_staging: bool) -> bool {
        if !bypass_staging {
            return self.allows(id);
        }
        self.by_library.get(id).is_none_or(|&i| {
            let cache = &self.caches[i];
            if cache.blocked_reason != Some("Pending output limit reached") {
                return cache.blocked_reason.is_none();
            }
            cache.min_cache_free_mib == 0 || cache.available_bytes.is_some_and(|bytes| {
                bytes > u64::from(cache.min_cache_free_mib) * 1_048_576
            })
        })
    }

    pub fn allows(&self, id: &str) -> bool {
        self.global
            .as_ref()
            .is_none_or(|c| c.blocked_reason.is_none())
            && self
                .by_library
                .get(id)
                .is_none_or(|&i| self.caches[i].blocked_reason.is_none())
    }

    // One shared budget across every node and both slot types in this dispatch tick.
    // The next tick recounts SQLite rows, including completions, failures and verdicts.
    pub fn reserve(&mut self, id: &str) {
        if let Some(global) = &mut self.global {
            global.processing += 1;
            global.update_reason();
        }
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
        plan.caches.retain(|c| {
            c.blocked_reason.is_some() || c.max_staged_files > 0 || c.min_cache_free_mib > 0
        });
        plan.caches.extend(plan.global);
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

    async fn fixture(tmp: &tempfile::TempDir) -> (Database, Vec<Library>) {
        let db = Database::connect(&tmp.path().join("db")).await.unwrap();
        let cache = tmp.path().join("cache");
        assert!(!cache.exists());
        assert_eq!(
            cache_location(&cache).unwrap().0,
            cache_location(&cache.join("../cache")).unwrap().0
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
        (db, libs)
    }

    #[tokio::test]
    async fn global_capacity_counts_independent_caches_even_without_local_limits() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, mut libs) = fixture(&tmp).await;
        for lib in &mut libs {
            lib.min_cache_free_mib = 0;
            lib.max_staged_files = 0;
        }
        db.set_setting("max_pending_outputs", &serde_json::json!(2))
            .await
            .unwrap();
        let mut plan = Capacity::build(&db, &libs, &CacheSamples::default())
            .await
            .unwrap();
        plan.reserve(&libs[0].id);
        assert!(plan.allows(&libs[2].id));
        plan.reserve(&libs[2].id);
        assert!(libs.iter().all(|lib| !plan.allows(&lib.id)));
        db.set_setting("max_pending_outputs", &serde_json::json!(0))
            .await
            .unwrap();
        let open = Capacity::build(&db, &libs, &CacheSamples::default())
            .await
            .unwrap();
        assert!(libs.iter().all(|lib| open.allows(&lib.id)));
    }

    #[tokio::test]
    async fn reservations_are_shared_across_aliases_and_isolated_from_other_caches() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, libs) = fixture(&tmp).await;
        let samples = CacheSampler::default().read(&libs).await;
        let mut plan = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(plan.allows(&libs[0].id));
        plan.reserve(&libs[0].id);
        assert!(!plan.allows(&libs[0].id) && !plan.allows(&libs[1].id));
        assert!(plan.allows(&libs[2].id));
        let next = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(next.allows(&libs[1].id));
    }

    #[tokio::test]
    async fn timed_out_space_probe_preserves_shared_limits_and_cache_isolation() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, mut libs) = fixture(&tmp).await;
        libs[1].min_cache_free_mib = 0;
        libs[1].max_staged_files = 0;
        let cache = tmp.path().join("cache");
        std::fs::create_dir(&cache).unwrap();
        let key = cache.canonicalize().unwrap();
        let sampler = CacheSampler::default();
        // Simulate a statvfs call still holding its permit after the previous tick.
        let busy = Arc::new(Mutex::new(()));
        let guard = busy.lock().await;
        sampler
            .space
            .paths
            .lock()
            .await
            .insert(key.clone(), Arc::downgrade(&busy));
        let samples = sampler.read(&libs).await;
        let plan = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert_eq!(plan.caches.len(), 2);
        assert_eq!(plan.caches[0].available_bytes, None);
        assert_eq!(
            plan.caches[0].blocked_reason,
            Some("Cannot read cache free space")
        );
        assert!(!plan.allows(&libs[0].id) && !plan.allows(&libs[1].id));
        assert!(plan.allows(&libs[2].id));

        // A count-only guard still shares slots when free space is unavailable.
        libs[0].min_cache_free_mib = 0;
        let mut plan = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(plan.allows(&libs[1].id));
        plan.reserve(&libs[1].id);
        plan.reserve(&libs[0].id);
        assert!(!plan.allows(&libs[0].id) && !plan.allows(&libs[1].id));
        assert!(plan.allows(&libs[2].id));

        drop(guard);
        libs[0].min_cache_free_mib = 1;
        let samples = sampler.read(&libs).await;
        assert!(samples.available.contains_key(&key));
        let plan = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(libs.iter().all(|l| plan.allows(&l.id)));
    }

    #[tokio::test]
    async fn unresolved_alias_defers_claims_until_all_identities_are_known() {
        let tmp = tempfile::tempdir().unwrap();
        let (db, mut libs) = fixture(&tmp).await;
        libs[0].max_staged_files = 0;
        libs[0].min_cache_free_mib = 0;
        let sampler = CacheSampler::default();
        std::fs::create_dir(tmp.path().join("cache")).unwrap();
        let busy = Arc::new(Mutex::new(()));
        let guard = busy.lock().await;
        sampler
            .locations
            .paths
            .lock()
            .await
            .insert(PathBuf::from(&libs[1].cache_dir), Arc::downgrade(&busy));
        let samples = sampler.read(&libs).await;
        assert!(samples.identities.contains_key(&libs[0].cache_dir));
        assert!(!samples.identities.contains_key(&libs[1].cache_dir));
        let plan = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(libs.iter().all(|l| !plan.allows(&l.id)));
        assert_eq!(plan.caches[0].cache_dir, libs[1].cache_dir);
        assert_eq!(plan.caches[0].library_ids.len(), libs.len());

        drop(guard);
        let samples = sampler.read(&libs).await;
        let mut plan = Capacity::build(&db, &libs, &samples).await.unwrap();
        assert!(libs.iter().all(|l| plan.allows(&l.id)));
        plan.reserve(&libs[0].id);
        assert!(!plan.allows(&libs[1].id));
        assert!(plan.allows(&libs[2].id));
    }
}
