import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Cpu, HardDrive, Pause, Play, RefreshCw, Server, Sparkles } from 'lucide-react';
import { helmApi } from '../api/helm';
import { useLiveEvents } from '../hooks/useLiveEvents';
import type { NodeRecord } from '../types/helm';
import { Badge, Button, Panel, PanelHeader } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes } from '../lib/format';

export function NodesPage() {
  const qc = useQueryClient();
  const { notify } = useToast();
  const { nodeMetrics } = useLiveEvents();

  const { data: nodes = [] } = useQuery({
    queryKey: ['nodes'],
    queryFn: helmApi.listNodes,
    refetchInterval: 8000,
  });

  const adjustSlot = async (
    node: NodeRecord,
    field: 'transcodeGpu' | 'transcodeCpu' | 'healthCheck',
    delta: number,
  ) => {
    const next = {
      ...node.workerLimits,
      [field]: Math.max(0, Math.min(32, node.workerLimits[field] + delta)),
    };
    try {
      await helmApi.updateNode(node.id, { workerLimits: next });
      qc.invalidateQueries({ queryKey: ['nodes'] });
    } catch (e) {
      notify('error', 'Failed to update limits', e instanceof Error ? e.message : undefined);
    }
  };

  const handleRedetect = async (id: string) => {
    try {
      const caps = await helmApi.redetectNode(id);
      notify(
        'success',
        'Hardware re-detected',
        `${caps.hwEncoders.length} verified HW encoders`,
      );
      qc.invalidateQueries({ queryKey: ['nodes'] });
    } catch (e) {
      notify('error', 'Detection failed', e instanceof Error ? e.message : undefined);
    }
  };

  return (
    <div className="space-y-5">
      {nodes.map((node) => {
        const m = nodeMetrics[node.id] ?? node.metrics;
        const ramPct =
          m.memoryTotalBytes > 0 ? (m.memoryUsedBytes / m.memoryTotalBytes) * 100 : 0;

        return (
          <Panel key={node.id}>
            <PanelHeader
              title={
                <div className="flex items-center gap-2">
                  <span>{node.name}</span>
                  <Badge variant="emerald">{node.status}</Badge>
                  {node.isEmbedded && <Badge variant="cyan">Embedded</Badge>}
                  {node.paused && <Badge variant="amber">Paused</Badge>}
                </div>
              }
              subtitle={`${node.os}/${node.arch} · Helm v${node.version} · ${node.capabilities.cpuCores} CPU threads · ${formatBytes(node.capabilities.totalMemoryBytes)} RAM`}
              icon={<Server className="h-4 w-4 text-cyan-400" />}
              action={
                <div className="flex items-center gap-2">
                  <Button variant="secondary" size="xs" onClick={() => handleRedetect(node.id)}>
                    <RefreshCw className="h-3.5 w-3.5" /> Re-detect Hardware
                  </Button>
                  <Button
                    variant={node.paused ? 'emerald' : 'secondary'}
                    size="xs"
                    onClick={async () => {
                      await helmApi.updateNode(node.id, { paused: !node.paused });
                      qc.invalidateQueries({ queryKey: ['nodes'] });
                    }}
                  >
                    {node.paused ? (
                      <>
                        <Play className="h-3.5 w-3.5" /> Resume
                      </>
                    ) : (
                      <>
                        <Pause className="h-3.5 w-3.5" /> Pause
                      </>
                    )}
                  </Button>
                </div>
              }
            />

            <div className="p-4 space-y-5">
              {/* Live telemetry */}
              <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3">
                  <div className="flex justify-between text-xs text-slate-400">
                    <span>CPU Usage</span>
                    <span className="font-mono text-slate-100">{m.cpuUsagePct.toFixed(1)}%</span>
                  </div>
                  <div className="mt-2 h-2 rounded-full bg-slate-800 overflow-hidden">
                    <div
                      className="h-full bg-cyan-400 transition-all"
                      style={{ width: `${Math.min(100, m.cpuUsagePct)}%` }}
                    />
                  </div>
                </div>

                <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3">
                  <div className="flex justify-between text-xs text-slate-400">
                    <span>Memory</span>
                    <span className="font-mono text-slate-100">
                      {formatBytes(m.memoryUsedBytes)} / {formatBytes(m.memoryTotalBytes)}
                    </span>
                  </div>
                  <div className="mt-2 h-2 rounded-full bg-slate-800 overflow-hidden">
                    <div
                      className="h-full bg-emerald-400 transition-all"
                      style={{ width: `${Math.min(100, ramPct)}%` }}
                    />
                  </div>
                </div>

                <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3">
                  <div className="flex justify-between text-xs text-slate-400">
                    <span>GPU / VRAM</span>
                    <span className="font-mono text-slate-100">
                      {m.gpuUsagePct != null
                        ? `${m.gpuUsagePct.toFixed(0)}% · ${m.gpuVramUsedMb ?? 0}/${m.gpuVramTotalMb ?? 0} MB`
                        : 'No nvidia-smi telemetry'}
                    </span>
                  </div>
                  <div className="mt-2 h-2 rounded-full bg-slate-800 overflow-hidden">
                    <div
                      className="h-full bg-violet-400 transition-all"
                      style={{ width: `${Math.min(100, m.gpuUsagePct ?? 0)}%` }}
                    />
                  </div>
                </div>
              </div>

              {/* Worker Slot Controls */}
              <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                {(
                  [
                    ['transcodeGpu', 'GPU Transcode Slots'],
                    ['transcodeCpu', 'CPU Transcode Slots'],
                    ['healthCheck', 'Health Check Slots'],
                  ] as const
                ).map(([field, label]) => (
                  <div
                    key={field}
                    className="flex items-center justify-between rounded-xl border border-slate-800 bg-[#090d14] px-3.5 py-2.5"
                  >
                    <span className="text-xs text-slate-300">{label}</span>
                    <div className="flex items-center gap-2">
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => adjustSlot(node, field, -1)}
                      >
                        −
                      </Button>
                      <span className="w-6 text-center font-mono text-sm font-semibold text-slate-100 tabular-nums">
                        {node.workerLimits[field]}
                      </span>
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => adjustSlot(node, field, 1)}
                      >
                        +
                      </Button>
                    </div>
                  </div>
                ))}
              </div>

              {/* Detected Capabilities */}
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
                <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3.5 space-y-2">
                  <div className="flex items-center gap-2 text-xs font-semibold text-slate-200">
                    <Cpu className="h-3.5 w-3.5 text-cyan-400" />
                    Detected GPUs & Verified HW Encoders
                  </div>
                  <div className="flex flex-wrap gap-1.5">
                    {node.capabilities.gpus.length > 0 ? (
                      node.capabilities.gpus.map((g) => (
                        <Badge key={g} variant="violet">
                          {g}
                        </Badge>
                      ))
                    ) : (
                      <span className="text-xs text-slate-500">No GPUs detected</span>
                    )}
                  </div>
                  <div className="flex flex-wrap gap-1.5 pt-1">
                    {node.capabilities.hwEncoders.length > 0 ? (
                      node.capabilities.hwEncoders.map((enc) => (
                        <Badge key={enc} variant="emerald">
                          {enc}
                        </Badge>
                      ))
                    ) : (
                      <span className="text-xs text-slate-500">CPU encoders only</span>
                    )}
                  </div>
                </div>

                <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3.5 space-y-1.5 text-[11px] font-mono">
                  <div className="flex items-center gap-2 text-xs font-sans font-semibold text-slate-200 mb-1">
                    <HardDrive className="h-3.5 w-3.5 text-emerald-400" />
                    Installed Media Runners
                  </div>
                  <div className="text-slate-300 truncate">
                    FFmpeg: {node.capabilities.ffmpegVersion ?? 'not found'}
                  </div>
                  <div className="text-slate-300 truncate">
                    HandBrakeCLI: {node.capabilities.handbrakeVersion ?? 'not installed (optional)'}
                  </div>
                  <div className="text-slate-300 truncate">
                    mkvpropedit: {node.capabilities.mkvpropeditVersion ?? 'not installed (optional)'}
                  </div>
                  <div className="text-slate-300 truncate">
                    mkvmerge: {node.capabilities.mkvmergeVersion ?? 'not installed (optional)'}
                  </div>
                </div>
              </div>
            </div>
          </Panel>
        );
      })}

      {/* Phase 3 Remote Node preview */}
      <Panel>
        <div className="p-4 flex items-start gap-3">
          <Sparkles className="h-4 w-4 text-cyan-400 mt-0.5 shrink-0" />
          <div className="text-xs text-slate-300 space-y-1">
            <div className="font-semibold text-slate-100">
              Remote Linux & Windows Worker Nodes (Phase 3)
            </div>
            <p className="text-slate-400">
              In Phase 3 you'll be able to join remote Windows/Linux machines with a single binary:{' '}
              <code className="text-cyan-300 bg-slate-900 px-1.5 py-0.5 rounded">
                helm node --server http://&lt;host&gt;:8484 --token &lt;join-token&gt;
              </code>{' '}
              supporting both Mapped Storage (SMB/NFS) and zero-mount HTTP Relay mode.
            </p>
          </div>
        </div>
      </Panel>
    </div>
  );
}
