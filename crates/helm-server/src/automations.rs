use std::collections::HashMap;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use helm_core::{AutomationRecord, JobStatus, LiveEvent};
use helm_flow::{dispatch_integration, sanitize_integration_error, send_webhook};
use serde_json::json;
use tracing::{info, warn};

use crate::scanner::scan_library;
use crate::AppState;

pub fn validate_automation_request(
    trigger_type: &str,
    action_type: &str,
    target_library_id: Option<&str>,
    action_config: &serde_json::Value,
) -> Result<(), String> {
    if !matches!(trigger_type, "manual" | "interval" | "event") {
        return Err(format!(
            "Unsupported triggerType '{trigger_type}'; expected manual, interval, or event"
        ));
    }
    if !matches!(
        action_type,
        "scan_library"
            | "requeue_errors"
            | "queue_health_checks"
            | "http_webhook"
            | "notify_integration"
    ) {
        return Err(format!(
            "Unsupported actionType '{action_type}'; expected scan_library, requeue_errors, queue_health_checks, http_webhook, or notify_integration"
        ));
    }
    if matches!(
        action_type,
        "scan_library" | "requeue_errors" | "queue_health_checks"
    ) && target_library_id.map(str::trim).unwrap_or("").is_empty()
    {
        return Err(format!("Action '{action_type}' requires a targetLibraryId"));
    }
    if action_type == "http_webhook" {
        let url = action_config
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err("Webhook action requires actionConfig.url starting with http:// or https://".to_string());
        }
    }
    if action_type == "notify_integration" {
        let target = action_config
            .get("integrationId")
            .or_else(|| action_config.get("integrationName"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if target.is_empty() {
            return Err("Integration action requires actionConfig.integrationId or integrationName".to_string());
        }
    }
    Ok(())
}

pub async fn execute_automation(state: &AppState, auto: &AutomationRecord) -> Result<String> {
    let outcome = execute_automation_inner(state, auto).await;
    match &outcome {
        Ok(msg) => {
            let _ = state.db.record_automation_run(&auto.id, "ok", msg).await;
            info!(automation = %auto.name, message = %msg, "Automation executed");
        }
        Err(err) => {
            let msg = err.to_string();
            let _ = state.db.record_automation_run(&auto.id, "error", &msg).await;
            warn!(automation = %auto.name, error = %msg, "Automation failed");
        }
    }
    outcome
}

async fn execute_automation_inner(state: &AppState, auto: &AutomationRecord) -> Result<String> {
    match auto.action_type.as_str() {
        "scan_library" => {
            let lib_id = auto
                .target_library_id
                .as_deref()
                .ok_or_else(|| anyhow!("Missing target library"))?;
            let lib = state
                .db
                .get_library(lib_id)
                .await?
                .ok_or_else(|| anyhow!("Target library not found"))?;
            let fresh = auto
                .action_config
                .get("fresh")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let res = scan_library(&state.db, &state.events, &lib, fresh).await?;
            if res.added > 0 || res.updated > 0 {
                state.workers.notify_work();
            }
            Ok(format!(
                "Scanned '{}': {} files ({} added, {} updated, {} removed)",
                lib.name, res.scanned, res.added, res.updated, res.removed
            ))
        }
        "requeue_errors" => {
            let lib_id = auto
                .target_library_id
                .as_deref()
                .ok_or_else(|| anyhow!("Missing target library"))?;
            let count = {
                let _guard = state.workers.lock_state().await;
                state.db.requeue_error_files_in_library(lib_id).await?
            };
            if count > 0 {
                state.workers.notify_work();
            }
            Ok(format!("Requeued {count} error file(s)"))
        }
        "queue_health_checks" => {
            let lib_id = auto
                .target_library_id
                .as_deref()
                .ok_or_else(|| anyhow!("Missing target library"))?;
            let count = {
                let _guard = state.workers.lock_state().await;
                let locked = state.workers.locked_file_ids().await;
                state
                    .db
                    .queue_unscanned_health_in_library(lib_id, &locked)
                    .await?
            };
            if count > 0 {
                state.workers.notify_work();
            }
            Ok(format!("Queued {count} file(s) for health check"))
        }
        "http_webhook" => {
            let url = auto
                .action_config
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("Missing webhook URL"))?;
            let event_name = auto
                .action_config
                .get("eventName")
                .and_then(|v| v.as_str())
                .unwrap_or("helm.automation.triggered");
            send_webhook(
                url,
                event_name,
                json!({
                    "automationId": auto.id,
                    "automationName": auto.name,
                    "targetLibraryId": auto.target_library_id,
                }),
            )
            .await?;
            Ok(format!("Delivered webhook '{event_name}' to {url}"))
        }
        "notify_integration" => {
            let target = auto
                .action_config
                .get("integrationId")
                .or_else(|| auto.action_config.get("integrationName"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("Missing integrationId / integrationName"))?;
            let integ = match state.db.get_integration_with_secret(target).await? {
                Some(v) => v,
                None => state
                    .db
                    .get_integration_by_name_with_secret(target)
                    .await?
                    .ok_or_else(|| anyhow!("Integration '{target}' not found"))?,
            };
            if !integ.record.enabled {
                return Ok(format!(
                    "Skipped disabled integration '{}'",
                    integ.record.name
                ));
            }
            let event_name = auto
                .action_config
                .get("eventName")
                .and_then(|v| v.as_str())
                .unwrap_or("helm.automation.triggered");
            let msg = dispatch_integration(
                &integ,
                event_name,
                &format!("Automation '{}' triggered", auto.name),
                json!({
                    "automationId": auto.id,
                    "automationName": auto.name,
                    "targetLibraryId": auto.target_library_id,
                }),
            )
            .await;
            match msg {
                Ok(m) => {
                    let _ = state
                        .db
                        .record_integration_result(&integ.record.id, "ok", &m)
                        .await;
                    Ok(m)
                }
                Err(err) => {
                    let safe_err = sanitize_integration_error(
                        &err.to_string(),
                        &integ.record.url,
                        &integ.api_key,
                    );
                    let _ = state
                        .db
                        .record_integration_result(&integ.record.id, "error", &safe_err)
                        .await;
                    Err(anyhow!(safe_err))
                }
            }
        }
        other => Err(anyhow!("Unsupported automation action '{other}'")),
    }
}

pub fn spawn_automation_loops(state: AppState) {
    // 1. Interval trigger loop
    let interval_state = state.clone();
    tokio::spawn(async move {
        let mut last_runs: HashMap<String, Instant> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let Ok(list) = interval_state.db.list_automations().await else {
                continue;
            };
            for auto in list {
                if !auto.enabled || auto.trigger_type != "interval" {
                    continue;
                }
                let secs = auto
                    .trigger_config
                    .get("intervalSecs")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(3600)
                    .max(60);
                let due = last_runs
                    .get(&auto.id)
                    .map(|t| t.elapsed() >= Duration::from_secs(secs))
                    .unwrap_or(false);
                if due {
                    last_runs.insert(auto.id.clone(), Instant::now());
                    let st = interval_state.clone();
                    tokio::spawn(async move {
                        let _ = execute_automation(&st, &auto).await;
                    });
                } else {
                    last_runs.entry(auto.id.clone()).or_insert_with(Instant::now);
                }
            }
        }
    });

    // 2. Event trigger listener (reacts to job_finished & scan_status events)
    let event_state = state;
    tokio::spawn(async move {
        let mut rx = event_state.events.subscribe();
        let mut last_fired: HashMap<String, Instant> = HashMap::new();
        loop {
            let Ok(ev) = rx.recv().await else {
                tokio::time::sleep(Duration::from_secs(1)).await;
                rx = event_state.events.subscribe();
                continue;
            };
            let matched_event: Option<&'static str> = match &ev {
                LiveEvent::JobFinished { status, .. } if *status == JobStatus::Completed => {
                    Some("on_job_completed")
                }
                LiveEvent::JobFinished { status, .. } if *status == JobStatus::Failed => {
                    Some("on_job_failed")
                }
                LiveEvent::ScanStatus { running, added, .. } if !*running && *added > 0 => {
                    Some("on_scan_added")
                }
                _ => None,
            };
            let Some(ev_name) = matched_event else {
                continue;
            };

            let Ok(list) = event_state.db.list_automations().await else {
                continue;
            };
            for auto in list {
                if !auto.enabled || auto.trigger_type != "event" {
                    continue;
                }
                let want = auto
                    .trigger_config
                    .get("event")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if want != ev_name {
                    continue;
                }
                // Guard against feedback loops (e.g. scan_library triggered by on_scan_added)
                if ev_name == "on_scan_added" && auto.action_type == "scan_library" {
                    continue;
                }
                // Cooldown 15s per automation to prevent event storms
                if last_fired
                    .get(&auto.id)
                    .is_some_and(|t| t.elapsed() < Duration::from_secs(15))
                {
                    continue;
                }
                last_fired.insert(auto.id.clone(), Instant::now());
                let st = event_state.clone();
                tokio::spawn(async move {
                    let _ = execute_automation(&st, &auto).await;
                });
            }
        }
    });
}
