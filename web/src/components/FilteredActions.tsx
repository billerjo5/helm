import { useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import { Download } from 'lucide-react';
import { helmApi, type FileFilters, type FileSelection, type SelectionAction } from '../api/helm';
import { Button, Modal, Select } from './ui';
import { useToast } from './Toast';

const labels: Record<SelectionAction, string> = {
  requeue: 'Requeue transcodes',
  skip: 'Skip transcodes',
  health_check: 'Queue health checks',
  skip_health: 'Skip pending health checks',
  reset_priority: 'Reset priority',
};

export function FilteredActions({filters, total, writable, onApplied}: {
  filters: FileFilters;
  total: number;
  writable: boolean;
  onApplied: () => void;
}) {
  const [action, setAction] = useState<SelectionAction>(filters.status === 'health_issues' ? 'health_check' : 'requeue');
  const [preview, setPreview] = useState<FileSelection | null>(null);
  const [busy, setBusy] = useState(false);
  const { notify } = useToast();
  const qc = useQueryClient();

  const run = async (token?: string) => {
    setBusy(true);
    try {
      const result = await helmApi.fileSelection(filters, action, token);
      if (!token) {
        setPreview(result);
        return;
      }
      setPreview(null);
      notify('success', labels[action], result.affected.toLocaleString() + ' files updated');
      onApplied();
      void qc.invalidateQueries({queryKey:['files']});
      void qc.invalidateQueries({queryKey:['dashboard']});
    } catch (err) {
      setPreview(null);
      notify('error', 'Could not update matching files', err instanceof Error ? err.message : undefined);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="flex flex-wrap items-center gap-2 text-xs text-slate-400">
      <span className="font-medium text-slate-200">All {total.toLocaleString()} matches</span>
      <a href={helmApi.exportFilesUrl(filters)} download className="mr-auto inline-flex items-center gap-1 text-cyan-300 hover:underline">
        <Download className="h-3.5 w-3.5" /> Export CSV
      </a>
      {writable && <>
        <Select aria-label="Action for all matches" className="!w-auto" value={action} disabled={busy}
          onChange={e => setAction(e.target.value as SelectionAction)}>
          {Object.entries(labels).map(([key,label]) => <option key={key} value={key}>{label}</option>)}
        </Select>
        <Button size="xs" variant="secondary" disabled={busy} onClick={() => void run()}>Preview all pages</Button>
        <Modal title={labels[action]} open={preview !== null} onClose={() => { if (!busy) setPreview(null); }}>
          {preview && <div className="space-y-4 text-sm text-slate-300">
            <p>This affects <strong>{preview.eligible.toLocaleString()} of {preview.matched.toLocaleString()} matches</strong> across every page, regardless of checked rows.</p>
            <p className="text-xs text-slate-400">Held, excluded, active, reserved, staged and quarantined files stay unchanged. Skipping health only affects pending checks.</p>
            {preview.sample.length > 0 && <div>
              <p className="mb-2 text-xs text-slate-400">Example files</p>
              <ul className="space-y-1 rounded-lg bg-inset p-3 text-xs font-mono break-all">
                {preview.sample.map(path => <li key={path}>{path}</li>)}
              </ul>
            </div>}
            <div className="flex justify-end gap-2">
              <Button variant="ghost" disabled={busy} onClick={() => setPreview(null)}>Cancel</Button>
              <Button disabled={busy || preview.eligible === 0} onClick={() => void run(preview.previewToken)}>
                {busy ? 'Applying…' : 'Apply to ' + preview.eligible.toLocaleString() + ' files'}
              </Button>
            </div>
          </div>}
        </Modal>
      </>}
    </div>
  );
}
