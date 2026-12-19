use std::collections::{HashMap, HashSet};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use chrono::{Datelike, Local, Timelike};
use helm_core::{AutomationRecord, AutomationRunRecord, JobStatus, LiveEvent};
use helm_flow::{dispatch_integration, sanitize_integration_error, send_webhook};
use serde_json::json;
use tracing::{info, warn};

use crate::cron::CronSchedule;
use crate::AppState;

static IN_FLIGHT_AUTOMATIONS: OnceLock<StdMutex<HashSet<String>>> = OnceLock::new();

fn in_flight_set() -> &'static StdMutex<HashSet<String>> {
    IN_FLIGHT_AUTOMATIONS.get_or_init(|| StdMutex::new(HashSet::new()))
}

struct InFlightGuard {
    automation_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = in_flight_set().lock() {
            set.remove(&self.automation_id);
        }
    }
}

pub fn effective_target_libraries(
    target_library_id: Option<&str>,
    target_library_ids: &[String],
) -> Vec<String> {
    let mut libs: Vec<String> = Vec::new();
    for id in target_library_ids {
        let t = id.trim();
        if !t.is_empty() && !libs.iter().any(|x| x == t) {
            libs.push(t.to_string());
        }
    }
    if let Some(single) = target_library_id.map(str::trim).filter(|s| !s.is_empty()) {
        if !libs.iter().any(|x| x == single) {
            libs.insert(0, single.to_string());
        }
    }
    libs
}

#[allow(clippy::too_many_arguments)]
pub fn validate_automation_request(
    trigger_type: &str,
    trigger_config: &serde_json::Value,
    action_type: &str,
    target_library_id: Option<&str>,
    target_library_ids: &[String],
    flow_id: Option<&str>,
    action_config: &serde_json::Value,
) -> Result<(), String> {
    if !matches!(
        trigger_type,
        "manual" | "interval" | "cron" | "startup" | "event"
    ) {
        return Err(format!(
            "Unsupported triggerType '{trigger_type}'; expected manual, interval, cron, startup, or event"
        ));
    }
    if trigger_type == "cron" {
        let expr = trigger_config
            .get("cron")
            .or_else(|| trigger_config.get("expression"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        CronSchedule::parse(expr)?;
    }
    if !matches!(
        action_type,
        "scan_library"
            | "requeue_errors"
            | "queue_health_checks"
            | "http_webhook"
            | "notify_integration"
            | "run_flow"
    ) {
        return Err(format!(
            "Unsupported actionType '{action_type}'; expected scan_library, requeue_errors, queue_health_checks, http_webhook, notify_integration, or run_flow"
        ));
    }
    let libs = effective_target_libraries(target_library_id, target_library_ids);
    if matches!(
        action_type,
        "scan_library" | "requeue_errors" | "queue_health_checks" | "run_flow"
    ) && libs.is_empty()
    {
        return Err(format!(
            "Action '{action_type}' requires at least one target library"
        ));
    }
    if action_type == "run_flow" {
        crate::automation_controls::validate_policy(action_config)?;
    }
    if action_type == "run_flow" && flow_id.map(str::trim).unwrap_or("").is_empty() {
        return Err("Action 'run_flow' requires a flowId".to_string());
    }
    if action_type == "http_webhook" {
        let url = action_config
            .get("url")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(
                "Webhook action requires actionConfig.url starting with http:// or https://"
                    .to_string(),
            );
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
            return Err(
                "Integration action requires actionConfig.integrationId or integrationName"
                    .to_string(),
            );
        }
    }
    Ok(())
}

pub async fn execute_automation(
    state: &AppState,
    auto: &AutomationRecord,
    trigger_source: &str,
) -> Result<(AutomationRunRecord, String)> {
    let libs = effective_target_libraries(
        auto.target_library_id.as_deref(),
        &auto.target_library_ids,
    );

    // Overlap guard (both in-memory for synchronous actions and DB-backed for async run_flow runs)
    let _in_flight_guard = if !auto.allow_overlap {
        let already_in_memory = {
            let mut set = in_flight_set().lock().unwrap_or_else(|e| e.into_inner());
            if set.contains(&auto.id) {
                true
            } else {
                set.insert(auto.id.clone());
                false
            }
        };
        if already_in_memory {
            let msg = "Skipped: previous run is still active (allowOverlap=false)".to_string();
            let run = state
                .db
                .create_automation_run(
                    &auto.id,
                    trigger_source,
                    "skipped_overlap",
                    &msg,
                    auto.flow_id.as_deref(),
                    &libs,
                    &auto.target_node_ids,
                    0,
                    true,
                )
                .await?;
            return Ok((run, msg));
        }
        let guard = InFlightGuard {
            automation_id: auto.id.clone(),
        };
        if state.db.has_running_automation_run(&auto.id).await? {
            let msg = "Skipped: previous run is still active (allowOverlap=false)".to_string();
            let run = state
                .db
                .create_automation_run(
                    &auto.id,
                    trigger_source,
                    "skipped_overlap",
                    &msg,
                    auto.flow_id.as_deref(),
                    &libs,
                    &auto.target_node_ids,
                    0,
                    true,
                )
                .await?;
            return Ok((run, msg));
        }
        Some(guard)
    } else {
        None
    };

    if auto.action_type == "run_flow" {
        return execute_run_flow_automation(state, auto, trigger_source, &libs).await;
    }

    let run = state
        .db
        .create_automation_run(
            &auto.id,
            trigger_source,
            "running",
            "Running automation",
            auto.flow_id.as_deref(),
            &libs,
            &auto.target_node_ids,
            0,
            false,
        )
        .await?;

    let outcome = execute_sync_automation_inner(state, auto, &libs).await;
    match outcome {
        Ok(msg) => {
            let _ = state.db.finish_automation_run(&run.id, "ok", &msg).await;
            let _ = state.db.record_automation_run(&auto.id, "ok", &msg).await;
            info!(automation = %auto.name, trigger = %trigger_source, message = %msg, "Automation executed");
            let mut updated = run;
            updated.status = "ok".to_string();
            updated.message = msg.clone();
            Ok((updated, msg))
        }
        Err(err) => {
            let msg = err.to_string();
            let _ = state.db.finish_automation_run(&run.id, "error", &msg).await;
            let _ = state.db.record_automation_run(&auto.id, "error", &msg).await;
            warn!(automation = %auto.name, trigger = %trigger_source, error = %msg, "Automation failed");
            Err(err)
        }
    }
}

async fn execute_run_flow_automation(
    state: &AppState,
    auto: &AutomationRecord,
    trigger_source: &str,
    libs: &[String],
) -> Result<(AutomationRunRecord, String)> {
    let flow_id = auto
        .flow_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing flowId for run_flow automation"))?;
    let flow = state
        .db
        .get_flow(flow_id)
        .await?
        .ok_or_else(|| anyhow!("Target flow '{flow_id}' not found"))?;
    if libs.is_empty() {
        return Err(anyhow!("No target libraries configured for run_flow automation"));
    }

    if matches!(auto.action_config["executionMode"].as_str(), Some("per_library" | "per_node")) {
        return crate::automation_notifications::launch(state, auto, trigger_source, libs, &flow).await;
    }
    let scope = auto
        .action_config
        .get("fileScope")
        .and_then(|v| v.as_str())
        .unwrap_or("queued");
    let files = state.db.list_files_for_automation_scope(libs, scope).await?;

    if files.is_empty() {
        let msg = format!(
            "Flow '{}' matched 0 file(s) across {} library(s) (scope: {})",
            flow.name,
            libs.len(),
            scope
        );
        let run = state
            .db
            .create_automation_run(
                &auto.id,
                trigger_source,
                "ok",
                &msg,
                Some(&flow.id),
                libs,
                &auto.target_node_ids,
                0,
                true,
            )
            .await?;
        let _ = state.db.record_automation_run(&auto.id, "ok", &msg).await;
        return Ok((run, msg));
    }

    let msg = format!(
        "Dispatched Flow '{}' for {} file(s) across {} library(s)",
        flow.name,
        files.len(),
        libs.len()
    );
    let run = state
        .db
        .enqueue_automation(
            &auto.id,
            trigger_source,
            &msg,
            &flow.id,
            libs,
            &auto.target_node_ids,
            scope,
            &files,
            &auto.action_config,
        )
        .await?;
    let _ = state
        .db
        .record_automation_run(&auto.id, "running", &msg)
        .await;
    state.workers.notify_work();
    info!(
        automation = %auto.name,
        flow = %flow.name,
        files = files.len(),
        trigger = %trigger_source,
        "Dispatched Flow automation run"
    );
    Ok((run, msg))
}

async fn execute_sync_automation_inner(
    state: &AppState,
    auto: &AutomationRecord,
    libs: &[String],
) -> Result<String> {
    match auto.action_type.as_str() {
        "scan_library" => {
            let fresh = auto
                .action_config
                .get("fresh")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut total_scanned = 0usize;
            let mut total_added = 0usize;
            let mut total_updated = 0usize;
            let mut total_removed = 0usize;
            let mut names = Vec::new();
            for lib_id in libs {
                let lib = state
                    .db
                    .get_library(lib_id)
                    .await?
                    .ok_or_else(|| anyhow!("Target library '{lib_id}' not found"))?;
                let res = state.watchers.scan_library(&lib.id, fresh).await?;
                total_scanned += res.scanned;
                total_added += res.added;
                total_updated += res.updated;
                total_removed += res.removed;
                names.push(lib.name);
            }
            if total_added > 0 || total_updated > 0 {
                state.workers.notify_work();
            }
            Ok(format!(
                "Scanned {}: {} files ({} added, {} updated, {} removed)",
                names.join(", "),
                total_scanned,
                total_added,
                total_updated,
                total_removed
            ))
        }
        "requeue_errors" => {
            let mut count = 0u64;
            {
                let _guard = state.workers.lock_state().await;
                for lib_id in libs {
                    count += state.db.requeue_error_files_in_library(lib_id).await?;
                }
            }
            if count > 0 {
                state.workers.notify_work();
            }
            Ok(format!("Requeued {count} error file(s)"))
        }
        "queue_health_checks" => {
            let mut count = 0u64;
            {
                let _guard = state.workers.lock_state().await;
                let locked = state.workers.locked_file_ids().await;
                for lib_id in libs {
                    count += state
                        .db
                        .queue_unscanned_health_in_library(lib_id, &locked)
                        .await?;
                }
            }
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
                    "targetLibraryIds": libs,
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
                    "targetLibraryIds": libs,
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
    // 0. Startup trigger pass (runs once shortly after boot)
    let startup_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let Ok(list) = startup_state.db.list_automations().await else {
            return;
        };
        for auto in list {
            let startup = auto.trigger_type == "startup"
                || (auto.trigger_type == "cron" && auto.trigger_config["runOnStartup"] == true);
            if !auto.enabled || !startup {
                continue;
            }
            let st = startup_state.clone();
            tokio::spawn(async move {
                let _ = execute_automation(&st, &auto, "startup").await;
            });
        }
    });

    // 1. Interval & Cron trigger loop
    let sched_state = state.clone();
    tokio::spawn(async move {
        let mut last_interval_runs: HashMap<String, Instant> = HashMap::new();
        let mut last_cron_minute: HashMap<String, (i32, u32, u32, u32, u32)> = HashMap::new();
        loop {
            tokio::time::sleep(Duration::from_secs(15)).await;
            if let Err(error) = sched_state.db.expire_automation_launches().await {
                warn!(%error, "Failed to expire unclaimed automation launches");
            }
            let Ok(list) = sched_state.db.list_automations().await else {
                continue;
            };
            let now_local = Local::now();
            let minute_key = (
                now_local.year(),
                now_local.month(),
                now_local.day(),
                now_local.hour(),
                now_local.minute(),
            );

            for auto in list {
                if !auto.enabled {
                    continue;
                }
                match auto.trigger_type.as_str() {
                    "interval" => {
                        let secs = auto
                            .trigger_config
                            .get("intervalSecs")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(3600)
                            .max(60);
                        let due = last_interval_runs
                            .get(&auto.id)
                            .map(|t| t.elapsed() >= Duration::from_secs(secs))
                            .unwrap_or(false);
                        if due {
                            last_interval_runs.insert(auto.id.clone(), Instant::now());
                            let st = sched_state.clone();
                            tokio::spawn(async move {
                                let _ = execute_automation(&st, &auto, "interval").await;
                            });
                        } else {
                            last_interval_runs
                                .entry(auto.id.clone())
                                .or_insert_with(Instant::now);
                        }
                    }
                    "cron" => {
                        if last_cron_minute.get(&auto.id) == Some(&minute_key) {
                            continue;
                        }
                        let expr = auto
                            .trigger_config
                            .get("cron")
                            .or_else(|| auto.trigger_config.get("expression"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if let Ok(sched) = CronSchedule::parse(expr) {
                            if sched.matches_local(now_local) {
                                last_cron_minute.insert(auto.id.clone(), minute_key);
                                let st = sched_state.clone();
                                tokio::spawn(async move {
                                    let _ = execute_automation(&st, &auto, "cron").await;
                                });
                            }
                        }
                    }
                    _ => {}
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
                // Suppress self-triggering recursion when jobs were dispatched by an automation
                LiveEvent::JobFinished {
                    status,
                    from_automation,
                    ..
                } if *status == JobStatus::Completed && !*from_automation => {
                    Some("on_job_completed")
                }
                LiveEvent::JobFinished {
                    status,
                    from_automation,
                    ..
                } if *status == JobStatus::Failed && !*from_automation => {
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
                    let _ = execute_automation(&st, &auto, "event").await;
                });
            }
        }
    });
}
