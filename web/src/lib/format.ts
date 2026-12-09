export function formatBytes(bytes?: number | null, decimals = 2): string {
  if (bytes === undefined || bytes === null || Number.isNaN(bytes)) return '—';
  if (bytes === 0) return '0 B';
  const sign = bytes < 0 ? '-' : '';
  const abs = Math.abs(bytes);
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];
  const i = Math.min(sizes.length - 1, Math.floor(Math.log(abs) / Math.log(k)));
  return `${sign}${(abs / Math.pow(k, i)).toFixed(decimals)} ${sizes[i]}`;
}

export function formatGB(gb?: number | null, decimals = 2): string {
  if (gb === undefined || gb === null || Number.isNaN(gb)) return '—';
  if (Math.abs(gb) < 0.001 && gb !== 0) {
    return formatBytes(gb * 1024 * 1024 * 1024, 1);
  }
  if (Math.abs(gb) < 1) {
    return `${(gb * 1024).toFixed(1)} MB`;
  }
  if (Math.abs(gb) >= 1024) {
    return `${(gb / 1024).toFixed(2)} TB`;
  }
  return `${gb.toFixed(decimals)} GB`;
}

export function formatMB(mb?: number | null): string {
  if (mb === undefined || mb === null || Number.isNaN(mb)) return '—';
  if (mb >= 1024) return `${(mb / 1024).toFixed(2)} GB`;
  return `${mb.toFixed(1)} MB`;
}

export function formatUptime(seconds?: number | null): string {
  if (!seconds || seconds < 0) return '0s';
  const d = Math.floor(seconds / 86400);
  const h = Math.floor((seconds % 86400) / 3600);
  const m = Math.floor((seconds % 3600) / 60);
  const s = Math.floor(seconds % 60);
  if (d > 0) return `${d}d ${h}h ${m}m`;
  if (h > 0) return `${h}h ${m}m`;
  if (m > 0) return `${m}m ${s}s`;
  return `${s}s`;
}

export function formatDurationMs(ms?: number | null): string {
  if (!ms || ms < 0) return '—';
  return formatUptime(ms / 1000);
}

export function formatRelativeTime(ts?: number | string | null): string {
  if (ts === undefined || ts === null || ts === '') return '—';
  const ms = typeof ts === 'string' ? Date.parse(ts) : ts;
  if (!Number.isFinite(ms)) return '—';
  const diff = Date.now() - ms;
  if (Math.abs(diff) < 60_000) return 'just now';
  const mins = Math.floor(Math.abs(diff) / 60_000);
  const suffix = diff >= 0 ? 'ago' : 'from now';
  if (mins < 60) return `${mins}m ${suffix}`;
  const hrs = Math.floor(mins / 60);
  if (hrs < 24) return `${hrs}h ${suffix}`;
  const days = Math.floor(hrs / 24);
  return `${days}d ${suffix}`;
}

export function formatTimestamp(ts?: number | null): string {
  if (!ts) return '—';
  try {
    return new Date(ts).toLocaleString(undefined, {
      month: 'short',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
    });
  } catch {
    return '—';
  }
}

export function basename(filePath?: string | null): string {
  if (!filePath) return '—';
  const parts = filePath.split(/[/\\]/);
  return parts[parts.length - 1] || filePath;
}

export function dirname(filePath?: string | null): string {
  if (!filePath) return '';
  const idx = Math.max(filePath.lastIndexOf('/'), filePath.lastIndexOf('\\'));
  return idx > 0 ? filePath.slice(0, idx) : '';
}

export interface ParsedJobFilename {
  filename: string;
  footprintId: string;
  version: string;
  jobType: string;
  jobId: string;
  timestampMs: number | null;
}

export function parseJobReportFilename(filename: string): ParsedJobFilename {
  const clean = filename.replace(/\.txt$/i, '');
  const parts = clean.split('()');
  if (parts.length >= 5) {
    const ts = Number(parts[4]);
    return {
      filename,
      footprintId: parts[0],
      version: parts[1],
      jobType: parts[2],
      jobId: parts[3],
      timestampMs: Number.isFinite(ts) ? ts : null,
    };
  }
  return {
    filename,
    footprintId: parts[0] || clean,
    version: parts[1] || '',
    jobType: parts[2] || 'job',
    jobId: parts[3] || clean,
    timestampMs: null,
  };
}

export function generateId(len = 9): string {
  const chars = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789';
  let out = '';
  for (let i = 0; i < len; i++) {
    out += chars[Math.floor(Math.random() * chars.length)];
  }
  return out;
}
