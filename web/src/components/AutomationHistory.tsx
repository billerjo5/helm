import { useState } from 'react';
import { useInfiniteQuery, useQuery, useQueryClient } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import type { AutomationRecord, AutomationRunRecord } from '../types/helm';
import { useToast } from './Toast';
import { Badge, Button, EmptyState, Input, Modal, Select } from './ui';

function RunItems({ run }: { run: AutomationRunRecord }) {
  const [search, setSearch] = useState('');
  const [sort, setSort] = useState<'file' | 'library' | 'node' | 'status' | 'elapsedMs' | 'seq'>('seq');
  const [desc, setDesc] = useState(false);
  const [report, setReport] = useState('');
  const items = useInfiniteQuery({
    queryKey: ['automation-items', run.id],
    initialPageParam: -1,
    queryFn: ({ pageParam }) => helmApi.automationItems(run.id, pageParam),
    getNextPageParam: page => page.length === 500 ? page[page.length - 1].seq : undefined,
    refetchInterval: run.status === 'running' ? 5000 : false,
  });
  const log = useQuery({
    queryKey: ['job-log', report], queryFn: () => helmApi.getJobLog(report), enabled: !!report,
  });
  const matched = (items.data?.pages.flat() ?? []).filter(item =>
    [item.library, item.file, item.node, item.status].some(v => v?.toLowerCase().includes(search.toLowerCase())),
  );
  matched.sort((a,b) => {
    const left = a[sort] ?? '';
    const right = b[sort] ?? '';
    const cmp = typeof left === 'number' && typeof right === 'number'
      ? left - right : String(left).localeCompare(String(right), undefined, { numeric: true });
    return desc ? -cmp : cmp;
  });
  const columns = ['library', 'file', 'node', 'status', 'elapsedMs'] as const;
  return (
    <div className="space-y-3 text-xs">
      <Input placeholder="Filter loaded rows by library, name, node or status" value={search}
        onChange={e => setSearch(e.target.value)} aria-label="Filter loaded jobs" />
      {items.isError && <p role="alert">{items.error.message}</p>}
      {items.isLoading && <p>Loading jobs…</p>}
      <div className="overflow-x-auto">
        <table className="w-full text-left">
          <thead><tr>{columns.map(key => <th key={key} className="p-2">
            <button onClick={() => { setSort(key); setDesc(sort === key && !desc); }} className="capitalize">
              {key === 'elapsedMs' ? 'Elapsed' : key} {sort === key && (desc ? '↓' : '↑')}
            </button>
          </th>)}<th>Report</th></tr></thead>
          <tbody>{matched.map(row => <tr key={row.id} className="border-t border-slate-800">
            {columns.map(key => <td key={key} className="p-2 break-all" title={row.error ?? undefined}>
              {key === 'elapsedMs' && row.elapsedMs != null ? (row.elapsedMs / 1000).toFixed(1) + 's' : row[key] ?? '—'}
              {key === 'status' && row.error && <p className="text-rose-300">{row.error}</p>}
            </td>)}
            <td>{row.jobId && <Button size="xs" variant="secondary" onClick={() => setReport(row.jobId!)}>Log</Button>}</td>
          </tr>)}</tbody>
        </table>
      </div>
      <p>{matched.length} matching jobs in loaded pages</p>
      {items.hasNextPage && <Button disabled={items.isFetchingNextPage} size="xs" onClick={() => void items.fetchNextPage()}>Load more jobs</Button>}
      {report && <div>
        <Button variant="ghost" size="xs" onClick={() => setReport('')}>Hide job log</Button>
        <pre className="max-h-64 overflow-auto rounded bg-inset p-3 whitespace-pre-wrap">{log.error?.message ?? log.data?.log ?? 'Loading report…'}</pre>
      </div>}
    </div>
  );
}

export function AutomationHistory({ rules, runs }: { rules: AutomationRecord[]; runs: AutomationRunRecord[] }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [search, setSearch] = useState('');
  const [filter, setFilter] = useState('');
  const [selected, setSelected] = useState<AutomationRunRecord>();
  const [deleting, setDeleting] = useState(false);
  const name = (run: AutomationRunRecord) => rules.find(r => r.id === run.automationId)?.name ?? run.automationId;
  const visible = runs.filter(r => (!filter || r.status === filter) &&
    [r.message, name(r), r.triggerSource, r.id].some(value => value.toLowerCase().includes(search.toLowerCase())));
  const removable = visible.filter(r => r.finishedAt && r.status !== 'running').map(r => r.id);
  async function clear(ids?: string[]) {
    const scope = ids ? `${ids.length} selected finished runs` : 'all finished runs for every automation, including older runs outside this list';
    if (!window.confirm(`Remove ${scope}? Job reports and files will be kept.`)) return;
    setDeleting(true);
    try {
      const result = await helmApi.clearAutomationHistory(ids ? { runIds: ids } : { allFinished: true });
      await qc.invalidateQueries({ queryKey: ['automation-runs'] });
      notify('success', `Removed ${result.deleted} finished runs`);
    } catch (error) { notify('error', 'Unable to clear run history', String(error)); }
    finally { setDeleting(false); }
  }
  return (
    <div className="space-y-3 text-xs">
      <div className="flex flex-wrap gap-2 items-center">
        <div className="grow"><Input aria-label="Filter recent runs" value={search} onChange={e => setSearch(e.target.value)} placeholder="Filter recent runs by name, trigger, ID or message" /></div>
        <div><Select aria-label="Run status" value={filter} onChange={e => setFilter(e.target.value)}>
          <option value="">All statuses</option>
          {['running','ok','error','skipped_overlap'].map(status => <option key={status}>{status}</option>)}
        </Select></div>
        <Button variant="secondary" size="xs" disabled={deleting || !removable.length} onClick={() => clear(removable)}>Remove shown ({removable.length})</Button>
        <Button variant="ghost" size="xs" disabled={deleting} onClick={() => clear()}>Clear all finished runs</Button>
      </div>
      {!visible.length ? <EmptyState icon={null} title="No matching runs" /> :
        <div className="overflow-x-auto"><table className="w-full text-left">
          <thead><tr>{['Automation','Trigger','Status','Files','Started','Summary','Actions'].map(label => <th key={label} className="p-2">{label}</th>)}</tr></thead>
          <tbody>{visible.map(r => <tr key={r.id} className="border-t border-slate-800">
            <td className="p-2">{name(r)}</td><td className="p-2">{r.triggerSource}</td>
            <td className="p-2"><Badge variant={r.status === 'error' ? 'rose' : r.status === 'ok' ? 'emerald' : 'cyan'}>{r.status}</Badge></td>
            <td className="p-2">{r.totalFiles ? <Button variant="secondary" size="xs" onClick={() => setSelected(r)}>
              {r.completedFiles} ok · {r.skippedFiles} skipped · {r.failedFiles} failed / {r.totalFiles}
            </Button> : '—'}</td>
            <td className="p-2">{new Date(r.startedAt).toLocaleString()}</td>
            <td className="p-2 break-words max-w-sm">{r.message}</td>
            <td>{r.finishedAt && <Button variant="ghost" size="xs" disabled={deleting} onClick={() => clear([r.id])}>Remove</Button>}</td>
          </tr>)}</tbody>
        </table></div>}
      <Modal open={!!selected} onClose={() => setSelected(undefined)} title={selected ? name(selected) + ' · jobs' : 'Jobs'} maxWidth="max-w-5xl">
        {selected && <RunItems key={selected.id} run={runs.find(r => r.id === selected.id) ?? selected} />}
      </Modal>
    </div>
  );
}
