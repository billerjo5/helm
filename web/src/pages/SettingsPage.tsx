import { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  CheckCircle2,
  Clock,
  Copy,
  Database,
  Download,
  HardDrive,
  KeyRound,
  ListOrdered,
  Lock,
  Play,
  Plus,
  RotateCcw,
  Save,
  ShieldCheck,
  Trash2,
  UserPlus,
  Users,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type { ApiKeyScope, BackupScheduleConfig, QueueOrder, UserRole } from '../types/helm';
import { Badge, Button, Input, Panel, PanelHeader, Select, Switch } from '../components/ui';
import { useToast } from '../components/Toast';
import { formatBytes, formatRelativeTime, formatUptime } from '../lib/format';

export function SettingsPage({ onAuthChanged }: { onAuthChanged?: () => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const [backingUp, setBackingUp] = useState(false);
  const [resettingBackupStatus, setResettingBackupStatus] = useState(false);
  const [runningScheduledBackup, setRunningScheduledBackup] = useState(false);
  const [savingBackupSchedule, setSavingBackupSchedule] = useState(false);
  const [backupScheduleDraft, setBackupScheduleDraft] = useState<BackupScheduleConfig | null>(null);
  const [backupScheduleDirty, setBackupScheduleDirty] = useState(false);
  const [restoringName, setRestoringName] = useState<string | null>(null);

  // Initial admin setup state
  const [setupUser, setSetupUser] = useState('admin');
  const [setupPass, setSetupPass] = useState('');
  const [setupBusy, setSetupBusy] = useState(false);

  // Change password state
  const [currPass, setCurrPass] = useState('');

  // OIDC / SSO state
  const [oidcEnabled, setOidcEnabled] = useState(false);
  const [oidcProviderName, setOidcProviderName] = useState('SSO');
  const [oidcIssuerUrl, setOidcIssuerUrl] = useState('');
  const [oidcClientId, setOidcClientId] = useState('');
  const [oidcClientSecret, setOidcClientSecret] = useState('');
  const [oidcClearSecret, setOidcClearSecret] = useState(false);
  const [oidcRedirectUri, setOidcRedirectUri] = useState('');
  const [oidcScopes, setOidcScopes] = useState('openid email profile');
  const [oidcRoleClaim, setOidcRoleClaim] = useState('groups');
  const [oidcAdminGroups, setOidcAdminGroups] = useState('');
  const [oidcOperatorGroups, setOidcOperatorGroups] = useState('');
  const [oidcDefaultRole, setOidcDefaultRole] = useState<UserRole>('viewer');
  const [oidcAutoProvision, setOidcAutoProvision] = useState(true);
  const [oidcVerified, setOidcVerified] = useState(false);
  const [inspectedUser, setInspectedUser] = useState('');
  const [renaming, setRenaming] = useState<{ id: string; name: string } | null>(null);
  const [oidcSyncRole, setOidcSyncRole] = useState(true);
  const [oidcDirty, setOidcDirty] = useState(false);
  const [savingOidc, setSavingOidc] = useState(false);
  const [newPass, setNewPass] = useState('');
  const [pwBusy, setPwBusy] = useState(false);

  // Add user state
  const [newUsername, setNewUsername] = useState('');
  const [newUserPass, setNewUserPass] = useState('');
  const [newUserRole, setNewUserRole] = useState<UserRole>('operator');

  // API key state
  const [keyName, setKeyName] = useState('');
  const [keyScope, setKeyScope] = useState<ApiKeyScope>('read');
  const [keyDays, setKeyDays] = useState('90');
  const [revealedKey, setRevealedKey] = useState<string | null>(null);
  const [revealedTempPassword, setRevealedTempPassword] = useState<{
    username: string;
    password: string;
  } | null>(null);

  // Global Flow Variables state
  const [globalVarRows, setGlobalVarRows] = useState<Array<{ key: string; value: string }>>([]);
  const [globalVarsDirty, setGlobalVarsDirty] = useState(false);
  const [savingGlobalVars, setSavingGlobalVars] = useState(false);

  const { data: health } = useQuery({
    queryKey: ['health'],
    queryFn: helmApi.health,
    refetchInterval: 10000,
  });

  const { data: caps } = useQuery({
    queryKey: ['capabilities'],
    queryFn: helmApi.capabilities,
  });

  const { data: authStatus, refetch: refetchAuth } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
  });

  const isAdmin =
    !authStatus?.authEnabled || authStatus?.user?.role === 'admin' || !authStatus?.user;

  const { data: settings } = useQuery({
    queryKey: ['system-settings'],
    queryFn: helmApi.settings,
  });

  const [savingOrder, setSavingOrder] = useState(false);
  const globalQueueOrder: QueueOrder =
    (typeof settings?.queue_order === 'string'
      ? (settings.queue_order as QueueOrder)
      : 'oldest_first') || 'oldest_first';

  const handleSaveGlobalQueueOrder = async (next: QueueOrder) => {
    setSavingOrder(true);
    try {
      await helmApi.saveSettings({ queue_order: next });
      notify('success', 'Default queue order updated');
      qc.invalidateQueries({ queryKey: ['system-settings'] });
      qc.invalidateQueries({ queryKey: ['files'] });
    } catch (e) {
      notify('error', 'Failed to update setting', e instanceof Error ? e.message : undefined);
    } finally {
      setSavingOrder(false);
    }
  };

  const { data: backups = [] } = useQuery({
    queryKey: ['system-backups'],
    queryFn: helmApi.listBackups,
    enabled: isAdmin,
  });

  const { data: backupStatus } = useQuery({
    queryKey: ['system-backup-status'],
    queryFn: helmApi.getBackupStatus,
    enabled: isAdmin,
    refetchInterval: (q) =>
      q.state.data?.inProgress || backingUp || runningScheduledBackup || restoringName !== null
        ? 1000
        : 15000,
  });

  const { data: globalVarsData } = useQuery({
    queryKey: ['global-variables'],
    queryFn: helmApi.getGlobalVariables,
  });

  useEffect(() => {
    if (globalVarsData && !globalVarsDirty) {
      setGlobalVarRows(
        Object.entries(globalVarsData.variables).map(([key, value]) => ({ key, value })),
      );
    }
  }, [globalVarsData, globalVarsDirty]);

  const handleSaveGlobalVars = async () => {
    setSavingGlobalVars(true);
    try {
      const next: Record<string, string> = {};
      for (const row of globalVarRows) {
        const k = row.key.trim();
        if (k) next[k] = row.value;
      }
      const saved = await helmApi.setGlobalVariables(next);
      setGlobalVarRows(Object.entries(saved.variables).map(([key, value]) => ({ key, value })));
      setGlobalVarsDirty(false);
      qc.invalidateQueries({ queryKey: ['global-variables'] });
      notify('success', 'Global variables saved', `${Object.keys(saved.variables).length} variable(s)`);
    } catch (e) {
      notify('error', 'Failed to save global variables', e instanceof Error ? e.message : undefined);
    } finally {
      setSavingGlobalVars(false);
    }
  };

  const { data: backupSchedule } = useQuery({
    queryKey: ['system-backup-schedule'],
    queryFn: helmApi.getBackupSchedule,
    enabled: isAdmin,
    refetchInterval: 30000,
  });

  useEffect(() => {
    if (backupSchedule && !backupScheduleDirty) {
      setBackupScheduleDraft(backupSchedule.config);
    }
  }, [backupSchedule, backupScheduleDirty]);

  const effectiveBackupSched: BackupScheduleConfig = backupScheduleDraft ??
    backupSchedule?.config ?? {
      enabled: false,
      intervalHours: 24,
      preferredHour: 3,
      retentionCount: 7,
    };

  const patchBackupScheduleDraft = (patch: Partial<BackupScheduleConfig>) => {
    setBackupScheduleDraft({ ...effectiveBackupSched, ...patch });
    setBackupScheduleDirty(true);
  };

  const handleSaveBackupSchedule = async () => {
    setSavingBackupSchedule(true);
    try {
      const updated = await helmApi.updateBackupSchedule(effectiveBackupSched);
      qc.setQueryData(['system-backup-schedule'], updated);
      setBackupScheduleDraft(updated.config);
      setBackupScheduleDirty(false);
      qc.invalidateQueries({ queryKey: ['system-backup-schedule'] });
      qc.invalidateQueries({ queryKey: ['system-settings'] });
      notify(
        'success',
        'Backup schedule saved',
        updated.config.enabled
          ? `Every ${updated.config.intervalHours}h · keeping ${updated.config.retentionCount} scheduled snapshots`
          : 'Automatic backups disabled',
      );
    } catch (e) {
      notify('error', 'Failed to save backup schedule', e instanceof Error ? e.message : undefined);
    } finally {
      setSavingBackupSchedule(false);
    }
  };

  const handleRunScheduledBackupNow = async () => {
    setRunningScheduledBackup(true);
    try {
      const res = await helmApi.runScheduledBackupNow();
      const pruneNote =
        res.prunedNames.length > 0 ? ` · pruned ${res.prunedNames.length} old scheduled snapshot(s)` : '';
      notify(
        'success',
        'Scheduled backup completed',
        `${res.backup.name} (${formatBytes(res.backup.sizeBytes)})${pruneNote}`,
      );
      qc.invalidateQueries({ queryKey: ['system-backups'] });
      qc.invalidateQueries({ queryKey: ['system-backup-schedule'] });
      qc.invalidateQueries({ queryKey: ['system-backup-status'] });
    } catch (e) {
      notify('error', 'Scheduled backup failed', e instanceof Error ? e.message : undefined);
      qc.invalidateQueries({ queryKey: ['system-backup-status'] });
    } finally {
      setRunningScheduledBackup(false);
    }
  };

  const { data: users = [] } = useQuery({
    queryKey: ['auth-users'],
    queryFn: helmApi.listUsers,
    enabled: Boolean(authStatus?.hasUsers && isAdmin),
  });

  const methods = useQuery({
    queryKey: ['login-methods', inspectedUser],
    queryFn: () => helmApi.loginMethods(inspectedUser),
    enabled: isAdmin && Boolean(inspectedUser),
  });

  const { data: apiKeys = [] } = useQuery({
    queryKey: ['auth-api-keys'],
    queryFn: helmApi.listApiKeys,
    enabled: Boolean(authStatus?.hasUsers && isAdmin),
  });

  const { data: oidcConfig } = useQuery({
    queryKey: ['auth-oidc-config'],
    queryFn: helmApi.getOidcConfig,
    enabled: Boolean(authStatus?.hasUsers && isAdmin),
  });

  useEffect(() => {
    if (!oidcConfig || oidcDirty) return;
    setOidcEnabled(oidcConfig.enabled);
    setOidcProviderName(oidcConfig.providerName || 'SSO');
    setOidcIssuerUrl(oidcConfig.issuerUrl || '');
    setOidcClientId(oidcConfig.clientId || '');
    setOidcClientSecret('');
    setOidcClearSecret(false);
    setOidcRedirectUri(oidcConfig.redirectUri || '');
    setOidcScopes(oidcConfig.scopes || 'openid email profile');
    setOidcRoleClaim(oidcConfig.roleClaim || 'groups');
    setOidcAdminGroups((oidcConfig.adminGroups ?? []).join(', '));
    setOidcOperatorGroups((oidcConfig.operatorGroups ?? []).join(', '));
    setOidcDefaultRole(oidcConfig.defaultRole ?? 'viewer');
    setOidcAutoProvision(oidcConfig.autoProvisionUsers ?? true);
    setOidcSyncRole(oidcConfig.syncRoleOnLogin ?? true);
    setOidcVerified(oidcConfig.requireVerifiedEmail ?? false);
  }, [oidcConfig, oidcDirty]);

  const handleSaveOidc = async () => {
    setSavingOidc(true);
    try {
      const splitGroups = (raw: string) =>
        raw
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean);
      const updated = await helmApi.updateOidcConfig({
        enabled: oidcEnabled,
        providerName: oidcProviderName.trim() || 'SSO',
        issuerUrl: oidcIssuerUrl.trim(),
        clientId: oidcClientId.trim(),
        clientSecret: oidcClientSecret.trim() ? oidcClientSecret.trim() : undefined,
        clearClientSecret: oidcClearSecret,
        redirectUri: oidcRedirectUri.trim(),
        scopes: oidcScopes.trim() || 'openid email profile',
        roleClaim: oidcRoleClaim.trim() || 'groups',
        adminGroups: splitGroups(oidcAdminGroups),
        operatorGroups: splitGroups(oidcOperatorGroups),
        defaultRole: oidcDefaultRole,
        autoProvisionUsers: oidcAutoProvision,
        syncRoleOnLogin: oidcSyncRole,
        requireVerifiedEmail: oidcVerified,
      });
      setOidcClientSecret('');
      setOidcClearSecret(false);
      setOidcDirty(false);
      qc.setQueryData(['auth-oidc-config'], updated);
      qc.invalidateQueries({ queryKey: ['auth-status'] });
      notify('success', 'OIDC / SSO settings saved');
    } catch (e) {
      notify('error', 'Failed to save OIDC settings', e instanceof Error ? e.message : undefined);
    } finally {
      setSavingOidc(false);
    }
  };

  const handleBackup = async () => {
    setBackingUp(true);
    try {
      const res = await helmApi.createBackup();
      notify('success', 'SQLite backup created', `${res.name} (${formatBytes(res.sizeBytes)})`);
      qc.invalidateQueries({ queryKey: ['system-backups'] });
      qc.invalidateQueries({ queryKey: ['system-backup-status'] });
    } catch (e) {
      notify('error', 'Backup failed', e instanceof Error ? e.message : undefined);
      qc.invalidateQueries({ queryKey: ['system-backup-status'] });
    } finally {
      setBackingUp(false);
    }
  };

  const handleResetBackupStatus = async () => {
    setResettingBackupStatus(true);
    try {
      const res = await helmApi.resetBackupStatus();
      qc.setQueryData(['system-backup-status'], res.status);
      qc.invalidateQueries({ queryKey: ['system-backups'] });
      const cleanedMsg =
        res.cleanedTempFiles.length > 0
          ? `Cleaned ${res.cleanedTempFiles.length} orphaned temp file(s)`
          : `Cleared ${res.previousState} state`;
      notify('success', 'Backup status reset', cleanedMsg);
    } catch (e) {
      notify('error', 'Failed to reset backup status', e instanceof Error ? e.message : undefined);
    } finally {
      setResettingBackupStatus(false);
    }
  };

  const handleRestore = async (name: string) => {
    if (
      !window.confirm(
        `Restore live database from "${name}"?\n\nHelm will automatically create a pre-restore safety snapshot first. Active jobs must be paused/stopped.`,
      )
    ) {
      return;
    }
    setRestoringName(name);
    try {
      const res = await helmApi.restoreBackup(name);
      notify(
        'success',
        'Database restored live',
        `${res.restoredTables} tables restored (safety backup: ${res.safetyBackup})`,
      );
      qc.invalidateQueries();
      onAuthChanged?.();
    } catch (e) {
      notify('error', 'Restore failed', e instanceof Error ? e.message : undefined);
    } finally {
      setRestoringName(null);
    }
  };

  const handleDeleteBackup = async (name: string) => {
    if (!window.confirm(`Delete backup file "${name}"?`)) return;
    try {
      await helmApi.deleteBackup(name);
      notify('info', 'Backup deleted', name);
      qc.invalidateQueries({ queryKey: ['system-backups'] });
      qc.invalidateQueries({ queryKey: ['system-backup-status'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleInitialSetup = async () => {
    if (!setupUser.trim() || setupPass.length < 8) {
      notify('error', 'Username and password (min 8 chars) are required');
      return;
    }
    setSetupBusy(true);
    try {
      await helmApi.authSetup(setupUser.trim(), setupPass);
      setSetupPass('');
      notify('success', 'Local authentication enabled', `Signed in as ${setupUser.trim()}`);
      await refetchAuth();
      qc.invalidateQueries({ queryKey: ['auth-users'] });
      qc.invalidateQueries({ queryKey: ['auth-api-keys'] });
      onAuthChanged?.();
    } catch (e) {
      notify('error', 'Auth setup failed', e instanceof Error ? e.message : undefined);
    } finally {
      setSetupBusy(false);
    }
  };

  const handleToggleAuthMode = async (enable: boolean) => {
    let pw: string | undefined;
    if (!enable) {
      const entered = window.prompt(
        'Enter your current admin password to disable local authentication:',
      );
      if (!entered) return;
      pw = entered;
    }
    try {
      await helmApi.authSetMode(enable, pw);
      notify('success', enable ? 'Authentication enabled' : 'Authentication disabled');
      await refetchAuth();
      onAuthChanged?.();
    } catch (e) {
      notify('error', 'Failed to update auth mode', e instanceof Error ? e.message : undefined);
    }
  };

  const handleChangePassword = async () => {
    if (!currPass || newPass.length < 8) {
      notify('error', 'Enter current password and a new password (min 8 chars)');
      return;
    }
    setPwBusy(true);
    try {
      await helmApi.authChangePassword(currPass, newPass);
      setCurrPass('');
      setNewPass('');
      notify('success', 'Password updated', 'Other active sessions were signed out');
    } catch (e) {
      notify('error', 'Password change failed', e instanceof Error ? e.message : undefined);
    } finally {
      setPwBusy(false);
    }
  };

  const handleCreateUser = async () => {
    if (!newUsername.trim() || newUserPass.length < 8) {
      notify('error', 'Username and password (min 8 chars) are required');
      return;
    }
    try {
      await helmApi.createUser(newUsername.trim(), newUserPass, newUserRole);
      setNewUsername('');
      setNewUserPass('');
      notify('success', 'User created');
      qc.invalidateQueries({ queryKey: ['auth-users'] });
    } catch (e) {
      notify('error', 'Create user failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDeleteUser = async (id: string, username: string) => {
    if (!window.confirm(`Delete user "${username}"?`)) return;
    try {
      await helmApi.deleteUser(id);
      notify('info', 'User deleted', username);
      qc.invalidateQueries({ queryKey: ['auth-users'] });
    } catch (e) {
      notify('error', 'Delete user failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleResetUserPassword = async (id: string, username: string) => {
    if (
      !window.confirm(
        `Issue a one-time temporary password for "${username}"?\n\nThis revokes all active sessions for this user and requires them to set a new password on their next sign-in.`,
      )
    ) {
      return;
    }
    try {
      const res = await helmApi.resetUserPassword(id, { requireChange: true });
      setRevealedTempPassword({ username: res.user.username, password: res.temporaryPassword });
      qc.invalidateQueries({ queryKey: ['auth-users'] });
      notify(
        'success',
        'Temporary password issued',
        `Copy the password for ${username} now — it will not be shown again`,
      );
    } catch (e) {
      notify('error', 'Password reset failed', e instanceof Error ? e.message : undefined);
    }
  };

  const changeRole = async (id: string, username: string, role: UserRole) => {
    if (!window.confirm(`Change ${username} to ${role}? This signs them out on every device. Provider group sync may change the role on their next sign-in.`)) return;
    try {
      await helmApi.setUserRole(id, role);
      await qc.invalidateQueries({ queryKey: ['auth-users'] });
      if (id === authStatus?.user?.id) onAuthChanged?.();
      notify('success', 'Role updated', username);
    } catch (e) {
      notify('error', 'Role change failed', e instanceof Error ? e.message : undefined);
    }
  };

  const saveKeyName = async () => {
    if (!renaming) return;
    try {
      await helmApi.renameApiKey(renaming.id, renaming.name.trim());
      setRenaming(null);
      await qc.invalidateQueries({ queryKey: ['auth-api-keys'] });
      notify('success', 'API key renamed');
    } catch (e) {
      notify('error', 'Rename failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleCreateApiKey = async () => {
    if (!keyName.trim()) {
      notify('error', 'API key label is required');
      return;
    }
    try {
      const days = Number(keyDays);
      if (!Number.isInteger(days) || days < 0 || days > 36500) {
        notify('error', 'Enter a whole number of days from 0 to 36500');
        return;
      }
      const res = await helmApi.createApiKey({
        name: keyName.trim(),
        scope: keyScope,
        expiresInDays: Number.isFinite(days) && days > 0 ? days : null,
      });
      setKeyName('');
      setRevealedKey(res.apiKey);
      notify('success', 'API key generated', 'Copy it now — it will not be shown again');
      qc.invalidateQueries({ queryKey: ['auth-api-keys'] });
    } catch (e) {
      notify('error', 'Create API key failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDeleteApiKey = async (id: string, name: string) => {
    if (!window.confirm(`Revoke and delete API key "${name}"?`)) return;
    try {
      await helmApi.deleteApiKey(id);
      notify('info', 'API key revoked', name);
      qc.invalidateQueries({ queryKey: ['auth-api-keys'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  return (
    <div className="space-y-5">
      {/* Engine Status */}
      <Panel>
        <PanelHeader
          title="Helm Engine Status"
          subtitle="Clean-room Rust backend + SQLite WAL store"
          icon={<ShieldCheck className="h-4 w-4 text-emerald-400" />}
          action={
            <Button variant="primary" size="xs" disabled={backingUp} onClick={handleBackup}>
              <Database className="h-3.5 w-3.5" />
              {backingUp ? 'Backing up…' : 'Create Hot Backup'}
            </Button>
          }
        />
        <div className="p-4 grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-4 gap-3 text-xs">
          <div className="rounded-xl border border-slate-800 bg-inset p-3">
            <div className="text-slate-400">Version</div>
            <div className="mt-1 font-mono text-sm font-semibold text-slate-100">
              v{health?.version ?? '0.1.0'}
            </div>
          </div>
          <div className="rounded-xl border border-slate-800 bg-inset p-3">
            <div className="text-slate-400">Uptime</div>
            <div className="mt-1 font-mono text-sm font-semibold text-slate-100">
              {formatUptime(health?.uptimeSecs)}
            </div>
          </div>
          <div className="rounded-xl border border-slate-800 bg-inset p-3 sm:col-span-2">
            <div className="text-slate-400">Data Directory</div>
            <div className="mt-1 font-mono text-xs text-cyan-300 truncate">
              {health?.dataDir ?? '—'}
            </div>
          </div>
        </div>
      </Panel>

      {/* Queue & Scheduling Defaults */}
      <Panel>
        <PanelHeader
          title="Queue & Scheduling Defaults"
          subtitle="Global default dispatch order for libraries set to Inherit Global Default"
          icon={<ListOrdered className="h-4 w-4 text-cyan-400" />}
        />
        <div className="p-4 flex flex-wrap items-center justify-between gap-4 text-xs">
          <div className="max-w-xl text-slate-400">
            Workers always drain higher-priority libraries first (configurable per library from{' '}
            <span className="font-mono text-slate-300">-1000</span> to{' '}
            <span className="font-mono text-slate-300">+1000</span>). Within each priority tier,
            libraries without a per-library override use this global ordering policy.
          </div>
          <Select
            className="!w-56"
            value={globalQueueOrder}
            disabled={!isAdmin || savingOrder}
            title={!isAdmin ? 'Admin role required to change system settings' : undefined}
            onChange={(e) => handleSaveGlobalQueueOrder(e.target.value as QueueOrder)}
          >
            <option value="oldest_first">Oldest Added First (FIFO)</option>
            <option value="newest_first">Newest Added First</option>
            <option value="largest_first">Largest File First</option>
            <option value="smallest_first">Smallest File First</option>
            <option value="bitrate_desc">Highest Bitrate First</option>
            <option value="path_asc">Path A → Z</option>
            <option value="path_desc">Path Z → A</option>
            <option value="modified_newest">Recently Modified First</option>
          </Select>
        </div>
      </Panel>

      {/* Security & Optional Local Auth */}
      <Panel>
        <PanelHeader
          title="Security & Optional Local Authentication"
          subtitle="Argon2id password hashing, HTTP-only session cookies, CSRF origin checks, and scoped API keys"
          icon={<Lock className="h-4 w-4 text-cyan-400" />}
          action={
            authStatus?.hasUsers && isAdmin ? (
              <Button
                variant={authStatus.authEnabled ? 'secondary' : 'emerald'}
                size="xs"
                onClick={() => handleToggleAuthMode(!authStatus.authEnabled)}
              >
                {authStatus.authEnabled ? 'Disable Auth' : 'Re-Enable Auth'}
              </Button>
            ) : undefined
          }
        />
        <div className="p-4 space-y-4 text-xs">
          {!authStatus?.hasUsers ? (
            <div className="rounded-xl border border-slate-800 bg-inset p-4 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <div>
                  <div className="font-semibold text-slate-100">
                    Authentication is currently disabled (Open Homelab Mode)
                  </div>
                  <p className="text-slate-400 mt-0.5">
                    Create an initial admin account below to lock down the Web UI and API with
                    HTTP-only sessions and scoped API keys.
                  </p>
                </div>
                <Badge variant="neutral">Open</Badge>
              </div>
              <div className="grid grid-cols-1 md:grid-cols-3 gap-2.5">
                <Input
                  placeholder="Admin username"
                  value={setupUser}
                  onChange={(e) => setSetupUser(e.target.value)}
                />
                <Input
                  type="password"
                  placeholder="Password (min 8 characters)"
                  value={setupPass}
                  onChange={(e) => setSetupPass(e.target.value)}
                />
                <Button variant="primary" disabled={setupBusy} onClick={handleInitialSetup}>
                  <Lock className="h-3.5 w-3.5" />
                  {setupBusy ? 'Enabling…' : 'Create Admin & Enable Auth'}
                </Button>
              </div>
            </div>
          ) : (
            <div className="space-y-4">
              {/* Status + Change Password */}
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-4">
                <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2.5">
                  <div className="flex items-center justify-between">
                    <span className="font-semibold text-slate-200 flex items-center gap-1.5">
                      <Lock className="h-3.5 w-3.5 text-cyan-400" /> Session Status
                    </span>
                    <Badge variant={authStatus.authEnabled ? 'emerald' : 'amber'}>
                      {authStatus.authEnabled ? 'Protected' : 'Disabled'}
                    </Badge>
                  </div>
                  <div className="text-slate-400 flex flex-wrap items-center gap-1.5">
                    <span>Signed in as:</span>
                    <span className="font-mono text-slate-100">
                      {authStatus.user?.username ?? 'Anonymous (auth paused)'}
                    </span>
                    {authStatus.user && (
                      <Badge variant="cyan">{authStatus.user.role}</Badge>
                    )}
                    {authStatus.authMethod && (
                      <Badge variant="neutral">
                        {authStatus.authMethod === 'sso'
                          ? `SSO · ${authStatus.authProviderName ?? authStatus.authProvider ?? 'provider'}`
                          : authStatus.authMethod === 'api_key'
                            ? 'API Key'
                            : 'Local Password'}
                      </Badge>
                    )}
                  </div>
                  {authStatus.user && (
                    <div className="pt-2 border-t border-slate-800 space-y-2">
                      <div className="text-[11px] text-slate-400">Change Your Password</div>
                      <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
                        <Input
                          type="password"
                          placeholder="Current password"
                          value={currPass}
                          onChange={(e) => setCurrPass(e.target.value)}
                        />
                        <Input
                          type="password"
                          placeholder="New password (8+ chars)"
                          value={newPass}
                          onChange={(e) => setNewPass(e.target.value)}
                        />
                      </div>
                      <Button
                        variant="secondary"
                        size="xs"
                        disabled={pwBusy}
                        onClick={handleChangePassword}
                      >
                        {pwBusy ? 'Updating…' : 'Update Password'}
                      </Button>
                    </div>
                  )}
                </div>

                {/* Users Management */}
                {isAdmin && (
                  <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-2.5">
                    <div className="font-semibold text-slate-200 flex items-center gap-1.5">
                      <Users className="h-3.5 w-3.5 text-cyan-400" /> Users ({users.length})
                    </div>
                    {revealedTempPassword && (
                      <div className="rounded-lg border border-amber-500/40 bg-amber-500/10 p-2.5 flex items-center justify-between gap-2">
                        <div className="min-w-0">
                          <div className="text-[11px] font-semibold text-amber-200">
                            Temporary password for {revealedTempPassword.username} (shown once):
                          </div>
                          <div className="font-mono text-xs text-amber-100 break-all mt-0.5">
                            {revealedTempPassword.password}
                          </div>
                        </div>
                        <div className="flex items-center gap-1 shrink-0">
                          <Button
                            variant="secondary"
                            size="xs"
                            onClick={async () => {
                              try {
                                await navigator.clipboard.writeText(revealedTempPassword.password);
                                notify('success', 'Copied temporary password');
                              } catch {
                                notify(
                                  'error',
                                  'Clipboard unavailable',
                                  'Select and copy the temporary password manually.',
                                );
                              }
                            }}
                          >
                            <Copy className="h-3 w-3" /> Copy
                          </Button>
                          <Button
                            variant="ghost"
                            size="xs"
                            onClick={() => setRevealedTempPassword(null)}
                          >
                            Dismiss
                          </Button>
                        </div>
                      </div>
                    )}
                    <div className="space-y-1.5 max-h-48 overflow-y-auto">
                      {users.map((u) => (
                        <div
                          key={u.id}
                          className="flex items-center justify-between gap-2 rounded-lg border border-slate-800/80 bg-panel px-2.5 py-1.5"
                        >
                          <div className="flex flex-wrap items-center gap-2">
                            <span className="font-mono text-slate-100">{u.username}</span>
                            {u.mustChangePassword && (
                              <Badge variant="amber">Temp Password</Badge>
                            )}
                            {u.ssoOnly && <Badge variant="violet">SSO-only</Badge>}
                            <Select value={u.role} aria-label={`Role for ${u.username}`}
                              className="!w-28"
                              onChange={e => changeRole(u.id, u.username, e.target.value as UserRole)}>
                              {['viewer', 'operator', 'admin'].map(role => <option key={role}>{role}</option>)}
                            </Select>
                            <Button size="xs" variant="ghost" aria-expanded={inspectedUser === u.id}
                              onClick={() => setInspectedUser(inspectedUser === u.id ? '' : u.id)}>Sign-in methods</Button>
                            {!u.ssoOnly && (
                              <Button
                                size="xs"
                                variant="ghost"
                                onClick={() => handleResetUserPassword(u.id, u.username)}
                              >
                                Reset Password
                              </Button>
                            )}
                            {inspectedUser === u.id && <span role="status" className="break-all text-xs text-slate-400">
                              {methods.isError ? 'Could not load sign-in methods' : !methods.data ? 'Loading…' :
                                [methods.data.password && 'Password', ...methods.data.providers.map(p =>
                                  [p.issuer, p.email].filter(Boolean).join(' · '))].filter(Boolean).join(', ') || 'None'}
                            </span>}
                          </div>
                          <Button
                            variant="danger"
                            size="xs"
                            onClick={() => handleDeleteUser(u.id, u.username)}
                          >
                            <Trash2 className="h-3 w-3" />
                          </Button>
                        </div>
                      ))}
                    </div>
                    <div className="grid grid-cols-1 sm:grid-cols-4 gap-1.5 pt-1 border-t border-slate-800">
                      <Input
                        placeholder="username"
                        value={newUsername}
                        onChange={(e) => setNewUsername(e.target.value)}
                      />
                      <Input
                        type="password"
                        placeholder="password"
                        value={newUserPass}
                        onChange={(e) => setNewUserPass(e.target.value)}
                      />
                      <Select
                        value={newUserRole}
                        onChange={(e) => setNewUserRole(e.target.value as UserRole)}
                      >
                        <option value="operator">operator</option>
                        <option value="viewer">viewer</option>
                        <option value="admin">admin</option>
                      </Select>
                      <Button variant="secondary" size="xs" onClick={handleCreateUser}>
                        <UserPlus className="h-3.5 w-3.5" /> Add
                      </Button>
                    </div>
                  </div>
                )}
              </div>

              {/* Scoped API Keys */}
              {isAdmin && (
                <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3">
                  <div className="flex items-center justify-between flex-wrap gap-2">
                    <div className="font-semibold text-slate-200 flex items-center gap-1.5">
                      <KeyRound className="h-3.5 w-3.5 text-amber-400" /> Scoped API Keys (
                      {apiKeys.length})
                    </div>
                    <span className="font-mono text-[11px] text-slate-400">
                      Header: X-Api-Key: hlm_key_… or Authorization: Bearer hlm_key_…
                    </span>
                  </div>

                  {revealedKey && (
                    <div className="rounded-lg border border-emerald-500/40 bg-emerald-500/10 p-3 flex items-center justify-between gap-2">
                      <div className="min-w-0">
                        <div className="text-[11px] font-semibold text-emerald-300">
                          Copy your new API key now (shown once):
                        </div>
                        <div className="font-mono text-xs text-emerald-100 break-all mt-0.5">
                          {revealedKey}
                        </div>
                      </div>
                      <Button
                        variant="emerald"
                        size="xs"
                        onClick={async () => {
                          try {
                            await navigator.clipboard.writeText(revealedKey);
                            notify('success', 'Copied API key');
                          } catch {
                            notify('error', 'Clipboard unavailable', 'Select and copy the key manually.');
                          }
                        }}
                      >
                        <Copy className="h-3.5 w-3.5" /> Copy
                      </Button>
                      <Button variant="ghost" size="xs" onClick={() => setRevealedKey(null)}>Dismiss</Button>
                    </div>
                  )}

                  <div className="grid grid-cols-1 sm:grid-cols-4 gap-2">
                    <Input
                      placeholder="Key label (e.g. Monitoring)"
                      value={keyName}
                      onChange={(e) => setKeyName(e.target.value)}
                    />
                    <Select
                      value={keyScope}
                      onChange={(e) => setKeyScope(e.target.value as ApiKeyScope)}
                    >
                      <option value="read">read (GET/SSE only)</option>
                      <option value="write">write (jobs/libraries/flows)</option>
                      <option value="admin">admin (full access)</option>
                    </Select>
                    <Input
                      type="number"
                      min={0}
                      placeholder="Expires in days (0=never)"
                      value={keyDays}
                      onChange={(e) => setKeyDays(e.target.value)}
                    />
                    <Button variant="primary" size="xs" onClick={handleCreateApiKey}>
                      <Plus className="h-3.5 w-3.5" /> Generate Key
                    </Button>
                  </div>

                  {apiKeys.length > 0 && (
                    <div className="space-y-1.5">
                      {apiKeys.map((k) => (
                        <div
                          key={k.id}
                          className="flex items-center justify-between gap-2 rounded-lg border border-slate-800/80 bg-panel px-3 py-2"
                        >
                          <div className="flex items-center gap-2 flex-wrap">
                            {renaming?.id === k.id ? (
                              <form className="flex items-center gap-2" onSubmit={e => { e.preventDefault(); void saveKeyName(); }}>
                                <Input autoFocus required maxLength={100} aria-label="New key name" value={renaming.name}
                                  onChange={e => setRenaming({id: k.id, name: e.target.value})} />
                                <Button size="xs" type="submit">Save</Button>
                                <Button size="xs" type="button" variant="ghost" onClick={() => setRenaming(null)}>Cancel</Button>
                              </form>
                            ) : <>
                              <span className="font-medium text-slate-100">{k.name}</span>
                              {k.envManaged ? (
                                <Badge variant="violet">Env-managed</Badge>
                              ) : (
                                <Button size="xs" variant="ghost" onClick={() => setRenaming({id: k.id, name: k.name})}>Rename</Button>
                              )}
                            </>}
                            <Badge variant="neutral" className="font-mono">
                              {k.keyPrefix}…
                            </Badge>
                            <Badge
                              variant={
                                k.scope === 'admin'
                                  ? 'rose'
                                  : k.scope === 'write'
                                    ? 'amber'
                                    : 'cyan'
                              }
                            >
                              {k.scope}
                            </Badge>
                            {k.lastUsedAt && (
                              <span className="text-[11px] text-slate-400">
                                used {formatRelativeTime(k.lastUsedAt)}
                              </span>
                            )}
                          </div>
                          {!k.envManaged && (
                            <Button
                              variant="danger"
                              size="xs"
                              onClick={() => handleDeleteApiKey(k.id, k.name)}
                            >
                              <Trash2 className="h-3.5 w-3.5" />
                            </Button>
                          )}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              )}

              {/* Optional OpenID Connect (OIDC / SSO) */}
              {isAdmin && (
                <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex items-center gap-2">
                      <ShieldCheck className="h-3.5 w-3.5 text-cyan-400" />
                      <span className="font-semibold text-slate-200">
                        External SSO (OpenID Connect / OIDC)
                      </span>
                      <Badge variant={oidcEnabled ? 'emerald' : 'neutral'}>
                        {oidcEnabled ? 'Enabled' : 'Disabled'}
                      </Badge>
                    </div>
                    <div className="flex items-center gap-2">
                      <Switch
                        checked={oidcEnabled}
                        onChange={(v) => {
                          setOidcEnabled(v);
                          setOidcDirty(true);
                        }}
                      />
                      <Button
                        variant="primary"
                        size="xs"
                        disabled={savingOidc}
                        onClick={handleSaveOidc}
                      >
                        <Save className="h-3.5 w-3.5" />
                        {savingOidc ? 'Saving…' : 'Save OIDC'}
                      </Button>
                    </div>
                  </div>
                  <p className="text-[11px] text-slate-400">
                    Connect Authentik, Authelia, Keycloak, Okta, or Google Workspace via PKCE S256 + JWKS
                    verification. Local break-glass admin sign-in always remains available. Callback URL:{' '}
                    <code className="font-mono text-slate-300">
                      {`${window.location.origin}/api/v1/auth/oidc/callback`}
                    </code>
                  </p>
                  <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2.5">
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Provider Button Label
                      </label>
                      <Input
                        value={oidcProviderName}
                        placeholder="Authentik"
                        onChange={(e) => {
                          setOidcProviderName(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Issuer URL
                      </label>
                      <Input
                        value={oidcIssuerUrl}
                        placeholder="https://auth.example.com/application/o/helm"
                        onChange={(e) => {
                          setOidcIssuerUrl(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Client ID
                      </label>
                      <Input
                        value={oidcClientId}
                        placeholder="helm-web"
                        onChange={(e) => {
                          setOidcClientId(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Client Secret {oidcConfig?.hasClientSecret ? '(configured)' : '(optional for public PKCE)'}
                      </label>
                      <Input
                        type="password"
                        value={oidcClientSecret}
                        placeholder={
                          oidcConfig?.hasClientSecret
                            ? 'Leave blank to keep existing secret'
                            : 'Optional confidential client secret'
                        }
                        onChange={(e) => {
                          setOidcClientSecret(e.target.value);
                          if (e.target.value) setOidcClearSecret(false);
                          setOidcDirty(true);
                        }}
                      />
                      {oidcConfig?.hasClientSecret && (
                        <label className="mt-1 inline-flex items-center gap-1.5 text-[11px] text-slate-400 cursor-pointer">
                          <input
                            type="checkbox"
                            className="accent-cyan-500"
                            checked={oidcClearSecret}
                            onChange={(e) => {
                              setOidcClearSecret(e.target.checked);
                              setOidcDirty(true);
                            }}
                          />
                          Clear stored secret on save
                        </label>
                      )}
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Redirect URI (optional override)
                      </label>
                      <Input
                        value={oidcRedirectUri}
                        placeholder={`${window.location.origin}/api/v1/auth/oidc/callback`}
                        onChange={(e) => {
                          setOidcRedirectUri(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Scopes
                      </label>
                      <Input
                        value={oidcScopes}
                        placeholder="openid email profile"
                        onChange={(e) => {
                          setOidcScopes(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Role / Groups Claim
                      </label>
                      <Input
                        value={oidcRoleClaim}
                        placeholder="groups"
                        onChange={(e) => {
                          setOidcRoleClaim(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Admin Groups (comma-separated)
                      </label>
                      <Input
                        value={oidcAdminGroups}
                        placeholder="helm-admins, admins"
                        onChange={(e) => {
                          setOidcAdminGroups(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                    <div>
                      <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                        Operator Groups (comma-separated)
                      </label>
                      <Input
                        value={oidcOperatorGroups}
                        placeholder="media-ops, operators"
                        onChange={(e) => {
                          setOidcOperatorGroups(e.target.value);
                          setOidcDirty(true);
                        }}
                      />
                    </div>
                  </div>
                  <div className="flex flex-wrap items-center gap-4 pt-1 border-t border-slate-800/80">
                    <div className="flex items-center gap-2">
                      <span className="text-[11px] text-slate-400">Default Role:</span>
                      <Select
                        className="!w-32"
                        value={oidcDefaultRole}
                        onChange={(e) => {
                          setOidcDefaultRole(e.target.value as UserRole);
                          setOidcDirty(true);
                        }}
                      >
                        <option value="viewer">viewer</option>
                        <option value="operator">operator</option>
                        <option value="admin">admin</option>
                      </Select>
                    </div>
                    <label className="inline-flex items-center gap-1.5 text-[11px] text-slate-300 cursor-pointer">
                      <input
                        type="checkbox"
                        className="accent-cyan-500"
                        checked={oidcAutoProvision}
                        onChange={(e) => {
                          setOidcAutoProvision(e.target.checked);
                          setOidcDirty(true);
                        }}
                      />
                      Auto-provision new SSO users
                    </label>
                    <label className="inline-flex items-center gap-1.5 text-[11px] text-slate-300 cursor-pointer">
                      <input
                        type="checkbox"
                        className="accent-cyan-500"
                        checked={oidcSyncRole}
                        onChange={(e) => {
                          setOidcSyncRole(e.target.checked);
                          setOidcDirty(true);
                        }}
                      />
                      Sync role from groups on every login
                    </label>
                    <label className="inline-flex items-center gap-1.5 text-[11px] text-slate-300">
                      <input type="checkbox" className="accent-cyan-500" checked={oidcVerified}
                        onChange={e => { setOidcVerified(e.target.checked); setOidcDirty(true); }} />
                      Require a verified email in the provider’s ID token
                    </label>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      </Panel>

      {/* Database Backups & Live Restore */}
      {isAdmin && (
        <Panel>
          <PanelHeader
            title={`Database Backups & Live Restore (${backups.length})`}
            subtitle="Consistent SQLite WAL hot backups via VACUUM INTO with transactional live restore"
            icon={<Database className="h-4 w-4 text-emerald-400" />}
            action={
              <Button
                variant="secondary"
                size="xs"
                disabled={backingUp || Boolean(backupStatus?.inProgress)}
                onClick={handleBackup}
              >
                <Plus className="h-3.5 w-3.5" /> New Snapshot
              </Button>
            }
          />
          <div className="p-4 space-y-4 text-xs">
            {/* Live Backup Progress & Stale State Recovery */}
            {backupStatus && (
              <div className="rounded-xl border border-slate-800 bg-inset px-3.5 py-2.5 space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-semibold text-slate-100">Backup Status</span>
                    <Badge
                      variant={
                        backupStatus.state === 'running'
                          ? 'cyan'
                          : backupStatus.state === 'completed'
                            ? 'emerald'
                            : backupStatus.state === 'stale'
                              ? 'amber'
                              : backupStatus.state === 'failed'
                                ? 'rose'
                                : 'neutral'
                      }
                    >
                      {backupStatus.state === 'running'
                        ? 'In Progress'
                        : backupStatus.state === 'completed'
                          ? 'Completed'
                          : backupStatus.state === 'stale'
                            ? 'Stale'
                            : backupStatus.state === 'failed'
                              ? 'Failed'
                              : 'Idle'}
                    </Badge>
                    {backupStatus.backupName && backupStatus.state !== 'idle' && (
                      <span className="font-mono text-[11px] text-slate-300">
                        {backupStatus.backupName}
                      </span>
                    )}
                    {backupStatus.inProgress && backupStatus.stage && (
                      <span className="text-[11px] text-cyan-300">({backupStatus.stage})</span>
                    )}
                    {backupStatus.state === 'completed' && backupStatus.completedAt && (
                      <span className="text-[11px] text-slate-400">
                        {formatRelativeTime(backupStatus.completedAt)}
                        {backupStatus.sizeBytes != null
                          ? ` · ${formatBytes(backupStatus.sizeBytes)}`
                          : ''}
                      </span>
                    )}
                    {backupStatus.state === 'idle' && backupStatus.lastCompletedName && (
                      <span className="text-[11px] text-slate-400">
                        Last snapshot:{' '}
                        <span className="font-mono text-slate-300">
                          {backupStatus.lastCompletedName}
                        </span>
                        {backupStatus.lastCompletedAt
                          ? ` (${formatRelativeTime(backupStatus.lastCompletedAt)})`
                          : ''}
                      </span>
                    )}
                  </div>
                  {(backupStatus.stale || backupStatus.state === 'failed') && (
                    <Button
                      variant="secondary"
                      size="xs"
                      disabled={resettingBackupStatus}
                      onClick={handleResetBackupStatus}
                    >
                      <RotateCcw className="h-3 w-3" />
                      {resettingBackupStatus ? 'Resetting…' : 'Reset Status'}
                    </Button>
                  )}
                </div>

                {backupStatus.inProgress && (
                  <div className="space-y-1">
                    <div className="h-1.5 w-full overflow-hidden rounded-full bg-slate-800">
                      <div
                        className="h-full rounded-full bg-cyan-400 transition-all"
                        style={{ width: `${Math.max(5, Math.min(100, backupStatus.progressPct))}%` }}
                      />
                    </div>
                    <div className="flex items-center justify-between text-[11px] text-slate-400 font-mono">
                      <span>{backupStatus.progressPct.toFixed(0)}%</span>
                      {backupStatus.bytesWritten != null &&
                        backupStatus.estimatedTotalBytes != null && (
                          <span>
                            {formatBytes(backupStatus.bytesWritten)} /{' '}
                            {formatBytes(backupStatus.estimatedTotalBytes)}
                          </span>
                        )}
                    </div>
                  </div>
                )}

                {backupStatus.stale && (
                  <div className="rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-1.5 text-[11px] text-amber-200">
                    {backupStatus.staleReason ||
                      'A previous backup was interrupted before completing.'}
                    {backupStatus.orphanedTempFiles.length > 0 && (
                      <span className="ml-1 font-mono">
                        (orphaned temp: {backupStatus.orphanedTempFiles.join(', ')})
                      </span>
                    )}
                  </div>
                )}

                {backupStatus.state === 'failed' && backupStatus.error && (
                  <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-1.5 text-[11px] text-rose-200">
                    Backup error: {backupStatus.error}
                  </div>
                )}
              </div>
            )}

            {/* Scheduled Rotating Backups */}
            <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-2">
                  <Clock className="h-3.5 w-3.5 text-cyan-400" />
                  <span className="font-semibold text-slate-100">Scheduled Rotating Backups</span>
                  <Badge variant={effectiveBackupSched.enabled ? 'emerald' : 'neutral'}>
                    {effectiveBackupSched.enabled ? 'Enabled' : 'Disabled'}
                  </Badge>
                  {backupSchedule?.serverTimezone && (
                    <Badge variant="neutral" className="font-mono">
                      Server {backupSchedule.serverTimezone}
                    </Badge>
                  )}
                </div>
                <div className="flex items-center gap-2">
                  <Switch
                    checked={effectiveBackupSched.enabled}
                    onChange={(enabled) => patchBackupScheduleDraft({ enabled })}
                  />
                  <Button
                    variant="secondary"
                    size="xs"
                    disabled={runningScheduledBackup}
                    onClick={handleRunScheduledBackupNow}
                    title="Run a scheduled backup and apply retention rotation immediately"
                  >
                    <Play className="h-3 w-3" />
                    {runningScheduledBackup ? 'Running…' : 'Run Now'}
                  </Button>
                  <Button
                    variant="primary"
                    size="xs"
                    disabled={savingBackupSchedule || !backupScheduleDirty}
                    onClick={handleSaveBackupSchedule}
                  >
                    <Save className="h-3 w-3" />
                    {savingBackupSchedule ? 'Saving…' : 'Save Schedule'}
                  </Button>
                </div>
              </div>

              <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                <div>
                  <label className="block text-[11px] text-slate-400 mb-1">
                    Interval (hours, 1–720)
                  </label>
                  <div className="flex items-center gap-1.5">
                    <Select
                      value={
                        [1, 6, 12, 24, 48, 168].includes(effectiveBackupSched.intervalHours)
                          ? String(effectiveBackupSched.intervalHours)
                          : 'custom'
                      }
                      onChange={(e) => {
                        if (e.target.value !== 'custom') {
                          patchBackupScheduleDraft({ intervalHours: Number(e.target.value) });
                        }
                      }}
                    >
                      <option value="1">Hourly (1h)</option>
                      <option value="6">Every 6h</option>
                      <option value="12">Every 12h</option>
                      <option value="24">Daily (24h)</option>
                      <option value="48">Every 2 days (48h)</option>
                      <option value="168">Weekly (168h)</option>
                      <option value="custom">Custom</option>
                    </Select>
                    <Input
                      type="number"
                      min={1}
                      max={720}
                      className="!w-20 font-mono"
                      value={effectiveBackupSched.intervalHours}
                      onChange={(e) => {
                        const n = Math.max(1, Math.min(720, Math.trunc(Number(e.target.value) || 1)));
                        patchBackupScheduleDraft({ intervalHours: n });
                      }}
                    />
                  </div>
                </div>

                <div>
                  <label className="block text-[11px] text-slate-400 mb-1">
                    Preferred Server Hour (daily/weekly)
                  </label>
                  <Select
                    disabled={effectiveBackupSched.intervalHours % 24 !== 0}
                    value={String(effectiveBackupSched.preferredHour)}
                    onChange={(e) =>
                      patchBackupScheduleDraft({ preferredHour: Number(e.target.value) })
                    }
                  >
                    {Array.from({ length: 24 }, (_, h) => (
                      <option key={h} value={String(h)}>
                        {h.toString().padStart(2, '0')}:00
                      </option>
                    ))}
                  </Select>
                </div>

                <div>
                  <label className="block text-[11px] text-slate-400 mb-1">
                    Keep Scheduled Snapshots (1–365)
                  </label>
                  <Input
                    type="number"
                    min={1}
                    max={365}
                    className="font-mono"
                    value={effectiveBackupSched.retentionCount}
                    onChange={(e) => {
                      const n = Math.max(1, Math.min(365, Math.trunc(Number(e.target.value) || 1)));
                      patchBackupScheduleDraft({ retentionCount: n });
                    }}
                  />
                </div>
              </div>

              <div className="flex flex-wrap items-center justify-between gap-2 text-[11px] text-slate-400 pt-1 border-t border-slate-800/80">
                <div className="flex flex-wrap items-center gap-3">
                  <span>
                    Scheduled retained:{' '}
                    <span className="font-mono text-slate-200">
                      {backupSchedule?.scheduledBackupCount ?? 0} /{' '}
                      {backupSchedule?.config.retentionCount ?? effectiveBackupSched.retentionCount}
                    </span>
                  </span>
                  {backupSchedule?.nextRunAt && (
                    <span>
                      Next run:{' '}
                      <span className="font-mono text-cyan-300" title={backupSchedule.nextRunAt}>
                        {new Date(backupSchedule.nextRunAt).toLocaleString()}
                      </span>
                    </span>
                  )}
                  {backupSchedule?.lastRunAt && (
                    <span>
                      Last run:{' '}
                      <span className="font-mono text-slate-200" title={backupSchedule.lastRunAt}>
                        {formatRelativeTime(backupSchedule.lastRunAt)}
                      </span>
                      {backupSchedule.lastBackupName ? ` (${backupSchedule.lastBackupName})` : ''}
                    </span>
                  )}
                </div>
                <span className="text-slate-500">
                  Rotation only prunes <code className="font-mono">auto-*.db</code> files; manual
                  &amp; pre-restore snapshots are preserved.
                </span>
              </div>

              {backupSchedule?.lastError && (
                <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-1.5 text-[11px] text-rose-200">
                  Last scheduled backup error: {backupSchedule.lastError}
                </div>
              )}
            </div>

            {backups.length === 0 ? (
              <div className="text-slate-400 text-center py-4">
                No snapshots created yet. Click “Create Hot Backup” to capture a consistent SQLite
                backup.
              </div>
            ) : (
              <div className="space-y-1.5">
                {backups.map((b) => {
                  const kind =
                    b.kind ??
                    (b.name.startsWith('auto-')
                      ? 'scheduled'
                      : b.name.startsWith('pre-restore-')
                        ? 'pre_restore'
                        : 'manual');
                  return (
                    <div
                      key={b.name}
                      className="flex items-center justify-between gap-3 rounded-lg border border-slate-800 bg-inset px-3 py-2"
                    >
                      <div className="min-w-0 flex items-center gap-2.5 flex-wrap">
                        <span className="font-mono text-slate-100 truncate">{b.name}</span>
                        <Badge
                          variant={
                            kind === 'scheduled'
                              ? 'cyan'
                              : kind === 'pre_restore'
                                ? 'amber'
                                : 'neutral'
                          }
                        >
                          {kind === 'scheduled'
                            ? 'Scheduled'
                            : kind === 'pre_restore'
                              ? 'Pre-Restore'
                              : 'Manual'}
                        </Badge>
                        <Badge variant="neutral">{formatBytes(b.sizeBytes)}</Badge>
                        <span className="text-slate-400">{formatRelativeTime(b.createdAt)}</span>
                      </div>
                      <div className="flex items-center gap-1.5 shrink-0">
                        <a
                          href={helmApi.backupDownloadUrl(b.name)}
                          download={b.name}
                          className="inline-flex items-center gap-1 rounded-lg border border-slate-700/80 bg-slate-800/90 px-2 py-1 text-[11px] font-medium text-slate-200 hover:bg-slate-700/90"
                        >
                          <Download className="h-3 w-3" /> Download
                        </a>
                        <Button
                          variant="secondary"
                          size="xs"
                          disabled={restoringName === b.name}
                          onClick={() => handleRestore(b.name)}
                        >
                          <RotateCcw className="h-3 w-3" />
                          {restoringName === b.name ? 'Restoring…' : 'Restore'}
                        </Button>
                        <Button
                          variant="danger"
                          size="xs"
                          onClick={() => handleDeleteBackup(b.name)}
                        >
                          <Trash2 className="h-3 w-3" />
                        </Button>
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </Panel>
      )}

      {/* Global Flow Variables */}
      <Panel>
        <PanelHeader
          title="Global Flow Variables"
          subtitle="Reusable key/value variables available in Flow Studio via {{var.key}} or {{global.key}} (overridden by library variables of the same name)"
          icon={<ListOrdered className="h-4 w-4 text-violet-400" />}
          action={
            isAdmin ? (
              <div className="flex items-center gap-2">
                <Button
                  variant="ghost"
                  size="xs"
                  onClick={() => {
                    setGlobalVarRows([...globalVarRows, { key: '', value: '' }]);
                    setGlobalVarsDirty(true);
                  }}
                >
                  <Plus className="h-3.5 w-3.5" /> Add Variable
                </Button>
                <Button
                  variant="primary"
                  size="xs"
                  disabled={savingGlobalVars}
                  onClick={handleSaveGlobalVars}
                >
                  <Save className="h-3.5 w-3.5" /> {savingGlobalVars ? 'Saving…' : 'Save Variables'}
                </Button>
              </div>
            ) : undefined
          }
        />
        <div className="p-4 space-y-2">
          {globalVarRows.length === 0 ? (
            <div className="text-xs text-slate-500">
              No global variables defined yet. Add variables like <span className="font-mono text-slate-300">webhook_url</span> or{' '}
              <span className="font-mono text-slate-300">encode_tier</span> to reuse across flows.
            </div>
          ) : (
            globalVarRows.map((row, idx) => (
              <div key={idx} className="grid grid-cols-1 md:grid-cols-[1fr_2fr_auto] gap-2 items-center">
                <Input
                  placeholder="variable_key"
                  value={row.key}
                  disabled={!isAdmin}
                  className="font-mono text-xs"
                  onChange={(e) => {
                    const copy = [...globalVarRows];
                    copy[idx] = { ...copy[idx], key: e.target.value };
                    setGlobalVarRows(copy);
                    setGlobalVarsDirty(true);
                  }}
                />
                <Input
                  placeholder="value"
                  value={row.value}
                  disabled={!isAdmin}
                  className="font-mono text-xs"
                  onChange={(e) => {
                    const copy = [...globalVarRows];
                    copy[idx] = { ...copy[idx], value: e.target.value };
                    setGlobalVarRows(copy);
                    setGlobalVarsDirty(true);
                  }}
                />
                {isAdmin && (
                  <Button
                    variant="danger"
                    size="xs"
                    onClick={() => {
                      setGlobalVarRows(globalVarRows.filter((_, i) => i !== idx));
                      setGlobalVarsDirty(true);
                    }}
                  >
                    <Trash2 className="h-3.5 w-3.5" />
                  </Button>
                )}
              </div>
            ))
          )}
        </div>
      </Panel>

      {/* Host Media Diagnostics */}
      <Panel>
        <PanelHeader
          title="Host Media Diagnostics"
          subtitle="Auto-detected binaries and verified GPU encoders on this host"
          icon={<HardDrive className="h-4 w-4 text-cyan-400" />}
        />
        <div className="p-4 space-y-3 text-xs font-mono">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-2.5">
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400 font-sans text-[11px]">FFmpeg</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.ffmpegVersion ?? 'Not found'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400 font-sans text-[11px]">FFprobe</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.ffprobeVersion ?? 'Not found'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400 font-sans text-[11px]">HandBrakeCLI</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.handbrakeVersion ?? 'Not installed (optional)'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400 font-sans text-[11px]">MKVToolNix</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.mkvmergeVersion ?? 'Not installed (optional)'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400 font-sans text-[11px]">VMAF CLI (VMAF NEG / CAMBI)</div>
              <div className="text-slate-200 mt-0.5 truncate">
                {caps?.vmafVersion ?? 'Not installed (optional)'}
              </div>
            </div>
            <div className="rounded-lg border border-slate-800 bg-inset p-3">
              <div className="text-slate-400 font-sans text-[11px]">SSIMULACRA2 &amp; SSIM</div>
              <div className="text-emerald-300 mt-0.5 truncate">
                Built-in (pure Rust SSIMULACRA2 + FFmpeg/VMAF SSIM)
              </div>
            </div>
          </div>

          <div className="rounded-lg border border-slate-800 bg-inset p-3">
            <div className="text-slate-400 font-sans text-[11px] mb-1.5">
              Verified Hardware Encoders
            </div>
            <div className="flex flex-wrap gap-1.5">
              {caps?.hwEncoders?.length ? (
                caps.hwEncoders.map((e) => (
                  <Badge key={e} variant="emerald">
                    <CheckCircle2 className="h-3 w-3" /> {e}
                  </Badge>
                ))
              ) : (
                <span className="text-slate-500">None verified (CPU encoders active)</span>
              )}
            </div>
          </div>
        </div>
      </Panel>

      {/* Build Roadmap */}
      <Panel>
        <PanelHeader
          title="Helm Build Roadmap"
          subtitle="All four clean-room milestones live"
        />
        <div className="p-4 grid grid-cols-1 md:grid-cols-2 gap-3 text-xs">
          <div className="rounded-xl border border-emerald-500/35 bg-emerald-500/8 p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-emerald-200">Phase 1 — Core Engine</span>
              <Badge variant="emerald">Active</Badge>
            </div>
            <p className="mt-1 text-slate-300">
              Rust server, SQLite WAL, scanner & watcher, FFmpeg/HandBrakeCLI/MKVToolNix runners,
              health checks, staging & atomic swap, SSE live UI.
            </p>
          </div>
          <div className="rounded-xl border border-emerald-500/35 bg-emerald-500/8 p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-emerald-200">Phase 2 — Native Flow Studio</span>
              <Badge variant="emerald">Active</Badge>
            </div>
            <p className="mt-1 text-slate-300">
              DAG flow engine, built-in condition/encoder/remux/notify blocks, dry-run Flow
              Simulator, and interval/event/manual automations.
            </p>
          </div>
          <div className="rounded-xl border border-emerald-500/35 bg-emerald-500/8 p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-emerald-200">Phase 3 — Distributed Nodes</span>
              <Badge variant="emerald">Active</Badge>
            </div>
            <p className="mt-1 text-slate-300">
              Standalone Linux & Windows `helm node` agents with Mapped Storage (SMB/NFS) and
              resumable HTTP Relay transfer, GPU telemetry, and lease recovery.
            </p>
          </div>
          <div className="rounded-xl border border-emerald-500/35 bg-emerald-500/8 p-3">
            <div className="flex items-center justify-between">
              <span className="font-semibold text-emerald-200">
                Phase 4 — Plugins, Auth & Integrations
              </span>
              <Badge variant="emerald">Active</Badge>
            </div>
            <p className="mt-1 text-slate-300">
              External plugin protocol & test runner, Sonarr/Radarr/Plex/Jellyfin/Discord/Slack
              integrations, optional Argon2id auth + scoped API keys, live DB restore, and Docker
              packaging.
            </p>
          </div>
        </div>
      </Panel>
    </div>
  );
}
