import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  CheckCircle2,
  FileVideo,
  PauseCircle,
  RefreshCw,
  RotateCcw,
  Search,
  ShieldCheck,
  SkipForward,
  Trash2,
  X,
  XCircle,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type { Job, MediaFile } from '../types/helm';
import { Badge, Button, EmptyState, Input, Panel, Select } from '../components/ui';
import { QualityMetricBadges, QualityMetricsCard } from '../components/QualityMetricsCard';
import { TrackInventoryPanel } from '../components/TrackInventoryPanel';
import { useToast } from '../components/Toast';
import { formatBytes, formatUptime } from '../lib/format';

const STATUS_TABS = [
  { id: 'all', label: 'All' },
  { id: 'staged', label: 'Staged' },
  { id: 'queued', label: 'Queued' },
  { id: 'processing', label: 'Processing' },
  { id: 'completed', label: 'Completed' },
  { id: 'skipped', label: 'Skipped' },
  { id: 'error', label: 'Errors' },
  { id: 'hold', label: 'Hold' },
];

export function FilesPage({ onOpenJobLog }: { onOpenJobLog: (job: Job) => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const [status, setStatus] = useState('all');
  const [healthStatus, setHealthStatus] = useState('all');
  const [libraryId, setLibraryId] = useState('');
  const [search, setSearch] = useState('');
  const [page, setPage] = useState(0);
  const [selectedIds, setSelectedIds] = useState<string[]>([]);
  const [inspectFile, setInspectFile] = useState<MediaFile | null>(null);
  const [showRawProbe, setShowRawProbe] = useState(false);

  const limit = 50;

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: filesPage, isFetching } = useQuery({
    queryKey: ['files', { status, healthStatus, libraryId, search, page }],
    queryFn: () =>
      helmApi.listFiles({
        status,
        healthStatus,
        libraryId: libraryId || undefined,
        search: search || undefined,
        limit,
        offset: page * limit,
      }),
    refetchInterval: 6000,
  });

  const { data: fileJobs = [] } = useQuery({
    queryKey: ['jobs', 'file', inspectFile?.id],
    queryFn: () => helmApi.listJobs({ fileId: inspectFile!.id, limit: 20 }),
    enabled: Boolean(inspectFile?.id),
  });

  const items = filesPage?.items ?? [];
  const total = filesPage?.total ?? 0;

  const toggleSelect = (id: string) => {
    setSelectedIds((prev) =>
      prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id],
    );
  };

  const visibleIds = items.map((f) => f.id);
  const allVisibleSelected =
    visibleIds.length > 0 && visibleIds.every((id) => selectedIds.includes(id));

  const toggleAll = () => {
    if (allVisibleSelected) {
      const vis = new Set(visibleIds);
      setSelectedIds((prev) => prev.filter((id) => !vis.has(id)));
    } else {
      setSelectedIds((prev) => Array.from(new Set([...prev, ...visibleIds])));
    }
  };

  const runBulk = async (action: string) => {
    if (selectedIds.length === 0) return;
    try {
      const res = await helmApi.bulkFiles(selectedIds, action);
      const skippedNote =
        res.skippedActive && res.skippedActive > 0
          ? ` (${res.skippedActive} active skipped)`
          : '';
      notify(
        'success',
        `Bulk action "${action}" applied`,
        `${res.affected} files updated${skippedNote}`,
      );
      setSelectedIds([]);
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Bulk action failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleVerdict = async (file: MediaFile, approve: boolean) => {
    try {
      const updated = await helmApi.stagingVerdict(file.id, approve);
      notify(
        approve ? 'success' : 'info',
        approve ? 'Approved & replaced file' : 'Rejected staged output',
        file.fileName,
      );
      if (inspectFile?.id === file.id) setInspectFile(updated);
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Verdict failed', e instanceof Error ? e.message : undefined);
    }
  };

  const statusBadge = (st: string) => {
    switch (st) {
      case 'completed':
        return <Badge variant="emerald">completed</Badge>;
      case 'staged':
        return <Badge variant="amber">staged</Badge>;
      case 'processing':
        return <Badge variant="cyan">processing</Badge>;
      case 'error':
        return <Badge variant="rose">error</Badge>;
      case 'hold':
        return <Badge variant="violet">hold</Badge>;
      default:
        return <Badge variant="neutral">{st}</Badge>;
    }
  };

  return (
    <div className="space-y-4">
      {/* Status Tabs */}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex flex-wrap items-center gap-1 rounded-xl border border-slate-800/90 bg-[#0d1119] p-1">
          {STATUS_TABS.map((t) => (
            <button
              key={t.id}
              onClick={() => {
                setStatus(t.id);
                setPage(0);
              }}
              className={`rounded-lg px-2.5 py-1 text-xs font-medium transition-colors cursor-pointer ${
                status === t.id
                  ? 'bg-cyan-500/20 text-cyan-200 border border-cyan-500/35'
                  : 'text-slate-400 hover:text-slate-200 border border-transparent'
              }`}
            >
              {t.label}
            </button>
          ))}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <Select
            className="!w-40"
            value={libraryId}
            onChange={(e) => {
              setLibraryId(e.target.value);
              setPage(0);
            }}
          >
            <option value="">All Libraries</option>
            {libraries.map((l) => (
              <option key={l.id} value={l.id}>
                {l.name}
              </option>
            ))}
          </Select>

          <Select
            className="!w-36"
            value={healthStatus}
            onChange={(e) => {
              setHealthStatus(e.target.value);
              setPage(0);
            }}
          >
            <option value="all">Health: Any</option>
            <option value="healthy">Healthy</option>
            <option value="queued">Health Queued</option>
            <option value="corrupted">Corrupted</option>
            <option value="error">Health Error</option>
          </Select>

          <div className="relative w-56">
            <Search className="h-3.5 w-3.5 text-slate-500 absolute left-2.5 top-2" />
            <Input
              className="!pl-8"
              placeholder="Search filename or codec…"
              value={search}
              onChange={(e) => {
                setSearch(e.target.value);
                setPage(0);
              }}
            />
          </div>
        </div>
      </div>

      {/* Bulk action bar */}
      {selectedIds.length > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-cyan-500/35 bg-cyan-500/10 px-4 py-2">
          <span className="text-xs font-medium text-cyan-200">
            {selectedIds.length} selected
          </span>
          <div className="flex flex-wrap items-center gap-1.5">
            <Button variant="secondary" size="xs" onClick={() => runBulk('requeue')}>
              <RotateCcw className="h-3.5 w-3.5" /> Requeue
            </Button>
            <Button variant="secondary" size="xs" onClick={() => runBulk('health_check')}>
              <ShieldCheck className="h-3.5 w-3.5" /> Health Check
            </Button>
            <Button variant="secondary" size="xs" onClick={() => runBulk('hold')}>
              <PauseCircle className="h-3.5 w-3.5" /> Hold
            </Button>
            <Button variant="secondary" size="xs" onClick={() => runBulk('skip')}>
              <SkipForward className="h-3.5 w-3.5" /> Skip
            </Button>
            <Button variant="danger" size="xs" onClick={() => runBulk('delete')}>
              <Trash2 className="h-3.5 w-3.5" /> Remove DB
            </Button>
          </div>
        </div>
      )}

      {/* Table */}
      <Panel className="overflow-hidden">
        {items.length === 0 ? (
          <EmptyState
            icon={<FileVideo className="h-5 w-5" />}
            title={isFetching ? 'Loading files…' : 'No matching files'}
            description="Adjust your filters or scan a library to populate the index."
          />
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-left text-xs">
              <thead className="border-b border-slate-800 bg-[#090d14] text-[11px] uppercase tracking-wider text-slate-400">
                <tr>
                  <th className="px-3 py-2.5 w-8">
                    <input
                      type="checkbox"
                      checked={allVisibleSelected}
                      onChange={toggleAll}
                      className="accent-cyan-500"
                    />
                  </th>
                  <th className="px-3 py-2.5">File</th>
                  <th className="px-3 py-2.5">Video</th>
                  <th className="px-3 py-2.5">Audio</th>
                  <th className="px-3 py-2.5">Size</th>
                  <th className="px-3 py-2.5">Status</th>
                  <th className="px-3 py-2.5">Health</th>
                  <th className="px-3 py-2.5 text-right">Actions</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-slate-800/60">
                {items.map((f) => (
                  <tr
                    key={f.id}
                    className="hover:bg-slate-800/35 transition-colors"
                  >
                    <td className="px-3 py-2">
                      <input
                        type="checkbox"
                        checked={selectedIds.includes(f.id)}
                        onChange={() => toggleSelect(f.id)}
                        className="accent-cyan-500"
                      />
                    </td>
                    <td className="px-3 py-2 max-w-sm">
                      <button
                        onClick={() => {
                          setInspectFile(f);
                          setShowRawProbe(false);
                        }}
                        className="text-left group cursor-pointer"
                      >
                        <div className="font-medium text-slate-100 group-hover:text-cyan-300 truncate max-w-xs sm:max-w-sm">
                          {f.fileName}
                        </div>
                        <div className="text-[11px] text-slate-500 font-mono truncate max-w-xs sm:max-w-sm">
                          {f.relativePath}
                        </div>
                      </button>
                      {f.status === 'staged' && f.stagedQualityMetrics && (
                        <QualityMetricBadges metrics={f.stagedQualityMetrics} />
                      )}
                    </td>
                    <td className="px-3 py-2 font-mono text-[11px] text-slate-300 whitespace-nowrap">
                      {f.videoCodec ?? '—'}{' '}
                      {f.videoHeight ? `${f.videoHeight}p` : ''}
                      {f.hdrFormat ? ` · ${f.hdrFormat}` : ''}
                    </td>
                    <td className="px-3 py-2 font-mono text-[11px] text-slate-400">
                      {f.audioCodecs.slice(0, 2).join(', ') || '—'}
                    </td>
                    <td className="px-3 py-2 font-mono text-[11px] text-slate-200 whitespace-nowrap tabular-nums">
                      {formatBytes(f.sizeBytes)}
                      {f.stagedSizeBytes != null && (
                        <div className="text-amber-300">→ {formatBytes(f.stagedSizeBytes)}</div>
                      )}
                    </td>
                    <td className="px-3 py-2 whitespace-nowrap">{statusBadge(f.status)}</td>
                    <td className="px-3 py-2 whitespace-nowrap">
                      <Badge
                        variant={
                          f.healthStatus === 'healthy'
                            ? 'emerald'
                            : f.healthStatus === 'corrupted' || f.healthStatus === 'error'
                              ? 'rose'
                              : 'neutral'
                        }
                      >
                        {f.healthStatus}
                      </Badge>
                    </td>
                    <td className="px-3 py-2 text-right whitespace-nowrap">
                      <div className="inline-flex items-center gap-1">
                        {f.status === 'staged' ? (
                          <>
                            <Button
                              variant="emerald"
                              size="xs"
                              onClick={() => handleVerdict(f, true)}
                            >
                              <CheckCircle2 className="h-3.5 w-3.5" />
                            </Button>
                            <Button
                              variant="danger"
                              size="xs"
                              onClick={() => handleVerdict(f, false)}
                            >
                              <XCircle className="h-3.5 w-3.5" />
                            </Button>
                          </>
                        ) : (
                          <Button
                            variant="ghost"
                            size="xs"
                            title="Requeue transcode"
                            onClick={async () => {
                              await helmApi.requeueFile(f.id);
                              notify('info', 'Requeued for transcode', f.fileName);
                              qc.invalidateQueries({ queryKey: ['files'] });
                            }}
                          >
                            <RotateCcw className="h-3.5 w-3.5" />
                          </Button>
                        )}
                      </div>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}

        {/* Pagination */}
        <div className="flex items-center justify-between border-t border-slate-800/80 px-4 py-2.5 text-xs text-slate-400">
          <span>
            Showing {items.length === 0 ? 0 : page * limit + 1}–{page * limit + items.length} of{' '}
            {total}
          </span>
          <div className="flex items-center gap-2">
            <Button
              variant="secondary"
              size="xs"
              disabled={page === 0}
              onClick={() => setPage((p) => Math.max(0, p - 1))}
            >
              Prev
            </Button>
            <Button
              variant="secondary"
              size="xs"
              disabled={(page + 1) * limit >= total}
              onClick={() => setPage((p) => p + 1)}
            >
              Next
            </Button>
          </div>
        </div>
      </Panel>

      {/* File Inspector Slide-Over */}
      {inspectFile && (
        <div className="fixed inset-0 z-50 flex justify-end bg-black/65 backdrop-blur-xs">
          <div className="w-full max-w-2xl bg-[#0b0f17] border-l border-slate-800 flex flex-col h-full shadow-2xl">
            <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
              <div className="min-w-0">
                <h3 className="text-sm font-semibold text-slate-100 truncate">
                  {inspectFile.fileName}
                </h3>
                <p className="text-[11px] font-mono text-slate-400 truncate mt-0.5">
                  {inspectFile.absPath}
                </p>
              </div>
              <button
                onClick={() => setInspectFile(null)}
                className="p-1.5 text-slate-400 hover:text-slate-100 cursor-pointer"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div className="flex-1 overflow-y-auto p-4 space-y-4">
              <div className="flex flex-wrap items-center gap-2">
                {statusBadge(inspectFile.status)}
                <Badge variant="neutral">health: {inspectFile.healthStatus}</Badge>
                <Button
                  variant="secondary"
                  size="xs"
                  onClick={async () => {
                    const updated = await helmApi.rescanFile(inspectFile.id);
                    setInspectFile(updated);
                    notify('success', 'Rescanned with ffprobe');
                    qc.invalidateQueries({ queryKey: ['files'] });
                  }}
                >
                  <RefreshCw className="h-3.5 w-3.5" /> Rescan Probe
                </Button>
                <Button
                  variant="secondary"
                  size="xs"
                  onClick={async () => {
                    const updated = await helmApi.requeueFile(inspectFile.id);
                    setInspectFile(updated);
                    notify('info', 'Queued for transcode');
                    qc.invalidateQueries({ queryKey: ['files'] });
                  }}
                >
                  <RotateCcw className="h-3.5 w-3.5" /> Requeue
                </Button>
                <Button
                  variant="secondary"
                  size="xs"
                  onClick={async () => {
                    const updated = await helmApi.queueHealthCheck(inspectFile.id);
                    setInspectFile(updated);
                    notify('info', 'Queued for health check');
                    qc.invalidateQueries({ queryKey: ['files'] });
                  }}
                >
                  <ShieldCheck className="h-3.5 w-3.5" /> Health Check
                </Button>
              </div>

              {inspectFile.status === 'staged' && (
                <div className="rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 flex items-center justify-between gap-3">
                  <div className="text-xs text-amber-200">
                    Staged output ready: <strong>{formatBytes(inspectFile.stagedSizeBytes)}</strong>{' '}
                    (original {formatBytes(inspectFile.sizeBytes)})
                  </div>
                  <div className="flex items-center gap-2">
                    <Button variant="emerald" size="xs" onClick={() => handleVerdict(inspectFile, true)}>
                      Approve & Replace
                    </Button>
                    <Button variant="danger" size="xs" onClick={() => handleVerdict(inspectFile, false)}>
                      Reject
                    </Button>
                  </div>
                </div>
              )}

              {inspectFile.stagedQualityMetrics && (
                <QualityMetricsCard
                  metrics={inspectFile.stagedQualityMetrics}
                  title="Staged Output Quality Metrics"
                />
              )}

              {inspectFile.lastError && (
                <div className="rounded-xl border border-rose-500/35 bg-rose-500/10 p-3 text-xs font-mono text-rose-200 break-words">
                  {inspectFile.lastError}
                </div>
              )}

              <div className="grid grid-cols-2 sm:grid-cols-3 gap-2.5 text-xs">
                <div className="rounded-lg border border-slate-800 bg-[#090d14] p-2.5">
                  <div className="text-[11px] text-slate-400">Video</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {inspectFile.videoCodec ?? '—'}{' '}
                    {inspectFile.videoWidth && inspectFile.videoHeight
                      ? `${inspectFile.videoWidth}×${inspectFile.videoHeight}`
                      : ''}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-[#090d14] p-2.5">
                  <div className="text-[11px] text-slate-400">Bit Depth / HDR</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {inspectFile.videoBitDepth ? `${inspectFile.videoBitDepth}-bit` : '—'}
                    {inspectFile.hdrFormat ? ` · ${inspectFile.hdrFormat}` : ''}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-[#090d14] p-2.5">
                  <div className="text-[11px] text-slate-400">Duration</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {inspectFile.durationSecs ? formatUptime(inspectFile.durationSecs) : '—'}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-[#090d14] p-2.5">
                  <div className="text-[11px] text-slate-400">Current Size</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {formatBytes(inspectFile.sizeBytes)}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-[#090d14] p-2.5">
                  <div className="text-[11px] text-slate-400">Audio Codecs</div>
                  <div className="font-mono text-slate-100 mt-0.5 truncate">
                    {inspectFile.audioCodecs.join(', ') || '—'}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-[#090d14] p-2.5">
                  <div className="text-[11px] text-slate-400">Subtitles</div>
                  <div className="font-mono text-slate-100 mt-0.5 truncate">
                    {inspectFile.subtitleCodecs.join(', ') || 'none'}
                  </div>
                </div>
              </div>

              <TrackInventoryPanel probeJson={inspectFile.probeJson} />

              {/* Job History for file */}
              <div className="space-y-2">
                <div className="text-xs font-semibold text-slate-200">Job History</div>
                {fileJobs.length === 0 ? (
                  <div className="text-xs text-slate-500">No jobs have run on this file yet.</div>
                ) : (
                  <div className="space-y-1.5">
                    {fileJobs.map((j) => (
                      <button
                        key={j.id}
                        onClick={() => onOpenJobLog(j)}
                        className="w-full flex items-center justify-between rounded-lg border border-slate-800 bg-[#090d14] px-3 py-2 text-left text-xs hover:border-cyan-500/40 cursor-pointer"
                      >
                        <div>
                          <span className="font-mono text-cyan-300">{j.engine}</span>
                          <span className="text-slate-400"> · {j.jobType}</span>
                        </div>
                        <Badge
                          variant={
                            j.status === 'completed'
                              ? 'emerald'
                              : j.status === 'staged'
                                ? 'amber'
                                : 'rose'
                          }
                        >
                          {j.status}
                        </Badge>
                      </button>
                    ))}
                  </div>
                )}
              </div>

              {/* Raw ffprobe JSON */}
              {inspectFile.probeJson && (
                <div className="space-y-2">
                  <Button
                    variant="ghost"
                    size="xs"
                    onClick={() => setShowRawProbe((s) => !s)}
                  >
                    {showRawProbe ? 'Hide' : 'Show'} Raw ffprobe JSON
                  </Button>
                  {showRawProbe && (
                    <pre className="rounded-lg border border-slate-800 bg-[#070a0f] p-3 text-[11px] font-mono text-slate-300 overflow-x-auto max-h-96">
                      {JSON.stringify(inspectFile.probeJson, null, 2)}
                    </pre>
                  )}
                </div>
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
