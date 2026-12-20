import React, { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Activity,
  AlertTriangle,
  BarChart3,
  Compass,
  FileVideo,
  GitBranch,
  Layers,
  LogOut,
  Plug,
  Puzzle,
  Server,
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
import { ThemeToggle } from './components/ThemeToggle';
import { LoginScreen } from './components/LoginScreen';
import { DashboardPage } from './pages/DashboardPage';
import { FilesPage } from './pages/FilesPage';
import { LibrariesPage } from './pages/LibrariesPage';
import { FlowsPage } from './pages/FlowsPage';
import { AutomationsPage } from './pages/AutomationsPage';
import { NodesPage } from './pages/NodesPage';
import { PluginsPage } from './pages/PluginsPage';
import { IntegrationsPage } from './pages/IntegrationsPage';
import { ReportsPage } from './pages/ReportsPage';
import { AnalyticsPage } from './pages/AnalyticsPage';
import { SettingsPage } from './pages/SettingsPage';
import type { AuthStatusResponse, Job } from './types/helm';
import { Badge, Button, Panel } from './components/ui';

type NavKey =
  | 'dashboard'
  | 'files'
  | 'libraries'
  | 'flows'
  | 'automations'
  | 'nodes'
  | 'plugins'
  | 'integrations'
  | 'reports'
  | 'analytics'
  | 'settings';

const NAV_ITEMS: {
  key: NavKey;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
}[] = [
  { key: 'dashboard', label: 'Dashboard', icon: Activity },
  { key: 'files', label: 'Queues & Files', icon: FileVideo },
  { key: 'libraries', label: 'Libraries', icon: Layers },
  { key: 'flows', label: 'Flows', icon: GitBranch },
  { key: 'automations', label: 'Automations', icon: Zap },
  { key: 'nodes', label: 'Worker Nodes', icon: Server },
  { key: 'plugins', label: 'Plugins', icon: Puzzle },
  { key: 'integrations', label: 'Integrations', icon: Plug },
  { key: 'reports', label: 'Jobs & Logs', icon: Terminal },
  { key: 'analytics', label: 'Analytics', icon: BarChart3 },
  { key: 'settings', label: 'System', icon: Settings },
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
          <div className="text-sm font-semibold text-rose-300">View crashed</div>
          <div className="text-xs font-mono text-slate-400">{this.state.error.message}</div>
          <Button variant="secondary" onClick={() => this.setState({ error: null })}>
            Retry View
          </Button>
        </Panel>
      );
    }
    return this.props.children;
  }
}

function HelmShell({
  authStatus,
  onAuthChanged,
}: {
  authStatus?: AuthStatusResponse;
  onAuthChanged: () => void;
}) {
  const [activeTab, setActiveTab] = useState<NavKey>('dashboard');
  const [selectedJob, setSelectedJob] = useState<Job | null>(null);
  const { connected } = useLiveEvents();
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
      {/* Sidebar */}
      <aside className="w-56 shrink-0 border-r border-slate-800/80 bg-shell flex flex-col">
        <div className="flex items-center gap-2.5 border-b border-slate-800/80 px-4 py-3.5">
          <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-gradient-to-br from-brand to-brand-end text-on-brand shadow-lg shadow-cyan-950/50">
            <Compass className="h-5 w-5" />
          </div>
          <div className="min-w-0">
            <div className="text-sm font-bold tracking-tight text-slate-100">Helm</div>
            <div className="text-[10px] font-mono text-slate-400">Media Ops Engine</div>
          </div>
        </div>

        <nav className="flex-1 p-2.5 space-y-1 overflow-y-auto">
          {NAV_ITEMS.map((item) => {
            const Icon = item.icon;
            const active = activeTab === item.key;
            return (
              <button
                key={item.key}
                onClick={() => setActiveTab(item.key)}
                className={`w-full flex items-center justify-between rounded-lg px-3 py-2 text-xs font-medium transition-colors cursor-pointer ${
                  active
                    ? 'bg-cyan-500/15 text-cyan-200 border border-cyan-500/30'
                    : 'text-slate-400 hover:bg-slate-800/60 hover:text-slate-200 border border-transparent'
                }`}
              >
                <span className="flex items-center gap-2.5">
                  <Icon className={`h-4 w-4 ${active ? 'text-cyan-400' : 'text-slate-500'}`} />
                  {item.label}
                </span>
              </button>
            );
          })}
        </nav>

        <div className="border-t border-slate-800/80 px-3.5 py-2.5 flex items-center justify-between text-[11px]">
          <span className="flex items-center gap-1.5 text-slate-400">
            {connected ? (
              <>
                <Wifi className="h-3.5 w-3.5 text-emerald-400" />
                <span className="text-emerald-300">Live SSE</span>
              </>
            ) : (
              <>
                <WifiOff className="h-3.5 w-3.5 text-amber-400" />
                <span className="text-amber-300">Reconnecting…</span>
              </>
            )}
          </span>
          <span className="font-mono text-slate-500">
            v{versionInfo?.serverVersion ?? webVersion}
          </span>
        </div>
      </aside>

      {/* Main Content */}
      <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
        <header className="h-12 shrink-0 border-b border-slate-800/80 bg-shell/80 backdrop-blur px-5 flex items-center justify-between">
          <h1 className="text-sm font-semibold text-slate-100 capitalize">
            {NAV_ITEMS.find((i) => i.key === activeTab)?.label}
          </h1>
          <div className="flex items-center gap-2 text-xs text-slate-400">
            <Badge variant="cyan">Standalone Engine</Badge>
            <ThemeToggle />
            {authStatus?.authEnabled && authStatus.user && (
              <>
                <Badge variant="neutral" className="font-mono">
                  {authStatus.user.username}
                </Badge>
                <Button variant="ghost" size="xs" onClick={handleLogout} title="Sign Out">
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

        <main className="flex-1 overflow-y-auto p-5">
          <div className={activeTab === 'flows' ? 'h-full' : 'mx-auto max-w-7xl'}>
            <ViewErrorBoundary key={activeTab}>
              {activeTab === 'dashboard' && (
                <DashboardPage
                  onNavigate={(t) => setActiveTab(t as NavKey)}
                  onOpenJobLog={setSelectedJob}
                />
              )}
              {activeTab === 'files' && <FilesPage onOpenJobLog={setSelectedJob} />}
              {activeTab === 'libraries' && <LibrariesPage />}
              {activeTab === 'flows' && <FlowsPage />}
              {activeTab === 'automations' && <AutomationsPage />}
              {activeTab === 'nodes' && <NodesPage />}
              {activeTab === 'plugins' && <PluginsPage />}
              {activeTab === 'integrations' && <IntegrationsPage />}
              {activeTab === 'reports' && <ReportsPage onOpenJobLog={setSelectedJob} />}
              {activeTab === 'analytics' && <AnalyticsPage />}
              {activeTab === 'settings' && <SettingsPage onAuthChanged={onAuthChanged} />}
            </ViewErrorBoundary>
          </div>
        </main>
      </div>

      <JobReportDrawer job={selectedJob} onClose={() => setSelectedJob(null)} />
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
        oidcEnabled={Boolean(authStatus.oidcEnabled)}
        oidcProviderName={authStatus.oidcProviderName ?? 'SSO'}
        onAuthenticated={() => {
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
