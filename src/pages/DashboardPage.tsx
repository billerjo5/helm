import React from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Cpu,
  FileCheck2,
  Film,
  HardDrive,
  Layers,
  Minus,
  Pause,
  Play,
  Plus,
  RefreshCw,
  RotateCcw,
  Server,
  Skull,
  Terminal,
  Workflow,
  XCircle,
  Zap,
} from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import { Badge, Button, EmptyState, Panel, PanelHeader, StatCard } from '../components/ui';
import { useToast } from '../components/Toast';
import type { ActiveJobReportTarget } from '../components/JobReportDrawer';
import {
  basename,
  dirname,
  formatDurationMs,
  formatGB,
  formatRelativeTime,
  formatUptime,
} from '../lib/format';
import type { NodeWorker, StagedItem, TdarrNode } from '../types/tdarr';

export type NavTab =
  | 'dashboard'
  | 'files'
  | 'flows'
  | 'automations'
  | 'libraries'
  | 'nodes'
  | 'reports'
  | 'plugins'
  | 'analytics'
  | 'settings';

export function DashboardPage({
  onNavigate,
  onOpenJobReport,
  onOpenFlow,
}: {
  onNavigate: (tab: NavTab) => void;
  onOpenJobReport: (target: ActiveJobReportTarget) => void;
  onOpenFlow: (flowId: string) => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: nodesMap } = useQuery({
    queryKey: ['nodes'],
    queryFn: tdarrApi.getNodes,
    refetchInterval: 2000,
  });

  const { data: stats } = useQuery({
    queryKey: ['statistics'],
    queryFn: tdarrApi.getStatistics,
    refetchInterval: 4000,
  });

  const { data: staged } = useQuery({
    queryKey: ['staged-preview'],
    queryFn: () => tdarrApi.getStagedFiles(0, 12),
    refetchInterval: 4000,
  });

  const { data: libraries } = useQuery({
    queryKey: ['libraries'],
    queryFn: tdarrApi.getLibraries,
    refetchInterval: 10000,
  });

  const { data: automations } = useQuery({
    queryKey: ['automations'],
    queryFn: tdarrApi.getAutomations,
    refetchInterval: 10000,
  });

  const nodes = Object.values(nodesMap || {});
  const activeWorkers: Array<{ node: TdarrNode; worker: NodeWorker }> = [];
  for (const n of nodes) {
    for (const w of Object.values(n.workers || {})) {
      if (!w.idle) activeWorkers.push({ node: n, worker: w });
    }
  }

  const alterLimit = useMutation({
    mutationFn: ({
      nodeID,
      workerType,
      process,
    }: {
      nodeID: string;
      workerType: 'healthcheckcpu' | 'healthcheckgpu' | 'transcodecpu' | 'transcodegpu';
      process: 'increase' | 'decrease';
    }) => tdarrApi.alterWorkerLimit(nodeID, workerType, process),
    onSuccess: () => qc.invalidateQueries({ queryKey: ['nodes'] }),
    onError: (e) => notify('error', 'Failed to update worker limit', String(e)),
  });

  const toggleNodePause = useMutation({
    mutationFn: ({ nodeID, paused }: { nodeID: string; paused: boolean }) =>
      tdarrApi.updateNode(nodeID, { nodePaused: paused }),
    onSuccess: (_, vars) => {
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('info', vars.paused ? 'Node paused' : 'Node resumed');
    },
    onError: (e) => notify('error', 'Failed to toggle node pause', String(e)),
  });

  const cancelItem = useMutation({
    mutationFn: ({ nodeID, workerID }: { nodeID: string; workerID: string }) =>
      tdarrApi.cancelWorkerItem(nodeID, workerID),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('warn', 'Worker item cancellation requested');
    },
    onError: (e) => notify('error', 'Failed to cancel item', String(e)),
  });

  const killWorker = useMutation({
    mutationFn: ({ nodeID, workerID }: { nodeID: string; workerID: string }) =>
      tdarrApi.killWorker(nodeID, workerID),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('warn', 'Kill signal sent to worker');
    },
    onError: (e) => notify('error', 'Failed to kill worker', String(e)),
  });

  const stagedVerdict = useMutation({
    mutationFn: ({ item, verdict }: { item: StagedItem; verdict: 'accept' | 'requeue' | 'cancel' }) =>
      tdarrApi.sendStagedVerdict(item, verdict),
    onSuccess: (_, vars) => {
      qc.invalidateQueries({ queryKey: ['staged-preview'] });
      qc.invalidateQueries({ queryKey: ['statistics'] });
      notify('success', `Staged item marked: ${vars.verdict}`);
    },
    onError: (e) => notify('error', 'Verdict failed', String(e)),
  });

  const enableLibraryProcessing = useMutation({
    mutationFn: (libId: string) =>
      tdarrApi.crudPatch('LibrarySettingsJSONDB', libId, { processLibrary: true }),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ['libraries'] });
      qc.invalidateQueries({ queryKey: ['statistics'] });
      notify('success', 'Library processing enabled');
    },
  });

  const queuedTotal = (stats?.table1Count || 0) + (stats?.table4Count || 0);
  const errorTotal = (stats?.table3Count || 0) + (stats?.table6Count || 0);
  const stagedCount = staged?.totalCount ?? 0;
  const disabledLibs = (libraries || []).filter((l) => !l.processLibrary);

  return (
    <div className="space-y-4">
      {/* KPI Strip */}
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-3 xl:grid-cols-6">
        <StatCard
          label="Active Workers"
          value={activeWorkers.length}
          sub={`${nodes.length} node${nodes.length === 1 ? '' : 's'} online`}
          accent={activeWorkers.length > 0 ? 'cyan' : 'slate'}
          icon={<Activity className="h-4 w-4" />}
          onClick={() => onNavigate('nodes')}
        />
        <StatCard
          label="Queued"
          value={queuedTotal.toLocaleString()}
          sub={`${stats?.table1Count ?? 0} transcode · ${stats?.table4Count ?? 0} health`}
          accent={queuedTotal > 0 ? 'violet' : 'slate'}
          icon={<Layers className="h-4 w-4" />}
          onClick={() => onNavigate('files')}
        />
        <StatCard
          label="Staged Review"
          value={stagedCount.toLocaleString()}
          sub={stagedCount > 0 ? 'Awaiting action or active' : 'Clear'}
          accent={stagedCount > 0 ? 'amber' : 'slate'}
          icon={<FileCheck2 className="h-4 w-4" />}
          onClick={() => onNavigate('files')}
        />
        <StatCard
          label="Errors"
          value={errorTotal.toLocaleString()}
          sub={`${stats?.table3Count ?? 0} transcode · ${stats?.table6Count ?? 0} health`}
          accent={errorTotal > 0 ? 'rose' : 'slate'}
          icon={<XCircle className="h-4 w-4" />}
          onClick={() => onNavigate('files')}
        />
        <StatCard
          label="Indexed Files"
          value={(stats?.totalFileCount ?? 0).toLocaleString()}
          sub={`${libraries?.length ?? 0} librar${libraries?.length === 1 ? 'y' : 'ies'}`}
          accent="slate"
          icon={<Film className="h-4 w-4" />}
          onClick={() => onNavigate('files')}
        />
        <StatCard
          label="Space Saved"
          value={formatGB(stats?.sizeDiff ?? 0)}
          sub={`${Math.round(stats?.totalTranscodeCount ?? 0)} transcodes done`}
          accent={(stats?.sizeDiff ?? 0) > 0 ? 'emerald' : 'slate'}
          icon={<HardDrive className="h-4 w-4" />}
          onClick={() => onNavigate('analytics')}
        />
      </div>

      {/* Warning banner if any library has Process Library disabled */}
      {disabledLibs.length > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-amber-500/30 bg-amber-500/8 px-4 py-2.5">
          <div className="flex items-center gap-2.5 text-xs text-amber-200">
            <AlertTriangle className="h-4 w-4 text-amber-400 shrink-0" />
            <span>
              <strong>Process Library</strong> is currently paused for{' '}
              {disabledLibs.map((l) => l.name).join(', ')}. Scheduled queue workers will skip these
              libraries (manual automations still run).
            </span>
          </div>
          <div className="flex items-center gap-1.5">
            {disabledLibs.map((l) => (
              <Button
                key={l._id}
                size="xs"
                variant="secondary"
                onClick={() => enableLibraryProcessing.mutate(l._id)}
              >
                <Play className="h-3 w-3 text-emerald-400" /> Enable {l.name}
              </Button>
            ))}
          </div>
        </div>
      )}

      {/* Active Workers + Nodes grid */}
      <div className="grid grid-cols-1 gap-4 xl:grid-cols-12">
        {/* Active Workers */}
        <Panel className="xl:col-span-8 flex flex-col">
          <PanelHeader
            icon={<Activity className="h-4 w-4 text-cyan-400" />}
            title={`Active Workers (${activeWorkers.length})`}
            subtitle="Live encode, flow, and health-check jobs across all nodes"
            action={
              <Button size="xs" variant="ghost" onClick={() => onNavigate('reports')}>
                All Job Reports
              </Button>
            }
          />
          <div className="p-3.5 space-y-3 flex-1">
            {activeWorkers.length === 0 ? (
              <EmptyState
                icon={<Zap className="h-5 w-5" />}
                title="No active workers right now"
                description="Increase worker limits on a node, enable library processing, or trigger an automation to start a job."
                action={
                  <div className="flex items-center gap-2">
                    <Button variant="secondary" onClick={() => onNavigate('automations')}>
                      Open Automations
                    </Button>
                    <Button variant="primary" onClick={() => onNavigate('libraries')}>
                      Manage Libraries
                    </Button>
                  </div>
                }
              />
            ) : (
              activeWorkers.map(({ node, worker }) => {
                const pct = Math.max(0, Math.min(100, Number(worker.percentage || 0)));
                const elapsed = worker.startTime ? Date.now() - worker.startTime : null;
                const isGpu = worker.workerType?.toLowerCase().includes('gpu');
                const isAuto = worker.job?.type === 'automation';
                const canOpenLog = !!(
                  worker.job?.footprintId &&
                  worker.job?.jobId &&
                  worker.job?.fileId
                );

                return (
                  <div
                    key={`${node._id}-${worker._id}`}
                    className="rounded-xl border border-slate-800 bg-[#090d14] p-3.5 transition-colors hover:border-slate-700"
                  >
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0 flex-1">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <Badge variant={isGpu ? 'violet' : 'cyan'}>{worker.workerType}</Badge>
                          {worker.isFlowWorker && <Badge variant="violet">Flow</Badge>}
                          {isAuto && <Badge variant="amber">Automation</Badge>}
                          {worker.CLIType && <Badge variant="neutral">{worker.CLIType}</Badge>}
                          <span className="text-[11px] font-mono text-slate-400">
                            {node.nodeName} · {worker._id}
                          </span>
                        </div>
                        <div
                          className="mt-1.5 truncate text-sm font-semibold text-slate-100"
                          title={worker.file}
                        >
                          {basename(worker.file)}
                        </div>
                        <div className="truncate text-[11px] font-mono text-slate-500">
                          {dirname(worker.file)}
                        </div>
                      </div>

                      <div className="flex items-center gap-1.5 shrink-0">
                        {canOpenLog && (
                          <Button
                            size="xs"
                            variant="secondary"
                            onClick={() =>
                              onOpenJobReport({
                                footprintId: worker.job!.footprintId!,
                                jobId: worker.job!.jobId!,
                                jobFileId: worker.job!.fileId!,
                                title: basename(worker.file),
                              })
                            }
                          >
                            <Terminal className="h-3.5 w-3.5 text-cyan-400" /> Live Log
                          </Button>
                        )}
                        <Button
                          size="xs"
                          variant="secondary"
                          title="Cancel current item gracefully"
                          onClick={() =>
                            cancelItem.mutate({ nodeID: node._id, workerID: worker._id })
                          }
                        >
                          <XCircle className="h-3.5 w-3.5 text-amber-400" /> Cancel
                        </Button>
                        <Button
                          size="xs"
                          variant="danger"
                          title="Force kill worker process"
                          onClick={() => {
                            if (confirm(`Force kill worker ${worker._id} on ${node.nodeName}?`)) {
                              killWorker.mutate({ nodeID: node._id, workerID: worker._id });
                            }
                          }}
                        >
                          <Skull className="h-3.5 w-3.5" />
                        </Button>
                      </div>
                    </div>

                    {/* Progress Bar */}
                    <div className="mt-3">
                      <div className="mb-1 flex items-center justify-between text-xs">
                        <span className="truncate text-slate-300">
                          {worker.status ||
                            worker.lastPluginDetails?.name ||
                            'Processing…'}
                        </span>
                        <span className="font-mono font-semibold text-cyan-300 tabular-nums ml-2">
                          {pct > 0 ? `${pct.toFixed(1)}%` : 'Running'}
                        </span>
                      </div>
                      <div className="h-2 w-full overflow-hidden rounded-full bg-slate-800/90">
                        {pct > 0 ? (
                          <div
                            className="h-full rounded-full bg-gradient-to-r from-cyan-500 to-teal-400 transition-all duration-500"
                            style={{ width: `${pct}%` }}
                          />
                        ) : (
                          <div className="h-full w-1/3 animate-pulse rounded-full bg-cyan-500/60" />
                        )}
                      </div>
                    </div>

                    {/* Telemetry strip */}
                    <div className="mt-2.5 flex flex-wrap items-center gap-x-4 gap-y-1 text-[11px] font-mono text-slate-400 tabular-nums">
                      <span>
                        FPS: <strong className="text-slate-200">{worker.fps || '—'}</strong>
                      </span>
                      <span>
                        ETA: <strong className="text-slate-200">{worker.ETA || '—'}</strong>
                      </span>
                      <span>
                        Elapsed:{' '}
                        <strong className="text-slate-200">{formatDurationMs(elapsed)}</strong>
                      </span>
                      {worker.originalfileSizeInGbytes ? (
                        <span>
                          In:{' '}
                          <strong className="text-slate-200">
                            {formatGB(worker.originalfileSizeInGbytes)}
                          </strong>
                        </span>
                      ) : null}
                      {worker.outputFileSizeInGbytes ? (
                        <span>
                          Out:{' '}
                          <strong className="text-emerald-300">
                            {formatGB(worker.outputFileSizeInGbytes)}
                          </strong>
                        </span>
                      ) : null}
                      {worker.job?.jobId && (
                        <span className="text-slate-500">job:{worker.job.jobId}</span>
                      )}
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </Panel>

        {/* Nodes & Worker Limits */}
        <Panel className="xl:col-span-4 flex flex-col">
          <PanelHeader
            icon={<Server className="h-4 w-4 text-emerald-400" />}
            title={`Nodes (${nodes.length})`}
            subtitle="Live resource telemetry & worker slots"
            action={
              <Button size="xs" variant="ghost" onClick={() => onNavigate('nodes')}>
                Configure
              </Button>
            }
          />
          <div className="p-3.5 space-y-3 flex-1">
            {nodes.length === 0 ? (
              <EmptyState
                icon={<Server className="h-5 w-5" />}
                title="No nodes connected"
                description="Start a Tdarr Node to see live telemetry and control worker limits."
              />
            ) : (
              nodes.map((node) => {
                const cpu = Number(node.resStats?.os?.cpuPerc || 0);
                const memUsed = Number(node.resStats?.os?.memUsedGB || 0);
                const memTotal = Number(node.resStats?.os?.memTotalGB || 0);
                const memPct = memTotal > 0 ? Math.min(100, (memUsed / memTotal) * 100) : 0;

                const limitRows: Array<{
                  key: 'transcodecpu' | 'transcodegpu' | 'healthcheckcpu' | 'healthcheckgpu';
                  label: string;
                  color: string;
                }> = [
                  { key: 'transcodecpu', label: 'Transcode CPU', color: 'text-cyan-300' },
                  { key: 'transcodegpu', label: 'Transcode GPU', color: 'text-violet-300' },
                  { key: 'healthcheckcpu', label: 'Health CPU', color: 'text-emerald-300' },
                  { key: 'healthcheckgpu', label: 'Health GPU', color: 'text-teal-300' },
                ];

                return (
                  <div
                    key={node._id}
                    className="rounded-xl border border-slate-800 bg-[#090d14] p-3 space-y-3"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <span
                            className={`h-2 w-2 rounded-full ${
                              node.nodePaused ? 'bg-amber-400' : 'bg-emerald-400'
                            }`}
                          />
                          <span className="truncate text-sm font-semibold text-slate-100">
                            {node.nodeName}
                          </span>
                        </div>
                        <div className="mt-0.5 text-[11px] font-mono text-slate-500">
                          {node.nodeEngine || 'node'} · up {formatUptime(node.resStats?.process?.uptime)}
                        </div>
                      </div>
                      <Button
                        size="xs"
                        variant={node.nodePaused ? 'emerald' : 'secondary'}
                        onClick={() =>
                          toggleNodePause.mutate({
                            nodeID: node._id,
                            paused: !node.nodePaused,
                          })
                        }
                      >
                        {node.nodePaused ? (
                          <>
                            <Play className="h-3 w-3" /> Resume
                          </>
                        ) : (
                          <>
                            <Pause className="h-3 w-3" /> Pause
                          </>
                        )}
                      </Button>
                    </div>

                    {/* CPU & RAM */}
                    <div className="grid grid-cols-2 gap-2.5">
                      <div>
                        <div className="flex justify-between text-[11px] mb-1">
                          <span className="text-slate-400 flex items-center gap-1">
                            <Cpu className="h-3 w-3" /> CPU
                          </span>
                          <span className="font-mono text-slate-200 tabular-nums">
                            {cpu.toFixed(1)}%
                          </span>
                        </div>
                        <div className="h-1.5 rounded-full bg-slate-800 overflow-hidden">
                          <div
                            className={`h-full rounded-full ${
                              cpu > 85 ? 'bg-amber-400' : 'bg-cyan-400'
                            }`}
                            style={{ width: `${Math.min(100, cpu)}%` }}
                          />
                        </div>
                      </div>
                      <div>
                        <div className="flex justify-between text-[11px] mb-1">
                          <span className="text-slate-400">RAM</span>
                          <span className="font-mono text-slate-200 tabular-nums">
                            {memUsed.toFixed(1)}/{memTotal.toFixed(0)}G
                          </span>
                        </div>
                        <div className="h-1.5 rounded-full bg-slate-800 overflow-hidden">
                          <div
                            className={`h-full rounded-full ${
                              memPct > 88 ? 'bg-rose-400' : 'bg-violet-400'
                            }`}
                            style={{ width: `${memPct}%` }}
                          />
                        </div>
                      </div>
                    </div>

                    {/* Worker Limit Steppers */}
                    <div className="grid grid-cols-2 gap-1.5 pt-1">
                      {limitRows.map((row) => {
                        const val = node.workerLimits?.[row.key] ?? 0;
                        return (
                          <div
                            key={row.key}
                            className="flex items-center justify-between rounded-lg border border-slate-800/90 bg-[#0d121c] px-2 py-1.5"
                          >
                            <span className="text-[11px] text-slate-400 truncate pr-1">
                              {row.label}
                            </span>
                            <div className="flex items-center gap-1 shrink-0">
                              <button
                                onClick={() =>
                                  alterLimit.mutate({
                                    nodeID: node._id,
                                    workerType: row.key,
                                    process: 'decrease',
                                  })
                                }
                                disabled={val <= 0}
                                className="flex h-5 w-5 items-center justify-center rounded bg-slate-800 text-slate-300 hover:bg-slate-700 disabled:opacity-35 cursor-pointer"
                              >
                                <Minus className="h-3 w-3" />
                              </button>
                              <span
                                className={`w-5 text-center font-mono text-xs font-semibold tabular-nums ${
                                  val > 0 ? row.color : 'text-slate-500'
                                }`}
                              >
                                {val}
                              </span>
                              <button
                                onClick={() =>
                                  alterLimit.mutate({
                                    nodeID: node._id,
                                    workerType: row.key,
                                    process: 'increase',
                                  })
                                }
                                className="flex h-5 w-5 items-center justify-center rounded bg-slate-800 text-slate-300 hover:bg-slate-700 cursor-pointer"
                              >
                                <Plus className="h-3 w-3" />
                              </button>
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </Panel>
      </div>

      {/* Bottom Row: Staged Queue + Quick Automations */}
      <div className="grid grid-cols-1 gap-4 xl:grid-cols-12">
        {/* Staged Files */}
        <Panel className="xl:col-span-7">
          <PanelHeader
            icon={<FileCheck2 className="h-4 w-4 text-amber-400" />}
            title={`Staged Section (${stagedCount})`}
            subtitle="Files awaiting accept/requeue verdict or actively staged by flows"
            action={
              <Button size="xs" variant="ghost" onClick={() => onNavigate('files')}>
                Open Queue Browser
              </Button>
            }
          />
          <div className="divide-y divide-slate-800/70">
            {!staged?.array?.length ? (
              <div className="p-6 text-center text-xs text-slate-500">
                No staged files right now.
              </div>
            ) : (
              staged.array.map((item) => {
                const filePath = item.originalLibraryFile?.file || item._id;
                const canLog = !!(item.job?.footprintId && item.job?.jobId && item.job?.fileId);
                return (
                  <div
                    key={item._id}
                    className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 hover:bg-slate-800/25"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span className="truncate text-xs font-medium text-slate-100">
                          {basename(filePath)}
                        </span>
                        {item.workerType && <Badge variant="neutral">{item.workerType}</Badge>}
                        {item.job?.type && <Badge variant="amber">{item.job.type}</Badge>}
                      </div>
                      <div className="mt-0.5 flex items-center gap-3 text-[11px] font-mono text-slate-500">
                        <span className="truncate">{dirname(filePath)}</span>
                        {item.start && <span className="shrink-0">{formatRelativeTime(item.start)}</span>}
                      </div>
                    </div>
                    <div className="flex items-center gap-1.5 shrink-0">
                      {canLog && (
                        <Button
                          size="xs"
                          variant="ghost"
                          onClick={() =>
                            onOpenJobReport({
                              footprintId: item.job!.footprintId!,
                              jobId: item.job!.jobId!,
                              jobFileId: item.job!.fileId!,
                              title: basename(filePath),
                            })
                          }
                        >
                          <Terminal className="h-3.5 w-3.5" /> Log
                        </Button>
                      )}
                      <Button
                        size="xs"
                        variant="emerald"
                        onClick={() => stagedVerdict.mutate({ item, verdict: 'accept' })}
                      >
                        <CheckCircle2 className="h-3.5 w-3.5" /> Accept
                      </Button>
                      <Button
                        size="xs"
                        variant="secondary"
                        onClick={() => stagedVerdict.mutate({ item, verdict: 'requeue' })}
                      >
                        <RotateCcw className="h-3.5 w-3.5" /> Requeue
                      </Button>
                    </div>
                  </div>
                );
              })
            )}
          </div>
        </Panel>

        {/* Automations Quick Launch */}
        <Panel className="xl:col-span-5">
          <PanelHeader
            icon={<Workflow className="h-4 w-4 text-violet-400" />}
            title={`Automations (${automations?.length ?? 0})`}
            subtitle="On-demand and scheduled flow runs"
            action={
              <Button size="xs" variant="ghost" onClick={() => onNavigate('automations')}>
                Manage All
              </Button>
            }
          />
          <div className="divide-y divide-slate-800/70">
            {!automations?.length ? (
              <div className="p-6 text-center text-xs text-slate-500">
                No automations configured yet.
              </div>
            ) : (
              automations.slice(0, 6).map((auto) => (
                <div
                  key={auto._id}
                  className="flex items-center justify-between gap-2 px-4 py-2.5 hover:bg-slate-800/25"
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-2">
                      <span className="truncate text-xs font-medium text-slate-100">
                        {auto.name}
                      </span>
                      {auto.isRunning && <Badge variant="cyan">Running</Badge>}
                      {auto.cronEnabled && <Badge variant="emerald">Cron</Badge>}
                    </div>
                    <div className="mt-0.5 flex items-center gap-2 text-[11px] font-mono text-slate-500">
                      <button
                        onClick={() => onOpenFlow(auto.flowId)}
                        className="text-violet-400 hover:underline truncate cursor-pointer"
                      >
                        flow:{auto.flowId}
                      </button>
                      {auto.lastRunTime ? (
                        <span>· {formatRelativeTime(auto.lastRunTime)}</span>
                      ) : null}
                    </div>
                  </div>
                  <Button
                    size="xs"
                    variant="secondary"
                    onClick={async () => {
                      try {
                        await tdarrApi.runAutomation({
                          configId: auto._id,
                          executeImmediately: true,
                          bypassWorkerLimits: auto.bypassWorkerLimits ?? true,
                        });
                        notify('success', `Started automation "${auto.name}"`);
                        qc.invalidateQueries({ queryKey: ['nodes'] });
                        qc.invalidateQueries({ queryKey: ['automations'] });
                      } catch (e) {
                        notify('error', 'Failed to run automation', String(e));
                      }
                    }}
                  >
                    <Play className="h-3 w-3 text-cyan-400" /> Run
                  </Button>
                </div>
              ))
            )}
          </div>
        </Panel>
      </div>
    </div>
  );
}
