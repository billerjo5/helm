import { Gauge } from 'lucide-react';
import type { QualityMetricStats, QualityMetricsSummary } from '../types/helm';
import { Badge } from './ui';

type Tone = 'emerald' | 'amber' | 'rose';

function vmafTone(mean: number): Tone {
  if (mean >= 93) return 'emerald';
  if (mean >= 85) return 'amber';
  return 'rose';
}

function ssim2Tone(mean: number): Tone {
  if (mean >= 75) return 'emerald';
  if (mean >= 60) return 'amber';
  return 'rose';
}

function cambiTone(mean: number): Tone {
  if (mean <= 5) return 'emerald';
  if (mean <= 10) return 'amber';
  return 'rose';
}

function ssimTone(mean: number): Tone {
  if (mean >= 0.98) return 'emerald';
  if (mean >= 0.95) return 'amber';
  return 'rose';
}

const TONE_CLASSES: Record<Tone, string> = {
  emerald: 'border-emerald-500/35 bg-emerald-500/8 text-emerald-200',
  amber: 'border-amber-500/35 bg-amber-500/8 text-amber-200',
  rose: 'border-rose-500/35 bg-rose-500/8 text-rose-200',
};

export function QualityMetricBadges({
  metrics,
}: {
  metrics: QualityMetricsSummary | null | undefined;
}) {
  if (!metrics) return null;
  const hasAny = metrics.vmafNeg || metrics.ssimulacra2 || metrics.cambi || metrics.ssim;
  if (!hasAny) return null;

  return (
    <div
      className="mt-1 flex flex-wrap items-center gap-1"
      title="Badge colors reflect general visual quality guidance, not flow gate thresholds"
    >
      {metrics.vmafNeg && (
        <Badge variant={vmafTone(metrics.vmafNeg.mean)}>
          VMAF {metrics.vmafNeg.mean.toFixed(1)}
        </Badge>
      )}
      {metrics.ssimulacra2 && (
        <Badge variant={ssim2Tone(metrics.ssimulacra2.mean)}>
          SSIM2 {metrics.ssimulacra2.mean.toFixed(1)}
        </Badge>
      )}
      {metrics.cambi && (
        <Badge variant={cambiTone(metrics.cambi.mean)}>
          CAMBI {metrics.cambi.mean.toFixed(2)}
        </Badge>
      )}
      {metrics.ssim && (
        <Badge variant={ssimTone(metrics.ssim.mean)}>
          SSIM {metrics.ssim.mean.toFixed(4)}
        </Badge>
      )}
    </div>
  );
}

function MetricTile({
  label,
  hint,
  stats,
  decimals,
  tone,
  lowTail,
}: {
  label: string;
  hint: string;
  stats: QualityMetricStats;
  decimals: number;
  tone: Tone;
  lowTail: boolean;
}) {
  return (
    <div className={`rounded-lg border px-3 py-2 ${TONE_CLASSES[tone]}`}>
      <div className="flex items-baseline justify-between gap-2">
        <span className="text-[11px] font-semibold uppercase tracking-wider opacity-90">
          {label}
        </span>
        <span className="text-[10px] opacity-70">{hint}</span>
      </div>
      <div className="mt-1 font-mono text-lg font-bold tabular-nums leading-none">
        {stats.mean.toFixed(decimals)}
      </div>
      <div className="mt-1.5 flex flex-wrap gap-x-2.5 gap-y-0.5 font-mono text-[10.5px] opacity-85 tabular-nums">
        {lowTail ? (
          <>
            <span>p5 {stats.p5.toFixed(decimals)}</span>
            <span>min {stats.min.toFixed(decimals)}</span>
          </>
        ) : (
          <>
            <span>p95 {stats.p95.toFixed(decimals)}</span>
            <span>max {stats.max.toFixed(decimals)}</span>
          </>
        )}
        <span className="opacity-70">{stats.frames}f</span>
      </div>
    </div>
  );
}

export function QualityMetricsCard({
  metrics,
  title = 'Perceptual Quality Metrics',
}: {
  metrics: QualityMetricsSummary | null | undefined;
  title?: string;
}) {
  if (!metrics) return null;
  const hasAny = metrics.vmafNeg || metrics.ssimulacra2 || metrics.cambi || metrics.ssim;
  if (!hasAny) return null;

  const secs = (metrics.durationMs / 1000).toFixed(1);

  return (
    <div className="rounded-xl border border-slate-800/90 bg-[#090d14] p-3 space-y-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 text-xs font-semibold text-slate-200">
          <Gauge className="h-3.5 w-3.5 text-cyan-400" />
          <span>{title}</span>
        </div>
        <div className="flex flex-wrap items-center gap-2 text-[11px] font-mono text-slate-400">
          <span>mode: {metrics.samplingMode}</span>
          <span>•</span>
          <span>{metrics.framesEvaluated} frames</span>
          <span>•</span>
          <span>{secs}s</span>
          {metrics.vmafModel && (
            <>
              <span>•</span>
              <span className="text-cyan-300/80">{metrics.vmafModel}</span>
            </>
          )}
        </div>
      </div>

      <div className="grid grid-cols-2 sm:grid-cols-4 gap-2">
        {metrics.vmafNeg && (
          <MetricTile
            label="VMAF NEG"
            hint="↑ 0–100"
            stats={metrics.vmafNeg}
            decimals={2}
            tone={vmafTone(metrics.vmafNeg.mean)}
            lowTail={true}
          />
        )}
        {metrics.ssimulacra2 && (
          <MetricTile
            label="SSIMULACRA2"
            hint="↑ 0–100"
            stats={metrics.ssimulacra2}
            decimals={2}
            tone={ssim2Tone(metrics.ssimulacra2.mean)}
            lowTail={true}
          />
        )}
        {metrics.cambi && (
          <MetricTile
            label="CAMBI"
            hint="↓ 0–24"
            stats={metrics.cambi}
            decimals={2}
            tone={cambiTone(metrics.cambi.mean)}
            lowTail={false}
          />
        )}
        {metrics.ssim && (
          <MetricTile
            label="SSIM"
            hint="↑ 0–1"
            stats={metrics.ssim}
            decimals={4}
            tone={ssimTone(metrics.ssim.mean)}
            lowTail={true}
          />
        )}
      </div>

      <div className="text-[10.5px] text-slate-500">
        Colors reflect general visual quality guidance (VMAF ≥93, SSIM2 ≥75, CAMBI ≤5, SSIM ≥0.98),
        not custom flow gate thresholds.
      </div>
    </div>
  );
}
