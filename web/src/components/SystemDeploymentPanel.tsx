import { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  AlertTriangle,
  ArrowDownToLine,
  CheckCircle2,
  Cpu,
  FolderCog,
  Power,
  RefreshCw,
  RotateCcw,
  Terminal,
  Wrench,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { getWebAppVersion, isVersionMismatch } from '../lib/runtime';
import type { AutoUpdatePolicy } from '../types/helm';
import { Badge, Button, Input, Panel, PanelHeader, Select } from './ui';
import { useToast } from './Toast';

function formatBytesShort(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

export function SystemDeploymentPanel({ isAdmin }: { isAdmin: boolean }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const webVersion = getWebAppVersion();

  const { data: runtime, refetch: refetchRuntime } = useQuery({
    queryKey: ['system-runtime'],
    queryFn: helmApi.runtimeInfo,
    retry: false,
  });

  const { data: updater, refetch: refetchUpdater } = useQuery({
    queryKey: ['updater-status'],
    queryFn: helmApi.updaterStatus,
    enabled: isAdmin,
    retry: false,
  });

  const { data: processes, refetch: refetchProcesses, isFetching: fetchingProcs } = useQuery({
    queryKey: ['system-processes'],
    queryFn: helmApi.processInfo,
    enabled: isAdmin,
    refetchInterval: 10_000,
    retry: false,
  });

  const [targetVersion, setTargetVersion] = useState('');
  const [selectedNotesVersion, setSelectedNotesVersion] = useState('');
  const [busyAction, setBusyAction] = useState<string | null>(null);
  const [policyDraft, setPolicyDraft] = useState<AutoUpdatePolicy | null>(null);

  useEffect(() => {
    if (updater?.policy && !policyDraft) {
      setPolicyDraft(updater.policy);
    }
  }, [updater?.policy, policyDraft]);

  const releases = updater?.state.cachedReleases ?? [];
  useEffect(() => {
    if (releases.length > 0 && !selectedNotesVersion) {
      setSelectedNotesVersion(releases[0].version);
    }
    if (releases.length > 0 && !targetVersion) {
      setTargetVersion(updater?.state.latestAvailable ?? releases[0].version);
    }
  }, [releases, selectedNotesVersion, targetVersion, updater?.state.latestAvailable]);

  const activeNotesRelease =
    releases.find((r) => r.version === selectedNotesVersion) ?? releases[0] ?? null;

  const mismatch =
    Boolean(runtime?.versionMismatch) ||
    isVersionMismatch(runtime?.version, webVersion);

  const runAction = async (label: string, fn: () => Promise<void>) => {
    setBusyAction(label);
    try {
      await fn();
    } catch (e) {
      notify('error', `${label} failed`, e instanceof Error ? e.message : undefined);
    } finally {
      setBusyAction(null);
    }
  };

  const handleCheckUpdates = () =>
    runAction('Check updates', async () => {
      const res = await helmApi.updaterCheck();
      await refetchUpdater();
      if (res.releases.length > 0) {
        setSelectedNotesVersion(res.releases[0].version);
        if (res.latestVersion) setTargetVersion(res.latestVersion);
      }
      notify(
        res.updateAvailable ? 'info' : 'success',
        res.updateAvailable
          ? `Update available: v${res.latestVersion}`
          : `Up to date (v${res.currentVersion})`,
        `${res.releases.length} release(s) inspected`,
      );
    });

  const handleStageInstall = () =>
    runAction('Stage release', async () => {
      const ver = targetVersion.trim();
      if (!ver) {
        notify('error', 'Select or enter a target version first');
        return;
      }
      const res = await helmApi.updaterInstall({ version: ver, allowDowngrade: true });
      await refetchUpdater();
      notify(
        'success',
        `Staged v${res.version} (SHA-256 verified)`,
        `${formatBytesShort(res.bytesDownloaded)} ready for relaunch`,
      );
    });

  const handleRelaunch = (rollback: boolean) =>
    runAction(rollback ? 'Rollback' : 'Relaunch', async () => {
      const msg = rollback
        ? `Roll back Helm server to previous version (${updater?.state.previousVersion ?? 'prior'})?`
        : `Drain active workers and relaunch Helm server into v${updater?.state.stagedVersion ?? targetVersion}?`;
      if (!window.confirm(msg)) return;
      const res = await helmApi.updaterRelaunch({
        version: rollback ? undefined : (updater?.state.stagedVersion ?? (targetVersion.trim() || undefined)),
        rollback,
        drainNodes: true,
        alignNodes: true,
      });
      await refetchUpdater();
      notify(
        'success',
        rollback ? `Rolling back to v${res.targetVersion}` : `Relaunching into v${res.targetVersion}`,
        res.alignedRemoteNodes.length > 0
          ? `Requested restart for ${res.alignedRemoteNodes.length} remote node(s)`
          : undefined,
      );
    });

  const handleResetUpdater = () =>
    runAction('Reset updater', async () => {
      const res = await helmApi.updaterReset();
      await refetchUpdater();
      notify(
        'info',
        `Updater state reset (${res.previousStatus} → ${res.status})`,
        res.cleanedPartFiles > 0 ? `Cleaned ${res.cleanedPartFiles} partial file(s)` : undefined,
      );
    });

  const handleSavePolicy = () =>
    runAction('Save auto-update policy', async () => {
      if (!policyDraft) return;
      const saved = await helmApi.saveUpdaterPolicy(policyDraft);
      setPolicyDraft(saved);
      await refetchUpdater();
      notify('success', 'Auto-update schedule & rollback plan saved');
    });

  const handleRestartServer = () =>
    runAction('Restart server', async () => {
      if (!window.confirm('Gracefully restart the Helm server and terminate active helper processes?')) {
        return;
      }
      const res = await helmApi.restartServer('Initiated from System console');
      notify(
        'info',
        'Managed server restart initiated',
        `PID ${res.pid} · terminated ${res.terminatedHelpers} helper(s)`,
      );
    });

  const handleRestartUi = () =>
    runAction('Restart UI listener', async () => {
      const res = await helmApi.restartUi();
      await refetchRuntime();
      qc.invalidateQueries({ queryKey: ['system-runtime'] });
      notify('success', `UI listener on port ${res.uiPort} restarted`, `Restart count: ${res.restartCount}`);
    });

  const toolRows = ['ffmpeg', 'ffprobe', 'handbrake', 'mkvpropedit', 'mkvmerge', 'ccextractor'];

  return (
    <div className="space-y-5">
      {/* Runtime Paths, Networking & Media Tool Overrides */}
      <Panel>
        <PanelHeader
          title="Runtime Paths, Networking & Media Tools"
          subtitle="Effective home directory, config precedence, listener ports, base path, and resolved tool binaries"
          icon={<FolderCog className="h-4 w-4 text-cyan-400" />}
          action={
            <Button variant="secondary" size="xs" onClick={() => void refetchRuntime()}>
              <RefreshCw className="h-3.5 w-3.5" />
              Refresh
            </Button>
          }
        />
        <div className="p-4 space-y-4 text-xs">
          {runtime ? (
            <>
              <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
                <div className="rounded-xl border border-slate-800 bg-inset p-3">
                  <div className="text-slate-400">Execution Mode</div>
                  <div className="mt-1 flex items-center gap-1.5 flex-wrap">
                    <Badge variant={runtime.inContainer ? 'amber' : 'cyan'}>
                      {runtime.inContainer ? 'Container' : 'Native'}
                    </Badge>
                    <Badge variant={runtime.internalWorker ? 'emerald' : 'neutral'}>
                      {runtime.internalWorker ? 'Embedded Worker On' : 'Server-Only'}
                    </Badge>
                  </div>
                </div>
                <div className="rounded-xl border border-slate-800 bg-inset p-3">
                  <div className="text-slate-400">Listeners &amp; Prefix</div>
                  <div className="mt-1 font-mono text-slate-200">
                    {runtime.host}:{runtime.port}
                    {runtime.uiPort ? ` · UI :${runtime.uiPort}` : ''}
                  </div>
                  <div className="text-[11px] font-mono text-slate-400">
                    basePath: {runtime.basePath || '/'}
                  </div>
                </div>
                <div className="rounded-xl border border-slate-800 bg-inset p-3">
                  <div className="text-slate-400">Timezone &amp; Platform</div>
                  <div className="mt-1 font-mono text-slate-200">
                    {runtime.timezone} · {runtime.os}/{runtime.arch}
                  </div>
                </div>
                <div className="rounded-xl border border-slate-800 bg-inset p-3">
                  <div className="text-slate-400">TLS Trust Policy</div>
                  <div className="mt-1 flex items-center gap-1.5 flex-wrap">
                    <Badge variant="emerald">Strict Verification</Badge>
                    {runtime.tlsPolicy.customCaCert && (
                      <Badge variant="cyan">Private CA</Badge>
                    )}
                  </div>
                  {runtime.tlsPolicy.rejectedInsecureEnv.length > 0 && (
                    <div className="mt-1 text-[10px] font-mono text-amber-300 truncate">
                      Ignored: {runtime.tlsPolicy.rejectedInsecureEnv.join(', ')}
                    </div>
                  )}
                </div>
              </div>

              <div className="grid grid-cols-1 md:grid-cols-2 gap-2 font-mono text-[11px]">
                <div className="rounded-lg border border-slate-800/80 bg-inset px-3 py-2 flex justify-between gap-2">
                  <span className="text-slate-400">Home Dir</span>
                  <span className="text-cyan-300 truncate">{runtime.paths.homeDir}</span>
                </div>
                <div className="rounded-lg border border-slate-800/80 bg-inset px-3 py-2 flex justify-between gap-2">
                  <span className="text-slate-400">Config File</span>
                  <span className="text-slate-200 truncate">{runtime.paths.configFile ?? 'none (env/defaults)'}</span>
                </div>
                <div className="rounded-lg border border-slate-800/80 bg-inset px-3 py-2 flex justify-between gap-2">
                  <span className="text-slate-400">Logs Dir</span>
                  <span className="text-slate-200 truncate">{runtime.paths.logsDir}</span>
                </div>
                <div className="rounded-lg border border-slate-800/80 bg-inset px-3 py-2 flex justify-between gap-2">
                  <span className="text-slate-400">Updates Dir</span>
                  <span className="text-slate-200 truncate">{runtime.paths.updatesDir}</span>
                </div>
              </div>

              <div>
                <div className="mb-2 flex items-center gap-1.5 font-medium text-slate-300">
                  <Wrench className="h-3.5 w-3.5 text-cyan-400" />
                  Resolved Media Tool Binaries
                </div>
                <div className="overflow-x-auto rounded-lg border border-slate-800">
                  <table className="w-full text-left text-[11px]">
                    <thead className="bg-slate-900/60 text-slate-400">
                      <tr>
                        <th className="px-3 py-2 font-medium">Tool</th>
                        <th className="px-3 py-2 font-medium">Resolved Path</th>
                        <th className="px-3 py-2 font-medium">Detected Version</th>
                      </tr>
                    </thead>
                    <tbody className="divide-y divide-slate-800/70 font-mono">
                      {toolRows.map((tool) => (
                        <tr key={tool}>
                          <td className="px-3 py-1.5 text-slate-200">{tool}</td>
                          <td className="px-3 py-1.5 text-cyan-300">
                            {runtime.tools.resolvedPaths[tool] ?? 'not found'}
                          </td>
                          <td className="px-3 py-1.5 text-slate-400 truncate max-w-md">
                            {runtime.tools.versions[tool] ?? '—'}
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              </div>
            </>
          ) : (
            <div className="text-slate-400">Loading runtime configuration…</div>
          )}
        </div>
      </Panel>

      {/* Updates, Release Notes, Rollback & Auto-Update Policy */}
      {isAdmin && (
        <Panel>
          <PanelHeader
            title="Updates, Release Notes & Rollback"
            subtitle="SHA-256 verified release staging, worker drain-before-upgrade, rollback history, and auto-update window"
            icon={<ArrowDownToLine className="h-4 w-4 text-emerald-400" />}
            action={
              <div className="flex items-center gap-2">
                <Button
                  variant="secondary"
                  size="xs"
                  disabled={busyAction !== null}
                  onClick={handleCheckUpdates}
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${busyAction === 'Check updates' ? 'animate-spin' : ''}`} />
                  Check for Updates
                </Button>
                <Button
                  variant="ghost"
                  size="xs"
                  disabled={busyAction !== null}
                  onClick={handleResetUpdater}
                  title="Clear stalled update state and temporary partial downloads"
                >
                  <RotateCcw className="h-3.5 w-3.5" />
                  Reset State
                </Button>
              </div>
            }
          />
          <div className="p-4 space-y-4 text-xs">
            <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
              <div className="rounded-xl border border-slate-800 bg-inset p-3">
                <div className="text-slate-400">Server / Web Version</div>
                <div className="mt-1 flex items-center gap-2 font-mono text-sm font-semibold text-slate-100">
                  <span>v{updater?.serverVersion ?? runtime?.version ?? '0.1.0'}</span>
                  <span className="text-slate-500">/</span>
                  <span className={mismatch ? 'text-amber-300' : 'text-emerald-300'}>
                    v{webVersion}
                  </span>
                </div>
                {mismatch && (
                  <div className="mt-1 flex items-center gap-1 text-[11px] text-amber-300">
                    <AlertTriangle className="h-3 w-3" /> Mismatch detected
                  </div>
                )}
              </div>
              <div className="rounded-xl border border-slate-800 bg-inset p-3">
                <div className="text-slate-400">Updater Status</div>
                <div className="mt-1 flex items-center gap-2">
                  <Badge variant={updater?.state.status === 'failed' ? 'rose' : updater?.state.status === 'staged' ? 'emerald' : 'cyan'}>
                    {updater?.state.status ?? 'idle'}
                  </Badge>
                  {updater?.state.latestAvailable && (
                    <span className="font-mono text-slate-300">
                      latest v{updater.state.latestAvailable}
                    </span>
                  )}
                </div>
              </div>
              <div className="rounded-xl border border-slate-800 bg-inset p-3">
                <div className="text-slate-400">Staged Release</div>
                <div className="mt-1 font-mono text-slate-200">
                  {updater?.state.stagedVersion ? `v${updater.state.stagedVersion}` : 'None staged'}
                </div>
              </div>
              <div className="rounded-xl border border-slate-800 bg-inset p-3">
                <div className="text-slate-400">Rollback Target</div>
                <div className="mt-1 font-mono text-slate-200">
                  {updater?.state.previousVersion ? `v${updater.state.previousVersion}` : 'None recorded'}
                </div>
              </div>
            </div>

            {updater?.inContainer && (
              <div className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-amber-200">
                Running in container mode (<span className="font-mono">HELM_IN_CONTAINER=true</span>):
                native binary self-replacement is disabled. Update or roll back by pinning{' '}
                <span className="font-mono">HELM_IMAGE_TAG</span> in Docker Compose.
              </div>
            )}

            {updater?.state.lastError && (
              <div className="rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-rose-200 font-mono">
                Last updater error: {updater.state.lastError}
              </div>
            )}

            {/* Version Selection & Stage / Relaunch / Rollback Controls */}
            <div className="flex flex-wrap items-end gap-3 rounded-xl border border-slate-800 bg-inset p-3">
              <div className="min-w-[180px] flex-1">
                <label className="block text-[11px] text-slate-400 mb-1">
                  Target Version (select or enter manually)
                </label>
                <div className="flex gap-2">
                  {releases.length > 0 && (
                    <Select
                      className="!w-40"
                      value={releases.some((r) => r.version === targetVersion) ? targetVersion : ''}
                      onChange={(e) => {
                        if (e.target.value) setTargetVersion(e.target.value);
                      }}
                    >
                      <option value="">Custom…</option>
                      {releases.map((r) => (
                        <option key={r.version} value={r.version}>
                          v{r.version}
                        </option>
                      ))}
                    </Select>
                  )}
                  <Input
                    value={targetVersion}
                    onChange={(e) => setTargetVersion(e.target.value)}
                    placeholder="e.g. 0.2.0"
                    className="font-mono"
                  />
                </div>
              </div>
              <Button
                variant="primary"
                size="xs"
                disabled={busyAction !== null || updater?.inContainer}
                onClick={handleStageInstall}
              >
                <ArrowDownToLine className="h-3.5 w-3.5" />
                Download &amp; Stage
              </Button>
              <Button
                variant="emerald"
                size="xs"
                disabled={busyAction !== null || !updater?.state.stagedVersion || updater?.inContainer}
                onClick={() => handleRelaunch(false)}
              >
                <Power className="h-3.5 w-3.5" />
                Drain &amp; Relaunch
              </Button>
              <Button
                variant="secondary"
                size="xs"
                disabled={busyAction !== null || !updater?.rollbackAvailable || updater?.inContainer}
                onClick={() => handleRelaunch(true)}
              >
                <RotateCcw className="h-3.5 w-3.5" />
                Rollback to Previous
              </Button>
            </div>

            {/* Release Notes Viewer (multi-release) */}
            {releases.length > 0 && (
              <div className="rounded-xl border border-slate-800 bg-inset p-3 space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="font-medium text-slate-200">Release Notes</div>
                  <div className="flex flex-wrap gap-1.5">
                    {releases.map((r) => (
                      <button
                        key={r.version}
                        type="button"
                        onClick={() => setSelectedNotesVersion(r.version)}
                        className={`rounded-md px-2 py-0.5 font-mono text-[11px] border transition-colors cursor-pointer ${
                          activeNotesRelease?.version === r.version
                            ? 'border-cyan-500/50 bg-cyan-500/15 text-cyan-200'
                            : 'border-slate-700 text-slate-400 hover:text-slate-200'
                        }`}
                      >
                        v{r.version}
                      </button>
                    ))}
                  </div>
                </div>
                {activeNotesRelease && (
                  <div className="space-y-1">
                    <div className="text-[11px] text-slate-400 font-mono">
                      v{activeNotesRelease.version}
                      {activeNotesRelease.publishedAt ? ` · published ${activeNotesRelease.publishedAt}` : ''}
                    </div>
                    <pre className="whitespace-pre-wrap rounded-lg border border-slate-800 bg-slate-950/60 p-3 font-mono text-[11px] text-slate-300 max-h-48 overflow-y-auto">
                      {activeNotesRelease.notes || 'No release notes provided.'}
                    </pre>
                  </div>
                )}
              </div>
            )}

            {/* Node Version Alignment */}
            {updater && updater.nodeAlignments.length > 0 && (
              <div className="space-y-1.5">
                <div className="font-medium text-slate-300">Fleet Version Alignment</div>
                <div className="grid grid-cols-1 md:grid-cols-2 gap-2">
                  {updater.nodeAlignments.map((n) => (
                    <div
                      key={n.nodeId}
                      className="rounded-lg border border-slate-800 bg-inset px-3 py-2 flex items-center justify-between gap-2"
                    >
                      <div className="min-w-0">
                        <div className="font-medium text-slate-200 truncate">{n.name}</div>
                        <div className="text-[11px] font-mono text-slate-400">
                          v{n.version} · {n.os}/{n.arch} · {n.status}
                        </div>
                      </div>
                      <Badge
                        variant={
                          n.alignmentStatus === 'aligned'
                            ? 'emerald'
                            : n.compatible
                              ? 'amber'
                              : 'rose'
                        }
                      >
                        {n.alignmentStatus}
                      </Badge>
                    </div>
                  ))}
                </div>
              </div>
            )}

            {/* Auto-Update Window & Rollback Plan */}
            {policyDraft && (
              <div className="rounded-xl border border-slate-800 bg-inset p-3 space-y-3">
                <div className="flex items-center justify-between gap-2">
                  <div className="font-medium text-slate-200">
                    Scheduled Auto-Update Window &amp; Rollback Plan
                  </div>
                  <Button
                    variant="secondary"
                    size="xs"
                    disabled={busyAction !== null}
                    onClick={handleSavePolicy}
                  >
                    <CheckCircle2 className="h-3.5 w-3.5" />
                    Save Policy
                  </Button>
                </div>
                <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3">
                  <label className="flex items-center gap-2 text-slate-300 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={policyDraft.enabled}
                      onChange={(e) =>
                        setPolicyDraft({ ...policyDraft, enabled: e.target.checked })
                      }
                    />
                    Enable scheduled updates
                  </label>
                  <label className="flex items-center gap-2 text-slate-300 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={policyDraft.autoStage}
                      onChange={(e) =>
                        setPolicyDraft({ ...policyDraft, autoStage: e.target.checked })
                      }
                    />
                    Stage eligible releases automatically
                  </label>
                  <label className="flex items-center gap-2 text-slate-300 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={policyDraft.autoRelaunch}
                      onChange={(e) =>
                        setPolicyDraft({ ...policyDraft, autoRelaunch: e.target.checked })
                      }
                    />
                    Relaunch automatically after jobs drain
                  </label>
                  <label className="flex items-center gap-2 text-slate-300 cursor-pointer">
                    <input
                      type="checkbox"
                      checked={policyDraft.alignNodesAfterDrain}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          alignNodesAfterDrain: e.target.checked,
                        })
                      }
                    />
                    Restart idle mismatched nodes
                  </label>
                  <div className="flex items-center gap-2">
                    <span className="text-slate-400">Window (hrs)</span>
                    <Input
                      type="number"
                      min={0}
                      max={23}
                      className="!w-16 font-mono"
                      value={policyDraft.windowStartHour}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          windowStartHour: Math.max(0, Math.min(23, Number(e.target.value) || 0)),
                        })
                      }
                    />
                    <span className="text-slate-500">–</span>
                    <Input
                      type="number"
                      min={0}
                      max={23}
                      className="!w-16 font-mono"
                      value={policyDraft.windowEndHour}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          windowEndHour: Math.max(0, Math.min(23, Number(e.target.value) || 0)),
                        })
                      }
                    />
                  </div>
                  <div className="flex items-center gap-2">
                    <span className="text-slate-400">Keep rollbacks</span>
                    <Input
                      type="number"
                      min={1}
                      max={20}
                      className="!w-16 font-mono"
                      value={policyDraft.rollbackPlan.keepPreviousVersions}
                      onChange={(e) =>
                        setPolicyDraft({
                          ...policyDraft,
                          rollbackPlan: {
                            ...policyDraft.rollbackPlan,
                            keepPreviousVersions: Math.max(
                              1,
                              Math.min(20, Number(e.target.value) || 1),
                            ),
                          },
                        })
                      }
                    />
                  </div>
                </div>
              </div>
            )}
          </div>
        </Panel>
      )}

      {/* Managed Restart & Live Process Tree Inspector */}
      {isAdmin && (
        <Panel>
          <PanelHeader
            title="Managed Restart & Process Tree"
            subtitle="Inspect server PID and active child encoder helpers; trigger graceful server or UI listener restart"
            icon={<Terminal className="h-4 w-4 text-cyan-400" />}
            action={
              <div className="flex items-center gap-2">
                <Button
                  variant="secondary"
                  size="xs"
                  disabled={fetchingProcs}
                  onClick={() => void refetchProcesses()}
                >
                  <RefreshCw className={`h-3.5 w-3.5 ${fetchingProcs ? 'animate-spin' : ''}`} />
                  Refresh
                </Button>
                {runtime?.uiPort && (
                  <Button
                    variant="secondary"
                    size="xs"
                    disabled={busyAction !== null}
                    onClick={handleRestartUi}
                  >
                    <Cpu className="h-3.5 w-3.5" />
                    Restart UI Listener
                  </Button>
                )}
                <Button
                  variant="danger"
                  size="xs"
                  disabled={busyAction !== null}
                  onClick={handleRestartServer}
                >
                  <Power className="h-3.5 w-3.5" />
                  Restart Server
                </Button>
              </div>
            }
          />
          <div className="p-4 space-y-3 text-xs">
            {processes ? (
              <>
                <div className="flex flex-wrap items-center gap-3 font-mono text-[11px] text-slate-300">
                  <span>
                    Server PID <strong className="text-cyan-300">{processes.server.pid}</strong>
                  </span>
                  <span>·</span>
                  <span>RSS {formatBytesShort(processes.server.memoryBytes)}</span>
                  <span>·</span>
                  <span>{processes.children.length} child process(es)</span>
                  <span>·</span>
                  <span>{processes.trackedHelperCount} tracked encoder helper(s)</span>
                </div>
                {processes.children.length > 0 ? (
                  <div className="overflow-x-auto rounded-lg border border-slate-800">
                    <table className="w-full text-left text-[11px] font-mono">
                      <thead className="bg-slate-900/60 text-slate-400">
                        <tr>
                          <th className="px-3 py-2 font-medium">PID</th>
                          <th className="px-3 py-2 font-medium">Process</th>
                          <th className="px-3 py-2 font-medium">Elapsed</th>
                          <th className="px-3 py-2 font-medium">Memory</th>
                          <th className="px-3 py-2 font-medium">Command</th>
                        </tr>
                      </thead>
                      <tbody className="divide-y divide-slate-800/70">
                        {processes.children.map((c) => (
                          <tr key={c.pid}>
                            <td className="px-3 py-1.5 text-cyan-300">{c.pid}</td>
                            <td className="px-3 py-1.5 text-slate-200">{c.name}</td>
                            <td className="px-3 py-1.5 text-slate-400">{c.elapsedSecs}s</td>
                            <td className="px-3 py-1.5 text-slate-400">
                              {formatBytesShort(c.memoryBytes)}
                            </td>
                            <td className="px-3 py-1.5 text-slate-300 truncate max-w-lg">
                              {c.command || '—'}
                            </td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                  </div>
                ) : (
                  <div className="text-slate-400">
                    No active child encoder processes running right now.
                  </div>
                )}
              </>
            ) : (
              <div className="text-slate-400">Loading process tree…</div>
            )}
          </div>
        </Panel>
      )}
    </div>
  );
}
