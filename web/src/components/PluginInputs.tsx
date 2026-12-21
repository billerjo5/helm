import { useQuery } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import type { PluginRecord } from '../types/helm';
import { Button, Input, Select, Textarea } from './ui';

type Scalar = string | boolean | number;

function object(value: unknown): Record<string, unknown> {
  return value && typeof value === 'object' && !Array.isArray(value) ? value as Record<string, unknown> : {};
}

function scalar(value: unknown): value is Scalar {
  return typeof value === 'boolean' || typeof value === 'string' || typeof value === 'number';
}

function choices(value: unknown) {
  if (!Array.isArray(value)) return [];
  return value.flatMap(option => {
    const item = object(option);
    const val = item.value ?? option;
    return scalar(val) ? [{ label: String(item.label ?? val), value: val }] : [];
  });
}

export function PluginInputs({ plugin, value, onChange }: {
  plugin: PluginRecord; value: string; onChange: (json: string) => void;
}) {
  const module = plugin.runtime === 'classic' || plugin.runtime === 'flowjs';
  // Evaluating details() loads trusted module code. Only run it on an explicit click.
  const details = useQuery({
    enabled: false, retry: false,
    queryKey: ['plugin-details', plugin.id, plugin.updatedAt],
    queryFn: () => helmApi.pluginDetails(plugin.id),
  });
  const data = details.data;
  const specs = data?.Inputs ?? data?.inputs;
  let values: Record<string, unknown> | undefined;
  try {
    const parsed = JSON.parse(value);
    if (parsed && !Array.isArray(parsed) && typeof parsed === 'object') values = parsed;
  } catch { /* Keep malformed drafts editable as JSON. */ }
  function set(name: string, next: Scalar | undefined) {
    onChange(JSON.stringify({ ...values, [name]: next }, null, 2));
  }
  return <div className="space-y-2">
    {module && <>
      <Button variant="secondary" size="xs" disabled={details.isFetching} onClick={() => void details.refetch()}>
        {details.isFetching ? 'Reading…' : 'Run details() for input controls'}
      </Button>
      {details.error && <p role="alert" className="text-rose-300">{details.error.message}</p>}
      {data && <p>{[data.Name, data.name, data.Type, data.Operation, data.Stage, data.Version, data.version]
        .filter(scalar).join(' · ')}</p>}
      {values && Array.isArray(specs) && specs.map((raw, index) => {
        const spec = object(raw);
        const key = spec.name;
        if (typeof key !== 'string' || !key) return null;
        const ui = object(spec.inputUI);
        const options = choices(ui.options ?? spec.options);
        const val = values![key] ?? spec.defaultValue;
        const type = spec.type ?? ui.type ?? typeof spec.defaultValue;
        const number = type === 'number';
        return <label className="block" key={index}>
          {String(spec.label ?? key)}{spec.required ? ' *' : ''}
          {options.length ? (
            <Select value={options.findIndex(o => o.value === val)} onChange={event => set(key, options[Number(event.target.value)]?.value)}>
              <option value={-1} disabled>Choose a value</option>
              {options.map((o, i) => <option key={i} value={i}>{o.label}</option>)}
            </Select>
          ) : type === 'boolean' || type === 'checkbox' ? (
            <input type="checkbox" className="ml-2" checked={val === true || val === 'true'} onChange={event => set(key, event.target.checked)} />
          ) : <Input type={number ? 'number' : 'text'} value={String(val ?? '')}
            onChange={event => set(key, number ? (event.target.value ? Number(event.target.value) : undefined) : event.target.value)} />}
          {typeof spec.tooltip === 'string' && <span className="text-slate-400">{spec.tooltip}</span>}
        </label>;
      })}
    </>}
    <label className="block">Inputs (JSON)
      <Textarea rows={2} className="font-mono" value={value} onChange={event => onChange(event.target.value)} />
    </label>
  </div>;
}
