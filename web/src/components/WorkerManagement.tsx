import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import type { Library, NodeRecord, NodeMetrics, WorkerLimits } from '../types/helm';
import { formatBytes, formatUptime } from '../lib/format';
import { useToast } from './Toast';
import { Button, Input, Select } from './ui';

const columns = ['Path', 'Started', 'Elapsed', 'Step', 'Step time', 'Speed', 'Source', 'Input', 'Written', 'Projected', 'Size ratio', 'Reason', 'Acknowledged'] as const;
function initialColumns(): string[] {
  try {
    const saved: unknown = JSON.parse(localStorage.getItem('helm.worker-columns') || 'null');
    if (Array.isArray(saved)) return columns.filter(name => saved.includes(name));
  } catch { /* Storage may be disabled. */ }
  return ['Elapsed', 'Step', 'Speed', 'Written', 'Projected', 'Reason', 'Acknowledged'];
}

export function LiveWorkers() {
  const [visible, setVisible] = useState(initialColumns);
  const qc = useQueryClient();
  const { notify } = useToast();
  const live = useQuery({ queryKey: ['active-workers'], queryFn: helmApi.activeWorkers, refetchInterval: 3000 });
  const retire = useMutation({
    mutationFn: helmApi.retireWorker,
    onSuccess: () => {
      notify('success', 'Base slot reduced. Current work will finish.');
      for (const key of ['active-workers', 'nodes']) void qc.invalidateQueries({queryKey: [key]});
    },
    onError: e => notify('error', 'Cannot retire slot', e.message),
  });
  const cancel = useMutation({
    mutationFn: helmApi.cancelJob,
    onSuccess: r => notify(r.cancelled ? 'success' : 'info', r.cancelled ? 'Cancellation requested' : 'Worker already finished'),
    onError: e => notify('error', 'Could not cancel work', e.message),
    onSettled: () => qc.invalidateQueries({ queryKey: ['active-workers'] }),
  });
  const enabled = columns.filter(name => visible.includes(name));
  return <details className="space-y-3 rounded-xl border border-slate-800 bg-inset p-4 text-xs text-slate-300">
    <summary className="cursor-pointer text-sm font-semibold">Live worker assignments · {live.data?.length ?? '…'}</summary>
    <div className="flex flex-wrap gap-3">
      {columns.map(name => <label key={name}>
        <input type="checkbox" checked={visible.includes(name)} onChange={e => {
          const next = e.target.checked ? [...visible, name] : visible.filter(v => v !== name);
          setVisible(next);
          try { localStorage.setItem('helm.worker-columns', JSON.stringify(next)); } catch { /* Session only. */ }
        }} /> {name}
      </label>)}
    </div>
    {live.isError && <p role="alert">{live.error.message}</p>}
    <div className="overflow-x-auto">
      <table className="w-full whitespace-nowrap text-left">
        <thead><tr>{['Node', 'File', ...enabled, 'Action'].map(name => <th className="px-2 py-1" key={name}>{name}</th>)}</tr></thead>
        <tbody>{live.data?.map(row => {
          const { job } = row;
          const ratio = (input: number | null) => input && row.writtenBytes != null
            ? (100 * row.writtenBytes / input).toFixed(1) + '%' : '—';
          const values = {
            Path: row.sourcePath, Started: new Date(job.startedAt).toLocaleString(), Elapsed: formatUptime(row.elapsedSecs),
            Step: row.step || job.currentStep, 'Step time': formatUptime(row.stepSecs), Speed: job.speed ? job.speed.toFixed(2) + '×' : '—',
            Source: formatBytes(row.originalBytes), Input: formatBytes(job.inputSizeBytes), Written: formatBytes(row.writtenBytes),
            Projected: formatBytes(row.estimatedBytes), 'Size ratio': ratio(job.inputSizeBytes) + ' of input · ' + ratio(row.originalBytes) + ' of original',
            Reason: row.reason, Acknowledged: row.acknowledged ? 'Yes' : 'Waiting',
          };
          return <tr className="border-t border-slate-800" key={job.id}>
            <td className="px-2">{job.nodeId} · {job.workerSlot}</td><td className="px-2">{job.fileName}</td>
            {enabled.map(name => <td className="px-2 py-2" key={name}>{values[name] ?? '—'}</td>)}
            <td>
              <Button size="xs" variant="secondary" disabled={row.finalizing || row.retiring || retire.isPending} onClick={() => {
                if (window.confirm('Reduce this class’s base count by one and let running work finish? Increase the count later to restore it.')) retire.mutate(job.id);
              }}>{row.retiring ? 'Retiring' : 'Retire'}</Button>
              <Button size="xs" variant="danger" disabled={row.finalizing || cancel.isPending} onClick={() => {
              if (window.confirm('Cancel ' + job.fileName + '?')) cancel.mutate(job.id);
            }}>Cancel</Button></td>
          </tr>;
        })}</tbody>
      </table>
    </div>
    {live.data?.length === 0 && <p>No active assignments</p>}
  </details>;
}

export function DispatchPolicy() {
  const settings = useQuery({ queryKey: ['dispatch-policy'], queryFn: helmApi.settings });
  const save = useMutation({
    mutationFn: helmApi.saveSettings,
    onSuccess: () => settings.refetch(),
  });
  const data = settings.data;
  if (!data) return null;
  return <details className="rounded-xl border border-slate-800 bg-inset p-4 text-xs text-slate-300">
    <summary className="cursor-pointer text-sm font-semibold">Dispatch and process policy</summary>
    <form className="mt-3 flex flex-wrap items-end gap-4" key={settings.dataUpdatedAt} onSubmit={e => {
      e.preventDefault();
      const fields = new FormData(e.currentTarget);
      const seconds = Number(fields.get('seconds'));
      if (seconds > 0 && seconds < 60) return;
      save.mutate({ worker_stall_secs: seconds, use_node_priority: fields.has('priority'), media_priority: Number(fields.get('process')) });
    }}>
      <label><input name="priority" type="checkbox" defaultChecked={data.use_node_priority !== false} /> Use node priorities</label>
      <label>New media processes
        <Select name="process" defaultValue={Number(data.media_priority ?? 0)}>
          <option value={0}>Normal</option><option value={1}>Below normal</option><option value={2}>Low</option>
        </Select>
      </label>
      <label>Cancel after unchanged progress (seconds)
        <Input type="number" name="seconds" min={0} max={86400} required defaultValue={Number(data.worker_stall_secs ?? 0)}
          onChange={e => e.target.setCustomValidity(Number(e.target.value) > 0 && Number(e.target.value) < 60 ? 'Use zero or at least 60 seconds' : '')} />
      </label>
      <Button size="xs" disabled={save.isPending}>Save policy</Button>
    </form>
    <p className="mt-2 text-slate-400">Zero disables automatic cancellation. Use a generous timeout for long steps with infrequent progress reports.</p>
    {save.isError && <p className="text-rose-300" role="alert">{save.error.message}</p>}
    {save.isSuccess && <p className="text-emerald-300">Policy saved</p>}
  </details>;
}

export function NodeSession({ node, metrics, libraries }: { node: NodeRecord; metrics: NodeMetrics; libraries: Library[] }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const sessions = useQuery({
    queryKey: ['node-sessions'], queryFn: helmApi.nodeSessions, refetchInterval: 5000, enabled: !node.isEmbedded,
  });
  const session = sessions.data?.[node.id];
  const stop = useMutation({
    mutationFn: (action: 'disconnect' | 'restart') => helmApi.nodeLifecycle(node.id, action),
    onSuccess: (_, action) => {
      notify('success', action === 'restart' ? 'Restart requested' : 'Disconnect requested');
      void qc.invalidateQueries({ queryKey: ['node-sessions'] });
    },
    onError: e => notify('error', 'Agent control failed', e.message),
  });
  const save = useMutation({
    mutationFn: (workerLimits: Partial<WorkerLimits>) => helmApi.updateNode(node.id, { workerLimits }),
    onSuccess: () => {
      notify('success', 'Worker policy saved', node.name);
      void qc.invalidateQueries({ queryKey: ['nodes'] });
    },
    onError: e => notify('error', 'Worker policy failed', e.message),
  });
  const lim = node.workerLimits;
  if (node.status !== 'online') return <p className="break-all text-xs text-slate-400">
    Start <code>helm node --server {window.location.origin} --data-dir &lt;saved node directory&gt;</code> on the host with its original storage and cache options.
  </p>;
  return <div className="space-y-2 text-xs text-slate-300">
    <div className="flex flex-wrap items-center gap-3">
      {session && <span>Session {session.sessionId} · {session.address || 'address unavailable'} · {formatUptime(session.connectedSecs)}</span>}
      <span>Process uptime {formatUptime(metrics.processUptimeSecs)} · {formatBytes(metrics.processMemoryBytes)} RAM · {formatBytes(metrics.peakProcessMemoryBytes)} peak</span>
      {session?.supportsControl && (['restart', 'disconnect'] as const).map(action =>
        <Button key={action} variant="secondary" size="xs" disabled={session.stopping || stop.isPending || metrics.activeWorkers > 0} onClick={() => {
          const question = action === 'restart' ? 'Restart the idle agent?' : 'Stop this agent? You will need to start it again on the host.';
          if (window.confirm(question)) stop.mutate(action);
        }}>{action === 'restart' ? 'Restart agent' : 'Disconnect'}</Button>)}
    </div>
    <details>
      <summary className="cursor-pointer text-cyan-300">Worker policy · Sleep inhibitor {metrics.inhibitor || 'unavailable'}</summary>
      <form key={JSON.stringify([lim.gpuAcceptsCpu, lim.awakeWorking, lim.awakeConnected, lim.awakeGraceSecs])}
        className="mt-2 flex flex-wrap items-end gap-4" onSubmit={e => {
          e.preventDefault();
          const fields = new FormData(e.currentTarget);
          save.mutate({
            gpuAcceptsCpu: fields.has('lend'), awakeWorking: fields.has('active'),
            awakeConnected: fields.has('connected'), awakeGraceSecs: Number(fields.get('grace')),
          });
        }}>
        <label><input type="checkbox" name="lend" defaultChecked={lim.gpuAcceptsCpu} /> Lend idle GPU slots to CPU transcodes</label>
        <label><input type="checkbox" name="active" defaultChecked={lim.awakeWorking} /> Stay awake while working</label>
        <label><input type="checkbox" name="connected" defaultChecked={lim.awakeConnected} /> Stay awake while connected</label>
        <label>Grace after work (seconds)<Input name="grace" type="number" required min={0} max={86400} defaultValue={lim.awakeGraceSecs} /></label>
        <Button size="xs" disabled={save.isPending}>Save policy</Button>
      </form>
      <form key={JSON.stringify(lim.excludedLibraryIds)} className="mt-3 space-y-2" onSubmit={e => {
        e.preventDefault();
        const data = new FormData(e.currentTarget);
        const unknown = lim.excludedLibraryIds.filter(id => !libraries.some(l => l.id === id));
        save.mutate({ excludedLibraryIds: [...unknown, ...data.getAll('exclude').map(String)] });
      }}>
        <fieldset className="flex flex-wrap gap-3">
          <legend className="mb-1">Excluded libraries · these take precedence over allowed libraries</legend>
          {libraries.map(l => <label key={l.id}>
            <input type="checkbox" name="exclude" value={l.id} defaultChecked={lim.excludedLibraryIds.includes(l.id)} /> {l.name}
          </label>)}
        </fieldset>
        <Button size="xs" disabled={save.isPending || !libraries.length}>Save exclusions</Button>
      </form>
    </details>
  </div>;
}
