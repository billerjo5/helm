import { FlowHistory, copyBlock, type FlowDraft } from '../lib/flowHistory';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  addEdge,
  Background,
  Controls,
  MiniMap,
  ReactFlow,
  ReactFlowProvider,
  useReactFlow,
  useEdgesState,
  useNodesState,
  type Connection,
  type Edge,
  type Node,
} from '@xyflow/react';
import {
  Undo2, Redo2, Lock, Unlock, Magnet, Keyboard,
  ArrowLeft,
  Check,
  Copy,
  Download,
  FlaskConical,
  GitBranch,
  History,
  Layers,
  LayoutGrid,
  Pencil,
  Play,
  Plus,
  Save,
  Search,
  Sparkles,
  Trash2,
  Upload,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type {
  BlockDefinition,
  FlowBundle,
  FlowGraph,
  FlowRecord,
  FlowSimulationResult,
  Library,
} from '../types/helm';
import { HelmFlowNode, type HelmCanvasNodeData } from '../components/HelmFlowNode';
import { RevisionHistoryModal } from '../components/RevisionHistoryModal';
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
  Textarea,
} from '../components/ui';
import { useToast } from '../components/Toast';
import { formatRelativeTime, generateId } from '../lib/format';

const EMPTY_BLOCKS: BlockDefinition[] = [];
const EMPTY_FLOWS: FlowRecord[] = [];
const EMPTY_LIBRARIES: Library[] = [];
const NODE_TYPES = { helmNode: HelmFlowNode };

function summarizeFlowHighlights(
  flow: FlowRecord,
): { label: string; variant: 'cyan' | 'emerald' | 'amber' | 'violet' | 'neutral' }[] {
  const types = new Set(flow.graph.nodes.map((n) => n.blockType));
  const tags: { label: string; variant: 'cyan' | 'emerald' | 'amber' | 'violet' | 'neutral' }[] = [];
  if (
    types.has('ffmpeg_execute') ||
    types.has('ffmpeg_begin') ||
    types.has('ffmpeg_quality_stepdown')
  ) {
    tags.push({ label: 'FFmpeg', variant: 'violet' });
  }
  if (types.has('handbrake_encode')) {
    tags.push({ label: 'HandBrake', variant: 'cyan' });
  }
  if (types.has('mkvtoolnix_remux')) {
    tags.push({ label: 'MKVToolNix', variant: 'cyan' });
  }
  if (types.has('mkvpropedit_edit')) {
    tags.push({ label: 'MKVPropEdit', variant: 'cyan' });
  }
  if (types.has('ffmpeg_hdr_options') || types.has('check_hdr')) {
    tags.push({ label: 'HDR / DV', variant: 'amber' });
  }
  if (types.has('check_hw_encoder')) {
    tags.push({ label: 'HW Routing', variant: 'violet' });
  }
  if (types.has('health_check')) {
    tags.push({ label: 'Health Check', variant: 'emerald' });
  }
  if (
    types.has('measure_quality') ||
    types.has('check_quality_metric') ||
    types.has('ffmpeg_quality_stepdown')
  ) {
    tags.push({ label: 'Quality Metrics', variant: 'cyan' });
  }
  if (types.has('ffmpeg_quality_stepdown') || types.has('retry_sub_flow')) {
    tags.push({ label: 'Step-Down Loop', variant: 'amber' });
  }
  if (types.has('repeat_until_stable')) {
    tags.push({ label: 'Compliance Cycle', variant: 'amber' });
  }
  if (types.has('sub_flow') || types.has('retry_sub_flow') || types.has('repeat_until_stable')) {
    tags.push({ label: 'Sub-Flow', variant: 'violet' });
  }
  if (
    types.has('ffmpeg_audio_tracks') ||
    types.has('ffmpeg_subtitle_tracks') ||
    types.has('ffmpeg_ensure_audio') ||
    types.has('ffmpeg_remove_streams') ||
    types.has('ffmpeg_reorder_streams') ||
    types.has('ffmpeg_metadata') ||
    types.has('check_audio_tracks') ||
    types.has('check_subtitle_codec')
  ) {
    tags.push({ label: 'Track Cleanup', variant: 'emerald' });
  }
  if (types.has('extract_subtitles') || types.has('import_subtitles')) {
    tags.push({ label: 'Sidecar Subs', variant: 'cyan' });
  }
  if (types.has('external_plugin')) {
    tags.push({ label: 'Plugin', variant: 'violet' });
  }
  if (types.has('stage_for_approval')) {
    tags.push({ label: 'Staging', variant: 'amber' });
  }
  if (types.has('replace_original')) {
    tags.push({ label: 'Replace', variant: 'emerald' });
  }
  if (types.has('notify_integration') || types.has('http_webhook')) {
    tags.push({ label: 'Notify', variant: 'neutral' });
  }
  return tags;
}

const CATEGORIES = ['condition', 'ffmpeg', 'media', 'plugin', 'output', 'control', 'entry'] as const;

function buildDefaultConfig(def: BlockDefinition): Record<string, unknown> {
  const cfg: Record<string, unknown> = {};
  for (const inp of def.inputs) {
    cfg[inp.key] = inp.defaultValue;
  }
  return cfg;
}

function hydrateNodes(
  graph: FlowGraph,
  blockMap: Map<string, BlockDefinition>,
  sim: FlowSimulationResult | null,
  flowNames: Record<string, string>,
): Node<HelmCanvasNodeData>[] {
  const simIdx = new Map<string, { order: number; branch: string | null }>();
  if (sim) {
    const topSteps = sim.visitedSteps.filter((s) => !s.subFlowName);
    topSteps.forEach((s, idx) => {
      simIdx.set(s.nodeId, { order: idx + 1, branch: s.branchTaken });
    });
  }
  return graph.nodes.map((n) => {
    const trace = simIdx.get(n.id);
    return {
      id: n.id,
      type: 'helmNode',
      position: { x: n.position.x, y: n.position.y },
      deletable: n.blockType !== 'input_file',
      data: {
        blockType: n.blockType,
        label: n.label,
        config: { ...(n.config ?? {}) },
        schema: blockMap.get(n.blockType),
        flowNames,
        simOrder: trace?.order,
        simBranch: trace?.branch,
      },
    };
  });
}

function hydrateEdges(graph: FlowGraph, sim: FlowSimulationResult | null): Edge[] {
  const visitedEdges = new Set<string>();
  if (sim) {
    const topSteps = sim.visitedSteps.filter((s) => !s.subFlowName);
    for (let i = 0; i + 1 < topSteps.length; i++) {
      const a = topSteps[i];
      const b = topSteps[i + 1];
      visitedEdges.add(`${a.nodeId}:${a.branchTaken ?? ''}->${b.nodeId}`);
    }
  }
  return graph.edges.map((e) => {
    const active = visitedEdges.has(`${e.source}:${e.sourceHandle}->${e.target}`);
    return {
      id: e.id,
      source: e.source,
      sourceHandle: e.sourceHandle,
      target: e.target,
      targetHandle: e.targetHandle || 'in',
      animated: active,
      style: active ? { stroke: '#34d399', strokeWidth: 2.5 } : undefined,
    };
  });
}

function serializeGraph(nodes: Node<HelmCanvasNodeData>[], edges: Edge[]): FlowGraph {
  return {
    nodes: nodes.map((n) => ({
      id: n.id,
      blockType: n.data.blockType,
      label: n.data.label,
      position: { x: Math.round(n.position.x), y: Math.round(n.position.y) },
      config: n.data.config ?? {},
    })),
    edges: edges.map((e) => ({
      id: e.id,
      source: e.source,
      sourceHandle: e.sourceHandle || 'out',
      target: e.target,
      targetHandle: e.targetHandle || 'in',
    })),
  };
}

function autoLayoutNodes(
  nodes: Node<HelmCanvasNodeData>[],
  edges: Edge[],
): Node<HelmCanvasNodeData>[] {
  const entry = nodes.find((n) => n.data.blockType === 'input_file') ?? nodes[0];
  if (!entry) return nodes;

  const validIds = new Set(nodes.map((n) => n.id));
  const adj = new Map<string, string[]>();
  const inDegree = new Map<string, number>();
  for (const n of nodes) {
    adj.set(n.id, []);
    inDegree.set(n.id, 0);
  }
  for (const e of edges) {
    if (!validIds.has(e.source) || !validIds.has(e.target) || e.source === e.target) continue;
    adj.get(e.source)!.push(e.target);
    inDegree.set(e.target, (inDegree.get(e.target) ?? 0) + 1);
  }

  // Bounded cycle-safe layered walk:
  // 1) Topological pass (Kahn's algorithm) assigns longest DAG depth in O(V + E).
  // 2) Any nodes stuck in a cycle (remaining inDegree > 0) are placed via bounded BFS (visited set)
  //    so cyclic unsaved graphs NEVER freeze the browser.
  const depth = new Map<string, number>();
  const topoQueue: string[] = [];
  for (const n of nodes) {
    if ((inDegree.get(n.id) ?? 0) === 0) {
      depth.set(n.id, n.id === entry.id ? 0 : 1);
      topoQueue.push(n.id);
    }
  }
  if (!depth.has(entry.id)) {
    depth.set(entry.id, 0);
  }

  let head = 0;
  while (head < topoQueue.length) {
    const cur = topoQueue[head++];
    const d = depth.get(cur) ?? 0;
    for (const nxt of adj.get(cur) ?? []) {
      const nextDepth = Math.min(nodes.length, d + 1);
      const prev = depth.get(nxt);
      if (prev === undefined || prev < nextDepth) {
        depth.set(nxt, nextDepth);
      }
      const rem = (inDegree.get(nxt) ?? 1) - 1;
      inDegree.set(nxt, rem);
      if (rem === 0) {
        topoQueue.push(nxt);
      }
    }
  }

  // Bounded BFS fallback for any nodes participating in a cycle
  const bfsSeen = new Set<string>(topoQueue);
  const bfsQueue: string[] = [entry.id];
  bfsSeen.add(entry.id);
  let bfsHead = 0;
  while (bfsHead < bfsQueue.length) {
    const cur = bfsQueue[bfsHead++];
    const d = depth.get(cur) ?? 0;
    for (const nxt of adj.get(cur) ?? []) {
      if (!bfsSeen.has(nxt)) {
        bfsSeen.add(nxt);
        if (!depth.has(nxt)) {
          depth.set(nxt, Math.min(nodes.length, d + 1));
        }
        bfsQueue.push(nxt);
      }
    }
  }

  const columns = new Map<number, Node<HelmCanvasNodeData>[]>();
  let fallbackCol = 0;
  for (const n of nodes) {
    const d = depth.get(n.id) ?? ++fallbackCol;
    const list = columns.get(d) ?? [];
    list.push(n);
    columns.set(d, list);
  }

  const posMap = new Map<string, { x: number; y: number }>();
  for (const [col, list] of columns.entries()) {
    list.forEach((n, idx) => {
      posMap.set(n.id, { x: 60 + col * 300, y: 60 + idx * 170 });
    });
  }

  return nodes.map((n) => ({
    ...n,
    position: posMap.get(n.id) ?? n.position,
  }));
}

function FlowStudioInner({
  initialFlowId,
  onConsumedInitialFlow,
}: {
  initialFlowId?: string | null;
  onConsumedInitialFlow?: () => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: blocksData } = useQuery({
    queryKey: ['blocks'],
    queryFn: helmApi.listBlocks,
    staleTime: 60_000,
  });
  const blocks = blocksData ?? EMPTY_BLOCKS;

  const { data: flowsData, isLoading: flowsLoading, isError: flowsIsError, error: flowsError, refetch: refetchFlows } = useQuery({
    queryKey: ['flows'],
    queryFn: helmApi.listFlows,
  });
  const flows = flowsData ?? EMPTY_FLOWS;

  const { data: flowTemplates = [] } = useQuery({
    queryKey: ['flow-templates'],
    queryFn: helmApi.listFlowTemplates,
  });
  const missingTemplates = useMemo(
    () => flowTemplates.filter((t) => !t.installed),
    [flowTemplates],
  );
  const [templateSearch, setTemplateSearch] = useState('');
  const [templatesModalOpen, setTemplatesModalOpen] = useState(false);
  const [installingTemplates, setInstallingTemplates] = useState<string | null>(null);
  const [historyFlow, setHistoryFlow] = useState<{ id: string; name: string } | null>(null);

  const { data: flowRevisions = [], isLoading: flowRevisionsLoading } = useQuery({
    queryKey: ['flow-revisions', historyFlow?.id],
    queryFn: () => helmApi.listFlowRevisions(historyFlow!.id),
    enabled: Boolean(historyFlow?.id),
  });

  const handleInstallTemplates = async (keys?: string[]) => {
    const label = keys && keys.length === 1 ? keys[0] : 'all';
    setInstallingTemplates(label);
    try {
      const res = await helmApi.installMissingFlowTemplates(keys);
      qc.invalidateQueries({ queryKey: ['flows'] });
      qc.invalidateQueries({ queryKey: ['flow-templates'] });
      if (res.installed.length > 0) {
        notify(
          'success',
          `Installed ${res.installed.length} starter template${res.installed.length > 1 ? 's' : ''}`,
          res.installed.map((f) => f.name).join(', '),
        );
      } else {
        notify('info', 'All requested starter templates are already installed');
      }
    } catch (e) {
      notify('error', 'Template install failed', e instanceof Error ? e.message : undefined);
    } finally {
      setInstallingTemplates(null);
    }
  };

  const handleRestoreFlowRevision = async (revision: number) => {
    if (!historyFlow) return;
    try {
      const restored = await helmApi.restoreFlowRevision(historyFlow.id, revision);
      if (selectedFlowId === restored.id) {
        hydratedFlowKey.current = '';
        qc.setQueryData<FlowRecord[]>(['flows'], old => old?.map(f => f.id === restored.id ? restored : f));
        setDirty(false);
      }
      setHistoryFlow(null);
      notify('success', 'Flow restored', `${restored.name} reverted to revision #${revision}`);
      qc.invalidateQueries({ queryKey: ['flows'] });
      qc.invalidateQueries({ queryKey: ['flow-templates'] });
      qc.invalidateQueries({ queryKey: ['flow-revisions', restored.id] });
    } catch (e) {
      notify('error', 'Restore failed', e instanceof Error ? e.message : undefined);
    }
  };

  const { data: librariesData } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });
  const libraries = librariesData ?? EMPTY_LIBRARIES;

  const { data: authStatus } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
  });
  const canWrite = Boolean(authStatus && (!authStatus.authEnabled ||
    (authStatus.user?.role !== 'viewer' && authStatus.authenticated)));

  const { data: filesPage } = useQuery({
    queryKey: ['files', 'simulator-picker'],
    queryFn: () => helmApi.listFiles({ limit: 100 }),
  });
  const sampleFiles = filesPage?.items ?? [];

  const blockMap = useMemo(() => {
    const m = new Map<string, BlockDefinition>();
    for (const b of blocks) m.set(b.blockType, b);
    return m;
  }, [blocks]);
  const blockMapRef = useRef(blockMap);
  blockMapRef.current = blockMap;

  const flowNameMap = useMemo(() => {
    const m: Record<string, string> = {};
    for (const f of flows) m[f.id] = f.name;
    return m;
  }, [flows]);
  const flowNameMapRef = useRef(flowNameMap);
  flowNameMapRef.current = flowNameMap;

  const librariesByFlow = useMemo(() => {
    const m = new Map<string, Library[]>();
    for (const lib of libraries) {
      if (!lib.flowId) continue;
      const arr = m.get(lib.flowId) ?? [];
      arr.push(lib);
      m.set(lib.flowId, arr);
    }
    return m;
  }, [libraries]);

  // Empty `selectedFlowId` shows the Flows Overview; selecting a flow opens the Flow Studio editor.
  const [selectedFlowId, setSelectedFlowId] = useState<string>(() => initialFlowId ?? '');

  useEffect(() => {
    if (initialFlowId) {
      setSelectedFlowId(initialFlowId);
      onConsumedInitialFlow?.();
    }
  }, [initialFlowId, onConsumedInitialFlow]);
  const [overviewSearch, setOverviewSearch] = useState('');
  const [overviewFilter, setOverviewFilter] = useState<'all' | 'custom' | 'templates'>('all');
  const [flowName, setFlowName] = useState('');
  const [flowDesc, setFlowDesc] = useState('');
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);
  const [blockSearch, setBlockSearch] = useState('');
  const [selectedNodeId, setSelectedNodeId] = useState<string | null>(null);
  const [rightTab, setRightTab] = useState<'inspector' | 'simulator'>('inspector');
  const [simFileId, setSimFileId] = useState('');
  const [simulating, setSimulating] = useState(false);
  const [simResult, setSimResult] = useState<FlowSimulationResult | null>(null);

  const [exportModal, setExportModal] = useState<{
    bundle: FlowBundle;
    hasUnsavedEdits: boolean;
  } | null>(null);
  const [exportLoading, setExportLoading] = useState(false);
  const [copiedBundle, setCopiedBundle] = useState(false);

  const [importModalOpen, setImportModalOpen] = useState(false);
  const [importJsonText, setImportJsonText] = useState('');
  const [importNameOverride, setImportNameOverride] = useState('');
  const [importingBundle, setImportingBundle] = useState(false);
  const [importServerError, setImportServerError] = useState<string | null>(null);

  const [nodes, setNodes, onNodesChange] = useNodesState<Node<HelmCanvasNodeData>>([]);
  const [edges, setEdges, onEdgesChange] = useEdgesState<Edge>([]);

  const activeFlow = useMemo(
    () => flows.find((f) => f.id === selectedFlowId) ?? null,
    [flows, selectedFlowId],
  );

  const { screenToFlowPosition } = useReactFlow();
  const [shortcuts, setShortcuts] = useState(false);
  const [preferences, setPreferences] = useState<Record<string, boolean>>(() => {
    try { return JSON.parse(localStorage.getItem('helm.studio.preferences') || '{}') ?? {}; }
    catch { return {}; }
  });
  const locked = preferences['lock.' + selectedFlowId] === true;
  const snap = preferences.snap === true;
  const togglePreference = (key: string) => {
    const next = { ...preferences, [key]: !preferences[key] };
    setPreferences(next);
    try { localStorage.setItem('helm.studio.preferences', JSON.stringify(next)); }
    catch { notify('warn', 'Canvas preferences will reset on reload'); }
  };
  const editable = canWrite && !saving && !locked;
  const history = useRef<FlowHistory | null>(null);
  const [, refreshHistory] = useState(0);
  const snapshot = (): FlowDraft => ({
    name: flowName, description: flowDesc, graph: serializeGraph(nodes, edges),
  });
  const dragging = useRef(false);
  const editGeneration = useRef(0);
  const checkpoint = (group = '') => {
    editGeneration.current++;
    history.current?.checkpoint(snapshot(), group);
    refreshHistory(v => v + 1);
    setSimResult(null);
    setDirty(true);
  };
  const step = (direction: 'undo' | 'redo') => {
    if (!editable || !history.current) return;
    const draft = history.current.step(snapshot(), direction);
    if (!draft) return;
    editGeneration.current++;
    setNodes(hydrateNodes(draft.graph, blockMap, null, flowNameMap));
    setEdges(hydrateEdges(draft.graph, null));
    setFlowName(draft.name);
    setFlowDesc(draft.description);
    setDirty(history.current.isDirty(draft));
    setSelectedNodeId(null);
    setSimResult(null);
  };

  // Auto-select first sample file for simulator
  useEffect(() => {
    if (!simFileId && sampleFiles.length > 0) {
      setSimFileId(sampleFiles[0].id);
    }
  }, [sampleFiles, simFileId]);

  // Hydrate canvas when opening or switching active flow
  const hydratedFlowKey = useRef<string>('');
  const [baseline, setBaseline] = useState('');
  const conflict = Boolean(dirty && activeFlow && baseline && activeFlow.updatedAt !== baseline);
  useEffect(() => {
    if (!activeFlow) {
      hydratedFlowKey.current = '';
      history.current = null;
      return;
    }
    const key = `${activeFlow.id}:${activeFlow.updatedAt}`;
    // A background refresh must not replace the open draft. After save, the
    // query observer can render the previous record once before catching up.
    if (dirty && hydratedFlowKey.current.startsWith(activeFlow.id + ':')) return;
    if (activeFlow.updatedAt !== qc.getQueryData<FlowRecord[]>(['flows'])?.find(f => f.id === activeFlow.id)?.updatedAt) return;
    if (hydratedFlowKey.current === key) return;
    hydratedFlowKey.current = key;
    setBaseline(activeFlow.updatedAt);
    dragging.current = false;
    editGeneration.current++;
    const initialNodes = hydrateNodes(activeFlow.graph, blockMapRef.current, null, flowNameMapRef.current);
    const initialEdges = hydrateEdges(activeFlow.graph, null);
    history.current = new FlowHistory({
      name: activeFlow.name, description: activeFlow.description,
      graph: serializeGraph(initialNodes, initialEdges),
    });
    setFlowName(activeFlow.name);
    setFlowDesc(activeFlow.description);
    setNodes(initialNodes);
    setEdges(initialEdges);
    setSelectedNodeId(null);
    setSimResult(null);
    setDirty(false);
  }, [activeFlow, dirty, qc, setNodes, setEdges]);

  // Attach block schemas and flow-name lookups once data arrives (guarded to prevent re-render loops)
  useEffect(() => {
    if (blockMap.size === 0 && Object.keys(flowNameMap).length === 0) return;
    setNodes((prev) => {
      let changed = false;
      const next = prev.map((n) => {
        const schema = blockMap.get(n.data.blockType);
        const schemaChanged = Boolean(schema && n.data.schema !== schema);
        const namesChanged = n.data.flowNames !== flowNameMap;
        if (schemaChanged || namesChanged) {
          changed = true;
          return {
            ...n,
            data: {
              ...n.data,
              schema: schema ?? n.data.schema,
              flowNames: flowNameMap,
            },
          };
        }
        return n;
      });
      return changed ? next : prev;
    });
  }, [blockMap, flowNameMap, setNodes]);

  // Apply simulation trace highlights onto parent canvas nodes & edges (ignoring nested sub-flow steps)
  useEffect(() => {
    const simIdx = new Map<string, { order: number; branch: string | null }>();
    const visitedEdges = new Set<string>();
    if (simResult) {
      const topSteps = simResult.visitedSteps.filter((s) => !s.subFlowName);
      topSteps.forEach((s, i) => {
        simIdx.set(s.nodeId, { order: i + 1, branch: s.branchTaken });
        if (i + 1 < topSteps.length) {
          const nextStep = topSteps[i + 1];
          visitedEdges.add(`${s.nodeId}:${s.branchTaken ?? ''}->${nextStep.nodeId}`);
        }
      });
    }
    setNodes((prev) => {
      let changed = false;
      const next = prev.map((n) => {
        const t = simIdx.get(n.id);
        const nextOrder = t?.order;
        const nextBranch = t?.branch;
        if (n.data.simOrder === nextOrder && n.data.simBranch === nextBranch) return n;
        changed = true;
        return {
          ...n,
          data: {
            ...n.data,
            simOrder: nextOrder,
            simBranch: nextBranch,
          },
        };
      });
      return changed ? next : prev;
    });
    setEdges((prev) => {
      let changed = false;
      const next = prev.map((e) => {
        const active = visitedEdges.has(`${e.source}:${e.sourceHandle ?? ''}->${e.target}`);
        if (Boolean(e.animated) === active) return e;
        changed = true;
        return {
          ...e,
          animated: active,
          style: active ? { stroke: '#34d399', strokeWidth: 2.5 } : undefined,
        };
      });
      return changed ? next : prev;
    });
  }, [simResult, setNodes, setEdges]);

  const onConnect = (connection: Connection) => {
    if (!editable) return;
    if (!connection.source || !connection.target) return;
    const sh = connection.sourceHandle || 'out';
    // Enforce single outgoing edge per output port (replaces previous connection from same port)
    setEdges((eds) => {
      const filtered = eds.filter(
        (e) => !(e.source === connection.source && (e.sourceHandle || 'out') === sh),
      );
      return addEdge(
        {
          ...connection,
          id: `e-${generateId(6)}`,
          sourceHandle: sh,
          targetHandle: connection.targetHandle || 'in',
        },
        filtered,
      );
    });
    checkpoint();
  };

  const addBlockNode = (def: BlockDefinition, point?: { x: number; y: number }) => {
    if (!editable) return;
    if (def.blockType === 'input_file' || (def.blockType === 'on_flow_error' && nodes.some(n => n.data.blockType === def.blockType))) {
      notify('warn', 'This Flow already has that entry block');
      return;
    }
    const id = `n-${generateId(6)}`;
    const x = 180 + (nodes.length % 4) * 260;
    const y = 120 + Math.floor(nodes.length / 4) * 160;
    const newNode: Node<HelmCanvasNodeData> = {
      id,
      type: 'helmNode',
      position: point ?? { x, y },
      data: {
        blockType: def.blockType,
        label: def.name,
        config: buildDefaultConfig(def),
        schema: def,
        flowNames: flowNameMap,
      },
    };
    setNodes((prev) => [...prev, newNode]);
    setSelectedNodeId(id);
    setRightTab('inspector');
    checkpoint();
  };

  const selectedNode = useMemo(
    () => nodes.find((n) => n.id === selectedNodeId) ?? null,
    [nodes, selectedNodeId],
  );

  const updateSelectedNode = (patch: { label?: string; config?: Record<string, unknown> }) => {
    if (!editable || !selectedNodeId) return;
    setNodes((prev) =>
      prev.map((n) => {
        if (n.id !== selectedNodeId) return n;
        return {
          ...n,
          data: {
            ...n.data,
            label: patch.label !== undefined ? patch.label : n.data.label,
            config: patch.config !== undefined ? patch.config : n.data.config,
          },
        };
      }),
    );
    checkpoint('inspector.' + selectedNodeId + '.' + (patch.label !== undefined ? 'label' :
      Object.keys(patch.config ?? {}).find(k => patch.config?.[k] !== selectedNode?.data.config[k])));
  };

  const duplicateBlock = () => {
    if (!editable || !selectedNode) return;
    const node = snapshot().graph.nodes.find(n => n.id === selectedNode.id);
    const clone = node && copyBlock(node, 'n-' + generateId(6));
    if (!clone) return;
    checkpoint();
    const [item] = hydrateNodes({nodes: [clone], edges: []}, blockMap, null, flowNameMap);
    setNodes(prev => [...prev.map(n => ({...n, selected:false})), {...item, selected:true}]);
    setSelectedNodeId(clone.id);
    setRightTab('inspector');
  };

  const deleteSelectedNode = () => {
    if (!editable || !selectedNodeId) return;
    if (selectedNode?.data.blockType === 'input_file') {
      notify('warn', 'Cannot delete Input File entry node');
      return;
    }
    setNodes((prev) => prev.filter((n) => n.id !== selectedNodeId));
    setEdges((prev) =>
      prev.filter((e) => e.source !== selectedNodeId && e.target !== selectedNodeId),
    );
    setSelectedNodeId(null);
    checkpoint();
  };

  const handleSave = async () => {
    if (!activeFlow || !editable || conflict || !baseline || hydratedFlowKey.current !== activeFlow.id + ':' + baseline) return;
    const savingHistory = history.current;
    setSaving(true);
    try {
      const graph = serializeGraph(nodes, edges);
      const updated = await helmApi.updateFlow(activeFlow.id, {
        expectedUpdatedAt: baseline,
        name: flowName.trim() || activeFlow.name,
        description: flowDesc,
        graph,
      });
      if (history.current === savingHistory) {
        hydratedFlowKey.current = `${updated.id}:${updated.updatedAt}`;
        setBaseline(updated.updatedAt);
        savingHistory?.markSaved({name: updated.name, description: updated.description, graph});
        setFlowName(updated.name);
        setDirty(false);
      }
      qc.setQueryData<FlowRecord[]>(['flows'], old => old?.map(f => f.id === updated.id ? updated : f));
      notify('success', 'Flow saved', `${updated.name} (v${updated.version})`);
      qc.invalidateQueries({ queryKey: ['flows'] });
      qc.invalidateQueries({ queryKey: ['flow-templates'] });
      qc.invalidateQueries({ queryKey: ['flow-revisions', updated.id] });
    } catch (e) {
      void qc.invalidateQueries({ queryKey: ['flows'] });
      notify('error', 'Could not save Flow', e instanceof Error ? e.message : undefined);
    } finally {
      setSaving(false);
    }
  };

  useEffect(() => {
    if (!activeFlow || !canWrite || historyFlow || exportModal || importModalOpen || templatesModalOpen || shortcuts) return;
    const keydown = (event: KeyboardEvent) => {
      if (!(event.ctrlKey || event.metaKey) || event.altKey || event.defaultPrevented) return;
      const key = event.key.toLowerCase();
      if (key === 's') {
        event.preventDefault();
        if (!event.repeat && dirty && editable) void handleSave();
        return;
      }
      if (!editable || (event.target instanceof Element && event.target.closest('input,textarea,select,[contenteditable=true]'))) return;
      if (key !== 'z' && key !== 'y') return;
      event.preventDefault();
      step(key === 'y' || event.shiftKey ? 'redo' : 'undo');
    };
    window.addEventListener('keydown', keydown);
    return () => window.removeEventListener('keydown', keydown);
  });

  const handleCreateNew = async () => {
    if (selectedFlowId && !confirmDiscardIfDirty('create a new flow')) return;
    try {
      const created = await helmApi.createFlow({
        name: `Custom Flow ${flows.length + 1}`,
        description: 'New custom Helm processing flow',
        graph: {
          nodes: [
            {
              id: 'n1',
              blockType: 'input_file',
              label: 'Input File',
              position: { x: 80, y: 180 },
              config: {},
            },
          ],
          edges: [],
        },
      });
      qc.setQueryData<FlowRecord[]>(['flows'], (old) => [...(old ?? []), created]);
      qc.invalidateQueries({ queryKey: ['flows'] });
      qc.invalidateQueries({ queryKey: ['flow-templates'] });
      hydratedFlowKey.current = '';
      setSelectedFlowId(created.id);
      notify('success', 'Created new flow', created.name);
    } catch (e) {
      notify('error', 'Failed to create flow', e instanceof Error ? e.message : undefined);
    }
  };

  const confirmDiscardIfDirty = (actionLabel: string) => {
    if (!dirty) return true;
    return window.confirm(`You have unsaved changes. Discard them and ${actionLabel}?`);
  };

  const openFlowInEditor = (flowId: string) => {
    if (selectedFlowId && flowId !== selectedFlowId && !confirmDiscardIfDirty('switch flows')) {
      return;
    }
    hydratedFlowKey.current = '';
    setSelectedFlowId(flowId);
  };

  const backToOverview = () => {
    if (!confirmDiscardIfDirty('return to the Flows overview')) return;
    hydratedFlowKey.current = '';
    setSelectedFlowId('');
    setSelectedNodeId(null);
    setSimResult(null);
    setDirty(false);
  };

  const handleDuplicateFlow = async (flow: FlowRecord, useCanvas = false) => {
    if (!useCanvas && selectedFlowId && !confirmDiscardIfDirty('duplicate and open the copy')) {
      return;
    }
    try {
      const created = await helmApi.createFlow({
        name: `${(useCanvas ? flowName : flow.name) || flow.name} (Copy)`,
        description: useCanvas ? flowDesc : flow.description,
        graph: useCanvas ? serializeGraph(nodes, edges) : flow.graph,
        isTemplate: false,
      });
      qc.setQueryData<FlowRecord[]>(['flows'], (old) => [...(old ?? []), created]);
      qc.invalidateQueries({ queryKey: ['flows'] });
      qc.invalidateQueries({ queryKey: ['flow-templates'] });
      hydratedFlowKey.current = '';
      setSelectedFlowId(created.id);
      notify('success', 'Duplicated flow', created.name);
    } catch (e) {
      notify('error', 'Duplicate failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDuplicate = async () => {
    if (!activeFlow) return;
    await handleDuplicateFlow(activeFlow, true);
  };

  const handleDeleteFlowByRecord = async (flow: FlowRecord) => {
    const assigned = librariesByFlow.get(flow.id) ?? [];
    const extra =
      assigned.length > 0
        ? `\n\nNote: This flow is currently assigned to ${assigned.map((l) => l.name).join(', ')}.`
        : '';
    if (!window.confirm(`Delete flow "${flow.name}"?${extra}`)) return;
    try {
      await helmApi.deleteFlow(flow.id);
      notify('info', 'Flow deleted', flow.name);
      if (selectedFlowId === flow.id) {
        hydratedFlowKey.current = '';
        setSelectedFlowId('');
        setDirty(false);
      }
      qc.invalidateQueries({ queryKey: ['flows'] });
      qc.invalidateQueries({ queryKey: ['flow-templates'] });
      qc.invalidateQueries({ queryKey: ['libraries'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDeleteFlow = async () => {
    if (!activeFlow) return;
    await handleDeleteFlowByRecord(activeFlow);
  };

  const downloadFlowBundle = (bundle: FlowBundle) => {
    const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    const slug = (bundle.primaryFlow.name || 'helm-flow')
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '');
    a.download = `${slug || 'helm-flow'}.helm-flow.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  const openExportFlowModal = async (flowId: string, hasUnsavedEdits = false) => {
    setExportLoading(true);
    try {
      const bundle = await helmApi.exportFlowBundle(flowId);
      setCopiedBundle(false);
      setExportModal({ bundle, hasUnsavedEdits });
    } catch (e) {
      notify('error', 'Export failed', e instanceof Error ? e.message : undefined);
    } finally {
      setExportLoading(false);
    }
  };

  const handleExportJson = () => {
    if (!activeFlow) return;
    void openExportFlowModal(activeFlow.id, dirty);
  };

  const openImportModal = () => {
    if (selectedFlowId && !confirmDiscardIfDirty('import a flow bundle')) return;
    setImportJsonText('');
    setImportNameOverride('');
    setImportServerError(null);
    setImportModalOpen(true);
  };

  const parsedImportPreview = useMemo(() => {
    const raw = importJsonText.trim();
    if (!raw)
      return {
        bundle: null as FlowBundle | null,
        error: null as string | null,
        plugins: [] as string[],
      };
    try {
      const obj = JSON.parse(raw) as Record<string, unknown>;
      if (!obj || typeof obj !== 'object' || Array.isArray(obj)) {
        return { bundle: null, error: 'Expected a JSON object.', plugins: [] };
      }
      const isValidGraph = (g: unknown): g is FlowGraph => {
        if (!g || typeof g !== 'object' || Array.isArray(g)) return false;
        const gr = g as Record<string, unknown>;
        return Array.isArray(gr.nodes) && Array.isArray(gr.edges);
      };

      let bundle: FlowBundle;
      if (obj.kind === 'helm.flow_bundle' || obj.primaryFlow) {
        if (obj.schemaVersion !== 1) {
          return {
            bundle: null,
            error: `Unsupported schemaVersion "${String(obj.schemaVersion)}" (expected 1).`,
            plugins: [],
          };
        }
        if (obj.kind !== 'helm.flow_bundle') {
          return {
            bundle: null,
            error: `Unexpected bundle kind "${String(obj.kind)}" (expected "helm.flow_bundle").`,
            plugins: [],
          };
        }
        const pf = obj.primaryFlow as Record<string, unknown> | undefined;
        if (!pf || typeof pf !== 'object' || Array.isArray(pf) || !isValidGraph(pf.graph)) {
          return {
            bundle: null,
            error: 'Bundle is missing a valid primaryFlow.graph with nodes and edges arrays.',
            plugins: [],
          };
        }
        const rawSubs = obj.subFlows === undefined ? [] : obj.subFlows;
        if (!Array.isArray(rawSubs)) {
          return { bundle: null, error: 'Bundle subFlows must be an array.', plugins: [] };
        }
        const parsedSubs: FlowBundle['subFlows'] = [];
        for (let idx = 0; idx < rawSubs.length; idx++) {
          const sf = rawSubs[idx] as Record<string, unknown> | undefined;
          if (!sf || typeof sf !== 'object' || Array.isArray(sf) || !isValidGraph(sf.graph)) {
            return {
              bundle: null,
              error: `Bundled subFlows[${idx}] is missing a valid graph with nodes and edges arrays.`,
              plugins: [],
            };
          }
          parsedSubs.push({
            exportKey: String(sf.exportKey ?? `sub_${idx}`),
            name: String(sf.name ?? `Sub-Flow ${idx + 1}`),
            description: String(sf.description ?? ''),
            graph: sf.graph,
          });
        }
        bundle = {
          schemaVersion: 1,
          kind: 'helm.flow_bundle',
          exportedAt: String(obj.exportedAt ?? new Date().toISOString()),
          primaryFlow: {
            exportKey: String(pf.exportKey ?? 'primary'),
            name: String(pf.name ?? 'Imported Flow'),
            description: String(pf.description ?? ''),
            graph: pf.graph,
          },
          subFlows: parsedSubs,
        };
      } else {
        // Backwards-compatible support for legacy bare `{ name, description, graph }` or bare FlowGraph
        const candidateGraph = obj.graph ?? obj;
        if (!isValidGraph(candidateGraph)) {
          return {
            bundle: null,
            error:
              'JSON does not match a Helm flow bundle (missing primaryFlow or graph.nodes/edges).',
            plugins: [],
          };
        }
        bundle = {
          schemaVersion: 1,
          kind: 'helm.flow_bundle',
          exportedAt: new Date().toISOString(),
          primaryFlow: {
            exportKey: 'legacy-primary',
            name: String(obj.name ?? 'Imported Flow'),
            description: String(obj.description ?? ''),
            graph: candidateGraph,
          },
          subFlows: [],
        };
      }

      const unavailable = new Set<string>();
      const pluginSlugs = new Set<string>();
      for (const f of [bundle.primaryFlow, ...bundle.subFlows]) {
        for (const n of f.graph?.nodes ?? []) {
          if (blockMap.size && !blockMap.has(n.blockType)) unavailable.add(f.name + ' / ' + String(n.blockType));
          if (n.blockType === 'external_plugin') {
            const slug = String((n.config as Record<string, unknown>)?.pluginSlug ?? '').trim();
            if (slug) pluginSlugs.add(slug);
          }
        }
      }
      if (unavailable.size) {
        return {bundle:null, error:'Unavailable blocks in this bundle · ' + [...unavailable].join(', '), plugins:[]};
      }
      return { bundle, error: null, plugins: Array.from(pluginSlugs) };
    } catch (e) {
      return {
        bundle: null,
        error: `Invalid JSON: ${e instanceof Error ? e.message : 'parse error'}`,
        plugins: [],
      };
    }
  }, [importJsonText, blockMap]);

  const handleConfirmImportBundle = async () => {
    if (!parsedImportPreview.bundle) return;
    setImportingBundle(true);
    setImportServerError(null);
    try {
      const res = await helmApi.importFlowBundle(
        parsedImportPreview.bundle,
        importNameOverride.trim() || undefined,
      );
      const importedAll = [...res.importedSubFlows, res.primaryFlow];
      qc.setQueryData<FlowRecord[]>(['flows'], (old) => [...(old ?? []), ...importedAll]);
      qc.invalidateQueries({ queryKey: ['flows'] });
      qc.invalidateQueries({ queryKey: ['flow-templates'] });
      hydratedFlowKey.current = '';
      setSelectedFlowId(res.primaryFlow.id);
      setImportModalOpen(false);
      const subNote =
        res.importedSubFlows.length > 0
          ? ` (+ ${res.importedSubFlows.length} sub-flow${res.importedSubFlows.length > 1 ? 's' : ''})`
          : '';
      notify('success', 'Imported flow bundle', `${res.primaryFlow.name}${subNote}`);
      if (res.warnings.length > 0) {
        notify('warn', 'Imported with plugin warnings', res.warnings.join(' '));
      }
    } catch (e) {
      setImportServerError(e instanceof Error ? e.message : 'Failed to import flow bundle');
    } finally {
      setImportingBundle(false);
    }
  };

  const handleSimulate = async () => {
    if (!activeFlow || !simFileId) {
      notify('warn', 'Select an indexed file first to run the Flow Simulator');
      return;
    }
    const generation = editGeneration.current;
    setSimulating(true);
    try {
      const res = await helmApi.simulateFlow(
        activeFlow.id,
        simFileId,
        serializeGraph(nodes, edges),
      );
      if (generation !== editGeneration.current) return;
      setSimResult(res);
      setRightTab('simulator');
    } catch (e) {
      notify('error', 'Simulation failed', e instanceof Error ? e.message : undefined);
    } finally {
      setSimulating(false);
    }
  };

  const filteredBlocks = useMemo(() => {
    const q = blockSearch.trim().toLowerCase();
    return blocks.filter(
      (b) =>
        b.blockType !== 'input_file' &&
        (!q ||
          b.name.toLowerCase().includes(q) ||
          b.category.toLowerCase().includes(q) ||
          b.description.toLowerCase().includes(q)),
    );
  }, [blocks, blockSearch]);

  const filteredFlows = useMemo(() => {
    const q = overviewSearch.trim().toLowerCase();
    return flows.filter((f) => {
      if (overviewFilter === 'custom' && f.isTemplate) return false;
      if (overviewFilter === 'templates' && !f.isTemplate) return false;
      if (!q) return true;
      const inMeta =
        f.name.toLowerCase().includes(q) || f.description.toLowerCase().includes(q);
      const inNodes = f.graph.nodes.some(
        (n) =>
          n.label.toLowerCase().includes(q) || n.blockType.toLowerCase().includes(q),
      );
      return inMeta || inNodes;
    });
  }, [flows, overviewSearch, overviewFilter]);

  const customCount = useMemo(() => flows.filter((f) => !f.isTemplate).length, [flows]);
  const templateCount = useMemo(() => flows.filter((f) => f.isTemplate).length, [flows]);

  const flowBundleModals = (
    <>
      <Modal
        open={Boolean(exportModal)}
        onClose={() => setExportModal(null)}
        title={
          exportModal
            ? `Export Flow Bundle: ${exportModal.bundle.primaryFlow.name}`
            : 'Export Flow Bundle'
        }
        maxWidth="max-w-2xl"
      >
        {exportModal && (
          <div className="space-y-3.5 text-xs">
            {exportModal.hasUnsavedEdits && (
              <div className="rounded-lg border border-amber-500/40 bg-amber-500/10 p-2.5 text-amber-200">
                You have unsaved changes in the editor. Save the flow first if you want your latest
                edits included in this exported bundle.
              </div>
            )}

            <div className="flex flex-wrap items-center gap-2">
              <Badge variant="cyan" className="font-mono">
                {exportModal.bundle.kind} v{exportModal.bundle.schemaVersion}
              </Badge>
              <Badge variant="neutral" className="font-mono">
                {exportModal.bundle.primaryFlow.graph.nodes.length} blocks ·{' '}
                {exportModal.bundle.primaryFlow.graph.edges.length} edges
              </Badge>
              {exportModal.bundle.subFlows.length > 0 && (
                <Badge variant="violet">
                  + {exportModal.bundle.subFlows.length} bundled sub-flow
                  {exportModal.bundle.subFlows.length > 1 ? 's' : ''}
                </Badge>
              )}
            </div>

            {exportModal.bundle.subFlows.length > 0 && (
              <div className="text-[11px] text-slate-400">
                Bundled sub-flows:{' '}
                <span className="text-slate-200">
                  {exportModal.bundle.subFlows.map((s) => s.name).join(', ')}
                </span>
              </div>
            )}

            <pre className="rounded-lg border border-slate-800 bg-code p-3 font-mono text-[10.5px] text-slate-300 overflow-x-auto max-h-72 leading-relaxed">
              {JSON.stringify(exportModal.bundle, null, 2)}
            </pre>

            <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
              <Button variant="ghost" onClick={() => setExportModal(null)}>
                Close
              </Button>
              <Button
                variant="secondary"
                onClick={async () => {
                  try {
                    await navigator.clipboard.writeText(
                      JSON.stringify(exportModal.bundle, null, 2),
                    );
                    setCopiedBundle(true);
                    setTimeout(() => setCopiedBundle(false), 1800);
                  } catch {
                    notify('error', 'Clipboard unavailable');
                  }
                }}
              >
                {copiedBundle ? (
                  <Check className="h-3.5 w-3.5 text-emerald-400" />
                ) : (
                  <Copy className="h-3.5 w-3.5" />
                )}
                {copiedBundle ? 'Copied JSON' : 'Copy JSON'}
              </Button>
              <Button
                variant="primary"
                onClick={() => {
                  downloadFlowBundle(exportModal.bundle);
                  notify('success', 'Downloaded flow bundle', exportModal.bundle.primaryFlow.name);
                }}
              >
                <Download className="h-3.5 w-3.5" /> Download .helm-flow.json
              </Button>
            </div>
          </div>
        )}
      </Modal>

      <Modal
        open={importModalOpen}
        onClose={() => setImportModalOpen(false)}
        title="Import Flow Bundle (.helm-flow.json)"
        maxWidth="max-w-2xl"
      >
        <div className="space-y-3.5 text-xs">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <span className="text-slate-400">
              Upload a <span className="font-mono text-slate-200">.helm-flow.json</span> bundle
              (including nested sub-flows) or paste JSON below.
            </span>
            <label className="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-slate-800/90 px-2.5 py-1 text-[11px] font-medium text-slate-200 hover:bg-slate-700 cursor-pointer">
              <Upload className="h-3.5 w-3.5" /> Choose File
              <input
                type="file"
                accept=".json"
                className="hidden"
                onChange={async (e) => {
                  const f = e.target.files?.[0];
                  if (f) {
                    setImportJsonText(await f.text());
                    setImportServerError(null);
                  }
                  e.target.value = '';
                }}
              />
            </label>
          </div>

          <Textarea
            rows={10}
            value={importJsonText}
            onChange={(e) => {
              setImportJsonText(e.target.value);
              setImportServerError(null);
            }}
            placeholder='{"schemaVersion":1,"kind":"helm.flow_bundle","primaryFlow":{...},"subFlows":[]}'
            className="font-mono text-[11px] leading-relaxed"
          />

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">
              Optional Name Override (leave blank to use bundled name)
            </label>
            <Input
              value={importNameOverride}
              onChange={(e) => setImportNameOverride(e.target.value)}
              placeholder={
                parsedImportPreview.bundle?.primaryFlow.name ?? 'e.g. 4K HEVC Pipeline'
              }
            />
          </div>

          {parsedImportPreview.bundle && (
            <div className="rounded-xl border border-slate-800 bg-field p-3 space-y-1.5">
              <div className="flex items-center gap-2 flex-wrap">
                <Badge variant="emerald">Valid Bundle Preview</Badge>
                <span className="font-semibold text-slate-100">
                  {importNameOverride.trim() || parsedImportPreview.bundle.primaryFlow.name}
                </span>
                <Badge variant="neutral" className="font-mono">
                  {parsedImportPreview.bundle.primaryFlow.graph.nodes.length} blocks
                </Badge>
                {parsedImportPreview.bundle.subFlows.length > 0 && (
                  <Badge variant="violet">
                    + {parsedImportPreview.bundle.subFlows.length} sub-flow
                    {parsedImportPreview.bundle.subFlows.length > 1 ? 's' : ''}
                  </Badge>
                )}
              </div>
              {parsedImportPreview.bundle.subFlows.length > 0 && (
                <div className="text-[11px] text-slate-400">
                  Sub-flows to import &amp; wire automatically:{' '}
                  <span className="text-slate-200">
                    {parsedImportPreview.bundle.subFlows.map((s) => s.name).join(', ')}
                  </span>
                </div>
              )}
              {parsedImportPreview.plugins.length > 0 && (
                <div className="text-[11px] text-amber-300/90">
                  References external plugins:{' '}
                  <span className="font-mono">{parsedImportPreview.plugins.join(', ')}</span>
                </div>
              )}
            </div>
          )}

          {(parsedImportPreview.error || importServerError) && (
            <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 p-2.5 text-rose-200">
              {importServerError || parsedImportPreview.error}
            </div>
          )}

          <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
            <Button variant="ghost" onClick={() => setImportModalOpen(false)}>
              Cancel
            </Button>
            <Button
              variant="primary"
              disabled={!parsedImportPreview.bundle || importingBundle}
              onClick={handleConfirmImportBundle}
            >
              <Upload className="h-3.5 w-3.5" />
              {importingBundle ? 'Importing…' : 'Import Flow Bundle'}
            </Button>
          </div>
        </div>
      </Modal>

      {/* Starter Templates Catalog Modal */}
      <Modal
        open={templatesModalOpen}
        onClose={() => setTemplatesModalOpen(false)}
        title={`Starter Flow Templates (${flowTemplates.length - missingTemplates.length}/${flowTemplates.length} installed)`}
        maxWidth="max-w-3xl"
      >
        <div className="space-y-3 text-xs">
          <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800 bg-inset px-3 py-2">
            <span className="text-slate-400">
              Installing missing starter templates preserves all existing flows, edits, and
              intentional deletions.
            </span>
            {canWrite && missingTemplates.length > 0 && (
              <Button
                variant="primary"
                size="xs"
                disabled={installingTemplates !== null}
                onClick={() => void handleInstallTemplates()}
              >
                <Sparkles className="h-3.5 w-3.5" />
                {installingTemplates === 'all'
                  ? 'Installing…'
                  : `Install All Missing (${missingTemplates.length})`}
              </Button>
            )}
          </div>

          <div className="space-y-2 max-h-[60vh] overflow-y-auto pr-1">
            <Input type="search" placeholder="Find a template by name" value={templateSearch}
              onChange={e => setTemplateSearch(e.target.value)} />
            {!flowTemplates.some(t => t.name.toLowerCase().includes(templateSearch.trim().toLowerCase())) &&
              <p className="p-3 text-slate-400">No matching templates.</p>}
            {flowTemplates.filter(t => t.name.toLowerCase().includes(templateSearch.trim().toLowerCase())).map((tpl) => (
              <div
                key={tpl.key}
                className="rounded-xl border border-slate-800 bg-inset p-3 flex flex-wrap items-start justify-between gap-3"
              >
                <div className="min-w-0 flex-1 space-y-1">
                  <div className="flex items-center gap-2 flex-wrap">
                    <span className="font-semibold text-slate-100">{tpl.name}</span>
                    {tpl.installed ? (
                      <>
                        <Badge variant="emerald">Installed</Badge>
                        {tpl.modified && <Badge variant="amber">Edited</Badge>}
                      </>
                    ) : (
                      <Badge variant="cyan">Missing</Badge>
                    )}
                    <Badge variant="neutral">{tpl.nodeCount} blocks</Badge>
                  </div>
                  <p className="text-slate-400">{tpl.description}</p>
                </div>
                <div className="shrink-0">
                  {tpl.installed && tpl.installedFlowId ? (
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => {
                        setTemplatesModalOpen(false);
                        openFlowInEditor(tpl.installedFlowId!);
                      }}
                    >
                      Open
                    </Button>
                  ) : (
                    canWrite && (
                      <Button
                        variant="primary"
                        size="xs"
                        disabled={installingTemplates !== null}
                        onClick={() => void handleInstallTemplates([tpl.key])}
                      >
                        <Plus className="h-3.5 w-3.5" />
                        {installingTemplates === tpl.key ? 'Installing…' : 'Install'}
                      </Button>
                    )
                  )}
                </div>
              </div>
            ))}
          </div>
        </div>
      </Modal>

      <RevisionHistoryModal
        open={Boolean(historyFlow)}
        onClose={() => setHistoryFlow(null)}
        entityType="flow"
        entityName={historyFlow?.name ?? ''}
        revisions={flowRevisions}
        loading={flowRevisionsLoading}
        canRestore={canWrite}
        onRestore={handleRestoreFlowRevision}
      />
    </>
  );

  if (!activeFlow) {
    return (
      <div className="mx-auto max-w-7xl space-y-5">
        <Panel>
          <PanelHeader
            title="Flows"
            subtitle="Visual media-processing DAGs — open any flow to edit its pipeline or run the Dry-Run Simulator"
            icon={<GitBranch className="h-4 w-4 text-cyan-400" />}
            action={
              canWrite ? (
                <div className="flex items-center gap-2">
                  <Button
                    variant="secondary"
                    size="xs"
                    onClick={() => setTemplatesModalOpen(true)}
                  >
                    <Sparkles className="h-3.5 w-3.5 text-cyan-400" />
                    Starter Templates
                    {missingTemplates.length > 0 ? ` (+${missingTemplates.length})` : ''}
                  </Button>
                  <Button variant="secondary" size="xs" onClick={openImportModal}>
                    <Upload className="h-3.5 w-3.5" /> Import Flow
                  </Button>
                  <Button variant="primary" size="xs" onClick={handleCreateNew}>
                    <Plus className="h-3.5 w-3.5" /> New Flow
                  </Button>
                </div>
              ) : (
                <Badge variant="neutral">Read-only</Badge>
              )
            }
          />
          <div className="p-4 flex flex-wrap items-center justify-between gap-3">
            <div className="relative w-full sm:w-80">
              <Search className="h-3.5 w-3.5 text-slate-500 absolute left-2.5 top-2.5" />
              <Input
                className="!pl-8"
                placeholder="Search flows by name, description, or block…"
                value={overviewSearch}
                onChange={(e) => setOverviewSearch(e.target.value)}
              />
            </div>

            <div className="flex items-center gap-1.5 text-xs">
              {(
                [
                  { id: 'all', label: `All (${flows.length})` },
                  { id: 'custom', label: `Custom (${customCount})` },
                  { id: 'templates', label: `Templates (${templateCount})` },
                ] as const
              ).map((tab) => (
                <button
                  key={tab.id}
                  type="button"
                  onClick={() => setOverviewFilter(tab.id)}
                  className={`rounded-lg border px-2.5 py-1 text-[11px] font-medium transition-colors cursor-pointer ${
                    overviewFilter === tab.id
                      ? 'border-cyan-500/40 bg-cyan-500/15 text-cyan-200'
                      : 'border-slate-800 bg-inset text-slate-400 hover:text-slate-200'
                  }`}
                >
                  {tab.label}
                </button>
              ))}
            </div>
          </div>
        </Panel>

        {canWrite && missingTemplates.length > 0 && (
          <div className="rounded-xl border border-cyan-500/35 bg-cyan-500/8 px-4 py-3 flex flex-wrap items-center justify-between gap-3 text-xs">
            <div className="flex items-center gap-2.5 min-w-0">
              <Sparkles className="h-4 w-4 text-cyan-400 shrink-0" />
              <div className="text-slate-200">
                <span className="font-semibold">
                  {missingTemplates.length} built-in starter Flow template
                  {missingTemplates.length > 1 ? 's are' : ' is'} not installed.
                </span>{' '}
                <span className="text-slate-400">
                  Add missing templates without overwriting your existing flows or edits.
                </span>
              </div>
            </div>
            <div className="flex items-center gap-2 shrink-0">
              <Button
                variant="secondary"
                size="xs"
                onClick={() => setTemplatesModalOpen(true)}
              >
                Review
              </Button>
              <Button
                variant="primary"
                size="xs"
                disabled={installingTemplates !== null}
                onClick={() => void handleInstallTemplates()}
              >
                <Plus className="h-3.5 w-3.5" />
                {installingTemplates === 'all'
                  ? 'Installing…'
                  : `Install Missing (${missingTemplates.length})`}
              </Button>
            </div>
          </div>
        )}

        <Panel>
          <PanelHeader
            title={`Your Flows (${filteredFlows.length})`}
            subtitle="Click a flow to open the visual Flow Studio editor"
          />
          <div className="p-4">
            {flowsLoading ? (
              <div className="py-10 text-center text-xs font-mono text-slate-400">
                Loading flows…
              </div>
            ) : flowsIsError ? (
              <EmptyState
                icon={<GitBranch className="h-7 w-7 text-rose-400" />}
                title="Failed to load flows"
                description={
                  flowsError instanceof Error
                    ? flowsError.message
                    : 'Could not reach the Helm server to load flows.'
                }
                action={
                  <Button variant="secondary" size="sm" onClick={() => void refetchFlows()}>
                    Retry
                  </Button>
                }
              />
            ) : filteredFlows.length === 0 ? (
              <EmptyState
                icon={<GitBranch className="h-7 w-7 text-slate-500" />}
                title={flows.length === 0 ? 'No flows created yet' : 'No flows match your filter'}
                description={
                  flows.length === 0
                    ? 'Create your first visual transcoding, remuxing, or health-check pipeline.'
                    : 'Try clearing the search query or switching the filter tab above.'
                }
                action={
                  flows.length === 0 && canWrite ? (
                    <Button variant="primary" size="sm" onClick={handleCreateNew}>
                      <Plus className="h-3.5 w-3.5" /> Create Flow
                    </Button>
                  ) : undefined
                }
              />
            ) : (
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-3">
                {filteredFlows.map((flow) => {
                  const assignedLibs = librariesByFlow.get(flow.id) ?? [];
                  const highlights = summarizeFlowHighlights(flow);
                  return (
                    <div
                      key={flow.id}
                      onClick={() => openFlowInEditor(flow.id)}
                      className="group rounded-xl border border-slate-800 bg-inset hover:border-cyan-500/45 transition-colors p-4 flex flex-col justify-between gap-3 cursor-pointer"
                    >
                      <div className="space-y-2">
                        <div className="flex items-start justify-between gap-2">
                          <div className="min-w-0">
                            <div className="flex items-center gap-2 flex-wrap">
                              <span className="text-sm font-semibold text-slate-100 group-hover:text-cyan-200 transition-colors truncate">
                                {flow.name}
                              </span>
                              <Badge variant="neutral" className="font-mono">
                                v{flow.version}
                              </Badge>
                              {flow.isTemplate && <Badge variant="violet">★ Template</Badge>}
                            </div>
                            <p className="text-xs text-slate-400 mt-1 line-clamp-2">
                              {flow.description || 'No description'}
                            </p>
                          </div>
                        </div>

                        {highlights.length > 0 && (
                          <div className="flex flex-wrap gap-1">
                            {highlights.map((tag) => (
                              <Badge key={tag.label} variant={tag.variant}>
                                {tag.label}
                              </Badge>
                            ))}
                          </div>
                        )}

                        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-slate-400">
                          <span className="font-mono">
                            {flow.graph.nodes.length} blocks · {flow.graph.edges.length} edges
                          </span>
                          <span>updated {formatRelativeTime(flow.updatedAt)}</span>
                          {assignedLibs.length > 0 ? (
                            <span className="inline-flex items-center gap-1 text-cyan-300">
                              <Layers className="h-3 w-3" />
                              {assignedLibs.map((l) => l.name).join(', ')}
                            </span>
                          ) : (
                            <span className="text-slate-500">Unassigned</span>
                          )}
                        </div>
                      </div>

                      <div
                        className="flex items-center justify-end gap-1.5 border-t border-slate-800/80 pt-2.5"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <Button
                          variant="primary"
                          size="xs"
                          onClick={() => openFlowInEditor(flow.id)}
                        >
                          <Pencil className="h-3.5 w-3.5" /> Open Editor
                        </Button>
                        {canWrite && (
                          <Button
                            variant="secondary"
                            size="xs"
                            onClick={() => handleDuplicateFlow(flow, false)}
                            title="Duplicate flow"
                          >
                            <Copy className="h-3.5 w-3.5" /> Duplicate
                          </Button>
                        )}
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={() => setHistoryFlow({ id: flow.id, name: flow.name })}
                          title="View revision history and restore earlier versions"
                        >
                          <History className="h-3.5 w-3.5" />
                        </Button>
                        <Button
                          variant="secondary"
                          size="xs"
                          disabled={exportLoading}
                          onClick={() => openExportFlowModal(flow.id, false)}
                          title="Export portable flow bundle (includes sub-flows)"
                        >
                          <Download className="h-3.5 w-3.5" />
                        </Button>
                        {canWrite && (
                          <Button
                            variant="danger"
                            size="xs"
                            onClick={() => handleDeleteFlowByRecord(flow)}
                            title="Delete flow"
                          >
                            <Trash2 className="h-3.5 w-3.5" />
                          </Button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </Panel>
        {flowBundleModals}
      </div>
    );
  }

  return (
    <div className="flex flex-col h-[calc(100vh-5.5rem)] gap-3">
      {/* Top Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-800 bg-panel px-3 py-2">
        <div className="flex flex-wrap items-center gap-2">
          <Button variant="ghost" size="xs" onClick={backToOverview}>
            <ArrowLeft className="h-3.5 w-3.5" /> All Flows
          </Button>
          <div className="h-4 w-px bg-slate-800" />
          <Select
            className="!w-60"
            value={selectedFlowId}
            onChange={(e) => openFlowInEditor(e.target.value)}
          >
            {flows.map((f) => (
              <option key={f.id} value={f.id}>
                {f.isTemplate ? '★ ' : ''}
                {f.name} (v{f.version})
              </option>
            ))}
          </Select>
          <Input
            className="!w-52"
            value={flowName}
            disabled={!editable}
            onChange={(e) => {
              checkpoint('name');
              setFlowName(e.target.value);
            }}
            placeholder="Flow name"
          />
          {dirty && <Badge variant="amber">Unsaved</Badge>}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          {canWrite && (
            <>
              <Button variant="secondary" size="xs" onClick={handleCreateNew}>
                <Plus className="h-3.5 w-3.5" /> New
              </Button>
              <Button variant="secondary" size="xs" onClick={handleDuplicate} disabled={!activeFlow}>
                <Copy className="h-3.5 w-3.5" /> Duplicate
              </Button>
              <Button
                variant="secondary"
                size="xs"
                disabled={!editable}
                onClick={() => {
                  checkpoint();
                  setNodes((prev) => autoLayoutNodes(prev, edges));
                }}
              >
                <LayoutGrid className="h-3.5 w-3.5" /> Tidy
              </Button>
            </>
          )}
          <Button
            variant="secondary"
            size="xs"
            disabled={!activeFlow}
            onClick={() => {
              if (!activeFlow) return;
              if (dirty && !confirmDiscardIfDirty('view revision history')) return;
              setHistoryFlow({ id: activeFlow.id, name: activeFlow.name });
            }}
            title="View revision history and restore previous versions of this flow"
          >
            <History className="h-3.5 w-3.5" /> History
          </Button>
          <Button
            variant="secondary"
            size="xs"
            onClick={handleExportJson}
            disabled={!activeFlow || exportLoading}
          >
            <Download className="h-3.5 w-3.5" /> Export
          </Button>
          {canWrite && (
            <Button variant="secondary" size="xs" onClick={openImportModal}>
              <Upload className="h-3.5 w-3.5" /> Import
            </Button>
          )}
          <Button
            variant="secondary"
            size="xs"
            onClick={() => setRightTab('simulator')}
          >
            <FlaskConical className="h-3.5 w-3.5 text-emerald-400" /> Simulator
          </Button>
          {canWrite && (
            <>
              <Button variant="danger" size="xs" onClick={handleDeleteFlow} disabled={!activeFlow}>
                <Trash2 className="h-3.5 w-3.5" />
              </Button>
              <Button variant="primary" size="xs" onClick={handleSave} disabled={!editable || !activeFlow || conflict || !baseline}>
                <Save className="h-3.5 w-3.5" /> {saving ? 'Saving…' : 'Save Flow'}
              </Button>
            </>
          )}
        </div>
      </div>

      <div className="flex flex-wrap items-center gap-2 text-xs text-slate-400">
        {canWrite && <>
          <Button variant="secondary" size="xs" disabled={!editable || !history.current?.canUndo} onClick={() => step('undo')}><Undo2 className="h-3.5 w-3.5" /> Undo</Button>
          <Button variant="secondary" size="xs" disabled={!editable || !history.current?.canRedo} onClick={() => step('redo')}><Redo2 className="h-3.5 w-3.5" /> Redo</Button>
          <Button variant="secondary" size="xs" aria-pressed={snap} onClick={() => togglePreference('snap')}>
            <Magnet className="h-3.5 w-3.5" /> Snap {snap ? 'on' : 'off'}
          </Button>
          <Button variant="secondary" size="xs" aria-pressed={locked} onClick={() => togglePreference('lock.' + selectedFlowId)}>
            {locked ? <Lock className="h-3.5 w-3.5" /> : <Unlock className="h-3.5 w-3.5" />} {locked ? 'Unlock canvas' : 'Lock canvas'}
          </Button>
        </>}
        {locked && <span>Locked for inspection</span>}
        {blocks.length > 0 && nodes.some(n => !blockMap.has(n.data.blockType)) &&
          <span className="text-amber-300">Unavailable blocks · {[...new Set(nodes.filter(n => !blockMap.has(n.data.blockType)).map(n => n.data.blockType))].join(', ')}</span>}
        <Button variant="ghost" size="xs" className="ml-auto" onClick={() => setShortcuts(true)}><Keyboard className="h-4 w-4" /> Shortcuts</Button>
      </div>
      <Modal open={shortcuts} onClose={() => setShortcuts(false)} title="Flow Studio shortcuts">
        <dl className="grid grid-cols-2 gap-3 text-sm">
          <dt>Ctrl / ⌘ S</dt><dd>Save Flow</dd>
          <dt>Ctrl / ⌘ Z</dt><dd>Undo</dd>
          <dt>Ctrl / ⌘ Shift Z</dt><dd>Redo</dd>
          <dt>Shift + drag</dt><dd>Select multiple blocks</dd>
          <dt>Delete / Backspace</dt><dd>Remove selection</dd>
          <dt>Double-click a block</dt><dd>Open inspector</dd>
        </dl>
      </Modal>

      {conflict && (
        <div role="alert" className="flex items-center gap-3 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-200">
          <span className="mr-auto">A newer revision is available. Duplicate this draft to keep your edits, or reload to discard them.</span>
          <Button size="xs" variant="secondary" onClick={handleDuplicate}>Duplicate draft</Button>
          <Button size="xs" variant="ghost" onClick={() => {
            if (confirmDiscardIfDirty('reload the saved revision')) setDirty(false);
          }}>Reload</Button>
        </div>
      )}

      {/* Main 3-Pane Workspace */}
      <div className="flex-1 grid grid-cols-12 gap-3 min-h-0">
        {/* Left Palette */}
        <div className="col-span-3 xl:col-span-2 rounded-xl border border-slate-800 bg-panel flex flex-col min-h-0 overflow-hidden">
          <div className="border-b border-slate-800 p-2.5">
            <div className="relative">
              <Search className="h-3.5 w-3.5 text-slate-500 absolute left-2.5 top-2" />
              <Input
                className="!pl-8"
                placeholder="Filter blocks…"
                value={blockSearch}
                onChange={(e) => setBlockSearch(e.target.value)}
              />
            </div>
          </div>
          <div className="flex-1 overflow-y-auto p-2 space-y-3">
            {!canWrite && (
              <div className="rounded-lg border border-slate-800 bg-inset p-2 text-[11px] text-slate-400">
                Read-only mode — click any node on the canvas to inspect its configuration.
              </div>
            )}
            {CATEGORIES.map((cat) => {
              const items = filteredBlocks.filter((b) => b.category === cat);
              if (items.length === 0) return null;
              return (
                <div key={cat} className="space-y-1">
                  <div className="px-1 text-[10px] font-mono uppercase tracking-wider text-slate-500">
                    {cat}
                  </div>
                  {items.map((def) => (
                    <button
                      key={def.blockType}
                      type="button"
                      disabled={!editable || (def.blockType === 'on_flow_error' && nodes.some(n => n.data.blockType === def.blockType))}
                      draggable={editable}
                      onDragStart={event => {
                        event.dataTransfer.setData('application/x-helm-block', def.blockType);
                        event.dataTransfer.effectAllowed = 'copy';
                      }}
                      onClick={() => addBlockNode(def)}
                      title={def.description}
                      className="w-full rounded-lg border border-slate-800/80 bg-inset px-2.5 py-1.5 text-left hover:border-cyan-500/50 hover:bg-slate-800/60 transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed disabled:hover:border-slate-800/80 disabled:hover:bg-inset"
                    >
                      <div className="text-[11.5px] font-medium text-slate-200 truncate">
                        + {def.name}
                      </div>
                    </button>
                  ))}
                </div>
              );
            })}
          </div>
        </div>

        {/* Center Canvas */}
        <div className="col-span-6 xl:col-span-7 rounded-xl border border-slate-800 bg-canvas overflow-hidden relative">
          <ReactFlow
            nodes={nodes}
            edges={edges}
            nodeTypes={NODE_TYPES}
            snapToGrid={snap}
            snapGrid={[20, 20]}
            selectionKeyCode="Shift"
            onDragOver={e => {
              if (!editable || !e.dataTransfer.types.includes('application/x-helm-block')) return;
              e.preventDefault();
              e.dataTransfer.dropEffect = 'copy';
            }}
            onDrop={e => {
              if (!editable) return;
              e.preventDefault();
              const def = blockMap.get(e.dataTransfer.getData('application/x-helm-block'));
              if (def) addBlockNode(def, screenToFlowPosition({ x: e.clientX, y: e.clientY }, {snapToGrid:snap}));
            }}
            onNodeDoubleClick={(_,node) => {setSelectedNodeId(node.id); setRightTab('inspector');}}
            nodesDraggable={editable}
            nodesConnectable={editable}
            onNodesChange={(changes) => {
              // Never allow keyboard Delete/Backspace to remove the Input File entry node,
              // and block mutating node changes in read-only viewer mode while keeping selection.
              const entryIds = new Set(
                nodes.filter((n) => n.data.blockType === 'input_file').map((n) => n.id),
              );
              const safeChanges = changes.filter((c) => {
                if (c.type === 'remove' && entryIds.has(c.id)) return false;
                if (!editable && (c.type === 'position' || c.type === 'remove' || c.type === 'add' || c.type === 'replace')) {
                  return false;
                }
                return true;
              });
              if (safeChanges.length === 0) return;
              onNodesChange(safeChanges);
              if (editable && safeChanges.some((c) => c.type === 'position' || c.type === 'remove')) {
                if (safeChanges.some(c => c.type === 'remove')) {
                  checkpoint('delete');
                } else {
                  // Each pointer gesture is one step regardless of how long the drag lasts.
                  const moving = safeChanges.some(c => c.type === 'position' && c.dragging);
                  if (!dragging.current) checkpoint(moving ? '' : 'keyboard-move');
                  dragging.current = moving;
                }
              }
            }}
            onEdgesChange={(changes) => {
              const safeChanges = editable
                ? changes
                : changes.filter((c) => c.type === 'select');
              if (safeChanges.length === 0) return;
              onEdgesChange(safeChanges);
              if (editable && safeChanges.some((c) => c.type === 'remove')) {
                checkpoint('delete');
              }
            }}
            onConnect={onConnect}
            onNodeClick={(_, node) => {
              setSelectedNodeId(node.id);
              setRightTab('inspector');
            }}
            onPaneClick={() => setSelectedNodeId(null)}
            fitView
            deleteKeyCode={editable ? ['Backspace', 'Delete'] : null}
          >
            <Background color="var(--color-slate-700)" gap={20} size={1} />
            <Controls showInteractive={false} />
            <MiniMap nodeColor="var(--color-slate-600)" />
          </ReactFlow>
        </div>

        {/* Right Panel: Inspector or Simulator */}
        <div className="col-span-3 rounded-xl border border-slate-800 bg-panel flex flex-col min-h-0 overflow-hidden">
          <div className="flex border-b border-slate-800">
            <button
              onClick={() => setRightTab('inspector')}
              className={`flex-1 py-2 text-xs font-medium cursor-pointer border-b-2 transition-colors ${
                rightTab === 'inspector'
                  ? 'border-cyan-400 text-cyan-200 bg-cyan-500/5'
                  : 'border-transparent text-slate-400 hover:text-slate-200'
              }`}
            >
              Inspector
            </button>
            <button
              onClick={() => setRightTab('simulator')}
              className={`flex-1 py-2 text-xs font-medium cursor-pointer border-b-2 transition-colors ${
                rightTab === 'simulator'
                  ? 'border-emerald-400 text-emerald-200 bg-emerald-500/5'
                  : 'border-transparent text-slate-400 hover:text-slate-200'
              }`}
            >
              Dry-Run Simulator
            </button>
          </div>

          <div className="flex-1 overflow-y-auto p-3 space-y-3">
            {rightTab === 'inspector' ? (
              selectedNode ? (
                <>
                  <div className="flex items-start justify-between gap-2">
                    <div>
                      <Badge variant="cyan">{selectedNode.data.schema?.category ?? 'node'}</Badge>
                      <div className="mt-1 text-xs font-semibold text-slate-100">
                        {selectedNode.data.schema?.name ?? selectedNode.data.blockType}
                      </div>
                      <p className="mt-0.5 text-[11px] text-slate-400">
                        {selectedNode.data.schema?.description}
                      </p>
                    </div>
                    {editable && selectedNode.data.blockType !== 'input_file' && (
                      <Button variant="danger" size="xs" onClick={deleteSelectedNode}>
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    )}
                  </div>

                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">Display Label</label>
                    <Input
                      value={selectedNode.data.label}
                      disabled={!editable}
                      onChange={(e) => updateSelectedNode({ label: e.target.value })}
                    />
                  </div>

                  {editable && !['input_file','on_flow_error'].includes(selectedNode.data.blockType) &&
                    <Button variant="secondary" size="xs" onClick={duplicateBlock}><Copy className="h-3.5 w-3.5" /> Duplicate block</Button>}
                  {selectedNode.data.schema?.outputs.length ? (
                    <div className="text-xs text-slate-400">
                      <span className="font-medium">Output branches</span>
                      {selectedNode.data.schema.outputs.map(port => {
                        const edge = edges.find(e => e.source === selectedNode.id && e.sourceHandle === port.id);
                        const target = nodes.find(n => n.id === edge?.target);
                        return <div key={port.id} className="mt-1 break-words">{port.label} → {target?.data.label ?? 'Unconnected'}</div>;
                      })}
                    </div>
                  ) : null}
                  {(selectedNode.data.schema?.inputs ?? []).map((field) => {
                    const val =
                      selectedNode.data.config[field.key] !== undefined
                        ? selectedNode.data.config[field.key]
                        : field.defaultValue;
                    const setVal = (nextVal: unknown) =>
                      updateSelectedNode({
                        config: { ...selectedNode.data.config, [field.key]: nextVal },
                      });

                    return (
                      <div key={field.key} className="space-y-1">
                        {field.inputType !== 'switch' && (
                          <label className="block text-[11px] text-slate-400">
                            {field.label}
                          </label>
                        )}
                        {field.inputType === 'select' && (
                          <Select
                            value={String(val ?? '')}
                            disabled={!editable}
                            onChange={(e) => setVal(e.target.value)}
                          >
                            {field.options.map((o) => (
                              <option key={o.value} value={o.value}>
                                {o.label}
                              </option>
                            ))}
                          </Select>
                        )}
                        {field.inputType === 'flow_select' && (() => {
                          const currentId = String(val ?? '');
                          const selectableFlows = flows.filter((f) => f.id !== activeFlow?.id);
                          const hasCurrent = selectableFlows.some((f) => f.id === currentId);
                          return (
                            <div className="space-y-1.5">
                              <Select
                                value={currentId}
                                disabled={!editable}
                                onChange={(e) => setVal(e.target.value)}
                              >
                                <option value="">Select a saved Flow…</option>
                                {currentId && !hasCurrent && (
                                  <option value={currentId}>
                                    Unknown / deleted flow ({currentId})
                                  </option>
                                )}
                                {selectableFlows.map((f) => (
                                  <option key={f.id} value={f.id}>
                                    {f.isTemplate ? '★ ' : ''}
                                    {f.name} (v{f.version})
                                  </option>
                                ))}
                              </Select>
                              {currentId && hasCurrent && (
                                <Button
                                  variant="ghost"
                                  size="xs"
                                  onClick={() => openFlowInEditor(currentId)}
                                >
                                  <GitBranch className="h-3 w-3 text-violet-400" />
                                  Open Sub-Flow in Editor
                                </Button>
                              )}
                            </div>
                          );
                        })()}
                        {field.inputType === 'text' && (
                          <Input
                            value={String(val ?? '')}
                            disabled={!editable}
                            placeholder={field.placeholder ?? undefined}
                            onChange={(e) => setVal(e.target.value)}
                          />
                        )}
                        {field.inputType === 'textarea' && (
                          <Textarea
                            rows={3}
                            value={String(val ?? '')}
                            disabled={!editable}
                            placeholder={field.placeholder ?? undefined}
                            onChange={(e) => setVal(e.target.value)}
                          />
                        )}
                        {field.inputType === 'number' && (
                          <Input
                            type="number"
                            value={Number(val ?? 0)}
                            disabled={!editable}
                            onChange={(e) => setVal(Number(e.target.value))}
                          />
                        )}
                        {field.inputType === 'switch' && (
                          <Switch
                            checked={Boolean(val)}
                            disabled={!editable}
                            onChange={(checked) => setVal(checked)}
                            label={field.label}
                          />
                        )}
                        {field.help && (
                          <div className="text-[10.5px] text-slate-500">{field.help}</div>
                        )}
                      </div>
                    );
                  })}
                </>
              ) : (
                <div className="space-y-3">
                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">
                      Flow Description
                    </label>
                    <Textarea
                      rows={3}
                      value={flowDesc}
                      disabled={!editable}
                      onChange={(e) => {
                        checkpoint('description');
                        setFlowDesc(e.target.value);
                      }}
                    />
                  </div>
                  <EmptyState
                    icon={<GitBranch className="h-5 w-5" />}
                    title="Select a block"
                    description="Click any node on the canvas to configure its parameters, or add blocks from the left palette."
                  />
                </div>
              )
            ) : (
              <div className="space-y-3">
                <div className="text-[11px] text-slate-400">
                  Dry-run this flow against any indexed file's real <code className="text-cyan-300">ffprobe</code> metadata without touching disk.
                </div>
                <div>
                  <label className="block text-[11px] text-slate-400 mb-1">Test Media File</label>
                  <Select
                    value={simFileId}
                    onChange={(e) => setSimFileId(e.target.value)}
                  >
                    {sampleFiles.length === 0 ? (
                      <option value="">No scanned files yet</option>
                    ) : (
                      sampleFiles.map((f) => (
                        <option key={f.id} value={f.id}>
                          {f.fileName} ({f.videoCodec ?? '?'} {f.videoHeight ?? '?'}p)
                        </option>
                      ))
                    )}
                  </Select>
                </div>
                <div className="flex gap-2">
                  <Button
                    variant="primary"
                    className="flex-1"
                    disabled={!canWrite || simulating || !simFileId || !activeFlow}
                    onClick={handleSimulate}
                    title={!canWrite ? 'Operator or admin role required to run simulations' : undefined}
                  >
                    <Play className="h-3.5 w-3.5" />
                    {simulating ? 'Simulating…' : 'Run Dry-Run'}
                  </Button>
                  {simResult && (
                    <Button variant="ghost" size="xs" onClick={() => setSimResult(null)}>
                      Clear
                    </Button>
                  )}
                </div>

                {simResult && (
                  <div className="space-y-2.5 pt-2 border-t border-slate-800">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <Badge
                        variant={
                          simResult.finalOutcome === 'replace' || simResult.finalOutcome === 'stage'
                            ? 'emerald'
                            : simResult.finalOutcome === 'fail'
                              ? 'rose'
                              : 'amber'
                        }
                      >
                        Outcome: {simResult.finalOutcome}
                      </Badge>
                      <Badge variant={simResult.usesGpu ? 'violet' : 'neutral'}>
                        <Sparkles className="h-3 w-3" />
                        {simResult.usesGpu ? 'GPU Slot' : 'CPU Slot'}
                      </Badge>
                    </div>

                    {simResult.warnings.map((w, i) => (
                      <div
                        key={i}
                        className="rounded-lg border border-amber-500/35 bg-amber-500/10 p-2 text-[11px] text-amber-200"
                      >
                        {w}
                      </div>
                    ))}

                    <div className="space-y-1.5">
                      {simResult.visitedSteps.map((st, idx) => (
                        <div
                          key={`${st.nodeId}-${idx}`}
                          className={`rounded-lg border p-2 text-[11px] space-y-1 ${
                            st.subFlowName
                              ? 'ml-3 border-violet-500/35 bg-violet-500/5'
                              : 'border-slate-800 bg-inset'
                          }`}
                        >
                          <div className="flex items-center justify-between gap-1 flex-wrap">
                            <span className="font-semibold text-slate-200 truncate">
                              {idx + 1}. {st.label}
                            </span>
                            <div className="flex items-center gap-1">
                              {st.subFlowName && (
                                <Badge variant="violet">↳ {st.subFlowName}</Badge>
                              )}
                              {typeof st.attempt === 'number' && (
                                <Badge variant="amber">Attempt #{st.attempt}</Badge>
                              )}
                              {st.branchTaken && <Badge variant="cyan">{st.branchTaken}</Badge>}
                            </div>
                          </div>
                          <div className="text-slate-400">{st.summary}</div>
                          {st.commandPreview && (
                            <pre className="mt-1 rounded bg-code p-1.5 text-[10px] font-mono text-cyan-300 overflow-x-auto whitespace-pre-wrap break-all">
                              {st.commandPreview}
                            </pre>
                          )}
                        </div>
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      </div>
      {flowBundleModals}
    </div>
  );
}

export function FlowsPage({
  initialFlowId,
  onConsumedInitialFlow,
}: {
  initialFlowId?: string | null;
  onConsumedInitialFlow?: () => void;
} = {}) {
  return (
    <ReactFlowProvider>
      <FlowStudioInner
        initialFlowId={initialFlowId}
        onConsumedInitialFlow={onConsumedInitialFlow}
      />
    </ReactFlowProvider>
  );
}
