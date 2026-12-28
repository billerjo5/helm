import test from 'node:test';
import assert from 'node:assert/strict';
import {
  TDARR_IMPORT_HASH,
  needsAdminSetup,
  currentPathChecks,
  buildWizardLibrarySeed,
  canAccessOnboarding,
  isTdarrImportHash,
  isTdarrMigrationAvailable,
  resolveBackupListViewState,
  runtimePathStatusLabel,
  shouldAutoOpenOnboarding,
  shouldWizardCloseOnEscape,
  summarizeExistingData,
  summarizeReadiness,
} from '../src/lib/onboarding.ts';
import { parseJobHash } from '../src/lib/reports.ts';

const baseUser = {
  id: 'u1',
  username: 'admin',
  role: 'admin',
  createdAt: '2026-01-01T00:00:00Z',
};

test('isTdarrMigrationAvailable strictly requires { available: true }', () => {
  assert.equal(isTdarrMigrationAvailable({ available: true }), true);
  assert.equal(isTdarrMigrationAvailable({ available: true, version: '1' }), true);
  assert.equal(isTdarrMigrationAvailable({ available: false }), false);
  assert.equal(isTdarrMigrationAvailable({ available: 'true' }), false);
  assert.equal(isTdarrMigrationAvailable({ available: 1 }), false);
  assert.equal(isTdarrMigrationAvailable({}), false);
  assert.equal(isTdarrMigrationAvailable(null), false);
  assert.equal(isTdarrMigrationAvailable(undefined), false);
});

test('tdarr-import hash matches contract and does not clash with job or performance hashes', () => {
  assert.equal(TDARR_IMPORT_HASH, 'tdarr-import');
  assert.equal(isTdarrImportHash('#tdarr-import'), true);
  assert.equal(isTdarrImportHash('tdarr-import'), true);
  assert.equal(isTdarrImportHash('#tdarr-import?step=2'), true);
  assert.equal(isTdarrImportHash('#performance?range=7d'), false);
  assert.equal(isTdarrImportHash('#job/12345678-1234-4123-8123-123456789abc'), false);
  assert.equal(isTdarrImportHash(''), false);

  // Confirm App.tsx's job hash parser never intercepts #tdarr-import
  assert.equal(parseJobHash(`#${TDARR_IMPORT_HASH}`), null);
});

test('canAccessOnboarding allows open mode and admins, blocks operators/viewers/forced-pw-change', () => {
  assert.equal(canAccessOnboarding(undefined), false);
  assert.equal(
    canAccessOnboarding({ authEnabled: false, hasUsers: false, authenticated: true, user: null }),
    true,
  );
  assert.equal(
    canAccessOnboarding({
      authEnabled: true,
      hasUsers: true,
      authenticated: true,
      user: { ...baseUser, role: 'admin' },
    }),
    true,
  );
  assert.equal(
    canAccessOnboarding({
      authEnabled: true,
      hasUsers: true,
      authenticated: true,
      user: { ...baseUser, role: 'operator' },
    }),
    false,
  );
  assert.equal(
    canAccessOnboarding({
      authEnabled: true,
      hasUsers: true,
      authenticated: true,
      user: { ...baseUser, role: 'viewer' },
    }),
    false,
  );
  assert.equal(
    canAccessOnboarding({
      authEnabled: true,
      hasUsers: true,
      authenticated: true,
      user: { ...baseUser, role: 'admin', mustChangePassword: true },
    }),
    false,
  );
  assert.equal(
    canAccessOnboarding({
      authEnabled: true,
      hasUsers: true,
      authenticated: false,
      user: null,
    }),
    false,
  );
});

test('shouldAutoOpenOnboarding opens only on fresh pending install for eligible admin and never over #tdarr-import', () => {
  const openAuth = { authEnabled: false, hasUsers: false, authenticated: true, user: null };
  const freshOnboarding = {
    status: 'pending',
    hasExistingData: false,
    shouldAutoShow: true,
    eligible: true,
  };

  assert.equal(
    shouldAutoOpenOnboarding({ authStatus: openAuth, onboarding: freshOnboarding, hash: '' }),
    true,
  );
  assert.equal(
    shouldAutoOpenOnboarding({
      authStatus: openAuth,
      onboarding: freshOnboarding,
      hash: '#tdarr-import',
    }),
    false,
  );
  assert.equal(
    shouldAutoOpenOnboarding({
      authStatus: openAuth,
      onboarding: freshOnboarding,
      dismissedInSession: true,
    }),
    false,
  );
  assert.equal(
    shouldAutoOpenOnboarding({
      authStatus: openAuth,
      onboarding: { ...freshOnboarding, status: 'skipped', shouldAutoShow: false },
    }),
    false,
  );
  assert.equal(
    shouldAutoOpenOnboarding({
      authStatus: openAuth,
      onboarding: { ...freshOnboarding, status: 'completed', shouldAutoShow: false },
    }),
    false,
  );
  assert.equal(
    shouldAutoOpenOnboarding({
      authStatus: openAuth,
      onboarding: { ...freshOnboarding, hasExistingData: true, shouldAutoShow: false },
    }),
    false,
  );
});

test('buildWizardLibrarySeed always keeps stagingMode enabled and trims paths', () => {
  const seed = buildWizardLibrarySeed({ sourcePath: '  /media/movies  ', cacheDir: ' /cache/helm ' }, 42);
  assert.deepEqual(seed, {
    sourcePath: '/media/movies',
    cacheDir: '/cache/helm',
    stagingMode: true,
    token: 42,
  });

  const empty = buildWizardLibrarySeed({ sourcePath: '   ', cacheDir: '' }, 99);
  assert.deepEqual(empty, { stagingMode: true, token: 99 });
});

test('summarizeExistingData and summarizeReadiness format summaries accurately', () => {
  const existing = summarizeExistingData({
    librariesCount: 2,
    filesCount: 1,
    jobsCount: 0,
    customFlowsCount: 1,
    automationsCount: 0,
    pluginsCount: 0,
    integrationsCount: 0,
    remoteNodesCount: 0,
    remoteServersCount: 0,
    usersCount: 1,
  });
  assert.deepEqual(existing, ['2 libraries', '1 file', '1 custom flow']);

  const readiness = summarizeReadiness({
    tools: [
      { key: 'ffmpeg', label: 'FFmpeg', required: true, available: true, version: '7.0', resolvedPath: '/usr/bin/ffmpeg' },
      { key: 'ffprobe', label: 'FFprobe', required: true, available: false, version: null, resolvedPath: null },
      { key: 'vmaf', label: 'VMAF CLI', required: false, available: true, version: '3.0', resolvedPath: '/usr/bin/vmaf' },
    ],
    gpu: { hwEncoders: [], gpus: [], hasHardwareAccel: false },
    host: { os: 'linux', arch: 'x86_64', cpuCores: 8, totalMemoryBytes: 16e9, inContainer: false, internalWorker: true, version: '0.1.0' },
    paths: [
      { key: 'dataDir', label: 'Data', role: 'cache', path: '/data', resolvedPath: '/data', exists: true, isDir: true, readable: true, writable: true, freeBytes: 100e9, totalBytes: 500e9, warnings: [], ok: true },
    ],
    workers: { internalWorkerEnabled: true, totalNodes: 1, onlineNodes: 1, embeddedNode: null },
    backupsCount: 0,
    backupsDir: '/data/backups',
  });
  assert.equal(readiness.requiredToolsOk, false);
  assert.deepEqual(readiness.missingRequiredTools, ['FFprobe']);
  assert.equal(readiness.optionalToolsInstalled, 1);
  assert.equal(readiness.optionalToolsTotal, 1);
  assert.equal(readiness.runtimePathsOk, true);
});

test('local login requires successful setup before continuing', () => {
  assert.equal(needsAdminSetup('local', false), true);
  assert.equal(needsAdminSetup('local', true), false);
  assert.equal(needsAdminSetup('open', false), false);
});

test('late validation results cannot approve a changed source or cache', () => {
  const pair = { source: { path: '/media', ok: true }, cache: { path: '/cache', ok: true } };
  const empty = { source: null, cache: null };
  assert.deepEqual(currentPathChecks('/media', '/media/cache', pair), empty);
  assert.deepEqual(currentPathChecks('/cache', '/cache', pair), empty);
  assert.deepEqual(currentPathChecks(' /media ', '/cache', pair), pair);
  assert.deepEqual(currentPathChecks('', '/cache', { ...pair, source: null }), { ...pair, source: null });
});

test('shouldWizardCloseOnEscape yields to top overlays and active mutations', () => {
  assert.equal(shouldWizardCloseOnEscape({ pickerOpen: false, helpOpen: false, saving: false }), true);
  assert.equal(shouldWizardCloseOnEscape({ pickerOpen: false, helpOpen: true, saving: false }), false);
  assert.equal(shouldWizardCloseOnEscape({ pickerOpen: true, helpOpen: false, saving: false }), false);
  assert.equal(shouldWizardCloseOnEscape({ pickerOpen: false, helpOpen: false, saving: true }), false);
});

test('runtimePathStatusLabel accurately distinguishes read-only readiness from write-probed paths', () => {
  assert.equal(runtimePathStatusLabel({ ok: true, writable: null }), 'Readable');
  assert.equal(runtimePathStatusLabel({ ok: true, writable: true }), 'Writable');
  assert.equal(runtimePathStatusLabel({ ok: false, writable: null }), 'Check');
  assert.equal(runtimePathStatusLabel({ ok: false, writable: false }), 'Check');
});

test('resolveBackupListViewState surfaces query errors separately from empty snapshots', () => {
  assert.deepEqual(
    resolveBackupListViewState({ isLoading: true, isError: false, backups: undefined }),
    { kind: 'loading' },
  );
  assert.deepEqual(
    resolveBackupListViewState({
      isLoading: false,
      isError: true,
      error: new Error('HTTP 500: disk I/O error'),
      backups: [],
    }),
    { kind: 'error', message: 'HTTP 500: disk I/O error' },
  );
  assert.deepEqual(
    resolveBackupListViewState({
      isLoading: false,
      isError: true,
      error: new Error('Network offline'),
      backups: [{ name: 'stale.db' }],
    }),
    { kind: 'error', message: 'Network offline' },
  );
  assert.deepEqual(
    resolveBackupListViewState({ isLoading: false, isError: true, error: null, backups: undefined }),
    { kind: 'error', message: 'Could not reach the server to list backups.' },
  );
  assert.deepEqual(
    resolveBackupListViewState({ isLoading: false, isError: false, backups: [] }),
    { kind: 'empty' },
  );
  assert.deepEqual(
    resolveBackupListViewState({ isLoading: false, isError: false, backups: [{ name: 'helm-1.db' }] }),
    { kind: 'ready' },
  );
});
