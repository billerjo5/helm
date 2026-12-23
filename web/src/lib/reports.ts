export interface ParsedJobStep {
  index: number;
  label: string;
  nodeId: string;
  workerSlot: string;
  command?: string;
  lines: string[];
}

export function formatJobDuration(startedAt: string, finishedAt?: string | null): string {
  if (!finishedAt) return 'In progress';
  const start = Date.parse(startedAt);
  const end = Date.parse(finishedAt);
  if (!Number.isFinite(start) || !Number.isFinite(end) || end < start) return '—';
  const secs = (end - start) / 1000;
  if (secs < 60) return `${secs.toFixed(1)}s`;
  const m = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  if (m < 60) return `${m}m ${rem}s`;
  const h = Math.floor(m / 60);
  return `${h}h ${m % 60}m`;
}

export function parseJobSteps(
  logText: string,
  meta: { nodeId: string; workerSlot: string; jobType: string },
): ParsedJobStep[] {
  const rawLines = logText ? logText.split(/\r?\n/) : [];
  const steps: ParsedJobStep[] = [];
  let current: ParsedJobStep | null = null;

  const startStep = (label: string, command?: string): ParsedJobStep => {
    const step: ParsedJobStep = {
      index: steps.length + 1,
      label,
      nodeId: meta.nodeId,
      workerSlot: meta.workerSlot,
      command,
      lines: [],
    };
    steps.push(step);
    return step;
  };

  for (const line of rawLines) {
    if (line.startsWith('$ ')) {
      current = startStep('Runner Command', line.slice(2).trim());
      current.lines.push(line);
      continue;
    }
    const stepMatch = line.match(/^\[(?:helm|step|flow)\]\s*(.+)$/i);
    if (stepMatch) {
      const text = stepMatch[1].trim();
      const nodeMatch = text.match(/\bnode[=:\s]+([A-Za-z0-9_.-]+)/i);
      const slotMatch = text.match(/\b(?:slot|worker)[=:\s]+([A-Za-z0-9_.-]+)/i);
      if (
        !current ||
        /^(starting|running|executing|handoff|stage|step|probing|verifying|publishing|completed|failed)/i.test(
          text,
        )
      ) {
        current = startStep(text.slice(0, 90));
      }
      if (nodeMatch) current.nodeId = nodeMatch[1];
      if (slotMatch) current.workerSlot = slotMatch[1];
      current.lines.push(line);
      continue;
    }
    if (!current) {
      current = startStep(meta.jobType === 'health_check' ? 'Health Check' : 'Processing');
    }
    current.lines.push(line);
  }

  return steps;
}

export function parseJobHash(hash: string): string | null {
  const m = hash.match(/^#job\/([0-9a-fA-F-]{36})$/);
  return m ? m[1] : null;
}

// Freeze the visible IDs before confirmation. Refetches must never redirect a
// cancellation to a replacement job or to another page.
export function cancellationTargets<T extends {id: string; status: string}>(jobs: T[]) {
  return jobs.filter(j => j.status === 'running').map(j => ({...j}));
}

export async function requestCancellations(
  ids: string[],
  cancel: (id: string) => Promise<{cancelled: boolean}>,
) {
  const result = {requested: 0, unsignalled: [] as string[], failed: [] as string[]};
  for (const id of new Set(ids)) {
    try {
      if ((await cancel(id)).cancelled) result.requested++;
      else result.unsignalled.push(id);
    } catch {
      result.failed.push(id);
    }
  }
  return result;
}
