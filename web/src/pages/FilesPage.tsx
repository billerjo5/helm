import { FailureAdvice } from '../components/FailureAdvice';
import { QUEUE_ORDER_LABELS } from '../types/helm';
import { SourceProbe } from '../components/SourceProbe';
import { FileLocation } from '../components/FileLocation';
import { CacheBrowser } from '../components/CacheBrowser';
import { sizeComparison } from '../lib/staging';
import { StagingActivity, StagingCapacity, useStagingReview, type ReviewFile } from '../components/StagingReview';
import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  ArrowDown,
  ArrowUp,
  Columns3,
  FileVideo,
  Filter,
  ListOrdered,
  PauseCircle,
  RefreshCw,
  RotateCcw,
  Search,
  ShieldAlert,
  ShieldCheck,
  SkipForward,
  Trash2,
  Undo2,
  X,
} from 'lucide-react';
import { FilteredActions } from '../components/FilteredActions';
import { helmApi, type FileFilters } from '../api/helm';
import type { Job, Library, MediaFile, QueueOrder } from '../types/helm';
import { Badge, Button, EmptyState, Input, Panel, Select } from '../components/ui';
import { QualityMetricBadges, QualityMetricsCard } from '../components/QualityMetricsCard';
import { FileSamplePanel } from '../components/FileSamplePanel';
import { TrackInventoryPanel } from '../components/TrackInventoryPanel';
import { useToast } from '../components/Toast';
import { formatBytes, formatRelativeTime, formatUptime } from '../lib/format';

type FileColumnKey =
  | 'library'
  | 'video'
  | 'audio'
  | 'size'
  | 'bitrate'
  | 'priority'
  | 'status'
  | 'health'
  | 'updated';

const FILE_COLUMNS_STORAGE_KEY = 'helm.files.columns.v1';

const FILE_COLUMN_OPTIONS: { key: FileColumnKey; label: string; defaultVisible: boolean }[] = [
  { key: 'library', label: 'Library', defaultVisible: false },
  { key: 'video', label: 'Video', defaultVisible: true },
  { key: 'audio', label: 'Audio', defaultVisible: true },
  { key: 'size', label: 'Size', defaultVisible: true },
  { key: 'bitrate', label: 'Bitrate', defaultVisible: false },
  { key: 'priority', label: 'Priority', defaultVisible: false },
  { key: 'status', label: 'Status', defaultVisible: true },
  { key: 'health', label: 'Health', defaultVisible: true },
  { key: 'updated', label: 'Updated', defaultVisible: false },
];

const DEFAULT_VISIBLE_COLUMNS: Record<FileColumnKey, boolean> = Object.fromEntries(
  FILE_COLUMN_OPTIONS.map((c) => [c.key, c.defaultVisible]),
) as Record<FileColumnKey, boolean>;

function loadVisibleColumns(): Record<FileColumnKey, boolean> {
  try {
    const raw = window.localStorage.getItem(FILE_COLUMNS_STORAGE_KEY);
    if (!raw) return { ...DEFAULT_VISIBLE_COLUMNS };
    const parsed = JSON.parse(raw) as Partial<Record<FileColumnKey, boolean>>;
    return { ...DEFAULT_VISIBLE_COLUMNS, ...parsed };
  } catch {
    return { ...DEFAULT_VISIBLE_COLUMNS };
  }
}

function selectionOf({ id, absPath, status, stagedAt }: MediaFile): ReviewFile {
  return { id, absPath, status, stagedAt };
}

function intakeReason(file: MediaFile) {
  const wait = file.intake;
  if (!wait) return '';
  const reason = wait.retry ? 'Source check failed' : wait.hardlinks ? `Skipped · ${wait.hardlinks} hardlinks` : 'Waiting for stable media';
  return wait.checkAtMs > Date.now()
    ? `${reason} · next check ${new Date(wait.checkAtMs).toLocaleString()}`
    : `${reason} · check pending`;
}

const STATUS_TABS = [
  { id: 'all', label: 'All' },
  { id: 'staged', label: 'Staged' },
  { id: 'quarantined', label: 'Quarantined' },
  { id: 'intake', label: 'Intake' },
  { id: 'queued', label: 'Queued' },
  { id: 'processing', label: 'Processing' },
  { id: 'completed', label: 'Completed' },
  { id: 'skipped', label: 'Skipped' },
  { id: 'error', label: 'Errors' },
  { id: 'transcode_issues', label: 'Failed & cancelled transcodes' },
  { id: 'health_issues', label: 'Health issues & cancellations' },
  { id: 'finished', label: 'Completed & skipped' },
  { id: 'hold', label: 'Hold' },
];

function formatStagedExpiry(file: MediaFile, lib?: Library): string | null {
  if (file.status !== 'staged' || !lib || !lib.stagingAutoExpireHours) return null;
  const baseTs = Date.parse(file.stagedAt ?? file.updatedAt);
  if (!Number.isFinite(baseTs)) return null;
  const actionLabel = lib.stagingExpireAction === 'approve' ? 'Auto-Approve' : 'Auto-Reject';
  const remainingMs = baseTs + lib.stagingAutoExpireHours * 3_600_000 - Date.now();
  if (remainingMs <= 0) return `${actionLabel} due`;
  const totalMins = Math.ceil(remainingMs / 60_000);
  const days = Math.floor(totalMins / (60 * 24));
  const hours = Math.floor((totalMins % (60 * 24)) / 60);
  const mins = totalMins % 60;
  const span =
    days > 0 ? `${days}d ${hours}h` : hours > 0 ? `${hours}h ${mins}m` : `${mins}m`;
  return `${actionLabel} in ${span}`;
}

const SORT_PRESETS = [
  { id: 'queue_order:asc', label: 'Dispatch Order (Queue)', sortBy: 'queue_order', sortDir: 'asc' as const },
  { id: 'updated_at:desc', label: 'Recently Updated', sortBy: 'updated_at', sortDir: 'desc' as const },
  { id: 'size_bytes:desc', label: 'Largest First', sortBy: 'size_bytes', sortDir: 'desc' as const },
  { id: 'size_bytes:asc', label: 'Smallest First', sortBy: 'size_bytes', sortDir: 'asc' as const },
  { id: 'bitrate_bps:desc', label: 'Highest Bitrate', sortBy: 'bitrate_bps', sortDir: 'desc' as const },
  { id: 'video_height:desc', label: 'Resolution (High → Low)', sortBy: 'video_height', sortDir: 'desc' as const },
  { id: 'created_at:desc', label: 'Newest Added', sortBy: 'created_at', sortDir: 'desc' as const },
  { id: 'created_at:asc', label: 'Oldest Added', sortBy: 'created_at', sortDir: 'asc' as const },
  { id: 'relative_path:asc', label: 'Path A → Z', sortBy: 'relative_path', sortDir: 'asc' as const },
  { id: 'relative_path:desc', label: 'Path Z → A', sortBy: 'relative_path', sortDir: 'desc' as const },
  { id: 'mtime_ms:desc', label: 'Recently Modified', sortBy: 'mtime_ms', sortDir: 'desc' as const },
];

type ResolutionPreset = 'all' | '4k' | '1080p' | '720p' | 'sd';

function resolutionBounds(preset: ResolutionPreset): { minHeight?: number; maxHeight?: number } {
  switch (preset) {
    case '4k':
      return { minHeight: 2160 };
    case '1080p':
      return { minHeight: 1080, maxHeight: 2159 };
    case '720p':
      return { minHeight: 720, maxHeight: 1079 };
    case 'sd':
      return { maxHeight: 719 };
    default:
      return {};
  }
}

export function FilesPage({ onOpenJobLog }: { onOpenJobLog: (job: Job) => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const [status, setStatus] = useState('all');
  const [healthStatus, setHealthStatus] = useState('all');
  const [libraryId, setLibraryId] = useState('');
  const [search, setSearch] = useState('');
  const [visibleCols, setVisibleCols] = useState<Record<FileColumnKey, boolean>>(loadVisibleColumns);
  const [showColumnMenu, setShowColumnMenu] = useState(false);

  const toggleColumn = (key: FileColumnKey) => {
    setVisibleCols((prev) => {
      const next = { ...prev, [key]: !prev[key] };
      try {
        window.localStorage.setItem(FILE_COLUMNS_STORAGE_KEY, JSON.stringify(next));
      } catch {
        // Ignore storage errors in private browsing
      }
      return next;
    });
  };

  const resetColumns = () => {
    const next = { ...DEFAULT_VISIBLE_COLUMNS };
    setVisibleCols(next);
    try {
      window.localStorage.setItem(FILE_COLUMNS_STORAGE_KEY, JSON.stringify(next));
    } catch {
      // Ignore storage errors
    }
  };
  const [sortPresetId, setSortPresetId] = useState('updated_at:desc');
  const [showFilters, setShowFilters] = useState(false);
  const [videoCodec, setVideoCodec] = useState('all');
  const [container, setContainer] = useState('all');
  const [hdr, setHdr] = useState('all');
  const [audioLanguage, setAudioLanguage] = useState('');
  const [channelPreset, setChannelPreset] = useState<'all' | 'stereo' | 'surround51' | 'surround71'>('all');
  const [closedCaptions, setClosedCaptions] = useState<'all' | 'yes' | 'no'>('all');
  const [resPreset, setResPreset] = useState<ResolutionPreset>('all');
  const [minSizeMbText, setMinSizeMbText] = useState('');
  const [maxSizeMbText, setMaxSizeMbText] = useState('');
  const [audioCodec, setAudioCodec] = useState('');
  const [bounds, setBounds] = useState<Record<string, string>>({});
  const [pathPrefix, setPathPrefix] = useState('');
  const [page, setPage] = useState(0);
  const [selected, setSelected] = useState<ReviewFile[]>([]);
  const selectedIds = selected.map(f => f.id);
  const stagedSelection = selected.filter(f => f.status === 'staged');
  const [selectedFile, setInspectFile] = useState<MediaFile | null>(null);
  const { data: currentFile } = useQuery({
    queryKey: ['files', 'inspect', selectedFile?.id],
    queryFn: () => helmApi.getFile(selectedFile!.id),
    enabled: Boolean(selectedFile),
    refetchInterval: 5000,
  });
  const inspectFile = currentFile ?? selectedFile;
  const [showRawProbe, setShowRawProbe] = useState(false);
  const [savingGlobalOrder, setSavingGlobalOrder] = useState(false);

  const review = useStagingReview(ids => {
    setSelected(prev => prev.filter(f => !ids.includes(f.id)));
    if (inspectFile && ids.includes(inspectFile.id)) setInspectFile(null);
  });

  const limit = 50;

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: settings } = useQuery({
    queryKey: ['system-settings'],
    queryFn: helmApi.settings,
  });

  const { data: authStatus } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
  });
  const isAdmin =
    !authStatus?.authEnabled || authStatus?.user?.role === 'admin' || !authStatus?.user;

  const globalQueueOrder =
    (typeof settings?.queue_order === 'string'
      ? (settings.queue_order as QueueOrder)
      : 'oldest_first') || 'oldest_first';

  const libraryMap = new Map(libraries.map((l) => [l.id, l]));

  const activeSort = SORT_PRESETS.find((s) => s.id === sortPresetId) ?? SORT_PRESETS[1];
  const { minHeight, maxHeight } = resolutionBounds(resPreset);
  const parsedMinMb = minSizeMbText.trim() ? Number(minSizeMbText) : undefined;
  const parsedMaxMb = maxSizeMbText.trim() ? Number(maxSizeMbText) : undefined;
  const minSizeMb =
    parsedMinMb !== undefined && Number.isFinite(parsedMinMb) && parsedMinMb >= 0
      ? parsedMinMb
      : undefined;
  const maxSizeMb =
    parsedMaxMb !== undefined && Number.isFinite(parsedMaxMb) && parsedMaxMb >= 0
      ? parsedMaxMb
      : undefined;
  const invalidBounds = Object.values(bounds).some(v => v !== '' && (!Number.isSafeInteger(Number(v)) || Number(v) < 0))
    || ['BitrateBps', 'DurationSecs'].some(k => bounds['min'+k] && bounds['max'+k] && Number(bounds['min'+k]) > Number(bounds['max'+k]));
  const invalidSizeRange =
    (minSizeMbText !== '' && minSizeMb === undefined) || (maxSizeMbText !== '' && maxSizeMb === undefined) ||
    (minSizeMb !== undefined && maxSizeMb !== undefined && minSizeMb > maxSizeMb);
  const invalidFilters = invalidBounds || invalidSizeRange;

  const minAudioChannels =
    channelPreset === 'surround71' ? 8 : channelPreset === 'surround51' ? 6 : undefined;
  const maxAudioChannels = channelPreset === 'stereo' ? 2 : undefined;
  const closedCaptionsBool =
    closedCaptions === 'yes' ? true : closedCaptions === 'no' ? false : undefined;

  const activeFilterCount = [
    audioCodec.trim(), ...Object.values(bounds),
    videoCodec !== 'all',
    container !== 'all',
    hdr !== 'all',
    audioLanguage.trim().length > 0,
    channelPreset !== 'all',
    closedCaptions !== 'all',
    resPreset !== 'all',
    minSizeMb !== undefined,
    maxSizeMb !== undefined,
    pathPrefix.trim().length > 0,
  ].filter(Boolean).length;

  const clearAdvancedFilters = () => {
    setAudioCodec('');
    setBounds({});
    setVideoCodec('all');
    setContainer('all');
    setHdr('all');
    setAudioLanguage('');
    setChannelPreset('all');
    setClosedCaptions('all');
    setResPreset('all');
    setMinSizeMbText('');
    setMaxSizeMbText('');
    setPathPrefix('');
    setPage(0);
  };

  const handleGlobalQueueOrderChange = async (nextOrder: QueueOrder) => {
    setSavingGlobalOrder(true);
    try {
      await helmApi.saveSettings({ queue_order: nextOrder });
      notify('success', 'Global queue order updated');
      qc.invalidateQueries({ queryKey: ['system-settings'] });
      qc.invalidateQueries({ queryKey: ['files'] });
    } catch (e) {
      notify('error', 'Failed to update queue order', e instanceof Error ? e.message : undefined);
    } finally {
      setSavingGlobalOrder(false);
    }
  };

  const filters: FileFilters = {
    audioCodec: audioCodec.trim() || undefined,
    minBitrateBps: bounds.minBitrateBps ? Number(bounds.minBitrateBps) : undefined,
    maxBitrateBps: bounds.maxBitrateBps ? Number(bounds.maxBitrateBps) : undefined,
    minDurationSecs: bounds.minDurationSecs ? Number(bounds.minDurationSecs) : undefined,
    maxDurationSecs: bounds.maxDurationSecs ? Number(bounds.maxDurationSecs) : undefined,
    status: status === 'quarantined' ? undefined : status,
    quarantined: status === 'quarantined' ? true : undefined,
    healthStatus,
    libraryId: libraryId || undefined,
    search: search || undefined,
    videoCodec: videoCodec !== 'all' ? videoCodec : undefined,
    container: container !== 'all' ? container : undefined,
    hdr: hdr !== 'all' ? hdr : undefined,
    audioLanguage: audioLanguage.trim() || undefined,
    minAudioChannels,
    maxAudioChannels,
    closedCaptions: closedCaptionsBool,
    minHeight,
    maxHeight,
    minSizeMb,
    maxSizeMb,
    pathPrefix: pathPrefix.trim() || undefined,
    sortBy: activeSort.sortBy,
    sortDir: activeSort.sortDir,
  };
  const { data: filesPage, isFetching } = useQuery({
    queryKey: ['files', filters, page],
    queryFn: () => helmApi.listFiles({...filters, limit, offset: page * limit}),
    enabled: !invalidFilters,
    refetchInterval: 6000,
  });

  const { data: fileJobs = [] } = useQuery({
    queryKey: ['jobs', 'file', inspectFile?.id],
    queryFn: () => helmApi.listJobs({ fileId: inspectFile!.id, limit: 20 }),
    enabled: Boolean(inspectFile?.id),
  });

  const items = invalidFilters ? [] : filesPage?.items ?? [];
  const total = invalidFilters ? 0 : filesPage?.total ?? 0;

  // A refreshed row can represent a different staged output under the same ID.
  // Require a fresh selection rather than silently switching the review target.
  useEffect(() => {
    if (!filesPage) return;
    setSelected(prev => prev.filter(f => {
      const row = filesPage.items.find(item => item.id === f.id);
      return !row || (row.status === f.status && row.stagedAt === f.stagedAt);
    }));
  }, [filesPage]);

  const toggleSelect = (file: MediaFile) => {
    setSelected(prev => prev.some(f => f.id === file.id)
      ? prev.filter(f => f.id !== file.id)
      : [...prev, selectionOf(file)]);
  };

  const visibleIds = new Set(items.map(f => f.id));
  const filterKey = JSON.stringify(filters);
  const currentFilter = useRef(filterKey);
  useEffect(() => {
    currentFilter.current = filterKey;
    setSelected([]);
  }, [filterKey]);
  const [loadingSelection, setLoadingSelection] = useState(false);
  const selectMatching = async () => {
    setLoadingSelection(true);
    try {
      const rows = await helmApi.stagedSelection(filters);
      if (currentFilter.current === filterKey) setSelected(rows);
    } catch (error) {
      notify('error', 'Could not load staged outputs', error instanceof Error ? error.message : undefined);
    } finally {
      setLoadingSelection(false);
    }
  };
  const allVisibleSelected = items.length > 0 && items.every(f => selectedIds.includes(f.id));

  const toggleAll = () => {
    setSelected(prev => allVisibleSelected
      ? prev.filter(f => !visibleIds.has(f.id))
      : [...prev, ...items.filter(f => !prev.some(p => p.id === f.id)).map(selectionOf)]);
  };

  const runBulk = async (action: string) => {
    if (selectedIds.length === 0) return;
    try {
      const res = await helmApi.bulkFiles(selectedIds, action);
      const skippedNote = [
        res.skippedActive ? ` · ${res.skippedActive} busy or quarantined` : '',
        res.skippedStaged ? ` · ${res.skippedStaged} awaiting review` : '',
      ].join('');
      notify(
        'success',
        `Bulk action "${action}" applied`,
        `${res.affected} files updated${skippedNote}`,
      );
      setSelected([]);
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Bulk action failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleQuarantine = async (file: MediaFile) => {
    try {
      const updated = await helmApi.quarantineFile(
        file.id,
        file.lastError || 'Manually quarantined from Files view',
      );
      notify('info', 'Moved file to Quarantine', file.fileName);
      if (inspectFile?.id === file.id) setInspectFile(updated);
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Quarantine failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleRestoreQuarantined = async (file: MediaFile) => {
    try {
      const updated = await helmApi.restoreQuarantinedFile(file.id);
      notify('success', 'Restored file from Quarantine (placed in Hold)', file.fileName);
      if (inspectFile?.id === file.id) setInspectFile(updated);
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Restore failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDeleteQuarantined = async (file: MediaFile) => {
    if (
      !window.confirm(
        `Permanently delete quarantined file "${file.fileName}" from disk?\n\nPath: ${file.quarantinedPath ?? file.absPath}\n\nThis cannot be undone.`,
      )
    ) {
      return;
    }
    try {
      await helmApi.deleteQuarantinedFile(file.id);
      notify('info', 'Permanently deleted quarantined file', file.fileName);
      if (inspectFile?.id === file.id) setInspectFile(null);
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Permanent delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const refreshIntake = async (file: MediaFile, release: boolean) => {
    try {
      const updated = release ? await helmApi.releaseIntake(file.id) : await helmApi.rescanFile(file.id);
      setInspectFile(updated);
      qc.setQueryData(['files', 'inspect', file.id], updated);
      notify('success', updated.intake ? 'Intake hold retained' : 'Media probe complete', updated.fileName);
    } catch (error) {
      notify('error', 'Intake check failed', error instanceof Error ? error.message : undefined);
    } finally {
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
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
        <div className="flex flex-wrap items-center gap-1 rounded-xl border border-slate-800/90 bg-panel p-1">
          {STATUS_TABS.map((t) => (
            <button
              key={t.id}
              onClick={() => {
                setStatus(t.id);
                setSelected([]);
                if (t.id === 'health_issues') setHealthStatus('all');
                if (t.id === 'queued') {
                  setSortPresetId('queue_order:asc');
                }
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
          <SourceProbe libraries={libraries} libraryId={libraryId} />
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

          <Select
            className="!w-44"
            value={sortPresetId}
            onChange={(e) => {
              setSortPresetId(e.target.value);
              setPage(0);
            }}
            title="Sort files"
          >
            {SORT_PRESETS.map((s) => (
              <option key={s.id} value={s.id}>
                Sort: {s.label}
              </option>
            ))}
          </Select>

          <Button
            variant={showFilters || activeFilterCount > 0 ? 'primary' : 'secondary'}
            size="xs"
            onClick={() => setShowFilters((v) => !v)}
          >
            <Filter className="h-3.5 w-3.5" />
            Filters{activeFilterCount > 0 ? ` (${activeFilterCount})` : ''}
          </Button>

          <div className="relative">
            <Button
              variant={showColumnMenu ? 'primary' : 'secondary'}
              size="xs"
              onClick={() => setShowColumnMenu((v) => !v)}
              title="Customize visible table columns"
            >
              <Columns3 className="h-3.5 w-3.5" />
              Columns
            </Button>
            {showColumnMenu && (
              <div className="absolute right-0 mt-1.5 z-30 w-52 rounded-xl border border-slate-700 bg-panel p-2.5 shadow-xl space-y-2">
                <div className="flex items-center justify-between border-b border-slate-800 pb-1.5">
                  <span className="text-[11px] font-semibold text-slate-200">Visible Columns</span>
                  <button
                    type="button"
                    onClick={resetColumns}
                    className="text-[10.5px] text-cyan-400 hover:text-cyan-300 cursor-pointer"
                  >
                    Reset
                  </button>
                </div>
                <div className="space-y-1">
                  {FILE_COLUMN_OPTIONS.map((col) => (
                    <label
                      key={col.key}
                      className="flex items-center gap-2 rounded px-1.5 py-1 text-xs text-slate-200 hover:bg-slate-800/60 cursor-pointer"
                    >
                      <input
                        type="checkbox"
                        className="accent-cyan-500"
                        checked={visibleCols[col.key]}
                        onChange={() => toggleColumn(col.key)}
                      />
                      <span>{col.label}</span>
                    </label>
                  ))}
                </div>
              </div>
            )}
          </div>

          <div className="relative w-52">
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

      {/* Collapsible Advanced Media Filter Bar */}
      {showFilters && (
        <div className="rounded-xl border border-slate-800/90 bg-panel p-3 flex flex-wrap items-end gap-2.5">
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Video Codec
            </label>
            <Select
              className="!w-32"
              value={videoCodec}
              onChange={(e) => {
                setVideoCodec(e.target.value);
                setPage(0);
              }}
            >
              <option value="all">Any Codec</option>
              <option value="h264">H.264 / AVC</option>
              <option value="hevc">HEVC / H.265</option>
              <option value="av1">AV1</option>
              <option value="vp9">VP9</option>
              <option value="mpeg2video">MPEG-2</option>
              <option value="vc1">VC-1</option>
            </Select>
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Resolution
            </label>
            <Select
              className="!w-36"
              value={resPreset}
              onChange={(e) => {
                setResPreset(e.target.value as ResolutionPreset);
                setPage(0);
              }}
            >
              <option value="all">Any Resolution</option>
              <option value="4k">4K (≥ 2160p)</option>
              <option value="1080p">1080p (1080–2159p)</option>
              <option value="720p">720p (720–1079p)</option>
              <option value="sd">SD (&lt; 720p)</option>
            </Select>
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              HDR / Dynamic Range
            </label>
            <Select
              className="!w-36"
              value={hdr}
              onChange={(e) => {
                setHdr(e.target.value);
                setPage(0);
              }}
            >
              <option value="all">Any Range</option>
              <option value="any_hdr">Any HDR</option>
              <option value="dolby_vision">Dolby Vision</option>
              <option value="hdr10">HDR10 / HDR10+</option>
              <option value="sdr">SDR Only</option>
            </Select>
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Container
            </label>
            <Select
              className="!w-28"
              value={container}
              onChange={(e) => {
                setContainer(e.target.value);
                setPage(0);
              }}
            >
              <option value="all">Any</option>
              <option value="mkv">MKV</option>
              <option value="mp4">MP4</option>
              <option value="mov">MOV</option>
              <option value="avi">AVI</option>
              <option value="ts">TS</option>
              <option value="m2ts">M2TS</option>
              <option value="webm">WebM</option>
            </Select>
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Min Size (MB)
            </label>
            <Input
              type="number"
              min={0}
              className="!w-28"
              placeholder="e.g. 2000"
              value={minSizeMbText}
              onChange={(e) => {
                setMinSizeMbText(e.target.value);
                setPage(0);
              }}
            />
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Max Size (MB)
            </label>
            <Input
              type="number"
              min={0}
              className="!w-28"
              placeholder="e.g. 50000"
              value={maxSizeMbText}
              onChange={(e) => {
                setMaxSizeMbText(e.target.value);
                setPage(0);
              }}
            />
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Audio Lang
            </label>
            <Input
              className="!w-24 font-mono"
              placeholder="eng, jpn"
              value={audioLanguage}
              onChange={(e) => {
                setAudioLanguage(e.target.value);
                setPage(0);
              }}
            />
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Audio Channels
            </label>
            <Select
              className="!w-36"
              value={channelPreset}
              onChange={(e) => {
                setChannelPreset(e.target.value as 'all' | 'stereo' | 'surround51' | 'surround71');
                setPage(0);
              }}
            >
              <option value="all">Any Channels</option>
              <option value="stereo">Stereo / Mono (≤ 2ch)</option>
              <option value="surround51">Surround 5.1+ (≥ 6ch)</option>
              <option value="surround71">Surround 7.1+ (≥ 8ch)</option>
            </Select>
          </div>
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Closed Captions
            </label>
            <Select
              className="!w-32"
              value={closedCaptions}
              onChange={(e) => {
                setClosedCaptions(e.target.value as 'all' | 'yes' | 'no');
                setPage(0);
              }}
            >
              <option value="all">Any CC</option>
              <option value="yes">Has CC</option>
              <option value="no">No CC</option>
            </Select>
          </div>
          <div className="flex-1 min-w-[160px]">
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Folder / Path Contains
            </label>
            <Input
              placeholder="e.g. Movies/4K/"
              value={pathPrefix}
              onChange={(e) => {
                setPathPrefix(e.target.value);
                setPage(0);
              }}
            />
          </div>
          <label className="text-[11px] text-slate-400">Audio codec
            <Input className="!w-32 mt-1" placeholder="e.g. opus" value={audioCodec}
              onChange={e => { setAudioCodec(e.target.value); setPage(0); }} />
          </label>
          {([['BitrateBps', 'Bitrate (bps)'], ['DurationSecs', 'Duration (s)']] as const).map(([field, label]) => (
            <fieldset key={field}>
              <legend className="mb-1 text-[11px] text-slate-400">{label}</legend>
              <div className="flex gap-1">
                {['min','max'].map(side => (
                  <Input key={side} type="number" min={0} step={1} className="!w-28"
                    aria-label={label + ' ' + side} placeholder={side} value={bounds[side+field] ?? ''}
                    onChange={e => { setBounds({...bounds, [side+field]:e.target.value}); setPage(0); }} />
                ))}
              </div>
            </fieldset>
          ))}
          {invalidBounds && <div className="w-full text-xs text-amber-300">Enter whole numbers from zero upwards. Minimum must be at most the maximum.</div>}
          {invalidSizeRange && (
            <div className="w-full text-[11px] text-amber-400">
              Min Size (MB) cannot exceed Max Size (MB).
            </div>
          )}
          {activeFilterCount > 0 && (
            <Button variant="ghost" size="xs" onClick={clearAdvancedFilters}>
              <X className="h-3.5 w-3.5" /> Clear
            </Button>
          )}
        </div>
      )}

      {/* Live Queue Dispatch Order Banner (on Queued tab or Dispatch Order sort) */}
      {(status === 'queued' || activeSort.sortBy === 'queue_order') && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-slate-800/90 bg-panel px-3.5 py-2 text-xs">
          <div className="flex items-center gap-2 text-slate-300">
            <ListOrdered className="h-4 w-4 text-cyan-400 shrink-0" />
            <span>
              Workers drain higher-priority libraries first, then order within each library by its
              override or the global default.
              {settings?.alternate_libraries === true && ' Equal-priority libraries take turns.'}
              {settings?.use_file_priority === false && ' Saved file priorities are ignored.'}
            </span>
          </div>
          <div className="flex items-center gap-2">
            <span className="text-[11px] text-slate-400">Global Default:</span>
            <Select
              className="!w-48"
              value={globalQueueOrder}
              disabled={!isAdmin || savingGlobalOrder}
              title={!isAdmin ? 'Admin role required to change global settings' : undefined}
              onChange={(e) => handleGlobalQueueOrderChange(e.target.value as QueueOrder)}
            >
              {Object.entries(QUEUE_ORDER_LABELS).map(([value, label]) => (
                <option key={value} value={value}>{label}</option>
              ))}
            </Select>
          </div>
        </div>
      )}

      {authStatus && isAdmin && status === 'staged' && <CacheBrowser />}
      {status === 'staged' && <StagingActivity libraryId={libraryId} />}
      <StagingCapacity libraries={libraries} libraryId={libraryId} showAll={status === 'staged'} />

      {total > 0 && !invalidFilters && (
        <FilteredActions key={JSON.stringify(filters)} filters={filters} total={total}
          writable={Boolean(authStatus && (!authStatus.authEnabled || (authStatus.authenticated && authStatus.user?.role !== 'viewer')))}
          onApplied={() => { setSelected([]); setPage(0); }} />
      )}

      {status === 'staged' && total > 0 && !invalidFilters && (
        <Button size="sm" variant="secondary" disabled={loadingSelection} onClick={selectMatching}>
          {loadingSelection ? 'Selecting…' : 'Select all matching staged outputs'}
        </Button>
      )}

      {/* Bulk action bar */}
      {selectedIds.length > 0 && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-cyan-500/35 bg-cyan-500/10 px-4 py-2">
          <span className="text-xs font-medium text-cyan-200">
            {selectedIds.length} selected
          </span>
          <div className="flex flex-wrap items-center gap-1.5">
            <Button variant="ghost" size="xs" onClick={() => setSelected([])}>Clear selection</Button>
            {stagedSelection.length > 0 ? (
              <>
                {stagedSelection.length !== selected.length && (
                  <span className="text-xs text-amber-300">Only the {stagedSelection.length} staged outputs will be reviewed.</span>
                )}
                {review.buttons(stagedSelection)}
              </>
            ) : (
              <>
                <Button variant="secondary" size="xs" onClick={() => runBulk('bump_priority')}>
                  <ArrowUp className="h-3.5 w-3.5" /> Bump Priority
                </Button>
                <Button variant="secondary" size="xs" onClick={() => runBulk('defer_priority')}>
                  <ArrowDown className="h-3.5 w-3.5" /> Defer
                </Button>
                <Button variant="secondary" size="xs" onClick={() => runBulk('reset_priority')}>Reset priority</Button>
                <Button variant="secondary" size="xs" onClick={() => runBulk('skip_health')}>Skip health</Button>
                {status !== 'health_issues' && (
                  <Button variant="secondary" size="xs" onClick={() => runBulk('requeue')}>
                    <RotateCcw className="h-3.5 w-3.5" /> Requeue transcodes (release holds)
                  </Button>
                )}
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
              </>
            )}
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
              <thead className="border-b border-slate-800 bg-inset text-[11px] uppercase tracking-wider text-slate-400">
                <tr>
                  <th className="px-3 py-2.5 w-8">
                    <input
                      type="checkbox"
                      aria-label="Select page"
                      checked={allVisibleSelected}
                      onChange={toggleAll}
                      className="accent-cyan-500"
                    />
                  </th>
                  <th className="px-3 py-2.5">File</th>
                  {visibleCols.library && <th className="px-3 py-2.5">Library</th>}
                  {visibleCols.video && <th className="px-3 py-2.5">Video</th>}
                  {visibleCols.audio && <th className="px-3 py-2.5">Audio</th>}
                  {visibleCols.size && <th className="px-3 py-2.5">Size</th>}
                  {visibleCols.bitrate && <th className="px-3 py-2.5">Bitrate</th>}
                  {visibleCols.priority && <th className="px-3 py-2.5">Priority</th>}
                  {visibleCols.status && <th className="px-3 py-2.5">Status</th>}
                  {visibleCols.health && <th className="px-3 py-2.5">Health</th>}
                  {visibleCols.updated && <th className="px-3 py-2.5">Updated</th>}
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
                        aria-label={`Select ${f.fileName}`}
                        onChange={() => toggleSelect(f)}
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
                        <div className="flex items-center gap-1.5 text-[11px] text-slate-500 font-mono truncate max-w-xs sm:max-w-sm">
                          {activeSort.sortBy === 'queue_order' && (() => {
                            const lib = libraryMap.get(f.libraryId);
                            if (!lib || lib.priority === 0) return null;
                            return (
                              <Badge
                                variant={lib.priority > 0 ? 'emerald' : 'neutral'}
                                className="font-mono !text-[10px]"
                              >
                                P{lib.priority > 0 ? `+${lib.priority}` : lib.priority}
                              </Badge>
                            );
                          })()}
                          {(f.queuePriority ?? 0) !== 0 && (
                            <span title={settings?.use_file_priority === false ? 'Saved priority is currently ignored' : 'Per-file queue priority override'}>
                              <Badge
                                variant={(f.queuePriority ?? 0) > 0 ? 'cyan' : 'amber'}
                                className="font-mono !text-[10px]"
                              >
                                Item {(f.queuePriority ?? 0) > 0 ? `+${f.queuePriority}` : f.queuePriority}
                              </Badge>
                            </span>
                          )}
                          {f.hasClosedCaptions && (
                            <Badge variant="neutral" className="!text-[10px]">
                              CC
                            </Badge>
                          )}
                          <span className="truncate">{f.relativePath}</span>
                        </div>
                      </button>
                      {f.lastError && (f.status === 'error' || f.status === 'hold' || status === 'health_issues'
                        || f.healthStatus === 'error' || f.healthStatus === 'corrupted') && (
                        <FailureAdvice message={f.lastError} />
                      )}
                      {f.intake && !f.quarantinedPath && (
                        <div className="mt-1 text-[11px] text-amber-300">{intakeReason(f)}</div>
                      )}
                      {f.status === 'staged' && f.stagedQualityMetrics && (
                        <QualityMetricBadges metrics={f.stagedQualityMetrics} />
                      )}
                      {(() => {
                        const expiryText = formatStagedExpiry(f, libraryMap.get(f.libraryId));
                        return expiryText ? (
                          <div className="mt-0.5 text-[10.5px] font-mono text-amber-300/90">
                            {expiryText}
                          </div>
                        ) : null;
                      })()}
                      {f.quarantinedPath && (
                        <div className="mt-0.5 text-[10.5px] font-mono text-rose-300/90 truncate">
                          Quarantined: {f.quarantineReason || f.quarantinedPath}
                        </div>
                      )}
                    </td>
                    {visibleCols.library && (
                      <td className="px-3 py-2 text-[11px] text-slate-300 whitespace-nowrap">
                        {libraryMap.get(f.libraryId)?.name ?? f.libraryId}
                      </td>
                    )}
                    {visibleCols.video && (
                      <td className="px-3 py-2 font-mono text-[11px] text-slate-300 whitespace-nowrap">
                        {f.videoCodec ?? '—'}{' '}
                        {f.videoHeight ? `${f.videoHeight}p` : ''}
                        {f.hdrFormat ? ` · ${f.hdrFormat}` : ''}
                      </td>
                    )}
                    {visibleCols.audio && (
                      <td className="px-3 py-2 font-mono text-[11px] text-slate-400">
                        {f.audioCodecs.slice(0, 2).join(', ') || '—'}
                      </td>
                    )}
                    {visibleCols.size && (
                      <td className="px-3 py-2 font-mono text-[11px] text-slate-200 whitespace-nowrap tabular-nums">
                        {formatBytes(f.sizeBytes)}
                        {f.stagedSizeBytes != null && (
                          <div className="text-amber-300" title={sizeComparison(f.sizeBytes, f.stagedSizeBytes)}>
                            → {formatBytes(f.stagedSizeBytes)} {f.stagedReviewedAt && '· Reviewed'}
                          </div>
                        )}
                      </td>
                    )}
                    {visibleCols.bitrate && (
                      <td className="px-3 py-2 font-mono text-[11px] text-slate-400 whitespace-nowrap tabular-nums">
                        {f.bitrateBps ? `${(f.bitrateBps / 1_000_000).toFixed(1)} Mbps` : '—'}
                      </td>
                    )}
                    {visibleCols.priority && (
                      <td className="px-3 py-2 font-mono text-[11px] whitespace-nowrap">
                        {(f.queuePriority ?? 0) !== 0 ? (
                          <Badge variant={(f.queuePriority ?? 0) > 0 ? 'cyan' : 'amber'}>
                            {(f.queuePriority ?? 0) > 0 ? `+${f.queuePriority}` : f.queuePriority}
                          </Badge>
                        ) : (
                          <span className="text-slate-500">0</span>
                        )}
                      </td>
                    )}
                    {visibleCols.status && (
                      <td className="px-3 py-2 whitespace-nowrap">
                        {f.quarantinedPath ? (
                          <Badge variant="rose">quarantined</Badge>
                        ) : (
                          f.intake && f.status === 'queued' ? <Badge variant="amber">intake</Badge> : statusBadge(f.status)
                        )}
                      </td>
                    )}
                    {visibleCols.health && (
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
                          {(f.intake || f.status === 'hold') && f.healthStatus === 'queued' ? 'waiting' : f.healthStatus}
                        </Badge>
                      </td>
                    )}
                    {visibleCols.updated && (
                      <td className="px-3 py-2 font-mono text-[11px] text-slate-400 whitespace-nowrap">
                        {f.updatedAt ? formatRelativeTime(f.updatedAt) : '—'}
                      </td>
                    )}
                    <td className="px-3 py-2 text-right whitespace-nowrap">
                      <div className="inline-flex items-center gap-1">
                        {f.quarantinedPath ? (
                          <>
                            <Button
                              variant="emerald"
                              size="xs"
                              title="Restore file from Quarantine"
                              onClick={() => handleRestoreQuarantined(f)}
                            >
                              <Undo2 className="h-3.5 w-3.5" />
                            </Button>
                            <Button
                              variant="danger"
                              size="xs"
                              title="Permanently delete quarantined file from disk"
                              onClick={() => handleDeleteQuarantined(f)}
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </Button>
                          </>
                        ) : f.status === 'staged' ? (
                          review.buttons([f], true)
                        ) : (
                          <>
                            {f.healthStatus === 'corrupted' &&
                              libraryMap.get(f.libraryId)?.quarantineDir && (
                                <Button
                                  variant="danger"
                                  size="xs"
                                  title="Move corrupted file to Quarantine"
                                  onClick={() => handleQuarantine(f)}
                                >
                                  <ShieldAlert className="h-3.5 w-3.5" />
                                </Button>
                              )}
                            <Button
                              variant="ghost"
                              size="xs"
                              title="Bump item queue priority (+100)"
                              onClick={async () => {
                                try {
                                  await helmApi.updateFilePriority(f.id, { action: 'bump' });
                                  qc.invalidateQueries({ queryKey: ['files'] });
                                } catch (e) {
                                  notify('error', 'Priority update failed', e instanceof Error ? e.message : undefined);
                                }
                              }}
                            >
                              <ArrowUp className="h-3.5 w-3.5" />
                            </Button>
                            <Button
                              variant="ghost"
                              size="xs"
                              title="Defer item queue priority (-100)"
                              onClick={async () => {
                                try {
                                  await helmApi.updateFilePriority(f.id, { action: 'defer' });
                                  qc.invalidateQueries({ queryKey: ['files'] });
                                } catch (e) {
                                  notify('error', 'Priority update failed', e instanceof Error ? e.message : undefined);
                                }
                              }}
                            >
                              <ArrowDown className="h-3.5 w-3.5" />
                            </Button>
                            <Button
                              variant="ghost"
                              size="xs"
                              title={status === 'health_issues' ? 'Retry health check' : f.status === 'hold' ? 'Release hold and requeue' : 'Requeue transcode'}
                              onClick={async () => {
                                try {
                                  if (status === 'health_issues') await helmApi.queueHealthCheck(f.id);
                                  else await helmApi.requeueFile(f.id);
                                  notify('info', status === 'health_issues' ? 'Health check queued' : 'Requeued for transcode', f.fileName);
                                  qc.invalidateQueries({ queryKey: ['files'] });
                                  qc.invalidateQueries({ queryKey: ['dashboard'] });
                                } catch (e) {
                                  notify('error', 'Could not retry', e instanceof Error ? e.message : undefined);
                                }
                              }}
                            >
                              <RotateCcw className="h-3.5 w-3.5" />
                            </Button>
                          </>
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
          <div className="w-full max-w-2xl bg-shell border-l border-slate-800 flex flex-col h-full shadow-2xl">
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
              {authStatus && isAdmin && <FileLocation key={inspectFile.id + inspectFile.absPath} file={inspectFile} onMoved={setInspectFile} />}
              {inspectFile.intake && !inspectFile.quarantinedPath && (
                <div className="space-y-2 rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-amber-200">
                  <div>{intakeReason(inspectFile)}</div>
                  <p>Both queues are paused for this file. Requeue does not bypass intake.</p>
                  {!inspectFile.intake.hardlinks && !inspectFile.intake.retry && (
                    <Button size="xs" onClick={() => refreshIntake(inspectFile, true)}>
                      Release timer now
                    </Button>
                  )}
                </div>
              )}
              <div className="flex flex-wrap items-center gap-2">
                {statusBadge(inspectFile.status)}
                <Badge variant="neutral">health: {inspectFile.healthStatus}</Badge>
                <Button
                  variant="secondary"
                  size="xs"
                  onClick={() => refreshIntake(inspectFile, false)}
                >
                  <RefreshCw className="h-3.5 w-3.5" /> {inspectFile.intake ? 'Check again' : 'Rescan Probe'}
                </Button>
                {status !== 'health_issues' && inspectFile.status !== 'staged' && !inspectFile.quarantinedPath && (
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
                    <RotateCcw className="h-3.5 w-3.5" /> {inspectFile.status === 'hold' ? 'Release hold and requeue transcode' : 'Requeue transcode'}
                  </Button>
                )}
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
                {!inspectFile.quarantinedPath &&
                  libraryMap.get(inspectFile.libraryId)?.quarantineDir && (
                    <Button
                      variant="danger"
                      size="xs"
                      onClick={() => handleQuarantine(inspectFile)}
                    >
                      <ShieldAlert className="h-3.5 w-3.5" /> Quarantine
                    </Button>
                  )}
              </div>

              {inspectFile.quarantinedPath && (
                <div className="rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 space-y-2">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="text-xs text-rose-200 font-semibold">
                      File is isolated in Quarantine
                    </div>
                    <div className="flex items-center gap-2">
                      <Button
                        variant="emerald"
                        size="xs"
                        onClick={() => handleRestoreQuarantined(inspectFile)}
                      >
                        <Undo2 className="h-3.5 w-3.5" /> Restore Original
                      </Button>
                      <Button
                        variant="danger"
                        size="xs"
                        onClick={() => handleDeleteQuarantined(inspectFile)}
                      >
                        <Trash2 className="h-3.5 w-3.5" /> Delete Permanently
                      </Button>
                    </div>
                  </div>
                  <div className="text-[11px] font-mono text-rose-200/80 break-all">
                    Quarantine Path: {inspectFile.quarantinedPath}
                  </div>
                  {inspectFile.quarantineReason && (
                    <div className="text-[11px] text-rose-200/90 break-words">
                      Reason: {inspectFile.quarantineReason}
                    </div>
                  )}
                </div>
              )}

              {inspectFile.status === 'staged' && (
                <div className="rounded-xl border border-amber-500/35 bg-amber-500/10 p-3 flex flex-wrap items-center justify-between gap-3">
                  <div className="text-xs text-amber-200">
                    Staged output ready: <strong>{formatBytes(inspectFile.stagedSizeBytes)}</strong>{' '}
                    (original {formatBytes(inspectFile.sizeBytes)})
                    {inspectFile.stagedSizeBytes != null && <div>{sizeComparison(inspectFile.sizeBytes, inspectFile.stagedSizeBytes)}</div>}
                    <div className="break-all">Source · {inspectFile.absPath}</div>
                    <div className="break-all">Cache · {inspectFile.stagedCachePath}</div>
                    {inspectFile.stagedReviewedAt && <div>Reviewed {new Date(inspectFile.stagedReviewedAt).toLocaleString()}</div>}
                    <p>Approve retries publication from this cache without encoding again.</p>
                    {(() => {
                      const expiryText = formatStagedExpiry(
                        inspectFile,
                        libraryMap.get(inspectFile.libraryId),
                      );
                      return expiryText ? (
                        <div className="mt-0.5 text-[11px] font-mono text-amber-300">
                          {expiryText}
                        </div>
                      ) : null;
                    })()}
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    {review.buttons([inspectFile])}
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
                  <FailureAdvice message={inspectFile.lastError} expanded />
                </div>
              )}

              <div className="grid grid-cols-2 sm:grid-cols-3 gap-2.5 text-xs">
                <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                  <div className="text-[11px] text-slate-400">Video</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {inspectFile.videoCodec ?? '—'}{' '}
                    {inspectFile.videoWidth && inspectFile.videoHeight
                      ? `${inspectFile.videoWidth}×${inspectFile.videoHeight}`
                      : ''}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                  <div className="text-[11px] text-slate-400">Bit Depth / HDR</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {inspectFile.videoBitDepth ? `${inspectFile.videoBitDepth}-bit` : '—'}
                    {inspectFile.hdrFormat ? ` · ${inspectFile.hdrFormat}` : ''}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                  <div className="text-[11px] text-slate-400">Duration</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {inspectFile.durationSecs ? formatUptime(inspectFile.durationSecs) : '—'}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                  <div className="text-[11px] text-slate-400">Current Size</div>
                  <div className="font-mono text-slate-100 mt-0.5">
                    {formatBytes(inspectFile.sizeBytes)}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                  <div className="text-[11px] text-slate-400">Audio Codecs</div>
                  <div className="font-mono text-slate-100 mt-0.5 truncate">
                    {inspectFile.audioCodecs.join(', ') || '—'}
                  </div>
                </div>
                <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                  <div className="text-[11px] text-slate-400">Subtitles</div>
                  <div className="font-mono text-slate-100 mt-0.5 truncate">
                    {inspectFile.subtitleCodecs.join(', ') || 'none'}
                  </div>
                </div>
              </div>

              <TrackInventoryPanel probeJson={inspectFile.probeJson} />
              {(authStatus?.authEnabled === false || authStatus?.user?.role === 'admin' ||
                authStatus?.user?.role === 'operator') && (
                <FileSamplePanel key={inspectFile.id} fileId={inspectFile.id} />
              )}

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
                        className="w-full flex items-center justify-between rounded-lg border border-slate-800 bg-inset px-3 py-2 text-left text-xs hover:border-cyan-500/40 cursor-pointer"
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
                    <pre className="rounded-lg border border-slate-800 bg-code p-3 text-[11px] font-mono text-slate-300 overflow-x-auto max-h-96">
                      {JSON.stringify(inspectFile.probeJson, null, 2)}
                    </pre>
                  )}
                </div>
              )}
            </div>
          </div>
        </div>
      )}
      {review.dialog}
    </div>
  );
}
