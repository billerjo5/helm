-- Preserve quality measurements and error context across mid-flow worker handoffs,
-- and preserve original file status / retry flag for interrupted automation run items.
ALTER TABLE flow_handoffs ADD COLUMN quality_metrics_json TEXT;
ALTER TABLE flow_handoffs ADD COLUMN error_message TEXT;

ALTER TABLE automation_run_items ADD COLUMN previous_file_status TEXT;
ALTER TABLE automation_run_items ADD COLUMN retried INTEGER NOT NULL DEFAULT 0;
