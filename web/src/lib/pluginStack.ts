import type { FlowGraph, PluginRecord } from '../types/helm';

export interface StackStep {
  id: string;
  enabled: boolean;
  inputs: string;
}

const isObject = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === 'object' && !Array.isArray(value);

export function parseStack(text: string): StackStep[] {
  const raw: unknown = JSON.parse(text);
  if (isObject(raw) && (Object.keys(raw).length !== 1 || !('plugins' in raw || 'stack' in raw))) {
    throw new Error('Use an array or a single plugins or stack field.');
  }
  const list = isObject(raw) ? raw.plugins ?? raw.stack : raw;
  if (!Array.isArray(list) || !list.length) throw new Error('Paste a nonempty JSON array of plugin steps.');
  return list.map((entry: unknown, index) => {
    if (!isObject(entry)) throw new Error(`Step ${index + 1} must be an object.`);
    const id = entry.id ?? entry._id ?? entry.pluginSlug;
    const inputs = 'inputs' in entry ? entry.inputs : 'InputsDB' in entry ? entry.InputsDB : {};
    const keys = ['id', '_id', 'pluginSlug', 'inputs', 'InputsDB', 'enabled'];
    const unsupported = Object.keys(entry).find(key => !keys.includes(key));
    if (unsupported || ['id', '_id', 'pluginSlug'].filter(key => key in entry).length !== 1
        || ('inputs' in entry && 'InputsDB' in entry)) {
      throw new Error(`Step ${index + 1} has unsupported or ambiguous fields. Use id, enabled and inputs.`);
    }
    if (typeof id !== 'string' || !id.trim() || !isObject(inputs)
        || ('enabled' in entry && typeof entry.enabled !== 'boolean')) {
      throw new Error(`Step ${index + 1} needs an ID, an optional boolean enabled flag and an inputs object.`);
    }
    return { id: id.trim(), enabled: entry.enabled !== false, inputs: JSON.stringify(inputs, null, 2) };
  });
}

function config(step: StackStep, index: number) {
  try {
    const data: unknown = JSON.parse(step.inputs);
    if (isObject(data)) return data;
  } catch { /* Include the step number in the error below. */ }
  throw new Error(`Step ${index + 1} needs a valid JSON inputs object.`);
}

export function exportStack(steps: StackStep[]) {
  return JSON.stringify(steps.map((step, i) => ({ ...step, inputs: config(step, i) })), null, 2);
}

export function compileStack(steps: StackStep[], installed: PluginRecord[]): FlowGraph {
  const graph: FlowGraph = { nodes: [], edges: [] };
  function node(id: string, blockType: string, label: string, x: number, y: number, config = {}) {
    graph.nodes.push({ id, blockType, label, position: { x, y }, config });
  }
  function wire(source: string, sourceHandle: string, target: string) {
    graph.edges.push({ id: `${source}-${sourceHandle}`, source, sourceHandle, target, targetHandle: 'in' });
  }
  node('input', 'input_file', 'Input', 0, 0);
  let previous = 'input';
  let row = 0;
  steps.forEach((step, index) => {
    if (!step.enabled) return;
    const plugin = installed.find(p => p.slug === step.id);
    if (!plugin?.enabled) throw new Error(`Step ${index + 1} needs an enabled plugin. Map “${step.id}” to an installed slug.`);
    const id = `plugin-${index + 1}`;
    const y = ++row * 210;
    node(id, 'external_plugin', plugin.name, 0, y, {
      pluginSlug: plugin.slug, timeoutSecs: plugin.timeoutSecs, configJson: JSON.stringify(config(step, index)),
    });
    node(id + '-skip', 'stop_skip', 'Skip', 360, y, { reason: `${plugin.name} returned false` });
    node(id + '-fail', 'fail_flow', 'Error', 720, y, { message: `${plugin.name} failed` });
    wire(previous, previous === 'input' ? 'out' : 'pass', id);
    wire(id, 'alt', id + '-skip');
    wire(id, 'fail', id + '-fail');
    previous = id;
  });
  if (!row) throw new Error('Enable at least one step to create a Flow.');
  node('stage', 'stage_for_approval', 'Hold for approval', 0, (row + 1) * 210);
  wire(previous, 'pass', 'stage');
  return graph;
}
