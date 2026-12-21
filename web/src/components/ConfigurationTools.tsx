import { useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Copy, History } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { Library } from '../types/helm';
import { Button, Input, Modal, Select, Textarea } from './ui';
import { useToast } from './Toast';

const settings = {
  filters: 'File filters', scanner: 'Scanning and intake', processing: 'Profile and Flow',
  health: 'Health checks', staging: 'Staging and quarantine', queue: 'Queue and routing',
  schedule: 'Weekly schedule', variables: 'Variables',
};
const labels = { clone: 'Clone library', copy: 'Copy settings', recover: 'Recover deleted configurations' };
type Mode = keyof typeof labels;
type Props = { library?: Library; libraries: Library[] };
type Preview = Awaited<ReturnType<typeof helmApi.copyLibrarySettings>>;

export function ConfigurationTools(props: Props) {
  const [mode, setMode] = useState<Mode>();
  return (
    <div className="flex flex-wrap gap-1">
      {props.library && <>
        <Button size="xs" variant="secondary" onClick={() => setMode('clone')}><Copy className="h-3 w-3" /> Clone</Button>
        <Button size="xs" variant="secondary" disabled={props.libraries.length < 2} onClick={() => setMode('copy')}>Copy settings</Button>
      </>}
      <Button size="xs" variant="ghost" onClick={() => setMode('recover')}><History className="h-3 w-3" /> Recover deleted</Button>
      {mode && <ConfigDialog {...props} mode={mode} close={() => setMode(undefined)} />}
    </div>
  );
}

function ConfigDialog({ mode, library, libraries, close }: Props & { mode: Mode; close: () => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();
  const [name, setName] = useState(mode === 'clone' ? `${library?.name} copy` : '');
  const [sources, setSources] = useState('');
  const [cache, setCache] = useState(library?.cacheDir ?? '');
  const [output, setOutput] = useState('');
  const [quarantine, setQuarantine] = useState('');
  const [groups, setGroups] = useState<string[]>([]);
  const [targets, setTargets] = useState<string[]>([]);
  const [preview, setPreview] = useState<Preview>();
  const [recordId, setRecordId] = useState('');
  const [revisionId, setRevisionId] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const deleted = useQuery({
    queryKey: ['deleted-configurations'], queryFn: helmApi.deletedConfigurations, enabled: mode === 'recover',
  });
  const record = deleted.data?.find(r => r.id === recordId);
  const revisions = useQuery({
    queryKey: ['deleted-history', record?.entityType, record?.entityId],
    queryFn: () => record!.entityType === 'flow'
      ? helmApi.listFlowRevisions(record!.entityId) : helmApi.listLibraryRevisions(record!.entityId),
    enabled: Boolean(record),
  });
  const selected = revisions.data?.find(r => r.id === revisionId);
  const sourcePaths = sources.split('\n').map(s => s.trim()).filter(Boolean);
  const disabled = mode === 'copy'
    ? !targets.length || !groups.length || (preview && !preview.changes.some(c => c.fields.length))
    : !name.trim() || (mode === 'recover' ? !selected : !sourcePaths.length || !cache.trim() ||
        (library?.autoQuarantineCorrupted && !quarantine.trim()));

  async function submit() {
    setBusy(true);
    setError('');
    try {
      if (mode === 'clone') {
        await helmApi.cloneLibrary(library!.id, {
          name, sourcePaths, cacheDir: cache.trim(), outputDir: output.trim() || null, quarantineDir: quarantine.trim() || null,
        });
        notify('success', 'Library created and paused', name);
      } else if (mode === 'copy') {
        const result = await helmApi.copyLibrarySettings(library!.id, targets, groups, preview?.previewToken);
        if (result.previewToken) {
          setPreview(result);
          return;
        }
        notify('success', `Updated ${result.updated} libraries`);
      } else if (selected) {
        await helmApi.recoverConfiguration(selected, name);
        notify('success', selected.entityType === 'library' ? 'Library recovered and paused' : 'Flow recovered', name);
      }
      for (const key of ['libraries', 'library-revisions', 'dashboard', 'flows']) qc.invalidateQueries({ queryKey: [key] });
      close();
    } catch (e) {
      setPreview(undefined);
      setError(e instanceof Error ? e.message : 'Could not save changes');
    } finally {
      setBusy(false);
    }
  }

  function checkbox(id: string, label: string, values: string[], update: (items: string[]) => void) {
    return <label key={id} className="flex items-center gap-2 py-1">
      <input type="checkbox" checked={values.includes(id)} onChange={e => {
        setPreview(undefined);
        update(e.target.checked ? [...values, id] : values.filter(v => v !== id));
      }} />{label}
    </label>;
  }

  return (
    <Modal open onClose={() => { if (!busy) close(); }} title={labels[mode]} maxWidth="max-w-xl">
      <fieldset disabled={busy} className="space-y-3 min-w-0 text-xs text-slate-300">
        {mode !== 'recover' && <p>Using the saved settings for <strong>{library?.name}</strong>. Unsaved edits are excluded.</p>}
        {mode === 'recover' && <>
          <p>Restore a separate copy with a new ID. Media, job history and other configurations stay unchanged.</p>
          {deleted.isLoading && <p>Loading history…</p>}
          {deleted.data?.length === 0 && <p>No deleted configurations are available.</p>}
          <label className="block">Deleted library or Flow
            <Select value={recordId} onChange={e => {
              const row = deleted.data?.find(r => r.id === e.target.value);
              setRecordId(row?.id ?? '');
              setRevisionId(row?.id ?? '');
              setName(row?.entityName ?? '');
            }}>
              <option value="">Choose a configuration</option>
              {deleted.data?.map(r => <option key={r.id} value={r.id}>{r.entityType} · {r.entityName} · {new Date(r.createdAt).toLocaleString()}</option>)}
            </Select>
          </label>
          {record && <label className="block">Revision
            <Select value={revisionId} onChange={e => setRevisionId(e.target.value)}>
              {revisions.data?.map(r => <option key={r.id} value={r.id}>#{r.revision} · {r.summary}</option>)}
            </Select>
          </label>}
        </>}
        {mode !== 'copy' && <label className="block">New name<Input value={name} onChange={e => setName(e.target.value)} /></label>}
        {mode === 'clone' && <>
          <label className="block">Source folders, one per line<Textarea rows={2} value={sources} onChange={e => setSources(e.target.value)} /></label>
          <label className="block">Cache folder<Input value={cache} onChange={e => setCache(e.target.value)} /></label>
          <label className="block">Output folder<Input placeholder="Blank for in-place processing" value={output} onChange={e => setOutput(e.target.value)} /></label>
          <label className="block">Quarantine folder {library?.autoQuarantineCorrupted ? '(required)' : '(optional)'}<Input value={quarantine} onChange={e => setQuarantine(e.target.value)} /></label>
        </>}
        {(mode === 'clone' || record?.entityType === 'library') && <p className="text-amber-300">The library starts paused. Check its folders and processing rules before resuming.</p>}
        {mode === 'copy' && <>
          <p>Destinations keep their names, paths and paused state.</p>
          <div className="grid sm:grid-cols-2 gap-4">
            <div><strong>Settings</strong>{Object.entries(settings).map(([id, label]) => checkbox(id, label, groups, setGroups))}</div>
            <div><strong>Destinations</strong>{libraries.filter(l => l.id !== library?.id).map(l => checkbox(l.id, l.name, targets, setTargets))}</div>
          </div>
          {preview?.changes.map(c => <div key={c.id} className="rounded-lg bg-slate-900 p-3">
            <strong>{c.name}</strong>
            {!c.fields.length && <p>No changes</p>}
            {c.fields.map(f => <div key={f.field} className="mt-2 break-all">
              <span>{f.field}</span>
              <div className="text-rose-300">− {JSON.stringify(f.before)}</div>
              <div className="text-emerald-300">+ {JSON.stringify(f.after)}</div>
            </div>)}
          </div>)}
        </>}
        {(error || deleted.error || revisions.error) && <p role="alert" className="text-rose-300">{error || deleted.error?.message || revisions.error?.message}</p>}
        <div className="flex justify-end gap-2">
          <Button size="sm" variant="ghost" onClick={close}>Cancel</Button>
          <Button size="sm" variant="primary" disabled={Boolean(disabled) || busy} onClick={submit}>
            {busy ? 'Working…' : mode === 'copy' ? (preview ? 'Apply changes' : 'Preview changes') : mode === 'clone' ? 'Create copy' : 'Recover'}
          </Button>
        </div>
      </fieldset>
    </Modal>
  );
}
