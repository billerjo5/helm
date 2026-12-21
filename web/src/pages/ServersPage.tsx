import { useState, type FormEvent } from 'react';
import { useQuery } from '@tanstack/react-query';
import { RefreshCw, Server } from 'lucide-react';
import { helmApi } from '../api/helm';
import { Badge, Button, Input, Panel, PanelHeader } from '../components/ui';
import { formatBytes, formatUptime } from '../lib/format';

export function ServersPage({ canManage }: { canManage: boolean }) {
  const summary = useQuery({
    queryKey: ['servers-summary'],
    queryFn: helmApi.serversSummary,
    refetchInterval: 30_000,
    retry: false,
  });
  const [editing, setEditing] = useState(false);
  const [removeId, setRemoveId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const { totals, servers, generatedAt } = summary.data ?? {};

  async function addServer(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!canManage || busy) return;

    const form = event.currentTarget;
    const fields = new FormData(form);
    const name = String(fields.get('name')).trim();
    const url = String(fields.get('url')).trim();
    const parsed = URL.canParse(url) ? new URL(url) : null;
    if (!name || !parsed || !['http:', 'https:'].includes(parsed.protocol) || parsed.username ||
        parsed.password || parsed.search || parsed.hash) {
      setError('Enter a server name and an HTTP or HTTPS base URL without credentials, query parameters, or a fragment.');
      return;
    }

    const apiKey = String(fields.get('apiKey')).trim() || undefined;
    const passwordField = form.elements.namedItem('apiKey');
    if (passwordField instanceof HTMLInputElement) passwordField.value = '';
    setBusy(true);
    setError('');
    try {
      await helmApi.addRemoteServer({ name, url, apiKey, enabled: fields.has('enabled') });
      setEditing(false);
      await summary.refetch();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not add server.');
    } finally {
      setBusy(false);
    }
  }

  async function removeServer(id: string) {
    if (!canManage || busy) return;
    setBusy(true);
    setError('');
    try {
      await helmApi.removeRemoteServer(id);
      setRemoveId(null);
      await summary.refetch();
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Could not remove server.');
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-4">
      <Panel>
        <PanelHeader
          title="Server monitoring"
          subtitle="Queue activity and worker health across Helm servers"
          icon={<Server className="h-4 w-4 text-cyan-400" />}
          action={
            <>
              <Button size="xs" disabled={summary.isFetching} onClick={() => void summary.refetch()}>
                <RefreshCw className="h-3.5 w-3.5" /> Refresh
              </Button>
              {canManage && (
                <Button
                  size="xs"
                  variant="primary"
                  disabled={busy || editing}
                  onClick={() => {
                    setError('');
                    setRemoveId(null);
                    setEditing(true);
                  }}
                >
                  Add server
                </Button>
              )}
            </>
          }
        />
        <div className="space-y-3 p-4 text-xs">
          {summary.isPending && <p role="status" className="text-slate-400">Loading server status…</p>}
          {summary.isError && <p role="alert" className="text-rose-300">Could not refresh server status. {summary.error.message}</p>}
          {totals && (
            <>
              <dl className="grid grid-cols-2 gap-3 sm:grid-cols-3 xl:grid-cols-6">
                {[
                  ['Servers online', `${totals.onlineServers} / ${totals.serverCount}`],
                  ['Files', totals.totalFiles.toLocaleString()],
                  ['Transcode queue', totals.queuedTranscode.toLocaleString()],
                  ['Active jobs', totals.activeJobs.toLocaleString()],
                  ['Workers online', `${totals.onlineNodes} / ${totals.totalNodes}`],
                  ['Space saved', formatBytes(totals.spaceSavedBytes)],
                ].map(([label, value]) => (
                  <div key={label} className="rounded-lg border border-slate-800 bg-inset p-3">
                    <dt className="text-slate-400">{label}</dt>
                    <dd className="mt-1 text-base font-semibold text-slate-100">{value}</dd>
                  </div>
                ))}
              </dl>
              {generatedAt && <p className="text-slate-400">Last updated <time dateTime={generatedAt}>{new Date(generatedAt).toLocaleString()}</time></p>}
            </>
          )}
        </div>
      </Panel>

      {editing && canManage && (
        <Panel>
          <PanelHeader title="Add a remote Helm server" />
          <form onSubmit={addServer} className="space-y-3 p-4 text-xs">
            <fieldset disabled={busy} className="space-y-3">
              <div className="grid gap-3 md:grid-cols-3">
                <label className="block space-y-1">Name<Input name="name" required maxLength={80} /></label>
                <label className="block space-y-1">Base URL<Input name="url" type="url" required /></label>
                <label className="block space-y-1">
                  Read API key (if required)
                  <Input name="apiKey" type="password" autoComplete="new-password" />
                </label>
              </div>
              <label className="flex items-center gap-2">
                <input name="enabled" type="checkbox" defaultChecked />
                Poll this server
              </label>
            </fieldset>
            <div className="flex gap-2">
              <Button size="xs" type="submit" variant="primary" disabled={busy}>{busy ? 'Adding…' : 'Add server'}</Button>
              <Button size="xs" type="button" disabled={busy} onClick={() => { setEditing(false); setError(''); }}>Cancel</Button>
            </div>
          </form>
        </Panel>
      )}
      {error && <p role="alert" className="px-1 text-xs text-rose-300">{error}</p>}

      {servers && (
        <div className="grid gap-4 xl:grid-cols-2">
          {servers.map((server) => (
            <Panel key={server.id}>
              <PanelHeader
                title={server.name}
                subtitle={server.isLocal ? 'Local server' : server.url}
                action={<Badge variant={server.reachable ? 'emerald' : server.enabled ? 'rose' : 'neutral'}>
                  {server.reachable ? 'Online' : server.enabled ? 'Offline' : 'Disabled'}
                </Badge>}
              />
              <div className="space-y-3 p-4 text-xs text-slate-300">
                {server.reachable && (
                  <>
                    <dl className="grid grid-cols-2 gap-2 sm:grid-cols-3">
                      {[
                        ['Files', server.totalFiles],
                        ['Transcode queue', server.queuedTranscode],
                        ['Processing', server.processing],
                        ['Staged', server.staged],
                        ['Completed', server.completed],
                        ['Transcode errors', server.transcodeErrors],
                        ['Health queue', server.healthQueued],
                        ['Health errors', server.healthErrors],
                        ['Active jobs', server.activeJobs],
                        ['Workers online', `${server.onlineNodes} / ${server.totalNodes}`],
                        ['Space saved', formatBytes(server.spaceSavedBytes)],
                      ].map(([label, value]) => (
                        <div key={label} className="space-y-0.5">
                          <dt className="text-slate-400">{label}</dt>
                          <dd className="font-mono">{typeof value === 'number' ? value.toLocaleString() : value}</dd>
                        </div>
                      ))}
                    </dl>
                    <div className="flex flex-wrap gap-x-3 text-slate-400">
                      {server.version && <span>Version {server.version}</span>}
                      {server.uptimeSecs !== null && <span>Uptime {formatUptime(server.uptimeSecs)}</span>}
                    </div>
                  </>
                )}
                {!server.reachable && server.enabled && <p>Could not fetch this server’s dashboard.</p>}
                {canManage && !server.isLocal && (
                  removeId === server.id ? (
                    <div className="flex flex-wrap items-center gap-2">
                      <span>Remove this server from monitoring?</span>
                      <Button size="xs" variant="danger" disabled={busy} onClick={() => void removeServer(server.id)}>Remove server</Button>
                      <Button size="xs" disabled={busy} onClick={() => { setRemoveId(null); setError(''); }}>Cancel</Button>
                    </div>
                  ) : (
                    <Button size="xs" variant="ghost" disabled={busy || editing} onClick={() => { setRemoveId(server.id); setError(''); }}>
                      Remove server
                    </Button>
                  )
                )}
              </div>
            </Panel>
          ))}
        </div>
      )}
    </div>
  );
}
