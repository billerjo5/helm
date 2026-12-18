import { useQueries } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import { compareTracks } from '../lib/duplicateDetails';
import { useMemo, useState } from 'react';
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
  const [a, b] = useQueries({queries: [left, right].map(entry => ({
    queryKey: ['files', 'compare', entry.fileId],
    queryFn: () => helmApi.getFile(entry.fileId),
    retry: false,
  }))});
  const stale = [a.data,b.data].some((file,i) => {
    const entry = i === 0 ? left : right;
    return file && (file.absPath !== entry.absPath || file.sizeBytes !== entry.sizeBytes);
  });
  const details = useMemo(() => a.data && b.data && !stale ? compareTracks(a.data,b.data) : [], [a.data,b.data,stale]);
  const rows = [...fields.map(([key,label]) => ({label,first:left[key],second:right[key]})), ...details];
  const visible = rows.filter(({label,first,second}) =>
    (!changedOnly || first !== second) &&
    [label, first, second].some(v => String(v ?? '').toLowerCase().includes(search.trim().toLowerCase())));
  const hint = sameInode ? 'Both paths point to the same physical file.'
    : group.kind === 'exact_hash' ? 'Both files have the same full SHA-256 fingerprint.'
    : group.kind === 'sampled_hash' ? 'Only sampled regions match. Run a full hash scan to verify the files.'
    : 'The titles and durations are similar. Compare the tracks before deciding which copy to keep.';
  return (
    <Modal open onClose={onClose} title="Compare indexed files" maxWidth="max-w-4xl">
      <div className="space-y-4 text-sm text-slate-300">
        <p>{hint}</p>
        {stale ? <p role="alert">File details have changed since the report. Refresh the scan to compare tracks.</p>
          : a.isError || b.isError ? <p role="alert">Track details unavailable. Showing report fields only.</p>
          : (a.isPending || b.isPending) && <p>Loading track details…</p>}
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
          <tbody>{visible.map(({label,first,second}) => (
            <tr key={label} className="border-t border-slate-800 align-top">
              <th scope="row" className="py-2 pr-2 text-slate-400">{label}</th>
              {[first,second].map((value,i) => <td key={i} className={'break-all py-2 pr-3 font-mono ' + (first !== second ? 'text-cyan-200' : '')}>{value ?? 'Unknown'}</td>)}
            </tr>
          ))}</tbody>
        </table>
        {!visible.length && <p className="text-xs text-slate-400">No properties match these filters.</p>}
      </div>
    </Modal>
  );
}
