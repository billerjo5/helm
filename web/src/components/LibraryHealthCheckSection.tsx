import { useState } from 'react';
import { Select, Switch } from './ui';
import type {
  HealthCheckMode,
  HealthCheckPolicy,
  Library,
  QuickHealthEngine,
} from '../types/helm';

export function defaultHealthCheckPolicy(): HealthCheckPolicy {
  return {
    enabled: true,
    quickEnabled: true,
    thoroughEnabled: false,
    quickEngine: 'ffprobe',
    allowCpuWorkers: true,
    allowGpuWorkers: false,
    gpuFallbackToCpu: true,
  };
}

export function resolveLibraryHealthPolicy(lib?: Library): HealthCheckPolicy {
  if (!lib) {
    return defaultHealthCheckPolicy();
  }
  if (lib.healthCheckPolicy) {
    return {
      ...defaultHealthCheckPolicy(),
      ...lib.healthCheckPolicy,
    };
  }
  const gpu = Boolean(lib.healthCheckGpu);
  switch (lib.healthCheckMode) {
    case 'off':
      return {
        ...defaultHealthCheckPolicy(),
        enabled: false,
        quickEnabled: false,
        thoroughEnabled: false,
      };
    case 'thorough':
      return {
        ...defaultHealthCheckPolicy(),
        enabled: true,
        quickEnabled: false,
        thoroughEnabled: true,
        allowCpuWorkers: !gpu,
        allowGpuWorkers: gpu,
      };
    case 'both':
      return {
        ...defaultHealthCheckPolicy(),
        enabled: true,
        quickEnabled: true,
        thoroughEnabled: true,
        allowCpuWorkers: !gpu,
        allowGpuWorkers: gpu,
      };
    case 'quick':
    default:
      return defaultHealthCheckPolicy();
  }
}

export function policyToLegacyHealthFields(policy: HealthCheckPolicy): {
  healthCheckMode: HealthCheckMode;
  healthCheckGpu: boolean;
} {
  if (!policy.enabled) {
    return { healthCheckMode: 'off', healthCheckGpu: false };
  }
  let healthCheckMode: HealthCheckMode = 'off';
  if (policy.quickEnabled && policy.thoroughEnabled) {
    healthCheckMode = 'both';
  } else if (policy.quickEnabled) {
    healthCheckMode = 'quick';
  } else if (policy.thoroughEnabled) {
    healthCheckMode = 'thorough';
  }
  return {
    healthCheckMode,
    healthCheckGpu: policy.thoroughEnabled && policy.allowGpuWorkers,
  };
}

interface Props {
  policy: HealthCheckPolicy;
  onChange: (next: HealthCheckPolicy) => void;
}

export function LibraryHealthCheckSection({ policy, onChange }: Props) {
  const [notice, setNotice] = useState<string | null>(null);

  const toggleEnabled = (enabled: boolean) => {
    setNotice(null);
    if (!enabled) {
      onChange({ ...policy, enabled: false });
      return;
    }
    const ensureQuick = policy.quickEnabled || !policy.thoroughEnabled;
    const ensureCpu = policy.allowCpuWorkers || !policy.allowGpuWorkers || (!policy.thoroughEnabled && ensureQuick);
    onChange({
      ...policy,
      enabled: true,
      quickEnabled: ensureQuick,
      allowCpuWorkers: ensureCpu,
    });
  };

  const toggleQuick = (checked: boolean) => {
    if (!checked && !policy.thoroughEnabled) {
      setNotice('At least one health check type (Quick or Thorough) must stay active while health checks are enabled.');
      return;
    }
    setNotice(null);
    const next: HealthCheckPolicy = { ...policy, quickEnabled: checked };
    if (next.quickEnabled && !next.thoroughEnabled) {
      next.allowCpuWorkers = true;
      next.allowGpuWorkers = false;
    }
    onChange(next);
  };

  const toggleThorough = (checked: boolean) => {
    if (!checked && !policy.quickEnabled) {
      setNotice('At least one health check type (Quick or Thorough) must stay active while health checks are enabled.');
      return;
    }
    setNotice(null);
    const next: HealthCheckPolicy = { ...policy, thoroughEnabled: checked };
    if (!checked) {
      next.allowCpuWorkers = true;
      next.allowGpuWorkers = false;
    }
    onChange(next);
  };

  const toggleCpuWorkers = (checked: boolean) => {
    if (!checked && !policy.allowGpuWorkers) {
      setNotice('At least one worker class (CPU or GPU) must remain eligible.');
      return;
    }
    if (!checked && policy.quickEnabled && !policy.thoroughEnabled) {
      setNotice('Quick-only health checks require CPU health worker eligibility.');
      return;
    }
    setNotice(null);
    onChange({ ...policy, allowCpuWorkers: checked });
  };

  const toggleGpuWorkers = (checked: boolean) => {
    if (!checked && !policy.allowCpuWorkers) {
      setNotice('At least one worker class (CPU or GPU) must remain eligible.');
      return;
    }
    setNotice(null);
    onChange({ ...policy, allowGpuWorkers: checked });
  };

  return (
    <div className="rounded-xl border border-slate-800 bg-inset p-3 space-y-3">
      <div className="flex items-center justify-between gap-2">
        <div>
          <div className="text-[11px] font-semibold text-slate-200">Health Check Policy</div>
          <div className="text-[10.5px] text-slate-500">
            Select Quick, Thorough, or both scan passes with CPU/GPU eligibility controls.
          </div>
        </div>
        <label className="flex items-center gap-2 text-[11px] text-slate-300">
          <Switch checked={policy.enabled} onChange={toggleEnabled} />
          <span>{policy.enabled ? 'Enabled' : 'Off'}</span>
        </label>
      </div>

      {policy.enabled && (
        <>
          <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
            <label className="flex items-center gap-2 rounded-lg border border-slate-800/80 bg-surface/50 px-2.5 py-2 text-[11px] text-slate-200">
              <Switch checked={policy.quickEnabled} onChange={toggleQuick} />
              <div>
                <div className="font-medium">Quick Header Check</div>
                <div className="text-[10px] text-slate-500">Container & stream validation</div>
              </div>
            </label>
            <label className="flex items-center gap-2 rounded-lg border border-slate-800/80 bg-surface/50 px-2.5 py-2 text-[11px] text-slate-200">
              <Switch checked={policy.thoroughEnabled} onChange={toggleThorough} />
              <div>
                <div className="font-medium">Thorough Frame Decode</div>
                <div className="text-[10px] text-slate-500">Full FFmpeg decode to null</div>
              </div>
            </label>
          </div>

          {policy.quickEnabled && (
            <div>
              <label className="block text-[11px] font-medium text-slate-400 mb-1">
                Quick Scan Engine (independent of transcode engine)
              </label>
              <Select
                value={policy.quickEngine}
                onChange={(e) => {
                  setNotice(null);
                  onChange({
                    ...policy,
                    quickEngine: e.target.value as QuickHealthEngine,
                  });
                }}
              >
                <option value="ffprobe">FFprobe (container & stream probe)</option>
                <option value="handbrake">HandBrakeCLI (--scan)</option>
              </Select>
            </div>
          )}

          {policy.thoroughEnabled && (
            <div className="space-y-2 pt-1 border-t border-slate-800/70">
              <div className="text-[11px] font-medium text-slate-400">
                Eligible Health Worker Classes
              </div>
              <div className="flex flex-wrap gap-4">
                <label className="flex items-center gap-2 text-[11px] text-slate-300">
                  <Switch checked={policy.allowCpuWorkers} onChange={toggleCpuWorkers} />
                  <span>CPU Health Workers</span>
                </label>
                <label className="flex items-center gap-2 text-[11px] text-slate-300">
                  <Switch checked={policy.allowGpuWorkers} onChange={toggleGpuWorkers} />
                  <span>GPU Health Workers</span>
                </label>
              </div>
              {policy.allowGpuWorkers && (
                <label className="flex items-center gap-2 text-[11px] text-slate-300">
                  <Switch
                    checked={policy.gpuFallbackToCpu}
                    onChange={(v) => {
                      setNotice(null);
                      onChange({ ...policy, gpuFallbackToCpu: v });
                    }}
                  />
                  <span>
                    Allow CPU fallback when GPU decode is unavailable{' '}
                    <span className="text-slate-500">
                      (disable to refuse CPU fallback and enforce hardware decode)
                    </span>
                  </span>
                </label>
              )}
            </div>
          )}

          {notice && (
            <div className="rounded-lg border border-amber-500/30 bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-200">
              {notice}
            </div>
          )}
        </>
      )}
    </div>
  );
}
