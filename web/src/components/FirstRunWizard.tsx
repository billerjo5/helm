import { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  AlertTriangle,
  ArrowLeft,
  ArrowRight,
  ArrowRightLeft,
  CheckCircle2,
  Compass,
  Cpu,
  Database,
  FolderSearch,
  HardDrive,
  Layers,
  Loader2,
  Lock,
  RefreshCw,
  RotateCcw,
  Server,
  ShieldCheck,
  Sparkles,
  Wrench,
  X,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type { AuthStatusResponse, WorkerLimits } from '../types/helm';
import {
  TDARR_IMPORT_HASH,
  buildWizardLibrarySeed,
  isTdarrMigrationAvailable,
  resolveBackupListViewState,
  runtimePathStatusLabel,
  shouldWizardCloseOnEscape,
  summarizeExistingData,
  summarizeReadiness,
  type OnboardingStateResponse,
  currentPathChecks,
  needsAdminSetup,
  type CheckedPaths,
  type WizardLibrarySeed,
} from '../lib/onboarding';
import { formatBytes, formatRelativeTime } from '../lib/format';
import { DirectoryPickerModal } from './DirectoryPickerModal';
import { Badge, Button, Input, Panel, Switch } from './ui';
import { useToast } from './Toast';

type WizardStep = 'welcome' | 'readiness' | 'paths' | 'workers' | 'auth' | 'library' | 'restore';

const FRESH_STEPS: { key: WizardStep; label: string }[] = [
  { key: 'readiness', label: 'Tools & GPU' },
  { key: 'paths', label: 'Paths & Cache' },
  { key: 'workers', label: 'Workers' },
  { key: 'auth', label: 'Access & Auth' },
  { key: 'library', label: 'First Library' },
];

export function FirstRunWizard({
  open,
  helpOpen = false,
  reopenedManually = false,
  onboarding,
  authStatus,
  onClose,
  onAuthChanged,
  onNavigate,
  onOpenCreateLibrary,
  onOpenHelp,
}: {
  open: boolean;
  helpOpen?: boolean;
  reopenedManually?: boolean;
  onboarding?: OnboardingStateResponse;
  authStatus?: AuthStatusResponse;
  onClose: () => void;
  onAuthChanged: () => void;
  onNavigate: (tab: string, opts?: { focusSection?: 'backups' }) => void;
  onOpenCreateLibrary: (seed: WizardLibrarySeed) => void;
  onOpenHelp?: (tab: 'guide' | 'console' | 'unraid' | 'tuning') => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const [step, setStep] = useState<WizardStep>('welcome');
  const [busyAction, setBusyAction] = useState(false);

  // Step 1: Tools & GPU redetect
  const [redetecting, setRedetecting] = useState(false);

  // Step 2: Path & Cache checks
  const [sourcePath, setSourcePath] = useState('');
  const [cachePath, setCachePath] = useState(
    () => onboarding?.readiness.paths.find((path) => path.key === 'cacheDir')?.path ?? '/tmp/helm-cache',
  );
  const [checkingPaths, setCheckingPaths] = useState(false);
  const [checks, setChecks] = useState<CheckedPaths | null>(null);
  const { source: sourceCheck, cache: cacheCheck } = currentPathChecks(sourcePath, cachePath, checks);
  const [pickerTarget, setPickerTarget] = useState<'source' | 'cache' | null>(null);

  // Step 3: Workers
  const [workerDraft, setWorkerDraft] = useState<Partial<WorkerLimits>>({});
  const [pauseChange, setPauseChange] = useState<boolean>();
  const [savingWorkers, setSavingWorkers] = useState(false);
  const [workersSaved, setWorkersSaved] = useState(false);

  // Step 4: Auth choice
  const [authChoice, setAuthChoice] = useState<'open' | 'local'>('open');
  const [adminUser, setAdminUser] = useState('admin');
  const [adminPass, setAdminPass] = useState('');
  const [adminPassConfirm, setAdminPassConfirm] = useState('');
  const [authError, setAuthError] = useState<string | null>(null);
  const [enablingAuth, setEnablingAuth] = useState(false);

  // Restore path
  const [includeAuthOnRestore, setIncludeAuthOnRestore] = useState(false);
  const [restoringName, setRestoringName] = useState<string | null>(null);
  const [restoreDone, setRestoreDone] = useState<{
    name: string;
    restoredTables: number;
    safetyBackup: string;
  } | null>(null);

  const saving = busyAction || enablingAuth || savingWorkers || restoringName !== null;

  // Close on Escape only when this wizard is the top-most overlay
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (
        e.key === 'Escape' &&
        shouldWizardCloseOnEscape({ pickerOpen: pickerTarget !== null, helpOpen, saving })
      ) {
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, pickerTarget, helpOpen, onClose, saving]);

  // Older or standalone builds may not include the importer.
  const { data: tdarrStatus, isLoading: tdarrLoading } = useQuery({
    queryKey: ['tdarr-status'],
    queryFn: helmApi.tdarrStatus,
    enabled: open,
    retry: false,
    staleTime: 30_000,
  });

  // Load backups when user enters the Restore path
  const {
    data: backups,
    isLoading: backupsLoading,
    isFetching: backupsFetching,
    isError: backupsError,
    error: backupsErrorObj,
    refetch: refetchBackups,
  } = useQuery({
    queryKey: ['system-backups'],
    queryFn: helmApi.listBackups,
    enabled: open && step === 'restore',
    retry: false,
  });

  if (!open || !onboarding) return null;

  const backupListView = resolveBackupListViewState({
    isLoading: backupsLoading,
    isError: backupsError,
    error: backupsErrorObj,
    backups,
  });

  const tdarrAvailable = isTdarrMigrationAvailable(tdarrStatus);
  const readiness = onboarding.readiness;
  const readinessSummary = summarizeReadiness(readiness);
  const existingItems = summarizeExistingData(onboarding.existingDataSummary);
  const embeddedNode = readiness.workers.embeddedNode;
  const isAuthAlreadyActive = Boolean(authStatus?.authEnabled && authStatus?.hasUsers);
  const pendingAdmin = needsAdminSetup(authChoice, isAuthAlreadyActive);
  const workerPaused = pauseChange ?? embeddedNode?.paused ?? false;
  const hasUsersAuthPaused = Boolean(!authStatus?.authEnabled && authStatus?.hasUsers);

  const persistOnboarding = async (
    action: 'complete' | 'skip',
    selectedPath?: 'fresh' | 'tdarr_migrate' | 'restore_backup',
  ) => {
    setBusyAction(true);
    try {
      const updated = await helmApi.updateOnboarding({ action, selectedPath });
      qc.setQueryData(['system-onboarding'], updated);
      qc.invalidateQueries({ queryKey: ['system-onboarding'] });
      return true;
    } catch (e) {
      notify(
        'error',
        'Failed to save onboarding state',
        e instanceof Error ? e.message : undefined,
      );
      return false;
    } finally {
      setBusyAction(false);
    }
  };

  const handleSkip = async () => {
    const ok = await persistOnboarding('skip');
    if (ok) {
      notify('info', 'First-run setup skipped', 'You can reopen the Setup Wizard anytime in Settings.');
      onClose();
    }
  };

  const handleChooseTdarrMigrate = async () => {
    if (!tdarrAvailable || saving) return;
    if (!(await persistOnboarding('complete', 'tdarr_migrate'))) return;
    onClose();
    window.location.hash = TDARR_IMPORT_HASH;
  };

  const handleRedetectTools = async () => {
    if (!embeddedNode) return;
    setRedetecting(true);
    try {
      await helmApi.redetectNode(embeddedNode.id);
      await qc.invalidateQueries({ queryKey: ['system-onboarding'] });
      await qc.invalidateQueries({ queryKey: ['capabilities'] });
      notify('success', 'Hardware and media tools re-detected');
    } catch (e) {
      notify('error', 'Re-detection failed', e instanceof Error ? e.message : undefined);
    } finally {
      setRedetecting(false);
    }
  };

  const handleCheckPaths = async () => {
    const src = sourcePath.trim();
    const cache = cachePath.trim();
    if (!src && !cache) {
      notify('error', 'Enter a media source folder or cache folder to check');
      return;
    }
    setChecks(null);
    setCheckingPaths(true);
    try {
      const [srcRes, cacheRes] = await Promise.all([
        src
          ? helmApi.checkOnboardingPath({
              path: src,
              role: 'source',
              comparePath: cache || undefined,
            })
          : Promise.resolve(null),
        cache
          ? helmApi.checkOnboardingPath({
              path: cache,
              role: 'cache',
              comparePath: src || undefined,
            })
          : Promise.resolve(null),
      ]);
      setChecks({ source: srcRes, cache: cacheRes });
    } catch (e) {
      notify('error', 'Path check failed', e instanceof Error ? e.message : undefined);
    } finally {
      setCheckingPaths(false);
    }
  };

  const handleSaveWorkers = async () => {
    if (!embeddedNode || savingWorkers) return;
    setSavingWorkers(true);
    try {
      await helmApi.updateNode(embeddedNode.id, {
        workerLimits: Object.keys(workerDraft).length ? workerDraft : undefined,
        paused: pauseChange,
      });
      qc.invalidateQueries({ queryKey: ['nodes'] });
      await qc.invalidateQueries({ queryKey: ['system-onboarding'] });
      setWorkerDraft({});
      setPauseChange(undefined);
      setWorkersSaved(true);
      notify('success', 'Embedded worker limits updated');
    } catch (e) {
      notify('error', 'Failed to save worker settings', e instanceof Error ? e.message : undefined);
    } finally {
      setSavingWorkers(false);
    }
  };

  const handleEnableLocalAuth = async (e: React.FormEvent) => {
    e.preventDefault();
    setAuthError(null);
    if (!adminUser.trim() || adminPass.length < 8) {
      setAuthError('Enter an administrator username and a password of at least 8 characters.');
      return;
    }
    if (adminPass !== adminPassConfirm) {
      setAuthError('Password and confirmation do not match.');
      return;
    }
    setEnablingAuth(true);
    try {
      await helmApi.authSetup(adminUser.trim(), adminPass);
      setAdminPass('');
      setAdminPassConfirm('');
      notify('success', 'Local authentication enabled', `Signed in as ${adminUser.trim()}`);
      onAuthChanged();
      await qc.invalidateQueries({ queryKey: ['system-onboarding'] });
    } catch (err) {
      setAuthError(err instanceof Error ? err.message : 'Failed to enable authentication');
    } finally {
      setEnablingAuth(false);
    }
  };

  const handleOpenLibraryCreator = async () => {
    if (pendingAdmin || saving) return;
    const ok = await persistOnboarding('complete', 'fresh');
    if (!ok) return;
    const seed = buildWizardLibrarySeed({
      sourcePath: sourceCheck?.ok ? sourceCheck.path : undefined,
      cacheDir: cacheCheck?.ok ? cacheCheck.path : undefined,
    });
    onClose();
    onOpenCreateLibrary(seed);
  };

  const handleFinishToDashboard = async () => {
    if (pendingAdmin || saving) return;
    const ok = await persistOnboarding('complete', 'fresh');
    if (!ok) return;
    notify('success', 'Helm setup complete');
    onClose();
    onNavigate('dashboard');
  };

  const handleRestoreSnapshot = async (name: string) => {
    if (
      !window.confirm(
        `Restore live database from "${name}"?\n\nHelm will automatically capture a pre-restore safety snapshot first. Active jobs must be paused or stopped.${includeAuthOnRestore ? '\n\nThis replaces accounts, API keys and login settings, clears sessions and may disable authentication. Make sure you can sign in with the restored credentials.' : ''}`,
      )
    ) {
      return;
    }
    setRestoringName(name);
    try {
      const res = await helmApi.restoreBackup(name, includeAuthOnRestore);
      setRestoreDone({
        name,
        restoredTables: res.restoredTables,
        safetyBackup: res.safetyBackup,
      });
      await helmApi
        .updateOnboarding({ action: 'complete', selectedPath: 'restore_backup' })
        .catch(() => {});
      notify(
        'success',
        'Helm backup restored',
        `${res.restoredTables} tables restored (safety backup: ${res.safetyBackup})`,
      );
      qc.invalidateQueries();
      onAuthChanged();
    } catch (e) {
      notify('error', 'Backup restore failed', e instanceof Error ? e.message : undefined);
    } finally {
      setRestoringName(null);
    }
  };

  const freshStepIdx = FRESH_STEPS.findIndex((s) => s.key === step);

  const goNextFresh = () => {
    if (freshStepIdx >= 0 && freshStepIdx < FRESH_STEPS.length - 1) {
      setStep(FRESH_STEPS[freshStepIdx + 1].key);
    }
  };

  const goBack = () => {
    if (step === 'restore' || step === 'readiness') {
      setStep('welcome');
      return;
    }
    if (freshStepIdx > 0) {
      setStep(FRESH_STEPS[freshStepIdx - 1].key);
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-hidden={helpOpen || undefined}
      aria-labelledby="helm-first-run-title"
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 backdrop-blur-sm p-3 sm:p-5"
    >
      <div className="w-full max-w-4xl max-h-[90vh] rounded-2xl border border-slate-700/80 bg-panel shadow-2xl flex flex-col overflow-hidden">
        {/* Header */}
        <div className="flex items-center justify-between gap-3 border-b border-slate-800 bg-shell px-5 py-4">
          <div className="flex items-center gap-3 min-w-0">
            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-gradient-to-br from-brand to-brand-end text-on-brand shadow-lg shadow-cyan-950/50">
              <Compass className="h-5 w-5" />
            </div>
            <div className="min-w-0">
              <div className="flex items-center gap-2 flex-wrap">
                <h2
                  id="helm-first-run-title"
                  className="text-sm sm:text-base font-bold tracking-tight text-slate-100"
                >
                  Helm First-Run Setup
                </h2>
                <Badge variant="cyan" className="font-mono">
                  v{readiness.host.version}
                </Badge>
                {readiness.host.inContainer && <Badge variant="neutral">Container</Badge>}
              </div>
              <p className="text-xs text-slate-400 truncate">
                {step === 'welcome'
                  ? 'Choose how you want to initialize this Helm server'
                  : step === 'restore'
                    ? 'Restore an existing Helm SQLite snapshot via transactional live restore'
                    : 'Verify host readiness, cache paths, workers, authentication, and create your first staged library'}
              </p>
            </div>
          </div>
          <button
            type="button"
            disabled={saving}
            onClick={onClose}
            aria-label="Close setup wizard"
            title={reopenedManually ? 'Close' : 'Dismiss for this session'}
            className="rounded-lg p-1.5 text-slate-400 hover:bg-slate-800 hover:text-slate-100 cursor-pointer"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Step Indicator (Start Fresh path) */}
        {freshStepIdx >= 0 && (
          <div className="border-b border-slate-800/80 bg-inset px-5 py-2.5 flex items-center gap-2 overflow-x-auto">
            {FRESH_STEPS.map((item, idx) => {
              const active = item.key === step;
              const completed = idx < freshStepIdx;
              return (
                <button
                  key={item.key}
                  type="button"
                  disabled={saving || (item.key === 'library' && pendingAdmin)}
                  onClick={() => setStep(item.key)}
                  className={`inline-flex items-center gap-1.5 rounded-lg px-2.5 py-1 text-xs font-medium whitespace-nowrap transition-colors cursor-pointer ${
                    active
                      ? 'bg-cyan-500/20 text-cyan-200 border border-cyan-500/40'
                      : completed
                        ? 'text-emerald-300 hover:bg-slate-800/70 border border-transparent'
                        : 'text-slate-400 hover:text-slate-200 hover:bg-slate-800/60 border border-transparent'
                  }`}
                >
                  <span
                    className={`flex h-4 w-4 items-center justify-center rounded-full text-[10px] font-mono ${
                      active
                        ? 'bg-cyan-500 text-on-brand font-bold'
                        : completed
                          ? 'bg-emerald-500/25 text-emerald-300'
                          : 'bg-slate-800 text-slate-400'
                    }`}
                  >
                    {completed ? '✓' : idx + 1}
                  </span>
                  {item.label}
                </button>
              );
            })}
          </div>
        )}

        {/* Body */}
        <div className="flex-1 overflow-y-auto p-5 space-y-4 text-xs">
          {/* STEP: WELCOME */}
          {step === 'welcome' && (
            <>
              {onboarding.hasExistingData && (
                <div className="rounded-xl border border-cyan-500/35 bg-cyan-500/10 px-4 py-3 text-cyan-100 flex items-start gap-2.5">
                  <ShieldCheck className="h-4 w-4 text-cyan-300 shrink-0 mt-0.5" />
                  <div>
                    <div className="font-semibold">Existing Helm installation detected</div>
                    <p className="text-cyan-200/85 mt-0.5">
                      Found {existingItems.join(', ')}. Automatic first-run launch stays suppressed on
                      existing installations, and you can still run readiness checks, migrate, or
                      restore a snapshot from here.
                    </p>
                  </div>
                </div>
              )}

              <div className="grid grid-cols-1 md:grid-cols-3 gap-3.5">
                {/* Path 1: Start Fresh */}
                <button
                  type="button"
                  onClick={() => setStep('readiness')}
                  className="group text-left rounded-xl border border-cyan-500/35 bg-inset hover:border-cyan-400/70 hover:bg-raised p-4 flex flex-col justify-between gap-4 transition-all cursor-pointer focus-visible:outline-2 focus-visible:outline-cyan-400"
                >
                  <div className="space-y-2.5">
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-cyan-500/15 text-cyan-300 border border-cyan-500/30">
                        <Sparkles className="h-4 w-4" />
                      </div>
                      <Badge variant="cyan">Recommended</Badge>
                    </div>
                    <div>
                      <h3 className="text-sm font-semibold text-slate-100 group-hover:text-cyan-200">
                        Start Fresh
                      </h3>
                      <p className="mt-1 text-slate-400 leading-relaxed">
                        Verify FFmpeg, GPU encoders, storage &amp; cache paths, worker limits, and
                        authentication, then create your first library with Staging Mode enabled.
                      </p>
                    </div>
                  </div>
                  <div className="flex items-center justify-between pt-2 border-t border-slate-800/80 text-cyan-300 font-medium">
                    <span>Begin guided setup</span>
                    <ArrowRight className="h-3.5 w-3.5 transition-transform group-hover:translate-x-0.5" />
                  </div>
                </button>

                {/* Path 2: Migrate from Tdarr */}
                <div
                  className={`rounded-xl border p-4 flex flex-col justify-between gap-4 transition-all ${
                    tdarrAvailable
                      ? 'border-violet-500/35 bg-inset hover:border-violet-400/70 hover:bg-raised'
                      : 'border-slate-800 bg-inset/60 opacity-85'
                  }`}
                >
                  <div className="space-y-2.5">
                    <div className="flex items-center justify-between gap-2">
                      <div
                        className={`flex h-9 w-9 items-center justify-center rounded-lg border ${
                          tdarrAvailable
                            ? 'bg-violet-500/15 text-violet-300 border-violet-500/30'
                            : 'bg-slate-800/80 text-slate-400 border-slate-700/80'
                        }`}
                      >
                        <ArrowRightLeft className="h-4 w-4" />
                      </div>
                      {tdarrLoading ? (
                        <Badge variant="neutral">
                          <Loader2 className="h-3 w-3 animate-spin" /> Checking
                        </Badge>
                      ) : tdarrAvailable ? (
                        <Badge variant="violet">Available</Badge>
                      ) : (
                        <Badge variant="neutral">Not included</Badge>
                      )}
                    </div>
                    <div>
                      <h3 className="text-sm font-semibold text-slate-100">Migrate from Tdarr</h3>
                      {tdarrAvailable ? (
                        <p className="mt-1 text-slate-400 leading-relaxed">
                          Preview supported library settings and schedules. Imported libraries start paused.
                          Flows and plugin stacks need to be recreated in Helm.
                        </p>
                      ) : (
                        <p className="mt-1 text-slate-400 leading-relaxed">
                          This build of Helm does not include the Tdarr migration module. Choose{' '}
                          <strong className="text-slate-300">Start Fresh</strong> or{' '}
                          <strong className="text-slate-300">Restore Helm Backup</strong>, or run a
                          build with Tdarr migration enabled.
                        </p>
                      )}
                    </div>
                  </div>
                  <div className="pt-2 border-t border-slate-800/80">
                    <Button
                      variant={tdarrAvailable ? 'secondary' : 'ghost'}
                      size="xs"
                      className="w-full justify-between"
                      disabled={saving || !tdarrAvailable || tdarrLoading}
                      onClick={handleChooseTdarrMigrate}
                    >
                      <span>
                        {tdarrAvailable ? 'Launch Tdarr Migration' : 'Migration unavailable'}
                      </span>
                      <ArrowRight className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>

                {/* Path 3: Restore Helm Backup */}
                <button
                  type="button"
                  onClick={() => setStep('restore')}
                  className="group text-left rounded-xl border border-emerald-500/30 bg-inset hover:border-emerald-400/70 hover:bg-raised p-4 flex flex-col justify-between gap-4 transition-all cursor-pointer focus-visible:outline-2 focus-visible:outline-emerald-400"
                >
                  <div className="space-y-2.5">
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex h-9 w-9 items-center justify-center rounded-lg bg-emerald-500/15 text-emerald-300 border border-emerald-500/30">
                        <Database className="h-4 w-4" />
                      </div>
                      <Badge variant={readiness.backupsCount > 0 ? 'emerald' : 'neutral'}>
                        {readiness.backupsCount} snapshot{readiness.backupsCount === 1 ? '' : 's'}
                      </Badge>
                    </div>
                    <div>
                      <h3 className="text-sm font-semibold text-slate-100 group-hover:text-emerald-200">
                        Restore Helm Backup
                      </h3>
                      <p className="mt-1 text-slate-400 leading-relaxed">
                        Restore libraries, flows, schedules, and history from a Helm SQLite{' '}
                        <code className="font-mono text-slate-300">.db</code> snapshot with an
                        automatic pre-restore safety backup.
                      </p>
                    </div>
                  </div>
                  <div className="flex items-center justify-between pt-2 border-t border-slate-800/80 text-emerald-300 font-medium">
                    <span>Open backup restore</span>
                    <ArrowRight className="h-3.5 w-3.5 transition-transform group-hover:translate-x-0.5" />
                  </div>
                </button>
              </div>

              {/* Quick Host Readiness Snapshot */}
              <Panel className="p-3.5 bg-inset">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-semibold text-slate-200">Quick Host Snapshot</span>
                    <Badge variant={readinessSummary.requiredToolsOk ? 'emerald' : 'rose'}>
                      {readinessSummary.requiredToolsOk
                        ? 'FFmpeg & FFprobe Ready'
                        : `Missing: ${readinessSummary.missingRequiredTools.join(', ')}`}
                    </Badge>
                    <Badge variant={readiness.gpu.hasHardwareAccel ? 'emerald' : 'neutral'}>
                      {readiness.gpu.hasHardwareAccel
                        ? `${readiness.gpu.hwEncoders.length} GPU encoder(s)`
                        : 'CPU encoders'}
                    </Badge>
                    <Badge variant={isAuthAlreadyActive ? 'emerald' : 'neutral'}>
                      {isAuthAlreadyActive
                        ? `Auth Active (${authStatus?.user?.username ?? 'admin'})`
                        : 'Open Mode'}
                    </Badge>
                  </div>
                  <span className="font-mono text-[11px] text-slate-400">
                    {readiness.host.os}/{readiness.host.arch} · {readiness.host.cpuCores} cores ·{' '}
                    {formatBytes(readiness.host.totalMemoryBytes)} RAM
                  </span>
                </div>
              </Panel>
            </>
          )}

          {/* STEP 1: READINESS (TOOLS & GPU) */}
          {step === 'readiness' && (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h3 className="text-sm font-semibold text-slate-100">
                    Media Tools &amp; GPU Hardware Readiness
                  </h3>
                  <p className="text-slate-400 mt-0.5">
                    Helm probes binaries and runs live 1-frame hardware encoder checks so jobs never
                    fail on broken drivers.
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  {onOpenHelp && (
                    <Button
                      variant="ghost"
                      size="xs"
                      onClick={() => {
                        onOpenHelp('unraid');
                      }}
                    >
                      GPU Passthrough Guides
                    </Button>
                  )}
                  <Button
                    variant="secondary"
                    size="xs"
                    disabled={redetecting || !embeddedNode}
                    onClick={handleRedetectTools}
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${redetecting ? 'animate-spin' : ''}`} />
                    {redetecting ? 'Probing…' : 'Re-detect Tools & GPU'}
                  </Button>
                </div>
              </div>

              {!readinessSummary.requiredToolsOk && (
                <div className="rounded-xl border border-rose-500/40 bg-rose-500/10 px-4 py-3 text-rose-200 flex items-start gap-2.5">
                  <AlertTriangle className="h-4 w-4 text-rose-400 shrink-0 mt-0.5" />
                  <div>
                    <div className="font-semibold">
                      Required binaries missing: {readinessSummary.missingRequiredTools.join(', ')}
                    </div>
                    <p className="text-rose-200/85 mt-0.5">
                      Install FFmpeg and FFprobe on <code className="font-mono">PATH</code> (or set{' '}
                      <code className="font-mono">HELM_FFMPEG_PATH</code> /{' '}
                      <code className="font-mono">HELM_FFPROBE_PATH</code>) before starting transcode
                      jobs.
                    </p>
                  </div>
                </div>
              )}

              {/* Tools Grid */}
              <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
                {readiness.tools.map((tool) => (
                  <div
                    key={tool.key}
                    className="rounded-xl border border-slate-800 bg-inset p-3 flex items-start justify-between gap-2"
                  >
                    <div className="min-w-0">
                      <div className="flex items-center gap-1.5">
                        <Wrench className="h-3.5 w-3.5 text-slate-400 shrink-0" />
                        <span className="font-semibold text-slate-100">{tool.label}</span>
                        {tool.required && <Badge variant="cyan">Required</Badge>}
                      </div>
                      <div className="mt-1 font-mono text-[11px] text-slate-400 truncate">
                        {tool.available
                          ? tool.version || tool.resolvedPath || 'Detected'
                          : tool.required
                            ? 'Not found on host'
                            : 'Not installed (optional)'}
                      </div>
                      {tool.resolvedPath && (
                        <div className="font-mono text-[10px] text-slate-500 truncate mt-0.5">
                          {tool.resolvedPath}
                        </div>
                      )}
                    </div>
                    <Badge variant={tool.available ? 'emerald' : tool.required ? 'rose' : 'neutral'}>
                      {tool.available ? 'Ready' : tool.required ? 'Missing' : 'Optional'}
                    </Badge>
                  </div>
                ))}
              </div>

              {/* GPU & Encoders */}
              <Panel className="p-4 bg-inset space-y-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2">
                    <Cpu className="h-4 w-4 text-cyan-400" />
                    <span className="font-semibold text-slate-100">
                      Verified Hardware Acceleration
                    </span>
                  </div>
                  <Badge variant={readiness.gpu.hasHardwareAccel ? 'emerald' : 'amber'}>
                    {readiness.gpu.hasHardwareAccel
                      ? `${readiness.gpu.hwEncoders.length} Verified Encoder(s)`
                      : 'Software CPU Mode'}
                  </Badge>
                </div>

                {readiness.gpu.gpus.length > 0 && (
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="text-slate-400">Detected GPUs:</span>
                    {readiness.gpu.gpus.map((gpu) => (
                      <Badge key={gpu} variant="neutral" className="font-mono">
                        {gpu}
                      </Badge>
                    ))}
                  </div>
                )}

                <div className="flex flex-wrap gap-1.5">
                  {readiness.gpu.hwEncoders.length > 0 ? (
                    readiness.gpu.hwEncoders.map((enc) => (
                      <Badge key={enc} variant="emerald" className="font-mono">
                        <CheckCircle2 className="h-3 w-3" /> {enc}
                      </Badge>
                    ))
                  ) : (
                    <p className="text-slate-400">
                      No hardware encoders passed live micro-encode verification. CPU encoding (
                      <code className="font-mono text-slate-300">libx265</code>,{' '}
                      <code className="font-mono text-slate-300">libx264</code>) works out of the
                      box; for Docker/Unraid pass through{' '}
                      <code className="font-mono text-slate-300">/dev/dri</code> (Intel/AMD) or the
                      NVIDIA runtime.
                    </p>
                  )}
                </div>
              </Panel>
            </div>
          )}

          {/* STEP 2: PATHS & CACHE CHECKS */}
          {step === 'paths' && (
            <div className="space-y-4">
              <div>
                <h3 className="text-sm font-semibold text-slate-100">
                  Storage, Media Source &amp; Cache Checks
                </h3>
                <p className="text-slate-400 mt-0.5">
                  Keep your transcode cache on fast, writable storage separate from your media
                  folders so Helm never scans temporary outputs or fills the root volume. Runtime
                  directories below are checked read-only; use Verify Paths to run a write probe on
                  an isolated cache folder.
                </p>
              </div>

              {/* Runtime Directories */}
              <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5">
                {readiness.paths.map((p) => (
                  <div
                    key={p.key ?? p.path}
                    className="rounded-xl border border-slate-800 bg-inset p-3 space-y-1.5"
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="font-semibold text-slate-200 flex items-center gap-1.5">
                        <HardDrive className="h-3.5 w-3.5 text-cyan-400" />
                        {p.label ?? p.key}
                      </span>
                      <Badge variant={p.ok ? 'emerald' : 'amber'}>
                        {runtimePathStatusLabel(p)}
                      </Badge>
                    </div>
                    <div className="font-mono text-[11px] text-cyan-300 truncate" title={p.path}>
                      {p.path}
                    </div>
                    <div className="text-[11px] text-slate-400">
                      {p.freeBytes != null
                        ? `${formatBytes(p.freeBytes)} free${p.totalBytes ? ` of ${formatBytes(p.totalBytes)}` : ''}`
                        : 'Disk space unavailable'}
                    </div>
                    {p.warnings.map((w, i) => (
                      <div key={i} className="text-[11px] text-amber-300">
                        {w}
                      </div>
                    ))}
                  </div>
                ))}
              </div>

              {/* Interactive Media & Cache Check */}
              <Panel className="p-4 bg-inset space-y-3">
                <div className="flex items-center justify-between gap-2">
                  <div>
                    <div className="font-semibold text-slate-100">
                      Validate Your First Library Paths (Optional)
                    </div>
                    <p className="text-[11px] text-slate-400 mt-0.5">
                      Test permissions, free space, and overlap now — validated paths will pre-fill
                      your library form in the final step.
                    </p>
                  </div>
                  <Button
                    variant="primary"
                    size="xs"
                    disabled={checkingPaths}
                    onClick={handleCheckPaths}
                  >
                    {checkingPaths ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <FolderSearch className="h-3.5 w-3.5" />
                    )}
                    {checkingPaths ? 'Checking…' : 'Verify Paths'}
                  </Button>
                </div>

                <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                  <div className="space-y-1.5">
                    <label className="block text-[11px] font-medium text-slate-300">
                      Media Source Folder
                    </label>
                    <div className="flex gap-1.5">
                      <Input
                        placeholder="/media/movies"
                        className="font-mono"
                        value={sourcePath}
                        onChange={(e) => {
                          setSourcePath(e.target.value);
                          setChecks(null);
                        }}
                      />
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => setPickerTarget('source')}
                      >
                        Browse
                      </Button>
                    </div>
                    {sourceCheck && (
                      <div
                        className={`rounded-lg border px-2.5 py-2 text-[11px] space-y-1 ${
                          sourceCheck.ok
                            ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-200'
                            : 'border-amber-500/40 bg-amber-500/10 text-amber-200'
                        }`}
                      >
                        <div className="flex items-center justify-between gap-2 font-medium">
                          <span>
                            {sourceCheck.ok ? 'Source folder readable' : 'Source folder needs attention'}
                          </span>
                          {sourceCheck.freeBytes != null && (
                            <span className="font-mono">{formatBytes(sourceCheck.freeBytes)} free</span>
                          )}
                        </div>
                        {sourceCheck.warnings.map((w, i) => (
                          <div key={i}>{w}</div>
                        ))}
                      </div>
                    )}
                  </div>

                  <div className="space-y-1.5">
                    <label className="block text-[11px] font-medium text-slate-300">
                      Isolated Cache Folder
                    </label>
                    <div className="flex gap-1.5">
                      <Input
                        placeholder="/tmp/helm-cache"
                        className="font-mono"
                        value={cachePath}
                        onChange={(e) => {
                          setCachePath(e.target.value);
                          setChecks(null);
                        }}
                      />
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => setPickerTarget('cache')}
                      >
                        Browse
                      </Button>
                    </div>
                    {cacheCheck && (
                      <div
                        className={`rounded-lg border px-2.5 py-2 text-[11px] space-y-1 ${
                          cacheCheck.ok
                            ? 'border-emerald-500/35 bg-emerald-500/10 text-emerald-200'
                            : 'border-rose-500/40 bg-rose-500/10 text-rose-200'
                        }`}
                      >
                        <div className="flex items-center justify-between gap-2 font-medium">
                          <span>
                            {cacheCheck.ok
                              ? 'Cache folder writable & isolated'
                              : 'Cache folder needs attention'}
                          </span>
                          {cacheCheck.freeBytes != null && (
                            <span className="font-mono">{formatBytes(cacheCheck.freeBytes)} free</span>
                          )}
                        </div>
                        {cacheCheck.warnings.map((w, i) => (
                          <div key={i}>{w}</div>
                        ))}
                      </div>
                    )}
                  </div>
                </div>
              </Panel>
            </div>
          )}

          {/* STEP 3: WORKERS */}
          {step === 'workers' && (
            <div className="space-y-4">
              <div>
                <h3 className="text-sm font-semibold text-slate-100">
                  Worker Slots &amp; Concurrency
                </h3>
                <p className="text-slate-400 mt-0.5">
                  Tune how many transcode and health-check workers run simultaneously on this host,
                  or attach remote GPU worker nodes later from the Nodes page.
                </p>
              </div>

              {readiness.workers.internalWorkerEnabled && embeddedNode ? (
                <Panel className="p-4 bg-inset space-y-4">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2">
                      <Server className="h-4 w-4 text-cyan-400" />
                      <span className="font-semibold text-slate-100">{embeddedNode.name}</span>
                      <Badge variant="emerald">Embedded Local Worker</Badge>
                    </div>
                    <Switch
                      disabled={savingWorkers}
                      checked={workerPaused}
                      onChange={(v) => {
                        setPauseChange(v);
                        setWorkersSaved(false);
                      }}
                      label={workerPaused ? 'Paused' : 'Active'}
                    />
                  </div>

                  <div className="grid grid-cols-2 sm:grid-cols-4 gap-3">
                    {(
                      [
                        ['transcodeCpu', 'Transcode CPU'],
                        ['transcodeGpu', 'Transcode GPU'],
                        ['healthCheck', 'Health Check CPU'],
                        ['healthCheckGpu', 'Health Check GPU'],
                      ] as const
                    ).map(([field, label]) => (
                      <div key={field} className="space-y-1">
                        <label className="block text-[11px] text-slate-400">{label}</label>
                        <Input
                          type="number"
                          min={0}
                          max={32}
                          className="font-mono"
                          value={workerDraft[field] ?? embeddedNode.workerLimits[field]}
                          disabled={savingWorkers}
                          onChange={(e) => {
                            const n = Math.max(0, Math.min(32, Math.trunc(Number(e.target.value) || 0)));
                            setWorkerDraft({ ...workerDraft, [field]: n });
                            setWorkersSaved(false);
                          }}
                        />
                      </div>
                    ))}
                  </div>

                  <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-slate-800/80">
                    <span className="text-[11px] text-slate-400">
                      {readiness.gpu.hasHardwareAccel
                        ? 'Tip: Verified GPU encoders detected — 1–2 GPU transcode slots are ideal to start.'
                        : 'Tip: No GPU encoder verified — keep GPU slots at 0 and start with 1–2 CPU slots.'}
                    </span>
                    <div className="flex items-center gap-2">
                      {workersSaved && <Badge variant="emerald">Saved</Badge>}
                      <Button
                        variant="primary"
                        size="xs"
                        disabled={savingWorkers || (pauseChange === undefined && !Object.keys(workerDraft).length)}
                        onClick={handleSaveWorkers}
                      >
                        {savingWorkers ? 'Saving…' : 'Save Worker Limits'}
                      </Button>
                    </div>
                  </div>
                </Panel>
              ) : (
                <Panel className="p-4 bg-inset space-y-2">
                  <div className="flex items-center justify-between">
                    <div className="flex items-center gap-2 font-semibold text-slate-100">
                      <Server className="h-4 w-4 text-amber-400" />
                      Server-Only Mode (Embedded Worker Disabled)
                    </div>
                    <Badge variant="amber">
                      {readiness.workers.onlineNodes} / {readiness.workers.totalNodes} online
                    </Badge>
                  </div>
                  <p className="text-slate-400">
                    This server was started without an embedded worker. After completing setup, open{' '}
                    <strong className="text-slate-200">Nodes</strong> to create a join token and
                    enroll one or more remote <code className="font-mono text-slate-300">helm node</code>{' '}
                    agents.
                  </p>
                </Panel>
              )}
            </div>
          )}

          {/* STEP 4: AUTH CHOICE */}
          {step === 'auth' && (
            <div className="space-y-4">
              <div>
                <h3 className="text-sm font-semibold text-slate-100">
                  Security &amp; Authentication Mode
                </h3>
                <p className="text-slate-400 mt-0.5">
                  Choose whether to run in Open Homelab Mode on a trusted LAN or protect the UI and
                  REST API with Argon2id accounts, HttpOnly sessions, and scoped API keys.
                </p>
              </div>

              {isAuthAlreadyActive ? (
                <Panel className="p-4 bg-inset border-emerald-500/35 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 font-semibold text-emerald-200">
                      <ShieldCheck className="h-4 w-4 text-emerald-400" />
                      Authentication Already Configured
                    </div>
                    <Badge variant="emerald">Protected</Badge>
                  </div>
                  <p className="text-slate-300">
                    Signed in as{' '}
                    <span className="font-mono text-slate-100">
                      {authStatus?.user?.username ?? onboarding.auth.username ?? 'admin'}
                    </span>{' '}
                    (admin). You can add team users, scoped API keys, or SSO/OIDC providers anytime
                    in <strong className="text-slate-100">Settings</strong>.
                  </p>
                </Panel>
              ) : hasUsersAuthPaused ? (
                <Panel className="p-4 bg-inset border-amber-500/35 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <div className="flex items-center gap-2 font-semibold text-amber-200">
                      <Lock className="h-4 w-4 text-amber-400" />
                      Local Accounts Exist (Authentication Currently Paused)
                    </div>
                    <Badge variant="amber">Paused</Badge>
                  </div>
                  <p className="text-slate-300">
                    Existing user accounts are preserved in the database. You can re-enable login
                    enforcement anytime under{' '}
                    <strong className="text-slate-100">Settings → Security</strong>.
                  </p>
                </Panel>
              ) : (
                <div className="space-y-3">
                  <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
                    <button
                      type="button"
                      disabled={enablingAuth}
                      onClick={() => {
                        setAdminPass('');
                        setAdminPassConfirm('');
                        setAuthError(null);
                        setAuthChoice('open');
                      }}
                      className={`text-left rounded-xl border p-3.5 transition-colors cursor-pointer ${
                        authChoice === 'open'
                          ? 'border-cyan-500/60 bg-cyan-500/10'
                          : 'border-slate-800 bg-inset hover:border-slate-700'
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-semibold text-slate-100">Open Homelab Mode</span>
                        <Badge variant={authChoice === 'open' ? 'cyan' : 'neutral'}>Default</Badge>
                      </div>
                      <p className="mt-1 text-slate-400">
                        No login prompt on trusted local networks or behind your own reverse-proxy
                        auth. You can enable local accounts later in Settings.
                      </p>
                    </button>

                    <button
                      type="button"
                      onClick={() => setAuthChoice('local')}
                      className={`text-left rounded-xl border p-3.5 transition-colors cursor-pointer ${
                        authChoice === 'local'
                          ? 'border-cyan-500/60 bg-cyan-500/10'
                          : 'border-slate-800 bg-inset hover:border-slate-700'
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="font-semibold text-slate-100">
                          Create Admin &amp; Enable Auth Now
                        </span>
                        <Badge variant={authChoice === 'local' ? 'emerald' : 'neutral'}>
                          Local login
                        </Badge>
                      </div>
                      <p className="mt-1 text-slate-400">
                        Bootstrap the initial administrator account with Argon2id hashing and
                        immediately sign this browser in.
                      </p>
                    </button>
                  </div>

                  {authChoice === 'local' && (
                    <Panel className="p-4 bg-inset">
                      <p className="mb-2 text-amber-200">Login stays off until you create the admin account. Complete this step or select Open Homelab Mode to continue.</p>
                      <form onSubmit={handleEnableLocalAuth} className="space-y-3">
                        <div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
                          <div>
                            <label className="block text-[11px] text-slate-400 mb-1">
                              Admin Username
                            </label>
                            <Input
                              value={adminUser}
                              autoComplete="username"
                              onChange={(e) => setAdminUser(e.target.value)}
                            />
                          </div>
                          <div>
                            <label className="block text-[11px] text-slate-400 mb-1">
                              Password (8+ chars)
                            </label>
                            <Input
                              type="password"
                              autoComplete="new-password"
                              value={adminPass}
                              onChange={(e) => setAdminPass(e.target.value)}
                            />
                          </div>
                          <div>
                            <label className="block text-[11px] text-slate-400 mb-1">
                              Confirm Password
                            </label>
                            <Input
                              type="password"
                              autoComplete="new-password"
                              value={adminPassConfirm}
                              onChange={(e) => setAdminPassConfirm(e.target.value)}
                            />
                          </div>
                        </div>
                        {authError && (
                          <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-rose-300">
                            {authError}
                          </div>
                        )}
                        <Button type="submit" variant="primary" size="xs" disabled={enablingAuth}>
                          <Lock className="h-3.5 w-3.5" />
                          {enablingAuth ? 'Creating Administrator…' : 'Create Admin & Enable Auth'}
                        </Button>
                      </form>
                    </Panel>
                  )}
                </div>
              )}
            </div>
          )}

          {/* STEP 5: FIRST LIBRARY (STAGING ON) */}
          {step === 'library' && (
            <div className="space-y-4">
              <div>
                <h3 className="text-sm font-semibold text-slate-100">
                  Ready to Create Your First Library
                </h3>
                <p className="text-slate-400 mt-0.5">
                  Launch Helm&apos;s Library Creator with{' '}
                  <strong className="text-emerald-300">Staging Mode enabled</strong> so every
                  transcoded output is held for inspection before replacing any original file.
                </p>
              </div>

              <Panel className="p-4 bg-inset space-y-2.5">
                <div className="font-semibold text-slate-100">Readiness Summary</div>
                <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                  <div className="flex items-center justify-between rounded-lg border border-slate-800 px-3 py-2">
                    <span className="text-slate-300">Required Tools (FFmpeg / FFprobe)</span>
                    <Badge variant={readinessSummary.requiredToolsOk ? 'emerald' : 'rose'}>
                      {readinessSummary.requiredToolsOk ? 'Ready' : 'Check Tools'}
                    </Badge>
                  </div>
                  <div className="flex items-center justify-between rounded-lg border border-slate-800 px-3 py-2">
                    <span className="text-slate-300">Hardware Acceleration</span>
                    <Badge variant={readiness.gpu.hasHardwareAccel ? 'emerald' : 'neutral'}>
                      {readiness.gpu.hasHardwareAccel
                        ? `${readiness.gpu.hwEncoders.length} GPU encoder(s)`
                        : 'CPU mode'}
                    </Badge>
                  </div>
                  <div className="flex items-center justify-between rounded-lg border border-slate-800 px-3 py-2">
                    <span className="text-slate-300">Access Mode</span>
                    <Badge variant={isAuthAlreadyActive ? 'emerald' : 'neutral'}>
                      {isAuthAlreadyActive ? 'Protected (Admin)' : 'Open Homelab'}
                    </Badge>
                  </div>
                  <div className="flex items-center justify-between rounded-lg border border-slate-800 px-3 py-2">
                    <span className="text-slate-300">Staging Safety Mode</span>
                    <Badge variant="emerald">Enabled by Default</Badge>
                  </div>
                </div>

                {(sourceCheck?.ok || cacheCheck?.ok) && (
                  <div className="rounded-lg border border-cyan-500/30 bg-cyan-500/8 px-3 py-2 text-[11px] text-cyan-200 space-y-0.5 font-mono">
                    {sourceCheck?.ok && <div>Pre-filled Source: {sourceCheck.path}</div>}
                    {cacheCheck?.ok && <div>Pre-filled Cache: {cacheCheck.path}</div>}
                  </div>
                )}
              </Panel>

              <div className="flex flex-wrap items-center gap-2.5 pt-1">
                <Button
                  variant="primary"
                  size="md"
                  disabled={saving || pendingAdmin || checkingPaths}
                  onClick={handleOpenLibraryCreator}
                >
                  <Layers className="h-4 w-4" />
                  Open Library Creator (Staging On)
                </Button>
                <Button
                  variant="secondary"
                  size="md"
                  disabled={saving || pendingAdmin}
                  onClick={handleFinishToDashboard}
                >
                  Finish Setup &amp; Go to Dashboard
                </Button>
              </div>
            </div>
          )}

          {/* PATH B: RESTORE HELM BACKUP */}
          {step === 'restore' && (
            <div className="space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h3 className="text-sm font-semibold text-slate-100">
                    Restore a Helm SQLite Backup
                  </h3>
                  <p className="text-slate-400 mt-0.5">
                    Place any Helm <code className="font-mono text-slate-300">.db</code> snapshot in
                    the backups directory below, refresh, and restore using Helm&apos;s transactional
                    live-restore controls.
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  <Button
                    variant="secondary"
                    size="xs"
                    disabled={backupsFetching}
                    onClick={() => void refetchBackups()}
                  >
                    <RefreshCw className={`h-3.5 w-3.5 ${backupsFetching ? 'animate-spin' : ''}`} />
                    Refresh Snapshots
                  </Button>
                  <Button
                    variant="ghost"
                    size="xs"
                    onClick={() => {
                      onClose();
                      onNavigate('settings', { focusSection: 'backups' });
                    }}
                  >
                    Open Settings Backups
                  </Button>
                </div>
              </div>

              <div className="rounded-xl border border-slate-800 bg-inset px-3.5 py-2.5 flex flex-wrap items-center justify-between gap-2">
                <div>
                  <div className="text-[11px] text-slate-400">Server Backups Directory</div>
                  <div className="font-mono text-cyan-300">{readiness.backupsDir}</div>
                </div>
                <label className="inline-flex items-center gap-2 text-slate-300 cursor-pointer">
                  <input
                    type="checkbox"
                    disabled={saving}
                    checked={includeAuthOnRestore}
                    onChange={(e) => setIncludeAuthOnRestore(e.target.checked)}
                  />
                  <span>Restore user accounts &amp; auth settings from backup</span>
                </label>
              </div>

              {restoreDone && (
                <div className="rounded-xl border border-emerald-500/40 bg-emerald-500/10 p-4 space-y-2 text-emerald-100">
                  <div className="flex items-center gap-2 font-semibold">
                    <CheckCircle2 className="h-4 w-4 text-emerald-400" />
                    Restored {restoreDone.name} ({restoreDone.restoredTables} tables)
                  </div>
                  <div className="text-[11px] text-emerald-200/85">
                    Safety snapshot saved as{' '}
                    <code className="font-mono">{restoreDone.safetyBackup}</code>.
                  </div>
                  <Button
                    variant="primary"
                    size="xs"
                    onClick={() => {
                      onClose();
                      onNavigate('dashboard');
                    }}
                  >
                    Continue to Dashboard
                  </Button>
                </div>
              )}

              {backupListView.kind === 'loading' ? (
                <div className="py-8 flex items-center justify-center gap-2 text-slate-400">
                  <Loader2 className="h-4 w-4 animate-spin text-cyan-400" />
                  Loading snapshots…
                </div>
              ) : backupListView.kind === 'error' ? (
                <div
                  role="alert"
                  className="rounded-xl border border-rose-500/40 bg-rose-500/10 p-5 text-center space-y-2.5"
                >
                  <AlertTriangle className="h-6 w-6 text-rose-400 mx-auto" />
                  <div className="font-semibold text-rose-200">
                    Could not load backup snapshots
                  </div>
                  <p className="text-rose-200/85 max-w-md mx-auto font-mono text-[11px]">
                    {backupListView.message}
                  </p>
                  <div className="pt-1">
                    <Button
                      variant="secondary"
                      size="xs"
                      disabled={backupsFetching}
                      onClick={() => void refetchBackups()}
                    >
                      <RefreshCw
                        className={`h-3.5 w-3.5 ${backupsFetching ? 'animate-spin' : ''}`}
                      />
                      Retry
                    </Button>
                  </div>
                </div>
              ) : backupListView.kind === 'empty' ? (
                <Panel className="p-6 bg-inset text-center space-y-2">
                  <Database className="h-6 w-6 text-slate-500 mx-auto" />
                  <div className="font-medium text-slate-200">No backup files found yet</div>
                  <p className="text-slate-400 max-w-md mx-auto">
                    Copy your existing <code className="font-mono text-slate-300">helm-*.db</code>{' '}
                    or <code className="font-mono text-slate-300">auto-*.db</code> snapshot into{' '}
                    <code className="font-mono text-cyan-300">{readiness.backupsDir}</code>, then
                    click <strong>Refresh Snapshots</strong>.
                  </p>
                </Panel>
              ) : (
                <div className="space-y-2">
                  {(backups ?? []).map((b) => (
                    <div
                      key={b.name}
                      className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-800 bg-inset px-3.5 py-2.5"
                    >
                      <div className="min-w-0 flex items-center gap-2 flex-wrap">
                        <span className="font-mono text-slate-100 truncate">{b.name}</span>
                        <Badge variant="neutral">{formatBytes(b.sizeBytes)}</Badge>
                        <span className="text-slate-400">{formatRelativeTime(b.createdAt)}</span>
                      </div>
                      <Button
                        variant="primary"
                        size="xs"
                        disabled={saving}
                        onClick={() => handleRestoreSnapshot(b.name)}
                      >
                        <RotateCcw className="h-3.5 w-3.5" />
                        {restoringName === b.name ? 'Restoring…' : 'Restore Snapshot'}
                      </Button>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}
        </div>

        {/* Footer */}
        <div className="flex flex-wrap items-center justify-between gap-3 border-t border-slate-800 bg-shell px-5 py-3">
          <div className="flex items-center gap-2">
            {step !== 'welcome' && (
              <Button variant="ghost" size="sm" disabled={saving} onClick={goBack}>
                <ArrowLeft className="h-3.5 w-3.5" />
                Back
              </Button>
            )}
            <Button
              variant="ghost"
              size="sm"
              disabled={saving}
              onClick={handleSkip}
              title="Mark first-run setup skipped server-wide (reopen anytime in Settings)"
            >
              Skip setup
            </Button>
          </div>

          <div className="flex items-center gap-2">
            {step === 'welcome' && (
              <Button variant="primary" size="sm" onClick={() => setStep('readiness')}>
                Start Fresh
                <ArrowRight className="h-3.5 w-3.5" />
              </Button>
            )}
            {freshStepIdx >= 0 && freshStepIdx < FRESH_STEPS.length - 1 && (
              <Button variant="primary" size="sm" disabled={saving || checkingPaths || (step === 'auth' && pendingAdmin)} onClick={goNextFresh}>
                Continue
                <ArrowRight className="h-3.5 w-3.5" />
              </Button>
            )}
          </div>
        </div>
      </div>

      <DirectoryPickerModal
        open={pickerTarget !== null}
        title={pickerTarget === 'cache' ? 'Select Cache Directory' : 'Select Media Source Directory'}
        initialPath={pickerTarget === 'cache' ? cachePath || '/' : sourcePath || '/'}
        onClose={() => setPickerTarget(null)}
        onSelect={(picked) => {
          if (pickerTarget === 'source') {
            setSourcePath(picked);
            setChecks(null);
          } else if (pickerTarget === 'cache') {
            setCachePath(picked);
            setChecks(null);
          }
        }}
      />
    </div>
  );
}
