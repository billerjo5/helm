export type MediaEngine = 'ffmpeg' | 'handbrake' | 'mkvtoolnix';
export type HwAccelPreference = 'auto' | 'nvenc' | 'vaapi' | 'qsv' | 'amf' | 'videotoolbox' | 'cpu';
export type HealthCheckMode = 'off' | 'quick' | 'thorough' | 'both';
export type QuickHealthEngine = 'ffprobe' | 'handbrake';
export type HealthHwBackend =
  | 'auto'
  | 'cuda'
  | 'qsv'
  | 'vaapi'
  | 'd3d11va'
  | 'videotoolbox'
  | 'rkmpp';

export interface HealthCheckPolicy {
  enabled: boolean;
  quickEnabled: boolean;
  thoroughEnabled: boolean;
  quickEngine: QuickHealthEngine;
  allowCpuWorkers: boolean;
  allowGpuWorkers: boolean;
  gpuFallbackToCpu: boolean;
}

export interface NodeHealthCheckConfig {
  cpuInputArgs: string[];
  cpuOutputArgs: string[];
  gpuInputArgs: string[];
  gpuOutputArgs: string[];
  vaapiDevice?: string | null;
  hwaccelBackend: HealthHwBackend;
}
export type FileStatus = 'queued' | 'processing' | 'staged' | 'completed' | 'skipped' | 'error' | 'hold';
export type HealthStatus = 'unscanned' | 'queued' | 'healthy' | 'corrupted' | 'error';
export type JobType = 'transcode' | 'health_check';
export type JobStatus = 'queued' | 'running' | 'completed' | 'staged' | 'failed' | 'cancelled';
export type StorageMode = 'direct' | 'relay';
export const QUEUE_ORDER_LABELS = {
  oldest_first: 'Oldest added (FIFO)',
  newest_first: 'Newest added',
  no_sort: 'No sort (database order)',
  created_newest: 'Newest created on disk',
  created_oldest: 'Oldest created on disk',
  modified_newest: 'Recently modified',
  modified_oldest: 'Least recently modified',
  largest_first: 'Largest file',
  smallest_first: 'Smallest file',
  bitrate_desc: 'Highest bitrate',
  bitrate_asc: 'Lowest bitrate',
  path_asc: 'Path A–Z',
  path_desc: 'Path Z–A',
  filename_asc: 'Filename A–Z',
  filename_desc: 'Filename Z–A',
  container_asc: 'Container A–Z',
  container_desc: 'Container Z–A',
  audio_codec_asc: 'Audio codec A–Z',
  audio_codec_desc: 'Audio codec Z–A',
  video_codec_asc: 'Video codec A–Z',
  video_codec_desc: 'Video codec Z–A',
  duration_asc: 'Duration · smallest first',
  duration_desc: 'Duration · largest first',
  resolution_asc: 'Resolution · smallest first',
  resolution_desc: 'Resolution · largest first',
} as const;
export type QueueOrder = keyof typeof QUEUE_ORDER_LABELS;

export type BasicCommandMode = 'structured' | 'preset_only' | 'custom_args';
export type CodecFilterMode = 'exclude' | 'include';

export interface CodecFilterRule {
  codec: string;
  enabled: boolean;
  comment?: string | null;
}

export interface BasicProcessingFilter {
  videoCodecsMode: CodecFilterMode;
  videoCodecs: CodecFilterRule[];
  videoSizeMinMb?: number | null;
  videoSizeMaxMb?: number | null;
  videoHeightMin?: number | null;
  videoHeightMax?: number | null;
  videoWidthMin?: number | null;
  videoWidthMax?: number | null;
  audioCodecsMode: CodecFilterMode;
  audioCodecs: CodecFilterRule[];
  audioSizeMinMb?: number | null;
  audioSizeMaxMb?: number | null;
}

export interface AudioTranscodePolicy {
  enabled: boolean;
  targetCodec: string;
  targetContainer: string;
  bitrate?: string | null;
  channels?: number | null;
  sampleRate?: number | null;
  skipIfAlreadyTargetCodec: boolean;
  customArgsOnly: boolean;
  inputArgs: string[];
  extraArgs: string[];
}

export interface TranscodeProfile {
  bilingualEpisode?: boolean;
  enabled: boolean;
  engine: MediaEngine;
  commandMode?: BasicCommandMode;
  targetCodec: string;
  targetContainer: string;
  hwAccel: HwAccelPreference;
  quality: number;
  preset: string;
  audioMode: string;
  stripSubtitles: boolean;
  stripAttachments: boolean;
  skipIfAlreadyTargetCodec: boolean;
  rejectIfLarger: boolean;
  durationTolerancePct: number;
  durationToleranceSecs: number | null;
  inputArgs?: string[];
  extraArgs: string[];
  handbrakePreset: string | null;
  handbrakePresetJson?: string | null;
  mkvKeepLanguages: string[];
  filter?: BasicProcessingFilter;
  audioPolicy?: AudioTranscodePolicy;
}

export type StagingExpireAction = 'reject' | 'approve';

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
  scannerThreads: number;
  intakeDelaySecs: number;
  scanOnStart: boolean;
  skipHardlinks: boolean;
  paused: boolean;
  stagingMode: boolean;
  maxStagedFiles: number;
  minCacheFreeMib: number;
  stagingAutoExpireHours: number;
  stagingExpireAction: StagingExpireAction;
  quarantineDir: string | null;
  autoQuarantineCorrupted: boolean;
  schedule: boolean[];
  healthCheckMode: HealthCheckMode;
  healthCheckGpu?: boolean;
  healthCheckPolicy?: HealthCheckPolicy | null;
  transcodeProfile: TranscodeProfile;
  flowId: string | null;
  priority: number;
  queueOrder: QueueOrder | null;
  requiredNodeTags?: string[];
  variables?: Record<string, string>;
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
  scannerThreads?: number;
  intakeDelaySecs?: number;
  scanOnStart?: boolean;
  skipHardlinks?: boolean;
  paused?: boolean;
  stagingMode?: boolean;
  maxStagedFiles?: number;
  minCacheFreeMib?: number;
  stagingAutoExpireHours?: number;
  stagingExpireAction?: StagingExpireAction;
  quarantineDir?: string | null;
  autoQuarantineCorrupted?: boolean;
  schedule?: boolean[];
  healthCheckMode?: HealthCheckMode;
  healthCheckGpu?: boolean;
  healthCheckPolicy?: HealthCheckPolicy;
  transcodeProfile?: TranscodeProfile;
  flowId?: string | null;
  priority?: number;
  queueOrder?: QueueOrder | null;
  requiredNodeTags?: string[];
  variables?: Record<string, string>;
}

export interface QualityMetricStats {
  mean: number;
  min: number;
  p5: number;
  p95: number;
  max: number;
  frames: number;
}

export interface QualityMetricsSummary {
  vmafNeg?: QualityMetricStats | null;
  cambi?: QualityMetricStats | null;
  ssim?: QualityMetricStats | null;
  ssimulacra2?: QualityMetricStats | null;
  samplingMode: string;
  framesEvaluated: number;
  durationMs: number;
  vmafModel?: string | null;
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
  intake?: { sinceMs: number; checkAtMs: number; hardlinks: number | null; retry: boolean };
  status: FileStatus;
  healthStatus: HealthStatus;
  container: string | null;
  videoCodec: string | null;
  videoWidth: number | null;
  videoHeight: number | null;
  videoBitDepth: number | null;
  hdrFormat: string | null;
  audioCodecs: string[];
  audioLanguages?: string[];
  maxAudioChannels?: number | null;
  hasClosedCaptions?: boolean;
  subtitleCodecs: string[];
  queuePriority?: number;
  durationSecs: number | null;
  bitrateBps: number | null;
  probeJson: Record<string, unknown> | null;
  stagedCachePath: string | null;
  stagedSizeBytes: number | null;
  stagedReviewedAt?: string | null;
  stagedAt?: string | null;
  stagedQualityMetrics?: QualityMetricsSummary | null;
  quarantinedPath?: string | null;
  quarantinedAt?: string | null;
  quarantineReason?: string | null;
  outputPath?: string | null;
  lastError: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface JobLogMatchedLine {
  lineNumber: number;
  text: string;
}

export interface JobLogSearchMatch {
  job: Job;
  matchedLines: JobLogMatchedLine[];
  totalMatchesInJob: number;
}

export interface JobLogSearchResponse {
  query: string;
  scannedJobs: number;
  complete: boolean;
  incompleteJobs: number;
  nextCursor: string | null;
  results: JobLogSearchMatch[];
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
  qualityMetrics?: QualityMetricsSummary | null;
}

export interface NodeCapabilities {
  ffmpegVersion: string | null;
  ffprobeVersion: string | null;
  handbrakeVersion: string | null;
  mkvpropeditVersion: string | null;
  mkvmergeVersion: string | null;
  ccextractorVersion?: string | null;
  vmafVersion?: string | null;
  toolPaths?: Record<string, string>;
  hwEncoders: string[];
  gpus: string[];
  cpuCores: number;
  totalMemoryBytes: number;
}

export interface SystemVersionInfo {
  serverVersion: string;
  webBundleVersion: string | null;
  versionMismatch: boolean;
  minCompatibleNodeVersion: string;
  protocolVersion: number;
  inContainer: boolean;
  os: string;
  arch: string;
}

export interface RuntimeInfo {
  version: string;
  webBundleVersion: string | null;
  versionMismatch: boolean;
  os: string;
  arch: string;
  pid: number;
  uptimeSecs: number;
  timezone: string;
  scheduleSlot: number;
  host: string;
  port: number;
  uiPort: number | null;
  uiRestartCount: number;
  basePath: string;
  internalWorker: boolean;
  inContainer: boolean;
  containerRole: string | null;
  paths: {
    homeDir: string;
    configFile: string | null;
    dataDir: string;
    dbPath: string;
    logsDir: string;
    cacheDir: string;
    updatesDir: string;
    webDir: string | null;
  };
  tools: {
    overrides: Record<string, string | null>;
    resolvedPaths: Record<string, string>;
    versions: Record<string, string | null>;
  };
  tlsPolicy: {
    strictCertificateValidation: boolean;
    insecureOptOutSupported: boolean;
    customCaCert: string | null;
    rejectedInsecureEnv: string[];
    guidance: string;
  };
}

export interface ProcessInfoResponse {
  server: {
    pid: number;
    name: string;
    memoryBytes: number;
    virtualMemoryBytes?: number;
    cpuUsagePct?: number;
    uptimeSecs: number;
    version: string;
    os?: string;
    arch?: string;
  };
  children: Array<{
    pid: number;
    parentPid: number;
    name: string;
    command: string;
    trackedMediaHelper: boolean;
    elapsedSecs: number;
    memoryBytes: number;
    cpuUsagePct: number;
  }>;
  trackedHelperCount: number;
  activeWorkerCount: number;
}

export interface ReleasePackage {
  os: string;
  arch: string;
  fileName: string;
  url: string;
  sha256: string;
  sizeBytes: number;
  kind: string;
}

export interface ReleaseEntry {
  version: string;
  publishedAt: string | null;
  prerelease: boolean;
  notes: string;
  packages?: ReleasePackage[];
  packagesCount?: number;
}

export interface AutoUpdatePolicy {
  enabled: boolean;
  channel: 'stable' | 'prerelease';
  windowStartHour: number;
  windowEndHour: number;
  autoStage: boolean;
  autoRelaunch: boolean;
  alignNodesAfterDrain: boolean;
  rollbackPlan: {
    keepPreviousVersions: number;
    healthCheckTimeoutSecs: number;
    autoRollbackOnFailure: boolean;
  };
}

export interface UpdaterStatusResponse {
  state: {
    status: string;
    activeVersion: string;
    latestAvailable: string | null;
    stagedVersion: string | null;
    stagedBinaryPath: string | null;
    stagedWebDir: string | null;
    stagedSha256: string | null;
    previousVersion: string | null;
    previousBinaryPath: string | null;
    history: Array<{
      version: string;
      binaryPath: string;
      webDir: string | null;
      sha256: string | null;
      installedAt: string;
    }>;
    cachedReleases: ReleaseEntry[];
    lastCheckedAt: string | null;
    lastUpdatedAt: string | null;
    lastError: string | null;
  };
  policy: AutoUpdatePolicy;
  serverVersion: string;
  webBundleVersion: string | null;
  versionMismatch: boolean;
  inContainer: boolean;
  indexUrl: string;
  updatesDir: string;
  updateAvailable: boolean;
  rollbackAvailable: boolean;
  nodeAlignments: Array<{
    nodeId: string;
    name: string;
    isEmbedded: boolean;
    status: string;
    version: string;
    os: string;
    arch: string;
    compatible: boolean;
    alignmentStatus: string;
    reason: string;
  }>;
}

export type HourlySlots = Partial<Record<'transcodeCpu' | 'transcodeGpu' | 'healthCheck' | 'healthCheckGpu', number | null>>;

export interface WorkerLimits {
  excludedLibraryIds: string[];
  gpuAcceptsCpu: boolean;
  awakeWorking: boolean;
  awakeConnected: boolean;
  awakeGraceSecs: number;
  hourlySlots: HourlySlots[];
  scheduleDisabled: boolean;
  maxGpuJobs: number;
  transcodeCpu: number;
  transcodeGpu: number;
  healthCheck: number;
  healthCheckGpu: number;
  relayDownloadMbps: number;
  relayUploadMbps: number;
  minFreeVramMb: number;
}

export interface PathMapping {
  serverPrefix: string;
  nodePrefix: string;
}

export interface NodeMetrics {
  processMemoryBytes: number;
  peakProcessMemoryBytes: number;
  processUptimeSecs: number;
  inhibitor: string;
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
  healthCheckConfig?: NodeHealthCheckConfig;
  pathMappings: PathMapping[];
  allowedLibraryIds: string[];
  tags: string[];
  paused: boolean;
  schedule: boolean[];
  priority: number;
  lastSeenAt: string;
  metrics: NodeMetrics;
}

export interface EnrollmentTokenRecord {
  id: string;
  label: string;
  maxUses: number | null;
  usedCount: number;
  expiresAt: string | null;
  revoked: boolean;
  createdAt: string;
}

export interface CreateEnrollmentTokenResponse {
  token: string;
  record: EnrollmentTokenRecord;
}

export interface PathMappingCheckItem {
  serverPath: string;
  mappedPath: string | null;
  exists: boolean;
  readable: boolean;
  writable: boolean;
  error: string | null;
}

export interface TestPathMappingsResponse {
  nodeId: string;
  storageMode: StorageMode;
  checks: PathMappingCheckItem[];
}

export interface RoutingWaitingReason {
  kind: 'library_tags' | 'handoff' | 'gpu_health' | string;
  scopeId: string;
  scopeName: string;
  requiredTags: string[];
  queuedCount: number;
  reason: string;
}

export interface FlowHandoffRecord {
  id: string;
  fileId: string;
  libraryId: string;
  flowId: string;
  resumeNodeId: string;
  requiredTags: string[];
  requireEmbedded: boolean;
  workingCachePath: string | null;
  workingTargetContainer: string | null;
  workingIsModified: boolean;
  status: string;
  createdAt: string;
  updatedAt: string;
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
  quarantined: number;
  totalSizeBytes: number;
  originalSizeBytes: number;
  spaceSavedBytes: number;
  activeJobs: Job[];
  librariesCount: number;
  pausedLibraries: number;
  onlineNodes: number;
  waitingReasons?: RoutingWaitingReason[];
  serverVersion: string;
  uptimeSecs: number;
}

export interface BucketCount {
  name: string;
  count: number;
  sizeBytes: number;
}

export interface LibrarySavingsStat {
  libraryId: string;
  libraryName: string;
  fileCount: number;
  currentSizeBytes: number;
  originalSizeBytes: number;
  spaceSavedBytes: number;
}

export interface NodeThroughputStat {
  nodeId: string;
  nodeName: string;
  totalJobs: number;
  completedJobs: number;
  failedJobs: number;
  cancelledJobs: number;
  successRatePct: number;
  spaceSavedBytes: number;
}

export interface AnalyticsHistoryPoint {
  date: string;
  completedJobs: number;
  failedJobs: number;
  spaceSavedBytes: number;
  cumulativeSavedBytes: number;
}

export interface AnalyticsSummary {
  byCodec: BucketCount[];
  byContainer: BucketCount[];
  byResolution: BucketCount[];
  byStatus: BucketCount[];
  totalFiles: number;
  totalSizeBytes: number;
  spaceSavedBytes: number;
  reclaimedBytes: number;
  growthBytes: number;
  attemptedSavingsBytes: number;
  legacyEstimateBytes?: number | null;
  range?: string;
  byLibrary?: LibrarySavingsStat[];
  nodeThroughput?: NodeThroughputStat[];
  historySeries?: AnalyticsHistoryPoint[];
  jobsInRange?: number;
  overallSuccessRatePct?: number;
}

export interface DuplicateFileEntry {
  fileId: string;
  libraryId: string;
  libraryName: string;
  fileName: string;
  relativePath: string;
  absPath: string;
  sizeBytes: number;
  videoCodec: string | null;
  videoHeight: number | null;
  durationSecs: number | null;
  inodeKey: string | null;
  contentHash: string | null;
  contentHashMode: string | null;
}

export interface DuplicateGroup {
  key: string;
  kind: 'hardlink' | 'exact_hash' | 'media_properties' | string;
  label: string;
  files: DuplicateFileEntry[];
  reclaimableBytes: number;
}

export interface DuplicateReport {
  hardlinkGroups: DuplicateGroup[];
  exactHashGroups: DuplicateGroup[];
  propertyGroups: DuplicateGroup[];
  totalHardlinkGroups: number;
  totalExactDuplicateGroups: number;
  totalPropertyDuplicateGroups: number;
  estimatedReclaimableBytes: number;
  hashedFiles: number;
  totalIndexedFiles: number;
}

export interface DuplicateScanResult {
  mode: string;
  scannedFiles: number;
  hashedFiles: number;
  skippedUnreadable: number;
  report: DuplicateReport;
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

export interface FlowPosition {
  x: number;
  y: number;
}

export interface FlowNodeData {
  id: string;
  blockType: string;
  label: string;
  position: FlowPosition;
  config: Record<string, unknown>;
}

export interface FlowEdgeData {
  id: string;
  source: string;
  sourceHandle: string;
  target: string;
  targetHandle: string;
}

export interface FlowGraph {
  nodes: FlowNodeData[];
  edges: FlowEdgeData[];
}

export interface FlowRecord {
  id: string;
  name: string;
  description: string;
  version: number;
  graph: FlowGraph;
  isTemplate: boolean;
  templateKey?: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface FlowTemplateStatus {
  key: string;
  name: string;
  description: string;
  nodeCount: number;
  installed: boolean;
  installedFlowId?: string | null;
  installedFlowName?: string | null;
  modified: boolean;
}

export interface InstallFlowTemplatesResponse {
  installed: FlowRecord[];
  skippedKeys: string[];
}

export type ConfigEntityType = 'flow' | 'library';

export interface ConfigRevisionRecord {
  id: string;
  entityType: ConfigEntityType;
  entityId: string;
  revision: number;
  entityName: string;
  summary: string;
  snapshot: Record<string, unknown>;
  createdAt: string;
}

export interface BlockSelectOption {
  value: string;
  label: string;
}

export interface BlockInputField {
  key: string;
  label: string;
  inputType: 'text' | 'number' | 'select' | 'switch' | 'textarea' | 'flow_select';
  defaultValue: unknown;
  placeholder?: string | null;
  help?: string | null;
  options: BlockSelectOption[];
}

export interface BlockPort {
  id: string;
  label: string;
  tone: 'cyan' | 'emerald' | 'amber' | 'rose' | 'slate';
}

export interface BlockDefinition {
  blockType: string;
  name: string;
  category: 'entry' | 'condition' | 'ffmpeg' | 'media' | 'plugin' | 'output' | 'control';
  description: string;
  hasInput: boolean;
  inputs: BlockInputField[];
  outputs: BlockPort[];
}

export interface SimulatedStep {
  nodeId: string;
  blockType: string;
  label: string;
  branchTaken: string | null;
  summary: string;
  commandPreview: string | null;
  subFlowName?: string | null;
  attempt?: number | null;
}

export interface FlowSimulationResult {
  fileId: string;
  fileName: string;
  visitedSteps: SimulatedStep[];
  finalOutcome: string;
  usesGpu: boolean;
  warnings: string[];
}

export interface AutomationRecord {
  id: string;
  name: string;
  enabled: boolean;
  triggerType: 'manual' | 'interval' | 'cron' | 'startup' | 'event';
  triggerConfig: Record<string, unknown>;
  actionType:
    | 'scan_library'
    | 'requeue_errors'
    | 'queue_health_checks'
    | 'http_webhook'
    | 'notify_integration'
    | 'run_flow';
  targetLibraryId: string | null;
  targetLibraryIds?: string[];
  targetNodeIds?: string[];
  flowId: string | null;
  actionConfig: Record<string, unknown>;
  allowOverlap?: boolean;
  lastRunAt: string | null;
  lastStatus: string | null;
  lastMessage: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface AutomationRunRecord {
  id: string;
  automationId: string;
  triggerSource: string;
  status: 'running' | 'ok' | 'error' | 'skipped_overlap' | string;
  message: string;
  targetFlowId: string | null;
  targetLibraryIds: string[];
  targetNodeIds: string[];
  totalFiles: number;
  completedFiles: number;
  failedFiles: number;
  skippedFiles: number;
  startedAt: string;
  finishedAt: string | null;
}

export interface GlobalVariablesPayload {
  variables: Record<string, string>;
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
  | { type: 'node_status_changed'; node_id: string; status: string }
  | { type: 'server_notice'; level: string; message: string };

// ─── Phase 4: Plugins, Integrations, Auth & Backups ──────────────────────────

export type PluginRuntime = 'python3' | 'bash' | 'node' | 'classic' | 'flowjs' | 'executable';

export interface PluginRecord {
  id: string;
  slug: string;
  name: string;
  description: string;
  runtime: PluginRuntime;
  scriptContent: string;
  entrypoint: string | null;
  timeoutSecs: number;
  enabled: boolean;
  lastRunAt: string | null;
  lastStatus: string | null;
  lastMessage: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface PluginTestResult {
  ok: boolean;
  branch: string;
  message: string;
  newWorkingPath: string | null;
  variables: Record<string, unknown>;
  stdout: string;
  stderr: string;
  exitCode: number | null;
  durationMs: number;
}

export type IntegrationKind =
  | 'sonarr'
  | 'radarr'
  | 'plex'
  | 'jellyfin'
  | 'autoscan'
  | 'discord'
  | 'slack'
  | 'apprise'
  | 'webhook';

export interface IntegrationRecord {
  id: string;
  name: string;
  kind: IntegrationKind;
  enabled: boolean;
  url: string;
  hasApiKey: boolean;
  apiKeyHint: string | null;
  events: string[];
  config: Record<string, unknown>;
  lastTriggeredAt: string | null;
  lastStatus: string | null;
  lastMessage: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface IntegrationTestResult {
  ok: boolean;
  statusCode: number | null;
  message: string;
  durationMs: number;
}

export type UserRole = 'admin' | 'operator' | 'viewer';

export interface UserRecord {
  id: string;
  username: string;
  role: UserRole;
  createdAt: string;
  updatedAt: string;
  lastLoginAt: string | null;
  mustChangePassword?: boolean;
  ssoOnly?: boolean;
}

export interface ResetUserPasswordResponse {
  user: UserRecord;
  temporaryPassword: string;
  mustChangePassword: boolean;
}

export type ApiKeyScope = 'read' | 'write' | 'admin';

export interface ApiKeyRecord {
  id: string;
  name: string;
  keyPrefix: string;
  scope: ApiKeyScope;
  createdBy: string | null;
  expiresAt: string | null;
  lastUsedAt: string | null;
  revoked: boolean;
  createdAt: string;
  envManaged?: boolean;
}

export interface CreateApiKeyResponse {
  apiKey: string;
  record: ApiKeyRecord;
}

export interface PublicSsoProvider {
  id: string;
  kind: string;
  name: string;
  loginUrl: string;
}

export interface AuthStatusResponse {
  authEnabled: boolean;
  hasUsers: boolean;
  authenticated: boolean;
  user: UserRecord | null;
  authMethod?: string | null;
  authProvider?: string | null;
  authProviderName?: string | null;
  oidcEnabled?: boolean;
  oidcProviderName?: string | null;
  ssoProviders?: PublicSsoProvider[];
}

export interface OidcConfigView {
  enabled: boolean;
  providerName: string;
  issuerUrl: string;
  clientId: string;
  hasClientSecret: boolean;
  redirectUri: string;
  scopes: string;
  roleClaim: string;
  adminGroups: string[];
  operatorGroups: string[];
  defaultRole: UserRole;
  autoProvisionUsers: boolean;
  syncRoleOnLogin: boolean;
  requireVerifiedEmail: boolean;
  allowNewSignins?: boolean;
  envManaged?: boolean;
}

export interface UpdateOidcConfigRequest {
  enabled: boolean;
  providerName: string;
  issuerUrl: string;
  clientId: string;
  clientSecret?: string;
  clearClientSecret?: boolean;
  redirectUri: string;
  scopes: string;
  roleClaim: string;
  adminGroups: string[];
  operatorGroups: string[];
  defaultRole: UserRole;
  autoProvisionUsers: boolean;
  syncRoleOnLogin: boolean;
  requireVerifiedEmail: boolean;
  allowNewSignins?: boolean;
}

export type SsoProviderKind = 'google' | 'entra' | 'github' | 'oidc';

export interface SsoProviderView {
  id: string;
  kind: SsoProviderKind;
  enabled: boolean;
  allowNewSignins: boolean;
  configured: boolean;
  envManaged: boolean;
  displayName: string;
  issuerUrl: string;
  effectiveIssuerUrl: string;
  tenantId: string;
  apiBaseUrl: string;
  clientId: string;
  hasClientSecret: boolean;
  redirectUri: string;
  scopes: string;
  roleClaim: string;
  adminGroups: string[];
  operatorGroups: string[];
  defaultRole: UserRole;
  autoProvisionUsers: boolean;
  syncRoleOnLogin: boolean;
  requireVerifiedEmail: boolean;
}

export interface UpdateSsoProviderRequest {
  kind?: SsoProviderKind;
  enabled?: boolean;
  allowNewSignins?: boolean;
  displayName?: string;
  issuerUrl?: string;
  tenantId?: string;
  apiBaseUrl?: string;
  clientId?: string;
  clientSecret?: string;
  clearClientSecret?: boolean;
  redirectUri?: string;
  scopes?: string;
  roleClaim?: string;
  adminGroups?: string[];
  operatorGroups?: string[];
  defaultRole?: UserRole;
  autoProvisionUsers?: boolean;
  syncRoleOnLogin?: boolean;
  requireVerifiedEmail?: boolean;
}

export interface GoogleOAuthImportResponse {
  clientId: string;
  hasClientSecret: boolean;
  redirectUris: string[];
  expectedCallbackUrl: string;
  callbackMatched: boolean;
  warnings: string[];
  applied: boolean;
  provider: SsoProviderView | null;
}

export interface LinkedSsoIdentity {
  providerId: string;
  issuer: string;
  email: string | null;
}

export interface PendingSsoAssignment {
  providerId: string;
  email: string;
}

export interface UserLoginMethodsView {
  password: boolean;
  ssoOnly: boolean;
  mustChangePassword: boolean;
  canDisablePassword: boolean;
  providers: LinkedSsoIdentity[];
  pendingProviders: PendingSsoAssignment[];
}

export type BackupKind = 'manual' | 'scheduled' | 'pre_restore';

export interface BackupRecord {
  name: string;
  sizeBytes: number;
  createdAt: string;
  kind?: BackupKind;
}

export interface BackupScheduleConfig {
  enabled: boolean;
  intervalHours: number;
  preferredHour: number;
  retentionCount: number;
}

export interface BackupScheduleStatus {
  config: BackupScheduleConfig;
  enabledAt?: string | null;
  lastRunAt?: string | null;
  lastBackupName?: string | null;
  lastError?: string | null;
  lastPrunedCount: number;
  nextRunAt?: string | null;
  scheduledBackupCount: number;
  serverTimezone: string;
}

export interface RunScheduledBackupResponse {
  backup: BackupRecord;
  prunedNames: string[];
  status: BackupScheduleStatus;
}

export type BackupRunState = 'idle' | 'running' | 'completed' | 'failed' | 'stale';
export type BackupOperationKind = 'backup' | 'restore';

export interface BackupStatusResponse {
  state: BackupRunState;
  inProgress: boolean;
  stale: boolean;
  canReset: boolean;
  staleReason?: string | null;
  runId?: string | null;
  operation?: BackupOperationKind | null;
  kind?: BackupKind | null;
  backupName?: string | null;
  stage?: string | null;
  startedAt?: string | null;
  updatedAt?: string | null;
  completedAt?: string | null;
  bytesWritten?: number | null;
  estimatedTotalBytes?: number | null;
  progressPct: number;
  sizeBytes?: number | null;
  prunedCount: number;
  error?: string | null;
  orphanedTempFiles: string[];
  backupCount: number;
  lastCompletedName?: string | null;
  lastCompletedKind?: BackupKind | null;
  lastCompletedAt?: string | null;
  lastCompletedSizeBytes?: number | null;
}

export interface ResetBackupStatusResponse {
  ok: boolean;
  reset: boolean;
  previousState: BackupRunState;
  cleanedTempFiles: string[];
  status: BackupStatusResponse;
}

export interface RegistryPluginStatus {
  digest: string;
  slug: string;
  name: string;
  version: string;
  category: string;
  tags: string[];
  description: string;
  author: string;
  runtime: PluginRuntime;
  timeoutSecs: number;
  sampleConfig: Record<string, unknown>;
  script: string;
  installed: boolean;
  installedPluginId: string | null;
  installedEnabled: boolean | null;
  matchesRegistryScript: boolean;
}

export interface InstallRegistryPluginResponse {
  action: 'installed' | 'updated';
  plugin: PluginRecord;
}

export interface ExportedFlow {
  exportKey: string;
  name: string;
  description: string;
  graph: FlowGraph;
}

export interface FlowBundle {
  schemaVersion: number;
  kind: 'helm.flow_bundle';
  exportedAt: string;
  primaryFlow: ExportedFlow;
  subFlows: ExportedFlow[];
}

export interface ImportFlowBundleResponse {
  primaryFlow: FlowRecord;
  importedSubFlows: FlowRecord[];
  warnings: string[];
}

export interface ProfileBundle {
  schemaVersion: number;
  kind: 'helm.profile';
  name?: string | null;
  description?: string | null;
  exportedAt: string;
  profile: TranscodeProfile;
}

export interface ValidateProfileResponse {
  profile: TranscodeProfile;
  name: string | null;
  description: string | null;
  warnings: string[];
}

export interface CuratedProfilePreset {
  id: string;
  name: string;
  category: string;
  description: string;
  profile: TranscodeProfile;
}

export interface CacheCapacity {
  cacheDir: string;
  libraryIds: string[];
  maxStagedFiles: number;
  minCacheFreeMib: number;
  availableBytes: number | null;
  staged: number;
  processing: number;
  blockedReason: string | null;
}

export type StagingDecision = 'reviewed' | 'requeue_staged' | 'approve' | 'reject' | 'fail';

export interface StagingResult {
  fileId: string;
  ok: boolean;
  status?: FileStatus;
  cleanupPending?: boolean;
  error?: string;
}

export interface McpPermissions {
  allowRead: boolean;
  allowWrite: boolean;
  allowDestructive: boolean;
  allowVariables: boolean;
  allowRawApi: boolean;
}

export type McpSettingsPatch = Partial<McpPermissions & { enabled: boolean }>;

export interface McpSettings extends McpPermissions {
  enabled: boolean;
  locks: {
    enabled: boolean;
    permissions: boolean;
    enabledEnvVar: string;
    permissionsEnvVar: string;
  };
  hasSeededMcpToken: boolean;
  endpoint: string;
  toolCount: number;
  effectiveTools: { name: string; category: string; description: string }[];
}

interface MonitoredServerCounters {
  totalFiles: number;
  queuedTranscode: number;
  processing: number;
  staged: number;
  completed: number;
  transcodeErrors: number;
  healthQueued: number;
  healthErrors: number;
  activeJobs: number;
  totalNodes: number;
  onlineNodes: number;
  spaceSavedBytes: number;
}

export interface MonitoredServer extends MonitoredServerCounters {
  id: string;
  name: string;
  url: string | null;
  isLocal: boolean;
  enabled: boolean;
  reachable: boolean;
  version: string | null;
  uptimeSecs: number | null;
  error: string | null;
  checkedAt: string;
}

export interface MultiServerSummary {
  generatedAt: string;
  totals: MonitoredServerCounters & {
    serverCount: number;
    onlineServers: number;
    offlineServers: number;
  };
  servers: MonitoredServer[];
}

export interface AddRemoteServerRequest {
  name: string;
  url: string;
  enabled: boolean;
  apiKey?: string;
}

export interface SampleClip {
  fileId: string;
  sourcePath: string;
  samplePath: string;
  fileName: string;
  requestedDurationSecs: number;
  startSecs: number;
  actualDurationSecs: number | null;
  sizeBytes: number;
  videoCodec: string | null;
  container: string | null;
  streamCopied: boolean;
  sourceIntact: boolean;
  createdAt: string;
}

export interface TdarrImportBatch {
  id: string;
  createdAt: string;
  names: string[];
  undone: boolean;
}

export interface TdarrStatusResponse {
  available: boolean;
  local: boolean;
  batches: TdarrImportBatch[];
}

export type TdarrPreviewRequest =
  | { source: 'local' }
  | { source: 'upload'; data: string }
  | { source: 'server' };

export interface TdarrPreviewItem {
  id: string;
  name: string;
  sourcePaths: string[];
  cacheDir: string;
  outputDir: string | null;
  warnings: string[];
  blockers: string[];
  duplicate: boolean;
  processing: boolean;
  healthChecks: boolean;
  requiresOutput: boolean;
}

export interface TdarrPreviewResponse {
  token: string;
  flowCount: number;
  items: TdarrPreviewItem[];
}

export interface TdarrApplyItem {
  id: string;
  sourcePaths: string[];
  cacheDir: string;
  outputDir: string | null;
  settingsOnly: boolean;
}

export interface TdarrApplyRequest {
  token: string;
  items: TdarrApplyItem[];
}

export interface TdarrUndoRequest {
  id: string;
}
