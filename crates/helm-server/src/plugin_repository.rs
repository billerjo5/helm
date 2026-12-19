//! Immutable, content-addressed catalog snapshots. Fetching never installs or executes a script.
use super::*;
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::sync::Mutex;

const KEY: &str = "plugin_repository_v1";
const MAX: usize = 4 * 1024 * 1024;
static WRITE: Mutex<()> = Mutex::const_new(());

#[derive(Default, Serialize, Deserialize)]
struct Catalog {
    pinned: Option<String>,
    snapshots: Vec<Vec<RegistryPluginEntry>>,
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pin: Option<String>,
    #[serde(default)]
    refresh: bool,
    #[serde(default)]
    reset: bool,
    entries: Option<Vec<RegistryPluginEntry>>,
}
pub(super) fn digest(entries: &[RegistryPluginEntry]) -> String {
    hex::encode(Sha256::digest(
        serde_json::to_vec(entries).expect("serializable registry entries"),
    ))
}

impl Catalog {
    async fn load(state: &AppState) -> Result<Self, ApiError> {
        match state.db.get_setting(KEY).await? {
            Some(raw) => serde_json::from_value(raw)
                .map_err(|_| ApiError::conflict("Invalid stored plugin catalog")),
            None => Ok(Self::default()),
        }
    }
    fn selected(&self) -> Option<&Vec<RegistryPluginEntry>> {
        self.snapshots
            .iter()
            .find(|s| self.pinned.as_ref().is_none_or(|p| digest(s) == *p))
    }
    fn add(&mut self, entries: Vec<RegistryPluginEntry>) -> Result<(), ApiError> {
        let mut slugs: HashSet<_> = helm_flow::curated_plugin_registry()
            .into_iter()
            .map(|e| e.slug)
            .collect();
        if entries.is_empty()
            || entries.len() > 1000
            || serde_json::to_vec(&entries)
                .map_err(ApiError::conflict)?
                .len()
                > MAX
        {
            return Err(ApiError::bad_request(
                "Expected 1 to 1000 entries, at most 4 MiB",
            ));
        }
        for entry in &entries {
            validate_plugin_slug(&entry.slug).map_err(ApiError::bad_request)?;
            if !slugs.insert(entry.slug.clone())
                || entry.runtime == PluginRuntime::Executable
                || entry.script.trim().is_empty()
                || entry.name.trim().is_empty()
                || !(1..=600).contains(&entry.timeout_secs)
            {
                return Err(ApiError::bad_request(format!(
                    "Duplicate, built-in or invalid plugin {}",
                    entry.slug
                )));
            }
        }
        let hash = digest(&entries);
        self.snapshots.retain(|s| digest(s) != hash);
        self.snapshots.insert(0, entries);
        if self.snapshots.len() > 6 {
            let mut end = self.snapshots.len() - 1;
            if self
                .pinned
                .as_ref()
                .is_some_and(|p| *p == digest(&self.snapshots[end]))
            {
                end -= 1;
            }
            self.snapshots.remove(end);
        }
        Ok(())
    }
    fn status(&self, state: &AppState) -> Value {
        let active = self.selected();
        let changed: Vec<_> = self
            .snapshots
            .first()
            .map(|latest| {
                let mut diff = Vec::new();
                for p in latest {
                    if !active.is_some_and(|set| {
                        set.iter().any(|q| {
                            p.slug == q.slug
                                && p.version == q.version
                                && p.script == q.script
                                && p.runtime == q.runtime
                        })
                    }) {
                        diff.push(json!({"slug":p.slug,"version":p.version}));
                    }
                }
                if let Some(current) = active {
                    for p in current {
                        if !latest.iter().any(|q| p.slug == q.slug) {
                            diff.push(json!({"slug":p.slug,"removed":true}));
                        }
                    }
                }
                diff
            })
            .unwrap_or_default();
        json!({"pinned":self.pinned,"current":active.map(|s|digest(s)),"latest":self.snapshots.first().map(|s|digest(s)),
          "revisions":self.snapshots.iter().map(|s|json!({"revision":digest(s),"count":s.len()})).collect::<Vec<_>>(),
          "changes":changed,"remote":std::env::var_os("HELM_PLUGIN_CATALOG_URL").is_some(),
          "directories":[state.data_dir.join("plugins")]})
    }
}
pub async fn registry(state: &AppState) -> Result<Vec<RegistryPluginEntry>, ApiError> {
    let mut result = helm_flow::curated_plugin_registry();
    let catalog = Catalog::load(state).await?;
    if let Some(extra) = catalog.selected() {
        result.extend(extra.iter().cloned());
    }
    Ok(result)
}
async fn fetch() -> Result<Vec<RegistryPluginEntry>, ApiError> {
    let address = std::env::var("HELM_PLUGIN_CATALOG_URL").map_err(|_| {
        ApiError::bad_request("Set HELM_PLUGIN_CATALOG_URL or import a catalog JSON file")
    })?;
    let client = reqwest::Client::builder()
        .https_only(true)
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| ApiError::conflict("Catalog client failed"))?;
    let mut res = client
        .get(address)
        .send()
        .await
        .map_err(|_| ApiError::conflict("Unable to read HTTPS catalog"))?;
    if !res.status().is_success() {
        return Err(ApiError::conflict(format!(
            "Catalog returned {}",
            res.status()
        )));
    }
    let mut data = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|_| ApiError::conflict("Incomplete catalog download"))?
    {
        if data.len() + chunk.len() > MAX {
            return Err(ApiError::bad_request("Catalog exceeds 4 MiB"));
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| ApiError::bad_request("Invalid plugin catalog JSON"))
}

pub async fn status(State(state): State<AppState>) -> ApiResult<Value> {
    Ok(Json(Catalog::load(&state).await?.status(&state)))
}
pub async fn update(State(state): State<AppState>, Json(change): Json<Change>) -> ApiResult<Value> {
    if [
        change.reset,
        change.refresh,
        change.entries.is_some(),
        change.pin.is_some(),
    ]
    .into_iter()
    .filter(|x| *x)
    .count()
        != 1
    {
        return Err(ApiError::bad_request("Choose one catalog action"));
    }
    let _guard = WRITE.lock().await;
    let mut catalog = Catalog::load(&state).await?;
    if change.reset {
        catalog = Catalog::default();
    } else if let Some(pin) = change.pin {
        if !pin.is_empty() && !catalog.snapshots.iter().any(|s| digest(s) == pin) {
            return Err(ApiError::bad_request("Unknown catalog revision"));
        }
        catalog.pinned = (!pin.is_empty()).then_some(pin);
    } else {
        let entries = match change.entries {
            Some(entries) => entries,
            None => fetch().await?,
        };
        catalog.add(entries)?;
    }
    state.db.set_setting(KEY, &json!(&catalog)).await?;
    Ok(Json(catalog.status(&state)))
}

pub fn start(state: AppState) {
    let Some(interval) = std::env::var("HELM_PLUGIN_REFRESH_HOURS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|h| (1..=8760).contains(h))
    else {
        return;
    };
    tokio::spawn(async move {
        loop {
            if let Err(error) = update(
                State(state.clone()),
                Json(Change {
                    refresh: true,
                    ..Change::default()
                }),
            )
            .await
            {
                tracing::warn!("Catalog refresh failed: {}", error.1);
            }
            tokio::time::sleep(Duration::from_secs(interval * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn catalog_preserves_pin_and_rejects_collisions() {
        let mut catalog = Catalog::default();
        let mut entry = helm_flow::curated_plugin_registry().remove(0);
        assert!(catalog.add(vec![entry.clone()]).is_err());
        entry.slug = "community-sample".into();
        assert!(catalog.add(vec![entry.clone(), entry.clone()]).is_err());
        assert!(catalog.add(vec![entry.clone()]).is_ok());
        let pin = digest(catalog.selected().unwrap());
        catalog.pinned = Some(pin.clone());
        for i in 1..=8 {
            entry.version = format!("new-{i}");
            assert!(catalog.add(vec![entry.clone()]).is_ok());
        }
        assert_eq!(catalog.snapshots.len(), 6);
        assert_eq!(digest(catalog.selected().unwrap()), pin);
        catalog.pinned = None;
        assert_eq!(catalog.selected().unwrap()[0].version, "new-8");
    }
}
