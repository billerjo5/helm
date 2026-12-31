import type { AuthStatusResponse, WorkerLimits } from '../types/helm';

export type OnboardingStatus = 'pending' | 'completed' | 'skipped';
export type OnboardingPath = 'fresh' | 'tdarr_migrate' | 'restore_backup';

export interface ExistingDataSummary {
  librariesCount: number;
  filesCount: number;
  jobsCount: number;
  customFlowsCount: number;
  automationsCount: number;
  pluginsCount: number;
  integrationsCount: number;
  remoteNodesCount: number;
  remoteServersCount: number;
  usersCount: number;
}

export interface ToolReadinessItem {
  key: string;
  label: string;
  required: boolean;
  available: boolean;
  version: string | null;
  resolvedPath: string | null;
}

export interface PathCheckResult {
  key: string | null;
  label: string | null;
  role: string;
  path: string;
  resolvedPath: string | null;
  exists: boolean;
  isDir: boolean;
  readable: boolean;
  writable: boolean | null;
  freeBytes: number | null;
  totalBytes: number | null;
  warnings: string[];
  ok: boolean;
}

export interface EmbeddedWorkerSnapshot {
  id: string;
  name: string;
  status: string;
  paused: boolean;
  workerLimits: WorkerLimits;
}

export interface OnboardingReadiness {
  tools: ToolReadinessItem[];
  gpu: {
    hwEncoders: string[];
    gpus: string[];
    hasHardwareAccel: boolean;
  };
  host: {
    os: string;
    arch: string;
    cpuCores: number;
    totalMemoryBytes: number;
    inContainer: boolean;
    internalWorker: boolean;
    version: string;
  };
  paths: PathCheckResult[];
  workers: {
    internalWorkerEnabled: boolean;
    totalNodes: number;
    onlineNodes: number;
    embeddedNode: EmbeddedWorkerSnapshot | null;
  };
  backupsCount: number;
  backupsDir: string;
}

export interface OnboardingStateResponse {
  status: OnboardingStatus;
  selectedPath: OnboardingPath | null;
  updatedAt: string | null;
  updatedBy: string | null;
  eligible: boolean;
  hasExistingData: boolean;
  existingDataSummary: ExistingDataSummary;
  shouldAutoShow: boolean;
  auth: {
    authEnabled: boolean;
    hasUsers: boolean;
    authMethod: string;
    username: string | null;
  };
  readiness: OnboardingReadiness;
}

export interface TdarrStatusResponse {
  available: boolean;
}

export interface WizardLibrarySeed {
  sourcePath?: string;
  cacheDir?: string;
  stagingMode: true;
  token: number;
}

export const TDARR_IMPORT_HASH = 'tdarr-import';

/**
 * Only treat Tdarr migration as available when
 * GET /api/v1/tdarr/status succeeds and returns `{ available: true }`.
 */
export function isTdarrMigrationAvailable(payload: unknown): boolean {
  if (!payload || typeof payload !== 'object') return false;
  return (payload as { available?: unknown }).available === true;
}

/**
 * Recognize the `#tdarr-import` hash so the first-run wizard
 * never auto-opens on top of the Tdarr migration view.
 */
export function isTdarrImportHash(hash: string | null | undefined): boolean {
  if (!hash) return false;
  const normalized = hash.startsWith('#') ? hash.slice(1) : hash;
  return (
    normalized === TDARR_IMPORT_HASH ||
    normalized.startsWith(`${TDARR_IMPORT_HASH}?`) ||
    normalized.startsWith(`${TDARR_IMPORT_HASH}/`)
  );
}

/**
 * Eligible for first-run onboarding: Open Homelab Mode (`authEnabled === false`)
 * or an authenticated admin without a pending forced password change.
 */
export function canAccessOnboarding(authStatus?: AuthStatusResponse | null): boolean {
  if (!authStatus) return false;
  if (!authStatus.authEnabled) return true;
  if (!authStatus.authenticated) return false;
  if (authStatus.user?.mustChangePassword) return false;
  return authStatus.user?.role === 'admin';
}

/**
 * Decide whether the first-run wizard should automatically open on shell mount.
 */
export function shouldAutoOpenOnboarding(params: {
  authStatus?: AuthStatusResponse | null;
  onboarding?: Pick<
    OnboardingStateResponse,
    'status' | 'hasExistingData' | 'shouldAutoShow' | 'eligible'
  > | null;
  hash?: string | null;
  dismissedInSession?: boolean;
}): boolean {
  const { authStatus, onboarding, hash, dismissedInSession } = params;
  if (dismissedInSession) return false;
  if (!canAccessOnboarding(authStatus)) return false;
  if (isTdarrImportHash(hash)) return false;
  if (!onboarding) return false;
  if (!onboarding.eligible || onboarding.hasExistingData) return false;
  if (onboarding.status !== 'pending') return false;
  return Boolean(onboarding.shouldAutoShow);
}

/**
 * Build a library-creation handoff payload that always keeps Staging Mode enabled.
 */
export function buildWizardLibrarySeed(
  params: { sourcePath?: string; cacheDir?: string },
  token = Date.now(),
): WizardLibrarySeed {
  const sourcePath = params.sourcePath?.trim() || undefined;
  const cacheDir = params.cacheDir?.trim() || undefined;
  return {
    ...(sourcePath ? { sourcePath } : {}),
    ...(cacheDir ? { cacheDir } : {}),
    stagingMode: true,
    token,
  };
}

export function summarizeExistingData(summary: ExistingDataSummary): string[] {
  const items: string[] = [];
  if (summary.librariesCount > 0) {
    items.push(`${summary.librariesCount} ${summary.librariesCount === 1 ? 'library' : 'libraries'}`);
  }
  if (summary.filesCount > 0) {
    items.push(`${summary.filesCount} ${summary.filesCount === 1 ? 'file' : 'files'}`);
  }
  if (summary.jobsCount > 0) {
    items.push(`${summary.jobsCount} ${summary.jobsCount === 1 ? 'job' : 'jobs'}`);
  }
  if (summary.customFlowsCount > 0) {
    items.push(
      `${summary.customFlowsCount} custom ${summary.customFlowsCount === 1 ? 'flow' : 'flows'}`,
    );
  }
  if (summary.automationsCount > 0) {
    items.push(
      `${summary.automationsCount} ${summary.automationsCount === 1 ? 'automation' : 'automations'}`,
    );
  }
  if (summary.pluginsCount > 0) {
    items.push(`${summary.pluginsCount} ${summary.pluginsCount === 1 ? 'plugin' : 'plugins'}`);
  }
  if (summary.integrationsCount > 0) {
    items.push(
      `${summary.integrationsCount} ${summary.integrationsCount === 1 ? 'integration' : 'integrations'}`,
    );
  }
  if (summary.remoteNodesCount > 0) {
    items.push(
      `${summary.remoteNodesCount} remote ${summary.remoteNodesCount === 1 ? 'node' : 'nodes'}`,
    );
  }
  if (summary.remoteServersCount > 0) {
    items.push(
      `${summary.remoteServersCount} remote ${summary.remoteServersCount === 1 ? 'server' : 'servers'}`,
    );
  }
  if (summary.usersCount > 1) {
    items.push(`${summary.usersCount} users`);
  }
  return items;
}

export function summarizeReadiness(readiness: OnboardingReadiness): {
  requiredToolsOk: boolean;
  missingRequiredTools: string[];
  optionalToolsInstalled: number;
  optionalToolsTotal: number;
  runtimePathsOk: boolean;
} {
  const required = readiness.tools.filter((t) => t.required);
  const missingRequiredTools = required.filter((t) => !t.available).map((t) => t.label);
  const optional = readiness.tools.filter((t) => !t.required);
  const optionalToolsInstalled = optional.filter((t) => t.available).length;
  const runtimePathsOk = readiness.paths.every((p) => p.ok);
  return {
    requiredToolsOk: missingRequiredTools.length === 0,
    missingRequiredTools,
    optionalToolsInstalled,
    optionalToolsTotal: optional.length,
    runtimePathsOk,
  };
}

export function needsAdminSetup(choice: 'open' | 'local', authActive: boolean) {
  return choice === 'local' && !authActive;
}

export interface CheckedPaths {
  source: PathCheckResult | null;
  cache: PathCheckResult | null;
}

// A result covers a pair. Changing the other directory invalidates the overlap check.
export function currentPathChecks(source: string, cache: string, checks: CheckedPaths | null) {
  if (checks && (checks.source?.path ?? '') === source.trim() &&
      (checks.cache?.path ?? '') === cache.trim()) return checks;
  return { source: null, cache: null };
}

/**
 * Only allow Escape to close the wizard when no child/top overlay or active mutation owns focus.
 */
export function shouldWizardCloseOnEscape(params: {
  pickerOpen: boolean;
  helpOpen: boolean;
  saving: boolean;
}): boolean {
  return !params.pickerOpen && !params.helpOpen && !params.saving;
}

/**
 * Runtime directory readiness is read-only unless an explicit write probe succeeded.
 */
export function runtimePathStatusLabel(
  path: Pick<PathCheckResult, 'ok' | 'writable'>,
): 'Writable' | 'Readable' | 'Check' {
  if (!path.ok) return 'Check';
  return path.writable === true ? 'Writable' : 'Readable';
}

export type BackupListViewState =
  | { kind: 'loading' }
  | { kind: 'error'; message: string }
  | { kind: 'empty' }
  | { kind: 'ready' };

/**
 * Separate failed backup-list requests from genuinely empty backup directories.
 */
export function resolveBackupListViewState(params: {
  isLoading: boolean;
  isError: boolean;
  error?: unknown;
  backups?: readonly unknown[];
}): BackupListViewState {
  if (params.isLoading) return { kind: 'loading' };
  if (params.isError) {
    const message =
      params.error instanceof Error && params.error.message.trim()
        ? params.error.message
        : typeof params.error === 'string' && params.error.trim()
          ? params.error
          : 'Could not reach the server to list backups.';
    return { kind: 'error', message };
  }
  if (!params.backups || params.backups.length === 0) return { kind: 'empty' };
  return { kind: 'ready' };
}
