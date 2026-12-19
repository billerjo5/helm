import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import type { HourlySlots, NodeRecord, WorkerLimits } from '../types/helm';
import { Button, Select } from './ui';
import { useToast } from './Toast';

export function DispatchControls() {
  const qc = useQueryClient();
  const status = useQuery({
    queryKey: ['dispatch-status'], queryFn: helmApi.settings, refetchInterval: 5000,
    select: settings => settings.dispatch_paused === true,
  });
  const toggle = useMutation({
    mutationFn: (paused: boolean) => helmApi.saveSettings({ dispatch_paused: paused }),
    onSuccess: () => qc.invalidateQueries({ queryKey: ['dispatch-status'] }),
  });
  const paused = status.data;
  return (
    <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-slate-800 bg-inset p-4">
      <div className="text-xs text-slate-400">
        <h2 className="mb-1 text-sm font-semibold text-slate-100">
          {status.isError ? 'Dispatch status unavailable' : paused === undefined ? 'Checking dispatch…' :
            paused ? 'New work paused across all nodes' : 'Worker dispatch enabled'}
        </h2>
        Running jobs finish. Resuming keeps individual node pauses and schedules.
        {toggle.error && <p role="alert" className="text-rose-400">{toggle.error.message}</p>}
      </div>
      <Button variant={paused ? 'emerald' : 'secondary'} disabled={paused === undefined || status.isError || toggle.isPending}
        onClick={() => toggle.mutate(!paused)}>
        {paused ? 'Resume dispatch' : 'Pause all workers'}
      </Button>
    </div>
  );
}

const classes = {
  transcodeCpu: 'CPU transcodes', transcodeGpu: 'GPU transcodes',
  healthCheck: 'CPU health checks', healthCheckGpu: 'GPU health checks',
};
const days = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
type Field = keyof typeof classes;

export function HourlyCapacity({ node, slot }: { node: NodeRecord; slot?: number }) {
  const limits = node.workerLimits;
  const qc = useQueryClient();
  const { notify } = useToast();
  const [field, setField] = useState<Field>('transcodeCpu');
  const [count, setCount] = useState('');
  const [allClasses, setAllClasses] = useState(false);
  const [draft, setDraft] = useState<HourlySlots[]>();
  const hours = draft ?? limits.hourlySlots;
  const save = useMutation({
    mutationFn: (workerLimits: Partial<WorkerLimits>) => helmApi.updateNode(node.id, { workerLimits }),
    onSuccess: async (_, patch) => {
      await qc.invalidateQueries({ queryKey: ['nodes'] });
      if (patch.hourlySlots) setDraft(undefined);
      notify('success', 'Worker schedule saved', node.name);
    },
    onError: error => notify('error', 'Could not save schedule', error.message),
  });
  function paint(start: number, length: number) {
    const next = Array.from({ length: 168 }, (_, index) => hours[index] ?? {});
    for (let i = start; i < start + length; i++) {
      const keys = allClasses ? Object.keys(classes) : [field];
      next[i] = { ...next[i], ...Object.fromEntries(keys.map(k => [k, count === '' ? null : Number(count)])) };
    }
    setDraft(next);
  }
  return (
    <div className="space-y-3 border-t border-slate-800 pt-3 text-xs text-slate-300">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span>{limits.scheduleDisabled ? 'Schedules bypassed · using base slots' : 'Schedule enabled · inactive hours block all classes'}</span>
        <Button size="xs" variant="secondary" disabled={save.isPending}
          onClick={() => save.mutate({ scheduleDisabled: !limits.scheduleDisabled })}>
          {limits.scheduleDisabled ? 'Enable schedule' : 'Bypass schedule'}
        </Button>
      </div>
      <details>
        <summary className="cursor-pointer text-cyan-300">Hourly worker counts{draft && ' · unsaved changes'}</summary>
        <fieldset disabled={save.isPending} className="mt-3 space-y-3">
          <p>Choose a count and click an hour or a day. A dash inherits the base count. Zero blocks that class.</p>
          <div className="flex flex-wrap items-end gap-2">
            <label>Worker class<Select value={field} onChange={e => setField(e.target.value as Field)}>
              {Object.entries(classes).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
            </Select></label>
            <label>Slots<Select value={count} onChange={e => setCount(e.target.value)}>
              <option value="">Base {allClasses ? 'per class' : '(' + limits[field] + ')'}</option>
              {Array.from({ length: 33 }, (_, i) => <option key={i} value={i}>{i}</option>)}
            </Select></label>
            <label><input type="checkbox" checked={allClasses} onChange={e => setAllClasses(e.target.checked)} /> Apply changes to all four classes</label>
            <Button size="xs" variant="secondary" onClick={() => paint(0, 168)}>Apply to week</Button>
          </div>
          <div className="overflow-x-auto">
            <div className="grid min-w-[720px] gap-1 font-mono" style={{ gridTemplateColumns: '3rem repeat(24, 1fr)' }}>
              <span />
              {Array.from({ length: 24 }, (_, i) => <span key={i} className="text-center text-slate-500">{i}</span>)}
              {days.map((day, d) => <div key={day} className="contents">
                <button type="button" title={`Apply to ${day}`} onClick={() => paint(d * 24, 24)}>{day}</button>
                {Array.from({ length: 24 }, (_, h) => {
                  const i = d * 24 + h;
                  const value = hours[i]?.[field];
                  return <button type="button" key={i} onClick={() => paint(i, 1)}
                    aria-label={`${day} ${h}:00, ${value ?? 'base'} slots`}
                    className={`rounded py-1 hover:ring-1 hover:ring-cyan-300 ${i === slot ? 'ring-1 ring-white' : ''} ${value == null ? 'bg-slate-800' : value ? 'bg-cyan-900' : 'bg-amber-950'}`}>
                    {value ?? '–'}
                  </button>;
                })}
              </div>)}
            </div>
          </div>
          <div className="flex gap-2">
            <Button size="xs" disabled={!draft} onClick={() => save.mutate({ hourlySlots: draft })}>Save counts</Button>
            <Button size="xs" variant="secondary" disabled={!draft} onClick={() => setDraft(undefined)}>Discard</Button>
          </div>
        </fieldset>
      </details>
    </div>
  );
}
