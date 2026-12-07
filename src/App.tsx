import React, { useEffect, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Activity,
  BarChart3,
  Compass,
  Cpu,
  ExternalLink,
  FileText,
  Film,
  FolderOpen,
  PanelLeftClose,
  PanelLeftOpen,
  Puzzle,
  RefreshCw,
  Search,
  Server,
  Settings,
  Workflow,
  Zap,
} from 'lucide-react';
import { tdarrApi } from './api/tdarr';
import { JobReportDrawer, type ActiveJobReportTarget } from './components/JobReportDrawer';
import { Badge, Button, Input } from './components/ui';
import { DashboardPage, type NavTab } from './pages/DashboardPage';
import { FilesPage } from './pages/FilesPage';
import { FlowsPage } from './pages/FlowsPage';
import { AutomationsPage } from './pages/AutomationsPage';
import { LibrariesPage } from './pages/LibrariesPage';
import { NodesPage } from './pages/NodesPage';
import { ReportsLogsPage } from './pages/ReportsLogsPage';
import { PluginsPage } from './pages/PluginsPage';
import { AnalyticsPage } from './pages/AnalyticsPage';
import { SettingsPage } from './pages/SettingsPage';
import { formatUptime } from './lib/format';

const NAV_ITEMS: Array<{
  id: NavTab;
  label: string;
  icon: React.ComponentType<{ className?: string }>;
  group: 'ops' | 'build' | 'sys';
}> = [
  { id: 'dashboard', label: 'Live Ops', icon: Activity, group: 'ops' },
  { id: 'files', label: 'Queues & Files', icon: Film, group: 'ops' },
  { id: 'nodes', label: 'Nodes', icon: Server, group: 'ops' },
  { id: 'reports', label: 'Reports & Logs', icon: FileText, group: 'ops' },
  { id: 'flows', label: 'Flows Studio', icon: Workflow, group: 'build' },
  { id: 'automations', label: 'Automations', icon: Zap, group: 'build' },
  { id: 'libraries', label: 'Libraries', icon: FolderOpen, group: 'build' },
  { id: 'plugins', label: 'Plugins', icon: Puzzle, group: 'build' },
  { id: 'analytics', label: 'Analytics', icon: BarChart3, group: 'sys' },
  { id: 'settings', label: 'System & API', icon: Settings, group: 'sys' },
];

class ViewErrorBoundary extends React.Component<
  { viewKey: string; children: React.ReactNode },
  { error: Error | null }
> {
  constructor(props: { viewKey: string; children: React.ReactNode }) {
    super(props);
    this.state = { error: null };
  }
  static getDerivedStateFromError(error: Error) {
    return { error };
  }
  componentDidUpdate(prevProps: { viewKey: string }) {
    if (prevProps.viewKey !== this.props.viewKey && this.state.error) {
      this.setState({ error: null });
    }
  }
  render() {
    if (this.state.error) {
      return (
        <div className="rounded-xl border border-rose-500/40 bg-rose-500/10 p-5 text-xs text-rose-200 space-y-3">
          <div className="text-sm font-semibold text-rose-100">
            Something went wrong rendering this view
          </div>
          <pre className="overflow-auto rounded-lg bg-[#080a0f] p-3 font-mono text-[11px] text-rose-300">
            {this.state.error.message}
          </pre>
          <Button size="xs" variant="secondary" onClick={() => this.setState({ error: null })}>
            Retry View
          </Button>
        </div>
      );
    }
    return this.props.children;
  }
}

export default function App() {
  const qc = useQueryClient();
  const [tab, setTab] = useState<NavTab>('dashboard');
  const [collapsed, setCollapsed] = useState(false);
  const [activeJobReport, setActiveJobReport] = useState<ActiveJobReportTarget | null>(null);
  const [focusedFlowId, setFocusedFlowId] = useState<string | undefined>(undefined);
  const [quickSearch, setQuickSearch] = useState('');
  const [filesSearchSeed, setFilesSearchSeed] = useState('');

  const { data: status, isError: statusErr } = useQuery({
    queryKey: ['status'],
    queryFn: tdarrApi.getStatus,
    refetchInterval: 10_000,
    retry: 1,
  });

  const { data: helmConfig } = useQuery({
    queryKey: ['helm-config'],
    queryFn: tdarrApi.getHelmConfig,
    staleTime: Infinity,
  });

  const { data: nodesMap } = useQuery({
    queryKey: ['nodes'],
    queryFn: tdarrApi.getNodes,
    refetchInterval: 2500,
  });

  const { data: stats } = useQuery({
    queryKey: ['statistics'],
    queryFn: tdarrApi.getStatistics,
    refetchInterval: 5000,
  });

  const { data: staged } = useQuery({
    queryKey: ['staged-preview'],
    queryFn: () => tdarrApi.getStagedFiles(0, 12),
    refetchInterval: 5000,
  });

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        const el = document.getElementById('global-quick-search') as HTMLInputElement | null;
        el?.focus();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  const nodes = Object.values(nodesMap || {});
  const activeWorkerCount = nodes.reduce(
    (sum, n) => sum + Object.values(n.workers || {}).filter((w) => !w.idle).length,
    0,
  );
  const stagedCount = staged?.totalCount ?? 0;
  const errorCount = (stats?.table3Count ?? 0) + (stats?.table6Count ?? 0);
  const primaryNode = nodes[0];
  const primaryCpu = primaryNode?.resStats?.os?.cpuPerc;
  const stockUiPort = helmConfig?.stockUiPort || '8265';
  const stockUiUrl =
    typeof window !== 'undefined'
      ? `${window.location.protocol}//${window.location.hostname}:${stockUiPort}`
      : `http://localhost:${stockUiPort}`;

  const openFlow = (flowId: string) => {
    setFocusedFlowId(flowId);
    setTab('flows');
  };

  const getBadge = (id: NavTab): { text: string; tone: 'cyan' | 'amber' | 'rose' | 'neutral' } | null => {
    if (id === 'dashboard' && activeWorkerCount > 0) {
      return { text: String(activeWorkerCount), tone: 'cyan' };
    }
    if (id === 'files') {
      if (errorCount > 0) return { text: String(errorCount), tone: 'rose' };
      if (stagedCount > 0) return { text: String(stagedCount), tone: 'amber' };
    }
    if (id === 'nodes') {
      return { text: String(nodes.length), tone: 'neutral' };
    }
    return null;
  };

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-[#080a0f] text-slate-100">
      {/* Left Navigation Rail */}
      <aside
        className={`flex shrink-0 flex-col border-r border-slate-800/80 bg-[#0b0e15] transition-all duration-200 ${
          collapsed ? 'w-16' : 'w-56'
        }`}
      >
        {/* Brand */}
        <div className="flex h-13 items-center justify-between border-b border-slate-800/80 px-3">
          <div className="flex items-center gap-2.5 min-w-0">
            <div className="flex h-7 w-7 shrink-0 items-center justify-center rounded-lg bg-gradient-to-br from-cyan-400 to-violet-500 text-slate-950 font-bold text-xs shadow-md shadow-cyan-950/50">
              <Compass className="h-4 w-4 stroke-[2.5]" />
            </div>
            {!collapsed && (
              <div className="min-w-0">
                <div className="truncate text-sm font-bold tracking-tight text-slate-100">
                  Tdarr Helm
                </div>
                <div className="truncate font-mono text-[10px] text-slate-500">
                  Media Operations
                </div>
              </div>
            )}
          </div>
          <button
            onClick={() => setCollapsed((v) => !v)}
            className="rounded-lg p-1 text-slate-500 hover:bg-slate-800 hover:text-slate-200 cursor-pointer"
            title={collapsed ? 'Expand sidebar' : 'Collapse sidebar'}
          >
            {collapsed ? (
              <PanelLeftOpen className="h-4 w-4" />
            ) : (
              <PanelLeftClose className="h-4 w-4" />
            )}
          </button>
        </div>

        {/* Navigation Groups */}
        <nav className="flex-1 overflow-y-auto px-2 py-3 space-y-4">
          {(
            [
              ['ops', 'Operations'],
              ['build', 'Pipelines'],
              ['sys', 'System'],
            ] as const
          ).map(([group, heading]) => (
            <div key={group} className="space-y-0.5">
              {!collapsed && (
                <div className="px-2.5 pb-1 text-[10px] font-semibold uppercase tracking-wider text-slate-500">
                  {heading}
                </div>
              )}
              {NAV_ITEMS.filter((i) => i.group === group).map((item) => {
                const Icon = item.icon;
                const active = tab === item.id;
                const badge = getBadge(item.id);
                return (
                  <button
                    key={item.id}
                    onClick={() => setTab(item.id)}
                    title={collapsed ? item.label : undefined}
                    className={`group flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-xs font-medium transition-colors cursor-pointer ${
                      active
                        ? 'bg-cyan-500/14 text-cyan-200 border border-cyan-500/30'
                        : 'text-slate-400 hover:bg-slate-800/60 hover:text-slate-100 border border-transparent'
                    }`}
                  >
                    <div className="flex items-center gap-2.5 min-w-0">
                      <Icon
                        className={`h-4 w-4 shrink-0 ${
                          active ? 'text-cyan-400' : 'text-slate-400 group-hover:text-slate-200'
                        }`}
                      />
                      {!collapsed && <span className="truncate">{item.label}</span>}
                    </div>
                    {!collapsed && badge && (
                      <Badge variant={badge.tone} className="font-mono text-[10px] px-1.5 py-0">
                        {badge.text}
                      </Badge>
                    )}
                  </button>
                );
              })}
            </div>
          ))}
        </nav>

        {/* Bottom Server Health Pill */}
        <div className="border-t border-slate-800/80 p-2.5">
          <div className="flex items-center gap-2 rounded-lg border border-slate-800/90 bg-[#080b11] px-2.5 py-2">
            <span
              className={`h-2 w-2 shrink-0 rounded-full ${
                statusErr ? 'bg-rose-500' : status ? 'bg-emerald-400' : 'bg-amber-400'
              }`}
            />
            {!collapsed && (
              <div className="min-w-0 flex-1">
                <div className="truncate font-mono text-[11px] font-medium text-slate-200">
                  {statusErr
                    ? 'Server Offline'
                    : status
                      ? `v${status.version} · ${status.serverEngine || 'server'}`
                      : 'Connecting…'}
                </div>
                {status && (
                  <div className="truncate font-mono text-[10px] text-slate-500">
                    up {formatUptime(status.uptime)}
                  </div>
                )}
              </div>
            )}
          </div>
        </div>
      </aside>

      {/* Main Content Area */}
      <div className="flex flex-1 flex-col min-w-0 overflow-hidden">
        {/* Top Command / Status Bar */}
        <header className="flex h-13 shrink-0 items-center justify-between gap-3 border-b border-slate-800/80 bg-[#0b0e15]/90 px-4 backdrop-blur">
          <form
            className="relative flex-1 max-w-md"
            onSubmit={(e) => {
              e.preventDefault();
              setFilesSearchSeed(quickSearch);
              setTab('files');
            }}
          >
            <Search className="pointer-events-none absolute left-2.5 top-2 h-3.5 w-3.5 text-slate-500" />
            <Input
              id="global-quick-search"
              value={quickSearch}
              onChange={(e) => setQuickSearch(e.target.value)}
              placeholder="Jump to file search… (Ctrl+K)"
              className="pl-8 bg-[#07090e]"
            />
          </form>

          <div className="flex items-center gap-2 shrink-0">
            {primaryCpu !== undefined && (
              <div className="hidden md:flex items-center gap-1.5 rounded-lg border border-slate-800 bg-[#080b11] px-2.5 py-1 text-[11px] font-mono text-slate-300 tabular-nums">
                <Cpu className="h-3.5 w-3.5 text-cyan-400" />
                <span>{Number(primaryCpu).toFixed(0)}%</span>
                <span className="text-slate-600">|</span>
                <span>
                  {primaryNode?.resStats?.os?.memUsedGB}/{primaryNode?.resStats?.os?.memTotalGB}G
                </span>
              </div>
            )}

            <Button
              size="xs"
              variant="secondary"
              onClick={() => qc.invalidateQueries()}
              title="Refresh all live data"
            >
              <RefreshCw className="h-3.5 w-3.5" />
            </Button>

            <a href={stockUiUrl} target="_blank" rel="noreferrer">
              <Button size="xs" variant="ghost" title="Open original Tdarr UI on port 8265">
                Stock UI <ExternalLink className="h-3 w-3" />
              </Button>
            </a>
          </div>
        </header>

        {/* Scrollable Workspace */}
        <main className="flex-1 overflow-y-auto p-4">
          <ViewErrorBoundary viewKey={tab}>
            {tab === 'dashboard' && (
              <DashboardPage
                onNavigate={setTab}
                onOpenJobReport={setActiveJobReport}
                onOpenFlow={openFlow}
              />
            )}
            {tab === 'files' && (
              <FilesPage
                key={filesSearchSeed}
                initialSearch={filesSearchSeed}
                onOpenJobReport={setActiveJobReport}
              />
            )}
            {tab === 'flows' && <FlowsPage initialFlowId={focusedFlowId} />}
            {tab === 'automations' && <AutomationsPage onOpenFlow={openFlow} />}
            {tab === 'libraries' && <LibrariesPage onOpenFlow={openFlow} />}
            {tab === 'nodes' && <NodesPage />}
            {tab === 'reports' && <ReportsLogsPage onOpenJobReport={setActiveJobReport} />}
            {tab === 'plugins' && <PluginsPage />}
            {tab === 'analytics' && <AnalyticsPage />}
            {tab === 'settings' && <SettingsPage />}
          </ViewErrorBoundary>
        </main>
      </div>

      {/* Global Streaming Job Report Drawer */}
      <JobReportDrawer target={activeJobReport} onClose={() => setActiveJobReport(null)} />
    </div>
  );
}
