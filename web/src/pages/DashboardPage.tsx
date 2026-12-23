import { JobTrends, TrendEditor } from '../components/JobTrends';
import type { UserRole } from '../types/helm';
import { useMemo, useState, type ReactNode } from 'react';
import { StagingCapacity, useStagingReview } from '../components/StagingReview';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Activity,
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  CheckCircle2,
  Columns2,
  Cpu,
  Download,
  Eye,
  EyeOff,
  FolderSearch,
  HardDrive,
  Layers,
  Lock,
  Maximize2,
  Minimize2,
  Pause,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  ShieldCheck,
  SlidersHorizontal,
  Sparkles,
  StopCircle,
  Terminal,
  Trash2,
  Upload,
  X,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { useLiveEvents } from '../hooks/useLiveEvents';
import type { Job } from '../types/helm';
import { Badge, Button, EmptyState, Input, Modal, Panel, PanelHeader, Select, StatCard, Switch } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes, formatUptime } from '../lib/format';
import {
  DEFAULT_OVERVIEW_LAYOUT,
  WIDGET_CATALOG,
  RESOURCE_WINDOWS,
  resourcePin,
  addWidgetToLayout,
  effectiveLayouts,
  filterCatalog,
  moveWidgetInLayout,
  parseImportedLayout,
  removeWidgetFromLayout,
  resetWorkspaceLayoutToDefault,
  slugifyLayoutId,
  updateWidgetInLayout,
  type DashboardLayout,
  type DashboardWidget,
  canEditWorkspace,
  type DashboardWorkspace,
  type WidgetCategory,
  type WidgetKind,
} from '../lib/dashboards';
import {
  AnnualSummaryWidget,
  InventoryDistributionsWidget,
  LibraryEtaWidget,
  NodeLibraryMatrixWidget,
  RecentFailuresWidget,
  ResourceHistoryWidget,
  TargetCodecProgressWidget,
  WidgetErrorBoundary,
  WorkerHistoryWidget,
} from '../components/AnalyticsWidgets';

export function DashboardPage({
  onNavigate,
  onOpenJobLog,
  role,
  fullScreen = false,
  onToggleFullScreen,
}: {
  onNavigate: (tab: string) => void;
  onOpenJobLog: (job: Job) => void;
  role: UserRole | undefined;
  fullScreen?: boolean;
  onToggleFullScreen?: () => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const { jobProgress, nodeMetrics, scanStates } = useLiveEvents();

  const [refreshMs, setRefreshMs] = useState<number | false>(5000);
  const [activeLayoutId, setActiveLayoutId] = useState<string>('overview');
  const [editing, setEditing] = useState(false);
  const [draft, setDraft] = useState<DashboardWorkspace | null>(null);
  const [conflictLatest, setConflictLatest] = useState<DashboardWorkspace | null>(null);
  const [resetTarget, setResetTarget] = useState<Pick<DashboardLayout, 'id' | 'name'> | null>(null);
  const [saving, setSaving] = useState(false);
  const [gallerySearch, setGallerySearch] = useState('');
  const [galleryCategory, setGalleryCategory] = useState<WidgetCategory | 'all'>('all');
  const [newDashName, setNewDashName] = useState('');
  const [importText, setImportText] = useState('');
  const [showImport, setShowImport] = useState(false);
  const [showHiddenNodes, setShowHiddenNodes] = useState(false);

  const { data: workspaceData } = useQuery({
    queryKey: ['dashboard-workspace'],
    queryFn: helmApi.getDashboardWorkspace,
    staleTime: 10_000,
  });

  const serverWorkspace: DashboardWorkspace = useMemo(
    () =>
      workspaceData ?? {
        revision: '',
        adminOnly: false,
        hiddenNodes: [],
        layouts: [DEFAULT_OVERVIEW_LAYOUT],
      },
    [workspaceData],
  );

  const activeWorkspace = editing && draft ? draft : serverWorkspace;
  const layouts = effectiveLayouts(activeWorkspace);
  const currentLayout: DashboardLayout =
    layouts.find((l) => l.id === activeLayoutId) ?? layouts[0] ?? DEFAULT_OVERVIEW_LAYOUT;
  const isAdmin = role === 'admin';
  const canEdit = canEditWorkspace(role, workspaceData);

  const { data: summary, refetch: refetchDashboard, isFetching: fetchingDash } = useQuery({
    queryKey: ['dashboard'],
    queryFn: helmApi.dashboard,
    refetchInterval: refreshMs,
  });

  const { data: nodes = [], refetch: refetchNodes } = useQuery({
    queryKey: ['nodes'],
    queryFn: helmApi.listNodes,
    refetchInterval: refreshMs ? Math.max(refreshMs, 10_000) : false,
  });

  const { data: libraries = [], refetch: refetchLibraries } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: stagedPage, refetch: refetchStaged } = useQuery({
    queryKey: ['files', 'staged-preview'],
    queryFn: () => helmApi.listFiles({ status: 'staged', limit: 6 }),
    refetchInterval: refreshMs ? Math.max(refreshMs, 8000) : false,
  });

  const { data: recentJobs = [], refetch: refetchJobs } = useQuery({
    queryKey: ['jobs', 'recent'],
    queryFn: () => helmApi.listJobs({ limit: 8 }),
    refetchInterval: refreshMs ? Math.max(refreshMs, 8000) : false,
  });

  const refreshAll = () => {
    void refetchDashboard();
    void refetchNodes();
    void refetchLibraries();
    void refetchStaged();
    void refetchJobs();
    void qc.invalidateQueries({ queryKey: ['performance'] });
    void qc.invalidateQueries({ queryKey: ['stats-resources'] });
    void qc.invalidateQueries({ queryKey: ['stats-inventory'] });
    void qc.invalidateQueries({ queryKey: ['stats-annual'] });
  };

  const startEditing = () => {
    const baseLayouts = effectiveLayouts(serverWorkspace);
    setDraft({
      ...serverWorkspace,
      layouts: baseLayouts.map((l) => ({ ...l, widgets: l.widgets.map((w) => ({ ...w })) })),
      hiddenNodes: [...serverWorkspace.hiddenNodes],
    });
    setConflictLatest(null);
    setEditing(true);
  };

  const cancelEditing = () => {
    setDraft(null);
    setResetTarget(null);
    setConflictLatest(null);
    setEditing(false);
    setShowImport(false);
  };

  const updateCurrentDraftLayout = (updater: (l: DashboardLayout) => DashboardLayout) => {
    setDraft((prev) => {
      if (!prev) return prev;
      return {
        ...prev,
        layouts: prev.layouts.map((l) => (l.id === currentLayout.id ? updater(l) : l)),
      };
    });
  };

  const persistWorkspace = async (payload: DashboardWorkspace) => {
    if (!canEdit) return;
    setSaving(true);
    try {
      const res = await helmApi.saveDashboardWorkspace(payload);
      if (res.status === 'conflict') {
        setConflictLatest(res.current);
        notify('warn', 'Workspace conflict', res.error);
        return;
      }
      qc.setQueryData(['dashboard-workspace'], res.workspace);
      setDraft(null);
      setConflictLatest(null);
      setEditing(false);
      setShowImport(false);
      notify('success', 'Dashboard workspace saved');
    } catch (e) {
      notify('error', 'Failed to save workspace', e instanceof Error ? e.message : undefined);
    } finally {
      setSaving(false);
    }
  };

  const handleCreateDashboard = () => {
    if (!draft) return;
    const name = newDashName.trim();
    if (!name) return;
    const id = slugifyLayoutId(name, draft.layouts.map((l) => l.id));
    const created: DashboardLayout = {
      id,
      name,
      widgets: [
        { id: 'kpi_cards-1', kind: 'kpi_cards', span: 2 },
        { id: 'resource_history-1', kind: 'resource_history', span: 2 },
      ],
    };
    setDraft({ ...draft, layouts: [...draft.layouts, created] });
    setActiveLayoutId(id);
    setNewDashName('');
  };

  const handleDeleteDashboard = (id: string) => {
    if (!draft || draft.layouts.length <= 1) return;
    const nextLayouts = draft.layouts.filter((l) => l.id !== id);
    setDraft({ ...draft, layouts: nextLayouts });
    if (activeLayoutId === id && nextLayouts[0]) {
      setActiveLayoutId(nextLayouts[0].id);
    }
  };

  const handleImportLayout = () => {
    if (!draft) return;
    try {
      const imported = parseImportedLayout(importText, draft.layouts.map((l) => l.id));
      setDraft({ ...draft, layouts: [...draft.layouts, imported] });
      setActiveLayoutId(imported.id);
      setImportText('');
      setShowImport(false);
      notify('success', `Imported "${imported.name}"`, 'Save workspace to publish.');
    } catch (e) {
      notify('error', 'Import rejected', e instanceof Error ? e.message : 'Invalid layout JSON');
    }
  };

  const handleExportLayout = () => {
    const blob = new Blob([JSON.stringify(currentLayout, null, 2)], { type: 'application/json' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = `helm-dashboard-${currentLayout.id}.json`;
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  };

  const toggleHideNode = (nodeId: string) => {
    if (!draft) return;
    const exists = draft.hiddenNodes.includes(nodeId);
    setDraft({
      ...draft,
      hiddenNodes: exists
        ? draft.hiddenNodes.filter((id) => id !== nodeId)
        : [...draft.hiddenNodes, nodeId],
    });
  };

  const handleCancel = async (job: Job) => {
    try {
      const {cancelled} = await helmApi.cancelJob(job.id);
      notify('warn', cancelled ? 'Cancellation requested' : 'Stop signal not delivered. Check job status.', job.fileName);
      void refetchJobs();
    } catch (e) {
      notify('error', 'Failed to cancel', e instanceof Error ? e.message : undefined);
    }
  };

  const review = useStagingReview();

  const handleScan = async (libId: string, name: string) => {
    try {
      const res = await helmApi.scanLibrary(libId, false);
      notify('success', `Scanned ${name}`, `${res.scanned} files (${res.added} new)`);
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['files'] });
    } catch (e) {
      notify('error', 'Scan failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleToggleNodePause = async (nodeId: string, paused: boolean) => {
    try {
      await helmApi.updateNode(nodeId, { paused: !paused });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('info', paused ? 'Worker resumed' : 'Worker paused');
    } catch (e) {
      notify('error', 'Update failed', e instanceof Error ? e.message : undefined);
    }
  };

  const activeJobs = summary?.activeJobs ?? [];
  const stagedFiles = stagedPage?.items ?? [];

  const combinedFps = activeJobs.reduce((sum, job) => {
    const fps = jobProgress[job.id]?.fps ?? job.fps ?? 0;
    return sum + (fps > 0 ? fps : 0);
  }, 0);
  const nextFinishEta = activeJobs.reduce<number | null>((minEta, job) => {
    const eta = jobProgress[job.id]?.etaSecs ?? job.etaSecs;
    if (eta == null || eta <= 0) return minEta;
    return minEta == null ? eta : Math.min(minEta, eta);
  }, null);

  const hiddenNodeSet = new Set(activeWorkspace.hiddenNodes);
  const visibleNodes = showHiddenNodes
    ? nodes
    : nodes.filter((n) => n.status === 'online' || !hiddenNodeSet.has(n.id));
  const hiddenOfflineCount = nodes.filter((n) => n.status !== 'online' && hiddenNodeSet.has(n.id)).length;

  const historyRange = resourcePin(currentLayout.historyRange) ?? '24h';
  const renderWidget = (w: DashboardWidget): ReactNode => {
    const customTitle = w.title;
    const resourceRange = resourcePin(w.range) ?? historyRange;
    switch (w.kind) {
      case 'kpi_cards':
        return (
          <div className="grid grid-cols-2 sm:grid-cols-3 lg:grid-cols-6 gap-3">
            <StatCard
              label="Total Media"
              value={summary?.totalFiles ?? 0}
              sub={formatBytes(summary?.totalSizeBytes)}
              accent="slate"
              icon={<HardDrive className="h-4 w-4" />}
              onClick={() => onNavigate('files')}
            />
            <StatCard
              label="Transcode Queue"
              value={summary?.queuedTranscode ?? 0}
              sub={`${summary?.processing ?? 0} active now`}
              accent="cyan"
              icon={<Activity className="h-4 w-4" />}
              onClick={() => onNavigate('files')}
            />
            <StatCard
              label="Staged Review"
              value={summary?.staged ?? 0}
              sub="Awaiting approval"
              accent={(summary?.staged ?? 0) > 0 ? 'amber' : 'slate'}
              icon={<Sparkles className="h-4 w-4" />}
              onClick={() => onNavigate('files')}
            />
            <StatCard
              label="Lifetime Net Savings"
              value={formatBytes(summary?.spaceSavedBytes ?? 0)}
              sub="Since storage tracking began"
              accent={(summary?.spaceSavedBytes ?? 0) < 0 ? 'amber' : 'emerald'}
              icon={<CheckCircle2 className="h-4 w-4" />}
              onClick={() => onNavigate('analytics')}
            />
            <StatCard
              label="Health Status"
              value={summary?.healthy ?? 0}
              sub={`${summary?.healthQueued ?? 0} queued · ${summary?.healthErrors ?? 0} issues${(summary?.quarantined ?? 0) > 0 ? ` · ${summary?.quarantined} quarantined` : ''}`}
              accent={(summary?.healthErrors ?? 0) > 0 || (summary?.quarantined ?? 0) > 0 ? 'rose' : 'emerald'}
              icon={<ShieldCheck className="h-4 w-4" />}
              onClick={() => onNavigate('files')}
            />
            <StatCard
              label="Errors"
              value={(summary?.transcodeErrors ?? 0) + (summary?.healthErrors ?? 0)}
              sub={`${summary?.transcodeErrors ?? 0} transcode · ${summary?.healthErrors ?? 0} health`}
              accent={(summary?.transcodeErrors ?? 0) > 0 || (summary?.healthErrors ?? 0) > 0 ? 'rose' : 'slate'}
              icon={<AlertTriangle className="h-4 w-4" />}
              onClick={() => onNavigate('reports')}
            />
          </div>
        );

      case 'active_workers':
        return (
          <Panel>
            <PanelHeader
              title={customTitle ?? 'Active Workers'}
              subtitle={
                activeJobs.length > 0
                  ? `${combinedFps > 0 ? `${combinedFps.toFixed(1)} combined FPS · ` : ''}${nextFinishEta != null ? `Next finish in ${formatUptime(nextFinishEta)}` : 'Live SSE streaming'}`
                  : 'Live SSE progress, FPS, speed & streaming logs'
              }
              icon={<Activity className="h-4 w-4 text-cyan-400" />}
              action={
                <Badge variant={activeJobs.length > 0 ? 'cyan' : 'neutral'}>
                  {activeJobs.length} running
                </Badge>
              }
            />
            <div className="p-4">
              {activeJobs.length === 0 ? (
                <EmptyState
                  icon={<Activity className="h-5 w-5" />}
                  title="No active jobs running"
                  description="Queued transcodes and health checks will appear here automatically with real-time progress."
                />
              ) : (
                <div className="grid grid-cols-1 lg:grid-cols-2 gap-3">
                  {activeJobs.map((job) => {
                    const live = jobProgress[job.id];
                    const pct = live?.progressPct ?? job.progressPct;
                    const fps = live?.fps ?? job.fps;
                    const speed = live?.speed ?? job.speed;
                    const eta = live?.etaSecs ?? job.etaSecs;
                    const step = live?.currentStep ?? job.currentStep;

                    return (
                      <div
                        key={job.id}
                        className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2.5"
                      >
                        <div className="flex items-start justify-between gap-2">
                          <div className="min-w-0">
                            <div className="truncate text-xs font-semibold text-slate-100">
                              {job.fileName}
                            </div>
                            <div className="mt-1 flex flex-wrap items-center gap-1.5">
                              <Badge variant="cyan">{job.engine}</Badge>
                              <Badge variant="violet">{job.workerSlot.toUpperCase()}</Badge>
                              <Badge variant="neutral">{job.jobType.replace('_', ' ')}</Badge>
                            </div>
                          </div>
                          <div className="flex items-center gap-1.5 shrink-0">
                            <Button variant="secondary" size="xs" onClick={() => onOpenJobLog(job)}>
                              <Terminal className="h-3.5 w-3.5" />
                              Log
                            </Button>
                            <Button variant="danger" size="xs" onClick={() => handleCancel(job)}>
                              <StopCircle className="h-3.5 w-3.5" />
                            </Button>
                          </div>
                        </div>

                        <div className="space-y-1">
                          <div className="flex items-center justify-between text-[11px] text-slate-400 tabular-nums">
                            <span className="truncate">{step}</span>
                            <span className="font-mono text-cyan-300 font-semibold">
                              {pct.toFixed(1)}%
                            </span>
                          </div>
                          <div className="h-2 w-full rounded-full bg-slate-800/90 overflow-hidden">
                            <div
                              className="h-full rounded-full bg-gradient-to-r from-cyan-500 to-emerald-400 transition-all duration-300"
                              style={{ width: `${Math.min(100, Math.max(2, pct))}%` }}
                            />
                          </div>
                        </div>

                        <div className="flex items-center justify-between text-[11px] text-slate-400 font-mono tabular-nums">
                          <span>{fps > 0 ? `${fps.toFixed(1)} fps` : '—'}</span>
                          <span>{speed > 0 ? `${speed.toFixed(2)}x` : '—'}</span>
                          <span>ETA: {eta != null ? formatUptime(eta) : '—'}</span>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </Panel>
        );

      case 'worker_nodes':
        return (
          <Panel>
            <PanelHeader
              title={customTitle ?? 'Worker Nodes'}
              subtitle="Live host CPU, RAM, GPU & four-pool capacity"
              icon={<Cpu className="h-4 w-4 text-emerald-400" />}
              action={
                <div className="flex items-center gap-1.5">
                  {hiddenOfflineCount > 0 && (
                    <Button variant="ghost" size="xs" onClick={() => setShowHiddenNodes((v) => !v)}>
                      {showHiddenNodes ? <EyeOff className="h-3.5 w-3.5" /> : <Eye className="h-3.5 w-3.5" />}
                      {showHiddenNodes ? 'Hide muted' : `${hiddenOfflineCount} hidden`}
                    </Button>
                  )}
                  <Button variant="ghost" size="xs" onClick={() => onNavigate('nodes')}>
                    Manage
                  </Button>
                </div>
              }
            />
            <div className="p-4 space-y-3">
              {visibleNodes.map((node) => {
                const m = nodeMetrics[node.id] ?? node.metrics;
                const ramPct =
                  m.memoryTotalBytes > 0 ? (m.memoryUsedBytes / m.memoryTotalBytes) * 100 : 0;
                const isOffline = node.status !== 'online';
                const isHidden = hiddenNodeSet.has(node.id);
                return (
                  <div
                    key={node.id}
                    className="rounded-xl border border-slate-800/90 bg-inset p-3.5 space-y-3"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div>
                        <div className="flex items-center gap-2">
                          <span
                            className={`h-2 w-2 rounded-full ${isOffline ? 'bg-slate-500' : 'bg-emerald-400'}`}
                          />
                          <span className="text-xs font-semibold text-slate-100">{node.name}</span>
                          {isOffline && <Badge variant="neutral">Offline</Badge>}
                          {node.paused && <Badge variant="amber">Paused</Badge>}
                        </div>
                        <div className="mt-0.5 text-[11px] text-slate-400 font-mono">
                          {node.os}/{node.arch} · Active: {m.activeWorkers} · GPU: {node.workerLimits.transcodeGpu} · CPU: {node.workerLimits.transcodeCpu} · Health CPU/GPU: {node.workerLimits.healthCheck}/{node.workerLimits.healthCheckGpu}
                        </div>
                      </div>
                      <div className="flex items-center gap-1.5">
                        {editing && isOffline && (
                          <Button variant="ghost" size="xs" onClick={() => toggleHideNode(node.id)}>
                            {isHidden ? <Eye className="h-3.5 w-3.5" /> : <EyeOff className="h-3.5 w-3.5" />}
                            {isHidden ? 'Restore' : 'Hide'}
                          </Button>
                        )}
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={() => handleToggleNodePause(node.id, node.paused)}
                        >
                          {node.paused ? <Play className="h-3.5 w-3.5" /> : <Pause className="h-3.5 w-3.5" />}
                          {node.paused ? 'Resume' : 'Pause'}
                        </Button>
                      </div>
                    </div>

                    <div className="grid grid-cols-3 gap-2.5 text-[11px]">
                      <div className="rounded-lg bg-panel border border-slate-800/80 p-2">
                        <div className="text-slate-400">CPU</div>
                        <div className="mt-0.5 font-mono text-slate-100 font-semibold tabular-nums">
                          {m.cpuUsagePct.toFixed(1)}%
                        </div>
                      </div>
                      <div className="rounded-lg bg-panel border border-slate-800/80 p-2">
                        <div className="text-slate-400">Memory</div>
                        <div className="mt-0.5 font-mono text-slate-100 font-semibold tabular-nums">
                          {ramPct.toFixed(0)}%
                        </div>
                      </div>
                      <div className="rounded-lg bg-panel border border-slate-800/80 p-2">
                        <div className="text-slate-400">GPU</div>
                        <div className="mt-0.5 font-mono text-slate-100 font-semibold tabular-nums">
                          {m.gpuUsagePct != null ? `${m.gpuUsagePct.toFixed(0)}%` : 'N/A'}
                        </div>
                      </div>
                    </div>
                  </div>
                );
              })}
            </div>
          </Panel>
        );

      case 'staged_queue':
        return (
          <Panel>
            <PanelHeader
              title={customTitle ?? 'Staged Queue'}
              subtitle="Verified transcodes waiting for your approval before replacing originals"
              icon={<Sparkles className="h-4 w-4 text-amber-400" />}
              action={
                <Button variant="ghost" size="xs" onClick={() => onNavigate('files')}>
                  View All
                </Button>
              }
            />
            <div className="p-4">
              {stagedFiles.length === 0 ? (
                <EmptyState
                  icon={<CheckCircle2 className="h-5 w-5" />}
                  title="No files awaiting approval"
                  description="When libraries run with Staging Mode enabled, finished transcodes land here for review."
                />
              ) : (
                <div className="space-y-2">
                  {stagedFiles.map((f) => {
                    const saved =
                      f.stagedSizeBytes != null ? f.sizeBytes - f.stagedSizeBytes : 0;
                    return (
                      <div
                        key={f.id}
                        className="flex items-center justify-between gap-3 rounded-lg border border-slate-800/90 bg-inset px-3 py-2"
                      >
                        <div className="min-w-0">
                          <div className="truncate text-xs font-medium text-slate-100">
                            {f.fileName}
                          </div>
                          <div className="text-[11px] font-mono text-slate-400">
                            {formatBytes(f.sizeBytes)} → {formatBytes(f.stagedSizeBytes)}{' '}
                            <span className={saved >= 0 ? 'text-emerald-400' : 'text-amber-400'}>
                              ({saved >= 0 ? '-' : '+'}
                              {formatBytes(Math.abs(saved))})
                            </span>
                          </div>
                        </div>
                        <div className="flex items-center gap-1.5 shrink-0">
                          {review.buttons([f], true)}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </div>
          </Panel>
        );

      case 'libraries':
        return (
          <Panel>
            <PanelHeader
              title={customTitle ?? 'Libraries'}
              subtitle="Trigger immediate scans or jump to settings"
              icon={<Layers className="h-4 w-4 text-cyan-400" />}
              action={
                <Button variant="ghost" size="xs" onClick={() => onNavigate('libraries')}>
                  Configure
                </Button>
              }
            />
            <div className="p-4 space-y-2">
              {libraries.length === 0 ? (
                <div className="text-xs text-slate-500 py-4 text-center">No libraries configured yet.</div>
              ) : (
                libraries.map((lib) => {
                  const scan = scanStates[lib.id];
                  return (
                    <div
                      key={lib.id}
                      className="flex items-center justify-between gap-3 rounded-lg border border-slate-800/80 bg-inset px-3 py-2.5"
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <span className="text-xs font-semibold text-slate-100 truncate">
                            {lib.name}
                          </span>
                          <Badge variant="cyan">{lib.transcodeProfile.engine}</Badge>
                          {lib.paused && <Badge variant="amber">Paused</Badge>}
                          {lib.stagingMode && <Badge variant="violet">Staging</Badge>}
                        </div>
                        <div className="mt-0.5 text-[11px] font-mono text-slate-400 truncate">
                          {scan?.running ? scan.message : lib.sourcePaths.join(', ')}
                        </div>
                      </div>
                      <Button
                        variant="secondary"
                        size="xs"
                        disabled={scan?.running}
                        onClick={() => handleScan(lib.id, lib.name)}
                      >
                        <FolderSearch className="h-3.5 w-3.5" />
                        Scan
                      </Button>
                    </div>
                  );
                })
              )}
            </div>
          </Panel>
        );

      case 'recent_jobs':
        return (
          <Panel>
            <PanelHeader
              title={customTitle ?? 'Recent Jobs'}
              subtitle="Click any job to inspect full runner output"
              icon={<Terminal className="h-4 w-4 text-slate-400" />}
              action={
                <Button variant="ghost" size="xs" onClick={() => onNavigate('reports')}>
                  All Reports
                </Button>
              }
            />
            <div className="divide-y divide-slate-800/60">
              {recentJobs.length === 0 ? (
                <div className="text-xs text-slate-500 py-8 text-center">No job history yet.</div>
              ) : (
                recentJobs.map((j) => (
                  <button
                    key={j.id}
                    type="button"
                    onClick={() => onOpenJobLog(j)}
                    className="w-full flex items-center justify-between gap-3 px-4 py-2.5 text-left hover:bg-slate-800/40 transition-colors cursor-pointer"
                  >
                    <div className="min-w-0">
                      <div className="truncate text-xs font-medium text-slate-200">{j.fileName}</div>
                      <div className="text-[11px] text-slate-500 font-mono">
                        {j.engine} · {j.jobType.replace('_', ' ')}
                        {j.errorSummary ? ` · ${j.errorSummary}` : ''}
                      </div>
                    </div>
                    <Badge
                      variant={
                        j.status === 'completed'
                          ? 'emerald'
                          : j.status === 'staged'
                            ? 'amber'
                            : j.status === 'running'
                              ? 'cyan'
                              : 'rose'
                      }
                    >
                      {j.status}
                    </Badge>
                  </button>
                ))
              )}
            </div>
          </Panel>
        );

      case 'recent_failures':
        return (
          <RecentFailuresWidget
            title={customTitle}
            libraryId={w.libraryId}
            onOpenJobLog={onOpenJobLog}
            refetchInterval={refreshMs ? Math.max(refreshMs, 15_000) : false}
          />
        );
      case 'job_trends':
        return <JobTrends widget={w} libraries={libraries} nodes={nodes} sharedRange={historyRange}
          refresh={refreshMs ? Math.max(refreshMs, 30_000) : false} />;
      case 'resource_history':
        return (
          <ResourceHistoryWidget
            title={customTitle}
            key={currentLayout.id + '/' + resourceRange}
            initialRange={resourceRange}
            refetchInterval={refreshMs ? Math.max(refreshMs, 30_000) : false}
          />
        );
      case 'worker_history':
        return (
          <WorkerHistoryWidget
            title={customTitle}
            key={currentLayout.id + '/' + resourceRange}
            initialRange={resourceRange}
            refetchInterval={refreshMs ? Math.max(refreshMs, 30_000) : false}
          />
        );
      case 'node_library_matrix':
        return (
          <NodeLibraryMatrixWidget
            title={customTitle}
            libraryId={w.libraryId}
            hiddenNodes={activeWorkspace.hiddenNodes}
            refetchInterval={refreshMs ? Math.max(refreshMs, 30_000) : false}
          />
        );
      case 'library_eta':
        return (
          <LibraryEtaWidget
            title={customTitle}
            libraryId={w.libraryId}
            refetchInterval={refreshMs ? Math.max(refreshMs, 30_000) : false}
          />
        );
      case 'inventory_distributions':
        return (
          <InventoryDistributionsWidget
            title={customTitle}
            libraryId={w.libraryId}
            refetchInterval={refreshMs ? Math.max(refreshMs, 30_000) : false}
          />
        );
      case 'target_codec_progress':
        return (
          <TargetCodecProgressWidget
            title={customTitle}
            libraryId={w.libraryId}
            initialCodec={w.targetCodec}
            refetchInterval={refreshMs ? Math.max(refreshMs, 30_000) : false}
          />
        );
      case 'annual_summary':
        return <AnnualSummaryWidget title={customTitle} />;
      default:
        return (
          <Panel className="p-4 text-xs text-slate-400">
            <div className="font-semibold text-slate-200">{customTitle ?? w.kind}</div>
            <p className="mt-1">
              Unknown widget type <code className="font-mono text-cyan-300">{w.kind}</code>. Its configuration has been preserved in the shared workspace.
            </p>
          </Panel>
        );
    }
  };

  const catalogEntries = filterCatalog(gallerySearch, galleryCategory);

  return (
    <div className="space-y-5">
      {/* Shared Dashboard Workspace Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-800 bg-panel px-3.5 py-2.5">
        <div className="flex flex-wrap items-center gap-1.5" role="tablist" aria-label="Dashboards">
          {layouts.map((l) => (
            <button
              key={l.id}
              type="button"
              role="tab"
              aria-selected={l.id === currentLayout.id}
              onClick={() => setActiveLayoutId(l.id)}
              className={`rounded-lg px-3 py-1.5 text-xs font-medium transition cursor-pointer ${
                l.id === currentLayout.id
                  ? 'bg-cyan-500/20 text-cyan-200 border border-cyan-500/35'
                  : 'text-slate-400 hover:text-slate-200 hover:bg-slate-800/60 border border-transparent'
              }`}
            >
              {l.name}
            </button>
          ))}
          {serverWorkspace.adminOnly && (
            <Badge variant="amber" className="ml-1">
              <Lock className="h-3 w-3" /> Admin lock
            </Badge>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <Select
            aria-label="Dashboard refresh interval"
            className="!w-28"
            value={refreshMs === false ? 'manual' : String(refreshMs)}
            onChange={(e) => setRefreshMs(e.target.value === 'manual' ? false : Number(e.target.value))}
          >
            <option value="5000">Refresh 5s</option>
            <option value="15000">Refresh 15s</option>
            <option value="30000">Refresh 30s</option>
            <option value="manual">Manual only</option>
          </Select>

          <Button variant="ghost" size="xs" onClick={refreshAll} aria-label="Refresh all widgets">
            <RefreshCw className={`h-3.5 w-3.5 ${fetchingDash ? 'animate-spin' : ''}`} />
          </Button>

          {onToggleFullScreen && (
            <Button
              variant="ghost"
              size="xs"
              onClick={onToggleFullScreen}
              aria-label={fullScreen ? 'Exit full screen' : 'Full screen dashboard'}
              title={fullScreen ? 'Exit full screen' : 'Full screen dashboard'}
            >
              {fullScreen ? <Minimize2 className="h-3.5 w-3.5" /> : <Maximize2 className="h-3.5 w-3.5" />}
            </Button>
          )}

          {!editing ? (
            <Button
              variant="secondary"
              size="xs"
              disabled={!canEdit}
              title={role === 'viewer' ? 'Viewer accounts have read-only access' :
                !isAdmin && serverWorkspace.adminOnly ? 'Shared dashboard editing is restricted to administrators' : undefined}
              onClick={startEditing}
            >
              <SlidersHorizontal className="h-3.5 w-3.5" />
              Edit Workspace
            </Button>
          ) : (
            <>
              <Button variant="ghost" size="xs" onClick={cancelEditing} disabled={saving}>
                <X className="h-3.5 w-3.5" /> Cancel
              </Button>
              <Button
                variant="primary"
                size="xs"
                disabled={saving || !draft || !canEdit}
                onClick={() => draft && void persistWorkspace(draft)}
              >
                <Save className="h-3.5 w-3.5" />
                {saving ? 'Saving…' : 'Save Workspace'}
              </Button>
            </>
          )}
        </div>
      </div>

      {/* Optimistic revision conflict resolution */}
      {conflictLatest && draft && (
        <div
          role="alert"
          className="rounded-xl border border-amber-500/40 bg-amber-500/10 px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-xs text-amber-200"
        >
          <span>
            Another session saved changes to this shared dashboard workspace while you were editing.
          </span>
          <div className="flex items-center gap-2">
            <Button
              variant="secondary"
              size="xs"
              onClick={() => {
                qc.setQueryData(['dashboard-workspace'], conflictLatest);
                setDraft({ ...conflictLatest, layouts: effectiveLayouts(conflictLatest) });
                setConflictLatest(null);
              }}
            >
              Reload Latest
            </Button>
            <Button
              variant="danger"
              size="xs"
              disabled={saving || !canEdit || !canEditWorkspace(role, conflictLatest)}
              onClick={() => void persistWorkspace({ ...draft, revision: conflictLatest.revision })}
            >
              Overwrite with Mine
            </Button>
          </div>
        </div>
      )}

      {/* Workspace Editor Drawer / Panel */}
      {editing && draft && (
        <Panel>
          <PanelHeader
            title={`Editing "${currentLayout.name}"`}
            subtitle="Changes save atomically to the server for all sessions"
            icon={<SlidersHorizontal className="h-4 w-4 text-cyan-400" />}
            action={
              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant="ghost"
                  size="xs"
                  disabled={!canEdit || saving}
                  onClick={() => setResetTarget({ id: currentLayout.id, name: currentLayout.name })}
                >
                  <RotateCcw className="h-3.5 w-3.5" /> Reset Default
                </Button>
                <Button variant="ghost" size="xs" onClick={handleExportLayout}>
                  <Download className="h-3.5 w-3.5" /> Export JSON
                </Button>
                <Button variant="ghost" size="xs" onClick={() => setShowImport((v) => !v)}>
                  <Upload className="h-3.5 w-3.5" /> Import JSON
                </Button>
                {isAdmin && (
                  <label className="flex items-center gap-1.5 text-xs text-slate-300">
                    <Switch
                      checked={draft.adminOnly}
                      onChange={(v) => setDraft({ ...draft, adminOnly: v })}
                    />
                    <span>Admin-only edits</span>
                  </label>
                )}
              </div>
            }
          />
          <div className="p-4 space-y-4">
            <label className="flex flex-wrap items-center gap-2 text-xs text-slate-300">
              Default history period
              <Select className="!w-24" value={historyRange}
                onChange={e => updateCurrentDraftLayout(l => ({...l, historyRange:e.target.value}))}>
                {RESOURCE_WINDOWS.map(r => <option key={r}>{r}</option>)}
              </Select>
              <span className="text-slate-400">Applies to unpinned job trends, resource history and worker history.</span>
            </label>
            {/* Dashboard Rename / Create / Delete */}
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <div className="flex items-center gap-2">
                <Input
                  aria-label="Current dashboard name"
                  value={currentLayout.name}
                  maxLength={150}
                  onChange={(e) =>
                    updateCurrentDraftLayout((l) => ({ ...l, name: e.target.value }))
                  }
                />
                {draft.layouts.length > 1 && (
                  <Button
                    variant="danger"
                    size="xs"
                    onClick={() => handleDeleteDashboard(currentLayout.id)}
                  >
                    <Trash2 className="h-3.5 w-3.5" /> Delete
                  </Button>
                )}
              </div>
              <div className="flex items-center gap-2">
                <Input
                  aria-label="New dashboard name"
                  placeholder="New dashboard name…"
                  value={newDashName}
                  onChange={(e) => setNewDashName(e.target.value)}
                />
                <Button
                  variant="secondary"
                  size="xs"
                  disabled={!newDashName.trim()}
                  onClick={handleCreateDashboard}
                >
                  <Plus className="h-3.5 w-3.5" /> New Dashboard
                </Button>
              </div>
            </div>

            {showImport && (
              <div className="rounded-lg border border-slate-800 bg-inset p-3 space-y-2">
                <label className="text-xs text-slate-300 block">
                  Paste exported dashboard JSON
                  <textarea
                    rows={4}
                    className="mt-1 w-full rounded-lg border border-slate-700 bg-field p-2 font-mono text-xs text-slate-100"
                    value={importText}
                    onChange={(e) => setImportText(e.target.value)}
                  />
                </label>
                <div className="flex justify-end gap-2">
                  <Button variant="ghost" size="xs" onClick={() => setShowImport(false)}>
                    Close
                  </Button>
                  <Button variant="primary" size="xs" onClick={handleImportLayout}>
                    Import Layout
                  </Button>
                </div>
              </div>
            )}

            {/* Active widgets reorder / rename / resize / remove */}
            <div className="space-y-2">
              <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400">
                Current Widgets ({currentLayout.widgets.length}/24)
              </div>
              <div className="grid grid-cols-1 md:grid-cols-2 gap-2">
                {currentLayout.widgets.map((w, idx) => (
                  <div
                    key={w.id}
                    className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800 bg-inset px-2.5 py-2"
                  >
                    <Input
                      aria-label={`Widget title for ${w.kind}`}
                      className="min-w-32 flex-1 !py-1 !text-xs"
                      placeholder={WIDGET_CATALOG.find((c) => c.kind === w.kind)?.label ?? w.kind}
                      value={w.title ?? ''}
                      onChange={(e) =>
                        updateCurrentDraftLayout((l) =>
                          updateWidgetInLayout(l, w.id, {
                            title: e.target.value || undefined,
                          }),
                        )
                      }
                    />
                    <div className="flex items-center gap-1 shrink-0">
                      <Button
                        variant="ghost"
                        size="xs"
                        title={w.span === 1 ? 'Expand to full width' : 'Shrink to half width'}
                        aria-label="Toggle widget width"
                        onClick={() =>
                          updateCurrentDraftLayout((l) =>
                            updateWidgetInLayout(l, w.id, { span: w.span === 1 ? 2 : 1 }),
                          )
                        }
                      >
                        <Columns2 className="h-3.5 w-3.5" />
                        {w.span === 1 ? '½' : 'Full'}
                      </Button>
                      <Button
                        variant="ghost"
                        size="xs"
                        disabled={idx === 0}
                        aria-label="Move widget up"
                        onClick={() =>
                          updateCurrentDraftLayout((l) => moveWidgetInLayout(l, idx, -1))
                        }
                      >
                        <ArrowUp className="h-3 w-3" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="xs"
                        disabled={idx === currentLayout.widgets.length - 1}
                        aria-label="Move widget down"
                        onClick={() =>
                          updateCurrentDraftLayout((l) => moveWidgetInLayout(l, idx, 1))
                        }
                      >
                        <ArrowDown className="h-3 w-3" />
                      </Button>
                      <Button
                        variant="ghost"
                        size="xs"
                        aria-label="Remove widget"
                        onClick={() =>
                          updateCurrentDraftLayout((l) => removeWidgetFromLayout(l, w.id))
                        }
                      >
                        <Trash2 className="h-3 w-3 text-rose-400" />
                      </Button>
                    </div>
                    {w.kind === 'job_trends' && <TrendEditor widget={w} nodes={nodes} libraries={libraries}
                      sharedRange={historyRange}
                      change={patch => updateCurrentDraftLayout(l => updateWidgetInLayout(l,w.id,patch))} />}
                    {(w.kind === 'resource_history' || w.kind === 'worker_history') && (
                      <label className="w-full text-xs text-slate-400">Saved period
                        <Select value={resourcePin(w.range) ?? ''}
                          onChange={e => updateCurrentDraftLayout(l => updateWidgetInLayout(l,w.id,{range:e.target.value || undefined}))}>
                          <option value="">Dashboard ({historyRange})</option>
                          {RESOURCE_WINDOWS.map(r => <option key={r}>{r}</option>)}
                        </Select>
                      </label>
                    )}
                  </div>
                ))}
              </div>
            </div>

            {/* Widget Gallery */}
            <div className="space-y-2 border-t border-slate-800 pt-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400">
                  Add Widget from Gallery
                </div>
                <div className="flex items-center gap-2">
                  <Input
                    aria-label="Search widget gallery"
                    className="!w-48 !py-1 !text-xs"
                    placeholder="Search widgets…"
                    value={gallerySearch}
                    onChange={(e) => setGallerySearch(e.target.value)}
                  />
                  <Select
                    aria-label="Widget category"
                    className="!w-36 !py-1 !text-xs"
                    value={galleryCategory}
                    onChange={(e) => setGalleryCategory(e.target.value as WidgetCategory | 'all')}
                  >
                    <option value="all">All categories</option>
                    <option value="live">Live operations</option>
                    <option value="history">History &amp; resources</option>
                    <option value="inventory">Inventory &amp; ETAs</option>
                    <option value="annual">Annual recap</option>
                  </Select>
                </div>
              </div>
              <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-2">
                {catalogEntries.map((item) => (
                  <div
                    key={item.kind}
                    className="flex items-center justify-between gap-2 rounded-lg border border-slate-800/80 bg-inset px-3 py-2 text-xs"
                  >
                    <div className="min-w-0">
                      <div className="font-medium text-slate-100 truncate">{item.label}</div>
                      <div className="text-[11px] text-slate-400 line-clamp-1">{item.description}</div>
                    </div>
                    <Button
                      variant="secondary"
                      size="xs"
                      disabled={currentLayout.widgets.length >= 24}
                      onClick={() =>
                        updateCurrentDraftLayout((l) => addWidgetToLayout(l, item.kind as WidgetKind))
                      }
                    >
                      <Plus className="h-3.5 w-3.5" /> Add
                    </Button>
                  </div>
                ))}
              </div>
            </div>
          </div>
        </Panel>
      )}

      <StagingCapacity libraries={libraries} />

      {/* Visible waiting reasons */}
      {(summary?.waitingReasons?.length ?? 0) > 0 && (
        <div className="rounded-xl border border-amber-500/35 bg-amber-500/10 px-4 py-3 space-y-2">
          <div className="flex items-center justify-between gap-2">
            <div className="flex items-center gap-2 text-xs font-semibold text-amber-200">
              <AlertTriangle className="h-4 w-4 text-amber-400 shrink-0" />
              <span>Queued work waiting for specialized worker nodes</span>
            </div>
            <Button variant="secondary" size="xs" onClick={() => onNavigate('nodes')}>
              Configure Nodes
            </Button>
          </div>
          <div className="space-y-1">
            {summary?.waitingReasons?.map((r, idx) => (
              <div
                key={`${r.kind}-${r.scopeId}-${idx}`}
                className="flex flex-wrap items-center gap-2 text-[11.5px] text-amber-100/90"
              >
                <Badge variant="amber">{r.kind.replace(/_/g, ' ')}</Badge>
                <span className="font-semibold">{r.scopeName}</span>
                <span className="text-slate-300">({r.queuedCount} waiting):</span>
                <span>{r.reason}</span>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* Welcome banner when no libraries exist */}
      {libraries.length === 0 && (
        <div className="rounded-xl border border-cyan-500/30 bg-cyan-500/8 px-4 py-3 flex items-center justify-between gap-4">
          <div className="flex items-center gap-3">
            <Layers className="h-5 w-5 text-cyan-400 shrink-0" />
            <div>
              <div className="text-xs font-semibold text-cyan-200">
                Welcome to Helm — add your first media library
              </div>
              <div className="text-[11px] text-slate-300 mt-0.5">
                Configure source folders, cache path, and your FFmpeg / HandBrakeCLI / MKVToolNix transcode profile. Staging mode is enabled by default for safety.
              </div>
            </div>
          </div>
          <Button variant="primary" onClick={() => onNavigate('libraries')}>
            Add Library
          </Button>
        </div>
      )}

      {/* Responsive 2-column custom widget grid */}
      <div className="grid grid-cols-1 lg:grid-cols-2 gap-5">
        {currentLayout.widgets.map((w) => (
          <div key={w.id} className={w.span === 1 ? 'lg:col-span-1' : 'lg:col-span-2'}>
            <WidgetErrorBoundary title={w.title ?? w.kind}>
              {renderWidget(w)}
            </WidgetErrorBoundary>
          </div>
        ))}
      </div>

      {review.dialog}
      {resetTarget && (
        <Modal open onClose={() => setResetTarget(null)} title="Restore default widgets?" maxWidth="max-w-md">
          <p className="text-sm text-slate-300">
            Replace the widgets on <strong>{resetTarget.name}</strong> with the default Overview widgets?
            Other dashboards will stay unchanged. Choose Save Workspace to share the new layout.
          </p>
          <div className="mt-4 flex justify-end gap-2">
            <Button variant="secondary" size="sm" onClick={() => setResetTarget(null)}>Cancel</Button>
            <Button
              variant="primary"
              size="sm"
              disabled={!canEdit || saving || !draft}
              onClick={() => {
                setDraft((prev) => prev && resetWorkspaceLayoutToDefault(prev, resetTarget.id));
                setResetTarget(null);
              }}
            >
              Restore Default
            </Button>
          </div>
        </Modal>
      )}
    </div>
  );
}
