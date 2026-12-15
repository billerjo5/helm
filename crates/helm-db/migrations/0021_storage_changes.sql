-- Job reports, media rows and even libraries may be pruned independently.
-- Keep the attribution as it was at publication, without cascading foreign keys.
CREATE TABLE storage_changes (
    event_id TEXT PRIMARY KEY NOT NULL,
    published_at TEXT NOT NULL,
    library_id TEXT NOT NULL,
    file_id TEXT,
    node_id TEXT,
    worker_type TEXT,
    kind TEXT NOT NULL CHECK (kind IN ('replacement', 'output', 'edit', 'adjustment')),
    removed_bytes INTEGER NOT NULL CHECK (removed_bytes >= 0),
    written_bytes INTEGER NOT NULL CHECK (written_bytes >= 0)
);
CREATE INDEX storage_changes_time ON storage_changes(published_at);
CREATE INDEX storage_changes_library ON storage_changes(library_id, published_at);
CREATE INDEX storage_changes_node ON storage_changes(node_id, published_at);

-- Keep the producing job's identity across report retention and delayed approval.
ALTER TABLE media_files ADD COLUMN staged_event_id TEXT;
ALTER TABLE media_files ADD COLUMN staged_node_id TEXT;
ALTER TABLE media_files ADD COLUMN staged_worker_type TEXT;
UPDATE media_files SET staged_event_id = 'stage:' || hex(randomblob(16))
WHERE staged_cache_path IS NOT NULL;

-- The old inventory cannot tell whether an attempt was actually published.
-- Freeze its signed estimate once, outside the committed totals.
CREATE TABLE storage_legacy_estimates (
    library_id TEXT PRIMARY KEY NOT NULL,
    estimated_bytes INTEGER NOT NULL
);
INSERT INTO storage_legacy_estimates
SELECT library_id, SUM(original_size_bytes - size_bytes)
FROM media_files GROUP BY library_id;
