import { useState } from 'react';
import { PluginInputs } from './PluginInputs';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { helmApi } from '../api/helm';
import type { PluginRecord } from '../types/helm';
import { compileStack, exportStack, parseStack, type StackStep } from '../lib/pluginStack';
import { Button, Input, Modal, Select, Textarea } from './ui';
import { useToast } from './Toast';

export function PluginStack({ plugins }: { plugins: PluginRecord[] }) {
  const [open, setOpen] = useState(false);
  const [library, setLibrary] = useState('');
  const [revision, setRevision] = useState('');
  const [replace, setReplace] = useState(false);
  const [compact, setCompact] = useState(false);
  const [kind, setKind] = useState('');
  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'], queryFn: helmApi.listLibraries, enabled: open,
  });
  const [name, setName] = useState('');
  const [steps, setSteps] = useState<StackStep[]>([]);
  const [search, setSearch] = useState('');
  const [paste, setPaste] = useState('');
  const [manualCopy, setManualCopy] = useState('');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const qc = useQueryClient();
  const { notify } = useToast();
  const enabled = plugins.filter(p => p.enabled);
  const matches = enabled.filter(p => (!kind || p.runtime === kind) && (p.name + ' ' + p.slug).toLowerCase().includes(search.trim().toLowerCase()));

  function change(next: StackStep[]) {
    setError('');
    setManualCopy('');
    setSteps(next);
  }
  function patch(i: number, values: Partial<StackStep>) {
    change(steps.map((step, at) => at === i ? { ...step, ...values } : step));
  }
  function move(i: number, offset: number) {
    const next = [...steps];
    next.splice(i + offset, 0, ...next.splice(i, 1));
    change(next);
  }
  function append() {
    try {
      change([...steps, ...parseStack(paste)]);
      setPaste('');
    } catch (e) { setError(String(e)); }
  }
  async function copy() {
    try {
      const json = exportStack(steps);
      try {
        await navigator.clipboard.writeText(json);
      } catch {
        setManualCopy(json);
        setError('Clipboard unavailable. Select and copy the exported JSON.');
        return;
      }
      setManualCopy('');
      setError('');
      notify('success', 'Stack copied');
    } catch (e) { setError(String(e)); }
  }
  async function load(id: string) {
    if (!id) {
      setLibrary('');
      setRevision('');
      return;
    }
    setBusy(true);
    try {
      const data = await helmApi.libraryStack(id);
      if (steps.length && !window.confirm('Replace the current draft with this library’s saved steps? Copy the draft first to transfer it.')) return;
      setLibrary(id);
      setRevision(data.revision);
      setReplace(data.requiresReplacement);
      change(data.steps.map(s => ({ ...s, inputs: JSON.stringify(s.inputs, null, 2) })));
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }
  async function assign() {
    const target = libraries.find(l => l.id === library);
    if (!target || !revision) return;
    const warning = replace ? 'This will replace the library’s existing Flow assignment. ' : '';
    if (!window.confirm(warning + 'Assign a new staged Flow to ' + target.name + '? Future work will use this stack.')) return;
    setBusy(true);
    try {
      const saved = await helmApi.saveLibraryStack(library, {
        revision, replaceFlow: replace, steps: JSON.parse(exportStack(steps)),
      });
      setRevision(saved.revision);
      setReplace(false);
      setError('');
      for (const key of ['flows', 'libraries']) void qc.invalidateQueries({ queryKey: [key] });
      notify('success', 'Library stack assigned', target.name);
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }
  async function create() {
    setBusy(true);
    try {
      const graph = compileStack(steps, plugins);
      await helmApi.createFlow({ name: name.trim(), graph });
      void qc.invalidateQueries({ queryKey: ['flows'] });
      notify('success', 'Flow created', 'Review the graph in Flow Studio before assigning it to a library.');
      setOpen(false);
      setName('');
      setPaste('');
      change([]);
    } catch (e) { setError(String(e)); }
    finally { setBusy(false); }
  }

  return (
    <>
      <Button variant="secondary" size="xs" onClick={() => setOpen(true)}>Build stack</Button>
      <Modal open={open} onClose={() => !busy && setOpen(false)} title="Build a Flow from a plugin stack" maxWidth="max-w-3xl">
        <fieldset disabled={busy} className="space-y-3 text-xs text-slate-300">
          <p>Steps run in order. False skips the file and errors stop the Flow. Changed output goes to staging for approval. Filter-only runs leave media unchanged.</p>
          <div className="flex items-end gap-2">
            <label className="flex-1">Destination<Select value={library} onChange={e => void load(e.target.value)}>
              <option value="">Standalone Flow</option>
              {libraries.map(l => <option key={l.id} value={l.id}>{l.name}</option>)}
            </Select></label>
            {library && <Button variant="secondary" size="xs" onClick={() => void load(library)}>Reload</Button>}
            <Button variant="secondary" size="xs" onClick={() => setCompact(!compact)}>{compact ? 'Edit inputs' : 'Overview'}</Button>
          </div>
          {!library && <label className="block">Flow name<Input value={name} onChange={e => setName(e.target.value)} /></label>}
          {library && replace && <p className="text-amber-300">A separate Flow is assigned. Saving changes this assignment and retains the previous Flow.</p>}
          <label className="block">Runtime<Select value={kind} onChange={e => setKind(e.target.value)}>
            <option value="">All runtimes</option>
            {[...new Set(enabled.map(p => p.runtime))].map(k => <option key={k}>{k}</option>)}
          </Select></label>
          <label className="block">Find an enabled plugin<Input placeholder="Name or slug" value={search} onChange={e => setSearch(e.target.value)} /></label>
          <div className="flex max-h-28 flex-wrap gap-1 overflow-y-auto">
            {matches.map(p => <Button key={p.id} size="xs" variant="secondary" draggable
              onDragStart={e => e.dataTransfer.setData('application/x-helm-plugin', p.slug)}
              onClick={() => change([...steps, { id: p.slug, inputs: '{}', enabled: true }])}>
              + {p.name} · {p.slug}
            </Button>)}
            {!matches.length && 'No matching plugins. Install or enable a trusted plugin first.'}
          </div>
          <div className="rounded border border-dashed border-slate-700 p-2 text-center text-slate-400"
            onDragOver={e => e.preventDefault()} onDrop={e => {
              e.preventDefault();
              const id = e.dataTransfer.getData('application/x-helm-plugin');
              if (enabled.some(p => p.slug === id)) change([...steps, { id, enabled: true, inputs: '{}' }]);
            }}>Drag a plugin here to append it</div>
          {steps.map((step, i) => {
            const plugin = enabled.find(p => p.slug === step.id);
            const missing = !enabled.some(p => p.slug === step.id);
            return <div key={i} className="space-y-2 rounded-lg border border-slate-700 p-3">
              <div className="flex flex-wrap items-center gap-2">
                <label className="flex items-center gap-1"><input type="checkbox" checked={step.enabled}
                  onChange={e => patch(i, { enabled: e.target.checked })} /> Step {i + 1}</label>
                <div className="min-w-0 flex-1">
                  <Select aria-label={`Plugin for step ${i + 1}`} value={step.id} onChange={e => patch(i, { id: e.target.value })}>
                    {missing && <option value={step.id}>Unmapped · {step.id}</option>}
                    {enabled.map(p => <option key={p.id} value={p.slug}>{p.name} · {p.slug}</option>)}
                  </Select>
                </div>
                <Button size="xs" variant="secondary" disabled={!i} onClick={() => move(i, -1)}>Up</Button>
                <Button size="xs" variant="secondary" disabled={i === steps.length - 1} onClick={() => move(i, 1)}>Down</Button>
                <Button size="xs" variant="ghost" onClick={() => {
                  if (window.confirm(`Remove step ${i + 1} and its inputs?`)) change(steps.filter((_, at) => i !== at));
                }}>Remove</Button>
              </div>
              {!compact && (plugin && ['classic', 'flowjs'].includes(plugin.runtime)
                ? <PluginInputs plugin={plugin} value={step.inputs} onChange={inputs => patch(i, { inputs })} />
                : <label className="block">Inputs (JSON)<Textarea rows={2} className="font-mono" value={step.inputs}
                    onChange={e => patch(i, { inputs: e.target.value })} /></label>)}
              {plugin && <details><summary className="cursor-pointer text-cyan-300">Inspect {plugin.runtime} source</summary>
                <pre className="max-h-48 overflow-auto">{plugin.scriptContent}</pre></details>}
            </div>;
          })}
          <label className="block">Append or clear pasted JSON before creating a Flow. Map unknown IDs to installed plugins.
            <Textarea rows={3} className="font-mono" value={paste} onChange={e => setPaste(e.target.value)}
              placeholder='[{"id":"size-codec-gate","enabled":true,"inputs":{"minMb":500}}]' />
          </label>
          <p>{library ? 'Disabled steps and inputs are saved. An empty or disabled stack skips all files.' :
            'Copy includes disabled steps. Standalone Flows include enabled steps only.'}</p>
          {manualCopy && <label className="block">Exported JSON
            <Textarea value={manualCopy} readOnly rows={4} onFocus={event => event.target.select()} />
          </label>}
          {error && <div role="alert" className="break-words text-rose-300">{error}</div>}
          <div className="flex flex-wrap justify-end gap-2">
            <Button size="xs" variant="secondary" onClick={append} disabled={!paste.trim()}>Append JSON</Button>
            <Button size="xs" variant="secondary" onClick={copy} disabled={!steps.length}>Copy stack</Button>
            {library ? <Button size="xs" variant="primary" disabled={!revision || busy || !!paste.trim()} onClick={assign}>Assign stack</Button>
              : <Button size="xs" variant="primary" onClick={create} disabled={!name.trim() || !steps.length || busy || !!paste.trim()}>Create Flow</Button>}
          </div>
        </fieldset>
      </Modal>
    </>
  );
}
