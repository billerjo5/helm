import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Search, StopCircle, Terminal, X } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { Job } from '../types/helm';
import { Badge, Button, EmptyState, Input, Panel, Select } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes } from '../lib/format';

export function ReportsPage({ onOpenJobLog }: { onOpenJobLog: (job: Job) => void }) {
  const { notify } = useToast();
  const [status, setStatus] = useState('all');
  const [logQueryInput, setLogQueryInput] = useState('');
  const [submittedLogQuery, setSubmittedLogQuery] = useState('');
  const [pages, setPages] = useState<{ cursor: string; incomplete: number }[]>([]);
  const cursor = pages.at(-1)?.cursor;

  const { data: jobs = [], isFetching } = useQuery({
    queryKey: ['jobs', { status }],
    queryFn: () => helmApi.listJobs({ limit: 200, status }),
    refetchInterval: 5000,
    enabled: !submittedLogQuery,
  });

  const {
    data: searchResp,
    isFetching: searchingLogs,
    error: searchError,
    refetch: repeatSearch,
  } = useQuery({
    // A running job's live updates must not restart an archive scan.
    queryKey: ['report-search', { q: submittedLogQuery, status, cursor }],
    queryFn: ({ signal }) =>
      helmApi.searchJobLogs({
        q: submittedLogQuery,
        status,
        limit: 100,
        cursor,
        signal,
      }),
    enabled: Boolean(submittedLogQuery),
    retry: false,
    gcTime: 0,
    refetchOnWindowFocus: false,
  });

  const incomplete = pages.reduce((sum, p) => sum + p.incomplete, 0)
    + (searchResp?.incompleteJobs ?? 0);
  const next = searchResp?.nextCursor;

  const handleCancel = async (job: Job) => {
    try {
      await helmApi.cancelJob(job.id);
      notify('warn', 'Cancellation requested', job.fileName);
    } catch (e) {
      notify('error', 'Failed to cancel', e instanceof Error ? e.message : undefined);
    }
  };

  const handleSubmitLogSearch = (e: React.FormEvent) => {
    e.preventDefault();
    const text = logQueryInput.trim();
    if (!text) return;
    if (text === submittedLogQuery && !cursor) void repeatSearch();
    setPages([]);
    setSubmittedLogQuery(text);
  };

  const clearLogSearch = () => {
    setPages([]);
    setLogQueryInput('');
    setSubmittedLogQuery('');
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-sm font-semibold text-slate-100">Jobs &amp; Execution Reports</h2>
          <p className="text-xs text-slate-400">
            Search retained filenames, errors, command previews and log lines.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <form onSubmit={handleSubmitLogSearch} className="flex items-center gap-1.5">
            <div className="relative w-64 sm:w-80">
              <Search className="h-3.5 w-3.5 text-slate-500 absolute left-2.5 top-2.5" />
              <Input
                className="!pl-8"
                aria-label="Search retained reports"
                maxLength={256}
                placeholder="Search archived logs (e.g. nvenc, error)…"
                value={logQueryInput}
                onChange={(e) => setLogQueryInput(e.target.value)}
              />
            </div>
            <Button variant="secondary" size="xs" type="submit" disabled={!logQueryInput.trim()}>
              Search Logs
            </Button>
            {submittedLogQuery && (
              <Button variant="ghost" size="xs" type="button" onClick={clearLogSearch}>
                <X className="h-3.5 w-3.5" /> {searchingLogs ? 'Cancel search' : 'Clear'}
              </Button>
            )}
          </form>
          <Select
            className="!w-40"
            value={status}
            onChange={(e) => {
              setStatus(e.target.value);
              setPages([]);
            }}
          >
            <option value="all">Status: All</option>
            <option value="running">Running</option>
            <option value="completed">Completed</option>
            <option value="staged">Staged</option>
            <option value="failed">Failed</option>
            <option value="cancelled">Cancelled</option>
          </Select>
        </div>
      </div>

      {submittedLogQuery ? (
        <Panel className="overflow-hidden">
          <div className="flex items-center justify-between border-b border-slate-800 bg-inset px-4 py-2.5 text-xs">
            <div className="text-slate-300">
              Log search for{' '}
              <span className="break-all font-mono text-cyan-300">&ldquo;{submittedLogQuery}&rdquo;</span>
              {searchResp && !searchingLogs && (
                <span className="text-slate-400 ml-2" role="status">
                  {searchResp.results.length} of {searchResp.scannedJobs} jobs matched on this page
                  {next && ' · More jobs remain'}
                </span>
              )}
            </div>
            <Button variant="ghost" size="xs" onClick={clearLogSearch}>
              Back to all jobs
            </Button>
          </div>
          {!searchingLogs && searchResp && (incomplete > 0 || (!searchResp.complete && !next)) && (
            <p role="alert" className="border-b border-amber-500/20 bg-amber-500/5 px-4 py-2 text-xs text-amber-300">
              {incomplete > 0
                ? `Incomplete search. Could not fully read ${incomplete} ${incomplete === 1 ? 'report' : 'reports'}. Some matches may be missing.`
                : 'This server could not confirm full search coverage.'}
            </p>
          )}
          {searchingLogs ? (
            <div className="py-10 text-center text-xs font-mono text-slate-400">
              Searching archived job logs…
            </div>
          ) : searchError ? (
            <div className="p-6 text-center text-xs text-rose-300">
              {searchError instanceof Error ? searchError.message : 'Report search failed.'}
              <Button variant="ghost" size="xs" onClick={() => void repeatSearch()}>
                Retry this page
              </Button>
            </div>
          ) : !searchResp || searchResp.results.length === 0 ? (
            <EmptyState
              icon={<Search className="h-5 w-5" />}
              title={searchResp?.complete && !cursor ? 'No matching reports' : 'No matches on this page'}
              description={next
                ? 'More jobs remain. Continue searching older reports below.'
                : !searchResp?.complete || incomplete > 0
                  ? 'Only the available report content was searched.'
                  : 'Reached the end of the retained reports for this filter.'}
            />
          ) : (
            <div className="divide-y divide-slate-800/70">
              {searchResp.results.map(({ job: j, matchedLines, totalMatchesInJob }) => (
                <div key={j.id} className="p-3.5 space-y-2 hover:bg-slate-800/25">
                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                    <div className="flex items-center gap-2 flex-wrap min-w-0">
                      <span className="font-semibold text-slate-100 truncate">{j.fileName}</span>
                      <Badge variant="cyan">{j.engine}</Badge>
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
                      <Badge variant="neutral">
                        {totalMatchesInJob} match{totalMatchesInJob === 1 ? '' : 'es'}
                      </Badge>
                      <span className="font-mono text-[11px] text-slate-500">
                        {new Date(j.startedAt).toLocaleString()}
                      </span>
                    </div>
                    <Button variant="secondary" size="xs" onClick={() => onOpenJobLog(j)}>
                      <Terminal className="h-3.5 w-3.5" /> Open Log
                    </Button>
                  </div>
                  <div className="rounded-lg border border-slate-800/90 bg-inset p-2.5 space-y-1 font-mono text-[11px]">
                    {matchedLines.map((ml, idx) => (
                      <div key={idx} className="flex gap-2 text-slate-300">
                        <span className="text-slate-500 shrink-0 w-10 text-right">
                          {ml.lineNumber > 0 ? `L${ml.lineNumber}` : 'Info'}
                        </span>
                        <span className="break-all">{ml.text}</span>
                      </div>
                    ))}
                  </div>
                </div>
              ))}
            </div>
          )}
          {!searchingLogs && (cursor || next) && (
            <div className="flex items-center justify-between gap-2 border-t border-slate-800 bg-inset px-4 py-3 text-xs text-slate-400">
              <span>Page {pages.length + 1} · {next ? 'More jobs remain' : 'End of retained jobs'}</span>
              <div className="flex gap-2">
                {cursor && (
                  <Button variant="ghost" size="xs" onClick={() => setPages(pages.slice(0, -1))}>
                    Previous page
                  </Button>
                )}
                {next && (
                  <Button variant="secondary" size="xs" onClick={() => setPages([
                    ...pages, { cursor: next, incomplete: searchResp?.incompleteJobs ?? 0 },
                  ])}>
                    Search older jobs
                  </Button>
                )}
              </div>
            </div>
          )}
        </Panel>
      ) : (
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
                <thead className="border-b border-slate-800 bg-inset text-[11px] uppercase tracking-wider text-slate-400">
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
                            <div className="text-[11px] text-rose-300 truncate">
                              {j.errorSummary}
                            </div>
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
      )}
    </div>
  );
}
