import { useState } from 'react';
import { History, RotateCcw } from 'lucide-react';
import type { ConfigEntityType, ConfigRevisionRecord } from '../types/helm';
import { Badge, Button, Modal } from './ui';
import { formatRelativeTime } from '../lib/format';

interface RevisionHistoryModalProps {
  open: boolean;
  onClose: () => void;
  entityType: ConfigEntityType;
  entityName: string;
  revisions: ConfigRevisionRecord[];
  loading?: boolean;
  canRestore?: boolean;
  onRestore: (revision: number) => Promise<void>;
}

function summarizeSnapshotMeta(rev: ConfigRevisionRecord): string[] {
  const snap = rev.snapshot ?? {};
  const details: string[] = [];
  if (rev.entityType === 'flow') {
    const graph = snap.graph as { nodes?: unknown[]; edges?: unknown[] } | undefined;
    if (Array.isArray(graph?.nodes)) {
      details.push(`${graph.nodes.length} blocks`);
    }
    if (Array.isArray(graph?.edges)) {
      details.push(`${graph.edges.length} edges`);
    }
    if (typeof snap.version === 'number') {
      details.push(`v${snap.version}`);
    }
  } else {
    const prof = snap.transcodeProfile as { engine?: string; targetCodec?: string } | undefined;
    if (prof?.engine) {
      details.push(prof.targetCodec ? `${prof.engine} · ${prof.targetCodec}` : prof.engine);
    }
    if (typeof snap.stagingMode === 'boolean') {
      details.push(snap.stagingMode ? 'Staged' : 'Direct');
    }
    if (typeof snap.paused === 'boolean' && snap.paused) {
      details.push('Paused');
    }
    if (typeof snap.flowId === 'string' && snap.flowId.trim()) {
      details.push('Flow assigned');
    }
  }
  return details;
}

export function RevisionHistoryModal({
  open,
  onClose,
  entityType,
  entityName,
  revisions,
  loading,
  canRestore = false,
  onRestore,
}: RevisionHistoryModalProps) {
  const [restoringRev, setRestoringRev] = useState<number | null>(null);
  const label = entityType === 'flow' ? 'Flow' : 'Library';

  const handleRestoreClick = async (rev: ConfigRevisionRecord) => {
    const ok = window.confirm(
      `Restore ${label.toLowerCase()} "${entityName}" to revision #${rev.revision} (${rev.summary})?\n\nOnly this ${label.toLowerCase()} is changed — all other settings, libraries, and flows stay untouched. A new revision entry will be recorded so you can undo at any time.`,
    );
    if (!ok) return;
    setRestoringRev(rev.revision);
    try {
      await onRestore(rev.revision);
    } finally {
      setRestoringRev(null);
    }
  };

  return (
    <Modal
      open={open}
      onClose={onClose}
      title={`${label} Revision History — ${entityName}`}
      maxWidth="max-w-3xl"
    >
      <div className="space-y-3 text-xs">
        <div className="rounded-lg border border-slate-800 bg-inset px-3 py-2 text-slate-400">
          Helm retains up to 50 revisions per {label.toLowerCase()}. Restoring a revision reverts
          only this {label.toLowerCase()} without rolling back unrelated libraries, flows, or
          settings.
        </div>

        {loading ? (
          <div className="py-8 text-center font-mono text-slate-400">Loading revision history…</div>
        ) : revisions.length === 0 ? (
          <div className="py-8 text-center text-slate-400">
            <History className="h-6 w-6 mx-auto mb-2 text-slate-500" />
            No revisions recorded yet. Future edits will automatically save a baseline and each
            change.
          </div>
        ) : (
          <div className="space-y-2 max-h-[60vh] overflow-y-auto pr-1">
            {revisions.map((rev, idx) => {
              const isLatest = idx === 0;
              const meta = summarizeSnapshotMeta(rev);
              return (
                <div
                  key={rev.id}
                  className={`rounded-xl border p-3 flex flex-wrap items-center justify-between gap-3 ${
                    isLatest
                      ? 'border-cyan-500/40 bg-cyan-500/8'
                      : 'border-slate-800 bg-inset'
                  }`}
                >
                  <div className="min-w-0 space-y-1">
                    <div className="flex items-center gap-2 flex-wrap">
                      <Badge variant={isLatest ? 'cyan' : 'neutral'} className="font-mono">
                        Rev #{rev.revision}
                      </Badge>
                      {isLatest && <Badge variant="emerald">Current</Badge>}
                      <span className="font-medium text-slate-100">{rev.summary}</span>
                    </div>
                    <div className="flex items-center gap-2 flex-wrap text-[11px] text-slate-400">
                      <span className="font-mono">{rev.entityName}</span>
                      <span>·</span>
                      <span title={rev.createdAt}>{formatRelativeTime(rev.createdAt)}</span>
                      <span>({new Date(rev.createdAt).toLocaleString()})</span>
                      {meta.map((m) => (
                        <Badge key={m} variant="neutral">
                          {m}
                        </Badge>
                      ))}
                    </div>
                  </div>

                  {!isLatest && canRestore && (
                    <Button
                      variant="secondary"
                      size="xs"
                      disabled={restoringRev !== null}
                      onClick={() => void handleRestoreClick(rev)}
                    >
                      <RotateCcw className="h-3.5 w-3.5" />
                      {restoringRev === rev.revision ? 'Restoring…' : 'Restore'}
                    </Button>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </Modal>
  );
}
