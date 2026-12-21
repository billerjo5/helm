//! Search retained job reports without holding a database connection during I/O.
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use aho_corasick::AhoCorasick;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::DateTime;
use helm_core::{Job, JobLogMatchedLine, JobLogSearchMatch, JobLogSearchResponse, JobStatus};
use helm_db::{JobDeleteFilter, LogCandidate};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{ApiError, ApiResult, AppState};

const BATCH: usize = 64;
const MAX_SNIPPETS: usize = 5;
const CHUNK: usize = 64 * 1024;
const CONTEXT: usize = 80;
static SLOTS: Semaphore = Semaphore::const_new(4);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SearchJobLogsParams {
    q: Option<String>,
    status: Option<String>,
    library_id: Option<String>,
    job_type: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
}

// The ID is the tie-breaker when jobs start together. No dependence on the
// continued existence of the previous page's final row.
type Position = (String, String);

fn decode_cursor(value: &str) -> Result<Position, ApiError> {
    let invalid = || ApiError::bad_request("Invalid search cursor");
    if value.len() > 1024 {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| invalid())?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

// Never open paths supplied by the client or stored in a backup. Only the
// canonical job UUID can name a report in the server-owned reports directory.
pub(super) fn open_report(dir: &Path, id: &str) -> io::Result<File> {
    let uuid = Uuid::parse_str(id).map_err(|_| io::ErrorKind::InvalidInput)?;
    if uuid.to_string() != id {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let name = format!("{uuid}.log");
    #[cfg(unix)]
    let file = {
        use rustix::fs::{open, openat, Mode, OFlags};
        use std::os::unix::fs::MetadataExt;
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        let parent = open(dir, flags | OFlags::DIRECTORY, Mode::empty())?;
        let file = File::from(openat(
            parent,
            name,
            flags | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        if file.metadata()?.nlink() != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        file
    };
    #[cfg(not(unix))]
    let file = {
        let path = dir.join(name);
        if !dir.symlink_metadata()?.is_dir() || !path.symlink_metadata()?.is_file() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
        }
        options.open(path)?
    };
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

#[derive(Default)]
struct Hits {
    total: usize,
    lines: Vec<JobLogMatchedLine>,
}

impl Hits {
    // Count matching lines, not individual occurrences. Keep the actual match
    // visible even when it is megabytes into an unterminated line.
    fn check(&mut self, matcher: &AhoCorasick, bytes: &[u8], line: usize, prefix: &str) -> bool {
        let Some(found) = matcher.find(bytes) else {
            return false;
        };
        self.total += 1;
        if self.lines.len() < MAX_SNIPPETS {
            let start = found.start().saturating_sub(CONTEXT);
            let end = bytes.len().min(found.end() + CONTEXT);
            let excerpt = String::from_utf8_lossy(&bytes[start..end]);
            self.lines.push(JobLogMatchedLine {
                line_number: line,
                text: format!("{prefix}{excerpt}"),
            });
        }
        true
    }

    fn scan(
        &mut self,
        reader: &mut impl Read,
        matcher: &AhoCorasick,
        buffer: &mut [u8],
        cancel: &CancellationToken,
    ) -> io::Result<()> {
        let mut carry = 0;
        let mut line = 1;
        let mut matched = false;
        loop {
            if cancel.is_cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let read = match reader.read(&mut buffer[carry..]) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if read == 0 {
                return Ok(());
            }
            let used = carry + read;
            carry = 0;
            for part in buffer[..used].split_inclusive(|b| *b == b'\n') {
                let ended = part.ends_with(b"\n");
                let text = if ended { &part[..part.len() - 1] } else { part };
                if !matched {
                    matched =
                        self.check(matcher, text.strip_suffix(b"\r").unwrap_or(text), line, "");
                }
                if ended {
                    line += 1;
                    matched = false;
                } else if !matched {
                    // Only the unfinished line can contain a split match. A
                    // line that already matched needs no buffering at all.
                    carry = part.len().min(matcher.max_pattern_len() - 1 + CONTEXT);
                }
            }
            buffer.copy_within(used - carry..used, 0);
        }
    }
}

struct Search {
    matcher: AhoCorasick,
    buffer: Vec<u8>,
    cancel: CancellationToken,
    before: Option<Position>,
    scanned: usize,
    incomplete: usize,
    matches: Vec<(String, Hits)>,
}

impl Search {
    fn visit(&mut self, dir: &Path, job: LogCandidate) {
        let mut hits = Hits::default();
        for (prefix, field) in [
            ("[file] ", Some(job.file_name.as_str())),
            ("[error] ", job.error_summary.as_deref()),
            ("[command] ", job.command_preview.as_deref()),
        ] {
            if let Some(text) = field {
                hits.check(&self.matcher, text.as_bytes(), 0, prefix);
            }
        }
        if job.has_report {
            // Snapshot the length so a busy writer cannot keep a search alive.
            // A missing or truncated report is incomplete, never a clean miss.
            let read = open_report(dir, &job.id).and_then(|file| {
                let len = file.metadata()?.len();
                let mut reader = file.take(len);
                hits.scan(&mut reader, &self.matcher, &mut self.buffer, &self.cancel)?;
                if reader.limit() != 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                Ok(())
            });
            if read.is_err() {
                self.incomplete += 1;
            }
        }
        self.scanned += 1;
        self.before = Some((job.started_at, job.id.clone()));
        if hits.total > 0 {
            self.matches.push((job.id, hits));
        }
    }
}

pub(super) async fn search_job_logs(
    State(state): State<AppState>,
    Query(params): Query<SearchJobLogsParams>,
) -> ApiResult<JobLogSearchResponse> {
    let query = params.q.as_deref().unwrap_or_default().trim();
    if query.is_empty() || query.len() > 256 || query.contains(['\r', '\n']) {
        return Err(ApiError::bad_request(
            "Provide one line of search text (1–256 bytes)",
        ));
    }
    let limit = params.limit.unwrap_or(50).clamp(1, 200);
    let before = params
        .cursor
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(decode_cursor)
        .transpose()?;
    let matcher = AhoCorasick::builder()
        .ascii_case_insensitive(true)
        .build([query])
        .map_err(anyhow::Error::from)?;
    let cancel = CancellationToken::new();
    // Dropping the request also stops an already-running blocking batch at
    // the next chunk boundary. Keep its slot until that task actually exits.
    let _guard = cancel.clone().drop_guard();
    let mut slot = SLOTS.try_acquire().map_err(|_| {
        ApiError(
            StatusCode::TOO_MANY_REQUESTS,
            "Report search is busy. Try again shortly.".into(),
        )
    })?;
    let mut scan = Search {
        matcher,
        before,
        cancel,
        buffer: vec![0; CHUNK],
        scanned: 0,
        incomplete: 0,
        matches: Vec::new(),
    };
    let deadline = Instant::now() + Duration::from_secs(15);
    let more = loop {
        let mut batch = state
            .db
            .list_jobs_for_log_search(
                params.status.as_deref(),
                params.library_id.as_deref(),
                params.job_type.as_deref(),
                scan.before.as_ref(),
                (BATCH + 1) as i64,
            )
            .await?;
        let has_more = batch.len() > BATCH;
        batch.truncate(BATCH);
        let dir = state.workers.reports_dir();
        let stopped;
        (scan, slot, stopped) = tokio::task::spawn_blocking(move || {
            for job in batch {
                if scan.cancel.is_cancelled()
                    || scan.matches.len() >= limit
                    || (scan.scanned > 0 && Instant::now() >= deadline)
                {
                    return (scan, slot, true);
                }
                scan.visit(&dir, job);
            }
            (scan, slot, false)
        })
        .await
        .map_err(anyhow::Error::from)?;
        if stopped || !has_more {
            break stopped;
        }
        if scan.matches.len() >= limit || Instant::now() >= deadline {
            break true;
        }
    };

    let ids: Vec<_> = scan.matches.iter().map(|(id, _)| id.clone()).collect();
    let mut retained = state.db.retained_search_jobs(&ids).await?;
    let results = scan
        .matches
        .into_iter()
        .filter_map(|(id, hits)| {
            let job = retained.remove(&id)?;
            Some(JobLogSearchMatch {
                job,
                matched_lines: hits.lines,
                total_matches_in_job: hits.total,
            })
        })
        .collect();
    let next_cursor = if more {
        Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&scan.before).map_err(anyhow::Error::from)?))
    } else {
        None
    };
    Ok(Json(JobLogSearchResponse {
        query: query.to_string(),
        scanned_jobs: scan.scanned,
        complete: !more && scan.incomplete == 0,
        incomplete_jobs: scan.incomplete,
        next_cursor,
        results,
    }))
}

pub(super) fn remove_report_file(dir: &Path, id: &str) -> u64 {
    let Ok(uuid) = Uuid::parse_str(id) else {
        return 0;
    };
    if uuid.to_string() != id {
        return 0;
    }
    let path = dir.join(format!("{uuid}.log"));
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return 0;
    };
    if !meta.is_file() {
        return 0;
    }
    let size = meta.len();
    if std::fs::remove_file(&path).is_ok() {
        size
    } else {
        0
    }
}

pub(super) fn anonymize_report_text(text: &str, file_name: &str) -> String {
    let mut out = text.to_string();
    let trimmed = file_name.trim();
    if !trimmed.is_empty() {
        out = out.replace(trimmed, "[REDACTED_MEDIA]");
        if let Some(stem) = Path::new(trimmed).file_stem().and_then(|s| s.to_str()) {
            if stem.len() >= 3 {
                out = out.replace(stem, "[REDACTED_MEDIA]");
            }
        }
    }
    out
}

pub(super) fn render_plain_text_report(
    job: &Job,
    node_name: Option<&str>,
    log_body: &str,
    anonymize: bool,
) -> String {
    let file_label = if anonymize {
        "[REDACTED_MEDIA]"
    } else {
        &job.file_name
    };
    let duration_secs = job.finished_at.as_deref().and_then(|fin| {
        let s = DateTime::parse_from_rfc3339(&job.started_at).ok()?;
        let e = DateTime::parse_from_rfc3339(fin).ok()?;
        let secs = (e - s).num_milliseconds() as f64 / 1000.0;
        (secs >= 0.0).then_some(secs)
    });
    let mut header_lines = vec![
        format!("=== Helm Job Report ==="),
        format!("Job ID:       {}", job.id),
        format!("File:         {file_label}"),
        format!("Library ID:   {}", job.library_id),
        format!(
            "Node:         {} ({})",
            node_name.unwrap_or(&job.node_id),
            job.node_id
        ),
        format!("Worker Slot:  {}", job.worker_slot),
        format!("Job Type:     {}", job.job_type.as_str()),
        format!("Engine:       {}", job.engine.as_str()),
        format!("Status:       {}", job.status.as_str()),
        format!("Started At:   {}", job.started_at),
        format!(
            "Finished At:  {}",
            job.finished_at.as_deref().unwrap_or("—")
        ),
        format!(
            "Duration:     {}",
            duration_secs
                .map(|d| format!("{d:.2}s"))
                .unwrap_or_else(|| "—".into())
        ),
        format!("Input Bytes:  {}", job.input_size_bytes),
        format!(
            "Output Bytes: {}",
            job.output_size_bytes
                .map(|v| v.to_string())
                .unwrap_or_else(|| "—".into())
        ),
    ];
    if let Some(cmd) = &job.command_preview {
        let rendered_cmd = if anonymize {
            anonymize_report_text(cmd, &job.file_name)
        } else {
            cmd.clone()
        };
        header_lines.push(format!("Command:      {rendered_cmd}"));
    }
    if let Some(err) = &job.error_summary {
        let rendered_err = if anonymize {
            anonymize_report_text(err, &job.file_name)
        } else {
            err.clone()
        };
        header_lines.push(format!("Error:        {rendered_err}"));
    }
    header_lines.push(String::new());
    header_lines.push("=== Execution Log ===".into());
    let body = if anonymize {
        anonymize_report_text(log_body, &job.file_name)
    } else {
        log_body.to_string()
    };
    if body.is_empty() {
        header_lines.push("(No log output recorded)".into());
    } else {
        header_lines.push(body);
    }
    header_lines.join("\n") + "\n"
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct DownloadReportParams {
    #[serde(default)]
    anonymize: bool,
}

pub(super) async fn download_job_report(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(params): Query<DownloadReportParams>,
) -> Result<Response, ApiError> {
    let parsed_id = Uuid::parse_str(&id)
        .map_err(|_| ApiError::bad_request("Invalid job ID format; expected UUID"))?;
    let canonical_id = parsed_id.to_string();
    let job = state
        .db
        .get_job(&canonical_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Job not found"))?;
    let node_name = state
        .db
        .get_node(&job.node_id)
        .await?
        .map(|n| n.name);
    let reports_dir = state.workers.reports_dir();
    let has_report = job.report_path.is_some();
    let id_for_read = canonical_id.clone();
    let log_content = tokio::task::spawn_blocking(move || {
        let mut text = Vec::new();
        if has_report {
            if let Ok(file) = open_report(&reports_dir, &id_for_read) {
                let len = file.metadata()?.len();
                file.take(len).read_to_end(&mut text)?;
            }
        }
        Ok::<_, io::Error>(
            String::from_utf8(text)
                .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
        )
    })
    .await
    .map_err(anyhow::Error::from)??;

    let rendered = render_plain_text_report(&job, node_name.as_deref(), &log_content, params.anonymize);
    let suffix = if params.anonymize { "-redacted" } else { "" };
    let disposition = format!("attachment; filename=\"helm-job-{canonical_id}{suffix}.txt\"");
    let mut resp = (StatusCode::OK, rendered).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    if let Ok(hv) = HeaderValue::from_str(&disposition) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, hv);
    }
    Ok(resp)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct DeleteSingleParams {
    #[serde(default)]
    remove_stats: bool,
}

pub(super) async fn delete_single_job_report(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Query(params): Query<DeleteSingleParams>,
) -> ApiResult<serde_json::Value> {
    let parsed_id = Uuid::parse_str(&id)
        .map_err(|_| ApiError::bad_request("Invalid job ID format; expected UUID"))?;
    let canonical_id = parsed_id.to_string();
    let job = state
        .db
        .get_job(&canonical_id)
        .await?
        .ok_or_else(|| ApiError::not_found("Job not found"))?;
    if job.status == JobStatus::Running {
        return Err(ApiError::conflict("Cannot delete a running job report"));
    }
    let plan = state
        .db
        .delete_job_reports(&JobDeleteFilter {
            job_ids: Some(vec![canonical_id.clone()]),
            remove_stats: params.remove_stats,
            ..JobDeleteFilter::default()
        })
        .await?;
    let reports_dir = state.workers.reports_dir();
    let ids_to_unlink = plan.deleted_ids.clone();
    let freed_bytes = tokio::task::spawn_blocking(move || {
        ids_to_unlink
            .iter()
            .map(|jid| remove_report_file(&reports_dir, jid))
            .sum::<u64>()
    })
    .await
    .map_err(anyhow::Error::from)?;
    Ok(Json(json!({
        "deleted": !plan.deleted_ids.is_empty(),
        "jobId": canonical_id,
        "removeStats": params.remove_stats,
        "freedBytes": freed_bytes,
    })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct BulkDeleteReportsRequest {
    job_ids: Option<Vec<String>>,
    status: Option<String>,
    library_id: Option<String>,
    job_type: Option<String>,
    before: Option<String>,
    #[serde(default)]
    all: bool,
    #[serde(default)]
    remove_stats: bool,
}

pub(super) async fn delete_bulk_job_reports(
    State(state): State<AppState>,
    Json(body): Json<BulkDeleteReportsRequest>,
) -> ApiResult<serde_json::Value> {
    let has_ids = body.job_ids.as_ref().is_some_and(|v| !v.is_empty());
    let has_filter = body
        .status
        .as_deref()
        .is_some_and(|s| !s.is_empty() && s != "all")
        || body
            .library_id
            .as_deref()
            .is_some_and(|s| !s.is_empty() && s != "all")
        || body
            .job_type
            .as_deref()
            .is_some_and(|s| !s.is_empty() && s != "all")
        || body.before.as_deref().is_some_and(|s| !s.is_empty());
    if !body.all && !has_ids && !has_filter {
        return Err(ApiError::bad_request(
            "Provide jobIds, a filter (status/libraryId/jobType/before), or all: true",
        ));
    }
    if let Some(before) = body.before.as_deref().filter(|s| !s.is_empty()) {
        DateTime::parse_from_rfc3339(before)
            .map_err(|_| ApiError::bad_request("before must be a valid RFC3339 timestamp"))?;
    }
    if let Some(ids) = &body.job_ids {
        if ids.len() > 1000 {
            return Err(ApiError::bad_request("At most 1000 jobIds per request"));
        }
    }
    let plan = state
        .db
        .delete_job_reports(&JobDeleteFilter {
            job_ids: body.job_ids,
            status: body.status,
            library_id: body.library_id,
            job_type: body.job_type,
            before: body.before,
            remove_stats: body.remove_stats,
        })
        .await?;
    let reports_dir = state.workers.reports_dir();
    let deleted_count = plan.deleted_ids.len();
    let ids_to_unlink = plan.deleted_ids;
    let freed_bytes = tokio::task::spawn_blocking(move || {
        ids_to_unlink
            .iter()
            .map(|jid| remove_report_file(&reports_dir, jid))
            .sum::<u64>()
    })
    .await
    .map_err(anyhow::Error::from)?;
    Ok(Json(json!({
        "deleted": deleted_count,
        "skippedRunning": plan.skipped_running,
        "freedBytes": freed_bytes,
        "removeStats": body.remove_stats,
    })))
}

pub(super) async fn job_reports_storage(
    State(state): State<AppState>,
) -> ApiResult<serde_json::Value> {
    let reports_dir = state.workers.reports_dir();
    let (report_count, total_bytes) = tokio::task::spawn_blocking(move || {
        let mut count = 0u64;
        let mut bytes = 0u64;
        if let Ok(entries) = std::fs::read_dir(&reports_dir) {
            for entry in entries.flatten() {
                if let Ok(meta) = entry.metadata() {
                    if meta.is_file()
                        && entry
                            .path()
                            .extension()
                            .and_then(|e| e.to_str())
                            == Some("log")
                    {
                        count += 1;
                        bytes += meta.len();
                    }
                }
            }
        }
        (count, bytes)
    })
    .await
    .map_err(anyhow::Error::from)?;
    let hidden_stats_count = state.db.count_hidden_report_stats().await?;
    Ok(Json(json!({
        "reportCount": report_count,
        "totalBytes": total_bytes,
        "hiddenStatsCount": hidden_stats_count,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(needle: &str) -> AhoCorasick {
        AhoCorasick::builder()
            .ascii_case_insensitive(true)
            .build([needle])
            .unwrap()
    }

    #[test]
    fn split_matches_and_invalid_utf8_preserve_line_numbers_and_snippet_bounds() {
        let mut data = b"no\xffise\r\n".to_vec();
        data.resize(CHUNK - 2, b'x');
        data.extend_from_slice(b"NeEdLe");
        data.resize(CHUNK * 3, b'x');
        data.extend_from_slice(b"needle\r\nnee\ndle\n\xffneedle\nneedle\nneedle\nneedle\nneedle");
        let mut hits = Hits::default();
        hits.scan(
            &mut &data[..],
            &matcher("needle"),
            &mut vec![0; CHUNK],
            &CancellationToken::new(),
        )
        .unwrap();
        assert_eq!(hits.total, 6);
        assert_eq!(hits.lines.len(), MAX_SNIPPETS);
        assert_eq!(hits.lines[0].line_number, 2);
        assert_eq!(hits.lines[1].line_number, 5);
        assert!(hits.lines[0].text.contains("NeEdLe"));
        assert!(hits.lines.iter().all(|line| line.text.len() < 200));
    }

    #[test]
    fn cancelling_a_search_interrupts_a_long_line_between_reads() {
        struct EndlessLine(CancellationToken);
        impl Read for EndlessLine {
            fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
                assert!(!self.0.is_cancelled(), "unexpected read after cancellation");
                bytes.fill(b'x');
                self.0.cancel();
                Ok(bytes.len())
            }
        }
        let token = CancellationToken::new();
        let err = Hits::default()
            .scan(
                &mut EndlessLine(token.clone()),
                &matcher("absent"),
                &mut vec![0; CHUNK],
                &token,
            )
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }

    #[cfg(unix)]
    #[test]
    fn report_open_refuses_links_and_non_files() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("reports");
        std::fs::create_dir(&dir).unwrap();
        let outside = tmp.path().join("outside.log");
        std::fs::write(&outside, "outside").unwrap();
        let id = Uuid::new_v4().to_string();
        let path = dir.join(format!("{id}.log"));
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(open_report(&dir, &id).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::hard_link(&outside, &path).unwrap();
        assert!(open_report(&dir, &id).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(open_report(&dir, &id).is_err());
        assert!(open_report(&dir, "../outside").is_err());
    }

    #[test]
    fn report_download_anonymization_redacts_title_in_header_command_and_log() {
        let job = Job {
            id: Uuid::new_v4().to_string(),
            file_id: "f1".into(),
            library_id: "lib1".into(),
            file_name: "SecretTitle_2026.mkv".into(),
            job_type: helm_core::JobType::Transcode,
            engine: helm_core::MediaEngine::Ffmpeg,
            node_id: "node-1".into(),
            worker_slot: "gpu".into(),
            status: JobStatus::Completed,
            priority: 0,
            progress_pct: 100.0,
            fps: 60.0,
            speed: 2.0,
            eta_secs: Some(0.0),
            current_step: "Done".into(),
            input_size_bytes: 1000,
            output_size_bytes: Some(500),
            command_preview: Some("ffmpeg -i /media/SecretTitle_2026.mkv -c:v hevc /cache/SecretTitle_2026.tmp.mkv".into()),
            started_at: "2026-06-15T10:00:00Z".into(),
            finished_at: Some("2026-06-15T10:00:45Z".into()),
            report_path: None,
            error_summary: None,
            quality_metrics: None,
        };
        let log = "$ ffmpeg -i /media/SecretTitle_2026.mkv\n[helm] Transcoded SecretTitle_2026 successfully\n";
        let plain = render_plain_text_report(&job, Some("Worker Alpha"), log, false);
        assert!(plain.contains("SecretTitle_2026.mkv"));
        assert!(plain.contains("Worker Alpha (node-1)"));
        assert!(plain.contains("45.00s"));

        let redacted = render_plain_text_report(&job, Some("Worker Alpha"), log, true);
        assert!(!redacted.contains("SecretTitle_2026"));
        assert!(redacted.contains("[REDACTED_MEDIA]"));
    }

    #[tokio::test]
    async fn job_report_management_pagination_download_and_delete() {
        use crate::{auth, build_router, oidc, scanner::FolderWatchManager, AppState, BackupCoordinator};
        use helm_core::{
            default_schedule, CreateLibraryRequest, FileStatus, HealthCheckMode, HealthStatus,
            JobType, MediaEngine, StagingExpireAction, TranscodeProfile,
        };
        use helm_db::{Database, UpsertScannedFile};
        use helm_worker::WorkerManager;
        use std::collections::BTreeMap;
        use std::sync::Arc;
        use tokio::sync::broadcast;

        let dir = tempfile::tempdir().unwrap();
        let media_dir = dir.path().join("media");
        std::fs::create_dir_all(&media_dir).unwrap();
        let db = Database::connect(&dir.path().join("helm.db")).await.unwrap();
        let (events, _) = broadcast::channel(64);
        let workers = WorkerManager::new(
            db.clone(),
            events.clone(),
            dir.path().to_path_buf(),
            "0.1.0-test".into(),
        )
        .await
        .unwrap();
        let wake = workers.clone();
        let watchers = FolderWatchManager::new(
            db.clone(),
            events.clone(),
            Arc::new(move || wake.notify_work()),
            workers.clone(),
        );
        let state = AppState {
            auth_runtime: Default::default(),
            runtime: crate::runtime::RuntimeContext::for_tests(dir.path()),
            db: db.clone(),
            workers: workers.clone(),
            watchers,
            events,
            data_dir: dir.path().to_path_buf(),
            web_dir: None,
            started_at: Instant::now(),
            version: "0.1.0-test".into(),
            login_limiter: auth::LoginRateLimiter::default(),
            backups: BackupCoordinator::default(),
            oidc_states: oidc::OidcStateStore::default(),
        };
        let lib = db
            .create_library(CreateLibraryRequest {
                health_check_policy: None,
                name: "TestLib".into(),
                source_paths: vec![media_dir.to_string_lossy().into()],
                cache_dir: dir.path().join("cache").to_string_lossy().into(),
                output_dir: None,
                container_filter: vec!["mkv".into()],
                exclude_patterns: vec![],
                folder_watch: false,
                scan_interval_secs: 0,
                intake_delay_secs: 0,
                skip_hardlinks: false,
                scan_on_start: false,
                scanner_threads: 1,
                paused: true,
                staging_mode: false,
                max_staged_files: 0,
                min_cache_free_mib: 0,
                staging_auto_expire_hours: 0,
                staging_expire_action: StagingExpireAction::Reject,
                quarantine_dir: None,
                auto_quarantine_corrupted: false,
                schedule: default_schedule(),
                health_check_mode: HealthCheckMode::Off,
                health_check_gpu: false,
                transcode_profile: TranscodeProfile::default(),
                flow_id: None,
                priority: 0,
                queue_order: None,
                required_node_tags: vec![],
                variables: BTreeMap::new(),
            })
            .await
            .unwrap();
        let (file, _) = db
            .upsert_scanned_file(UpsertScannedFile {
                library_id: lib.id.clone(),
                abs_path: media_dir.join("clip.mkv").to_string_lossy().into(),
                relative_path: "clip.mkv".into(),
                file_name: "clip.mkv".into(),
                extension: "mkv".into(),
                size_bytes: 1000,
                mtime_ms: 1000,
                initial_status: FileStatus::Completed,
                initial_health_status: HealthStatus::Healthy,
                container: Some("mkv".into()),
                video_codec: Some("hevc".into()),
                video_width: Some(1920),
                video_height: Some(1080),
                video_bit_depth: Some(8),
                hdr_format: None,
                audio_codecs: vec![],
                subtitle_codecs: vec![],
                duration_secs: Some(10.0),
                bitrate_bps: Some(1000),
                probe_json: None,
            })
            .await
            .unwrap();

        let reports_dir = workers.reports_dir();
        std::fs::create_dir_all(&reports_dir).unwrap();

        let make_job = |status: JobStatus, started: &str| {
            let id = Uuid::new_v4().to_string();
            let path = reports_dir.join(format!("{id}.log"));
            std::fs::write(&path, format!("[helm] Log for {id} clip.mkv\n")).unwrap();
            Job {
                id,
                file_id: file.id.clone(),
                library_id: lib.id.clone(),
                file_name: "clip.mkv".into(),
                job_type: JobType::Transcode,
                engine: MediaEngine::Ffmpeg,
                node_id: "embedded-local".into(),
                worker_slot: "cpu".into(),
                status,
                priority: 0,
                progress_pct: 100.0,
                fps: 30.0,
                speed: 1.0,
                eta_secs: Some(0.0),
                current_step: "Done".into(),
                input_size_bytes: 1000,
                output_size_bytes: Some(800),
                command_preview: Some("ffmpeg -i clip.mkv".into()),
                started_at: started.into(),
                finished_at: Some(started.into()),
                report_path: Some(path.to_string_lossy().into()),
                error_summary: None,
                quality_metrics: None,
            }
        };

        let j_done = make_job(JobStatus::Completed, "2026-06-15T10:00:00Z");
        let j_fail = make_job(JobStatus::Failed, "2026-06-15T11:00:00Z");
        let j_run = make_job(JobStatus::Running, "2026-06-15T12:00:00Z");
        db.insert_job(&j_done).await.unwrap();
        db.insert_job(&j_fail).await.unwrap();
        db.insert_job(&j_run).await.unwrap();

        let app = build_router(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = reqwest::Client::new();

        // Pagination & X-Total-Count.
        let page = client
            .get(format!("{base}/api/v1/jobs?limit=2&offset=1"))
            .send()
            .await
            .unwrap();
        assert_eq!(page.headers().get("x-total-count").unwrap(), "3");
        let items: Vec<Job> = page.json().await.unwrap();
        assert_eq!(items.len(), 2);

        // Download anonymized report.
        let dl = client
            .get(format!("{base}/api/v1/jobs/{}/download?anonymize=true", j_done.id))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!dl.contains("clip.mkv"));
        assert!(dl.contains("[REDACTED_MEDIA]"));

        // Running job cannot be deleted.
        let run_del = client
            .delete(format!("{base}/api/v1/jobs/{}", j_run.id))
            .send()
            .await
            .unwrap();
        assert_eq!(run_del.status(), StatusCode::CONFLICT);

        // Delete failed report while retaining stats; check storage footprint & hiddenStatsCount.
        let del_res: serde_json::Value = client
            .post(format!("{base}/api/v1/jobs/delete"))
            .json(&json!({ "status": "failed", "removeStats": false }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(del_res["deleted"], 1);
        assert!(del_res["freedBytes"].as_u64().unwrap() > 0);
        assert!(!reports_dir.join(format!("{}.log", j_fail.id)).exists());

        let storage: serde_json::Value = client
            .get(format!("{base}/api/v1/jobs/storage"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(storage["reportCount"], 2);
        assert_eq!(storage["hiddenStatsCount"], 1);

        // Empty bulk delete payload rejected with 400.
        let empty = client
            .post(format!("{base}/api/v1/jobs/delete"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    }
}
