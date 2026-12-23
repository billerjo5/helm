import { Fragment } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Area, Bar, CartesianGrid, ComposedChart, Legend, Line, ResponsiveContainer, Tooltip, XAxis, YAxis } from 'recharts';
import { helmApi } from '../api/helm';
import type { DashboardWidget } from '../lib/dashboards';
import { periods, sources, scriptFilters } from '../lib/performance';
import { ActivityFilters, scriptNote } from './ActivityFilters';
import { buckets, canAccumulate, canStack, compatible, labels, measures, styles, showTrendPoint, trendConfig, trendView } from '../lib/jobTrends';
import { Button, Panel, PanelHeader, Select } from './ui';

type Option = {id: string; name: string};
interface Props {
  widget: DashboardWidget;
  sharedRange?: string;
  nodes: Option[];
  libraries: Option[];
}
function nameOf(items: Option[], id: string) {
  const item = items.find(i => i.id === id);
  if (!item) return 'Unavailable (' + id + ')';
  return items.some(i => i.id !== id && i.name === item.name) ? item.name + ' · ' + id : item.name;
}
function options(items: Option[], current: string) {
  return <>
    {current && !items.some(i => i.id === current) && <option value={current}>{nameOf(items, current)}</option>}
    {items.map(i => <option key={i.id} value={i.id}>{nameOf(items, i.id)}</option>)}
  </>;
}

export function TrendEditor({widget, sharedRange, nodes, libraries, change}: Props & {
  change: (patch: Partial<DashboardWidget>) => void;
}) {
  const c = trendConfig(widget, sharedRange);
  const set = (patch: Record<string, unknown>) => change({settings: {...widget.settings, ...patch}});
  return <div className="grid w-full grid-cols-2 gap-2 text-xs text-slate-400 lg:grid-cols-3">
    <label>Period<Select value={c.pin ?? ''} onChange={e => change({range:e.target.value || undefined})}>
      <option value="">Dashboard ({sharedRange || '24h'})</option>
      {periods.map(r => <option key={r}>{r}</option>)}
    </Select></label>
    <label>Bucket (UTC)<Select value={c.bucket} onChange={e => set({bucket:e.target.value})}>
      {buckets.map(b => <option key={b} value={b}>{b === 'auto' ? 'Auto · ' + c.groupBy : b}</option>)}
    </Select></label>
    <label>Chart<Select value={c.style} onChange={e => set({style:e.target.value})}>
      {styles.map(v => <option key={v} value={v} disabled={v === 'stacked' && !canStack(c.metrics)}>{v === 'stacked' ? 'Stacked bars' : v}</option>)}
    </Select></label>
    <label>Library<Select value={c.libraryId} onChange={e => change({libraryId:e.target.value || undefined})}>
      <option value="">All libraries</option>{options(libraries,c.libraryId)}
    </Select></label>
    <label>Worker<Select value={c.nodeId} onChange={e => set({nodeId:e.target.value})}>
      <option value="">All nodes</option>{options(nodes,c.nodeId)}
    </Select></label>
    <label>Job type<Select value={c.jobType} onChange={e => set({jobType:e.target.value})}>
      <option value="">Both queues</option><option value="transcode">Transcodes</option><option value="health_check">Health checks</option>
    </Select></label>
    <ActivityFilters source={c.source} script={c.script} change={(key, value) => set({[key]:value})} />
    {(c.source === 'standard' && c.metrics.includes('automationJobs') ||
      c.source === 'automation' && c.metrics.includes('standardJobs')) &&
      <p className="col-span-full text-amber-300">Select All sources to include both standard and automation jobs.</p>}
    {(c.jobType === 'transcode' && c.metrics.includes('healthCheckJobs') ||
      c.jobType === 'health_check' && c.metrics.includes('transcodeJobs')) &&
      <p className="col-span-full text-amber-300">Select Both queues to include transcodes and health checks.</p>}
    {[0,1,2].map(index => <label key={index}>Metric {index+1}
      <Select value={c.metrics[index] ?? ''} disabled={index > c.metrics.length} onChange={e => {
        const metrics = c.metrics.slice();
        const key = measures.find(m => m === e.target.value);
        if (key) metrics[index] = key;
        else metrics.splice(index,1);
        const next = metrics.filter(m => compatible(metrics[0],m));
        set({metrics:next, cumulative:c.cumulative && canAccumulate(next),
          style:c.style === 'stacked' && !canStack(next) ? 'bar' : c.style});
      }}>
        {index > 0 && <option value="">None</option>}
        {measures.map(m => <option key={m} value={m}
          disabled={(index > 0 && !compatible(c.metrics[0],m)) || (c.metrics.includes(m) && c.metrics[index] !== m)}>
          {labels[m]}
        </option>)}
      </Select>
    </label>)}
    <label className="col-span-full inline-flex items-center gap-2">
      <input type="checkbox" disabled={!canAccumulate(c.metrics)} checked={c.cumulative}
        onChange={e => set({cumulative:e.target.checked})} />
      Running totals for counts and input bytes
    </label>
  </div>;
}

const colors = ['#22d3ee','#fb7185','#fbbf24'];

export function JobTrends({widget, sharedRange, libraries, nodes, refresh}: Props & {refresh: number | false}) {
  const c = trendConfig(widget, sharedRange);
  const {data, dataUpdatedAt, isFetching, error, refetch} = useQuery({
    queryKey: ['performance', c.query], queryFn: () => helmApi.performance(c.query),
    refetchInterval: refresh, retry: false,
  });
  const {rows, summaries} = trendView(data, c);
  const cumulative = c.cumulative && !data?.truncated;
  const description = [c.libraryId && nameOf(libraries,c.libraryId), c.nodeId && nameOf(nodes,c.nodeId),
    c.jobType === 'transcode' ? 'Transcodes' : c.jobType ? 'Health checks' : 'Both queues',
    sources[c.source], c.script && scriptFilters[c.script],
    c.range + (c.pin ? ' pinned' : ''), c.groupBy + ' (UTC)', cumulative && 'Running totals'].filter(Boolean).join(' · ');
  const download = () => {
    const csv = [['UTC', ...c.metrics], ...rows.map(row => [row.id,...c.metrics.map(m => row[m])])]
      .map(line => line.join(',')).join('\r\n');
    const a = document.createElement('a');
    a.href = URL.createObjectURL(new Blob([csv], {type:'text/csv;charset=utf-8'}));
    a.download = 'helm-jobs-' + c.range + '.csv';
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  };
  return <Panel>
    <PanelHeader title={widget.title || 'Job trends'} subtitle={description}
      action={<div className="flex">
        <Button size="xs" variant="ghost" disabled={!rows.length} onClick={download}>CSV</Button>
        <Button size="xs" variant="ghost" disabled={isFetching} onClick={() => void refetch()}>{error ? 'Retry' : 'Refresh'}</Button>
      </div>} />
    <div className="space-y-3 p-4 text-xs text-slate-400">
      {error && <p role="alert" className="text-rose-300">Refresh failed. {error.message}</p>}
      {!data && !error && <p>Loading job history…</p>}
      {data && <div className="flex flex-wrap gap-4">
          {summaries.map(({key, current, previous},i) => <div key={key}>
            <div>{labels[key]}</div>
            <div style={{color: colors[i]}} className="mt-1 text-lg font-semibold tabular-nums">
              {current?.toLocaleString(undefined,{maximumFractionDigits:2}) ?? '—'}
            </div>
            <div>Previous {previous?.toLocaleString(undefined,{maximumFractionDigits:2}) ?? '—'}</div>
          </div>)}
      </div>}
      {data && !rows.length && <p>No finished attempts match this period and these filters.</p>}
      {data && rows.length > 0 && <>
        {data.truncated && <p role="status" className="text-amber-300">Totals cover the whole period. Chart and CSV start at the earliest of the latest 200 active buckets. Select a wider bucket for complete history and running totals.</p>}
        <ResponsiveContainer width="100%" height={236}>
          <ComposedChart data={rows}>
            <CartesianGrid stroke="#1e293b" vertical={false} />
            <XAxis dataKey="id" minTickGap={30} tick={{fontSize:10}} />
            <YAxis width={68} tickFormatter={v => Number(v).toLocaleString(undefined,{notation:'compact'})} />
            <Tooltip contentStyle={{backgroundColor:'#0f172a',borderColor:'#334155'}} />
            <Legend />
            {c.metrics.map((key,i) => {
              const common = {dataKey:key, name:labels[key], stroke:colors[i], isAnimationActive:false};
              const dot = ({index, cx, cy}: {index: number; cx: number; cy: number}) =>
                showTrendPoint(rows, key, index)
                  ? <circle key={index} cx={cx} cy={cy} r={3} fill={colors[i]} />
                  : <Fragment key={index} />;
              if (c.style === 'line') return <Line key={key} {...common} dot={dot} connectNulls={false} strokeWidth={2} />;
              if (c.style === 'area') return <Area key={key} {...common} dot={dot} connectNulls={false} fill={colors[i]} fillOpacity={0.18} />;
              return <Bar key={key} {...common} stackId={c.style === 'stacked' ? 'jobs' : undefined} fill={colors[i]} />;
            })}
          </ComposedChart>
        </ResponsiveContainer>
      </>}
      {data && <p>Updated {new Date(dataUpdatedAt).toLocaleTimeString()} · Staged work counts as successful. {(c.script || c.metrics.includes('scriptJobs')) && scriptNote}</p>}
    </div>
  </Panel>;
}
