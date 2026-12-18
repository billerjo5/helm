import { useState } from 'react';
import type { DuplicateGroup } from '../types/helm';
import { Input, Modal, Select } from './ui';

const fields = [
  ['absPath','Full path'], ['libraryName','Library'], ['sizeBytes','Bytes'],
  ['durationSecs','Duration (s)'], ['videoCodec','Video codec'], ['videoHeight','Height'],
  ['inodeKey','Storage identity'], ['contentHashMode','Hash method'],
  ['contentHash','Fingerprint'], ['fileId','File ID'],
] as const;

export function DuplicateComparison({ group, onClose }: {group: DuplicateGroup; onClose: () => void}) {
  const [pair, setPair] = useState([0,1]);
  const [changedOnly, setChangedOnly] = useState(true);
  const [search, setSearch] = useState('');
  const [left, right] = pair.map(i => group.files[i]);
  const sameInode = Boolean(left.inodeKey && left.inodeKey === right.inodeKey);
  const visible = fields.filter(([key,label]) =>
    (!changedOnly || left[key] !== right[key]) &&
    [label, left[key], right[key]].some(v => String(v ?? '').toLowerCase().includes(search.trim().toLowerCase())));
  const hint = sameInode ? 'Both paths point to the same physical file.'
    : group.kind === 'exact_hash' ? 'Both files have the same full SHA-256 fingerprint.'
    : group.kind === 'sampled_hash' ? 'Only sampled regions match. Run a full hash scan to verify the files.'
    : 'The titles and durations are similar. Compare the tracks before deciding which copy to keep.';
  return (
    <Modal open onClose={onClose} title="Compare indexed files" maxWidth="max-w-4xl">
      <div className="space-y-4 text-sm text-slate-300">
        <p>{hint}</p>
        <div className="grid grid-cols-2 gap-3">
          {pair.map((value,side) => (
            <label key={side} className="min-w-0 text-xs">File {side+1}
              <Select value={value} onChange={e => {
                const index = Number(e.target.value);
                setPair(side === 0 ? [index,pair[1]] : [pair[0],index]);
              }}>
                {group.files.map((f,i) => <option key={f.fileId} value={i} disabled={pair[1-side] === i}>
                  {i+1} · {f.libraryName} / {f.relativePath}
                </option>)}
              </Select>
            </label>
          ))}
        </div>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <Input type="search" className="!w-56" aria-label="Filter properties" placeholder="Filter names and values" value={search} onChange={e => setSearch(e.target.value)} />
          <label className="flex items-center gap-2 text-xs">
            <input type="checkbox" className="accent-cyan-500" checked={changedOnly} onChange={e => setChangedOnly(e.target.checked)} />
            Differences only
          </label>
        </div>
        <table className="w-full table-fixed text-left text-xs">
          <thead className="text-slate-400"><tr><th className="w-1/5 py-2">Property</th><th>File 1</th><th>File 2</th></tr></thead>
          <tbody>{visible.map(([key,label]) => (
            <tr key={key} className="border-t border-slate-800 align-top">
              <th scope="row" className="py-2 pr-2 text-slate-400">{label}</th>
              {[left,right].map(f => <td key={f.fileId} className={'break-all py-2 pr-3 font-mono ' + (left[key] !== right[key] ? 'text-cyan-200' : '')}>{f[key] ?? 'Unknown'}</td>)}
            </tr>
          ))}</tbody>
        </table>
        {!visible.length && <p className="text-xs text-slate-400">No properties match these filters.</p>}
      </div>
    </Modal>
  );
}
