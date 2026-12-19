import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Check,
  ChevronDown,
  ChevronRight,
  Copy,
  Download,
  Link2,
  RefreshCw,
  Shield,
  StopCircle,
  Terminal,
  Trash2,
  X,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { useLiveEvents } from '../hooks/useLiveEvents';
import type { Job } from '../types/helm';
import { formatBytes } from '../lib/format';
import { formatJobDuration, parseJobSteps } from '../lib/reports';
import { Badge, Button, Switch } from './ui';
import { QualityMetricsCard } from './QualityMetricsCard';
import { useToast } from './Toast';

export function JobReportDrawer({
  job,
  onClose,
}: {
  job: Job | null;
  onClose: () => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const { jobLogs, jobProgress } = useLiveEvents();
  const [copied, setCopied] = useState(false);
  const [autoScroll, setAutoScroll] = useState(true);
  const [showSteps, setShowSteps] = useState(false);
  const bottomRef = useRef<HTMLDivElement>(null);

  const { data: nodes = [] } = useQuery({
    queryKey: ['nodes'],
    queryFn: helmApi.listNodes,
    enabled: Boolean(job?.id),
  });

  const { data: freshJob, refetch: refetchJob } = useQuery({
    queryKey: ['job', job?.id],
    queryFn: () => helmApi.getJob(job!.id),
    enabled: Boolean(job?.id),
    initialData: job ?? undefined,
    refetchInterval: (q) => (q.state.data?.status === 'running' ? 4000 : false),
  });

  const currentJob = freshJob ?? job;
  const isRunning = currentJob?.status === 'running';

  const { data, isFetching, refetch } = useQuery({
    queryKey: ['job-log', currentJob?.id],
    queryFn: () => helmApi.getJobLog(currentJob!.id),
    enabled: Boolean(currentJob?.id),
    refetchInterval: isRunning ? 4000 : false,
  });

  useEffect(() => {
    if (!currentJob) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [currentJob, onClose]);

  const combinedLog = useMemo(() => {
    if (!currentJob) return '';
    const disk = data?.log ?? '';
    const live = jobLogs[currentJob.id] ?? [];
    if (!live.length) return disk;
    const diskLines = disk ? disk.split('\n') : [];
    const seen = new Set(diskLines.slice(-100));
    const extras = live.filter((l) => !seen.has(l));
    return [...diskLines, ...extras].filter(Boolean).join('\n');
  }, [data?.log, currentJob, jobLogs]);

  const steps = useMemo(() => {
    if (!currentJob) return [];
    return parseJobSteps(combinedLog, {
      nodeId: currentJob.nodeId,
      workerSlot: currentJob.workerSlot,
      jobType: currentJob.jobType,
    });
  }, [combinedLog, currentJob]);

  useEffect(() => {
    if (autoScroll && isRunning) {
      bottomRef.current?.scrollIntoView({ behavior: 'smooth' });
    }
  }, [combinedLog, isRunning, autoScroll]);

  if (!currentJob) return null;

  const nodeLabel = nodes.find((n) => n.id === currentJob.nodeId)?.name ?? currentJob.nodeId;
  const liveProg = jobProgress[currentJob.id];
  const pct = liveProg?.progressPct ?? currentJob.progressPct;
  const lines = combinedLog ? combinedLog.split('\n') : [];
  const duration = formatJobDuration(currentJob.startedAt, currentJob.finishedAt);

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(combinedLog);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      notify('error', 'Failed to copy log');
    }
  };

  const handleCopyLink = async () => {
    const link = new URL(location.href);
    link.search = '';
    link.hash = `job/${currentJob.id}`;
    try {
      await navigator.clipboard.writeText(link.href);
      notify('success', 'Copied direct report link');
    } catch {
      window.prompt('Copy report link', link.href);
    }
  };

  const handleCancel = async () => {
    try {
      await helmApi.cancelJob(currentJob.id);
      notify('warn', 'Cancel requested', currentJob.fileName);
    } catch (e) {
      notify('error', 'Cancel failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDelete = async () => {
    if (!window.confirm(`Delete report for "${currentJob.fileName}"?`)) return;
    try {
      await helmApi.deleteJobReport(currentJob.id, false);
      qc.invalidateQueries({ queryKey: ['jobs'] });
      qc.invalidateQueries({ queryKey: ['jobs-storage'] });
      notify('info', 'Job report deleted', currentJob.fileName);
      onClose();
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={`Job report for ${currentJob.fileName}`}
      className="fixed inset-0 z-50 flex justify-end bg-black/65 backdrop-blur-xs"
    >
      <div className="w-full max-w-3xl bg-shell border-l border-slate-800 flex flex-col h-full shadow-2xl">
        <div className="flex items-start justify-between gap-3 border-b border-slate-800 px-4 py-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <Terminal className="h-4 w-4 text-cyan-400 shrink-0" />
              <h3 className="truncate text-sm font-semibold text-slate-100">
                {currentJob.fileName}
              </h3>
              <Badge
                variant={
                  currentJob.status === 'running'
                    ? 'cyan'
                    : currentJob.status === 'completed'
                      ? 'emerald'
                      : currentJob.status === 'staged'
                        ? 'amber'
                        : 'rose'
                }
              >
                {currentJob.status}
              </Badge>
            </div>
            <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px] text-slate-400 font-mono">
              <span>{currentJob.engine}</span>
              <span>•</span>
              <span>{currentJob.jobType.replace('_', ' ')}</span>
              <span>•</span>
              <span title={currentJob.nodeId}>
                Node: <strong className="text-cyan-300">{nodeLabel}</strong> ({currentJob.workerSlot})
              </span>
              <span>•</span>
              <span>Duration: {duration}</span>
              <span>•</span>
              <span>{pct.toFixed(1)}%</span>
              {liveProg && liveProg.fps > 0 && (
                <>
                  <span>•</span>
                  <span>{liveProg.fps.toFixed(1)} fps</span>
                </>
              )}
            </div>
            <div className="mt-0.5 flex flex-wrap items-center gap-x-3 gap-y-0.5 text-[10.5px] text-slate-500 font-mono">
              <span>Start: {new Date(currentJob.startedAt).toLocaleString()}</span>
              {currentJob.finishedAt && (
                <span>Finish: {new Date(currentJob.finishedAt).toLocaleString()}</span>
              )}
              <span>
                Size: {formatBytes(currentJob.inputSizeBytes)}
                {currentJob.outputSizeBytes != null ? ` → ${formatBytes(currentJob.outputSizeBytes)}` : ''}
              </span>
            </div>
          </div>
          <div className="flex items-center gap-1 shrink-0">
            {isRunning && (
              <Button variant="danger" size="xs" onClick={handleCancel}>
                <StopCircle className="h-3.5 w-3.5" />
                Cancel
              </Button>
            )}
            <Button
              variant="secondary"
              size="xs"
              aria-label="Refresh job report"
              onClick={() => {
                refetchJob();
                refetch();
              }}
            >
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
            <Button variant="secondary" size="xs" aria-label="Copy log text" title="Copy log" onClick={handleCopy}>
              {copied ? (
                <Check className="h-3.5 w-3.5 text-emerald-400" />
              ) : (
                <Copy className="h-3.5 w-3.5" />
              )}
            </Button>
            <Button variant="secondary" size="xs" aria-label="Copy report link" title="Copy stable link" onClick={handleCopyLink}>
              <Link2 className="h-3.5 w-3.5" />
            </Button>
            <a
              href={helmApi.jobReportDownloadUrl(currentJob.id, false)}
              download={`helm-job-${currentJob.id}.txt`}
              title="Download full report"
              aria-label="Download full report"
              className="inline-flex items-center justify-center rounded-lg border border-slate-700 bg-slate-800 px-2 py-1.5 text-xs text-slate-200 hover:bg-slate-700"
            >
              <Download className="h-3.5 w-3.5" />
            </a>
            <a
              href={helmApi.jobReportDownloadUrl(currentJob.id, true)}
              download={`helm-job-${currentJob.id}-redacted.txt`}
              title="Download anonymized report (redacts filenames)"
              aria-label="Download anonymized report"
              className="inline-flex items-center justify-center rounded-lg border border-slate-700 bg-slate-800 px-2 py-1.5 text-xs text-slate-200 hover:bg-slate-700"
            >
              <Shield className="h-3.5 w-3.5" />
            </a>
            {!isRunning && (
              <Button variant="ghost" size="xs" aria-label="Delete report" title="Delete report" onClick={handleDelete}>
                <Trash2 className="h-3.5 w-3.5 text-rose-400" />
              </Button>
            )}
            <button
              type="button"
              onClick={onClose}
              aria-label="Close job report drawer"
              className="p-1.5 text-slate-400 hover:text-slate-100 cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Sub-toolbar: Auto-scroll & Step breakdown toggle */}
        <div className="flex items-center justify-between gap-3 border-b border-slate-800/80 bg-inset px-4 py-1.5 text-[11px] text-slate-400">
          <button
            type="button"
            onClick={() => setShowSteps((v) => !v)}
            className="inline-flex items-center gap-1 text-slate-300 hover:text-cyan-300 cursor-pointer"
          >
            {showSteps ? <ChevronDown className="h-3.5 w-3.5" /> : <ChevronRight className="h-3.5 w-3.5" />}
            Execution Steps ({steps.length})
          </button>
          <label className="inline-flex items-center gap-2 cursor-pointer">
            <span>Auto-scroll log</span>
            <Switch checked={autoScroll} onChange={setAutoScroll} />
          </label>
        </div>

        {showSteps && steps.length > 0 && (
          <div className="border-b border-slate-800/80 bg-field px-4 py-2.5 max-h-44 overflow-y-auto space-y-1.5 text-[11px]">
            {steps.map((s) => (
              <div
                key={s.index}
                className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800 bg-inset px-2.5 py-1.5"
              >
                <div className="min-w-0">
                  <span className="font-mono text-slate-500 mr-1.5">#{s.index}</span>
                  <span className="text-slate-200 font-medium">{s.label}</span>
                  {s.command && (
                    <div className="font-mono text-[10.5px] text-cyan-300/90 truncate max-w-xl">
                      {s.command}
                    </div>
                  )}
                </div>
                <div className="flex items-center gap-1.5 shrink-0">
                  <Badge variant="neutral">{s.nodeId}</Badge>
                  <Badge variant="violet">{s.workerSlot}</Badge>
                  <span className="font-mono text-slate-500">{s.lines.length}L</span>
                </div>
              </div>
            ))}
          </div>
        )}

        {currentJob.commandPreview && (
          <div className="border-b border-slate-800/80 bg-field px-4 py-2 text-[11px] font-mono text-cyan-300/90 overflow-x-auto whitespace-nowrap">
            {currentJob.commandPreview}
          </div>
        )}

        {currentJob.qualityMetrics && (
          <div className="border-b border-slate-800/80 bg-field px-4 py-3">
            <QualityMetricsCard metrics={currentJob.qualityMetrics} />
          </div>
        )}

        <div className="flex-1 overflow-y-auto p-4 font-mono text-[11.5px] leading-5 bg-code">
          {lines.length === 0 ? (
            <div className="text-slate-500">No log lines recorded yet…</div>
          ) : (
            lines.map((line, i) => {
              const cls = line.startsWith('$ ')
                ? 'text-cyan-300 font-semibold'
                : line.startsWith('[helm]')
                  ? 'text-emerald-300'
                  : line.toLowerCase().includes('error') || line.toLowerCase().includes('fail')
                    ? 'text-rose-300'
                    : line.toLowerCase().includes('warn')
                      ? 'text-amber-300'
                      : 'text-slate-300';
              return (
                <div key={i} className={`whitespace-pre-wrap break-all ${cls}`}>
                  {line}
                </div>
              );
            })
          )}
          <div ref={bottomRef} />
        </div>
      </div>
    </div>
  );
}
