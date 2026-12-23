import { FailureAdvice } from '../components/FailureAdvice';
import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  ChevronLeft,
  ChevronRight,
  Download,
  HardDrive,
  Search,
  StopCircle,
  Terminal,
  Trash2,
  X,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type { Job } from '../types/helm';
import { Badge, Button, EmptyState, Input, Modal, Panel, Select } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes } from '../lib/format';
import { cancellationTargets, formatJobDuration, requestCancellations } from '../lib/reports';

export function ReportsPage({ onOpenJobLog }: { onOpenJobLog: (job: Job) => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [status, setStatus] = useState('all');
  const [jobType, setJobType] = useState('all');
  const [libraryId, setLibraryId] = useState('all');
  const [nodeId, setNodeId] = useState('all');
  const [pageSize, setPageSize] = useState(50);
  const [pageIndex, setPageIndex] = useState(0);
  const [targets, setTargets] = useState<Job[]>([]);
  const [cancelling, setCancelling] = useState(false);
  const {data: auth} = useQuery({queryKey:['auth-status'], queryFn:helmApi.authStatus});
  const canCancel = auth?.authEnabled === false || auth?.user?.role === 'operator' || auth?.user?.role === 'admin';
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [removeStats, setRemoveStats] = useState(false);

  const [logQueryInput, setLogQueryInput] = useState('');
  const [submittedLogQuery, setSubmittedLogQuery] = useState('');
  const [pages, setPages] = useState<{ cursor: string; incomplete: number }[]>([]);
  const cursor = pages.at(-1)?.cursor;

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: nodes = [] } = useQuery({
    queryKey: ['nodes'],
    queryFn: helmApi.listNodes,
  });

  const { data: storage } = useQuery({
    queryKey: ['jobs-storage'],
    queryFn: helmApi.getJobStorage,
    refetchInterval: 15_000,
  });

  const { data: jobsPage, isFetching } = useQuery({
    queryKey: ['jobs', { status, jobType, libraryId, nodeId, pageSize, pageIndex }],
    queryFn: () =>
      helmApi.listJobsPaged({
        limit: pageSize,
        offset: pageIndex * pageSize,
        status,
        jobType,
        libraryId,
        nodeId,
      }),
    refetchInterval: 5000,
    enabled: !submittedLogQuery,
  });

  const jobs = jobsPage?.items ?? [];
  const totalJobs = jobsPage?.total ?? 0;
  const totalPages = Math.max(1, Math.ceil(totalJobs / pageSize));

  const {
    data: searchResp,
    isFetching: searchingLogs,
    error: searchError,
    refetch: repeatSearch,
  } = useQuery({
    queryKey: ['report-search', { q: submittedLogQuery, status, libraryId, jobType, cursor }],
    queryFn: ({ signal }) =>
      helmApi.searchJobLogs({
        q: submittedLogQuery,
        status,
        libraryId,
        jobType,
        limit: 100,
        cursor,
        signal,
      }),
    enabled: Boolean(submittedLogQuery),
    retry: false,
    gcTime: 0,
    refetchOnWindowFocus: false,
  });

  const incomplete =
    pages.reduce((sum, p) => sum + p.incomplete, 0) + (searchResp?.incompleteJobs ?? 0);
  const next = searchResp?.nextCursor;

  const nodeNames = new Map(nodes.map((n) => [n.id, n.name]));

  const refreshReports = () => {
    qc.invalidateQueries({ queryKey: ['jobs'] });
    qc.invalidateQueries({ queryKey: ['jobs-storage'] });
    qc.invalidateQueries({ queryKey: ['stats-inventory'] });
  };

  const handleCancel = async (job: Job) => {
    try {
      const {cancelled} = await helmApi.cancelJob(job.id);
      notify('warn', cancelled ? 'Cancellation requested' : 'Stop signal not delivered. Check job status.', job.fileName);
      refreshReports();
    } catch (e) {
      notify('error', 'Failed to cancel', e instanceof Error ? e.message : undefined);
    }
  };

  const cancelConfirmed = async () => {
    if (!canCancel || cancelling) return;
    setCancelling(true);
    try {
      const result = await requestCancellations(targets.map(j => j.id), helmApi.cancelJob);
      notify(result.failed.length ? 'error' : result.unsignalled.length ? 'warn' : 'info', 'Cancellation requests',
        [result.requested + ' signalled', result.unsignalled.length + ' not signalled',
          result.failed.length + ' requests failed'].join(' · '));
      setTargets(targets.filter(j => result.failed.includes(j.id) || result.unsignalled.includes(j.id)));
      refreshReports();
    } finally {
      setCancelling(false);
    }
  };

  const handleDeleteOne = async (job: Job) => {
    if (!window.confirm(`Delete report for "${job.fileName}"?`)) return;
    try {
      const res = await helmApi.deleteJobReport(job.id, removeStats);
      setSelectedIds((prev) => prev.filter((id) => id !== job.id));
      refreshReports();
      notify('info', 'Report deleted', `Freed ${formatBytes(res.freedBytes)}`);
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDeleteSelected = async () => {
    if (selectedIds.length === 0) return;
    if (!window.confirm(`Delete ${selectedIds.length} selected job report(s)?`)) return;
    try {
      const res = await helmApi.deleteJobReportsBulk({
        jobIds: selectedIds,
        removeStats,
      });
      setSelectedIds([]);
      refreshReports();
      notify(
        'info',
        `Deleted ${res.deleted} report(s)`,
        `Freed ${formatBytes(res.freedBytes)}${res.skippedRunning ? ` · ${res.skippedRunning} running skipped` : ''}`,
      );
    } catch (e) {
      notify('error', 'Bulk delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDeleteFiltered = async () => {
    const hasFilter = status !== 'all' || jobType !== 'all' || libraryId !== 'all';
    const prompt = hasFilter
      ? 'Delete all non-running reports matching the current filters?'
      : 'Delete ALL non-running job reports?';
    if (!window.confirm(prompt)) return;
    try {
      const res = await helmApi.deleteJobReportsBulk({
        status: status !== 'all' ? status : undefined,
        jobType: jobType !== 'all' ? jobType : undefined,
        libraryId: libraryId !== 'all' ? libraryId : undefined,
        all: !hasFilter,
        removeStats,
      });
      setSelectedIds([]);
      setPageIndex(0);
      refreshReports();
      notify(
        'info',
        `Deleted ${res.deleted} report(s)`,
        `Freed ${formatBytes(res.freedBytes)}${res.skippedRunning ? ` · ${res.skippedRunning} running skipped` : ''}`,
      );
    } catch (e) {
      notify('error', 'Cleanup failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handlePurgeHiddenStats = async () => {
    try {
      const res = await helmApi.resetHiddenJobStats();
      refreshReports();
      notify('info', `Excluded ${res.affected} hidden report(s) from statistics`);
    } catch (e) {
      notify('error', 'Failed to purge hidden stats', e instanceof Error ? e.message : undefined);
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

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  };

  const selectableOnPage = jobs.filter((j) => j.status !== 'running').map((j) => j.id);
  const allSelectedOnPage =
    selectableOnPage.length > 0 && selectableOnPage.every((id) => selectedIds.includes(id));

  const toggleSelectAllOnPage = () => {
    if (allSelectedOnPage) {
      setSelectedIds((prev) => prev.filter((id) => !selectableOnPage.includes(id)));
    } else {
      setSelectedIds((prev) => Array.from(new Set([...prev, ...selectableOnPage])));
    }
  };

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 className="text-sm font-semibold text-slate-100">Jobs &amp; Execution Reports</h2>
          <p className="text-xs text-slate-400">
            Browse paginated job history, search retained logs, export reports and manage report retention.
          </p>
        </div>
        {storage && (
          <div className="flex flex-wrap items-center gap-2 text-xs">
            <Badge variant="neutral">
              <HardDrive className="h-3 w-3" /> {storage.reportCount} log(s) · {formatBytes(storage.totalBytes)}
            </Badge>
            {storage.hiddenStatsCount > 0 && (
              <Button variant="ghost" size="xs" onClick={handlePurgeHiddenStats}>
                Purge {storage.hiddenStatsCount} hidden stat(s)
              </Button>
            )}
          </div>
        )}
      </div>

      {/* Search & Filter Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-800 bg-panel p-3">
        <form onSubmit={handleSubmitLogSearch} className="flex flex-wrap items-center gap-1.5">
          <div className="relative w-64 sm:w-72">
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

        <div className="flex flex-wrap items-center gap-2">
          <Select
            aria-label="Filter by status"
            className="!w-36"
            value={status}
            onChange={(e) => {
              setStatus(e.target.value);
              setPageIndex(0);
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
          <Select
            aria-label="Filter by job type"
            className="!w-36"
            value={jobType}
            onChange={(e) => {
              setJobType(e.target.value);
              setPageIndex(0);
              setPages([]);
            }}
          >
            <option value="all">Type: All</option>
            <option value="transcode">Transcode</option>
            <option value="health_check">Health Check</option>
          </Select>
          <Select
            aria-label="Filter by library"
            className="!w-40"
            value={libraryId}
            onChange={(e) => {
              setLibraryId(e.target.value);
              setPageIndex(0);
              setPages([]);
            }}
          >
            <option value="all">Library: All</option>
            {libraries.map((l) => (
              <option key={l.id} value={l.id}>
                {l.name}
              </option>
            ))}
          </Select>
          <Select
            aria-label="Filter by node"
            className="!w-36"
            value={nodeId}
            onChange={(e) => {
              setNodeId(e.target.value);
              setPageIndex(0);
            }}
          >
            <option value="all">Node: All</option>
            {nodes.map((n) => (
              <option key={n.id} value={n.id}>
                {n.name}
              </option>
            ))}
          </Select>
        </div>
      </div>

      {/* Bulk management bar */}
      {!submittedLogQuery && (
        <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-slate-400">
          <label className="inline-flex items-center gap-2 cursor-pointer">
            <input
              type="checkbox"
              checked={removeStats}
              onChange={(e) => setRemoveStats(e.target.checked)}
              className="rounded border-slate-700 bg-field"
            />
            <span>Also remove statistical contribution when deleting reports</span>
          </label>
          <div className="flex flex-wrap items-center gap-2">
            {canCancel && !submittedLogQuery && status === 'running' && jobs.length > 0 && (
              <Button size="xs" variant="danger" onClick={() => setTargets(cancellationTargets(jobs))}>
                Review cancellations on this page
              </Button>
            )}
            <Modal title="Cancel running jobs" open={targets.length > 0} onClose={() => { if (!cancelling) setTargets([]); }}>
              <p className="text-sm text-slate-300">Only the jobs listed here will receive a stop request. Uncheck any jobs to keep running.</p>
              <ul className="my-3 max-h-72 space-y-2 overflow-auto text-xs">
                {targets.map(j => <li key={j.id}>
                  <label className="flex gap-2 break-all">
                    <input type="checkbox" checked disabled={cancelling}
                      onChange={() => setTargets(items => items.filter(item => item.id !== j.id))} />
                    {j.fileName} · {j.jobType} · {nodeNames.get(j.nodeId) || j.nodeId} · {j.id}
                  </label>
                </li>)}
              </ul>
              <div className="flex justify-end gap-2">
                <Button variant="ghost" disabled={cancelling} onClick={() => setTargets([])}>Keep running</Button>
                <Button variant="danger" disabled={cancelling || !canCancel} onClick={cancelConfirmed}>
                  {cancelling ? 'Requesting…' : 'Cancel ' + targets.length + ' jobs'}
                </Button>
              </div>
            </Modal>
            {selectedIds.length > 0 && (
              <Button variant="danger" size="xs" onClick={handleDeleteSelected}>
                <Trash2 className="h-3.5 w-3.5" /> Delete Selected ({selectedIds.length})
              </Button>
            )}
            <Button variant="ghost" size="xs" disabled={totalJobs === 0} onClick={handleDeleteFiltered}>
              <Trash2 className="h-3.5 w-3.5 text-rose-400" />{' '}
              {status !== 'all' || jobType !== 'all' || libraryId !== 'all'
                ? 'Delete Filtered'
                : 'Delete All Reports'}
            </Button>
          </div>
        </div>
      )}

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
              description={
                next
                  ? 'More jobs remain. Continue searching older reports below.'
                  : !searchResp?.complete || incomplete > 0
                    ? 'Only the available report content was searched.'
                    : 'Reached the end of the retained reports for this filter.'
              }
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
              <span>
                Page {pages.length + 1} · {next ? 'More jobs remain' : 'End of retained jobs'}
              </span>
              <div className="flex gap-2">
                {cursor && (
                  <Button variant="ghost" size="xs" onClick={() => setPages(pages.slice(0, -1))}>
                    Previous page
                  </Button>
                )}
                {next && (
                  <Button
                    variant="secondary"
                    size="xs"
                    onClick={() =>
                      setPages([
                        ...pages,
                        { cursor: next, incomplete: searchResp?.incompleteJobs ?? 0 },
                      ])
                    }
                  >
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
            <>
              <div className="overflow-x-auto">
                <table className="w-full text-left text-xs">
                  <thead className="border-b border-slate-800 bg-inset text-[11px] uppercase tracking-wider text-slate-400">
                    <tr>
                      <th className="px-3 py-2.5 w-8">
                        <input
                          type="checkbox"
                          aria-label="Select all reports on page"
                          checked={allSelectedOnPage}
                          onChange={toggleSelectAllOnPage}
                        />
                      </th>
                      <th className="px-3 py-2.5">File</th>
                      <th className="px-3 py-2.5">Type / Engine</th>
                      <th className="px-3 py-2.5">Node / Worker</th>
                      <th className="px-3 py-2.5">Status</th>
                      <th className="px-3 py-2.5">Size Change</th>
                      <th className="px-3 py-2.5">Started / Finished</th>
                      <th className="px-3 py-2.5">Duration</th>
                      <th className="px-3 py-2.5 text-right">Actions</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-slate-800/60">
                    {jobs.map((j) => {
                      const delta =
                        j.outputSizeBytes != null ? j.inputSizeBytes - j.outputSizeBytes : null;
                      const isRunning = j.status === 'running';
                      return (
                        <tr key={j.id} className="hover:bg-slate-800/35 transition-colors">
                          <td className="px-3 py-2">
                            <input
                              type="checkbox"
                              aria-label={`Select report ${j.fileName}`}
                              disabled={isRunning}
                              checked={selectedIds.includes(j.id)}
                              onChange={() => toggleSelect(j.id)}
                            />
                          </td>
                          <td className="px-3 py-2 max-w-xs">
                            <div className="font-medium text-slate-100 truncate">{j.fileName}</div>
                            {j.errorSummary && (
                              <FailureAdvice message={j.errorSummary} />
                            )}
                          </td>
                          <td className="px-3 py-2 whitespace-nowrap">
                            <div className="flex items-center gap-1.5">
                              <Badge variant="cyan">{j.engine}</Badge>
                              <Badge variant="neutral">{j.jobType.replace('_', ' ')}</Badge>
                            </div>
                          </td>
                          <td className="px-3 py-2 whitespace-nowrap text-[11px] font-mono">
                            <div className="text-slate-200" title={j.nodeId}>
                              {nodeNames.get(j.nodeId) ?? j.nodeId}
                            </div>
                            <div className="text-slate-500">{j.workerSlot}</div>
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
                            <div>{new Date(j.startedAt).toLocaleString()}</div>
                            {j.finishedAt && (
                              <div className="text-slate-500">
                                {new Date(j.finishedAt).toLocaleString()}
                              </div>
                            )}
                          </td>
                          <td className="px-3 py-2 font-mono text-[11px] text-slate-300 whitespace-nowrap tabular-nums">
                            {formatJobDuration(j.startedAt, j.finishedAt)}
                          </td>
                          <td className="px-3 py-2 text-right whitespace-nowrap">
                            <div className="inline-flex items-center gap-1">
                              <Button variant="secondary" size="xs" onClick={() => onOpenJobLog(j)}>
                                <Terminal className="h-3.5 w-3.5" /> Log
                              </Button>
                              <a
                                href={helmApi.jobReportDownloadUrl(j.id, false)}
                                download={`helm-job-${j.id}.txt`}
                                aria-label={`Download report ${j.fileName}`}
                                title="Download report"
                                className="inline-flex items-center justify-center rounded-lg border border-slate-700 bg-slate-800 px-2 py-1.5 text-xs text-slate-200 hover:bg-slate-700"
                              >
                                <Download className="h-3.5 w-3.5" />
                              </a>
                              {isRunning ? (
                                <Button variant="danger" size="xs" disabled={!canCancel || cancelling} onClick={() => handleCancel(j)}>
                                  <StopCircle className="h-3.5 w-3.5" />
                                </Button>
                              ) : (
                                <Button
                                  variant="ghost"
                                  size="xs"
                                  aria-label={`Delete report ${j.fileName}`}
                                  onClick={() => handleDeleteOne(j)}
                                >
                                  <Trash2 className="h-3.5 w-3.5 text-rose-400" />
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

              {/* Pagination bar */}
              <div className="flex flex-wrap items-center justify-between gap-2 border-t border-slate-800 bg-inset px-4 py-2.5 text-xs text-slate-400">
                <span>
                  Showing {pageIndex * pageSize + 1}–{Math.min((pageIndex + 1) * pageSize, totalJobs)} of{' '}
                  {totalJobs.toLocaleString()} reports
                </span>
                <div className="flex items-center gap-2">
                  <Select
                    aria-label="Reports per page"
                    className="!w-24 !py-1 !text-xs"
                    value={String(pageSize)}
                    onChange={(e) => {
                      setPageSize(Number(e.target.value));
                      setPageIndex(0);
                    }}
                  >
                    <option value="25">25 / page</option>
                    <option value="50">50 / page</option>
                    <option value="100">100 / page</option>
                    <option value="200">200 / page</option>
                  </Select>
                  <Button
                    variant="ghost"
                    size="xs"
                    disabled={pageIndex === 0}
                    onClick={() => setPageIndex((p) => Math.max(0, p - 1))}
                  >
                    <ChevronLeft className="h-3.5 w-3.5" /> Prev
                  </Button>
                  <span className="font-mono text-slate-300">
                    {pageIndex + 1} / {totalPages}
                  </span>
                  <Button
                    variant="ghost"
                    size="xs"
                    disabled={pageIndex + 1 >= totalPages}
                    onClick={() => setPageIndex((p) => p + 1)}
                  >
                    Next <ChevronRight className="h-3.5 w-3.5" />
                  </Button>
                </div>
              </div>
            </>
          )}
        </Panel>
      )}
    </div>
  );
}
