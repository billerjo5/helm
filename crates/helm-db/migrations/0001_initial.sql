-- Helm initial SQLite schema (WAL mode)

CREATE TABLE IF NOT EXISTS libraries (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    source_paths_json TEXT NOT NULL,
    cache_dir TEXT NOT NULL,
    output_dir TEXT,
    container_filter_json TEXT NOT NULL,
    exclude_patterns_json TEXT NOT NULL,
    folder_watch INTEGER NOT NULL DEFAULT 1,
    scan_interval_secs INTEGER NOT NULL DEFAULT 3600,
    paused INTEGER NOT NULL DEFAULT 0,
    staging_mode INTEGER NOT NULL DEFAULT 1,
    schedule_json TEXT NOT NULL,
    health_check_mode TEXT NOT NULL DEFAULT 'quick',
    transcode_profile_json TEXT NOT NULL,
    flow_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS media_files (
    id TEXT PRIMARY KEY,
    library_id TEXT NOT NULL,
    abs_path TEXT NOT NULL UNIQUE,
    relative_path TEXT NOT NULL,
    file_name TEXT NOT NULL,
    extension TEXT NOT NULL,
    size_bytes INTEGER NOT NULL,
    original_size_bytes INTEGER NOT NULL,
    mtime_ms INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'queued',
    health_status TEXT NOT NULL DEFAULT 'queued',
    container TEXT,
    video_codec TEXT,
    video_width INTEGER,
    video_height INTEGER,
    video_bit_depth INTEGER,
    hdr_format TEXT,
    audio_codecs_json TEXT NOT NULL DEFAULT '[]',
    subtitle_codecs_json TEXT NOT NULL DEFAULT '[]',
    duration_secs REAL,
    bitrate_bps INTEGER,
    probe_json TEXT,
    staged_cache_path TEXT,
    staged_size_bytes INTEGER,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (library_id) REFERENCES libraries(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_media_files_library ON media_files(library_id);
CREATE INDEX IF NOT EXISTS idx_media_files_status ON media_files(status);
CREATE INDEX IF NOT EXISTS idx_media_files_health ON media_files(health_status);
CREATE INDEX IF NOT EXISTS idx_media_files_codec ON media_files(video_codec);

CREATE TABLE IF NOT EXISTS jobs (
    id TEXT PRIMARY KEY,
    file_id TEXT NOT NULL,
    library_id TEXT NOT NULL,
    file_name TEXT NOT NULL,
    job_type TEXT NOT NULL,
    engine TEXT NOT NULL,
    node_id TEXT NOT NULL,
    worker_slot TEXT NOT NULL,
    status TEXT NOT NULL,
    priority INTEGER NOT NULL DEFAULT 0,
    progress_pct REAL NOT NULL DEFAULT 0.0,
    fps REAL NOT NULL DEFAULT 0.0,
    speed REAL NOT NULL DEFAULT 0.0,
    eta_secs REAL,
    current_step TEXT NOT NULL DEFAULT '',
    input_size_bytes INTEGER NOT NULL DEFAULT 0,
    output_size_bytes INTEGER,
    command_preview TEXT,
    started_at TEXT NOT NULL,
    finished_at TEXT,
    report_path TEXT,
    error_summary TEXT,
    FOREIGN KEY (file_id) REFERENCES media_files(id) ON DELETE CASCADE,
    FOREIGN KEY (library_id) REFERENCES libraries(id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_jobs_status ON jobs(status);
CREATE INDEX IF NOT EXISTS idx_jobs_file ON jobs(file_id);
CREATE INDEX IF NOT EXISTS idx_jobs_started ON jobs(started_at DESC);

CREATE TABLE IF NOT EXISTS nodes (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    is_embedded INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'online',
    os TEXT NOT NULL,
    arch TEXT NOT NULL,
    version TEXT NOT NULL,
    storage_mode TEXT NOT NULL DEFAULT 'direct',
    capabilities_json TEXT NOT NULL,
    worker_limits_json TEXT NOT NULL,
    path_mappings_json TEXT NOT NULL DEFAULT '[]',
    paused INTEGER NOT NULL DEFAULT 0,
    priority INTEGER NOT NULL DEFAULT 0,
    last_seen_at TEXT NOT NULL,
    metrics_json TEXT NOT NULL DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS flows (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    version INTEGER NOT NULL DEFAULT 1,
    graph_json TEXT NOT NULL,
    is_template INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
