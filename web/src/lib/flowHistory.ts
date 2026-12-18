import type { FlowGraph } from '../types/helm.ts';

export interface FlowDraft {
  name: string;
  description: string;
  graph: FlowGraph;
}

// Save only the editable document. Selection, viewport and simulation styling
// belong to the canvas and must never create undo steps.
export class FlowHistory {
  private past: FlowDraft[] = [];
  private future: FlowDraft[] = [];
  private group = '';
  private last = 0;
  private saved: string;

  constructor(initial: FlowDraft) {
    this.saved = JSON.stringify(initial);
  }

  get canUndo() { return this.past.length > 0; }
  get canRedo() { return this.future.length > 0; }
  isDirty(draft: FlowDraft) { return JSON.stringify(draft) !== this.saved; }

  markSaved(draft: FlowDraft) {
    this.saved = JSON.stringify(draft);
    this.group = '';
  }

  checkpoint(current: FlowDraft, group = '', time = Date.now()) {
    // React Flow can emit separate edge and node events for one deletion.
    // Distinct deletions, even in rapid succession, need distinct steps.
    if (group === 'delete' && this.group === group &&
        JSON.stringify(this.past.at(-1)) === JSON.stringify(current)) return;
    if (!group || group === 'delete' || group !== this.group || time - this.last > 650) {
      this.past.push(current);
      if (this.past.length > 80) this.past.shift();
    }
    this.last = time;
    this.group = group;
    this.future = [];
  }

  step(current: FlowDraft, direction: 'undo' | 'redo') {
    const undo = direction === 'undo';
    const target = (undo ? this.past : this.future).pop();
    if (target) {
      (undo ? this.future : this.past).push(current);
      this.group = '';
    }
    return target;
  }
}

export function copyBlock(node: FlowGraph['nodes'][number], id: string) {
  if (['input_file', 'on_flow_error'].includes(node.blockType)) return null;
  return {
    ...structuredClone(node), id,
    position: { x: node.position.x + 40, y: node.position.y + 60 },
  };
}
