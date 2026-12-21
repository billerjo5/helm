import { DispatchPolicy, LiveWorkers, NodeSession } from '../components/WorkerManagement';
import { DispatchControls, HourlyCapacity } from '../components/DispatchControls';
import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  CheckCircle2,
  Clock,
  Copy,
  Cpu,
  FolderSync,
  HardDrive,
  KeyRound,
  Pause,
  Play,
  Plus,
  RefreshCw,
  Server,
  ShieldBan,
  Terminal,
  Trash2,
  XCircle,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { useLiveEvents } from '../hooks/useLiveEvents';
import type {
  CreateEnrollmentTokenResponse,
  Library,
  NodeRecord,
  PathMapping,
  StorageMode,
  TestPathMappingsResponse,
} from '../types/helm';
import { Badge, Button, Input, Panel, PanelHeader } from '../components/ui';
import { NodeHealthCheckConfigCard } from '../components/NodeHealthCheckConfigCard';
import {
  countActiveHours,
  defaultSchedule,
  isWithinSchedule,
  ScheduleGrid,
} from '../components/ScheduleGrid';
import { useToast } from '../components/Toast';
import { formatBytes } from '../lib/format';

type LimitField = 'maxGpuJobs' | 'minFreeVramMb' | 'relayDownloadMbps' | 'relayUploadMbps';
const LIMIT_FIELDS: [LimitField, string][] = [
  ['maxGpuJobs', 'Combined GPU slots (0 for no cap)'],
  ['minFreeVramMb', 'Minimum free VRAM (MiB)'],
  ['relayDownloadMbps', 'Download (Mbps)'],
  ['relayUploadMbps', 'Upload (Mbps)'],
];

function ResourceLimits({ node, freeVram }: { node: NodeRecord; freeVram: number | null }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [draft, setDraft] = useState<Partial<Record<LimitField, string>>>({});
  const [saving, setSaving] = useState(false);
  const relay = !node.isEmbedded && node.storageMode === 'relay';
  const fields = LIMIT_FIELDS.filter(([key]) => relay || key === 'minFreeVramMb' || key === 'maxGpuJobs');
  const changes = fields.filter(([key]) =>
    draft[key] !== undefined && Number(draft[key]) !== node.workerLimits[key],
  );
  const minimum = node.workerLimits.minFreeVramMb;
  const waiting = node.status === 'online' && minimum > 0 && (freeVram == null || freeVram < minimum);

  const save = async () => {
    setSaving(true);
    try {
      const workerLimits = Object.fromEntries(changes.map(([key]) => [key, Number(draft[key])]));
      await helmApi.updateNode(node.id, { workerLimits });
      await qc.invalidateQueries({ queryKey: ['nodes'] });
      setDraft({});
      notify('success', 'Resource limits saved', node.name);
    } catch (e) {
      notify('error', 'Failed to save limits', e instanceof Error ? e.message : undefined);
    } finally {
      setSaving(false);
    }
  };

  return (
    <form
      className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3 text-xs"
      onSubmit={(event) => {
        event.preventDefault();
        if (!saving && changes.length) void save();
      }}
    >
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="font-semibold text-slate-200">Resource limits</h3>
        {waiting && (
          <Badge variant="amber">
            New GPU jobs paused · {freeVram == null ? 'Waiting for VRAM telemetry' : `${freeVram} MiB free of ${minimum} MiB required`}
          </Badge>
        )}
      </div>
      <div className="flex flex-wrap items-end gap-3">
        {fields.map(([key, label]) => (
          <label key={key} className="block space-y-1.5 text-slate-300">
            <span className="block">{label}</span>
            <Input
              type="number"
              min={0}
              max={4294967295}
              step={1}
              required
              disabled={saving}
              value={draft[key] ?? node.workerLimits[key]}
              onChange={(event) => setDraft({ ...draft, [key]: event.target.value })}
            />
          </label>
        ))}
        <Button type="submit" variant="primary" disabled={!changes.length || saving}>
          {saving ? 'Saving…' : 'Save limits'}
        </Button>
      </div>
      <p className="text-[11px] text-slate-400">
        Set a limit to 0 to disable it. A VRAM minimum requires live readings and only affects new GPU jobs.
        {relay && ' Relay jobs share each speed limit. Upload limits require an updated agent.'}
      </p>
    </form>
  );
}

export function NodesPage() {
  const qc = useQueryClient();
  const { notify } = useToast();
  const { nodeMetrics } = useLiveEvents();

  const [tokenLabel, setTokenLabel] = useState('Windows GPU Worker');
  const [tokenMaxUses, setTokenMaxUses] = useState('1');
  const [tokenExpiresHours, setTokenExpiresHours] = useState('24');
  const [tokenStorageHint, setTokenStorageHint] = useState<StorageMode>('relay');
  const [creatingToken, setCreatingToken] = useState(false);
  const [freshToken, setFreshToken] = useState<CreateEnrollmentTokenResponse | null>(null);

  // Per-node draft path mappings & mapping test results
  const [mappingDrafts, setMappingDrafts] = useState<Record<string, PathMapping[]>>({});
  const [testingNodeId, setTestingNodeId] = useState<string | null>(null);
  const [mappingResults, setMappingResults] = useState<Record<string, TestPathMappingsResponse>>({});
  const [redetectingId, setRedetectingId] = useState<string | null>(null);
  const [openScheduleNodeId, setOpenScheduleNodeId] = useState<string | null>(null);
  const [scheduleDrafts, setScheduleDrafts] = useState<Record<string, boolean[]>>({});
  const [savingScheduleId, setSavingScheduleId] = useState<string | null>(null);

  const { data: nodes = [] } = useQuery({
    queryKey: ['nodes'],
    queryFn: helmApi.listNodes,
    refetchInterval: 8000,
  });

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: tokens = [] } = useQuery({
    queryKey: ['enrollment-tokens'],
    queryFn: helmApi.listEnrollmentTokens,
    refetchInterval: 15000,
  });

  const { data: health } = useQuery({
    queryKey: ['health'],
    queryFn: helmApi.health,
    refetchInterval: 30000,
  });
  const serverSlot = health?.serverScheduleSlot;
  const serverTimezone = health?.serverTimezone;

  const serverOrigin =
    typeof window !== 'undefined' ? window.location.origin : 'http://<helm-host>:8484';

  const copyText = async (label: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      notify('success', `Copied ${label}`);
    } catch {
      notify('error', 'Clipboard write failed');
    }
  };

  const handleSaveNodeSchedule = async (node: NodeRecord) => {
    const draft = scheduleDrafts[node.id] ?? node.schedule ?? defaultSchedule();
    setSavingScheduleId(node.id);
    try {
      await helmApi.updateNode(node.id, { schedule: draft });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      setScheduleDrafts((prev) => {
        const next = { ...prev };
        if (next[node.id] === draft) delete next[node.id];
        return next;
      });
      notify('success', `Saved active schedule for ${node.name}`);
    } catch (e) {
      notify('error', 'Failed to save node schedule', e instanceof Error ? e.message : undefined);
    } finally {
      setSavingScheduleId(null);
    }
  };

  const handleCreateToken = async () => {
    setCreatingToken(true);
    try {
      const maxUses = Number(tokenMaxUses) > 0 ? Number(tokenMaxUses) : null;
      const expiresInHours = Number(tokenExpiresHours) > 0 ? Number(tokenExpiresHours) : null;
      const res = await helmApi.createEnrollmentToken({
        label: tokenLabel.trim() || 'Remote Worker',
        maxUses,
        expiresInHours,
      });
      setFreshToken(res);
      qc.invalidateQueries({ queryKey: ['enrollment-tokens'] });
      notify('success', 'Enrollment token created', 'Copy it now — the secret is only shown once.');
    } catch (e) {
      notify('error', 'Failed to create token', e instanceof Error ? e.message : undefined);
    } finally {
      setCreatingToken(false);
    }
  };

  const adjustSlot = async (
    node: NodeRecord,
    field: 'transcodeGpu' | 'transcodeCpu' | 'healthCheck' | 'healthCheckGpu',
    delta: number,
  ) => {
    const next = {
      [field]: Math.max(0, Math.min(32, (node.workerLimits[field] ?? 0) + delta)),
    };
    try {
      await helmApi.updateNode(node.id, { workerLimits: next });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Failed to update limits', e instanceof Error ? e.message : undefined);
    }
  };

  const [tagDrafts, setTagDrafts] = useState<Record<string, string>>({});

  const handleSaveTags = async (node: NodeRecord) => {
    const raw = tagDrafts[node.id] ?? (node.tags ?? []).join(', ');
    const tags = raw
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean);
    try {
      await helmApi.updateNode(node.id, { tags });
      setTagDrafts((prev) => {
        const copy = { ...prev };
        delete copy[node.id];
        return copy;
      });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      notify('success', 'Node tags saved', tags.length ? tags.join(', ') : 'All tags cleared');
    } catch (e) {
      notify('error', 'Failed to save tags', e instanceof Error ? e.message : undefined);
    }
  };

  const adjustPriority = async (node: NodeRecord, delta: number) => {
    try {
      await helmApi.updateNode(node.id, { priority: Math.max(-50, Math.min(100, node.priority + delta)) });
      qc.invalidateQueries({ queryKey: ['nodes'] });
    } catch (e) {
      notify('error', 'Failed to update priority', e instanceof Error ? e.message : undefined);
    }
  };

  const handleRedetect = async (id: string) => {
    setRedetectingId(id);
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
    } finally {
      setRedetectingId(null);
    }
  };

  const handleStorageModeChange = async (node: NodeRecord, mode: StorageMode) => {
    try {
      await helmApi.updateNode(node.id, { storageMode: mode });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify(
        'success',
        'Storage mode updated',
        mode === 'relay'
          ? 'Node will pull/push files via HTTP Relay (no mount required).'
          : 'Node will access mapped SMB/NFS paths directly.',
      );
    } catch (e) {
      notify('error', 'Failed to update storage mode', e instanceof Error ? e.message : undefined);
    }
  };

  const getDraftMappings = (node: NodeRecord): PathMapping[] =>
    mappingDrafts[node.id] ?? node.pathMappings ?? [];

  const updateDraftMappings = (nodeId: string, next: PathMapping[]) => {
    setMappingDrafts((prev) => ({ ...prev, [nodeId]: next }));
  };

  const handleSaveMappings = async (node: NodeRecord): Promise<boolean> => {
    const clean = getDraftMappings(node)
      .map((m) => ({ serverPrefix: m.serverPrefix.trim(), nodePrefix: m.nodePrefix.trim() }))
      .filter((m) => m.serverPrefix && m.nodePrefix);
    try {
      await helmApi.updateNode(node.id, { pathMappings: clean });
      setMappingDrafts((prev) => {
        const copy = { ...prev };
        delete copy[node.id];
        return copy;
      });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('success', 'Path mappings saved');
      return true;
    } catch (e) {
      notify('error', 'Failed to save mappings', e instanceof Error ? e.message : undefined);
      return false;
    }
  };

  const handleTestMappings = async (node: NodeRecord) => {
    setTestingNodeId(node.id);
    try {
      // Save any unsaved mapping edits first; abort test if saving fails so we never test stale rows
      if (mappingDrafts[node.id]) {
        const saved = await handleSaveMappings(node);
        if (!saved) return;
      }
      const res = await helmApi.testNodeMappings(node.id);
      setMappingResults((prev) => ({ ...prev, [node.id]: res }));
      const failed = res.checks.filter((c) => !c.exists || !c.readable).length;
      if (failed === 0) {
        notify('success', 'All path mappings verified', `${res.checks.length} path(s) reachable`);
      } else {
        notify('error', `${failed} path(s) unreachable`, 'Check the diagnostic results below');
      }
    } catch (e) {
      notify('error', 'Mapping test failed', e instanceof Error ? e.message : undefined);
    } finally {
      setTestingNodeId(null);
    }
  };

  const toggleAllowedLibrary = async (node: NodeRecord, libId: string) => {
    const current = node.allowedLibraryIds ?? [];
    const next = current.includes(libId)
      ? current.filter((id) => id !== libId)
      : [...current, libId];
    try {
      await helmApi.updateNode(node.id, { allowedLibraryIds: next });
      qc.invalidateQueries({ queryKey: ['nodes'] });
    } catch (e) {
      notify('error', 'Failed to update library routing', e instanceof Error ? e.message : undefined);
    }
  };

  const clearAllowedLibraries = async (node: NodeRecord) => {
    try {
      await helmApi.updateNode(node.id, { allowedLibraryIds: [] });
      qc.invalidateQueries({ queryKey: ['nodes'] });
    } catch (e) {
      notify('error', 'Failed to update library routing', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDeleteNode = async (node: NodeRecord) => {
    if (!window.confirm(`Remove offline remote node "${node.name}"?`)) return;
    try {
      await helmApi.deleteNode(node.id);
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('success', `Removed node ${node.name}`);
    } catch (e) {
      notify('error', 'Failed to remove node', e instanceof Error ? e.message : undefined);
    }
  };

  const linuxJoinCmd = freshToken
    ? `helm node --server ${serverOrigin} --token ${freshToken.token} --storage-mode ${tokenStorageHint}`
    : '';
  const winJoinCmd = freshToken
    ? `.\\helm.exe node --server ${serverOrigin} --token ${freshToken.token} --storage-mode ${tokenStorageHint}`
    : '';

  return (
    <div className="space-y-5">
      <DispatchControls />
      <DispatchPolicy />
      <LiveWorkers />
      {/* Remote Node Enrollment Panel */}
      <Panel>
        <PanelHeader
          title="Connect Remote Worker Nodes (Linux & Windows)"
          subtitle="Issue an enrollment token and run a single standalone `helm node` binary on any remote GPU or CPU machine."
          icon={<KeyRound className="h-4 w-4 text-cyan-400" />}
        />
        <div className="p-4 space-y-4">
          <div className="grid grid-cols-1 md:grid-cols-5 gap-3 items-end">
            <div className="md:col-span-2">
              <label className="block text-[11px] text-slate-400 mb-1">Token Label</label>
              <Input
                value={tokenLabel}
                onChange={(e) => setTokenLabel(e.target.value)}
                placeholder="e.g. Gaming PC RTX 4090"
              />
            </div>
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Default Mode</label>
              <select
                value={tokenStorageHint}
                onChange={(e) => setTokenStorageHint(e.target.value as StorageMode)}
                className="w-full rounded-lg border border-slate-700 bg-slate-950 px-2.5 py-2 text-xs text-slate-100"
              >
                <option value="relay">HTTP Relay (Zero-Mount)</option>
                <option value="direct">Direct (Mapped SMB/NFS)</option>
              </select>
            </div>
            <div className="grid grid-cols-2 gap-2">
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Max Uses</label>
                <Input
                  type="number"
                  min={0}
                  value={tokenMaxUses}
                  onChange={(e) => setTokenMaxUses(e.target.value)}
                  placeholder="1 (0=∞)"
                />
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Expires (h)</label>
                <Input
                  type="number"
                  min={0}
                  value={tokenExpiresHours}
                  onChange={(e) => setTokenExpiresHours(e.target.value)}
                  placeholder="24"
                />
              </div>
            </div>
            <Button
              variant="primary"
              onClick={handleCreateToken}
              disabled={creatingToken}
              className="justify-center"
            >
              <Plus className="h-3.5 w-3.5" />
              {creatingToken ? 'Generating…' : 'Generate Join Token'}
            </Button>
          </div>

          {freshToken && (
            <div className="rounded-xl border border-cyan-500/40 bg-cyan-950/20 p-3.5 space-y-2.5">
              <div className="flex items-center justify-between gap-2">
                <div className="flex items-center gap-2 text-xs font-semibold text-cyan-300">
                  <Terminal className="h-4 w-4" />
                  New Enrollment Token: {freshToken.record.label} (shown once)
                </div>
                <Button
                  variant="ghost"
                  size="xs"
                  onClick={() => setFreshToken(null)}
                >
                  Dismiss
                </Button>
              </div>
              <div className="space-y-2 text-[11px] font-mono">
                <div className="flex items-center gap-2 rounded-lg bg-inset border border-slate-800 px-3 py-2">
                  <span className="text-slate-500 shrink-0">Linux / macOS:</span>
                  <code className="text-emerald-300 truncate flex-1">{linuxJoinCmd}</code>
                  <Button
                    variant="secondary"
                    size="xs"
                    onClick={() => copyText('Linux join command', linuxJoinCmd)}
                  >
                    <Copy className="h-3 w-3" /> Copy
                  </Button>
                </div>
                <div className="flex items-center gap-2 rounded-lg bg-inset border border-slate-800 px-3 py-2">
                  <span className="text-slate-500 shrink-0">Windows PS:</span>
                  <code className="text-cyan-300 truncate flex-1">{winJoinCmd}</code>
                  <Button
                    variant="secondary"
                    size="xs"
                    onClick={() => copyText('Windows join command', winJoinCmd)}
                  >
                    <Copy className="h-3 w-3" /> Copy
                  </Button>
                </div>
              </div>
            </div>
          )}

          {tokens.length > 0 && (
            <div className="rounded-xl border border-slate-800 bg-inset divide-y divide-slate-800/70">
              {tokens.map((t) => {
                const exhausted = t.maxUses != null && t.usedCount >= t.maxUses;
                const expired = t.expiresAt != null && new Date(t.expiresAt).getTime() < Date.now();
                const usable = !t.revoked && !exhausted && !expired;
                return (
                  <div
                    key={t.id}
                    className="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-xs"
                  >
                    <div className="flex items-center gap-2">
                      <span className="font-medium text-slate-200">{t.label}</span>
                      <Badge variant={usable ? 'emerald' : 'neutral'}>
                        {t.revoked
                          ? 'Revoked'
                          : expired
                            ? 'Expired'
                            : exhausted
                              ? 'Used'
                              : 'Active'}
                      </Badge>
                      <span className="text-[11px] text-slate-400 font-mono">
                        uses: {t.usedCount}/{t.maxUses ?? '∞'}
                      </span>
                      {t.expiresAt && (
                        <span className="text-[11px] text-slate-500">
                          expires {new Date(t.expiresAt).toLocaleString()}
                        </span>
                      )}
                    </div>
                    <div className="flex items-center gap-1.5">
                      {!t.revoked && usable && (
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={async () => {
                            await helmApi.revokeEnrollmentToken(t.id);
                            qc.invalidateQueries({ queryKey: ['enrollment-tokens'] });
                          }}
                        >
                          <ShieldBan className="h-3 w-3" /> Revoke
                        </Button>
                      )}
                      <Button
                        variant="ghost"
                        size="xs"
                        onClick={async () => {
                          await helmApi.deleteEnrollmentToken(t.id);
                          qc.invalidateQueries({ queryKey: ['enrollment-tokens'] });
                        }}
                      >
                        <Trash2 className="h-3 w-3 text-rose-400" />
                      </Button>
                    </div>
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </Panel>

      {/* Node Cards */}
      {nodes.map((node) => {
        const m = nodeMetrics[node.id] ?? node.metrics;
        const freeVram =
          m.gpuVramUsedMb != null && m.gpuVramTotalMb != null && m.gpuVramTotalMb > 0 &&
          m.gpuVramUsedMb <= m.gpuVramTotalMb ? m.gpuVramTotalMb - m.gpuVramUsedMb : null;
        const ramPct =
          m.memoryTotalBytes > 0 ? (m.memoryUsedBytes / m.memoryTotalBytes) * 100 : 0;
        const isOnline = node.status === 'online';
        const draftMappings = getDraftMappings(node);
        const mappingDirty = Boolean(mappingDrafts[node.id]);
        const mappingTest = mappingResults[node.id];

        return (
          <Panel key={node.id}>
            <PanelHeader
              title={
                <div className="flex flex-wrap items-center gap-2">
                  <span>{node.name}</span>
                  <Badge variant={isOnline ? 'emerald' : 'neutral'}>{node.status}</Badge>
                  <Badge variant={node.isEmbedded ? 'cyan' : 'violet'}>
                    {node.isEmbedded ? 'Embedded' : 'Remote'}
                  </Badge>
                  {!node.isEmbedded && (
                    <Badge variant={node.storageMode === 'relay' ? 'cyan' : 'emerald'}>
                      {node.storageMode === 'relay' ? 'HTTP Relay' : 'Mapped Storage'}
                    </Badge>
                  )}
                  {node.paused && <Badge variant="amber">Paused</Badge>}
                  {!node.paused && isOnline && !node.workerLimits.scheduleDisabled && !isWithinSchedule(node.schedule, serverSlot) && (
                    <Badge variant="amber">Scheduled Pause</Badge>
                  )}
                  {countActiveHours(node.schedule) < 168 && (
                    <Badge variant="neutral">{countActiveHours(node.schedule)}/168h</Badge>
                  )}
                  {m.activeWorkers > 0 && (
                    <Badge variant="cyan">{m.activeWorkers} active</Badge>
                  )}
                </div>
              }
              subtitle={`${node.os}/${node.arch} · Helm v${node.version} · ${node.capabilities.cpuCores} CPU threads · ${formatBytes(node.capabilities.totalMemoryBytes)} RAM · Priority ${node.priority}`}
              icon={<Server className={`h-4 w-4 ${isOnline ? 'text-cyan-400' : 'text-slate-500'}`} />}
              action={
                <div className="flex flex-wrap items-center gap-2">
                  <Button
                    variant="secondary"
                    size="xs"
                    disabled={!isOnline || redetectingId === node.id}
                    onClick={() => handleRedetect(node.id)}
                  >
                    <RefreshCw
                      className={`h-3.5 w-3.5 ${redetectingId === node.id ? 'animate-spin' : ''}`}
                    />{' '}
                    Re-detect Hardware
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
                  {!node.isEmbedded && !isOnline && (
                    <Button
                      variant="danger"
                      size="xs"
                      onClick={() => handleDeleteNode(node)}
                    >
                      <Trash2 className="h-3.5 w-3.5" /> Remove
                    </Button>
                  )}
                </div>
              }
            />

            <div className="p-4 space-y-5">
              <NodeSession node={node} metrics={m} libraries={libraries} />
              {/* Live telemetry */}
              <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                <div className="rounded-xl border border-slate-800 bg-inset p-3">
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

                <div className="rounded-xl border border-slate-800 bg-inset p-3">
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

                <div className="rounded-xl border border-slate-800 bg-inset p-3">
                  <div className="flex justify-between text-xs text-slate-400">
                    <span>GPU / VRAM</span>
                    <span className="font-mono text-slate-100">
                      {[
                        m.gpuUsagePct != null && `${m.gpuUsagePct.toFixed(0)}%`,
                        freeVram != null && `${freeVram} / ${m.gpuVramTotalMb} MiB free`,
                      ].filter(Boolean).join(' · ') || 'No GPU telemetry'}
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

              {/* Worker Slot Controls + Priority */}
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-5 gap-3">
                {(
                  [
                    ['transcodeGpu', 'GPU Transcode Slots'],
                    ['transcodeCpu', 'CPU Transcode Slots'],
                    ['healthCheck', 'CPU Health Slots'],
                    ['healthCheckGpu', 'GPU Health Slots'],
                  ] as const
                ).map(([field, label]) => (
                  <div
                    key={field}
                    className="flex items-center justify-between rounded-xl border border-slate-800 bg-inset px-3.5 py-2.5"
                  >
                    <span className="text-xs text-slate-300">
                      {label}
                      {serverSlot != null && !node.workerLimits.scheduleDisabled && (
                        <span className="block text-[11px] text-slate-400">
                          Scheduled now {isWithinSchedule(node.schedule, serverSlot)
                            ? node.workerLimits.hourlySlots[serverSlot]?.[field] ?? node.workerLimits[field]
                            : 0} · edit base
                        </span>
                      )}
                    </span>
                    <div className="flex items-center gap-2">
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => adjustSlot(node, field, -1)}
                      >
                        −
                      </Button>
                      <span className="w-6 text-center font-mono text-sm font-semibold text-slate-100 tabular-nums">
                        {node.workerLimits[field] ?? 0}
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

                <div className="flex items-center justify-between rounded-xl border border-slate-800 bg-inset px-3.5 py-2.5">
                  <span className="text-xs text-slate-300">Dispatch Priority</span>
                  <div className="flex items-center gap-2">
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => adjustPriority(node, -5)}
                    >
                      −
                    </Button>
                    <span className="w-7 text-center font-mono text-sm font-semibold text-slate-100 tabular-nums">
                      {node.priority}
                    </span>
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => adjustPriority(node, 5)}
                    >
                      +
                    </Button>
                  </div>
                </div>
              </div>

              <ResourceLimits node={node} freeVram={freeVram} />

              <NodeHealthCheckConfigCard key={`hc-${node.id}-${JSON.stringify(node.healthCheckConfig ?? {})}`} node={node} />

              {/* Node Tags for Specialization & Mid-Flow Handoff */}
              <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2">
                <div className="flex items-center justify-between text-xs">
                  <span className="font-semibold text-slate-200">Worker Tags</span>
                  <span className="text-[11px] text-slate-400">
                    Used by Library Required Node Tags and mid-flow Require Node Tag handoffs
                  </span>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <Input
                    placeholder="e.g. gpu-4k, nvenc, cpu-vmaf"
                    value={tagDrafts[node.id] ?? (node.tags ?? []).join(', ')}
                    onChange={(e) =>
                      setTagDrafts((prev) => ({ ...prev, [node.id]: e.target.value }))
                    }
                    className="flex-1 min-w-[200px] font-mono text-xs"
                  />
                  <Button variant="secondary" size="xs" onClick={() => handleSaveTags(node)}>
                    Save Tags
                  </Button>
                </div>
                {(node.tags ?? []).length > 0 && (
                  <div className="flex flex-wrap gap-1.5">
                    {node.tags.map((t) => (
                      <Badge key={t} variant="cyan" className="font-mono">
                        #{t}
                      </Badge>
                    ))}
                  </div>
                )}
              </div>

              {/* Library Routing */}
              <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2">
                <div className="flex items-center justify-between text-xs">
                  <span className="font-semibold text-slate-200">Library Routing</span>
                  <span className="text-[11px] text-slate-400">
                    {(node.allowedLibraryIds ?? []).length === 0
                      ? 'Accepts jobs from all libraries'
                      : `Restricted to ${node.allowedLibraryIds.length} library(ies)`}
                  </span>
                </div>
                <div className="flex flex-wrap gap-1.5">
                  <button
                    type="button"
                    onClick={() => clearAllowedLibraries(node)}
                    className={`rounded-lg px-2.5 py-1 text-xs border transition ${
                      (node.allowedLibraryIds ?? []).length === 0
                        ? 'border-cyan-500/60 bg-cyan-500/15 text-cyan-200'
                        : 'border-slate-700 bg-slate-900 text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    All Libraries
                  </button>
                  {libraries.map((lib: Library) => {
                    const selected = (node.allowedLibraryIds ?? []).includes(lib.id);
                    return (
                      <button
                        key={lib.id}
                        type="button"
                        onClick={() => toggleAllowedLibrary(node, lib.id)}
                        className={`rounded-lg px-2.5 py-1 text-xs border transition ${
                          selected
                            ? 'border-emerald-500/60 bg-emerald-500/15 text-emerald-200'
                            : 'border-slate-800 bg-slate-900/70 text-slate-400 hover:text-slate-200'
                        }`}
                      >
                        {lib.name}
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* Per-Node 7x24 Active Schedule (Scheduled Node Pause) */}
              <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2 text-xs font-semibold text-slate-200">
                    <Clock className="h-3.5 w-3.5 text-cyan-400" />
                    Node Active Schedule (7×24)
                    <span className="font-mono text-[11px] font-normal text-slate-400">
                      ({countActiveHours(node.schedule)}/168h active
                      {!node.workerLimits.scheduleDisabled && !isWithinSchedule(node.schedule, serverSlot)
                        ? ' · currently paused by schedule'
                        : ''}
                      {serverTimezone ? ` · Server ${serverTimezone}` : ''})
                    </span>
                  </div>
                  <div className="flex items-center gap-1.5">
                    {openScheduleNodeId === node.id && scheduleDrafts[node.id] && (
                      <Button
                        variant="primary"
                        size="xs"
                        disabled={savingScheduleId === node.id}
                        onClick={() => handleSaveNodeSchedule(node)}
                      >
                        {savingScheduleId === node.id ? 'Saving...' : 'Save Schedule'}
                      </Button>
                    )}
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => {
                        if (openScheduleNodeId === node.id) {
                          setOpenScheduleNodeId(null);
                        } else {
                          setScheduleDrafts((prev) => ({
                            ...prev,
                            [node.id]:
                              prev[node.id] ??
                              (node.schedule?.length === 168 ? [...node.schedule] : defaultSchedule()),
                          }));
                          setOpenScheduleNodeId(node.id);
                        }
                      }}
                    >
                      {openScheduleNodeId === node.id ? 'Hide Grid' : 'Edit Schedule'}
                    </Button>
                  </div>
                </div>
                {openScheduleNodeId === node.id && (
                  <ScheduleGrid
                    value={
                      scheduleDrafts[node.id] ??
                      (node.schedule?.length === 168 ? node.schedule : defaultSchedule())
                    }
                    onChange={(next) =>
                      setScheduleDrafts((prev) => ({
                        ...prev,
                        [node.id]: next,
                      }))
                    }
                    currentSlot={serverSlot}
                    timezoneLabel={serverTimezone}
                    description="Green hours allow new transcodes and health checks. Gray hours pause new jobs while running jobs finish. Times use the Helm server time zone."
                  />
                )}
                <HourlyCapacity node={node} slot={serverSlot} />
              </div>

              {/* Storage Mode & Path Mappings (Remote Nodes) */}
              {!node.isEmbedded && (
                <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2 text-xs font-semibold text-slate-200">
                      <FolderSync className="h-3.5 w-3.5 text-cyan-400" />
                      Storage Mode & Path Mappings
                    </div>
                    <div className="flex items-center gap-1.5">
                      <Button
                        variant={node.storageMode === 'relay' ? 'primary' : 'secondary'}
                        size="xs"
                        onClick={() => handleStorageModeChange(node, 'relay')}
                      >
                        HTTP Relay (Zero-Mount)
                      </Button>
                      <Button
                        variant={node.storageMode === 'direct' ? 'primary' : 'secondary'}
                        size="xs"
                        onClick={() => handleStorageModeChange(node, 'direct')}
                      >
                        Direct (Mapped SMB/NFS)
                      </Button>
                    </div>
                  </div>

                  {node.storageMode === 'relay' ? (
                    <p className="text-xs text-slate-400">
                      HTTP Relay streams source files directly over HTTP (Range-resumable) to this
                      node&apos;s local scratch cache and uploads the encoded result back for
                      server-side verification and atomic swap. No SMB/NFS mount is needed.
                    </p>
                  ) : (
                    <div className="space-y-2.5">
                      <p className="text-xs text-slate-400">
                        Map server library &amp; cache prefixes to how they are mounted on this
                        node (e.g. <code className="text-slate-300">/media</code> →{' '}
                        <code className="text-slate-300">Z:\Media</code> or{' '}
                        <code className="text-slate-300">/mnt/media</code>).
                      </p>

                      {draftMappings.map((row, idx) => (
                        <div key={idx} className="grid grid-cols-1 md:grid-cols-11 gap-2 items-center">
                          <div className="md:col-span-5">
                            <Input
                              value={row.serverPrefix}
                              onChange={(e) => {
                                const next = draftMappings.map((item, i) =>
                                  i === idx ? { ...item, serverPrefix: e.target.value } : item,
                                );
                                updateDraftMappings(node.id, next);
                              }}
                              placeholder="Server prefix (e.g. /media)"
                            />
                          </div>
                          <div className="md:col-span-5">
                            <Input
                              value={row.nodePrefix}
                              onChange={(e) => {
                                const next = draftMappings.map((item, i) =>
                                  i === idx ? { ...item, nodePrefix: e.target.value } : item,
                                );
                                updateDraftMappings(node.id, next);
                              }}
                              placeholder="Node prefix (e.g. Z:\Media)"
                            />
                          </div>
                          <div className="md:col-span-1 flex justify-end">
                            <Button
                              variant="ghost"
                              size="xs"
                              onClick={() => {
                                updateDraftMappings(
                                  node.id,
                                  draftMappings.filter((_, i) => i !== idx),
                                );
                              }}
                            >
                              <Trash2 className="h-3.5 w-3.5 text-rose-400" />
                            </Button>
                          </div>
                        </div>
                      ))}

                      <div className="flex flex-wrap items-center gap-2 pt-1">
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={() =>
                            updateDraftMappings(node.id, [
                              ...draftMappings,
                              { serverPrefix: '', nodePrefix: '' },
                            ])
                          }
                        >
                          <Plus className="h-3.5 w-3.5" /> Add Mapping
                        </Button>
                        {mappingDirty && (
                          <Button
                            variant="emerald"
                            size="xs"
                            onClick={() => handleSaveMappings(node)}
                          >
                            Save Mappings
                          </Button>
                        )}
                        <Button
                          variant="secondary"
                          size="xs"
                          disabled={!isOnline || testingNodeId === node.id}
                          onClick={() => handleTestMappings(node)}
                        >
                          <FolderSync
                            className={`h-3.5 w-3.5 ${testingNodeId === node.id ? 'animate-spin' : ''}`}
                          />{' '}
                          Test Path Mappings
                        </Button>
                      </div>

                      {mappingTest && (
                        <div className="mt-2 rounded-lg border border-slate-800 bg-code divide-y divide-slate-800/70">
                          {mappingTest.checks.length === 0 ? (
                            <div className="p-2.5 text-xs text-slate-400">
                              No library paths configured yet.
                            </div>
                          ) : (
                            mappingTest.checks.map((c, idx) => (
                              <div
                                key={idx}
                                className="flex flex-wrap items-center justify-between gap-2 px-3 py-2 text-[11px] font-mono"
                              >
                                <div className="space-y-0.5 min-w-0">
                                  <div className="text-slate-300 truncate">
                                    {c.serverPath} →{' '}
                                    <span className="text-cyan-300">
                                      {c.mappedPath ?? '(unmapped)'}
                                    </span>
                                  </div>
                                  {c.error && (
                                    <div className="text-rose-400 font-sans">{c.error}</div>
                                  )}
                                </div>
                                <div className="flex items-center gap-1.5 font-sans">
                                  {c.exists && c.readable ? (
                                    <Badge variant="emerald">
                                      <CheckCircle2 className="h-3 w-3 mr-1 inline" />
                                      {c.writable ? 'Read/Write' : 'Read-Only'}
                                    </Badge>
                                  ) : (
                                    <Badge variant="rose">
                                      <XCircle className="h-3 w-3 mr-1 inline" />
                                      Failed
                                    </Badge>
                                  )}
                                </div>
                              </div>
                            ))
                          )}
                        </div>
                      )}
                    </div>
                  )}
                </div>
              )}

              {/* Detected Capabilities */}
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
                <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2">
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

                <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-1.5 text-[11px] font-mono">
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
    </div>
  );
}
