import React, { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Cpu,
  HardDrive,
  Minus,
  Pause,
  Play,
  Plus,
  RefreshCw,
  RotateCw,
  Server,
  Terminal,
  UploadCloud,
} from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import {
  Badge,
  Button,
  EmptyState,
  Input,
  Panel,
  PanelHeader,
  Select,
  Switch,
} from '../components/ui';
import { useToast } from '../components/Toast';
import { formatUptime } from '../lib/format';
import type { TdarrNode } from '../types/tdarr';

export function NodesPage() {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [selectedLogNode, setSelectedLogNode] = useState<string | null>(null);

  const { data: nodesMap } = useQuery({
    queryKey: ['nodes'],
    queryFn: tdarrApi.getNodes,
    refetchInterval: 2000,
  });

  const { data: libraries } = useQuery({
    queryKey: ['libraries'],
    queryFn: tdarrApi.getLibraries,
  });

  const { data: nodeLog, refetch: refetchLog, isFetching: logFetching } = useQuery({
    queryKey: ['node-log', selectedLogNode],
    queryFn: () => tdarrApi.getNodeLog(selectedLogNode!),
    enabled: !!selectedLogNode,
  });

  const nodes = Object.values(nodesMap || {});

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
    onError: (e) => notify('error', 'Failed to alter worker limit', String(e)),
  });

  const updateNode = useMutation({
    mutationFn: ({ nodeID, updates }: { nodeID: string; updates: Record<string, unknown> }) =>
      tdarrApi.updateNode(nodeID, updates),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('success', 'Node updated');
    },
    onError: (e) => notify('error', 'Node update failed', String(e)),
  });

  const syncPlugins = useMutation({
    mutationFn: tdarrApi.syncPluginsToNodes,
    onSuccess: () => notify('success', 'Plugin sync broadcast to all nodes'),
    onError: (e) => notify('error', 'Sync failed', String(e)),
  });

  const restartNode = useMutation({
    mutationFn: (nodeID: string) => tdarrApi.restartNode(nodeID),
    onSuccess: () => notify('warn', 'Node restart requested'),
    onError: (e) => notify('error', 'Node restart failed', String(e)),
  });

  if (nodes.length === 0) {
    return (
      <Panel>
        <EmptyState
          icon={<Server className="h-6 w-6" />}
          title="No Tdarr Nodes connected"
          description="Once a node registers with the server on port 8266, it will appear here with live telemetry and worker controls."
        />
      </Panel>
    );
  }

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h1 className="text-base font-semibold text-slate-100">Connected Nodes</h1>
          <p className="text-xs text-slate-400">
            Worker limits, process priority, GPU/library routing, and live node logs
          </p>
        </div>
        <Button variant="secondary" onClick={() => syncPlugins.mutate()}>
          <UploadCloud className="h-3.5 w-3.5 text-cyan-400" /> Sync Plugins to All Nodes
        </Button>
      </div>

      <div className="space-y-4">
        {nodes.map((node: TdarrNode) => {
          const cpu = Number(node.resStats?.os?.cpuPerc || 0);
          const memUsed = Number(node.resStats?.os?.memUsedGB || 0);
          const memTotal = Number(node.resStats?.os?.memTotalGB || 0);
          const memPct = memTotal > 0 ? Math.min(100, (memUsed / memTotal) * 100) : 0;
          const activeCount = Object.values(node.workers || {}).filter((w) => !w.idle).length;

          const limitDefs: Array<{
            key: 'transcodecpu' | 'transcodegpu' | 'healthcheckcpu' | 'healthcheckgpu';
            label: string;
            accent: string;
          }> = [
            { key: 'transcodecpu', label: 'Transcode CPU', accent: 'text-cyan-300' },
            { key: 'transcodegpu', label: 'Transcode GPU', accent: 'text-violet-300' },
            { key: 'healthcheckcpu', label: 'Health Check CPU', accent: 'text-emerald-300' },
            { key: 'healthcheckgpu', label: 'Health Check GPU', accent: 'text-teal-300' },
          ];

          return (
            <Panel key={node._id}>
              <PanelHeader
                icon={<Server className="h-4 w-4 text-emerald-400" />}
                title={
                  <div className="flex items-center gap-2">
                    <span>{node.nodeName}</span>
                    <Badge variant={node.nodePaused ? 'amber' : 'emerald'}>
                      {node.nodePaused ? 'Paused' : 'Active'}
                    </Badge>
                    <Badge variant="neutral">{node.nodeEngine || 'node'}</Badge>
                    {activeCount > 0 && <Badge variant="cyan">{activeCount} running</Badge>}
                  </div>
                }
                subtitle={`ID: ${node._id} · ${node.config?.platform_arch_isdocker || 'linux'} · ${node.remoteAddress || 'local'} · Uptime ${formatUptime(node.resStats?.process?.uptime)}`}
                action={
                  <div className="flex items-center gap-1.5">
                    <Button
                      size="xs"
                      variant={selectedLogNode === node._id ? 'primary' : 'secondary'}
                      onClick={() =>
                        setSelectedLogNode((cur) => (cur === node._id ? null : node._id))
                      }
                    >
                      <Terminal className="h-3.5 w-3.5" /> Logs
                    </Button>
                    <Button
                      size="xs"
                      variant={node.nodePaused ? 'emerald' : 'secondary'}
                      onClick={() =>
                        updateNode.mutate({
                          nodeID: node._id,
                          updates: { nodePaused: !node.nodePaused },
                        })
                      }
                    >
                      {node.nodePaused ? (
                        <>
                          <Play className="h-3.5 w-3.5" /> Resume
                        </>
                      ) : (
                        <>
                          <Pause className="h-3.5 w-3.5" /> Pause
                        </>
                      )}
                    </Button>
                    <Button
                      size="xs"
                      variant="danger"
                      onClick={() => {
                        if (confirm(`Restart Tdarr Node "${node.nodeName}"?`)) {
                          restartNode.mutate(node._id);
                        }
                      }}
                    >
                      <RotateCw className="h-3.5 w-3.5" /> Restart
                    </Button>
                  </div>
                }
              />

              <div className="grid grid-cols-1 gap-4 p-4 lg:grid-cols-12">
                {/* Telemetry + Worker Limits */}
                <div className="lg:col-span-5 space-y-3">
                  <div className="grid grid-cols-2 gap-3 rounded-xl border border-slate-800/80 bg-[#090d14] p-3">
                    <div>
                      <div className="flex items-center justify-between text-xs mb-1">
                        <span className="text-slate-400 flex items-center gap-1">
                          <Cpu className="h-3.5 w-3.5 text-cyan-400" /> Host CPU
                        </span>
                        <span className="font-mono font-semibold text-slate-100 tabular-nums">
                          {cpu.toFixed(1)}%
                        </span>
                      </div>
                      <div className="h-2 rounded-full bg-slate-800 overflow-hidden">
                        <div
                          className="h-full rounded-full bg-cyan-400"
                          style={{ width: `${Math.min(100, cpu)}%` }}
                        />
                      </div>
                    </div>
                    <div>
                      <div className="flex items-center justify-between text-xs mb-1">
                        <span className="text-slate-400 flex items-center gap-1">
                          <HardDrive className="h-3.5 w-3.5 text-violet-400" /> Host RAM
                        </span>
                        <span className="font-mono font-semibold text-slate-100 tabular-nums">
                          {memUsed.toFixed(1)} / {memTotal.toFixed(1)} GB
                        </span>
                      </div>
                      <div className="h-2 rounded-full bg-slate-800 overflow-hidden">
                        <div
                          className="h-full rounded-full bg-violet-400"
                          style={{ width: `${memPct}%` }}
                        />
                      </div>
                    </div>
                  </div>

                  <div className="grid grid-cols-2 gap-2">
                    {limitDefs.map((d) => {
                      const val = node.workerLimits?.[d.key] ?? 0;
                      return (
                        <div
                          key={d.key}
                          className="flex items-center justify-between rounded-xl border border-slate-800 bg-[#090d14] px-3 py-2"
                        >
                          <span className="text-xs text-slate-300">{d.label}</span>
                          <div className="flex items-center gap-1.5">
                            <button
                              disabled={val <= 0}
                              onClick={() =>
                                alterLimit.mutate({
                                  nodeID: node._id,
                                  workerType: d.key,
                                  process: 'decrease',
                                })
                              }
                              className="flex h-6 w-6 items-center justify-center rounded-md bg-slate-800 hover:bg-slate-700 disabled:opacity-35 cursor-pointer"
                            >
                              <Minus className="h-3.5 w-3.5" />
                            </button>
                            <span
                              className={`w-6 text-center font-mono text-sm font-semibold tabular-nums ${
                                val > 0 ? d.accent : 'text-slate-500'
                              }`}
                            >
                              {val}
                            </span>
                            <button
                              onClick={() =>
                                alterLimit.mutate({
                                  nodeID: node._id,
                                  workerType: d.key,
                                  process: 'increase',
                                })
                              }
                              className="flex h-6 w-6 items-center justify-center rounded-md bg-slate-800 hover:bg-slate-700 cursor-pointer"
                            >
                              <Plus className="h-3.5 w-3.5" />
                            </button>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </div>

                {/* Node Options */}
                <div className="lg:col-span-7 grid grid-cols-1 sm:grid-cols-2 gap-3 rounded-xl border border-slate-800/80 bg-[#090d14] p-3.5">
                  <div>
                    <label className="block text-[11px] font-medium text-slate-400 mb-1">
                      Process Priority
                    </label>
                    <Select
                      value={node.processPriority || 'Normal'}
                      onChange={(e) =>
                        updateNode.mutate({
                          nodeID: node._id,
                          updates: { processPriority: e.target.value },
                        })
                      }
                    >
                      <option value="High">High</option>
                      <option value="Above Normal">Above Normal</option>
                      <option value="Normal">Normal</option>
                      <option value="Below Normal">Below Normal</option>
                      <option value="Low">Low</option>
                    </Select>
                  </div>

                  <div>
                    <label className="block text-[11px] font-medium text-slate-400 mb-1">
                      Node Tags (comma-separated)
                    </label>
                    <Input
                      defaultValue={node.nodeTags || ''}
                      placeholder="gpu, fast, 4k"
                      onBlur={(e) => {
                        if (e.target.value !== (node.nodeTags || '')) {
                          updateNode.mutate({
                            nodeID: node._id,
                            updates: { nodeTags: e.target.value },
                          });
                        }
                      }}
                    />
                  </div>

                  <div className="flex items-center justify-between rounded-lg border border-slate-800/80 px-3 py-2">
                    <div>
                      <div className="text-xs font-medium text-slate-200">Allow GPU to do CPU</div>
                      <div className="text-[11px] text-slate-500">
                        Let GPU workers pick up CPU tasks
                      </div>
                    </div>
                    <Switch
                      checked={!!node.allowGpuDoCpu}
                      onChange={(v) =>
                        updateNode.mutate({
                          nodeID: node._id,
                          updates: { allowGpuDoCpu: v },
                        })
                      }
                    />
                  </div>

                  <div className="flex items-center justify-between rounded-lg border border-slate-800/80 px-3 py-2">
                    <div>
                      <div className="text-xs font-medium text-slate-200">Schedule Enabled</div>
                      <div className="text-[11px] text-slate-500">Respect node worker schedule</div>
                    </div>
                    <Switch
                      checked={!!node.scheduleEnabled}
                      onChange={(v) =>
                        updateNode.mutate({
                          nodeID: node._id,
                          updates: { scheduleEnabled: v },
                        })
                      }
                    />
                  </div>

                  {/* Library Allow/Block */}
                  {libraries && libraries.length > 0 && (
                    <div className="sm:col-span-2 pt-1">
                      <div className="text-[11px] font-medium text-slate-400 mb-1.5">
                        Allowed Libraries (click to toggle)
                      </div>
                      <div className="flex flex-wrap gap-1.5">
                        {libraries.map((lib) => {
                          const blocked = !!node.librariesToNotProcess?.[lib._id];
                          return (
                            <button
                              key={lib._id}
                              onClick={() =>
                                updateNode.mutate({
                                  nodeID: node._id,
                                  updates: {
                                    librariesToNotProcess: {
                                      ...(node.librariesToNotProcess || {}),
                                      [lib._id]: !blocked,
                                    },
                                  },
                                })
                              }
                              className={`rounded-lg border px-2.5 py-1 text-xs transition-colors cursor-pointer ${
                                blocked
                                  ? 'border-rose-500/35 bg-rose-500/10 text-rose-300 line-through'
                                  : 'border-emerald-500/35 bg-emerald-500/10 text-emerald-300'
                              }`}
                            >
                              {lib.name}
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  )}
                </div>
              </div>

              {/* Inline Node Logs */}
              {selectedLogNode === node._id && (
                <div className="border-t border-slate-800 bg-[#06080d] p-3">
                  <div className="mb-2 flex items-center justify-between">
                    <span className="text-xs font-semibold text-slate-300">
                      Node Log — {node.nodeName}
                    </span>
                    <Button size="xs" variant="secondary" onClick={() => refetchLog()}>
                      <RefreshCw className={`h-3 w-3 ${logFetching ? 'animate-spin' : ''}`} />{' '}
                      Refresh
                    </Button>
                  </div>
                  <pre className="max-h-72 overflow-auto rounded-lg border border-slate-800 bg-[#04060a] p-3 font-mono text-[11px] leading-5 text-slate-300 whitespace-pre-wrap break-all">
                    {nodeLog || 'Loading node log…'}
                  </pre>
                </div>
              )}
            </Panel>
          );
        })}
      </div>
    </div>
  );
}
