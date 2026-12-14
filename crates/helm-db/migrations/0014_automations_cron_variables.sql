-- Gap 12: Reusable library/global variables, cron/startup Flow automations, and per-run tracking

ALTER TABLE libraries ADD COLUMN variables_json TEXT NOT NULL DEFAULT '{}';

ALTER TABLE automations ADD COLUMN target_library_ids_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE automations ADD COLUMN target_node_ids_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE automations ADD COLUMN allow_overlap INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS automation_runs (
    id TEXT PRIMARY KEY,
    automation_id TEXT NOT NULL REFERENCES automations(id) ON DELETE CASCADE,
    trigger_source TEXT NOT NULL,
    status TEXT NOT NULL,
    message TEXT NOT NULL DEFAULT '',
    target_flow_id TEXT,
    target_library_ids_json TEXT NOT NULL DEFAULT '[]',
    target_node_ids_json TEXT NOT NULL DEFAULT '[]',
    total_files INTEGER NOT NULL DEFAULT 0,
    completed_files INTEGER NOT NULL DEFAULT 0,
    failed_files INTEGER NOT NULL DEFAULT 0,
    skipped_files INTEGER NOT NULL DEFAULT 0,
    started_at TEXT NOT NULL,
    finished_at TEXT
);

CREATE INDEX IF NOT EXISTS idx_automation_runs_auto_started
    ON automation_runs(automation_id, started_at DESC);
CREATE INDEX IF NOT EXISTS idx_automation_runs_status
    ON automation_runs(status);

CREATE TABLE IF NOT EXISTS automation_run_items (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL REFERENCES automation_runs(id) ON DELETE CASCADE,
    automation_id TEXT NOT NULL REFERENCES automations(id) ON DELETE CASCADE,
    file_id TEXT NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    flow_id TEXT NOT NULL,
    allowed_node_ids_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL DEFAULT 'queued',
    job_id TEXT,
    error_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_automation_run_items_run_status
    ON automation_run_items(run_id, status);
CREATE INDEX IF NOT EXISTS idx_automation_run_items_status_created
    ON automation_run_items(status, created_at ASC);
