import test from 'node:test';
import assert from 'node:assert/strict';
import { DialogStack } from '../src/lib/dialogStack.ts';

function createFocusTracker() {
  let active = null;
  const makeEl = (name, opts = {}) => {
    const el = {
      name,
      isConnected: opts.isConnected ?? true,
      focus() {
        active = el;
      },
    };
    return el;
  };
  const makeDialog = (name, children) => {
    const dialog = {
      name,
      isConnected: true,
      focus() {
        active = dialog;
      },
      contains(target) {
        return target === dialog || children.includes(target);
      },
    };
    return dialog;
  };
  return {
    getActive: () => active,
    setActive: (el) => {
      active = el;
    },
    makeEl,
    makeDialog,
  };
}

function keyEvent(key, shiftKey = false) {
  let prevented = false;
  return {
    key,
    shiftKey,
    preventDefault() {
      prevented = true;
    },
    get prevented() {
      return prevented;
    },
  };
}

test('stacked nested dialog owns Tab, Shift+Tab, Escape, and restores focus to parent trigger on close', () => {
  const tracker = createFocusTracker();
  const stack = new DialogStack();

  const pageTrigger = tracker.makeEl('open-import-btn');
  tracker.setActive(pageTrigger);

  // Parent modal (TdarrImportModal)
  const parentClose = tracker.makeEl('parent-close');
  const parentBrowse = tracker.makeEl('parent-browse');
  const parentApply = tracker.makeEl('parent-apply');
  const parentFocusables = [parentClose, parentBrowse, parentApply];
  const parentDialog = tracker.makeDialog('import-modal', parentFocusables);
  let parentClosed = 0;

  const parentId = stack.push({
    getDialog: () => parentDialog,
    getFocusables: () => parentFocusables,
    onClose: () => {
      parentClosed += 1;
    },
    previousFocus: tracker.getActive(),
  });

  // Opening parent focuses its first control
  assert.equal(tracker.getActive(), parentClose);

  // User navigates to the Browse button inside parent and opens nested picker
  tracker.setActive(parentBrowse);

  const pickerClose = tracker.makeEl('picker-close');
  const pickerInput = tracker.makeEl('picker-input');
  const pickerUse = tracker.makeEl('picker-use');
  const pickerFocusables = [pickerClose, pickerInput, pickerUse];
  const pickerDialog = tracker.makeDialog('directory-picker', pickerFocusables);
  let pickerClosed = 0;

  const pickerId = stack.push({
    getDialog: () => pickerDialog,
    getFocusables: () => pickerFocusables,
    onClose: () => {
      pickerClosed += 1;
    },
    previousFocus: tracker.getActive(),
  });

  assert.equal(stack.isTop(pickerId), true);
  assert.equal(stack.isTop(parentId), false);
  assert.equal(tracker.getActive(), pickerClose);

  // Tab from middle of picker does not hijack native browser tabbing to parent
  tracker.setActive(pickerInput);
  const midTab = keyEvent('Tab');
  assert.equal(stack.handleKeyDown(midTab, tracker.getActive()), false);
  assert.equal(midTab.prevented, false);
  assert.equal(tracker.getActive(), pickerInput);

  // Tab from last picker focusable wraps to first picker focusable (never parent)
  tracker.setActive(pickerUse);
  const wrapForward = keyEvent('Tab');
  assert.equal(stack.handleKeyDown(wrapForward, tracker.getActive()), true);
  assert.equal(wrapForward.prevented, true);
  assert.equal(tracker.getActive(), pickerClose);

  // Shift+Tab from first picker focusable wraps to last picker focusable (never parent)
  const wrapBackward = keyEvent('Tab', true);
  assert.equal(stack.handleKeyDown(wrapBackward, tracker.getActive()), true);
  assert.equal(wrapBackward.prevented, true);
  assert.equal(tracker.getActive(), pickerUse);

  // If focus drops outside picker (e.g., clicked directory unmounted), Tab pulls it back into picker
  tracker.setActive(null);
  const recoverTab = keyEvent('Tab');
  assert.equal(stack.handleKeyDown(recoverTab, tracker.getActive()), true);
  assert.equal(recoverTab.prevented, true);
  assert.equal(tracker.getActive(), pickerClose);

  // Escape closes ONLY the nested picker, leaving parent untouched
  const escPicker = keyEvent('Escape');
  assert.equal(stack.handleKeyDown(escPicker, tracker.getActive()), true);
  assert.equal(escPicker.prevented, true);
  assert.equal(pickerClosed, 1);
  assert.equal(parentClosed, 0);

  // Closing picker restores focus to parent's Browse button and returns ownership to parent
  stack.remove(pickerId);
  assert.equal(stack.isTop(parentId), true);
  assert.equal(tracker.getActive(), parentBrowse);

  // Parent now handles Tab wrapping and Escape again
  tracker.setActive(parentApply);
  const parentTab = keyEvent('Tab');
  assert.equal(stack.handleKeyDown(parentTab, tracker.getActive()), true);
  assert.equal(parentTab.prevented, true);
  assert.equal(tracker.getActive(), parentClose);

  const escParent = keyEvent('Escape');
  assert.equal(stack.handleKeyDown(escParent, tracker.getActive()), true);
  assert.equal(escParent.prevented, true);
  assert.equal(parentClosed, 1);

  stack.remove(parentId);
  assert.equal(stack.size(), 0);
  assert.equal(tracker.getActive(), pageTrigger);
});

test('falls back to parent focusable when previousFocus detached, and traps empty dialogs', () => {
  const tracker = createFocusTracker();
  const stack = new DialogStack();

  const parentFirst = tracker.makeEl('parent-first');
  const detachedTrigger = tracker.makeEl('detached-trigger', { isConnected: false });
  const parentDialog = tracker.makeDialog('parent', [parentFirst]);

  const parentId = stack.push({
    getDialog: () => parentDialog,
    getFocusables: () => [parentFirst],
    onClose: () => {},
    previousFocus: null,
  });

  tracker.setActive(detachedTrigger);
  const emptyChildDialog = tracker.makeDialog('empty-child', []);
  const childId = stack.push({
    getDialog: () => emptyChildDialog,
    getFocusables: () => [],
    onClose: () => {},
    previousFocus: detachedTrigger,
  });

  // Empty dialog focuses itself on open and on Tab
  assert.equal(tracker.getActive(), emptyChildDialog);
  tracker.setActive(null);
  const tabOnEmpty = keyEvent('Tab');
  assert.equal(stack.handleKeyDown(tabOnEmpty, tracker.getActive()), true);
  assert.equal(tabOnEmpty.prevented, true);
  assert.equal(tracker.getActive(), emptyChildDialog);

  // Removing child when previousFocus is detached falls back to parent's first focusable
  stack.remove(childId);
  assert.equal(stack.isTop(parentId), true);
  assert.equal(tracker.getActive(), parentFirst);

  stack.remove(parentId);
});
