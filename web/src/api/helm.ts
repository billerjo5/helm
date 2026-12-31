import type {
  AddRemoteServerRequest,
  AnalyticsSummary,
  McpSettings,
  McpSettingsPatch,
  MultiServerSummary,
  SampleClip,
  ApiKeyRecord,
  ApiKeyScope,
  AuthStatusResponse,
  AutomationRecord,
  AutomationRunRecord,
  AutoUpdatePolicy,
  BackupRecord,
  BackupScheduleConfig,
  BackupScheduleStatus,
  BackupStatusResponse,
  ResetBackupStatusResponse,
  CacheCapacity,
  StagingDecision,
  StagingResult,
  BlockDefinition,
  ConfigRevisionRecord,
  CreateApiKeyResponse,
  CreateEnrollmentTokenResponse,
  CreateLibraryRequest,
  CuratedProfilePreset,
  DashboardSummary,
  DirectoryListing,
  DuplicateReport,
  DuplicateScanResult,
  EnrollmentTokenRecord,
  FlowBundle,
  FlowGraph,
  FlowHandoffRecord,
  FlowRecord,
  FlowSimulationResult,
  FlowTemplateStatus,
  GlobalVariablesPayload,
  GoogleOAuthImportResponse,
  ImportFlowBundleResponse,
  InstallFlowTemplatesResponse,
  InstallRegistryPluginResponse,
  IntegrationKind,
  IntegrationRecord,
  IntegrationTestResult,
  Job,
  JobLogSearchResponse,
  Library,
  MediaFile,
  NodeCapabilities,
  NodeHealthCheckConfig,
  NodeRecord,
  OidcConfigView,
  PagedResult,
  PathMapping,
  UpdateOidcConfigRequest,
  PluginRecord,
  PluginRuntime,
  PluginTestResult,
  ProcessInfoResponse,
  RegistryPluginStatus,
  ResetUserPasswordResponse,
  ReleaseEntry,
  ReleasePackage,
  RoutingWaitingReason,
  SsoProviderView,
  UpdateSsoProviderRequest,
  UserLoginMethodsView,
  RunScheduledBackupResponse,
  RuntimeInfo,
  ScanResult,
  StorageMode,
  SystemVersionInfo,
  TdarrApplyRequest,
  TdarrImportBatch,
  TdarrPreviewRequest,
  TdarrPreviewResponse,
  TdarrStatusResponse,
  TdarrUndoRequest,
  TestPathMappingsResponse,
  UpdaterStatusResponse,
  UserRecord,
  UserRole,
  ValidateProfileResponse,
  WorkerLimits,
} from '../types/helm';
import { apiUrl } from '../lib/runtime';
import { extractApiErrorMessage } from '../lib/tdarrImport';

let unauthorizedHandler: (() => void) | null = null;

export function setUnauthorizedHandler(fn: (() => void) | null) {
  unauthorizedHandler = fn;
}

async function apiFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(apiUrl(path), {
    credentials: 'same-origin',
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  const text = await res.text();
  if (!res.ok) {
    if (res.status === 401 && unauthorizedHandler && !path.startsWith('/api/v1/auth/')) {
      unauthorizedHandler();
    }
    throw new Error(extractApiErrorMessage(res.status, text, res.statusText));
  }
  return text ? (JSON.parse(text) as T) : (undefined as T);
}

export type CacheEntry = {
  path: string;
  libraries: string[];
  bytes: number;
  modifiedAt: string;
  protected: string | null;
  token: string | null;
};

export type FileFilters = {
    libraryId?: string;
    status?: string;
    healthStatus?: string;
    search?: string;
    videoCodec?: string;
    container?: string;
    hdr?: string;
    audioLanguage?: string;
    minAudioChannels?: number;
    maxAudioChannels?: number;
    closedCaptions?: boolean;
    minHeight?: number;
    maxHeight?: number;
    minSizeMb?: number;
    maxSizeMb?: number;
    pathPrefix?: string;
    quarantined?: boolean;
    sortBy?: string;
    sortDir?: 'asc' | 'desc';
    limit?: number;
    offset?: number;
    audioCodec?: string;
    minBitrateBps?: number;
    maxBitrateBps?: number;
    minDurationSecs?: number;
    maxDurationSecs?: number;
};
export type SelectionAction = 'skip' | 'requeue' | 'health_check' | 'skip_health' | 'reset_priority';
export interface FileSelection {
  previewToken: string;
  matched: number;
  eligible: number;
  affected: number;
  sample: string[];
}

function fileSearch(params: FileFilters) {
  const qs = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value != null && value !== '') qs.set(key, String(value));
  }
  return qs.toString();
}

export const helmApi = {
  // Tdarr Migration Import
  tdarrImportStatus: () => apiFetch<TdarrStatusResponse>('/api/v1/tdarr/status'),
  tdarrPreview: (body: TdarrPreviewRequest) =>
    apiFetch<TdarrPreviewResponse>('/api/v1/tdarr/preview', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  tdarrApply: (body: TdarrApplyRequest) =>
    apiFetch<TdarrImportBatch>('/api/v1/tdarr/apply', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  tdarrUndo: (body: TdarrUndoRequest) =>
    apiFetch<TdarrImportBatch>('/api/v1/tdarr/undo', {
      method: 'POST',
      body: JSON.stringify(body),
    }),

  health: () =>
    apiFetch<{
      ok: boolean;
      name: string;
      version: string;
      uptimeSecs: number;
      dataDir?: string;
      authEnabled?: boolean;
      serverScheduleSlot?: number;
      serverTimezone?: string;
      serverTime?: string;
    }>('/health'),
  performance: (query: string) =>
    apiFetch<import('../lib/performance').PerformanceReport>(`/api/v1/stats/query?${query}`),
  dashboard: () => apiFetch<DashboardSummary>('/api/v1/dashboard'),
  getDashboardWorkspace: () =>
    apiFetch<import('../lib/dashboards').DashboardWorkspace>('/api/v1/dashboards/workspace'),
  saveDashboardWorkspace: async (
    workspace: import('../lib/dashboards').DashboardWorkspace,
  ): Promise<
    | { status: 'saved'; workspace: import('../lib/dashboards').DashboardWorkspace }
    | { status: 'conflict'; current: import('../lib/dashboards').DashboardWorkspace; error: string }
  > => {
    const res = await fetch(apiUrl('/api/v1/dashboards/workspace'), {
      method: 'PUT',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(workspace),
    });
    const text = await res.text();
    let parsed: Record<string, unknown> = {};
    try {
      parsed = text ? (JSON.parse(text) as Record<string, unknown>) : {};
    } catch {
      parsed = {};
    }
    if (res.status === 409 && parsed.current) {
      return {
        status: 'conflict',
        current: parsed.current as import('../lib/dashboards').DashboardWorkspace,
        error: typeof parsed.error === 'string' ? parsed.error : 'Workspace conflict detected',
      };
    }
    if (!res.ok) {
      if (res.status === 401 && unauthorizedHandler) unauthorizedHandler();
      throw new Error(typeof parsed.error === 'string' ? parsed.error : `HTTP ${res.status}`);
    }
    return { status: 'saved', workspace: parsed as unknown as import('../lib/dashboards').DashboardWorkspace };
  },
  getResourceHistory: (range = '24h') =>
    apiFetch<import('../lib/dashboards').ResourceHistoryResponse>(
      `/api/v1/stats/resources?range=${encodeURIComponent(range)}`,
    ),
  getDashboardInventory: (params?: { libraryId?: string; targetCodec?: string }) => {
    const qs = new URLSearchParams();
    if (params?.libraryId) qs.set('libraryId', params.libraryId);
    if (params?.targetCodec) qs.set('targetCodec', params.targetCodec);
    const q = qs.toString();
    return apiFetch<import('../lib/dashboards').DashboardInventoryResponse>(
      `/api/v1/stats/inventory${q ? `?${q}` : ''}`,
    );
  },
  getAnnualSummary: (year: number) =>
    apiFetch<import('../lib/dashboards').AnnualSummaryResponse>(
      `/api/v1/stats/annual?year=${encodeURIComponent(String(year))}`,
    ),
  resetHiddenJobStats: () =>
    apiFetch<{ affected: number }>('/api/v1/stats/reset-hidden', { method: 'POST', body: '{}' }),
  resetJobStatsRange: (body: { from: string; to: string; libraryId?: string }) =>
    apiFetch<{ affected: number; from: string; to: string }>('/api/v1/stats/reset-range', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  analytics: (params?: { range?: string; libraryId?: string }) => {
    const qs = new URLSearchParams();
    if (params?.range) qs.set('range', params.range);
    if (params?.libraryId) qs.set('libraryId', params.libraryId);
    const q = qs.toString();
    return apiFetch<AnalyticsSummary>(`/api/v1/analytics${q ? `?${q}` : ''}`);
  },
  analyticsCsvUrl: (range: string, libraryId?: string) => {
    const qs = new URLSearchParams({ range });
    if (libraryId) qs.set('libraryId', libraryId);
    return apiUrl(`/api/v1/analytics/export.csv?${qs.toString()}`);
  },
  getDuplicates: (libraryId?: string) => {
    const q = libraryId ? `?libraryId=${encodeURIComponent(libraryId)}` : '';
    return apiFetch<DuplicateReport>(`/api/v1/duplicates${q}`);
  },
  scanDuplicates: (body?: { libraryId?: string; mode?: 'sampled' | 'full' }) =>
    apiFetch<DuplicateScanResult>('/api/v1/duplicates/scan', {
      method: 'POST',
      body: JSON.stringify(body ?? {}),
    }),

  mcpSettings: () => apiFetch<McpSettings>('/api/v1/mcp/settings'),
  updateMcpSettings: (settings: McpSettingsPatch) =>
    apiFetch<McpSettings>('/api/v1/mcp/settings', {
      method: 'PUT',
      body: JSON.stringify(settings),
    }),
  serversSummary: () => apiFetch<MultiServerSummary>('/api/v1/servers/summary'),
  addRemoteServer: async (body: AddRemoteServerRequest) => {
    await apiFetch<unknown>('/api/v1/servers', {
      method: 'POST',
      body: JSON.stringify(body),
    });
  },
  removeRemoteServer: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/servers/${encodeURIComponent(id)}`, { method: 'DELETE' }),
  createFileSample: (id: string, body: { durationSecs: number; startSecs: number }) =>
    apiFetch<SampleClip>(`/api/v1/files/${encodeURIComponent(id)}/sample`, {
      method: 'POST',
      body: JSON.stringify(body),
    }),

  // Libraries
  deletedConfigurations: () => apiFetch<ConfigRevisionRecord[]>('/api/v1/config-history'),
  recoverConfiguration: (record: ConfigRevisionRecord, name: string) =>
    apiFetch<Library | FlowRecord>(
      `/api/v1/config-history/${record.entityType}/${encodeURIComponent(record.entityId)}/${record.revision}/recover`,
      { method: 'POST', body: JSON.stringify({ name }) },
    ),
  cloneLibrary: (id: string, body: Pick<Library, 'name' | 'sourcePaths' | 'cacheDir' | 'outputDir' | 'quarantineDir'>) =>
    apiFetch<Library>(`/api/v1/libraries/${encodeURIComponent(id)}/clone`, {
      method: 'POST', body: JSON.stringify(body),
    }),
  copyLibrarySettings: (id: string, targetIds: string[], groups: string[], previewToken?: string) =>
    apiFetch<{
      previewToken?: string;
      updated?: number;
      changes: { id: string; name: string; fields: { field: string; before: unknown; after: unknown }[] }[];
    }>(`/api/v1/libraries/${encodeURIComponent(id)}/copy-settings`, {
      method: 'POST', body: JSON.stringify({ targetIds, groups, previewToken }),
    }),
  listLibraries: () => apiFetch<Library[]>('/api/v1/libraries'),
  createLibrary: (body: CreateLibraryRequest) =>
    apiFetch<Library>('/api/v1/libraries', { method: 'POST', body: JSON.stringify(body) }),
  updateLibrary: (id: string, body: Partial<Library>) =>
    apiFetch<Library>(`/api/v1/libraries/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  deleteLibrary: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/libraries/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  scanLibrary: (id: string, fresh = false) =>
    apiFetch<ScanResult>(`/api/v1/libraries/${encodeURIComponent(id)}/scan`, {
      method: 'POST',
      body: JSON.stringify({ fresh }),
    }),
  listLibraryRevisions: (id: string) =>
    apiFetch<ConfigRevisionRecord[]>(
      `/api/v1/libraries/${encodeURIComponent(id)}/revisions`,
    ),
  restoreLibraryRevision: (id: string, revision: number) =>
    apiFetch<Library>(
      `/api/v1/libraries/${encodeURIComponent(id)}/revisions/${revision}/restore`,
      { method: 'POST' },
    ),

  // Files
  probeSource: (libraryId: string, sourceIndex: number, relativePath: string) =>
    apiFetch<{
      probe: {
        container: string | null; videoCodec: string | null; hdrFormat: string | null;
        audioCodecs: string[]; rawJson: { streams?: unknown[] };
      };
      mkvmerge: unknown[] | null;
    }>(`/api/v1/libraries/${encodeURIComponent(libraryId)}/probe`, {
      method: 'POST', body: JSON.stringify({ sourceIndex, relativePath }),
    }),
  listFiles: (params: FileFilters) =>
    apiFetch<PagedResult<MediaFile>>(`/api/v1/files?${fileSearch(params)}`),
  exportFilesUrl: (params: FileFilters) => apiUrl(`/api/v1/files/export.csv?${fileSearch(params)}`),
  fileSelection: (filters: FileFilters, action: SelectionAction, previewToken?: string) =>
    apiFetch<FileSelection>('/api/v1/files/selection', {
      method: 'POST',
      body: JSON.stringify({filters, action, previewToken}),
    }),
  getFile: (id: string) => apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}`),
  deleteFile: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/files/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  requeueFile: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/requeue`, { method: 'POST' }),
  updateFilePriority: (
    id: string,
    body: { priority?: number; action?: 'bump' | 'defer' | 'reset' },
  ) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/priority`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  queueHealthCheck: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/health-check`, { method: 'POST' }),
  releaseIntake: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/release-intake`, { method: 'POST' }),
  rescanFile: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/rescan`, { method: 'POST' }),
  cacheEntries: () => apiFetch<CacheEntry[]>('/api/v1/system/cache'),
  cleanCache: (tokens: string[]) => apiFetch<{removed: number; results: {path:string; ok:boolean; error?:string}[]}>('/api/v1/system/cache', {
    method: 'POST', body: JSON.stringify({tokens}),
  }),
  stagingCapacity: () => apiFetch<CacheCapacity[]>('/api/v1/staging/capacity'),
  stagedSelection: (params: FileFilters) =>
    apiFetch<import('../lib/staging').ReviewFile[]>(`/api/v1/staging/selection?${fileSearch(params)}`),
  previewStaged: (versions: Record<string, string>) =>
    apiFetch<import('../lib/staging').StagePreview>('/api/v1/staging/preview', {
      method: 'POST', body: JSON.stringify(versions),
    }),
  reviewStaged: (action: StagingDecision, expectedStagedAt: Record<string, string>) =>
    apiFetch<{ affected: number; results: StagingResult[] }>('/api/v1/files/bulk', {
      method: 'POST',
      body: JSON.stringify({ fileIds: Object.keys(expectedStagedAt), action, expectedStagedAt }),
    }),
  downloadFileUrl: (id: string) => apiUrl(`/api/v1/files/${encodeURIComponent(id)}/download`),
  moveFile: (file: MediaFile, relativePath: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(file.id)}/move`, {
      method: 'POST', body: JSON.stringify({relativePath, expectedUpdatedAt: file.updatedAt}),
    }),
  quarantineFile: (id: string, reason?: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/quarantine`, {
      method: 'POST',
      body: JSON.stringify(reason ? { reason } : {}),
    }),
  restoreQuarantinedFile: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/quarantine/restore`, {
      method: 'POST',
    }),
  deleteQuarantinedFile: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/files/${encodeURIComponent(id)}/quarantine`, {
      method: 'DELETE',
    }),
  bulkFiles: (fileIds: string[], action: string) =>
    apiFetch<{ affected: number; skippedActive?: number; skippedStaged?: number }>('/api/v1/files/bulk', {
      method: 'POST',
      body: JSON.stringify({ fileIds, action }),
    }),

  // Jobs
  listJobs: (params?: {
    limit?: number;
    offset?: number;
    status?: string;
    fileId?: string;
    libraryId?: string;
    jobType?: string;
    nodeId?: string;
  }) => {
    const qs = new URLSearchParams();
    if (params?.limit) qs.set('limit', String(params.limit));
    if (params?.offset) qs.set('offset', String(params.offset));
    if (params?.status && params.status !== 'all') qs.set('status', params.status);
    if (params?.fileId) qs.set('fileId', params.fileId);
    if (params?.libraryId && params.libraryId !== 'all') qs.set('libraryId', params.libraryId);
    if (params?.jobType && params.jobType !== 'all') qs.set('jobType', params.jobType);
    if (params?.nodeId && params.nodeId !== 'all') qs.set('nodeId', params.nodeId);
    return apiFetch<Job[]>(`/api/v1/jobs?${qs.toString()}`);
  },
  listJobsPaged: async (params?: {
    limit?: number;
    offset?: number;
    status?: string;
    libraryId?: string;
    jobType?: string;
    nodeId?: string;
  }): Promise<{ items: Job[]; total: number }> => {
    const qs = new URLSearchParams();
    if (params?.limit) qs.set('limit', String(params.limit));
    if (params?.offset) qs.set('offset', String(params.offset));
    if (params?.status && params.status !== 'all') qs.set('status', params.status);
    if (params?.libraryId && params.libraryId !== 'all') qs.set('libraryId', params.libraryId);
    if (params?.jobType && params.jobType !== 'all') qs.set('jobType', params.jobType);
    if (params?.nodeId && params.nodeId !== 'all') qs.set('nodeId', params.nodeId);
    const res = await fetch(apiUrl(`/api/v1/jobs?${qs.toString()}`), { credentials: 'same-origin' });
    const text = await res.text();
    if (!res.ok) {
      if (res.status === 401 && unauthorizedHandler) unauthorizedHandler();
      throw new Error(`HTTP ${res.status}`);
    }
    const items = text ? (JSON.parse(text) as Job[]) : [];
    const totalHdr = Number(res.headers.get('X-Total-Count'));
    return { items, total: Number.isFinite(totalHdr) ? totalHdr : items.length };
  },
  getJobStorage: () =>
    apiFetch<{ reportCount: number; totalBytes: number; hiddenStatsCount: number }>(
      '/api/v1/jobs/storage',
    ),
  jobReportDownloadUrl: (id: string, anonymize = false) =>
    apiUrl(`/api/v1/jobs/${encodeURIComponent(id)}/download${anonymize ? '?anonymize=true' : ''}`),
  deleteJobReport: (id: string, removeStats = false) =>
    apiFetch<{ deleted: boolean; jobId: string; freedBytes: number }>(
      `/api/v1/jobs/${encodeURIComponent(id)}?removeStats=${removeStats ? 'true' : 'false'}`,
      { method: 'DELETE' },
    ),
  deleteJobReportsBulk: (body: {
    jobIds?: string[];
    status?: string;
    libraryId?: string;
    jobType?: string;
    all?: boolean;
    removeStats?: boolean;
  }) =>
    apiFetch<{ deleted: number; skippedRunning: number; freedBytes: number }>(
      '/api/v1/jobs/delete',
      { method: 'POST', body: JSON.stringify(body) },
    ),
  getJob: (id: string) => apiFetch<Job>(`/api/v1/jobs/${encodeURIComponent(id)}`),
  getJobLog: (id: string) =>
    apiFetch<{ jobId: string; log: string }>(`/api/v1/jobs/${encodeURIComponent(id)}/log`),
  searchJobLogs: (params: {
    q: string;
    status?: string;
    libraryId?: string;
    jobType?: string;
    limit?: number;
    cursor?: string;
    signal?: AbortSignal;
  }) => {
    const qs = new URLSearchParams();
    qs.set('q', params.q);
    if (params.status && params.status !== 'all') qs.set('status', params.status);
    if (params.libraryId && params.libraryId !== 'all') qs.set('libraryId', params.libraryId);
    if (params.jobType && params.jobType !== 'all') qs.set('jobType', params.jobType);
    if (params.limit) qs.set('limit', String(params.limit));
    if (params.cursor) qs.set('cursor', params.cursor);
    return apiFetch<JobLogSearchResponse>(`/api/v1/jobs/search-logs?${qs.toString()}`, {
      signal: params.signal,
      cache: 'no-store',
    });
  },
  cancelJob: (id: string) =>
    apiFetch<{ cancelled: boolean }>(`/api/v1/jobs/${encodeURIComponent(id)}/cancel`, {
      method: 'POST',
    }),

  // Nodes & Enrollment Tokens
  retireWorker: (id: string) => apiFetch<NodeRecord>(`/api/v1/workers/${encodeURIComponent(id)}/retire`, { method: 'POST' }),
  activeWorkers: () => apiFetch<{
    retiring: boolean;
    job: Job; sourcePath: string | null; originalBytes: number | null; usesGpu: boolean;
    finalizing: boolean; acknowledged: boolean; reason: string; elapsedSecs: number | null;
    step: string; stepSecs: number | null; writtenBytes: number | null; estimatedBytes: number | null;
  }[]>('/api/v1/workers'),
  nodeSessions: () => apiFetch<Record<string, {
    sessionId: number; address: string | null; stopping: boolean; supportsControl: boolean; connectedSecs: number;
  }>>('/api/v1/nodes/sessions'),
  nodeLifecycle: (id: string, action: 'restart' | 'disconnect') =>
    apiFetch<{ requested: boolean }>(`/api/v1/nodes/${encodeURIComponent(id)}/${action}`, { method: 'POST' }),
  listNodes: () => apiFetch<NodeRecord[]>('/api/v1/nodes'),
  updateNode: (
    id: string,
    body: {
      name?: string;
      workerLimits?: Partial<WorkerLimits>;
      healthCheckConfig?: NodeHealthCheckConfig;
      pathMappings?: PathMapping[];
      allowedLibraryIds?: string[];
      tags?: string[];
      storageMode?: StorageMode;
      paused?: boolean;
      schedule?: boolean[];
      priority?: number;
    },
  ) =>
    apiFetch<NodeRecord>(`/api/v1/nodes/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  deleteNode: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/nodes/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  redetectNode: (id: string) =>
    apiFetch<NodeCapabilities>(`/api/v1/nodes/${encodeURIComponent(id)}/redetect`, {
      method: 'POST',
    }),
  testNodeMappings: (id: string, serverPaths: string[] = []) =>
    apiFetch<TestPathMappingsResponse>(
      `/api/v1/nodes/${encodeURIComponent(id)}/test-mappings`,
      {
        method: 'POST',
        body: JSON.stringify({ serverPaths }),
      },
    ),
  listEnrollmentTokens: () => apiFetch<EnrollmentTokenRecord[]>('/api/v1/nodes/tokens'),
  createEnrollmentToken: (body: { label: string; maxUses?: number | null; expiresInHours?: number | null }) =>
    apiFetch<CreateEnrollmentTokenResponse>('/api/v1/nodes/tokens', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  revokeEnrollmentToken: (id: string) =>
    apiFetch<{ revoked: boolean }>(`/api/v1/nodes/tokens/${encodeURIComponent(id)}/revoke`, {
      method: 'POST',
    }),
  deleteEnrollmentToken: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/nodes/tokens/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  // System
  capabilities: () => apiFetch<NodeCapabilities>('/api/v1/system/capabilities'),
  runtimeInfo: () => apiFetch<RuntimeInfo>('/api/v1/system/runtime'),
  systemVersion: () => apiFetch<SystemVersionInfo>('/api/v1/system/version'),
  processInfo: () => apiFetch<ProcessInfoResponse>('/api/v1/system/processes'),
  restartServer: (reason?: string) =>
    apiFetch<{ ok: boolean; restarting: boolean; pid: number; terminatedHelpers: number }>(
      '/api/v1/system/restart',
      { method: 'POST', body: JSON.stringify(reason ? { reason } : {}) },
    ),
  restartUi: () =>
    apiFetch<{ ok: boolean; restarted: boolean; uiPort: number; restartCount: number }>(
      '/api/v1/system/restart-ui',
      { method: 'POST' },
    ),
  updaterStatus: () => apiFetch<UpdaterStatusResponse>('/api/v1/updater/status'),
  saveUpdaterPolicy: (policy: AutoUpdatePolicy) =>
    apiFetch<AutoUpdatePolicy>('/api/v1/updater/policy', {
      method: 'PUT',
      body: JSON.stringify(policy),
    }),
  updaterCheck: () =>
    apiFetch<{
      currentVersion: string;
      latestVersion: string | null;
      updateAvailable: boolean;
      checkedAt: string | null;
      inContainer: boolean;
      releases: ReleaseEntry[];
    }>('/api/v1/updater/check', { method: 'POST' }),
  updaterPackages: (body?: { version?: string; os?: string; arch?: string }) =>
    apiFetch<{
      version: string;
      publishedAt: string | null;
      notes: string;
      os: string;
      arch: string;
      packages: ReleasePackage[];
      allPackages: ReleasePackage[];
    }>('/api/v1/updater/packages', {
      method: 'POST',
      body: JSON.stringify(body ?? {}),
    }),
  updaterInstall: (body: { version: string; os?: string; arch?: string; allowDowngrade?: boolean }) =>
    apiFetch<{
      ok: boolean;
      staged: boolean;
      version: string;
      isDowngrade: boolean;
      sha256Verified: boolean;
      sha256: string;
      bytesDownloaded: number;
      binaryPath: string;
      previousVersion: string | null;
      rollbackAvailable: boolean;
    }>('/api/v1/updater/install', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  updaterRelaunch: (body?: {
    version?: string;
    rollback?: boolean;
    drainNodes?: boolean;
    drainTimeoutSecs?: number;
    alignNodes?: boolean;
    force?: boolean;
    dryRun?: boolean;
  }) =>
    apiFetch<{
      ok: boolean;
      relaunching: boolean;
      dryRun: boolean;
      rollback: boolean;
      fromVersion: string;
      targetVersion: string;
      targetBinary: string;
      alignedRemoteNodes: string[];
    }>('/api/v1/updater/relaunch', {
      method: 'POST',
      body: JSON.stringify(body ?? {}),
    }),
  updaterReset: () =>
    apiFetch<{ ok: boolean; previousStatus: string; status: string; cleanedPartFiles: number }>(
      '/api/v1/updater/reset',
      { method: 'POST' },
    ),
  settings: () => apiFetch<Record<string, unknown>>('/api/v1/system/settings'),
  saveSettings: (body: Record<string, unknown>) =>
    apiFetch<Record<string, unknown>>('/api/v1/system/settings', {
      method: 'PUT',
      body: JSON.stringify(body),
    }),
  createBackup: () =>
    apiFetch<{ ok: boolean; name: string; path: string; sizeBytes: number; createdAt: string }>(
      '/api/v1/system/backup',
      {
        method: 'POST',
      },
    ),
  listBackups: () => apiFetch<BackupRecord[]>('/api/v1/system/backups'),
  getBackupStatus: () => apiFetch<BackupStatusResponse>('/api/v1/system/backups/status'),
  resetBackupStatus: () =>
    apiFetch<ResetBackupStatusResponse>('/api/v1/system/backups/reset-status', {
      method: 'POST',
    }),
  getBackupSchedule: () => apiFetch<BackupScheduleStatus>('/api/v1/system/backups/schedule'),
  updateBackupSchedule: (body: BackupScheduleConfig) =>
    apiFetch<BackupScheduleStatus>('/api/v1/system/backups/schedule', {
      method: 'PUT',
      body: JSON.stringify(body),
    }),
  runScheduledBackupNow: () =>
    apiFetch<RunScheduledBackupResponse>('/api/v1/system/backups/run-scheduled', {
      method: 'POST',
    }),
  deleteBackup: (name: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/system/backups/${encodeURIComponent(name)}`, {
      method: 'DELETE',
    }),
  restoreBackup: (name: string, includeAuth = false) =>
    apiFetch<{
      ok: boolean;
      restoredFrom: string;
      restoredTables: number;
      recoveredJobs: number;
      authPreserved: boolean;
      safetyBackup: string;
    }>(`/api/v1/system/backups/${encodeURIComponent(name)}/restore`, {
      method: 'POST',
      body: JSON.stringify({ includeAuth }),
    }),
  backupDownloadUrl: (name: string) =>
    apiUrl(`/api/v1/system/backups/${encodeURIComponent(name)}/download`),

  // Plugins
  libraryStack: (id: string) => apiFetch<{
    revision: string; requiresReplacement: boolean; steps: { id: string; enabled: boolean; inputs: Record<string, unknown> }[];
  }>(`/api/v1/plugins/stacks/${encodeURIComponent(id)}`),
  saveLibraryStack: (id: string, body: { revision: string; replaceFlow: boolean; steps: unknown[] }) =>
    apiFetch<{ revision: string }>(`/api/v1/plugins/stacks/${encodeURIComponent(id)}`, {
      method: 'PUT', body: JSON.stringify(body),
    }),
  pluginDetails: (id: string) =>
    apiFetch<Record<string, unknown>>(`/api/v1/plugins/${encodeURIComponent(id)}/details`, { method: 'POST' }),
  listPlugins: () => apiFetch<PluginRecord[]>('/api/v1/plugins'),
  repository: () => apiFetch<{
    pinned: string | null; current: string | null; latest: string | null; remote: boolean;
    changes: { slug: string; version?: string; removed?: boolean }[];
    revisions: { revision: string; count: number }[];
  }>('/api/v1/plugins/repository'),
  updateRepository: (data: Record<string, unknown>) =>
    apiFetch('/api/v1/plugins/repository', {method: 'POST', body: JSON.stringify(data)}),
  listPluginRegistry: () => apiFetch<RegistryPluginStatus[]>('/api/v1/plugins/registry'),
  installRegistryPlugin: (
    slug: string,
    body: { overwrite?: boolean; enabled?: boolean; expectedDigest?: string } = {},
  ) =>
    apiFetch<InstallRegistryPluginResponse>(
      `/api/v1/plugins/registry/${encodeURIComponent(slug)}/install`,
      {
        method: 'POST',
        body: JSON.stringify(body),
      },
    ),
  createPlugin: (body: {
    slug: string;
    name: string;
    description?: string;
    runtime: PluginRuntime;
    scriptContent?: string;
    entrypoint?: string | null;
    timeoutSecs?: number;
    enabled?: boolean;
  }) =>
    apiFetch<PluginRecord>('/api/v1/plugins', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  updatePlugin: (
    id: string,
    body: Partial<{
      name: string;
      description: string;
      runtime: PluginRuntime;
      scriptContent: string;
      entrypoint: string | null;
      timeoutSecs: number;
      enabled: boolean;
    }>,
  ) =>
    apiFetch<PluginRecord>(`/api/v1/plugins/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  deletePlugin: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/plugins/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  testPlugin: (id: string, body: { fileId?: string | null; config?: Record<string, unknown> }) =>
    apiFetch<PluginTestResult>(`/api/v1/plugins/${encodeURIComponent(id)}/test`, {
      method: 'POST',
      body: JSON.stringify(body),
    }),

  // Integrations
  listIntegrations: () => apiFetch<IntegrationRecord[]>('/api/v1/integrations'),
  createIntegration: (body: {
    name: string;
    kind: IntegrationKind;
    enabled?: boolean;
    url: string;
    apiKey?: string;
    events?: string[];
    config?: Record<string, unknown>;
  }) =>
    apiFetch<IntegrationRecord>('/api/v1/integrations', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  updateIntegration: (
    id: string,
    body: Partial<{
      name: string;
      kind: IntegrationKind;
      enabled: boolean;
      url: string;
      apiKey: string;
      clearApiKey: boolean;
      events: string[];
      config: Record<string, unknown>;
    }>,
  ) =>
    apiFetch<IntegrationRecord>(`/api/v1/integrations/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  deleteIntegration: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/integrations/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  testIntegration: (id: string) =>
    apiFetch<IntegrationTestResult>(`/api/v1/integrations/${encodeURIComponent(id)}/test`, {
      method: 'POST',
    }),

  // Auth, Users & API Keys
  authStatus: () => apiFetch<AuthStatusResponse>('/api/v1/auth/status'),
  authSetup: (username: string, password: string) =>
    apiFetch<{ ok: boolean; user: UserRecord }>('/api/v1/auth/setup', {
      method: 'POST',
      body: JSON.stringify({ username, password }),
    }),
  authLogin: (username: string, password: string) =>
    apiFetch<{ ok: boolean; user: UserRecord }>('/api/v1/auth/login', {
      method: 'POST',
      body: JSON.stringify({ username, password }),
    }),
  authLogout: () => apiFetch<{ ok: boolean }>('/api/v1/auth/logout', { method: 'POST' }),
  getOidcConfig: () => apiFetch<OidcConfigView>('/api/v1/auth/oidc/config'),
  updateOidcConfig: (req: UpdateOidcConfigRequest) =>
    apiFetch<OidcConfigView>('/api/v1/auth/oidc/config', {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  listSsoProviders: () => apiFetch<SsoProviderView[]>('/api/v1/auth/sso/providers'),
  updateSsoProvider: (provider: string, req: UpdateSsoProviderRequest) =>
    apiFetch<SsoProviderView>(`/api/v1/auth/sso/providers/${encodeURIComponent(provider)}`, {
      method: 'PUT',
      body: JSON.stringify(req),
    }),
  importGoogleOAuthJson: (body: {
    credentialsJson: string | Record<string, unknown>;
    redirectUri?: string;
    apply?: boolean;
  }) =>
    apiFetch<GoogleOAuthImportResponse>('/api/v1/auth/sso/providers/google/import-json', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  myLoginMethods: () => apiFetch<UserLoginMethodsView>('/api/v1/auth/me/login-methods'),
  disableOwnPasswordLogin: () =>
    apiFetch<UserLoginMethodsView>('/api/v1/auth/password-login/disable', { method: 'POST' }),
  enableOwnPasswordLogin: (newPassword: string) =>
    apiFetch<UserLoginMethodsView>('/api/v1/auth/password-login/enable', {
      method: 'POST',
      body: JSON.stringify({ newPassword }),
    }),
  unlinkOwnSsoProvider: (provider: string) =>
    apiFetch<UserLoginMethodsView>(
      `/api/v1/auth/sso/${encodeURIComponent(provider)}/unlink`,
      { method: 'POST' },
    ),
  authChangePassword: (currentPassword: string, newPassword: string) =>
    apiFetch<{ ok: boolean }>('/api/v1/auth/change-password', {
      method: 'POST',
      body: JSON.stringify({ currentPassword, newPassword }),
    }),
  authSetMode: (enabled: boolean, password?: string) =>
    apiFetch<{ ok: boolean; authEnabled: boolean }>('/api/v1/auth/mode', {
      method: 'POST',
      body: JSON.stringify({ enabled, password }),
    }),
  listUsers: () => apiFetch<UserRecord[]>('/api/v1/auth/users'),
  createUser: (
    username: string,
    password: string | undefined,
    role: UserRole,
    opts?: {
      passwordLoginEnabled?: boolean;
      ssoOnly?: boolean;
      ssoAssignments?: { providerId: string; email: string }[];
    },
  ) =>
    apiFetch<UserRecord>('/api/v1/auth/users', {
      method: 'POST',
      body: JSON.stringify({
        username,
        password,
        role,
        passwordLoginEnabled: opts?.passwordLoginEnabled,
        ssoOnly: opts?.ssoOnly,
        ssoAssignments: opts?.ssoAssignments,
      }),
    }),
  setUserRole: (id: string, role: UserRole) =>
    apiFetch<UserRecord>(`/api/v1/auth/users/${encodeURIComponent(id)}`, {
      method: 'PATCH', body: JSON.stringify({ role }),
    }),
  resetUserPassword: (id: string, body?: { password?: string; requireChange?: boolean }) =>
    apiFetch<ResetUserPasswordResponse>(
      `/api/v1/auth/users/${encodeURIComponent(id)}/reset-password`,
      {
        method: 'POST',
        body: JSON.stringify(body ?? {}),
      },
    ),
  loginMethods: (id: string) =>
    apiFetch<{
      password: boolean;
      ssoOnly?: boolean;
      mustChangePassword?: boolean;
      providers: { providerId?: string; issuer: string; email: string | null }[];
      pendingProviders?: { providerId: string; email: string }[];
    }>(`/api/v1/auth/users/${encodeURIComponent(id)}/login-methods`),
  updateUserLoginMethods: (
    id: string,
    body: {
      passwordLoginEnabled?: boolean;
      newPassword?: string;
      ssoOnly?: boolean;
      assignProviders?: { providerId: string; email: string }[];
      removeProviders?: string[];
    },
  ) =>
    apiFetch<UserLoginMethodsView>(
      `/api/v1/auth/users/${encodeURIComponent(id)}/login-methods`,
      {
        method: 'PUT',
        body: JSON.stringify(body),
      },
    ),
  adminUnlinkUserSso: (id: string, provider: string) =>
    apiFetch<UserLoginMethodsView>(
      `/api/v1/auth/users/${encodeURIComponent(id)}/sso/${encodeURIComponent(provider)}`,
      { method: 'DELETE' },
    ),
  renameApiKey: (id: string, name: string) =>
    apiFetch<ApiKeyRecord>(`/api/v1/auth/api-keys/${encodeURIComponent(id)}`, {
      method: 'PATCH', body: JSON.stringify({ name }),
    }),
  deleteUser: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/auth/users/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  listApiKeys: () => apiFetch<ApiKeyRecord[]>('/api/v1/auth/api-keys'),
  createApiKey: (body: { name: string; scope: ApiKeyScope; expiresInDays?: number | null }) =>
    apiFetch<CreateApiKeyResponse>('/api/v1/auth/api-keys', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  deleteApiKey: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/auth/api-keys/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),

  // Filesystem & Help Console
  listDir: (path?: string) => {
    const qs = path ? `?path=${encodeURIComponent(path)}` : '';
    return apiFetch<DirectoryListing>(`/api/v1/fs/list${qs}`);
  },
  runHelpCommand: (body: { tool: 'ffmpeg' | 'handbrake'; topic: string; target?: string }) =>
    apiFetch<{
      tool: string;
      topic: string;
      command: string;
      available: boolean;
      exitCode: number | null;
      truncated: boolean;
      output: string;
    }>('/api/v1/system/help-command', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  getCatalogTuning: () =>
    apiFetch<{
      catalogTier: 'standard' | 'medium' | 'large';
      largeCatalogThreshold: number;
      totalFiles: number;
      librariesCount: number;
      onlineNodes: number;
      dbBytes: number;
      recommendedRefreshSecs: number;
      recommendedScannerThreads: number;
      recommendations: Array<{
        id: string;
        severity: 'ok' | 'info' | 'warn';
        title: string;
        detail: string;
      }>;
    }>('/api/v1/system/tuning'),

  // Flows & Blocks
  listBlocks: () => apiFetch<BlockDefinition[]>('/api/v1/blocks'),
  listFlows: () => apiFetch<FlowRecord[]>('/api/v1/flows'),
  listFlowTemplates: () => apiFetch<FlowTemplateStatus[]>('/api/v1/flows/templates'),
  installMissingFlowTemplates: (keys?: string[]) =>
    apiFetch<InstallFlowTemplatesResponse>('/api/v1/flows/templates/install', {
      method: 'POST',
      body: JSON.stringify(keys && keys.length > 0 ? { keys } : {}),
    }),
  listFlowRevisions: (id: string) =>
    apiFetch<ConfigRevisionRecord[]>(`/api/v1/flows/${encodeURIComponent(id)}/revisions`),
  restoreFlowRevision: (id: string, revision: number) =>
    apiFetch<FlowRecord>(
      `/api/v1/flows/${encodeURIComponent(id)}/revisions/${revision}/restore`,
      { method: 'POST' },
    ),
  getFlow: (id: string) => apiFetch<FlowRecord>(`/api/v1/flows/${encodeURIComponent(id)}`),
  createFlow: (body: { name: string; description?: string; graph: FlowGraph; isTemplate?: boolean }) =>
    apiFetch<FlowRecord>('/api/v1/flows', { method: 'POST', body: JSON.stringify(body) }),
  updateFlow: (
    id: string,
    body: { name?: string; description?: string; graph?: FlowGraph; isTemplate?: boolean; expectedUpdatedAt?: string },
  ) =>
    apiFetch<FlowRecord>(`/api/v1/flows/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  deleteFlow: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/flows/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  simulateFlow: (id: string, fileId: string, graph?: FlowGraph) =>
    apiFetch<FlowSimulationResult>(`/api/v1/flows/${encodeURIComponent(id)}/simulate`, {
      method: 'POST',
      body: JSON.stringify({ fileId, graph }),
    }),
  exportFlowBundle: (id: string) =>
    apiFetch<FlowBundle>(`/api/v1/flows/${encodeURIComponent(id)}/export`),
  importFlowBundle: (bundle: FlowBundle, nameOverride?: string) =>
    apiFetch<ImportFlowBundleResponse>('/api/v1/flows/import', {
      method: 'POST',
      body: JSON.stringify({
        bundle,
        nameOverride: nameOverride?.trim() ? nameOverride.trim() : null,
      }),
    }),

  // Profiles
  listProfilePresets: () => apiFetch<CuratedProfilePreset[]>('/api/v1/profiles/presets'),
  validateProfileBundle: (payload: unknown) =>
    apiFetch<ValidateProfileResponse>('/api/v1/profiles/validate', {
      method: 'POST',
      body: JSON.stringify(payload),
    }),

  // Global Flow Variables & Routing Diagnostics
  listWaitingReasons: () => apiFetch<RoutingWaitingReason[]>('/api/v1/system/waiting-reasons'),
  listActiveHandoffs: () => apiFetch<FlowHandoffRecord[]>('/api/v1/handoffs'),
  getGlobalVariables: () => apiFetch<GlobalVariablesPayload>('/api/v1/system/variables'),
  setGlobalVariables: (variables: Record<string, string>) =>
    apiFetch<GlobalVariablesPayload>('/api/v1/system/variables', {
      method: 'PUT',
      body: JSON.stringify({ variables }),
    }),

  // Automations
  automationItems: (id: string, after = -1) =>
    apiFetch<Array<{
      id: string; seq: number; status: string; file: string; library: string; node: string | null;
      elapsedMs: number | null; jobId: string | null; error: string | null; startedAt: string | null;
    }>>(`/api/v1/automation-runs/${encodeURIComponent(id)}/items?after=${after}`),
  clearAutomationHistory: (scope: { runIds: string[] } | { allFinished: true }) =>
    apiFetch<{ deleted: number }>('/api/v1/automation-runs/clear', {
      method: 'POST', body: JSON.stringify(scope),
    }),
  listAutomations: () => apiFetch<AutomationRecord[]>('/api/v1/automations'),
  listAutomationRuns: (automationId?: string, limit = 50) =>
    apiFetch<AutomationRunRecord[]>(
      automationId
        ? `/api/v1/automations/${encodeURIComponent(automationId)}/runs?limit=${limit}`
        : `/api/v1/automation-runs?limit=${limit}`,
    ),
  createAutomation: (body: {
    name: string;
    enabled?: boolean;
    triggerType: string;
    triggerConfig?: Record<string, unknown>;
    actionType: string;
    targetLibraryId?: string | null;
    targetLibraryIds?: string[];
    targetNodeIds?: string[];
    flowId?: string | null;
    actionConfig?: Record<string, unknown>;
    allowOverlap?: boolean;
  }) =>
    apiFetch<AutomationRecord>('/api/v1/automations', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  updateAutomation: (
    id: string,
    body: Partial<{
      name: string;
      enabled: boolean;
      triggerType: string;
      triggerConfig: Record<string, unknown>;
      actionType: string;
      targetLibraryId: string | null;
      targetLibraryIds: string[];
      targetNodeIds: string[];
      flowId: string | null;
      actionConfig: Record<string, unknown>;
      allowOverlap: boolean;
    }>,
  ) =>
    apiFetch<AutomationRecord>(`/api/v1/automations/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  deleteAutomation: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/automations/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  runAutomation: (id: string, targets?: Record<string, string>) =>
    apiFetch<{ ok: boolean; message: string; run?: AutomationRunRecord }>(
      `/api/v1/automations/${encodeURIComponent(id)}/run${targets ? '?' + new URLSearchParams(targets) : ''}`,
      { method: 'POST' },
    ),

  // First-Run Onboarding & Optional Tdarr Migration Status Probe
  getOnboarding: () =>
    apiFetch<import('../lib/onboarding').OnboardingStateResponse>('/api/v1/system/onboarding'),
  updateOnboarding: (body: {
    action: 'complete' | 'skip' | 'reset';
    selectedPath?: import('../lib/onboarding').OnboardingPath;
  }) =>
    apiFetch<import('../lib/onboarding').OnboardingStateResponse>('/api/v1/system/onboarding', {
      method: 'PUT',
      body: JSON.stringify(body),
    }),
  checkOnboardingPath: (body: { path: string; role: 'source' | 'cache'; comparePath?: string }) =>
    apiFetch<import('../lib/onboarding').PathCheckResult>('/api/v1/system/onboarding/check-path', {
      method: 'POST',
      body: JSON.stringify(body),
    }),
  tdarrStatus: async (): Promise<import('../lib/onboarding').TdarrStatusResponse> => {
    try {
      const res = await fetch(apiUrl('/api/v1/tdarr/status'), {
        credentials: 'same-origin',
        headers: { Accept: 'application/json' },
      });
      if (!res.ok) return { available: false };
      const data: unknown = await res.json();
      const available =
        Boolean(data) &&
        typeof data === 'object' &&
        (data as { available?: unknown }).available === true;
      return { available };
    } catch {
      return { available: false };
    }
  },
};
