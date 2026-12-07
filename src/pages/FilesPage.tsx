import React, { useMemo, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  CheckCircle2,
  ChevronLeft,
  ChevronRight,
  Clock,
  FileCheck2,
  Film,
  HeartPulse,
  Info,
  RefreshCw,
  RotateCcw,
  Scissors,
  Search,
  Terminal,
  Trash2,
  X,
  XCircle,
} from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import { Badge, Button, EmptyState, Input, Panel, Select } from '../components/ui';
import { useToast } from '../components/Toast';
import type { ActiveJobReportTarget } from '../components/JobReportDrawer';
import {
  basename,
  dirname,
  formatMB,
  formatRelativeTime,
  parseJobReportFilename,
} from '../lib/format';
import type { MediaFileDoc, StagedItem } from '../types/tdarr';

type FileViewTab =
  | 'staged'
  | 'all'
  | 'table1'
  | 'table2'
  | 'table3'
  | 'table4'
  | 'table5'
  | 'table6'
  | 'table0';

const TAB_META: Array<{ id: FileViewTab; label: string; statKey?: string; tone?: string }> = [
  { id: 'staged', label: 'Staged', tone: 'amber' },
  { id: 'all', label: 'All Files' },
  { id: 'table1', label: 'Transcode Queue', statKey: 'table1Count', tone: 'cyan' },
  { id: 'table2', label: 'Transcode Done', statKey: 'table2Count', tone: 'emerald' },
  { id: 'table3', label: 'Transcode Errors', statKey: 'table3Count', tone: 'rose' },
  { id: 'table4', label: 'Health Queue', statKey: 'table4Count', tone: 'violet' },
  { id: 'table5', label: 'Healthy', statKey: 'table5Count', tone: 'emerald' },
  { id: 'table6', label: 'Health Errors', statKey: 'table6Count', tone: 'rose' },
  { id: 'table0', label: 'Hold', statKey: 'table0Count', tone: 'amber' },
];

export function FilesPage({
  onOpenJobReport,
  initialSearch = '',
}: {
  onOpenJobReport: (target: ActiveJobReportTarget) => void;
  initialSearch?: string;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const [tab, setTab] = useState<FileViewTab>('all');
  const [search, setSearch] = useState(initialSearch);
  const [libraryFilter, setLibraryFilter] = useState('');
  const [page, setPage] = useState(0);
  const pageSize = 40;
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [inspectFile, setInspectFile] = useState<MediaFileDoc | null>(null);

  const { data: stats } = useQuery({
    queryKey: ['statistics'],
    queryFn: tdarrApi.getStatistics,
    refetchInterval: 5000,
  });

  const { data: libraries } = useQuery({
    queryKey: ['libraries'],
    queryFn: tdarrApi.getLibraries,
  });

  const libMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const l of libraries || []) m.set(l._id, l.name);
    return m;
  }, [libraries]);

  const { data: stagedData, isFetching: stagedFetching } = useQuery({
    queryKey: ['files-staged', page],
    queryFn: () => tdarrApi.getStagedFiles(page * pageSize, pageSize),
    refetchInterval: 4000,
  });

  const { data: allFilesRaw, isFetching: allFetching } = useQuery({
    queryKey: ['files-all-crud'],
    queryFn: () => tdarrApi.crudAll<MediaFileDoc>('FileJSONDB'),
    enabled: tab === 'all',
    refetchInterval: 10000,
  });

  const isStatusTable = tab.startsWith('table');
  const { data: tableData, isFetching: tableFetching } = useQuery({
    queryKey: ['files-table', tab, page, search, libraryFilter],
    queryFn: () => {
      const filters: Array<{ id: string; value: string }> = [];
      if (search.trim()) filters.push({ id: 'file', value: search.trim() });
      if (libraryFilter) filters.push({ id: 'DB', value: libraryFilter });
      return tdarrApi.getClientTable<MediaFileDoc>(tab, {
        start: page * pageSize,
        pageSize,
        filters,
      });
    },
    enabled: isStatusTable,
    refetchInterval: 5000,
  });

  const filteredAllFiles = useMemo(() => {
    if (!allFilesRaw) return [];
    const q = search.trim().toLowerCase();
    return allFilesRaw.filter((f) => {
      if (libraryFilter && f.DB !== libraryFilter) return false;
      if (q) {
        const hay = `${f.file} ${f.video_codec_name || ''} ${f.container || ''} ${f.video_resolution || ''} ${f.TranscodeDecisionMaker || ''}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [allFilesRaw, search, libraryFilter]);

  const displayedFiles: MediaFileDoc[] = useMemo(() => {
    if (tab === 'all') {
      return filteredAllFiles.slice(page * pageSize, (page + 1) * pageSize);
    }
    if (isStatusTable) {
      return tableData?.array || [];
    }
    return [];
  }, [tab, filteredAllFiles, page, pageSize, isStatusTable, tableData]);

  const totalCount =
    tab === 'staged'
      ? stagedData?.totalCount ?? 0
      : tab === 'all'
        ? filteredAllFiles.length
        : tableData?.totalCount ?? 0;

  const stagedVerdict = useMutation({
    mutationFn: ({ item, verdict }: { item: StagedItem; verdict: 'accept' | 'requeue' | 'cancel' }) =>
      tdarrApi.sendStagedVerdict(item, verdict),
    onSuccess: (_, v) => {
      qc.invalidateQueries({ queryKey: ['files-staged'] });
      qc.invalidateQueries({ queryKey: ['staged-preview'] });
      notify('success', `Staged file: ${v.verdict}`);
    },
    onError: (e) => notify('error', 'Failed to apply verdict', String(e)),
  });

  const bulkUpdate = useMutation({
    mutationFn: ({ ids, updates }: { ids: string[]; updates: Record<string, unknown> }) =>
      tdarrApi.bulkUpdateFiles(ids, updates),
    onSuccess: () => {
      setSelectedIds(new Set());
      qc.invalidateQueries({ queryKey: ['files-all-crud'] });
      qc.invalidateQueries({ queryKey: ['files-table'] });
      qc.invalidateQueries({ queryKey: ['statistics'] });
      notify('success', 'Updated selected files');
    },
    onError: (e) => notify('error', 'Bulk update failed', String(e)),
  });

  const bulkDelete = useMutation({
    mutationFn: (ids: string[]) => tdarrApi.bulkDeleteFiles(ids),
    onSuccess: () => {
      setSelectedIds(new Set());
      qc.invalidateQueries({ queryKey: ['files-all-crud'] });
      qc.invalidateQueries({ queryKey: ['files-table'] });
      qc.invalidateQueries({ queryKey: ['statistics'] });
      notify('warn', 'Removed selected files from Tdarr DB');
    },
    onError: (e) => notify('error', 'Bulk delete failed', String(e)),
  });

  const toggleAllVisible = () => {
    if (selectedIds.size === displayedFiles.length && displayedFiles.length > 0) {
      setSelectedIds(new Set());
    } else {
      setSelectedIds(new Set(displayedFiles.map((f) => f._id)));
    }
  };

  const toggleOne = (id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) next.delete(id);
      else next.add(id);
      return next;
    });
  };

  const getTabCount = (t: (typeof TAB_META)[number]) => {
    if (t.id === 'staged') return stagedData?.totalCount ?? 0;
    if (t.id === 'all') return stats?.totalFileCount ?? allFilesRaw?.length ?? 0;
    if (t.statKey && stats) return Number(stats[t.statKey] ?? 0);
    return 0;
  };

  const isFetching = tab === 'staged' ? stagedFetching : tab === 'all' ? allFetching : tableFetching;

  return (
    <div className="space-y-3">
      {/* Unified Queue Tabs */}
      <div className="flex flex-wrap items-center gap-1.5 rounded-xl border border-slate-800/80 bg-[#0d1119] p-1.5">
        {TAB_META.map((t) => {
          const count = getTabCount(t);
          const active = tab === t.id;
          return (
            <button
              key={t.id}
              onClick={() => {
                setTab(t.id);
                setPage(0);
                setSelectedIds(new Set());
              }}
              className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium transition-colors cursor-pointer ${
                active
                  ? 'bg-cyan-500/15 text-cyan-200 border border-cyan-500/35'
                  : 'text-slate-400 hover:bg-slate-800/70 hover:text-slate-200 border border-transparent'
              }`}
            >
              <span>{t.label}</span>
              <span
                className={`rounded px-1.5 py-0.2 font-mono text-[10px] tabular-nums ${
                  active
                    ? 'bg-cyan-500/20 text-cyan-200'
                    : count > 0 && t.tone === 'rose'
                      ? 'bg-rose-500/20 text-rose-300'
                      : count > 0 && t.tone === 'amber'
                        ? 'bg-amber-500/20 text-amber-300'
                        : 'bg-slate-800 text-slate-400'
                }`}
              >
                {count}
              </span>
            </button>
          );
        })}
      </div>

      {/* Filter & Bulk Action Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex flex-wrap items-center gap-2 flex-1 min-w-[260px]">
          <div className="relative flex-1 max-w-md">
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
            <Input
              value={search}
              onChange={(e) => {
                setSearch(e.target.value);
                setPage(0);
              }}
              placeholder="Search path, filename, codec, resolution…"
              className="pl-8"
            />
          </div>
          {tab !== 'staged' && (
            <div className="w-44">
              <Select
                value={libraryFilter}
                onChange={(e) => {
                  setLibraryFilter(e.target.value);
                  setPage(0);
                }}
              >
                <option value="">All Libraries</option>
                {(libraries || []).map((l) => (
                  <option key={l._id} value={l._id}>
                    {l.name}
                  </option>
                ))}
              </Select>
            </div>
          )}
          <Button
            size="sm"
            variant="secondary"
            onClick={() => {
              qc.invalidateQueries({ queryKey: ['files-staged'] });
              qc.invalidateQueries({ queryKey: ['files-all-crud'] });
              qc.invalidateQueries({ queryKey: ['files-table'] });
            }}
          >
            <RefreshCw className={`h-3.5 w-3.5 ${isFetching ? 'animate-spin' : ''}`} />
          </Button>
        </div>

        {selectedIds.size > 0 && tab !== 'staged' && (
          <div className="flex flex-wrap items-center gap-1.5 rounded-lg border border-cyan-500/30 bg-cyan-500/8 px-2.5 py-1">
            <span className="text-xs font-medium text-cyan-200 mr-1">
              {selectedIds.size} selected
            </span>
            <Button
              size="xs"
              variant="secondary"
              onClick={() =>
                bulkUpdate.mutate({
                  ids: Array.from(selectedIds),
                  updates: { TranscodeDecisionMaker: 'Queued' },
                })
              }
            >
              <RotateCcw className="h-3 w-3 text-cyan-400" /> Requeue Transcode
            </Button>
            <Button
              size="xs"
              variant="secondary"
              onClick={() =>
                bulkUpdate.mutate({
                  ids: Array.from(selectedIds),
                  updates: { TranscodeDecisionMaker: 'Not required' },
                })
              }
            >
              Skip Transcode
            </Button>
            <Button
              size="xs"
              variant="secondary"
              onClick={() =>
                bulkUpdate.mutate({
                  ids: Array.from(selectedIds),
                  updates: { HealthCheck: 'Queued' },
                })
              }
            >
              <HeartPulse className="h-3 w-3 text-emerald-400" /> Requeue Health
            </Button>
            <Button
              size="xs"
              variant="danger"
              onClick={() => {
                if (confirm(`Remove ${selectedIds.size} files from Tdarr DB? (Disk files are NOT deleted)`)) {
                  bulkDelete.mutate(Array.from(selectedIds));
                }
              }}
            >
              <Trash2 className="h-3 w-3" /> Remove DB
            </Button>
          </div>
        )}
      </div>

      {/* Main Table Panel */}
      <Panel className="overflow-hidden">
        {tab === 'staged' ? (
          stagedData?.array?.length ? (
            <div className="divide-y divide-slate-800/80">
              {stagedData.array.map((item) => {
                const filePath = item.originalLibraryFile?.file || item._id;
                const canLog = !!(item.job?.footprintId && item.job?.jobId && item.job?.fileId);
                return (
                  <div
                    key={item._id}
                    className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 hover:bg-slate-800/25"
                  >
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="truncate text-sm font-medium text-slate-100">
                          {basename(filePath)}
                        </span>
                        {item.workerType && <Badge variant="cyan">{item.workerType}</Badge>}
                        {item.job?.type && <Badge variant="amber">{item.job.type}</Badge>}
                      </div>
                      <div className="mt-0.5 truncate text-[11px] font-mono text-slate-500">
                        {dirname(filePath)}
                      </div>
                      <div className="mt-1 flex items-center gap-3 text-[11px] font-mono text-slate-400">
                        {item.start && (
                          <span className="flex items-center gap-1">
                            <Clock className="h-3 w-3" /> {formatRelativeTime(item.start)}
                          </span>
                        )}
                        {item.job?.jobId && <span>job:{item.job.jobId}</span>}
                      </div>
                    </div>
                    <div className="flex items-center gap-1.5 shrink-0">
                      {canLog && (
                        <Button
                          size="xs"
                          variant="secondary"
                          onClick={() =>
                            onOpenJobReport({
                              footprintId: item.job!.footprintId!,
                              jobId: item.job!.jobId!,
                              jobFileId: item.job!.fileId!,
                              title: basename(filePath),
                            })
                          }
                        >
                          <Terminal className="h-3.5 w-3.5 text-cyan-400" /> Job Report
                        </Button>
                      )}
                      <Button
                        size="xs"
                        variant="emerald"
                        onClick={() => stagedVerdict.mutate({ item, verdict: 'accept' })}
                      >
                        <CheckCircle2 className="h-3.5 w-3.5" /> Accept
                      </Button>
                      <Button
                        size="xs"
                        variant="secondary"
                        onClick={() => stagedVerdict.mutate({ item, verdict: 'requeue' })}
                      >
                        <RotateCcw className="h-3.5 w-3.5" /> Requeue
                      </Button>
                      <Button
                        size="xs"
                        variant="danger"
                        onClick={() => stagedVerdict.mutate({ item, verdict: 'cancel' })}
                      >
                        <XCircle className="h-3.5 w-3.5" /> Cancel
                      </Button>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <EmptyState
              icon={<FileCheck2 className="h-5 w-5" />}
              title="No staged files"
              description="Files waiting for manual approval or currently in staging appear here."
            />
          )
        ) : displayedFiles.length === 0 ? (
          <EmptyState
            icon={<Film className="h-5 w-5" />}
            title="No files in this view"
            description={
              search || libraryFilter
                ? 'Try clearing your search or library filter.'
                : 'Switch to "All Files" to inspect every indexed file, or run a library scan.'
            }
          />
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="border-b border-slate-800 bg-[#090d14] text-[11px] uppercase tracking-wider text-slate-400">
                <tr>
                  <th className="w-9 px-3 py-2.5">
                    <input
                      type="checkbox"
                      checked={
                        displayedFiles.length > 0 && selectedIds.size === displayedFiles.length
                      }
                      onChange={toggleAllVisible}
                      className="rounded border-slate-600 bg-slate-900 accent-cyan-500"
                    />
                  </th>
                  <th className="px-3 py-2.5">File</th>
                  <th className="px-3 py-2.5">Library</th>
                  <th className="px-3 py-2.5">Media</th>
                  <th className="px-3 py-2.5">Size</th>
                  <th className="px-3 py-2.5">Transcode</th>
                  <th className="px-3 py-2.5">Health</th>
                  <th className="px-3 py-2.5 text-right">Inspect</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-800/70">
                {displayedFiles.map((f) => {
                  const tc = f.TranscodeDecisionMaker || '—';
                  const hc = f.HealthCheck || '—';
                  const tcVariant = /error|cancel/i.test(tc)
                    ? 'rose'
                    : /success|not required/i.test(tc)
                      ? 'emerald'
                      : /queued/i.test(tc)
                        ? 'cyan'
                        : 'neutral';
                  const hcVariant = /error/i.test(hc)
                    ? 'rose'
                    : /success/i.test(hc)
                      ? 'emerald'
                      : /queued/i.test(hc)
                        ? 'violet'
                        : 'neutral';
                  return (
                    <tr
                      key={f._id}
                      className="hover:bg-slate-800/35 transition-colors cursor-pointer"
                      onClick={() => setInspectFile(f)}
                    >
                      <td
                        className="px-3 py-2.5"
                        onClick={(e) => {
                          e.stopPropagation();
                          toggleOne(f._id);
                        }}
                      >
                        <input
                          type="checkbox"
                          checked={selectedIds.has(f._id)}
                          onChange={() => {}}
                          className="rounded border-slate-600 bg-slate-900 accent-cyan-500"
                        />
                      </td>
                      <td className="max-w-md px-3 py-2.5">
                        <div className="truncate font-medium text-slate-100" title={f.file}>
                          {basename(f.file)}
                        </div>
                        <div className="truncate text-[11px] font-mono text-slate-500">
                          {dirname(f.file)}
                        </div>
                      </td>
                      <td className="px-3 py-2.5 text-slate-300 whitespace-nowrap">
                        {libMap.get(f.DB) || f.DB}
                      </td>
                      <td className="px-3 py-2.5 whitespace-nowrap">
                        <div className="flex items-center gap-1">
                          {f.video_codec_name && <Badge variant="neutral">{f.video_codec_name}</Badge>}
                          {f.video_resolution && <Badge variant="cyan">{f.video_resolution}</Badge>}
                          {f.container && <Badge variant="neutral">.{f.container}</Badge>}
                        </div>
                      </td>
                      <td className="px-3 py-2.5 font-mono text-slate-300 tabular-nums whitespace-nowrap">
                        {formatMB(f.file_size)}
                      </td>
                      <td className="px-3 py-2.5 whitespace-nowrap">
                        <Badge variant={tcVariant}>{tc}</Badge>
                      </td>
                      <td className="px-3 py-2.5 whitespace-nowrap">
                        <Badge variant={hcVariant}>{hc}</Badge>
                      </td>
                      <td
                        className="px-3 py-2.5 text-right whitespace-nowrap"
                        onClick={(e) => e.stopPropagation()}
                      >
                        <Button size="xs" variant="ghost" onClick={() => setInspectFile(f)}>
                          <Info className="h-3.5 w-3.5" /> Details
                        </Button>
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}

        {/* Pagination */}
        {totalCount > pageSize && (
          <div className="flex items-center justify-between border-t border-slate-800 px-4 py-2.5 text-xs text-slate-400">
            <span className="font-mono tabular-nums">
              Showing {page * pageSize + 1}–{Math.min((page + 1) * pageSize, totalCount)} of{' '}
              {totalCount}
            </span>
            <div className="flex items-center gap-1.5">
              <Button
                size="xs"
                variant="secondary"
                disabled={page === 0}
                onClick={() => setPage((p) => Math.max(0, p - 1))}
              >
                <ChevronLeft className="h-3.5 w-3.5" /> Prev
              </Button>
              <Button
                size="xs"
                variant="secondary"
                disabled={(page + 1) * pageSize >= totalCount}
                onClick={() => setPage((p) => p + 1)}
              >
                Next <ChevronRight className="h-3.5 w-3.5" />
              </Button>
            </div>
          </div>
        )}
      </Panel>

      {/* File Inspector Slide-over */}
      {inspectFile && (
        <FileInspectorDrawer
          file={inspectFile}
          libraryName={libMap.get(inspectFile.DB) || inspectFile.DB}
          onClose={() => setInspectFile(null)}
          onOpenJobReport={onOpenJobReport}
          onMutated={() => {
            qc.invalidateQueries({ queryKey: ['files-all-crud'] });
            qc.invalidateQueries({ queryKey: ['files-table'] });
            qc.invalidateQueries({ queryKey: ['statistics'] });
          }}
        />
      )}
    </div>
  );
}

function FileInspectorDrawer({
  file,
  libraryName,
  onClose,
  onOpenJobReport,
  onMutated,
}: {
  file: MediaFileDoc;
  libraryName: string;
  onClose: () => void;
  onOpenJobReport: (t: ActiveJobReportTarget) => void;
  onMutated: () => void;
}) {
  const { notify } = useToast();

  const { data: reports } = useQuery({
    queryKey: ['footprint-reports', file.footprintId],
    queryFn: () => tdarrApi.listFootprintReports(file.footprintId!),
    enabled: !!file.footprintId,
  });

  const streams = file.ffProbeData?.streams || [];

  const runAction = async (label: string, fn: () => Promise<unknown>) => {
    try {
      await fn();
      notify('success', label);
      onMutated();
    } catch (e) {
      notify('error', `${label} failed`, String(e));
    }
  };

  return (
    <div className="fixed inset-0 z-40 flex justify-end bg-black/65 backdrop-blur-[2px]">
      <div className="flex h-full w-full max-w-2xl flex-col border-l border-slate-800 bg-[#0a0d14] shadow-2xl">
        <div className="flex items-start justify-between gap-3 border-b border-slate-800 px-4 py-3.5">
          <div className="min-w-0">
            <h3 className="truncate text-sm font-semibold text-slate-100">{basename(file.file)}</h3>
            <p className="mt-0.5 break-all text-[11px] font-mono text-slate-400">{file.file}</p>
          </div>
          <button
            onClick={onClose}
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-800 hover:text-slate-100 cursor-pointer"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex-1 overflow-y-auto p-4 space-y-4">
          {/* Quick Actions */}
          <div className="flex flex-wrap gap-1.5">
            <Button
              size="xs"
              variant="primary"
              onClick={() =>
                runAction('Requeued for transcode', () =>
                  tdarrApi.bulkUpdateFiles([file._id], { TranscodeDecisionMaker: 'Queued' }),
                )
              }
            >
              <RotateCcw className="h-3.5 w-3.5" /> Requeue Transcode
            </Button>
            <Button
              size="xs"
              variant="secondary"
              onClick={() =>
                runAction('Requeued for health check', () =>
                  tdarrApi.bulkUpdateFiles([file._id], { HealthCheck: 'Queued' }),
                )
              }
            >
              <HeartPulse className="h-3.5 w-3.5 text-emerald-400" /> Requeue Health
            </Button>
            <Button
              size="xs"
              variant="secondary"
              onClick={() => runAction('File rescan triggered', () => tdarrApi.rescanFile(file))}
            >
              <RefreshCw className="h-3.5 w-3.5" /> Rescan Media Info
            </Button>
            <Button
              size="xs"
              variant="secondary"
              onClick={() =>
                runAction('Sample clip creation started', () => tdarrApi.createSample(file.file))
              }
            >
              <Scissors className="h-3.5 w-3.5" /> Create 30s Sample
            </Button>
            <Button
              size="xs"
              variant="danger"
              onClick={() => {
                if (confirm('Remove this file from Tdarr DB? (Disk file is untouched)')) {
                  runAction('Removed from Tdarr DB', () => tdarrApi.deleteFileFromDb(file)).then(
                    onClose,
                  );
                }
              }}
            >
              <Trash2 className="h-3.5 w-3.5" /> Remove DB
            </Button>
          </div>

          {/* Summary Grid */}
          <div className="grid grid-cols-2 sm:grid-cols-3 gap-2.5 text-xs">
            {[
              ['Library', libraryName],
              ['Footprint ID', file.footprintId || '—'],
              ['Size', formatMB(file.file_size)],
              ['Video', `${file.video_codec_name || '—'} · ${file.video_resolution || '—'}`],
              ['Audio', file.audio_codec_name || '—'],
              ['Container', file.container || '—'],
              ['Transcode Status', file.TranscodeDecisionMaker || '—'],
              ['Health Status', file.HealthCheck || '—'],
              ['Closed Captions', file.hasClosedCaptions ? 'Yes' : 'No'],
            ].map(([k, v]) => (
              <div key={k} className="rounded-lg border border-slate-800/80 bg-[#0d1119] p-2.5">
                <div className="text-[10px] uppercase tracking-wider text-slate-500">{k}</div>
                <div className="mt-0.5 truncate font-mono text-slate-200">{v}</div>
              </div>
            ))}
          </div>

          {/* Streams from ffProbeData */}
          {streams.length > 0 && (
            <div>
              <h4 className="mb-2 text-xs font-semibold uppercase tracking-wider text-slate-400">
                Media Streams ({streams.length})
              </h4>
              <div className="space-y-1.5">
                {streams.map((s, idx) => {
                  const type = String(s.codec_type || 'stream');
                  const codec = String(s.codec_name || '?');
                  const tags = (s.tags || {}) as Record<string, string>;
                  const lang = tags.language || '';
                  const title = tags.title || '';
                  const extra =
                    type === 'video'
                      ? `${s.width || '?'}×${s.height || '?'} · ${s.pix_fmt || ''}`
                      : type === 'audio'
                        ? `${s.channels || '?'}ch · ${s.channel_layout || ''}`
                        : '';
                  return (
                    <div
                      key={idx}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800/80 bg-[#0d1119] px-3 py-2 text-xs"
                    >
                      <div className="flex items-center gap-2 min-w-0">
                        <span className="font-mono text-[11px] text-slate-500">#{idx}</span>
                        <Badge
                          variant={
                            type === 'video'
                              ? 'cyan'
                              : type === 'audio'
                                ? 'violet'
                                : type === 'subtitle'
                                  ? 'amber'
                                  : 'neutral'
                          }
                        >
                          {type}
                        </Badge>
                        <span className="font-mono font-medium text-slate-200">{codec}</span>
                        {lang && <Badge variant="neutral">{lang}</Badge>}
                        {title && <span className="truncate text-slate-400">{title}</span>}
                      </div>
                      {extra && <span className="font-mono text-[11px] text-slate-400">{extra}</span>}
                    </div>
                  );
                })}
              </div>
            </div>
          )}

          {/* Job Reports for this File */}
          <div>
            <h4 className="mb-2 text-xs font-semibold uppercase tracking-wider text-slate-400">
              Job Reports ({reports?.length ?? 0})
            </h4>
            {!reports?.length ? (
              <div className="rounded-lg border border-slate-800/70 bg-[#0d1119] p-3 text-xs text-slate-500">
                No job reports recorded for this file yet.
              </div>
            ) : (
              <div className="space-y-1.5">
                {reports.map((filename) => {
                  const parsed = parseJobReportFilename(filename);
                  return (
                    <div
                      key={filename}
                      className="flex items-center justify-between gap-2 rounded-lg border border-slate-800/80 bg-[#0d1119] px-3 py-2 text-xs"
                    >
                      <div className="min-w-0">
                        <div className="flex items-center gap-2">
                          <Badge variant="cyan">{parsed.jobType}</Badge>
                          <span className="font-mono text-slate-200">job:{parsed.jobId}</span>
                          {parsed.version && (
                            <span className="font-mono text-[11px] text-slate-500">
                              v{parsed.version}
                            </span>
                          )}
                        </div>
                        {parsed.timestampMs && (
                          <div className="mt-0.5 text-[11px] text-slate-500">
                            {formatRelativeTime(parsed.timestampMs)}
                          </div>
                        )}
                      </div>
                      <Button
                        size="xs"
                        variant="secondary"
                        onClick={() =>
                          onOpenJobReport({
                            footprintId: parsed.footprintId,
                            jobId: parsed.jobId,
                            jobFileId: filename,
                            title: basename(file.file),
                          })
                        }
                      >
                        <Terminal className="h-3.5 w-3.5 text-cyan-400" /> View Report
                      </Button>
                    </div>
                  );
                })}
              </div>
            )}
          </div>

          {/* Processing History */}
          {file.history && (
            <div>
              <h4 className="mb-2 text-xs font-semibold uppercase tracking-wider text-slate-400">
                History Log
              </h4>
              <pre className="max-h-56 overflow-auto rounded-lg border border-slate-800 bg-[#06080d] p-3 font-mono text-[11px] text-slate-300 whitespace-pre-wrap">
                {file.history}
              </pre>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
