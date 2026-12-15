-- Stable keyset paging, including jobs that share a start timestamp.
CREATE INDEX idx_jobs_report_order ON jobs(started_at DESC, id DESC);
