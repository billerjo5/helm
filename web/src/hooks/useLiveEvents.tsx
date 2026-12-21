import React, { createContext, useContext, useEffect, useState } from 'react';
import { useQueryClient } from '@tanstack/react-query';
import type { LiveEvent, NodeMetrics } from '../types/helm';
import { apiUrl } from '../lib/runtime';

export interface LiveJobProgress {
  progressPct: number;
  fps: number;
  speed: number;
  etaSecs: number | null;
  currentStep: string;
}

export interface LiveScanState {
  running: boolean;
  scanned: number;
  added: number;
  message: string;
}

interface LiveContextValue {
  connected: boolean;
  jobProgress: Record<string, LiveJobProgress>;
  jobLogs: Record<string, string[]>;
  nodeMetrics: Record<string, NodeMetrics>;
  scanStates: Record<string, LiveScanState>;
}

const LiveCtx = createContext<LiveContextValue>({
  connected: false,
  jobProgress: {},
  jobLogs: {},
  nodeMetrics: {},
  scanStates: {},
});

export function LiveEventsProvider({ children }: { children: React.ReactNode }) {
  const qc = useQueryClient();
  const [connected, setConnected] = useState(false);
  const [jobProgress, setJobProgress] = useState<Record<string, LiveJobProgress>>({});
  const [jobLogs, setJobLogs] = useState<Record<string, string[]>>({});
  const [nodeMetrics, setNodeMetrics] = useState<Record<string, NodeMetrics>>({});
  const [scanStates, setScanStates] = useState<Record<string, LiveScanState>>({});

  useEffect(() => {
    let es: EventSource | null = null;
    let retryTimer: number | null = null;
    let disposed = false;

    const connect = () => {
      if (disposed) return;
      es = new EventSource(apiUrl('/api/v1/events'));

      es.onopen = () => {
        setConnected(true);
      };

      es.onerror = () => {
        setConnected(false);
        setNodeMetrics({});
        es?.close();
        if (!disposed) {
          retryTimer = window.setTimeout(connect, 2500);
        }
      };

      es.onmessage = (msg) => {
        if (!msg.data) return;
        try {
          const ev = JSON.parse(msg.data) as LiveEvent;
          switch (ev.type) {
            case 'job_started':
              qc.invalidateQueries({ queryKey: ['dashboard'] });
              qc.invalidateQueries({ queryKey: ['jobs'] });
              qc.invalidateQueries({ queryKey: ['files'] });
              break;
            case 'job_progress':
              setJobProgress((prev) => ({
                ...prev,
                [ev.job_id]: {
                  progressPct: ev.progress_pct,
                  fps: ev.fps,
                  speed: ev.speed,
                  etaSecs: ev.eta_secs,
                  currentStep: ev.current_step,
                },
              }));
              break;
            case 'job_log':
              setJobLogs((prev) => {
                const curr = prev[ev.job_id] ?? [];
                const nextLines =
                  curr.length >= 400 ? [...curr.slice(-399), ev.line] : [...curr, ev.line];
                const nextMap: Record<string, string[]> = { ...prev, [ev.job_id]: nextLines };
                // Cap retained in-memory job log buffers to prevent unbounded browser memory growth
                const keys = Object.keys(nextMap);
                if (keys.length > 20) {
                  for (const oldKey of keys.slice(0, keys.length - 20)) {
                    if (oldKey !== ev.job_id) {
                      delete nextMap[oldKey];
                    }
                  }
                }
                return nextMap;
              });
              break;
            case 'job_finished':
              setJobProgress((prev) => {
                const copy = { ...prev };
                delete copy[ev.job_id];
                return copy;
              });
              // Prune live buffer once final disk log is available on the server
              setJobLogs((prev) => {
                if (!(ev.job_id in prev)) return prev;
                const copy = { ...prev };
                delete copy[ev.job_id];
                return copy;
              });
              qc.invalidateQueries({ queryKey: ['job', ev.job_id] });
              qc.invalidateQueries({ queryKey: ['job-log', ev.job_id] });
              qc.invalidateQueries({ queryKey: ['dashboard'] });
              qc.invalidateQueries({ queryKey: ['jobs'] });
              qc.invalidateQueries({ queryKey: ['files'] });
              qc.invalidateQueries({ queryKey: ['analytics'] });
              break;
            case 'file_updated':
              qc.invalidateQueries({ queryKey: ['dashboard'] });
              qc.invalidateQueries({ queryKey: ['files'] });
              qc.invalidateQueries({ queryKey: ['analytics'] });
              break;
            case 'scan_status':
              setScanStates((prev) => ({
                ...prev,
                [ev.library_id]: {
                  running: ev.running,
                  scanned: ev.scanned,
                  added: ev.added,
                  message: ev.message,
                },
              }));
              if (!ev.running) {
                qc.invalidateQueries({ queryKey: ['dashboard'] });
                qc.invalidateQueries({ queryKey: ['files'] });
                qc.invalidateQueries({ queryKey: ['analytics'] });
              }
              break;
            case 'node_metrics':
              setNodeMetrics((prev) => ({
                ...prev,
                [ev.node_id]: ev.metrics,
              }));
              break;
            case 'node_status_changed':
              setNodeMetrics((prev) => {
                const next = { ...prev };
                delete next[ev.node_id];
                return next;
              });
              qc.invalidateQueries({ queryKey: ['nodes'] });
              qc.invalidateQueries({ queryKey: ['dashboard'] });
              break;
            default:
              break;
          }
        } catch {
          // ignore malformed event
        }
      };
    };

    connect();
    return () => {
      disposed = true;
      if (retryTimer) window.clearTimeout(retryTimer);
      es?.close();
    };
  }, [qc]);

  return (
    <LiveCtx.Provider value={{ connected, jobProgress, jobLogs, nodeMetrics, scanStates }}>
      {children}
    </LiveCtx.Provider>
  );
}

export function useLiveEvents() {
  return useContext(LiveCtx);
}
