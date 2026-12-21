import { apiUrl } from '../lib/runtime';
import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Clock, History, Play, Plus, Trash2, Zap } from 'lucide-react';
import { helmApi } from '../api/helm';
import { AutomationHistory } from '../components/AutomationHistory';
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

type TriggerKind = 'manual' | 'interval' | 'cron' | 'startup' | 'event';
type ActionKind =
  | 'scan_library'
  | 'requeue_errors'
  | 'queue_health_checks'
  | 'run_flow'
  | 'http_webhook'
  | 'notify_integration';

function runStatusVariant(status: string): 'emerald' | 'rose' | 'cyan' | 'amber' | 'neutral' {
  switch (status) {
    case 'ok':
      return 'emerald';
    case 'running':
      return 'cyan';
    case 'skipped_overlap':
      return 'amber';
    case 'error':
      return 'rose';
    default:
      return 'neutral';
  }
}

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

  const { data: flows = [] } = useQuery({
    queryKey: ['flows'],
    queryFn: helmApi.listFlows,
  });

  const { data: nodes = [] } = useQuery({
    queryKey: ['nodes'],
    queryFn: helmApi.listNodes,
  });

  const { data: integrations = [] } = useQuery({
    queryKey: ['integrations'],
    queryFn: helmApi.listIntegrations,
  });

  const [selectedRunAutoId, setSelectedRunAutoId] = useState<string>('');
  const { data: runs = [] } = useQuery({
    queryKey: ['automation-runs', selectedRunAutoId],
    queryFn: () => helmApi.listAutomationRuns(selectedRunAutoId || undefined, 40),
    refetchInterval: 5000,
  });

  const [name, setName] = useState('');
  const [triggerType, setTriggerType] = useState<TriggerKind>('cron');
  const [intervalMins, setIntervalMins] = useState(60);
  const [cronExpr, setCronExpr] = useState('0 2 * * *');
  const [eventName, setEventName] = useState('on_job_completed');
  const [actionType, setActionType] = useState<ActionKind>('run_flow');
  const [selectedLibraryIds, setSelectedLibraryIds] = useState<string[]>([]);
  const [selectedNodeIds, setSelectedNodeIds] = useState<string[]>([]);
  const [selectedFlowId, setSelectedFlowId] = useState('');
  const [fileScope, setFileScope] = useState<'queued' | 'all' | 'errors' | 'unprocessed'>('queued');
  const [allowOverlap, setAllowOverlap] = useState(false);
  const [targetIntegrationId, setTargetIntegrationId] = useState('');
  const [webhookUrl, setWebhookUrl] = useState('');
  const [creating, setCreating] = useState(false);
  const [editing, setEditing] = useState<AutomationRecord>();
  const [onStartup, setOnStartup] = useState(false);
  const [immediate, setImmediate] = useState(false);
  const [bypassSlots, setBypassSlots] = useState(false);
  const [bypassStaging, setBypassStaging] = useState(false);
  const [executionMode, setExecutionMode] = useState('files');
  const [payload, setPayload] = useState('{}');
  const [frequency, setFrequency] = useState(2);
  const [unit, setUnit] = useState('hours');

  function loadRule(rule?: AutomationRecord) {
    const trigger = rule?.triggerConfig ?? {};
    const config = rule?.actionConfig ?? {};
    setEditing(rule);
    setName(rule?.name ?? '');
    setTriggerType(rule?.triggerType ?? 'cron');
    setCronExpr(String(trigger.cron ?? trigger.expression ?? '0 2 * * *'));
    setOnStartup(trigger.runOnStartup === true);
    setEventName(String(trigger.event ?? 'on_job_completed'));
    setIntervalMins(Number(trigger.intervalSecs ?? 3600) / 60);
    setActionType(rule?.actionType ?? 'run_flow');
    setSelectedFlowId(rule?.flowId ?? '');
    setSelectedLibraryIds(Array.from(new Set([
      ...(rule?.targetLibraryId ? [rule.targetLibraryId] : []), ...(rule?.targetLibraryIds ?? []),
    ])));
    setSelectedNodeIds(rule?.targetNodeIds ?? []);
    setWebhookUrl(String(config.url ?? ''));
    setTargetIntegrationId(String(config.integrationId ?? ''));
    setFileScope((config.fileScope === 'all_eligible' ? 'all' : config.fileScope === 'error'
      ? 'errors' : config.fileScope ?? 'queued') as typeof fileScope);
    setAllowOverlap(rule?.allowOverlap ?? false);
    setExecutionMode(String(config.executionMode ?? 'files'));
    setPayload(JSON.stringify(config.payload ?? {}, null, 2));
    setImmediate(config.executeImmediately === true);
    setBypassSlots(config.bypassWorkerLimits === true);
    setBypassStaging(config.bypassStagedFileLimit === true);
    if (rule) document.getElementById('automation-editor')?.scrollIntoView({ block: 'start' });
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      notify('success', 'Copied');
    } catch { window.prompt('Copy this text', text); }
  }

  const toggleId = (list: string[], id: string, setter: (v: string[]) => void) => {
    setter(list.includes(id) ? list.filter((x) => x !== id) : [...list, id]);
  };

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
          : triggerType === 'cron'
            ? { cron: cronExpr.trim(), runOnStartup: onStartup }
            : triggerType === 'event'
              ? { event: eventName }
              : {};
      const actionConfig =
        actionType === 'http_webhook'
          ? { url: webhookUrl.trim(), eventName: 'helm.automation.triggered' }
          : actionType === 'notify_integration'
            ? { integrationId: targetIntegrationId, eventName: 'helm.automation.triggered' }
            : actionType === 'run_flow'
              ? { fileScope, executionMode, payload: JSON.parse(payload || '{}'), executeImmediately: immediate,
                bypassWorkerLimits: immediate && bypassSlots, bypassStagedFileLimit: immediate && bypassStaging }
              : {};
      const needsLib =
        actionType === 'scan_library' ||
        actionType === 'requeue_errors' ||
        actionType === 'queue_health_checks' ||
        actionType === 'run_flow';
      const body = {
        name: name.trim(),
        triggerType,
        triggerConfig: { ...(editing?.triggerType === triggerType && editing.triggerConfig), ...triggerConfig },
        actionType,
        targetLibraryId: needsLib ? selectedLibraryIds[0] ?? null : null,
        targetLibraryIds: needsLib ? selectedLibraryIds : [],
        targetNodeIds: actionType === 'run_flow' ? selectedNodeIds : [],
        flowId: actionType === 'run_flow' ? selectedFlowId || null : null,
        actionConfig: { ...(editing?.actionType === actionType && editing.actionConfig), ...actionConfig },
        allowOverlap,
      };
      if (editing) await helmApi.updateAutomation(editing.id, body);
      else await helmApi.createAutomation(body);
      notify('success', editing ? 'Automation updated' : 'Automation created');
      loadRule();
      qc.invalidateQueries({ queryKey: ['automations'] });
    } catch (e) {
      notify('error', 'Save failed', e instanceof Error ? e.message : undefined);
    } finally {
      setCreating(false);
    }
  };

  const handleRunNow = async (a: AutomationRecord, targets?: Record<string, string>) => {
    try {
      const res = await helmApi.runAutomation(a.id, targets);
      notify(
        res.run?.status === 'skipped_overlap' ? 'info' : 'success',
        `Ran "${a.name}"`,
        res.message,
      );
      qc.invalidateQueries({ queryKey: ['automations'] });
      qc.invalidateQueries({ queryKey: ['automation-runs'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['files'] });
    } catch (e) {
      notify('error', 'Automation failed', e instanceof Error ? e.message : undefined);
      qc.invalidateQueries({ queryKey: ['automations'] });
      qc.invalidateQueries({ queryKey: ['automation-runs'] });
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
      if (editing?.id === a.id) loadRule();
      if (selectedRunAutoId === a.id) setSelectedRunAutoId('');
      qc.invalidateQueries({ queryKey: ['automations'] });
      qc.invalidateQueries({ queryKey: ['automation-runs'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const needsLibraries =
    actionType === 'scan_library' ||
    actionType === 'requeue_errors' ||
    actionType === 'queue_health_checks' ||
    actionType === 'run_flow';

  return (
    <div id="automation-editor" className="space-y-5">
      {/* Create Form */}
      <Panel>
        <PanelHeader
          title={editing ? 'Edit automation' : 'New automation'}
          subtitle="Run a chosen Flow, scan libraries, retry errors, sweep health checks, or notify webhooks on cron, startup, interval, event, or API demand"
          icon={<Zap className="h-4 w-4 text-amber-400" />}
        />
        <div className="p-4 grid grid-cols-1 md:grid-cols-3 gap-3">
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Name</label>
            <Input
              placeholder="Nightly HEVC Flow"
              value={name}
              onChange={(e) => setName(e.target.value)}
            />
          </div>

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Trigger</label>
            <Select
              value={triggerType}
              onChange={(e) => setTriggerType(e.target.value as TriggerKind)}
            >
              <option value="cron">Cron Schedule (Local Time)</option>
              <option value="interval">Interval (Recurring)</option>
              <option value="startup">On Server Startup</option>
              <option value="event">Event Trigger</option>
              <option value="manual">Manual / API Only</option>
            </Select>
          </div>

          {triggerType === 'cron' && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Cron Expression (min hour dom month dow)
              </label>
              <Input
                placeholder="0 2 * * *"
                value={cronExpr}
                onChange={(e) => setCronExpr(e.target.value)}
                className="font-mono"
              />
              <div className="my-2 flex flex-wrap items-center gap-1 text-xs">
                Every
                <div className="w-16"><Input type="number" aria-label="Cron frequency" min={1}
                  max={unit === 'hours' ? 23 : 59} value={frequency} onChange={e => setFrequency(Number(e.target.value))} /></div>
                <div><Select aria-label="Cron unit" value={unit} onChange={e => setUnit(e.target.value)}>
                  <option value="minutes">minutes</option><option value="hours">hours</option>
                </Select></div>
                <Button variant="secondary" size="xs" disabled={!Number.isInteger(frequency) || frequency < 1 || frequency >= (unit === 'hours' ? 24 : 60)}
                  onClick={() => setCronExpr(unit === 'minutes' ? `*/${frequency} * * * *` : `0 */${frequency} * * *`)}>Build cron</Button>
              </div>
              <label className="flex items-center gap-2 text-xs text-slate-300">
                <Switch checked={onStartup} onChange={setOnStartup} /> Also run on startup
              </label>
              <div className="mt-1 flex flex-wrap gap-1">
                {['@hourly', '@daily', '0 2 * * *', '*/30 * * * *'].map((preset) => (
                  <button
                    key={preset}
                    type="button"
                    onClick={() => setCronExpr(preset)}
                    className="rounded border border-slate-700 bg-slate-900/70 px-1.5 py-0.5 text-[10px] font-mono text-slate-300 hover:border-cyan-500/50 hover:text-cyan-300"
                  >
                    {preset}
                  </button>
                ))}
              </div>
            </div>
          )}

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
              onChange={(e) => setActionType(e.target.value as ActionKind)}
            >
              <option value="run_flow">Run Selected Flow</option>
              <option value="scan_library">Scan Library</option>
              <option value="requeue_errors">Requeue Failed Files</option>
              <option value="queue_health_checks">Queue Unscanned Health Checks</option>
              <option value="http_webhook">POST HTTP Webhook</option>
              <option value="notify_integration">Notify Integration (Sonarr/Radarr/Plex/…)</option>
            </Select>
          </div>

          {actionType === 'run_flow' && (
            <>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Flow to Execute</label>
                <Select value={selectedFlowId} onChange={(e) => setSelectedFlowId(e.target.value)}>
                  <option value="">Select flow…</option>
                  {flows.map((f) => (
                    <option key={f.id} value={f.id}>
                      {f.name} (v{f.version})
                    </option>
                  ))}
                </Select>
              </div>
              <label className="block text-[11px] text-slate-400">Execution
                <Select value={executionMode} onChange={e => {
                  setExecutionMode(e.target.value);
                  if (e.target.value !== 'files') setImmediate(false);
                }}>
                  <option value="files">Process files</option>
                  <option value="per_library">Notify once per library</option>
                  <option value="per_node">Notify per library and node</option>
                </Select>
              </label>
              {executionMode === 'files' ? <div>
                <label className="block text-[11px] text-slate-400 mb-1">File Scope</label>
                <Select
                  value={fileScope}
                  onChange={(e) =>
                    setFileScope(e.target.value as 'queued' | 'all' | 'errors' | 'unprocessed')
                  }
                >
                  <option value="queued">Queued files only</option>
                  <option value="unprocessed">Queued + Error files</option>
                  <option value="errors">Error files only</option>
                  <option value="all">All eligible files (re-run completed/skipped)</option>
                </Select>
              </div> : <p className="text-xs text-slate-400">
                Runs on the server with eligible node context, even for empty libraries.
                Use variables, checks and notifications only. No media is processed.
              </p>}
            </>
          )}

          {actionType === 'http_webhook' && (
            <div className="md:col-span-2">
              <label className="block text-[11px] text-slate-400 mb-1">Webhook URL</label>
              <Input
                placeholder="https://hooks.example.com/helm"
                value={webhookUrl}
                onChange={(e) => setWebhookUrl(e.target.value)}
              />
            </div>
          )}

          {actionType === 'notify_integration' && (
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
          )}

          {needsLibraries && (
            <div className="md:col-span-3">
              <label className="block text-[11px] text-slate-400 mb-1">
                Target Libraries ({selectedLibraryIds.length} selected)
              </label>
              <div className="flex flex-wrap gap-1.5">
                {libraries.map((l) => {
                  const active = selectedLibraryIds.includes(l.id);
                  return (
                    <button
                      key={l.id}
                      type="button"
                      onClick={() => toggleId(selectedLibraryIds, l.id, setSelectedLibraryIds)}
                      className={`rounded-lg border px-2.5 py-1 text-xs transition-colors ${
                        active
                          ? 'border-cyan-500/60 bg-cyan-500/15 text-cyan-200'
                          : 'border-slate-800 bg-inset text-slate-400 hover:text-slate-200'
                      }`}
                    >
                      {l.name}
                    </button>
                  );
                })}
                {libraries.length === 0 && (
                  <span className="text-xs text-slate-500">No libraries configured yet.</span>
                )}
              </div>
            </div>
          )}

          {actionType === 'run_flow' && (
            <div className="md:col-span-3">
              <label className="block text-[11px] text-slate-400 mb-1">
                Target Worker Nodes (leave empty for any eligible node)
              </label>
              <div className="flex flex-wrap gap-1.5">
                {nodes.map((n) => {
                  const active = selectedNodeIds.includes(n.id);
                  return (
                    <button
                      key={n.id}
                      type="button"
                      onClick={() => toggleId(selectedNodeIds, n.id, setSelectedNodeIds)}
                      className={`rounded-lg border px-2.5 py-1 text-xs transition-colors ${
                        active
                          ? 'border-violet-500/60 bg-violet-500/15 text-violet-200'
                          : 'border-slate-800 bg-inset text-slate-400 hover:text-slate-200'
                      }`}
                    >
                      {n.name} {n.isEmbedded ? '(embedded)' : ''}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          {actionType === 'run_flow' && (
            <div className="md:col-span-3 space-y-3 text-xs text-slate-300">
              <label className="block">Default payload (JSON object)
                <textarea className="mt-1 w-full rounded border border-slate-700 bg-inset p-2 font-mono"
                  rows={3} value={payload} onChange={e => setPayload(e.target.value)} />
              </label>
              {executionMode === 'files' && <label className="flex items-center gap-2">
                <Switch checked={immediate} onChange={setImmediate} />
                Prioritize immediately · unclaimed items expire after five minutes
              </label>}
              {immediate && <div className="space-y-2 pl-4">
                <label className="flex items-center gap-2">
                  <Switch checked={bypassSlots} onChange={setBypassSlots} /> Allow one extra transcode slot per class
                </label>
                <label className="flex items-center gap-2">
                  <Switch checked={bypassStaging} onChange={setBypassStaging} /> Bypass pending output count limits
                </label>
                <p className="text-amber-300">Disk reserves, shared GPU limits and paused workers still apply.</p>
              </div>}
            </div>
          )}
          <details className="md:col-span-3 text-xs text-slate-400">
            <summary className="cursor-pointer text-cyan-300">Automation guide</summary>
            <p className="mt-2">Cron uses server time. Leave the node selection empty to use any eligible node.
              A Flow processes matching indexed files across the chosen libraries, including paused libraries.
              Manual overrides narrow the saved targets for one run. Read a payload key such as mode with
              <code>{' {{var.automation.payload.mode}}'}</code> in a Flow. Avoid storing credentials in payloads.</p>
          </details>
          <div className="md:col-span-3 flex flex-wrap items-center justify-between gap-3 pt-1 border-t border-slate-800/70">
            <label className="flex items-center gap-2 text-xs text-slate-300">
              <Switch checked={allowOverlap} onChange={setAllowOverlap} />
              <span>
                Allow overlapping runs{' '}
                <span className="text-slate-500">
                  (off prevents a new trigger while an earlier run is still active)
                </span>
              </span>
            </label>
            {editing && <Button variant="secondary" disabled={creating} onClick={() => loadRule()}>Cancel edit</Button>}
            <Button variant="primary" disabled={creating} onClick={handleCreate}>
              <Plus className="h-3.5 w-3.5" /> {creating ? 'Saving…' : editing ? 'Save changes' : 'Create automation'}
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
              description="Create a cron, startup, interval, event-driven, or on-demand automation above."
            />
          ) : (
            automations.map((a) => {
              const libIds = Array.from(new Set([
                ...(a.targetLibraryId ? [a.targetLibraryId] : []), ...(a.targetLibraryIds ?? []),
              ]));
              const libNames = libIds
                .map((id) => libraries.find((l) => l.id === id)?.name)
                .filter(Boolean);
              const flowName = a.flowId ? flows.find((f) => f.id === a.flowId)?.name : null;
              const nodeNames = (a.targetNodeIds ?? [])
                .map((id) => nodes.find((n) => n.id === id)?.name ?? id);
              const cronText =
                a.triggerType === 'cron'
                  ? String(a.triggerConfig?.cron ?? a.triggerConfig?.expression ?? '')
                  : null;
              return (
                <div
                  key={a.id}
                  className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-800 bg-inset px-4 py-3"
                >
                  <div className="min-w-0 space-y-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="text-xs font-semibold text-slate-100">{a.name}</span>
                      <Badge variant="cyan">
                        {a.triggerType}
                        {cronText ? `: ${cronText}` : ''}
                      </Badge>
                      <Badge variant="violet">{a.actionType.replace(/_/g, ' ')}</Badge>
                      {flowName && <Badge variant="emerald">Flow: {flowName}</Badge>}
                      {libNames.length > 0 && (
                        <Badge variant="neutral">{libNames.join(', ')}</Badge>
                      )}
                      {nodeNames.length > 0 && (
                        <Badge variant="neutral">Nodes: {nodeNames.join(', ')}</Badge>
                      )}
                      {a.allowOverlap && <Badge variant="amber">overlap ok</Badge>}
                      {a.lastStatus && (
                        <Badge variant={runStatusVariant(a.lastStatus)}>
                          last: {a.lastStatus}
                        </Badge>
                      )}
                    </div>
                    {a.actionType === 'run_flow' && (
                      <details className="pt-1 text-xs text-slate-300">
                        <summary className="cursor-pointer text-cyan-300">Run with narrower targets</summary>
                        <form className="mt-2 flex flex-wrap items-end gap-2" onSubmit={event => {
                          event.preventDefault();
                          const data = new FormData(event.currentTarget);
                          const libraryId = String(data.get('libraryId') || '');
                          const nodeId = String(data.get('nodeId') || '');
                          if (!libraryId && !nodeId) {
                            notify('error', 'Choose a library or node for this run');
                            return;
                          }
                          const targets: Record<string, string> = {};
                          if (libraryId) targets.libraryId = libraryId;
                          if (nodeId) targets.nodeId = nodeId;
                          void handleRunNow(a, targets);
                        }}>
                          <label>Library<Select name="libraryId">
                            <option value="">All configured</option>
                            {libraries.filter(l => libIds.includes(l.id)).map(l =>
                              <option key={l.id} value={l.id}>{l.name}</option>)}
                          </Select></label>
                          <label>Node<Select name="nodeId">
                            <option value="">Any configured</option>
                            {nodes.filter(n => !a.targetNodeIds?.length || a.targetNodeIds.includes(n.id)).map(n =>
                              <option key={n.id} value={n.id}>{n.name} ({n.status})</option>)}
                          </Select></label>
                          <button type="submit" className="rounded bg-cyan-900 px-3 py-2">Run once</button>
                        </form>
                        <p className="mt-1 text-slate-400">Saved targets stay unchanged. Work waits for an eligible worker.</p>
                      </details>
                    )}
                    <div className="flex flex-wrap items-center gap-1 text-xs text-slate-400">
                      <span>Last run {a.lastRunAt ? new Date(a.lastRunAt).toLocaleString() : 'never'}</span>
                      <Button size="xs" variant="ghost" disabled={creating} onClick={() => loadRule(a)}>Edit</Button>
                      <Button size="xs" variant="ghost" onClick={() => copy(a.id)}>Copy ID</Button>
                      <Button size="xs" variant="ghost" onClick={() => copy(
                        `curl --fail -X POST -H "X-API-Key: $HELM_API_KEY" '${window.location.origin}${apiUrl('/api/v1')}/automations/${encodeURIComponent(a.id)}/run'`
                      )}>Copy API command</Button>
                    </div>
                    {a.lastMessage && (
                      <div className="text-[11px] font-mono text-slate-400 truncate max-w-2xl">
                        {a.lastMessage}
                      </div>
                    )}
                  </div>

                  <div className="flex items-center gap-2 shrink-0">
                    <Switch checked={a.enabled} onChange={() => handleToggle(a)} />
                    <Button
                      variant={selectedRunAutoId === a.id ? 'primary' : 'ghost'}
                      size="xs"
                      onClick={() =>
                        setSelectedRunAutoId((prev) => (prev === a.id ? '' : a.id))
                      }
                    >
                      <History className="h-3.5 w-3.5" /> Runs
                    </Button>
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

      {/* Per-Run History */}
      <Panel>
        <PanelHeader
          title="Automation Run History"
          subtitle={
            selectedRunAutoId
              ? `Filtered to "${automations.find((a) => a.id === selectedRunAutoId)?.name ?? selectedRunAutoId}"`
              : 'Most recent runs across all automations'
          }
          icon={<Clock className="h-4 w-4 text-emerald-400" />}
          action={
            selectedRunAutoId ? (
              <Button variant="ghost" size="xs" onClick={() => setSelectedRunAutoId('')}>
                Show All
              </Button>
            ) : undefined
          }
        />
        <div className="p-4">
          <AutomationHistory rules={automations} runs={runs} />
        </div>
      </Panel>
    </div>
  );
}
