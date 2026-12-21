-- Protect ownership even for an unguarded maintenance query or a cascading
-- library delete. Never let an outstanding move or review become an orphan.
CREATE TRIGGER protect_pending_media BEFORE DELETE ON media_files
WHEN OLD.status = 'staged' OR OLD.pending_move_json IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'Cannot remove media awaiting review or move recovery');
END;
