import React, { useMemo, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Code2, Copy, DownloadCloud, Puzzle, Save, Search, Workflow, X } from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import { Badge, Button, EmptyState, Input, Panel, Textarea } from '../components/ui';
import { useToast } from '../components/Toast';
import type { ClassicPluginInfo, FlowPluginSchema } from '../types/tdarr';

export function PluginsPage() {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [kind, setKind] = useState<'flow' | 'classic'>('flow');
  const [source, setSource] = useState<'Community' | 'Local'>('Community');
  const [search, setSearch] = useState('');
  const [selectedFlowPlugin, setSelectedFlowPlugin] = useState<FlowPluginSchema | null>(null);
  const [editingClassic, setEditingClassic] = useState<{
    plugin: ClassicPluginInfo;
    source: 'Community' | 'Local';
    code: string;
  } | null>(null);

  const { data: flowPlugins = [] } = useQuery({
    queryKey: ['flow-plugins', source],
    queryFn: () => tdarrApi.searchFlowPlugins(source, ''),
    enabled: kind === 'flow',
  });

  const { data: classicPlugins = [] } = useQuery({
    queryKey: ['classic-plugins', source],
    queryFn: () => tdarrApi.searchClassicPlugins(source, ''),
    enabled: kind === 'classic',
  });

  const updateAll = useMutation({
    mutationFn: tdarrApi.updatePlugins,
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ['flow-plugins'] });
      qc.invalidateQueries({ queryKey: ['classic-plugins'] });
      notify('success', 'Community plugins updated from Tdarr repo');
    },
    onError: (e) => notify('error', 'Plugin update failed', String(e)),
  });

  const filteredFlow = useMemo(() => {
    const q = search.trim().toLowerCase();
    return flowPlugins.filter((p) => {
      if (!q) return true;
      return `${p.name} ${p.pluginName} ${p.description || ''} ${p.tags || ''} ${p.categoryFolder || ''}`
        .toLowerCase()
        .includes(q);
    });
  }, [flowPlugins, search]);

  const filteredClassic = useMemo(() => {
    const q = search.trim().toLowerCase();
    return classicPlugins.filter((p) => {
      if (!q) return true;
      return `${p.id} ${p.Name || ''} ${p.Description || ''} ${p.Tags || ''}`
        .toLowerCase()
        .includes(q);
    });
  }, [classicPlugins, search]);

  const openClassicCode = async (plugin: ClassicPluginInfo) => {
    try {
      const res = await tdarrApi.readPluginText(source, plugin.id);
      const code =
        typeof res === 'string'
          ? res
          : typeof res?.text === 'string'
            ? res.text
            : JSON.stringify(res, null, 2);
      setEditingClassic({ plugin, source, code });
    } catch (e) {
      notify('error', 'Could not read plugin source', String(e));
    }
  };

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2">
          <div className="flex items-center gap-1 rounded-xl border border-slate-800 bg-[#0d1119] p-1">
            <button
              onClick={() => setKind('flow')}
              className={`flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium cursor-pointer ${
                kind === 'flow'
                  ? 'bg-violet-500/15 text-violet-200 border border-violet-500/35'
                  : 'text-slate-400 hover:text-slate-200 border border-transparent'
              }`}
            >
              <Workflow className="h-3.5 w-3.5" /> Flow Plugins
            </button>
            <button
              onClick={() => setKind('classic')}
              className={`flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium cursor-pointer ${
                kind === 'classic'
                  ? 'bg-cyan-500/15 text-cyan-200 border border-cyan-500/35'
                  : 'text-slate-400 hover:text-slate-200 border border-transparent'
              }`}
            >
              <Puzzle className="h-3.5 w-3.5" /> Classic Plugins
            </button>
          </div>

          <div className="flex items-center gap-1 rounded-xl border border-slate-800 bg-[#0d1119] p-1">
            {(['Community', 'Local'] as const).map((s) => (
              <button
                key={s}
                onClick={() => setSource(s)}
                className={`rounded-lg px-2.5 py-1.5 text-xs font-medium cursor-pointer ${
                  source === s
                    ? 'bg-slate-800 text-slate-100'
                    : 'text-slate-400 hover:text-slate-200'
                }`}
              >
                {s}
              </button>
            ))}
          </div>
        </div>

        <div className="flex items-center gap-2">
          <div className="relative w-64">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
            <Input
              value={search}
              onChange={(e) => setSearch(e.target.value)}
              placeholder="Search plugins…"
              className="pl-8"
            />
          </div>
          <Button
            variant="secondary"
            disabled={updateAll.isPending}
            onClick={() => updateAll.mutate()}
          >
            <DownloadCloud className="h-3.5 w-3.5 text-cyan-400" /> Update Community
          </Button>
        </div>
      </div>

      {kind === 'flow' ? (
        filteredFlow.length === 0 ? (
          <Panel>
            <EmptyState
              icon={<Workflow className="h-5 w-5" />}
              title={`No ${source.toLowerCase()} flow plugins found`}
              description="Try another search query or switch between Community and Local."
            />
          </Panel>
        ) : (
          <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2 xl:grid-cols-3">
            {filteredFlow.map((p) => (
              <Panel
                key={`${p.sourceRepo}-${p.pluginName}-${p.version}`}
                className="p-3.5 hover:border-slate-700 transition-colors cursor-pointer"
              >
                <div onClick={() => setSelectedFlowPlugin(p)}>
                  <div className="flex items-start justify-between gap-2">
                    <div className="min-w-0">
                      <div className="truncate text-sm font-semibold text-slate-100">{p.name}</div>
                      <div className="truncate font-mono text-[11px] text-slate-500">
                        {p.pluginName} · v{p.version}
                      </div>
                    </div>
                    <Badge variant="violet">{p.categoryFolder || 'plugin'}</Badge>
                  </div>
                  <p className="mt-2 line-clamp-2 text-xs text-slate-400">
                    {p.description || 'No description'}
                  </p>
                  <div className="mt-2.5 flex items-center gap-2 text-[11px] font-mono text-slate-500">
                    <span>{p.inputs?.length ?? 0} inputs</span>
                    <span>·</span>
                    <span>{p.outputs?.length ?? 1} outputs</span>
                  </div>
                </div>
              </Panel>
            ))}
          </div>
        )
      ) : filteredClassic.length === 0 ? (
        <Panel>
          <EmptyState
            icon={<Puzzle className="h-5 w-5" />}
            title={`No ${source.toLowerCase()} classic plugins found`}
          />
        </Panel>
      ) : (
        <div className="grid grid-cols-1 gap-2.5 md:grid-cols-2 xl:grid-cols-3">
          {filteredClassic.map((p) => (
            <Panel key={p.id} className="p-3.5 flex flex-col justify-between gap-3">
              <div>
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="truncate text-sm font-semibold text-slate-100">
                      {p.Name || p.id}
                    </div>
                    <div className="truncate font-mono text-[11px] text-slate-500">{p.id}</div>
                  </div>
                  {p.Operation && <Badge variant="cyan">{p.Operation}</Badge>}
                </div>
                <p className="mt-2 line-clamp-3 text-xs text-slate-400">
                  {p.Description || 'No description'}
                </p>
              </div>
              <div className="flex items-center justify-end gap-1.5 border-t border-slate-800/70 pt-2">
                {source === 'Community' && (
                  <Button
                    size="xs"
                    variant="ghost"
                    onClick={async () => {
                      try {
                        await tdarrApi.copyCommunityToLocal(p.id);
                        qc.invalidateQueries({ queryKey: ['classic-plugins', 'Local'] });
                        notify('success', `Copied ${p.id} to Local`);
                      } catch (e) {
                        notify('error', 'Copy failed', String(e));
                      }
                    }}
                  >
                    <Copy className="h-3 w-3" /> Fork to Local
                  </Button>
                )}
                <Button size="xs" variant="secondary" onClick={() => openClassicCode(p)}>
                  <Code2 className="h-3.5 w-3.5 text-cyan-400" />{' '}
                  {source === 'Local' ? 'Edit Source' : 'View Source'}
                </Button>
              </div>
            </Panel>
          ))}
        </div>
      )}

      {/* Flow Plugin Schema Modal */}
      {selectedFlowPlugin && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4">
          <div className="w-full max-w-xl rounded-xl border border-slate-700 bg-[#0d1119] shadow-2xl overflow-hidden max-h-[80vh] flex flex-col">
            <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
              <div>
                <h3 className="text-sm font-semibold text-slate-100">{selectedFlowPlugin.name}</h3>
                <p className="font-mono text-[11px] text-slate-400">
                  {selectedFlowPlugin.pluginName} · v{selectedFlowPlugin.version} ·{' '}
                  {selectedFlowPlugin.sourceRepo}
                </p>
              </div>
              <button
                onClick={() => setSelectedFlowPlugin(null)}
                className="text-slate-400 hover:text-slate-100 cursor-pointer"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="flex-1 overflow-y-auto p-4 space-y-4 text-xs">
              <p className="text-slate-300">{selectedFlowPlugin.description}</p>
              <div>
                <h4 className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider text-slate-400">
                  Inputs ({selectedFlowPlugin.inputs?.length ?? 0})
                </h4>
                <div className="space-y-1.5">
                  {(selectedFlowPlugin.inputs || []).map((inp) => (
                    <div
                      key={inp.name}
                      className="rounded-lg border border-slate-800 bg-[#090d14] p-2.5"
                    >
                      <div className="flex items-center justify-between">
                        <span className="font-medium text-slate-100">{inp.label}</span>
                        <Badge variant="neutral">{inp.inputUI?.type || inp.type}</Badge>
                      </div>
                      <div className="font-mono text-[11px] text-slate-500 mt-0.5">
                        key: {inp.name} · default: {String(inp.defaultValue ?? '')}
                      </div>
                      {inp.tooltip && <p className="mt-1 text-slate-400">{inp.tooltip}</p>}
                    </div>
                  ))}
                </div>
              </div>
              <div>
                <h4 className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider text-slate-400">
                  Outputs ({selectedFlowPlugin.outputs?.length ?? 0})
                </h4>
                <div className="flex flex-wrap gap-1.5">
                  {(selectedFlowPlugin.outputs || []).map((o) => (
                    <Badge key={o.number} variant="cyan">
                      #{o.number}: {o.tooltip || 'Continue'}
                    </Badge>
                  ))}
                </div>
              </div>
            </div>
          </div>
        </div>
      )}

      {/* Classic Plugin Source Viewer/Editor */}
      {editingClassic && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4">
          <div className="w-full max-w-4xl rounded-xl border border-slate-700 bg-[#0d1119] shadow-2xl overflow-hidden flex flex-col h-[82vh]">
            <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
              <div>
                <h3 className="text-sm font-semibold text-slate-100">
                  {editingClassic.plugin.Name || editingClassic.plugin.id}
                </h3>
                <p className="font-mono text-[11px] text-slate-400">
                  {editingClassic.source} · {editingClassic.plugin.id}
                </p>
              </div>
              <div className="flex items-center gap-2">
                {editingClassic.source === 'Local' && (
                  <Button
                    size="xs"
                    variant="primary"
                    onClick={async () => {
                      try {
                        await tdarrApi.savePluginText(
                          'Local',
                          editingClassic.plugin.id,
                          editingClassic.code,
                        );
                        notify('success', 'Saved local plugin');
                        setEditingClassic(null);
                      } catch (e) {
                        notify('error', 'Failed to save plugin', String(e));
                      }
                    }}
                  >
                    <Save className="h-3.5 w-3.5" /> Save
                  </Button>
                )}
                <button
                  onClick={() => setEditingClassic(null)}
                  className="text-slate-400 hover:text-slate-100 cursor-pointer"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>
            </div>
            <div className="flex-1 p-3 bg-[#06080d]">
              <Textarea
                value={editingClassic.code}
                readOnly={editingClassic.source !== 'Local'}
                onChange={(e) =>
                  setEditingClassic({ ...editingClassic, code: e.target.value })
                }
                className="h-full w-full resize-none font-mono text-xs leading-5"
              />
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
