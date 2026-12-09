-- Phase 3: Distributed Worker Nodes, enrollment tokens, library routing, and job leases

ALTER TABLE nodes ADD COLUMN allowed_library_ids_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE nodes ADD COLUMN auth_token_hash TEXT;

ALTER TABLE jobs ADD COLUMN lease_expires_at TEXT;

CREATE TABLE IF NOT EXISTS node_enrollment_tokens (
    id TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    max_uses INTEGER,
    used_count INTEGER NOT NULL DEFAULT 0,
    expires_at TEXT,
    revoked INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_nodes_auth_token_hash ON nodes(auth_token_hash);
CREATE INDEX IF NOT EXISTS idx_enrollment_tokens_hash ON node_enrollment_tokens(token_hash);
