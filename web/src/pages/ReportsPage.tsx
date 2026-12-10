import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { StopCircle, Terminal } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { Job } from '../types/helm';
import { Badge, Button, EmptyState, Panel, Select } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes } from '../lib/format';

export function ReportsPage({ onOpenJobLog }: { onOpenJobLog: (job: Job) => void }) {
  const { notify } = useToast();
  const [status, setStatus] = useState('all');

  const { data: jobs = [], isFetching } = useQuery({
    queryKey: ['jobs', { status }],
    queryFn: () => helmApi.listJobs({ limit: 200, status }),
    refetchInterval: 5000,
  });

  const handleCancel = async (job: Job) => {
    try {
      await helmApi.cancelJob(job.id);
      notify('warn', 'Cancellation requested', job.fileName);
    } catch (e) {
      notify('error', 'Failed to cancel', e instanceof Error ? e.message : undefined);
    }
  };

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between gap-3">
        <div>
          <h2 className="text-sm font-semibold text-slate-100">Jobs & Execution Reports</h2>
          <p className="text-xs text-slate-400">
            Click any job to inspect its command line and live or archived output log.
          </p>
        </div>
        <Select
          className="!w-40"
          value={status}
          onChange={(e) => setStatus(e.target.value)}
        >
          <option value="all">Status: All</option>
          <option value="running">Running</option>
          <option value="completed">Completed</option>
          <option value="staged">Staged</option>
          <option value="failed">Failed</option>
          <option value="cancelled">Cancelled</option>
        </Select>
      </div>

      <Panel className="overflow-hidden">
        {jobs.length === 0 ? (
          <EmptyState
            icon={<Terminal className="h-5 w-5" />}
            title={isFetching ? 'Loading jobs…' : 'No job reports yet'}
            description="Transcodes and health checks will be logged here."
          />
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="border-b border-slate-800 bg-[#090d14] text-[11px] uppercase tracking-wider text-slate-400">
                <tr>
                  <th className="px-3 py-2.5">File</th>
                  <th className="px-3 py-2.5">Type / Engine</th>
                  <th className="px-3 py-2.5">Status</th>
                  <th className="px-3 py-2.5">Size Change</th>
                  <th className="px-3 py-2.5">Started</th>
                  <th className="px-3 py-2.5 text-right">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-800/60">
                {jobs.map((j) => {
                  const delta =
                    j.outputSizeBytes != null ? j.inputSizeBytes - j.outputSizeBytes : null;
                  return (
                    <tr key={j.id} className="hover:bg-slate-800/35 transition-colors">
                      <td className="px-3 py-2 max-w-sm">
                        <div className="font-medium text-slate-100 truncate">{j.fileName}</div>
                        {j.errorSummary && (
                          <div className="text-[11px] text-rose-300 truncate">{j.errorSummary}</div>
                        )}
                      </td>
                      <td className="px-3 py-2 whitespace-nowrap">
                        <div className="flex items-center gap-1.5">
                          <Badge variant="cyan">{j.engine}</Badge>
                          <Badge variant="neutral">{j.jobType.replace('_', ' ')}</Badge>
                        </div>
                      </td>
                      <td className="px-3 py-2 whitespace-nowrap">
                        <Badge
                          variant={
                            j.status === 'completed'
                              ? 'emerald'
                              : j.status === 'staged'
                                ? 'amber'
                                : j.status === 'running'
                                  ? 'cyan'
                                  : 'rose'
                          }
                        >
                          {j.status}
                        </Badge>
                      </td>
                      <td className="px-3 py-2 font-mono text-[11px] text-slate-300 whitespace-nowrap tabular-nums">
                        {formatBytes(j.inputSizeBytes)}
                        {j.outputSizeBytes != null && (
                          <>
                            {' → '}
                            {formatBytes(j.outputSizeBytes)}
                            {delta != null && (
                              <span
                                className={
                                  delta >= 0 ? 'text-emerald-400 ml-1' : 'text-amber-400 ml-1'
                                }
                              >
                                ({delta >= 0 ? '-' : '+'}
                                {formatBytes(Math.abs(delta))})
                              </span>
                            )}
                          </>
                        )}
                      </td>
                      <td className="px-3 py-2 font-mono text-[11px] text-slate-400 whitespace-nowrap">
                        {new Date(j.startedAt).toLocaleString()}
                      </td>
                      <td className="px-3 py-2 text-right whitespace-nowrap">
                        <div className="inline-flex items-center gap-1.5">
                          <Button variant="secondary" size="xs" onClick={() => onOpenJobLog(j)}>
                            <Terminal className="h-3.5 w-3.5" /> Log
                          </Button>
                          {j.status === 'running' && (
                            <Button variant="danger" size="xs" onClick={() => handleCancel(j)}>
                              <StopCircle className="h-3.5 w-3.5" />
                            </Button>
                          )}
                        </div>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </Panel>
    </div>
  );
}
