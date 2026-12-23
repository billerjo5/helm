import { scriptFilters, sources } from '../lib/performance';
import { Select } from './ui';

export function ActivityFilters({source, script, change}: {
  source: string;
  script: string;
  change: (key: 'source' | 'script', value: string) => void;
}) {
  return <>
    <label>Job source<Select value={source} onChange={e => change('source', e.target.value)}>
      {Object.entries(sources).map(([id, name]) => <option key={id} value={id}>{name}</option>)}
    </Select></label>
    <label>Script activity<Select value={script} onChange={e => change('script', e.target.value)}>
      {Object.entries(scriptFilters).map(([id, name]) => <option key={id} value={id}>{name}</option>)}
    </Select></label>
  </>;
}

export const scriptNote = 'A job counts once if it launched a script plugin. Older jobs have no recorded launches.';
