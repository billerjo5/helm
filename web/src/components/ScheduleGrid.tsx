import { useState } from 'react';

const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'] as const;

export function defaultSchedule(): boolean[] {
  return Array.from({ length: 168 }, () => true);
}

export function isWithinSchedule(
  schedule?: boolean[] | null,
  serverSlot?: number,
): boolean {
  if (!schedule || schedule.length !== 168) return true;
  return serverSlot === undefined || (schedule[serverSlot] ?? true);
}

export function countActiveHours(schedule?: boolean[] | null): number {
  if (!schedule || schedule.length !== 168) return 168;
  return schedule.filter(Boolean).length;
}

interface ScheduleGridProps {
  value: boolean[];
  onChange: (next: boolean[]) => void;
  title?: string;
  description?: string;
  currentSlot?: number;
  timezoneLabel?: string;
}

export function ScheduleGrid({
  value,
  onChange,
  title,
  description,
  currentSlot,
  timezoneLabel,
}: ScheduleGridProps) {
  const sched = value.length === 168 ? value : defaultSchedule();
  const [dragVal, setDragVal] = useState<boolean | null>(null);
  const hasServerSlot =
    currentSlot !== undefined && currentSlot >= 0 && currentSlot < 168;
  const curDay = hasServerSlot ? Math.floor(currentSlot / 24) : -1;
  const curHour = hasServerSlot ? currentSlot % 24 : -1;

  const toggleCell = (idx: number, force?: boolean) => {
    const next = [...sched];
    next[idx] = force !== undefined ? force : !next[idx];
    onChange(next);
  };

  const applyPreset = (preset: 'all' | 'nights' | 'offpeak' | 'none') => {
    if (preset === 'all') {
      onChange(Array.from({ length: 168 }, () => true));
    } else if (preset === 'none') {
      onChange(Array.from({ length: 168 }, () => false));
    } else if (preset === 'nights') {
      onChange(
        Array.from({ length: 168 }, (_, idx) => {
          const h = idx % 24;
          return h >= 22 || h < 7;
        }),
      );
    } else if (preset === 'offpeak') {
      onChange(
        Array.from({ length: 168 }, (_, idx) => {
          const d = Math.floor(idx / 24);
          const h = idx % 24;
          if (d === 0 || d === 6) return h >= 23 || h < 9;
          return h >= 22 || h < 17;
        }),
      );
    }
  };

  const activeHours = sched.filter(Boolean).length;

  return (
    <div
      className="space-y-2.5 select-none"
      onMouseUp={() => setDragVal(null)}
      onMouseLeave={() => setDragVal(null)}
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          {title && <div className="text-xs font-medium text-slate-200">{title}</div>}
          {description && <div className="text-[11px] text-slate-400">{description}</div>}
        </div>
        <div className="flex flex-wrap items-center gap-1.5 text-[11px]">
          <span className="font-mono text-slate-400 mr-1">
            {activeHours}/168h active
            {timezoneLabel ? ` · Server ${timezoneLabel}` : ''}
          </span>
          <button
            type="button"
            onClick={() => applyPreset('all')}
            className="rounded border border-slate-700 bg-slate-800/80 px-2 py-0.5 text-slate-300 hover:border-cyan-500/50 hover:text-cyan-200"
          >
            24/7
          </button>
          <button
            type="button"
            onClick={() => applyPreset('nights')}
            className="rounded border border-slate-700 bg-slate-800/80 px-2 py-0.5 text-slate-300 hover:border-cyan-500/50 hover:text-cyan-200"
          >
            Nights (22-07)
          </button>
          <button
            type="button"
            onClick={() => applyPreset('offpeak')}
            className="rounded border border-slate-700 bg-slate-800/80 px-2 py-0.5 text-slate-300 hover:border-cyan-500/50 hover:text-cyan-200"
          >
            Off-Peak
          </button>
          <button
            type="button"
            onClick={() => applyPreset('none')}
            className="rounded border border-slate-700 bg-slate-800/80 px-2 py-0.5 text-slate-300 hover:border-amber-500/50 hover:text-amber-200"
          >
            Pause All
          </button>
        </div>
      </div>

      <div className="overflow-x-auto rounded-lg border border-slate-800 bg-slate-950/70 p-2.5">
        <div className="min-w-[540px] space-y-1">
          <div className="grid grid-cols-[36px_repeat(24,minmax(0,1fr))] gap-0.5 text-[9.5px] font-mono text-slate-500">
            <div />
            {Array.from({ length: 24 }, (_, h) => (
              <div
                key={h}
                className={`text-center ${h === curHour ? 'text-cyan-300 font-semibold' : ''}`}
              >
                {h.toString().padStart(2, '0')}
              </div>
            ))}
          </div>
          {DAYS.map((day, dIdx) => (
            <div
              key={day}
              className="grid grid-cols-[36px_repeat(24,minmax(0,1fr))] gap-0.5 items-center"
            >
              <button
                type="button"
                title={`Toggle all hours on ${day}`}
                onClick={() => {
                  const rowStart = dIdx * 24;
                  const allOn = sched.slice(rowStart, rowStart + 24).every(Boolean);
                  const next = [...sched];
                  for (let h = 0; h < 24; h++) next[rowStart + h] = !allOn;
                  onChange(next);
                }}
                className={`text-left text-[10.5px] font-mono hover:text-cyan-300 ${
                  dIdx === curDay ? 'text-cyan-300 font-semibold' : 'text-slate-400'
                }`}
              >
                {day}
              </button>
              {Array.from({ length: 24 }, (_, h) => {
                const idx = dIdx * 24 + h;
                const on = sched[idx];
                const isNow = dIdx === curDay && h === curHour;
                return (
                  <button
                    key={h}
                    type="button"
                    title={`${day} ${h.toString().padStart(2, '0')}:00 — ${on ? 'Active' : 'Paused'}`}
                    aria-label={`${day} ${h}:00`}
                    aria-pressed={on}
                    onClick={(e) => { if (e.detail === 0) toggleCell(idx); }}
                    onMouseDown={(e) => {
                      if (e.button !== 0) return;
                      e.preventDefault();
                      const nextVal = !on;
                      setDragVal(nextVal);
                      toggleCell(idx, nextVal);
                    }}
                    onMouseEnter={() => {
                      if (dragVal !== null) toggleCell(idx, dragVal);
                    }}
                    className={`h-5 rounded-[3px] transition-colors ${
                      on
                        ? 'bg-emerald-500/70 hover:bg-emerald-400'
                        : 'bg-slate-800/80 hover:bg-slate-700'
                    } ${isNow ? 'ring-1 ring-cyan-300 ring-offset-1 ring-offset-slate-950' : ''}`}
                  />
                );
              })}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
