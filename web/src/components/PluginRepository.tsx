import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import { Button, Input, Select } from './ui';

export function PluginRepository() {
  const qc = useQueryClient();
  const { data, error } = useQuery({ queryKey: ['plugin-repository'], queryFn: helmApi.repository });
  const [revision, setRevision] = useState('');
  const [message, setMessage] = useState('');
  const update = useMutation({
    mutationFn: helmApi.updateRepository,
    onSuccess: async () => {
      setMessage('Catalog updated. Installed code is unchanged.');
      await Promise.all(['plugin-registry', 'plugin-repository'].map(key => qc.invalidateQueries({ queryKey: [key] })));
    },
    onError: e => setMessage(e.message),
  });
  async function load(file: File) {
    try {
      if (file.size > 4194304) throw new Error('Choose a JSON catalog up to 4 MiB.');
      const entries: unknown = JSON.parse(await file.text());
      if (!Array.isArray(entries)) throw new Error('Expected a JSON array of registry entries.');
      update.mutate({entries});
    } catch (e) { setMessage(String(e)); }
  }
  return <details className="rounded border border-slate-800 p-3 text-xs text-slate-300">
    <summary className="cursor-pointer text-cyan-300">Community catalog · {data?.pinned ? 'pinned' : 'tracking latest'}</summary>
    {error && <p role="alert">{error.message}</p>}
    {data && <fieldset disabled={update.isPending} className="mt-3 space-y-2">
      <p>Refresh or import a JSON catalog to inspect plugins before installation. Only run code you trust. A plugin has the server account’s permissions.</p>
      <p className="break-all font-mono">Current {data.current ?? 'built-in only'} · Latest {data.latest ?? 'built-in only'}</p>
      <div className="flex flex-wrap items-end gap-2">
        <label>Import revision<input className="block" type="file" accept=".json" onChange={e => {
          const file = e.target.files?.[0]; if (file) void load(file); e.target.value = '';
        }} /></label>
        {data.remote && <Button variant="secondary" size="xs" onClick={() => update.mutate({refresh:true})}>Refresh catalog</Button>}
        <Button variant="secondary" size="xs" onClick={() => {
          if (window.confirm('Clear all cached community revisions and pins? Installed plugins will remain.')) update.mutate({reset:true});
        }}>Reset catalog</Button>
      </div>
      {!data.remote && <p>Set HELM_PLUGIN_CATALOG_URL on the server to enable HTTPS refresh.</p>}
      {data.revisions.length === 1 && <p className="text-amber-300">One snapshot available. Import a second revision to compare.</p>}
      <div className="flex flex-wrap items-end gap-2">
        <label>Saved snapshots<Select value={revision} onChange={e => setRevision(e.target.value)}>
          <option value="">Choose revision</option>
          {data.revisions.map(r => <option key={r.revision} value={r.revision}>{r.revision.slice(0,12)} · {r.count} plugins</option>)}
        </Select></label>
        <label>SHA-256<Input value={revision} onChange={e => setRevision(e.target.value.trim())} /></label>
        <Button variant="secondary" size="xs" disabled={!revision} onClick={() => update.mutate({pin:revision})}>Pin</Button>
        <Button variant="secondary" size="xs" disabled={!data.pinned} onClick={() => update.mutate({pin:''})}>Track latest</Button>
      </div>
      {data.changes.length > 0 && <details><summary>Compare with latest ({data.changes.length})</summary>
        {data.changes.map(c => <p key={c.slug}>{c.slug} · {c.removed ? 'removed' : c.version}</p>)}</details>}
      {message && <p role="status">{message}</p>}
    </fieldset>}
  </details>;
}
