import React, { useMemo, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Download, FileText, RefreshCw, Search, Server, Terminal, Trash2 } from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import { Badge, Button, EmptyState, Input, Panel, Select } from '../components/ui';
import { useToast } from '../components/Toast';
import type { ActiveJobReportTarget } from '../components/JobReportDrawer';
import { formatTimestamp, parseJobReportFilename } from '../lib/format';

export function ReportsLogsPage({
  onOpenJobReport,
}: {
  onOpenJobReport: (target: ActiveJobReportTarget) => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [mode, setMode] = useState<'reports' | 'server' | 'node'>('reports');
  const [searchTerms, setSearchTerms] = useState('');
  const [logFilter, setLogFilter] = useState('');
  const [logLevel, setLogLevel] = useState<'ALL' | 'ERROR' | 'WARN' | 'INFO'>('ALL');
  const [selectedNodeId, setSelectedNodeId] = useState('');

  const { data: reports, isFetching: reportsFetching, refetch: refetchReports } = useQuery({
    queryKey: ['job-reports', searchTerms],
    queryFn: () => tdarrApi.searchJobReports(searchTerms),
    enabled: mode === 'reports',
  });

  const { data: serverLog, isFetching: serverFetching, refetch: refetchServer } = useQuery({
    queryKey: ['server-log'],
    queryFn: tdarrApi.getServerLog,
    enabled: mode === 'server',
  });

  const { data: nodesMap } = useQuery({
    queryKey: ['nodes'],
    queryFn: tdarrApi.getNodes,
  });
  const nodes = Object.values(nodesMap || {});
  const activeNodeId = selectedNodeId || nodes[0]?._id || '';

  const { data: nodeLog, isFetching: nodeFetching, refetch: refetchNode } = useQuery({
    queryKey: ['node-log-tab', activeNodeId],
    queryFn: () => tdarrApi.getNodeLog(activeNodeId),
    enabled: mode === 'node' && !!activeNodeId,
  });

  const deleteReport = useMutation({
    mutationFn: (filename: string) => {
      const p = parseJobReportFilename(filename);
      return tdarrApi.deleteJobReport(p.footprintId, p.jobId, filename);
    },
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ['job-reports'] });
      notify('info', 'Job report deleted');
    },
    onError: (e) => notify('error', 'Failed to delete report', String(e)),
  });

  const rawLogText = mode === 'server' ? serverLog || '' : nodeLog || '';
  const filteredLogLines = useMemo(() => {
    const lines = rawLogText.split(/\r?\n/);
    return lines.filter((l) => {
      if (logLevel !== 'ALL' && !l.includes(`[${logLevel}]`)) return false;
      if (logFilter && !l.toLowerCase().includes(logFilter.toLowerCase())) return false;
      return true;
    });
  }, [rawLogText, logLevel, logFilter]);

  return (
    <div className="space-y-3">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-1.5 rounded-xl border border-slate-800 bg-[#0d1119] p-1">
          {(
            [
              ['reports', 'Job Reports', FileText],
              ['server', 'Server Logs', Server],
              ['node', 'Node Logs', Terminal],
            ] as const
          ).map(([id, label, Icon]) => (
            <button
              key={id}
              onClick={() => setMode(id)}
              className={`flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium transition-colors cursor-pointer ${
                mode === id
                  ? 'bg-cyan-500/15 text-cyan-200 border border-cyan-500/35'
                  : 'text-slate-400 hover:bg-slate-800/70 hover:text-slate-200 border border-transparent'
              }`}
            >
              <Icon className="h-3.5 w-3.5" />
              {label}
            </button>
          ))}
        </div>

        <Button
          size="sm"
          variant="secondary"
          onClick={() => {
            if (mode === 'reports') refetchReports();
            else if (mode === 'server') refetchServer();
            else refetchNode();
          }}
        >
          <RefreshCw
            className={`h-3.5 w-3.5 ${
              reportsFetching || serverFetching || nodeFetching ? 'animate-spin' : ''
            }`}
          />{' '}
          Refresh
        </Button>
      </div>

      {mode === 'reports' ? (
        <Panel className="overflow-hidden">
          <div className="flex items-center gap-2 border-b border-slate-800 bg-[#090d14] px-4 py-2.5">
            <div className="relative flex-1 max-w-md">
              <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
              <Input
                value={searchTerms}
                onChange={(e) => setSearchTerms(e.target.value)}
                placeholder="Search by job ID, footprint, flow name…"
                className="pl-8 font-mono"
              />
            </div>
            <span className="text-xs font-mono text-slate-500 tabular-nums">
              {reports?.length ?? 0} reports
            </span>
          </div>

          {!reports?.length ? (
            <EmptyState
              icon={<FileText className="h-5 w-5" />}
              title="No job reports found"
              description="Completed or running transcode, flow, and automation reports will appear here."
            />
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full text-left text-xs">
                <thead className="border-b border-slate-800 bg-[#090d14] text-[11px] uppercase tracking-wider text-slate-400">
                  <tr>
                    <th className="px-4 py-2.5">Footprint / Target</th>
                    <th className="px-3 py-2.5">Type</th>
                    <th className="px-3 py-2.5">Job ID</th>
                    <th className="px-3 py-2.5">Version</th>
                    <th className="px-3 py-2.5">Modified</th>
                    <th className="px-4 py-2.5 text-right">Actions</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-slate-800/70">
                  {reports.map((entry) => {
                    const p = parseJobReportFilename(entry.filename);
                    return (
                      <tr
                        key={entry.filename}
                        className="hover:bg-slate-800/35 cursor-pointer"
                        onClick={() =>
                          onOpenJobReport({
                            footprintId: p.footprintId,
                            jobId: p.jobId,
                            jobFileId: entry.filename,
                            title: `${p.footprintId} (${p.jobId})`,
                          })
                        }
                      >
                        <td className="px-4 py-2.5 font-mono text-slate-100">{p.footprintId}</td>
                        <td className="px-3 py-2.5">
                          <Badge variant={p.jobType === 'transcode' ? 'cyan' : 'violet'}>
                            {p.jobType}
                          </Badge>
                        </td>
                        <td className="px-3 py-2.5 font-mono text-slate-300">{p.jobId}</td>
                        <td className="px-3 py-2.5 font-mono text-slate-400">
                          {p.version ? `v${p.version}` : '—'}
                        </td>
                        <td className="px-3 py-2.5 font-mono text-slate-400 tabular-nums">
                          {formatTimestamp(entry.lastModifiedMs || p.timestampMs)}
                        </td>
                        <td
                          className="px-4 py-2.5 text-right whitespace-nowrap"
                          onClick={(e) => e.stopPropagation()}
                        >
                          <div className="inline-flex items-center gap-1">
                            <Button
                              size="xs"
                              variant="secondary"
                              onClick={() =>
                                onOpenJobReport({
                                  footprintId: p.footprintId,
                                  jobId: p.jobId,
                                  jobFileId: entry.filename,
                                  title: `${p.footprintId} (${p.jobId})`,
                                })
                              }
                            >
                              <Terminal className="h-3.5 w-3.5 text-cyan-400" /> Open
                            </Button>
                            <a
                              href={`/api/v2/job-reports/${encodeURIComponent(p.jobId)}/download`}
                              target="_blank"
                              rel="noreferrer"
                            >
                              <Button size="xs" variant="ghost">
                                <Download className="h-3.5 w-3.5" />
                              </Button>
                            </a>
                            <Button
                              size="xs"
                              variant="ghost"
                              onClick={() => deleteReport.mutate(entry.filename)}
                            >
                              <Trash2 className="h-3.5 w-3.5 text-rose-400" />
                            </Button>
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
      ) : (
        <Panel className="overflow-hidden">
          <div className="flex flex-wrap items-center gap-2 border-b border-slate-800 bg-[#090d14] px-4 py-2.5">
            {mode === 'node' && (
              <div className="w-52">
                <Select value={activeNodeId} onChange={(e) => setSelectedNodeId(e.target.value)}>
                  {nodes.map((n) => (
                    <option key={n._id} value={n._id}>
                      {n.nodeName} ({n._id})
                    </option>
                  ))}
                </Select>
              </div>
            )}
            <div className="relative flex-1 min-w-[200px] max-w-md">
              <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
              <Input
                value={logFilter}
                onChange={(e) => setLogFilter(e.target.value)}
                placeholder="Filter log text…"
                className="pl-8 font-mono"
              />
            </div>
            <div className="flex items-center gap-1">
              {(['ALL', 'INFO', 'WARN', 'ERROR'] as const).map((lvl) => (
                <Button
                  key={lvl}
                  size="xs"
                  variant={logLevel === lvl ? 'primary' : 'secondary'}
                  onClick={() => setLogLevel(lvl)}
                >
                  {lvl}
                </Button>
              ))}
            </div>
            <span className="ml-auto text-xs font-mono text-slate-500 tabular-nums">
              {filteredLogLines.length} lines
            </span>
          </div>

          <div className="max-h-[70vh] overflow-auto bg-[#06080d] p-3 font-mono text-[11.5px] leading-5">
            {filteredLogLines.slice(-800).map((line, i) => {
              const cls = line.includes('[ERROR]')
                ? 'text-rose-300 bg-rose-500/8'
                : line.includes('[WARN]')
                  ? 'text-amber-300'
                  : 'text-slate-300';
              return (
                <div key={i} className={`whitespace-pre-wrap break-all px-1 rounded ${cls}`}>
                  {line}
                </div>
              );
            })}
          </div>
        </Panel>
      )}
    </div>
  );
}
