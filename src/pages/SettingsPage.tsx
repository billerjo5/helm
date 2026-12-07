import React, { useMemo, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Archive,
  CheckCircle2,
  Copy,
  History,
  Plus,
  RefreshCw,
  RotateCw,
  Save,
  Settings,
  ShieldCheck,
  Trash2,
  XCircle,
} from 'lucide-react';
import { REQUIRED_API_PATHS, tdarrApi } from '../api/tdarr';
import {
  Badge,
  Button,
  Input,
  Panel,
  PanelHeader,
  Switch,
} from '../components/ui';
import { useToast } from '../components/Toast';
import { formatTimestamp } from '../lib/format';
import type { SettingsGlobal } from '../types/tdarr';

export function SettingsPage() {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [section, setSection] = useState<'global' | 'compatibility' | 'backups' | 'tools'>(
    'global',
  );
  const [edits, setEdits] = useState<Record<string, unknown>>({});
  const [dupResult, setDupResult] = useState<string>('');

  const { data: globalSettings } = useQuery({
    queryKey: ['global-settings'],
    queryFn: tdarrApi.getGlobalSettings,
  });

  const { data: status } = useQuery({
    queryKey: ['status'],
    queryFn: tdarrApi.getStatus,
  });

  const { data: openApi, refetch: refetchSpec, isFetching: specFetching } = useQuery({
    queryKey: ['openapi-spec'],
    queryFn: tdarrApi.getOpenApiSpec,
    enabled: section === 'compatibility',
  });

  const { data: backups = [], refetch: refetchBackups } = useQuery({
    queryKey: ['backups'],
    queryFn: tdarrApi.getBackups,
    enabled: section === 'backups',
  });

  const { data: configHistory = [] } = useQuery({
    queryKey: ['config-history'],
    queryFn: tdarrApi.getConfigHistory,
    enabled: section === 'backups',
  });

  const saveGlobal = useMutation({
    mutationFn: () =>
      tdarrApi.crudPatch<SettingsGlobal>(
        'SettingsGlobalJSONDB',
        globalSettings?._id || 'globalsettings',
        edits,
      ),
    onSuccess: () => {
      setEdits({});
      qc.invalidateQueries({ queryKey: ['global-settings'] });
      notify('success', 'Global settings saved (merge-safe)');
    },
    onError: (e) => notify('error', 'Failed to save global settings', String(e)),
  });

  const createBackup = useMutation({
    mutationFn: tdarrApi.createBackup,
    onSuccess: () => {
      refetchBackups();
      notify('success', 'Backup creation started');
    },
    onError: (e) => notify('error', 'Backup failed', String(e)),
  });

  const deleteBackup = useMutation({
    mutationFn: (name: string) => tdarrApi.deleteBackup(name),
    onSuccess: () => {
      refetchBackups();
      notify('info', 'Backup deleted');
    },
    onError: (e) => notify('error', 'Delete failed', String(e)),
  });

  const mergedSettings = useMemo(
    () => ({ ...(globalSettings || {}), ...edits }),
    [globalSettings, edits],
  );

  const editableKeys = useMemo(() => {
    return Object.entries(mergedSettings)
      .filter(
        ([k, v]) =>
          k !== '_id' &&
          !k.toLowerCase().includes('key') &&
          !k.toLowerCase().includes('token') &&
          (typeof v === 'boolean' || typeof v === 'string' || typeof v === 'number'),
      )
      .sort(([a], [b]) => a.localeCompare(b));
  }, [mergedSettings]);

  const driftReport = useMemo(() => {
    if (!openApi?.paths) return null;
    const rows = REQUIRED_API_PATHS.map((req) => {
      const pathObj = openApi.paths[req.path];
      const ok = !!(pathObj && req.method in pathObj);
      return { ...req, ok };
    });
    const okCount = rows.filter((r) => r.ok).length;
    return {
      rows,
      okCount,
      total: rows.length,
      serverTotalPaths: Object.keys(openApi.paths).length,
    };
  }, [openApi]);

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 rounded-xl border border-slate-800 bg-[#0d1119] p-1">
          {(
            [
              ['global', 'Global Settings', Settings],
              ['compatibility', 'API Update Check', ShieldCheck],
              ['backups', 'Backups & History', Archive],
              ['tools', 'Tools & Server', RotateCw],
            ] as const
          ).map(([id, label, Icon]) => (
            <button
              key={id}
              onClick={() => setSection(id)}
              className={`flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium cursor-pointer ${
                section === id
                  ? 'bg-cyan-500/15 text-cyan-200 border border-cyan-500/35'
                  : 'text-slate-400 hover:bg-slate-800/70 hover:text-slate-200 border border-transparent'
              }`}
            >
              <Icon className="h-3.5 w-3.5" />
              {label}
            </button>
          ))}
        </div>

        {section === 'global' && Object.keys(edits).length > 0 && (
          <Button variant="primary" onClick={() => saveGlobal.mutate()}>
            <Save className="h-3.5 w-3.5" /> Save {Object.keys(edits).length} Change(s)
          </Button>
        )}
      </div>

      {section === 'global' && (
        <Panel>
          <PanelHeader
            icon={<Settings className="h-4 w-4 text-cyan-400" />}
            title="Tdarr Global Settings"
            subtitle="Read dynamically from SettingsGlobalJSONDB and written merge-safely"
          />
          <div className="grid grid-cols-1 gap-2.5 p-4 md:grid-cols-2">
            {editableKeys.map(([key, val]) => (
              <div
                key={key}
                className="flex items-center justify-between gap-3 rounded-lg border border-slate-800/80 bg-[#090d14] px-3 py-2"
              >
                <div className="min-w-0">
                  <div className="truncate font-mono text-xs text-slate-200">{key}</div>
                </div>
                {typeof val === 'boolean' ? (
                  <Switch
                    checked={val}
                    onChange={(v) => setEdits((e) => ({ ...e, [key]: v }))}
                  />
                ) : (
                  <Input
                    type={typeof val === 'number' ? 'number' : 'text'}
                    value={String(val ?? '')}
                    onChange={(e) =>
                      setEdits((prev) => ({
                        ...prev,
                        [key]: typeof val === 'number' ? Number(e.target.value) : e.target.value,
                      }))
                    }
                    className="max-w-[200px] font-mono"
                  />
                )}
              </div>
            ))}
          </div>
        </Panel>
      )}

      {section === 'compatibility' && (
        <Panel>
          <PanelHeader
            icon={<ShieldCheck className="h-4 w-4 text-emerald-400" />}
            title="Tdarr Update Compatibility Monitor"
            subtitle={`Verifies all ${REQUIRED_API_PATHS.length} endpoints used by Tdarr Helm against live OpenAPI 3.0.3 schema on server v${status?.version || '?'}`}
            action={
              <Button size="xs" variant="secondary" onClick={() => refetchSpec()}>
                <RefreshCw className={`h-3.5 w-3.5 ${specFetching ? 'animate-spin' : ''}`} />{' '}
                Re-verify Now
              </Button>
            }
          />
          <div className="p-4 space-y-3">
            {driftReport ? (
              <>
                <div className="flex flex-wrap items-center gap-3 rounded-xl border border-slate-800 bg-[#090d14] p-3 text-xs">
                  <Badge
                    variant={
                      driftReport.okCount === driftReport.total ? 'emerald' : 'amber'
                    }
                  >
                    {driftReport.okCount} / {driftReport.total} endpoints verified
                  </Badge>
                  <span className="text-slate-400">
                    Server OpenAPI exposes{' '}
                    <strong className="text-slate-200">{driftReport.serverTotalPaths}</strong> total
                    paths · Engine:{' '}
                    <strong className="text-cyan-300">{status?.serverEngine || 'tdarr'}</strong>
                  </span>
                </div>

                <div className="grid grid-cols-1 gap-1.5 md:grid-cols-2">
                  {driftReport.rows.map((r) => (
                    <div
                      key={`${r.method}-${r.path}`}
                      className="flex items-center justify-between gap-2 rounded-lg border border-slate-800/80 bg-[#090d14] px-3 py-2 text-xs"
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-1.5">
                          <span className="font-mono text-[10px] uppercase text-cyan-400">
                            {r.method}
                          </span>
                          <span className="truncate font-mono text-slate-200">{r.path}</span>
                        </div>
                        <div className="text-[11px] text-slate-500">{r.feature}</div>
                      </div>
                      {r.ok ? (
                        <CheckCircle2 className="h-4 w-4 text-emerald-400 shrink-0" />
                      ) : (
                        <XCircle className="h-4 w-4 text-rose-400 shrink-0" />
                      )}
                    </div>
                  ))}
                </div>
              </>
            ) : (
              <div className="py-8 text-center text-xs text-slate-400">
                Loading OpenAPI schema…
              </div>
            )}
          </div>
        </Panel>
      )}

      {section === 'backups' && (
        <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
          <Panel>
            <PanelHeader
              icon={<Archive className="h-4 w-4 text-cyan-400" />}
              title={`Backups (${backups.length})`}
              action={
                <Button size="xs" variant="primary" onClick={() => createBackup.mutate()}>
                  <Plus className="h-3.5 w-3.5" /> Create Backup
                </Button>
              }
            />
            <div className="divide-y divide-slate-800/70">
              {backups.length === 0 ? (
                <div className="p-6 text-center text-xs text-slate-500">No backups found.</div>
              ) : (
                backups.map((b) => (
                  <div
                    key={b.name}
                    className="flex items-center justify-between gap-2 px-4 py-2.5 text-xs"
                  >
                    <div className="min-w-0">
                      <div className="truncate font-mono text-slate-200">{b.name}</div>
                      <div className="text-[11px] text-slate-500">
                        {b.size ? `${b.size} MB` : ''} · {formatTimestamp(b.statSync?.mtimeMs)}
                      </div>
                    </div>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={() => {
                        if (confirm(`Delete backup ${b.name}?`)) deleteBackup.mutate(b.name);
                      }}
                    >
                      <Trash2 className="h-3.5 w-3.5 text-rose-400" />
                    </Button>
                  </div>
                ))
              )}
            </div>
          </Panel>

          <Panel>
            <PanelHeader
              icon={<History className="h-4 w-4 text-violet-400" />}
              title={`Config History (${Array.isArray(configHistory) ? configHistory.length : 0})`}
              subtitle="Automatic configuration snapshots recorded by Tdarr"
            />
            <div className="divide-y divide-slate-800/70 max-h-96 overflow-y-auto">
              {!Array.isArray(configHistory) || configHistory.length === 0 ? (
                <div className="p-6 text-center text-xs text-slate-500">
                  No config snapshots available.
                </div>
              ) : (
                configHistory.slice(0, 20).map((entry: unknown, idx) => {
                  const obj = (entry || {}) as Record<string, unknown>;
                  const id = String(obj.id || obj._id || idx);
                  return (
                    <div
                      key={id}
                      className="flex items-center justify-between gap-2 px-4 py-2.5 text-xs"
                    >
                      <div className="min-w-0">
                        <div className="truncate font-mono text-slate-200">
                          {String(obj.label || obj.description || id)}
                        </div>
                        <div className="text-[11px] text-slate-500">
                          {obj.timestamp ? formatTimestamp(Number(obj.timestamp)) : ''}
                        </div>
                      </div>
                      <Button
                        size="xs"
                        variant="secondary"
                        onClick={async () => {
                          if (!confirm('Restore this config snapshot?')) return;
                          try {
                            await tdarrApi.restoreConfigHistory(id);
                            notify('success', 'Config restored');
                          } catch (e) {
                            notify('error', 'Restore failed', String(e));
                          }
                        }}
                      >
                        Restore
                      </Button>
                    </div>
                  );
                })
              )}
            </div>
          </Panel>
        </div>
      )}

      {section === 'tools' && (
        <div className="grid grid-cols-1 gap-4 md:grid-cols-2">
          <Panel>
            <PanelHeader
              icon={<Copy className="h-4 w-4 text-cyan-400" />}
              title="Duplicate Finder"
              subtitle="Scan indexed libraries for duplicate media files"
            />
            <div className="p-4 space-y-3">
              <Button
                variant="secondary"
                onClick={async () => {
                  try {
                    const res = await tdarrApi.findDuplicates('');
                    setDupResult(JSON.stringify(res, null, 2));
                    notify('info', 'Duplicate scan triggered');
                  } catch (e) {
                    notify('error', 'Duplicate scan failed', String(e));
                  }
                }}
              >
                Run Duplicate Scan
              </Button>
              {dupResult && (
                <pre className="max-h-56 overflow-auto rounded-lg border border-slate-800 bg-[#06080d] p-2.5 font-mono text-[11px] text-slate-300">
                  {dupResult}
                </pre>
              )}
            </div>
          </Panel>

          <Panel>
            <PanelHeader
              icon={<RotateCw className="h-4 w-4 text-amber-400" />}
              title="Server Control"
              subtitle={`Connected to Tdarr v${status?.version || '?'} (${status?.os || 'linux'})`}
            />
            <div className="p-4 space-y-3 text-xs text-slate-400">
              <p>
                Restarting Tdarr Server will briefly interrupt API connectivity while it boots back
                up.
              </p>
              <Button
                variant="danger"
                onClick={async () => {
                  if (!confirm('Restart Tdarr Server now?')) return;
                  try {
                    await tdarrApi.restartServer();
                    notify('warn', 'Tdarr Server restart triggered');
                  } catch (e) {
                    notify('error', 'Restart failed', String(e));
                  }
                }}
              >
                <RotateCw className="h-3.5 w-3.5" /> Restart Tdarr Server
              </Button>
            </div>
          </Panel>
        </div>
      )}
    </div>
  );
}
