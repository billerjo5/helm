//! Search retained job reports without holding a database connection during I/O.
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::time::{Duration, Instant};

use aho_corasick::AhoCorasick;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use helm_core::{JobLogMatchedLine, JobLogSearchMatch, JobLogSearchResponse};
use helm_db::LogCandidate;
use serde::Deserialize;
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
}
