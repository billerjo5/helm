import { useEffect, useId, useRef, useState } from 'react';
import { Folder, ArrowUp, X, Check, Loader2 } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { DirectoryListing } from '../types/helm';
import { Button, Input, useDialogFocusTrap } from './ui';

export function DirectoryPickerModal({
  open,
  initialPath,
  title = 'Select Server Directory',
  onClose,
  onSelect,
}: {
  open: boolean;
  initialPath?: string;
  title?: string;
  onClose: () => void;
  onSelect: (path: string) => void;
}) {
  const [loadedPath, setLoadedPath] = useState<string | null>(null);
  const [manualPath, setManualPath] = useState(initialPath || '/');
  const [listing, setListing] = useState<DirectoryListing | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const reqSeq = useRef(0);
  const titleId = useId();
  const dialogRef = useRef<HTMLDivElement>(null);
  useDialogFocusTrap(open, dialogRef, onClose);

  const loadDir = async (p: string) => {
    const seq = ++reqSeq.current;
    setLoading(true);
    setError(null);
    setLoadedPath(null);
    setListing(null);
    setManualPath(p);
    try {
      const res = await helmApi.listDir(p);
      if (seq !== reqSeq.current) return;
      setListing(res);
      setLoadedPath(res.path);
      setManualPath(res.path);
    } catch (e) {
      if (seq !== reqSeq.current) return;
      setError(e instanceof Error ? e.message : 'Failed to list directory');
    } finally {
      if (seq === reqSeq.current) {
        setLoading(false);
      }
    }
  };

  useEffect(() => {
    if (open) {
      loadDir(initialPath || '/');
    } else {
      reqSeq.current++;
      setLoadedPath(null);
      setListing(null);
      setError(null);
      setLoading(false);
    }
  }, [open, initialPath]);

  if (!open) return null;

  const canAccept = !loading && !error && Boolean(loadedPath);

  return (
    <div
      className="fixed inset-0 z-[60] flex items-center justify-center bg-black/70 backdrop-blur-sm p-4"
      onClick={onClose}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className="w-full max-w-xl rounded-xl border border-slate-700/80 bg-panel shadow-2xl overflow-hidden flex flex-col max-h-[80vh] outline-none"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between border-b border-slate-800 px-4 py-3">
          <div className="flex items-center gap-2">
            <Folder className="h-4 w-4 text-cyan-400" />
            <h3 id={titleId} className="text-sm font-semibold text-slate-100">{title}</h3>
          </div>
          <button
            type="button"
            aria-label="Close dialog"
            onClick={onClose}
            className="text-slate-400 hover:text-slate-200 cursor-pointer"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div className="border-b border-slate-800/80 p-3 flex items-center gap-2 bg-inset">
          <Button
            variant="secondary"
            size="xs"
            disabled={!listing?.parent || loading}
            onClick={() => listing?.parent && loadDir(listing.parent)}
          >
            <ArrowUp className="h-3.5 w-3.5" />
            Up
          </Button>
          <form
            className="flex-1 flex gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              loadDir(manualPath);
            }}
          >
            <Input
              value={manualPath}
              onChange={(e) => setManualPath(e.target.value)}
              className="font-mono"
              placeholder="/path/to/media"
            />
            <Button type="submit" variant="secondary" size="xs" disabled={loading}>
              Go
            </Button>
          </form>
        </div>

        <div className="flex-1 overflow-y-auto p-2 space-y-0.5 min-h-[260px]">
          {loading ? (
            <div className="flex items-center justify-center py-12 text-xs text-slate-400 gap-2">
              <Loader2 className="h-4 w-4 animate-spin text-cyan-400" />
              Reading directory…
            </div>
          ) : error ? (
            <div className="p-4 text-xs text-rose-300 bg-rose-500/10 border border-rose-500/30 rounded-lg">
              {error}
            </div>
          ) : listing && listing.entries.length > 0 ? (
            listing.entries.map((entry) => (
              <button
                type="button"
                key={entry.path}
                onClick={() => loadDir(entry.path)}
                className="w-full flex items-center gap-2.5 rounded-lg px-3 py-1.5 text-left text-xs text-slate-200 hover:bg-slate-800/80 transition-colors cursor-pointer"
              >
                <Folder className="h-3.5 w-3.5 text-cyan-400/80 shrink-0" />
                <span className="truncate font-mono">{entry.name}</span>
              </button>
            ))
          ) : (
            <div className="py-10 text-center text-xs text-slate-500">
              No subdirectories here.
            </div>
          )}
        </div>

        <div className="flex items-center justify-between border-t border-slate-800 px-4 py-3 bg-inset">
          <span className="text-[11px] font-mono text-slate-400 truncate max-w-[65%]">
            {loadedPath ?? 'No valid directory loaded'}
          </span>
          <div className="flex items-center gap-2">
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button
              variant="primary"
              disabled={!canAccept}
              onClick={() => {
                if (!loadedPath) return;
                onSelect(loadedPath);
                onClose();
              }}
            >
              <Check className="h-3.5 w-3.5" />
              Use Folder
            </Button>
          </div>
        </div>
      </div>
    </div>
  );
}
