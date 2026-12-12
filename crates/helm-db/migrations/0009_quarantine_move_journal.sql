-- The quarantine path protects the row from pruning and dispatch during both directions.
-- Retain the private source until publication has been recorded durably.
ALTER TABLE media_files ADD COLUMN pending_move_json TEXT;
ALTER TABLE media_files ADD COLUMN move_published INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_pending_moves ON media_files(id) WHERE pending_move_json IS NOT NULL;
