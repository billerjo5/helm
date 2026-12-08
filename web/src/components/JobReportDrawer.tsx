import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { X, Terminal, RefreshCw, Copy, Check, StopCircle } from 'lucide-react';
import { helmApi } from '../api/helm';
import { useLiveEvents } from '../hooks/useLiveEvents';
import type { Job } from '../types/helm';
import { Badge, Button } from './ui';
import { useToast } from './Toast';

export function JobReportDrawer({
  job,
  onClose,
}: {
  job: Job | null;
  onClose: () => void;
}) {
  const { notify } = useToast();
  const { jobLogs, jobProgress } = useLiveEvents();
  const [copied, setCopied] = useState(false);
  const bottomRef = useRef<HTMLDivElement>(null);

  const { data, isFetching, refetch } = useQuery({
    queryKey: ['job-log', job?.id],
    queryFn: () => helmApi.getJobLog(job!.id),
    enabled: Boolean(job?.id),
    refetchInterval: job?.status === 'running' ? 4000 : false,
  });

  const combinedLog = useMemo(() => {
    if (!job) return '';
    const disk = data?.log ?? '';
    const live = jobLogs[job.id] ?? [];
    if (!live.length) return disk;
    const diskLines = disk ? disk.split('\n') : [];
    const seen = new Set(diskLines.slice(-100));
    const extras = live.filter((l) => !seen.has(l));
    return [...diskLines, ...extras].filter(Boolean).join('\n');
  }, [data?.log, job, jobLogs]);

  useEffect(() => {
    if (job?.status === 'running') {
      bottomRef.current?.scrollIntoView({ behavior: 'smooth' });
    }
  }, [combinedLog, job?.status]);

  if (!job) return null;

  const liveProg = jobProgress[job.id];
  const pct = liveProg?.progressPct ?? job.progressPct;
  const lines = combinedLog ? combinedLog.split('\n') : [];

  const handleCopy = async () => {
    try {
      await navigator.clipboard.writeText(combinedLog);
      setCopied(true);
      setTimeout(() => setCopied(false), 1800);
    } catch {
      notify('error', 'Failed to copy log');
    }
  };

  const handleCancel = async () => {
    try {
      await helmApi.cancelJob(job.id);
      notify('warn', 'Cancel requested', job.fileName);
    } catch (e) {
      notify('error', 'Cancel failed', e instanceof Error ? e.message : undefined);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex justify-end bg-black/65 backdrop-blur-xs">
      <div className="w-full max-w-3xl bg-[#0b0f17] border-l border-slate-800 flex flex-col h-full shadow-2xl">
        <div className="flex items-center justify-between gap-3 border-b border-slate-800 px-4 py-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2">
              <Terminal className="h-4 w-4 text-cyan-400 shrink-0" />
              <h3 className="truncate text-sm font-semibold text-slate-100">{job.fileName}</h3>
              <Badge
                variant={
                  job.status === 'running'
                    ? 'cyan'
                    : job.status === 'completed'
                      ? 'emerald'
                      : job.status === 'staged'
                        ? 'amber'
                        : 'rose'
                }
              >
                {job.status}
              </Badge>
            </div>
            <div className="mt-1 flex flex-wrap items-center gap-2 text-[11px] text-slate-400 font-mono">
              <span>{job.engine}</span>
              <span>•</span>
              <span>{job.jobType}</span>
              <span>•</span>
              <span>{pct.toFixed(1)}%</span>
              {liveProg && liveProg.fps > 0 && (
                <>
                  <span>•</span>
                  <span>{liveProg.fps.toFixed(1)} fps</span>
                </>
              )}
            </div>
          </div>
          <div className="flex items-center gap-1.5 shrink-0">
            {job.status === 'running' && (
              <Button variant="danger" size="xs" onClick={handleCancel}>
                <StopCircle className="h-3.5 w-3.5" />
                Cancel
              </Button>
            )}
            <Button variant="secondary" size="xs" onClick={() => refetch()}>
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
            <Button variant="secondary" size="xs" onClick={handleCopy}>
              {copied ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
            </Button>
            <button
              onClick={onClose}
              className="p-1.5 text-slate-400 hover:text-slate-100 cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        {job.commandPreview && (
          <div className="border-b border-slate-800/80 bg-[#080b11] px-4 py-2 text-[11px] font-mono text-cyan-300/90 overflow-x-auto whitespace-nowrap">
            {job.commandPreview}
          </div>
        )}

        <div className="flex-1 overflow-y-auto p-4 font-mono text-[11.5px] leading-5 bg-[#070a0f]">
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
