import React, { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Clock,
  Edit3,
  ExternalLink,
  Play,
  Plus,
  Trash2,
  Workflow,
  X,
  Zap,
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
  Textarea,
} from '../components/ui';
import { useToast } from '../components/Toast';
import { formatRelativeTime, generateId } from '../lib/format';
import type { AutomationDoc } from '../types/tdarr';

export function AutomationsPage({ onOpenFlow }: { onOpenFlow: (flowId: string) => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [editing, setEditing] = useState<AutomationDoc | null>(null);
  const [payloadText, setPayloadText] = useState('{}');

  const { data: automations = [] } = useQuery({
    queryKey: ['automations'],
    queryFn: tdarrApi.getAutomations,
    refetchInterval: 5000,
  });

  const { data: flows = [] } = useQuery({
    queryKey: ['flows'],
    queryFn: tdarrApi.getFlows,
  });

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: tdarrApi.getLibraries,
  });

  const { data: nodesMap } = useQuery({
    queryKey: ['nodes'],
    queryFn: tdarrApi.getNodes,
  });
  const nodes = Object.values(nodesMap || {});

  const runMutation = useMutation({
    mutationFn: (auto: AutomationDoc) =>
      tdarrApi.runAutomation({
        configId: auto._id,
        executeImmediately: true,
        bypassWorkerLimits: auto.bypassWorkerLimits ?? true,
        bypassStagedFileLimit: auto.bypassStagedFileLimit ?? false,
      }),
    onSuccess: (_, auto) => {
      qc.invalidateQueries({ queryKey: ['automations'] });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('success', `Triggered "${auto.name}"`);
    },
    onError: (e) => notify('error', 'Failed to run automation', String(e)),
  });

  const openEditor = (auto?: AutomationDoc) => {
    const base: AutomationDoc = auto
      ? structuredClone(auto)
      : {
          _id: generateId(10),
          name: 'New Automation',
          flowId: flows[0]?._id || '',
          libraryIds: libraries[0] ? [libraries[0]._id] : [],
          targetNodeNames: nodes[0] ? [nodes[0].nodeName] : [],
          targetNodeIds: [],
          cronEnabled: false,
          cronExpression: '',
          runOnStartup: false,
          executeImmediately: true,
          bypassWorkerLimits: true,
          bypassStagedFileLimit: false,
          defaultPayload: {},
        };
    setEditing(base);
    setPayloadText(JSON.stringify(base.defaultPayload || {}, null, 2));
  };

  const saveEditor = async () => {
    if (!editing) return;
    let parsedPayload: Record<string, unknown> = {};
    try {
      parsedPayload = payloadText.trim() ? JSON.parse(payloadText) : {};
    } catch {
      notify('error', 'Invalid JSON in Default Payload');
      return;
    }

    const exists = automations.some((a) => a._id === editing._id);
    const obj: AutomationDoc = { ...editing, defaultPayload: parsedPayload };
    try {
      if (exists) {
        await tdarrApi.crudPatch('AutomationsJSONDB', obj._id, obj);
      } else {
        await tdarrApi.crudInsert('AutomationsJSONDB', obj._id, obj);
      }
      qc.invalidateQueries({ queryKey: ['automations'] });
      setEditing(null);
      notify('success', exists ? 'Automation updated' : 'Automation created');
    } catch (e) {
      notify('error', 'Save failed', String(e));
    }
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h1 className="text-base font-semibold text-slate-100">Automations</h1>
          <p className="text-xs text-slate-400">
            On-demand and cron-scheduled Flow executions with custom payloads
          </p>
        </div>
        <Button variant="primary" onClick={() => openEditor()}>
          <Plus className="h-3.5 w-3.5" /> New Automation
        </Button>
      </div>

      {automations.length === 0 ? (
        <Panel>
          <EmptyState
            icon={<Zap className="h-6 w-6" />}
            title="No automations configured"
            description="Create an automation to run any Tdarr Flow on demand or on a cron schedule."
            action={
              <Button variant="primary" onClick={() => openEditor()}>
                <Plus className="h-3.5 w-3.5" /> New Automation
              </Button>
            }
          />
        </Panel>
      ) : (
        <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
          {automations.map((auto) => {
            const flow = flows.find((f) => f._id === auto.flowId);
            return (
              <Panel key={auto._id} className="flex flex-col">
                <PanelHeader
                  icon={<Zap className="h-4 w-4 text-amber-400" />}
                  title={
                    <div className="flex items-center gap-2">
                      <span>{auto.name}</span>
                      {auto.isRunning && <Badge variant="cyan">Running</Badge>}
                      {auto.cronEnabled && <Badge variant="emerald">Cron</Badge>}
                    </div>
                  }
                  subtitle={`ID: ${auto._id}`}
                  action={
                    <Button
                      size="xs"
                      variant="primary"
                      onClick={() => runMutation.mutate(auto)}
                    >
                      <Play className="h-3 w-3" /> Run Now
                    </Button>
                  }
                />
                <div className="p-3.5 space-y-2.5 text-xs flex-1">
                  <div className="flex items-center justify-between">
                    <span className="text-slate-400">Flow</span>
                    <button
                      onClick={() => onOpenFlow(auto.flowId)}
                      className="inline-flex items-center gap-1 font-mono text-violet-300 hover:underline cursor-pointer"
                    >
                      <Workflow className="h-3 w-3" />
                      {flow?.name || auto.flowId}
                      <ExternalLink className="h-3 w-3" />
                    </button>
                  </div>
                  <div className="flex items-center justify-between">
                    <span className="text-slate-400">Target Nodes</span>
                    <span className="font-mono text-slate-200">
                      {auto.targetNodeNames?.length ? auto.targetNodeNames.join(', ') : 'Any'}
                    </span>
                  </div>
                  <div className="flex items-center justify-between">
                    <span className="text-slate-400">Cron</span>
                    <span className="font-mono text-slate-300">
                      {auto.cronEnabled ? auto.cronExpression || 'Enabled' : 'Manual only'}
                    </span>
                  </div>
                  <div className="flex items-center justify-between">
                    <span className="text-slate-400">Last Run</span>
                    <span className="font-mono text-slate-400 flex items-center gap-1">
                      <Clock className="h-3 w-3" /> {formatRelativeTime(auto.lastRunTime)}
                    </span>
                  </div>
                </div>
                <div className="flex items-center justify-between border-t border-slate-800/80 px-3.5 py-2">
                  <div className="flex gap-1.5">
                    {auto.bypassWorkerLimits && <Badge variant="neutral">Bypass limits</Badge>}
                    {auto.executeImmediately && <Badge variant="neutral">Immediate</Badge>}
                  </div>
                  <div className="flex items-center gap-1">
                    <Button size="xs" variant="ghost" onClick={() => openEditor(auto)}>
                      <Edit3 className="h-3.5 w-3.5" /> Edit
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      onClick={async () => {
                        if (!confirm(`Delete automation "${auto.name}"?`)) return;
                        try {
                          await tdarrApi.crudRemoveOne('AutomationsJSONDB', auto._id);
                          qc.invalidateQueries({ queryKey: ['automations'] });
                          notify('warn', 'Automation deleted');
                        } catch (e) {
                          notify('error', 'Delete failed', String(e));
                        }
                      }}
                    >
                      <Trash2 className="h-3.5 w-3.5 text-rose-400" />
                    </Button>
                  </div>
                </div>
              </Panel>
            );
          })}
        </div>
      )}

      {/* Edit / Create Modal */}
      {editing && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4">
          <div className="w-full max-w-xl rounded-xl border border-slate-700/80 bg-[#0d1119] shadow-2xl overflow-hidden">
            <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
              <h3 className="text-sm font-semibold text-slate-100">Configure Automation</h3>
              <button
                onClick={() => setEditing(null)}
                className="text-slate-400 hover:text-slate-100 cursor-pointer"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="p-4 space-y-3 max-h-[75vh] overflow-y-auto">
              <div>
                <label className="mb-1 block text-[11px] font-medium text-slate-400">Name</label>
                <Input
                  value={editing.name}
                  onChange={(e) => setEditing({ ...editing, name: e.target.value })}
                />
              </div>
              <div>
                <label className="mb-1 block text-[11px] font-medium text-slate-400">Flow</label>
                <Select
                  value={editing.flowId}
                  onChange={(e) => setEditing({ ...editing, flowId: e.target.value })}
                >
                  <option value="">Select a flow…</option>
                  {flows.map((f) => (
                    <option key={f._id} value={f._id}>
                      {f.name} ({f._id})
                    </option>
                  ))}
                </Select>
              </div>
              <div className="grid grid-cols-2 gap-3">
                <div>
                  <label className="mb-1 block text-[11px] font-medium text-slate-400">
                    Cron Expression
                  </label>
                  <Input
                    value={editing.cronExpression || ''}
                    onChange={(e) => setEditing({ ...editing, cronExpression: e.target.value })}
                    placeholder="0 3 * * *"
                    className="font-mono"
                  />
                </div>
                <div className="flex items-end pb-1">
                  <Switch
                    checked={!!editing.cronEnabled}
                    onChange={(v) => setEditing({ ...editing, cronEnabled: v })}
                    label="Cron Enabled"
                  />
                </div>
              </div>
              <div className="flex flex-wrap gap-4 pt-1">
                <Switch
                  checked={!!editing.bypassWorkerLimits}
                  onChange={(v) => setEditing({ ...editing, bypassWorkerLimits: v })}
                  label="Bypass Worker Limits"
                />
                <Switch
                  checked={!!editing.executeImmediately}
                  onChange={(v) => setEditing({ ...editing, executeImmediately: v })}
                  label="Execute Immediately"
                />
              </div>
              <div>
                <label className="mb-1 block text-[11px] font-medium text-slate-400">
                  Default Payload (JSON)
                </label>
                <Textarea
                  rows={5}
                  value={payloadText}
                  onChange={(e) => setPayloadText(e.target.value)}
                  className="font-mono"
                />
              </div>
            </div>
            <div className="flex items-center justify-end gap-2 border-t border-slate-800 px-4 py-3 bg-[#090d14]">
              <Button variant="ghost" onClick={() => setEditing(null)}>
                Cancel
              </Button>
              <Button variant="primary" onClick={saveEditor}>
                Save Automation
              </Button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
