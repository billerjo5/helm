import React, { useState } from 'react';
import {
  Activity,
  BarChart3,
  Compass,
  FileVideo,
  GitBranch,
  Layers,
  Server,
  Settings,
  Terminal,
  Wifi,
  WifiOff,
} from 'lucide-react';
import { LiveEventsProvider, useLiveEvents } from './hooks/useLiveEvents';
import { JobReportDrawer } from './components/JobReportDrawer';
import { DashboardPage } from './pages/DashboardPage';
import { FilesPage } from './pages/FilesPage';
import { LibrariesPage } from './pages/LibrariesPage';
import { NodesPage } from './pages/NodesPage';
import { ReportsPage } from './pages/ReportsPage';
import { AnalyticsPage } from './pages/AnalyticsPage';
import { SettingsPage } from './pages/SettingsPage';
import type { Job } from './types/helm';
import { Badge, Button, EmptyState, Panel } from './components/ui';

type NavKey =
  | 'dashboard'
  | 'files'
  | 'libraries'
  | 'flows'
  | 'nodes'
  | 'reports'
  | 'analytics'
  | 'settings';

const NAV_ITEMS: { key: NavKey; label: string; icon: React.ComponentType<{ className?: string }>; badge?: string }[] = [
  { key: 'dashboard', label: 'Dashboard', icon: Activity },
  { key: 'files', label: 'Queues & Files', icon: FileVideo },
  { key: 'libraries', label: 'Libraries', icon: Layers },
  { key: 'flows', label: 'Flow Studio', icon: GitBranch, badge: 'P2' },
  { key: 'nodes', label: 'Worker Nodes', icon: Server },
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
          <Button
            variant="secondary"
            onClick={() => this.setState({ error: null })}
          >
            Retry View
          </Button>
        </Panel>
      );
    }
    return this.props.children;
  }
}

function HelmShell() {
  const [activeTab, setActiveTab] = useState<NavKey>('dashboard');
  const [selectedJob, setSelectedJob] = useState<Job | null>(null);
  const { connected } = useLiveEvents();

  return (
    <div className="flex h-screen w-screen overflow-hidden bg-[#080a0f] text-slate-100">
      {/* Sidebar */}
      <aside className="w-56 shrink-0 border-r border-slate-800/80 bg-[#0b0f17] flex flex-col">
        <div className="flex items-center gap-2.5 border-b border-slate-800/80 px-4 py-3.5">
          <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-gradient-to-br from-cyan-400 to-emerald-400 text-slate-950 shadow-lg shadow-cyan-950/50">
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
                {item.badge && <Badge variant="neutral">{item.badge}</Badge>}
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
          <span className="font-mono text-slate-500">Rust v0.1</span>
        </div>
      </aside>

      {/* Main Content */}
      <div className="flex-1 flex flex-col min-w-0 overflow-hidden">
        <header className="h-12 shrink-0 border-b border-slate-800/80 bg-[#0b0f17]/80 backdrop-blur px-5 flex items-center justify-between">
          <h1 className="text-sm font-semibold text-slate-100 capitalize">
            {NAV_ITEMS.find((i) => i.key === activeTab)?.label}
          </h1>
          <div className="flex items-center gap-2 text-xs text-slate-400">
            <Badge variant="cyan">Standalone Engine</Badge>
          </div>
        </header>

        <main className="flex-1 overflow-y-auto p-5">
          <div className="mx-auto max-w-7xl">
            <ViewErrorBoundary key={activeTab}>
              {activeTab === 'dashboard' && (
                <DashboardPage
                  onNavigate={(t) => setActiveTab(t as NavKey)}
                  onOpenJobLog={setSelectedJob}
                />
              )}
              {activeTab === 'files' && <FilesPage onOpenJobLog={setSelectedJob} />}
              {activeTab === 'libraries' && <LibrariesPage />}
              {activeTab === 'flows' && (
                <Panel>
                  <EmptyState
                    icon={<GitBranch className="h-6 w-6 text-cyan-400" />}
                    title="Native Flow Studio — Coming in Phase 2"
                    description="Phase 1 runs Libraries using your configured FFmpeg / HandBrakeCLI / MKVToolNix transcode profiles. Phase 2 introduces Helm's native DAG Flow Engine, 25+ built-in condition/encoder/remux/notify blocks, and dry-run Flow Simulator right here."
                    action={
                      <Button variant="primary" onClick={() => setActiveTab('libraries')}>
                        Configure Library Profiles
                      </Button>
                    }
                  />
                </Panel>
              )}
              {activeTab === 'nodes' && <NodesPage />}
              {activeTab === 'reports' && <ReportsPage onOpenJobLog={setSelectedJob} />}
              {activeTab === 'analytics' && <AnalyticsPage />}
              {activeTab === 'settings' && <SettingsPage />}
            </ViewErrorBoundary>
          </div>
        </main>
      </div>

      <JobReportDrawer job={selectedJob} onClose={() => setSelectedJob(null)} />
    </div>
  );
}

export default function App() {
  return (
    <LiveEventsProvider>
      <HelmShell />
    </LiveEventsProvider>
  );
}
