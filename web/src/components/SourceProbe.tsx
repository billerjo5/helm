import { useState } from 'react';
import { FileSearch } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { Library } from '../types/helm';
import { Button, Input, Modal, Select } from './ui';

type Result = Awaited<ReturnType<typeof helmApi.probeSource>>;

export function SourceProbe({ libraries, libraryId }: { libraries: Library[]; libraryId: string }) {
  const [open, setOpen] = useState(false);
  const [id, setId] = useState('');
  const [root, setRoot] = useState(0);
  const [path, setPath] = useState('');
  const [result, setResult] = useState<Result>();
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const library = libraries.find(l => l.id === id);
  const clear = () => { setResult(undefined); setError(''); };

  async function probe() {
    clear();
    setBusy(true);
    try {
      setResult(await helmApi.probeSource(id, root, path));
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Could not inspect this file');
    } finally {
      setBusy(false);
    }
  }

  return <>
    <Button size="xs" variant="secondary" disabled={!libraries.length || busy} onClick={() => {
      clear();
      setId(libraryId || libraries[0].id);
      setPath('');
      setRoot(0);
      setOpen(true);
    }}><FileSearch className="h-4 w-4" /> Probe file</Button>
    <Modal open={open} onClose={() => setOpen(false)} title="Inspect a source file" maxWidth="max-w-2xl">
      <p className="mb-4 text-xs text-slate-400">Read media details without adding a file to the index or queue. Library exclusions still apply.</p>
      <fieldset className="space-y-3 text-xs text-slate-300" disabled={busy}>
        <label className="block">Library
          <Select value={id} onChange={e => { clear(); setId(e.target.value); setRoot(0); setPath(''); }}>
            {libraries.map(l => <option key={l.id} value={l.id}>{l.name}</option>)}
          </Select>
        </label>
        <label className="block">Source folder
          <Select value={root} onChange={e => { clear(); setRoot(Number(e.target.value)); }}>
            {library?.sourcePaths.map((p, i) => <option key={i} value={i}>{p}</option>)}
          </Select>
        </label>
        <label className="block">Relative file path
          <Input placeholder="Season 1/Episode 1.mkv" value={path} onChange={e => { clear(); setPath(e.target.value); }} />
        </label>
        <Button variant="primary" size="sm" disabled={!library || !path.trim() || busy} onClick={probe}>
          {busy ? 'Reading media…' : 'Inspect'}
        </Button>
        {error && <p role="alert" className="text-rose-300">{error}</p>}
      </fieldset>
      {result && <div className="mt-4 space-y-3 text-xs text-slate-200">
        <p>{result.probe.container ?? 'Unknown container'} · {result.probe.rawJson.streams?.length ?? 0} streams · {result.probe.hdrFormat || result.probe.videoCodec || 'No identified video'} · {result.probe.audioCodecs.join(', ') || 'No identified audio'}</p>
        <details><summary className="cursor-pointer">FFprobe metadata</summary>
          <pre className="max-h-72 overflow-auto p-2">{JSON.stringify(result.probe.rawJson, null, 2)}</pre>
        </details>
        {result.mkvmerge ? <details><summary className="cursor-pointer">MKVToolNix tracks ({result.mkvmerge.length})</summary>
          <pre className="max-h-72 overflow-auto p-2">{JSON.stringify(result.mkvmerge, null, 2)}</pre>
        </details> : <p className="text-slate-400">MKVToolNix comparison unavailable for this file.</p>}
      </div>}
    </Modal>
  </>;
}
