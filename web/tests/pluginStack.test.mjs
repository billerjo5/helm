import assert from 'node:assert/strict';
import test from 'node:test';
import { compileStack, parseStack, exportStack } from '../src/lib/pluginStack.ts';

const installed = [
  { slug: 'gate', name: 'Codec', timeoutSecs: 9, enabled: true },
  { slug: 'disabled', name: 'Off', timeoutSecs: 1, enabled: false },
];

test('stack copy preserves ordering, disabled steps and distinct settings on repeated instances', () => {
  const first = parseStack('[{"id":"gate","inputs":{"codec":"av1"}}]');
  const extra = parseStack('{"plugins":[{"id":"absent","enabled":false},{"_id":"gate","InputsDB":{"codec":"hevc"}}]}');
  const combined = [...first, ...extra];
  assert.deepEqual(parseStack(exportStack(combined)), combined);
  const { nodes, edges } = compileStack(combined, installed);
  const active = nodes.filter(n => n.blockType === 'external_plugin');
  assert.deepEqual(active.map(n => JSON.parse(n.config.configJson).codec), ['av1', 'hevc']);
  assert.equal(active[0].config.timeoutSecs, 9);
  const target = (id, handle) => edges.find(e => e.source === id && e.sourceHandle === handle).target;
  assert.equal(target('input', 'out'), active[0].id);
  assert.equal(target(active[0].id, 'pass'), active[1].id);
  assert.equal(target(active[1].id, 'pass'), 'stage');
  assert.equal(nodes.find(n => n.id === 'stage').blockType, 'stage_for_approval');
  for (const n of active) {
    assert.equal(nodes.find(x => x.id === target(n.id, 'alt')).blockType, 'stop_skip');
    assert.equal(nodes.find(x => x.id === target(n.id, 'fail')).blockType, 'fail_flow');
  }
});

test('invalid or ambiguous stack data cannot become an executable step', () => {
  assert.throws(() => parseStack('{"plugins":[{"id":"gate"}],"stack":[]}'));
  for (const entry of [null, {}, { id: 'gate', inputs: null }, { id: 'gate', scriptContent: 'code' }, { id: 'gate', enabled: 'false' },
      { id: 'gate', _id: 'other' }, { id: 'gate', inputs: [] }]) {
    assert.throws(() => parseStack(JSON.stringify([entry])));
  }
  for (const id of ['unknown', 'disabled']) {
    assert.throws(() => compileStack([{ id, enabled: true, inputs: '{}' }], installed), /enabled plugin/);
  }
  assert.throws(() => compileStack([{ id: 'gate', enabled: false }], installed), /Enable at least/);
  assert.throws(() => compileStack([{ id: 'gate', enabled: true, inputs: 'null' }], installed), /Step 1/);
});
