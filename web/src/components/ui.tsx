import React from 'react';

export function Panel({
  children,
  className = '',
}: {
  children: React.ReactNode;
  className?: string;
}) {
  return (
    <div
      className={`rounded-xl border border-slate-800/80 bg-[#0d1119] shadow-[0_1px_0_rgba(255,255,255,0.03)_inset] ${className}`}
    >
      {children}
    </div>
  );
}

export function PanelHeader({
  title,
  subtitle,
  action,
  icon,
}: {
  title: React.ReactNode;
  subtitle?: React.ReactNode;
  action?: React.ReactNode;
  icon?: React.ReactNode;
}) {
  return (
    <div className="flex items-center justify-between gap-3 border-b border-slate-800/80 px-4 py-3">
      <div className="flex min-w-0 items-center gap-2.5">
        {icon && <div className="text-slate-400 shrink-0">{icon}</div>}
        <div className="min-w-0">
          <h2 className="truncate text-sm font-semibold text-slate-100 tracking-tight">{title}</h2>
          {subtitle && <p className="truncate text-xs text-slate-400 mt-0.5">{subtitle}</p>}
        </div>
      </div>
      {action && <div className="flex items-center gap-2 shrink-0">{action}</div>}
    </div>
  );
}

type BadgeVariant = 'neutral' | 'cyan' | 'emerald' | 'amber' | 'rose' | 'violet';

const BADGE_CLASSES: Record<BadgeVariant, string> = {
  neutral: 'bg-slate-800/90 text-slate-300 border-slate-700/70',
  cyan: 'bg-cyan-500/12 text-cyan-300 border-cyan-500/30',
  emerald: 'bg-emerald-500/12 text-emerald-300 border-emerald-500/30',
  amber: 'bg-amber-500/12 text-amber-300 border-amber-500/30',
  rose: 'bg-rose-500/12 text-rose-300 border-rose-500/30',
  violet: 'bg-violet-500/12 text-violet-300 border-violet-500/30',
};

export function Badge({
  children,
  variant = 'neutral',
  className = '',
}: {
  children: React.ReactNode;
  variant?: BadgeVariant;
  className?: string;
}) {
  return (
    <span
      className={`inline-flex items-center gap-1 rounded-md border px-2 py-0.5 text-[11px] font-medium leading-4 ${BADGE_CLASSES[variant]} ${className}`}
    >
      {children}
    </span>
  );
}

type ButtonVariant = 'primary' | 'secondary' | 'ghost' | 'danger' | 'emerald';

const BTN_CLASSES: Record<ButtonVariant, string> = {
  primary:
    'bg-cyan-500 text-slate-950 hover:bg-cyan-400 font-semibold border border-cyan-400/50 shadow-sm shadow-cyan-950/50',
  secondary:
    'bg-slate-800/90 text-slate-200 hover:bg-slate-700/90 border border-slate-700/80',
  ghost: 'bg-transparent text-slate-300 hover:bg-slate-800/70 hover:text-slate-100 border border-transparent',
  danger: 'bg-rose-500/15 text-rose-300 hover:bg-rose-500/25 border border-rose-500/35',
  emerald: 'bg-emerald-500/15 text-emerald-300 hover:bg-emerald-500/25 border border-emerald-500/35',
};

export function Button({
  children,
  variant = 'secondary',
  size = 'sm',
  className = '',
  ...props
}: React.ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: ButtonVariant;
  size?: 'xs' | 'sm' | 'md';
}) {
  const sizeClass =
    size === 'xs'
      ? 'px-2 py-1 text-[11px] gap-1'
      : size === 'md'
        ? 'px-3.5 py-2 text-sm gap-2'
        : 'px-2.5 py-1.5 text-xs gap-1.5';
  return (
    <button
      {...props}
      className={`inline-flex items-center justify-center rounded-lg font-medium transition-colors disabled:opacity-45 disabled:pointer-events-none cursor-pointer ${BTN_CLASSES[variant]} ${sizeClass} ${className}`}
    >
      {children}
    </button>
  );
}

export function Input({
  className = '',
  ...props
}: React.InputHTMLAttributes<HTMLInputElement>) {
  return (
    <input
      {...props}
      className={`w-full rounded-lg border border-slate-700/80 bg-[#080b11] px-2.5 py-1.5 text-xs text-slate-100 placeholder-slate-500 outline-none focus:border-cyan-500/70 focus:ring-1 focus:ring-cyan-500/30 transition-colors ${className}`}
    />
  );
}

export function Textarea({
  className = '',
  ...props
}: React.TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return (
    <textarea
      {...props}
      className={`w-full rounded-lg border border-slate-700/80 bg-[#080b11] px-2.5 py-1.5 text-xs text-slate-100 placeholder-slate-500 outline-none focus:border-cyan-500/70 focus:ring-1 focus:ring-cyan-500/30 transition-colors ${className}`}
    />
  );
}

export function Select({
  className = '',
  children,
  ...props
}: React.SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <select
      {...props}
      className={`w-full rounded-lg border border-slate-700/80 bg-[#080b11] px-2.5 py-1.5 text-xs text-slate-100 outline-none focus:border-cyan-500/70 focus:ring-1 focus:ring-cyan-500/30 transition-colors ${className}`}
    >
      {children}
    </select>
  );
}

export function Switch({
  checked,
  onChange,
  disabled,
  label,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  disabled?: boolean;
  label?: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className="inline-flex items-center gap-2 text-xs text-slate-200 disabled:opacity-50 cursor-pointer"
    >
      <span
        className={`relative inline-flex h-5 w-9 shrink-0 rounded-full border transition-colors ${
          checked
            ? 'border-cyan-400/50 bg-cyan-500/80'
            : 'border-slate-700 bg-slate-800'
        }`}
      >
        <span
          className={`inline-block h-3.5 w-3.5 transform rounded-full bg-white shadow transition-transform mt-0.5 ${
            checked ? 'translate-x-4.5' : 'translate-x-0.5'
          }`}
        />
      </span>
      {label && <span>{label}</span>}
    </button>
  );
}

export function EmptyState({
  icon,
  title,
  description,
  action,
}: {
  icon: React.ReactNode;
  title: string;
  description?: string;
  action?: React.ReactNode;
}) {
  return (
    <div className="flex flex-col items-center justify-center py-12 px-4 text-center">
      <div className="mb-3 rounded-xl border border-slate-800 bg-slate-900/80 p-3 text-slate-400">
        {icon}
      </div>
      <h3 className="text-sm font-medium text-slate-200">{title}</h3>
      {description && <p className="mt-1 max-w-md text-xs text-slate-400">{description}</p>}
      {action && <div className="mt-4">{action}</div>}
    </div>
  );
}

export function StatCard({
  label,
  value,
  sub,
  accent = 'slate',
  icon,
  onClick,
}: {
  label: string;
  value: React.ReactNode;
  sub?: React.ReactNode;
  accent?: 'cyan' | 'emerald' | 'amber' | 'rose' | 'violet' | 'slate';
  icon?: React.ReactNode;
  onClick?: () => void;
}) {
  const accentRing = {
    cyan: 'border-cyan-500/25 hover:border-cyan-500/45',
    emerald: 'border-emerald-500/25 hover:border-emerald-500/45',
    amber: 'border-amber-500/25 hover:border-amber-500/45',
    rose: 'border-rose-500/25 hover:border-rose-500/45',
    violet: 'border-violet-500/25 hover:border-violet-500/45',
    slate: 'border-slate-800/90 hover:border-slate-700',
  }[accent];

  const iconColor = {
    cyan: 'text-cyan-400',
    emerald: 'text-emerald-400',
    amber: 'text-amber-400',
    rose: 'text-rose-400',
    violet: 'text-violet-400',
    slate: 'text-slate-400',
  }[accent];

  return (
    <div
      onClick={onClick}
      className={`rounded-xl border bg-[#0d1119] px-3.5 py-3 transition-colors ${accentRing} ${
        onClick ? 'cursor-pointer' : ''
      }`}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="text-[11px] font-medium uppercase tracking-wider text-slate-400">
          {label}
        </span>
        {icon && <span className={iconColor}>{icon}</span>}
      </div>
      <div className="mt-1.5 text-xl font-semibold tracking-tight text-slate-100 tabular-nums">
        {value}
      </div>
      {sub && <div className="mt-0.5 text-[11px] text-slate-400 truncate">{sub}</div>}
    </div>
  );
}


const FOCUSABLE_SELECTOR =
  'a[href], button:not([disabled]), textarea:not([disabled]), input:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

export function Modal({
  open,
  onClose,
  title,
  maxWidth = 'max-w-lg',
  children,
}: {
  open: boolean;
  onClose: () => void;
  title: React.ReactNode;
  maxWidth?: string;
  children: React.ReactNode;
}) {
  const titleId = React.useId();
  const dialogRef = React.useRef<HTMLDivElement>(null);
  const onCloseRef = React.useRef(onClose);
  onCloseRef.current = onClose;

  React.useEffect(() => {
    if (!open) return;
    const prevFocused = document.activeElement as HTMLElement | null;
    const dialog = dialogRef.current;

    const getFocusables = () =>
      dialog
        ? Array.from(dialog.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
            (el) => el.offsetParent !== null,
          )
        : [];

    const initial = getFocusables()[0] ?? dialog;
    initial?.focus();

    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onCloseRef.current();
        return;
      }
      if (e.key === 'Tab') {
        const focusables = getFocusables();
        if (focusables.length === 0) {
          e.preventDefault();
          dialog?.focus();
          return;
        }
        const first = focusables[0];
        const last = focusables[focusables.length - 1];
        const active = document.activeElement as HTMLElement | null;
        if (e.shiftKey) {
          if (!active || active === first || !dialog?.contains(active)) {
            e.preventDefault();
            last.focus();
          }
        } else if (!active || active === last || !dialog?.contains(active)) {
          e.preventDefault();
          first.focus();
        }
      }
    };

    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('keydown', handleKeyDown);
      if (prevFocused && typeof prevFocused.focus === 'function') {
        prevFocused.focus();
      }
    };
  }, [open]);

  if (!open) return null;
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 backdrop-blur-sm p-4"
      onClick={onClose}
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className={`w-full ${maxWidth} max-h-[90vh] flex flex-col rounded-2xl border border-slate-800 bg-[#0d1119] shadow-2xl outline-none`}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center justify-between gap-3 border-b border-slate-800 px-4 py-3">
          <h3 id={titleId} className="text-sm font-semibold text-slate-100 truncate">
            {title}
          </h3>
          <button
            type="button"
            aria-label="Close dialog"
            onClick={onClose}
            className="rounded-md px-2 py-0.5 text-xs text-slate-400 hover:bg-slate-800 hover:text-slate-100 cursor-pointer"
          >
            ✕
          </button>
        </div>
        <div className="overflow-y-auto p-4">{children}</div>
      </div>
    </div>
  );
}
