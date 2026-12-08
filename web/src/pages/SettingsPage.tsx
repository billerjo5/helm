import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { CheckCircle2, Database, HardDrive, ShieldCheck } from 'lucide-react';
import { helmApi } from '../api/helm';
import { Badge, Button, Panel, PanelHeader } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes, formatUptime } from '../lib/format';

export function SettingsPage() {
  const { notify } = useToast();
  const [backingUp, setBackingUp] = useState(false);

  const { data: health } = useQuery({
    queryKey: ['health'],
    queryFn: helmApi.health,
    refetchInterval: 10000,
  });

  const { data: caps } = useQuery({
    queryKey: ['capabilities'],
    queryFn: helmApi.capabilities,
  });

  const handleBackup = async () => {
    setBackingUp(true);
    try {
      const res = await helmApi.createBackup();
      notify(
        'success',
        'SQLite backup created',
        `${res.path} (${formatBytes(res.sizeBytes)})`,
      );
    } catch (e) {
      notify('error', 'Backup failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBackingUp(false);
    }
  };

  return (
    <div className="space-y-5">
      <Panel>
        <PanelHeader
          title="Helm Engine Status"
          subtitle="Clean-room Rust backend + SQLite WAL store"
          icon={<ShieldCheck className="h-4 w-4 text-emerald-400" />}
          action={
            <Button variant="primary" size="xs" disabled={backingUp} onClick={handleBackup}>
              <Database className="h-3.5 w-3.5" />
              {backingUp ? 'Backing up…' : 'Create DB Backup'}
            </Button>
          }
        />
        <div className="p-4 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3 text-xs">
          <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3">
            <div className="text-slate-400">Version</div>
            <div className="mt-1 font-mono text-sm font-semibold text-slate-100">
              v{health?.version ?? '0.1.0'}
            </div>
          </div>
          <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3">
            <div className="text-slate-400">Uptime</div>
            <div className="mt-1 font-mono text-sm font-semibold text-slate-100">
              {formatUptime(health?.uptimeSecs)}
            </div>
          </div>
          <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3 sm:col-span-2">
            <div className="text-slate-400">Data Directory</div>
            <div className="mt-1 font-mono text-xs text-cyan-300 truncate">
              {health?.dataDir ?? '—'}
            </div>
          </div>
        </div>
      </Panel>

      <Panel>
        <PanelHeader
          title="Host Media Diagnostics"
          subtitle="Auto-detected binaries and verified GPU encoders on this host"
          icon={<HardDrive className="h-4 w-4 text-cyan-400" />}
        />
        <div className="p-4 space-y-3 text-xs font-mono">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
            <div className="rounded-lg border border-slate-800 bg-[#090d14] p-3">
              <div className="text-slate-400 font-sans text-[11px]">FFmpeg</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.ffmpegVersion ?? 'Not found'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-[#090d14] p-3">
              <div className="text-slate-400 font-sans text-[11px]">FFprobe</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.ffprobeVersion ?? 'Not found'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-[#090d14] p-3">
              <div className="text-slate-400 font-sans text-[11px]">HandBrakeCLI</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.handbrakeVersion ?? 'Not installed (optional)'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-[#090d14] p-3">
              <div className="text-slate-400 font-sans text-[11px]">MKVToolNix</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.mkvmergeVersion ?? 'Not installed (optional)'}
              </div>
            </div>
          </div>

          <div className="rounded-lg border border-slate-800 bg-[#090d14] p-3">
            <div className="text-slate-400 font-sans text-[11px] mb-1.5">
              Verified Hardware Encoders
            </div>
            <div className="flex flex-wrap gap-1.5">
              {caps?.hwEncoders?.length ? (
                caps.hwEncoders.map((e) => (
                  <Badge key={e} variant="emerald">
                    <CheckCircle2 className="h-3 w-3" /> {e}
                  </Badge>
                ))
              ) : (
                <span className="text-slate-500">None verified (CPU encoders active)</span>
              )}
            </div>
          </div>
        </div>
      </Panel>

      <Panel>
        <PanelHeader
          title="Helm Build Roadmap"
          subtitle="Clean-room replacement milestones"
        />
        <div className="p-4 grid grid-cols-1 md:grid-cols-2 gap-3 text-xs">
          <div className="rounded-xl border border-emerald-500/35 bg-emerald-500/8 p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-emerald-200">Phase 1 — Core Engine</span>
              <Badge variant="emerald">Active</Badge>
            </div>
            <p className="mt-1 text-slate-300">
              Rust server, SQLite WAL, scanner & watcher, FFmpeg/HandBrakeCLI/MKVToolNix runners, health checks, staging & atomic swap, SSE live UI.
            </p>
          </div>
          <div className="rounded-xl border border-emerald-500/35 bg-emerald-500/8 p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-emerald-200">Phase 2 — Native Flow Studio</span>
              <Badge variant="emerald">Active</Badge>
            </div>
            <p className="mt-1 text-slate-300">
              DAG flow engine, 25 built-in condition/encoder/remux/notify blocks, dry-run Flow Simulator, and interval/event/manual automations.
            </p>
          </div>
          <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-slate-200">Phase 3 — Distributed Nodes</span>
              <Badge variant="cyan">Next</Badge>
            </div>
            <p className="mt-1 text-slate-400">
              Standalone Linux & Windows `helm node` agents supporting Mapped Storage (SMB/NFS) and HTTP Relay transfer.
            </p>
          </div>
          <div className="rounded-xl border border-slate-800 bg-[#090d14] p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-slate-200">Phase 4 — Plugins, Auth & Integrations</span>
              <Badge variant="neutral">Planned</Badge>
            </div>
            <p className="mt-1 text-slate-400">
              External plugin SDK, Sonarr/Radarr/Plex/Jellyfin webhooks, optional local auth/API keys, and release Docker/Windows packaging.
            </p>
          </div>
        </div>
      </Panel>
    </div>
  );
}
