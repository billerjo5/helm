-- Gap 14: Duplicate media detection fingerprints/inodes and historical analytics index

ALTER TABLE media_files ADD COLUMN content_hash TEXT;
ALTER TABLE media_files ADD COLUMN content_hash_mode TEXT;
ALTER TABLE media_files ADD COLUMN inode_key TEXT;

CREATE INDEX IF NOT EXISTS idx_media_files_content_hash
    ON media_files(content_hash) WHERE content_hash IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_media_files_inode_key
    ON media_files(inode_key) WHERE inode_key IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_jobs_finished_status_node
    ON jobs(finished_at, status, node_id, library_id);
