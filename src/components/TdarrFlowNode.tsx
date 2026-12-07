import React, { memo } from 'react';
import { Handle, Position, type NodeProps } from '@xyflow/react';
import type { FlowNodeData, FlowPluginSchema } from '../types/tdarr';
import { resolveBorderColor } from '../lib/flowConditions';

export interface TdarrCanvasNodeData extends Record<string, unknown> {
  raw: FlowNodeData;
  schema?: FlowPluginSchema;
}

export const TdarrFlowNode = memo(function TdarrFlowNode({
  data,
  selected,
}: NodeProps) {
  const { raw, schema } = data as TdarrCanvasNodeData;
  const accent = resolveBorderColor(schema?.style?.borderColor);
  const outputs =
    schema?.outputs && schema.outputs.length > 0
      ? schema.outputs
      : [{ number: 1, tooltip: 'Continue' }];
  const isStart = !!schema?.isStartPlugin || raw.pluginName === 'inputFile';
  const enabled = raw.fpEnabled !== false;

  // Compact summary of up to 2 configured inputs
  const previewEntries = Object.entries(raw.inputsDB || {})
    .filter(([, v]) => v !== '' && v !== undefined && v !== null)
    .slice(0, 2);

  return (
    <div
      className={`min-w-[230px] max-w-[280px] rounded-xl border bg-[#0e131d] shadow-lg transition-all ${
        selected
          ? 'border-cyan-400 ring-2 ring-cyan-500/25'
          : 'border-slate-700/90 hover:border-slate-500/80'
      } ${!enabled ? 'opacity-55' : ''}`}
      style={{ borderTopWidth: 3, borderTopColor: accent }}
    >
      {!isStart && (
        <Handle
          type="target"
          position={Position.Top}
          className="!bg-slate-300"
        />
      )}

      <div className="px-3 py-2">
        <div className="flex items-center justify-between gap-2">
          <span className="truncate text-xs font-semibold text-slate-100">
            {raw.name || schema?.name || raw.pluginName}
          </span>
          <span
            className="shrink-0 rounded px-1.5 py-0.5 font-mono text-[9px] uppercase tracking-wide"
            style={{ backgroundColor: `${accent}22`, color: accent }}
          >
            {schema?.categoryFolder || (isStart ? 'start' : 'step')}
          </span>
        </div>

        <div className="mt-0.5 truncate font-mono text-[10px] text-slate-500">
          {raw.pluginName} · v{raw.version || '1.0.0'}
        </div>

        {previewEntries.length > 0 && (
          <div className="mt-2 space-y-0.5 border-t border-slate-800/80 pt-1.5">
            {previewEntries.map(([k, v]) => (
              <div
                key={k}
                className="flex items-center justify-between gap-2 font-mono text-[10px]"
              >
                <span className="truncate text-slate-500">{k}</span>
                <span className="truncate text-slate-300 max-w-[140px]">{String(v)}</span>
              </div>
            ))}
          </div>
        )}
      </div>

      {/* Output Pins Footer */}
      {outputs.length > 0 && (
        <div className="relative flex items-center justify-around border-t border-slate-800/80 bg-[#090d14] px-2 py-1.5 rounded-b-xl">
          {outputs.map((out, idx) => {
            const leftPct = ((idx + 1) / (outputs.length + 1)) * 100;
            const handleId = String(out.number);
            return (
              <div
                key={handleId}
                className="flex flex-col items-center min-w-0 px-1"
                title={out.tooltip || `Output ${out.number}`}
              >
                <span className="truncate max-w-[110px] font-mono text-[9.5px] text-slate-400">
                  {outputs.length === 1
                    ? out.tooltip || 'Out 1'
                    : `${out.number}: ${out.tooltip || ''}`}
                </span>
                <Handle
                  type="source"
                  position={Position.Bottom}
                  id={handleId}
                  style={{ left: `${leftPct}%`, backgroundColor: accent }}
                />
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
});
