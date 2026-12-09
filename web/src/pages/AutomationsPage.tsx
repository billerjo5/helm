import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Play, Plus, Trash2, Zap } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { AutomationRecord } from '../types/helm';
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

export function AutomationsPage() {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: automations = [] } = useQuery({
    queryKey: ['automations'],
    queryFn: helmApi.listAutomations,
    refetchInterval: 8000,
  });

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: integrations = [] } = useQuery({
    queryKey: ['integrations'],
    queryFn: helmApi.listIntegrations,
  });

  const [name, setName] = useState('');
  const [triggerType, setTriggerType] = useState<'manual' | 'interval' | 'event'>('interval');
  const [intervalMins, setIntervalMins] = useState(60);
  const [eventName, setEventName] = useState('on_job_completed');
  const [actionType, setActionType] = useState<
    | 'scan_library'
    | 'requeue_errors'
    | 'queue_health_checks'
    | 'http_webhook'
    | 'notify_integration'
  >('scan_library');
  const [targetLibraryId, setTargetLibraryId] = useState('');
  const [targetIntegrationId, setTargetIntegrationId] = useState('');
  const [webhookUrl, setWebhookUrl] = useState('');
  const [creating, setCreating] = useState(false);

  const handleCreate = async () => {
    if (!name.trim()) {
      notify('error', 'Automation name is required');
      return;
    }
    setCreating(true);
    try {
      const triggerConfig =
        triggerType === 'interval'
          ? { intervalSecs: Math.max(60, intervalMins * 60) }
          : triggerType === 'event'
            ? { event: eventName }
            : {};
      const actionConfig =
        actionType === 'http_webhook'
          ? { url: webhookUrl.trim(), eventName: 'helm.automation.triggered' }
          : actionType === 'notify_integration'
            ? { integrationId: targetIntegrationId, eventName: 'helm.automation.triggered' }
            : {};
      await helmApi.createAutomation({
        name: name.trim(),
        enabled: true,
        triggerType,
        triggerConfig,
        actionType,
        targetLibraryId:
          actionType === 'http_webhook' || actionType === 'notify_integration'
            ? null
            : targetLibraryId || null,
        actionConfig,
      });
      setName('');
      setWebhookUrl('');
      setTargetIntegrationId('');
      notify('success', 'Automation created');
      qc.invalidateQueries({ queryKey: ['automations'] });
    } catch (e) {
      notify('error', 'Create failed', e instanceof Error ? e.message : undefined);
    } finally {
      setCreating(false);
    }
  };

  const handleRunNow = async (a: AutomationRecord) => {
    try {
      const res = await helmApi.runAutomation(a.id);
      notify('success', `Ran "${a.name}"`, res.message);
      qc.invalidateQueries({ queryKey: ['automations'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['files'] });
    } catch (e) {
      notify('error', 'Automation failed', e instanceof Error ? e.message : undefined);
      qc.invalidateQueries({ queryKey: ['automations'] });
    }
  };

  const handleToggle = async (a: AutomationRecord) => {
    try {
      await helmApi.updateAutomation(a.id, { enabled: !a.enabled });
      qc.invalidateQueries({ queryKey: ['automations'] });
    } catch (e) {
      notify('error', 'Update failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDelete = async (a: AutomationRecord) => {
    if (!window.confirm(`Delete automation "${a.name}"?`)) return;
    try {
      await helmApi.deleteAutomation(a.id);
      notify('info', 'Automation deleted', a.name);
      qc.invalidateQueries({ queryKey: ['automations'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  return (
    <div className="space-y-5">
      {/* Create Form */}
      <Panel>
        <PanelHeader
          title="New Automation"
          subtitle="Run library scans, error retries, health sweeps, or HTTP webhooks on intervals, events, or demand"
          icon={<Zap className="h-4 w-4 text-amber-400" />}
        />
        <div className="p-4 grid grid-cols-1 md:grid-cols-3 gap-3">
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Name</label>
            <Input
              placeholder="Hourly Movie Scan"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </div>

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Trigger</label>
            <Select
              value={triggerType}
              onChange={(e) => setTriggerType(e.target.value as 'manual' | 'interval' | 'event')}
            >
              <option value="interval">Interval (Recurring)</option>
              <option value="event">Event Trigger</option>
              <option value="manual">Manual Only</option>
            </Select>
          </div>

          {triggerType === 'interval' && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Interval (minutes)</label>
              <Input
                type="number"
                min={1}
                value={intervalMins}
                onChange={(e) => setIntervalMins(Math.max(1, Number(e.target.value) || 60))}
              />
            </div>
          )}

          {triggerType === 'event' && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">On Event</label>
              <Select value={eventName} onChange={(e) => setEventName(e.target.value)}>
                <option value="on_job_completed">On Job Completed</option>
                <option value="on_job_failed">On Job Failed</option>
                <option value="on_scan_added">On New Files Scanned</option>
              </Select>
            </div>
          )}

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Action</label>
            <Select
              value={actionType}
              onChange={(e) =>
                setActionType(
                  e.target.value as
                    | 'scan_library'
                    | 'requeue_errors'
                    | 'queue_health_checks'
                    | 'http_webhook'
                    | 'notify_integration',
                )
              }
            >
              <option value="scan_library">Scan Library</option>
              <option value="requeue_errors">Requeue Failed Files</option>
              <option value="queue_health_checks">Queue Unscanned Health Checks</option>
              <option value="http_webhook">POST HTTP Webhook</option>
              <option value="notify_integration">Notify Integration (Sonarr/Radarr/Plex/…)</option>
            </Select>
          </div>

          {actionType === 'http_webhook' ? (
            <div className="md:col-span-2">
              <label className="block text-[11px] text-slate-400 mb-1">Webhook URL</label>
              <Input
                placeholder="https://hooks.example.com/helm"
                value={webhookUrl}
                onChange={(e) => setWebhookUrl(e.target.value)}
              />
            </div>
          ) : actionType === 'notify_integration' ? (
            <div className="md:col-span-2">
              <label className="block text-[11px] text-slate-400 mb-1">Target Integration</label>
              <Select
                value={targetIntegrationId}
                onChange={(e) => setTargetIntegrationId(e.target.value)}
              >
                <option value="">Select integration…</option>
                {integrations.map((i) => (
                  <option key={i.id} value={i.id}>
                    {i.name} ({i.kind})
                  </option>
                ))}
              </Select>
            </div>
          ) : (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Target Library</label>
              <Select
                value={targetLibraryId}
                onChange={(e) => setTargetLibraryId(e.target.value)}
              >
                <option value="">Select library…</option>
                {libraries.map((l) => (
                  <option key={l.id} value={l.id}>
                    {l.name}
                  </option>
                ))}
              </Select>
            </div>
          )}

          <div className="md:col-span-3 flex justify-end">
            <Button variant="primary" disabled={creating} onClick={handleCreate}>
              <Plus className="h-3.5 w-3.5" /> {creating ? 'Creating…' : 'Create Automation'}
            </Button>
          </div>
        </div>
      </Panel>

      {/* Automations List */}
      <Panel>
        <PanelHeader
          title="Configured Automations"
          subtitle={`${automations.length} total`}
          icon={<Zap className="h-4 w-4 text-cyan-400" />}
        />
        <div className="p-4 space-y-2.5">
          {automations.length === 0 ? (
            <EmptyState
              icon={<Zap className="h-5 w-5" />}
              title="No automations configured"
              description="Create an interval, event-driven, or on-demand automation above."
            />
          ) : (
            automations.map((a) => {
              const libName = libraries.find((l) => l.id === a.targetLibraryId)?.name;
              return (
                <div
                  key={a.id}
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-800 bg-[#090d14] px-4 py-3"
                >
                  <div className="min-w-0 space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-xs font-semibold text-slate-100">{a.name}</span>
                      <Badge variant="cyan">{a.triggerType}</Badge>
                      <Badge variant="violet">{a.actionType.replace(/_/g, ' ')}</Badge>
                      {libName && <Badge variant="neutral">{libName}</Badge>}
                      {a.lastStatus && (
                        <Badge variant={a.lastStatus === 'ok' ? 'emerald' : 'rose'}>
                          last: {a.lastStatus}
                        </Badge>
                      )}
                    </div>
                    {a.lastMessage && (
                      <div className="text-[11px] font-mono text-slate-400 truncate max-w-2xl">
                        {a.lastMessage}
                      </div>
                    )}
                  </div>

                  <div className="flex items-center gap-2 shrink-0">
                    <Switch checked={a.enabled} onChange={() => handleToggle(a)} />
                    <Button variant="secondary" size="xs" onClick={() => handleRunNow(a)}>
                      <Play className="h-3.5 w-3.5" /> Run Now
                    </Button>
                    <Button variant="danger" size="xs" onClick={() => handleDelete(a)}>
                      <Trash2 className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>
              );
            })
          )}
        </div>
      </Panel>
    </div>
  );
}
