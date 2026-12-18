import { suggestMediaName } from '../lib/mediaNames';
import { useState } from 'react';
import { Download, FolderInput } from 'lucide-react';
import { useQueryClient } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import type { MediaFile } from '../types/helm';
import { Button, Input } from './ui';
import { useToast } from './Toast';

export function FileLocation({ file, onMoved }: {file: MediaFile; onMoved: (updated: MediaFile) => void}) {
  const [editing, setEditing] = useState(false);
  const [target, setTarget] = useState(file.relativePath);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const qc = useQueryClient();
  const { notify } = useToast();
  if (file.quarantinedPath || file.intake || file.status === 'processing') return null;
  const videoName = suggestMediaName(file, false, false);
  const fullName = suggestMediaName(file, true, true);
  const move = async () => {
    if (!window.confirm(`Move this source file?\n\n${file.relativePath}\n→ ${target}\n\nCompanion files will stay in their current location.`)) return;
    setBusy(true);
    setError('');
    try {
      const updated = await helmApi.moveFile(file, target);
      qc.setQueryData(['files','inspect',file.id], updated);
      onMoved(updated);
      void qc.invalidateQueries({queryKey:['files']});
      void qc.invalidateQueries({queryKey:['analytics']});
      setEditing(false);
      notify('success','Moved file',updated.relativePath);
    } catch (e) {
      setError(e instanceof Error ? e.message : 'Move failed');
    } finally { setBusy(false); }
  };
  return <section className="space-y-2 text-xs">
    <div className="flex flex-wrap items-center gap-3">
      <a href={helmApi.downloadFileUrl(file.id)} className="inline-flex items-center gap-1 text-cyan-300 hover:underline" download>
        <Download className="h-3.5 w-3.5"/> Download source
      </a>
      {!file.stagedCachePath && file.status !== 'staged' && (
        <Button size="xs" variant="secondary" disabled={busy} onClick={() => setEditing(!editing)}>
          <FolderInput className="h-3.5 w-3.5"/> {editing ? 'Cancel' : 'Rename or move'}
        </Button>
      )}
    </div>
    {editing && <div className="space-y-2 rounded-lg bg-inset p-3">
      <label htmlFor="new-location">New path relative to the current source root</label>
      <Input id="new-location" value={target} disabled={busy} onChange={e => setTarget(e.target.value)} />
      {(videoName !== file.relativePath || fullName !== file.relativePath) && (
        <div className="flex flex-wrap items-center gap-2">
          <span>Suggest from indexed metadata</span>
          {videoName !== file.relativePath && <Button size="xs" variant="secondary" disabled={busy} onClick={() => setTarget(videoName)}>Video codec</Button>}
          {fullName !== videoName && <Button size="xs" variant="secondary" disabled={busy} onClick={() => setTarget(fullName)}>Codecs and height</Button>}
        </div>
      )}
      <p className="text-slate-400">Keep the extension. Missing folders will be created. Existing files are protected.</p>
      {error && <p role="alert" className="break-all text-rose-300">{error}</p>}
      <Button size="xs" disabled={busy || !target.trim() || target === file.relativePath} onClick={move}>
        {busy ? 'Moving…' : 'Confirm move'}
      </Button>
    </div>}
  </section>;
}
