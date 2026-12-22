import { previewReviews, submitReviews, type ReviewFile } from '../lib/staging';
import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { AlertTriangle, CheckCircle2, XCircle, Eye, RotateCcw } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { Library, StagingDecision, StagingResult } from '../types/helm';
import { formatBytes } from '../lib/format';
import { Button, Modal } from './ui';

export function StagingCapacity({ libraries, libraryId, showAll = false }: {
  libraries: Library[];
  libraryId?: string;
  showAll?: boolean;
}) {
  const { data = [], isError } = useQuery({
    queryKey: ['staging-capacity'],
    queryFn: helmApi.stagingCapacity,
    refetchInterval: 5000,
  });
  if (isError) return <p className="text-xs text-amber-300">Could not load cache capacity.</p>;
  return data.filter(c => (showAll || c.blockedReason) && (!libraryId || c.libraryIds.includes(libraryId)))
    .map(c => (
      <section key={c.cacheDir} className={`rounded-xl border px-4 py-3 text-xs ${c.blockedReason
        ? 'border-amber-500/30 bg-amber-500/10 text-amber-200'
        : 'border-slate-800 bg-panel text-slate-300'}`}>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <strong>{c.blockedReason ? 'Transcodes paused · ' + c.blockedReason : 'Staging capacity'}</strong>
          <span className="tabular-nums">
            {c.staged} staged · {c.processing} running
            {c.maxStagedFiles > 0 && ` · limit ${c.maxStagedFiles}`}
            {c.availableBytes != null && ` · ${formatBytes(c.availableBytes)} free`}
            {c.minCacheFreeMib > 0 && ` · ${formatBytes(c.minCacheFreeMib * 1048576)} reserve`}
          </span>
        </div>
        <div className="mt-1 break-all text-[11px]">
          {libraries.filter(l => c.libraryIds.includes(l.id)).map(l => l.name).join(', ')} · {c.cacheDir}
        </div>
        {c.blockedReason && <p className="mt-1">Health checks continue. New transcodes resume automatically when capacity returns.</p>}
      </section>
    ));
}

export type { ReviewFile } from '../lib/staging';

const decisions = {
  reviewed: { label: 'Mark reviewed', icon: Eye, variant: 'secondary', done: 'Reviewed',
    detail: 'Keep these outputs in staging and record the review time. Existing expiry policies still apply.' },
  requeue_staged: { label: 'Requeue', icon: RotateCcw, variant: 'secondary', done: 'Requeued',
    detail: 'Discard the selected cache files and queue a fresh encode from each original.' },
  approve: { label: 'Approve', icon: CheckCircle2, variant: 'emerald', done: 'Approved',
    detail: 'Publish the selected outputs, including extracted subtitles. Overwrite mode can replace existing SRT files. Video outputs replace originals unless the library has an output directory. Subtitle-only approvals leave the video unchanged.' },
  reject: { label: 'Reject', icon: XCircle, variant: 'secondary', done: 'Rejected',
    detail: 'Discard the selected outputs and mark the files skipped. Originals stay unchanged.' },
  fail: { label: 'Mark failed', icon: AlertTriangle, variant: 'danger', done: 'Marked failed',
    detail: 'Discard the selected outputs and move the files to Errors for investigation or retry. Originals stay unchanged.' },
} as const;

export function useStagingReview(onReviewed?: (ids: string[]) => void) {
  const qc = useQueryClient();
  const [batch, setBatch] = useState<{ action: StagingDecision; files: ReviewFile[] }>();
  const [pending, setPending] = useState(false);
  const [results, setResults] = useState<StagingResult[]>();
  const [error, setError] = useState('');
  const approving = batch?.action === 'approve';
  const preview = useQuery({
    queryKey: ['staging-preview', approving ? batch.files.map(f => [f.id, f.stagedAt]) : null],
    enabled: approving && !pending && !results && !error,
    queryFn: () => previewReviews(batch!.files, helmApi.previewStaged),
    staleTime: Infinity,
    retry: false,
  });
  const awaitingPreview = approving && !preview.isSuccess;
  const close = () => {
    if (pending) return;
    setBatch(undefined);
    setResults(undefined);
    setError('');
  };

  const submit = async () => {
    if (!batch || pending || awaitingPreview) return;
    setPending(true);
    try {
      await submitReviews(batch.files, versions => helmApi.reviewStaged(batch.action, versions), rows => {
        setResults(rows);
        onReviewed?.(rows.filter(r => r.ok).map(r => r.fileId));
      });
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not confirm the review results.');
    } finally {
      setPending(false);
      for (const key of ['files', 'dashboard', 'staging-capacity', 'analytics']) {
        qc.invalidateQueries({ queryKey: [key] });
      }
    }
  };

  const buttons = (files: ReviewFile[], compact = false) =>
    (Object.keys(decisions) as StagingDecision[]).map(action => {
      const { icon: Icon, label, variant } = decisions[action];
      return (
        <Button key={action} size="xs" variant={variant} title={label} aria-label={label}
          disabled={pending} onClick={() => setBatch({ action, files })}>
          <Icon className="h-3.5 w-3.5" />{!compact && label}
        </Button>
      );
    });

  const byId = new Map(results?.map(r => [r.fileId, r]));
  const dialog = batch && (
    <Modal open title={results ? 'Review results' : decisions[batch.action].label + ' staged outputs'} onClose={close} maxWidth="max-w-2xl">
      <div className="space-y-4 text-xs text-slate-300">
        <p role="status">{results
          ? `${results.filter(r => r.ok).length} of ${batch.files.length} decisions applied`
          : decisions[batch.action].detail}</p>
        {error && <p role="alert" className="text-rose-300">{error} Refresh the file list before retrying.</p>}
        {awaitingPreview && (preview.isError
          ? <p role="alert" className="text-rose-300">Could not verify the staged selection. Refresh the file list before approving.</p>
          : <p role="status">Checking staged outputs…</p>)}
        <ul className="max-h-72 divide-y divide-slate-800 overflow-y-auto rounded-lg bg-inset px-3">
          {batch.files.map(f => {
            const result = byId.get(f.id);
            const details = approving && preview.data?.[f.id];
            return (
              <li key={f.id} className="flex flex-wrap justify-between gap-2 py-2">
                <div className="break-all">
                  {f.absPath}
                  {details && details.files.length > 0 && (
                    <div className="mt-1 space-y-1 text-slate-400">
                      <p>{details.subtitlesOnly ? 'Subtitles only · video unchanged' : 'Video and subtitles'}</p>
                      {details.files.map(sub => (
                        <p key={sub.name} className={sub.action === 'replace' ? 'text-amber-300' : ''}>
                          {sub.action === 'replace' ? 'Replace' : 'Create'} {sub.name}
                        </p>
                      ))}
                    </div>
                  )}
                </div>
                {results && !result && <span>Unconfirmed</span>}
                {result && (result.ok
                  ? <span className="text-emerald-300">{decisions[batch.action].done}{result.cleanupPending && ' · cache cleanup pending'}</span>
                  : <span className="break-words text-rose-300">{result.error}</span>)}
              </li>
            );
          })}
        </ul>
        <div className="flex justify-end gap-2">
          <Button size="sm" variant="secondary" disabled={pending} onClick={close}>{results || error ? 'Done' : 'Cancel'}</Button>
          {!results && !error && (
            <Button size="sm" variant={['approve', 'reviewed'].includes(batch.action) ? 'emerald' : 'danger'} disabled={pending || awaitingPreview} onClick={submit}>
              {pending ? 'Applying…' : `${decisions[batch.action].label} (${batch.files.length})`}
            </Button>
          )}
        </div>
      </div>
    </Modal>
  );
  return { buttons, dialog };
}

export function StagingActivity({ libraryId }: { libraryId?: string }) {
  const dashboard = useQuery({queryKey:['dashboard'], queryFn:helmApi.dashboard, refetchInterval:5000});
  const nodes = useQuery({queryKey:['nodes'], queryFn:helmApi.listNodes, refetchInterval:5000});
  const handoffs = useQuery({queryKey:['handoffs'], queryFn:helmApi.listActiveHandoffs, refetchInterval:5000});
  const jobs = dashboard.data?.activeJobs.filter(j => j.jobType === 'transcode' && (!libraryId || libraryId === j.libraryId)) ?? [];
  const waiting = handoffs.data?.filter(h => h.status === 'waiting' && (!libraryId || libraryId === h.libraryId)) ?? [];
  if (dashboard.error || handoffs.error || nodes.error) {
    return <p role="alert" className="text-xs text-amber-300">Some worker activity is unavailable. Staged outputs are listed below.</p>;
  }
  if (!jobs.length && !waiting.length) return null;
  return <details className="rounded-xl border border-slate-800 bg-panel px-4 py-3 text-xs text-slate-300" open>
    <summary className="cursor-pointer font-medium">Transcodes in progress · {jobs.length} running · {waiting.length} waiting for a worker</summary>
    <ul className="mt-2 max-h-56 divide-y divide-slate-800 overflow-auto">
      {jobs.map(job => {
        const worker = nodes.data?.find(n => n.id === job.nodeId);
        return <li key={job.id} className="flex flex-wrap items-center gap-2 py-2">
          <span className="mr-auto break-all">{job.fileName}</span>
          <span>{worker?.name ?? job.nodeId}</span>
          {worker && worker.status !== 'online' ?
            <span className="text-amber-300">Disconnected · last seen {new Date(worker.lastSeenAt).toLocaleString()}</span> :
            <span className="tabular-nums">{job.currentStep} · {job.progressPct.toFixed(1)}%</span>}
        </li>;
      })}
      {waiting.map(h => <li key={h.id} className="flex flex-wrap gap-2 py-2">
        <span className="mr-auto break-all">{h.workingCachePath || h.fileId}</span>
        <span>Resume at {h.resumeNodeId} · {h.requireEmbedded ? 'Embedded worker' : h.requiredTags.join(', ') || 'Available worker'}</span>
      </li>)}
    </ul>
    {handoffs.data?.length === 100 && <p>Showing handoffs from the first 100 active records.</p>}
  </details>;
}
