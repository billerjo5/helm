-- Filesystem birth time is optional and distinct from index insertion time.
ALTER TABLE media_files ADD COLUMN source_created_ms INTEGER;
