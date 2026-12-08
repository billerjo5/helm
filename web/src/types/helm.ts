export type MediaEngine = 'ffmpeg' | 'handbrake' | 'mkvtoolnix';
export type HwAccelPreference = 'auto' | 'nvenc' | 'vaapi' | 'qsv' | 'amf' | 'videotoolbox' | 'cpu';
export type HealthCheckMode = 'off' | 'quick' | 'thorough';
export type FileStatus = 'queued' | 'processing' | 'staged' | 'completed' | 'skipped' | 'error' | 'hold';
export type HealthStatus = 'unscanned' | 'queued' | 'healthy' | 'corrupted' | 'error';
export type JobType = 'transcode' | 'health_check';
export type JobStatus = 'queued' | 'running' | 'completed' | 'staged' | 'failed' | 'cancelled';
export type StorageMode = 'direct' | 'relay';

export interface TranscodeProfile {
  enabled: boolean;
  engine: MediaEngine;
  targetCodec: string;
  targetContainer: string;
  hwAccel: HwAccelPreference;
  quality: number;
  preset: string;
  audioMode: string;
  stripSubtitles: boolean;
  skipIfAlreadyTargetCodec: boolean;
  rejectIfLarger: boolean;
  durationTolerancePct: number;
  extraArgs: string[];
  handbrakePreset: string | null;
  mkvKeepLanguages: string[];
}

export interface Library {
  id: string;
  name: string;
  sourcePaths: string[];
  cacheDir: string;
  outputDir: string | null;
  containerFilter: string[];
  excludePatterns: string[];
  folderWatch: boolean;
  scanIntervalSecs: number;
  paused: boolean;
  stagingMode: boolean;
  schedule: boolean[];
  healthCheckMode: HealthCheckMode;
  transcodeProfile: TranscodeProfile;
  flowId: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface CreateLibraryRequest {
  name: string;
  sourcePaths: string[];
  cacheDir: string;
  outputDir?: string | null;
  containerFilter?: string[];
  excludePatterns?: string[];
  folderWatch?: boolean;
  scanIntervalSecs?: number;
  paused?: boolean;
  stagingMode?: boolean;
  schedule?: boolean[];
  healthCheckMode?: HealthCheckMode;
  transcodeProfile?: TranscodeProfile;
}

export interface MediaFile {
  id: string;
  libraryId: string;
  absPath: string;
  relativePath: string;
  fileName: string;
  extension: string;
  sizeBytes: number;
  originalSizeBytes: number;
  mtimeMs: number;
  status: FileStatus;
  healthStatus: HealthStatus;
  container: string | null;
  videoCodec: string | null;
  videoWidth: number | null;
  videoHeight: number | null;
  videoBitDepth: number | null;
  hdrFormat: string | null;
  audioCodecs: string[];
  subtitleCodecs: string[];
  durationSecs: number | null;
  bitrateBps: number | null;
  probeJson: Record<string, unknown> | null;
  stagedCachePath: string | null;
  stagedSizeBytes: number | null;
  outputPath?: string | null;
  lastError: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface Job {
  id: string;
  fileId: string;
  libraryId: string;
  fileName: string;
  jobType: JobType;
  engine: MediaEngine;
  nodeId: string;
  workerSlot: string;
  status: JobStatus;
  priority: number;
  progressPct: number;
  fps: number;
  speed: number;
  etaSecs: number | null;
  currentStep: string;
  inputSizeBytes: number;
  outputSizeBytes: number | null;
  commandPreview: string | null;
  startedAt: string;
  finishedAt: string | null;
  reportPath: string | null;
  errorSummary: string | null;
}

export interface NodeCapabilities {
  ffmpegVersion: string | null;
  ffprobeVersion: string | null;
  handbrakeVersion: string | null;
  mkvpropeditVersion: string | null;
  mkvmergeVersion: string | null;
  hwEncoders: string[];
  gpus: string[];
  cpuCores: number;
  totalMemoryBytes: number;
}

export interface WorkerLimits {
  transcodeCpu: number;
  transcodeGpu: number;
  healthCheck: number;
}

export interface PathMapping {
  serverPrefix: string;
  nodePrefix: string;
}

export interface NodeMetrics {
  cpuUsagePct: number;
  memoryUsedBytes: number;
  memoryTotalBytes: number;
  gpuUsagePct: number | null;
  gpuVramUsedMb: number | null;
  gpuVramTotalMb: number | null;
  activeWorkers: number;
}

export interface NodeRecord {
  id: string;
  name: string;
  isEmbedded: boolean;
  status: string;
  os: string;
  arch: string;
  version: string;
  storageMode: StorageMode;
  capabilities: NodeCapabilities;
  workerLimits: WorkerLimits;
  pathMappings: PathMapping[];
  paused: boolean;
  priority: number;
  lastSeenAt: string;
  metrics: NodeMetrics;
}

export interface DashboardSummary {
  totalFiles: number;
  queuedTranscode: number;
  processing: number;
  staged: number;
  completed: number;
  skipped: number;
  transcodeErrors: number;
  hold: number;
  healthQueued: number;
  healthy: number;
  healthErrors: number;
  totalSizeBytes: number;
  originalSizeBytes: number;
  spaceSavedBytes: number;
  activeJobs: Job[];
  librariesCount: number;
  pausedLibraries: number;
  onlineNodes: number;
  serverVersion: string;
  uptimeSecs: number;
}

export interface BucketCount {
  name: string;
  count: number;
  sizeBytes: number;
}

export interface AnalyticsSummary {
  byCodec: BucketCount[];
  byContainer: BucketCount[];
  byResolution: BucketCount[];
  byStatus: BucketCount[];
  totalFiles: number;
  totalSizeBytes: number;
  spaceSavedBytes: number;
}

export interface PagedResult<T> {
  items: T[];
  total: number;
  limit: number;
  offset: number;
}

export interface DirectoryEntry {
  name: string;
  path: string;
  isDir: boolean;
}

export interface DirectoryListing {
  path: string;
  parent: string | null;
  entries: DirectoryEntry[];
}

export interface ScanResult {
  libraryId: string;
  scanned: number;
  added: number;
  updated: number;
  removed: number;
  errors: number;
}

export type LiveEvent =
  | { type: 'job_started'; job: Job }
  | {
      type: 'job_progress';
      job_id: string;
      file_id: string;
      progress_pct: number;
      fps: number;
      speed: number;
      eta_secs: number | null;
      current_step: string;
    }
  | { type: 'job_log'; job_id: string; line: string }
  | {
      type: 'job_finished';
      job_id: string;
      file_id: string;
      status: JobStatus;
      output_size_bytes: number | null;
      error_summary: string | null;
    }
  | { type: 'file_updated'; file_id: string; library_id: string }
  | {
      type: 'scan_status';
      library_id: string;
      running: boolean;
      scanned: number;
      added: number;
      message: string;
    }
  | { type: 'node_metrics'; node_id: string; metrics: NodeMetrics }
  | { type: 'server_notice'; level: string; message: string };
