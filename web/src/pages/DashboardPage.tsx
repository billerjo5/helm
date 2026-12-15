import { useEffect, useState, type ReactNode } from 'react';
import { StagingCapacity, useStagingReview } from '../components/StagingReview';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Activity,
  AlertTriangle,
  ArrowDown,
  ArrowUp,
  CheckCircle2,
  Cpu,
  FolderSearch,
  HardDrive,
  Layers,
  Pause,
  Play,
  RotateCcw,
  ShieldCheck,
  SlidersHorizontal,
  Sparkles,
  StopCircle,
  Terminal,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { useLiveEvents } from '../hooks/useLiveEvents';
import type { Job } from '../types/helm';
import { Badge, Button, EmptyState, Panel, PanelHeader, StatCard, Switch } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes, formatUptime } from '../lib/format';

type DashboardWidgetId =
  | 'kpi_cards'
  | 'active_workers'
  | 'worker_nodes'
  | 'staged_queue'
  | 'libraries'
  | 'recent_jobs';

interface DashboardWidgetConfig {
  id: DashboardWidgetId;
  label: string;
  visible: boolean;
}

const DASHBOARD_WIDGETS_KEY = 'helm.dashboard.widgets.v1';

const DEFAULT_DASHBOARD_WIDGETS: DashboardWidgetConfig[] = [
  { id: 'kpi_cards', label: 'KPI Summary Cards', visible: true },
  { id: 'active_workers', label: 'Active Workers', visible: true },
  { id: 'worker_nodes', label: 'Worker Nodes Telemetry', visible: true },
  { id: 'staged_queue', label: 'Staged Queue Preview', visible: true },
  { id: 'libraries', label: 'Libraries Quick Actions', visible: true },
  { id: 'recent_jobs', label: 'Recent Jobs', visible: true },
];

function loadDashboardWidgets(): DashboardWidgetConfig[] {
  try {
    const raw = window.localStorage.getItem(DASHBOARD_WIDGETS_KEY);
    if (!raw) return DEFAULT_DASHBOARD_WIDGETS;
    const parsed = JSON.parse(raw) as Array<{ id: DashboardWidgetId; visible: boolean }>;
    if (!Array.isArray(parsed)) return DEFAULT_DASHBOARD_WIDGETS;
    const byId = new Map(DEFAULT_DASHBOARD_WIDGETS.map((w) => [w.id, w]));
    const seen = new Set<DashboardWidgetId>();
    const out: DashboardWidgetConfig[] = [];
    for (const item of parsed) {
      const def = byId.get(item.id);
      if (def && !seen.has(item.id)) {
        seen.add(item.id);
        out.push({ ...def, visible: Boolean(item.visible) });
      }
    }
    for (const def of DEFAULT_DASHBOARD_WIDGETS) {
      if (!seen.has(def.id)) out.push(def);
    }
    return out;
  } catch {
    return DEFAULT_DASHBOARD_WIDGETS;
  }
}

export function DashboardPage({
  onNavigate,
  onOpenJobLog,
}: {
  onNavigate: (tab: string) => void;
  onOpenJobLog: (job: Job) => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const { jobProgress, nodeMetrics, scanStates } = useLiveEvents();

  const { data: summary } = useQuery({
    queryKey: ['dashboard'],
    queryFn: helmApi.dashboard,
    refetchInterval: 5000,
  });

  const { data: nodes = [] } = useQuery({
    queryKey: ['nodes'],
    queryFn: helmApi.listNodes,
    refetchInterval: 10000,
  });

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: stagedPage } = useQuery({
    queryKey: ['files', 'staged-preview'],
    queryFn: () => helmApi.listFiles({ status: 'staged', limit: 6 }),
    refetchInterval: 8000,
  });

  const { data: recentJobs = [] } = useQuery({
    queryKey: ['jobs', 'recent'],
    queryFn: () => helmApi.listJobs({ limit: 8 }),
    refetchInterval: 8000,
  });

  const handleCancel = async (job: Job) => {
    try {
      await helmApi.cancelJob(job.id);
      notify('warn', 'Cancellation requested', job.fileName);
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
  const [widgets, setWidgets] = useState<DashboardWidgetConfig[]>(loadDashboardWidgets);
  const [customizing, setCustomizing] = useState(false);

  useEffect(() => {
    try {
      window.localStorage.setItem(
        DASHBOARD_WIDGETS_KEY,
        JSON.stringify(widgets.map((w) => ({ id: w.id, visible: w.visible }))),
      );
    } catch {
      // ignore storage errors
    }
  }, [widgets]);

  const toggleWidget = (id: DashboardWidgetId, visible: boolean) => {
    setWidgets((prev) => prev.map((w) => (w.id === id ? { ...w, visible } : w)));
  };

  const moveWidget = (index: number, delta: -1 | 1) => {
    setWidgets((prev) => {
      const target = index + delta;
      if (target < 0 || target >= prev.length) return prev;
      const copy = [...prev];
      const [item] = copy.splice(index, 1);
      copy.splice(target, 0, item);
      return copy;
    });
  };

  const resetWidgets = () => {
    setWidgets(DEFAULT_DASHBOARD_WIDGETS);
  };

  const kpiCardsWidget = (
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
          sub={`${summary?.librariesCount ?? 0} libraries · ${summary?.onlineNodes ?? 0} nodes`}
          accent={(summary?.transcodeErrors ?? 0) > 0 ? 'rose' : 'slate'}
          icon={<AlertTriangle className="h-4 w-4" />}
          onClick={() => onNavigate('reports')}
        />
      </div>
  );

  const activeWorkersWidget = (
      <Panel>
        <PanelHeader
          title="Active Workers"
          subtitle="Live SSE progress, FPS, speed & streaming logs"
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
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={() => onOpenJobLog(job)}
                        >
                          <Terminal className="h-3.5 w-3.5" />
                          Log
                        </Button>
                        <Button
                          variant="danger"
                          size="xs"
                          onClick={() => handleCancel(job)}
                        >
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

  const workerNodesWidget = (
        <Panel>
          <PanelHeader
            title="Worker Nodes"
            subtitle="Live host CPU, RAM & GPU telemetry"
            icon={<Cpu className="h-4 w-4 text-emerald-400" />}
            action={
              <Button variant="ghost" size="xs" onClick={() => onNavigate('nodes')}>
                Manage
              </Button>
            }
          />
          <div className="p-4 space-y-3">
            {nodes.map((node) => {
              const m = nodeMetrics[node.id] ?? node.metrics;
              const ramPct =
                m.memoryTotalBytes > 0 ? (m.memoryUsedBytes / m.memoryTotalBytes) * 100 : 0;
              return (
                <div
                  key={node.id}
                  className="rounded-xl border border-slate-800/90 bg-inset p-3.5 space-y-3"
                >
                  <div className="flex items-center justify-between gap-2">
                    <div>
                      <div className="flex items-center gap-2">
                        <span className="h-2 w-2 rounded-full bg-emerald-400" />
                        <span className="text-xs font-semibold text-slate-100">{node.name}</span>
                        {node.paused && <Badge variant="amber">Paused</Badge>}
                      </div>
                      <div className="mt-0.5 text-[11px] text-slate-400 font-mono">
                        {node.os}/{node.arch} · GPU slots: {node.workerLimits.transcodeGpu} · CPU slots: {node.workerLimits.transcodeCpu} · Health: {node.workerLimits.healthCheck}
                      </div>
                    </div>
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => handleToggleNodePause(node.id, node.paused)}
                    >
                      {node.paused ? <Play className="h-3.5 w-3.5" /> : <Pause className="h-3.5 w-3.5" />}
                      {node.paused ? 'Resume' : 'Pause'}
                    </Button>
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

  const stagedQueueWidget = (
        <Panel>
          <PanelHeader
            title="Staged Queue"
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

  const librariesWidget = (
        <Panel>
          <PanelHeader
            title="Libraries"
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

  const recentJobsWidget = (
        <Panel>
          <PanelHeader
            title="Recent Jobs"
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

  const widgetMap: Record<DashboardWidgetId, ReactNode> = {
    kpi_cards: kpiCardsWidget,
    active_workers: activeWorkersWidget,
    worker_nodes: workerNodesWidget,
    staged_queue: stagedQueueWidget,
    libraries: librariesWidget,
    recent_jobs: recentJobsWidget,
  };

  return (
    <div className="space-y-5">
      <div className="flex items-center justify-end gap-2">
        <Button
          variant={customizing ? 'primary' : 'ghost'}
          size="xs"
          onClick={() => setCustomizing((v) => !v)}
        >
          <SlidersHorizontal className="h-3.5 w-3.5" />
          {customizing ? 'Done Customizing' : 'Customize Widgets'}
        </Button>
      </div>

      {customizing && (
        <Panel>
          <PanelHeader
            title="Dashboard Widget Layout"
            subtitle="Toggle visibility and reorder dashboard panels (saved per browser)"
            icon={<SlidersHorizontal className="h-4 w-4 text-cyan-400" />}
            action={
              <Button variant="ghost" size="xs" onClick={resetWidgets}>
                <RotateCcw className="h-3.5 w-3.5" /> Reset Default
              </Button>
            }
          />
          <div className="p-4 grid grid-cols-1 md:grid-cols-2 gap-2">
            {widgets.map((w, idx) => (
              <div
                key={w.id}
                className="flex items-center justify-between gap-2 rounded-lg border border-slate-800 bg-inset px-3 py-2"
              >
                <label className="flex items-center gap-2 text-xs text-slate-200">
                  <Switch checked={w.visible} onChange={(v) => toggleWidget(w.id, v)} />
                  <span>{w.label}</span>
                </label>
                <div className="flex items-center gap-1">
                  <Button
                    variant="ghost"
                    size="xs"
                    disabled={idx === 0}
                    onClick={() => moveWidget(idx, -1)}
                  >
                    <ArrowUp className="h-3 w-3" />
                  </Button>
                  <Button
                    variant="ghost"
                    size="xs"
                    disabled={idx === widgets.length - 1}
                    onClick={() => moveWidget(idx, 1)}
                  >
                    <ArrowDown className="h-3 w-3" />
                  </Button>
                </div>
              </div>
            ))}
          </div>
        </Panel>
      )}

      <StagingCapacity libraries={libraries} />

      {/* Visible waiting reasons when queued work cannot match any specialized/tagged worker */}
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

      {/* Warning banner when no libraries exist yet */}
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

      {widgets
        .filter((w) => w.visible)
        .map((w) => (
          <div key={w.id}>{widgetMap[w.id]}</div>
        ))}

      {review.dialog}
    </div>
  );
}
