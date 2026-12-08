import type {
  AnalyticsSummary,
  CreateLibraryRequest,
  DashboardSummary,
  DirectoryListing,
  Job,
  Library,
  MediaFile,
  NodeCapabilities,
  NodeRecord,
  PagedResult,
  ScanResult,
  StorageMode,
  WorkerLimits,
} from '../types/helm';

async function apiFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(path, {
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  const text = await res.text();
  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    try {
      const parsed = JSON.parse(text);
      if (parsed?.error) message = parsed.error;
    } catch {
      if (text) message = text.slice(0, 200);
    }
    throw new Error(message);
  }
  return text ? (JSON.parse(text) as T) : (undefined as T);
}

export const helmApi = {
  health: () =>
    apiFetch<{ ok: boolean; name: string; version: string; uptimeSecs: number; dataDir: string }>(
      '/health',
    ),
  dashboard: () => apiFetch<DashboardSummary>('/api/v1/dashboard'),
  analytics: () => apiFetch<AnalyticsSummary>('/api/v1/analytics'),

  // Libraries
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

  // Files
  listFiles: (params: {
    libraryId?: string;
    status?: string;
    healthStatus?: string;
    search?: string;
    limit?: number;
    offset?: number;
  }) => {
    const qs = new URLSearchParams();
    if (params.libraryId) qs.set('libraryId', params.libraryId);
    if (params.status && params.status !== 'all') qs.set('status', params.status);
    if (params.healthStatus && params.healthStatus !== 'all')
      qs.set('healthStatus', params.healthStatus);
    if (params.search) qs.set('search', params.search);
    if (params.limit) qs.set('limit', String(params.limit));
    if (params.offset) qs.set('offset', String(params.offset));
    return apiFetch<PagedResult<MediaFile>>(`/api/v1/files?${qs.toString()}`);
  },
  getFile: (id: string) => apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}`),
  deleteFile: (id: string) =>
    apiFetch<{ deleted: boolean }>(`/api/v1/files/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    }),
  requeueFile: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/requeue`, { method: 'POST' }),
  queueHealthCheck: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/health-check`, { method: 'POST' }),
  rescanFile: (id: string) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/rescan`, { method: 'POST' }),
  stagingVerdict: (id: string, approve: boolean) =>
    apiFetch<MediaFile>(`/api/v1/files/${encodeURIComponent(id)}/verdict`, {
      method: 'POST',
      body: JSON.stringify({ approve }),
    }),
  bulkFiles: (fileIds: string[], action: string) =>
    apiFetch<{ affected: number; skippedActive?: number }>('/api/v1/files/bulk', {
      method: 'POST',
      body: JSON.stringify({ fileIds, action }),
    }),

  // Jobs
  listJobs: (params?: { limit?: number; status?: string; fileId?: string }) => {
    const qs = new URLSearchParams();
    if (params?.limit) qs.set('limit', String(params.limit));
    if (params?.status && params.status !== 'all') qs.set('status', params.status);
    if (params?.fileId) qs.set('fileId', params.fileId);
    return apiFetch<Job[]>(`/api/v1/jobs?${qs.toString()}`);
  },
  getJob: (id: string) => apiFetch<Job>(`/api/v1/jobs/${encodeURIComponent(id)}`),
  getJobLog: (id: string) =>
    apiFetch<{ jobId: string; log: string }>(`/api/v1/jobs/${encodeURIComponent(id)}/log`),
  cancelJob: (id: string) =>
    apiFetch<{ cancelled: boolean }>(`/api/v1/jobs/${encodeURIComponent(id)}/cancel`, {
      method: 'POST',
    }),

  // Nodes
  listNodes: () => apiFetch<NodeRecord[]>('/api/v1/nodes'),
  updateNode: (
    id: string,
    body: {
      name?: string;
      workerLimits?: WorkerLimits;
      storageMode?: StorageMode;
      paused?: boolean;
      priority?: number;
    },
  ) =>
    apiFetch<NodeRecord>(`/api/v1/nodes/${encodeURIComponent(id)}`, {
      method: 'PATCH',
      body: JSON.stringify(body),
    }),
  redetectNode: (id: string) =>
    apiFetch<NodeCapabilities>(`/api/v1/nodes/${encodeURIComponent(id)}/redetect`, {
      method: 'POST',
    }),

  // System
  capabilities: () => apiFetch<NodeCapabilities>('/api/v1/system/capabilities'),
  settings: () => apiFetch<Record<string, unknown>>('/api/v1/system/settings'),
  saveSettings: (body: Record<string, unknown>) =>
    apiFetch<Record<string, unknown>>('/api/v1/system/settings', {
      method: 'PUT',
      body: JSON.stringify(body),
    }),
  createBackup: () =>
    apiFetch<{ ok: boolean; path: string; sizeBytes: number }>('/api/v1/system/backup', {
      method: 'POST',
    }),

  // Filesystem
  listDir: (path?: string) => {
    const qs = path ? `?path=${encodeURIComponent(path)}` : '';
    return apiFetch<DirectoryListing>(`/api/v1/fs/list${qs}`);
  },
};
