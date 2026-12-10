import { Handle, Position, type NodeProps } from '@xyflow/react';
import type { BlockDefinition } from '../types/helm';

export interface HelmCanvasNodeData extends Record<string, unknown> {
  blockType: string;
  label: string;
  config: Record<string, unknown>;
  schema?: BlockDefinition;
  flowNames?: Record<string, string>;
  simOrder?: number;
  simBranch?: string | null;
}

const CAT_ACCENT: Record<string, string> = {
  entry: 'border-t-cyan-400',
  condition: 'border-t-amber-400',
  ffmpeg: 'border-t-violet-400',
  media: 'border-t-sky-400',
  plugin: 'border-t-fuchsia-400',
  output: 'border-t-emerald-400',
  control: 'border-t-slate-400',
};

const PORT_BG: Record<string, string> = {
  cyan: '!bg-cyan-400',
  emerald: '!bg-emerald-400',
  amber: '!bg-amber-400',
  rose: '!bg-rose-400',
  slate: '!bg-slate-400',
};

const PORT_TEXT: Record<string, string> = {
  cyan: 'text-cyan-300',
  emerald: 'text-emerald-300',
  amber: 'text-amber-300',
  rose: 'text-rose-300',
  slate: 'text-slate-400',
};

function summarizeConfig(
  config: Record<string, unknown>,
  flowNames?: Record<string, string>,
): string {
  const parts: string[] = [];
  for (const [k, v] of Object.entries(config)) {
    if (v === '' || v === null || v === undefined || v === 0 || v === false) continue;
    if (k === 'flowId' && typeof v === 'string' && flowNames?.[v]) {
      parts.push(`flow: ${flowNames[v]}`);
    } else {
      parts.push(`${k}: ${String(v)}`);
    }
    if (parts.length >= 2) break;
  }
  return parts.join(' · ');
}

export function HelmFlowNode({ data, selected }: NodeProps) {
  const nd = data as HelmCanvasNodeData;
  const schema = nd.schema;
  const cat = schema?.category ?? 'control';
  const accent = CAT_ACCENT[cat] ?? CAT_ACCENT.control;
  const outputs = schema?.outputs ?? [];
  const hasInput = schema?.hasInput ?? nd.blockType !== 'input_file';
  const summary = summarizeConfig(nd.config ?? {}, nd.flowNames);
  const isSimVisited = typeof nd.simOrder === 'number';

  return (
    <div
      className={`min-w-[210px] max-w-[260px] rounded-xl border-t-2 border bg-[#0f1420] shadow-xl transition-all ${accent} ${
        selected
          ? 'border-cyan-400 ring-2 ring-cyan-400/25'
          : isSimVisited
            ? 'border-emerald-400/80 ring-2 ring-emerald-400/20'
            : 'border-slate-700/80 hover:border-slate-600'
      }`}
    >
      {hasInput && (
        <Handle
          type="target"
          position={Position.Left}
          id="in"
          className="!bg-slate-300"
        />
      )}

      <div className="px-3 py-2">
        <div className="flex items-center justify-between gap-2">
          <span className="text-[10px] font-mono uppercase tracking-wider text-slate-400">
            {cat}
          </span>
          {isSimVisited && (
            <span className="rounded bg-emerald-500/20 border border-emerald-500/40 px-1.5 py-0.5 text-[10px] font-mono text-emerald-300">
              #{nd.simOrder}
            </span>
          )}
        </div>
        <div className="mt-0.5 text-xs font-semibold text-slate-100 truncate">
          {nd.label || schema?.name || nd.blockType}
        </div>
        {summary && (
          <div className="mt-1 text-[10.5px] font-mono text-slate-400 truncate">
            {summary}
          </div>
        )}
      </div>

      {outputs.length > 0 && (
        <div className="border-t border-slate-800/90 py-1.5 space-y-1">
          {outputs.map((p) => {
            const activePort = nd.simBranch === p.id;
            return (
              <div
                key={p.id}
                className="relative flex items-center justify-end pr-3.5 pl-3 py-0.5"
              >
                <span
                  className={`text-[10.5px] font-medium ${
                    activePort ? 'text-emerald-200 font-semibold' : PORT_TEXT[p.tone] ?? 'text-slate-300'
                  }`}
                >
                  {p.label}
                </span>
                <Handle
                  type="source"
                  position={Position.Right}
                  id={p.id}
                  className={PORT_BG[p.tone] ?? '!bg-cyan-400'}
                />
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
