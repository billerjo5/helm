use super::*;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProbeRequest {
    source_index: usize,
    relative_path: String,
}

pub(super) async fn probe(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(req): Json<ProbeRequest>,
) -> ApiResult<serde_json::Value> {
    let libraries = state.db.list_libraries().await?;
    let lib = libraries
        .iter()
        .find(|l| l.id == id)
        .ok_or_else(|| ApiError::not_found("Library not found"))?;
    tokio::time::timeout(Duration::from_secs(30), async {
        let path =
            scanner::probe_source_path(&libraries, lib, req.source_index, &req.relative_path)
                .await
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
        let before = fs::metadata(&path).await?;
        let info = helm_media::probe_file(&path)
            .await
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        let second = identify_tracks(&path).await;
        let after = fs::metadata(&path).await?;
        if before.len() != after.len() || before.modified()? != after.modified()? {
            return Err(ApiError::conflict(
                "Source changed during inspection. Try again.",
            ));
        }
        Ok(Json(json!({"probe":info,"mkvmerge":second})))
    })
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::GATEWAY_TIMEOUT,
            "Media inspection timed out".into(),
        )
    })?
}

// MKVToolNix is optional and supports a smaller set of formats than ffprobe.
async fn identify_tracks(path: &Path) -> Option<serde_json::Value> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("mkvmerge")
            .arg("-J")
            .arg(path)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut result: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;
    result
        .get_mut("tracks")
        .filter(|v| v.is_array())
        .map(|v| v.take())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn inspection_is_limited_to_regular_included_sources() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("media");
        let cache = base.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        let db = Database::connect(&dir.path().join("helm.db"))
            .await
            .unwrap();
        let lib = db
            .create_library(
                serde_json::from_value(json!({
                    "name":"Sample","cacheDir":cache,"sourcePaths":[base],"containerFilter":["mkv"]
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let libs = std::slice::from_ref(&lib);
        for path in ["cache/test.mkv", "test.txt", "../outside.mkv"] {
            std::fs::write(base.join(path), b"bad").unwrap();
            assert!(scanner::probe_source_path(libs, &lib, 0, path)
                .await
                .is_err());
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("outside.mkv"), base.join("link.mkv"))
                .unwrap();
            assert!(scanner::probe_source_path(libs, &lib, 0, "link.mkv")
                .await
                .is_err());
        }
        let target = base.join("two.mkv");
        assert!(tokio::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=size=32x32:d=0.2",
                "-map",
                "0:v",
                "-map",
                "0:v",
                "-c:v",
                "mpeg4"
            ])
            .arg(&target)
            .status()
            .await
            .unwrap()
            .success());
        let path = scanner::probe_source_path(libs, &lib, 0, "two.mkv")
            .await
            .unwrap();
        let summary = helm_media::probe_file(&path).await.unwrap();
        assert_eq!(summary.raw_json["streams"].as_array().unwrap().len(), 2);
        if let Some(tracks) = identify_tracks(&path).await {
            assert_eq!(tracks.as_array().unwrap().len(), 2);
        }
    }
}
