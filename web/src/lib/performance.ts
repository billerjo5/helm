export const periods = ['1h', '24h', '3d', '7d', '30d', '90d', '180d', '365d'];
export const dimensions = { node: 'Node', library: 'Library', jobType: 'Job type', source: 'Job source', script: 'Script activity', day: 'Day (UTC)', hour: 'Hour (UTC)', week: 'Week (UTC)', month: 'Month (UTC)', outcome: 'Outcome', workerSlot: 'Worker slot' };
export const sources = { standard: 'Standard jobs', automation: 'Automation jobs', all: 'All sources' };
export const scriptFilters = { '': 'Any activity', recorded: 'Script launched', unrecorded: 'No recorded launch' };

export interface ReportFilters {
  source: string; script: string;
  range: string; groupBy: string; jobType: string; nodeId: string; libraryId: string; limit: string;
}
export interface Metrics {
  transcodeJobs: number; healthCheckJobs: number;
  standardJobs: number; automationJobs: number; scriptJobs: number;
  jobs: number; succeeded: number; failed: number; cancelled: number; grew: number;
  inputBytes: number; jobsPerHour: number; bytesPerHour: number; failurePct: number | null;
  meanSecs: number | null; maxSecs: number | null; medianSecs: number | null; p95Secs: number | null;
  lastFinished: string | null;
}
export interface PerformanceReport {
  from: string; until: string; previousFrom: string; previous: Metrics; current: Metrics;
  groups: Array<{id: string; name: string; metrics: Metrics}>; truncated: boolean;
}

export function readFilters(hash: string): ReportFilters {
  const q = new URLSearchParams(hash.startsWith('#performance?') ? hash.slice(13) : '');
  const pick = (key: string, allowed: string[], fallback: string) => {
    const value = q.get(key) || '';
    return allowed.includes(value) ? value : fallback;
  };
  return {
    source: pick('source', Object.keys(sources), 'standard'),
    script: pick('script', Object.keys(scriptFilters), ''),
    range: pick('range', periods, '24h'),
    groupBy: pick('groupBy', Object.keys(dimensions), 'node'),
    jobType: pick('jobType', ['transcode', 'health_check'], ''),
    libraryId: q.get('libraryId') || '', nodeId: q.get('nodeId') || '',
    limit: pick('limit', ['5', '10', '20', '50', '100', '200'], '20'),
  };
}
export function queryString(filters: ReportFilters) {
  return new URLSearchParams(Object.entries(filters).filter(([,v]) => v !== '')).toString();
}

function field(value: string | number | null) {
  if (value == null) return '';
  if (typeof value === 'number') return String(value);
  const safe = /^[\s\u0000-\u001f]*[=+@-]/.test(value) ? "'" + value : value;
  return '"' + safe.replaceAll('"', '""') + '"';
}
export function performanceCsv(report: PerformanceReport) {
  const keys = Object.keys(report.current) as (keyof Metrics)[];
  const rows = [
    ['from', 'until', 'id', 'name', ...keys],
    ...report.groups.map(g => [report.from, report.until, g.id, g.name, ...keys.map(k => g.metrics[k])]),
  ];
  return rows.map(row => row.map(field).join(',')).join('\r\n') + '\r\n';
}
