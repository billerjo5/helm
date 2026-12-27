-- Keep a receipt even after undo. Deleting a library frees its external ID.
CREATE TABLE tdarr_batches (
    id TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    names_json TEXT NOT NULL,
    undone INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE tdarr_libraries (
    external_id TEXT PRIMARY KEY,
    batch_id TEXT NOT NULL REFERENCES tdarr_batches(id),
    library_id TEXT NOT NULL UNIQUE REFERENCES libraries(id) ON DELETE CASCADE,
    original_updated_at TEXT NOT NULL
);
CREATE INDEX tdarr_batch_members ON tdarr_libraries(batch_id);
