export interface FocusableElementLike {
  focus: () => void;
  isConnected?: boolean;
}

export interface DialogContainerLike<T extends FocusableElementLike = FocusableElementLike>
  extends FocusableElementLike {
  contains: (target: T | null) => boolean;
}

export interface DialogKeyboardEventLike {
  key: string;
  shiftKey: boolean;
  preventDefault: () => void;
}

export interface DialogRegistration<T extends FocusableElementLike = FocusableElementLike> {
  getDialog: () => DialogContainerLike<T> | null;
  getFocusables: () => T[];
  onClose: () => void;
  previousFocus: T | null;
}

interface DialogStackEntry<T extends FocusableElementLike = FocusableElementLike>
  extends DialogRegistration<T> {
  id: number;
}

export class DialogStack<T extends FocusableElementLike = FocusableElementLike> {
  private stack: DialogStackEntry<T>[] = [];
  private nextId = 1;

  size(): number {
    return this.stack.length;
  }

  top(): DialogStackEntry<T> | undefined {
    return this.stack[this.stack.length - 1];
  }

  isTop(id: number): boolean {
    return this.top()?.id === id;
  }

  push(entry: DialogRegistration<T>): number {
    const id = this.nextId++;
    this.stack.push({ id, ...entry });
    const initial = entry.getFocusables()[0] ?? entry.getDialog();
    initial?.focus();
    return id;
  }

  remove(id: number): void {
    const idx = this.stack.findIndex((entry) => entry.id === id);
    if (idx === -1) return;
    const wasTop = idx === this.stack.length - 1;
    const [removed] = this.stack.splice(idx, 1);

    if (!wasTop) {
      return;
    }

    const prev = removed.previousFocus;
    if (prev && prev.isConnected !== false && typeof prev.focus === 'function') {
      prev.focus();
      return;
    }

    const nextTop = this.top();
    if (nextTop) {
      const fallback = nextTop.getFocusables()[0] ?? nextTop.getDialog();
      fallback?.focus();
    }
  }

  handleKeyDown(
    event: DialogKeyboardEventLike,
    activeElement: T | null,
  ): boolean {
    const top = this.top();
    if (!top) return false;

    if (event.key === 'Escape') {
      event.preventDefault();
      top.onClose();
      return true;
    }

    if (event.key === 'Tab') {
      const dialog = top.getDialog();
      const focusables = top.getFocusables();
      if (focusables.length === 0) {
        event.preventDefault();
        dialog?.focus();
        return true;
      }
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const inside = Boolean(activeElement && dialog?.contains(activeElement));
      if (event.shiftKey) {
        if (!inside || activeElement === first) {
          event.preventDefault();
          last.focus();
          return true;
        }
        return false;
      }
      if (!inside || activeElement === last) {
        event.preventDefault();
        first.focus();
        return true;
      }
      return false;
    }

    return false;
  }
}

const browserDialogStack = new DialogStack<HTMLElement>();
let documentListenerAttached = false;

function handleDocumentKeyDown(event: KeyboardEvent) {
  browserDialogStack.handleKeyDown(
    event,
    document.activeElement as HTMLElement | null,
  );
}

export function registerBrowserDialog(entry: DialogRegistration<HTMLElement>): () => void {
  const id = browserDialogStack.push(entry);
  if (!documentListenerAttached && typeof document !== 'undefined') {
    document.addEventListener('keydown', handleDocumentKeyDown);
    documentListenerAttached = true;
  }
  return () => {
    browserDialogStack.remove(id);
    if (
      documentListenerAttached &&
      browserDialogStack.size() === 0 &&
      typeof document !== 'undefined'
    ) {
      document.removeEventListener('keydown', handleDocumentKeyDown);
      documentListenerAttached = false;
    }
  };
}
