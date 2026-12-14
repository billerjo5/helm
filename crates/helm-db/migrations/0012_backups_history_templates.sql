-- Gap #10: Scheduled backup state, per-flow/per-library configuration revision history,
-- and stable starter flow template identifiers.

ALTER TABLE flows ADD COLUMN template_key TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_flows_template_key
    ON flows(template_key)
    WHERE template_key IS NOT NULL;

-- Safely backfill stable template keys for at most ONE deterministic untouched starter template
-- per key (oldest created_at, then id) so duplicate flow names never violate the unique index.
UPDATE flows
SET template_key = 'hevc-gpu-auto-staged'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'HEVC GPU / Auto Transcode (Staged)'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'hevc-gpu-auto-staged');

UPDATE flows
SET template_key = 'av1-high-efficiency-replace'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'AV1 High-Efficiency Pipeline (Auto Replace)'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'av1-high-efficiency-replace');

UPDATE flows
SET template_key = 'mkv-remux-cleanup'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'MKV Remux & Cleanup (MKVToolNix)'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'mkv-remux-cleanup');

UPDATE flows
SET template_key = 'thorough-health-check'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'Thorough Health Check'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'thorough-health-check');

UPDATE flows
SET template_key = 'hevc-quality-gated-vmaf'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'HEVC Quality-Gated (VMAF NEG + SSIMULACRA2)'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'hevc-quality-gated-vmaf');

UPDATE flows
SET template_key = 'plex-jellyfin-track-cleanup'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'Plex / Jellyfin Track Cleanup & Stereo Compat (Lossless Remux)'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'plex-jellyfin-track-cleanup');

UPDATE flows
SET template_key = 'adaptive-hevc-quality-stepdown'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'Adaptive HEVC Quality Step-Down (VMAF NEG >= 93)'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'adaptive-hevc-quality-stepdown');

UPDATE flows
SET template_key = 'dolby-vision-hdr10-safe-10bit'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'Dolby Vision / HDR10+ Safe 10-Bit Pipeline'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'dolby-vision-hdr10-safe-10bit');

UPDATE flows
SET template_key = 'zero-remux-mkv-header-cleanup'
WHERE id = (
    SELECT id FROM flows
    WHERE is_template = 1 AND template_key IS NULL AND name = 'Zero-Remux MKV Header & Stats Cleanup (MKVPropEdit)'
    ORDER BY created_at ASC, id ASC
    LIMIT 1
)
AND NOT EXISTS (SELECT 1 FROM flows WHERE template_key = 'zero-remux-mkv-header-cleanup');

-- Per-flow and per-library revision history for selective single-item rollback.
CREATE TABLE IF NOT EXISTS config_revisions (
    id TEXT PRIMARY KEY,
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    revision INTEGER NOT NULL,
    entity_name TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    snapshot_json TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_config_revisions_entity_rev
    ON config_revisions(entity_type, entity_id, revision);

CREATE INDEX IF NOT EXISTS idx_config_revisions_lookup
    ON config_revisions(entity_type, entity_id, revision DESC);
