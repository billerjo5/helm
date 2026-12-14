-- Gap 13: GPU-backed thorough health checks, node tags, tag routing, and mid-flow worker handoffs

ALTER TABLE nodes ADD COLUMN tags_json TEXT NOT NULL DEFAULT '[]';

ALTER TABLE libraries ADD COLUMN required_node_tags_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE libraries ADD COLUMN health_check_gpu INTEGER NOT NULL DEFAULT 0;

CREATE TABLE IF NOT EXISTS flow_handoffs (
    id TEXT PRIMARY KEY,
    file_id TEXT NOT NULL REFERENCES media_files(id) ON DELETE CASCADE,
    library_id TEXT NOT NULL REFERENCES libraries(id) ON DELETE CASCADE,
    flow_id TEXT NOT NULL,
    resume_node_id TEXT NOT NULL,
    required_tags_json TEXT NOT NULL DEFAULT '[]',
    require_embedded INTEGER NOT NULL DEFAULT 0,
    working_cache_path TEXT,
    working_target_container TEXT,
    working_is_modified INTEGER NOT NULL DEFAULT 0,
    flow_variables_json TEXT NOT NULL DEFAULT '{}',
    automation_item_id TEXT,
    status TEXT NOT NULL DEFAULT 'waiting',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_flow_handoffs_status_created
    ON flow_handoffs(status, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_flow_handoffs_file_id
    ON flow_handoffs(file_id);
