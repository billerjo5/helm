import React, { useEffect, useState } from 'react';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import {
  ArrowDown,
  ArrowUp,
  Calendar,
  ExternalLink,
  Filter,
  FolderOpen,
  FolderSearch,
  Layers,
  Plus,
  RefreshCw,
  Save,
  ShieldAlert,
  Square,
  Trash2,
  Workflow,
} from 'lucide-react';
import { tdarrApi } from '../api/tdarr';
import {
  Badge,
  Button,
  EmptyState,
  Input,
  Panel,
  PanelHeader,
  Select,
  Switch,
} from '../components/ui';
import { DirectoryPickerModal } from '../components/DirectoryPickerModal';
import { useToast } from '../components/Toast';
import { formatGB, generateId } from '../lib/format';
import type { LibrarySettings } from '../types/tdarr';

type LibSubTab = 'source' | 'pipeline' | 'filters' | 'schedule' | 'danger';
const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

export function LibrariesPage({ onOpenFlow }: { onOpenFlow: (flowId: string) => void }) {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: libraries = [] } = useQuery({
    queryKey: ['libraries'],
    queryFn: tdarrApi.getLibraries,
  });

  const { data: flows = [] } = useQuery({
    queryKey: ['flows'],
    queryFn: tdarrApi.getFlows,
  });

  const { data: communityClassic = [] } = useQuery({
    queryKey: ['classic-plugins-community'],
    queryFn: () => tdarrApi.searchClassicPlugins('Community', ''),
  });

  const [selectedId, setSelectedId] = useState<string>('');
  const [subTab, setSubTab] = useState<LibSubTab>('source');
  const [draft, setDraft] = useState<LibrarySettings | null>(null);
  const [dirty, setDirty] = useState(false);
  const [pickerField, setPickerField] = useState<'folder' | 'cache' | 'output' | null>(null);
  const [pluginSearch, setPluginSearch] = useState('');

  const activeId = selectedId || libraries[0]?._id || '';
  const selectedLib = libraries.find((l) => l._id === activeId) || null;

  useEffect(() => {
    if (selectedLib) {
      setDraft(structuredClone(selectedLib));
      setDirty(false);
    } else {
      setDraft(null);
    }
  }, [selectedLib?._id, selectedLib?.name, selectedLib?.processLibrary, selectedLib?.flowId]);

  const { data: scannerStatus } = useQuery({
    queryKey: ['scanner-status', activeId],
    queryFn: () => tdarrApi.getFileScannerStatus(activeId),
    enabled: !!activeId,
    refetchInterval: 4000,
  });

  const saveLib = useMutation({
    mutationFn: (patch: Partial<LibrarySettings>) =>
      tdarrApi.crudPatch<LibrarySettings>('LibrarySettingsJSONDB', draft!._id, patch),
    onSuccess: () => {
      qc.invalidateQueries({ queryKey: ['libraries'] });
      qc.invalidateQueries({ queryKey: ['statistics'] });
      setDirty(false);
      notify('success', 'Library saved (merge-safe)');
    },
    onError: (e) => notify('error', 'Failed to save library', String(e)),
  });

  const createLibrary = async () => {
    const id = generateId(9);
    const defaultSchedule = Array.from({ length: 168 }, (_, i) => ({
      _id: String(i),
      checked: true,
    }));
    const newLib: LibrarySettings = {
      _id: id,
      name: `New Library ${libraries.length + 1}`,
      priority: libraries.length,
      folder: '/media',
      cache: '/temp',
      output: '.',
      container: '.mkv',
      containerFilter: 'mkv,mp4,mov,m4v,mpg,mpeg,avi,flv,webm,wmv,ts',
      processLibrary: false,
      processTranscodes: true,
      processHealthChecks: true,
      folderWatching: false,
      folderWatchScanInterval: 30,
      scannerThreadCount: 2,
      flowId: '',
      pluginIDs: [],
      schedule: defaultSchedule,
      createdAt: Date.now(),
    };
    try {
      await tdarrApi.crudInsert('LibrarySettingsJSONDB', id, newLib);
      await qc.invalidateQueries({ queryKey: ['libraries'] });
      setSelectedId(id);
      notify('success', 'Created new library');
    } catch (e) {
      notify('error', 'Could not create library', String(e));
    }
  };

  const updateField = <K extends keyof LibrarySettings>(key: K, value: LibrarySettings[K]) => {
    if (!draft) return;
    setDraft({ ...draft, [key]: value });
    setDirty(true);
  };

  const triggerScan = async (mode: 'scanFindNew' | 'scanFresh') => {
    if (!draft) return;
    try {
      await tdarrApi.scanLibrary(draft._id, mode, '');
      notify('info', mode === 'scanFresh' ? 'Fresh scan started' : 'Scan (find new) started');
      qc.invalidateQueries({ queryKey: ['scanner-status', draft._id] });
    } catch (e) {
      notify('error', 'Scan failed', String(e));
    }
  };

  const toggleWatch = async (next: boolean) => {
    if (!draft) return;
    updateField('folderWatching', next);
    try {
      await tdarrApi.crudPatch('LibrarySettingsJSONDB', draft._id, { folderWatching: next });
      await tdarrApi.toggleFolderWatch(draft._id, draft.folder, next);
      qc.invalidateQueries({ queryKey: ['libraries'] });
      notify('info', next ? 'Folder watch enabled' : 'Folder watch disabled');
    } catch (e) {
      notify('error', 'Failed to toggle folder watch', String(e));
    }
  };

  const isScanning =
    scannerStatus &&
    typeof scannerStatus === 'object' &&
    Boolean((scannerStatus as Record<string, unknown>).running || (scannerStatus as Record<string, unknown>).status === 'Scanning');

  return (
    <div className="grid grid-cols-1 gap-4 lg:grid-cols-12">
      {/* Left Library Rail */}
      <Panel className="lg:col-span-3 flex flex-col">
        <PanelHeader
          icon={<FolderOpen className="h-4 w-4 text-cyan-400" />}
          title={`Libraries (${libraries.length})`}
          action={
            <Button size="xs" variant="primary" onClick={createLibrary}>
              <Plus className="h-3.5 w-3.5" /> New
            </Button>
          }
        />
        <div className="divide-y divide-slate-800/70">
          {libraries.length === 0 ? (
            <div className="p-6 text-center text-xs text-slate-500">No libraries yet.</div>
          ) : (
            libraries.map((lib) => {
              const active = lib._id === activeId;
              return (
                <button
                  key={lib._id}
                  onClick={() => setSelectedId(lib._id)}
                  className={`w-full px-3.5 py-3 text-left transition-colors cursor-pointer ${
                    active ? 'bg-cyan-500/10 border-l-2 border-l-cyan-400' : 'hover:bg-slate-800/40'
                  }`}
                >
                  <div className="flex items-center justify-between gap-2">
                    <span className="truncate text-xs font-semibold text-slate-100">{lib.name}</span>
                    <Badge variant={lib.processLibrary ? 'emerald' : 'amber'}>
                      {lib.processLibrary ? 'Active' : 'Paused'}
                    </Badge>
                  </div>
                  <div className="mt-1 truncate font-mono text-[11px] text-slate-500">
                    {lib.folder}
                  </div>
                  <div className="mt-1.5 flex items-center gap-2 text-[10px] font-mono text-slate-400">
                    {lib.flowId ? (
                      <span className="text-violet-300 truncate">flow:{lib.flowId}</span>
                    ) : (
                      <span>{lib.pluginIDs?.length ?? 0} plugins</span>
                    )}
                    <span>· {formatGB(lib.sizeDiff ?? 0)}</span>
                  </div>
                </button>
              );
            })
          )}
        </div>
      </Panel>

      {/* Right Library Editor */}
      <div className="lg:col-span-9 space-y-3">
        {!draft ? (
          <Panel>
            <EmptyState
              icon={<FolderOpen className="h-6 w-6" />}
              title="Select or create a library"
              description="Libraries define source folders, transcode flows or plugin stacks, schedules, and file filters."
              action={
                <Button variant="primary" onClick={createLibrary}>
                  <Plus className="h-3.5 w-3.5" /> Create Library
                </Button>
              }
            />
          </Panel>
        ) : (
          <Panel>
            {/* Header Bar */}
            <div className="flex flex-wrap items-center justify-between gap-3 border-b border-slate-800 px-4 py-3">
              <div className="flex items-center gap-3 min-w-0">
                <Input
                  value={draft.name}
                  onChange={(e) => updateField('name', e.target.value)}
                  className="max-w-xs font-semibold text-sm"
                />
                <Switch
                  checked={!!draft.processLibrary}
                  onChange={(v) => updateField('processLibrary', v)}
                  label="Process Library"
                />
              </div>
              <div className="flex flex-wrap items-center gap-1.5">
                <Button size="xs" variant="secondary" onClick={() => triggerScan('scanFindNew')}>
                  <FolderSearch className="h-3.5 w-3.5 text-cyan-400" /> Scan (Find New)
                </Button>
                <Button size="xs" variant="secondary" onClick={() => triggerScan('scanFresh')}>
                  <RefreshCw className="h-3.5 w-3.5" /> Scan (Fresh)
                </Button>
                {isScanning && (
                  <Button
                    size="xs"
                    variant="danger"
                    onClick={() => tdarrApi.killFileScanner(draft._id)}
                  >
                    <Square className="h-3 w-3" /> Stop Scan
                  </Button>
                )}
                <Button
                  size="xs"
                  variant={dirty ? 'primary' : 'secondary'}
                  disabled={!dirty || saveLib.isPending}
                  onClick={() => saveLib.mutate(draft)}
                >
                  <Save className="h-3.5 w-3.5" /> {dirty ? 'Save Changes' : 'Saved'}
                </Button>
              </div>
            </div>

            {/* Sub-tabs */}
            <div className="flex flex-wrap items-center gap-1 border-b border-slate-800/80 bg-[#090d14] px-3 py-1.5">
              {(
                [
                  ['source', 'Source & Output', FolderOpen],
                  ['pipeline', 'Flow & Plugins', Workflow],
                  ['filters', 'Filters', Filter],
                  ['schedule', 'Schedule', Calendar],
                  ['danger', 'Danger Zone', ShieldAlert],
                ] as const
              ).map(([id, label, Icon]) => (
                <button
                  key={id}
                  onClick={() => setSubTab(id)}
                  className={`flex items-center gap-1.5 rounded-lg px-2.5 py-1.5 text-xs font-medium cursor-pointer ${
                    subTab === id
                      ? 'bg-cyan-500/15 text-cyan-200 border border-cyan-500/35'
                      : 'text-slate-400 hover:bg-slate-800/60 hover:text-slate-200 border border-transparent'
                  }`}
                >
                  <Icon className="h-3.5 w-3.5" />
                  {label}
                </button>
              ))}
            </div>

            {/* Sub-tab content */}
            <div className="p-4">
              {subTab === 'source' && (
                <div className="space-y-4">
                  <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                    <div>
                      <label className="mb-1 block text-[11px] font-medium text-slate-400">
                        Source Folder
                      </label>
                      <div className="flex gap-1.5">
                        <Input
                          value={draft.folder}
                          onChange={(e) => updateField('folder', e.target.value)}
                          className="font-mono"
                        />
                        <Button
                          size="sm"
                          variant="secondary"
                          onClick={() => setPickerField('folder')}
                        >
                          Browse
                        </Button>
                      </div>
                    </div>

                    <div>
                      <label className="mb-1 block text-[11px] font-medium text-slate-400">
                        Transcode Cache Folder
                      </label>
                      <div className="flex gap-1.5">
                        <Input
                          value={draft.cache}
                          onChange={(e) => updateField('cache', e.target.value)}
                          className="font-mono"
                        />
                        <Button
                          size="sm"
                          variant="secondary"
                          onClick={() => setPickerField('cache')}
                        >
                          Browse
                        </Button>
                      </div>
                    </div>

                    <div>
                      <label className="mb-1 block text-[11px] font-medium text-slate-400">
                        Output Folder (for Folder-to-Folder)
                      </label>
                      <div className="flex gap-1.5">
                        <Input
                          value={draft.output || ''}
                          onChange={(e) => updateField('output', e.target.value)}
                          className="font-mono"
                        />
                        <Button
                          size="sm"
                          variant="secondary"
                          onClick={() => setPickerField('output')}
                        >
                          Browse
                        </Button>
                      </div>
                    </div>

                    <div>
                      <label className="mb-1 block text-[11px] font-medium text-slate-400">
                        Container Filter (comma-separated extensions)
                      </label>
                      <Input
                        value={draft.containerFilter || ''}
                        onChange={(e) => updateField('containerFilter', e.target.value)}
                        className="font-mono"
                      />
                    </div>
                  </div>

                  <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-3 pt-1">
                    {(
                      [
                        ['processTranscodes', 'Process Transcodes'],
                        ['processHealthChecks', 'Process Health Checks'],
                        ['scanOnStart', 'Scan on Server Start'],
                        ['scheduledScanFindNew', 'Hourly Scan (Find New)'],
                        ['folderToFolderConversion', 'Folder-to-Folder Output'],
                        ['holdNewFiles', 'Hold New Files Before Processing'],
                        ['mediaInfoScan', 'MediaInfo Scan'],
                        ['exifToolScan', 'ExifTool Scan'],
                        ['closedCaptionScan', 'Closed Caption Scan'],
                      ] as const
                    ).map(([key, label]) => (
                      <div
                        key={key}
                        className="flex items-center justify-between rounded-lg border border-slate-800/80 bg-[#090d14] px-3 py-2"
                      >
                        <span className="text-xs text-slate-300">{label}</span>
                        <Switch
                          checked={!!draft[key]}
                          onChange={(v) => updateField(key, v)}
                        />
                      </div>
                    ))}
                    <div className="flex items-center justify-between rounded-lg border border-slate-800/80 bg-[#090d14] px-3 py-2">
                      <span className="text-xs text-slate-300">Folder Watch (Live)</span>
                      <Switch checked={!!draft.folderWatching} onChange={toggleWatch} />
                    </div>
                  </div>
                </div>
              )}

              {subTab === 'pipeline' && (
                <div className="space-y-4">
                  {/* Flow Assignment */}
                  <div className="rounded-xl border border-violet-500/25 bg-violet-500/5 p-3.5">
                    <div className="flex flex-wrap items-center justify-between gap-2 mb-2">
                      <div>
                        <div className="text-xs font-semibold text-violet-200 flex items-center gap-1.5">
                          <Workflow className="h-4 w-4 text-violet-400" /> Assigned Tdarr Flow
                        </div>
                        <p className="text-[11px] text-slate-400 mt-0.5">
                          When a Flow is selected, Tdarr runs it instead of the classic plugin stack.
                        </p>
                      </div>
                      {draft.flowId && (
                        <Button
                          size="xs"
                          variant="secondary"
                          onClick={() => onOpenFlow(draft.flowId!)}
                        >
                          Open in Flows Studio <ExternalLink className="h-3 w-3" />
                        </Button>
                      )}
                    </div>
                    <Select
                      value={draft.flowId || ''}
                      onChange={(e) => updateField('flowId', e.target.value)}
                    >
                      <option value="">— None (use Classic Plugin Stack) —</option>
                      {flows.map((f) => (
                        <option key={f._id} value={f._id}>
                          {f.name} ({f._id})
                        </option>
                      ))}
                    </Select>
                  </div>

                  {/* Classic Plugin Stack */}
                  <div>
                    <div className="flex items-center justify-between mb-2">
                      <h3 className="text-xs font-semibold text-slate-200 flex items-center gap-1.5">
                        <Layers className="h-3.5 w-3.5 text-cyan-400" /> Classic Plugin Stack (
                        {draft.pluginIDs?.length ?? 0})
                      </h3>
                    </div>

                    <div className="space-y-1.5">
                      {(draft.pluginIDs || []).map((p, idx) => (
                        <div
                          key={`${p.id}-${idx}`}
                          className="flex items-center justify-between gap-2 rounded-lg border border-slate-800 bg-[#090d14] px-3 py-2 text-xs"
                        >
                          <div className="flex items-center gap-2.5 min-w-0">
                            <span className="font-mono text-[11px] text-slate-500 w-5">
                              {idx + 1}.
                            </span>
                            <Switch
                              checked={p.checked !== false}
                              onChange={(v) => {
                                const next = [...(draft.pluginIDs || [])];
                                next[idx] = { ...p, checked: v };
                                updateField('pluginIDs', next);
                              }}
                            />
                            <span className="truncate font-mono text-slate-200">{p.id}</span>
                            <Badge variant="neutral">{p.source || 'Community'}</Badge>
                          </div>
                          <div className="flex items-center gap-1 shrink-0">
                            <Button
                              size="xs"
                              variant="ghost"
                              disabled={idx === 0}
                              onClick={() => {
                                const next = [...(draft.pluginIDs || [])];
                                [next[idx - 1], next[idx]] = [next[idx], next[idx - 1]];
                                updateField('pluginIDs', next);
                              }}
                            >
                              <ArrowUp className="h-3 w-3" />
                            </Button>
                            <Button
                              size="xs"
                              variant="ghost"
                              disabled={idx === (draft.pluginIDs?.length || 0) - 1}
                              onClick={() => {
                                const next = [...(draft.pluginIDs || [])];
                                [next[idx + 1], next[idx]] = [next[idx], next[idx + 1]];
                                updateField('pluginIDs', next);
                              }}
                            >
                              <ArrowDown className="h-3 w-3" />
                            </Button>
                            <Button
                              size="xs"
                              variant="ghost"
                              onClick={() => {
                                const next = (draft.pluginIDs || []).filter((_, i) => i !== idx);
                                updateField('pluginIDs', next);
                              }}
                            >
                              <Trash2 className="h-3 w-3 text-rose-400" />
                            </Button>
                          </div>
                        </div>
                      ))}
                    </div>

                    {/* Quick Add Classic Plugin */}
                    <div className="mt-3 rounded-lg border border-slate-800/80 bg-[#090d14] p-3">
                      <div className="text-[11px] font-medium text-slate-400 mb-1.5">
                        Add Community Classic Plugin
                      </div>
                      <Input
                        value={pluginSearch}
                        onChange={(e) => setPluginSearch(e.target.value)}
                        placeholder="Search classic plugins by name or ID…"
                      />
                      {pluginSearch.trim() && (
                        <div className="mt-2 max-h-44 overflow-y-auto divide-y divide-slate-800/60">
                          {communityClassic
                            .filter((p) =>
                              `${p.id} ${p.Name || ''} ${p.Description || ''}`
                                .toLowerCase()
                                .includes(pluginSearch.toLowerCase()),
                            )
                            .slice(0, 12)
                            .map((p) => (
                              <div
                                key={p.id}
                                className="flex items-center justify-between gap-2 py-1.5 text-xs"
                              >
                                <div className="min-w-0">
                                  <div className="truncate font-medium text-slate-200">
                                    {p.Name || p.id}
                                  </div>
                                  <div className="truncate font-mono text-[10px] text-slate-500">
                                    {p.id}
                                  </div>
                                </div>
                                <Button
                                  size="xs"
                                  variant="secondary"
                                  onClick={() => {
                                    const next = [
                                      ...(draft.pluginIDs || []),
                                      {
                                        id: p.id,
                                        checked: true,
                                        source: 'Community',
                                        priority: (draft.pluginIDs?.length || 0),
                                        InputsDB: {},
                                      },
                                    ];
                                    updateField('pluginIDs', next);
                                    setPluginSearch('');
                                  }}
                                >
                                  <Plus className="h-3 w-3" /> Add
                                </Button>
                              </div>
                            ))}
                        </div>
                      )}
                    </div>
                  </div>
                </div>
              )}

              {subTab === 'filters' && (
                <div className="grid grid-cols-1 gap-3 md:grid-cols-2">
                  <div>
                    <label className="mb-1 block text-[11px] font-medium text-slate-400">
                      Folders to Ignore (comma-separated substrings)
                    </label>
                    <Input
                      value={draft.foldersToIgnore || ''}
                      onChange={(e) => updateField('foldersToIgnore', e.target.value)}
                      placeholder=".Recycle.Bin, @eaDir, extras"
                      className="font-mono"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] font-medium text-slate-400">
                      Skip Codecs (comma-separated)
                    </label>
                    <Input
                      value={draft.filterCodecsSkip || ''}
                      onChange={(e) => updateField('filterCodecsSkip', e.target.value)}
                      placeholder="hevc, av1"
                      className="font-mono"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] font-medium text-slate-400">
                      Skip Resolutions (comma-separated)
                    </label>
                    <Input
                      value={draft.filterResolutionsSkip || ''}
                      onChange={(e) => updateField('filterResolutionsSkip', e.target.value)}
                      placeholder="4KUHD, 480p"
                      className="font-mono"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-[11px] font-medium text-slate-400">
                      Skip Containers (comma-separated)
                    </label>
                    <Input
                      value={draft.filterContainersSkip || ''}
                      onChange={(e) => updateField('filterContainersSkip', e.target.value)}
                      placeholder="iso, img"
                      className="font-mono"
                    />
                  </div>
                  <div className="flex items-center justify-between rounded-lg border border-slate-800/80 bg-[#090d14] px-3 py-2">
                    <span className="text-xs text-slate-300">Skip Hardlinked Files</span>
                    <Switch
                      checked={!!draft.filterHardlinked}
                      onChange={(v) => updateField('filterHardlinked', v)}
                    />
                  </div>
                  <div className="flex items-center justify-between rounded-lg border border-slate-800/80 bg-[#090d14] px-3 py-2">
                    <span className="text-xs text-slate-300">Case-Insensitive Folder Ignore</span>
                    <Switch
                      checked={!!draft.foldersToIgnoreCaseInsensitive}
                      onChange={(v) => updateField('foldersToIgnoreCaseInsensitive', v)}
                    />
                  </div>
                </div>
              )}

              {subTab === 'schedule' && (
                <div className="space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <p className="text-xs text-slate-400">
                      Click any hour block to allow/disallow library processing during that hour.
                    </p>
                    <div className="flex items-center gap-1.5">
                      <Button
                        size="xs"
                        variant="secondary"
                        onClick={() =>
                          updateField(
                            'schedule',
                            Array.from({ length: 168 }, (_, i) => ({
                              _id: String(i),
                              checked: true,
                            })),
                          )
                        }
                      >
                        Enable All
                      </Button>
                      <Button
                        size="xs"
                        variant="secondary"
                        onClick={() =>
                          updateField(
                            'schedule',
                            Array.from({ length: 168 }, (_, i) => ({
                              _id: String(i),
                              checked: false,
                            })),
                          )
                        }
                      >
                        Disable All
                      </Button>
                    </div>
                  </div>
                  <div className="overflow-x-auto">
                    <div className="min-w-[640px] space-y-1">
                      <div className="grid grid-cols-[44px_repeat(24,minmax(0,1fr))] gap-1 text-center font-mono text-[10px] text-slate-500">
                        <div />
                        {Array.from({ length: 24 }, (_, h) => (
                          <div key={h}>{String(h).padStart(2, '0')}</div>
                        ))}
                      </div>
                      {DAYS.map((day, dIdx) => (
                        <div
                          key={day}
                          className="grid grid-cols-[44px_repeat(24,minmax(0,1fr))] gap-1 items-center"
                        >
                          <span className="text-[11px] font-medium text-slate-400">{day}</span>
                          {Array.from({ length: 24 }, (_, h) => {
                            const idx = dIdx * 24 + h;
                            const active = draft.schedule?.[idx]?.checked !== false;
                            return (
                              <button
                                key={h}
                                type="button"
                                title={`${day} ${String(h).padStart(2, '0')}:00`}
                                onClick={() => {
                                  const base =
                                    draft.schedule && draft.schedule.length === 168
                                      ? [...draft.schedule]
                                      : Array.from({ length: 168 }, (_, i) => ({
                                          _id: String(i),
                                          checked: true,
                                        }));
                                  base[idx] = { ...base[idx], _id: String(idx), checked: !active };
                                  updateField('schedule', base);
                                }}
                                className={`h-5 rounded transition-colors cursor-pointer ${
                                  active
                                    ? 'bg-cyan-500/60 hover:bg-cyan-400/80 border border-cyan-400/40'
                                    : 'bg-slate-800/70 hover:bg-slate-700 border border-slate-700/50'
                                }`}
                              />
                            );
                          })}
                        </div>
                      ))}
                    </div>
                  </div>
                </div>
              )}

              {subTab === 'danger' && (
                <div className="space-y-3">
                  <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-amber-500/30 bg-amber-500/5 p-3.5">
                    <div>
                      <div className="text-xs font-semibold text-amber-200">
                        Remove All Indexed Files from DB
                      </div>
                      <p className="text-[11px] text-slate-400 mt-0.5">
                        Clears this library&apos;s records in Tdarr without touching disk files.
                      </p>
                    </div>
                    <Button
                      size="xs"
                      variant="danger"
                      onClick={async () => {
                        if (!confirm(`Clear all DB file records for "${draft.name}"?`)) return;
                        try {
                          await tdarrApi.removeLibraryFiles(draft._id);
                          qc.invalidateQueries({ queryKey: ['statistics'] });
                          notify('warn', 'Library DB records cleared');
                        } catch (e) {
                          notify('error', 'Failed to clear library files', String(e));
                        }
                      }}
                    >
                      Clear Library DB
                    </Button>
                  </div>

                  <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border border-rose-500/30 bg-rose-500/5 p-3.5">
                    <div>
                      <div className="text-xs font-semibold text-rose-200">Delete Library</div>
                      <p className="text-[11px] text-slate-400 mt-0.5">
                        Permanently removes this library configuration from Tdarr.
                      </p>
                    </div>
                    <Button
                      size="xs"
                      variant="danger"
                      onClick={async () => {
                        if (!confirm(`Delete library "${draft.name}"?`)) return;
                        try {
                          await tdarrApi.crudRemoveOne('LibrarySettingsJSONDB', draft._id);
                          setSelectedId('');
                          qc.invalidateQueries({ queryKey: ['libraries'] });
                          notify('warn', 'Library deleted');
                        } catch (e) {
                          notify('error', 'Failed to delete library', String(e));
                        }
                      }}
                    >
                      <Trash2 className="h-3.5 w-3.5" /> Delete Library
                    </Button>
                  </div>
                </div>
              )}
            </div>
          </Panel>
        )}
      </div>

      <DirectoryPickerModal
        open={!!pickerField}
        initialPath={
          pickerField === 'folder'
            ? draft?.folder || '/'
            : pickerField === 'cache'
              ? draft?.cache || '/'
              : draft?.output || '/'
        }
        onClose={() => setPickerField(null)}
        onSelect={(p) => {
          if (pickerField) updateField(pickerField, p);
        }}
      />
    </div>
  );
}
