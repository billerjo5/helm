-- Gap #6: Per-node 7x24 schedules, per-library staged auto-expiry, and corrupted file quarantine

ALTER TABLE nodes ADD COLUMN schedule_json TEXT;

ALTER TABLE libraries ADD COLUMN staging_auto_expire_hours INTEGER NOT NULL DEFAULT 0;
ALTER TABLE libraries ADD COLUMN staging_expire_action TEXT NOT NULL DEFAULT 'reject';
ALTER TABLE libraries ADD COLUMN quarantine_dir TEXT;
ALTER TABLE libraries ADD COLUMN auto_quarantine_corrupted INTEGER NOT NULL DEFAULT 0;

ALTER TABLE media_files ADD COLUMN staged_at TEXT;
ALTER TABLE media_files ADD COLUMN quarantined_path TEXT;
ALTER TABLE media_files ADD COLUMN quarantined_at TEXT;
ALTER TABLE media_files ADD COLUMN quarantine_reason TEXT;

-- Backfill staged_at for any currently staged rows so existing staged outputs participate
-- accurately in auto-expiry if enabled.
UPDATE media_files
SET staged_at = updated_at
WHERE status = 'staged' AND staged_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_media_files_staged_at
    ON media_files (library_id, status, staged_at)
    WHERE status = 'staged';

CREATE INDEX IF NOT EXISTS idx_media_files_quarantined
    ON media_files (library_id, quarantined_at)
    WHERE quarantined_path IS NOT NULL;
