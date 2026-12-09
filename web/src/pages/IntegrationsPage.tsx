import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  CheckCircle2,
  Pencil,
  Plug,
  Plus,
  Send,
  Trash2,
  XCircle,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type { IntegrationKind, IntegrationRecord } from '../types/helm';
import {
  Badge,
  Button,
  EmptyState,
  Input,
  Modal,
  Panel,
  PanelHeader,
  Select,
  Switch,
} from '../components/ui';
import { useToast } from '../components/Toast';
import { formatRelativeTime } from '../lib/format';

const KIND_META: Record<
  IntegrationKind,
  {
    label: string;
    urlPlaceholder: string;
    secretLabel: string;
    secretPlaceholder: string;
    secretRequired: boolean;
    badge: 'cyan' | 'emerald' | 'amber' | 'violet' | 'neutral';
  }
> = {
  sonarr: {
    label: 'Sonarr',
    urlPlaceholder: 'http://127.0.0.1:8989',
    secretLabel: 'Sonarr API Key',
    secretPlaceholder: 'Paste X-Api-Key from Sonarr Settings → General',
    secretRequired: true,
    badge: 'cyan',
  },
  radarr: {
    label: 'Radarr',
    urlPlaceholder: 'http://127.0.0.1:7878',
    secretLabel: 'Radarr API Key',
    secretPlaceholder: 'Paste X-Api-Key from Radarr Settings → General',
    secretRequired: true,
    badge: 'amber',
  },
  plex: {
    label: 'Plex Media Server',
    urlPlaceholder: 'http://127.0.0.1:32400',
    secretLabel: 'X-Plex-Token',
    secretPlaceholder: 'Paste Plex authentication token',
    secretRequired: true,
    badge: 'amber',
  },
  jellyfin: {
    label: 'Jellyfin',
    urlPlaceholder: 'http://127.0.0.1:8096',
    secretLabel: 'Jellyfin API Key',
    secretPlaceholder: 'Paste API key from Dashboard → API Keys',
    secretRequired: true,
    badge: 'violet',
  },
  discord: {
    label: 'Discord Webhook',
    urlPlaceholder: 'https://discord.com/api/webhooks/...',
    secretLabel: 'Optional Secret (unused)',
    secretPlaceholder: '',
    secretRequired: false,
    badge: 'violet',
  },
  slack: {
    label: 'Slack Incoming Webhook',
    urlPlaceholder: 'https://hooks.slack.com/services/...',
    secretLabel: 'Optional Secret (unused)',
    secretPlaceholder: '',
    secretRequired: false,
    badge: 'emerald',
  },
  webhook: {
    label: 'Generic JSON Webhook',
    urlPlaceholder: 'https://hooks.example.com/helm',
    secretLabel: 'HMAC-SHA256 Signing Secret (optional)',
    secretPlaceholder: 'Optional secret sent as X-Helm-Signature-256',
    secretRequired: false,
    badge: 'neutral',
  },
};

const AVAILABLE_EVENTS: { id: string; label: string }[] = [
  { id: 'on_job_completed', label: 'Transcode Completed' },
  { id: 'on_staged', label: 'File Staged for Review' },
  { id: 'on_job_failed', label: 'Job Failed' },
  { id: 'on_health_corrupted', label: 'Health Corrupted' },
  { id: 'on_scan_added', label: 'New Files Scanned' },
];

export function IntegrationsPage() {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: authStatus } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
  });
  const isAdmin =
    !authStatus?.authEnabled || authStatus?.user?.role === 'admin' || !authStatus?.user;

  const { data: integrations = [] } = useQuery({
    queryKey: ['integrations'],
    queryFn: helmApi.listIntegrations,
  });

  const [modalOpen, setModalOpen] = useState(false);
  const [editing, setEditing] = useState<IntegrationRecord | null>(null);
  const [name, setName] = useState('');
  const [kind, setKind] = useState<IntegrationKind>('plex');
  const [url, setUrl] = useState('');
  const [apiKey, setApiKey] = useState('');
  const [events, setEvents] = useState<string[]>(['on_job_completed']);
  const [plexSectionId, setPlexSectionId] = useState('all');
  const [arrCommand, setArrCommand] = useState('');
  const [saving, setSaving] = useState(false);
  const [testingId, setTestingId] = useState<string | null>(null);

  const openCreate = (presetKind: IntegrationKind = 'plex') => {
    setEditing(null);
    setName('');
    setKind(presetKind);
    setUrl('');
    setApiKey('');
    setEvents(['on_job_completed']);
    setPlexSectionId('all');
    setArrCommand('');
    setModalOpen(true);
  };

  const openEdit = (item: IntegrationRecord) => {
    setEditing(item);
    setName(item.name);
    setKind(item.kind);
    setUrl(item.url);
    setApiKey('');
    setEvents(item.events ?? []);
    setPlexSectionId(String(item.config?.sectionId ?? 'all'));
    setArrCommand(String(item.config?.command ?? ''));
    setModalOpen(true);
  };

  const toggleEvent = (ev: string) => {
    setEvents((prev) => (prev.includes(ev) ? prev.filter((x) => x !== ev) : [...prev, ev]));
  };

  const handleSave = async () => {
    if (!name.trim() || !url.trim()) {
      notify('error', 'Name and URL are required');
      return;
    }
    const config: Record<string, unknown> = {};
    if (kind === 'plex' && plexSectionId.trim()) {
      config.sectionId = plexSectionId.trim();
    }
    if ((kind === 'sonarr' || kind === 'radarr') && arrCommand.trim()) {
      config.command = arrCommand.trim();
    }
    setSaving(true);
    try {
      if (editing) {
        await helmApi.updateIntegration(editing.id, {
          name: name.trim(),
          kind,
          url: url.trim(),
          ...(apiKey.trim() ? { apiKey: apiKey.trim() } : {}),
          events,
          config,
        });
        notify('success', 'Integration updated', name.trim());
      } else {
        await helmApi.createIntegration({
          name: name.trim(),
          kind,
          enabled: true,
          url: url.trim(),
          apiKey: apiKey.trim(),
          events,
          config,
        });
        notify('success', 'Integration added', name.trim());
      }
      setModalOpen(false);
      qc.invalidateQueries({ queryKey: ['integrations'] });
    } catch (e) {
      notify('error', 'Save failed', e instanceof Error ? e.message : undefined);
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async (item: IntegrationRecord) => {
    setTestingId(item.id);
    try {
      const res = await helmApi.testIntegration(item.id);
      if (res.ok) {
        notify('success', `${item.name}: OK (${res.durationMs}ms)`, res.message);
      } else {
        notify('error', `${item.name}: Test Failed`, res.message);
      }
      qc.invalidateQueries({ queryKey: ['integrations'] });
    } catch (e) {
      notify('error', 'Test failed', e instanceof Error ? e.message : undefined);
    } finally {
      setTestingId(null);
    }
  };

  const handleToggle = async (item: IntegrationRecord) => {
    try {
      await helmApi.updateIntegration(item.id, { enabled: !item.enabled });
      qc.invalidateQueries({ queryKey: ['integrations'] });
    } catch (e) {
      notify('error', 'Update failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDelete = async (item: IntegrationRecord) => {
    if (!window.confirm(`Delete integration "${item.name}"?`)) return;
    try {
      await helmApi.deleteIntegration(item.id);
      notify('info', 'Integration deleted', item.name);
      qc.invalidateQueries({ queryKey: ['integrations'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const meta = KIND_META[kind];

  return (
    <div className="space-y-5">
      <Panel>
        <PanelHeader
          title="First-Class Integrations"
          subtitle="Automatically refresh Sonarr, Radarr, Plex, and Jellyfin or alert Discord, Slack, and HMAC-signed webhooks"
          icon={<Plug className="h-4 w-4 text-cyan-400" />}
          action={
            isAdmin ? (
              <Button variant="primary" size="xs" onClick={() => openCreate('plex')}>
                <Plus className="h-3.5 w-3.5" /> Add Integration
              </Button>
            ) : (
              <Badge variant="neutral">Read-only (admin required)</Badge>
            )
          }
        />
        {isAdmin ? (
          <div className="p-4 flex flex-wrap gap-2">
            {(['plex', 'jellyfin', 'sonarr', 'radarr', 'discord', 'slack', 'webhook'] as IntegrationKind[]).map(
              (k) => (
                <Button key={k} variant="secondary" size="xs" onClick={() => openCreate(k)}>
                  <Plus className="h-3 w-3 text-cyan-300" /> {KIND_META[k].label}
                </Button>
              ),
            )}
          </div>
        ) : (
          <div className="p-4 text-xs text-slate-400">
            Admin permissions are required to add, modify, or test integrations.
          </div>
        )}
      </Panel>

      <Panel>
        <PanelHeader
          title={`Configured Integrations (${integrations.length})`}
          subtitle="Secrets are stored server-side and never returned in plaintext; also callable from Flow Studio's 'Notify Integration' block"
        />
        <div className="p-4">
          {integrations.length === 0 ? (
            <EmptyState
              icon={<Plug className="h-7 w-7 text-slate-500" />}
              title="No integrations configured"
              description="Connect Plex, Jellyfin, Sonarr, Radarr, Discord, Slack, or custom webhooks to trigger refreshes and notifications automatically."
              action={
                isAdmin ? (
                  <Button variant="primary" size="sm" onClick={() => openCreate('plex')}>
                    <Plus className="h-3.5 w-3.5" /> Add First Integration
                  </Button>
                ) : undefined
              }
            />
          ) : (
            <div className="grid grid-cols-1 lg:grid-cols-2 gap-3">
              {integrations.map((item) => {
                const km = KIND_META[item.kind] ?? KIND_META.webhook;
                return (
                  <div
                    key={item.id}
                    className="rounded-xl border border-slate-800 bg-[#090d14] p-4 flex flex-col justify-between gap-3"
                  >
                    <div className="space-y-2">
                      <div className="flex items-start justify-between gap-2">
                        <div className="min-w-0">
                          <div className="flex items-center gap-2 flex-wrap">
                            <span className="text-sm font-semibold text-slate-100 truncate">
                              {item.name}
                            </span>
                            <Badge variant={km.badge}>{km.label}</Badge>
                            {item.hasApiKey && (
                              <Badge variant="neutral" className="font-mono">
                                key {item.apiKeyHint ?? '••••'}
                              </Badge>
                            )}
                          </div>
                          <div className="text-[11px] font-mono text-slate-400 truncate mt-1">
                            {item.url}
                          </div>
                        </div>
                        {isAdmin ? (
                          <Switch checked={item.enabled} onChange={() => handleToggle(item)} />
                        ) : (
                          <Badge variant={item.enabled ? 'emerald' : 'neutral'}>
                            {item.enabled ? 'Enabled' : 'Disabled'}
                          </Badge>
                        )}
                      </div>

                      <div className="flex flex-wrap gap-1">
                        {item.events.length === 0 ? (
                          <span className="text-[11px] text-slate-500">
                            Manual / Flow-only (no automatic event subscriptions)
                          </span>
                        ) : (
                          item.events.map((ev) => (
                            <Badge key={ev} variant="neutral" className="font-mono">
                              {ev}
                            </Badge>
                          ))
                        )}
                      </div>

                      {item.lastStatus && (
                        <div className="flex items-center gap-2 text-[11px] text-slate-400">
                          <Badge variant={item.lastStatus === 'ok' ? 'emerald' : 'rose'}>
                            {item.lastStatus === 'ok' ? (
                              <CheckCircle2 className="h-3 w-3" />
                            ) : (
                              <XCircle className="h-3 w-3" />
                            )}
                            {item.lastStatus}
                          </Badge>
                          <span className="truncate font-mono">{item.lastMessage}</span>
                          {item.lastTriggeredAt && (
                            <span className="shrink-0 text-slate-500">
                              {formatRelativeTime(item.lastTriggeredAt)}
                            </span>
                          )}
                        </div>
                      )}
                    </div>

                    {isAdmin && (
                      <div className="flex items-center justify-end gap-1.5 border-t border-slate-800/80 pt-2.5">
                        <Button
                          variant="emerald"
                          size="xs"
                          disabled={testingId === item.id}
                          onClick={() => handleTest(item)}
                        >
                          <Send className="h-3.5 w-3.5" />
                          {testingId === item.id ? 'Testing…' : 'Test'}
                        </Button>
                        <Button variant="secondary" size="xs" onClick={() => openEdit(item)}>
                          <Pencil className="h-3.5 w-3.5" /> Edit
                        </Button>
                        <Button variant="danger" size="xs" onClick={() => handleDelete(item)}>
                          <Trash2 className="h-3.5 w-3.5" />
                        </Button>
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      </Panel>

      <Modal
        open={modalOpen}
        onClose={() => setModalOpen(false)}
        title={editing ? `Edit Integration: ${editing.name}` : 'Add Integration'}
        maxWidth="max-w-xl"
      >
        <div className="space-y-3.5 text-xs">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Display Name</label>
              <Input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="Plex Main"
              />
            </div>
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Integration Type</label>
              <Select
                value={kind}
                onChange={(e) => setKind(e.target.value as IntegrationKind)}
              >
                {Object.entries(KIND_META).map(([k, v]) => (
                  <option key={k} value={k}>
                    {v.label}
                  </option>
                ))}
              </Select>
            </div>
          </div>

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Endpoint / Base URL</label>
            <Input
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder={meta.urlPlaceholder}
              className="font-mono"
            />
          </div>

          {(meta.secretRequired || kind === 'webhook') && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                {meta.secretLabel}
                {editing?.hasApiKey && (
                  <span className="ml-2 text-slate-500 font-mono">
                    (leave blank to keep existing {editing.apiKeyHint})
                  </span>
                )}
              </label>
              <Input
                type="password"
                value={apiKey}
                onChange={(e) => setApiKey(e.target.value)}
                placeholder={meta.secretPlaceholder}
                className="font-mono"
              />
            </div>
          )}

          {kind === 'plex' && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Plex Section ID (optional — default <span className="font-mono">all</span>)
              </label>
              <Input
                value={plexSectionId}
                onChange={(e) => setPlexSectionId(e.target.value)}
                placeholder="all"
                className="font-mono"
              />
            </div>
          )}

          {(kind === 'sonarr' || kind === 'radarr') && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Command Override (optional — default{' '}
                <span className="font-mono">
                  {kind === 'sonarr' ? 'RescanSeries' : 'RescanMovie'}
                </span>
                )
              </label>
              <Input
                value={arrCommand}
                onChange={(e) => setArrCommand(e.target.value)}
                placeholder={kind === 'sonarr' ? 'RescanSeries' : 'RescanMovie'}
                className="font-mono"
              />
            </div>
          )}

          <div>
            <label className="block text-[11px] text-slate-400 mb-1.5">
              Automatic Event Subscriptions
            </label>
            <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
              {AVAILABLE_EVENTS.map((ev) => {
                const checked = events.includes(ev.id);
                return (
                  <button
                    key={ev.id}
                    type="button"
                    onClick={() => toggleEvent(ev.id)}
                    className={`flex items-center justify-between rounded-lg border px-2.5 py-2 text-left transition-colors cursor-pointer ${
                      checked
                        ? 'border-cyan-500/40 bg-cyan-500/10 text-cyan-200'
                        : 'border-slate-800 bg-[#090d14] text-slate-400 hover:border-slate-700'
                    }`}
                  >
                    <span>{ev.label}</span>
                    <span className="font-mono text-[10px] opacity-75">{ev.id}</span>
                  </button>
                );
              })}
            </div>
          </div>

          <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
            <Button variant="ghost" onClick={() => setModalOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" disabled={saving} onClick={handleSave}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Create Integration'}
            </Button>
          </div>
        </div>
      </Modal>
    </div>
  );
}
