-- Phase 2: Automations table for interval, event, and manual triggers

CREATE TABLE IF NOT EXISTS automations (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    trigger_type TEXT NOT NULL,
    trigger_config_json TEXT NOT NULL DEFAULT '{}',
    action_type TEXT NOT NULL,
    target_library_id TEXT,
    flow_id TEXT,
    action_config_json TEXT NOT NULL DEFAULT '{}',
    last_run_at TEXT,
    last_status TEXT,
    last_message TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (target_library_id) REFERENCES libraries(id) ON DELETE SET NULL,
    FOREIGN KEY (flow_id) REFERENCES flows(id) ON DELETE SET NULL
);
