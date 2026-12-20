import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  BookOpen,
  CheckCircle2,
  Eye,
  EyeOff,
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
import { McpSettingsPanel } from '../components/McpSettingsPanel';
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
    maskUrlByDefault: boolean;
    badge: 'cyan' | 'emerald' | 'amber' | 'violet' | 'neutral';
  }
> = {
  sonarr: {
    label: 'Sonarr',
    urlPlaceholder: 'http://127.0.0.1:8989',
    secretLabel: 'Sonarr API Key',
    secretPlaceholder: 'Paste X-Api-Key from Sonarr Settings → General',
    secretRequired: true,
    maskUrlByDefault: false,
    badge: 'cyan',
  },
  radarr: {
    label: 'Radarr',
    urlPlaceholder: 'http://127.0.0.1:7878',
    secretLabel: 'Radarr API Key',
    secretPlaceholder: 'Paste X-Api-Key from Radarr Settings → General',
    secretRequired: true,
    maskUrlByDefault: false,
    badge: 'amber',
  },
  plex: {
    label: 'Plex Media Server',
    urlPlaceholder: 'http://127.0.0.1:32400',
    secretLabel: 'X-Plex-Token',
    secretPlaceholder: 'Paste Plex authentication token',
    secretRequired: true,
    maskUrlByDefault: false,
    badge: 'amber',
  },
  jellyfin: {
    label: 'Jellyfin',
    urlPlaceholder: 'http://127.0.0.1:8096',
    secretLabel: 'Jellyfin API Key',
    secretPlaceholder: 'Paste API key from Dashboard → API Keys',
    secretRequired: true,
    maskUrlByDefault: false,
    badge: 'violet',
  },
  autoscan: {
    label: 'Autoscan / Plex Autoscan',
    urlPlaceholder: 'http://127.0.0.1:3030',
    secretLabel: 'Password / Webhook Key',
    secretPlaceholder: 'Autoscan password (Basic Auth) or Plex Autoscan key',
    secretRequired: false,
    maskUrlByDefault: false,
    badge: 'cyan',
  },
  discord: {
    label: 'Discord Webhook',
    urlPlaceholder: 'https://discord.com/api/webhooks/...',
    secretLabel: 'Optional Secret (unused)',
    secretPlaceholder: '',
    secretRequired: false,
    maskUrlByDefault: true,
    badge: 'violet',
  },
  slack: {
    label: 'Slack Incoming Webhook',
    urlPlaceholder: 'https://hooks.slack.com/services/...',
    secretLabel: 'Optional Secret (unused)',
    secretPlaceholder: '',
    secretRequired: false,
    maskUrlByDefault: true,
    badge: 'emerald',
  },
  apprise: {
    label: 'Apprise Adapter',
    urlPlaceholder: 'http://127.0.0.1:8000/notify',
    secretLabel: 'Optional Authorization Header',
    secretPlaceholder: 'Optional Bearer/Basic Authorization header',
    secretRequired: false,
    maskUrlByDefault: true,
    badge: 'cyan',
  },
  webhook: {
    label: 'Generic JSON Webhook',
    urlPlaceholder: 'https://hooks.example.com/helm',
    secretLabel: 'HMAC-SHA256 Signing Secret (optional)',
    secretPlaceholder: 'Optional secret sent as X-Helm-Signature-256',
    secretRequired: false,
    maskUrlByDefault: true,
    badge: 'neutral',
  },
};

const EVENT_GROUPS: { group: string; events: { id: string; label: string }[] }[] = [
  {
    group: 'System & Workers',
    events: [
      { id: 'on_server_started', label: 'Server Started' },
      { id: 'on_worker_connected', label: 'Worker Connected' },
      { id: 'on_worker_disconnected', label: 'Worker Disconnected' },
      { id: 'on_cache_full', label: 'Cache / Staging Full' },
      { id: 'on_update_ready', label: 'Server Update Ready' },
    ],
  },
  {
    group: 'Transcodes',
    events: [
      { id: 'on_transcode_success', label: 'Transcode Succeeded' },
      { id: 'on_transcode_failed', label: 'Transcode Failed' },
      { id: 'on_transcode_cancelled', label: 'Transcode Cancelled' },
    ],
  },
  {
    group: 'Health Checks',
    events: [
      { id: 'on_health_success', label: 'Health Check Succeeded' },
      { id: 'on_health_failed', label: 'Health Check Failed' },
      { id: 'on_health_cancelled', label: 'Health Check Cancelled' },
      { id: 'on_health_corrupted', label: 'Health Corrupted' },
    ],
  },
  {
    group: 'Review & Scans',
    events: [
      { id: 'on_staged', label: 'Staged Result Needs Review' },
      { id: 'on_scan_added', label: 'New Files Scanned' },
      { id: 'on_job_completed', label: 'Any Job Completed' },
      { id: 'on_job_failed', label: 'Any Job Failed' },
    ],
  },
];

function maskWebhookUrl(raw: string): string {
  if (!URL.canParse(raw)) return '••••••••';
  const url = new URL(raw);
  return ['http:', 'https:'].includes(url.protocol) ? `${url.origin}/••••••••` : '••••••••';
}

export function IntegrationsPage() {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: authStatus } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
  });
  const isAdmin =
    authStatus?.authEnabled === false || authStatus?.user?.role === 'admin';

  const integrationsQuery = useQuery({
    queryKey: ['integrations'],
    queryFn: helmApi.listIntegrations,
  });
  const integrations = integrationsQuery.data ?? [];

  const [modalOpen, setModalOpen] = useState(false);
  const [editing, setEditing] = useState<IntegrationRecord | null>(null);
  const [name, setName] = useState('');
  const [kind, setKind] = useState<IntegrationKind>('plex');
  const [url, setUrl] = useState('');
  const [revealModalUrl, setRevealModalUrl] = useState(false);
  const [revealedCardIds, setRevealedCardIds] = useState<Record<string, boolean>>({});
  const [showInstructions, setShowInstructions] = useState(false);
  const [apiKey, setApiKey] = useState('');
  const [events, setEvents] = useState<string[]>(['on_transcode_success']);
  const [customText, setCustomText] = useState('');
  const [plexSectionId, setPlexSectionId] = useState('all');
  const [sourcePrefix, setSourcePrefix] = useState('');
  const [targetPrefix, setTargetPrefix] = useState('');
  const [autoscanMode, setAutoscanMode] = useState('autoscan');
  const [autoscanUsername, setAutoscanUsername] = useState('');
  const [appriseUrls, setAppriseUrls] = useState('');
  const [arrCommand, setArrCommand] = useState('');
  const [saving, setSaving] = useState(false);
  const [testingId, setTestingId] = useState<string | null>(null);

  const openCreate = (presetKind: IntegrationKind = 'plex') => {
    setEditing(null);
    setName('');
    setKind(presetKind);
    setUrl('');
    setRevealModalUrl(!KIND_META[presetKind].maskUrlByDefault);
    setShowInstructions(false);
    setApiKey('');
    setEvents(
      presetKind === 'discord' || presetKind === 'slack' || presetKind === 'apprise'
        ? ['on_transcode_success', 'on_transcode_failed', 'on_staged']
        : ['on_job_completed'],
    );
    setCustomText('');
    setPlexSectionId('all');
    setSourcePrefix('');
    setTargetPrefix('');
    setAutoscanMode('autoscan');
    setAutoscanUsername('');
    setAppriseUrls('');
    setArrCommand('');
    setModalOpen(true);
  };

  const openEdit = (item: IntegrationRecord) => {
    setEditing(item);
    setName(item.name);
    setKind(item.kind);
    setUrl(item.url);
    // Always re-mask secret webhook URLs on reopen
    setRevealModalUrl(!(KIND_META[item.kind]?.maskUrlByDefault ?? false));
    setShowInstructions(false);
    setApiKey('');
    setEvents(item.events ?? []);
    setCustomText(String(item.config?.customText ?? ''));
    setPlexSectionId(String(item.config?.sectionId ?? 'all'));
    setSourcePrefix(String(item.config?.sourcePrefix ?? ''));
    setTargetPrefix(String(item.config?.targetPrefix ?? ''));
    setAutoscanMode(String(item.config?.mode ?? 'autoscan'));
    setAutoscanUsername(String(item.config?.username ?? ''));
    setAppriseUrls(String(item.config?.urls ?? ''));
    setArrCommand(String(item.config?.command ?? ''));
    setModalOpen(true);
  };

  const toggleEvent = (ev: string) => {
    setEvents((prev) => (prev.includes(ev) ? prev.filter((x) => x !== ev) : [...prev, ev]));
  };

  const toggleRevealCard = (id: string) => {
    setRevealedCardIds((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  const handleSave = async () => {
    if (!name.trim() || !url.trim()) {
      notify('error', 'Name and URL are required');
      return;
    }
    const config: Record<string, unknown> = {};
    if (kind === 'plex') {
      if (plexSectionId.trim()) config.sectionId = plexSectionId.trim();
      if (sourcePrefix.trim()) config.sourcePrefix = sourcePrefix.trim();
      if (targetPrefix.trim()) config.targetPrefix = targetPrefix.trim();
    }
    if (kind === 'autoscan') {
      config.mode = autoscanMode;
      if (autoscanUsername.trim()) config.username = autoscanUsername.trim();
      if (sourcePrefix.trim()) config.sourcePrefix = sourcePrefix.trim();
      if (targetPrefix.trim()) config.targetPrefix = targetPrefix.trim();
    }
    if (kind === 'apprise' && appriseUrls.trim()) {
      config.urls = appriseUrls.trim();
    }
    if ((kind === 'sonarr' || kind === 'radarr') && arrCommand.trim()) {
      config.command = arrCommand.trim();
    }
    if (
      (kind === 'discord' || kind === 'slack' || kind === 'webhook' || kind === 'apprise') &&
      customText.trim()
    ) {
      config.customText = customText.trim();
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
  const isNotificationKind =
    kind === 'discord' || kind === 'slack' || kind === 'webhook' || kind === 'apprise';

  return (
    <div className="space-y-5">
      <McpSettingsPanel canManage={isAdmin} />
      <Panel>
        <PanelHeader
          title="First-Class Integrations & Notifications"
          subtitle="Refresh Sonarr, Radarr, Plex, Jellyfin, and Autoscan or alert Discord, Slack, Apprise, and HMAC-signed webhooks"
          icon={<Plug className="h-4 w-4 text-cyan-400" />}
          action={
            isAdmin ? (
              <Button variant="primary" size="xs" onClick={() => openCreate('discord')}>
                <Plus className="h-3.5 w-3.5" /> Add Integration
              </Button>
            ) : (
              <Badge variant="neutral">Read-only (admin required)</Badge>
            )
          }
        />
        {isAdmin ? (
          <div className="p-4 flex flex-wrap gap-2">
            {(
              [
                'discord',
                'webhook',
                'slack',
                'apprise',
                'plex',
                'autoscan',
                'jellyfin',
                'sonarr',
                'radarr',
              ] as IntegrationKind[]
            ).map((k) => (
              <Button key={k} variant="secondary" size="xs" onClick={() => openCreate(k)}>
                <Plus className="h-3 w-3 text-cyan-300" /> {KIND_META[k].label}
              </Button>
            ))}
          </div>
        ) : (
          <div className="p-4 text-xs text-slate-400">
            Admin permissions are required to add, modify, or test integrations.
          </div>
        )}
      </Panel>

      <Panel>
        <PanelHeader
          title={integrationsQuery.data ? `Configured Integrations (${integrations.length})` : 'Configured Integrations'}
          subtitle="Webhook URLs are masked by default. Signed webhooks send X-Helm-Signature-256."
        />
        <div className="p-4">
          {integrationsQuery.isPending ? (
            <p role="status" className="text-xs text-slate-400">Loading integrations…</p>
          ) : integrationsQuery.isError ? (
            <div className="flex items-center gap-2 text-xs">
              <p role="alert" className="text-rose-300">Could not load integrations. {integrationsQuery.error.message}</p>
              <Button size="xs" onClick={() => void integrationsQuery.refetch()}>Retry</Button>
            </div>
          ) : integrations.length === 0 ? (
            <EmptyState
              icon={<Plug className="h-7 w-7 text-slate-500" />}
              title="No integrations configured"
              description="Connect Discord, Slack, Apprise, HMAC-signed webhooks, Plex, Autoscan, Jellyfin, Sonarr, or Radarr to automate refreshes and alerts."
              action={
                isAdmin ? (
                  <Button variant="primary" size="sm" onClick={() => openCreate('discord')}>
                    <Plus className="h-3.5 w-3.5" /> Add First Integration
                  </Button>
                ) : undefined
              }
            />
          ) : (
            <div className="grid grid-cols-1 lg:grid-cols-2 gap-3">
              {integrations.map((item) => {
                const km = KIND_META[item.kind] ?? KIND_META.webhook;
                const shouldMask = km.maskUrlByDefault && (!isAdmin || !revealedCardIds[item.id]);
                const shownUrl = shouldMask ? maskWebhookUrl(item.url) : item.url;
                const itemCustomText =
                  typeof item.config?.customText === 'string' ? item.config.customText : '';

                return (
                  <div
                    key={item.id}
                    className="rounded-xl border border-slate-800 bg-inset p-4 flex flex-col justify-between gap-3"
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
                          <div className="flex items-center gap-1.5 mt-1">
                            <span className="text-[11px] font-mono text-slate-400 truncate">
                              {shownUrl}
                            </span>
                            {km.maskUrlByDefault && isAdmin && (
                              <button
                                type="button"
                                onClick={() => toggleRevealCard(item.id)}
                                className="shrink-0 text-slate-400 hover:text-cyan-300 cursor-pointer"
                                title={shouldMask ? 'Reveal webhook URL' : 'Mask webhook URL'}
                                aria-label={shouldMask ? 'Reveal webhook URL' : 'Mask webhook URL'}
                              >
                                {shouldMask ? (
                                  <Eye className="h-3.5 w-3.5" />
                                ) : (
                                  <EyeOff className="h-3.5 w-3.5" />
                                )}
                              </button>
                            )}
                          </div>
                          {itemCustomText && (
                            <div className="text-[11px] text-slate-400 whitespace-pre-line mt-1 rounded border border-slate-800/80 bg-panel px-2 py-1">
                              {itemCustomText}
                            </div>
                          )}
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
        open={modalOpen && isAdmin}
        onClose={() => setModalOpen(false)}
        title={editing ? `Edit Integration: ${editing.name}` : 'Add Integration'}
        maxWidth="max-w-2xl"
      >
        <div className="space-y-3.5 text-xs">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Display Name</label>
              <Input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder={kind === 'discord' ? 'Discord Alerts' : 'Plex Main'}
              />
            </div>
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Integration Type</label>
              <Select
                value={kind}
                onChange={(e) => {
                  const next = e.target.value as IntegrationKind;
                  setKind(next);
                  setRevealModalUrl(!KIND_META[next].maskUrlByDefault);
                }}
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
            <div className="flex items-center justify-between mb-1">
              <label className="text-[11px] text-slate-400">Endpoint / Webhook URL</label>
              <div className="flex items-center gap-2">
                {meta.maskUrlByDefault && (
                  <button
                    type="button"
                    onClick={() => setRevealModalUrl((v) => !v)}
                    className="inline-flex items-center gap-1 text-[11px] text-cyan-300 hover:text-cyan-200 cursor-pointer"
                  >
                    {revealModalUrl ? (
                      <>
                        <EyeOff className="h-3 w-3" /> Mask URL
                      </>
                    ) : (
                      <>
                        <Eye className="h-3 w-3" /> Reveal URL
                      </>
                    )}
                  </button>
                )}
                <button
                  type="button"
                  onClick={() => setShowInstructions((v) => !v)}
                  className="inline-flex items-center gap-1 text-[11px] text-slate-300 hover:text-cyan-200 cursor-pointer"
                >
                  <BookOpen className="h-3 w-3" />
                  {showInstructions ? 'Hide Setup Instructions' : 'Setup Instructions'}
                </button>
              </div>
            </div>
            <Input
              type={meta.maskUrlByDefault && !revealModalUrl ? 'password' : 'text'}
              value={url}
              onChange={(e) => setUrl(e.target.value)}
              placeholder={meta.urlPlaceholder}
              className="font-mono"
            />
            {showInstructions && (
              <div className="mt-2 rounded-lg border border-cyan-500/30 bg-cyan-500/5 p-3 text-[11px] text-slate-300 space-y-1.5">
                {kind === 'discord' ? (
                  <>
                    <div className="font-semibold text-cyan-200">Discord Webhook Setup</div>
                    <ol className="list-decimal list-inside space-y-1 text-slate-300">
                      <li>Open your Discord server and go to Server Settings → Integrations → Webhooks.</li>
                      <li>Click New Webhook, choose the destination alert channel, and click Copy Webhook URL.</li>
                      <li>Paste the URL above (stored masked by default), optionally add deployment context text, select events, and click Test.</li>
                    </ol>
                  </>
                ) : kind === 'webhook' ? (
                  <>
                    <div className="font-semibold text-cyan-200">Signed Outgoing Webhook Verification</div>
                    <p>
                      Helm sends JSON envelopes with <code className="font-mono">X-Helm-Event</code> and,
                      when a signing secret is set, <code className="font-mono">X-Helm-Signature-256: sha256=&lt;hex&gt;</code>{' '}
                      computed as HMAC-SHA256 over the raw UTF-8 request body.
                    </p>
                  </>
                ) : kind === 'autoscan' ? (
                  <>
                    <div className="font-semibold text-cyan-200">Autoscan &amp; Plex Autoscan Setup</div>
                    <p>
                      Use <strong>Autoscan</strong> mode for <code className="font-mono">POST /triggers/manual?dir=...</code>{' '}
                      with optional Basic Auth or API key, or <strong>Plex Autoscan</strong> mode for legacy webhook JSON posts.
                      Configure storage prefixes when Helm and Plex mount media at different paths.
                    </p>
                  </>
                ) : (
                  <>
                    <div className="font-semibold text-cyan-200">{meta.label} Setup</div>
                    <p>
                      Enter the base URL reachable from the Helm server and supply the required API token/key.
                      Use the Test button after saving to confirm connectivity.
                    </p>
                  </>
                )}
              </div>
            )}
          </div>

          {(meta.secretRequired || kind === 'webhook' || kind === 'autoscan' || kind === 'apprise') && (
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

          {isNotificationKind && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Custom Deployment Context Text (optional, multi-line — included on every enabled alert)
              </label>
              <textarea
                rows={2}
                value={customText}
                onChange={(e) => setCustomText(e.target.value)}
                placeholder={'Cluster: homelab-media\nRegion: rack-01'}
                className="w-full rounded-lg border border-slate-700 bg-canvas px-3 py-1.5 text-xs text-slate-100 placeholder:text-slate-500 focus:border-cyan-500 focus:outline-none font-mono"
              />
            </div>
          )}

          {kind === 'apprise' && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Apprise Target URLs (optional comma/newline list forwarded to Apprise API)
              </label>
              <Input
                value={appriseUrls}
                onChange={(e) => setAppriseUrls(e.target.value)}
                placeholder="discord://webhook_id/webhook_token"
                className="font-mono"
              />
            </div>
          )}

          {kind === 'plex' && (
            <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5">
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">
                  Plex Section ID (<span className="font-mono">all</span> or numeric)
                </label>
                <Input
                  value={plexSectionId}
                  onChange={(e) => setPlexSectionId(e.target.value)}
                  placeholder="all"
                  className="font-mono"
                />
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Helm Path Prefix</label>
                <Input
                  value={sourcePrefix}
                  onChange={(e) => setSourcePrefix(e.target.value)}
                  placeholder="/mnt/media"
                  className="font-mono"
                />
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Plex Path Prefix</label>
                <Input
                  value={targetPrefix}
                  onChange={(e) => setTargetPrefix(e.target.value)}
                  placeholder="/data/media"
                  className="font-mono"
                />
              </div>
            </div>
          )}

          {kind === 'autoscan' && (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Autoscan Protocol</label>
                <Select value={autoscanMode} onChange={(e) => setAutoscanMode(e.target.value)}>
                  <option value="autoscan">Autoscan (/triggers/manual?dir=...)</option>
                  <option value="plex_autoscan">Plex Autoscan (POST JSON)</option>
                </Select>
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">
                  Basic Auth Username (optional)
                </label>
                <Input
                  value={autoscanUsername}
                  onChange={(e) => setAutoscanUsername(e.target.value)}
                  placeholder="autoscan"
                  className="font-mono"
                />
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Helm Path Prefix</label>
                <Input
                  value={sourcePrefix}
                  onChange={(e) => setSourcePrefix(e.target.value)}
                  placeholder="/mnt/media"
                  className="font-mono"
                />
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Target Path Prefix</label>
                <Input
                  value={targetPrefix}
                  onChange={(e) => setTargetPrefix(e.target.value)}
                  placeholder="/media"
                  className="font-mono"
                />
              </div>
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

          <div className="space-y-2.5">
            <label className="block text-[11px] text-slate-400">
              Automatic Event Subscriptions
            </label>
            {EVENT_GROUPS.map((grp) => (
              <div key={grp.group} className="space-y-1">
                <div className="text-[10px] uppercase tracking-wider text-slate-500 font-semibold">
                  {grp.group}
                </div>
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-1.5">
                  {grp.events.map((ev) => {
                    const checked = events.includes(ev.id);
                    return (
                      <button
                        key={ev.id}
                        type="button"
                        onClick={() => toggleEvent(ev.id)}
                        className={`flex items-center justify-between rounded-lg border px-2.5 py-1.5 text-left transition-colors cursor-pointer ${
                          checked
                            ? 'border-cyan-500/40 bg-cyan-500/10 text-cyan-200'
                            : 'border-slate-800 bg-inset text-slate-400 hover:border-slate-700'
                        }`}
                      >
                        <span>{ev.label}</span>
                        <span className="font-mono text-[10px] opacity-75">{ev.id}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            ))}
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
