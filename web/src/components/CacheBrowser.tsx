import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { HardDrive } from 'lucide-react';
import { helmApi } from '../api/helm';
import { formatBytes } from '../lib/format';
import { Button, Modal } from './ui';

export function CacheBrowser() {
  const [open, setOpen] = useState(false);
  const [limit, setLimit] = useState<string>();
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState('');
  const [chosen, setChosen] = useState<string[]>([]);
  const qc = useQueryClient();
  const { data = [], isFetching, error, refetch } = useQuery({
    queryKey: ['cache-entries'], queryFn: helmApi.cacheEntries, enabled: open, refetchOnWindowFocus: false,
  });
  const settings = useQuery({ queryKey: ['system-settings'], queryFn: helmApi.settings, enabled: open });
  const eligible = data.flatMap(row => row.token ? [row.token] : []);
  const selected = data.filter(row => row.token && chosen.includes(row.token));
  const bytes = selected.reduce((sum, row) => sum + row.bytes, 0);
  const run = async (save?: boolean | number) => {
    if (save === undefined && !window.confirm(`Permanently remove ${selected.length} cache files (${formatBytes(bytes)})?`)) return;
    setPending(true);
    setMessage('');
    try {
      if (save !== undefined) {
        const patch = typeof save === 'number' ? {max_pending_outputs: save} : {keep_failed_outputs: save};
        qc.setQueryData(['system-settings'], await helmApi.saveSettings(patch));
        if (typeof save === 'number') {
          setLimit(undefined);
          setMessage('Updated the limit for all caches.');
          void qc.invalidateQueries({queryKey:['staging-capacity']});
        }
      } else {
        const result = await helmApi.cleanCache(selected.map(row => row.token!));
        setMessage([`Removed ${result.removed} entries.`, ...result.results.filter(r => !r.ok).map(r => r.path + ' · ' + r.error)].join(' '));
        setChosen([]);
        void refetch();
        void qc.invalidateQueries({queryKey:['staging-capacity']});
      }
    } catch (err) {
      setMessage(err instanceof Error ? err.message : 'Operation failed. Refresh the list and try again.');
      void refetch();
    } finally { setPending(false); }
  };
  return <>
    <Button size="sm" variant="secondary" onClick={() => { setOpen(true); setMessage(''); setChosen([]); }}>
      <HardDrive className="h-4 w-4" /> Browse caches
    </Button>
    <Modal open={open} title="Library caches" onClose={() => !pending && setOpen(false)} maxWidth="max-w-4xl">
      <div className="space-y-4 text-xs text-slate-300">
        <div className="space-y-2">
          <label className="flex items-center gap-2">Maximum pending outputs across all caches
            <input className="w-24 rounded bg-inset px-2 py-1" type="number" min={0} max={1000000}
              value={limit ?? String(settings.data?.max_pending_outputs ?? 0)} onChange={e => setLimit(e.target.value)} />
            <Button variant="secondary" size="xs" disabled={!settings.data || pending || !limit || !Number.isInteger(Number(limit)) || Number(limit) < 0 || Number(limit) > 1000000}
              onClick={() => run(Number(limit))}>Save limit</Button>
          </label>
          <p>Counts staged outputs and running transcodes. Zero disables the global limit. Health checks continue.</p>
        </div>
        <label className="flex items-center gap-2">
          <input type="checkbox" checked={settings.data?.keep_failed_outputs === true}
            disabled={pending || !settings.data} onChange={e => run(e.target.checked)} />
          Keep failed encoder outputs for diagnostics across all libraries
        </label>
        <p>Only unclaimed Helm files at least 24 hours old are eligible. Each shared directory appears once.</p>
        <div className="flex flex-wrap items-center gap-2">
          <Button size="xs" variant="secondary" disabled={pending || isFetching} onClick={() => { setChosen([]); void refetch(); }}>Refresh</Button>
          <Button size="xs" variant="secondary" disabled={!eligible.length || pending}
            onClick={() => setChosen(eligible.slice(0,1000))}>Select eligible ({Math.min(1000,eligible.length)})</Button>
          <Button size="xs" variant="ghost" disabled={pending} onClick={() => setChosen([])}>Clear</Button>
          <Button size="xs" variant="danger" disabled={pending || isFetching || !selected.length || !!error}
            onClick={() => run()}>Remove {selected.length} · {formatBytes(bytes)}</Button>
        </div>
        {message && <p role="status" className="break-all">{message}</p>}
        {error && <p role="alert">{error.message}</p>}
        {isFetching ? <p>Inspecting caches…</p> : !data.length && !error && <p>No entries found.</p>}
        <div className="max-h-96 divide-y divide-slate-800 overflow-auto">
          {data.map(row => <label key={row.path} className="flex items-center gap-3 py-3">
            <input type="checkbox" disabled={pending || !row.token || (chosen.length >= 1000 && !chosen.includes(row.token))}
              checked={!!row.token && chosen.includes(row.token)}
              onChange={e => setChosen(e.target.checked ? [...chosen,row.token!] : chosen.filter(t => t !== row.token))} />
            <span className="flex-1 break-all">{row.path}<br/><span className="text-slate-400">{row.libraries.join(', ')} · {new Date(row.modifiedAt).toLocaleString()}</span></span>
            <span className="text-right">{formatBytes(row.bytes)}<br/>{row.protected ?? 'Unclaimed'}</span>
          </label>)}
        </div>
      </div>
    </Modal>
  </>;
}
