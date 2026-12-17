import { useRef, useState } from 'react';
import {
  BookOpen,
  ExternalLink,
  Music,
  Plus,
  SlidersHorizontal,
  Terminal,
  Trash2,
  Upload,
} from 'lucide-react';
import type {
  AudioTranscodePolicy,
  BasicCommandMode,
  BasicProcessingFilter,
  CodecFilterMode,
  CodecFilterRule,
  HwAccelPreference,
  MediaEngine,
  TranscodeProfile,
} from '../types/helm';
import { Badge, Button, Input, Select, Switch, Textarea } from './ui';

export const DEFAULT_BASIC_FILTER: BasicProcessingFilter = {
  videoCodecsMode: 'exclude',
  videoCodecs: [],
  videoSizeMinMb: null,
  videoSizeMaxMb: null,
  videoHeightMin: null,
  videoHeightMax: null,
  videoWidthMin: null,
  videoWidthMax: null,
  audioCodecsMode: 'exclude',
  audioCodecs: [],
  audioSizeMinMb: null,
  audioSizeMaxMb: null,
};

export const DEFAULT_AUDIO_POLICY: AudioTranscodePolicy = {
  enabled: false,
  targetCodec: 'aac',
  targetContainer: 'm4a',
  bitrate: '192k',
  channels: null,
  sampleRate: null,
  skipIfAlreadyTargetCodec: true,
  customArgsOnly: false,
  inputArgs: [],
  extraArgs: [],
};

const VIDEO_CONTAINER_SUGGESTIONS = ['mkv', 'mp4', 'original', 'mov', 'm4v', 'webm', 'ts', 'avi'];
const AUDIO_CONTAINER_SUGGESTIONS = ['m4a', 'mp3', 'opus', 'ogg', 'flac', 'wav', 'mka', 'original'];
const COMMON_VIDEO_CODECS = ['hevc', 'h264', 'av1', 'vp9', 'mpeg2video', 'mpeg4'];
const COMMON_AUDIO_CODECS = ['aac', 'opus', 'mp3', 'flac', 'ac3', 'eac3', 'dts', 'pcm'];

function splitArgsText(raw: string): string[] {
  const args: string[] = [];
  let cur = '';
  let inSingle = false;
  let inDouble = false;
  let escaped = false;
  let started = false;
  for (const ch of raw) {
    if (escaped) {
      cur += ch;
      escaped = false;
      started = true;
      continue;
    }
    if (inSingle) {
      if (ch === "'") inSingle = false;
      else cur += ch;
      continue;
    }
    if (inDouble) {
      if (ch === '\\') escaped = true;
      else if (ch === '"') inDouble = false;
      else cur += ch;
      continue;
    }
    if (ch === '\\') {
      escaped = true;
      started = true;
    } else if (ch === "'") {
      inSingle = true;
      started = true;
    } else if (ch === '"') {
      inDouble = true;
      started = true;
    } else if (/\s/.test(ch)) {
      if (started) {
        args.push(cur);
        cur = '';
        started = false;
      }
    } else {
      cur += ch;
      started = true;
    }
  }
  if (started) args.push(cur);
  return args;
}

function joinArgsText(args?: string[]): string {
  if (!args || args.length === 0) return '';
  return args
    .map((a) => (/[\s"'\\]/.test(a) ? `"${a.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"` : a))
    .join(' ');
}

function parseOptionalNumber(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) && n >= 0 ? n : null;
}

function parseOptionalInt(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const n = Number(trimmed);
  return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : null;
}

interface BasicPolicyEditorProps {
  profile: TranscodeProfile;
  onChange: (patch: Partial<TranscodeProfile>) => void;
}

export function BasicPolicyEditor({ profile, onChange }: BasicPolicyEditorProps) {
  const commandMode: BasicCommandMode = profile.commandMode ?? 'structured';
  const filter: BasicProcessingFilter = {
    ...DEFAULT_BASIC_FILTER,
    ...(profile.filter ?? {}),
    videoCodecs: profile.filter?.videoCodecs ?? [],
    audioCodecs: profile.filter?.audioCodecs ?? [],
  };
  const audioPolicy: AudioTranscodePolicy = {
    ...DEFAULT_AUDIO_POLICY,
    ...(profile.audioPolicy ?? {}),
    inputArgs: profile.audioPolicy?.inputArgs ?? [],
    extraArgs: profile.audioPolicy?.extraArgs ?? [],
  };

  const [newVideoCodec, setNewVideoCodec] = useState('');
  const [newAudioCodec, setNewAudioCodec] = useState('');
  const [showHbHelp, setShowHbHelp] = useState(false);
  const [hbImportError, setHbImportError] = useState<string | null>(null);
  const hbFileInputRef = useRef<HTMLInputElement | null>(null);

  const patchFilter = (patch: Partial<BasicProcessingFilter>) => {
    onChange({ filter: { ...filter, ...patch } });
  };

  const patchAudio = (patch: Partial<AudioTranscodePolicy>) => {
    onChange({ audioPolicy: { ...audioPolicy, ...patch } });
  };

  const addCodecRule = (kind: 'video' | 'audio', raw: string) => {
    const codec = raw.trim().toLowerCase();
    if (!codec) return;
    const list = kind === 'video' ? filter.videoCodecs : filter.audioCodecs;
    if (list.some((r) => r.codec.toLowerCase() === codec)) return;
    const next: CodecFilterRule[] = [...list, { codec, enabled: true }];
    if (kind === 'video') {
      patchFilter({ videoCodecs: next });
      setNewVideoCodec('');
    } else {
      patchFilter({ audioCodecs: next });
      setNewAudioCodec('');
    }
  };

  const toggleCodecRule = (kind: 'video' | 'audio', codec: string) => {
    const list = kind === 'video' ? filter.videoCodecs : filter.audioCodecs;
    const next = list.map((r) => (r.codec === codec ? { ...r, enabled: !r.enabled } : r));
    patchFilter(kind === 'video' ? { videoCodecs: next } : { audioCodecs: next });
  };

  const removeCodecRule = (kind: 'video' | 'audio', codec: string) => {
    const list = kind === 'video' ? filter.videoCodecs : filter.audioCodecs;
    const next = list.filter((r) => r.codec !== codec);
    patchFilter(kind === 'video' ? { videoCodecs: next } : { audioCodecs: next });
  };

  const handleHbJsonUpload = (file?: File | null) => {
    if (!file) return;
    setHbImportError(null);
    const reader = new FileReader();
    reader.onload = () => {
      const text = typeof reader.result === 'string' ? reader.result : '';
      try {
        const parsed = JSON.parse(text) as {
          PresetName?: string;
          PresetList?: Array<{ PresetName?: string }>;
        };
        const detectedName =
          parsed?.PresetList?.find((p) => typeof p?.PresetName === 'string' && p.PresetName.trim())
            ?.PresetName ?? parsed?.PresetName;
        const patch: Partial<TranscodeProfile> = { handbrakePresetJson: text };
        if (detectedName && detectedName.trim()) {
          patch.handbrakePreset = detectedName.trim();
        }
        onChange(patch);
      } catch (err) {
        setHbImportError(err instanceof Error ? err.message : 'Invalid JSON file');
      }
    };
    reader.readAsText(file);
  };

  return (
    <div className="space-y-4">
      {/* Core Engine, Command Mode, Target Codec, Container */}
      <div className="grid grid-cols-1 sm:grid-cols-3 gap-3">
        <div>
          <label className="block text-[11px] text-slate-400 mb-1">Media Engine</label>
          <Select
            value={profile.engine}
            onChange={(e) => {
              const nextEngine = e.target.value as MediaEngine;
              const patch: Partial<TranscodeProfile> = { engine: nextEngine };
              if (nextEngine === 'mkvtoolnix') {
                patch.targetContainer = 'mkv';
                if (commandMode === 'preset_only') patch.commandMode = 'structured';
              } else if (nextEngine === 'ffmpeg') {
                if (commandMode === 'preset_only') patch.commandMode = 'structured';
              } else if (nextEngine === 'handbrake' && profile.targetCodec === 'copy') {
                patch.targetCodec = 'hevc';
              }
              onChange(patch);
            }}
          >
            <option value="ffmpeg">FFmpeg</option>
            <option value="handbrake">HandBrakeCLI</option>
            <option value="mkvtoolnix">MKVToolNix (Remux / Track Filter)</option>
          </Select>
        </div>

        <div>
          <label className="block text-[11px] text-slate-400 mb-1">Command Mode</label>
          <Select
            value={commandMode}
            onChange={(e) => onChange({ commandMode: e.target.value as BasicCommandMode })}
          >
            <option value="structured">Structured Options (Default)</option>
            {profile.engine === 'handbrake' && (
              <option value="preset_only">HandBrake Preset Only (Unmodified)</option>
            )}
            <option value="custom_args">Custom Arguments Only</option>
          </Select>
        </div>

        <div>
          <label className="block text-[11px] text-slate-400 mb-1">
            Output Container (or <code className="text-cyan-300">original</code>)
          </label>
          <Input
            className="font-mono"
            value={profile.targetContainer}
            onChange={(e) => onChange({ targetContainer: e.target.value })}
            disabled={profile.engine === 'mkvtoolnix'}
            placeholder="mkv, mp4, ts, mov, original"
          />
          {profile.engine !== 'mkvtoolnix' && (
            <div className="flex flex-wrap gap-1 mt-1">
              {VIDEO_CONTAINER_SUGGESTIONS.map((ext) => (
                <button
                  key={ext}
                  type="button"
                  onClick={() => onChange({ targetContainer: ext })}
                  className={`rounded border px-1.5 py-0.5 text-[10px] font-mono transition ${
                    profile.targetContainer.toLowerCase() === ext
                      ? 'border-cyan-500/60 bg-cyan-500/15 text-cyan-200'
                      : 'border-slate-700 bg-slate-800/70 text-slate-400 hover:text-slate-200'
                  }`}
                >
                  {ext === 'original' ? 'keep original' : `.${ext}`}
                </button>
              ))}
            </div>
          )}
        </div>
      </div>

      {/* Structured video encoding fields */}
      {commandMode === 'structured' && (
        <div className="grid grid-cols-1 sm:grid-cols-4 gap-3">
          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Target Video Codec</label>
            <Select
              value={profile.targetCodec}
              onChange={(e) => onChange({ targetCodec: e.target.value })}
              disabled={profile.engine === 'mkvtoolnix'}
            >
              <option value="hevc">HEVC (H.265)</option>
              <option value="av1">AV1</option>
              <option value="h264">H.264 (AVC)</option>
              {profile.engine !== 'handbrake' && (
                <option value="copy">Copy (Remux only)</option>
              )}
            </Select>
          </div>

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Hardware Acceleration</label>
            <Select
              value={profile.hwAccel}
              onChange={(e) => onChange({ hwAccel: e.target.value as HwAccelPreference })}
              disabled={profile.engine === 'mkvtoolnix'}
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
            <label className="block text-[11px] text-slate-400 mb-1">Quality (CRF / CQ)</label>
            <Input
              type="number"
              min={0}
              max={63}
              value={profile.quality}
              onChange={(e) => onChange({ quality: Number(e.target.value) || 24 })}
            />
          </div>

          <div>
            <label className="block text-[11px] text-slate-400 mb-1">Audio Mode</label>
            <Select
              value={profile.audioMode}
              onChange={(e) => onChange({ audioMode: e.target.value })}
            >
              <option value="copy">Copy Original Audio</option>
              <option value="aac_stereo">AAC Stereo (192k)</option>
              <option value="aac_51">AAC 5.1 (384k)</option>
              <option value="opus">Opus (160k)</option>
            </Select>
          </div>
        </div>
      )}

      {/* HandBrake Preset + JSON Preset Import + Troubleshooting */}
      {profile.engine === 'handbrake' && (
        <div className="rounded-lg border border-slate-800 bg-slate-900/40 p-3 space-y-3">
          <div className="flex items-center justify-between gap-2 flex-wrap">
            <div className="text-xs font-medium text-slate-200">
              HandBrakeCLI Preset &amp; Imported JSON Preset
            </div>
            <div className="flex items-center gap-2">
              <input
                ref={hbFileInputRef}
                type="file"
                accept=".json,application/json"
                className="hidden"
                onChange={(e) => {
                  handleHbJsonUpload(e.target.files?.[0]);
                  e.target.value = '';
                }}
              />
              <Button
                variant="secondary"
                size="xs"
                onClick={() => hbFileInputRef.current?.click()}
              >
                <Upload className="h-3.5 w-3.5" /> Import JSON Preset
              </Button>
              {profile.handbrakePresetJson && (
                <Button
                  variant="ghost"
                  size="xs"
                  onClick={() => onChange({ handbrakePresetJson: null })}
                >
                  Clear JSON
                </Button>
              )}
              <Button
                variant="ghost"
                size="xs"
                onClick={() => setShowHbHelp((v) => !v)}
              >
                <BookOpen className="h-3.5 w-3.5" /> Preset Troubleshooting
              </Button>
            </div>
          </div>

          <div className="grid grid-cols-1 sm:grid-cols-2 gap-3">
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                HandBrakeCLI Preset Name
              </label>
              <Input
                value={profile.handbrakePreset ?? ''}
                onChange={(e) => onChange({ handbrakePreset: e.target.value })}
                placeholder="Fast 1080p30"
              />
              <p className="text-[10px] text-slate-500 mt-1">
                In Preset Only mode, Helm passes only this preset without overriding codec, quality,
                or audio tracks.
              </p>
            </div>
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Imported HandBrake Preset JSON (distributed to all worker nodes)
              </label>
              <Textarea
                rows={3}
                className="font-mono text-[11px]"
                placeholder='{"PresetList": [{"PresetName": "My Custom Preset", ...}]}'
                value={profile.handbrakePresetJson ?? ''}
                onChange={(e) =>
                  onChange({
                    handbrakePresetJson: e.target.value.trim() ? e.target.value : null,
                  })
                }
              />
              {hbImportError && (
                <p className="text-[11px] text-rose-300 mt-1">{hbImportError}</p>
              )}
            </div>
          </div>

          {showHbHelp && (
            <div className="rounded-lg border border-cyan-500/25 bg-cyan-950/20 p-3 text-[11px] text-slate-300 space-y-1.5">
              <div className="font-semibold text-cyan-200 flex items-center justify-between gap-2">
                <span>Troubleshooting Custom HandBrake Presets</span>
                <a
                  href="https://handbrake.fr/docs/en/latest/cli/command-line-reference.html"
                  target="_blank"
                  rel="noreferrer"
                  className="inline-flex items-center gap-1 text-cyan-300 hover:text-cyan-200 underline"
                >
                  HandBrakeCLI Docs <ExternalLink className="h-3 w-3" />
                </a>
              </div>
              <ul className="list-disc pl-4 space-y-1 text-slate-400">
                <li>
                  Ensure <code className="text-slate-200">PresetName</code> matches the exact preset
                  name inside <code className="text-slate-200">PresetList</code> when using an
                  imported JSON preset.
                </li>
                <li>
                  Use <strong className="text-slate-200">HandBrake Preset Only</strong> mode when
                  you want the preset&apos;s own encoder, quality, subtitle, and audio rules to run
                  unmodified.
                </li>
                <li>
                  Export presets from HandBrake using <em>Presets → Export to File</em> so the JSON
                  includes the required <code className="text-slate-200">PresetList</code> wrapper.
                </li>
                <li>
                  Verify that hardware encoders referenced by the preset (e.g. NVENC, QSV, VCE) are
                  available on the target worker node; Helm routes GPU presets to GPU worker slots
                  automatically.
                </li>
              </ul>
            </div>
          )}
        </div>
      )}

      {/* Raw FFmpeg Input / Output Split Arguments or Custom Engine Arguments */}
      <div className="rounded-lg border border-slate-800 bg-slate-900/40 p-3 space-y-3">
        <div className="flex items-center gap-2 text-xs font-medium text-slate-200">
          <Terminal className="h-3.5 w-3.5 text-cyan-400" />
          <span>
            {profile.engine === 'ffmpeg'
              ? 'FFmpeg Input & Output Arguments'
              : 'Custom Engine Arguments'}
          </span>
          {commandMode === 'custom_args' && <Badge variant="amber">Custom Mode Active</Badge>}
        </div>

        <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
          {profile.engine === 'ffmpeg' && (
            <div>
              <label className="block text-[11px] text-slate-400 mb-1">
                Pre-Input Arguments (placed before <code className="text-cyan-300">-i</code>)
              </label>
              <Input
                className="font-mono"
                placeholder="-hwaccel cuda -threads 2"
                value={joinArgsText(profile.inputArgs)}
                onChange={(e) => onChange({ inputArgs: splitArgsText(e.target.value) })}
              />
            </div>
          )}

          <div className={profile.engine === 'ffmpeg' ? '' : 'md:col-span-2'}>
            <label className="block text-[11px] text-slate-400 mb-1">
              {profile.engine === 'ffmpeg'
                ? 'Output Arguments (placed after -i, before output path)'
                : 'Additional / Custom Arguments'}
            </label>
            <Input
              className="font-mono"
              placeholder={
                profile.engine === 'ffmpeg'
                  ? '-c:v libx265 -crf 24 -c:a copy'
                  : profile.engine === 'handbrake'
                    ? '-Z "Fast 1080p30" -e x265 -q 22'
                    : '--default-language eng'
              }
              value={joinArgsText(profile.extraArgs)}
              onChange={(e) => onChange({ extraArgs: splitArgsText(e.target.value) })}
            />
          </div>
        </div>
        <p className="text-[10px] text-slate-500">
          GPU flags in custom input/output arguments (such as{' '}
          <code className="text-slate-300">-hwaccel cuda</code>,{' '}
          <code className="text-slate-300">hevc_nvenc</code>, or{' '}
          <code className="text-slate-300">nvenc_h265</code>) are detected automatically for GPU
          worker routing even when hardware acceleration is set to CPU.
        </p>
      </div>

      {/* Video Eligibility Rules: Codec List, Include/Exclude, Size, Height, Width */}
      <div className="rounded-lg border border-slate-800 bg-slate-900/40 p-3 space-y-3">
        <div className="flex items-center justify-between gap-2 flex-wrap">
          <div className="flex items-center gap-2 text-xs font-medium text-slate-200">
            <SlidersHorizontal className="h-3.5 w-3.5 text-cyan-400" />
            <span>Video Codec &amp; Dimension / Size Rules</span>
          </div>
          <div className="flex items-center gap-2">
            <span className="text-[11px] text-slate-400">Video codec list mode:</span>
            <Select
              className="!w-40"
              value={filter.videoCodecsMode}
              onChange={(e) =>
                patchFilter({ videoCodecsMode: e.target.value as CodecFilterMode })
              }
            >
              <option value="exclude">Exclude listed codecs</option>
              <option value="include">Include only listed codecs</option>
            </Select>
          </div>
        </div>

        <div className="space-y-2">
          <div className="flex gap-2">
            <Input
              className="font-mono"
              placeholder="Add video codec (e.g. hevc, h264, av1, vp9)"
              value={newVideoCodec}
              onChange={(e) => setNewVideoCodec(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  addCodecRule('video', newVideoCodec);
                }
              }}
            />
            <Button
              variant="secondary"
              size="xs"
              onClick={() => addCodecRule('video', newVideoCodec)}
            >
              <Plus className="h-3.5 w-3.5" /> Add
            </Button>
          </div>
          <div className="flex flex-wrap gap-1">
            {COMMON_VIDEO_CODECS.filter(
              (c) => !filter.videoCodecs.some((r) => r.codec === c),
            ).map((c) => (
              <button
                key={c}
                type="button"
                onClick={() => addCodecRule('video', c)}
                className="rounded border border-slate-700 bg-slate-800/70 px-1.5 py-0.5 text-[10px] font-mono text-slate-400 hover:text-slate-200"
              >
                + {c}
              </button>
            ))}
          </div>
          {filter.videoCodecs.length > 0 && (
            <div className="flex flex-wrap gap-2 pt-1">
              {filter.videoCodecs.map((rule) => (
                <div
                  key={rule.codec}
                  className={`inline-flex items-center gap-2 rounded-lg border px-2.5 py-1 text-xs font-mono ${
                    rule.enabled
                      ? 'border-cyan-500/40 bg-cyan-500/10 text-cyan-200'
                      : 'border-slate-700 bg-slate-800/50 text-slate-500 line-through'
                  }`}
                >
                  <button
                    type="button"
                    onClick={() => toggleCodecRule('video', rule.codec)}
                    title={rule.enabled ? 'Disable rule (keep value)' : 'Enable rule'}
                    className="cursor-pointer"
                  >
                    {rule.codec}
                  </button>
                  <button
                    type="button"
                    onClick={() => removeCodecRule('video', rule.codec)}
                    title="Remove codec rule"
                    className="text-slate-400 hover:text-rose-300 cursor-pointer"
                  >
                    <Trash2 className="h-3 w-3" />
                  </button>
                </div>
              ))}
            </div>
          )}
        </div>

        <div className="grid grid-cols-2 sm:grid-cols-6 gap-2.5">
          <div>
            <label className="block text-[10px] text-slate-400 mb-1">Min Size (MiB)</label>
            <Input
              type="number"
              min={0}
              step="any"
              placeholder="Any"
              value={filter.videoSizeMinMb ?? ''}
              onChange={(e) =>
                patchFilter({ videoSizeMinMb: parseOptionalNumber(e.target.value) })
              }
            />
          </div>
          <div>
            <label className="block text-[10px] text-slate-400 mb-1">Max Size (MiB)</label>
            <Input
              type="number"
              min={0}
              step="any"
              placeholder="Any"
              value={filter.videoSizeMaxMb ?? ''}
              onChange={(e) =>
                patchFilter({ videoSizeMaxMb: parseOptionalNumber(e.target.value) })
              }
            />
          </div>
          <div>
            <label className="block text-[10px] text-slate-400 mb-1">Min Height (px)</label>
            <Input
              type="number"
              min={0}
              placeholder="Any"
              value={filter.videoHeightMin ?? ''}
              onChange={(e) =>
                patchFilter({ videoHeightMin: parseOptionalInt(e.target.value) })
              }
            />
          </div>
          <div>
            <label className="block text-[10px] text-slate-400 mb-1">Max Height (px)</label>
            <Input
              type="number"
              min={0}
              placeholder="Any"
              value={filter.videoHeightMax ?? ''}
              onChange={(e) =>
                patchFilter({ videoHeightMax: parseOptionalInt(e.target.value) })
              }
            />
          </div>
          <div>
            <label className="block text-[10px] text-slate-400 mb-1">Min Width (px)</label>
            <Input
              type="number"
              min={0}
              placeholder="Any"
              value={filter.videoWidthMin ?? ''}
              onChange={(e) =>
                patchFilter({ videoWidthMin: parseOptionalInt(e.target.value) })
              }
            />
          </div>
          <div>
            <label className="block text-[10px] text-slate-400 mb-1">Max Width (px)</label>
            <Input
              type="number"
              min={0}
              placeholder="Any"
              value={filter.videoWidthMax ?? ''}
              onChange={(e) =>
                patchFilter({ videoWidthMax: parseOptionalInt(e.target.value) })
              }
            />
          </div>
        </div>
      </div>

      {/* Standalone Basic Audio Policy & Audio-Only Eligibility Rules */}
      <div className="rounded-lg border border-slate-800 bg-slate-900/40 p-3 space-y-3">
        <div className="flex items-center justify-between gap-2 flex-wrap">
          <div className="flex items-center gap-2 text-xs font-medium text-slate-200">
            <Music className="h-3.5 w-3.5 text-emerald-400" />
            <span>Standalone Basic Audio Policy &amp; Audio-Only Rules</span>
          </div>
          <Switch
            checked={audioPolicy.enabled}
            onChange={(v) => patchAudio({ enabled: v })}
            label="Enable standalone audio policy"
          />
        </div>

        <p className="text-[11px] text-slate-400">
          Applies solely to audio-only files (such as music or podcast libraries) without affecting
          video files.
        </p>

        {/* Audio codec list & audio-only size bounds */}
        <div className="grid grid-cols-1 md:grid-cols-3 gap-3">
          <div className="md:col-span-2 space-y-2">
            <div className="flex items-center justify-between gap-2 flex-wrap">
              <label className="text-[11px] text-slate-400">Audio Codec Rules</label>
              <Select
                className="!w-44"
                value={filter.audioCodecsMode}
                onChange={(e) =>
                  patchFilter({ audioCodecsMode: e.target.value as CodecFilterMode })
                }
              >
                <option value="exclude">Exclude listed audio codecs</option>
                <option value="include">Include only listed audio codecs</option>
              </Select>
            </div>
            <div className="flex gap-2">
              <Input
                className="font-mono"
                placeholder="Add audio codec (e.g. flac, mp3, aac, opus, pcm)"
                value={newAudioCodec}
                onChange={(e) => setNewAudioCodec(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') {
                    e.preventDefault();
                    addCodecRule('audio', newAudioCodec);
                  }
                }}
              />
              <Button
                variant="secondary"
                size="xs"
                onClick={() => addCodecRule('audio', newAudioCodec)}
              >
                <Plus className="h-3.5 w-3.5" /> Add
              </Button>
            </div>
            <div className="flex flex-wrap gap-1">
              {COMMON_AUDIO_CODECS.filter(
                (c) => !filter.audioCodecs.some((r) => r.codec === c),
              ).map((c) => (
                <button
                  key={c}
                  type="button"
                  onClick={() => addCodecRule('audio', c)}
                  className="rounded border border-slate-700 bg-slate-800/70 px-1.5 py-0.5 text-[10px] font-mono text-slate-400 hover:text-slate-200"
                >
                  + {c}
                </button>
              ))}
            </div>
            {filter.audioCodecs.length > 0 && (
              <div className="flex flex-wrap gap-2 pt-1">
                {filter.audioCodecs.map((rule) => (
                  <div
                    key={rule.codec}
                    className={`inline-flex items-center gap-2 rounded-lg border px-2.5 py-1 text-xs font-mono ${
                      rule.enabled
                        ? 'border-emerald-500/40 bg-emerald-500/10 text-emerald-200'
                        : 'border-slate-700 bg-slate-800/50 text-slate-500 line-through'
                    }`}
                  >
                    <button
                      type="button"
                      onClick={() => toggleCodecRule('audio', rule.codec)}
                      title={rule.enabled ? 'Disable rule (keep value)' : 'Enable rule'}
                      className="cursor-pointer"
                    >
                      {rule.codec}
                    </button>
                    <button
                      type="button"
                      onClick={() => removeCodecRule('audio', rule.codec)}
                      title="Remove audio codec rule"
                      className="text-slate-400 hover:text-rose-300 cursor-pointer"
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  </div>
                ))}
              </div>
            )}
          </div>

          <div className="space-y-2">
            <label className="block text-[11px] text-slate-400">
              Audio-Only Size Bounds (MiB)
            </label>
            <div className="grid grid-cols-2 gap-2">
              <Input
                type="number"
                min={0}
                step="any"
                placeholder="Min MiB"
                value={filter.audioSizeMinMb ?? ''}
                onChange={(e) =>
                  patchFilter({ audioSizeMinMb: parseOptionalNumber(e.target.value) })
                }
              />
              <Input
                type="number"
                min={0}
                step="any"
                placeholder="Max MiB"
                value={filter.audioSizeMaxMb ?? ''}
                onChange={(e) =>
                  patchFilter({ audioSizeMaxMb: parseOptionalNumber(e.target.value) })
                }
              />
            </div>
          </div>
        </div>

        {/* Audio Output Settings */}
        {audioPolicy.enabled && (
          <div className="border-t border-slate-800 pt-3 space-y-3">
            <div className="grid grid-cols-1 sm:grid-cols-4 gap-3">
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">
                  Target Audio Codec
                </label>
                <Select
                  value={audioPolicy.targetCodec}
                  onChange={(e) => patchAudio({ targetCodec: e.target.value })}
                  disabled={audioPolicy.customArgsOnly}
                >
                  <option value="aac">AAC</option>
                  <option value="opus">Opus</option>
                  <option value="mp3">MP3</option>
                  <option value="flac">FLAC (Lossless)</option>
                  <option value="alac">ALAC (Lossless)</option>
                  <option value="vorbis">Vorbis</option>
                  <option value="ac3">AC3</option>
                  <option value="eac3">E-AC3</option>
                  <option value="pcm_s16le">PCM WAV</option>
                  <option value="copy">Copy Audio</option>
                </Select>
              </div>

              <div>
                <label className="block text-[11px] text-slate-400 mb-1">
                  Audio Output Container
                </label>
                <Input
                  className="font-mono"
                  value={audioPolicy.targetContainer}
                  onChange={(e) => patchAudio({ targetContainer: e.target.value })}
                  placeholder="m4a, mp3, ogg, opus, flac, original"
                />
                <div className="flex flex-wrap gap-1 mt-1">
                  {AUDIO_CONTAINER_SUGGESTIONS.map((ext) => (
                    <button
                      key={ext}
                      type="button"
                      onClick={() => patchAudio({ targetContainer: ext })}
                      className={`rounded border px-1.5 py-0.5 text-[10px] font-mono transition ${
                        audioPolicy.targetContainer.toLowerCase() === ext
                          ? 'border-emerald-500/60 bg-emerald-500/15 text-emerald-200'
                          : 'border-slate-700 bg-slate-800/70 text-slate-400 hover:text-slate-200'
                      }`}
                    >
                      {ext === 'original' ? 'original' : `.${ext}`}
                    </button>
                  ))}
                </div>
              </div>

              <div>
                <label className="block text-[11px] text-slate-400 mb-1">Bitrate</label>
                <Input
                  className="font-mono"
                  placeholder="192k"
                  value={audioPolicy.bitrate ?? ''}
                  onChange={(e) =>
                    patchAudio({ bitrate: e.target.value.trim() ? e.target.value.trim() : null })
                  }
                  disabled={audioPolicy.customArgsOnly}
                />
              </div>

              <div>
                <label className="block text-[11px] text-slate-400 mb-1">
                  Channels / Sample Rate
                </label>
                <div className="grid grid-cols-2 gap-1.5">
                  <Input
                    type="number"
                    min={1}
                    max={8}
                    placeholder="Ch"
                    value={audioPolicy.channels ?? ''}
                    onChange={(e) =>
                      patchAudio({ channels: parseOptionalInt(e.target.value) })
                    }
                    disabled={audioPolicy.customArgsOnly}
                  />
                  <Input
                    type="number"
                    min={8000}
                    max={384000}
                    placeholder="Hz"
                    value={audioPolicy.sampleRate ?? ''}
                    onChange={(e) =>
                      patchAudio({ sampleRate: parseOptionalInt(e.target.value) })
                    }
                    disabled={audioPolicy.customArgsOnly}
                  />
                </div>
              </div>
            </div>

            <div className="flex flex-wrap gap-5">
              <Switch
                checked={audioPolicy.skipIfAlreadyTargetCodec}
                onChange={(v) => patchAudio({ skipIfAlreadyTargetCodec: v })}
                label="Skip audio already matching target codec & container"
              />
              <Switch
                checked={audioPolicy.customArgsOnly}
                onChange={(v) => patchAudio({ customArgsOnly: v })}
                label="Custom audio FFmpeg arguments only"
              />
            </div>

            <div className="grid grid-cols-1 md:grid-cols-2 gap-3">
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">
                  Audio Pre-Input FFmpeg Args
                </label>
                <Input
                  className="font-mono"
                  placeholder="-threads 2"
                  value={joinArgsText(audioPolicy.inputArgs)}
                  onChange={(e) => patchAudio({ inputArgs: splitArgsText(e.target.value) })}
                />
              </div>
              <div>
                <label className="block text-[11px] text-slate-400 mb-1">
                  Audio Output FFmpeg Args
                </label>
                <Input
                  className="font-mono"
                  placeholder="-vn -c:a libopus -b:a 128k"
                  value={joinArgsText(audioPolicy.extraArgs)}
                  onChange={(e) => patchAudio({ extraArgs: splitArgsText(e.target.value) })}
                />
              </div>
            </div>
          </div>
        )}
      </div>

      {/* General quick profile flags */}
      <div className="flex flex-wrap gap-5">
        <Switch
          checked={profile.skipIfAlreadyTargetCodec}
          onChange={(v) => onChange({ skipIfAlreadyTargetCodec: v })}
          label="Skip if already target codec & container"
        />
        <Switch
          checked={profile.rejectIfLarger}
          onChange={(v) => onChange({ rejectIfLarger: v })}
          label="Reject output if larger than original"
        />
        <Switch
          checked={profile.stripSubtitles}
          onChange={(v) => onChange({ stripSubtitles: v })}
          label="Strip subtitle tracks"
        />
      </div>
    </div>
  );
}
