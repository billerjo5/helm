-- Persist a SHA-256 content fingerprint for staged cache outputs so manual and automatic
-- approval can detect substituted or corrupted cache files (including same-size replacements)
-- and fail safe for legacy rows staged without a recorded fingerprint.
ALTER TABLE media_files ADD COLUMN staged_output_sha256 TEXT;
