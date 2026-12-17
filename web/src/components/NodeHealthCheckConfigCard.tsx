import { useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { Save } from 'lucide-react';
import { helmApi } from '../api/helm';
import { Button, Input, Select } from './ui';
import { useToast } from './Toast';
import type { HealthHwBackend, NodeHealthCheckConfig, NodeRecord } from '../types/helm';

function formatArgs(args?: string[]): string {
  if (!args || args.length === 0) return '';
  return args
    .map((a) => (/\s|["']/.test(a) ? `"${a.replace(/"/g, '\\"')}"` : a))
    .join(' ');
}

function parseArgs(raw: string): { args?: string[]; error?: string } {
  const args: string[] = [];
  let cur = '';
  let inSingle = false;
  let inDouble = false;
  let escape = false;
  let started = false;

  for (const ch of raw) {
    if (escape) {
      cur += ch;
      escape = false;
      started = true;
      continue;
    }
    if (inSingle) {
      if (ch === "'") inSingle = false;
      else cur += ch;
      started = true;
      continue;
    }
    if (inDouble) {
      if (ch === '"') inDouble = false;
      else if (ch === '\\') escape = true;
      else cur += ch;
      started = true;
      continue;
    }
    if (ch === '\\') {
      escape = true;
      started = true;
    } else if (ch === "'") {
      inSingle = true;
      started = true;
    } else if (ch === '"') {
      inDouble = true;
      started = true;
    } else if (/\s/.test(ch)) {
      if (started) {
        args.push(cur);
        cur = '';
        started = false;
      }
    } else {
      cur += ch;
      started = true;
    }
  }
  if (escape || inSingle || inDouble) {
    return { error: 'Unterminated quote or escape in option string' };
  }
  if (started) args.push(cur);
  return { args };
}

interface DraftState {
  cpuInput: string;
  cpuOutput: string;
  gpuInput: string;
  gpuOutput: string;
  vaapiDevice: string;
  hwaccelBackend: HealthHwBackend;
}

function initialDraft(node: NodeRecord): DraftState {
  const cfg = node.healthCheckConfig;
  return {
    cpuInput: formatArgs(cfg?.cpuInputArgs),
    cpuOutput: formatArgs(cfg?.cpuOutputArgs),
    gpuInput: formatArgs(cfg?.gpuInputArgs),
    gpuOutput: formatArgs(cfg?.gpuOutputArgs),
    vaapiDevice: cfg?.vaapiDevice ?? '',
    hwaccelBackend: cfg?.hwaccelBackend ?? 'auto',
  };
}

export function NodeHealthCheckConfigCard({ node }: { node: NodeRecord }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [draft, setDraft] = useState<DraftState>(() => initialDraft(node));
  const [saving, setSaving] = useState(false);

  const handleSave = async () => {
    const cpuIn = parseArgs(draft.cpuInput);
    const cpuOut = parseArgs(draft.cpuOutput);
    const gpuIn = parseArgs(draft.gpuInput);
    const gpuOut = parseArgs(draft.gpuOutput);
    const err = cpuIn.error || cpuOut.error || gpuIn.error || gpuOut.error;
    if (err) {
      notify('error', 'Invalid health check options', err);
      return;
    }
    const config: NodeHealthCheckConfig = {
      cpuInputArgs: cpuIn.args ?? [],
      cpuOutputArgs: cpuOut.args ?? [],
      gpuInputArgs: gpuIn.args ?? [],
      gpuOutputArgs: gpuOut.args ?? [],
      vaapiDevice: draft.vaapiDevice.trim() || null,
      hwaccelBackend: draft.hwaccelBackend,
    };
    setSaving(true);
    try {
      await helmApi.updateNode(node.id, { healthCheckConfig: config });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      notify('success', `Saved health check decode options for ${node.name}`);
    } catch (e) {
      notify(
        'error',
        'Failed to save node health check options',
        e instanceof Error ? e.message : undefined,
      );
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3">
      <div className="flex items-center justify-between gap-2 text-xs">
        <div>
          <span className="font-semibold text-slate-200">Thorough Health Check Options</span>
          <div className="text-[11px] text-slate-400">
            Per-node FFmpeg input/output options isolated by CPU vs GPU decode, plus hardware backend & VAAPI device.
          </div>
        </div>
        <Button variant="secondary" size="xs" disabled={saving} onClick={handleSave}>
          <Save className="h-3.5 w-3.5" /> {saving ? 'Saving…' : 'Save Options'}
        </Button>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
        <div>
          <label className="block text-[11px] font-medium text-slate-400 mb-1">
            CPU Thorough Input Options (before -i)
          </label>
          <Input
            placeholder="e.g. -err_detect aggressive -threads 2"
            value={draft.cpuInput}
            onChange={(e) => setDraft({ ...draft, cpuInput: e.target.value })}
            className="font-mono text-xs"
          />
        </div>
        <div>
          <label className="block text-[11px] font-medium text-slate-400 mb-1">
            CPU Thorough Output Options (after -i)
          </label>
          <Input
            placeholder="e.g. -map 0:v:0 -an"
            value={draft.cpuOutput}
            onChange={(e) => setDraft({ ...draft, cpuOutput: e.target.value })}
            className="font-mono text-xs"
          />
        </div>
        <div>
          <label className="block text-[11px] font-medium text-slate-400 mb-1">
            GPU Thorough Input Options (before -i)
          </label>
          <Input
            placeholder="e.g. -extra_hw_frames 4"
            value={draft.gpuInput}
            onChange={(e) => setDraft({ ...draft, gpuInput: e.target.value })}
            className="font-mono text-xs"
          />
        </div>
        <div>
          <label className="block text-[11px] font-medium text-slate-400 mb-1">
            GPU Thorough Output Options (after -i)
          </label>
          <Input
            placeholder="e.g. -map 0:v:0 -vsync 0"
            value={draft.gpuOutput}
            onChange={(e) => setDraft({ ...draft, gpuOutput: e.target.value })}
            className="font-mono text-xs"
          />
        </div>
        <div>
          <label className="block text-[11px] font-medium text-slate-400 mb-1">
            Hardware Decode Backend
          </label>
          <Select
            value={draft.hwaccelBackend}
            onChange={(e) =>
              setDraft({ ...draft, hwaccelBackend: e.target.value as HealthHwBackend })
            }
          >
            <option value="auto">Auto (encoders, then GPU discovery fallback)</option>
            <option value="cuda">NVIDIA CUDA</option>
            <option value="qsv">Intel QSV</option>
            <option value="vaapi">Linux VAAPI</option>
            <option value="d3d11va">Windows D3D11VA (AMD/DirectX)</option>
            <option value="videotoolbox">Apple VideoToolbox</option>
            <option value="rkmpp">Rockchip RKMPP</option>
          </Select>
        </div>
        <div>
          <label className="block text-[11px] font-medium text-slate-400 mb-1">
            VAAPI Render Device (optional)
          </label>
          <Input
            placeholder="/dev/dri/renderD128"
            value={draft.vaapiDevice}
            onChange={(e) => setDraft({ ...draft, vaapiDevice: e.target.value })}
            className="font-mono text-xs"
          />
        </div>
      </div>
    </div>
  );
}
