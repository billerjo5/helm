import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  addEdge,
  Background,
  BackgroundVariant,
  Controls,
  MiniMap,
  ReactFlow,
  ReactFlowProvider,
  useEdgesState,
  useNodesState,
  type Connection,
  type Edge,
  type Node,
} from '@xyflow/react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Copy,
  Download,
  FolderOpen,
  LayoutGrid,
  Lock,
  Plus,
  Save,
  Search,
  Sparkles,
  Trash2,
  Unlock,
  Upload,
  Workflow,
  X,
} from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import {
  Badge,
  Button,
  Input,
  Select,
  Switch,
  Textarea,
} from '../components/ui';
import { DirectoryPickerModal } from '../components/DirectoryPickerModal';
import { TdarrFlowNode, type TdarrCanvasNodeData } from '../components/TdarrFlowNode';
import { useToast } from '../components/Toast';
import { shouldDisplayFlowInput } from '../lib/flowConditions';
import { generateId } from '../lib/format';
import type {
  FlowEdgeData,
  FlowNodeData,
  FlowPluginSchema,
  FlowTemplate,
  TdarrFlow,
} from '../types/tdarr';

const NODE_TYPES = { tdarrNode: TdarrFlowNode };
const EMPTY_FLOWS: TdarrFlow[] = [];
const EMPTY_PLUGINS: FlowPluginSchema[] = [];
const EMPTY_TEMPLATES: FlowTemplate[] = [];

export function FlowsPage({
  initialFlowId,
}: {
  initialFlowId?: string;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: flows = EMPTY_FLOWS } = useQuery({
    queryKey: ['flows'],
    queryFn: tdarrApi.getFlows,
  });

  const { data: communityPlugins = EMPTY_PLUGINS } = useQuery({
    queryKey: ['flow-plugins', 'Community'],
    queryFn: () => tdarrApi.searchFlowPlugins('Community', ''),
    staleTime: 60_000,
  });

  const { data: localPlugins = EMPTY_PLUGINS } = useQuery({
    queryKey: ['flow-plugins', 'Local'],
    queryFn: () => tdarrApi.searchFlowPlugins('Local', ''),
    staleTime: 60_000,
  });

  const { data: templates = EMPTY_TEMPLATES } = useQuery({
    queryKey: ['flow-templates', 'Community'],
    queryFn: () => tdarrApi.searchFlowTemplates('Community', ''),
    staleTime: 60_000,
  });

  const allPlugins = useMemo(
    () => [...localPlugins, ...communityPlugins],
    [localPlugins, communityPlugins],
  );

  const pluginIndex = useMemo(() => {
    const map = new Map<string, FlowPluginSchema>();
    for (const p of allPlugins) {
      map.set(`${p.sourceRepo}:${p.pluginName}:${p.version}`, p);
      if (!map.has(p.pluginName)) map.set(p.pluginName, p);
    }
    return map;
  }, [allPlugins]);

  const findSchema = useCallback(
    (node: FlowNodeData) =>
      pluginIndex.get(`${node.sourceRepo}:${node.pluginName}:${node.version}`) ||
      pluginIndex.get(node.pluginName),
    [pluginIndex],
  );

  const findSchemaRef = useRef(findSchema);
  findSchemaRef.current = findSchema;

  const [selectedFlowId, setSelectedFlowId] = useState<string>(initialFlowId || '');
  const [flowName, setFlowName] = useState('');
  const [flowDesc, setFlowDesc] = useState('');
  const [isLocked, setIsLocked] = useState(false);
  const [dirty, setDirty] = useState(false);
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [paletteSearch, setPaletteSearch] = useState('');
  const [paletteCategory, setPaletteCategory] = useState('all');
  const [showTemplates, setShowTemplates] = useState(false);
  const [showImport, setShowImport] = useState(false);
  const [importJson, setImportJson] = useState('');
  const [dirPickerTarget, setDirPickerTarget] = useState<{
    nodeId: string;
    inputName: string;
    current: string;
  } | null>(null);

  const [nodes, setNodes, onNodesChange] = useNodesState<Node<TdarrCanvasNodeData>>([]);
  const [edges, setEdges, onEdgesChange] = useEdgesState<Edge>([]);

  useEffect(() => {
    if (initialFlowId) setSelectedFlowId(initialFlowId);
  }, [initialFlowId]);

  const activeFlowId = selectedFlowId || flows[0]?._id || '';
  const activeFlow = flows.find((f) => f._id === activeFlowId) || null;

  // Hydrate React Flow canvas whenever activeFlow._id changes
  useEffect(() => {
    if (!activeFlow) {
      setNodes((prev) => (prev.length === 0 ? prev : []));
      setEdges((prev) => (prev.length === 0 ? prev : []));
      setFlowName('');
      setFlowDesc('');
      setIsLocked(false);
      setSelectedNodeId(null);
      setDirty(false);
      return;
    }

    setFlowName(activeFlow.name || '');
    setFlowDesc(activeFlow.description || '');
    setIsLocked(!!activeFlow.isUiLocked);
    setSelectedNodeId(null);
    setDirty(false);

    const rfNodes: Node<TdarrCanvasNodeData>[] = (activeFlow.flowPlugins || []).map((fp, idx) => ({
      id: fp.id || `node-${idx}`,
      type: 'tdarrNode',
      position:
        fp.position && typeof fp.position.x === 'number' && typeof fp.position.y === 'number'
          ? { x: fp.position.x, y: fp.position.y }
          : { x: 100 + idx * 40, y: 100 + idx * 140 },
      data: {
        raw: structuredClone(fp),
        schema: findSchemaRef.current(fp),
      },
    }));

    const rfEdges: Edge[] = (activeFlow.flowEdges || []).map((fe, idx) => ({
      id: fe.id || `${fe.source}-${fe.sourceHandle || '1'}-${fe.target}-${idx}`,
      source: fe.source,
      sourceHandle: fe.sourceHandle != null ? String(fe.sourceHandle) : '1',
      target: fe.target,
      targetHandle: fe.targetHandle ?? undefined,
      animated: true,
      style: { stroke: '#4f6482', strokeWidth: 2 },
    }));

    setNodes(rfNodes);
    setEdges(rfEdges);
  }, [activeFlow?._id, setNodes, setEdges]);

  // Attach plugin schemas to hydrated nodes once plugin catalog finishes loading
  useEffect(() => {
    if (allPlugins.length === 0) return;
    setNodes((nds) => {
      let changed = false;
      const next = nds.map((n) => {
        const schema = findSchema(n.data.raw);
        if (schema === n.data.schema) return n;
        changed = true;
        return { ...n, data: { ...n.data, schema } };
      });
      return changed ? next : nds;
    });
  }, [allPlugins, findSchema, setNodes]);

  const onConnect = useCallback(
    (connection: Connection) => {
      if (isLocked) return;
      setEdges((eds) =>
        addEdge(
          {
            ...connection,
            id: generateId(10),
            animated: true,
            style: { stroke: '#4f6482', strokeWidth: 2 },
          },
          eds,
        ),
      );
      setDirty(true);
    },
    [isLocked, setEdges],
  );

  const buildFlowPayload = useCallback((): {
    flowPlugins: FlowNodeData[];
    flowEdges: FlowEdgeData[];
  } => {
    const flowPlugins: FlowNodeData[] = nodes.map((n) => ({
      ...n.data.raw,
      id: n.id,
      position: { x: Math.round(n.position.x), y: Math.round(n.position.y) },
    }));
    const flowEdges: FlowEdgeData[] = edges.map((e) => ({
      id: e.id,
      source: e.source,
      sourceHandle: e.sourceHandle ?? '1',
      target: e.target,
      targetHandle: e.targetHandle ?? null,
    }));
    return { flowPlugins, flowEdges };
  }, [nodes, edges]);

  const saveFlow = useMutation({
    mutationFn: async () => {
      if (!activeFlow) return;
      const { flowPlugins, flowEdges } = buildFlowPayload();
      await tdarrApi.crudPatch<TdarrFlow>('FlowsJSONDB', activeFlow._id, {
        name: flowName,
        description: flowDesc,
        isUiLocked: isLocked,
        flowPlugins,
        flowEdges,
      });
    },
    onSuccess: () => {
      setDirty(false);
      qc.invalidateQueries({ queryKey: ['flows'] });
      notify('success', `Saved flow "${flowName}"`);
    },
    onError: (e) => notify('error', 'Failed to save flow', String(e)),
  });

  const createNewFlow = async (template?: FlowTemplate) => {
    const id = generateId(9);
    const basePlugins: FlowNodeData[] = template?.flowPlugins
      ? structuredClone(template.flowPlugins)
      : [
          {
            id: generateId(9),
            name: 'Input File',
            pluginName: 'inputFile',
            sourceRepo: 'Community',
            version: '1.0.0',
            position: { x: 260, y: 80 },
            inputsDB: {},
            fpEnabled: true,
          },
        ];
    const doc: TdarrFlow = {
      _id: id,
      name: template ? `${template.name} (Copy)` : `New Flow ${flows.length + 1}`,
      description: template?.description || '',
      priority: flows.length,
      isUiLocked: false,
      flowPlugins: basePlugins,
      flowEdges: template?.flowEdges ? structuredClone(template.flowEdges) : [],
    };
    try {
      await tdarrApi.crudInsert('FlowsJSONDB', id, doc);
      await qc.invalidateQueries({ queryKey: ['flows'] });
      setSelectedFlowId(id);
      setShowTemplates(false);
      notify('success', `Created flow "${doc.name}"`);
    } catch (e) {
      notify('error', 'Could not create flow', String(e));
    }
  };

  const duplicateFlow = async () => {
    if (!activeFlow) return;
    const { flowPlugins, flowEdges } = buildFlowPayload();
    const id = generateId(9);
    const doc: TdarrFlow = {
      ...structuredClone(activeFlow),
      _id: id,
      name: `${flowName || activeFlow.name} (Copy)`,
      flowPlugins,
      flowEdges,
    };
    try {
      await tdarrApi.crudInsert('FlowsJSONDB', id, doc);
      await qc.invalidateQueries({ queryKey: ['flows'] });
      setSelectedFlowId(id);
      notify('success', `Duplicated flow as "${doc.name}"`);
    } catch (e) {
      notify('error', 'Duplicate failed', String(e));
    }
  };

  const deleteFlow = async () => {
    if (!activeFlow) return;
    if (!confirm(`Delete flow "${activeFlow.name}" permanently?`)) return;
    try {
      await tdarrApi.crudRemoveOne('FlowsJSONDB', activeFlow._id);
      setSelectedFlowId('');
      await qc.invalidateQueries({ queryKey: ['flows'] });
      notify('warn', 'Flow deleted');
    } catch (e) {
      notify('error', 'Delete failed', String(e));
    }
  };

  const addPluginToCanvas = (plugin: FlowPluginSchema) => {
    if (!activeFlow || isLocked) return;
    const defaults: Record<string, unknown> = {};
    for (const inp of plugin.inputs || []) {
      if (inp.defaultValue !== undefined) defaults[inp.name] = inp.defaultValue;
    }
    const id = generateId(9);
    const maxY = nodes.reduce((m, n) => Math.max(m, n.position.y), 40);
    const avgX = nodes.length
      ? nodes.reduce((s, n) => s + n.position.x, 0) / nodes.length
      : 260;

    const raw: FlowNodeData = {
      id,
      name: plugin.name,
      pluginName: plugin.pluginName,
      sourceRepo: plugin.sourceRepo || 'Community',
      version: plugin.version || '1.0.0',
      position: { x: Math.round(avgX), y: Math.round(maxY + 150) },
      inputsDB: defaults,
      fpEnabled: true,
    };

    const newNode: Node<TdarrCanvasNodeData> = {
      id,
      type: 'tdarrNode',
      position: raw.position,
      data: { raw, schema: plugin },
    };
    setNodes((nds) => [...nds, newNode]);
    setSelectedNodeId(id);
    setDirty(true);
  };

  const autoLayout = () => {
    if (nodes.length === 0 || isLocked) return;
    const inDegree = new Map<string, number>();
    const children = new Map<string, string[]>();
    for (const n of nodes) {
      inDegree.set(n.id, 0);
      children.set(n.id, []);
    }
    for (const e of edges) {
      if (children.has(e.source) && inDegree.has(e.target)) {
        children.get(e.source)!.push(e.target);
        inDegree.set(e.target, (inDegree.get(e.target) || 0) + 1);
      }
    }

    const level = new Map<string, number>();
    const queue: string[] = [];
    for (const n of nodes) {
      if ((inDegree.get(n.id) || 0) === 0) {
        level.set(n.id, 0);
        queue.push(n.id);
      }
    }
    while (queue.length > 0) {
      const cur = queue.shift()!;
      const curLvl = level.get(cur) || 0;
      for (const nxt of children.get(cur) || []) {
        const nextLvl = Math.max(level.get(nxt) ?? 0, curLvl + 1);
        level.set(nxt, nextLvl);
        queue.push(nxt);
      }
    }
    for (const n of nodes) {
      if (!level.has(n.id)) level.set(n.id, 0);
    }

    const byLevel = new Map<number, string[]>();
    for (const [id, lvl] of level.entries()) {
      const arr = byLevel.get(lvl) || [];
      arr.push(id);
      byLevel.set(lvl, arr);
    }

    const posMap = new Map<string, { x: number; y: number }>();
    for (const [lvl, ids] of byLevel.entries()) {
      const totalWidth = (ids.length - 1) * 320;
      ids.forEach((id, idx) => {
        posMap.set(id, {
          x: Math.round(300 - totalWidth / 2 + idx * 320),
          y: Math.round(60 + lvl * 180),
        });
      });
    }

    setNodes((nds) =>
      nds.map((n) => ({
        ...n,
        position: posMap.get(n.id) || n.position,
      })),
    );
    setDirty(true);
  };

  const selectedNode = nodes.find((n) => n.id === selectedNodeId) || null;

  const updateSelectedNodeRaw = (updater: (raw: FlowNodeData) => FlowNodeData) => {
    if (!selectedNodeId || isLocked) return;
    setNodes((nds) =>
      nds.map((n) =>
        n.id === selectedNodeId
          ? { ...n, data: { ...n.data, raw: updater(n.data.raw) } }
          : n,
      ),
    );
    setDirty(true);
  };

  const categories = useMemo(() => {
    const s = new Set<string>();
    for (const p of allPlugins) s.add(p.categoryFolder || 'other');
    return ['all', ...Array.from(s).sort()];
  }, [allPlugins]);

  const filteredPalette = useMemo(() => {
    const q = paletteSearch.trim().toLowerCase();
    return allPlugins.filter((p) => {
      if (paletteCategory !== 'all' && (p.categoryFolder || 'other') !== paletteCategory) {
        return false;
      }
      if (!q) return true;
      return `${p.name} ${p.pluginName} ${p.description || ''} ${p.tags || ''}`
        .toLowerCase()
        .includes(q);
    });
  }, [allPlugins, paletteCategory, paletteSearch]);

  const exportFlowJson = () => {
    if (!activeFlow) return;
    const { flowPlugins, flowEdges } = buildFlowPayload();
    const data = JSON.stringify(
      { name: flowName, description: flowDesc, flowPlugins, flowEdges },
      null,
      2,
    );
    const blob = new Blob([data], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${(flowName || activeFlow._id).replace(/[^a-z0-9-_]+/gi, '_')}.tdarr-flow.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const handleImportJson = async () => {
    try {
      const parsed = JSON.parse(importJson);
      if (!Array.isArray(parsed.flowPlugins)) {
        throw new Error('JSON must contain a flowPlugins array');
      }
      await createNewFlow({
        name: parsed.name || 'Imported Flow',
        description: parsed.description || '',
        flowPlugins: parsed.flowPlugins,
        flowEdges: parsed.flowEdges || [],
      });
      setShowImport(false);
      setImportJson('');
    } catch (e) {
      notify('error', 'Invalid Flow JSON', String(e));
    }
  };

  return (
    <div className="flex flex-col gap-3 h-[calc(100vh-5.5rem)] min-h-[620px]">
      {/* Top Flow Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-800 bg-[#0d1119] px-3 py-2">
        <div className="flex flex-wrap items-center gap-2 min-w-0">
          <Workflow className="h-4 w-4 text-violet-400 shrink-0" />
          <div className="w-60">
            <Select
              value={activeFlowId}
              onChange={(e) => {
                if (dirty && !confirm('Discard unsaved changes to this flow?')) return;
                setSelectedFlowId(e.target.value);
              }}
            >
              {flows.map((f) => (
                <option key={f._id} value={f._id}>
                  {f.name} ({f.flowPlugins?.length ?? 0} nodes)
                </option>
              ))}
            </Select>
          </div>
          {activeFlow && (
            <Input
              value={flowName}
              onChange={(e) => {
                setFlowName(e.target.value);
                setDirty(true);
              }}
              placeholder="Flow name"
              className="w-56 font-medium"
              disabled={isLocked}
            />
          )}
          {dirty && <Badge variant="amber">Unsaved</Badge>}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <Button size="xs" variant="secondary" onClick={() => createNewFlow()}>
            <Plus className="h-3.5 w-3.5" /> New
          </Button>
          <Button size="xs" variant="secondary" onClick={() => setShowTemplates(true)}>
            <Sparkles className="h-3.5 w-3.5 text-violet-400" /> Templates
          </Button>
          <Button size="xs" variant="secondary" onClick={() => setShowImport(true)}>
            <Upload className="h-3.5 w-3.5" /> Import
          </Button>
          {activeFlow && (
            <>
              <Button size="xs" variant="secondary" onClick={exportFlowJson}>
                <Download className="h-3.5 w-3.5" /> Export
              </Button>
              <Button size="xs" variant="secondary" onClick={duplicateFlow}>
                <Copy className="h-3.5 w-3.5" /> Duplicate
              </Button>
              <Button
                size="xs"
                variant="secondary"
                onClick={autoLayout}
                disabled={isLocked}
                title="Auto-arrange nodes cleanly"
              >
                <LayoutGrid className="h-3.5 w-3.5 text-cyan-400" /> Tidy
              </Button>
              <Button
                size="xs"
                variant={isLocked ? 'danger' : 'secondary'}
                onClick={() => {
                  setIsLocked((v) => !v);
                  setDirty(true);
                }}
              >
                {isLocked ? <Lock className="h-3.5 w-3.5" /> : <Unlock className="h-3.5 w-3.5" />}
                {isLocked ? 'Locked' : 'Unlocked'}
              </Button>
              <Button size="xs" variant="ghost" onClick={deleteFlow} title="Delete flow">
                <Trash2 className="h-3.5 w-3.5 text-rose-400" />
              </Button>
              <Button
                size="xs"
                variant={dirty ? 'primary' : 'secondary'}
                disabled={!dirty || saveFlow.isPending}
                onClick={() => saveFlow.mutate()}
              >
                <Save className="h-3.5 w-3.5" /> Save Flow
              </Button>
            </>
          )}
        </div>
      </div>

      {/* Main 3-Pane Studio */}
      <div className="grid flex-1 min-h-0 grid-cols-1 gap-3 lg:grid-cols-12">
        {/* Left: Dynamic Plugin Palette */}
        <div className="lg:col-span-3 flex flex-col min-h-0 rounded-xl border border-slate-800 bg-[#0d1119] overflow-hidden">
          <div className="border-b border-slate-800 p-2.5 space-y-2">
            <div className="flex items-center justify-between">
              <span className="text-xs font-semibold text-slate-200">
                Flow Plugins ({filteredPalette.length})
              </span>
              <span className="text-[10px] text-slate-500">Click to add</span>
            </div>
            <div className="relative">
              <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
              <Input
                value={paletteSearch}
                onChange={(e) => setPaletteSearch(e.target.value)}
                placeholder="Search 99+ plugins…"
                className="pl-8"
              />
            </div>
            <div className="flex flex-wrap gap-1">
              {categories.map((cat) => (
                <button
                  key={cat}
                  onClick={() => setPaletteCategory(cat)}
                  className={`rounded px-1.5 py-0.5 text-[10px] font-medium capitalize cursor-pointer ${
                    paletteCategory === cat
                      ? 'bg-cyan-500/20 text-cyan-200 border border-cyan-500/40'
                      : 'bg-slate-800/80 text-slate-400 hover:text-slate-200 border border-transparent'
                  }`}
                >
                  {cat}
                </button>
              ))}
            </div>
          </div>

          <div className="flex-1 overflow-y-auto p-2 space-y-1">
            {filteredPalette.map((p) => (
              <button
                key={`${p.sourceRepo}-${p.pluginName}-${p.version}`}
                disabled={!activeFlow || isLocked}
                onClick={() => addPluginToCanvas(p)}
                className="w-full rounded-lg border border-slate-800/80 bg-[#090d14] px-2.5 py-2 text-left hover:border-cyan-500/40 hover:bg-slate-800/50 transition-colors disabled:opacity-40 cursor-pointer"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="truncate text-xs font-medium text-slate-100">{p.name}</span>
                  <span className="shrink-0 text-[10px] font-mono text-slate-500">
                    {p.categoryFolder}
                  </span>
                </div>
                {p.description && (
                  <div className="mt-0.5 line-clamp-2 text-[10.5px] text-slate-400">
                    {p.description}
                  </div>
                )}
              </button>
            ))}
          </div>
        </div>

        {/* Center: React Flow Canvas */}
        <div
          className={`${
            selectedNode ? 'lg:col-span-6' : 'lg:col-span-9'
          } relative min-h-[420px] rounded-xl border border-slate-800 bg-[#07090e] overflow-hidden`}
        >
          <ReactFlowProvider>
            <ReactFlow
              nodes={nodes}
              edges={edges}
              nodeTypes={NODE_TYPES}
              onNodesChange={(changes) => {
                if (isLocked && changes.some((c) => c.type === 'position' || c.type === 'remove')) {
                  return;
                }
                onNodesChange(changes);
                if (
                  changes.some(
                    (c) => (c.type === 'position' && c.dragging) || c.type === 'remove',
                  )
                ) {
                  setDirty(true);
                }
              }}
              onEdgesChange={(changes) => {
                if (isLocked && changes.some((c) => c.type === 'remove')) return;
                onEdgesChange(changes);
                if (changes.some((c) => c.type === 'remove')) setDirty(true);
              }}
              onConnect={onConnect}
              onNodeClick={(_, node) => setSelectedNodeId(node.id)}
              onPaneClick={() => setSelectedNodeId(null)}
              nodesDraggable={!isLocked}
              nodesConnectable={!isLocked}
              fitView
              fitViewOptions={{ padding: 0.2 }}
              deleteKeyCode={isLocked ? null : ['Backspace', 'Delete']}
            >
              <Background
                variant={BackgroundVariant.Dots}
                gap={20}
                size={1.2}
                color="#1e293b"
              />
              <Controls />
              <MiniMap
                nodeColor="#22d3ee"
                maskColor="rgba(7, 9, 14, 0.72)"
                pannable
                zoomable
              />
            </ReactFlow>
          </ReactFlowProvider>

          {activeFlow && (
            <div className="pointer-events-none absolute top-2.5 left-3 flex items-center gap-2 rounded-lg border border-slate-800/90 bg-[#0b0f17]/90 px-2.5 py-1 text-[11px] font-mono text-slate-400 backdrop-blur">
              <span>{nodes.length} nodes</span>
              <span>·</span>
              <span>{edges.length} edges</span>
              <span>·</span>
              <span className="text-slate-500">id: {activeFlow._id}</span>
            </div>
          )}
        </div>

        {/* Right: Dynamic Node Inspector */}
        {selectedNode && (
          <div className="lg:col-span-3 flex flex-col min-h-0 rounded-xl border border-slate-800 bg-[#0d1119] overflow-hidden">
            <div className="flex items-center justify-between border-b border-slate-800 px-3 py-2.5">
              <div className="min-w-0">
                <div className="truncate text-xs font-semibold text-slate-100">
                  {selectedNode.data.schema?.name || selectedNode.data.raw.pluginName}
                </div>
                <div className="truncate font-mono text-[10px] text-slate-500">
                  {selectedNode.data.raw.pluginName} · {selectedNode.id}
                </div>
              </div>
              <button
                onClick={() => setSelectedNodeId(null)}
                className="text-slate-400 hover:text-slate-100 cursor-pointer"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="flex-1 overflow-y-auto p-3 space-y-3 text-xs">
              {selectedNode.data.schema?.description && (
                <p className="rounded-lg border border-slate-800/80 bg-[#090d14] p-2.5 text-[11px] text-slate-400">
                  {selectedNode.data.schema.description}
                </p>
              )}

              <div>
                <label className="mb-1 block text-[11px] font-medium text-slate-400">
                  Display Label
                </label>
                <Input
                  value={selectedNode.data.raw.name || ''}
                  disabled={isLocked}
                  onChange={(e) =>
                    updateSelectedNodeRaw((r) => ({ ...r, name: e.target.value }))
                  }
                />
              </div>

              <div className="flex items-center justify-between rounded-lg border border-slate-800/80 bg-[#090d14] px-2.5 py-2">
                <span className="text-xs text-slate-300">Node Enabled</span>
                <Switch
                  checked={selectedNode.data.raw.fpEnabled !== false}
                  disabled={isLocked}
                  onChange={(v) =>
                    updateSelectedNodeRaw((r) => ({ ...r, fpEnabled: v }))
                  }
                />
              </div>

              {/* Dynamic Inputs from Schema */}
              {selectedNode.data.schema?.inputs && selectedNode.data.schema.inputs.length > 0 && (
                <div className="space-y-3 border-t border-slate-800 pt-3">
                  <div className="text-[11px] font-semibold uppercase tracking-wider text-slate-400">
                    Plugin Inputs
                  </div>
                  {selectedNode.data.schema.inputs.map((inp) => {
                    const inputsDB = selectedNode.data.raw.inputsDB || {};
                    const visible = shouldDisplayFlowInput(
                      inp,
                      selectedNode.data.schema!.inputs!,
                      inputsDB,
                    );
                    if (!visible) return null;

                    const val =
                      inp.name in inputsDB && inputsDB[inp.name] !== undefined
                        ? inputsDB[inp.name]
                        : inp.defaultValue ?? '';
                    const uiType = inp.inputUI?.type || (inp.type === 'boolean' ? 'switch' : 'text');

                    const setVal = (nextVal: unknown) => {
                      updateSelectedNodeRaw((r) => ({
                        ...r,
                        inputsDB: { ...(r.inputsDB || {}), [inp.name]: nextVal },
                      }));
                    };

                    return (
                      <div key={inp.name} className="space-y-1">
                        <div className="flex items-center justify-between gap-2">
                          <label className="text-[11px] font-medium text-slate-200">
                            {inp.label}
                          </label>
                          <span className="font-mono text-[9.5px] text-slate-500">{inp.name}</span>
                        </div>

                        {uiType === 'switch' ? (
                          <Switch
                            checked={String(val) === 'true' || val === true}
                            disabled={isLocked}
                            onChange={(v) => setVal(String(v))}
                          />
                        ) : uiType === 'dropdown' ? (
                          <Select
                            value={String(val)}
                            disabled={isLocked}
                            onChange={(e) => setVal(e.target.value)}
                          >
                            {(inp.inputUI?.options || []).map((opt) => (
                              <option key={opt} value={opt}>
                                {opt}
                              </option>
                            ))}
                          </Select>
                        ) : uiType === 'textarea' ? (
                          <Textarea
                            rows={4}
                            value={String(val)}
                            disabled={isLocked}
                            onChange={(e) => setVal(e.target.value)}
                            className="font-mono text-[11px]"
                          />
                        ) : uiType === 'directory' ? (
                          <div className="flex gap-1.5">
                            <Input
                              value={String(val)}
                              disabled={isLocked}
                              onChange={(e) => setVal(e.target.value)}
                              className="font-mono"
                            />
                            <Button
                              size="xs"
                              variant="secondary"
                              disabled={isLocked}
                              onClick={() =>
                                setDirPickerTarget({
                                  nodeId: selectedNode.id,
                                  inputName: inp.name,
                                  current: String(val) || '/',
                                })
                              }
                            >
                              <FolderOpen className="h-3.5 w-3.5" />
                            </Button>
                          </div>
                        ) : (
                          <Input
                            value={String(val)}
                            disabled={isLocked}
                            onChange={(e) => setVal(e.target.value)}
                            className="font-mono"
                          />
                        )}

                        {inp.tooltip && (
                          <p className="text-[10.5px] leading-4 text-slate-500 whitespace-pre-line">
                            {inp.tooltip}
                          </p>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}

              {/* Fallback raw inputs editor if plugin schema is missing (e.g., custom/future plugin) */}
              {!selectedNode.data.schema && (
                <div className="space-y-1.5 border-t border-slate-800 pt-3">
                  <div className="text-[11px] font-semibold text-amber-300">
                    Custom / Uncatalogued Plugin Inputs (JSON)
                  </div>
                  <Textarea
                    rows={8}
                    disabled={isLocked}
                    defaultValue={JSON.stringify(selectedNode.data.raw.inputsDB || {}, null, 2)}
                    onBlur={(e) => {
                      try {
                        const parsed = JSON.parse(e.target.value);
                        updateSelectedNodeRaw((r) => ({ ...r, inputsDB: parsed }));
                      } catch {
                        notify('error', 'Invalid JSON for inputsDB');
                      }
                    }}
                    className="font-mono text-[11px]"
                  />
                </div>
              )}

              {!isLocked && (
                <div className="border-t border-slate-800 pt-3">
                  <Button
                    size="xs"
                    variant="danger"
                    className="w-full"
                    onClick={() => {
                      const id = selectedNode.id;
                      setNodes((nds) => nds.filter((n) => n.id !== id));
                      setEdges((eds) => eds.filter((e) => e.source !== id && e.target !== id));
                      setSelectedNodeId(null);
                      setDirty(true);
                    }}
                  >
                    <Trash2 className="h-3.5 w-3.5" /> Remove Node from Flow
                  </Button>
                </div>
              )}
            </div>
          </div>
        )}
      </div>

      {/* Templates Modal */}
      {showTemplates && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4">
          <div className="w-full max-w-2xl rounded-xl border border-slate-700 bg-[#0d1119] shadow-2xl overflow-hidden max-h-[80vh] flex flex-col">
            <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
              <div className="flex items-center gap-2 text-sm font-semibold text-slate-100">
                <Sparkles className="h-4 w-4 text-violet-400" /> Community Flow Templates (
                {templates.length})
              </div>
              <button
                onClick={() => setShowTemplates(false)}
                className="text-slate-400 hover:text-slate-100 cursor-pointer"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="flex-1 overflow-y-auto p-3 space-y-2">
              {templates.length === 0 ? (
                <div className="p-6 text-center text-xs text-slate-500">
                  No community templates returned by server.
                </div>
              ) : (
                templates.map((tpl, idx) => (
                  <div
                    key={`${tpl.name}-${idx}`}
                    className="flex items-center justify-between gap-3 rounded-xl border border-slate-800 bg-[#090d14] p-3"
                  >
                    <div className="min-w-0">
                      <div className="text-xs font-semibold text-slate-100">{tpl.name}</div>
                      {tpl.description && (
                        <p className="mt-0.5 text-[11px] text-slate-400">{tpl.description}</p>
                      )}
                      <div className="mt-1 font-mono text-[10px] text-slate-500">
                        {tpl.flowPlugins?.length ?? 0} nodes · {tpl.flowEdges?.length ?? 0} edges
                      </div>
                    </div>
                    <Button size="xs" variant="primary" onClick={() => createNewFlow(tpl)}>
                      Use Template
                    </Button>
                  </div>
                ))
              )}
            </div>
          </div>
        </div>
      )}

      {/* Import JSON Modal */}
      {showImport && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4">
          <div className="w-full max-w-xl rounded-xl border border-slate-700 bg-[#0d1119] shadow-2xl overflow-hidden">
            <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
              <h3 className="text-sm font-semibold text-slate-100">Import Tdarr Flow JSON</h3>
              <button
                onClick={() => setShowImport(false)}
                className="text-slate-400 hover:text-slate-100 cursor-pointer"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <div className="p-4">
              <Textarea
                rows={12}
                value={importJson}
                onChange={(e) => setImportJson(e.target.value)}
                placeholder='Paste exported Tdarr flow JSON (must contain "flowPlugins" and "flowEdges")…'
                className="font-mono text-xs"
              />
            </div>
            <div className="flex justify-end gap-2 border-t border-slate-800 px-4 py-3 bg-[#090d14]">
              <Button variant="ghost" onClick={() => setShowImport(false)}>
                Cancel
              </Button>
              <Button variant="primary" onClick={handleImportJson}>
                Import Flow
              </Button>
            </div>
          </div>
        </div>
      )}

      {/* Directory Picker for Flow Plugin directory inputs */}
      <DirectoryPickerModal
        open={!!dirPickerTarget}
        initialPath={dirPickerTarget?.current || '/'}
        onClose={() => setDirPickerTarget(null)}
        onSelect={(path) => {
          if (!dirPickerTarget) return;
          setNodes((nds) =>
            nds.map((n) =>
              n.id === dirPickerTarget.nodeId
                ? {
                    ...n,
                    data: {
                      ...n.data,
                      raw: {
                        ...n.data.raw,
                        inputsDB: {
                          ...(n.data.raw.inputsDB || {}),
                          [dirPickerTarget.inputName]: path,
                        },
                      },
                    },
                  }
                : n,
            ),
          );
          setDirty(true);
        }}
      />
    </div>
  );
}
