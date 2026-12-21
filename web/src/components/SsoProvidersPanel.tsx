import { apiUrl } from '../lib/runtime';
import { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  AlertTriangle,
  CheckCircle2,
  Copy,
  FileJson,
  KeyRound,
  Link2,
  Lock,
  Save,
  ShieldCheck,
  Unlink,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import type {
  AuthStatusResponse,
  GoogleOAuthImportResponse,
  SsoProviderView,
  UserRole,
} from '../types/helm';
import { Badge, Button, Input, Select, Switch, Textarea } from './ui';
import { useToast } from './Toast';

const PROVIDER_GUIDES: Record<
  string,
  { title: string; steps: string[]; envPrefix: string }
> = {
  google: {
    title: 'Google OAuth 2.0 / OIDC Setup',
    envPrefix: 'HELM_SSO_GOOGLE_*',
    steps: [
      'Open Google Cloud Console → APIs & Services → Credentials → Create OAuth client ID (Web application).',
      'Add the Callback URL shown below under Authorized redirect URIs.',
      'Download the JSON credentials file and import it below (or enter Client ID & Client Secret manually).',
    ],
  },
  entra: {
    title: 'Microsoft Entra ID (Azure AD) Setup',
    envPrefix: 'HELM_SSO_ENTRA_*',
    steps: [
      'Open Microsoft Entra admin center → App registrations → New registration (Web redirect URI).',
      'Choose Tenant selection below: "common" (multi-tenant + personal), "organizations" (work/school), or your specific Directory (tenant) ID.',
      'Create a client secret under Certificates & secrets and grant openid, email, and profile permissions.',
    ],
  },
  github: {
    title: 'GitHub OAuth App Setup',
    envPrefix: 'HELM_SSO_GITHUB_*',
    steps: [
      'Open GitHub Settings → Developer settings → OAuth Apps → New OAuth App.',
      'Set the Authorization callback URL to the Callback URL shown below.',
      'Copy the Client ID and generate a Client Secret; scopes default to "read:user user:email" for verified email resolution.',
    ],
  },
  oidc: {
    title: 'Custom OpenID Connect (OIDC) Setup',
    envPrefix: 'HELM_SSO_OIDC_*',
    steps: [
      'Configure an OAuth2/OIDC application in Authentik, Authelia, Keycloak, or Okta with Authorization Code + PKCE (S256).',
      'Enter the Issuer URL (Helm fetches /.well-known/openid-configuration and verifies ID token signatures via JWKS).',
      'Optional: map a groups claim to Helm admin/operator roles and enable "Require verified email".',
    ],
  },
};

export function SsoProvidersPanel({
  onAuthChanged,
}: {
  onAuthChanged?: () => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [selectedId, setSelectedId] = useState<string>('google');
  const [draft, setDraft] = useState<{
    enabled: boolean;
    allowNewSignins: boolean;
    displayName: string;
    issuerUrl: string;
    tenantId: string;
    apiBaseUrl: string;
    clientId: string;
    clientSecret: string;
    clearClientSecret: boolean;
    redirectUri: string;
    scopes: string;
    roleClaim: string;
    adminGroups: string;
    operatorGroups: string;
    defaultRole: UserRole;
    autoProvisionUsers: boolean;
    syncRoleOnLogin: boolean;
    requireVerifiedEmail: boolean;
  } | null>(null);
  const [dirty, setDirty] = useState(false);
  const [saving, setSaving] = useState(false);

  // Google JSON import state
  const [googleJsonText, setGoogleJsonText] = useState('');
  const [importingGoogle, setImportingGoogle] = useState(false);
  const [googleImportResult, setGoogleImportResult] =
    useState<GoogleOAuthImportResponse | null>(null);

  const { data: providers = [] } = useQuery({
    queryKey: ['auth-sso-providers'],
    queryFn: helmApi.listSsoProviders,
  });

  const activeProvider: SsoProviderView | undefined =
    providers.find((p) => p.id === selectedId) ?? providers[0];

  useEffect(() => {
    if (!activeProvider || dirty) return;
    setDraft({
      enabled: activeProvider.enabled,
      allowNewSignins: activeProvider.allowNewSignins,
      displayName: activeProvider.displayName,
      issuerUrl: activeProvider.issuerUrl,
      tenantId: activeProvider.tenantId || 'common',
      apiBaseUrl: activeProvider.apiBaseUrl,
      clientId: activeProvider.clientId,
      clientSecret: '',
      clearClientSecret: false,
      redirectUri: activeProvider.redirectUri,
      scopes: activeProvider.scopes,
      roleClaim: activeProvider.roleClaim || 'groups',
      adminGroups: (activeProvider.adminGroups ?? []).join(', '),
      operatorGroups: (activeProvider.operatorGroups ?? []).join(', '),
      defaultRole: activeProvider.defaultRole,
      autoProvisionUsers: activeProvider.autoProvisionUsers,
      syncRoleOnLogin: activeProvider.syncRoleOnLogin,
      requireVerifiedEmail: activeProvider.requireVerifiedEmail,
    });
  }, [activeProvider, dirty]);

  const selectProvider = (id: string) => {
    setSelectedId(id);
    setDirty(false);
    setGoogleImportResult(null);
  };

  if (!activeProvider || !draft) {
    return null;
  }

  const readOnly = activeProvider.envManaged;
  const callbackUrl =
    activeProvider.id === 'oidc'
      ? `${window.location.origin}${apiUrl('/api/v1')}/auth/oidc/callback`
      : `${window.location.origin}${apiUrl('/api/v1')}/auth/sso/${activeProvider.id}/callback`;
  const guide = PROVIDER_GUIDES[activeProvider.id] ?? PROVIDER_GUIDES.oidc;

  const patchDraft = (patch: Partial<typeof draft>) => {
    if (readOnly) return;
    setDraft({ ...draft, ...patch });
    setDirty(true);
  };

  const handleSave = async () => {
    if (readOnly) return;
    setSaving(true);
    try {
      const splitGroups = (raw: string) =>
        raw
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean);
      await helmApi.updateSsoProvider(activeProvider.id, {
        enabled: draft.enabled,
        allowNewSignins: draft.allowNewSignins,
        displayName: draft.displayName.trim() || activeProvider.displayName,
        issuerUrl: draft.issuerUrl.trim(),
        tenantId: draft.tenantId.trim(),
        apiBaseUrl: draft.apiBaseUrl.trim(),
        clientId: draft.clientId.trim(),
        clientSecret: draft.clientSecret.trim() ? draft.clientSecret.trim() : undefined,
        clearClientSecret: draft.clearClientSecret,
        redirectUri: draft.redirectUri.trim(),
        scopes: draft.scopes.trim(),
        roleClaim: draft.roleClaim.trim() || 'groups',
        adminGroups: splitGroups(draft.adminGroups),
        operatorGroups: splitGroups(draft.operatorGroups),
        defaultRole: draft.defaultRole,
        autoProvisionUsers: draft.autoProvisionUsers,
        syncRoleOnLogin: draft.syncRoleOnLogin,
        requireVerifiedEmail: draft.requireVerifiedEmail,
      });
      setDirty(false);
      await qc.invalidateQueries({ queryKey: ['auth-sso-providers'] });
      await qc.invalidateQueries({ queryKey: ['auth-oidc-config'] });
      await qc.invalidateQueries({ queryKey: ['auth-status'] });
      onAuthChanged?.();
      notify('success', `${activeProvider.displayName} SSO settings saved`);
    } catch (e) {
      notify('error', 'Failed to save SSO provider', e instanceof Error ? e.message : undefined);
    } finally {
      setSaving(false);
    }
  };

  const handleImportGoogleJson = async (apply: boolean) => {
    if (!googleJsonText.trim()) {
      notify('error', 'Paste or select a Google OAuth JSON credentials file first');
      return;
    }
    setImportingGoogle(true);
    try {
      const res = await helmApi.importGoogleOAuthJson({
        credentialsJson: googleJsonText.trim(),
        redirectUri: draft.redirectUri.trim() || undefined,
        apply,
      });
      setGoogleImportResult(res);
      if (apply && res.provider) {
        setDirty(false);
        setGoogleJsonText('');
        await qc.invalidateQueries({ queryKey: ['auth-sso-providers'] });
        await qc.invalidateQueries({ queryKey: ['auth-status'] });
        notify(
          res.callbackMatched ? 'success' : 'info',
          'Google OAuth credentials imported',
          res.callbackMatched
            ? 'Callback URL verified'
            : 'Review callback URL warning below before enabling',
        );
      } else {
        notify(
          res.callbackMatched ? 'success' : 'info',
          res.callbackMatched ? 'Google OAuth JSON validated' : 'Callback URL warning detected',
        );
      }
    } catch (e) {
      notify('error', 'Google JSON import failed', e instanceof Error ? e.message : undefined);
    } finally {
      setImportingGoogle(false);
    }
  };

  const handleCopy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      notify('success', `Copied ${label}`);
    } catch {
      notify('error', 'Clipboard unavailable', text);
    }
  };

  return (
    <div className="rounded-xl border border-slate-800 bg-inset p-3.5 space-y-3.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <ShieldCheck className="h-4 w-4 text-cyan-400" />
          <span className="font-semibold text-slate-200">
            Federated Sign-In Providers (SSO)
          </span>
          <Badge variant="neutral">
            {providers.filter((p) => p.enabled && p.configured).length} active
          </Badge>
        </div>
        <span className="text-[11px] text-slate-400">
          Run multiple providers simultaneously alongside local break-glass sign-in
        </span>
      </div>

      {/* Provider selector tabs */}
      <div className="flex flex-wrap gap-1.5">
        {providers.map((p) => {
          const active = p.id === activeProvider.id;
          return (
            <button
              key={p.id}
              type="button"
              onClick={() => selectProvider(p.id)}
              className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1.5 text-xs font-medium transition-colors cursor-pointer ${
                active
                  ? 'border-cyan-500/50 bg-cyan-500/15 text-cyan-200'
                  : 'border-slate-800 bg-panel text-slate-300 hover:border-slate-700'
              }`}
            >
              <span>{p.displayName || p.id}</span>
              {p.envManaged && (
                <Badge variant="violet" className="!px-1.5 !py-0 !text-[10px]">
                  Env
                </Badge>
              )}
              {p.enabled ? (
                p.allowNewSignins ? (
                  <Badge variant="emerald" className="!px-1.5 !py-0 !text-[10px]">
                    On
                  </Badge>
                ) : (
                  <Badge variant="amber" className="!px-1.5 !py-0 !text-[10px]">
                    Gated
                  </Badge>
                )
              ) : (
                <Badge variant="neutral" className="!px-1.5 !py-0 !text-[10px]">
                  Off
                </Badge>
              )}
            </button>
          );
        })}
      </div>

      {/* Active provider header & controls */}
      <div className="rounded-lg border border-slate-800/80 bg-panel p-3 space-y-3">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex flex-wrap items-center gap-2">
            <span className="font-semibold text-slate-100">
              {activeProvider.displayName}
            </span>
            <Badge variant="neutral" className="font-mono">
              {activeProvider.kind}
            </Badge>
            {readOnly && (
              <Badge variant="violet">Environment-managed (read-only)</Badge>
            )}
          </div>
          <div className="flex flex-wrap items-center gap-3">
            <Switch
              checked={draft.enabled}
              disabled={readOnly}
              label="Enabled"
              onChange={(enabled) => patchDraft({ enabled })}
            />
            <Switch
              checked={draft.allowNewSignins}
              disabled={readOnly}
              label="Allow new sign-ins"
              onChange={(allowNewSignins) => patchDraft({ allowNewSignins })}
            />
            <Button
              variant="primary"
              size="xs"
              disabled={readOnly || saving}
              onClick={handleSave}
            >
              <Save className="h-3.5 w-3.5" />
              {saving ? 'Saving…' : 'Save Provider'}
            </Button>
          </div>
        </div>

        {/* Guided setup & callback URL */}
        <div className="rounded-lg border border-slate-800 bg-inset px-3 py-2 space-y-1.5 text-[11px] text-slate-300">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="font-semibold text-slate-200">{guide.title}</span>
            <span className="font-mono text-[10px] text-slate-400">
              Env vars: {guide.envPrefix}
            </span>
          </div>
          <ol className="list-decimal list-inside space-y-0.5 text-slate-400">
            {guide.steps.map((step, i) => (
              <li key={i}>{step}</li>
            ))}
          </ol>
          <div className="flex flex-wrap items-center gap-2 pt-1">
            <span className="text-slate-400">Callback URL:</span>
            <code className="font-mono text-cyan-300 break-all">{callbackUrl}</code>
            <Button
              variant="ghost"
              size="xs"
              onClick={() => handleCopy(callbackUrl, 'callback URL')}
            >
              <Copy className="h-3 w-3" /> Copy
            </Button>
          </div>
        </div>

        {/* Google OAuth JSON Import */}
        {activeProvider.kind === 'google' && !readOnly && (
          <div className="rounded-lg border border-slate-800 bg-inset p-3 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 font-medium text-slate-200 text-xs">
                <FileJson className="h-3.5 w-3.5 text-cyan-400" />
                Import Google OAuth Client JSON
              </div>
              <label className="text-[11px] text-cyan-300 hover:underline cursor-pointer">
                Choose .json file
                <input
                  type="file"
                  accept="application/json,.json"
                  className="hidden"
                  onChange={async (e) => {
                    const file = e.target.files?.[0];
                    if (file) {
                      setGoogleJsonText(await file.text());
                    }
                  }}
                />
              </label>
            </div>
            <Textarea
              rows={3}
              className="font-mono text-[11px]"
              placeholder='{"web":{"client_id":"...","client_secret":"...","redirect_uris":["..."]}}'
              value={googleJsonText}
              onChange={(e) => setGoogleJsonText(e.target.value)}
            />
            <div className="flex flex-wrap items-center gap-2">
              <Button
                variant="secondary"
                size="xs"
                disabled={importingGoogle}
                onClick={() => handleImportGoogleJson(false)}
              >
                Validate Callback
              </Button>
              <Button
                variant="primary"
                size="xs"
                disabled={importingGoogle}
                onClick={() => handleImportGoogleJson(true)}
              >
                Import &amp; Save Credentials
              </Button>
            </div>
            {googleImportResult && (
              <div
                className={`rounded-lg border px-3 py-2 text-[11px] space-y-1 ${
                  googleImportResult.callbackMatched && googleImportResult.warnings.length === 0
                    ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-200'
                    : 'border-amber-500/40 bg-amber-500/10 text-amber-200'
                }`}
              >
                <div className="flex items-center gap-1.5 font-semibold">
                  {googleImportResult.callbackMatched ? (
                    <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
                  ) : (
                    <AlertTriangle className="h-3.5 w-3.5 text-amber-400" />
                  )}
                  <span>
                    Client ID: <code className="font-mono">{googleImportResult.clientId}</code> ·{' '}
                    {googleImportResult.callbackMatched
                      ? 'Callback URL matched'
                      : 'Callback URL mismatch'}
                  </span>
                </div>
                {googleImportResult.warnings.map((w, idx) => (
                  <div key={idx}>{w}</div>
                ))}
              </div>
            )}
          </div>
        )}

        {/* Provider Form Fields */}
        <div className="grid grid-cols-1 sm:grid-cols-2 lg:grid-cols-3 gap-2.5">
          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Button Label
            </label>
            <Input
              disabled={readOnly}
              value={draft.displayName}
              onChange={(e) => patchDraft({ displayName: e.target.value })}
            />
          </div>

          {activeProvider.kind === 'entra' && (
            <div>
              <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                Microsoft Entra Tenant
              </label>
              <div className="flex gap-1.5">
                <Select
                  disabled={readOnly}
                  className="!w-32 shrink-0"
                  value={
                    ['common', 'organizations', 'consumers'].includes(draft.tenantId)
                      ? draft.tenantId
                      : 'custom'
                  }
                  onChange={(e) => {
                    if (e.target.value !== 'custom') {
                      patchDraft({ tenantId: e.target.value });
                    }
                  }}
                >
                  <option value="common">common</option>
                  <option value="organizations">organizations</option>
                  <option value="consumers">consumers</option>
                  <option value="custom">Tenant ID</option>
                </Select>
                <Input
                  disabled={readOnly}
                  placeholder="tenant GUID or domain"
                  value={draft.tenantId}
                  onChange={(e) => patchDraft({ tenantId: e.target.value })}
                />
              </div>
            </div>
          )}

          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              {activeProvider.kind === 'github'
                ? 'GitHub Base URL (optional)'
                : activeProvider.kind === 'entra'
                  ? 'Issuer URL Override (optional)'
                  : 'Issuer URL'}
            </label>
            <Input
              disabled={readOnly}
              placeholder={activeProvider.effectiveIssuerUrl || 'https://auth.example.com'}
              value={draft.issuerUrl}
              onChange={(e) => patchDraft({ issuerUrl: e.target.value })}
            />
          </div>

          {activeProvider.kind === 'github' && (
            <div>
              <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                GitHub API URL (optional)
              </label>
              <Input
                disabled={readOnly}
                placeholder="https://api.github.com"
                value={draft.apiBaseUrl}
                onChange={(e) => patchDraft({ apiBaseUrl: e.target.value })}
              />
            </div>
          )}

          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Client ID
            </label>
            <Input
              disabled={readOnly}
              placeholder="client-id"
              value={draft.clientId}
              onChange={(e) => patchDraft({ clientId: e.target.value })}
            />
          </div>

          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Client Secret{' '}
              {activeProvider.hasClientSecret
                ? '(configured)'
                : activeProvider.kind === 'github'
                  ? '(required)'
                  : '(optional for public PKCE)'}
            </label>
            <Input
              type="password"
              disabled={readOnly}
              value={draft.clientSecret}
              placeholder={
                activeProvider.hasClientSecret
                  ? 'Leave blank to keep stored secret'
                  : 'Enter client secret'
              }
              onChange={(e) =>
                patchDraft({
                  clientSecret: e.target.value,
                  clearClientSecret: e.target.value ? false : draft.clearClientSecret,
                })
              }
            />
            {activeProvider.hasClientSecret && !readOnly && (
              <label className="mt-1 inline-flex items-center gap-1.5 text-[11px] text-slate-400 cursor-pointer">
                <input
                  type="checkbox"
                  className="accent-cyan-500"
                  checked={draft.clearClientSecret}
                  onChange={(e) => patchDraft({ clearClientSecret: e.target.checked })}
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
              disabled={readOnly}
              placeholder={callbackUrl}
              value={draft.redirectUri}
              onChange={(e) => patchDraft({ redirectUri: e.target.value })}
            />
          </div>

          <div>
            <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
              Scopes
            </label>
            <Input
              disabled={readOnly}
              value={draft.scopes}
              onChange={(e) => patchDraft({ scopes: e.target.value })}
            />
          </div>

          {activeProvider.kind !== 'github' && (
            <>
              <div>
                <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                  Role / Groups Claim
                </label>
                <Input
                  disabled={readOnly}
                  placeholder="groups"
                  value={draft.roleClaim}
                  onChange={(e) => patchDraft({ roleClaim: e.target.value })}
                />
              </div>
              <div>
                <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                  Admin Groups (comma-separated)
                </label>
                <Input
                  disabled={readOnly}
                  placeholder="helm-admins, admins"
                  value={draft.adminGroups}
                  onChange={(e) => patchDraft({ adminGroups: e.target.value })}
                />
              </div>
              <div>
                <label className="block text-[10px] uppercase tracking-wider text-slate-500 mb-1">
                  Operator Groups (comma-separated)
                </label>
                <Input
                  disabled={readOnly}
                  placeholder="media-ops, operators"
                  value={draft.operatorGroups}
                  onChange={(e) => patchDraft({ operatorGroups: e.target.value })}
                />
              </div>
            </>
          )}
        </div>

        {/* Policy toggles */}
        <div className="flex flex-wrap items-center gap-4 pt-2 border-t border-slate-800/80">
          <div className="flex items-center gap-2">
            <span className="text-[11px] text-slate-400">Default Role:</span>
            <Select
              disabled={readOnly}
              className="!w-28"
              value={draft.defaultRole}
              onChange={(e) => patchDraft({ defaultRole: e.target.value as UserRole })}
            >
              <option value="viewer">viewer</option>
              <option value="operator">operator</option>
              <option value="admin">admin</option>
            </Select>
          </div>
          <label className="inline-flex items-center gap-1.5 text-[11px] text-slate-300 cursor-pointer">
            <input
              type="checkbox"
              disabled={readOnly}
              className="accent-cyan-500"
              checked={draft.autoProvisionUsers}
              onChange={(e) => patchDraft({ autoProvisionUsers: e.target.checked })}
            />
            Auto-provision new users
          </label>
          {activeProvider.kind !== 'github' && (
            <label className="inline-flex items-center gap-1.5 text-[11px] text-slate-300 cursor-pointer">
              <input
                type="checkbox"
                disabled={readOnly}
                className="accent-cyan-500"
                checked={draft.syncRoleOnLogin}
                onChange={(e) => patchDraft({ syncRoleOnLogin: e.target.checked })}
              />
              Sync role from groups on login
            </label>
          )}
          <label className="inline-flex items-center gap-1.5 text-[11px] text-slate-300 cursor-pointer">
            <input
              type="checkbox"
              disabled={readOnly}
              className="accent-cyan-500"
              checked={draft.requireVerifiedEmail}
              onChange={(e) => patchDraft({ requireVerifiedEmail: e.target.checked })}
            />
            Require verified email
          </label>
        </div>
      </div>
    </div>
  );
}

export function SelfServiceLoginMethodsPanel({
  authStatus,
  onAuthChanged,
}: {
  authStatus: AuthStatusResponse;
  onAuthChanged?: () => void;
}) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [enablePass, setEnablePass] = useState('');
  const [busy, setBusy] = useState(false);

  const { data: myMethods, refetch } = useQuery({
    queryKey: ['my-login-methods'],
    queryFn: helmApi.myLoginMethods,
    enabled: Boolean(authStatus.user),
  });

  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const linked = params.get('sso_linked');
    if (linked) {
      notify('success', `Linked ${linked} sign-in to your account`);
      params.delete('sso_linked');
      const next = params.toString();
      window.history.replaceState(
        null,
        '',
        next ? `${window.location.pathname}?${next}` : window.location.pathname,
      );
      void refetch();
    }
  }, [notify, refetch]);

  if (!authStatus.user || !myMethods) {
    return null;
  }

  const linkedProviderIds = new Set(myMethods.providers.map((p) => p.providerId));
  const availableToLink = (authStatus.ssoProviders ?? []).filter(
    (p) => !linkedProviderIds.has(p.id),
  );
  const totalMethods = (myMethods.password ? 1 : 0) + myMethods.providers.length;

  const handleDisablePassword = async () => {
    if (
      !window.confirm(
        'Disable local password login for your account?\n\nYou will sign in using your linked SSO provider(s).',
      )
    ) {
      return;
    }
    setBusy(true);
    try {
      await helmApi.disableOwnPasswordLogin();
      await refetch();
      qc.invalidateQueries({ queryKey: ['auth-status'] });
      onAuthChanged?.();
      notify('success', 'Local password login disabled');
    } catch (e) {
      notify('error', 'Could not disable password', e instanceof Error ? e.message : undefined);
    } finally {
      setBusy(false);
    }
  };

  const handleEnablePassword = async () => {
    if (enablePass.length < 8) {
      notify('error', 'New local password must be at least 8 characters');
      return;
    }
    setBusy(true);
    try {
      await helmApi.enableOwnPasswordLogin(enablePass);
      setEnablePass('');
      await refetch();
      notify('success', 'Local password login re-enabled');
    } catch (e) {
      notify('error', 'Could not enable password', e instanceof Error ? e.message : undefined);
    } finally {
      setBusy(false);
    }
  };

  const handleUnlink = async (providerId: string) => {
    if (!window.confirm(`Unlink "${providerId}" from your account?`)) return;
    setBusy(true);
    try {
      await helmApi.unlinkOwnSsoProvider(providerId);
      await refetch();
      qc.invalidateQueries({ queryKey: ['auth-status'] });
      notify('info', `Unlinked ${providerId}`);
    } catch (e) {
      notify('error', 'Unlink failed', e instanceof Error ? e.message : undefined);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="pt-2.5 border-t border-slate-800 space-y-2.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className="text-[11px] font-semibold text-slate-300 flex items-center gap-1.5">
          <KeyRound className="h-3.5 w-3.5 text-cyan-400" />
          Your Sign-In Methods
        </span>
        {myMethods.ssoOnly && <Badge variant="violet">SSO-only enforced by admin</Badge>}
      </div>

      {/* Local password toggle */}
      <div className="rounded-lg border border-slate-800/80 bg-panel px-3 py-2 space-y-2">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <Lock className="h-3.5 w-3.5 text-slate-400" />
            <span className="text-slate-200 font-medium">Local Password</span>
            <Badge variant={myMethods.password ? 'emerald' : 'neutral'}>
              {myMethods.password ? 'Enabled' : 'Disabled'}
            </Badge>
          </div>
          {myMethods.password && (
            <Button
              variant="secondary"
              size="xs"
              disabled={busy || !myMethods.canDisablePassword}
              title={
                !myMethods.canDisablePassword
                  ? 'Link an SSO provider first (and retain another local admin if you are an admin)'
                  : undefined
              }
              onClick={handleDisablePassword}
            >
              Disable Password Login
            </Button>
          )}
        </div>
        {!myMethods.password && !myMethods.ssoOnly && (
          <div className="flex flex-wrap items-center gap-2">
            <Input
              type="password"
              className="flex-1 min-w-44"
              placeholder="Set local password (min 8 chars) to re-enable"
              value={enablePass}
              onChange={(e) => setEnablePass(e.target.value)}
            />
            <Button variant="secondary" size="xs" disabled={busy} onClick={handleEnablePassword}>
              Re-Enable Password
            </Button>
          </div>
        )}
      </div>

      {/* Linked SSO providers */}
      <div className="space-y-1.5">
        {myMethods.providers.map((p) => (
          <div
            key={`${p.providerId}:${p.issuer}`}
            className="flex items-center justify-between gap-2 rounded-lg border border-slate-800/80 bg-panel px-3 py-1.5"
          >
            <div className="min-w-0 flex flex-wrap items-center gap-1.5">
              <Badge variant="cyan">{p.providerId}</Badge>
              <span className="text-slate-200 truncate">{p.email || p.issuer}</span>
            </div>
            <Button
              variant="danger"
              size="xs"
              disabled={busy || totalMethods <= 1}
              title={
                totalMethods <= 1
                  ? 'Cannot unlink your last remaining sign-in method'
                  : 'Unlink this provider'
              }
              onClick={() => handleUnlink(p.providerId)}
            >
              <Unlink className="h-3 w-3" /> Unlink
            </Button>
          </div>
        ))}

        {availableToLink.length > 0 && (
          <div className="flex flex-wrap items-center gap-1.5 pt-1">
            {availableToLink.map((p) => (
              <a
                key={p.id}
                href={apiUrl(`/api/v1/auth/sso/${encodeURIComponent(p.id)}/link`)}
                className="inline-flex items-center gap-1.5 rounded-lg border border-cyan-500/35 bg-cyan-500/10 px-2.5 py-1 text-[11px] font-medium text-cyan-200 hover:bg-cyan-500/20"
              >
                <Link2 className="h-3 w-3" /> Link {p.name}
              </a>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
