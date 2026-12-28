import { useEffect, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import {
  BookOpen,
  Check,
  CheckCircle2,
  Circle,
  Copy,
  Cpu,
  Gauge,
  HelpCircle,
  Play,
  Terminal,
  X,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { formatBytes } from '../lib/format';
import { useI18n } from '../lib/i18n';
import {
  HELP_TOPICS,
  PAGE_HINTS,
  UNRAID_INTEL_QSV_GUIDE,
  UNRAID_NVIDIA_GUIDE,
  computeSetupSteps,
  validateHelpTarget,
} from '../lib/help';
import { Badge, Button, Input, Panel } from './ui';
import { useToast } from './Toast';

type HelpTab = 'guide' | 'console' | 'unraid' | 'tuning';

export function HelpCenterDrawer({
  open,
  activePage,
  initialTab = 'guide',
  onClose,
  onNavigate,
}: {
  open: boolean;
  activePage: string;
  initialTab?: HelpTab;
  onClose: () => void;
  onNavigate: (tab: string) => void;
}) {
  const { t } = useI18n();
  const { notify } = useToast();
  const [tab, setTab] = useState<HelpTab>(initialTab);
  const [selectedTool, setSelectedTool] = useState<'ffmpeg' | 'handbrake'>('ffmpeg');
  const [selectedTopic, setSelectedTopic] = useState('version');
  const [targetCodec, setTargetCodec] = useState('hevc_nvenc');
  const [running, setRunning] = useState(false);
  const [copied, setCopied] = useState(false);
  const [consoleResult, setConsoleResult] = useState<{
    command: string;
    available: boolean;
    exitCode: number | null;
    truncated: boolean;
    output: string;
  } | null>(null);

  useEffect(() => {
    setTab(initialTab);
  }, [initialTab, open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  const { data: caps } = useQuery({
    queryKey: ['capabilities'],
    queryFn: helmApi.capabilities,
    enabled: open,
  });

  const { data: summary } = useQuery({
    queryKey: ['dashboard'],
    queryFn: helmApi.dashboard,
    enabled: open,
  });

  const { data: sampleJobs = [] } = useQuery({
    queryKey: ['jobs', 'setup-check'],
    queryFn: () => helmApi.listJobs({ limit: 1 }),
    enabled: open,
  });

  const { data: tuning, refetch: refetchTuning } = useQuery({
    queryKey: ['system-tuning'],
    queryFn: helmApi.getCatalogTuning,
    enabled: open && tab === 'tuning',
  });

  if (!open) return null;

  const toolTopics = HELP_TOPICS.filter((item) => item.tool === selectedTool);
  const currentTopicDef =
    toolTopics.find((item) => item.topic === selectedTopic) ?? toolTopics[0];

  const handleRunHelp = async () => {
    if (!currentTopicDef) return;
    if (currentTopicDef.requiresTarget) {
      const err = validateHelpTarget(targetCodec);
      if (err) {
        notify('error', 'Invalid codec name', err);
        return;
      }
    }
    setRunning(true);
    try {
      const res = await helmApi.runHelpCommand({
        tool: currentTopicDef.tool,
        topic: currentTopicDef.topic,
        target: currentTopicDef.requiresTarget ? targetCodec.trim() : undefined,
      });
      setConsoleResult(res);
    } catch (e) {
      notify('error', 'Help query failed', e instanceof Error ? e.message : undefined);
    } finally {
      setRunning(false);
    }
  };

  const handleCopyOutput = async () => {
    if (!consoleResult?.output) return;
    try {
      await navigator.clipboard.writeText(consoleResult.output);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      notify('error', 'Failed to copy output');
    }
  };

  const pageHint = PAGE_HINTS[activePage] ?? PAGE_HINTS.dashboard;
  const setupSteps = computeSetupSteps({
    hasFfmpeg: Boolean(caps?.ffmpegVersion),
    librariesCount: summary?.librariesCount ?? 0,
    totalFiles: summary?.totalFiles ?? 0,
    totalJobs: sampleJobs.length + (summary?.activeJobs?.length ?? 0),
  });
  const completedSteps = setupSteps.filter((s) => s.done).length;

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={t('help.title')}
      className="fixed inset-0 z-[60] flex justify-end bg-black/65 backdrop-blur-xs"
    >
      <div className="w-full max-w-3xl bg-shell border-l border-slate-800 flex flex-col h-full shadow-2xl">
        <div className="flex items-center justify-between gap-3 border-b border-slate-800 px-4 py-3">
          <div className="flex items-center gap-2">
            <HelpCircle className="h-4 w-4 text-cyan-400" />
            <h2 className="text-sm font-semibold text-slate-100">{t('help.title')}</h2>
          </div>
          <button
            type="button"
            onClick={onClose}
            aria-label={t('common.close')}
            className="p-1.5 text-slate-400 hover:text-slate-100 cursor-pointer rounded focus-visible:outline-2 focus-visible:outline-cyan-400"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <div
          role="tablist"
          aria-label="Help sections"
          className="flex flex-wrap items-center gap-1.5 border-b border-slate-800 bg-inset px-4 py-2"
        >
          {(
            [
              ['guide', t('help.tabGuide'), BookOpen],
              ['console', t('help.tabConsole'), Terminal],
              ['unraid', t('help.tabUnraid'), Cpu],
              ['tuning', t('help.tabTuning'), Gauge],
            ] as const
          ).map(([key, label, Icon]) => (
            <button
              key={key}
              type="button"
              role="tab"
              aria-selected={tab === key}
              onClick={() => setTab(key)}
              className={`inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium cursor-pointer transition ${
                tab === key
                  ? 'bg-cyan-500/20 text-cyan-200 border border-cyan-500/35'
                  : 'text-slate-400 hover:text-slate-200 hover:bg-slate-800/60 border border-transparent'
              }`}
            >
              <Icon className="h-3.5 w-3.5" />
              {label}
            </button>
          ))}
        </div>

        <div className="flex-1 overflow-y-auto p-4 space-y-4 text-xs">
          {tab === 'guide' && (
            <>
              <Panel className="p-4 space-y-2">
                <div className="flex items-center justify-between">
                  <h3 className="font-semibold text-cyan-200">
                    Contextual Hints — {pageHint.title}
                  </h3>
                  <Badge variant="cyan">{activePage}</Badge>
                </div>
                <ul className="list-disc pl-4 space-y-1.5 text-slate-300">
                  {pageHint.tips.map((tip, i) => (
                    <li key={i}>{tip}</li>
                  ))}
                </ul>
              </Panel>

              <Panel className="p-4 space-y-3">
                <div className="flex items-center justify-between">
                  <div>
                    <h3 className="font-semibold text-slate-100">Interactive Guided Setup</h3>
                    <p className="text-[11px] text-slate-400">
                      Follow these steps to configure your first library, scan media and verify your first job.
                    </p>
                  </div>
                  <Badge variant={completedSteps === setupSteps.length ? 'emerald' : 'cyan'}>
                    {completedSteps} / {setupSteps.length} complete
                  </Badge>
                </div>

                <div className="space-y-2">
                  {setupSteps.map((step) => (
                    <div
                      key={step.id}
                      className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-slate-800 bg-inset px-3 py-2.5"
                    >
                      <div className="flex items-start gap-2.5 min-w-0">
                        {step.done ? (
                          <CheckCircle2 className="h-4 w-4 text-emerald-400 shrink-0 mt-0.5" />
                        ) : (
                          <Circle className="h-4 w-4 text-slate-500 shrink-0 mt-0.5" />
                        )}
                        <div className="min-w-0">
                          <div className="font-medium text-slate-100">{step.title}</div>
                          <div className="text-[11px] text-slate-400 mt-0.5">{step.detail}</div>
                        </div>
                      </div>
                      <Button
                        variant={step.done ? 'ghost' : 'secondary'}
                        size="xs"
                        onClick={() => {
                          onNavigate(step.actionTab);
                          onClose();
                        }}
                      >
                        {step.actionLabel}
                      </Button>
                    </div>
                  ))}
                </div>
              </Panel>
            </>
          )}

          {tab === 'console' && (
            <Panel className="p-4 space-y-3">
              <div>
                <h3 className="font-semibold text-slate-100">Safe Encoder Help Console</h3>
                <p className="text-[11px] text-slate-400 mt-0.5">
                  Run read-only, strictly allowlisted FFmpeg and HandBrakeCLI inspection queries on the server. Arbitrary shell commands are never permitted.
                </p>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <Button
                  variant={selectedTool === 'ffmpeg' ? 'primary' : 'secondary'}
                  size="xs"
                  onClick={() => {
                    setSelectedTool('ffmpeg');
                    setSelectedTopic('version');
                  }}
                >
                  FFmpeg
                </Button>
                <Button
                  variant={selectedTool === 'handbrake' ? 'primary' : 'secondary'}
                  size="xs"
                  onClick={() => {
                    setSelectedTool('handbrake');
                    setSelectedTopic('version');
                  }}
                >
                  HandBrakeCLI
                </Button>
              </div>

              <div className="flex flex-wrap gap-1.5">
                {toolTopics.map((item) => (
                  <Button
                    key={item.topic}
                    variant={currentTopicDef?.topic === item.topic ? 'primary' : 'ghost'}
                    size="xs"
                    onClick={() => setSelectedTopic(item.topic)}
                  >
                    {item.label}
                  </Button>
                ))}
              </div>

              {currentTopicDef?.requiresTarget && (
                <div className="flex items-center gap-2">
                  <Input
                    aria-label="Codec name"
                    className="max-w-xs font-mono"
                    placeholder="e.g. hevc_nvenc, libx265, h264_qsv"
                    value={targetCodec}
                    onChange={(e) => setTargetCodec(e.target.value)}
                  />
                </div>
              )}

              <div className="flex items-center gap-2">
                <Button variant="primary" size="xs" disabled={running} onClick={handleRunHelp}>
                  <Play className="h-3.5 w-3.5" />
                  {running ? 'Running…' : 'Run Allowlisted Query'}
                </Button>
                {consoleResult?.output && (
                  <Button variant="secondary" size="xs" onClick={handleCopyOutput}>
                    {copied ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                    Copy Output
                  </Button>
                )}
              </div>

              {consoleResult && (
                <div className="rounded-lg border border-slate-800 bg-code overflow-hidden">
                  <div className="flex items-center justify-between gap-2 border-b border-slate-800 bg-inset px-3 py-1.5 font-mono text-[11px] text-cyan-300">
                    <span>$ {consoleResult.command}</span>
                    <div className="flex items-center gap-1.5">
                      {!consoleResult.available && <Badge variant="amber">Not installed</Badge>}
                      {consoleResult.truncated && <Badge variant="amber">Truncated (256 KiB)</Badge>}
                      {consoleResult.exitCode != null && (
                        <Badge variant={consoleResult.exitCode === 0 ? 'emerald' : 'rose'}>
                          exit {consoleResult.exitCode}
                        </Badge>
                      )}
                    </div>
                  </div>
                  <pre className="p-3 font-mono text-[11px] leading-5 text-slate-200 max-h-96 overflow-auto whitespace-pre-wrap break-all">
                    {consoleResult.output || '(empty output)'}
                  </pre>
                </div>
              )}
            </Panel>
          )}

          {tab === 'unraid' && (
            <div className="space-y-4">
              <Panel className="p-4 space-y-3">
                <div className="flex items-center justify-between">
                  <h3 className="font-semibold text-emerald-300">Unraid NVIDIA (NVENC) Setup</h3>
                  <Badge variant="emerald">NVIDIA GPU</Badge>
                </div>
                <ol className="space-y-2.5">
                  {UNRAID_NVIDIA_GUIDE.map((item, idx) => (
                    <li key={idx} className="rounded-lg border border-slate-800 bg-inset p-3">
                      <div className="font-semibold text-slate-100">
                        {idx + 1}. {item.step}
                      </div>
                      <p className="text-[11px] text-slate-300 mt-1">{item.detail}</p>
                    </li>
                  ))}
                </ol>
              </Panel>

              <Panel className="p-4 space-y-3">
                <div className="flex items-center justify-between">
                  <h3 className="font-semibold text-cyan-300">Unraid Intel Quick Sync (QSV / VA-API) Setup</h3>
                  <Badge variant="cyan">Intel iGPU / Arc</Badge>
                </div>
                <ol className="space-y-2.5">
                  {UNRAID_INTEL_QSV_GUIDE.map((item, idx) => (
                    <li key={idx} className="rounded-lg border border-slate-800 bg-inset p-3">
                      <div className="font-semibold text-slate-100">
                        {idx + 1}. {item.step}
                      </div>
                      <p className="text-[11px] text-slate-300 mt-1">{item.detail}</p>
                    </li>
                  ))}
                </ol>
              </Panel>
            </div>
          )}

          {tab === 'tuning' && (
            <Panel className="p-4 space-y-3">
              <div className="flex items-center justify-between gap-2">
                <div>
                  <h3 className="font-semibold text-slate-100">Large-Catalog Tuning Recommendations</h3>
                  <p className="text-[11px] text-slate-400">
                    Adaptive guidance based on your live indexed file count and SQLite database footprint.
                  </p>
                </div>
                <Button variant="ghost" size="xs" onClick={() => void refetchTuning()}>
                  {t('common.refresh')}
                </Button>
              </div>

              {tuning && (
                <>
                  <div className="grid grid-cols-2 sm:grid-cols-4 gap-2.5 font-mono">
                    <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                      <div className="text-[10.5px] font-sans text-slate-400">Catalog Tier</div>
                      <div className="mt-1">
                        <Badge
                          variant={
                            tuning.catalogTier === 'large'
                              ? 'amber'
                              : tuning.catalogTier === 'medium'
                                ? 'cyan'
                                : 'emerald'
                          }
                        >
                          {tuning.catalogTier}
                        </Badge>
                      </div>
                    </div>
                    <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                      <div className="text-[10.5px] font-sans text-slate-400">Indexed Files</div>
                      <div className="mt-1 text-slate-100 font-semibold">
                        {tuning.totalFiles.toLocaleString()}
                      </div>
                    </div>
                    <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                      <div className="text-[10.5px] font-sans text-slate-400">SQLite Size</div>
                      <div className="mt-1 text-slate-100 font-semibold">
                        {formatBytes(tuning.dbBytes)}
                      </div>
                    </div>
                    <div className="rounded-lg border border-slate-800 bg-inset p-2.5">
                      <div className="text-[10.5px] font-sans text-slate-400">Suggested Poll</div>
                      <div className="mt-1 text-cyan-300 font-semibold">
                        {tuning.recommendedRefreshSecs}s · {tuning.recommendedScannerThreads} threads
                      </div>
                    </div>
                  </div>

                  <div className="space-y-2">
                    {tuning.recommendations.map((rec) => (
                      <div
                        key={rec.id}
                        className="rounded-lg border border-slate-800 bg-inset p-3 space-y-1"
                      >
                        <div className="flex items-center gap-2">
                          <Badge
                            variant={
                              rec.severity === 'warn'
                                ? 'amber'
                                : rec.severity === 'ok'
                                  ? 'emerald'
                                  : 'cyan'
                            }
                          >
                            {rec.severity}
                          </Badge>
                          <span className="font-semibold text-slate-100">{rec.title}</span>
                        </div>
                        <p className="text-[11px] text-slate-300">{rec.detail}</p>
                      </div>
                    ))}
                  </div>
                </>
              )}
            </Panel>
          )}
        </div>
      </div>
    </div>
  );
}
