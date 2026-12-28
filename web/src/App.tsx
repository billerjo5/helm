import React, { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Activity,
  AlertTriangle,
  BarChart3,
  Compass,
  FileVideo,
  GitBranch,
  HelpCircle,
  Layers,
  LogOut,
  PanelLeft,
  Plug,
  Puzzle,
  Server,
  Network,
  Settings,
  Terminal,
  Wifi,
  WifiOff,
  Zap,
} from 'lucide-react';
import { helmApi, setUnauthorizedHandler } from './api/helm';
import { getWebAppVersion, isVersionMismatch } from './lib/runtime';
import { LiveEventsProvider, useLiveEvents } from './hooks/useLiveEvents';
import { JobReportDrawer } from './components/JobReportDrawer';
import { HelpCenterDrawer } from './components/HelpCenterDrawer';
import { useToast } from './components/Toast';
import { FirstRunWizard } from './components/FirstRunWizard';
import { ThemeToggle } from './components/ThemeToggle';
import { LoginScreen } from './components/LoginScreen';
import { DashboardPage } from './pages/DashboardPage';
import { FilesPage } from './pages/FilesPage';
import { LibrariesPage } from './pages/LibrariesPage';
import { FlowsPage } from './pages/FlowsPage';
import { AutomationsPage } from './pages/AutomationsPage';
import { ServersPage } from './pages/ServersPage';
import { NodesPage } from './pages/NodesPage';
import { PluginsPage } from './pages/PluginsPage';
import { IntegrationsPage } from './pages/IntegrationsPage';
import { ReportsPage } from './pages/ReportsPage';
import { AnalyticsPage } from './pages/AnalyticsPage';
import { SettingsPage } from './pages/SettingsPage';
import type { AuthStatusResponse, Job } from './types/helm';
import { Badge, Button, Input, Panel } from './components/ui';
import { parseJobHash } from './lib/reports';
import {
  canAccessOnboarding,
  shouldAutoOpenOnboarding,
  type WizardLibrarySeed,
} from './lib/onboarding';
import { useI18n } from './lib/i18n';
import type { TranslationKey } from './lib/i18nData';

type NavKey =
  | 'dashboard'
  | 'files'
  | 'libraries'
  | 'flows'
  | 'automations'
  | 'nodes'
  | 'servers'
  | 'plugins'
  | 'integrations'
  | 'reports'
  | 'analytics'
  | 'settings';

const NAV_ITEMS: {
  key: NavKey;
  labelKey: TranslationKey;
  icon: React.ComponentType<{ className?: string }>;
}[] = [
  { key: 'dashboard', labelKey: 'nav.dashboard', icon: Activity },
  { key: 'files', labelKey: 'nav.files', icon: FileVideo },
  { key: 'libraries', labelKey: 'nav.libraries', icon: Layers },
  { key: 'flows', labelKey: 'nav.flows', icon: GitBranch },
  { key: 'automations', labelKey: 'nav.automations', icon: Zap },
  { key: 'servers', labelKey: 'nav.servers', icon: Network },
  { key: 'nodes', labelKey: 'nav.nodes', icon: Server },
  { key: 'plugins', labelKey: 'nav.plugins', icon: Puzzle },
  { key: 'integrations', labelKey: 'nav.integrations', icon: Plug },
  { key: 'reports', labelKey: 'nav.reports', icon: Terminal },
  { key: 'analytics', labelKey: 'nav.analytics', icon: BarChart3 },
  { key: 'settings', labelKey: 'nav.settings', icon: Settings },
];

class ViewErrorBoundary extends React.Component<
  { children: React.ReactNode },
  { error: Error | null }
> {
  state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  render() {
    if (this.state.error) {
      return (
        <Panel className="p-6 text-center space-y-3">
          <div role="alert" className="text-sm font-semibold text-rose-300">This page could not load</div>
          <div className="text-xs font-mono text-slate-400">{this.state.error.message}</div>
          <Button variant="secondary" onClick={() => this.setState({ error: null })}>
            Retry View
          </Button>
          <Button variant="ghost" onClick={() => window.location.reload()}>Reload Helm</Button>
        </Panel>
      );
    }
    return this.props.children;
  }
}

function ServerClock({ prefix }: { prefix: string }) {
  const { data, dataUpdatedAt, isError } = useQuery({
    queryKey: ['health'], queryFn: helmApi.health, refetchInterval: 60_000,
  });
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  if (isError || !data?.serverTime) return null;
  // Render the server wall time independently of the browser's time zone.
  const wall = Date.parse(data.serverTime.slice(0, 19) + 'Z');
  if (!Number.isFinite(wall)) return null;
  const time = new Date(wall + Math.max(0, now - dataUpdatedAt)).toISOString().slice(11, 19);
  return <span className="hidden lg:inline tabular-nums" title={data.serverTimezone}>
    {prefix} {time} {data.serverTimezone}
  </span>;
}

function HelmShell({
  authStatus,
  onAuthChanged,
}: {
  authStatus?: AuthStatusResponse;
  onAuthChanged: () => void;
}) {
  const { t } = useI18n();
  const [helpOpen, setHelpOpen] = useState(false);
  const [helpInitialTab, setHelpInitialTab] = useState<'guide' | 'console' | 'unraid' | 'tuning'>('guide');
  const [activeTab, setActiveTab] = useState<NavKey>(() => {
    if (location.hash.startsWith('#performance?')) return 'analytics';
    if (parseJobHash(location.hash)) return 'reports';
    return 'dashboard';
  });
  const [reportHash, setReportHash] = useState(location.hash);
  const [selectedJob, setSelectedJob] = useState<Job | null>(null);
  const [pendingFlowId, setPendingFlowId] = useState<string | null>(null);
  const [pendingLibrarySeed, setPendingLibrarySeed] = useState<WizardLibrarySeed | null>(null);
  const [settingsFocusSection, setSettingsFocusSection] = useState<'backups' | null>(null);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [wizardReopenedManually, setWizardReopenedManually] = useState(false);
  const [wizardDismissedInSession, setWizardDismissedInSession] = useState(false);
  const [collapsed, setCollapsed] = useState(() => {
    try { return localStorage.getItem('helm.nav.compact') === 'true'; } catch { return false; }
  });
  const [fullScreen, setFullScreen] = useState(false);
  useEffect(() => {
    const openFromHash = (hash: string) => {
      const jobId = parseJobHash(hash);
      if (jobId) {
        setActiveTab('reports');
        void helmApi.getJob(jobId).then(setSelectedJob).catch(() => {});
      }
    };
    openFromHash(location.hash);
    const navigate = () => {
      setReportHash(location.hash);
      if (location.hash.startsWith('#performance?')) setActiveTab('analytics');
      openFromHash(location.hash);
    };
    window.addEventListener('hashchange', navigate);
    return () => window.removeEventListener('hashchange', navigate);
  }, []);
  const toggleSidebar = () => {
    setCollapsed(!collapsed);
    try { localStorage.setItem('helm.nav.compact', String(!collapsed)); } catch { /* session only */ }
  };
  const { connected } = useLiveEvents();
  const { notify } = useToast();
  const onboardingEligible = canAccessOnboarding(authStatus);
  const { data: onboardingState, refetch: refreshOnboarding } = useQuery({
    queryKey: ['system-onboarding'],
    queryFn: helmApi.getOnboarding,
    enabled: onboardingEligible,
    retry: false,
  });

  useEffect(() => {
    if (
      shouldAutoOpenOnboarding({
        authStatus,
        onboarding: onboardingState,
        hash: reportHash,
        dismissedInSession: wizardDismissedInSession,
      })
    ) {
      setWizardReopenedManually(false);
      setWizardOpen(true);
    }
  }, [authStatus, onboardingState, reportHash, wizardDismissedInSession]);

  const { data: versionInfo } = useQuery({
    queryKey: ['system-version'],
    queryFn: helmApi.systemVersion,
    refetchInterval: 60_000,
    retry: false,
  });
  const webVersion = getWebAppVersion();
  const versionMismatch =
    Boolean(versionInfo?.versionMismatch) ||
    isVersionMismatch(versionInfo?.serverVersion, webVersion);

  const handleLogout = async () => {
    try {
      await helmApi.authLogout();
    } finally {
      onAuthChanged();
    }
  };

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-canvas text-slate-100">
      <a href="#main-content" className="sr-only focus:not-sr-only focus:absolute focus:z-50 focus:rounded focus:bg-cyan-200 focus:p-3 focus:text-slate-950"
         onClick={e => { e.preventDefault(); document.getElementById('main-content')?.focus(); }}>
        {t('shell.skipToMain')}
      </a>
      {/* Sidebar */}
      {!fullScreen && (
      <aside id="primary-navigation" className={`${collapsed ? 'w-16' : 'w-56'} shrink-0 border-r border-slate-800/80 bg-shell flex flex-col`}>
        <div className="flex items-center gap-2.5 border-b border-slate-800/80 px-4 py-3.5">
          <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-gradient-to-br from-brand to-brand-end text-on-brand shadow-lg shadow-cyan-950/50">
            <Compass className="h-5 w-5" />
          </div>
          <div hidden={collapsed} className="min-w-0">
            <div className="text-sm font-bold tracking-tight text-slate-100">Helm</div>
            <div className="text-[10px] font-mono text-slate-400">Media Ops Engine</div>
          </div>
        </div>

        <nav aria-label="Main" className="flex-1 p-2.5 space-y-1 overflow-y-auto">
          {NAV_ITEMS.map((item) => {
            const Icon = item.icon;
            const active = activeTab === item.key;
            const label = t(item.labelKey);
            return (
              <button
                key={item.key}
                type="button"
                aria-current={active ? 'page' : undefined}
                aria-label={label}
                title={collapsed ? label : undefined}
                onClick={() => setActiveTab(item.key)}
                className={`w-full flex items-center justify-between rounded-lg px-3 py-2 text-xs font-medium transition-colors cursor-pointer focus-visible:outline-2 focus-visible:outline-cyan-400 ${
                  active
                    ? 'bg-cyan-500/15 text-cyan-200 border border-cyan-500/30'
                    : 'text-slate-400 hover:bg-slate-800/60 hover:text-slate-200 border border-transparent'
                }`}
              >
                <span className="flex items-center gap-2.5">
                  <Icon className={`h-4 w-4 ${active ? 'text-cyan-400' : 'text-slate-500'}`} />
                  {!collapsed && label}
                </span>
              </button>
            );
          })}
        </nav>

        <div className={collapsed ? "sr-only" : "border-t border-slate-800/80 px-3.5 py-2.5 flex items-center justify-between text-[11px]"}>
          <span className="flex items-center gap-1.5 text-slate-400" role="status">
            {connected ? (
              <>
                <Wifi className="h-3.5 w-3.5 text-emerald-400" />
                <span className="text-emerald-300">{t('shell.liveSse')}</span>
              </>
            ) : (
              <>
                <WifiOff className="h-3.5 w-3.5 text-amber-400" />
                <span className="text-amber-300">{t('shell.reconnecting')}</span>
              </>
            )}
          </span>
          <span className="font-mono text-slate-500">
            v{versionInfo?.serverVersion ?? webVersion}
          </span>
        </div>
      </aside>
      )}

      {/* Main Content */}
      <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
        <header className="h-12 shrink-0 border-b border-slate-800/80 bg-shell/80 backdrop-blur px-5 flex items-center justify-between">
          <div className="flex items-center gap-2">
          <Button size="xs" variant="ghost" aria-expanded={!collapsed} aria-controls="primary-navigation"
            aria-label={collapsed ? t('shell.expandSidebar') : t('shell.collapseSidebar')} onClick={toggleSidebar}>
            <PanelLeft className="size-4" />
          </Button>
          <h1 className="text-sm font-semibold text-slate-100">
            {t(NAV_ITEMS.find((i) => i.key === activeTab)?.labelKey ?? 'nav.dashboard')}
          </h1>
          </div>
          <div className="flex items-center gap-2 text-xs text-slate-400">
            <ServerClock prefix={t('shell.serverClock')} />
            <Button
              size="xs"
              variant="ghost"
              aria-label={t('shell.helpAndGuides')}
              title={t('shell.helpAndGuides')}
              onClick={() => {
                setHelpInitialTab('guide');
                setHelpOpen(true);
              }}
            >
              <HelpCircle className="h-4 w-4" aria-hidden />
              <span className="hidden md:inline">{t('shell.helpAndGuides')}</span>
            </Button>
            <ThemeToggle />
            {authStatus?.authEnabled && authStatus.user && (
              <>
                <Badge variant="neutral" className="font-mono">
                  {authStatus.user.username}
                  {authStatus.authMethod === 'sso'
                    ? ` · ${authStatus.authProviderName ?? authStatus.authProvider ?? 'SSO'}`
                    : authStatus.authMethod === 'password'
                      ? ' · local'
                      : ''}
                </Badge>
                <Button variant="ghost" size="xs" onClick={handleLogout} title={t('shell.signOut')} aria-label={t('shell.signOut')}>
                  <LogOut className="h-3.5 w-3.5" />
                </Button>
              </>
            )}
          </div>
        </header>

        {versionMismatch && versionInfo && (
          <div className="shrink-0 border-b border-amber-500/40 bg-amber-500/10 px-5 py-2 flex items-center justify-between gap-3 text-xs text-amber-200">
            <span className="flex items-center gap-2">
              <AlertTriangle className="h-4 w-4 text-amber-400 shrink-0" />
              <span>
                Version mismatch detected: Web console{' '}
                <strong className="font-mono">v{webVersion}</strong> does not match Helm server{' '}
                <strong className="font-mono">v{versionInfo.serverVersion}</strong>. Hard-refresh
                your browser or deploy matching web assets.
              </span>
            </span>
            <Button variant="secondary" size="xs" onClick={() => window.location.reload()}>
              Reload UI
            </Button>
          </div>
        )}

        <main id="main-content" tabIndex={-1} className="flex-1 overflow-y-auto p-5">
          <div className={activeTab === 'flows' ? 'h-full' : 'mx-auto max-w-7xl'}>
            <ViewErrorBoundary key={activeTab}>
              {activeTab === 'dashboard' && (
                <DashboardPage
                  onNavigate={(t) => setActiveTab(t as NavKey)}
                  onOpenJobLog={setSelectedJob}
                  role={authStatus?.authEnabled === false ? 'admin' : authStatus?.user?.role}
                  fullScreen={fullScreen}
                  onToggleFullScreen={() => setFullScreen((v) => !v)}
                />
              )}
              {activeTab === 'files' && <FilesPage onOpenJobLog={setSelectedJob} />}
              {activeTab === 'libraries' && (
                <LibrariesPage
                  onOpenFlow={(flowId) => {
                    setPendingFlowId(flowId);
                    setActiveTab('flows');
                  }}
                  initialNewLibrarySeed={pendingLibrarySeed}
                  onConsumedNewLibrarySeed={() => setPendingLibrarySeed(null)}
                />
              )}
              {activeTab === 'flows' && (
                <FlowsPage
                  initialFlowId={pendingFlowId}
                  onConsumedInitialFlow={() => setPendingFlowId(null)}
                />
              )}
              {activeTab === 'automations' && <AutomationsPage />}
              {activeTab === 'nodes' && <NodesPage />}
              {activeTab === 'servers' && (
                <ServersPage canManage={authStatus?.authEnabled === false || authStatus?.user?.role === 'admin'} />
              )}
              {activeTab === 'plugins' && <PluginsPage />}
              {activeTab === 'integrations' && <IntegrationsPage />}
              {activeTab === 'reports' && <ReportsPage onOpenJobLog={setSelectedJob} />}
              {activeTab === 'analytics' && <AnalyticsPage key={reportHash} onOpenJobLog={setSelectedJob} />}
              {activeTab === 'settings' && (
                <SettingsPage
                  onAuthChanged={onAuthChanged}
                  onOpenHelp={(tab) => {
                    setHelpInitialTab(tab);
                    setHelpOpen(true);
                  }}
                  onOpenOnboarding={
                    onboardingEligible
                      ? async () => {
                          const refreshed = await refreshOnboarding();
                          if (refreshed.isError) {
                            notify('error', 'Could not load setup', refreshed.error.message);
                            return;
                          }
                          setWizardReopenedManually(true);
                          setWizardOpen(true);
                        }
                      : undefined
                  }
                  focusSection={settingsFocusSection}
                  onConsumedFocusSection={() => setSettingsFocusSection(null)}
                />
              )}
            </ViewErrorBoundary>
          </div>
        </main>
      </div>

      <JobReportDrawer job={selectedJob} onClose={() => setSelectedJob(null)} />
      {wizardOpen && onboardingEligible && (
        <FirstRunWizard
          open
          helpOpen={helpOpen}
          reopenedManually={wizardReopenedManually}
          onboarding={onboardingState}
          authStatus={authStatus}
          onClose={() => {
            setWizardOpen(false);
            setWizardDismissedInSession(true);
          }}
          onAuthChanged={onAuthChanged}
          onNavigate={(tab, opts) => {
            if (opts?.focusSection) setSettingsFocusSection(opts.focusSection);
            setActiveTab(tab as NavKey);
          }}
          onOpenCreateLibrary={(seed) => {
            setPendingLibrarySeed(seed);
            setActiveTab('libraries');
          }}
          onOpenHelp={(tab) => {
            setHelpInitialTab(tab);
            setHelpOpen(true);
          }}
        />
      )}
      <HelpCenterDrawer
        open={helpOpen}
        activePage={activeTab}
        initialTab={helpInitialTab}
        onClose={() => setHelpOpen(false)}
        onNavigate={(tab) => {
          if (wizardOpen) {
            setWizardOpen(false);
            setWizardDismissedInSession(true);
          }
          setActiveTab(tab as NavKey);
        }}
      />
    </div>
  );
}

function ForcedPasswordChangeScreen({
  username,
  onCompleted,
}: {
  username: string;
  onCompleted: () => void;
}) {
  const [currentPassword, setCurrentPassword] = useState('');
  const [newPassword, setNewPassword] = useState('');
  const [confirmPassword, setConfirmPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!currentPassword || newPassword.length < 8) {
      setError('Enter your temporary password and a new password (min 8 characters)');
      return;
    }
    if (newPassword !== confirmPassword) {
      setError('New password and confirmation do not match');
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await helmApi.authChangePassword(currentPassword, newPassword);
      onCompleted();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Password change failed');
    } finally {
      setBusy(false);
    }
  };

  const handleLogout = async () => {
    try {
      await helmApi.authLogout();
    } finally {
      onCompleted();
    }
  };

  return (
    <div className="min-h-screen w-screen bg-canvas text-slate-100 flex items-center justify-center p-4">
      <Panel className="w-full max-w-sm p-6 space-y-5">
        <div className="flex items-center justify-between gap-2">
          <div>
            <div className="text-base font-bold text-slate-100">Change Temporary Password</div>
            <div className="text-[11px] font-mono text-slate-400">Account: {username}</div>
          </div>
          <Button variant="ghost" size="xs" onClick={handleLogout}>
            Sign Out
          </Button>
        </div>
        <div className="rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-200">
          An administrator issued a temporary password for this account. Set a new personal password
          before continuing.
        </div>
        <form onSubmit={handleSubmit} className="space-y-3">
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Temporary Password</label>
            <Input
              type="password"
              autoFocus
              autoComplete="current-password"
              value={currentPassword}
              onChange={(e) => setCurrentPassword(e.target.value)}
            />
          </div>
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">New Password (8+ chars)</label>
            <Input
              type="password"
              autoComplete="new-password"
              value={newPassword}
              onChange={(e) => setNewPassword(e.target.value)}
            />
          </div>
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Confirm New Password</label>
            <Input
              type="password"
              autoComplete="new-password"
              value={confirmPassword}
              onChange={(e) => setConfirmPassword(e.target.value)}
            />
          </div>
          {error && (
            <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 px-3 py-2 text-xs text-rose-300">
              {error}
            </div>
          )}
          <Button type="submit" variant="primary" className="w-full justify-center" disabled={busy}>
            {busy ? 'Updating Password…' : 'Set New Password'}
          </Button>
        </form>
      </Panel>
    </div>
  );
}

export default function App() {
  const qc = useQueryClient();
  const { data: authStatus, isLoading, refetch } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
    retry: false,
  });

  const handleAuthChanged = () => {
    qc.invalidateQueries({ queryKey: ['auth-status'] });
    void refetch();
  };

  useEffect(() => {
    setUnauthorizedHandler(() => {
      qc.invalidateQueries({ queryKey: ['auth-status'] });
      void refetch();
    });
    return () => setUnauthorizedHandler(null);
  }, [qc, refetch]);

  if (isLoading) {
    return (
      <div className="min-h-screen w-screen bg-canvas text-slate-400 flex items-center justify-center text-xs font-mono">
        Connecting to Helm…
      </div>
    );
  }

  if (authStatus?.authEnabled && !authStatus.authenticated) {
    return (
      <LoginScreen
        hasUsers={Boolean(authStatus.hasUsers)}
        oidcEnabled={Boolean(authStatus.oidcEnabled)}
        oidcProviderName={authStatus.oidcProviderName ?? 'SSO'}
        ssoProviders={authStatus.ssoProviders ?? []}
        onAuthenticated={() => {
          qc.clear();
          void refetch();
        }}
      />
    );
  }

  if (authStatus?.authEnabled && authStatus.user?.mustChangePassword) {
    return (
      <ForcedPasswordChangeScreen
        username={authStatus.user.username}
        onCompleted={() => {
          qc.clear();
          void refetch();
        }}
      />
    );
  }

  return (
    <LiveEventsProvider>
      <HelmShell authStatus={authStatus} onAuthChanged={handleAuthChanged} />
    </LiveEventsProvider>
  );
}
