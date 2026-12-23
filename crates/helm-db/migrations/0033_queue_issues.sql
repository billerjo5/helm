-- A queue decision belongs to the current file state. A cancelled job in
-- history alone cannot tell us whether an operator subsequently skipped it.
ALTER TABLE media_files ADD COLUMN transcode_issue TEXT;
ALTER TABLE media_files ADD COLUMN health_issue TEXT;

-- Backfill failures only. Pre-upgrade cancellations remain in Reports because
-- a later manual hold or skip cannot be reliably distinguished from them.
UPDATE media_files SET transcode_issue = (
    SELECT CASE WHEN status='failed' THEN error_summary END FROM jobs WHERE file_id=media_files.id AND job_type='transcode'
    ORDER BY started_at DESC, rowid DESC LIMIT 1
) WHERE status='error';
UPDATE media_files SET health_issue = (
    SELECT CASE WHEN status='failed' THEN error_summary END FROM jobs WHERE file_id=media_files.id AND job_type='health_check'
    ORDER BY started_at DESC, rowid DESC LIMIT 1
) WHERE health_status IN ('error','corrupted');

CREATE TRIGGER clear_transcode_issue AFTER UPDATE OF status ON media_files
WHEN OLD.status <> NEW.status AND NEW.status <> 'error' AND OLD.transcode_issue IS NOT NULL
BEGIN
    UPDATE media_files SET transcode_issue=NULL WHERE id=NEW.id;
END;
CREATE TRIGGER clear_health_issue AFTER UPDATE OF health_status ON media_files
WHEN OLD.health_status <> NEW.health_status AND NEW.health_status NOT IN ('error','corrupted')
    AND OLD.health_issue IS NOT NULL
BEGIN
    UPDATE media_files SET health_issue=NULL WHERE id=NEW.id;
END;

-- Both local and remote workers save the file verdict before finishing the job.
CREATE TRIGGER remember_transcode_issue AFTER UPDATE OF status ON jobs
WHEN NEW.job_type='transcode' AND OLD.status='running' AND NEW.status IN ('failed','cancelled')
BEGIN
    UPDATE media_files SET transcode_issue=COALESCE(NEW.error_summary, NEW.status)
    WHERE id=NEW.file_id AND status=CASE NEW.status WHEN 'cancelled' THEN 'hold' ELSE 'error' END;
END;
CREATE TRIGGER remember_health_issue AFTER UPDATE OF status ON jobs
WHEN NEW.job_type='health_check' AND OLD.status='running' AND NEW.status IN ('failed','cancelled')
BEGIN
    UPDATE media_files SET health_issue=COALESCE(NEW.error_summary, NEW.status)
    WHERE id=NEW.file_id AND ((NEW.status='cancelled' AND health_status='unscanned')
        OR (NEW.status='failed' AND health_status IN ('error','corrupted')));
END;
