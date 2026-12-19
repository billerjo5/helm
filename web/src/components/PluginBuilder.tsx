import { useState } from 'react';
import { buildSource, type Action, type FilterRow, type PluginPlan } from '../lib/pluginBuilder';
import { Button, Input, Modal, Select } from './ui';

const actions: Record<Action, string> = {
  filter: 'Filter only', remux: 'Remux if container differs', handbrake: 'HandBrake preset',
  handbrakeCustom: 'Custom HandBrake', ffmpeg: 'Custom FFmpeg', allAudio: 'Convert every audio track',
  addAudio: 'Add missing audio track', oneAudio: 'Keep one preferred track',
};
const fields: Record<FilterRow['field'], string> = {
  codec: 'Codec list', resolution: 'Resolutions (720p, 1080p)', minGB: 'Minimum GB', maxGB: 'Maximum GB',
  createdDays: 'Created at least N days ago', modifiedDays: 'Modified at least N days ago',
};
const initial: PluginPlan = { medium: 'Video', filters: [], action: 'filter', container: 'mkv',
  encoder: '', preset: 'Fast 1080p30', subtitles: true, arguments: '', codec: 'aac', channels: 2, language: 'eng' };

export function PluginBuilder({ review }: { review: (script: string, summary: string) => void }) {
  const [open, setOpen] = useState(false);
  const [plan, setPlan] = useState(initial);
  const [error, setError] = useState('');
  const patch = (change: Partial<PluginPlan>) => { setError(''); setPlan({ ...plan, ...change }); };
  const edit = (i: number, change: Partial<FilterRow>) => patch({ filters: plan.filters.map((f, j) => j === i ? { ...f, ...change } : f) });
  const summary = [plan.medium, ...plan.filters.map(f => (f.exclude ? 'Exclude ' : '') + fields[f.field] + ' ' + f.value),
    actions[plan.action], plan.action !== 'filter' && plan.container].filter(Boolean).join(' · ');
  return <>
    <Button size="xs" variant="secondary" onClick={() => setOpen(true)}>Build plugin</Button>
    <Modal open={open} onClose={() => setOpen(false)} title="Build a local plugin" maxWidth="max-w-2xl">
      <div className="space-y-3 text-xs text-slate-300">
        <div className="flex items-end gap-3">
          <label>File type<Select value={plan.medium} onChange={e => patch({ medium: e.target.value as PluginPlan['medium'] })}>
            <option>Video</option><option>Audio</option></Select></label>
          <Button size="xs" variant="secondary" onClick={() => patch({filters: [...plan.filters, { field: 'codec', exclude: false, value: '' }]})}>Add filter</Button>
        </div>
        <p>Every filter must match. Separate list items with commas.</p>
        {plan.filters.map((f, i) => <div key={i} className="flex flex-wrap gap-2">
          <label>Field<Select value={f.field} onChange={e => edit(i, { field: e.target.value as FilterRow['field'] })}>
            {Object.entries(fields).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
          </Select></label>
          <label>Rule<Select value={String(f.exclude)} onChange={e => edit(i, {exclude: e.target.value === 'true'})}>
            <option value="false">Include</option><option value="true">Exclude</option></Select></label>
          <label className="flex-1">Value<Input value={f.value} onChange={e => edit(i, {value:e.target.value})} /></label>
          <Button size="xs" variant="ghost" onClick={() => patch({filters: plan.filters.filter((_, j) => j !== i)})}>Remove</Button>
        </div>)}
        <div className="flex flex-wrap gap-2">
          <label>Action<Select value={plan.action} onChange={e => patch({action:e.target.value as Action, arguments:''})}>
            {Object.entries(actions).map(([key, label]) => <option key={key} value={key}>{label}</option>)}
          </Select></label>
          {plan.action !== 'filter' && <label>Output extension<Input value={plan.container} onChange={e => patch({container:e.target.value})} /></label>}
        </div>
        {plan.action === 'handbrake' && <div className="flex flex-wrap items-end gap-2">
          <label>Preset<Select value={plan.preset} onChange={e => patch({preset:e.target.value})}>
            {['Fast 1080p30','Very Fast 720p30','HQ 1080p30 Surround','Fast 720p30'].map(p => <option key={p}>{p}</option>)}
          </Select></label>
          <label>Encoder override<Input value={plan.encoder} onChange={e => patch({encoder:e.target.value})} placeholder="Keep preset" /></label>
          <label><input type="checkbox" checked={plan.subtitles} onChange={e => patch({subtitles:e.target.checked})} /> Include subtitles</label>
        </div>}
        {['ffmpeg','handbrakeCustom'].includes(plan.action) && <label className="block">Encoder options, without file paths
          <Input value={plan.arguments} onChange={e => patch({arguments:e.target.value})} placeholder={plan.action === 'ffmpeg' ? '<io>-map 0 -c copy' : '-Z "Fast 1080p30"'} />
        </label>}
        {plan.action.endsWith('Audio') && <div className="flex flex-wrap gap-2">
          <label>Codec<Select value={plan.codec} onChange={e => patch({codec:e.target.value})}>
            {['aac','ac3','eac3','flac'].map(codec => <option key={codec}>{codec}</option>)}</Select></label>
          {plan.action !== 'allAudio' && <>
            <label>Language<Input value={plan.language} onChange={e => patch({language:e.target.value})} /></label>
            <label>Channels<Select value={plan.channels} onChange={e => patch({channels:Number(e.target.value)})}>
              {[1,2,6,8].map(n => <option key={n}>{n}</option>)}</Select></label>
            <p>Uses the highest channel count in the requested language, then untagged audio. Check any new language tag before approval.</p>
          </>}
        </div>}
        <p className="rounded bg-slate-900 p-3">{summary}</p>
        {error && <p role="alert" className="text-rose-300">{error}</p>}
        <Button size="xs" onClick={() => {
          try { review(buildSource(plan), summary); setOpen(false); }
          catch (e) { setError(String(e)); }
        }}>Review generated source</Button>
      </div>
    </Modal>
  </>;
}
