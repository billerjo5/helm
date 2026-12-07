import React, { useEffect, useState } from 'react';
import { Folder, FolderOpen, ArrowUp, X, Check } from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import { Button, Input } from './ui';

export function DirectoryPickerModal({
  open,
  initialPath,
  title = 'Select Server Directory',
  onClose,
  onSelect,
}: {
  open: boolean;
  initialPath: string;
  title?: string;
  onClose: () => void;
  onSelect: (path: string) => void;
}) {
  const [current, setCurrent] = useState(initialPath || '/');
  const [subdirs, setSubdirs] = useState<string[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState('');

  useEffect(() => {
    if (!open) return;
    setCurrent(initialPath || '/');
  }, [open, initialPath]);

  useEffect(() => {
    if (!open) return;
    let active = true;
    setLoading(true);
    setError('');
    tdarrApi
      .getSubdirectories(current || '/')
      .then((list) => {
        if (!active) return;
        setSubdirs(Array.isArray(list) ? list : []);
      })
      .catch((err) => {
        if (!active) return;
        setError(err instanceof Error ? err.message : 'Unable to read folder');
        setSubdirs([]);
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [open, current]);

  if (!open) return null;

  const isWinPath = (p: string) => /^[A-Za-z]:([\\/]|$)/.test(p) || p.includes('\\');

  const goUp = () => {
    if (!current || current === '/') return;
    if (isWinPath(current)) {
      const trimmed = current.replace(/[\\/]+$/, '');
      if (/^[A-Za-z]:$/.test(trimmed)) return;
      const idx = Math.max(trimmed.lastIndexOf('\\'), trimmed.lastIndexOf('/'));
      if (idx <= 2) {
        setCurrent(`${trimmed.slice(0, 2)}\\`);
      } else {
        setCurrent(trimmed.slice(0, idx));
      }
      return;
    }
    const trimmed = current.replace(/\/+$/, '');
    const idx = trimmed.lastIndexOf('/');
    setCurrent(idx <= 0 ? '/' : trimmed.slice(0, idx));
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4">
      <div className="w-full max-w-xl rounded-xl border border-slate-700/80 bg-[#0d1119] shadow-2xl overflow-hidden flex flex-col max-h-[80vh]">
        <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
          <div className="flex items-center gap-2 text-sm font-semibold text-slate-100">
            <FolderOpen className="h-4 w-4 text-cyan-400" />
            {title}
          </div>
          <button onClick={onClose} className="text-slate-400 hover:text-slate-200 cursor-pointer">
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="flex items-center gap-2 border-b border-slate-800/80 px-4 py-2.5 bg-[#090c12]">
          <Button size="xs" variant="secondary" onClick={goUp} title="Up one directory">
            <ArrowUp className="h-3.5 w-3.5" />
          </Button>
          <Input
            value={current}
            onChange={(e) => setCurrent(e.target.value)}
            className="font-mono text-xs"
            placeholder="/media/..."
          />
        </div>

        <div className="flex-1 overflow-y-auto p-2 min-h-[260px]">
          {loading ? (
            <div className="p-6 text-center text-xs text-slate-400">Loading subdirectories…</div>
          ) : error ? (
            <div className="p-4 text-xs text-rose-300 bg-rose-500/10 rounded-lg border border-rose-500/20">
              {error}
            </div>
          ) : subdirs.length === 0 ? (
            <div className="p-6 text-center text-xs text-slate-500">No subdirectories found</div>
          ) : (
            <div className="grid grid-cols-1 gap-0.5">
              {subdirs.map((entry) => {
                const isFull = entry.startsWith('/') || /^[A-Za-z]:[\\/]/.test(entry);
                const sep = isWinPath(current) || entry.includes('\\') ? '\\' : '/';
                const nextPath = isFull
                  ? entry
                  : `${current.replace(/[\\/]+$/, '')}${sep}${entry}`;
                const display = isFull
                  ? entry.split(/[\\/]/).filter(Boolean).pop() || entry
                  : entry;
                return (
                  <button
                    key={entry}
                    type="button"
                    onClick={() => setCurrent(nextPath)}
                    className="flex items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs text-slate-200 hover:bg-slate-800/80 cursor-pointer"
                  >
                    <Folder className="h-3.5 w-3.5 text-amber-400/90 shrink-0" />
                    <span className="truncate font-mono">{display}</span>
                  </button>
                );
              })}
            </div>
          )}
        </div>

        <div className="flex items-center justify-between border-t border-slate-800 px-4 py-3 bg-[#090c12]">
          <span className="text-[11px] font-mono text-slate-400 truncate max-w-[65%]">
            {current}
          </span>
          <div className="flex items-center gap-2">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button
              variant="primary"
              onClick={() => {
                onSelect(current);
                onClose();
              }}
            >
              <Check className="h-3.5 w-3.5" /> Select Folder
            </Button>
          </div>
        </div>
      </div>
    </div>
  );
}
