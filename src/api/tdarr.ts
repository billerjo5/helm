import type {
  AutomationDoc,
  BackupEntry,
  ClassicPluginInfo,
  ClientTableResponse,
  FlowPluginSchema,
  FlowTemplate,
  JobReportEntry,
  LibrarySettings,
  MediaFileDoc,
  PieStatsResponse,
  ServerStatus,
  SettingsGlobal,
  StagedItem,
  StatisticsDoc,
  TdarrFlow,
  TdarrNode,
} from '../types/tdarr';

export class TdarrApiError extends Error {
  status: number;
  body: unknown;

  constructor(status: number, message: string, body?: unknown) {
    super(message);
    this.name = 'TdarrApiError';
    this.status = status;
    this.body = body;
  }
}

/**
 * List of Tdarr API paths this UI depends on.
 * Used both by scripts/check-api-drift.mjs and the in-app API Health Checker.
 */
export const REQUIRED_API_PATHS = [
  { method: 'get', path: '/api/v2/status', feature: 'Server Status' },
  { method: 'get', path: '/api/v2/get-nodes', feature: 'Nodes & Live Workers' },
  { method: 'post', path: '/api/v2/cruddb', feature: 'Libraries, Flows, Automations, Settings' },
  { method: 'post', path: '/api/v2/client/{clientType}', feature: 'Status Queues, Staged & Search' },
  { method: 'post', path: '/api/v2/alter-worker-limit', feature: 'Worker Limit Steppers' },
  { method: 'post', path: '/api/v2/cancel-worker-item', feature: 'Cancel Active Item' },
  { method: 'post', path: '/api/v2/kill-worker', feature: 'Kill Worker' },
  { method: 'post', path: '/api/v2/update-node', feature: 'Node Settings & Pause' },
  { method: 'post', path: '/api/v2/restart-node', feature: 'Restart Node' },
  { method: 'post', path: '/api/v2/sync-plugins', feature: 'Sync Plugins to Node' },
  { method: 'post', path: '/api/v2/scan-files', feature: 'Library Scan' },
  { method: 'post', path: '/api/v2/get-filescanner-status', feature: 'Scanner Status' },
  { method: 'post', path: '/api/v2/kill-file-scanner', feature: 'Stop Scanner' },
  { method: 'post', path: '/api/v2/toggle-folder-watch', feature: 'Folder Watch Toggle' },
  { method: 'post', path: '/api/v2/get-subdirectories', feature: 'Server Directory Picker' },
  { method: 'post', path: '/api/v2/transcode-user-verdict', feature: 'Staged File Approval' },
  { method: 'post', path: '/api/v2/set-all-status', feature: 'Bulk Table Status Reset' },
  { method: 'post', path: '/api/v2/bulk-update-files', feature: 'Bulk File Update' },
  { method: 'post', path: '/api/v2/bulk-delete-files', feature: 'Bulk File Delete' },
  { method: 'post', path: '/api/v2/rescan-file', feature: 'Rescan Single File' },
  { method: 'post', path: '/api/v2/delete-file', feature: 'Delete File from DB' },
  { method: 'post', path: '/api/v2/create-sample', feature: 'Create Sample Clip' },
  { method: 'post', path: '/api/v2/search-flow-plugins', feature: 'Dynamic Flow Plugin Catalog' },
  { method: 'post', path: '/api/v2/search-flow-templates', feature: 'Flow Templates' },
  { method: 'post', path: '/api/v2/search-plugins', feature: 'Classic Plugin Catalog' },
  { method: 'post', path: '/api/v2/update-plugins', feature: 'Update Community Plugins' },
  { method: 'post', path: '/api/v2/read-plugin-text', feature: 'Read Plugin Source' },
  { method: 'post', path: '/api/v2/save-plugin-text', feature: 'Save Local Plugin Source' },
  { method: 'post', path: '/api/v2/copy-community-to-local', feature: 'Fork Community Plugin' },
  { method: 'post', path: '/api/v2/run-automation', feature: 'Run Automation On Demand' },
  { method: 'post', path: '/api/v2/search-job-reports', feature: 'Job Report Browser' },
  { method: 'post', path: '/api/v2/read-job-file', feature: 'Job Report Viewer' },
  { method: 'post', path: '/api/v2/list-footprintId-reports', feature: 'Per-File Job Reports' },
  { method: 'post', path: '/api/v2/delete-job-report', feature: 'Delete Job Report' },
  { method: 'get', path: '/api/v2/get-server-log', feature: 'Server Log Viewer' },
  { method: 'post', path: '/api/v2/get-node-log', feature: 'Node Log Viewer' },
  { method: 'post', path: '/api/v2/stats/get-pies', feature: 'Analytics Charts' },
  { method: 'post', path: '/api/v2/performance-stats', feature: 'Server Performance Telemetry' },
  { method: 'post', path: '/api/v2/get-backups', feature: 'Backup Manager' },
  { method: 'post', path: '/api/v2/create-backup', feature: 'Create Backup' },
  { method: 'post', path: '/api/v2/delete-backup', feature: 'Delete Backup' },
  { method: 'post', path: '/api/v2/get-config-history', feature: 'Config History' },
  { method: 'post', path: '/api/v2/restore-config-history', feature: 'Restore Config Snapshot' },
  { method: 'post', path: '/api/v2/find-duplicates', feature: 'Duplicate Finder' },
] as const;

async function request<T>(
  path: string,
  options?: { method?: string; body?: unknown; rawText?: boolean },
): Promise<T> {
  const method = options?.method || (options?.body !== undefined ? 'POST' : 'GET');
  const headers: Record<string, string> = {};
  if (options?.body !== undefined) {
    headers['Content-Type'] = 'application/json';
  }
  const token =
    typeof window !== 'undefined'
      ? localStorage.getItem('tdarr_helm_token') || localStorage.getItem('tdarr_deck_token')
      : null;
  if (token) {
    headers['Authorization'] = `Bearer ${token}`;
  }

  const res = await fetch(path, {
    method,
    headers,
    body: options?.body !== undefined ? JSON.stringify(options.body) : undefined,
  });

  const text = await res.text();
  if (!res.ok) {
    let parsed: unknown = text;
    try {
      parsed = JSON.parse(text);
    } catch {
      // plain text error
    }
    const msg =
      typeof parsed === 'object' && parsed !== null && 'message' in parsed
        ? String((parsed as { message: unknown }).message)
        : text || `HTTP ${res.status}`;
    throw new TdarrApiError(res.status, msg, parsed);
  }

  if (options?.rawText) {
    return text as unknown as T;
  }

  if (!text) return undefined as unknown as T;
  try {
    return JSON.parse(text) as T;
  } catch {
    return text as unknown as T;
  }
}

export type CrudCollection =
  | 'SettingsGlobalJSONDB'
  | 'LibrarySettingsJSONDB'
  | 'NodeJSONDB'
  | 'StatisticsJSONDB'
  | 'VariablesJSONDB'
  | 'UsersJSONDB'
  | 'ApiKeysJSONDB'
  | 'FlowsJSONDB'
  | 'StagedJSONDB'
  | 'FileJSONDB'
  | 'F2FOutputJSONDB'
  | 'WorkerVerdictHistoryJSONDB'
  | 'JobsJSONDB'
  | 'AutomationsJSONDB';

export const tdarrApi = {
  // Core Status & Spec
  getStatus: () => request<ServerStatus>('/api/v2/status'),
  getOpenApiSpec: () => request<{ openapi?: string; info?: { version?: string }; paths: Record<string, Record<string, unknown>> }>('/api/v2/public/api-docs/json'),
  getHelmConfig: () =>
    fetch('/helm-config.json')
      .then((r) => (r.ok ? r.json() : { tdarrServerUrl: 'http://127.0.0.1:8266', stockUiPort: '8265' }))
      .catch(() => ({ tdarrServerUrl: 'http://127.0.0.1:8266', stockUiPort: '8265' })),

  // Generic CRUDDB + Merge-Safe Update helper (update-resilient!)
  crudAll: <T>(collection: CrudCollection) =>
    request<T[]>('/api/v2/cruddb', {
      body: { data: { collection, mode: 'getAll' } },
    }),

  crudById: <T>(collection: CrudCollection, docID: string) =>
    request<T>('/api/v2/cruddb', {
      body: { data: { collection, mode: 'getById', docID } },
    }),

  crudInsert: <T extends { _id: string }>(collection: CrudCollection, docID: string, obj: T) =>
    request<T>('/api/v2/cruddb', {
      body: { data: { collection, mode: 'insert', docID, obj } },
    }),

  crudUpdate: <T extends Record<string, unknown>>(collection: CrudCollection, docID: string, obj: T) =>
    request<T>('/api/v2/cruddb', {
      body: { data: { collection, mode: 'update', docID, obj } },
    }),

  /**
   * Merge-safe update: fetches the latest upstream document first so any new fields
   * introduced by future Tdarr updates are preserved instead of overwritten.
   */
  crudPatch: async <T extends Record<string, unknown>>(
    collection: CrudCollection,
    docID: string,
    patch: Partial<T>,
  ): Promise<T> => {
    let existing: Record<string, unknown> = {};
    try {
      const fetched = await tdarrApi.crudById<Record<string, unknown>>(collection, docID);
      if (fetched && typeof fetched === 'object') {
        existing = fetched;
      }
    } catch {
      // Fall back to patching directly if getById is unavailable
    }
    const merged = { ...existing, ...patch, _id: docID } as unknown as T;
    return tdarrApi.crudUpdate(collection, docID, merged);
  },

  crudRemoveOne: (collection: CrudCollection, docID: string) =>
    request<unknown>('/api/v2/cruddb', {
      body: { data: { collection, mode: 'removeOne', docID } },
    }),

  // Nodes & Workers
  getNodes: () => request<Record<string, TdarrNode>>('/api/v2/get-nodes'),

  alterWorkerLimit: (
    nodeID: string,
    workerType: 'healthcheckcpu' | 'healthcheckgpu' | 'transcodecpu' | 'transcodegpu',
    process: 'increase' | 'decrease',
  ) =>
    request<unknown>('/api/v2/alter-worker-limit', {
      body: { data: { nodeID, workerType, process } },
    }),

  cancelWorkerItem: (nodeID: string, workerID: string, cause = 'Cancelled from Tdarr Helm') =>
    request<unknown>('/api/v2/cancel-worker-item', {
      body: { data: { nodeID, workerID, cause } },
    }),

  killWorker: (nodeID: string, workerID: string) =>
    request<unknown>('/api/v2/kill-worker', {
      body: { data: { nodeID, workerID } },
    }),

  updateNode: (nodeID: string, nodeUpdates: Record<string, unknown>) =>
    request<unknown>('/api/v2/update-node', {
      body: { data: { nodeID, nodeUpdates } },
    }),

  restartNode: (nodeID: string) =>
    request<unknown>('/api/v2/restart-node', {
      body: { data: { nodeID } },
    }),

  syncPluginsToNodes: () =>
    request<unknown>('/api/v2/sync-plugins', { body: { data: {} } }),

  getNodeLog: (nodeID: string) =>
    request<string>('/api/v2/get-node-log', {
      body: { data: { nodeID } },
      rawText: true,
    }),

  getServerLog: () => request<string>('/api/v2/get-server-log', { rawText: true }),

  // Statistics & Pies
  getStatistics: async (): Promise<StatisticsDoc | null> => {
    const docs = await tdarrApi.crudAll<StatisticsDoc>('StatisticsJSONDB');
    return docs?.[0] || null;
  },

  getPieStats: (libraryId = '') =>
    request<PieStatsResponse>('/api/v2/stats/get-pies', {
      body: { data: { libraryId } },
    }),

  getPerformanceStats: () =>
    request<{ performanceStats?: Record<string, Array<{ ts: number; value: number }>> }>(
      '/api/v2/performance-stats',
      { body: { data: {} } },
    ),

  // Client Tables (Queues, Staged, Search)
  getClientTable: <T = MediaFileDoc>(
    clientType: string,
    params: {
      start?: number;
      pageSize?: number;
      filters?: Array<{ id: string; value: string }>;
      sorts?: Array<{ id: string; desc: boolean }>;
      opts?: Record<string, unknown>;
    } = {},
  ) =>
    request<ClientTableResponse<T>>(`/api/v2/client/${clientType}`, {
      body: {
        data: {
          start: params.start ?? 0,
          pageSize: params.pageSize ?? 50,
          filters: params.filters ?? [],
          sorts: params.sorts ?? [],
          opts: params.opts ?? {},
        },
      },
    }),

  getStagedFiles: (start = 0, pageSize = 50) =>
    tdarrApi.getClientTable<StagedItem>('staged', { start, pageSize }),

  sendStagedVerdict: (obj: StagedItem, verdict: 'accept' | 'requeue' | 'cancel' | string) =>
    request<unknown>('/api/v2/transcode-user-verdict', {
      body: { data: { obj, verdict } },
    }),

  setAllTableStatus: (dbID: string, table: string, mode: string, processStatus: string) =>
    request<unknown>('/api/v2/set-all-status', {
      body: { data: { dbID, table, mode, processStatus } },
    }),

  bulkUpdateFiles: (ids: string[], updates: Record<string, unknown>) =>
    request<unknown>('/api/v2/bulk-update-files', {
      body: { data: { ids, updates } },
    }),

  bulkDeleteFiles: (ids: string[]) =>
    request<unknown>('/api/v2/bulk-delete-files', {
      body: { data: { ids } },
    }),

  rescanFile: (file: MediaFileDoc) =>
    request<unknown>('/api/v2/rescan-file', {
      body: { data: { file } },
    }),

  deleteFileFromDb: (file: MediaFileDoc) =>
    request<unknown>('/api/v2/delete-file', {
      body: { data: { file } },
    }),

  createSample: (filePath: string) =>
    request<unknown>('/api/v2/create-sample', {
      body: { data: { filePath } },
    }),

  // Libraries
  getLibraries: () => tdarrApi.crudAll<LibrarySettings>('LibrarySettingsJSONDB'),

  scanLibrary: (dbID: string, mode: 'scanFindNew' | 'scanFresh', arrayOrPath: string | string[] = '') =>
    request<unknown>('/api/v2/scan-files', {
      body: { data: { scanConfig: { dbID, mode, arrayOrPath } } },
    }),

  getFileScannerStatus: (dbID: string) =>
    request<Record<string, unknown>>('/api/v2/get-filescanner-status', {
      body: { data: { dbID } },
    }),

  killFileScanner: (dbID: string) =>
    request<unknown>('/api/v2/kill-file-scanner', {
      body: { data: { dbID } },
    }),

  toggleFolderWatch: (dbID: string, folderPath: string, toggle: boolean) =>
    request<unknown>('/api/v2/toggle-folder-watch', {
      body: { data: { dbID, folderPath, toggle } },
    }),

  removeLibraryFiles: (dbID: string) =>
    request<unknown>('/api/v2/remove-library-files', {
      body: { data: { dbID } },
    }),

  getSubdirectories: (folderPath: string) =>
    request<string[]>('/api/v2/get-subdirectories', {
      body: { data: { folderPath } },
    }),

  // Flows & Flow Plugins
  getFlows: () => tdarrApi.crudAll<TdarrFlow>('FlowsJSONDB'),

  searchFlowPlugins: async (
    pluginType: 'Community' | 'Local',
    string = '',
  ): Promise<FlowPluginSchema[]> => {
    const res = await request<[FlowPluginSchema[], string]>('/api/v2/search-flow-plugins', {
      body: { data: { string, pluginType } },
    });
    return Array.isArray(res) && Array.isArray(res[0]) ? res[0] : [];
  },

  searchFlowTemplates: async (
    pluginType: 'Community' | 'Local',
    string = '',
  ): Promise<FlowTemplate[]> => {
    const res = await request<[FlowTemplate[], string]>('/api/v2/search-flow-templates', {
      body: { data: { string, pluginType } },
    });
    return Array.isArray(res) && Array.isArray(res[0]) ? res[0] : [];
  },

  // Classic Plugins
  searchClassicPlugins: async (
    pluginType: 'Community' | 'Local',
    string = '',
  ): Promise<ClassicPluginInfo[]> => {
    const res = await request<[ClassicPluginInfo[], string]>('/api/v2/search-plugins', {
      body: { data: { string, pluginType } },
    });
    return Array.isArray(res) && Array.isArray(res[0]) ? res[0] : [];
  },

  updatePlugins: () =>
    request<unknown>('/api/v2/update-plugins', {
      body: { data: { forceUpdate: true } },
    }),

  readPluginText: (pluginSource: 'Community' | 'Local', pluginID: string) =>
    request<{ text?: string; [k: string]: unknown } | string>('/api/v2/read-plugin-text', {
      body: { data: { pluginSource, pluginID } },
    }),

  savePluginText: (pluginSource: 'Local', pluginID: string, text: string) =>
    request<unknown>('/api/v2/save-plugin-text', {
      body: { data: { pluginSource, pluginID, text } },
    }),

  copyCommunityToLocal: (pluginID: string, forceOverwrite = false) =>
    request<unknown>('/api/v2/copy-community-to-local', {
      body: { data: { pluginID, forceOverwrite } },
    }),

  // Automations
  getAutomations: () => tdarrApi.crudAll<AutomationDoc>('AutomationsJSONDB'),

  runAutomation: (params: {
    configId: string;
    payload?: Record<string, unknown>;
    libraryIds?: string[];
    targetNodeNames?: string[];
    targetNodeIds?: string[];
    executeImmediately?: boolean;
    bypassWorkerLimits?: boolean;
    bypassStagedFileLimit?: boolean;
  }) =>
    request<unknown>('/api/v2/run-automation', {
      body: { data: params },
    }),

  // Job Reports
  searchJobReports: async (searchTerms = ''): Promise<JobReportEntry[]> => {
    const res = await request<{ jobReports?: JobReportEntry[] }>('/api/v2/search-job-reports', {
      body: { data: { searchTerms } },
    });
    return res?.jobReports || [];
  },

  listFootprintReports: (footprintId: string) =>
    request<string[]>('/api/v2/list-footprintId-reports', {
      body: { data: { footprintId } },
    }),

  readJobFile: (footprintId: string, jobId: string, jobFileId: string) =>
    request<{ text: string; isJobRunning?: boolean; jobReportExists?: boolean }>(
      '/api/v2/read-job-file',
      {
        body: { data: { footprintId, jobId, jobFileId } },
      },
    ),

  deleteJobReport: (footprintId: string, jobId: string, jobFileId: string) =>
    request<unknown>('/api/v2/delete-job-report', {
      body: { data: { footprintId, jobId, jobFileId } },
    }),

  // Settings, Backups, Config History, Tools
  getGlobalSettings: async (): Promise<SettingsGlobal | null> => {
    const docs = await tdarrApi.crudAll<SettingsGlobal>('SettingsGlobalJSONDB');
    return docs?.[0] || null;
  },

  getBackups: () => request<BackupEntry[]>('/api/v2/get-backups', { body: { data: {} } }),
  createBackup: () => request<unknown>('/api/v2/create-backup', { body: { data: {} } }),
  deleteBackup: (name: string) =>
    request<unknown>('/api/v2/delete-backup', { body: { data: { name } } }),

  getConfigHistory: () =>
    request<unknown[]>('/api/v2/get-config-history', { body: { data: {} } }),

  restoreConfigHistory: (id: string) =>
    request<unknown>('/api/v2/restore-config-history', { body: { data: { id } } }),

  restartServer: () => request<unknown>('/api/v2/restart-server', { body: { data: {} } }),

  findDuplicates: (dbID = '') =>
    request<unknown>('/api/v2/find-duplicates', { body: { data: { dbID } } }),
};
