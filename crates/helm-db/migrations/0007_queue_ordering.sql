-- Queue ordering, per-library priority weights, and queue lookup indexes

ALTER TABLE libraries ADD COLUMN priority INTEGER NOT NULL DEFAULT 0;
ALTER TABLE libraries ADD COLUMN queue_order TEXT;

CREATE INDEX IF NOT EXISTS idx_media_files_queue_size ON media_files(status, library_id, size_bytes DESC);
CREATE INDEX IF NOT EXISTS idx_media_files_queue_created ON media_files(status, library_id, created_at ASC);
CREATE INDEX IF NOT EXISTS idx_media_files_queue_bitrate ON media_files(status, library_id, bitrate_bps DESC);
CREATE INDEX IF NOT EXISTS idx_media_files_queue_path ON media_files(status, library_id, relative_path ASC);
