import { useEffect, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  AlertTriangle,
  BarChart3,
  CheckCircle2,
  ChevronDown,
  ChevronUp,
  Eraser,
  FolderSearch,
  Loader2,
  RefreshCw,
  RotateCcw,
  ShieldCheck,
  StopCircle,
  Trash2,
  Upload,
  X,
  XCircle,
} from 'lucide-react';
import type { Library, ScanResult } from '../types/helm';
import type { LiveScanState } from '../hooks/useLiveEvents';
import { Badge, Button, Input, Modal, Select } from './ui';
import { useToast } from './Toast';
import { apiUrl } from '../lib/runtime';

interface DirectoryCheckResponse {
  path: string;
  exists: boolean;
  isDir: boolean;
  readable: boolean;
  parentExists: boolean;
  nearestExistingParent: string | null;
  willBeCreated: boolean;
  status: 'ok' | 'missing' | 'not_a_directory' | 'unreadable' | 'invalid';
  warning: string | null;
}

interface ScanAllResponse {
  fresh: boolean;
  librariesScanned: number;
  cancelled: number;
  failed: number;
  totalScanned: number;
  totalAdded: number;
  totalUpdated: number;
  totalRemoved: number;
  totalErrors: number;
}

interface LibraryMaintenanceCounts {
  libraryId: string;
  affected: number;
  removed?: number;
  skippedActive: number;
  skippedStaged: number;
  skippedQuarantined: number;
  remaining: number;
}

interface StatsResetResult {
  scope: string;
  libraryId: string | null;
  resetAt: string;
  preservedStorageLedgerRows: number;
  preservedFiles: number;
}

interface StatsBaselinesView {
  globalResetAt: string | null;
  byLibrary: Record<string, string>;
}

interface UploadLibraryFileResponse {
  libraryId: string;
  fileName: string;
  path: string;
  relativePath: string;
  sizeBytes: number;
  sha256: string;
}

async function maintenanceFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const res = await fetch(apiUrl(path), {
    credentials: 'same-origin',
    ...init,
    headers: {
      'Content-Type': 'application/json',
      ...(init?.headers ?? {}),
    },
  });
  const text = await res.text();
  if (!res.ok) {
    let message = `HTTP ${res.status}`;
    try {
      const parsed = JSON.parse(text);
      if (parsed?.error) message = parsed.error;
    } catch {
      if (text) message = text.slice(0, 240);
    }
    throw new Error(message);
  }
  return text ? (JSON.parse(text) as T) : (undefined as T);
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GiB`;
}

function formatSkippedSuffix(c: LibraryMaintenanceCounts): string {
  const parts: string[] = [];
  if (c.skippedActive > 0) parts.push(`${c.skippedActive} active`);
  if (c.skippedStaged > 0) parts.push(`${c.skippedStaged} staged`);
  if (c.skippedQuarantined > 0) parts.push(`${c.skippedQuarantined} quarantined`);
  return parts.length > 0 ? ` (preserved: ${parts.join(', ')})` : '';
}

/**
 * Live non-destructive check of source directories, showing explicit
 * missing/rejection warnings without creating directories on disk.
 */
export function SourcePathWarnings({ paths }: { paths: string[] }) {
  const [checks, setChecks] = useState<DirectoryCheckResponse[]>([]);

  const key = paths
    .map((p) => p.trim())
    .filter(Boolean)
    .join('\n');

  useEffect(() => {
    const unique = Array.from(new Set(paths.map((p) => p.trim()).filter(Boolean)));
    if (unique.length === 0) {
      setChecks([]);
      return;
    }
    let cancelled = false;
    const timer = window.setTimeout(async () => {
      const results = await Promise.all(
        unique.map(async (p) => {
          try {
            return await maintenanceFetch<DirectoryCheckResponse>(
              `/api/v1/fs/check?path=${encodeURIComponent(p)}`,
            );
          } catch {
            return null;
          }
        }),
      );
      if (!cancelled) {
        setChecks(results.filter((r): r is DirectoryCheckResponse => r !== null));
      }
    }, 250);
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [key]);

  const issues = checks.filter((c) => c.status !== 'ok' && c.warning);
  if (issues.length === 0) return null;

  return (
    <div className="space-y-1.5 pt-1" role="status" aria-live="polite">
      {issues.map((item) => (
        <div
          key={item.path}
          className="flex items-start gap-2 rounded-lg border border-amber-500/35 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-200"
        >
          <AlertTriangle className="h-3.5 w-3.5 shrink-0 mt-0.5 text-amber-400" />
          <div className="min-w-0 space-y-0.5">
            <div className="flex items-center gap-1.5 flex-wrap">
              <span className="font-mono font-medium text-amber-100 break-all">{item.path}</span>
              <Badge variant="amber">{item.status.replace(/_/g, ' ')}</Badge>
            </div>
            <p className="text-amber-200/90">{item.warning}</p>
          </div>
        </div>
      ))}
    </div>
  );
}

/**
 * Global library maintenance toolbar for scanning all
 * libraries (incremental or fresh), cancelling active scans, and resetting all statistics.
 */
export function LibrariesGlobalToolbar({
  libraries,
  scanStates,
  canWrite,
}: {
  libraries: Library[];
  scanStates: Record<string, LiveScanState>;
  canWrite: boolean;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [busyAction, setBusyAction] = useState<'scan_all' | 'fresh_all' | 'reset_all' | null>(null);

  const { data: activeScans } = useQuery({
    queryKey: ['active-scans'],
    queryFn: () => maintenanceFetch<{ activeLibraryIds: string[] }>('/api/v1/libraries/scans/active'),
    refetchInterval: 4000,
  });

  const anyScanRunning =
    Object.values(scanStates).some((s) => s.running) ||
    (activeScans?.activeLibraryIds.length ?? 0) > 0 ||
    busyAction === 'scan_all' ||
    busyAction === 'fresh_all';

  if (libraries.length === 0) return null;

  const runScanAll = async (fresh: boolean) => {
    if (
      fresh &&
      !window.confirm(
        'Fresh scan ALL libraries? Prior transcode/health decisions on idle files will be rebuilt from scratch. Media on disk, active/staged/quarantined items, and the storage ledger are preserved.',
      )
    ) {
      return;
    }
    setBusyAction(fresh ? 'fresh_all' : 'scan_all');
    try {
      const res = await maintenanceFetch<ScanAllResponse>('/api/v1/libraries/scan-all', {
        method: 'POST',
        body: JSON.stringify({ fresh }),
      });
      notify(
        res.cancelled > 0 ? 'warn' : 'success',
        fresh ? 'Fresh scan all complete' : 'Scan all complete',
        `${res.librariesScanned} libraries · ${res.totalScanned} files (${res.totalAdded} added, ${res.totalUpdated} updated, ${res.totalRemoved} removed${res.cancelled > 0 ? `, ${res.cancelled} cancelled` : ''})`,
      );
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['analytics'] });
      qc.invalidateQueries({ queryKey: ['active-scans'] });
    } catch (e) {
      notify('error', 'Scan all failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBusyAction(null);
    }
  };

  const handleCancelAllScans = async () => {
    try {
      const res = await maintenanceFetch<{ cancelled: number }>(
        '/api/v1/libraries/scans/cancel-all',
        { method: 'POST' },
      );
      notify(
        'info',
        res.cancelled > 0 ? 'Scan cancellation requested' : 'No active scans',
        res.cancelled > 0
          ? `Signalled ${res.cancelled} active scan(s); prior indexes preserved`
          : undefined,
      );
      qc.invalidateQueries({ queryKey: ['active-scans'] });
    } catch (e) {
      notify('error', 'Cancel scans failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleResetAllStats = async () => {
    if (
      !window.confirm(
        'Reset statistics counters across ALL libraries? Indexed files, active/staged/quarantined jobs, and the storage ledger will be preserved.',
      )
    ) {
      return;
    }
    setBusyAction('reset_all');
    try {
      const res = await maintenanceFetch<StatsResetResult>('/api/v1/libraries/reset-stats', {
        method: 'POST',
      });
      notify(
        'success',
        'All library statistics reset',
        `Preserved ${res.preservedFiles} indexed files and ${res.preservedStorageLedgerRows} storage ledger entries`,
      );
      qc.invalidateQueries({ queryKey: ['analytics'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['library-stats-baselines'] });
    } catch (e) {
      notify('error', 'Reset statistics failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBusyAction(null);
    }
  };

  return (
    <div className="border-b border-slate-800/80 bg-inset px-3 py-2 flex flex-wrap items-center gap-1.5">
      <Button
        variant="secondary"
        size="xs"
        disabled={!canWrite || busyAction !== null}
        onClick={() => runScanAll(false)}
        title="Scan all configured libraries for new or removed media"
      >
        <FolderSearch className="h-3.5 w-3.5" />
        {busyAction === 'scan_all' ? 'Scanning…' : 'Scan All'}
      </Button>
      <Button
        variant="secondary"
        size="xs"
        disabled={!canWrite || busyAction !== null}
        onClick={() => runScanAll(true)}
        title="Rebuild every library index from scratch while preserving protected items"
      >
        <RefreshCw className="h-3.5 w-3.5" />
        {busyAction === 'fresh_all' ? 'Rebuilding…' : 'Fresh Scan All'}
      </Button>
      {anyScanRunning && (
        <Button
          variant="danger"
          size="xs"
          disabled={!canWrite}
          onClick={handleCancelAllScans}
          title="Cancel running library scans without losing prior indexes"
        >
          <StopCircle className="h-3.5 w-3.5" />
          Cancel Scans
        </Button>
      )}
      <Button
        variant="ghost"
        size="xs"
        disabled={!canWrite || busyAction !== null}
        onClick={handleResetAllStats}
        title="Reset analytics statistics counters across all libraries without dropping indexed files"
      >
        <BarChart3 className="h-3.5 w-3.5" />
        Reset All Stats
      </Button>
    </div>
  );
}

type UploadItemStatus = 'pending' | 'uploading' | 'done' | 'cancelled' | 'error';

interface UploadQueueItem {
  id: string;
  file: File;
  status: UploadItemStatus;
  progressPct: number;
  sha256?: string;
  savedPath?: string;
  error?: string;
  showError: boolean;
}

/**
 *
 * Per-library maintenance actions and safe streaming source upload modal.
 */
export function LibraryMaintenancePanel({
  library,
  scanState,
  canWrite,
}: {
  library: Library;
  scanState?: LiveScanState;
  canWrite: boolean;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const [busy, setBusy] = useState<string | null>(null);
  const [uploadOpen, setUploadOpen] = useState(false);
  const [destinationRoot, setDestinationRoot] = useState(library.sourcePaths[0] ?? '');
  const [subdir, setSubdir] = useState('');
  const [queue, setQueue] = useState<UploadQueueItem[]>([]);
  const [uploading, setUploading] = useState(false);

  const activeXhrRef = useRef<XMLHttpRequest | null>(null);
  const cancelBatchRef = useRef(false);

  useEffect(() => {
    setDestinationRoot(library.sourcePaths[0] ?? '');
    setSubdir('');
  }, [library.id, library.sourcePaths]);

  const { data: activeScans } = useQuery({
    queryKey: ['active-scans'],
    queryFn: () => maintenanceFetch<{ activeLibraryIds: string[] }>('/api/v1/libraries/scans/active'),
    refetchInterval: 4000,
  });

  const { data: baselines } = useQuery({
    queryKey: ['library-stats-baselines'],
    queryFn: () => maintenanceFetch<StatsBaselinesView>('/api/v1/libraries/stats/baselines'),
  });

  const isScanning =
    Boolean(scanState?.running) ||
    Boolean(activeScans?.activeLibraryIds.includes(library.id)) ||
    busy === 'fresh';

  const lastResetAt = baselines?.byLibrary[library.id] ?? baselines?.globalResetAt ?? null;

  const handleCancelScan = async () => {
    try {
      const res = await maintenanceFetch<{ cancelled: boolean; message: string }>(
        `/api/v1/libraries/${encodeURIComponent(library.id)}/scan/cancel`,
        { method: 'POST' },
      );
      notify(res.cancelled ? 'info' : 'warn', 'Scan cancellation', res.message);
      qc.invalidateQueries({ queryKey: ['active-scans'] });
    } catch (e) {
      notify('error', 'Cancel scan failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleFreshRebuild = async () => {
    if (
      !window.confirm(
        `Rebuild index from scratch for "${library.name}"? Prior transcode and health decisions on idle files will be reset. Media files on disk, active/staged/quarantined items, and the storage ledger are preserved.`,
      )
    ) {
      return;
    }
    setBusy('fresh');
    try {
      const res = await maintenanceFetch<ScanResult>(
        `/api/v1/libraries/${encodeURIComponent(library.id)}/rebuild`,
        { method: 'POST' },
      );
      notify(
        'success',
        `Index rebuilt: ${library.name}`,
        `${res.scanned} files (${res.added} added, ${res.updated} refreshed, ${res.removed} removed)`,
      );
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['analytics'] });
    } catch (e) {
      notify('error', 'Fresh rebuild failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBusy(null);
    }
  };

  const handleRequeueAll = async (kind: 'transcode' | 'health') => {
    setBusy(kind);
    try {
      const endpoint =
        kind === 'transcode'
          ? `/api/v1/libraries/${encodeURIComponent(library.id)}/requeue-transcode`
          : `/api/v1/libraries/${encodeURIComponent(library.id)}/requeue-health`;
      const res = await maintenanceFetch<LibraryMaintenanceCounts>(endpoint, { method: 'POST' });
      notify(
        'success',
        kind === 'transcode' ? 'Library requeued for transcode' : 'Library requeued for health check',
        `${res.affected} file(s) queued across all pages${formatSkippedSuffix(res)}`,
      );
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Requeue failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBusy(null);
    }
  };

  const handleResetStats = async () => {
    if (
      !window.confirm(
        `Reset statistics counters for "${library.name}"? Other libraries, indexed files, active/staged/quarantined jobs, and the storage ledger will not be affected.`,
      )
    ) {
      return;
    }
    setBusy('reset_stats');
    try {
      const res = await maintenanceFetch<StatsResetResult>(
        `/api/v1/libraries/${encodeURIComponent(library.id)}/reset-stats`,
        { method: 'POST' },
      );
      notify(
        'success',
        `Statistics reset: ${library.name}`,
        `Preserved ${res.preservedFiles} indexed files and ${res.preservedStorageLedgerRows} storage ledger entries`,
      );
      qc.invalidateQueries({ queryKey: ['analytics'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['library-stats-baselines'] });
    } catch (e) {
      notify('error', 'Reset statistics failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBusy(null);
    }
  };

  const handleForgetFiles = async () => {
    if (
      !window.confirm(
        `Clear all idle indexed records for "${library.name}"? Your media files on disk, library configuration, active/staged/quarantined items, and the storage ledger will be preserved.`,
      )
    ) {
      return;
    }
    setBusy('forget');
    try {
      const res = await maintenanceFetch<LibraryMaintenanceCounts>(
        `/api/v1/libraries/${encodeURIComponent(library.id)}/forget-files`,
        { method: 'POST' },
      );
      notify(
        'success',
        `Cleared index records: ${library.name}`,
        `Removed ${res.removed ?? res.affected} record(s), ${res.remaining} remaining${formatSkippedSuffix(res)}`,
      );
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['analytics'] });
    } catch (e) {
      notify('error', 'Clear library records failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBusy(null);
    }
  };

  // ─── Upload Queue Logic ───────────────────────

  const addFilesToQueue = (files: FileList | null) => {
    if (!files || files.length === 0) return;
    const next: UploadQueueItem[] = Array.from(files).map((file) => ({
      id: `${file.name}-${file.size}-${file.lastModified}-${Math.random().toString(36).slice(2, 8)}`,
      file,
      status: 'pending',
      progressPct: 0,
      showError: false,
    }));
    setQueue((prev) => [...prev, ...next]);
  };

  const uploadSingleFile = (item: UploadQueueItem): Promise<UploadLibraryFileResponse> => {
    return new Promise((resolve, reject) => {
      const qs = new URLSearchParams({
        fileName: item.file.name,
        rescan: 'true',
      });
      if (destinationRoot.trim()) qs.set('destinationRoot', destinationRoot.trim());
      if (subdir.trim()) qs.set('subdir', subdir.trim());

      const xhr = new XMLHttpRequest();
      activeXhrRef.current = xhr;
      xhr.open('POST', apiUrl(`/api/v1/libraries/${encodeURIComponent(library.id)}/upload?${qs.toString()}`));
      xhr.withCredentials = true;
      xhr.setRequestHeader('Content-Type', 'application/octet-stream');

      xhr.upload.onprogress = (ev) => {
        if (ev.lengthComputable && ev.total > 0) {
          const pct = Math.min(100, Math.round((ev.loaded / ev.total) * 100));
          setQueue((prev) =>
            prev.map((q) => (q.id === item.id ? { ...q, progressPct: pct } : q)),
          );
        }
      };

      xhr.onload = () => {
        activeXhrRef.current = null;
        if (xhr.status >= 200 && xhr.status < 300) {
          try {
            resolve(JSON.parse(xhr.responseText) as UploadLibraryFileResponse);
          } catch {
            reject(new Error('Invalid upload response from server'));
          }
        } else {
          let message = `HTTP ${xhr.status}`;
          try {
            const parsed = JSON.parse(xhr.responseText);
            if (parsed?.error) message = parsed.error;
          } catch {
            if (xhr.responseText) message = xhr.responseText.slice(0, 240);
          }
          reject(new Error(message));
        }
      };

      xhr.onerror = () => {
        activeXhrRef.current = null;
        reject(new Error('Network error while uploading file'));
      };

      xhr.onabort = () => {
        activeXhrRef.current = null;
        reject(new Error('__CANCELLED__'));
      };

      xhr.send(item.file);
    });
  };

  const startUploadQueue = async () => {
    const pendingItems = queue.filter((q) => q.status === 'pending');
    if (pendingItems.length === 0) return;

    cancelBatchRef.current = false;
    setUploading(true);
    let succeeded = 0;

    for (const item of pendingItems) {
      if (cancelBatchRef.current) {
        setQueue((prev) =>
          prev.map((q) => (q.id === item.id && q.status === 'pending' ? { ...q, status: 'cancelled' } : q)),
        );
        continue;
      }
      setQueue((prev) =>
        prev.map((q) =>
          q.id === item.id ? { ...q, status: 'uploading', progressPct: 0, error: undefined } : q,
        ),
      );
      try {
        const res = await uploadSingleFile(item);
        succeeded += 1;
        setQueue((prev) =>
          prev.map((q) =>
            q.id === item.id
              ? {
                  ...q,
                  status: 'done',
                  progressPct: 100,
                  sha256: res.sha256,
                  savedPath: res.path,
                }
              : q,
          ),
        );
      } catch (e) {
        const msg = e instanceof Error ? e.message : 'Upload failed';
        if (msg === '__CANCELLED__') {
          setQueue((prev) =>
            prev.map((q) =>
              q.id === item.id ? { ...q, status: 'cancelled', progressPct: 0 } : q,
            ),
          );
        } else {
          setQueue((prev) =>
            prev.map((q) =>
              q.id === item.id
                ? { ...q, status: 'error', error: msg, showError: true }
                : q,
            ),
          );
        }
      }
    }

    setUploading(false);
    if (succeeded > 0) {
      notify('success', 'Upload complete', `${succeeded} source file(s) uploaded to ${library.name}`);
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
      qc.invalidateQueries({ queryKey: ['analytics'] });
    }
  };

  const cancelUploads = () => {
    cancelBatchRef.current = true;
    activeXhrRef.current?.abort();
    setQueue((prev) =>
      prev.map((q) =>
        q.status === 'pending' || q.status === 'uploading'
          ? { ...q, status: 'cancelled', progressPct: 0 }
          : q,
      ),
    );
  };

  const clearUploadQueue = () => {
    cancelBatchRef.current = true;
    activeXhrRef.current?.abort();
    setQueue([]);
  };

  const pendingCount = queue.filter((q) => q.status === 'pending').length;

  return (
    <section className="space-y-3 rounded-xl border border-slate-800 bg-inset p-4">
      <div className="flex items-center justify-between gap-2 flex-wrap">
        <div>
          <h3 className="text-xs font-semibold text-slate-100">
            Library Maintenance &amp; Source Uploads
          </h3>
          <p className="text-[11px] text-slate-400">
            Bulk queue resets, index rebuilds, statistics baselines, and safe source uploads. Media
            files on disk, active/staged/quarantined jobs, and the storage ledger are always
            preserved.
          </p>
        </div>
        <div className="flex items-center gap-1.5">
          {isScanning && <Badge variant="cyan">Scan Running</Badge>}
          {lastResetAt && (
            <Badge variant="neutral" className="font-mono">
              Stats reset {new Date(lastResetAt).toLocaleDateString()}
            </Badge>
          )}
        </div>
      </div>

      {scanState?.running && (
        <div className="flex items-center justify-between gap-2 rounded-lg border border-cyan-500/30 bg-cyan-500/10 px-3 py-2 text-[11px] text-cyan-200">
          <div className="flex items-center gap-2 min-w-0">
            <Loader2 className="h-3.5 w-3.5 animate-spin shrink-0 text-cyan-400" />
            <span className="truncate font-mono">{scanState.message}</span>
          </div>
          <Button
            variant="danger"
            size="xs"
            disabled={!canWrite}
            onClick={handleCancelScan}
          >
            <StopCircle className="h-3.5 w-3.5" />
            Cancel Scan
          </Button>
        </div>
      )}

      <div className="flex flex-wrap gap-2">
        <Button
          variant="primary"
          size="xs"
          disabled={!canWrite}
          onClick={() => setUploadOpen(true)}
        >
          <Upload className="h-3.5 w-3.5" />
          Upload Media
        </Button>

        {isScanning && !scanState?.running && (
          <Button
            variant="danger"
            size="xs"
            disabled={!canWrite}
            onClick={handleCancelScan}
          >
            <StopCircle className="h-3.5 w-3.5" />
            Cancel Scan
          </Button>
        )}

        <Button
          variant="secondary"
          size="xs"
          disabled={!canWrite || busy !== null}
          onClick={handleFreshRebuild}
          title="Clear prior idle decisions and rebuild this library index cleanly"
        >
          <RefreshCw className="h-3.5 w-3.5" />
          {busy === 'fresh' ? 'Rebuilding…' : 'Clear Index & Rescan'}
        </Button>

        <Button
          variant="secondary"
          size="xs"
          disabled={!canWrite || busy !== null}
          onClick={() => handleRequeueAll('transcode')}
          title="Requeue every eligible idle file across all pages for transcoding"
        >
          <RotateCcw className="h-3.5 w-3.5" />
          {busy === 'transcode' ? 'Requeuing…' : 'Requeue All (Transcode)'}
        </Button>

        <Button
          variant="secondary"
          size="xs"
          disabled={!canWrite || busy !== null}
          onClick={() => handleRequeueAll('health')}
          title="Requeue healthy, errored, and unscanned files across all pages for health checks"
        >
          <ShieldCheck className="h-3.5 w-3.5" />
          {busy === 'health' ? 'Requeuing…' : 'Requeue All (Health)'}
        </Button>

        <Button
          variant="secondary"
          size="xs"
          disabled={!canWrite || busy !== null}
          onClick={handleResetStats}
          title="Reset statistics counters for this library only without dropping indexed files or storage ledger"
        >
          <BarChart3 className="h-3.5 w-3.5" />
          {busy === 'reset_stats' ? 'Resetting…' : 'Reset Library Stats'}
        </Button>

        <Button
          variant="danger"
          size="xs"
          disabled={!canWrite || busy !== null}
          onClick={handleForgetFiles}
          title="Remove indexed DB rows for this library while keeping source files on disk and library settings"
        >
          <Eraser className="h-3.5 w-3.5" />
          {busy === 'forget' ? 'Clearing…' : 'Clear Library Records'}
        </Button>
      </div>

      {/* Safe Source File Upload Modal */}
      <Modal
        open={uploadOpen}
        onClose={() => {
          if (uploading) return;
          setUploadOpen(false);
        }}
        title={`Upload Source Media — ${library.name}`}
        maxWidth="max-w-2xl"
      >
        <div className="space-y-4 text-xs">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            <div>
              <label className="block text-[11px] font-medium text-slate-400 mb-1">
                Destination Source Directory
              </label>
              <Select
                value={destinationRoot}
                disabled={uploading}
                onChange={(e) => setDestinationRoot(e.target.value)}
              >
                {library.sourcePaths.map((p) => (
                  <option key={p} value={p}>
                    {p}
                  </option>
                ))}
              </Select>
            </div>
            <div>
              <label className="block text-[11px] font-medium text-slate-400 mb-1">
                Existing Subfolder (optional, relative)
              </label>
              <Input
                value={subdir}
                disabled={uploading}
                onChange={(e) => setSubdir(e.target.value)}
                placeholder="e.g. Season 01"
                className="font-mono"
              />
            </div>
          </div>

          <SourcePathWarnings
            paths={
              destinationRoot.trim()
                ? [
                    subdir.trim()
                      ? `${destinationRoot.trim().replace(/\/+$/, '')}/${subdir.trim().replace(/^\/+/, '')}`
                      : destinationRoot.trim(),
                  ]
                : []
            }
          />

          <div className="flex items-center justify-between gap-2 flex-wrap rounded-xl border border-dashed border-slate-700 bg-inset p-3">
            <div className="text-[11px] text-slate-400">
              Allowed extensions:{' '}
              <span className="font-mono text-slate-200">
                {library.containerFilter.length > 0
                  ? library.containerFilter.join(', ')
                  : 'standard media containers'}
              </span>
              . Existing files are never overwritten.
            </div>
            <label className="inline-flex items-center gap-1.5 rounded-lg border border-cyan-500/40 bg-cyan-500/15 px-3 py-1.5 text-[11px] font-medium text-cyan-200 hover:bg-cyan-500/25 cursor-pointer">
              <Upload className="h-3.5 w-3.5" />
              Add Files to Queue
              <input
                type="file"
                multiple
                disabled={uploading}
                className="hidden"
                onChange={(e) => {
                  addFilesToQueue(e.target.files);
                  e.target.value = '';
                }}
              />
            </label>
          </div>

          {queue.length > 0 ? (
            <div className="space-y-2 max-h-72 overflow-y-auto pr-1">
              {queue.map((item) => (
                <div
                  key={item.id}
                  className="rounded-lg border border-slate-800 bg-inset px-3 py-2 space-y-1.5"
                >
                  <div className="flex items-center justify-between gap-2">
                    <div className="min-w-0 flex items-center gap-2">
                      <span className="font-mono text-slate-100 truncate">{item.file.name}</span>
                      <span className="text-[10.5px] text-slate-500 shrink-0">
                        {formatSize(item.file.size)}
                      </span>
                    </div>
                    <div className="flex items-center gap-1.5 shrink-0">
                      {item.status === 'pending' && <Badge variant="neutral">Pending</Badge>}
                      {item.status === 'uploading' && (
                        <Badge variant="cyan">{item.progressPct}%</Badge>
                      )}
                      {item.status === 'done' && (
                        <Badge variant="emerald">
                          <CheckCircle2 className="h-3 w-3" /> Uploaded
                        </Badge>
                      )}
                      {item.status === 'cancelled' && <Badge variant="amber">Cancelled</Badge>}
                      {item.status === 'error' && (
                        <>
                          <Badge variant="rose">
                            <XCircle className="h-3 w-3" /> Failed
                          </Badge>
                          <Button
                            variant="ghost"
                            size="xs"
                            onClick={() =>
                              setQueue((prev) =>
                                prev.map((q) =>
                                  q.id === item.id ? { ...q, showError: !q.showError } : q,
                                ),
                              )
                            }
                          >
                            {item.showError ? (
                              <>
                                <ChevronUp className="h-3 w-3" /> Hide error
                              </>
                            ) : (
                              <>
                                <ChevronDown className="h-3 w-3" /> Show error
                              </>
                            )}
                          </Button>
                        </>
                      )}
                      {item.status === 'pending' && (
                        <button
                          type="button"
                          aria-label={`Remove ${item.file.name}`}
                          onClick={() => setQueue((prev) => prev.filter((q) => q.id !== item.id))}
                          className="text-slate-400 hover:text-slate-200 cursor-pointer p-0.5"
                        >
                          <X className="h-3.5 w-3.5" />
                        </button>
                      )}
                      {item.status === 'uploading' && (
                        <Button variant="danger" size="xs" onClick={() => activeXhrRef.current?.abort()}>
                          Cancel
                        </Button>
                      )}
                    </div>
                  </div>

                  {item.status === 'uploading' && (
                    <div className="h-1.5 w-full rounded-full bg-slate-800 overflow-hidden">
                      <div
                        className="h-full bg-cyan-400 transition-all"
                        style={{ width: `${item.progressPct}%` }}
                      />
                    </div>
                  )}

                  {item.status === 'done' && item.sha256 && (
                    <div className="text-[10.5px] font-mono text-emerald-300/90 truncate">
                      SHA-256: {item.sha256}
                    </div>
                  )}

                  {item.status === 'error' && item.error && item.showError && (
                    <div className="rounded-md border border-rose-500/35 bg-rose-500/10 px-2.5 py-1.5 text-[11px] text-rose-200">
                      {item.error}
                    </div>
                  )}
                </div>
              ))}
            </div>
          ) : (
            <div className="py-6 text-center text-[11px] text-slate-500">
              No files queued yet. Choose local media files above to queue them before uploading.
            </div>
          )}

          <div className="flex items-center justify-between gap-2 pt-2 border-t border-slate-800 flex-wrap">
            <div className="flex items-center gap-1.5">
              {(uploading || pendingCount > 0) && (
                <Button variant="danger" size="xs" onClick={cancelUploads}>
                  <StopCircle className="h-3.5 w-3.5" />
                  Cancel Pending
                </Button>
              )}
              {queue.length > 0 && (
                <Button variant="ghost" size="xs" onClick={clearUploadQueue}>
                  <Trash2 className="h-3.5 w-3.5" />
                  Clear Queue
                </Button>
              )}
            </div>
            <div className="flex items-center gap-2">
              <Button variant="ghost" disabled={uploading} onClick={() => setUploadOpen(false)}>
                Close
              </Button>
              <Button
                variant="primary"
                disabled={!canWrite || uploading || pendingCount === 0}
                onClick={startUploadQueue}
              >
                <Upload className="h-3.5 w-3.5" />
                {uploading ? 'Uploading…' : `Upload ${pendingCount} File${pendingCount === 1 ? '' : 's'}`}
              </Button>
            </div>
          </div>
        </div>
      </Modal>
    </section>
  );
}
