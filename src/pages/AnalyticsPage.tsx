import React, { useMemo, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import {
  Bar,
  BarChart,
  CartesianGrid,
  Cell,
  Pie,
  PieChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from 'recharts';
import { BarChart3, Gauge, HardDrive, Layers, PieChart as PieIcon } from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import { Badge, Panel, PanelHeader, Select, StatCard } from '../components/ui';
import { formatGB } from '../lib/format';
import type { PieStatItem } from '../types/tdarr';

const CHART_COLORS = [
  '#22d3ee',
  '#a78bfa',
  '#10b981',
  '#f59e0b',
  '#f43f5e',
  '#38bdf8',
  '#fb7185',
  '#34d399',
];

function BreakdownCard({ title, items }: { title: string; items?: PieStatItem[] }) {
  const clean = useMemo(
    () =>
      (items || [])
        .map((i) => ({ name: i.name || '(unset)', value: Number(i.value || 0) }))
        .filter((i) => i.value > 0)
        .sort((a, b) => b.value - a.value),
    [items],
  );

  return (
    <Panel>
      <PanelHeader icon={<PieIcon className="h-4 w-4 text-cyan-400" />} title={title} />
      <div className="p-4">
        {clean.length === 0 ? (
          <div className="py-10 text-center text-xs text-slate-500">No data yet</div>
        ) : (
          <div className="grid grid-cols-1 sm:grid-cols-2 items-center gap-3">
            <div className="h-44">
              <ResponsiveContainer width="100%" height="100%">
                <PieChart>
                  <Pie
                    data={clean}
                    dataKey="value"
                    nameKey="name"
                    cx="50%"
                    cy="50%"
                    innerRadius={42}
                    outerRadius={68}
                    paddingAngle={2}
                    stroke="#0d1119"
                    strokeWidth={2}
                  >
                    {clean.map((_, i) => (
                      <Cell key={i} fill={CHART_COLORS[i % CHART_COLORS.length]} />
                    ))}
                  </Pie>
                  <Tooltip
                    contentStyle={{
                      backgroundColor: '#0b0f17',
                      borderColor: '#243044',
                      borderRadius: 8,
                      fontSize: 12,
                    }}
                  />
                </PieChart>
              </ResponsiveContainer>
            </div>
            <div className="space-y-1.5 text-xs">
              {clean.slice(0, 8).map((item, i) => (
                <div key={item.name} className="flex items-center justify-between gap-2">
                  <div className="flex items-center gap-2 min-w-0">
                    <span
                      className="h-2.5 w-2.5 rounded-sm shrink-0"
                      style={{ backgroundColor: CHART_COLORS[i % CHART_COLORS.length] }}
                    />
                    <span className="truncate text-slate-300">{item.name}</span>
                  </div>
                  <span className="font-mono text-slate-100 tabular-nums">{item.value}</span>
                </div>
              ))}
            </div>
          </div>
        )}
      </div>
    </Panel>
  );
}

export function AnalyticsPage() {
  const [libraryId, setLibraryId] = useState('');

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: tdarrApi.getLibraries,
  });

  const { data: piesResp } = useQuery({
    queryKey: ['pie-stats', libraryId],
    queryFn: () => tdarrApi.getPieStats(libraryId),
    refetchInterval: 15000,
  });

  const { data: perfStats } = useQuery({
    queryKey: ['perf-stats'],
    queryFn: tdarrApi.getPerformanceStats,
    refetchInterval: 15000,
  });

  const pies = piesResp?.pieStats;

  const perfBars = useMemo(() => {
    const map = perfStats?.performanceStats || {};
    return Object.entries(map)
      .map(([endpoint, samples]) => {
        const vals = (samples || []).map((s) => Number(s.value || 0));
        const avg = vals.length ? vals.reduce((a, b) => a + b, 0) / vals.length : 0;
        const max = vals.length ? Math.max(...vals) : 0;
        return {
          endpoint: endpoint.replace('/api/v2/', ''),
          avgMs: Number(avg.toFixed(2)),
          maxMs: Number(max.toFixed(2)),
          count: vals.length,
        };
      })
      .sort((a, b) => b.avgMs - a.avgMs)
      .slice(0, 12);
  }, [perfStats]);

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h1 className="text-base font-semibold text-slate-100">Library Analytics & Telemetry</h1>
          <p className="text-xs text-slate-400">
            Codec distribution, resolutions, processing status, and API server response times
          </p>
        </div>
        <div className="w-56">
          <Select value={libraryId} onChange={(e) => setLibraryId(e.target.value)}>
            <option value="">All Libraries Combined</option>
            {libraries.map((l) => (
              <option key={l._id} value={l._id}>
                {l.name}
              </option>
            ))}
          </Select>
        </div>
      </div>

      <div className="grid grid-cols-2 gap-3 lg:grid-cols-4">
        <StatCard
          label="Total Files"
          value={(pies?.totalFiles ?? 0).toLocaleString()}
          accent="cyan"
          icon={<Layers className="h-4 w-4" />}
        />
        <StatCard
          label="Transcodes Completed"
          value={Math.round(pies?.totalTranscodeCount ?? 0).toLocaleString()}
          accent="violet"
          icon={<BarChart3 className="h-4 w-4" />}
        />
        <StatCard
          label="Health Checks"
          value={Math.round(pies?.totalHealthCheckCount ?? 0).toLocaleString()}
          accent="emerald"
          icon={<Gauge className="h-4 w-4" />}
        />
        <StatCard
          label="Net Space Saved"
          value={formatGB(pies?.sizeDiff ?? 0)}
          accent="emerald"
          icon={<HardDrive className="h-4 w-4" />}
        />
      </div>

      <div className="grid grid-cols-1 gap-4 md:grid-cols-2 xl:grid-cols-3">
        <BreakdownCard title="Video Codecs" items={pies?.video?.codecs} />
        <BreakdownCard title="Resolutions" items={pies?.video?.resolutions} />
        <BreakdownCard title="Containers" items={pies?.video?.containers} />
        <BreakdownCard title="Audio Codecs" items={pies?.audio?.codecs} />
        <BreakdownCard title="Transcode Status" items={pies?.status?.transcode} />
        <BreakdownCard title="Health Check Status" items={pies?.status?.healthcheck} />
      </div>

      {perfBars.length > 0 && (
        <Panel>
          <PanelHeader
            icon={<Gauge className="h-4 w-4 text-cyan-400" />}
            title="Server API Response Latency (Avg ms)"
            subtitle="Live measurements from Tdarr Rust server performance telemetry"
            action={<Badge variant="neutral">Top {perfBars.length} endpoints</Badge>}
          />
          <div className="p-4 h-64">
            <ResponsiveContainer width="100%" height="100%">
              <BarChart data={perfBars} layout="vertical" margin={{ left: 20, right: 20 }}>
                <CartesianGrid strokeDasharray="3 3" stroke="#1b2434" />
                <XAxis type="number" stroke="#64748b" fontSize={11} unit="ms" />
                <YAxis
                  type="category"
                  dataKey="endpoint"
                  stroke="#94a3b8"
                  fontSize={11}
                  width={160}
                />
                <Tooltip
                  contentStyle={{
                    backgroundColor: '#0b0f17',
                    borderColor: '#243044',
                    borderRadius: 8,
                    fontSize: 12,
                  }}
                />
                <Bar dataKey="avgMs" fill="#22d3ee" radius={[0, 4, 4, 0]} name="Avg (ms)" />
              </BarChart>
            </ResponsiveContainer>
          </div>
        </Panel>
      )}
    </div>
  );
}
