import { useQuery } from '@tanstack/react-query';
import {
  Bar,
  BarChart,
  CartesianGrid,
  Cell,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import { BarChart3, HardDrive, Sparkles } from 'lucide-react';
import { helmApi } from '../api/helm';
import { EmptyState, Panel, PanelHeader, StatCard } from '../components/ui';
import { formatBytes } from '../lib/format';

const COLORS = ['#22d3ee', '#34d399', '#a78bfa', '#fbbf24', '#fb7185', '#60a5fa', '#94a3b8'];

export function AnalyticsPage() {
  const { data } = useQuery({
    queryKey: ['analytics'],
    queryFn: helmApi.analytics,
    refetchInterval: 15000,
  });

  if (!data || data.totalFiles === 0) {
    return (
      <Panel>
        <EmptyState
          icon={<BarChart3 className="h-6 w-6" />}
          title="No analytics data yet"
          description="Scan a library to see video codec, resolution, container, and space-saving analytics."
        />
      </Panel>
    );
  }

  const charts = [
    { title: 'By Video Codec', data: data.byCodec },
    { title: 'By Resolution', data: data.byResolution },
    { title: 'By Container', data: data.byContainer },
    { title: 'By File Status', data: data.byStatus },
  ];

  return (
    <div className="space-y-5">
      <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <StatCard
          label="Indexed Media Files"
          value={data.totalFiles}
          accent="cyan"
          icon={<BarChart3 className="h-4 w-4" />}
        />
        <StatCard
          label="Current Footprint"
          value={formatBytes(data.totalSizeBytes)}
          accent="slate"
          icon={<HardDrive className="h-4 w-4" />}
        />
        <StatCard
          label="Cumulative Space Saved"
          value={formatBytes(data.spaceSavedBytes)}
          accent="emerald"
          icon={<Sparkles className="h-4 w-4" />}
        />
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-2 gap-5">
        {charts.map((c) => (
          <Panel key={c.title}>
            <PanelHeader title={c.title} subtitle="File count distribution" />
            <div className="p-4 h-64">
              <ResponsiveContainer width="100%" height="100%">
                <BarChart data={c.data} margin={{ top: 8, right: 12, left: -12, bottom: 4 }}>
                  <CartesianGrid strokeDasharray="3 3" stroke="var(--color-slate-800)" />
                  <XAxis dataKey="name" stroke="var(--color-slate-400)" fontSize={11} />
                  <YAxis stroke="var(--color-slate-400)" fontSize={11} allowDecimals={false} />
                  <Tooltip
                    itemStyle={{ color: 'var(--color-slate-200)' }}
                    contentStyle={{
                      backgroundColor: 'var(--color-panel)',
                      border: '1px solid var(--color-slate-700)',
                      borderRadius: '8px',
                      fontSize: '12px',
                    }}
                  />
                  <Bar dataKey="count" radius={[6, 6, 0, 0]}>
                    {c.data.map((_, i) => (
                      <Cell key={i} fill={COLORS[i % COLORS.length]} />
                    ))}
                  </Bar>
                </BarChart>
              </ResponsiveContainer>
            </div>
          </Panel>
        ))}
      </div>
    </div>
  );
}
