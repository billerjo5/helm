import { sources, scriptFilters, periods, queryString, type Metrics, type PerformanceReport } from './performance.ts';
import { resourcePin, type DashboardWidget } from './dashboards.ts';

export const labels = {
  transcodeJobs: 'Transcodes', healthCheckJobs: 'Health checks',
  standardJobs: 'Standard jobs', automationJobs: 'Automation jobs', scriptJobs: 'Jobs with scripts',
  succeeded: 'Successful', failed: 'Failed', cancelled: 'Cancelled', jobs: 'Attempts',
  grew: 'Grew', inputBytes: 'Successful input bytes', bytesPerHour: 'Bytes per hour',
  jobsPerHour: 'Jobs per hour', failurePct: 'Failure %', meanSecs: 'Mean seconds',
  medianSecs: 'Median seconds', p95Secs: 'P95 seconds', maxSecs: 'Max seconds',
} satisfies Partial<Record<keyof Metrics, string>>;
export type Measure = keyof typeof labels;
const typeCounts: Measure[] = ['transcodeJobs', 'healthCheckJobs'];
const sourceCounts: Measure[] = ['standardJobs', 'automationJobs'];
const counts: Measure[] = [...typeCounts, ...sourceCounts, 'scriptJobs', 'succeeded', 'failed', 'cancelled', 'jobs', 'grew'];
const durations: Measure[] = ['meanSecs', 'medianSecs', 'p95Secs', 'maxSecs'];
export const measures = Object.keys(labels) as Measure[];
export const buckets = ['auto', 'hour', 'day', 'week', 'month'] as const;
export const styles = ['bar', 'stacked', 'line', 'area'] as const;
const defaults: Measure[] = ['succeeded', 'failed', 'cancelled'];

export function compatible(a: Measure, b: Measure) {
  return a === b || [counts, durations].some(group => group.includes(a) && group.includes(b));
}
export function canAccumulate(keys: Measure[]) {
  return keys.every(k => counts.includes(k) || k === 'inputBytes');
}
export function canStack(keys: Measure[]) {
  // Only stack mutually exclusive counts from the same dimension.
  return [defaults, sourceCounts, typeCounts].some(group => keys.every(k => group.includes(k)));
}

function choice<T extends string>(value: unknown, options: readonly T[], fallback: T): T {
  return options.includes(value as T) ? value as T : fallback;
}

export function trendConfig(w: DashboardWidget, sharedRange?: string) {
  const s = w.settings ?? {};
  const pin = periods.find(value => value === w.range);
  const range = pin ?? resourcePin(sharedRange) ?? '24h';
  const bucket = choice(s.bucket, buckets, 'auto');
  const automatic = ['1h','24h','3d','7d'].includes(range) ? 'hour' : range === '365d' ? 'week' : 'day';
  const groupBy = bucket === 'auto' ? automatic : bucket;
  const selected: Measure[] = [];
  if (Array.isArray(s.metrics)) {
    for (const key of s.metrics) {
      if (measures.includes(key) && !selected.includes(key) &&
          (!selected.length || compatible(selected[0], key))) selected.push(key);
      if (selected.length === 3) break;
    }
  }
  const metrics = selected.length ? selected : defaults;
  const style = choice(s.style, styles, 'bar');
  const source = choice(s.source, Object.keys(sources), 'standard') as keyof typeof sources;
  const script = choice(s.script, Object.keys(scriptFilters), '') as keyof typeof scriptFilters;
  const jobType = choice(s.jobType, ['transcode','health_check',''], '');
  const nodeId = typeof s.nodeId === 'string' ? s.nodeId : '';
  const libraryId = typeof w.libraryId === 'string' ? w.libraryId : '';
  const query = queryString({range, groupBy, source, script, jobType, nodeId, libraryId, limit: '200'});
  return {
    range, pin, bucket, groupBy, metrics, source, script, jobType, nodeId, libraryId, query,
    style: style === 'stacked' && !canStack(metrics) ? 'bar' : style,
    cumulative: canAccumulate(metrics) && s.cumulative === true,
  };
}

export function trendRows(report: PerformanceReport, config: ReturnType<typeof trendConfig>) {
  // The performance endpoint returns only nonempty UTC buckets. Reconstruct
  // quiet intervals so a line cannot imply uninterrupted activity.
  const byId = new Map(report.groups.map(g => [g.id, g.metrics]));
  const start = new Date(report.from);
  const unit = config.groupBy;
  start.setUTCMinutes(0,0,0);
  if (unit !== 'hour') start.setUTCHours(0);
  if (unit === 'week') start.setUTCDate(start.getUTCDate() - (start.getUTCDay() + 6) % 7);
  if (unit === 'month') start.setUTCDate(1);
  const totals = new Map<Measure, number>();
  const rows = [];
  const until = Date.parse(report.until);
  for (let t = start; t.getTime() < until; ) {
    const id = unit === 'hour' ? t.toISOString().slice(0,13).replace('T',' ') + ':00' : t.toISOString().slice(0,10);
    if (unit === 'hour') t.setUTCHours(t.getUTCHours()+1);
    else if (unit === 'month') t.setUTCMonth(t.getUTCMonth()+1);
    else t.setUTCDate(t.getUTCDate()+(unit === 'week' ? 7 : 1));
    if (report.truncated && id < report.groups[0]?.id) continue;
    const source = byId.get(id);
    const row: Record<string, string | number | null> = {id};
    for (const key of config.metrics) {
      const value = source ? source[key] : durations.includes(key) || key === 'failurePct' ? null : 0;
      if (config.cumulative && !report.truncated) {
        const sum = (totals.get(key) ?? 0) + (value ?? 0);
        totals.set(key, sum);
        row[key] = sum;
      } else row[key] = value;
    }
    rows.push(row);
  }
  return rows;
}


export function trendView(report: PerformanceReport | undefined, config: ReturnType<typeof trendConfig>) {
  return {
    summaries: report ? config.metrics.map(key => ({
      key, current: report.current[key], previous: report.previous[key],
    })) : [],
    rows: report && report.current.jobs > 0 ? trendRows(report, config) : [],
  };
}

// Recharts cannot draw a line segment when both neighbors are missing.
export function showTrendPoint(rows: ReturnType<typeof trendRows>, key: Measure, index: number) {
  return rows[index]?.[key] != null && (rows.length < 12 ||
    (rows[index - 1]?.[key] == null && rows[index + 1]?.[key] == null));
}
