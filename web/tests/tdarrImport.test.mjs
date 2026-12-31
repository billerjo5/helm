import test from 'node:test';
import assert from 'node:assert/strict';
import {
  TDARR_IMPORT_HASH,
  TDARR_MAX_UPLOAD_BYTES,
  TDARR_TOKEN_TTL_MS,
  arePathsModified,
  buildApplyItems,
  bytesToBase64,
  canAccessTdarrImport,
  classifyTdarrItem,
  clearAllSelections,
  createInitialSelectionState,
  extractApiErrorMessage,
  getTokenRemainingMs,
  isItemImportable,
  isItemSettingsOnly,
  isTdarrImportHash,
  reconcileDraftsOnRefresh,
  resetItemPaths,
  selectCompatibleOnly,
  summarizePreviewSelection,
  toggleBlockerOptIn,
  toggleCompatibleSelection,
  validateSelectedItemPaths,
  validateTdarrUploadSize,
} from '../src/lib/tdarrImport.ts';

function sampleItems() {
  return [
    {
      id: 'lib-ready',
      name: 'Movies',
      sourcePaths: ['/media/movies'],
      cacheDir: '/cache/movies',
      outputDir: null,
      warnings: [],
      blockers: [],
      duplicate: false,
      processing: true,
    },
    {
      id: 'lib-review',
      name: 'TV Shows',
      sourcePaths: ['/media/tv'],
      cacheDir: '/cache/tv',
      outputDir: '/output/tv',
      warnings: ['Audio plugin fallback applied'],
      blockers: [],
      duplicate: false,
      processing: true,
    },
    {
      id: 'lib-blocked-one',
      name: 'Anime',
      sourcePaths: ['/media/anime'],
      cacheDir: '/cache/anime',
      outputDir: null,
      warnings: ['Subtitles plugin skipped'],
      blockers: ['Custom JavaScript plugin cannot be translated'],
      duplicate: false,
      processing: false,
    },
    {
      id: 'lib-blocked-multi',
      name: '4K Remux',
      sourcePaths: ['/media/4k'],
      cacheDir: '/cache/4k',
      outputDir: null,
      warnings: [],
      blockers: ['Custom JavaScript plugin', 'Unsupported Tdarr flow step'],
      duplicate: false,
      processing: false,
    },
    {
      id: 'lib-dup',
      name: 'Existing Movies',
      sourcePaths: ['/media/existing'],
      cacheDir: '/cache/existing',
      outputDir: null,
      warnings: [],
      blockers: ['Custom plugin'],
      duplicate: true,
      processing: false,
    },
  ];
}

test('classifies ready, review, blocked, and duplicate items with duplicate precedence', () => {
  const items = sampleItems();
  assert.equal(classifyTdarrItem(items[0]), 'ready');
  assert.equal(classifyTdarrItem(items[1]), 'review');
  assert.equal(classifyTdarrItem(items[2]), 'blocked');
  assert.equal(classifyTdarrItem(items[3]), 'blocked');
  assert.equal(classifyTdarrItem(items[4]), 'duplicate');
});

test('defaults selection to compatible items only (ready and review)', () => {
  const items = sampleItems();
  const drafts = createInitialSelectionState(items);

  assert.equal(isItemImportable(items[0], drafts['lib-ready']), true);
  assert.equal(isItemImportable(items[1], drafts['lib-review']), true);
  assert.equal(isItemImportable(items[2], drafts['lib-blocked-one']), false);
  assert.equal(isItemImportable(items[3], drafts['lib-blocked-multi']), false);
  assert.equal(isItemImportable(items[4], drafts['lib-dup']), false);

  const applyItems = buildApplyItems(items, drafts);
  assert.deepEqual(
    applyItems.map((i) => ({ id: i.id, settingsOnly: i.settingsOnly })),
    [
      { id: 'lib-ready', settingsOnly: false },
      { id: 'lib-review', settingsOnly: false },
    ],
  );
});

test('requires explicit opt-in per blocker for settings-only import and locks duplicates out', () => {
  const items = sampleItems();
  const drafts = createInitialSelectionState(items);
  const blockedMulti = items[3];
  const duplicate = items[4];

  // Compatible toggle cannot select blocked or duplicate items
  drafts[blockedMulti.id] = toggleCompatibleSelection(blockedMulti, drafts[blockedMulti.id]);
  drafts[duplicate.id] = toggleCompatibleSelection(duplicate, drafts[duplicate.id]);
  assert.equal(isItemImportable(blockedMulti, drafts[blockedMulti.id]), false);
  assert.equal(isItemImportable(duplicate, drafts[duplicate.id]), false);

  // Duplicate cannot be opted in via blocker toggle
  drafts[duplicate.id] = toggleBlockerOptIn(duplicate, drafts[duplicate.id], 0);
  assert.equal(isItemImportable(duplicate, drafts[duplicate.id]), false);

  // Multi-blocker item requires every blocker to be opted in
  drafts[blockedMulti.id] = toggleBlockerOptIn(blockedMulti, drafts[blockedMulti.id], 0);
  assert.equal(isItemImportable(blockedMulti, drafts[blockedMulti.id]), false);

  drafts[blockedMulti.id] = toggleBlockerOptIn(blockedMulti, drafts[blockedMulti.id], 1);
  assert.equal(isItemImportable(blockedMulti, drafts[blockedMulti.id]), true);
  assert.equal(isItemSettingsOnly(blockedMulti), true);

  // Apply payload marks blocked item as settingsOnly: true
  const payload = buildApplyItems(items, drafts);
  const optedIn = payload.find((i) => i.id === blockedMulti.id);
  assert.ok(optedIn);
  assert.equal(optedIn.settingsOnly, true);
  assert.equal(payload.some((i) => i.id === duplicate.id), false);

  // Unchecking one blocker immediately removes it from selection
  drafts[blockedMulti.id] = toggleBlockerOptIn(blockedMulti, drafts[blockedMulti.id], 0);
  assert.equal(isItemImportable(blockedMulti, drafts[blockedMulti.id]), false);
});

test('selectCompatibleOnly and clearAllSelections preserve edited paths and never select blocked items', () => {
  const items = sampleItems();
  let drafts = createInitialSelectionState(items);

  // Edit paths on Movies and opt into Anime
  drafts['lib-ready'] = {
    ...drafts['lib-ready'],
    sourcePaths: [' /mnt/movies ', '  ', '/mnt/movies2'],
    cacheDir: ' /mnt/cache ',
    outputDir: '   ',
  };
  drafts['lib-blocked-one'] = toggleBlockerOptIn(items[2], drafts['lib-blocked-one'], 0);
  assert.equal(isItemImportable(items[2], drafts['lib-blocked-one']), true);

  // Clear all keeps edited paths
  drafts = clearAllSelections(items, drafts);
  assert.equal(summarizePreviewSelection(items, drafts).selectedCount, 0);
  assert.deepEqual(drafts['lib-ready'].sourcePaths, [' /mnt/movies ', '  ', '/mnt/movies2']);

  // Select compatible selects ready + review, leaves blocked/duplicate unselected, keeps edited paths
  drafts = selectCompatibleOnly(items, drafts);
  const summary = summarizePreviewSelection(items, drafts);
  assert.equal(summary.selectedCount, 2);
  assert.equal(summary.selectedCompatible, 2);
  assert.equal(summary.selectedSettingsOnly, 0);
  assert.equal(isItemImportable(items[2], drafts['lib-blocked-one']), false);

  const applyItems = buildApplyItems(items, drafts);
  assert.deepEqual(applyItems[0], {
    id: 'lib-ready',
    sourcePaths: ['/mnt/movies', '/mnt/movies2'],
    cacheDir: '/mnt/cache',
    outputDir: null,
    settingsOnly: false,
  });

  // Path modification tracking & reset
  assert.equal(arePathsModified(items[0], drafts['lib-ready']), true);
  drafts['lib-ready'] = resetItemPaths(items[0], drafts['lib-ready']);
  assert.equal(arePathsModified(items[0], drafts['lib-ready']), false);
});

test('validates edited paths on selected libraries', () => {
  const items = sampleItems();
  const drafts = createInitialSelectionState(items);
  drafts['lib-ready'] = {
    ...drafts['lib-ready'],
    sourcePaths: ['   '],
    cacheDir: '',
  };
  const errors = validateSelectedItemPaths(drafts['lib-ready'], false);
  assert.equal(errors.length, 2);
  const summary = summarizePreviewSelection(items, drafts);
  assert.deepEqual(summary.invalidSelectedIds, ['lib-ready']);
});

test('validates 32 MiB raw upload limit and encodes base64 without data URL prefix', () => {
  assert.ok(validateTdarrUploadSize(0));
  assert.equal(validateTdarrUploadSize(1024), null);
  assert.equal(validateTdarrUploadSize(TDARR_MAX_UPLOAD_BYTES), null);
  assert.ok(validateTdarrUploadSize(TDARR_MAX_UPLOAD_BYTES + 1));

  // Multi-chunk binary payload (> 24 KiB chunk boundary + remainder)
  const payload = new Uint8Array(60_005);
  for (let i = 0; i < payload.length; i++) {
    payload[i] = (i * 31 + 7) & 0xff;
  }
  const encoded = bytesToBase64(payload);
  assert.equal(encoded.startsWith('data:'), false);
  assert.equal(encoded, Buffer.from(payload).toString('base64'));
});

test('recognizes #tdarr-import hash, enforces admin/open mode, tracks token TTL, and extracts server errors', () => {
  assert.equal(isTdarrImportHash(TDARR_IMPORT_HASH), true);
  assert.equal(isTdarrImportHash('#tdarr-import-other'), false);
  assert.equal(isTdarrImportHash(''), false);

  assert.equal(canAccessTdarrImport(null), false);
  assert.equal(
    canAccessTdarrImport({ authEnabled: false, hasUsers: false, authenticated: false, user: null }),
    true,
  );
  assert.equal(
    canAccessTdarrImport({
      authEnabled: true,
      hasUsers: true,
      authenticated: true,
      user: { id: '1', username: 'admin', role: 'admin', createdAt: '', updatedAt: '' },
    }),
    true,
  );
  assert.equal(
    canAccessTdarrImport({
      authEnabled: true,
      hasUsers: true,
      authenticated: true,
      user: { id: '2', username: 'op', role: 'operator', createdAt: '', updatedAt: '' },
    }),
    false,
  );
  assert.equal(
    canAccessTdarrImport({
      authEnabled: true,
      hasUsers: true,
      authenticated: false,
      user: null,
    }),
    false,
  );

  const loadedAt = 1_000_000;
  assert.equal(getTokenRemainingMs(loadedAt, loadedAt), TDARR_TOKEN_TTL_MS);
  assert.equal(getTokenRemainingMs(loadedAt, loadedAt + TDARR_TOKEN_TTL_MS + 1000), 0);

  assert.equal(
    extractApiErrorMessage(409, JSON.stringify({ error: 'Library was modified since import' })),
    'Library was modified since import',
  );
  assert.equal(
    extractApiErrorMessage(400, JSON.stringify({ message: 'Preview token expired' })),
    'Preview token expired',
  );
  assert.equal(
    extractApiErrorMessage(502, 'Bad Gateway from upstream proxy'),
    'Bad Gateway from upstream proxy',
  );
  assert.equal(extractApiErrorMessage(500, '', 'Internal Server Error'), 'HTTP 500 Internal Server Error');
});

test('folder-to-folder imports require a mapped output even if the source omitted it', () => {
  const item = { ...sampleItems()[0], requiresOutput: true };
  const drafts = createInitialSelectionState([item]);
  for (const path of ['', '  ']) {
    drafts[item.id].outputDir = path;
    assert.deepEqual(summarizePreviewSelection([item], drafts).invalidSelectedIds, [item.id]);
  }
  drafts[item.id].outputDir = '/export';
  assert.deepEqual(summarizePreviewSelection([item], drafts).invalidSelectedIds, []);
  assert.equal(buildApplyItems([item], drafts)[0].outputDir, '/export');
});

test('refresh preserves directory mappings and selections for matching IDs without unsafe auto-selection', () => {
  const prevItems = sampleItems();
  const prevDrafts = createInitialSelectionState(prevItems);

  // User customizes Movies paths and keeps it selected, deselects TV Shows while editing its paths,
  // opts into Anime (1 blocker), and opts into 1 of 2 blockers on 4K Remux.
  prevDrafts['lib-ready'] = {
    ...prevDrafts['lib-ready'],
    sourcePaths: ['/mnt/helm/movies', '/mnt/helm/movies-4k'],
    cacheDir: '/mnt/helm/cache/movies',
    outputDir: '/mnt/helm/out/movies',
  };
  prevDrafts['lib-review'] = {
    ...toggleCompatibleSelection(prevItems[1], prevDrafts['lib-review']),
    sourcePaths: ['/mnt/helm/tv'],
    cacheDir: '/mnt/helm/cache/tv',
    outputDir: '',
  };
  prevDrafts['lib-blocked-one'] = {
    ...toggleBlockerOptIn(prevItems[2], prevDrafts['lib-blocked-one'], 0),
    sourcePaths: ['/mnt/helm/anime'],
    cacheDir: '/mnt/helm/cache/anime',
  };
  prevDrafts['lib-blocked-multi'] = {
    ...toggleBlockerOptIn(prevItems[3], prevDrafts['lib-blocked-multi'], 0),
    sourcePaths: ['/mnt/helm/4k'],
    cacheDir: '/mnt/helm/cache/4k',
  };

  // Refresh returns:
  // - Movies: unchanged compatible -> keep paths & selected=true
  // - TV Shows: unchanged compatible -> keep paths & selected=false
  // - Anime: same blocker -> keep paths, acknowledgment [0], selected=true
  // - 4K Remux: blocker text changed -> keep paths, reset acknowledgments & selected=false
  // - Existing Movies: no longer duplicate -> do NOT silently select
  // - Brand new compatible library -> do NOT silently select
  const nextItems = [
    { ...prevItems[0] },
    { ...prevItems[1] },
    { ...prevItems[2] },
    {
      ...prevItems[3],
      blockers: ['Custom JavaScript plugin', 'New unsupported flow step'],
    },
    {
      ...prevItems[4],
      duplicate: false,
      blockers: [],
    },
    {
      id: 'lib-new',
      name: 'Documentaries',
      sourcePaths: ['/media/docs'],
      cacheDir: '/cache/docs',
      outputDir: null,
      warnings: [],
      blockers: [],
      duplicate: false,
      processing: true,
    },
  ];

  const merged = reconcileDraftsOnRefresh(prevItems, nextItems, prevDrafts);

  // Movies kept edited paths and selection
  assert.deepEqual(merged['lib-ready'].sourcePaths, ['/mnt/helm/movies', '/mnt/helm/movies-4k']);
  assert.equal(merged['lib-ready'].cacheDir, '/mnt/helm/cache/movies');
  assert.equal(merged['lib-ready'].outputDir, '/mnt/helm/out/movies');
  assert.equal(isItemImportable(nextItems[0], merged['lib-ready']), true);

  // TV Shows kept edited paths and deselection
  assert.deepEqual(merged['lib-review'].sourcePaths, ['/mnt/helm/tv']);
  assert.equal(merged['lib-review'].cacheDir, '/mnt/helm/cache/tv');
  assert.equal(merged['lib-review'].outputDir, '');
  assert.equal(isItemImportable(nextItems[1], merged['lib-review']), false);

  // Anime kept edited paths and unchanged blocker opt-in
  assert.deepEqual(merged['lib-blocked-one'].sourcePaths, ['/mnt/helm/anime']);
  assert.deepEqual(merged['lib-blocked-one'].acknowledgedBlockers, [0]);
  assert.equal(isItemImportable(nextItems[2], merged['lib-blocked-one']), true);

  // 4K Remux kept edited paths, but changed blockers reset acknowledgments & selection
  assert.deepEqual(merged['lib-blocked-multi'].sourcePaths, ['/mnt/helm/4k']);
  assert.deepEqual(merged['lib-blocked-multi'].acknowledgedBlockers, []);
  assert.equal(merged['lib-blocked-multi'].selected, false);
  assert.equal(isItemImportable(nextItems[3], merged['lib-blocked-multi']), false);

  // Previously duplicate item that became available is not silently selected
  assert.equal(merged['lib-dup'].selected, false);
  assert.equal(isItemImportable(nextItems[4], merged['lib-dup']), false);

  // Newly appeared library is not silently selected
  assert.deepEqual(merged['lib-new'].sourcePaths, ['/media/docs']);
  assert.equal(merged['lib-new'].selected, false);
  assert.equal(isItemImportable(nextItems[5], merged['lib-new']), false);
});

test('refresh clears selection when item becomes duplicate, gains blockers, or drops blockers from settings-only', () => {
  const prevItems = sampleItems();
  const prevDrafts = createInitialSelectionState(prevItems);
  prevDrafts['lib-blocked-one'] = toggleBlockerOptIn(prevItems[2], prevDrafts['lib-blocked-one'], 0);
  assert.equal(isItemImportable(prevItems[2], prevDrafts['lib-blocked-one']), true);

  const nextItems = [
    // Movies became a duplicate (e.g., imported in another tab)
    { ...prevItems[0], duplicate: true },
    // TV Shows gained a blocker
    { ...prevItems[1], blockers: ['New custom plugin added'] },
    // Anime had its blocker removed (previously opted into settings-only, not active processing)
    { ...prevItems[2], blockers: [] },
  ];

  const merged = reconcileDraftsOnRefresh(prevItems, nextItems, prevDrafts);

  assert.equal(merged['lib-ready'].selected, false);
  assert.deepEqual(merged['lib-ready'].acknowledgedBlockers, []);
  assert.equal(isItemImportable(nextItems[0], merged['lib-ready']), false);

  assert.equal(merged['lib-review'].selected, false);
  assert.deepEqual(merged['lib-review'].acknowledgedBlockers, []);
  assert.equal(isItemImportable(nextItems[1], merged['lib-review']), false);

  assert.equal(merged['lib-blocked-one'].selected, false);
  assert.deepEqual(merged['lib-blocked-one'].acknowledgedBlockers, []);
  assert.equal(isItemImportable(nextItems[2], merged['lib-blocked-one']), false);

  // Removed items are not retained in merged drafts
  assert.equal('lib-blocked-multi' in merged, false);
  assert.equal('lib-dup' in merged, false);
});
