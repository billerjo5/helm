import type { FlowPluginDisplayConditions, FlowPluginInputDef } from '../types/tdarr';

/**
 * Evaluates Tdarr's plugin input displayConditions against current inputsDB + defaults.
 */
export function shouldDisplayFlowInput(
  inputDef: FlowPluginInputDef,
  allInputs: FlowPluginInputDef[],
  inputsDB: Record<string, unknown>,
): boolean {
  const dc: FlowPluginDisplayConditions | undefined = inputDef.inputUI?.displayConditions;
  if (!dc || !Array.isArray(dc.sets) || dc.sets.length === 0) return true;

  const getVal = (name: string): string => {
    if (name in inputsDB && inputsDB[name] !== undefined && inputsDB[name] !== null) {
      return String(inputsDB[name]);
    }
    const def = allInputs.find((i) => i.name === name);
    return def?.defaultValue !== undefined ? String(def.defaultValue) : '';
  };

  const evalSet = (set: FlowPluginDisplayConditions['sets'][number]): boolean => {
    if (!Array.isArray(set.inputs) || set.inputs.length === 0) return true;
    const results = set.inputs.map((cond) => {
      const actual = getVal(cond.name);
      const expected = String(cond.value);
      switch (cond.condition) {
        case '===':
        case '==':
          return actual === expected;
        case '!==':
        case '!=':
          return actual !== expected;
        case 'includes':
          return actual.includes(expected);
        case 'notIncludes':
          return !actual.includes(expected);
        default:
          return actual === expected;
      }
    });
    return set.logic === 'OR' ? results.some(Boolean) : results.every(Boolean);
  };

  const setResults = dc.sets.map(evalSet);
  return dc.logic === 'OR' ? setResults.some(Boolean) : setResults.every(Boolean);
}

export function resolveBorderColor(color?: string): string {
  if (!color) return '#38bdf8';
  const map: Record<string, string> = {
    green: '#10b981',
    orange: '#f59e0b',
    red: '#f43f5e',
    blue: '#38bdf8',
    purple: '#a78bfa',
    yellow: '#eab308',
    grey: '#64748b',
    gray: '#64748b',
    '#65c9fe': '#38bdf8',
  };
  return map[color.toLowerCase()] || color;
}
