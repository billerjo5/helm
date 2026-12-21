import { useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { Plug } from 'lucide-react';
import { helmApi } from '../api/helm';
import type { McpPermissions, McpSettingsPatch } from '../types/helm';
import { Badge, Button, Panel, PanelHeader } from './ui';

const PERMISSIONS: { key: keyof McpPermissions; label: string }[] = [
  { key: 'allowRead', label: 'Read data' },
  { key: 'allowWrite', label: 'Make changes' },
  { key: 'allowDestructive', label: 'Run destructive actions' },
  { key: 'allowVariables', label: 'Access variables' },
  { key: 'allowRawApi', label: 'Call the raw API' },
];

const QUERY_KEY = ['mcp-settings'];

export function McpSettingsPanel({ canManage }: { canManage: boolean }) {
  const queryClient = useQueryClient();
  const settings = useQuery({ queryKey: QUERY_KEY, queryFn: helmApi.mcpSettings, retry: false });
  const [draft, setDraft] = useState<McpSettingsPatch>({});
  const save = useMutation({
    mutationFn: helmApi.updateMcpSettings,
    onSuccess: (updated) => {
      queryClient.setQueryData(QUERY_KEY, updated);
      setDraft({});
    },
    onError: () => queryClient.invalidateQueries({ queryKey: QUERY_KEY }),
  });
  const config = settings.data;
  const changes: McpSettingsPatch = {};

  if (config) {
    if (!config.locks.enabled && draft.enabled !== undefined && draft.enabled !== config.enabled) {
      changes.enabled = draft.enabled;
    }
    if (!config.locks.permissions) {
      for (const { key } of PERMISSIONS) {
        if (draft[key] !== undefined && draft[key] !== config[key]) changes[key] = draft[key];
      }
    }
  }

  return (
    <Panel>
      <PanelHeader
        title="Model Context Protocol"
        icon={<Plug className="h-4 w-4 text-cyan-400" />}
        action={config && <Badge variant={config.enabled ? 'emerald' : 'neutral'}>{config.enabled ? 'Enabled' : 'Disabled'}</Badge>}
      />
      <div className="space-y-4 p-4 text-xs text-slate-300">
        {settings.isPending && <p role="status">Loading MCP settings…</p>}
        {settings.isError && (
          <div className="flex items-center gap-2">
            <p role="alert">Could not load MCP settings. {settings.error.message}</p>
            <Button size="xs" onClick={() => void settings.refetch()}>Retry</Button>
          </div>
        )}
        {config && (
          <>
            <div className="flex flex-wrap gap-x-5 gap-y-2">
              <p>Endpoint <code className="text-cyan-300">{config.endpoint}</code></p>
              <p>Environment token {config.hasSeededMcpToken ? 'configured' : 'unconfigured'}</p>
            </div>
            <form
              className="space-y-3"
              onSubmit={(event) => {
                event.preventDefault();
                if (canManage && Object.keys(changes).length && !save.isPending) save.mutate(changes);
              }}
            >
              <fieldset disabled={!canManage || save.isPending} className="space-y-3">
                <label className="flex items-center gap-2">
                  <input
                    type="checkbox"
                    checked={changes.enabled ?? config.enabled}
                    disabled={config.locks.enabled}
                    onChange={(event) => setDraft({ ...draft, enabled: event.target.checked })}
                  />
                  Enable MCP
                </label>
                {config.locks.enabled && <p className="text-slate-400">Controlled by <code>{config.locks.enabledEnvVar}</code>.</p>}
                <fieldset disabled={config.locks.permissions} className="space-y-2">
                  <legend className="mb-2 font-medium text-slate-200">Tool permissions</legend>
                  <div className="flex flex-wrap gap-x-5 gap-y-2">
                    {PERMISSIONS.map(({ key, label }) => (
                      <label key={key} className="flex items-center gap-2">
                        <input
                          type="checkbox"
                          checked={changes[key] ?? config[key]}
                          onChange={(event) => setDraft({ ...draft, [key]: event.target.checked })}
                        />
                        {label}
                      </label>
                    ))}
                  </div>
                </fieldset>
                {config.locks.permissions && <p className="text-slate-400">Controlled by <code>{config.locks.permissionsEnvVar}</code>.</p>}
              </fieldset>
              {canManage ? (
                <Button type="submit" variant="primary" size="xs" disabled={save.isPending || !Object.keys(changes).length}>
                  {save.isPending ? 'Saving…' : 'Save MCP settings'}
                </Button>
              ) : <p className="text-slate-400">An administrator can change these settings.</p>}
              {save.isError && <p role="alert" className="text-rose-300">{save.error.message}</p>}
            </form>
            {config.enabled && (
              <details className="rounded-lg border border-slate-800 p-3">
                <summary className="cursor-pointer">Tools available to your account ({config.toolCount})</summary>
                {config.effectiveTools.length > 0 && (
                  <ul className="mt-3 grid gap-2 md:grid-cols-2">
                    {config.effectiveTools.map((tool) => (
                      <li key={tool.name}>
                        <code className="text-cyan-300">{tool.name}</code> <span className="text-slate-400">· {tool.category}</span>
                        <p className="text-slate-400">{tool.description}</p>
                      </li>
                    ))}
                  </ul>
                )}
              </details>
            )}
          </>
        )}
      </div>
    </Panel>
  );
}
