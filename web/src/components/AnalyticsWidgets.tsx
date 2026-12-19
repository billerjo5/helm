import React, { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import {
  Area,
  AreaChart,
  Bar,
  BarChart,
  CartesianGrid,
  Cell,
  Legend,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import {
  AlertTriangle,
  BarChart3,
  Calendar,
  ChevronLeft,
  ChevronRight,
  Clock,
  Cpu,
  Grid,
  RefreshCw,
  Target,
  Terminal,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { formatBytes } from '../lib/format';
import {
  RESOURCE_WINDOWS,
  formatDurationCompact,
  type ResourceWindow,
} from '../lib/dashboards';
import type { Job } from '../types/helm';
import { Badge, Button, EmptyState, Panel, PanelHeader, Select, StatCard } from './ui';

const COLORS = ['#22d3ee', '#34d399', '#a78bfa', '#fbbf24', '#fb7185', '#60a5fa', '#94a3b8'];

export class WidgetErrorBoundary extends React.Component<
  { title: string; children: React.ReactNode },
  { error: Error | null; attempt: number }
> {
  state: { error: Error | null; attempt: number } = { error: null, attempt: 0 };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  render() {
    if (this.state.error) {
      return (
        <Panel className="p-5 space-y-2.5 text-center">
          <div role="alert" className="text-xs font-semibold text-rose-300">
            {this.props.title} failed to render
          </div>
          <div className="text-[11px] font-mono text-slate-400">{this.state.error.message}</div>
          <Button
            variant="secondary"
            size="xs"
            onClick={() => this.setState((s) => ({ error: null, attempt: s.attempt + 1 }))}
          >
            <RefreshCw className="h-3 w-3" /> Retry Widget
          </Button>
        </Panel>
      );
    }
    return <React.Fragment key={this.state.attempt}>{this.props.children}</React.Fragment>;
  }
}

function WidgetQueryError({ message, onRetry }: { message: string; onRetry: () => void }) {
  return (
    <div role="alert" className="p-4 flex items-center justify-between gap-3 text-xs text-rose-300">
      <span>{message}</span>
      <Button variant="secondary" size="xs" onClick={onRetry}>
        <RefreshCw className="h-3 w-3" /> Retry
      </Button>
    </div>
  );
}

function formatAxisTime(ms: number, window: string): string {
  const d = new Date(ms);
  if (window === '1h' || window === '24h') {
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  }
  return d.toLocaleDateString([], { month: 'short', day: 'numeric' });
}

export function ResourceHistoryWidget({
  title = 'Server Resources & API Latency',
  initialRange = '24h',
  refetchInterval,
}: {
  title?: string;
  initialRange?: string;
  refetchInterval?: number | false;
}) {
  const [range, setRange] = useState<ResourceWindow>(
    RESOURCE_WINDOWS.includes(initialRange as ResourceWindow)
      ? (initialRange as ResourceWindow)
      : '24h',
  );
  const { data, error, isFetching, refetch, dataUpdatedAt } = useQuery({
    queryKey: ['stats-resources', range],
    queryFn: () => helmApi.getResourceHistory(range),
    refetchInterval: refetchInterval ?? 30_000,
  });

  const series = (data?.history ?? []).map((pt) => ({
    label: formatAxisTime(pt.time, range),
    cpu: Number(pt.cpu.toFixed(1)),
    ramMiB: Math.round(pt.ram / (1024 * 1024)),
    rssMiB: Math.round(pt.rss / (1024 * 1024)),
  }));
  const cur = data?.current;
  const proc = data?.process;

  return (
    <Panel>
      <PanelHeader
        title={title}
        subtitle={
          dataUpdatedAt
            ? `Host CPU, system RAM, server RSS & route latency · Updated ${new Date(dataUpdatedAt).toLocaleTimeString()}`
            : 'Host CPU, system RAM, server RSS & route latency'
        }
        icon={<Cpu className="h-4 w-4 text-cyan-400" />}
        action={
          <div className="flex items-center gap-1.5">
            <Select
              aria-label="Resource history window"
              className="!w-24"
              value={range}
              onChange={(e) => setRange(e.target.value as ResourceWindow)}
            >
              {RESOURCE_WINDOWS.map((w) => (
                <option key={w} value={w}>
                  {w}
                </option>
              ))}
            </Select>
            <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh resources">
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
          </div>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : (
        <div className="p-4 space-y-4">
          {cur && (
            <div className="grid grid-cols-2 lg:grid-cols-4 gap-2.5">
              <StatCard label="Server CPU" value={`${cur.cpuUsagePct.toFixed(1)}%`} accent="cyan" />
              <StatCard
                label="Host Memory"
                value={formatBytes(cur.memoryUsedBytes)}
                sub={`of ${formatBytes(cur.memoryTotalBytes)}`}
                accent="slate"
              />
              <StatCard
                label="Server Process RSS"
                value={formatBytes(cur.processMemoryBytes)}
                sub={`Peak ${formatBytes(cur.peakProcessMemoryBytes)}`}
                accent="emerald"
              />
              <StatCard
                label="Process Identity"
                value={proc ? `PID ${proc.pid}` : '—'}
                sub={proc ? `${proc.name}${proc.parentPid ? ` · PPID ${proc.parentPid}` : ''}` : undefined}
                accent="violet"
              />
            </div>
          )}

          <div className="h-56">
            {series.length === 0 ? (
              <div className="h-full flex items-center justify-center text-xs text-slate-500">
                Periodic resource samples appear here after the first minute of server runtime.
              </div>
            ) : (
              <ResponsiveContainer width="100%" height="100%">
                <AreaChart data={series} margin={{ top: 8, right: 12, left: -10, bottom: 4 }}>
                  <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
                  <XAxis dataKey="label" stroke="var(--color-slate-400)" fontSize={11} />
                  <YAxis stroke="var(--color-slate-400)" fontSize={11} />
                  <Tooltip
                    contentStyle={{
                      backgroundColor: 'var(--color-panel)',
                      border: '1px solid var(--color-slate-700)',
                      fontSize: '12px',
                    }}
                  />
                  <Legend wrapperStyle={{ fontSize: '11px' }} />
                  <Area type="monotone" dataKey="cpu" name="CPU %" stroke="#22d3ee" fill="#22d3ee" fillOpacity={0.18} />
                  <Area type="monotone" dataKey="rssMiB" name="Server RSS (MiB)" stroke="#34d399" fill="#34d399" fillOpacity={0.15} />
                </AreaChart>
              </ResponsiveContainer>
            )}
          </div>

          {(data?.endpoints?.length ?? 0) > 0 && (
            <div className="overflow-x-auto">
              <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-1.5">
                API Endpoint Response Times
              </div>
              <table className="w-full text-xs tabular-nums">
                <thead className="text-slate-400 border-b border-slate-800">
                  <tr>
                    <th className="text-left py-1.5 pr-3">Route</th>
                    <th className="text-right py-1.5 px-2">Requests</th>
                    <th className="text-right py-1.5 px-2">Avg Latency</th>
                    <th className="text-right py-1.5 pl-2">Errors</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-800/60">
                  {data!.endpoints.slice(0, 10).map((ep) => (
                    <tr key={ep.name}>
                      <td className="py-1.5 pr-3 font-mono text-cyan-200">{ep.name}</td>
                      <td className="py-1.5 px-2 text-right text-slate-300">{ep.requests}</td>
                      <td className="py-1.5 px-2 text-right font-mono text-slate-200">
                        {ep.ms.toFixed(1)} ms
                      </td>
                      <td className={`py-1.5 pl-2 text-right ${ep.errors > 0 ? 'text-rose-300' : 'text-slate-500'}`}>
                        {ep.errors}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </div>
      )}
    </Panel>
  );
}

export function WorkerHistoryWidget({
  title = 'Running Workers & Verdict History',
  initialRange = '24h',
  refetchInterval,
}: {
  title?: string;
  initialRange?: string;
  refetchInterval?: number | false;
}) {
  const [range, setRange] = useState<ResourceWindow>(
    RESOURCE_WINDOWS.includes(initialRange as ResourceWindow)
      ? (initialRange as ResourceWindow)
      : '24h',
  );
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['stats-resources', range],
    queryFn: () => helmApi.getResourceHistory(range),
    refetchInterval: refetchInterval ?? 30_000,
  });

  const workerSeries = (data?.history ?? []).map((pt) => ({
    label: formatAxisTime(pt.time, range),
    transcodeCpu: Number(pt.transcodeCpu.toFixed(2)),
    transcodeGpu: Number(pt.transcodeGpu.toFixed(2)),
    healthCpu: Number(pt.healthCpu.toFixed(2)),
    healthGpu: Number(pt.healthGpu.toFixed(2)),
  }));
  const verdictSeries = (data?.workerVerdicts ?? []).map((v) => ({
    label: formatAxisTime(v.time, range),
    transcodeOk: v.transcodeSucceeded,
    transcodeErr: v.transcodeFailed,
    healthOk: v.healthSucceeded,
    healthErr: v.healthFailed,
    cancelled: v.transcodeCancelled + v.healthCancelled,
  }));

  return (
    <Panel>
      <PanelHeader
        title={title}
        subtitle={`Worker pool concurrency & job verdicts (${range})`}
        icon={<BarChart3 className="h-4 w-4 text-emerald-400" />}
        action={
          <div className="flex items-center gap-1.5">
            <Select
              aria-label="Worker history window"
              className="!w-24"
              value={range}
              onChange={(e) => setRange(e.target.value as ResourceWindow)}
            >
              {RESOURCE_WINDOWS.map((w) => (
                <option key={w} value={w}>
                  {w}
                </option>
              ))}
            </Select>
            <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh worker history">
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
          </div>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : (
        <div className="p-4 grid grid-cols-1 lg:grid-cols-2 gap-4">
          <div>
            <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-2">
              Active Worker Pools
            </div>
            <div className="h-52">
              {workerSeries.length === 0 ? (
                <div className="h-full flex items-center justify-center text-xs text-slate-500">
                  No worker concurrency samples in this window yet.
                </div>
              ) : (
                <ResponsiveContainer width="100%" height="100%">
                  <AreaChart data={workerSeries} margin={{ top: 6, right: 8, left: -14, bottom: 4 }}>
                    <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
                    <XAxis dataKey="label" stroke="var(--color-slate-400)" fontSize={11} />
                    <YAxis stroke="var(--color-slate-400)" fontSize={11} />
                    <Tooltip
                      contentStyle={{
                        backgroundColor: 'var(--color-panel)',
                        border: '1px solid var(--color-slate-700)',
                        fontSize: '12px',
                      }}
                    />
                    <Legend wrapperStyle={{ fontSize: '11px' }} />
                    <Area type="monotone" stackId="w" dataKey="transcodeGpu" name="Transcode GPU" stroke="#22d3ee" fill="#22d3ee" fillOpacity={0.3} />
                    <Area type="monotone" stackId="w" dataKey="transcodeCpu" name="Transcode CPU" stroke="#a78bfa" fill="#a78bfa" fillOpacity={0.3} />
                    <Area type="monotone" stackId="w" dataKey="healthCpu" name="Health CPU" stroke="#34d399" fill="#34d399" fillOpacity={0.3} />
                    <Area type="monotone" stackId="w" dataKey="healthGpu" name="Health GPU" stroke="#fbbf24" fill="#fbbf24" fillOpacity={0.3} />
                  </AreaChart>
                </ResponsiveContainer>
              )}
            </div>
          </div>

          <div>
            <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-2">
              Worker Verdict Trends
            </div>
            <div className="h-52">
              {verdictSeries.length === 0 ? (
                <div className="h-full flex items-center justify-center text-xs text-slate-500">
                  No finished job verdicts recorded in this window.
                </div>
              ) : (
                <ResponsiveContainer width="100%" height="100%">
                  <BarChart data={verdictSeries} margin={{ top: 6, right: 8, left: -14, bottom: 4 }}>
                    <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
                    <XAxis dataKey="label" stroke="var(--color-slate-400)" fontSize={11} />
                    <YAxis stroke="var(--color-slate-400)" fontSize={11} />
                    <Tooltip
                      contentStyle={{
                        backgroundColor: 'var(--color-panel)',
                        border: '1px solid var(--color-slate-700)',
                        fontSize: '12px',
                      }}
                    />
                    <Legend wrapperStyle={{ fontSize: '11px' }} />
                    <Bar stackId="v" dataKey="transcodeOk" name="Transcode OK" fill="#34d399" />
                    <Bar stackId="v" dataKey="healthOk" name="Health OK" fill="#22d3ee" />
                    <Bar stackId="v" dataKey="transcodeErr" name="Transcode Err" fill="#fb7185" />
                    <Bar stackId="v" dataKey="healthErr" name="Health Err" fill="#f97316" />
                    <Bar stackId="v" dataKey="cancelled" name="Cancelled" fill="#94a3b8" />
                  </BarChart>
                </ResponsiveContainer>
              )}
            </div>
          </div>
        </div>
      )}
    </Panel>
  );
}

export function TargetCodecProgressWidget({
  title = 'Target Codec Conversion Progress',
  libraryId,
  initialCodec = 'hevc',
  refetchInterval,
}: {
  title?: string;
  libraryId?: string;
  initialCodec?: string;
  refetchInterval?: number | false;
}) {
  const [codec, setCodec] = useState(initialCodec);
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['stats-inventory', libraryId ?? '', codec],
    queryFn: () => helmApi.getDashboardInventory({ libraryId: libraryId || undefined, targetCodec: codec }),
    refetchInterval: refetchInterval ?? 30_000,
  });
  const tc = data?.targetCodec;
  return (
    <Panel>
      <PanelHeader
        title={title}
        subtitle="Percentage of indexed video already encoded in target codec"
        icon={<Target className="h-4 w-4 text-emerald-400" />}
        action={
          <div className="flex items-center gap-1.5">
            <Select
              aria-label="Target video codec"
              className="!w-28"
              value={codec}
              onChange={(e) => setCodec(e.target.value)}
            >
              <option value="hevc">HEVC / H.265</option>
              <option value="av1">AV1</option>
              <option value="h264">H.264 / AVC</option>
              <option value="vp9">VP9</option>
            </Select>
            <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh target codec progress">
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
          </div>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : (
        <div className="p-4 space-y-3">
          <div className="flex items-baseline justify-between">
            <span className="text-2xl font-bold font-mono text-emerald-300 tabular-nums">
              {(tc?.pct ?? 0).toFixed(1)}%
            </span>
            <span className="text-xs text-slate-400 font-mono tabular-nums">
              {tc?.matched ?? 0} / {tc?.totalVideo ?? 0} video files ({tc?.remaining ?? 0} remaining)
            </span>
          </div>
          <div className="h-3 w-full rounded-full bg-slate-800 overflow-hidden">
            <div
              className="h-full rounded-full bg-gradient-to-r from-cyan-500 to-emerald-400 transition-all"
              style={{ width: `${Math.min(100, Math.max(0, tc?.pct ?? 0))}%` }}
            />
          </div>
          <div className="flex flex-wrap gap-3 text-[11px] text-slate-400">
            <span>Lifetime transcodes: <strong className="text-slate-200">{data?.lifetime.transcodes ?? 0}</strong></span>
            <span>Lifetime health checks: <strong className="text-slate-200">{data?.lifetime.healthChecks ?? 0}</strong></span>
            <span>Held items: <strong className="text-slate-200">{data?.held ?? 0}</strong></span>
          </div>
        </div>
      )}
    </Panel>
  );
}

export function LibraryEtaWidget({
  title = 'Library Queue ETAs',
  libraryId,
  refetchInterval,
}: {
  title?: string;
  libraryId?: string;
  refetchInterval?: number | false;
}) {
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['stats-inventory', libraryId ?? '', 'hevc'],
    queryFn: () => helmApi.getDashboardInventory({ libraryId: libraryId || undefined, targetCodec: 'hevc' }),
    refetchInterval: refetchInterval ?? 30_000,
  });
  const rows = data?.libraryEtas ?? [];

  return (
    <Panel>
      <PanelHeader
        title={title}
        subtitle={
          data?.overallEtaSecs != null
            ? `Overall queue ETA ~ ${formatDurationCompact(data.overallEtaSecs)}`
            : 'Backlog completion estimate based on 7-day throughput'
        }
        icon={<Clock className="h-4 w-4 text-cyan-400" />}
        action={
          <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh library ETAs">
            <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
          </Button>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : rows.length === 0 ? (
        <div className="p-6 text-center text-xs text-slate-500">No libraries configured yet.</div>
      ) : (
        <div className="overflow-x-auto p-3">
          <table className="w-full text-xs tabular-nums">
            <thead className="text-slate-400 border-b border-slate-800">
              <tr>
                <th className="text-left py-1.5 pr-3">Library</th>
                <th className="text-right py-1.5 px-2">Queued</th>
                <th className="text-right py-1.5 px-2">Staged</th>
                <th className="text-right py-1.5 px-2">Rate (7d)</th>
                <th className="text-right py-1.5 pl-2">ETA</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-800/60">
              {rows.map((r) => (
                <tr key={r.libraryId}>
                  <td className="py-2 pr-3 font-medium text-slate-100">{r.libraryName}</td>
                  <td className="py-2 px-2 text-right font-mono text-slate-300">
                    {r.queuedTranscode + r.processing}
                  </td>
                  <td className="py-2 px-2 text-right font-mono text-amber-300">{r.staged}</td>
                  <td className="py-2 px-2 text-right font-mono text-slate-400">
                    {r.jobsPerHour > 0 ? `${r.jobsPerHour.toFixed(2)}/h` : '—'}
                  </td>
                  <td className="py-2 pl-2 text-right">
                    {r.status === 'idle' ? (
                      <Badge variant="emerald">Idle</Badge>
                    ) : r.estimatedRemainingSecs != null ? (
                      <span className="font-mono text-cyan-300">
                        {formatDurationCompact(r.estimatedRemainingSecs)}
                      </span>
                    ) : (
                      <Badge variant="neutral">Estimating</Badge>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

export function NodeLibraryMatrixWidget({
  title = 'Node × Library Matrix',
  libraryId,
  hiddenNodes = [],
  refetchInterval,
}: {
  title?: string;
  libraryId?: string;
  hiddenNodes?: string[];
  refetchInterval?: number | false;
}) {
  const [showHidden, setShowHidden] = useState(false);
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['stats-inventory', libraryId ?? '', 'hevc'],
    queryFn: () => helmApi.getDashboardInventory({ libraryId: libraryId || undefined, targetCodec: 'hevc' }),
    refetchInterval: refetchInterval ?? 30_000,
  });
  const hiddenSet = new Set(hiddenNodes);
  const allRows = data?.nodeLibraryMatrix ?? [];
  const rows = showHidden ? allRows : allRows.filter((r) => !hiddenSet.has(r.nodeId));
  const hiddenCount = allRows.length - allRows.filter((r) => !hiddenSet.has(r.nodeId)).length;

  return (
    <Panel>
      <PanelHeader
        title={title}
        subtitle="Jobs, failures, processed bytes and estimated savings per worker node and library"
        icon={<Grid className="h-4 w-4 text-violet-400" />}
        action={
          <div className="flex items-center gap-1.5">
            {hiddenCount > 0 && (
              <Button variant="ghost" size="xs" onClick={() => setShowHidden((v) => !v)}>
                {showHidden ? 'Hide muted nodes' : `Show ${hiddenCount} hidden`}
              </Button>
            )}
            <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh matrix">
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
          </div>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : rows.length === 0 ? (
        <div className="p-6 text-center text-xs text-slate-500">
          No completed node/library job pairs recorded yet.
        </div>
      ) : (
        <div className="overflow-x-auto p-3">
          <table className="w-full text-xs tabular-nums">
            <thead className="text-slate-400 border-b border-slate-800">
              <tr>
                <th className="text-left py-1.5 pr-3">Node</th>
                <th className="text-left py-1.5 px-2">Library</th>
                <th className="text-right py-1.5 px-2">Jobs</th>
                <th className="text-right py-1.5 px-2">Succeeded</th>
                <th className="text-right py-1.5 px-2">Failed</th>
                <th className="text-right py-1.5 px-2">Failure %</th>
                <th className="text-right py-1.5 px-2">Input</th>
                <th className="text-right py-1.5 pl-2">Est. Saved</th>
              </tr>
            </thead>
            <tbody className="divide-y divide-slate-800/60">
              {rows.map((r) => (
                <tr key={`${r.nodeId}:${r.libraryId}`} className="hover:bg-slate-800/30">
                  <td className="py-2 pr-3 font-medium text-cyan-200" title={r.nodeId}>
                    {r.nodeName}
                  </td>
                  <td className="py-2 px-2 text-slate-200">{r.libraryName}</td>
                  <td className="py-2 px-2 text-right font-mono">{r.jobs}</td>
                  <td className="py-2 px-2 text-right font-mono text-emerald-300">{r.succeeded}</td>
                  <td className="py-2 px-2 text-right font-mono text-rose-300">{r.failed}</td>
                  <td className="py-2 px-2 text-right font-mono">
                    {r.failurePct != null ? (
                      <Badge variant={r.failurePct >= 25 ? 'rose' : 'neutral'}>
                        {r.failurePct.toFixed(1)}%
                      </Badge>
                    ) : (
                      '—'
                    )}
                  </td>
                  <td className="py-2 px-2 text-right font-mono text-slate-300">
                    {formatBytes(r.inputBytes)}
                  </td>
                  <td className="py-2 pl-2 text-right font-mono text-emerald-300">
                    {formatBytes(r.savedBytes)}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Panel>
  );
}

export function RecentFailuresWidget({
  title = 'Recent Failures & Cancellations',
  libraryId,
  onOpenJobLog,
  refetchInterval,
}: {
  title?: string;
  libraryId?: string;
  onOpenJobLog?: (job: Job) => void;
  refetchInterval?: number | false;
}) {
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['stats-inventory', libraryId ?? '', 'hevc'],
    queryFn: () => helmApi.getDashboardInventory({ libraryId: libraryId || undefined, targetCodec: 'hevc' }),
    refetchInterval: refetchInterval ?? 15_000,
  });
  const failures = data?.recentFailures ?? [];

  const openReport = async (id: string) => {
    if (!onOpenJobLog) {
      window.location.hash = `job/${encodeURIComponent(id)}`;
      return;
    }
    try {
      const fullJob = await helmApi.getJob(id);
      onOpenJobLog(fullJob);
    } catch {
      window.location.hash = `job/${encodeURIComponent(id)}`;
    }
  };

  return (
    <Panel>
      <PanelHeader
        title={title}
        subtitle="Click any failed or cancelled job to jump straight to its full report"
        icon={<AlertTriangle className="h-4 w-4 text-rose-400" />}
        action={
          <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh failures">
            <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
          </Button>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : failures.length === 0 ? (
        <div className="p-6 text-center text-xs text-slate-500">
          No recent failed or cancelled jobs.
        </div>
      ) : (
        <div className="divide-y divide-slate-800/60 max-h-80 overflow-y-auto">
          {failures.map((f) => (
            <button
              key={f.id}
              type="button"
              onClick={() => void openReport(f.id)}
              className="w-full flex items-center justify-between gap-3 px-4 py-2.5 text-left hover:bg-slate-800/40 transition-colors cursor-pointer"
            >
              <div className="min-w-0">
                <div className="truncate text-xs font-medium text-slate-100">{f.fileName}</div>
                <div className="text-[11px] font-mono text-slate-400 truncate">
                  {f.libraryName} · {f.nodeName} ({f.workerSlot}) · {f.engine}
                </div>
                {f.errorSummary && (
                  <div className="text-[11px] text-rose-300 truncate">{f.errorSummary}</div>
                )}
              </div>
              <div className="flex items-center gap-1.5 shrink-0">
                <Badge variant={f.status === 'cancelled' ? 'amber' : 'rose'}>{f.status}</Badge>
                <Terminal className="h-3.5 w-3.5 text-slate-400" />
              </div>
            </button>
          ))}
        </div>
      )}
    </Panel>
  );
}

export function InventoryDistributionsWidget({
  title = 'Inventory & Stream Distributions',
  libraryId,
  refetchInterval,
}: {
  title?: string;
  libraryId?: string;
  refetchInterval?: number | false;
}) {
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['stats-inventory', libraryId ?? '', 'hevc'],
    queryFn: () => helmApi.getDashboardInventory({ libraryId: libraryId || undefined, targetCodec: 'hevc' }),
    refetchInterval: refetchInterval ?? 30_000,
  });

  const renderBarChart = (label: string, items: Array<{ name: string | number; count: number }>) => (
    <div className="rounded-xl border border-slate-800 bg-inset p-3">
      <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-2">
        {label}
      </div>
      {items.length === 0 ? (
        <div className="h-36 flex items-center justify-center text-xs text-slate-500">No data</div>
      ) : (
        <div className="h-40">
          <ResponsiveContainer width="100%" height="100%">
            <BarChart data={items.slice(0, 8)} margin={{ top: 4, right: 8, left: -16, bottom: 4 }}>
              <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
              <XAxis dataKey="name" stroke="var(--color-slate-400)" fontSize={10} />
              <YAxis stroke="var(--color-slate-400)" fontSize={10} />
              <Tooltip
                contentStyle={{
                  backgroundColor: 'var(--color-panel)',
                  border: '1px solid var(--color-slate-700)',
                  fontSize: '12px',
                }}
              />
              <Bar dataKey="count" radius={[4, 4, 0, 0]}>
                {items.slice(0, 8).map((_, idx) => (
                  <Cell key={idx} fill={COLORS[idx % COLORS.length]} />
                ))}
              </Bar>
            </BarChart>
          </ResponsiveContainer>
        </div>
      )}
    </div>
  );

  return (
    <Panel>
      <PanelHeader
        title={title}
        subtitle={
          data
            ? `${data.files.toLocaleString()} files · ${data.probed.toLocaleString()} probed · ${data.streams.toLocaleString()} streams`
            : 'Codecs, resolutions, containers, statuses & streams'
        }
        icon={<BarChart3 className="h-4 w-4 text-cyan-400" />}
        action={
          <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh distributions">
            <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
          </Button>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : !data ? (
        <div className="p-6 text-center text-xs text-slate-500">Loading inventory statistics…</div>
      ) : (
        <div className="p-4 space-y-4">
          <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5 text-xs">
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400">Duration (Avg / Max / Total)</div>
              <div className="mt-1 font-mono text-slate-100">
                {formatDurationCompact(data.duration.average)} · {formatDurationCompact(data.duration.maximum)} ·{' '}
                {formatDurationCompact(data.duration.total)}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400">Bitrate (Avg / Max)</div>
              <div className="mt-1 font-mono text-slate-100">
                {data.bitrate.average != null ? `${(data.bitrate.average / 1_000_000).toFixed(2)} Mbps` : '—'} ·{' '}
                {data.bitrate.maximum != null ? `${(data.bitrate.maximum / 1_000_000).toFixed(2)} Mbps` : '—'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400">Frames (Avg / Total)</div>
              <div className="mt-1 font-mono text-slate-100">
                {data.frames.average != null ? Math.round(data.frames.average).toLocaleString() : '—'} ·{' '}
                {data.frames.total != null ? Math.round(data.frames.total).toLocaleString() : '—'}
              </div>
            </div>
          </div>

          <div className="grid grid-cols-1 md:grid-cols-2 xl:grid-cols-3 gap-3">
            {renderBarChart('Video Codecs', data.codecs)}
            {renderBarChart('Resolutions', data.resolutions)}
            {renderBarChart('Containers', data.containers)}
            {renderBarChart('Transcode Status', data.transcode)}
            {renderBarChart('Health Status', data.health)}
            {renderBarChart('Audio Codecs', data.audio)}
          </div>

          {(data.languages.length > 0 || data.failuresByMedia.length > 0) && (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3 text-xs">
              <div className="rounded-xl border border-slate-800 bg-inset p-3">
                <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-2">
                  Top Stream Languages
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {data.languages.slice(0, 16).map((l) => (
                    <Badge key={String(l.name)} variant="neutral">
                      {l.name}: {l.count}
                    </Badge>
                  ))}
                  {data.languages.length === 0 && <span className="text-slate-500">No stream language tags detected</span>}
                </div>
              </div>
              <div className="rounded-xl border border-slate-800 bg-inset p-3">
                <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-2">
                  Failures by Media Attributes
                </div>
                {data.failuresByMedia.length === 0 ? (
                  <span className="text-slate-500">No failed jobs attributed to media profiles.</span>
                ) : (
                  <div className="space-y-1">
                    {data.failuresByMedia.slice(0, 6).map((f, idx) => (
                      <div key={idx} className="flex items-center justify-between font-mono text-[11px]">
                        <span className="text-slate-300">
                          {f.codec} · {f.container} · {f.resolution}
                        </span>
                        <Badge variant="rose">{f.count}</Badge>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            </div>
          )}
        </div>
      )}
    </Panel>
  );
}

export function AnnualSummaryWidget({
  title = 'Annual Recap',
  initialYear,
}: {
  title?: string;
  initialYear?: number;
}) {
  const currentYear = new Date().getUTCFullYear();
  const [year, setYear] = useState(initialYear ?? currentYear);
  const { data, error, isFetching, refetch } = useQuery({
    queryKey: ['stats-annual', year],
    queryFn: () => helmApi.getAnnualSummary(year),
  });

  const successRate =
    data && data.succeeded + data.failed > 0
      ? ((data.succeeded * 100) / (data.succeeded + data.failed)).toFixed(1) + '%'
      : '—';

  return (
    <Panel>
      <PanelHeader
        title={`${title} · ${year}`}
        subtitle="Calendar-year processing totals, busiest periods, storage impact & top contributors"
        icon={<Calendar className="h-4 w-4 text-amber-400" />}
        action={
          <div className="flex items-center gap-1">
            <Button
              variant="ghost"
              size="xs"
              aria-label="Previous year"
              onClick={() => setYear((y) => Math.max(2000, y - 1))}
            >
              <ChevronLeft className="h-3.5 w-3.5" />
            </Button>
            <span className="px-2 font-mono text-xs text-slate-200">{year}</span>
            <Button
              variant="ghost"
              size="xs"
              aria-label="Next year"
              disabled={year >= currentYear}
              onClick={() => setYear((y) => Math.min(currentYear, y + 1))}
            >
              <ChevronRight className="h-3.5 w-3.5" />
            </Button>
            <Button variant="ghost" size="xs" onClick={() => void refetch()} aria-label="Refresh annual summary">
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
          </div>
        }
      />
      {error ? (
        <WidgetQueryError message={error.message} onRetry={() => void refetch()} />
      ) : !data || data.jobs === 0 ? (
        <EmptyState
          icon={<Calendar className="h-5 w-5" />}
          title={`No finished jobs recorded in ${year}`}
          description="Use the year controls above to inspect another calendar year."
        />
      ) : (
        <div className="p-4 space-y-4">
          <div className="grid grid-cols-2 lg:grid-cols-4 gap-3">
            <StatCard
              label="Total Jobs"
              value={data.jobs.toLocaleString()}
              sub={`${data.transcodes} transcodes · ${data.checks} health checks`}
              accent="cyan"
            />
            <StatCard
              label="Success Rate"
              value={successRate}
              sub={`${data.succeeded} ok · ${data.failed} failed · ${data.cancelled} cancelled`}
              accent="emerald"
            />
            <StatCard
              label="Net Storage Impact"
              value={formatBytes(data.netBytes)}
              sub={
                data.biggestSaving != null
                  ? `Best saving: ${formatBytes(data.biggestSaving)}`
                  : 'Committed storage ledger'
              }
              accent={data.netBytes >= 0 ? 'emerald' : 'amber'}
            />
            <StatCard
              label="Processing Time"
              value={formatDurationCompact(data.totalSecs)}
              sub={
                data.longestSecs != null
                  ? `Longest job: ${formatDurationCompact(data.longestSecs)}`
                  : undefined
              }
              accent="violet"
            />
          </div>

          <div className="flex flex-wrap gap-4 text-xs text-slate-400">
            <span>Active days: <strong className="text-slate-100">{data.activeDays}</strong></span>
            <span>Busiest day: <strong className="text-slate-100 font-mono">{data.busiestDay ?? '—'}</strong></span>
            <span>Busiest month: <strong className="text-slate-100 font-mono">{data.busiestMonth ?? '—'}</strong></span>
            {data.biggestGrowth != null && (
              <span>Largest growth: <strong className="text-amber-300 font-mono">+{formatBytes(data.biggestGrowth)}</strong></span>
            )}
          </div>

          <div className="grid grid-cols-1 md:grid-cols-2 gap-3 text-xs">
            <div className="rounded-xl border border-slate-800 bg-inset p-3">
              <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-2">
                Leading Worker Nodes
              </div>
              <div className="space-y-1.5">
                {data.nodes.slice(0, 5).map((n) => (
                  <div key={n.id} className="flex items-center justify-between">
                    <span className="text-cyan-200 font-medium truncate">{n.name}</span>
                    <span className="font-mono text-slate-300">
                      {n.count} jobs{n.savedBytes ? ` · ${formatBytes(n.savedBytes)}` : ''}
                    </span>
                  </div>
                ))}
              </div>
            </div>
            <div className="rounded-xl border border-slate-800 bg-inset p-3">
              <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400 mb-2">
                Top Libraries
              </div>
              <div className="space-y-1.5">
                {data.libraries.slice(0, 5).map((l) => (
                  <div key={l.id} className="flex items-center justify-between">
                    <span className="text-slate-100 font-medium truncate">{l.name}</span>
                    <span className="font-mono text-slate-300">
                      {l.count} jobs{l.savedBytes ? ` · ${formatBytes(l.savedBytes)}` : ''}
                    </span>
                  </div>
                ))}
              </div>
            </div>
          </div>
        </div>
      )}
    </Panel>
  );
}
