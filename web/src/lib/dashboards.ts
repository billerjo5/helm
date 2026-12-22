import type { UserRole } from '../types/helm';

export function canEditWorkspace(role: UserRole | undefined, workspace?: Pick<DashboardWorkspace, 'adminOnly'>) {
  return !!workspace && (role === 'admin' || (role === 'operator' && !workspace.adminOnly));
}

export type WidgetCategory = 'live' | 'history' | 'inventory' | 'annual';

export type WidgetKind =
  | 'kpi_cards'
  | 'active_workers'
  | 'worker_nodes'
  | 'staged_queue'
  | 'libraries'
  | 'recent_jobs'
  | 'recent_failures'
  | 'job_trends'
  | 'resource_history'
  | 'worker_history'
  | 'node_library_matrix'
  | 'library_eta'
  | 'inventory_distributions'
  | 'target_codec_progress'
  | 'annual_summary';

export interface DashboardWidget {
  id: string;
  kind: WidgetKind | string;
  title?: string;
  span?: 1 | 2;
  range?: string;
  targetCodec?: string;
  libraryId?: string;
  settings?: Record<string, unknown>;
}

export interface DashboardLayout {
  historyRange?: string;
  id: string;
  name: string;
  widgets: DashboardWidget[];
}

export interface DashboardWorkspace {
  revision: string;
  adminOnly: boolean;
  hiddenNodes: string[];
  layouts: DashboardLayout[];
}

export interface WidgetCatalogEntry {
  kind: WidgetKind;
  label: string;
  description: string;
  category: WidgetCategory;
  defaultSpan: 1 | 2;
}

export const WIDGET_CATALOG: WidgetCatalogEntry[] = [
  { kind: 'kpi_cards', label: 'KPI Summary Cards', description: 'Media totals, queues, staged review, lifetime savings & errors.', category: 'live', defaultSpan: 2 },
  { kind: 'active_workers', label: 'Active Workers', description: 'Live SSE progress, combined FPS, time to next finish & streaming logs.', category: 'live', defaultSpan: 2 },
  { kind: 'worker_nodes', label: 'Worker Nodes Telemetry', description: 'Per-node CPU, RAM, GPU, worker pool capacity & pause controls.', category: 'live', defaultSpan: 1 },
  { kind: 'staged_queue', label: 'Staged Queue Preview', description: 'Verified transcodes awaiting approval before replacing originals.', category: 'live', defaultSpan: 1 },
  { kind: 'libraries', label: 'Libraries Quick Actions', description: 'Trigger immediate scans and inspect library status.', category: 'live', defaultSpan: 1 },
  { kind: 'recent_jobs', label: 'Recent Jobs', description: 'Latest finished and running jobs with instant log access.', category: 'live', defaultSpan: 1 },
  { kind: 'recent_failures', label: 'Recent Failures', description: 'Latest failed and cancelled jobs with direct jump-to-report links.', category: 'history', defaultSpan: 1 },
  { kind: 'job_trends', label: 'Job trends', description: 'Compare job outcomes, automation and script activity by time, library, worker and queue.', category: 'history', defaultSpan: 2 },
  { kind: 'resource_history', label: 'Server Resource & API History', description: 'Historical CPU, RAM, server RSS and API endpoint response times.', category: 'history', defaultSpan: 2 },
  { kind: 'worker_history', label: 'Running Workers & Verdict History', description: 'Historical active worker pools (CPU/GPU/Health) and verdict trends.', category: 'history', defaultSpan: 2 },
  { kind: 'node_library_matrix', label: 'Node × Library Matrix', description: 'Compare job counts, failure rates and savings across nodes and libraries.', category: 'history', defaultSpan: 2 },
  { kind: 'library_eta', label: 'Library Queue ETAs', description: 'Estimated remaining queue time per library based on rolling throughput.', category: 'inventory', defaultSpan: 1 },
  { kind: 'inventory_distributions', label: 'Codec, Resolution & Status Distributions', description: 'Video codecs, resolutions, containers, audio streams & languages.', category: 'inventory', defaultSpan: 2 },
  { kind: 'target_codec_progress', label: 'Target Codec Conversion Progress', description: 'Percent of indexed video already encoded in a chosen target codec.', category: 'inventory', defaultSpan: 1 },
  { kind: 'annual_summary', label: 'Annual Recap Summary', description: 'Calendar-year job counts, busiest day/month, storage impact & leaders.', category: 'annual', defaultSpan: 2 },
];

export const RESOURCE_WINDOWS = ['1h', '24h', '3d', '7d', '30d', '180d'] as const;
export type ResourceWindow = (typeof RESOURCE_WINDOWS)[number];

export function resourcePin(range?: string) {
  return RESOURCE_WINDOWS.find(value => value === range);
}

export const DEFAULT_OVERVIEW_LAYOUT: DashboardLayout = {
  id: 'overview',
  name: 'Overview',
  widgets: [
    { id: 'kpi_cards', kind: 'kpi_cards', span: 2 },
    { id: 'active_workers', kind: 'active_workers', span: 2 },
    { id: 'worker_nodes', kind: 'worker_nodes', span: 1 },
    { id: 'staged_queue', kind: 'staged_queue', span: 1 },
    { id: 'libraries', kind: 'libraries', span: 1 },
    { id: 'recent_jobs', kind: 'recent_jobs', span: 1 },
  ],
};

export interface NameCount {
  name: string | number;
  count: number;
}

export interface StreamMetricSummary {
  average: number | null;
  maximum: number | null;
  total: number | null;
  measured: number;
}

export interface LibraryEtaEntry {
  libraryId: string;
  libraryName: string;
  queuedTranscode: number;
  processing: number;
  queuedHealth: number;
  staged: number;
  errors: number;
  completed7d: number;
  jobsPerHour: number;
  status: 'idle' | 'active' | 'estimating';
  estimatedRemainingSecs: number | null;
}

export interface NodeLibraryMatrixRow {
  nodeId: string;
  nodeName: string;
  libraryId: string;
  libraryName: string;
  jobs: number;
  succeeded: number;
  failed: number;
  cancelled: number;
  failurePct: number | null;
  inputBytes: number;
  savedBytes: number;
}

export interface RecentFailureEntry {
  id: string;
  fileId: string;
  fileName: string;
  libraryId: string;
  libraryName: string;
  nodeId: string;
  nodeName: string;
  jobType: string;
  status: string;
  engine: string;
  workerSlot: string;
  errorSummary: string | null;
  startedAt: string;
  finishedAt: string | null;
}

export interface DashboardInventoryResponse {
  files: number;
  probed: number;
  streams: number;
  held: number;
  transcodeErrors: number;
  healthErrors: number;
  duration: StreamMetricSummary;
  bitrate: StreamMetricSummary;
  frames: StreamMetricSummary;
  languages: NameCount[];
  audio: NameCount[];
  streamsPerVideo: NameCount[];
  codecs: NameCount[];
  containers: NameCount[];
  resolutions: NameCount[];
  transcode: NameCount[];
  health: NameCount[];
  targetCodec: {
    codec: string;
    matched: number;
    totalVideo: number;
    remaining: number;
    pct: number;
  };
  libraryEtas: LibraryEtaEntry[];
  overallEtaSecs: number | null;
  nodeLibraryMatrix: NodeLibraryMatrixRow[];
  recentFailures: RecentFailureEntry[];
  failuresByMedia: Array<{ codec: string; container: string; resolution: string; count: number }>;
  lifetime: {
    totalJobs: number;
    transcodes: number;
    healthChecks: number;
    succeeded: number;
    failed: number;
    cancelled: number;
  };
}

export interface ResourceHistoryResponse {
  history: Array<{
    time: number;
    cpu: number;
    ram: number;
    rss: number;
    transcodeCpu: number;
    transcodeGpu: number;
    healthCpu: number;
    healthGpu: number;
  }>;
  endpoints: Array<{
    name: string;
    requests: number;
    ms: number;
    errors: number;
  }>;
  workerVerdicts: Array<{
    time: number;
    transcodeSucceeded: number;
    transcodeFailed: number;
    transcodeCancelled: number;
    healthSucceeded: number;
    healthFailed: number;
    healthCancelled: number;
  }>;
  bucketMinutes: number;
  windowMinutes: number;
  current?: {
    cpuUsagePct: number;
    memoryUsedBytes: number;
    memoryTotalBytes: number;
    processMemoryBytes: number;
    peakProcessMemoryBytes: number;
    processUptimeSecs: number;
  };
  process?: {
    pid: number;
    parentPid: number | null;
    name: string;
  };
}

export interface AnnualSummaryResponse {
  year: number;
  jobs: number;
  succeeded: number;
  failed: number;
  cancelled: number;
  transcodes: number;
  checks: number;
  totalSecs: number;
  longestSecs: number | null;
  activeDays: number;
  busiestDay: string | null;
  busiestMonth: string | null;
  netBytes: number;
  biggestSaving: number | null;
  biggestGrowth: number | null;
  nodes: Array<{ id: string; name: string; count: number; succeeded?: number; failed?: number; savedBytes?: number }>;
  libraries: Array<{ id: string; name: string; count: number; succeeded?: number; failed?: number; savedBytes?: number }>;
}

export function slugifyLayoutId(name: string, existingIds: Iterable<string>): string {
  const taken = new Set(existingIds);
  const base =
    name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9_-]+/g, '-')
      .replace(/^-+|-+$/g, '')
      .slice(0, 60) || 'dashboard';
  if (!taken.has(base)) return base;
  let n = 2;
  while (taken.has(`${base}-${n}`)) n += 1;
  return `${base}-${n}`;
}

// Imported and API-authored widgets can lack IDs or repeat them. Reserve all
// supplied IDs first so a generated ID never displaces a later valid widget.
function normalizeWidgetIds(layout: DashboardLayout): DashboardLayout {
  const ids = layout.widgets.map(w => typeof w.id === 'string' ? w.id.trim() : '');
  const reserved = new Set(ids);
  const seen = new Set<string>();
  const widgets = layout.widgets.map((w, index) => {
    let id = ids[index];
    if (!id || seen.has(id)) {
      let n = index + 1;
      do { id = `${w.kind}-${n++}`; } while (reserved.has(id));
      reserved.add(id);
    }
    seen.add(id);
    return w.id === id ? w : {...w, id};
  });
  return widgets.every((w, i) => w === layout.widgets[i]) ? layout : {...layout, widgets};
}

export function effectiveLayouts(workspace: DashboardWorkspace): DashboardLayout[] {
  return workspace.layouts.length > 0 ? workspace.layouts.map(normalizeWidgetIds) : [DEFAULT_OVERVIEW_LAYOUT];
}

export function resetLayoutToDefault(layout: DashboardLayout): DashboardLayout {
  return {
    ...layout,
    widgets: structuredClone(DEFAULT_OVERVIEW_LAYOUT.widgets),
  };
}

export function resetWorkspaceLayoutToDefault(
  workspace: DashboardWorkspace,
  layoutId: string,
): DashboardWorkspace {
  const baseLayouts = effectiveLayouts(workspace);
  if (!baseLayouts.some((layout) => layout.id === layoutId)) {
    return workspace;
  }
  return {
    ...workspace,
    layouts: baseLayouts.map((layout) =>
      layout.id === layoutId ? resetLayoutToDefault(layout) : layout,
    ),
  };
}

export function addWidgetToLayout(layout: DashboardLayout, kind: WidgetKind): DashboardLayout {
  if (layout.widgets.length >= 24) return layout;
  const entry = WIDGET_CATALOG.find((w) => w.kind === kind);
  const used = new Set(layout.widgets.map((w) => w.id));
  let idx = 1;
  let id = `${kind}-${idx}`;
  while (used.has(id)) {
    idx += 1;
    id = `${kind}-${idx}`;
  }
  return {
    ...layout,
    widgets: [
      ...layout.widgets,
      { id, kind, span: entry?.defaultSpan ?? 2 },
    ],
  };
}

export function moveWidgetInLayout(layout: DashboardLayout, index: number, delta: -1 | 1): DashboardLayout {
  const target = index + delta;
  if (target < 0 || target >= layout.widgets.length) return layout;
  const widgets = [...layout.widgets];
  const [item] = widgets.splice(index, 1);
  widgets.splice(target, 0, item);
  return { ...layout, widgets };
}

export function removeWidgetFromLayout(layout: DashboardLayout, widgetId: string): DashboardLayout {
  return { ...layout, widgets: layout.widgets.filter((w) => w.id !== widgetId) };
}

export function updateWidgetInLayout(
  layout: DashboardLayout,
  widgetId: string,
  patch: Partial<DashboardWidget>,
): DashboardLayout {
  return {
    ...layout,
    widgets: layout.widgets.map((w) => (w.id === widgetId ? { ...w, ...patch } : w)),
  };
}

export function parseImportedLayout(raw: string, existingIds: Iterable<string>): DashboardLayout {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    throw new Error('Layout JSON could not be parsed.');
  }
  if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
    throw new Error('Expected a JSON dashboard object with name and widgets.');
  }
  const obj = parsed as Record<string, unknown>;
  const name = typeof obj.name === 'string' ? obj.name.trim() : '';
  if (!name || name.length > 150) {
    throw new Error('Dashboard name must be between 1 and 150 characters.');
  }
  if (!Array.isArray(obj.widgets) || obj.widgets.length > 24) {
    throw new Error('Dashboard widgets must be an array of at most 24 items.');
  }
  const widgets: DashboardWidget[] = obj.widgets.map((item, idx) => {
    if (!item || typeof item !== 'object' || Array.isArray(item)) {
      throw new Error(`Widget #${idx + 1} must be an object.`);
    }
    const w = item as Record<string, unknown>;
    if (typeof w.kind !== 'string' || !w.kind.trim()) {
      throw new Error(`Widget #${idx + 1} is missing a valid kind.`);
    }
    return {
      ...w,
      id: typeof w.id === 'string' ? w.id : '',
      kind: w.kind.trim(),
      span: w.span === 1 ? 1 : 2,
      title: typeof w.title === 'string' && w.title.trim() ? w.title.trim() : undefined,
    };
  });
  const rawId = typeof obj.id === 'string' ? obj.id.trim() : '';
  const validRawId = /^[A-Za-z0-9_-]{1,100}$/.test(rawId);
  const taken = new Set(existingIds);
  const id = validRawId && !taken.has(rawId) ? rawId : slugifyLayoutId(name, taken);
  const historyRange = RESOURCE_WINDOWS.find(r => r === obj.historyRange);
  return normalizeWidgetIds({ id, name, widgets, ...(historyRange ? {historyRange} : {}) });
}

export function filterCatalog(query: string, category: WidgetCategory | 'all'): WidgetCatalogEntry[] {
  const q = query.trim().toLowerCase();
  return WIDGET_CATALOG.filter((entry) => {
    if (category !== 'all' && entry.category !== category) return false;
    if (!q) return true;
    return (
      entry.label.toLowerCase().includes(q) ||
      entry.description.toLowerCase().includes(q) ||
      entry.kind.toLowerCase().includes(q)
    );
  });
}

export function formatDurationCompact(secs: number | null | undefined): string {
  if (secs == null || !Number.isFinite(secs) || secs < 0) return '—';
  const s = Math.round(secs);
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${s % 60}s`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ${m % 60}m`;
  const d = Math.floor(h / 24);
  return `${d}d ${h % 24}h`;
}
