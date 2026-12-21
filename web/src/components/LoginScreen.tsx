import React, { useEffect, useState } from 'react';
import { Compass, KeyRound, Lock, ShieldCheck } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { PublicSsoProvider } from '../types/helm';
import { apiUrl } from '../lib/runtime';
import { ThemeToggle } from './ThemeToggle';
import { Button, Input, Panel } from './ui';

export function LoginScreen({
  onAuthenticated,
  hasUsers = true,
  oidcEnabled = false,
  oidcProviderName = 'SSO',
  ssoProviders = [],
}: {
  onAuthenticated: () => void;
  hasUsers?: boolean;
  oidcEnabled?: boolean;
  oidcProviderName?: string;
  ssoProviders?: PublicSsoProvider[];
}) {
  const [username, setUsername] = useState(hasUsers ? '' : 'admin');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    const params = new URLSearchParams(window.location.search);
    const oidcErr = params.get('oidc_error') || params.get('sso_error');
    if (oidcErr) {
      setError(oidcErr);
      params.delete('oidc_error');
      params.delete('sso_error');
      const next = params.toString();
      window.history.replaceState(null, '', next ? `${window.location.pathname}?${next}` : window.location.pathname);
    }
  }, []);

  const effectiveProviders: PublicSsoProvider[] =
    ssoProviders.length > 0
      ? ssoProviders
      : oidcEnabled
        ? [{ id: 'oidc', kind: 'oidc', name: oidcProviderName, loginUrl: '/api/v1/auth/oidc/login' }]
        : [];

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!username.trim() || !password) {
      setError('Enter your username and password');
      return;
    }
    if (!hasUsers && password.length < 8) {
      setError('Administrator password must be at least 8 characters');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      if (!hasUsers) {
        await helmApi.authSetup(username.trim(), password);
      } else {
        await helmApi.authLogin(username.trim(), password);
      }
      onAuthenticated();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Sign in failed');
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="min-h-screen w-screen bg-canvas text-slate-100 flex items-center justify-center p-4">
      <Panel className="w-full max-w-sm p-6 space-y-5">
        <div className="flex items-center gap-3">
          <div className="flex h-10 w-10 items-center justify-center rounded-xl bg-gradient-to-br from-brand to-brand-end text-on-brand shadow-lg shadow-cyan-950/50">
            <Compass className="h-5 w-5" />
          </div>
          <div>
            <div className="text-base font-bold tracking-tight text-slate-100">Helm</div>
            <div className="text-[11px] font-mono text-slate-400">
              {hasUsers ? 'Media Ops Engine · Sign In' : 'Media Ops Engine · Initial Setup'}
            </div>
          </div>
          <div className="ml-auto"><ThemeToggle /></div>
        </div>

        {!hasUsers && (
          <div className="rounded-lg border border-cyan-500/30 bg-cyan-500/10 px-3 py-2 text-xs text-cyan-200 flex items-start gap-2">
            <ShieldCheck className="h-4 w-4 shrink-0 mt-0.5 text-cyan-300" />
            <span>
              Authentication is required at startup. Create the first local administrator account to
              unlock this server.
            </span>
          </div>
        )}

        {hasUsers && effectiveProviders.length > 0 && (
          <div className="space-y-2.5">
            {effectiveProviders.map((prov) => (
              <a
                key={prov.id}
                href={apiUrl(prov.loginUrl)}
                className="flex w-full items-center justify-center gap-2 rounded-lg border border-cyan-500/40 bg-cyan-500/15 px-3 py-2 text-xs font-medium text-cyan-200 hover:bg-cyan-500/25 transition-colors"
              >
                <KeyRound className="h-3.5 w-3.5" />
                Sign in with {prov.name}
              </a>
            ))}
            <div className="flex items-center gap-2 text-[10px] uppercase tracking-wider text-slate-500 pt-1">
              <div className="h-px flex-1 bg-slate-800" />
              <span>or local account</span>
              <div className="h-px flex-1 bg-slate-800" />
            </div>
          </div>
        )}

        <form onSubmit={handleSubmit} className="space-y-3.5">
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Username</label>
            <Input
              autoFocus
              autoComplete="username"
              placeholder="admin"
              value={username}
              onChange={(e) => setUsername(e.target.value)}
            />
          </div>
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Password</label>
            <Input
              type="password"
              autoComplete={hasUsers ? 'current-password' : 'new-password'}
              placeholder={hasUsers ? '••••••••' : 'At least 8 characters'}
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </div>

          {error && (
            <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-xs text-rose-300">
              {error}
            </div>
          )}

          <Button type="submit" variant="primary" className="w-full justify-center" disabled={busy}>
            <Lock className="h-3.5 w-3.5" />
            {busy
              ? hasUsers
                ? 'Signing in…'
                : 'Creating administrator…'
              : hasUsers
                ? 'Sign In'
                : 'Create Administrator'}
          </Button>
        </form>
      </Panel>
    </div>
  );
}
