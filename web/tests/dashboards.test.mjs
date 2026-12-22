import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_OVERVIEW_LAYOUT,
  canEditWorkspace,
  addWidgetToLayout,
  filterCatalog,
  formatDurationCompact,
  moveWidgetInLayout,
  parseImportedLayout,
  removeWidgetFromLayout,
  resetLayoutToDefault,
  resetWorkspaceLayoutToDefault,
  slugifyLayoutId,
  updateWidgetInLayout,
} from '../src/lib/dashboards.ts';

test('slugifyLayoutId deduplicates collisions and enforces safe IDs', () => {
  assert.equal(slugifyLayoutId('Ops Team #1!', []), 'ops-team-1');
  assert.equal(slugifyLayoutId('Ops Team #1!', ['ops-team-1']), 'ops-team-1-2');
  assert.equal(slugifyLayoutId('   ', []), 'dashboard');
});

test('widget mutations preserve order, titles, unknown widget kinds and bounds', () => {
  let layout = addWidgetToLayout(DEFAULT_OVERVIEW_LAYOUT, 'resource_history');
  const added = layout.widgets.at(-1);
  assert.equal(added.kind, 'resource_history');
  assert.equal(added.span, 2);

  layout = updateWidgetInLayout(layout, added.id, { title: 'Host CPU & Memory', span: 1 });
  assert.equal(layout.widgets.at(-1).title, 'Host CPU & Memory');
  assert.equal(layout.widgets.at(-1).span, 1);

  layout = moveWidgetInLayout(layout, layout.widgets.length - 1, -1);
  assert.equal(layout.widgets[layout.widgets.length - 2].id, added.id);

  layout = removeWidgetFromLayout(layout, added.id);
  assert.equal(layout.widgets.length, DEFAULT_OVERVIEW_LAYOUT.widgets.length);
});

test('parseImportedLayout accepts valid layouts including unknown widgets and rejects malformed JSON', () => {
  const imported = parseImportedLayout(
    JSON.stringify({
      id: 'custom_1',
      name: 'Shared Wallboard',
      widgets: [
        { id: 'w1', kind: 'future_plugin_widget', span: 1, title: 'Custom Metric', customFlag: true },
      ],
    }),
    ['overview'],
  );
  assert.equal(imported.id, 'custom_1');
  assert.equal(imported.widgets[0].kind, 'future_plugin_widget');
  assert.equal(imported.widgets[0].customFlag, true);

  assert.throws(() => parseImportedLayout('{not-json', []), /could not be parsed/);
  assert.throws(() => parseImportedLayout(JSON.stringify({ name: '', widgets: [] }), []), /name/);
  assert.throws(() => parseImportedLayout(JSON.stringify({ name: 'X', widgets: [{}] }), []), /kind/);
});

test('filterCatalog filters by category and search query', () => {
  const historyMatches = filterCatalog('resource', 'history');
  assert.equal(historyMatches.length, 1);
  assert.equal(historyMatches[0].kind, 'resource_history');
  assert.ok(filterCatalog('', 'all').length >= 12);
});

test('formatDurationCompact renders seconds, minutes, hours and days', () => {
  assert.equal(formatDurationCompact(null), '—');
  assert.equal(formatDurationCompact(45), '45s');
  assert.equal(formatDurationCompact(125), '2m 5s');
  assert.equal(formatDurationCompact(7320), '2h 2m');
  assert.equal(formatDurationCompact(90000), '1d 1h');
});

test('resetLayoutToDefault preserves dashboard identity and name while restoring cloned default widgets', () => {
  const customized = {
    id: 'overview',
    name: 'Operations Home',
    widgets: [
      { id: 'resource_history-1', kind: 'resource_history', span: 1, title: 'Custom CPU', range: '7d' },
      { id: 'future-1', kind: 'future_widget', span: 2, settings: { mode: 'compact' } },
    ],
  };

  const reset = resetLayoutToDefault(customized);
  assert.equal(reset.id, 'overview');
  assert.equal(reset.name, 'Operations Home');
  assert.deepEqual(reset.widgets, DEFAULT_OVERVIEW_LAYOUT.widgets);

  // Mutating the reset widgets must not corrupt DEFAULT_OVERVIEW_LAYOUT or the original layout.
  reset.widgets[0].title = 'Mutated';
  assert.equal(DEFAULT_OVERVIEW_LAYOUT.widgets[0].title, undefined);
  assert.equal(customized.widgets.length, 2);
});

test('resetWorkspaceLayoutToDefault resets only the selected dashboard and preserves other layouts, permissions, hidden nodes and revision', () => {
  const workspace = {
    revision: 'rev-7',
    adminOnly: true,
    hiddenNodes: ['offline-node-1', 'offline-node-2'],
    layouts: [
      {
        id: 'overview',
        name: 'Main Home',
        widgets: [{ id: 'recent_jobs-1', kind: 'recent_jobs', span: 2, title: 'Pinned Jobs' }],
      },
      {
        id: 'gpu-wall',
        name: 'GPU Wallboard',
        widgets: [
          { id: 'worker_history-1', kind: 'worker_history', span: 1, range: '30d' },
          { id: 'plugin-x', kind: 'future_plugin', span: 1, settings: { threshold: 90 } },
        ],
      },
      {
        id: 'annual-ops',
        name: 'Annual Ops',
        widgets: [{ id: 'annual_summary-1', kind: 'annual_summary', span: 2, settings: { compact: true } }],
      },
    ],
  };

  const next = resetWorkspaceLayoutToDefault(workspace, 'gpu-wall');

  assert.equal(next.revision, 'rev-7');
  assert.equal(next.adminOnly, true);
  assert.deepEqual(next.hiddenNodes, ['offline-node-1', 'offline-node-2']);
  assert.equal(next.layouts.length, 3);

  // Selected layout keeps its id/name and gets the 6 default widgets.
  assert.equal(next.layouts[1].id, 'gpu-wall');
  assert.equal(next.layouts[1].name, 'GPU Wallboard');
  assert.deepEqual(next.layouts[1].widgets, DEFAULT_OVERVIEW_LAYOUT.widgets);

  // Unselected layouts remain intact.
  assert.deepEqual(next.layouts[0], workspace.layouts[0]);
  assert.equal(next.layouts[2], workspace.layouts[2]);

  // Original workspace is untouched.
  assert.equal(workspace.layouts[1].widgets.length, 2);
});

test('resetWorkspaceLayoutToDefault handles implicit overview fallback and ignores unknown layout IDs', () => {
  const emptyWorkspace = {
    revision: '',
    adminOnly: false,
    hiddenNodes: [],
    layouts: [],
  };

  const resetEmpty = resetWorkspaceLayoutToDefault(emptyWorkspace, 'overview');
  assert.equal(resetEmpty.layouts.length, 1);
  assert.equal(resetEmpty.layouts[0].id, 'overview');
  assert.equal(resetEmpty.layouts[0].name, 'Overview');
  assert.deepEqual(resetEmpty.layouts[0].widgets, DEFAULT_OVERVIEW_LAYOUT.widgets);

  const untouched = resetWorkspaceLayoutToDefault(resetEmpty, 'non-existent-id');
  assert.equal(untouched, resetEmpty);
});

test('dashboard editing waits for permissions and honors write access and admin locks', () => {
  for (const role of [undefined, 'viewer', 'operator', 'admin']) {
    assert.equal(canEditWorkspace(role, undefined), false);
    assert.equal(canEditWorkspace(role, {adminOnly: false}), role === 'admin' || role === 'operator');
    assert.equal(canEditWorkspace(role, {adminOnly: true}), role === 'admin');
  }
});
