export interface ServerStatus {
  status: string;
  isProduction: boolean;
  os: string;
  version: string;
  buildDate: string;
  uptime: number;
  serverEngine?: string;
}

export interface NodeWorkerJob {
  version?: string;
  footprintId?: string;
  jobId?: string;
  start?: number;
  type?: string;
  fileId?: string;
}

export interface NodeWorker {
  _id: string;
  workerType: 'transcodecpu' | 'transcodegpu' | 'healthcheckcpu' | 'healthcheckgpu' | string;
  created?: boolean;
  idle: boolean;
  isFlowWorker?: boolean;
  bypassWorkerLimits?: boolean;
  workDir?: string;
  sourcefileSizeInGbytes?: number;
  originalfileSizeInGbytes?: number;
  outputFileSizeInGbytes?: number;
  estSize?: number;
  preset?: string;
  file: string;
  percentage?: number;
  fps?: number;
  ETA?: string;
  status?: string;
  statusTs?: number;
  startTime?: number;
  CLIType?: string;
  lastPluginDetails?: {
    source?: string;
    id?: string;
    name?: string;
    number?: string;
    [key: string]: unknown;
  };
  job?: NodeWorkerJob;
  workerLog?: string;
  [key: string]: unknown;
}

export interface NodeResStats {
  process?: {
    uptime?: number;
    heapUsedMB?: string | number;
    heapTotalMB?: string | number;
  };
  os?: {
    cpuPerc?: string | number;
    memUsedGB?: string | number;
    memTotalGB?: string | number;
  };
}

export interface WorkerLimits {
  healthcheckcpu: number;
  healthcheckgpu: number;
  transcodecpu: number;
  transcodegpu: number;
}

export interface TdarrNode {
  _id: string;
  nodeName: string;
  remoteAddress?: string;
  config?: {
    nodeID?: string;
    nodeName?: string;
    serverURL?: string;
    nodeType?: string;
    platform_arch_isdocker?: string;
    priority?: number;
    pollInterval?: number;
    logLevel?: string;
    [key: string]: unknown;
  };
  workers: Record<string, NodeWorker>;
  resStats?: NodeResStats;
  workerLimits: WorkerLimits;
  nodePaused?: boolean;
  scheduleEnabled?: boolean;
  processPriority?: string;
  nodeTags?: string;
  allowGpuDoCpu?: boolean;
  maxGpuWorkers?: number;
  priority?: number;
  nodeEngine?: string;
  protocolVersion?: string | number;
  lastSeenTime?: number;
  librariesToNotProcess?: Record<string, boolean>;
  queueLengths?: Record<string, number>;
  [key: string]: unknown;
}

export interface StatisticsDoc {
  _id: string;
  totalFileCount: number;
  totalTranscodeCount: number;
  totalHealthCheckCount: number;
  sizeDiff: number;
  DBFetchTime?: string;
  DBLoadStatus?: string;
  DBQueue?: number;
  processWarning?: string;
  tdarrScore?: string | number;
  healthCheckScore?: string | number;
  table0Count: number;
  table1Count: number;
  table2Count: number;
  table3Count: number;
  table4Count: number;
  table5Count: number;
  table6Count: number;
  table0ViewableCount?: number;
  table1ViewableCount?: number;
  table2ViewableCount?: number;
  table3ViewableCount?: number;
  table4ViewableCount?: number;
  table5ViewableCount?: number;
  table6ViewableCount?: number;
  table7ViewableCount?: number;
  [key: string]: unknown;
}

export interface PieStatItem {
  name: string;
  value: number;
}

export interface PieStatsResponse {
  pieStats: {
    totalFiles: number;
    totalTranscodeCount: number;
    sizeDiff: number;
    totalHealthCheckCount: number;
    status?: {
      transcode?: PieStatItem[];
      healthcheck?: PieStatItem[];
    };
    video?: {
      codecs?: PieStatItem[];
      containers?: PieStatItem[];
      resolutions?: PieStatItem[];
    };
    audio?: {
      codecs?: PieStatItem[];
      containers?: PieStatItem[];
    };
  };
}

export interface MediaFileDoc {
  _id: string;
  file: string;
  fileNameWithoutExtension?: string;
  DB: string;
  footprintId?: string;
  container?: string;
  file_size?: number;
  old_size?: number;
  new_size?: number;
  video_codec_name?: string;
  video_resolution?: string;
  audio_codec_name?: string;
  fileMedium?: string;
  TranscodeDecisionMaker?: string;
  HealthCheck?: string;
  lastPluginDetails?: string;
  lastTranscodeDate?: number;
  lastHealthCheckDate?: number;
  createdAt?: number;
  bumped?: number | boolean;
  holdUntil?: number;
  hasClosedCaptions?: boolean;
  history?: string;
  ffProbeData?: {
    format?: Record<string, unknown>;
    streams?: Array<Record<string, unknown>>;
  };
  mediaInfo?: Record<string, unknown>;
  scannerReads?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface StagedItem {
  _id: string;
  workerType?: string;
  start?: number;
  end?: number;
  job?: NodeWorkerJob;
  originalLibraryFile?: MediaFileDoc;
  newFile?: MediaFileDoc;
  verdict?: string;
  lastPluginDetails?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface ClientTableResponse<T = MediaFileDoc> {
  array: T[];
  totalCount: number;
}

export interface LibraryPluginItem {
  id: string;
  checked?: boolean;
  source?: 'Community' | 'Local' | string;
  priority?: number;
  InputsDB?: Record<string, unknown>;
  [key: string]: unknown;
}

export interface LibraryScheduleItem {
  _id?: string;
  checked?: boolean;
  [key: string]: unknown;
}

export interface LibrarySettings {
  _id: string;
  name: string;
  priority?: number;
  folder: string;
  cache: string;
  output?: string;
  foldersToIgnore?: string;
  foldersToIgnoreCaseInsensitive?: boolean;
  folderToFolderConversion?: boolean;
  folderToFolderConversionDeleteSource?: boolean;
  folderToFolderRecordHistory?: boolean;
  copyIfConditionsMet?: boolean;
  container?: string;
  containerFilter?: string;
  folderWatching?: boolean;
  folderWatchScanInterval?: number;
  useFsEvents?: boolean;
  scheduledScanFindNew?: boolean;
  processLibrary?: boolean;
  processTranscodes?: boolean;
  processHealthChecks?: boolean;
  scanOnStart?: boolean;
  exifToolScan?: boolean;
  mediaInfoScan?: boolean;
  ffprobeShowData?: boolean;
  closedCaptionScan?: boolean;
  holdNewFiles?: boolean;
  holdFor?: number;
  holdForDisplayUnit?: string;
  scannerThreadCount?: number;
  flowId?: string;
  pluginIDs?: LibraryPluginItem[];
  schedule?: LibraryScheduleItem[];
  filterResolutionsSkip?: string;
  filterCodecsSkip?: string;
  filterContainersSkip?: string;
  filterHardlinked?: boolean;
  processPluginsSequentially?: boolean;
  totalTranscodeCount?: number;
  totalHealthCheckCount?: number;
  sizeDiff?: number;
  createdAt?: number;
  [key: string]: unknown;
}

export interface FlowPluginDisplayConditionInput {
  name: string;
  value: string | boolean | number;
  condition: '===' | '!==' | string;
}

export interface FlowPluginDisplayConditionSet {
  logic: 'AND' | 'OR' | string;
  inputs: FlowPluginDisplayConditionInput[];
}

export interface FlowPluginDisplayConditions {
  logic: 'AND' | 'OR' | string;
  sets: FlowPluginDisplayConditionSet[];
}

export interface FlowPluginInputDef {
  label: string;
  name: string;
  type: 'string' | 'number' | 'boolean' | string;
  defaultValue?: string | number | boolean;
  inputUI?: {
    type?: 'text' | 'textarea' | 'dropdown' | 'switch' | 'directory' | string;
    options?: string[];
    displayConditions?: FlowPluginDisplayConditions;
    style?: Record<string, string>;
  };
  tooltip?: string;
}

export interface FlowPluginOutputDef {
  number: number;
  tooltip?: string;
}

export interface FlowPluginSchema {
  name: string;
  description?: string;
  style?: {
    borderColor?: string;
    [key: string]: string | undefined;
  };
  tags?: string;
  isStartPlugin?: boolean;
  pType?: string;
  requiresVersion?: string;
  sidebarPosition?: number;
  icon?: string;
  inputs?: FlowPluginInputDef[];
  outputs?: FlowPluginOutputDef[];
  sourceRepo: 'Community' | 'Local' | string;
  pluginName: string;
  version: string;
  categoryFolder?: string;
}

export interface FlowNodeData {
  id: string;
  name: string;
  pluginName: string;
  sourceRepo: string;
  version: string;
  position: { x: number; y: number };
  inputsDB?: Record<string, unknown>;
  fpEnabled?: boolean;
  [key: string]: unknown;
}

export interface FlowEdgeData {
  id: string;
  source: string;
  sourceHandle?: string | null;
  target: string;
  targetHandle?: string | null;
  [key: string]: unknown;
}

export interface TdarrFlow {
  _id: string;
  name: string;
  description?: string;
  priority?: number;
  isUiLocked?: boolean;
  flowPlugins: FlowNodeData[];
  flowEdges: FlowEdgeData[];
  [key: string]: unknown;
}

export interface FlowTemplate {
  name: string;
  description?: string;
  tags?: string;
  flowPlugins: FlowNodeData[];
  flowEdges: FlowEdgeData[];
  [key: string]: unknown;
}

export interface AutomationDoc {
  _id: string;
  name: string;
  flowId: string;
  libraryIds?: string[];
  cronEnabled?: boolean;
  cronExpression?: string;
  runOnStartup?: boolean;
  targetNodeNames?: string[];
  targetNodeIds?: string[];
  defaultPayload?: Record<string, unknown>;
  lastRunTime?: number;
  isRunning?: boolean;
  executeImmediately?: boolean;
  bypassWorkerLimits?: boolean;
  bypassStagedFileLimit?: boolean;
  [key: string]: unknown;
}

export interface JobReportEntry {
  filename: string;
  lastModifiedMs?: number;
}

export interface BackupEntry {
  name: string;
  size?: string | number;
  statSync?: {
    size?: number;
    mtimeMs?: number;
    ctimeMs?: number;
  };
}

export interface ClassicPluginInfo {
  id: string;
  Name?: string;
  Type?: string;
  Operation?: string;
  Description?: string;
  Version?: string;
  Tags?: string;
  Inputs?: Array<{
    name: string;
    type?: string;
    defaultValue?: string;
    inputUI?: { type?: string; options?: string[] };
    tooltip?: string;
  }>;
  source?: string;
  [key: string]: unknown;
}

export interface SettingsGlobal {
  _id: string;
  [key: string]: unknown;
}
