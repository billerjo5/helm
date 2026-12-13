-- Zero leaves the corresponding capacity guard disabled.
ALTER TABLE libraries ADD COLUMN max_staged_files INTEGER NOT NULL DEFAULT 0;
ALTER TABLE libraries ADD COLUMN min_cache_free_mib INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_staging_load ON media_files(library_id, status)
    WHERE status IN ('processing', 'staged');
