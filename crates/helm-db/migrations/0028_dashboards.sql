-- Layouts share a single revision. Permissions and edits change atomically.
CREATE TABLE dashboard_workspace (
    id INTEGER PRIMARY KEY CHECK(id=1),
    revision TEXT NOT NULL,
    admin_only INTEGER NOT NULL,
    layouts_json TEXT NOT NULL,
    hidden_nodes_json TEXT NOT NULL
);

CREATE TABLE dashboard_samples (
    minute INTEGER PRIMARY KEY,
    cpu REAL NOT NULL, ram INTEGER NOT NULL, rss INTEGER NOT NULL,
    transcode_cpu INTEGER NOT NULL, transcode_gpu INTEGER NOT NULL,
    health_cpu INTEGER NOT NULL, health_gpu INTEGER NOT NULL,
    endpoints TEXT NOT NULL
);

-- Allow hiding reports independently of statistical contribution, and excluding bounded history.
ALTER TABLE jobs ADD COLUMN stats_hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN report_hidden INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_jobs_visibility ON jobs(report_hidden, stats_hidden, started_at DESC);
