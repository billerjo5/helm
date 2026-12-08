-- Add staging source identity snapshot and external output path tracking

ALTER TABLE media_files ADD COLUMN staged_source_size_bytes INTEGER;
ALTER TABLE media_files ADD COLUMN staged_source_mtime_ms INTEGER;
ALTER TABLE media_files ADD COLUMN output_path TEXT;
