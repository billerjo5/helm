import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Download, Link2, RefreshCw } from 'lucide-react';
import { helmApi } from '../api/helm';
import { formatBytes } from '../lib/format';
import { dimensions, periods, performanceCsv, queryString, readFilters } from '../lib/performance';
import { ActivityFilters, scriptNote } from './ActivityFilters';
import { useToast } from './Toast';
import { Button, Panel, PanelHeader, Select, StatCard } from './ui';

function seconds(value: number | null) {
  return value == null ? '—' : value.toLocaleString(undefined, { maximumFractionDigits: 2 }) + ' s';
}

export function PerformancePanel({libraryId}: {libraryId: string}) {
  const [filters, setFilters] = useState(() => readFilters(location.hash));
  const { notify } = useToast();
  const query = queryString({...filters, libraryId});
  const {data: nodes = []} = useQuery({queryKey: ['nodes'], queryFn: helmApi.listNodes});
  const {data, error, isFetching, refetch} = useQuery({
    queryKey: ['performance', query], queryFn: () => helmApi.performance(query),
  });
  const change = (key: keyof typeof filters, value: string) => setFilters(current => ({ ...current, [key]: value }));
  async function copyLink() {
    const link = new URL(location.href);
    link.hash = 'performance?' + query;
    try {
      link.search = '';
      await navigator.clipboard.writeText(link.href);
      notify('success', 'Copied report link', 'The time window moves with the current server time.');
    } catch {
      window.prompt('Copy this report link', link.href);
    }
  }
  function download() {
    if (!data) return;
    const a = document.createElement('a');
    a.href = URL.createObjectURL(new Blob([performanceCsv(data)], {type:'text/csv;charset=utf-8'}));
    a.download = 'helm-performance-' + filters.range + '.csv';
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 1000);
  }
  const m = data?.current;
  const prev = data?.previous;
  return (
    <Panel>
      <PanelHeader title="Job performance" subtitle="Finished attempts compared with the preceding period." />
      <div className="p-4 space-y-4">
        <div className="flex flex-wrap items-end gap-2 text-xs text-slate-400">
          <label>Window<Select value={filters.range} onChange={e => change('range',e.target.value)}>
            {periods.map(r => <option key={r}>{r}</option>)}
          </Select></label>
          <label>Group by<Select value={filters.groupBy} onChange={e => change('groupBy',e.target.value)}>
            {Object.entries(dimensions).map(([k,v]) => <option value={k} key={k}>{v}</option>)}
          </Select></label>
          <label>Jobs<Select value={filters.jobType} onChange={e => change('jobType',e.target.value)}>
            <option value="">All jobs</option><option value="transcode">Transcode</option><option value="health_check">Health check</option>
          </Select></label>
          <ActivityFilters source={filters.source} script={filters.script} change={change} />
          <label>Node<Select value={filters.nodeId} onChange={e => change('nodeId',e.target.value)}>
            <option value="">All nodes</option>
            {filters.nodeId && !nodes.some(n => n.id === filters.nodeId) && <option value={filters.nodeId}>{filters.nodeId}</option>}
            {nodes.map(n => <option key={n.id} value={n.id}>{n.name}</option>)}
          </Select></label>
          <label>Rows<Select value={filters.limit} onChange={e => change('limit',e.target.value)}>
            {[5,10,20,50,100,200].map(n => <option key={n}>{n}</option>)}
          </Select></label>
          <Button className="ml-auto" onClick={() => refetch()} disabled={isFetching}><RefreshCw className="size-3"/>Refresh</Button>
          <Button onClick={copyLink}><Link2 className="size-3"/>Copy link</Button>
          <Button onClick={download} disabled={!data?.groups.length}><Download className="size-3"/>Export rows</Button>
        </div>
        {error && <p role="alert" className="text-xs text-rose-300">{error.message}</p>}
        {isFetching && <p role="status" className="text-xs text-slate-400">Loading job performance…</p>}
        {m && prev && data && <>
          <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
            <StatCard label="Attempts" value={m.jobs.toLocaleString()} sub={prev.jobs.toLocaleString() + ' previously'} accent="cyan" />
            <StatCard label="Failures" value={m.failed} sub={prev.failed + ' previously'} accent={m.failed ? 'rose' : 'slate'} />
            <StatCard label="Successful input" value={formatBytes(m.inputBytes)} sub={formatBytes(prev.inputBytes) + ' previously'} accent="emerald" />
            <StatCard label="95th percentile" value={seconds(m.p95Secs)} sub={seconds(prev.p95Secs) + ' previously'} accent="violet" />
          </div>
          <div className="flex flex-wrap gap-x-5 gap-y-1 text-xs text-slate-400">
            <span>{new Date(data.from).toLocaleString()} – {new Date(data.until).toLocaleString()}</span>
            <span>{m.jobsPerHour.toFixed(2)} jobs/hour</span><span>{formatBytes(m.bytesPerHour)}/hour</span>
            <span>{m.standardJobs} standard</span><span>{m.automationJobs} automation</span>
            <span>{m.scriptJobs} with scripts</span>
            <span>{m.grew} larger outputs</span><span>{m.cancelled} cancelled</span>
            {m.lastFinished && <span>Latest finish {new Date(m.lastFinished).toLocaleString()}</span>}
          </div>
          {data.groups.length === 0 ? <p className="py-6 text-center text-sm text-slate-400">No finished jobs match these filters.</p> :
          <div className="overflow-x-auto">
            <table className="w-full text-right text-xs tabular-nums">
              <caption className="sr-only">Finished job performance by group</caption>
              <thead className="text-slate-400"><tr>
                <th className="text-left">{dimensions[filters.groupBy as keyof typeof dimensions]}</th>
                {['Jobs','Automation','With scripts','Succeeded','Failed','Failure rate','Input','Mean','Median','P95','Longest'].map(t => <th className="p-2 whitespace-nowrap" key={t}>{t}</th>)}
              </tr></thead>
              <tbody>{data.groups.map(({id,name,metrics: g}) =>
                <tr key={id} className="border-t border-slate-800 hover:bg-slate-800/40">
                  <th scope="row" className="py-3 pr-3 text-left font-medium text-cyan-200 whitespace-nowrap" title={id}>{name}</th>
                  {[g.jobs, g.automationJobs, g.scriptJobs, g.succeeded, g.failed, g.failurePct == null ? '—' : g.failurePct.toFixed(1)+'%',
                    formatBytes(g.inputBytes),seconds(g.meanSecs),seconds(g.medianSecs),seconds(g.p95Secs),seconds(g.maxSecs)]
                    .map((value,i) => <td className="p-2 whitespace-nowrap" key={i}>{value}</td>)}
                </tr>)}</tbody>
            </table>
          </div>}
          <p className="text-xs text-slate-400">
            {data.truncated && (['day','hour','week','month'].includes(filters.groupBy) ? 'Showing the most recent groups. ' : 'Showing groups with the most jobs. ')}
            Totals include all matching jobs. Staged outputs count as successful attempts. Failure rates exclude cancellations. {scriptNote}
          </p>
        </>}
      </div>
    </Panel>
  );
}
