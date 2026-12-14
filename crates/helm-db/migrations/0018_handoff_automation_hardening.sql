-- Hardening for mid-flow worker handoffs and automation run items:
-- - Persist original source identity (size & mtime) across handoff legs
-- - Pin flow & transitive sub-flow snapshots for in-flight handoffs
-- - Preserve automation target node restrictions across handoffs
-- - Preserve deterministic priority sequence and scope revalidation for automation run items
ALTER TABLE flow_handoffs ADD COLUMN source_size_bytes INTEGER;
ALTER TABLE flow_handoffs ADD COLUMN source_mtime_ms INTEGER;
ALTER TABLE flow_handoffs ADD COLUMN flow_snapshot_json TEXT;
ALTER TABLE flow_handoffs ADD COLUMN sub_flows_snapshot_json TEXT;
ALTER TABLE flow_handoffs ADD COLUMN allowed_node_ids_json TEXT NOT NULL DEFAULT '[]';

ALTER TABLE automation_run_items ADD COLUMN seq INTEGER NOT NULL DEFAULT 0;
ALTER TABLE automation_run_items ADD COLUMN file_scope TEXT NOT NULL DEFAULT 'queued';

CREATE INDEX IF NOT EXISTS idx_automation_run_items_status_order
    ON automation_run_items(status, created_at ASC, seq ASC, id ASC);
CREATE INDEX IF NOT EXISTS idx_automation_run_items_file_status
    ON automation_run_items(file_id, status);
