-- A review belongs to the current staged candidate, independent of publication.
ALTER TABLE media_files ADD COLUMN staged_reviewed_at TEXT;
