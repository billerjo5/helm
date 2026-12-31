import type {
  AuthStatusResponse,
  TdarrApplyItem,
  TdarrPreviewItem,
} from '../types/helm';

export const TDARR_IMPORT_HASH = '#tdarr-import';
export const TDARR_MAX_UPLOAD_BYTES = 32 * 1024 * 1024; // 32 MiB raw
export const TDARR_TOKEN_TTL_MS = 15 * 60 * 1000; // 15 minutes

export type TdarrItemCategory = 'ready' | 'review' | 'blocked' | 'duplicate';

export interface TdarrItemDraft {
  id: string;
  selected: boolean;
  acknowledgedBlockers: number[];
  sourcePaths: string[];
  cacheDir: string;
  outputDir: string;
}

export interface TdarrSelectionSummary {
  total: number;
  ready: number;
  review: number;
  blocked: number;
  duplicate: number;
  selectedCount: number;
  selectedCompatible: number;
  selectedSettingsOnly: number;
  invalidSelectedIds: string[];
}

export function isTdarrImportHash(hash: string): boolean {
  return hash.trim() === TDARR_IMPORT_HASH;
}

export function canAccessTdarrImport(authStatus?: AuthStatusResponse | null): boolean {
  if (!authStatus) return false;
  if (authStatus.authEnabled === false) return true;
  return Boolean(authStatus.authenticated) && authStatus.user?.role === 'admin';
}

export function validateTdarrUploadSize(byteLength: number): string | null {
  if (!Number.isFinite(byteLength) || byteLength <= 0) {
    return 'The selected file is empty.';
  }
  if (byteLength > TDARR_MAX_UPLOAD_BYTES) {
    const mb = (byteLength / (1024 * 1024)).toFixed(1);
    return `File is ${mb} MiB, which exceeds the 32 MiB raw upload limit.`;
  }
  return null;
}

/**
 * Encodes raw bytes to standard base64 without any data URL prefix.
 * Processes 24 KiB chunks (a multiple of 3 bytes) to avoid call-stack limits
 * and intermediate padding characters on files up to 32 MiB.
 */
export function bytesToBase64(bytes: Uint8Array): string {
  if (bytes.length === 0) return '';
  const chunkSize = 3 * 8192; // 24 KiB, exact multiple of 3
  const parts: string[] = [];
  for (let offset = 0; offset < bytes.length; offset += chunkSize) {
    const end = Math.min(offset + chunkSize, bytes.length);
    let binary = '';
    for (let i = offset; i < end; i++) {
      binary += String.fromCharCode(bytes[i]);
    }
    parts.push(btoa(binary));
  }
  return parts.join('');
}

export function extractApiErrorMessage(
  status: number,
  bodyText: string,
  statusText?: string,
): string {
  const trimmed = bodyText.trim();
  if (trimmed) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (parsed && typeof parsed === 'object') {
        const record = parsed as Record<string, unknown>;
        if (typeof record.error === 'string' && record.error.trim()) {
          return record.error.trim();
        }
        if (
          record.error &&
          typeof record.error === 'object' &&
          typeof (record.error as Record<string, unknown>).message === 'string' &&
          ((record.error as Record<string, unknown>).message as string).trim()
        ) {
          return ((record.error as Record<string, unknown>).message as string).trim();
        }
        if (typeof record.message === 'string' && record.message.trim()) {
          return record.message.trim();
        }
        if (typeof record.detail === 'string' && record.detail.trim()) {
          return record.detail.trim();
        }
      }
    } catch {
      // Plain text error response from server or proxy
    }
    return trimmed.slice(0, 500);
  }
  return statusText?.trim() ? `HTTP ${status} ${statusText.trim()}` : `HTTP ${status}`;
}

export function classifyTdarrItem(item: TdarrPreviewItem): TdarrItemCategory {
  if (item.duplicate) return 'duplicate';
  if (item.blockers.length > 0) return 'blocked';
  if (item.warnings.length > 0) return 'review';
  return 'ready';
}

export function isItemSettingsOnly(item: TdarrPreviewItem): boolean {
  return !item.duplicate && item.blockers.length > 0;
}

export function createInitialSelectionState(
  items: TdarrPreviewItem[],
): Record<string, TdarrItemDraft> {
  const state: Record<string, TdarrItemDraft> = {};
  for (const item of items) {
    const category = classifyTdarrItem(item);
    const compatible = category === 'ready' || category === 'review';
    state[item.id] = {
      id: item.id,
      selected: compatible,
      acknowledgedBlockers: [],
      sourcePaths: item.sourcePaths.length > 0 ? [...item.sourcePaths] : [''],
      cacheDir: item.cacheDir,
      outputDir: item.outputDir ?? '',
    };
  }
  return state;
}

function areBlockersEqual(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (a[i] !== b[i]) return false;
  }
  return true;
}

export function reconcileDraftsOnRefresh(
  previousItems: readonly TdarrPreviewItem[],
  nextItems: readonly TdarrPreviewItem[],
  previousDrafts: Readonly<Record<string, TdarrItemDraft>>,
): Record<string, TdarrItemDraft> {
  const prevItemsById = new Map<string, TdarrPreviewItem>();
  for (const item of previousItems) {
    prevItemsById.set(item.id, item);
  }

  const nextState: Record<string, TdarrItemDraft> = {};
  for (const item of nextItems) {
    const prevDraft = previousDrafts[item.id];
    const prevItem = prevItemsById.get(item.id);

    if (!prevDraft || !prevItem) {
      // Never silently auto-select new libraries discovered during a refresh.
      nextState[item.id] = {
        id: item.id,
        selected: false,
        acknowledgedBlockers: [],
        sourcePaths: item.sourcePaths.length > 0 ? [...item.sourcePaths] : [''],
        cacheDir: item.cacheDir,
        outputDir: item.outputDir ?? '',
      };
      continue;
    }

    const preservedPaths = {
      sourcePaths:
        prevDraft.sourcePaths.length > 0
          ? [...prevDraft.sourcePaths]
          : item.sourcePaths.length > 0
            ? [...item.sourcePaths]
            : [''],
      cacheDir: prevDraft.cacheDir,
      outputDir: prevDraft.outputDir,
    };

    if (item.duplicate) {
      nextState[item.id] = {
        id: item.id,
        selected: false,
        acknowledgedBlockers: [],
        ...preservedPaths,
      };
      continue;
    }

    if (item.blockers.length > 0) {
      const sameBlockers =
        !prevItem.duplicate && areBlockersEqual(prevItem.blockers, item.blockers);
      const acknowledgedBlockers = sameBlockers
        ? Array.from(
            new Set(
              prevDraft.acknowledgedBlockers.filter(
                (idx) => Number.isInteger(idx) && idx >= 0 && idx < item.blockers.length,
              ),
            ),
          ).sort((a, b) => a - b)
        : [];
      nextState[item.id] = {
        id: item.id,
        selected: acknowledgedBlockers.length === item.blockers.length,
        acknowledgedBlockers,
        ...preservedPaths,
      };
      continue;
    }

    const wasCompatible = !prevItem.duplicate && prevItem.blockers.length === 0;
    nextState[item.id] = {
      id: item.id,
      selected: wasCompatible ? Boolean(prevDraft.selected) : false,
      acknowledgedBlockers: [],
      ...preservedPaths,
    };
  }
  return nextState;
}

export function isItemImportable(
  item: TdarrPreviewItem,
  draft: TdarrItemDraft | undefined,
): boolean {
  if (!draft || item.duplicate) return false;
  if (item.blockers.length > 0) {
    const unique = new Set(
      draft.acknowledgedBlockers.filter(
        (idx) => Number.isInteger(idx) && idx >= 0 && idx < item.blockers.length,
      ),
    );
    return unique.size === item.blockers.length;
  }
  return draft.selected;
}

export function toggleCompatibleSelection(
  item: TdarrPreviewItem,
  draft: TdarrItemDraft,
): TdarrItemDraft {
  const category = classifyTdarrItem(item);
  if (category === 'duplicate' || category === 'blocked') {
    return draft;
  }
  return { ...draft, selected: !draft.selected };
}

export function toggleBlockerOptIn(
  item: TdarrPreviewItem,
  draft: TdarrItemDraft,
  blockerIndex: number,
): TdarrItemDraft {
  if (item.duplicate || item.blockers.length === 0) return draft;
  if (!Number.isInteger(blockerIndex) || blockerIndex < 0 || blockerIndex >= item.blockers.length) {
    return draft;
  }
  const nextSet = new Set(
    draft.acknowledgedBlockers.filter(
      (idx) => Number.isInteger(idx) && idx >= 0 && idx < item.blockers.length,
    ),
  );
  if (nextSet.has(blockerIndex)) {
    nextSet.delete(blockerIndex);
  } else {
    nextSet.add(blockerIndex);
  }
  const acknowledgedBlockers = Array.from(nextSet).sort((a, b) => a - b);
  return {
    ...draft,
    acknowledgedBlockers,
    selected: acknowledgedBlockers.length === item.blockers.length,
  };
}

export function selectCompatibleOnly(
  items: TdarrPreviewItem[],
  drafts: Record<string, TdarrItemDraft>,
): Record<string, TdarrItemDraft> {
  const next: Record<string, TdarrItemDraft> = {};
  for (const item of items) {
    const current = drafts[item.id] ?? createInitialSelectionState([item])[item.id];
    const category = classifyTdarrItem(item);
    const compatible = category === 'ready' || category === 'review';
    next[item.id] = {
      ...current,
      selected: compatible,
      acknowledgedBlockers: [],
    };
  }
  return next;
}

export function clearAllSelections(
  items: TdarrPreviewItem[],
  drafts: Record<string, TdarrItemDraft>,
): Record<string, TdarrItemDraft> {
  const next: Record<string, TdarrItemDraft> = {};
  for (const item of items) {
    const current = drafts[item.id] ?? createInitialSelectionState([item])[item.id];
    next[item.id] = {
      ...current,
      selected: false,
      acknowledgedBlockers: [],
    };
  }
  return next;
}

export function resetItemPaths(
  item: TdarrPreviewItem,
  draft: TdarrItemDraft,
): TdarrItemDraft {
  return {
    ...draft,
    sourcePaths: item.sourcePaths.length > 0 ? [...item.sourcePaths] : [''],
    cacheDir: item.cacheDir,
    outputDir: item.outputDir ?? '',
  };
}

export function arePathsModified(
  item: TdarrPreviewItem,
  draft: TdarrItemDraft,
): boolean {
  const origSources = item.sourcePaths.map((s) => s.trim()).filter(Boolean);
  const currSources = draft.sourcePaths.map((s) => s.trim()).filter(Boolean);
  if (origSources.length !== currSources.length) return true;
  for (let i = 0; i < origSources.length; i++) {
    if (origSources[i] !== currSources[i]) return true;
  }
  if (item.cacheDir.trim() !== draft.cacheDir.trim()) return true;
  if ((item.outputDir ?? '').trim() !== draft.outputDir.trim()) return true;
  return false;
}

export function validateSelectedItemPaths(draft: TdarrItemDraft, requiresOutput: boolean): string[] {
  const errors: string[] = [];
  const sources = draft.sourcePaths.map((s) => s.trim()).filter(Boolean);
  if (sources.length === 0) {
    errors.push('At least one source directory is required.');
  }
  if (!draft.cacheDir.trim()) {
    errors.push('Cache directory is required.');
  }
  if (requiresOutput && !draft.outputDir.trim()) {
    errors.push('Folder-to-folder conversion requires a separate output directory.');
  }
  return errors;
}

export function buildApplyItems(
  items: TdarrPreviewItem[],
  drafts: Record<string, TdarrItemDraft>,
): TdarrApplyItem[] {
  const result: TdarrApplyItem[] = [];
  for (const item of items) {
    const draft = drafts[item.id];
    if (!isItemImportable(item, draft)) continue;
    const sourcePaths = draft.sourcePaths.map((s) => s.trim()).filter(Boolean);
    const cacheDir = draft.cacheDir.trim();
    const outputTrimmed = draft.outputDir.trim();
    result.push({
      id: item.id,
      sourcePaths,
      cacheDir,
      outputDir: outputTrimmed ? outputTrimmed : null,
      settingsOnly: isItemSettingsOnly(item),
    });
  }
  return result;
}

export function summarizePreviewSelection(
  items: TdarrPreviewItem[],
  drafts: Record<string, TdarrItemDraft>,
): TdarrSelectionSummary {
  let ready = 0;
  let review = 0;
  let blocked = 0;
  let duplicate = 0;
  let selectedCount = 0;
  let selectedCompatible = 0;
  let selectedSettingsOnly = 0;
  const invalidSelectedIds: string[] = [];

  for (const item of items) {
    const category = classifyTdarrItem(item);
    if (category === 'ready') ready += 1;
    else if (category === 'review') review += 1;
    else if (category === 'blocked') blocked += 1;
    else duplicate += 1;

    const draft = drafts[item.id];
    if (isItemImportable(item, draft)) {
      selectedCount += 1;
      if (isItemSettingsOnly(item)) selectedSettingsOnly += 1;
      else selectedCompatible += 1;
      if (draft && validateSelectedItemPaths(draft, item.requiresOutput).length > 0) {
        invalidSelectedIds.push(item.id);
      }
    }
  }

  return {
    total: items.length,
    ready,
    review,
    blocked,
    duplicate,
    selectedCount,
    selectedCompatible,
    selectedSettingsOnly,
    invalidSelectedIds,
  };
}

export function getTokenRemainingMs(loadedAtMs: number, nowMs: number = Date.now()): number {
  return Math.max(0, loadedAtMs + TDARR_TOKEN_TTL_MS - nowMs);
}

export function formatUploadSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}
