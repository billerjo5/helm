-- Gap #11: Per-file queue priority overrides and indexed track characteristics
-- (audio languages, max audio channel count, and closed caption presence).

ALTER TABLE media_files ADD COLUMN queue_priority INTEGER NOT NULL DEFAULT 0;
ALTER TABLE media_files ADD COLUMN audio_languages_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE media_files ADD COLUMN max_audio_channels INTEGER;
ALTER TABLE media_files ADD COLUMN has_closed_captions INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS idx_media_files_queue_priority
    ON media_files(library_id, status, queue_priority DESC);
CREATE INDEX IF NOT EXISTS idx_media_files_audio_channels
    ON media_files(max_audio_channels)
    WHERE max_audio_channels IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_media_files_closed_captions
    ON media_files(has_closed_captions);
