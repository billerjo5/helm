import React, { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  AlertTriangle,
  ArrowLeft,
  CheckCircle2,
  Clock,
  FileArchive,
  Folder,
  FolderInput,
  HardDrive,
  Info,
  Loader2,
  Lock,
  Plus,
  RefreshCw,
  RotateCcw,
  Server,
  ShieldAlert,
  ShieldCheck,
  Trash2,
  Upload,
  X,
  XCircle,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type {
  AuthStatusResponse,
  TdarrImportBatch,
  TdarrPreviewItem,
  TdarrPreviewResponse,
} from '../types/helm';
import { Badge, Button, EmptyState, Input, Modal } from './ui';
import { DirectoryPickerModal } from './DirectoryPickerModal';
import { useToast } from './Toast';
import {
  TDARR_IMPORT_HASH,
  arePathsModified,
  buildApplyItems,
  bytesToBase64,
  canAccessTdarrImport,
  classifyTdarrItem,
  clearAllSelections,
  createInitialSelectionState,
  formatUploadSize,
  getTokenRemainingMs,
  isItemImportable,
  isTdarrImportHash,
  reconcileDraftsOnRefresh,
  resetItemPaths,
  selectCompatibleOnly,
  summarizePreviewSelection,
  toggleBlockerOptIn,
  toggleCompatibleSelection,
  validateSelectedItemPaths,
  validateTdarrUploadSize,
  type TdarrItemCategory,
  type TdarrItemDraft,
} from '../lib/tdarrImport';

const TDARR_OPEN_EVENT = 'helm:open-tdarr-import';

type SourceKind = 'local' | 'upload' | 'server';
type ModalStep = 'source' | 'preview' | 'complete';
type CategoryFilter = 'all' | TdarrItemCategory;

type PickerTarget =
  | { itemId: string; kind: 'source'; idx: number; initial?: string }
  | { itemId: string; kind: 'cache'; initial?: string }
  | { itemId: string; kind: 'output'; initial?: string }
  | null;

export function openTdarrImportModal() {
  if (typeof window === 'undefined') return;
  if (!isTdarrImportHash(window.location.hash)) {
    window.location.hash = TDARR_IMPORT_HASH;
  }
  window.dispatchEvent(new Event(TDARR_OPEN_EVENT));
}

function clearHashIfTdarr() {
  if (typeof window === 'undefined') return;
  if (isTdarrImportHash(window.location.hash)) {
    window.history.replaceState(null, '', window.location.pathname + window.location.search);
  }
}

function formatRemainingTime(ms: number): string {
  if (ms <= 0) return 'Expired';
  const mins = Math.ceil(ms / 60_000);
  if (mins <= 1) return '<1 min left';
  return `${mins} min left`;
}

function formatTimestamp(iso: string): string {
  const parsed = Date.parse(iso);
  if (!Number.isFinite(parsed)) return iso;
  return new Date(parsed).toLocaleString();
}

export function TdarrImportHost() {
  const { data: authStatus } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
    retry: false,
  });

  const [open, setOpen] = useState(() =>
    typeof window !== 'undefined' ? isTdarrImportHash(window.location.hash) : false,
  );

  useEffect(() => {
    const syncFromHash = () => {
      setOpen(isTdarrImportHash(window.location.hash));
    };
    const handleOpenEvent = () => {
      setOpen(true);
    };
    syncFromHash();
    window.addEventListener('hashchange', syncFromHash);
    window.addEventListener(TDARR_OPEN_EVENT, handleOpenEvent);
    return () => {
      window.removeEventListener('hashchange', syncFromHash);
      window.removeEventListener(TDARR_OPEN_EVENT, handleOpenEvent);
    };
  }, []);

  const shellReady =
    Boolean(authStatus) &&
    (!authStatus!.authEnabled ||
      (Boolean(authStatus!.authenticated) && !authStatus!.user?.mustChangePassword));

  if (!open || !shellReady) return null;

  const handleClose = () => {
    setOpen(false);
    clearHashIfTdarr();
  };

  return <TdarrImportModal open onClose={handleClose} authStatus={authStatus} />;
}

export function TdarrImportModal({
  open,
  onClose,
  authStatus,
}: {
  open: boolean;
  onClose: () => void;
  authStatus?: AuthStatusResponse | null;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const canAccess = canAccessTdarrImport(authStatus);

  const [step, setStep] = useState<ModalStep>('source');
  const [selectedSource, setSelectedSource] = useState<SourceKind>('upload');
  const [userChoseSource, setUserChoseSource] = useState(false);
  const [uploadFile, setUploadFile] = useState<File | null>(null);
  const [uploadError, setUploadError] = useState<string | null>(null);
  const [dragActive, setDragActive] = useState(false);

  const [previewing, setPreviewing] = useState(false);
  const [previewError, setPreviewError] = useState<string | null>(null);
  const [preview, setPreview] = useState<TdarrPreviewResponse | null>(null);
  const [previewLoadedAt, setPreviewLoadedAt] = useState<number>(0);
  const [nowMs, setNowMs] = useState<number>(() => Date.now());
  const [drafts, setDrafts] = useState<Record<string, TdarrItemDraft>>({});
  const [categoryFilter, setCategoryFilter] = useState<CategoryFilter>('all');
  const [pickerTarget, setPickerTarget] = useState<PickerTarget>(null);

  const [applying, setApplying] = useState(false);
  const [applyError, setApplyError] = useState<string | null>(null);
  const [appliedBatch, setAppliedBatch] = useState<TdarrImportBatch | null>(null);

  const [confirmUndoId, setConfirmUndoId] = useState<string | null>(null);
  const [undoingId, setUndoingId] = useState<string | null>(null);
  const [undoError, setUndoError] = useState<string | null>(null);

  const previewReqRef = useRef(0);
  const previewRef = useRef<TdarrPreviewResponse | null>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const statusQuery = useQuery({
    queryKey: ['tdarr-import-status'],
    queryFn: helmApi.tdarrImportStatus,
    enabled: open && canAccess,
    retry: false,
  });

  // Default to auto-detected local backup when available unless user picked a source
  useEffect(() => {
    if (!userChoseSource && statusQuery.data?.local && !previewing) {
      setSelectedSource('local');
    }
  }, [statusQuery.data?.local, userChoseSource, previewing]);

  // Keep token expiration indicator fresh while on preview step
  useEffect(() => {
    if (!open || step !== 'preview' || !previewLoadedAt) return;
    setNowMs(Date.now());
    const timer = window.setInterval(() => setNowMs(Date.now()), 15_000);
    return () => window.clearInterval(timer);
  }, [open, step, previewLoadedAt]);

  const busy = previewing || applying || undoingId !== null;

  const invalidateAfterMutation = () => {
    for (const key of ['libraries', 'flows', 'dashboard', 'files', 'analytics', 'tdarr-import-status']) {
      qc.invalidateQueries({ queryKey: [key] });
    }
  };

  const handleRequestClose = () => {
    if (pickerTarget) {
      setPickerTarget(null);
      return;
    }
    if (busy) return;
    onClose();
  };

  const handleFileSelected = (file: File | null) => {
    if (busy) return;
    setPreviewError(null);
    if (!file) {
      setUploadFile(null);
      setUploadError(null);
      return;
    }
    const sizeErr = validateTdarrUploadSize(file.size);
    if (sizeErr) {
      setUploadFile(null);
      setUploadError(sizeErr);
      return;
    }
    setUploadFile(file);
    setUploadError(null);
    setSelectedSource('upload');
    setUserChoseSource(true);
  };

  const runPreview = async (options?: { sourceOverride?: SourceKind; preserveDrafts?: boolean }) => {
    const source = options?.sourceOverride ?? selectedSource;
    const preserveDrafts = Boolean(options?.preserveDrafts && previewRef.current);
    const previousItems = preserveDrafts ? previewRef.current?.items ?? null : null;
    setPreviewError(null);
    setApplyError(null);
    setUndoError(null);

    if (source === 'local' && !statusQuery.data?.local) {
      setPreviewError('No local Tdarr backup was detected on this server.');
      return;
    }

    if (source === 'upload') {
      if (!uploadFile) {
        setUploadError('Choose a Tdarr backup .zip or .json file first.');
        return;
      }
      const sizeErr = validateTdarrUploadSize(uploadFile.size);
      if (sizeErr) {
        setUploadError(sizeErr);
        return;
      }
    }

    const reqId = ++previewReqRef.current;
    setPreviewing(true);
    try {
      let response: TdarrPreviewResponse;
      if (source === 'upload' && uploadFile) {
        const buffer = await uploadFile.arrayBuffer();
        const rawBytes = new Uint8Array(buffer);
        const sizeErr = validateTdarrUploadSize(rawBytes.byteLength);
        if (sizeErr) {
          throw new Error(sizeErr);
        }
        const base64Data = bytesToBase64(rawBytes);
        response = await helmApi.tdarrPreview({ source: 'upload', data: base64Data });
      } else if (source === 'local') {
        response = await helmApi.tdarrPreview({ source: 'local' });
      } else {
        response = await helmApi.tdarrPreview({ source: 'server' });
      }

      if (previewReqRef.current !== reqId) return;

      previewRef.current = response;
      setPreview(response);
      setPreviewLoadedAt(Date.now());
      setNowMs(Date.now());
      if (preserveDrafts && previousItems) {
        setDrafts((prevDrafts) =>
          reconcileDraftsOnRefresh(previousItems, response.items, prevDrafts),
        );
      } else {
        setDrafts(createInitialSelectionState(response.items));
        setCategoryFilter('all');
      }
      setStep('preview');
    } catch (err) {
      if (previewReqRef.current !== reqId) return;
      const msg = err instanceof Error ? err.message : 'Preview request failed';
      setPreviewError(msg);
      if (step === 'preview') {
        setApplyError(msg);
      }
    } finally {
      if (previewReqRef.current === reqId) {
        setPreviewing(false);
      }
    }
  };

  const handleApply = async () => {
    if (!preview) return;
    setApplyError(null);
    const items = buildApplyItems(preview.items, drafts);
    if (items.length === 0) {
      setApplyError('Select at least one library to import.');
      return;
    }
    if (summary.invalidSelectedIds.length > 0) {
      setApplyError('Fix missing required directories on selected libraries before importing.');
      return;
    }
    if (tokenExpired) {
      setApplyError('This preview token has expired after 15 minutes. Refresh the preview before applying.');
      return;
    }

    setApplying(true);
    try {
      const batch = await helmApi.tdarrApply({
        token: preview.token,
        items,
      });
      setAppliedBatch(batch);
      setStep('complete');
      setConfirmUndoId(null);
      setUndoError(null);
      invalidateAfterMutation();
      notify(
        'success',
        `Imported ${batch.names.length} ${batch.names.length === 1 ? 'library' : 'libraries'} from Tdarr`,
        'All imported libraries are paused with manual staging enabled.',
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Import failed';
      setApplyError(msg);
      notify('error', 'Tdarr import failed', msg);
    } finally {
      setApplying(false);
    }
  };

  const handleUndo = async (batchId: string) => {
    setUndoError(null);
    setUndoingId(batchId);
    try {
      const updated = await helmApi.tdarrUndo({ id: batchId });
      setConfirmUndoId(null);
      if (appliedBatch && appliedBatch.id === updated.id) {
        setAppliedBatch(updated);
      }
      invalidateAfterMutation();
      notify(
        'success',
        'Tdarr import batch undone',
        updated.names.length > 0 ? `Removed: ${updated.names.join(', ')}` : undefined,
      );
    } catch (err) {
      const msg = err instanceof Error ? err.message : 'Undo failed';
      setUndoError(msg);
      notify('error', 'Could not undo Tdarr import', msg);
    } finally {
      setUndoingId(null);
    }
  };

  const updateDraft = (itemId: string, updater: (prev: TdarrItemDraft) => TdarrItemDraft) => {
    setDrafts((prev) => {
      const current = prev[itemId];
      if (!current) return prev;
      return { ...prev, [itemId]: updater(current) };
    });
  };

  const summary = useMemo(
    () => summarizePreviewSelection(preview?.items ?? [], drafts),
    [preview, drafts],
  );

  const tokenRemainingMs = previewLoadedAt ? getTokenRemainingMs(previewLoadedAt, nowMs) : 0;
  const tokenExpired = step === 'preview' && Boolean(preview) && tokenRemainingMs <= 0;
  const tokenExpiringSoon = step === 'preview' && tokenRemainingMs > 0 && tokenRemainingMs <= 2 * 60_000;

  const filteredItems = useMemo(() => {
    const items = preview?.items ?? [];
    if (categoryFilter === 'all') return items;
    return items.filter((item) => classifyTdarrItem(item) === categoryFilter);
  }, [preview, categoryFilter]);

  const batches = statusQuery.data?.batches ?? [];
  const statusUnavailable =
    statusQuery.isSuccess && statusQuery.data && statusQuery.data.available === false;

  const modalTitle = (
    <span className="flex items-center gap-2">
      <FolderInput className="h-4 w-4 text-cyan-400 shrink-0" />
      <span>Import Libraries from Tdarr</span>
      <Badge variant="cyan">Safe Staging</Badge>
    </span>
  );

  return (
    <>
      <Modal
        open={open}
        onClose={handleRequestClose}
        title={modalTitle}
        maxWidth="max-w-4xl"
      >
        {!canAccess ? (
          <div className="space-y-4 text-xs text-slate-300">
            <div
              role="alert"
              className="flex items-start gap-2.5 rounded-xl border border-amber-500/40 bg-amber-500/10 p-3.5 text-amber-200"
            >
              <Lock className="h-4 w-4 shrink-0 mt-0.5 text-amber-400" />
              <div className="space-y-1">
                <div className="font-semibold">Administrator access required</div>
                <p className="text-amber-200/90">
                  Importing Tdarr configurations is only available to Helm administrators (or
                  instances running in open mode without authentication).
                </p>
              </div>
            </div>
            <div className="flex justify-end">
              <Button variant="secondary" onClick={handleRequestClose}>
                Close
              </Button>
            </div>
          </div>
        ) : (
          <div className="space-y-4 text-xs text-slate-300">
            {/* Step indicator */}
            <div className="flex items-center justify-between gap-2 flex-wrap border-b border-slate-800/80 pb-3">
              <div className="flex items-center gap-2 text-[11px] font-medium">
                <StepPill number={1} label="Choose Source" active={step === 'source'} done={step !== 'source'} />
                <span className="text-slate-600">/</span>
                <StepPill number={2} label="Review & Paths" active={step === 'preview'} done={step === 'complete'} />
                <span className="text-slate-600">/</span>
                <StepPill number={3} label="Complete" active={step === 'complete'} done={false} />
              </div>
              {step === 'preview' && preview && (
                <div className="flex items-center gap-2">
                  <Badge
                    variant={tokenExpired ? 'rose' : tokenExpiringSoon ? 'amber' : 'neutral'}
                    className="font-mono"
                  >
                    <Clock className="h-3 w-3" />
                    {tokenExpired ? 'Preview expired (15 min limit)' : `Token: ${formatRemainingTime(tokenRemainingMs)}`}
                  </Badge>
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={previewing || applying}
                    onClick={() => runPreview({ preserveDrafts: true })}
                    title="Re-analyze source and issue a fresh 15-minute preview token"
                  >
                    <RefreshCw className={`h-3 w-3 ${previewing ? 'animate-spin' : ''}`} />
                    Refresh
                  </Button>
                </div>
              )}
            </div>

            {/* STEP 1: CHOOSE SOURCE */}
            {step === 'source' && (
              <div className="space-y-4">
                {/* Safety & scope notice */}
                <div className="rounded-xl border border-cyan-500/25 bg-cyan-500/5 p-3.5 space-y-2">
                  <div className="flex items-center gap-2 font-semibold text-cyan-200">
                    <ShieldCheck className="h-4 w-4 text-cyan-400 shrink-0" />
                    Safe, non-destructive migration
                  </div>
                  <div className="grid grid-cols-1 sm:grid-cols-2 gap-2 text-[11px] text-slate-300">
                    <div className="flex items-start gap-1.5">
                      <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400 shrink-0 mt-0.5" />
                      <span>
                        <strong>No media files are touched.</strong> Only library configuration is
                        read and converted.
                      </span>
                    </div>
                    <div className="flex items-start gap-1.5">
                      <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400 shrink-0 mt-0.5" />
                      <span>
                        Imported libraries start <strong>paused</strong> with{' '}
                        <strong>manual staging</strong>, folder watch off, and startup scan off.
                      </span>
                    </div>
                    <div className="flex items-start gap-1.5">
                      <Info className="h-3.5 w-3.5 text-cyan-400 shrink-0 mt-0.5" />
                      <span>
                        <strong>Never imported:</strong> custom plugin code, worker nodes, job
                        history, or credentials.
                      </span>
                    </div>
                    <div className="flex items-start gap-1.5">
                      <Clock className="h-3.5 w-3.5 text-slate-400 shrink-0 mt-0.5" />
                      <span>
                        Preview tokens expire after <strong>15 minutes</strong> and you can review
                        or edit every path before applying.
                      </span>
                    </div>
                  </div>
                </div>

                {/* Status error or unavailable */}
                {statusQuery.isError && (
                  <div
                    role="alert"
                    className="flex items-start justify-between gap-3 rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 text-rose-200"
                  >
                    <div className="flex items-start gap-2 min-w-0">
                      <XCircle className="h-4 w-4 shrink-0 mt-0.5 text-rose-400" />
                      <div className="min-w-0 break-words">
                        <div className="font-semibold">Could not check Tdarr import status</div>
                        <div className="text-[11px] text-rose-200/90 mt-0.5">
                          {statusQuery.error instanceof Error
                            ? statusQuery.error.message
                            : 'Server error'}
                        </div>
                      </div>
                    </div>
                    <Button size="xs" variant="secondary" onClick={() => statusQuery.refetch()}>
                      Retry
                    </Button>
                  </div>
                )}

                {statusUnavailable && (
                  <div
                    role="alert"
                    className="flex items-start gap-2 rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-amber-200"
                  >
                    <AlertTriangle className="h-4 w-4 shrink-0 mt-0.5 text-amber-400" />
                    <div>Tdarr migration import is currently unavailable on this server.</div>
                  </div>
                )}

                {/* Source cards */}
                <div className="space-y-2.5">
                  <div className="flex items-center justify-between">
                    <div className="text-xs font-semibold text-slate-200">Select a Tdarr source</div>
                    {statusQuery.isLoading && (
                      <span className="inline-flex items-center gap-1.5 text-[11px] text-slate-400">
                        <Loader2 className="h-3 w-3 animate-spin text-cyan-400" />
                        Checking server…
                      </span>
                    )}
                  </div>

                  <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
                    {/* Source: Local */}
                    <SourceCard
                      selected={selectedSource === 'local'}
                      disabled={busy || !statusQuery.data?.local}
                      onSelect={() => {
                        setSelectedSource('local');
                        setUserChoseSource(true);
                        setPreviewError(null);
                      }}
                      icon={<HardDrive className="h-4 w-4 text-emerald-400" />}
                      title="Local Backup"
                      badge={
                        statusQuery.data?.local ? (
                          <Badge variant="emerald">Detected</Badge>
                        ) : (
                          <Badge variant="neutral">Not detected</Badge>
                        )
                      }
                      description="Auto-detects the latest local Tdarr backup archive available on this Helm server."
                    />

                    {/* Source: Upload */}
                    <SourceCard
                      disabled={busy}
                      selected={selectedSource === 'upload'}
                      onSelect={() => {
                        setSelectedSource('upload');
                        setUserChoseSource(true);
                        setPreviewError(null);
                      }}
                      icon={<FileArchive className="h-4 w-4 text-cyan-400" />}
                      title="Upload Backup"
                      badge={<Badge variant="cyan">ZIP / JSON · 32 MiB</Badge>}
                      description="Upload a Tdarr backup .zip archive or .json export from your computer."
                    />

                    {/* Source: Remote Server */}
                    <SourceCard
                      disabled={busy}
                      selected={selectedSource === 'server'}
                      onSelect={() => {
                        setSelectedSource('server');
                        setUserChoseSource(true);
                        setPreviewError(null);
                      }}
                      icon={<Server className="h-4 w-4 text-violet-400" />}
                      title="Remote Server"
                      badge={<Badge variant="violet">Env-configured</Badge>}
                      description="Reads library config from the server configured via HELM_TDARR_URL (and optional HELM_TDARR_API_KEY)."
                    />
                  </div>

                  {/* Upload dropzone when upload source selected */}
                  {selectedSource === 'upload' && (
                    <div
                      onDragOver={(e) => {
                        e.preventDefault();
                        setDragActive(true);
                      }}
                      onDragLeave={() => setDragActive(false)}
                      onDrop={(e) => {
                        e.preventDefault();
                        setDragActive(false);
                        handleFileSelected(e.dataTransfer.files?.[0] ?? null);
                      }}
                      className={`rounded-xl border border-dashed p-4 transition-colors ${
                        dragActive
                          ? 'border-cyan-400 bg-cyan-500/10'
                          : 'border-slate-700 bg-inset'
                      }`}
                    >
                      <input
                        disabled={busy}
                        ref={fileInputRef}
                        type="file"
                        accept=".zip,.json,application/zip,application/json"
                        className="hidden"
                        onChange={(e) => {
                          handleFileSelected(e.target.files?.[0] ?? null);
                          e.target.value = '';
                        }}
                      />
                      {uploadFile ? (
                        <div className="flex items-center justify-between gap-3 flex-wrap">
                          <div className="flex items-center gap-2.5 min-w-0">
                            <FileArchive className="h-5 w-5 text-cyan-400 shrink-0" />
                            <div className="min-w-0">
                              <div className="font-mono text-xs font-medium text-slate-100 truncate">
                                {uploadFile.name}
                              </div>
                              <div className="text-[11px] text-slate-400">
                                {formatUploadSize(uploadFile.size)} · Ready to preview
                              </div>
                            </div>
                          </div>
                          <div className="flex items-center gap-1.5">
                            <Button
                              size="xs"
                              variant="secondary"
                              disabled={previewing}
                              onClick={() => fileInputRef.current?.click()}
                            >
                              Replace File
                            </Button>
                            <Button
                              size="xs"
                              variant="ghost"
                              disabled={previewing}
                              aria-label="Remove selected file"
                              onClick={() => handleFileSelected(null)}
                            >
                              <X className="h-3.5 w-3.5" />
                            </Button>
                          </div>
                        </div>
                      ) : (
                        <div className="flex flex-col sm:flex-row items-center justify-between gap-3">
                          <div className="flex items-center gap-2.5">
                            <Upload className="h-5 w-5 text-slate-400 shrink-0" />
                            <div>
                              <div className="text-xs font-medium text-slate-200">
                                Drop a Tdarr backup <span className="font-mono">.zip</span> or{' '}
                                <span className="font-mono">.json</span> file here
                              </div>
                              <div className="text-[11px] text-slate-400">
                                Maximum raw file size: 32 MiB. Sent as raw base64 for server-side
                                preview.
                              </div>
                            </div>
                          </div>
                          <Button
                            size="xs"
                            variant="secondary"
                            onClick={() => fileInputRef.current?.click()}
                          >
                            <Upload className="h-3.5 w-3.5" />
                            Choose File
                          </Button>
                        </div>
                      )}
                      {uploadError && (
                        <div
                          role="alert"
                          className="mt-2.5 rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-[11px] text-rose-200"
                        >
                          {uploadError}
                        </div>
                      )}
                    </div>
                  )}

                  {/* Remote server note */}
                  {selectedSource === 'server' && (
                    <div className="rounded-xl border border-slate-800 bg-inset px-3.5 py-2.5 text-[11px] text-slate-400 space-y-1">
                      <div>
                        Uses the server-side environment variables{' '}
                        <code className="text-slate-200">HELM_TDARR_URL</code> and optional{' '}
                        <code className="text-slate-200">HELM_TDARR_API_KEY</code>. Credentials are
                        never entered in the browser or stored in Helm.
                      </div>
                    </div>
                  )}
                </div>

                {/* Preview error */}
                {previewError && (
                  <div
                    role="alert"
                    className="flex items-start gap-2 rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 text-rose-200"
                  >
                    <XCircle className="h-4 w-4 shrink-0 mt-0.5 text-rose-400" />
                    <div className="min-w-0 break-words">
                      <div className="font-semibold">Preview failed</div>
                      <div className="text-[11px] text-rose-200/90 mt-0.5">{previewError}</div>
                    </div>
                  </div>
                )}

                {/* Action buttons */}
                <div className="flex items-center justify-end gap-2 pt-1">
                  <Button variant="ghost" disabled={busy} onClick={handleRequestClose}>
                    Cancel
                  </Button>
                  <Button
                    variant="primary"
                    disabled={
                      busy ||
                      statusUnavailable ||
                      (selectedSource === 'local' && !statusQuery.data?.local) ||
                      (selectedSource === 'upload' && !uploadFile)
                    }
                    onClick={() => runPreview()}
                  >
                    {previewing ? (
                      <>
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                        Analyzing Tdarr source…
                      </>
                    ) : (
                      <>
                        <FolderInput className="h-3.5 w-3.5" />
                        Preview Import
                      </>
                    )}
                  </Button>
                </div>

                {/* Previous import batches & Undo */}
                {batches.length > 0 && (
                  <div className="border-t border-slate-800/80 pt-4 space-y-2.5">
                    <div className="flex items-center justify-between gap-2 flex-wrap">
                      <div>
                        <div className="text-xs font-semibold text-slate-200">
                          Previous Tdarr Imports
                        </div>
                        <div className="text-[11px] text-slate-400">
                          Undo removes a batch&apos;s imported libraries only if they remain
                          untouched.
                        </div>
                      </div>
                      <Badge variant="neutral">{batches.length} batch{batches.length === 1 ? '' : 'es'}</Badge>
                    </div>

                    {undoError && (
                      <div
                        role="alert"
                        className="flex items-start gap-2 rounded-lg border border-rose-500/40 bg-rose-500/10 p-2.5 text-rose-200"
                      >
                        <XCircle className="h-4 w-4 shrink-0 mt-0.5 text-rose-400" />
                        <div className="min-w-0 break-words">{undoError}</div>
                      </div>
                    )}

                    <div className="space-y-2 max-h-48 overflow-y-auto pr-1">
                      {batches.map((batch) => (
                        <BatchRow
                          key={batch.id}
                          batch={batch}
                          confirming={confirmUndoId === batch.id}
                          undoing={undoingId === batch.id}
                          disabled={busy}
                          onRequestConfirm={() => {
                            setUndoError(null);
                            setConfirmUndoId(batch.id);
                          }}
                          onCancelConfirm={() => setConfirmUndoId(null)}
                          onConfirmUndo={() => handleUndo(batch.id)}
                        />
                      ))}
                    </div>
                  </div>
                )}
              </div>
            )}

            {/* STEP 2: PREVIEW & PATH EDITING */}
            {step === 'preview' && preview && (
              <div className="space-y-4">
                {/* Summary & toolbar */}
                <div className="flex items-center justify-between gap-2 flex-wrap">
                  <div className="flex items-center gap-1.5 flex-wrap">
                    <Button
                      size="xs"
                      variant="ghost"
                      disabled={busy}
                      onClick={() => {
                        previewReqRef.current += 1;
                        setApplyError(null);
                        setStep('source');
                      }}
                    >
                      <ArrowLeft className="h-3.5 w-3.5" />
                      Change Source
                    </Button>
                    {preview.flowCount > 0 && (
                      <Badge
                        variant="violet"
                        className="font-mono"
                      >
                        {preview.flowCount} Tdarr {preview.flowCount === 1 ? 'flow' : 'flows'} detected (code not imported)
                      </Badge>
                    )}
                  </div>
                  <div className="flex items-center gap-1.5 flex-wrap">
                    <Button
                      size="xs"
                      variant="secondary"
                      disabled={busy || summary.ready + summary.review === 0}
                      onClick={() => setDrafts((prev) => selectCompatibleOnly(preview.items, prev))}
                    >
                      Select Compatible
                    </Button>
                    <Button
                      size="xs"
                      variant="ghost"
                      disabled={busy || summary.selectedCount === 0}
                      onClick={() => setDrafts((prev) => clearAllSelections(preview.items, prev))}
                    >
                      Clear Selection
                    </Button>
                  </div>
                </div>

                {/* Token expired banner */}
                {tokenExpired && (
                  <div
                    role="alert"
                    className="flex items-center justify-between gap-3 rounded-xl border border-rose-500/40 bg-rose-500/10 px-3.5 py-2.5 text-rose-200"
                  >
                    <div className="flex items-center gap-2">
                      <Clock className="h-4 w-4 text-rose-400 shrink-0" />
                      <span>
                        Preview token expired (15-minute limit). Refresh the preview to generate a
                        new token before applying.
                      </span>
                    </div>
                    <Button size="xs" variant="secondary" disabled={previewing} onClick={() => runPreview({ preserveDrafts: true })}>
                      <RefreshCw className={`h-3.5 w-3.5 ${previewing ? 'animate-spin' : ''}`} />
                      Refresh Preview
                    </Button>
                  </div>
                )}

                {/* Filter tabs */}
                <div className="flex items-center gap-1.5 flex-wrap">
                  <FilterChip
                    active={categoryFilter === 'all'}
                    label={`All (${summary.total})`}
                    onClick={() => setCategoryFilter('all')}
                  />
                  <FilterChip
                    active={categoryFilter === 'ready'}
                    label={`Ready (${summary.ready})`}
                    accent="emerald"
                    onClick={() => setCategoryFilter('ready')}
                  />
                  <FilterChip
                    active={categoryFilter === 'review'}
                    label={`Review (${summary.review})`}
                    accent="amber"
                    onClick={() => setCategoryFilter('review')}
                  />
                  <FilterChip
                    active={categoryFilter === 'blocked'}
                    label={`Blocked (${summary.blocked})`}
                    accent="rose"
                    onClick={() => setCategoryFilter('blocked')}
                  />
                  <FilterChip
                    active={categoryFilter === 'duplicate'}
                    label={`Duplicate (${summary.duplicate})`}
                    onClick={() => setCategoryFilter('duplicate')}
                  />
                </div>

                {/* Items list */}
                {preview.items.length === 0 ? (
                  <EmptyState
                    icon={<FolderInput className="h-5 w-5" />}
                    title="No libraries found"
                    description="The selected Tdarr source did not contain any importable library definitions."
                    action={
                      <Button variant="secondary" onClick={() => setStep('source')}>
                        Choose Another Source
                      </Button>
                    }
                  />
                ) : filteredItems.length === 0 ? (
                  <div className="rounded-xl border border-slate-800 bg-inset py-8 text-center text-slate-400">
                    No libraries match the selected filter.
                  </div>
                ) : (
                  <div className="space-y-3 max-h-[46vh] overflow-y-auto pr-1">
                    {filteredItems.map((item) => {
                      const draft = drafts[item.id];
                      if (!draft) return null;
                      return (
                        <PreviewItemCard
                          key={item.id}
                          item={item}
                          draft={draft}
                          disabled={busy}
                          onToggleCompatible={() =>
                            updateDraft(item.id, (prev) => toggleCompatibleSelection(item, prev))
                          }
                          onToggleBlocker={(blockerIdx) =>
                            updateDraft(item.id, (prev) => toggleBlockerOptIn(item, prev, blockerIdx))
                          }
                          onChangeDraft={(next) =>
                            setDrafts((prev) => ({ ...prev, [item.id]: next }))
                          }
                          onResetPaths={() =>
                            updateDraft(item.id, (prev) => resetItemPaths(item, prev))
                          }
                          onOpenPicker={setPickerTarget}
                        />
                      );
                    })}
                  </div>
                )}

                {/* Safety summary strip */}
                <div className="rounded-xl border border-slate-800 bg-inset px-3.5 py-2.5 text-[11px] text-slate-400 flex items-start gap-2">
                  <ShieldCheck className="h-4 w-4 text-emerald-400 shrink-0 mt-0.5" />
                  <span>
                    Imported libraries will be created <strong>paused</strong> with{' '}
                    <strong>manual staging</strong>, no automatic folder watch, and no startup
                    scan. Media files on disk are not touched; no Tdarr code, workers, history, or
                    credentials are imported.
                  </span>
                </div>

                {/* Apply error */}
                {applyError && (
                  <div
                    role="alert"
                    className="flex items-start justify-between gap-3 rounded-xl border border-rose-500/40 bg-rose-500/10 p-3 text-rose-200"
                  >
                    <div className="flex items-start gap-2 min-w-0">
                      <XCircle className="h-4 w-4 shrink-0 mt-0.5 text-rose-400" />
                      <div className="min-w-0 break-words">
                        <div className="font-semibold">Import failed</div>
                        <div className="text-[11px] text-rose-200/90 mt-0.5">{applyError}</div>
                      </div>
                    </div>
                    <Button
                      size="xs"
                      variant="secondary"
                      disabled={previewing || applying}
                      onClick={() => runPreview({ preserveDrafts: true })}
                    >
                      Refresh Preview
                    </Button>
                  </div>
                )}

                {/* Footer bar */}
                <div className="flex items-center justify-between gap-3 flex-wrap border-t border-slate-800 pt-3">
                  <div className="text-[11px] text-slate-400">
                    {summary.selectedCount === 0 ? (
                      <span>No libraries selected for import.</span>
                    ) : (
                      <span>
                        <strong className="text-slate-100">{summary.selectedCount}</strong>{' '}
                        {summary.selectedCount === 1 ? 'library' : 'libraries'} selected
                        {summary.selectedCompatible > 0 && ` · ${summary.selectedCompatible} compatible`}
                        {summary.selectedSettingsOnly > 0 &&
                          ` · ${summary.selectedSettingsOnly} settings-only`}
                        {summary.invalidSelectedIds.length > 0 && (
                          <span className="text-rose-300">
                            {' '}
                            · {summary.invalidSelectedIds.length} missing required paths
                          </span>
                        )}
                      </span>
                    )}
                  </div>
                  <div className="flex items-center gap-2">
                    <Button variant="ghost" disabled={busy} onClick={handleRequestClose}>
                      Cancel
                    </Button>
                    <Button
                      variant="primary"
                      disabled={
                        busy ||
                        tokenExpired ||
                        summary.selectedCount === 0 ||
                        summary.invalidSelectedIds.length > 0
                      }
                      onClick={handleApply}
                    >
                      {applying ? (
                        <>
                          <Loader2 className="h-3.5 w-3.5 animate-spin" />
                          Importing…
                        </>
                      ) : (
                        <>
                          <FolderInput className="h-3.5 w-3.5" />
                          Import {summary.selectedCount}{' '}
                          {summary.selectedCount === 1 ? 'Library' : 'Libraries'}
                        </>
                      )}
                    </Button>
                  </div>
                </div>
              </div>
            )}

            {/* STEP 3: COMPLETE */}
            {step === 'complete' && appliedBatch && (
              <div className="space-y-4">
                <div
                  className={`rounded-xl border p-4 space-y-3 ${
                    appliedBatch.undone
                      ? 'border-slate-700 bg-inset'
                      : 'border-emerald-500/35 bg-emerald-500/10'
                  }`}
                >
                  <div className="flex items-start justify-between gap-3 flex-wrap">
                    <div className="flex items-start gap-2.5">
                      {appliedBatch.undone ? (
                        <RotateCcw className="h-5 w-5 text-slate-400 shrink-0 mt-0.5" />
                      ) : (
                        <CheckCircle2 className="h-5 w-5 text-emerald-400 shrink-0 mt-0.5" />
                      )}
                      <div>
                        <div className="text-sm font-semibold text-slate-100">
                          {appliedBatch.undone
                            ? 'Tdarr import batch undone'
                            : `Imported ${appliedBatch.names.length} ${
                                appliedBatch.names.length === 1 ? 'library' : 'libraries'
                              } from Tdarr`}
                        </div>
                        <div className="text-[11px] text-slate-400 mt-0.5 font-mono">
                          Batch {appliedBatch.id} · {formatTimestamp(appliedBatch.createdAt)}
                        </div>
                      </div>
                    </div>
                    <Badge variant={appliedBatch.undone ? 'neutral' : 'emerald'}>
                      {appliedBatch.undone ? 'Undone' : 'Paused & Staged'}
                    </Badge>
                  </div>

                  {appliedBatch.names.length > 0 && (
                    <div className="flex flex-wrap gap-1.5">
                      {appliedBatch.names.map((name) => (
                        <Badge key={name} variant="neutral" className="font-mono">
                          {name}
                        </Badge>
                      ))}
                    </div>
                  )}

                  {!appliedBatch.undone && (
                    <ul className="space-y-1 text-[11px] text-slate-300 border-t border-emerald-500/20 pt-2.5">
                      <li>• All imported libraries start <strong>paused</strong> so you can review settings first.</li>
                      <li>• <strong>Manual staging</strong> is enabled; automatic folder watch and startup scan are off.</li>
                      <li>• Media files on disk were not modified, and no Tdarr code, workers, history, or credentials were imported.</li>
                    </ul>
                  )}
                </div>

                {/* Immediate undo option */}
                {!appliedBatch.undone && (
                  <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2">
                    <div className="flex items-center justify-between gap-3 flex-wrap">
                      <div>
                        <div className="text-xs font-medium text-slate-200">Need to roll back?</div>
                        <div className="text-[11px] text-slate-400">
                          Undo removes these imported libraries only while they remain untouched.
                        </div>
                      </div>
                      {confirmUndoId === appliedBatch.id ? (
                        <div className="flex items-center gap-1.5">
                          <Button
                            size="xs"
                            variant="ghost"
                            disabled={undoingId !== null}
                            onClick={() => setConfirmUndoId(null)}
                          >
                            Cancel
                          </Button>
                          <Button
                            size="xs"
                            variant="danger"
                            disabled={undoingId !== null}
                            onClick={() => handleUndo(appliedBatch.id)}
                          >
                            {undoingId === appliedBatch.id ? (
                              <>
                                <Loader2 className="h-3 w-3 animate-spin" />
                                Undoing…
                              </>
                            ) : (
                              'Confirm Undo'
                            )}
                          </Button>
                        </div>
                      ) : (
                        <Button
                          size="xs"
                          variant="danger"
                          disabled={busy}
                          onClick={() => {
                            setUndoError(null);
                            setConfirmUndoId(appliedBatch.id);
                          }}
                        >
                          <RotateCcw className="h-3.5 w-3.5" />
                          Undo Import
                        </Button>
                      )}
                    </div>
                    {undoError && (
                      <div
                        role="alert"
                        className="rounded-lg border border-rose-500/40 bg-rose-500/10 p-2.5 text-[11px] text-rose-200 break-words"
                      >
                        {undoError}
                      </div>
                    )}
                  </div>
                )}

                <div className="flex items-center justify-end gap-2 border-t border-slate-800 pt-3">
                  <Button
                    variant="secondary"
                    disabled={busy}
                    onClick={() => {
                      previewRef.current = null;
                      setPreview(null);
                      setAppliedBatch(null);
                      setApplyError(null);
                      setPreviewError(null);
                      setUndoError(null);
                      setStep('source');
                      void statusQuery.refetch();
                    }}
                  >
                    Import Another
                  </Button>
                  <Button variant="primary" disabled={busy} onClick={handleRequestClose}>
                    Done
                  </Button>
                </div>
              </div>
            )}
          </div>
        )}
      </Modal>

      <DirectoryPickerModal
        open={pickerTarget !== null}
        initialPath={pickerTarget?.initial}
        title={
          pickerTarget?.kind === 'cache'
            ? 'Select Cache Directory'
            : pickerTarget?.kind === 'output'
              ? 'Select Output Directory'
              : 'Select Source Directory'
        }
        onClose={() => setPickerTarget(null)}
        onSelect={(selectedPath) => {
          if (!pickerTarget) return;
          updateDraft(pickerTarget.itemId, (prev) => {
            if (pickerTarget.kind === 'source') {
              const nextSources = [...prev.sourcePaths];
              nextSources[pickerTarget.idx] = selectedPath;
              return { ...prev, sourcePaths: nextSources };
            }
            if (pickerTarget.kind === 'cache') {
              return { ...prev, cacheDir: selectedPath };
            }
            return { ...prev, outputDir: selectedPath };
          });
          setPickerTarget(null);
        }}
      />
    </>
  );
}

function StepPill({
  number,
  label,
  active,
  done,
}: {
  number: number;
  label: string;
  active: boolean;
  done: boolean;
}) {
  return (
    <span
      className={`inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 border ${
        active
          ? 'border-cyan-500/50 bg-cyan-500/15 text-cyan-200'
          : done
            ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-300'
            : 'border-slate-800 bg-inset text-slate-500'
      }`}
    >
      <span className="font-mono text-[10px]">{number}</span>
      <span>{label}</span>
    </span>
  );
}

function SourceCard({
  selected,
  disabled,
  onSelect,
  icon,
  title,
  badge,
  description,
}: {
  selected: boolean;
  disabled?: boolean;
  onSelect: () => void;
  icon: React.ReactNode;
  title: string;
  badge: React.ReactNode;
  description: string;
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onSelect}
      aria-pressed={selected}
      className={`text-left rounded-xl border p-3.5 space-y-2 transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed ${
        selected
          ? 'border-cyan-500/60 bg-cyan-500/10'
          : 'border-slate-800 bg-inset hover:border-slate-700'
      }`}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="inline-flex items-center gap-1.5 font-semibold text-slate-100">
          {icon}
          {title}
        </span>
        {badge}
      </div>
      <p className="text-[11px] text-slate-400 leading-relaxed">{description}</p>
    </button>
  );
}

function FilterChip({
  active,
  label,
  accent,
  onClick,
}: {
  active: boolean;
  label: string;
  accent?: 'emerald' | 'amber' | 'rose';
  onClick: () => void;
}) {
  const activeStyle =
    accent === 'emerald'
      ? 'border-emerald-500/50 bg-emerald-500/15 text-emerald-200'
      : accent === 'amber'
        ? 'border-amber-500/50 bg-amber-500/15 text-amber-200'
        : accent === 'rose'
          ? 'border-rose-500/50 bg-rose-500/15 text-rose-200'
          : 'border-cyan-500/50 bg-cyan-500/15 text-cyan-200';
  return (
    <button
      type="button"
      onClick={onClick}
      className={`rounded-lg border px-2.5 py-1 text-[11px] font-medium transition-colors cursor-pointer ${
        active
          ? activeStyle
          : 'border-slate-800 bg-inset text-slate-400 hover:border-slate-700 hover:text-slate-200'
      }`}
    >
      {label}
    </button>
  );
}

function BatchRow({
  batch,
  confirming,
  undoing,
  disabled,
  onRequestConfirm,
  onCancelConfirm,
  onConfirmUndo,
}: {
  batch: TdarrImportBatch;
  confirming: boolean;
  undoing: boolean;
  disabled: boolean;
  onRequestConfirm: () => void;
  onCancelConfirm: () => void;
  onConfirmUndo: () => void;
}) {
  return (
    <div className="flex items-center justify-between gap-3 rounded-xl border border-slate-800 bg-inset px-3 py-2.5 flex-wrap">
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-2 flex-wrap">
          <span className="font-medium text-slate-200 truncate">
            {batch.names.length > 0 ? batch.names.join(', ') : `Batch ${batch.id}`}
          </span>
          <Badge variant="neutral" className="font-mono">
            {batch.names.length} {batch.names.length === 1 ? 'library' : 'libraries'}
          </Badge>
          {batch.undone && <Badge variant="neutral">Undone</Badge>}
        </div>
        <div className="text-[10.5px] font-mono text-slate-500 mt-0.5">
          {formatTimestamp(batch.createdAt)} · {batch.id}
        </div>
      </div>

      {!batch.undone && (
        <div className="flex items-center gap-1.5 shrink-0">
          {confirming ? (
            <>
              <Button size="xs" variant="ghost" disabled={undoing} onClick={onCancelConfirm}>
                Cancel
              </Button>
              <Button size="xs" variant="danger" disabled={undoing} onClick={onConfirmUndo}>
                {undoing ? (
                  <>
                    <Loader2 className="h-3 w-3 animate-spin" />
                    Undoing…
                  </>
                ) : (
                  'Confirm Undo'
                )}
              </Button>
            </>
          ) : (
            <Button size="xs" variant="secondary" disabled={disabled} onClick={onRequestConfirm}>
              <RotateCcw className="h-3 w-3" />
              Undo
            </Button>
          )}
        </div>
      )}
    </div>
  );
}

function PreviewItemCard({
  item,
  draft,
  disabled,
  onToggleCompatible,
  onToggleBlocker,
  onChangeDraft,
  onResetPaths,
  onOpenPicker,
}: {
  item: TdarrPreviewItem;
  draft: TdarrItemDraft;
  disabled: boolean;
  onToggleCompatible: () => void;
  onToggleBlocker: (blockerIdx: number) => void;
  onChangeDraft: (next: TdarrItemDraft) => void;
  onResetPaths: () => void;
  onOpenPicker: (target: PickerTarget) => void;
}) {
  const category = classifyTdarrItem(item);
  const included = isItemImportable(item, draft);
  const modified = arePathsModified(item, draft);
  const pathErrors = included ? validateSelectedItemPaths(draft, item.requiresOutput) : [];

  const borderClass =
    category === 'duplicate'
      ? 'border-slate-800/70 bg-inset/60 opacity-75'
      : included
        ? category === 'blocked'
          ? 'border-amber-500/45 bg-inset'
          : 'border-cyan-500/45 bg-inset'
        : 'border-slate-800 bg-inset/70';

  return (
    <div className={`rounded-xl border p-3.5 space-y-3 transition-colors ${borderClass}`}>
      {/* Header row */}
      <div className="flex items-start justify-between gap-3 flex-wrap">
        <div className="flex items-start gap-2.5 min-w-0">
          {category === 'ready' || category === 'review' ? (
            <input
              type="checkbox"
              checked={included}
              disabled={disabled}
              aria-label={`Select library ${item.name}`}
              onChange={onToggleCompatible}
              className="mt-0.5 h-4 w-4 rounded border-slate-600 accent-cyan-500 cursor-pointer"
            />
          ) : category === 'duplicate' ? (
            <input
              type="checkbox"
              checked={false}
              disabled
              aria-label={`Duplicate library ${item.name} cannot be imported`}
              className="mt-0.5 h-4 w-4 rounded border-slate-700 opacity-50 cursor-not-allowed"
            />
          ) : (
            <ShieldAlert
              className={`mt-0.5 h-4 w-4 shrink-0 ${
                included ? 'text-amber-400' : 'text-rose-400'
              }`}
              aria-hidden
            />
          )}

          <div className="min-w-0">
            <div className="flex items-center gap-2 flex-wrap">
              <span className="text-xs font-semibold text-slate-100">{item.name}</span>
              {category === 'ready' && <Badge variant="emerald">Ready</Badge>}
              {category === 'review' && <Badge variant="amber">Review</Badge>}
              {category === 'blocked' && <Badge variant="rose">Blocked</Badge>}
              {category === 'duplicate' && <Badge variant="neutral">Duplicate</Badge>}

              {category === 'duplicate' ? (
                <Badge variant="neutral">Cannot import</Badge>
              ) : category === 'blocked' ? (
                included ? (
                  <Badge variant="amber">Settings only · Processing disabled</Badge>
                ) : (
                  <Badge variant="neutral">
                    {draft.acknowledgedBlockers.length}/{item.blockers.length} blockers opted in
                  </Badge>
                )
              ) : (
                <>
                  <Badge variant={item.processing ? 'cyan' : 'neutral'}>Transcoding {item.processing ? 'on' : 'off'}</Badge>
                  <Badge variant={item.healthChecks ? 'cyan' : 'neutral'}>Health checks {item.healthChecks ? 'on' : 'off'}</Badge>
                </>
              )}

              {modified && category !== 'duplicate' && <Badge variant="violet">Paths edited</Badge>}
            </div>
            <div className="text-[10.5px] font-mono text-slate-500 mt-0.5">Tdarr ID: {item.id}</div>
          </div>
        </div>

        {modified && category !== 'duplicate' && (
          <Button size="xs" variant="ghost" disabled={disabled} onClick={onResetPaths}>
            <RotateCcw className="h-3 w-3" />
            Reset paths
          </Button>
        )}
      </div>

      {/* Duplicate message */}
      {category === 'duplicate' && (
        <div className="rounded-lg border border-slate-800 bg-panel/60 px-3 py-2 text-[11px] text-slate-400 space-y-1">
          <div>
            A matching library already exists in Helm. Duplicate libraries cannot be imported.
          </div>
          <div className="font-mono text-[10.5px] text-slate-500 truncate">
            Sources: {item.sourcePaths.join(', ') || '—'} · Cache: {item.cacheDir || '—'}
          </div>
        </div>
      )}

      {/* Warnings */}
      {category !== 'duplicate' && item.warnings.length > 0 && (
        <div className="rounded-lg border border-amber-500/35 bg-amber-500/10 p-2.5 space-y-1">
          <div className="flex items-center gap-1.5 text-[11px] font-semibold text-amber-200">
            <AlertTriangle className="h-3.5 w-3.5 text-amber-400 shrink-0" />
            Warnings ({item.warnings.length})
          </div>
          <ul className="space-y-0.5 text-[11px] text-amber-200/90 pl-5 list-disc">
            {item.warnings.map((warning, idx) => (
              <li key={idx}>{warning}</li>
            ))}
          </ul>
        </div>
      )}

      {/* Blockers with explicit per-blocker opt-in for settings-only */}
      {category === 'blocked' && (
        <div className="rounded-lg border border-rose-500/35 bg-rose-500/10 p-3 space-y-2">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <div className="flex items-center gap-1.5 text-[11px] font-semibold text-rose-200">
              <XCircle className="h-3.5 w-3.5 text-rose-400 shrink-0" />
              Blocking issues ({item.blockers.length})
            </div>
            <span className="text-[10.5px] text-rose-200/80">
              Opt in to every blocker below to import settings only (processing disabled)
            </span>
          </div>

          <div className="space-y-1.5">
            {item.blockers.map((blocker, idx) => {
              const checked = draft.acknowledgedBlockers.includes(idx);
              return (
                <label
                  key={idx}
                  className={`flex items-start gap-2 rounded-lg border px-2.5 py-2 text-[11px] cursor-pointer transition-colors ${
                    checked
                      ? 'border-amber-500/40 bg-amber-500/10 text-amber-100'
                      : 'border-rose-500/25 bg-panel/60 text-rose-100 hover:border-rose-500/45'
                  }`}
                >
                  <input
                    type="checkbox"
                    checked={checked}
                    disabled={disabled}
                    onChange={() => onToggleBlocker(idx)}
                    className="mt-0.5 h-3.5 w-3.5 rounded accent-amber-500 cursor-pointer shrink-0"
                  />
                  <span className="leading-snug">
                    <span className="font-medium">Opt in (settings only, processing disabled):</span>{' '}
                    {blocker}
                  </span>
                </label>
              );
            })}
          </div>

          {included && (
            <div className="text-[11px] text-amber-200 flex items-center gap-1.5">
              <CheckCircle2 className="h-3.5 w-3.5 text-amber-400 shrink-0" />
              All blockers acknowledged. This library will be imported with settings only and
              processing disabled.
            </div>
          )}
        </div>
      )}

      {/* Editable per-library paths */}
      {category !== 'duplicate' && (
        <div className="space-y-2.5 border-t border-slate-800/70 pt-2.5">
          {/* Source paths */}
          <div className="space-y-1.5">
            <div className="flex items-center justify-between">
              <label className="text-[11px] font-medium text-slate-400">Source Directories</label>
              <Button
                size="xs"
                variant="ghost"
                disabled={disabled}
                onClick={() =>
                  onChangeDraft({
                    ...draft,
                    sourcePaths: [...draft.sourcePaths, ''],
                  })
                }
              >
                <Plus className="h-3 w-3" />
                Add Path
              </Button>
            </div>
            {draft.sourcePaths.map((srcPath, idx) => (
              <div key={idx} className="flex items-center gap-1.5">
                <Input
                  className="font-mono"
                  placeholder="/media/movies"
                  value={srcPath}
                  disabled={disabled}
                  onChange={(e) => {
                    const next = [...draft.sourcePaths];
                    next[idx] = e.target.value;
                    onChangeDraft({ ...draft, sourcePaths: next });
                  }}
                />
                <Button
                  size="xs"
                  variant="secondary"
                  disabled={disabled}
                  title="Browse server directories"
                  aria-label={`Browse source directory ${idx + 1} for ${item.name}`}
                  onClick={() =>
                    onOpenPicker({
                      itemId: item.id,
                      kind: 'source',
                      idx,
                      initial: srcPath || undefined,
                    })
                  }
                >
                  <Folder className="h-3.5 w-3.5" />
                </Button>
                {draft.sourcePaths.length > 1 && (
                  <Button
                    size="xs"
                    variant="danger"
                    disabled={disabled}
                    title="Remove source path"
                    aria-label={`Remove source directory ${idx + 1} for ${item.name}`}
                    onClick={() =>
                      onChangeDraft({
                        ...draft,
                        sourcePaths: draft.sourcePaths.filter((_, i) => i !== idx),
                      })
                    }
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </Button>
                )}
              </div>
            ))}
          </div>

          {/* Cache & Output directories */}
          <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
            <div>
              <label className="block text-[11px] font-medium text-slate-400 mb-1">
                Cache Directory
              </label>
              <div className="flex items-center gap-1.5">
                <Input
                  className="font-mono"
                  placeholder="/tmp/helm-cache"
                  value={draft.cacheDir}
                  disabled={disabled}
                  onChange={(e) => onChangeDraft({ ...draft, cacheDir: e.target.value })}
                />
                <Button
                  size="xs"
                  variant="secondary"
                  disabled={disabled}
                  title="Browse cache directory"
                  aria-label={`Browse cache directory for ${item.name}`}
                  onClick={() =>
                    onOpenPicker({
                      itemId: item.id,
                      kind: 'cache',
                      initial: draft.cacheDir || undefined,
                    })
                  }
                >
                  <Folder className="h-3.5 w-3.5" />
                </Button>
              </div>
            </div>

            <div>
              <label className="block text-[11px] font-medium text-slate-400 mb-1">
                Output Directory {item.requiresOutput ? '(required)' : '(optional)'}
              </label>
              <div className="flex items-center gap-1.5">
                <Input
                  className="font-mono"
                  placeholder={item.requiresOutput ? 'Separate output folder' : 'Blank for in-place processing'}
                  value={draft.outputDir}
                  disabled={disabled}
                  onChange={(e) => onChangeDraft({ ...draft, outputDir: e.target.value })}
                />
                <Button
                  size="xs"
                  variant="secondary"
                  disabled={disabled}
                  title="Browse output directory"
                  aria-label={`Browse output directory for ${item.name}`}
                  onClick={() =>
                    onOpenPicker({
                      itemId: item.id,
                      kind: 'output',
                      initial: draft.outputDir || undefined,
                    })
                  }
                >
                  <Folder className="h-3.5 w-3.5" />
                </Button>
                {draft.outputDir && (
                  <Button
                    size="xs"
                    variant="ghost"
                    disabled={disabled}
                    title="Clear output directory"
                    aria-label={`Clear output directory for ${item.name}`}
                    onClick={() => onChangeDraft({ ...draft, outputDir: '' })}
                  >
                    <X className="h-3.5 w-3.5" />
                  </Button>
                )}
              </div>
            </div>
          </div>

          {pathErrors.length > 0 && (
            <div
              role="alert"
              className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-2.5 py-1.5 text-[11px] text-rose-200"
            >
              {pathErrors.join(' ')}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
