import React, { useMemo, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { X, Copy, Download, RefreshCw, Search, Terminal, Check } from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import { Badge, Button, Input } from './ui';

export interface ActiveJobReportTarget {
  footprintId: string;
  jobId: string;
  jobFileId: string;
  title?: string;
}

export function JobReportDrawer({
  target,
  onClose,
}: {
  target: ActiveJobReportTarget | null;
  onClose: () => void;
}) {
  const [filter, setFilter] = useState('');
  const [errorsOnly, setErrorsOnly] = useState(false);
  const [copied, setCopied] = useState(false);

  const { data, isFetching, refetch, error } = useQuery({
    queryKey: ['job-report', target?.footprintId, target?.jobId, target?.jobFileId],
    queryFn: () =>
      tdarrApi.readJobFile(target!.footprintId, target!.jobId, target!.jobFileId),
    enabled: !!target,
    refetchInterval: (q) => (q.state.data?.isJobRunning ? 3000 : false),
  });

  const lines = useMemo(() => {
    const raw = data?.text || '';
    const split = raw.split(/\r?\n/);
    return split.filter((line) => {
      if (errorsOnly && !/(error|fail|warn|exception|cancelled|exit code [1-9])/i.test(line)) {
        return false;
      }
      if (filter && !line.toLowerCase().includes(filter.toLowerCase())) {
        return false;
      }
      return true;
    });
  }, [data?.text, filter, errorsOnly]);

  if (!target) return null;

  const copyAll = async () => {
    if (!data?.text) return;
    await navigator.clipboard.writeText(data.text);
    setCopied(true);
    setTimeout(() => setCopied(false), 1800);
  };

  return (
    <div className="fixed inset-0 z-50 flex justify-end bg-black/65 backdrop-blur-[2px]">
      <div className="flex h-full w-full max-w-4xl flex-col border-l border-slate-800 bg-[#0a0d14] shadow-2xl">
        <div className="flex items-center justify-between gap-3 border-b border-slate-800 px-4 py-3">
          <div className="min-w-0 flex items-center gap-2.5">
            <Terminal className="h-4 w-4 text-cyan-400 shrink-0" />
            <div className="min-w-0">
              <div className="flex items-center gap-2">
                <h3 className="truncate text-sm font-semibold text-slate-100">
                  {target.title || target.jobFileId}
                </h3>
                {data?.isJobRunning && <Badge variant="cyan">Live Running</Badge>}
              </div>
              <p className="truncate text-[11px] font-mono text-slate-400">
                job:{target.jobId} · footprint:{target.footprintId}
              </p>
            </div>
          </div>

          <div className="flex items-center gap-1.5 shrink-0">
            <Button size="xs" variant="secondary" onClick={() => refetch()}>
              <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
            </Button>
            <Button size="xs" variant="secondary" onClick={copyAll}>
              {copied ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
              {copied ? 'Copied' : 'Copy'}
            </Button>
            <a
              href={`/api/v2/job-reports/${encodeURIComponent(target.jobId)}/download`}
              target="_blank"
              rel="noreferrer"
            >
              <Button size="xs" variant="secondary">
                <Download className="h-3.5 w-3.5" /> Raw
              </Button>
            </a>
            <button
              onClick={onClose}
              className="ml-1 rounded-lg p-1.5 text-slate-400 hover:bg-slate-800 hover:text-slate-100 cursor-pointer"
            >
              <X className="h-4 w-4" />
            </button>
          </div>
        </div>

        <div className="flex items-center gap-2 border-b border-slate-800/80 bg-[#0d1119] px-4 py-2">
          <div className="relative flex-1">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
            <Input
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
              placeholder="Filter log lines…"
              className="pl-8 font-mono"
            />
          </div>
          <Button
            size="xs"
            variant={errorsOnly ? 'danger' : 'secondary'}
            onClick={() => setErrorsOnly((v) => !v)}
          >
            Warnings & Errors Only
          </Button>
          <span className="text-[11px] font-mono text-slate-500 tabular-nums">
            {lines.length} lines
          </span>
        </div>

        <div className="flex-1 overflow-auto bg-[#06080d] p-3 font-mono text-[11.5px] leading-5">
          {error ? (
            <div className="rounded-lg border border-rose-500/30 bg-rose-500/10 p-3 text-rose-300">
              {error instanceof Error ? error.message : 'Failed to load job report'}
            </div>
          ) : !data ? (
            <div className="p-6 text-center text-slate-500">Loading job report…</div>
          ) : lines.length === 0 ? (
            <div className="p-6 text-center text-slate-500">No matching lines</div>
          ) : (
            lines.map((line, idx) => {
              const isStep = /\[Step [A-Z0-9]+\]/i.test(line);
              const isErr = /(error|failed|exception|fatal|exit code [1-9])/i.test(line);
              const isWarn = /warn|cancelled/i.test(line);
              const isOk = /(success|completed|passed|done)/i.test(line);
              const cls = isErr
                ? 'text-rose-300 bg-rose-500/8'
                : isStep
                  ? 'text-cyan-300 font-medium mt-1'
                  : isWarn
                    ? 'text-amber-300'
                    : isOk
                      ? 'text-emerald-300/90'
                      : 'text-slate-300';
              return (
                <div key={idx} className={`whitespace-pre-wrap break-all px-1.5 rounded ${cls}`}>
                  <span className="mr-3 inline-block w-9 select-none text-right text-slate-600 tabular-nums">
                    {idx + 1}
                  </span>
                  {line}
                </div>
              );
            })
          )}
        </div>
      </div>
    </div>
  );
}
