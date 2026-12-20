import { useMutation } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import { formatBytes } from '../lib/format';
import { Button, Input, Panel, PanelHeader } from './ui';

export function FileSamplePanel({ fileId }: { fileId: string }) {
  const sample = useMutation({
    mutationFn: (options: { durationSecs: number; startSecs: number }) =>
      helmApi.createFileSample(fileId, options),
  });
  const clip = sample.data;

  return (
    <Panel>
      <PanelHeader title="Sample clip" subtitle="Save a short clip from this file on the Helm server" />
      <div className="space-y-3 p-3 text-xs">
        <form
          className="grid grid-cols-2 items-end gap-3 sm:grid-cols-[1fr_1fr_auto]"
          onSubmit={(event) => {
            event.preventDefault();
            if (sample.isPending) return;
            const fields = new FormData(event.currentTarget);
            sample.mutate({
              startSecs: Number(fields.get('startSecs')),
              durationSecs: Number(fields.get('durationSecs')),
            });
          }}
        >
          <label className="space-y-1">
            Start (seconds)
            <Input name="startSecs" type="number" required min={0} max={86400} step="any" defaultValue={0} disabled={sample.isPending} />
          </label>
          <label className="space-y-1">
            Duration (seconds)
            <Input name="durationSecs" type="number" required min={0.5} max={300} step="any" defaultValue={30} disabled={sample.isPending} />
          </label>
          <Button className="col-span-2 sm:col-span-1" type="submit" disabled={sample.isPending}>
            {sample.isPending ? 'Generating…' : 'Generate sample'}
          </Button>
        </form>
        {sample.isError && <p role="alert" className="text-rose-300">{sample.error.message}</p>}
        {clip && (
          <div className="space-y-1 rounded-lg border border-slate-800 bg-inset p-3" role="status">
            <p className="font-medium text-emerald-300">Sample saved on server</p>
            <code className="block break-all text-slate-200">{clip.samplePath}</code>
            <p className="text-slate-400">
              {formatBytes(clip.sizeBytes)}
              {clip.actualDurationSecs !== null && ` · ${clip.actualDurationSecs.toLocaleString()} s`}
              {clip.videoCodec && ` · ${clip.videoCodec}`}
              {clip.streamCopied ? ' · Stream copy' : ' · Re-encoded'}
            </p>
            {!clip.sourceIntact && <p className="text-amber-300">Helm could not verify that the source file was intact.</p>}
          </div>
        )}
      </div>
    </Panel>
  );
}
