import test from 'node:test';
import assert from 'node:assert/strict';
import {
  DEFAULT_OVERVIEW_LAYOUT,
  addWidgetToLayout,
  filterCatalog,
  formatDurationCompact,
  moveWidgetInLayout,
  parseImportedLayout,
  removeWidgetFromLayout,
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
