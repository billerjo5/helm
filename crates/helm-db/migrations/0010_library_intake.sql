ALTER TABLE libraries ADD COLUMN intake_delay_secs INTEGER NOT NULL DEFAULT 0;
ALTER TABLE libraries ADD COLUMN skip_hardlinks INTEGER NOT NULL DEFAULT 0;
ALTER TABLE libraries ADD COLUMN scan_on_start INTEGER NOT NULL DEFAULT 0;
ALTER TABLE libraries ADD COLUMN scanner_threads INTEGER NOT NULL DEFAULT 4;

-- Queue intent and manual Hold survive an independent intake wait.
ALTER TABLE media_files ADD COLUMN intake_since_ms INTEGER;
ALTER TABLE media_files ADD COLUMN intake_check_ms INTEGER;
ALTER TABLE media_files ADD COLUMN intake_links INTEGER;
ALTER TABLE media_files ADD COLUMN intake_changed INTEGER NOT NULL DEFAULT 0;
ALTER TABLE media_files ADD COLUMN intake_retry INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_intake_due ON media_files(intake_check_ms)
    WHERE intake_since_ms IS NOT NULL;
