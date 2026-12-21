-- Keep per-run settings immutable across rule edits and worker reconnects.
ALTER TABLE automation_runs ADD COLUMN payload_json TEXT NOT NULL DEFAULT '{}';
ALTER TABLE automation_run_items ADD COLUMN launch_priority INTEGER NOT NULL DEFAULT 0;
ALTER TABLE automation_run_items ADD COLUMN bypass_staging INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_automation_launch ON automation_run_items(status, launch_priority DESC, created_at, seq, id);

-- Keep analytics independent of whether an operator later clears run history.
ALTER TABLE jobs ADD COLUMN automation_item_id TEXT;
CREATE INDEX idx_automation_item_job ON automation_run_items(job_id);
UPDATE jobs SET automation_item_id = (
    SELECT id FROM automation_run_items WHERE job_id = jobs.id LIMIT 1
) WHERE id IN (SELECT job_id FROM automation_run_items WHERE job_id IS NOT NULL);
CREATE INDEX idx_automation_job ON jobs(automation_item_id, started_at);

-- Metadata-only invocations do not have media_files or jobs foreign keys.
CREATE TABLE automation_notifications (
    run_id TEXT NOT NULL REFERENCES automation_runs(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    report_json TEXT NOT NULL,
    PRIMARY KEY (run_id, seq)
);
