import { useMemo, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import {
  Check,
  CheckCircle2,
  Code2,
  Copy,
  Download,
  Eye,
  FlaskConical,
  PackageCheck,
  Pencil,
  Plus,
  Puzzle,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
  Upload,
  XCircle,
} from 'lucide-react';
import { PluginBuilder } from '../components/PluginBuilder';
import { PluginRepository } from '../components/PluginRepository';
import { PluginStack } from '../components/PluginStack';
import { helmApi } from '../api/helm';
import type {
  PluginRecord,
  PluginRuntime,
  PluginTestResult,
  RegistryPluginStatus,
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
import { useToast } from '../components/Toast';
import { formatRelativeTime } from '../lib/format';

const PLUGIN_TEMPLATES: {
  id: string;
  label: string;
  slug: string;
  name: string;
  description: string;
  runtime: PluginRuntime;
  script: string;
}[] = [
  {
    id: 'python-size-gate',
    label: 'Python: Size & Codec Gate',
    slug: 'size-codec-gate',
    name: 'Size & Codec Gate (Python)',
    description: 'Routes large non-HEVC files to pass and smaller/already-HEVC files to alt.',
    runtime: 'python3',
    script: `import json, sys

payload = json.load(sys.stdin)
f = payload["file"]
cfg = payload.get("config") or {}
min_mb = float(cfg.get("minMb", 500))
size_mb = f.get("sizeBytes", 0) / (1024 * 1024)
codec = (f.get("videoCodec") or "").lower()

if codec in ("hevc", "h265", "av1"):
    out = {"branch": "alt", "message": f"Already modern codec ({codec})"}
elif size_mb >= min_mb:
    out = {
        "branch": "pass",
        "message": f"{size_mb:.1f} MB >= {min_mb:.0f} MB ({codec})",
        "variables": {"sizeMb": round(size_mb, 1)},
    }
else:
    out = {"branch": "alt", "message": f"Below threshold ({size_mb:.1f} MB < {min_mb:.0f} MB)"}

print(json.dumps(out))
`,
  },
  {
    id: 'bash-filename-router',
    label: 'Bash: Filename Tag Router',
    slug: 'filename-tag-router',
    name: 'Filename Tag Router (Bash)',
    description: 'Branches on a substring match (e.g. REMUX or 2160p) in the file name.',
    runtime: 'bash',
    script: `#!/usr/bin/env bash
set -euo pipefail
payload="$(cat)"
if echo "$payload" | grep -qiE 'REMUX|2160p'; then
  echo '{"branch":"pass","message":"Matched high-bitrate/4K tag"}'
else
  echo '{"branch":"alt","message":"Standard release tag"}'
fi
`,
  },
  {
    id: 'node-audio-audit',
    label: 'Node.js: Audio Codec Inspector',
    slug: 'audio-codec-audit',
    name: 'Audio Codec Inspector (Node.js)',
    description: 'Passes files containing lossless DTS/TrueHD tracks for audio transcoding.',
    runtime: 'node',
    script: `import fs from 'node:fs';

const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const audio = (input.file.audioCodecs || []).map((c) => String(c).toLowerCase());
const hasLossless = audio.some((c) => ['dts', 'truehd', 'pcm', 'flac'].some((t) => c.includes(t)));

console.log(JSON.stringify({
  branch: hasLossless ? 'pass' : 'alt',
  message: hasLossless ? \`Lossless audio detected: \${audio.join(', ')}\` : \`Standard audio: \${audio.join(', ') || 'none'}\`,
  variables: { hasLossless },
}));
`,
  },
  {
    id: 'classic-codec-filter',
    label: 'Classic codec filter',
    slug: 'classic-codec-filter',
    name: 'Classic codec filter',
    description: 'Pass files with the selected video codec.',
    runtime: 'classic',
    script: `exports.details = () => ({
  Operation: 'Filter',
  Inputs: [{ name: 'codec', defaultValue: 'h264' }],
});
exports.plugin = (file, library, inputs) => ({
  processFile: file.video_codec_name === inputs.codec,
  infoLog: 'Detected ' + file.video_codec_name,
});`,
  },
  {
    id: 'flow-js-router',
    label: 'Flow JS router',
    slug: 'flow-js-router',
    name: 'Flow JavaScript router',
    description: 'Route files by codec and keep the selected codec in Flow variables.',
    runtime: 'flowjs',
    script: `exports.details = () => ({
  inputs: [{ name: 'codec', type: 'string', defaultValue: 'h264' }],
  outputs: [{ number: 1 }, { number: 2 }],
});
exports.plugin = async ({ inputFileObj, inputs, variables, jobLog }) => {
  jobLog('Checking codec ' + inputs.codec);
  return {
    outputNumber: inputFileObj.video_codec_name === inputs.codec ? 1 : 2,
    outputFileObj: inputFileObj,
    variables: { ...variables, codec: inputs.codec },
  };
};`,
  },
];

export function PluginsPage() {
  const qc = useQueryClient();
  const { notify } = useToast();

  const { data: authStatus } = useQuery({
    queryKey: ['auth-status'],
    queryFn: helmApi.authStatus,
  });
  const isAdmin =
    !authStatus?.authEnabled || authStatus?.user?.role === 'admin' || !authStatus?.user;

  const { data: plugins = [] } = useQuery({
    queryKey: ['plugins'],
    queryFn: helmApi.listPlugins,
  });

  const { data: registry = [] } = useQuery({
    queryKey: ['plugin-registry'],
    queryFn: helmApi.listPluginRegistry,
  });

  const { data: filesPage } = useQuery({
    queryKey: ['files-plugin-picker'],
    queryFn: () => helmApi.listFiles({ limit: 50, offset: 0 }),
  });

  const [activeTab, setActiveTab] = useState<'installed' | 'registry'>('installed');
  const [registrySearch, setRegistrySearch] = useState('');
  const [registryCategory, setRegistryCategory] = useState('all');
  const [installingSlug, setInstallingSlug] = useState<string | null>(null);
  const [inspectEntry, setInspectEntry] = useState<RegistryPluginStatus | null>(null);
  const [copiedInspect, setCopiedInspect] = useState(false);

  const [importOpen, setImportOpen] = useState(false);
  const [importText, setImportText] = useState('');
  const [importError, setImportError] = useState<string | null>(null);
  const [importingPlugin, setImportingPlugin] = useState(false);

  const [editorOpen, setEditorOpen] = useState(false);
  const [editing, setEditing] = useState<PluginRecord | null>(null);
  const [slug, setSlug] = useState('');
  const [name, setName] = useState('');
  const [description, setDescription] = useState('');
  const [runtime, setRuntime] = useState<PluginRuntime>('python3');
  const [scriptContent, setScriptContent] = useState(PLUGIN_TEMPLATES[0].script);
  const [entrypoint, setEntrypoint] = useState('');
  const [timeoutSecs, setTimeoutSecs] = useState(60);
  const [saving, setSaving] = useState(false);

  const [testingPlugin, setTestingPlugin] = useState<PluginRecord | null>(null);
  const [testFileId, setTestFileId] = useState('');
  const [testConfigJson, setTestConfigJson] = useState('{"minMb": 500}');
  const [testRunning, setTestRunning] = useState(false);
  const [testResult, setTestResult] = useState<PluginTestResult | null>(null);

  const openCreate = (tplIdx?: number) => {
    const tpl = tplIdx !== undefined ? PLUGIN_TEMPLATES[tplIdx] : PLUGIN_TEMPLATES[0];
    setEditing(null);
    setSlug(tpl.slug);
    setName(tpl.name);
    setDescription(tpl.description);
    setRuntime(tpl.runtime);
    setScriptContent(tpl.script);
    setEntrypoint('');
    setTimeoutSecs(60);
    setEditorOpen(true);
  };

  const openEdit = (p: PluginRecord) => {
    setEditing(p);
    setSlug(p.slug);
    setName(p.name);
    setDescription(p.description);
    setRuntime(p.runtime);
    setScriptContent(p.scriptContent);
    setEntrypoint(p.entrypoint ?? '');
    setTimeoutSecs(p.timeoutSecs);
    setEditorOpen(true);
  };

  const handleSave = async () => {
    if (!name.trim() || (!editing && !slug.trim())) {
      notify('error', 'Name and slug are required');
      return;
    }
    setSaving(true);
    try {
      if (editing) {
        await helmApi.updatePlugin(editing.id, {
          name: name.trim(),
          description: description.trim(),
          runtime,
          scriptContent,
          entrypoint: runtime === 'executable' ? entrypoint.trim() || null : null,
          timeoutSecs,
        });
        notify('success', 'Plugin updated', name.trim());
      } else {
        await helmApi.createPlugin({
          slug: slug.trim().toLowerCase(),
          name: name.trim(),
          description: description.trim(),
          runtime,
          scriptContent,
          entrypoint: runtime === 'executable' ? entrypoint.trim() || null : null,
          timeoutSecs,
          enabled: true,
        });
        notify('success', 'Plugin installed', slug.trim().toLowerCase());
      }
      setEditorOpen(false);
      qc.invalidateQueries({ queryKey: ['plugins'] });
      qc.invalidateQueries({ queryKey: ['plugin-registry'] });
    } catch (e) {
      notify('error', 'Save failed', e instanceof Error ? e.message : undefined);
    } finally {
      setSaving(false);
    }
  };

  const handleInstallFromRegistry = async (entry: RegistryPluginStatus, overwrite = false) => {
    if (
      overwrite &&
      !window.confirm(
        `Overwrite installed plugin "${entry.slug}" with the registry v${entry.version} script? Any local script edits will be replaced.`,
      )
    ) {
      return;
    }
    setInstallingSlug(entry.slug);
    try {
      const res = await helmApi.installRegistryPlugin(entry.slug, { overwrite, expectedDigest: entry.digest });
      notify(
        'success',
        res.action === 'updated' ? 'Plugin updated from registry' : 'Plugin installed from registry',
        `${res.plugin.name} (${res.plugin.slug})`,
      );
      qc.invalidateQueries({ queryKey: ['plugins'] });
      qc.invalidateQueries({ queryKey: ['plugin-registry'] });
      if (inspectEntry?.slug === entry.slug) {
        setInspectEntry(null);
      }
    } catch (e) {
      notify('error', 'Registry install failed', e instanceof Error ? e.message : undefined);
    } finally {
      setInstallingSlug(null);
    }
  };

  const handleExportPlugin = (p: PluginRecord) => {
    const bundle = {
      schemaVersion: 1,
      kind: 'helm.plugin',
      exportedAt: new Date().toISOString(),
      plugin: {
        slug: p.slug,
        name: p.name,
        description: p.description,
        runtime: p.runtime,
        scriptContent: p.scriptContent,
        entrypoint: p.entrypoint,
        timeoutSecs: p.timeoutSecs,
      },
    };
    const blob = new Blob([JSON.stringify(bundle, null, 2)], { type: 'application/json' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = `${p.slug}.helm-plugin.json`;
    a.click();
    URL.revokeObjectURL(url);
    notify('success', 'Plugin exported', `${p.slug}.helm-plugin.json`);
  };

  const handleImportPluginSubmit = async () => {
    setImportError(null);
    let parsed: unknown;
    try {
      parsed = JSON.parse(importText);
    } catch (e) {
      setImportError(`Invalid JSON: ${e instanceof Error ? e.message : 'parse error'}`);
      return;
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) {
      setImportError('Expected a JSON object containing a Helm plugin bundle.');
      return;
    }
    const obj = parsed as Record<string, unknown>;
    let rawPlugin: Record<string, unknown>;
    if (obj.kind === 'helm.plugin' || obj.plugin) {
      if (obj.schemaVersion !== undefined && obj.schemaVersion !== 1) {
        setImportError(`Unsupported plugin bundle schemaVersion '${String(obj.schemaVersion)}' (expected 1).`);
        return;
      }
      if (!obj.plugin || typeof obj.plugin !== 'object' || Array.isArray(obj.plugin)) {
        setImportError('Plugin bundle is missing the "plugin" object.');
        return;
      }
      rawPlugin = obj.plugin as Record<string, unknown>;
    } else {
      rawPlugin = obj;
    }

    const pSlug = String(rawPlugin.slug ?? '').trim().toLowerCase();
    const pName = String(rawPlugin.name ?? '').trim();
    const pRuntime = String(rawPlugin.runtime ?? 'python3').trim().toLowerCase() as PluginRuntime;
    const pScript = String(rawPlugin.scriptContent ?? rawPlugin.script ?? '');
    const pDesc = String(rawPlugin.description ?? '').trim();
    const pEntrypoint =
      rawPlugin.entrypoint !== undefined && rawPlugin.entrypoint !== null
        ? String(rawPlugin.entrypoint).trim() || null
        : null;
    const pTimeout = Number(rawPlugin.timeoutSecs ?? 60);

    if (!pSlug || !pName) {
      setImportError('Plugin JSON must include non-empty "slug" and "name" fields.');
      return;
    }
    if (!['python3', 'bash', 'node', 'classic', 'flowjs', 'executable'].includes(pRuntime)) {
      setImportError(`Unsupported runtime "${pRuntime}" (expected python3, bash, node, classic, flowjs, or executable).`);
      return;
    }

    setImportingPlugin(true);
    try {
      const created = await helmApi.createPlugin({
        slug: pSlug,
        name: pName,
        description: pDesc,
        runtime: pRuntime,
        scriptContent: pScript,
        entrypoint: pRuntime === 'executable' ? pEntrypoint : null,
        timeoutSecs: Number.isFinite(pTimeout) ? Math.max(1, Math.min(600, Math.trunc(pTimeout))) : 60,
        enabled: true,
      });
      notify('success', 'Plugin imported', `${created.name} (${created.slug})`);
      setImportOpen(false);
      setImportText('');
      setActiveTab('installed');
      qc.invalidateQueries({ queryKey: ['plugins'] });
      qc.invalidateQueries({ queryKey: ['plugin-registry'] });
    } catch (e) {
      setImportError(e instanceof Error ? e.message : 'Failed to import plugin');
    } finally {
      setImportingPlugin(false);
    }
  };

  const registryCategories = useMemo(() => {
    const cats = Array.from(new Set(registry.map((r) => r.category))).sort();
    return ['all', ...cats];
  }, [registry]);

  const filteredRegistry = useMemo(() => {
    const q = registrySearch.trim().toLowerCase();
    return registry.filter((r) => {
      if (registryCategory !== 'all' && r.category !== registryCategory) return false;
      if (!q) return true;
      return (
        r.name.toLowerCase().includes(q) ||
        r.slug.toLowerCase().includes(q) ||
        r.description.toLowerCase().includes(q) ||
        r.tags.some((t) => t.toLowerCase().includes(q)) ||
        r.runtime.toLowerCase().includes(q)
      );
    });
  }, [registry, registrySearch, registryCategory]);

  const handleToggle = async (p: PluginRecord) => {
    try {
      await helmApi.updatePlugin(p.id, { enabled: !p.enabled });
      qc.invalidateQueries({ queryKey: ['plugins'] });
      qc.invalidateQueries({ queryKey: ['plugin-registry'] });
    } catch (e) {
      notify('error', 'Update failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleDelete = async (p: PluginRecord) => {
    if (!window.confirm(`Delete plugin "${p.name}" (${p.slug})?`)) return;
    try {
      await helmApi.deletePlugin(p.id);
      notify('info', 'Plugin deleted', p.slug);
      qc.invalidateQueries({ queryKey: ['plugins'] });
      qc.invalidateQueries({ queryKey: ['plugin-registry'] });
    } catch (e) {
      notify('error', 'Delete failed', e instanceof Error ? e.message : undefined);
    }
  };

  const handleRunTest = async () => {
    if (!testingPlugin) return;
    let parsedCfg: Record<string, unknown> = {};
    if (testConfigJson.trim()) {
      try {
        const val = JSON.parse(testConfigJson);
        if (typeof val !== 'object' || val === null || Array.isArray(val)) {
          notify('error', 'Test config must be a JSON object');
          return;
        }
        parsedCfg = val as Record<string, unknown>;
      } catch (e) {
        notify('error', 'Invalid config JSON', e instanceof Error ? e.message : undefined);
        return;
      }
    }
    setTestRunning(true);
    setTestResult(null);
    try {
      const res = await helmApi.testPlugin(testingPlugin.id, {
        fileId: testFileId || null,
        config: parsedCfg,
      });
      setTestResult(res);
      qc.invalidateQueries({ queryKey: ['plugins'] });
    } catch (e) {
      notify('error', 'Plugin test failed', e instanceof Error ? e.message : undefined);
    } finally {
      setTestRunning(false);
    }
  };

  return (
    <div className="space-y-5">
      {/* Header & Protocol Overview */}
      <Panel>
        <PanelHeader
          title="External Plugin Manager"
          subtitle="Process-isolated JSON-over-stdin/stdout plugins callable from any Flow Studio DAG via the 'Run External Plugin' block"
          icon={<Puzzle className="h-4 w-4 text-fuchsia-400" />}
          action={
            isAdmin ? (
              <div className="flex flex-wrap items-center gap-1.5">
                <PluginBuilder review={(script, summary) => {
                  openCreate(0);
                  setRuntime('classic');
                  setSlug('');
                  setName('');
                  setDescription(summary);
                  setScriptContent(script);
                  setTimeoutSecs(600);
                }} />
                <PluginStack plugins={plugins} />
                <Button
                  variant="secondary"
                  size="xs"
                  onClick={() => {
                    setImportError(null);
                    setImportText('');
                    setImportOpen(true);
                  }}
                >
                  <Upload className="h-3.5 w-3.5" /> Import JSON
                </Button>
                <Button variant="primary" size="xs" onClick={() => openCreate(0)}>
                  <Plus className="h-3.5 w-3.5" /> New Plugin
                </Button>
              </div>
            ) : (
              <Badge variant="neutral">Read-only (admin required)</Badge>
            )
          }
        />
        <div className="p-4 flex flex-wrap items-center justify-between gap-3 text-xs">
          <div className="flex items-center gap-1.5">
            <button
              type="button"
              onClick={() => setActiveTab('installed')}
              className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition-colors cursor-pointer ${
                activeTab === 'installed'
                  ? 'border-fuchsia-500/50 bg-fuchsia-500/15 text-fuchsia-200'
                  : 'border-slate-800 bg-inset text-slate-400 hover:text-slate-200'
              }`}
            >
              <Puzzle className="h-3.5 w-3.5" />
              Installed Plugins ({plugins.length})
            </button>
            <button
              type="button"
              onClick={() => setActiveTab('registry')}
              className={`inline-flex items-center gap-1.5 rounded-lg border px-3 py-1.5 text-xs font-medium transition-colors cursor-pointer ${
                activeTab === 'registry'
                  ? 'border-cyan-500/50 bg-cyan-500/15 text-cyan-200'
                  : 'border-slate-800 bg-inset text-slate-400 hover:text-slate-200'
              }`}
            >
              <Sparkles className="h-3.5 w-3.5" />
              Registry ({registry.length})
            </button>
          </div>
          <div className="font-mono text-[11px] text-slate-400">
            Protocol v1 · stdin JSON → stdout{' '}
            <span className="text-cyan-300">
              {'{"branch":"pass"|"alt"|"fail","message":"..."}'}
            </span>
          </div>
        </div>
      </Panel>

      {/* Plugin Registry */}
      {activeTab === 'registry' && (
        <Panel>
          <PanelHeader
            title={`Plugin Registry (${filteredRegistry.length})`}
            subtitle="Review built-in and community code before installing it on the server."
            icon={<Sparkles className="h-4 w-4 text-cyan-400" />}
          />
          <div className="p-4 space-y-4">
            {isAdmin && <PluginRepository />}
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="relative w-full sm:w-80">
                <Search className="h-3.5 w-3.5 text-slate-500 absolute left-2.5 top-2.5" />
                <Input
                  className="!pl-8"
                  placeholder="Search registry by name, slug, tag, or runtime…"
                  value={registrySearch}
                  onChange={(e) => setRegistrySearch(e.target.value)}
                />
              </div>
              <div className="flex flex-wrap items-center gap-1.5">
                {registryCategories.map((cat) => (
                  <button
                    key={cat}
                    type="button"
                    onClick={() => setRegistryCategory(cat)}
                    className={`rounded-lg border px-2.5 py-1 text-[11px] font-medium capitalize transition-colors cursor-pointer ${
                      registryCategory === cat
                        ? 'border-cyan-500/40 bg-cyan-500/15 text-cyan-200'
                        : 'border-slate-800 bg-inset text-slate-400 hover:text-slate-200'
                    }`}
                  >
                    {cat}
                  </button>
                ))}
              </div>
            </div>

            {filteredRegistry.length === 0 ? (
              <EmptyState
                icon={<Sparkles className="h-7 w-7 text-slate-500" />}
                title="No matching curated plugins"
                description="Try clearing your search query or switching to the All category."
              />
            ) : (
              <div className="grid grid-cols-1 lg:grid-cols-2 gap-3">
                {filteredRegistry.map((entry) => {
                  const busy = installingSlug === entry.slug;
                  return (
                    <div
                      key={entry.slug}
                      className="rounded-xl border border-slate-800 bg-inset p-4 flex flex-col justify-between gap-3"
                    >
                      <div className="space-y-2">
                        <div className="flex items-start justify-between gap-2">
                          <div className="min-w-0">
                            <div className="flex items-center gap-1.5 flex-wrap">
                              <span className="text-sm font-semibold text-slate-100">
                                {entry.name}
                              </span>
                              <Badge variant="violet">{entry.runtime}</Badge>
                              <Badge variant="cyan" className="capitalize">
                                {entry.category}
                              </Badge>
                              <Badge variant="neutral" className="font-mono">
                                v{entry.version}
                              </Badge>
                            </div>
                            <div className="text-[11px] font-mono text-slate-500 mt-0.5">
                              slug: {entry.slug} · {entry.author} · timeout {entry.timeoutSecs}s
                            </div>
                          </div>
                          {entry.installed && (
                            <Badge variant={entry.matchesRegistryScript ? 'emerald' : 'amber'}>
                              <PackageCheck className="h-3 w-3" />
                              {entry.matchesRegistryScript ? 'Installed' : 'Modified'}
                            </Badge>
                          )}
                        </div>

                        <p className="text-xs text-slate-400 leading-relaxed">
                          {entry.description}
                        </p>

                        <div className="flex flex-wrap gap-1">
                          {entry.tags.map((tag) => (
                            <span
                              key={tag}
                              className="rounded bg-slate-900 border border-slate-800 px-1.5 py-0.5 text-[10px] font-mono text-slate-400"
                            >
                              #{tag}
                            </span>
                          ))}
                        </div>

                        <div className="rounded-lg border border-slate-800/80 bg-code px-2.5 py-1.5 text-[10.5px] font-mono text-slate-400 overflow-x-auto">
                          <span className="text-slate-500">config: </span>
                          <span className="text-cyan-300/90">
                            {JSON.stringify(entry.sampleConfig)}
                          </span>
                        </div>
                      </div>

                      <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-slate-800/80 pt-2.5">
                        <Button variant="ghost" size="xs" onClick={async () => {
                          try { await navigator.clipboard.writeText(entry.slug); notify('success', 'Plugin ID copied'); }
                          catch { notify('info', 'Plugin ID', entry.slug); }
                        }}>Copy ID</Button>
                        {isAdmin && <Button variant="ghost" size="xs" onClick={() => {
                          openCreate(0);
                          setName(entry.name + ' (local)');
                          setSlug((entry.slug.slice(0, 42) + '-local'));
                          setRuntime(entry.runtime);
                          setScriptContent(entry.script);
                          setTimeoutSecs(entry.timeoutSecs);
                          setDescription(entry.description);
                        }}>Local copy</Button>}
                        <Button
                          variant="secondary"
                          size="xs"
                          onClick={() => {
                            setInspectEntry(entry);
                            setCopiedInspect(false);
                          }}
                        >
                          <Eye className="h-3.5 w-3.5" /> Inspect Script
                        </Button>
                        {isAdmin &&
                          (!entry.installed ? (
                            <Button
                              variant="primary"
                              size="xs"
                              disabled={busy}
                              onClick={() => handleInstallFromRegistry(entry, false)}
                            >
                              <Download className="h-3.5 w-3.5" />
                              {busy ? 'Installing…' : 'Install'}
                            </Button>
                          ) : !entry.matchesRegistryScript ? (
                            <Button
                              variant="secondary"
                              size="xs"
                              disabled={busy}
                              onClick={() => handleInstallFromRegistry(entry, true)}
                            >
                              <RefreshCw className="h-3.5 w-3.5" />
                              {busy ? 'Updating…' : 'Reset to Registry'}
                            </Button>
                          ) : (
                            <Badge variant="emerald">Up to date</Badge>
                          ))}
                      </div>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        </Panel>
      )}

      {/* Installed Plugins */}
      {activeTab === 'installed' && (
      <Panel>
        <PanelHeader
          title={`Installed Plugins (${plugins.length})`}
          subtitle="Scripts execute on the Helm server host with strict timeout, cancellation, and cache-directory containment"
          action={
            isAdmin ? (
              <div className="flex items-center gap-1.5 flex-wrap">
                {PLUGIN_TEMPLATES.map((tpl, idx) => (
                  <Button
                    key={tpl.id}
                    variant="ghost"
                    size="xs"
                    onClick={() => openCreate(idx)}
                  >
                    <Code2 className="h-3 w-3 text-fuchsia-300" /> {tpl.label}
                  </Button>
                ))}
              </div>
            ) : undefined
          }
        />
        <div className="p-4">
          {plugins.length === 0 ? (
            <EmptyState
              icon={<Puzzle className="h-7 w-7 text-slate-500" />}
              title="No external plugins installed"
              description="Review and install a trusted plugin from the registry, import a .helm-plugin.json file, or write a custom Python/Bash/Node script."
              action={
                <div className="flex items-center gap-2">
                  <Button variant="primary" size="sm" onClick={() => setActiveTab('registry')}>
                    <Sparkles className="h-3.5 w-3.5" /> Browse Registry ({registry.length})
                  </Button>
                  {isAdmin && (
                    <Button variant="secondary" size="sm" onClick={() => openCreate(0)}>
                      <Plus className="h-3.5 w-3.5" /> Write Custom Plugin
                    </Button>
                  )}
                </div>
              }
            />
          ) : (
            <div className="grid grid-cols-1 lg:grid-cols-2 gap-3">
              {plugins.map((p) => (
                <div
                  key={p.id}
                  className="rounded-xl border border-slate-800 bg-inset p-4 flex flex-col justify-between gap-3"
                >
                  <div className="space-y-1.5">
                    <div className="flex items-start justify-between gap-2">
                      <div className="min-w-0">
                        <div className="flex items-center gap-2 flex-wrap">
                          <span className="text-sm font-semibold text-slate-100 truncate">
                            {p.name}
                          </span>
                          <Badge variant="violet">{p.runtime}</Badge>
                          <Badge variant="neutral" className="font-mono">
                            {p.slug}
                          </Badge>
                        </div>
                        {p.description && (
                          <p className="text-xs text-slate-400 mt-1">{p.description}</p>
                        )}
                      </div>
                      {isAdmin ? (
                        <Switch checked={p.enabled} onChange={() => handleToggle(p)} />
                      ) : (
                        <Badge variant={p.enabled ? 'emerald' : 'neutral'}>
                          {p.enabled ? 'Enabled' : 'Disabled'}
                        </Badge>
                      )}
                    </div>

                    <div className="flex flex-wrap items-center gap-2 pt-1 text-[11px] text-slate-400 font-mono">
                      <span>timeout: {p.timeoutSecs}s</span>
                      {p.lastStatus && (
                        <Badge variant={p.lastStatus === 'ok' ? 'emerald' : 'rose'}>
                          {p.lastStatus === 'ok' ? (
                            <CheckCircle2 className="h-3 w-3" />
                          ) : (
                            <XCircle className="h-3 w-3" />
                          )}
                          {p.lastStatus}
                        </Badge>
                      )}
                      {p.lastRunAt && <span>ran {formatRelativeTime(p.lastRunAt)}</span>}
                    </div>
                    {p.lastMessage && (
                      <div className="text-[11px] text-slate-400 truncate font-mono">
                        {p.lastMessage}
                      </div>
                    )}
                  </div>

                  <div className="flex items-center justify-end gap-1.5 border-t border-slate-800/80 pt-2.5">
                    <Button
                      variant="secondary"
                      size="xs"
                      onClick={() => handleExportPlugin(p)}
                      title="Export plugin bundle JSON"
                    >
                      <Download className="h-3.5 w-3.5" /> Export
                    </Button>
                    {isAdmin && (
                      <>
                        <Button
                          variant="emerald"
                          size="xs"
                          onClick={() => {
                            setTestingPlugin(p);
                            setTestResult(null);
                          }}
                        >
                          <FlaskConical className="h-3.5 w-3.5" /> Test
                        </Button>
                        <Button variant="secondary" size="xs" onClick={() => openEdit(p)}>
                          <Pencil className="h-3.5 w-3.5" /> Edit
                        </Button>
                        <Button variant="danger" size="xs" onClick={() => handleDelete(p)}>
                          <Trash2 className="h-3.5 w-3.5" />
                        </Button>
                      </>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </div>
      </Panel>
      )}

      {/* Create / Edit Modal */}
      <Modal
        open={editorOpen}
        onClose={() => setEditorOpen(false)}
        title={editing ? `Edit Plugin: ${editing.slug}` : 'Create External Plugin'}
        maxWidth="max-w-3xl"
      >
        <div className="space-y-3.5 text-xs">
          <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Name</label>
              <Input value={name} onChange={(e) => setName(e.target.value)} placeholder="Size Gate" />
            </div>
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Slug (referenced in Flow blocks)
              </label>
              <Input
                value={slug}
                disabled={Boolean(editing)}
                onChange={(e) => setSlug(e.target.value)}
                placeholder="size-gate"
                className="font-mono"
              />
            </div>
            <div className="grid grid-cols-2 gap-2">
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Runtime</label>
                <Select
                  value={runtime}
                  onChange={(e) => setRuntime(e.target.value as PluginRuntime)}
                >
                  <option value="python3">python3</option>
                  <option value="bash">bash</option>
                  <option value="node">node</option>
                  <option value="classic">Classic (Node CommonJS)</option>
                  <option value="flowjs">Flow JavaScript (Node CommonJS)</option>
                  <option value="executable">executable</option>
                </Select>
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Timeout (s)</label>
                <Input
                  type="number"
                  min={1}
                  max={600}
                  value={timeoutSecs}
                  onChange={(e) =>
                    setTimeoutSecs(Math.max(1, Math.min(600, Number(e.target.value) || 60)))
                  }
                />
              </div>
            </div>
          </div>

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Description</label>
            <Input
              value={description}
              onChange={(e) => setDescription(e.target.value)}
              placeholder="What does this plugin inspect or do?"
            />
          </div>

          {runtime === 'executable' ? (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Entrypoint Filename (inside {'<dataDir>/plugins/<slug>/'})
              </label>
              <Input
                value={entrypoint}
                onChange={(e) => setEntrypoint(e.target.value)}
                placeholder="my-plugin-bin"
                className="font-mono"
              />
            </div>
          ) : (
            <div>
              <div className="flex items-center justify-between mb-1">
                <label className="text-[11px] text-slate-400">
                  {runtime === 'classic' || runtime === 'flowjs' ? 'Trusted CommonJS source · runs with server permissions' :
                    'Script Source (reads JSON on stdin, writes JSON to stdout)'}
                </label>
                <span className="text-[10px] font-mono text-slate-500">
                  {runtime === 'flowjs' ? 'Return outputNumber (1–8), outputFileObj and variables.' :
                    runtime === 'classic' ? 'Export details() and plugin(). Return a boolean processFile.' :
                    'output: {"branch":"pass"|"alt"|"fail","message":"...","variables":{}}'}
                </span>
              </div>
              {runtime === 'classic' && (
                <p className="mb-2 text-xs text-slate-400">
                  Declare Filter, Transcode or Remux in details().Operation. Set one encoder mode
                  and provide a preset for processing. Helm manages input and output paths and
                  rejects unsupported encoder arguments and requeue requests.
                </p>
              )}
              <Textarea
                rows={14}
                value={scriptContent}
                onChange={(e) => setScriptContent(e.target.value)}
                className="font-mono text-[11.5px] leading-relaxed"
              />
            </div>
          )}

          <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
            <Button variant="ghost" onClick={() => setEditorOpen(false)}>
              Cancel
            </Button>
            <Button variant="primary" disabled={saving} onClick={handleSave}>
              {saving ? 'Saving…' : editing ? 'Save Changes' : 'Install Plugin'}
            </Button>
          </div>
        </div>
      </Modal>

      {/* Interactive Plugin Test Runner Modal */}
      <Modal
        open={Boolean(testingPlugin)}
        onClose={() => setTestingPlugin(null)}
        title={`Test Plugin: ${testingPlugin?.name ?? ''}`}
        maxWidth="max-w-2xl"
      >
        <div className="space-y-3.5 text-xs">
          <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">Sample Media File</label>
              <Select value={testFileId} onChange={(e) => setTestFileId(e.target.value)}>
                <option value="">Synthetic 1080p H.264 Sample (2.5 GB)</option>
                {(filesPage?.items ?? []).map((f) => (
                  <option key={f.id} value={f.id}>
                    {f.fileName} ({f.videoCodec ?? '?'})
                  </option>
                ))}
              </Select>
            </div>
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Plugin Config JSON
              </label>
              <Input
                value={testConfigJson}
                onChange={(e) => setTestConfigJson(e.target.value)}
                className="font-mono"
              />
            </div>
          </div>

          <div className="flex justify-end">
            <Button variant="primary" disabled={testRunning} onClick={handleRunTest}>
              <FlaskConical className="h-3.5 w-3.5" />
              {testRunning ? 'Running…' : 'Run Live Test'}
            </Button>
          </div>

          {testResult && (
            <div className="rounded-xl border border-slate-800 bg-field p-3.5 space-y-2.5 font-mono text-[11px]">
              <div className="flex items-center justify-between flex-wrap gap-2">
                <div className="flex items-center gap-2">
                  <Badge variant={testResult.ok ? 'emerald' : 'rose'}>
                    {testResult.ok ? 'OK' : 'FAILED'}
                  </Badge>
                  <Badge variant="cyan">branch: {testResult.branch}</Badge>
                  <span className="text-slate-400">exit: {testResult.exitCode ?? '—'}</span>
                </div>
                <span className="text-slate-400">{testResult.durationMs} ms</span>
              </div>

              <div className="text-slate-200">{testResult.message}</div>

              {Object.keys(testResult.variables ?? {}).length > 0 && (
                <div>
                  <div className="text-slate-500 mb-0.5">variables:</div>
                  <pre className="rounded bg-slate-950 p-2 text-cyan-300 overflow-x-auto">
                    {JSON.stringify(testResult.variables, null, 2)}
                  </pre>
                </div>
              )}

              {testResult.stdout && (
                <div>
                  <div className="text-slate-500 mb-0.5">stdout:</div>
                  <pre className="rounded bg-slate-950 p-2 text-slate-300 overflow-x-auto max-h-36">
                    {testResult.stdout}
                  </pre>
                </div>
              )}

              {testResult.stderr && (
                <div>
                  <div className="text-rose-400 mb-0.5">stderr:</div>
                  <pre className="rounded bg-slate-950 p-2 text-rose-300 overflow-x-auto max-h-36">
                    {testResult.stderr}
                  </pre>
                </div>
              )}
            </div>
          )}
        </div>
      </Modal>

      {/* Registry Script Inspector Modal */}
      <Modal
        open={Boolean(inspectEntry)}
        onClose={() => setInspectEntry(null)}
        title={inspectEntry ? `${inspectEntry.name} (${inspectEntry.slug})` : 'Plugin Script'}
        maxWidth="max-w-3xl"
      >
        {inspectEntry && (
          <div className="space-y-3.5 text-xs">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div className="flex items-center gap-1.5 flex-wrap">
                <Badge variant="violet">{inspectEntry.runtime}</Badge>
                <Badge variant="cyan" className="capitalize">
                  {inspectEntry.category}
                </Badge>
                <Badge variant="neutral" className="font-mono">
                  v{inspectEntry.version}
                </Badge>
                <span className="text-slate-400">timeout {inspectEntry.timeoutSecs}s</span>
              </div>
              <Button
                variant="secondary"
                size="xs"
                onClick={async () => {
                  try {
                    await navigator.clipboard.writeText(inspectEntry.script);
                    setCopiedInspect(true);
                    setTimeout(() => setCopiedInspect(false), 1800);
                  } catch {
                    notify('error', 'Clipboard unavailable');
                  }
                }}
              >
                {copiedInspect ? <Check className="h-3.5 w-3.5 text-emerald-400" /> : <Copy className="h-3.5 w-3.5" />}
                {copiedInspect ? 'Copied' : 'Copy Script'}
              </Button>
            </div>

            <p className="text-slate-300">{inspectEntry.description}</p>

            <div>
              <div className="text-[11px] text-slate-400 mb-1">Sample Config JSON (for Flow Studio)</div>
              <pre className="rounded-lg border border-slate-800 bg-code p-2.5 font-mono text-[11px] text-cyan-300 overflow-x-auto">
                {JSON.stringify(inspectEntry.sampleConfig, null, 2)}
              </pre>
            </div>

            <div>
              <div className="text-[11px] text-slate-400 mb-1">Plugin Source Code</div>
              <pre className="rounded-lg border border-slate-800 bg-code p-3 font-mono text-[11px] text-slate-200 overflow-x-auto max-h-80 leading-relaxed">
                {inspectEntry.script}
              </pre>
            </div>

            <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
              <Button variant="ghost" onClick={() => setInspectEntry(null)}>
                Close
              </Button>
              {isAdmin &&
                (!inspectEntry.installed ? (
                  <Button
                    variant="primary"
                    disabled={installingSlug === inspectEntry.slug}
                    onClick={() => handleInstallFromRegistry(inspectEntry, false)}
                  >
                    <Download className="h-3.5 w-3.5" /> Install Plugin
                  </Button>
                ) : !inspectEntry.matchesRegistryScript ? (
                  <Button
                    variant="secondary"
                    disabled={installingSlug === inspectEntry.slug}
                    onClick={() => handleInstallFromRegistry(inspectEntry, true)}
                  >
                    <RefreshCw className="h-3.5 w-3.5" /> Reset to Registry Script
                  </Button>
                ) : null)}
            </div>
          </div>
        )}
      </Modal>

      {/* Import Plugin JSON Modal */}
      <Modal
        open={importOpen}
        onClose={() => setImportOpen(false)}
        title="Import Plugin Bundle (.helm-plugin.json)"
        maxWidth="max-w-2xl"
      >
        <div className="space-y-3.5 text-xs">
          <div className="flex items-center justify-between gap-2">
            <span className="text-slate-400">
              Upload a <span className="font-mono text-slate-200">.helm-plugin.json</span> file or paste JSON below.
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
                    setImportText(await f.text());
                    setImportError(null);
                  }
                  e.target.value = '';
                }}
              />
            </label>
          </div>

          <Textarea
            rows={12}
            value={importText}
            onChange={(e) => {
              setImportText(e.target.value);
              setImportError(null);
            }}
            placeholder='{"schemaVersion":1,"kind":"helm.plugin","plugin":{"slug":"my-plugin","name":"My Plugin","runtime":"python3","scriptContent":"..."}}'
            className="font-mono text-[11px] leading-relaxed"
          />

          {importError && (
            <div className="rounded-lg border border-rose-500/40 bg-rose-500/10 p-2.5 text-rose-200">
              {importError}
            </div>
          )}

          <div className="flex justify-end gap-2 pt-2 border-t border-slate-800">
            <Button variant="ghost" onClick={() => setImportOpen(false)}>
              Cancel
            </Button>
            <Button
              variant="primary"
              disabled={!importText.trim() || importingPlugin}
              onClick={handleImportPluginSubmit}
            >
              <Upload className="h-3.5 w-3.5" />
              {importingPlugin ? 'Importing…' : 'Import & Install Plugin'}
            </Button>
          </div>
        </div>
      </Modal>
    </div>
  );
}
