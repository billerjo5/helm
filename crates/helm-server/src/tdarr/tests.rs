use super::*;
use crate::{auth, build_router, oidc, scanner::FolderWatchManager, BackupCoordinator};
use axum::http::StatusCode;
use base64::{engine::general_purpose::STANDARD, Engine};
use helm_core::LiveEvent;
use helm_db::Database;
use helm_worker::WorkerManager;
use tempfile::TempDir;
use tokio::sync::broadcast;

fn sample(id: &str) -> Value {
    json!({"_id":id,"name":format!("Test {id}"),"folder":"/example","cache":"/example-cache",
        "isDirectoryLibrary":true,"containerFilter":"mkv,mp4","processTranscodes":false,"processHealthChecks":false})
}

#[tokio::test]
async fn preview_apply_and_undo_are_atomic() {
    let dir = TempDir::new().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let db = Database::connect(&data_dir.join("helm.db")).await.unwrap();

    let (events_tx, _) = broadcast::channel::<LiveEvent>(64);
    let workers = WorkerManager::new(
        db.clone(),
        events_tx.clone(),
        data_dir.clone(),
        "test-lib-status".into(),
    )
    .await
    .unwrap();
    let watchers = FolderWatchManager::new(
        db.clone(),
        events_tx.clone(),
        Arc::new(|| {}),
        workers.clone(),
    );
    let state = AppState {
        db: db.clone(),
        workers,
        watchers,
        events: events_tx,
        runtime: crate::runtime::RuntimeContext::for_tests(&data_dir),
        data_dir,
        web_dir: None,
        started_at: Instant::now(),
        version: "test-lib-status".into(),
        login_limiter: auth::LoginRateLimiter::default(),
        backups: BackupCoordinator::default(),
        oidc_states: oidc::OidcStateStore::default(),
        auth_runtime: crate::auth::AuthRuntime::default(),
    };
    let app = build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}/api/v1");
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let client = reqwest::Client::new();
    let mut unnamed = sample("a");
    unnamed["name"] = json!("");
    unnamed["folderToFolderConversion"] = json!(true);
    unnamed["foldersToIgnore"] = json!(["/example/Extras", "samples"]);
    let mut health = sample("b");
    health["isDirectoryLibrary"] = json!(false);
    health["processHealthChecks"] = json!(true);
    health["ffmpegscan"] = json!(true);
    let preview = || {
        client.post(format!("{base}/tdarr/preview")).json(&json!({
        "source":"upload","data":STANDARD.encode(json!({"libraries":[unnamed,health]}).to_string())
    }))
    };
    let response = preview().send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let plan: Value = response.json().await.unwrap();
    assert_eq!(plan["items"].as_array().unwrap().len(), 2);
    assert_eq!(plan["items"][0]["name"], "Imported Tdarr library 1");
    assert!(db.list_libraries().await.unwrap().is_empty());
    assert_eq!(plan["items"][0]["requiresOutput"], true);
    assert_eq!(plan["items"][1]["healthChecks"], true);
    assert_eq!(plan["items"][1]["processing"], false);
    let select = |id: &str| {
        json!({"id":id,"sourcePaths":[dir.path().join(id)],"cacheDir":dir.path().join("cache"),
        "settingsOnly":id=="a","outputDir":(id=="a").then(||dir.path().join("out"))})
    };
    let apply = |plan: &Value| {
        client.post(format!("{base}/tdarr/apply")).json(&json!({
            "token":plan["token"],"items":[select("a"),select("b")]
        }))
    };
    for name in ["cache", "out", "a"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
    }
    assert_eq!(
        apply(&plan).send().await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    assert!(db.list_libraries().await.unwrap().is_empty());
    std::fs::create_dir(dir.path().join("b")).unwrap();
    // Even valid paths must not silently enable an unsupported workflow.
    let mut unchecked = select("a");
    unchecked["settingsOnly"] = json!(false);
    let refused = client
        .post(format!("{base}/tdarr/apply"))
        .json(&json!({"token": plan["token"], "items": [select("b"), unchecked]}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    assert!(refused.text().await.unwrap().contains("settings only"));
    assert!(db.list_libraries().await.unwrap().is_empty());

    for value in [Value::Null, json!(" ")] {
        let mut cleared = select("a");
        cleared["outputDir"] = value;
        let refused = client
            .post(format!("{base}/tdarr/apply"))
            .json(&json!({"token":plan["token"], "items":[cleared]}))
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
        assert!(refused.text().await.unwrap().contains("separate output"));
    }
    let batch: Value = apply(&plan)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let libs = db.list_libraries().await.unwrap();
    assert_eq!(libs.len(), 2);
    assert!(libs.iter().all(|lib| lib.paused
        && lib.staging_mode
        && !lib.scan_on_start
        && !lib.folder_watch
        && !lib.transcode_profile.enabled));
    assert_eq!(
        apply(&plan).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let imported = libs
        .iter()
        .find(|lib| !lib.exclude_patterns.is_empty())
        .unwrap();
    assert_eq!(
        imported.exclude_patterns[0],
        dir.path().join("a/Extras").to_string_lossy()
    );
    assert_eq!(imported.exclude_patterns[1], "samples");
    assert_eq!(
        imported.output_dir.as_deref(),
        dir.path().join("out").to_str()
    );
    let duplicate: Value = preview().send().await.unwrap().json().await.unwrap();
    assert!(duplicate["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["duplicate"] == true));
    let undone_ids: std::collections::HashSet<String> = libs.iter().map(|l| l.id.clone()).collect();
    let undo = |batch: &Value| {
        client
            .post(format!("{base}/tdarr/undo"))
            .json(&json!({"id":batch["id"]}))
    };
    assert!(undo(&batch).send().await.unwrap().status().is_success());
    assert!(db.list_libraries().await.unwrap().is_empty());
    assert_eq!(
        undo(&batch).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let deleted: Vec<Value> = client
        .get(format!("{base}/config-history"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let deleted_ids: std::collections::HashSet<String> = deleted
        .iter()
        .filter_map(|r| r["entityId"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(deleted_ids, undone_ids);
    assert!(deleted.iter().all(|r| r["summary"] == "Deleted"));

    let fresh: Value = preview().send().await.unwrap().json().await.unwrap();
    let second: Value = apply(&fresh)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let second_ids = db
        .tdarr_batch_ids(second["id"].as_str().unwrap())
        .await
        .unwrap();
    let lib = db.list_libraries().await.unwrap().pop().unwrap();
    db.update_library(
        &lib.id,
        helm_core::UpdateLibraryRequest {
            name: Some("Changed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        undo(&second).send().await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(db.list_libraries().await.unwrap().len(), 2);
    let deleted_after_conflict = db.deleted_configurations().await.unwrap();
    for id in &second_ids {
        assert!(!deleted_after_conflict.iter().any(|r| &r.entity_id == id));
    }
    // Recover one of the undone libraries from the recovery endpoint.
    let recoverable = deleted_after_conflict
        .iter()
        .find(|r| undone_ids.contains(&r.entity_id))
        .unwrap();
    let recovered = client
        .post(format!(
            "{base}/config-history/library/{}/{}/recover",
            recoverable.entity_id, recoverable.revision
        ))
        .json(&json!({"name": "Recovered Tdarr Lib"}))
        .send()
        .await
        .unwrap();
    assert!(recovered.status().is_success());
    let recovered_lib: Value = recovered.json().await.unwrap();
    assert_eq!(recovered_lib["name"], "Recovered Tdarr Lib");
    assert_eq!(recovered_lib["paused"], true);
    assert!(std::fs::read_dir(dir.path().join("a"))
        .unwrap()
        .next()
        .is_none());
    handle.abort();
}

#[tokio::test]
async fn archive_reads_only_config_and_rejects_bad_payloads() -> anyhow::Result<()> {
    use sqlx::{ConnectOptions, Connection};
    use std::io::{Cursor, Write};
    let temp = TempDir::new()?;
    let path = temp.path().join("db");
    let mut db = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .connect()
        .await?;
    for table in ["librarysettingsjsondb", "flowsjsondb", "apikeysjsondb"] {
        sqlx::query(&format!("CREATE TABLE {table}(json_data TEXT)"))
            .execute(&mut db)
            .await?;
    }
    sqlx::query("INSERT INTO librarysettingsjsondb VALUES(?)")
        .bind(sample("zip").to_string())
        .execute(&mut db)
        .await?;
    sqlx::query("INSERT INTO apikeysjsondb VALUES('intentionally invalid JSON')")
        .execute(&mut db)
        .await?;
    db.close().await?;
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    zip.start_file(
        "DB2/SQL/database.db",
        zip::write::SimpleFileOptions::default(),
    )?;
    zip.write_all(&std::fs::read(path)?)?;
    let catalog = source::load(source::Source::Upload {
        data: STANDARD.encode(zip.finish()?.into_inner()),
    })
    .await?;
    assert_eq!(catalog.libraries, [sample("zip")]);
    assert!(catalog.flows.is_empty());
    for payload in ["bad json", "PKbad zip", r#"{"libraries":[]}"#] {
        assert!(source::load(source::Source::Upload {
            data: STANDARD.encode(payload)
        })
        .await
        .is_err());
    }
    Ok(())
}

// Explicit opt-in for a disposable copy. No names, paths, plugin code or keys in test output.
#[tokio::test]
#[ignore]
async fn inspect_copied_archive() -> anyhow::Result<()> {
    let data = STANDARD.encode(std::fs::read(std::env::var("HELM_TEST_TDARR_ZIP")?)?);
    let catalog = source::load(source::Source::Upload { data }).await?;
    let mut blocked = 0;
    for lib in &catalog.libraries {
        let result = mapping::map_library(lib, &catalog.flows)
            .map_err(|_| anyhow::anyhow!("Mapping failed"))?;
        assert!(result.request.paused && result.request.staging_mode);
        blocked += usize::from(!result.blockers.is_empty());
    }
    println!(
        "{} libraries, {} flows, {} blocked workflows",
        catalog.libraries.len(),
        catalog.flows.len(),
        blocked
    );
    Ok(())
}

#[test]
fn remap_only_rooted_exclusions_and_refuse_ambiguous_mappings() {
    let mut req = mapping::map_library(&sample("win"), &[]).unwrap().request;
    req.source_paths = vec![r"D:\Movies".into()];
    req.exclude_patterns = vec![
        r"d:\movies\Extras".into(),
        "D:/Movies2/private".into(),
        "samples".into(),
    ];
    let new_root = "/media".to_string();
    assert!(remap_exclusions(&mut req, &[new_root.clone(), "/other".into()]).is_err());
    assert!(remap_exclusions(&mut req, &[new_root]).is_ok());
    assert_eq!(
        Path::new(&req.exclude_patterns[0]),
        Path::new("/media/Extras")
    );
    assert_eq!(
        &req.exclude_patterns[1..],
        ["D:/Movies2/private", "samples"]
    );
}
