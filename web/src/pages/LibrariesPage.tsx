import { ConfigurationTools } from '../components/ConfigurationTools';
import { ScheduleGrid } from '../components/ScheduleGrid';
import { useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  AlertTriangle,
  Check,
  Copy,
  Download,
  Folder,
  FolderSearch,
  History,
  Layers,
  Plus,
  RefreshCw,
  Save,
  Trash2,
  Upload,
} from 'lucide-react';
import { helmApi } from '../api/helm';
import { useLiveEvents } from '../hooks/useLiveEvents';
import type {
  HealthCheckMode,
  HwAccelPreference,
  Library,
  MediaEngine,
  ProfileBundle,
  QueueOrder,
  StagingExpireAction,
  TranscodeProfile,
} from '../types/helm';
import {
  Badge,
  Button,
  EmptyState,
  Input,
  Modal,
  Panel,
  PanelHeader,
  Select,
  Switch,
  Textarea,
} from '../components/ui';
import { DirectoryPickerModal } from '../components/DirectoryPickerModal';
import {
  LibrariesGlobalToolbar,
  LibraryMaintenancePanel,
  SourcePathWarnings,
} from '../components/LibraryMaintenance';
import { RevisionHistoryModal } from '../components/RevisionHistoryModal';
import { useToast } from '../components/Toast';



const DEFAULT_PROFILE: TranscodeProfile = {
  bilingualEpisode: false,
  enabled: true,
  engine: 'ffmpeg',
  targetCodec: 'hevc',
  targetContainer: 'mkv',
  hwAccel: 'auto',
  quality: 24,
  preset: 'medium',
  audioMode: 'copy',
  stripSubtitles: false,
  stripAttachments: false,
  skipIfAlreadyTargetCodec: true,
  rejectIfLarger: true,
  durationTolerancePct: 5,
  durationToleranceSecs: null,
  extraArgs: [],
  handbrakePreset: 'Fast 1080p30',
  mkvKeepLanguages: [],
};

const QUEUE_ORDER_LABELS: Record<QueueOrder, string> = {
  oldest_first: 'Oldest Added (FIFO)',
  newest_first: 'Newest Added',
  largest_first: 'Largest First',
  smallest_first: 'Smallest First',
  bitrate_desc: 'Highest Bitrate',
  path_asc: 'Path A → Z',
  path_desc: 'Path Z → A',
  modified_newest: 'Recently Modified',
};

const scannerInputs = [
  { field: 'intakeDelaySecs', label: 'Stable time (seconds)', min: 0, max: 2592000 },
  { field: 'scannerThreads', label: 'Parallel probes', min: 1, max: 32 },
  { field: 'scanIntervalSecs', label: 'Scan interval (seconds)', min: 0, max: Number.MAX_SAFE_INTEGER },
] as const;

const capacityInputs = [
  { field: 'maxStagedFiles', label: 'Pending output limit', min: 0, max: 4294967295 },
  { field: 'minCacheFreeMib', label: 'Free space reserve (MiB)', min: 0, max: 4294967295 },
] as const;

interface LibraryDraft {
  id?: string;
  name: string;
  sourcePaths: string[];
  cacheDir: string;
  outputDir: string;
  containerFilterText: string;
  excludePatternsText: string;
  folderWatch: boolean;
  scanIntervalSecs: string;
  scannerThreads: string;
  intakeDelaySecs: string;
  scanOnStart: boolean;
  skipHardlinks: boolean;
  paused: boolean;
  stagingMode: boolean;
  maxStagedFiles: string;
  minCacheFreeMib: string;
  stagingAutoExpireHoursText: string;
  stagingExpireAction: StagingExpireAction;
  quarantineDir: string;
  autoQuarantineCorrupted: boolean;
  schedule: boolean[];
  healthCheckMode: HealthCheckMode;
  healthCheckGpu: boolean;
  transcodeProfile: TranscodeProfile;
  flowId: string;
  priorityText: string;
  queueOrder: '' | QueueOrder;
  requiredNodeTagsText: string;
  variableRows: Array<{ key: string; value: string }>;
}

function clampPriority(n: number): number {
  return Math.max(-1000, Math.min(1000, Math.trunc(n)));
}

function toDraft(lib?: Library): LibraryDraft {
  if (!lib) {
    return {
      name: 'New Library',
      sourcePaths: [''],
      cacheDir: '/tmp/helm-cache',
      outputDir: '',
      containerFilterText: 'mkv, mp4, mov, m4v, avi, ts, m2ts, webm',
      excludePatternsText: '',
      folderWatch: true,
      scanIntervalSecs: '3600',
      scannerThreads: '4',
      intakeDelaySecs: '0',
      scanOnStart: false,
      skipHardlinks: false,
      paused: false,
      stagingMode: true,
      maxStagedFiles: '0',
      minCacheFreeMib: '0',
      stagingAutoExpireHoursText: '0',
      stagingExpireAction: 'reject',
      quarantineDir: '',
      autoQuarantineCorrupted: false,
      schedule: Array(168).fill(true),
      healthCheckMode: 'quick',
      healthCheckGpu: false,
      transcodeProfile: { ...DEFAULT_PROFILE },
      flowId: '',
      priorityText: '0',
      queueOrder: '',
      requiredNodeTagsText: '',
      variableRows: [],
    };
  }
  return {
    id: lib.id,
    name: lib.name,
    sourcePaths: lib.sourcePaths.length ? lib.sourcePaths : [''],
    cacheDir: lib.cacheDir,
    outputDir: lib.outputDir ?? '',
    containerFilterText: lib.containerFilter.join(', '),
    excludePatternsText: lib.excludePatterns.join(', '),
    folderWatch: lib.folderWatch,
    scanIntervalSecs: String(lib.scanIntervalSecs),
    scannerThreads: String(lib.scannerThreads ?? 4),
    intakeDelaySecs: String(lib.intakeDelaySecs ?? 0),
    scanOnStart: lib.scanOnStart ?? false,
    skipHardlinks: lib.skipHardlinks ?? false,
    paused: lib.paused,
    stagingMode: lib.stagingMode,
    maxStagedFiles: String(lib.maxStagedFiles ?? 0),
    minCacheFreeMib: String(lib.minCacheFreeMib ?? 0),
    stagingAutoExpireHoursText: String(lib.stagingAutoExpireHours ?? 0),
    stagingExpireAction: lib.stagingExpireAction ?? 'reject',
    quarantineDir: lib.quarantineDir ?? '',
    autoQuarantineCorrupted: Boolean(lib.autoQuarantineCorrupted),
    schedule: lib.schedule.length === 168 ? [...lib.schedule] : Array(168).fill(true),
    healthCheckMode: lib.healthCheckMode,
    healthCheckGpu: Boolean(lib.healthCheckGpu),
    transcodeProfile: { ...DEFAULT_PROFILE, ...lib.transcodeProfile },
    flowId: lib.flowId ?? '',
    priorityText: String(lib.priority ?? 0),
    queueOrder: lib.queueOrder ?? '',
    requiredNodeTagsText: (lib.requiredNodeTags ?? []).join(', '),
    variableRows: Object.entries(lib.variables ?? {}).map(([key, value]) => ({ key, value })),
  };
}

export function LibrariesPage() {
  const qc = useQueryClient();
  const { notify } = useToast();
  const { scanStates } = useLiveEvents();

  const { data: health } = useQuery({
    queryKey: ['health'],
    queryFn: helmApi.health,
    refetchInterval: 30000,
  });
  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: helmApi.listLibraries,
  });

  const { data: flows = [] } = useQuery({
    queryKey: ['flows'],
    queryFn: helmApi.listFlows,
  });

  const { data: profilePresets = [] } = useQuery({
    queryKey: ['profile-presets'],
    queryFn: helmApi.listProfilePresets,
  });

  const [draft, setDraft] = useState<LibraryDraft | null>(null);
  const draftSessionRef = useRef(0);
  const profileImportReqRef = useRef(0);
  const [saving, setSaving] = useState(false);
  const [profileExportOpen, setProfileExportOpen] = useState(false);
  const [copiedProfile, setCopiedProfile] = useState(false);
  const [profileImportOpen, setProfileImportOpen] = useState(false);
  const [profileImportText, setProfileImportText] = useState('');
  const [profileImportError, setProfileImportError] = useState<string | null>(null);
  const [validatingProfile, setValidatingProfile] = useState(false);

  const closeProfileImportModal = () => {
    profileImportReqRef.current += 1;
    setProfileImportOpen(false);
    setValidatingProfile(false);
  };

  const selectDraft = (next: LibraryDraft | null) => {
    draftSessionRef.current += 1;
    profileImportReqRef.current += 1;
    setProfileExportOpen(false);
    setProfileImportOpen(false);
    setValidatingProfile(false);
    setDraft(next);
  };
  const [pickerTarget, setPickerTarget] = useState<
    | { kind: 'source'; idx: number; initial?: string }
    | { kind: 'cache'; initial?: string }
    | { kind: 'output'; initial?: string }
    | { kind: 'quarantine'; initial?: string }
    | null
  >(null);

  const selectedLib = draft?.id ? libraries.find((l) => l.id === draft.id) : undefined;

  const handleSave = async () => {
    if (!draft) return;
    if (draft.transcodeProfile.bilingualEpisode &&
        (draft.flowId || !draft.stagingMode || Number(draft.stagingAutoExpireHoursText) !== 0)) {
      notify('error', 'Bilingual episodes require staging, no auto-expiry and no assigned Flow.');
      return;
    }
    const sources = draft.sourcePaths.map((s) => s.trim()).filter(Boolean);
    if (!draft.name.trim() || sources.length === 0 || !draft.cacheDir.trim()) {
      notify('error', 'Name, at least one source path, and cache directory are required');
      return;
    }
    for (const { field, label, min, max } of [...scannerInputs, ...capacityInputs]) {
      const value = Number(draft[field]);
      if (!/^\d+$/.test(draft[field]) || value < min || value > max) {
        notify('error', `${label} must be a whole number from ${min} to ${max}`);
        return;
      }
    }
    const rawPriority = draft.priorityText.trim();
    if (rawPriority !== '' && !/^-?\d+$/.test(rawPriority)) {
      notify('error', 'Queue priority must be a whole number between -1000 and 1000');
      return;
    }
    const parsedPriority = rawPriority === '' ? 0 : clampPriority(Number.parseInt(rawPriority, 10));
    const rawExpire = draft.stagingAutoExpireHoursText.trim();
    if (rawExpire !== '' && !/^\d+$/.test(rawExpire)) {
      notify('error', 'Staged auto-expiry hours must be a whole number (0–8760)');
      return;
    }
    const parsedExpireHours = rawExpire === '' ? 0 : Number.parseInt(rawExpire, 10);
    if (parsedExpireHours > 8760) {
      notify('error', 'Staged auto-expiry hours cannot exceed 8760 (1 year)');
      return;
    }
    if (draft.autoQuarantineCorrupted && !draft.quarantineDir.trim()) {
      notify('error', 'Set a Quarantine Directory before enabling Auto-Quarantine');
      return;
    }
    const tolerance = draft.transcodeProfile.durationToleranceSecs;
    if (tolerance != null && (!Number.isFinite(tolerance) || tolerance < 0 || tolerance > 3600)) {
      notify('error', 'Enter a duration tolerance from 0 to 3600 seconds or leave it blank.');
      return;
    }
    setSaving(true);
    try {
      const payload = {
        name: draft.name.trim(),
        sourcePaths: sources,
        cacheDir: draft.cacheDir.trim(),
        outputDir: draft.outputDir.trim() || null,
        containerFilter: draft.containerFilterText
          .split(',')
          .map((s) => s.trim().toLowerCase())
          .filter(Boolean),
        excludePatterns: draft.excludePatternsText
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
        folderWatch: draft.folderWatch,
        scanIntervalSecs: Number(draft.scanIntervalSecs),
        scannerThreads: Number(draft.scannerThreads),
        intakeDelaySecs: Number(draft.intakeDelaySecs),
        scanOnStart: draft.scanOnStart,
        skipHardlinks: draft.skipHardlinks,
        paused: draft.paused,
        stagingMode: draft.stagingMode,
        maxStagedFiles: Number(draft.maxStagedFiles),
        minCacheFreeMib: Number(draft.minCacheFreeMib),
        stagingAutoExpireHours: parsedExpireHours,
        stagingExpireAction: draft.stagingExpireAction,
        quarantineDir: draft.quarantineDir.trim() || null,
        autoQuarantineCorrupted: draft.autoQuarantineCorrupted,
        schedule: draft.schedule,
        healthCheckMode: draft.healthCheckMode,
        healthCheckGpu: draft.healthCheckGpu,
        transcodeProfile: draft.transcodeProfile,
        flowId: draft.flowId.trim() || null,
        priority: parsedPriority,
        queueOrder: draft.queueOrder ? draft.queueOrder : null,
        requiredNodeTags: draft.requiredNodeTagsText
          .split(',')
          .map((s) => s.trim())
          .filter(Boolean),
        variables: Object.fromEntries(
          draft.variableRows
            .map((r) => [r.key.trim(), r.value] as const)
            .filter(([k]) => k.length > 0),
        ),
      };
      const saved = draft.id
        ? await helmApi.updateLibrary(draft.id, payload)
        : await helmApi.createLibrary(payload);
      setDraft(toDraft(saved));
      notify('success', draft.id ? 'Library updated' : 'Library created', saved.name);
      qc.invalidateQueries({ queryKey: ['libraries'] });
      qc.invalidateQueries({ queryKey: ['library-revisions', saved.id] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Save failed', e instanceof Error ? e.message : undefined);
    } finally {
      setSaving(false);
    }
  };

  const handleDelete = async (id: string, name: string) => {
    if (!window.confirm(`Delete library "${name}" from Helm DB? (Your media files on disk are NOT deleted.)`)) {
      return;
    }
    try {
      await helmApi.deleteLibrary(id);
      if (draft?.id === id) selectDraft(null);
      notify('info', 'Library deleted', name);
      qc.invalidateQueries({ queryKey: ['libraries'] });
      qc.removeQueries({ queryKey: ['library-revisions', id] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleScan = async (id: string, name: string, fresh: boolean) => {
    try {
      const res = await helmApi.scanLibrary(id, fresh);
      notify(
        'success',
        `${fresh ? 'Fresh scan' : 'Scan'} complete: ${name}`,
        `${res.scanned} files (${res.added} added, ${res.updated} updated, ${res.removed} removed)`,
      );
      qc.invalidateQueries({ queryKey: ['files'] });
      qc.invalidateQueries({ queryKey: ['dashboard'] });
    } catch (e) {
      notify('error', 'Scan failed', e instanceof Error ? e.message : undefined);
    }
  };

  const { data: authStatus } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
  });
  const canWrite =
    !authStatus?.authEnabled ||
    (authStatus?.user?.role !== 'viewer' && Boolean(authStatus?.authenticated));

  const [historyOpen, setHistoryOpen] = useState(false);

  const { data: libraryRevisions = [], isLoading: libraryRevisionsLoading } = useQuery({
    queryKey: ['library-revisions', draft?.id],
    queryFn: () => helmApi.listLibraryRevisions(draft!.id!),
    enabled: Boolean(historyOpen && draft?.id),
  });

  const handleRestoreLibraryRevision = async (revision: number) => {
    if (!draft?.id) return;
    try {
      const restored = await helmApi.restoreLibraryRevision(draft.id, revision);
      selectDraft(toDraft(restored));
      setHistoryOpen(false);
      notify('success', 'Library restored', `${restored.name} reverted to revision #${revision}`);
      qc.invalidateQueries({ queryKey: ['libraries'] });
      qc.invalidateQueries({ queryKey: ['library-revisions', restored.id] });
    } catch (e) {
      notify('error', 'Restore failed', e instanceof Error ? e.message : undefined);
    }
  };

  const setProfile = (patch: Partial<TranscodeProfile>) => {
    setDraft((prev) =>
      prev ? {
        ...prev,
        ...(patch.bilingualEpisode ? { stagingMode: true, stagingAutoExpireHoursText: '0' } : {}),
        transcodeProfile: { ...prev.transcodeProfile, ...patch },
      } : prev,
    );
  };

  return (
    <div className="grid grid-cols-1 lg:grid-cols-12 gap-5">
      {/* Sidebar list */}
      <Panel className="lg:col-span-4 overflow-hidden h-fit">
        <PanelHeader
          title="Libraries"
          subtitle={`${libraries.length} configured`}
          icon={<Layers className="h-4 w-4 text-cyan-400" />}
          action={
            <Button variant="primary" size="xs" onClick={() => selectDraft(toDraft())}>
              <Plus className="h-3.5 w-3.5" /> New
            </Button>
          }
        />
        <LibrariesGlobalToolbar libraries={libraries} scanStates={scanStates} canWrite={canWrite} />
        <div className="p-3 space-y-2">
          {canWrite && <ConfigurationTools key={selectedLib?.id ?? 'empty'} library={selectedLib} libraries={libraries} />}
          {libraries.length === 0 ? (
            <EmptyState
              icon={<Layers className="h-5 w-5" />}
              title="No libraries yet"
              description="Click New to add a media folder."
            />
          ) : (
            libraries.map((lib) => {
              const active = draft?.id === lib.id;
              const scan = scanStates[lib.id];
              return (
                <div
                  key={lib.id}
                  onClick={() => selectDraft(toDraft(lib))}
                  className={`rounded-xl border p-3 transition-colors cursor-pointer ${
                    active
                      ? 'border-cyan-500/60 bg-cyan-500/10'
                      : 'border-slate-800/80 bg-inset hover:border-slate-700'
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-semibold text-slate-100 truncate">
                      {lib.name}
                    </span>
                    <div className="flex items-center gap-1 flex-wrap justify-end">
                      {lib.priority !== 0 && (
                        <Badge variant={lib.priority > 0 ? 'emerald' : 'neutral'} className="font-mono">
                          P{lib.priority > 0 ? `+${lib.priority}` : lib.priority}
                        </Badge>
                      )}
                      {lib.queueOrder && (
                        <Badge variant="violet">{QUEUE_ORDER_LABELS[lib.queueOrder]}</Badge>
                      )}
                      <Badge variant="cyan">{lib.transcodeProfile.engine}</Badge>
                      {lib.paused && <Badge variant="amber">Paused</Badge>}
                    </div>
                  </div>
                  <div className="mt-1 text-[11px] font-mono text-slate-400 truncate">
                    {scan?.running ? scan.message : lib.sourcePaths.join(', ')}
                  </div>
                </div>
              );
            })
          )}
        </div>
      </Panel>

      {/* Editor */}
      <div className="lg:col-span-8">
        {!draft ? (
          <Panel>
            <EmptyState
              icon={<Layers className="h-6 w-6" />}
              title="Select a library or create a new one"
              description="Configure source folders, cache directory, FFmpeg / HandBrakeCLI / MKVToolNix encoding rules, health checks, and 7×24 schedules."
              action={
                <Button variant="primary" onClick={() => selectDraft(toDraft())}>
                  <Plus className="h-4 w-4" /> Create Library
                </Button>
              }
            />
          </Panel>
        ) : (
          <Panel>
            <PanelHeader
              title={draft.id ? `Edit Library: ${draft.name}` : 'Create New Library'}
              subtitle={
                selectedLib
                  ? `ID: ${selectedLib.id}`
                  : 'Changes take effect immediately after saving'
              }
              action={
                <div className="flex items-center gap-1.5">
                  {draft.id && (
                    <>
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => handleScan(draft.id!, draft.name, false)}
                      >
                        <FolderSearch className="h-3.5 w-3.5" /> Scan New
                      </Button>
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => handleScan(draft.id!, draft.name, true)}
                      >
                        <RefreshCw className="h-3.5 w-3.5" /> Fresh Scan
                      </Button>
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() => setHistoryOpen(true)}
                        title="View and restore previous revisions of this library"
                      >
                        <History className="h-3.5 w-3.5" /> History
                      </Button>
                      <Button
                        variant="danger"
                        size="xs"
                        onClick={() => handleDelete(draft.id!, draft.name)}
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    </>
                  )}
                  <Button variant="primary" size="xs" disabled={saving} onClick={handleSave}>
                    <Save className="h-3.5 w-3.5" /> {saving ? 'Saving…' : 'Save'}
                  </Button>
                </div>
              }
            />

            <div className="p-4 space-y-6">
              {selectedLib && (
                <LibraryMaintenancePanel
                  library={selectedLib}
                  scanState={scanStates[selectedLib.id]}
                  canWrite={canWrite}
                />
              )}
              {/* Basics & Paths */}
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Library Name
                  </label>
                  <Input
                    value={draft.name}
                    onChange={(e) => setDraft({ ...draft, name: e.target.value })}
                  />
                </div>
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Health Check Mode
                  </label>
                  <Select
                    value={draft.healthCheckMode}
                    onChange={(e) =>
                      setDraft({ ...draft, healthCheckMode: e.target.value as HealthCheckMode })
                    }
                  >
                    <option value="quick">Quick (ffprobe container & stream validation)</option>
                    <option value="thorough">Thorough (Full FFmpeg frame decode)</option>
                    <option value="off">Off</option>
                  </Select>
                  {draft.healthCheckMode === 'thorough' && (
                    <label className="mt-2 flex items-center gap-2 text-[11px] text-slate-300">
                      <Switch
                        checked={draft.healthCheckGpu}
                        onChange={(v) => setDraft({ ...draft, healthCheckGpu: v })}
                      />
                      <span>
                        Use GPU Health Workers{' '}
                        <span className="text-slate-500">
                          (hardware decode via GPU Health slots with safe CPU fallback)
                        </span>
                      </span>
                    </label>
                  )}
                </div>
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Required Node Tags (comma-separated, optional)
                  </label>
                  <Input
                    placeholder="e.g. gpu-4k, nvenc"
                    value={draft.requiredNodeTagsText}
                    className="font-mono text-xs"
                    onChange={(e) =>
                      setDraft({ ...draft, requiredNodeTagsText: e.target.value })
                    }
                  />
                  <div className="mt-1 text-[10.5px] text-slate-500">
                    Only worker nodes carrying all listed tags will claim jobs from this library.
                  </div>
                </div>
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Queue Priority Weight (-1000 to 1000)
                  </label>
                  <Input
                    type="number"
                    min={-1000}
                    max={1000}
                    value={draft.priorityText}
                    onChange={(e) =>
                      setDraft({
                        ...draft,
                        priorityText: e.target.value,
                      })
                    }
                    onBlur={() => {
                      const raw = draft.priorityText.trim();
                      if (raw === '' || raw === '-') {
                        setDraft({ ...draft, priorityText: '0' });
                        return;
                      }
                      const parsed = Number.parseInt(raw, 10);
                      if (Number.isFinite(parsed)) {
                        setDraft({ ...draft, priorityText: String(clampPriority(parsed)) });
                      }
                    }}
                  />
                  <div className="mt-1 text-[10.5px] text-slate-500">
                    Higher priority libraries are drained by workers before lower priority ones (default 0).
                  </div>
                </div>
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Queue Dispatch Order
                  </label>
                  <Select
                    value={draft.queueOrder}
                    onChange={(e) =>
                      setDraft({ ...draft, queueOrder: e.target.value as '' | QueueOrder })
                    }
                  >
                    <option value="">Inherit Global Default (Settings)</option>
                    {(Object.entries(QUEUE_ORDER_LABELS) as [QueueOrder, string][]).map(
                      ([value, label]) => (
                        <option key={value} value={value}>
                          {label}
                        </option>
                      ),
                    )}
                  </Select>
                  <div className="mt-1 text-[10.5px] text-slate-500">
                    Controls the order in which queued files from this library are claimed by workers.
                  </div>
                </div>
              </div>

              {/* Library Flow Variables */}
              <div className="space-y-2 rounded-xl border border-slate-800/80 bg-inset p-3">
                <div className="flex items-center justify-between">
                  <div>
                    <div className="text-[11px] font-medium text-slate-300">
                      Library Flow Variables
                    </div>
                    <div className="text-[10.5px] text-slate-500">
                      Accessible in Flows via <span className="font-mono text-slate-300">{'{{var.key}}'}</span> or{' '}
                      <span className="font-mono text-slate-300">{'{{lib.key}}'}</span> (overrides matching global variables).
                    </div>
                  </div>
                  <Button
                    variant="ghost"
                    size="xs"
                    onClick={() =>
                      setDraft({
                        ...draft,
                        variableRows: [...draft.variableRows, { key: '', value: '' }],
                      })
                    }
                  >
                    <Plus className="h-3 w-3" /> Add Variable
                  </Button>
                </div>
                {draft.variableRows.map((row, idx) => (
                  <div key={idx} className="grid grid-cols-1 md:grid-cols-[1fr_2fr_auto] gap-2 items-center">
                    <Input
                      placeholder="key"
                      value={row.key}
                      className="font-mono text-xs"
                      onChange={(e) => {
                        const next = [...draft.variableRows];
                        next[idx] = { ...next[idx], key: e.target.value };
                        setDraft({ ...draft, variableRows: next });
                      }}
                    />
                    <Input
                      placeholder="value"
                      value={row.value}
                      className="font-mono text-xs"
                      onChange={(e) => {
                        const next = [...draft.variableRows];
                        next[idx] = { ...next[idx], value: e.target.value };
                        setDraft({ ...draft, variableRows: next });
                      }}
                    />
                    <Button
                      variant="danger"
                      size="xs"
                      onClick={() =>
                        setDraft({
                          ...draft,
                          variableRows: draft.variableRows.filter((_, i) => i !== idx),
                        })
                      }
                    >
                      <Trash2 className="h-3 w-3" />
                    </Button>
                  </div>
                ))}
              </div>

              {/* Source Paths */}
              <div className="space-y-2">
                <div className="flex items-center justify-between">
                  <label className="text-[11px] font-medium text-slate-400">
                    Source Directories
                  </label>
                  <Button
                    variant="ghost"
                    size="xs"
                    onClick={() =>
                      setDraft({ ...draft, sourcePaths: [...draft.sourcePaths, ''] })
                    }
                  >
                    <Plus className="h-3 w-3" /> Add Path
                  </Button>
                </div>
                {draft.sourcePaths.map((p, idx) => (
                  <div key={idx} className="flex items-center gap-2">
                    <Input
                      className="font-mono"
                      placeholder="/media/movies"
                      value={p}
                      onChange={(e) => {
                        const next = [...draft.sourcePaths];
                        next[idx] = e.target.value;
                        setDraft({ ...draft, sourcePaths: next });
                      }}
                    />
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => setPickerTarget({ kind: 'source', idx, initial: p })}
                    >
                      <Folder className="h-3.5 w-3.5" /> Browse
                    </Button>
                    {draft.sourcePaths.length > 1 && (
                      <Button
                        variant="ghost"
                        size="xs"
                        onClick={() =>
                          setDraft({
                            ...draft,
                            sourcePaths: draft.sourcePaths.filter((_, i) => i !== idx),
                          })
                        }
                      >
                        <Trash2 className="h-3.5 w-3.5" />
                      </Button>
                    )}
                  </div>
                ))}
                <SourcePathWarnings paths={draft.sourcePaths} />
              </div>

              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Transcode Cache Directory
                  </label>
                  <div className="flex gap-2">
                    <Input
                      className="font-mono"
                      value={draft.cacheDir}
                      onChange={(e) => setDraft({ ...draft, cacheDir: e.target.value })}
                    />
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() =>
                        setPickerTarget({ kind: 'cache', initial: draft.cacheDir })
                      }
                    >
                      <Folder className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Output Directory (optional — blank replaces original)
                  </label>
                  <div className="flex gap-2">
                    <Input
                      className="font-mono"
                      placeholder="Leave blank to replace in place"
                      value={draft.outputDir}
                      onChange={(e) => setDraft({ ...draft, outputDir: e.target.value })}
                    />
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() =>
                        setPickerTarget({ kind: 'output', initial: draft.outputDir || '/' })
                      }
                    >
                      <Folder className="h-3.5 w-3.5" />
                    </Button>
                  </div>
                </div>
              </div>

              <div className="flex flex-wrap gap-5 pt-1">
                <Switch
                  checked={draft.stagingMode}
                  onChange={(v) => setDraft({ ...draft, stagingMode: v })}
                  label="Staging Mode (require approval before replace)"
                />
                <Switch
                  checked={draft.paused}
                  onChange={(v) => setDraft({ ...draft, paused: v })}
                  label="Pause Library"
                />
              </div>

              <div className="space-y-3 rounded-xl border border-slate-800 bg-inset p-4">
                <h3 className="text-xs font-semibold text-slate-100">Scanning and file intake</h3>
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
                  {scannerInputs.map(({ field, label, min, max }) => (
                    <label key={field} className="block space-y-1 text-[11px] font-medium text-slate-300">
                      <span>{label}</span>
                      <Input
                        type="number" min={min} max={max} step={1}
                        value={draft[field]}
                        onChange={(event) => setDraft({ ...draft, [field]: event.target.value })}
                      />
                    </label>
                  ))}
                </div>
                <div className="flex flex-wrap gap-5">
                  <Switch
                    checked={draft.folderWatch}
                    onChange={(v) => setDraft({ ...draft, folderWatch: v })}
                    label="Real-time Folder Watch"
                  />
                  <Switch
                    checked={draft.scanOnStart}
                    onChange={(v) => setDraft({ ...draft, scanOnStart: v })}
                    label="Scan on server start"
                  />
                  <Switch
                    checked={draft.skipHardlinks}
                    onChange={(v) => setDraft({ ...draft, skipHardlinks: v })}
                    label="Skip hardlinked files"
                  />
                </div>
                <div className="space-y-1 text-[11px] text-slate-400">
                  <p>New and changed files must stay the same size and modification time before probing, transcoding or health checks. Set stable time to 0 to disable the delay.</p>
                  <p>Run 1–32 probes at once. An interval of 0 disables periodic scans. Folder watch and startup scans work independently.</p>
                  {draft.skipHardlinks && <p>Files with multiple hardlinks wait in Queues &amp; Files → Intake until only one link remains. Helm checks again on scans and every five minutes.</p>}
                </div>
              </div>

              <section className="space-y-3 rounded-xl border border-slate-800 bg-inset p-4">
                <h3 className="text-xs font-semibold text-slate-100">Staging capacity</h3>
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                  {capacityInputs.map(({ field, label, min, max }) => (
                    <label key={field} className="block space-y-1 text-[11px] font-medium text-slate-300">
                      <span>{label}</span>
                      <Input
                        type="number" min={min} max={max} step={1}
                        value={draft[field]}
                        onChange={(event) => setDraft({ ...draft, [field]: event.target.value })}
                      />
                    </label>
                  ))}
                </div>
                <div className="space-y-1 text-[11px] text-slate-400">
                  <p>New transcodes pause when staged outputs plus running transcodes reach the limit, or free space falls to the reserve. Health checks continue. Set either value to 0 to disable that limit.</p>
                  <p>Libraries sharing this cache use the strictest limits. Processing resumes automatically when capacity returns.</p>
                </div>
              </section>

              {/* Staged Auto-Expiry & Corrupted File Quarantine */}
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4 rounded-xl border border-slate-800 bg-inset p-4">
                <div className="space-y-3">
                  <div>
                    <div className="text-xs font-semibold text-slate-100">
                      Staged Auto-Expiry
                    </div>
                    <div className="text-[11px] text-slate-400">
                      Automatically clean up or commit staged outputs after a waiting period so cache storage stays bounded.
                    </div>
                  </div>
                  <div className="grid grid-cols-2 gap-2.5">
                    <div>
                      <label className="block text-[11px] font-medium text-slate-400 mb-1">
                        Expire After (Hours, 0 = Never)
                      </label>
                      <Input
                        type="number"
                        min={0}
                        max={8760}
                        value={draft.stagingAutoExpireHoursText}
                        onChange={(e) =>
                          setDraft({ ...draft, stagingAutoExpireHoursText: e.target.value })
                        }
                      />
                    </div>
                    <div>
                      <label className="block text-[11px] font-medium text-slate-400 mb-1">
                        Action on Expiry
                      </label>
                      <Select
                        value={draft.stagingExpireAction}
                        onChange={(e) =>
                          setDraft({
                            ...draft,
                            stagingExpireAction: e.target.value as StagingExpireAction,
                          })
                        }
                      >
                        <option value="reject">Auto-Reject (Reclaim Cache)</option>
                        <option value="approve">Auto-Approve (Commit Output)</option>
                      </Select>
                    </div>
                  </div>
                  <div className="flex flex-wrap gap-1.5 text-[11px]">
                    {[
                      { label: 'Off', val: '0' },
                      { label: '24h', val: '24' },
                      { label: '72h', val: '72' },
                      { label: '7d', val: '168' },
                    ].map((p) => (
                      <button
                        key={p.val}
                        type="button"
                        onClick={() =>
                          setDraft({ ...draft, stagingAutoExpireHoursText: p.val })
                        }
                        className={`rounded border px-2 py-0.5 font-mono transition ${
                          draft.stagingAutoExpireHoursText === p.val
                            ? 'border-cyan-500/60 bg-cyan-500/15 text-cyan-200'
                            : 'border-slate-700 bg-slate-800/70 text-slate-400 hover:text-slate-200'
                        }`}
                      >
                        {p.label}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="space-y-3">
                  <div>
                    <div className="text-xs font-semibold text-slate-100">
                      Corrupted File Quarantine
                    </div>
                    <div className="text-[11px] text-slate-400">
                      Isolate corrupted media files out of source folders (with 1-click Restore or Permanent Delete from Files).
                    </div>
                  </div>
                  <div>
                    <label className="block text-[11px] font-medium text-slate-400 mb-1">
                      Quarantine Directory (optional)
                    </label>
                    <div className="flex gap-2">
                      <Input
                        className="font-mono"
                        placeholder="/media/.helm-quarantine"
                        value={draft.quarantineDir}
                        onChange={(e) => setDraft({ ...draft, quarantineDir: e.target.value })}
                      />
                      <Button
                        variant="secondary"
                        size="xs"
                        onClick={() =>
                          setPickerTarget({
                            kind: 'quarantine',
                            initial: draft.quarantineDir || '/',
                          })
                        }
                      >
                        <Folder className="h-3.5 w-3.5" />
                      </Button>
                    </div>
                  </div>
                  <Switch
                    checked={draft.autoQuarantineCorrupted}
                    onChange={(v) => setDraft({ ...draft, autoQuarantineCorrupted: v })}
                    label="Auto-quarantine files with confirmed corruption"
                  />
                </div>
              </div>

              {/* Flow Assignment */}
              <div className="rounded-xl border border-slate-800 bg-inset p-4 space-y-3">
                <div className="flex items-center justify-between gap-3">
                  <div>
                    <div className="text-xs font-semibold text-slate-100">
                      Processing Pipeline (Flow Studio vs. Quick Profile)
                    </div>
                    <div className="text-[11px] text-slate-400">
                      Assign a visual Flow Studio graph for conditional branching, or leave unset to use the quick Transcode Profile below.
                    </div>
                  </div>
                  {draft.flowId && <Badge variant="cyan">Flow Active</Badge>}
                </div>
                <Select
                  value={draft.flowId}
                  onChange={(e) => setDraft({ ...draft, flowId: e.target.value })}
                >
                  <option value="">Use Built-In Transcode Profile (Quick Mode)</option>
                  {flows.map((f) => (
                    <option key={f.id} value={f.id}>
                      Flow: {f.name} (v{f.version})
                    </option>
                  ))}
                </Select>
              </div>

              {/* Transcode Profile */}
              <div
                className={`rounded-xl border border-slate-800 bg-inset p-4 space-y-4 ${
                  draft.flowId ? 'opacity-55' : ''
                }`}
              >
                <div className="flex items-center justify-between">
                  <div>
                    <div className="text-xs font-semibold text-slate-100">
                      Quick Transcode Profile
                    </div>
                    <div className="text-[11px] text-slate-400">
                      {draft.flowId
                        ? 'The assigned Flow controls encoding. Output checks still apply.'
                        : 'Direct FFmpeg, HandBrakeCLI, or MKVToolNix settings when no Flow is assigned.'}
                    </div>
                  </div>
                  <div className="flex items-center gap-2 flex-wrap">
                    <Select
                      className="!w-48"
                      value=""
                      onChange={(e) => {
                        const preset = profilePresets.find((p) => p.id === e.target.value);
                        if (preset) {
                          setProfile({ ...DEFAULT_PROFILE, ...preset.profile });
                          notify('success', 'Applied profile preset', preset.name);
                        }
                      }}
                    >
                      <option value="">Apply Quick Preset…</option>
                      {profilePresets.map((p) => (
                        <option key={p.id} value={p.id}>
                          {p.name}
                        </option>
                      ))}
                    </Select>
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => {
                        setCopiedProfile(false);
                        setProfileExportOpen(true);
                      }}
                      title="Export Quick Transcode Profile JSON"
                    >
                      <Download className="h-3.5 w-3.5" /> Export
                    </Button>
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => {
                        setProfileImportText('');
                        setProfileImportError(null);
                        setProfileImportOpen(true);
                      }}
                      title="Import Quick Transcode Profile JSON"
                    >
                      <Upload className="h-3.5 w-3.5" /> Import
                    </Button>
                    <Switch
                      checked={draft.transcodeProfile.enabled}
                      onChange={(v) => setProfile({ enabled: v })}
                      label="Enabled"
                    />
                  </div>
                </div>

                {draft.transcodeProfile.bilingualEpisode ? (
                  <div className="space-y-1 text-xs text-slate-300">
                    <p className="font-semibold text-cyan-300">Bilingual episode · manual staging · no auto-expiry</p>
                    <p>MKV · 10-bit HEVC · CPU medium CRF 14 · 1 second duration limit. Output can grow.</p>
                    <p>Keeps Japanese and English audio in order at AAC 192 kb/s. Japanese is the default when present.</p>
                    <p>Keeps English subtitles, including enm titles containing the word “English”, plus chapters and attachments.</p>
                    <p>Other audio and subtitles are removed. Choose another preset to customize settings.</p>
                    {draft.flowId && <p className="text-amber-300">Clear the assigned Flow before saving.</p>}
                  </div>
                ) : <>
                <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">Media Engine</label>
                    <Select
                      value={draft.transcodeProfile.engine}
                      onChange={(e) => {
                        const nextEngine = e.target.value as MediaEngine;
                        const patch: Partial<TranscodeProfile> = { engine: nextEngine };
                        if (nextEngine === 'mkvtoolnix') {
                          patch.targetContainer = 'mkv';
                        } else if (
                          nextEngine === 'handbrake' &&
                          draft.transcodeProfile.targetCodec === 'copy'
                        ) {
                          patch.targetCodec = 'hevc';
                        }
                        setProfile(patch);
                      }}
                    >
                      <option value="ffmpeg">FFmpeg</option>
                      <option value="handbrake">HandBrakeCLI</option>
                      <option value="mkvtoolnix">MKVToolNix (Remux / Track Filter)</option>
                    </Select>
                  </div>

                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">Target Codec</label>
                    <Select
                      value={draft.transcodeProfile.targetCodec}
                      onChange={(e) => setProfile({ targetCodec: e.target.value })}
                      disabled={draft.transcodeProfile.engine === 'mkvtoolnix'}
                    >
                      <option value="hevc">HEVC (H.265)</option>
                      <option value="av1">AV1</option>
                      <option value="h264">H.264 (AVC)</option>
                      {draft.transcodeProfile.engine !== 'handbrake' && (
                        <option value="copy">Copy (Remux only)</option>
                      )}
                    </Select>
                  </div>

                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">Container</label>
                    <Select
                      value={draft.transcodeProfile.targetContainer}
                      onChange={(e) => setProfile({ targetContainer: e.target.value })}
                      disabled={draft.transcodeProfile.engine === 'mkvtoolnix'}
                    >
                      <option value="mkv">MKV</option>
                      {draft.transcodeProfile.engine !== 'mkvtoolnix' && (
                        <option value="mp4">MP4</option>
                      )}
                    </Select>
                  </div>

                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">
                      Hardware Acceleration
                    </label>
                    <Select
                      value={draft.transcodeProfile.hwAccel}
                      onChange={(e) =>
                        setProfile({ hwAccel: e.target.value as HwAccelPreference })
                      }
                      disabled={draft.transcodeProfile.engine === 'mkvtoolnix'}
                    >
                      <option value="auto">Auto (NVENC → VAAPI → QSV → CPU)</option>
                      <option value="nvenc">NVIDIA NVENC</option>
                      <option value="vaapi">Linux VAAPI</option>
                      <option value="qsv">Intel QSV</option>
                      <option value="amf">AMD AMF</option>
                      <option value="videotoolbox">Apple VideoToolbox</option>
                      <option value="cpu">CPU Software Only</option>
                    </Select>
                  </div>

                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">
                      Quality (CRF / CQ)
                    </label>
                    <Input
                      type="number"
                      min={10}
                      max={45}
                      value={draft.transcodeProfile.quality}
                      onChange={(e) => setProfile({ quality: Number(e.target.value) || 24 })}
                    />
                  </div>

                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">Audio Mode</label>
                    <Select
                      value={draft.transcodeProfile.audioMode}
                      onChange={(e) => setProfile({ audioMode: e.target.value })}
                    >
                      <option value="copy">Copy Original Audio</option>
                      <option value="aac_stereo">AAC Stereo (192k)</option>
                      <option value="aac_51">AAC 5.1 (384k)</option>
                      <option value="opus">Opus (160k)</option>
                    </Select>
                  </div>
                </div>

                {draft.transcodeProfile.engine === 'handbrake' && (
                  <div>
                    <label className="block text-[11px] text-slate-400 mb-1">
                      HandBrakeCLI Preset Name
                    </label>
                    <Input
                      value={draft.transcodeProfile.handbrakePreset ?? ''}
                      onChange={(e) => setProfile({ handbrakePreset: e.target.value })}
                      placeholder="Fast 1080p30"
                    />
                  </div>
                )}

                <div className="flex flex-wrap gap-5">
                  <Switch
                    checked={draft.transcodeProfile.skipIfAlreadyTargetCodec}
                    onChange={(v) => setProfile({ skipIfAlreadyTargetCodec: v })}
                    label="Skip if already target codec & container"
                  />
                  <Switch
                    checked={draft.transcodeProfile.rejectIfLarger}
                    onChange={(v) => setProfile({ rejectIfLarger: v })}
                    label="Reject output if larger than original"
                  />
                  <Switch
                    checked={draft.transcodeProfile.stripSubtitles}
                    onChange={(v) => setProfile({ stripSubtitles: v })}
                    label="Strip subtitle tracks"
                  />
                </div>
                </>}
              </div>

              {!draft.transcodeProfile.bilingualEpisode && (
              <div className="rounded-xl border border-slate-800 bg-inset p-4 space-y-4">
                <div>
                  <div className="text-xs font-semibold text-slate-100">Output checks</div>
                  <p className="text-[11px] text-slate-400">
                    Applies to both Quick Profile and Flow jobs before staging or replacement.
                  </p>
                </div>
                <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                  <div className="space-y-2">
                    <Switch
                      checked={draft.transcodeProfile.stripAttachments}
                      onChange={(v) => setProfile({ stripAttachments: v })}
                      label="Remove embedded attachments"
                    />
                    {draft.transcodeProfile.stripAttachments ? (
                      <p className="flex items-start gap-2 text-[11px] text-amber-200">
                        <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                        Outputs will lose embedded fonts and cover art. Styled subtitles may look different.
                      </p>
                    ) : (
                      <p className="text-[11px] text-slate-400">
                        Helm keeps embedded fonts by default and stops if the output cannot preserve them.
                        Use MKVToolNix to keep embedded cover art.
                      </p>
                    )}
                  </div>
                  <div className="space-y-2">
                    <label htmlFor="duration-tolerance" className="block text-[11px] text-slate-300">
                      Maximum duration difference (seconds)
                    </label>
                    <Input
                      id="duration-tolerance"
                      type="number"
                      min={0}
                      max={3600}
                      step="any"
                      placeholder="Use percentage tolerance"
                      value={draft.transcodeProfile.durationToleranceSecs ?? ''}
                      onChange={({ target }) => setProfile({
                        durationToleranceSecs: target.value === '' ? null : target.valueAsNumber,
                      })}
                    />
                    <p className="text-[11px] text-slate-400">
                      Set a limit for every clip, including short ones. Leave blank to use percentage
                      checks on clips longer than five seconds.
                    </p>
                  </div>
                </div>
              </div>

              )}

              {/* Filters */}
              <div className="grid grid-cols-1 md:grid-cols-2 gap-4">
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Included Extensions (comma-separated)
                  </label>
                  <Input
                    className="font-mono"
                    value={draft.containerFilterText}
                    onChange={(e) => setDraft({ ...draft, containerFilterText: e.target.value })}
                  />
                </div>
                <div>
                  <label className="block text-[11px] font-medium text-slate-400 mb-1">
                    Exclude Path Substrings (comma-separated)
                  </label>
                  <Input
                    className="font-mono"
                    placeholder="sample, trailers, .recycle"
                    value={draft.excludePatternsText}
                    onChange={(e) => setDraft({ ...draft, excludePatternsText: e.target.value })}
                  />
                </div>
              </div>

              <ScheduleGrid
                title="Library Active Schedule"
                description="Green hours allow new jobs when a node is also available."
                value={draft.schedule}
                onChange={(schedule) => setDraft({ ...draft, schedule })}
                currentSlot={health?.serverScheduleSlot}
                timezoneLabel={health?.serverTimezone}
              />
            </div>
          </Panel>
        )}
      </div>

      <DirectoryPickerModal
        open={pickerTarget !== null}
        initialPath={pickerTarget?.initial}
        onClose={() => setPickerTarget(null)}
        onSelect={(selected) => {
          if (!draft || !pickerTarget) return;
          if (pickerTarget.kind === 'source') {
            const next = [...draft.sourcePaths];
            next[pickerTarget.idx] = selected;
            setDraft({ ...draft, sourcePaths: next });
          } else if (pickerTarget.kind === 'cache') {
            setDraft({ ...draft, cacheDir: selected });
          } else if (pickerTarget.kind === 'quarantine') {
            setDraft({ ...draft, quarantineDir: selected });
          } else {
            setDraft({ ...draft, outputDir: selected });
          }
        }}
      />

      {/* Export Quick Transcode Profile Modal */}
      <Modal
        open={profileExportOpen && Boolean(draft)}
        onClose={() => setProfileExportOpen(false)}
        title={`Export Quick Profile: ${draft?.name || 'Library'}`}
        maxWidth="max-w-xl"
      >
        {draft && (() => {
          const bundle: ProfileBundle = {
            schemaVersion: 1,
            kind: 'helm.profile',
            name: draft.name.trim() || 'Helm Quick Profile',
            description: `Exported from library "${draft.name.trim() || 'Library'}"`,
            exportedAt: new Date().toISOString(),
            profile: draft.transcodeProfile,
          };
          const jsonText = JSON.stringify(bundle, null, 2);
          return (
            <div className="space-y-3.5 text-xs">
              <div className="flex items-center gap-2 flex-wrap">
                <Badge variant="cyan" className="font-mono">
                  helm.profile v1
                </Badge>
                <Badge variant="neutral" className="font-mono">
                  {draft.transcodeProfile.engine} · {draft.transcodeProfile.targetCodec} →{' '}
                  {draft.transcodeProfile.targetContainer} · CQ {draft.transcodeProfile.quality}
                </Badge>
              </div>
              <pre className="rounded-lg border border-slate-800 bg-code p-3 font-mono text-[10.5px] text-slate-300 overflow-x-auto max-h-72 leading-relaxed">
                {jsonText}
              </pre>
              <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
                <Button variant="ghost" onClick={() => setProfileExportOpen(false)}>
                  Close
                </Button>
                <Button
                  variant="secondary"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(jsonText);
                      setCopiedProfile(true);
                      setTimeout(() => setCopiedProfile(false), 1800);
                    } catch {
                      notify('error', 'Clipboard unavailable');
                    }
                  }}
                >
                  {copiedProfile ? (
                    <Check className="h-3.5 w-3.5 text-emerald-400" />
                  ) : (
                    <Copy className="h-3.5 w-3.5" />
                  )}
                  {copiedProfile ? 'Copied JSON' : 'Copy JSON'}
                </Button>
                <Button
                  variant="primary"
                  onClick={() => {
                    const blob = new Blob([jsonText], { type: 'application/json' });
                    const url = URL.createObjectURL(blob);
                    const a = document.createElement('a');
                    a.href = url;
                    const slug = (draft.name || 'helm-profile')
                      .toLowerCase()
                      .replace(/[^a-z0-9]+/g, '-')
                      .replace(/^-|-$/g, '');
                    a.download = `${slug || 'helm-profile'}.helm-profile.json`;
                    a.click();
                    URL.revokeObjectURL(url);
                    notify('success', 'Profile exported', a.download);
                  }}
                >
                  <Download className="h-3.5 w-3.5" /> Download .helm-profile.json
                </Button>
              </div>
            </div>
          );
        })()}
      </Modal>

      {/* Import Quick Transcode Profile Modal */}
      <Modal
        open={profileImportOpen && Boolean(draft)}
        onClose={closeProfileImportModal}
        title="Import Quick Transcode Profile (.helm-profile.json)"
        maxWidth="max-w-xl"
      >
        <div className="space-y-3.5 text-xs">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <span className="text-slate-400">
              Upload a <span className="font-mono text-slate-200">.helm-profile.json</span> file or paste JSON below.
            </span>
            <label className="inline-flex items-center gap-1.5 rounded-lg border border-slate-700 bg-slate-800/90 px-2.5 py-1 text-[11px] font-medium text-slate-200 hover:bg-slate-700 cursor-pointer">
              <Upload className="h-3.5 w-3.5" /> Choose File
              <input
                type="file"
                accept=".json"
                className="hidden"
                onChange={async (e) => {
                  const f = e.target.files?.[0];
                  if (f) {
                    setProfileImportText(await f.text());
                    setProfileImportError(null);
                  }
                  e.target.value = '';
                }}
              />
            </label>
          </div>

          <Textarea
            rows={10}
            value={profileImportText}
            onChange={(e) => {
              setProfileImportText(e.target.value);
              setProfileImportError(null);
            }}
            placeholder='{"schemaVersion":1,"kind":"helm.profile","profile":{"enabled":true,"engine":"ffmpeg","targetCodec":"hevc",...}}'
            className="font-mono text-[11px] leading-relaxed"
          />

          {profileImportError && (
            <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 p-2.5 text-rose-200">
              {profileImportError}
            </div>
          )}

          <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
            <Button variant="ghost" onClick={closeProfileImportModal}>
              Cancel
            </Button>
            <Button
              variant="primary"
              disabled={!profileImportText.trim() || validatingProfile}
              onClick={async () => {
                setProfileImportError(null);
                let parsed: unknown;
                try {
                  parsed = JSON.parse(profileImportText);
                } catch (e) {
                  setProfileImportError(
                    `Invalid JSON: ${e instanceof Error ? e.message : 'parse error'}`,
                  );
                  return;
                }
                const capturedSession = draftSessionRef.current;
                const capturedReq = ++profileImportReqRef.current;
                setValidatingProfile(true);
                try {
                  const res = await helmApi.validateProfileBundle(parsed);
                  if (
                    draftSessionRef.current !== capturedSession ||
                    profileImportReqRef.current !== capturedReq
                  ) {
                    return;
                  }
                  setProfile({ ...DEFAULT_PROFILE, ...res.profile });
                  setProfileImportOpen(false);
                  notify(
                    'success',
                    'Profile applied to draft',
                    `${res.name ?? `${res.profile.engine} ${res.profile.targetCodec}`} — click Save Library to persist`,
                  );
                  if (res.warnings.length > 0) {
                    notify('warn', 'Profile import warnings', res.warnings.join(' '));
                  }
                } catch (e) {
                  if (
                    draftSessionRef.current !== capturedSession ||
                    profileImportReqRef.current !== capturedReq
                  ) {
                    return;
                  }
                  setProfileImportError(
                    e instanceof Error ? e.message : 'Profile validation failed',
                  );
                } finally {
                  if (
                    draftSessionRef.current === capturedSession &&
                    profileImportReqRef.current === capturedReq
                  ) {
                    setValidatingProfile(false);
                  }
                }
              }}
            >
              <Upload className="h-3.5 w-3.5" />
              {validatingProfile ? 'Validating…' : 'Validate & Apply to Draft'}
            </Button>
          </div>
        </div>
      </Modal>

      <RevisionHistoryModal
        open={Boolean(historyOpen && draft?.id)}
        onClose={() => setHistoryOpen(false)}
        entityType="library"
        entityName={draft?.name ?? ''}
        revisions={libraryRevisions}
        loading={libraryRevisionsLoading}
        canRestore={canWrite}
        onRestore={handleRestoreLibraryRevision}
      />
    </div>
  );
}
