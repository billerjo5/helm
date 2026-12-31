import React, { createContext, useCallback, useContext, useState } from 'react';
import { CheckCircle2, AlertTriangle, XCircle, Info, X } from 'lucide-react';

type ToastKind = 'success' | 'error' | 'info' | 'warn';

interface ToastItem {
  id: number;
  kind: ToastKind;
  title: string;
  detail?: string;
}

const positions = {
  'Bottom right': 'bottom-4 right-4',
  'Bottom center': 'bottom-4 left-1/2 -translate-x-1/2',
  'Bottom left': 'bottom-4 left-4',
  'Top right': 'top-4 right-4',
  'Top center': 'top-4 left-1/2 -translate-x-1/2',
  'Top left': 'top-4 left-4',
};
type ToastPosition = keyof typeof positions;
const defaultPosition = 'Bottom right';

interface ToastCtx {
  position: ToastPosition;
  move: (position: ToastPosition) => void;
  notify: (kind: ToastKind, title: string, detail?: string) => void;
}

const Ctx = createContext<ToastCtx>({ position: defaultPosition, move: () => {}, notify: () => {} });

export function ToastPositionPicker() {
  const {position, move, notify} = useToast();
  return (
    <label className="flex flex-wrap gap-3 items-center justify-between text-xs p-4">
      <span>Notification position on this browser</span>
      <select className="rounded-lg border border-slate-700 bg-field px-3 py-2 text-slate-100"
        value={position} onChange={e => {
          move(e.target.value as ToastPosition);
          notify('info', 'Notifications will appear here');
        }}>
        {Object.keys(positions).map(label => <option key={label}>{label}</option>)}
      </select>
    </label>
  );
}

export function ToastProvider({ children }: { children: React.ReactNode }) {
  const [position, setPosition] = useState<ToastPosition>(() => {
    try {
      const saved = localStorage.getItem('helm.notifications.position');
      if (saved && Object.prototype.hasOwnProperty.call(positions, saved)) return saved as ToastPosition;
    } catch { /* storage disabled */ }
    return defaultPosition;
  });
  const move = (next: ToastPosition) => {
    setPosition(next);
    try { localStorage.setItem('helm.notifications.position', next); } catch { /* session only */ }
  };
  const [items, setItems] = useState<ToastItem[]>([]);

  const notify = useCallback((kind: ToastKind, title: string, detail?: string) => {
    const id = Date.now() + Math.random();
    setItems((prev) => [...prev.slice(-4), { id, kind, title, detail }]);
    setTimeout(() => {
      setItems((prev) => prev.filter((x) => x.id !== id));
    }, 4500);
  }, []);

  const dismiss = (id: number) => setItems((prev) => prev.filter((x) => x.id !== id));

  return (
    <Ctx.Provider value={{ notify, position, move }}>
      {children}
      <div className={`fixed ${positions[position]} z-[70] flex flex-col gap-2 w-88 max-w-[calc(100vw-2rem)] pointer-events-none`}>
        {items.map((t) => {
          const Icon =
            t.kind === 'success'
              ? CheckCircle2
              : t.kind === 'error'
                ? XCircle
                : t.kind === 'warn'
                  ? AlertTriangle
                  : Info;
          const border =
            t.kind === 'success'
              ? 'border-emerald-500/40'
              : t.kind === 'error'
                ? 'border-rose-500/45'
                : t.kind === 'warn'
                  ? 'border-amber-500/40'
                  : 'border-cyan-500/40';
          const color =
            t.kind === 'success'
              ? 'text-emerald-400'
              : t.kind === 'error'
                ? 'text-rose-400'
                : t.kind === 'warn'
                  ? 'text-amber-400'
                  : 'text-cyan-400';

          return (
            <div
              key={t.id}
              role={t.kind === 'error' ? 'alert' : 'status'}
              className={`pointer-events-auto flex items-start gap-2.5 rounded-xl border ${border} bg-raised/95 backdrop-blur px-3.5 py-2.5 shadow-xl`}
            >
              <Icon className={`h-4 w-4 shrink-0 mt-0.5 ${color}`} />
              <div className="min-w-0 flex-1">
                <div className="text-xs font-semibold text-slate-100">{t.title}</div>
                {t.detail && (
                  <div className="mt-0.5 text-[11px] text-slate-400 break-words">{t.detail}</div>
                )}
              </div>
              <button
                aria-label="Dismiss notification"
                onClick={() => dismiss(t.id)}
                className="text-slate-500 hover:text-slate-300 cursor-pointer"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
          );
        })}
      </div>
    </Ctx.Provider>
  );
}

export function useToast() {
  return useContext(Ctx);
}
