import { Captions, Tag, Volume2 } from 'lucide-react';
import { Badge } from './ui';

interface RawStream {
  index?: number;
  codec_type?: string;
  codec_name?: string;
  channels?: number;
  channel_layout?: string;
  tags?: Record<string, unknown>;
  disposition?: Record<string, unknown>;
}

const IMAGE_SUB_CODECS = new Set([
  'hdmv_pgs_subtitle',
  'pgssub',
  'dvd_subtitle',
  'dvdsub',
  'dvb_subtitle',
  'dvbsub',
  'xsub',
  'hdmv_text_subtitle',
]);

function readTag(tags: Record<string, unknown> | undefined, key: string): string | null {
  if (!tags) return null;
  for (const [k, v] of Object.entries(tags)) {
    if (k.toLowerCase() === key && typeof v === 'string' && v.trim()) {
      return v.trim();
    }
  }
  return null;
}

function hasFlag(disp: Record<string, unknown> | undefined, key: string): boolean {
  return disp?.[key] === 1;
}

function formatChannels(ch?: number, layout?: string): string {
  if (layout) return layout;
  if (!ch) return '';
  if (ch === 1) return 'mono';
  if (ch === 2) return '2.0';
  if (ch === 6) return '5.1';
  if (ch === 8) return '7.1';
  return `${ch}ch`;
}

export function TrackInventoryPanel({
  probeJson,
}: {
  probeJson: Record<string, unknown> | null | undefined;
}) {
  if (!probeJson) return null;
  const rawStreams = Array.isArray(probeJson.streams) ? (probeJson.streams as RawStream[]) : [];
  const audio = rawStreams.filter((s) => s.codec_type === 'audio');
  const subs = rawStreams.filter((s) => s.codec_type === 'subtitle');
  const formatObj = probeJson.format as { tags?: Record<string, unknown> } | undefined;
  const containerTitle = readTag(formatObj?.tags, 'title');

  if (audio.length === 0 && subs.length === 0 && !containerTitle) return null;

  return (
    <div className="rounded-xl border border-slate-800/90 bg-[#090d14] p-3 space-y-3">
      {containerTitle && (
        <div className="flex items-center gap-2 text-[11px] text-slate-300 border-b border-slate-800/80 pb-2">
          <Tag className="h-3.5 w-3.5 text-amber-400 shrink-0" />
          <span className="text-slate-400">Container Title:</span>
          <span className="font-mono text-amber-200 truncate">{containerTitle}</span>
        </div>
      )}

      {audio.length > 0 && (
        <div className="space-y-1.5">
          <div className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-slate-400">
            <Volume2 className="h-3.5 w-3.5 text-cyan-400" />
            Audio Tracks ({audio.length})
          </div>
          <div className="space-y-1">
            {audio.map((s, idx) => {
              const lang = readTag(s.tags, 'language') ?? 'und';
              const title = readTag(s.tags, 'title');
              const lowerTitle = (title ?? '').toLowerCase();
              const isDefault = hasFlag(s.disposition, 'default');
              const isCommentary =
                hasFlag(s.disposition, 'comment') || lowerTitle.includes('commentary');
              const isDescriptive =
                hasFlag(s.disposition, 'visual_impaired') ||
                lowerTitle.includes('audio description') ||
                lowerTitle.includes('descriptive');
              return (
                <div
                  key={s.index ?? idx}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800/70 bg-[#070a0f] px-2.5 py-1.5 text-[11px]"
                >
                  <div className="flex items-center gap-2 min-w-0 font-mono">
                    <span className="text-slate-500">#{s.index ?? idx}</span>
                    <span className="text-cyan-300 uppercase">{lang}</span>
                    <span className="text-slate-200">{s.codec_name ?? 'unknown'}</span>
                    <span className="text-slate-400">
                      {formatChannels(s.channels, s.channel_layout)}
                    </span>
                    {title && (
                      <span className="font-sans text-slate-400 truncate max-w-[200px]">
                        · {title}
                      </span>
                    )}
                  </div>
                  <div className="flex items-center gap-1 shrink-0">
                    {isDefault && <Badge variant="emerald">default</Badge>}
                    {isCommentary && <Badge variant="amber">commentary</Badge>}
                    {isDescriptive && <Badge variant="violet">AD</Badge>}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}

      {subs.length > 0 && (
        <div className="space-y-1.5">
          <div className="flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-slate-400">
            <Captions className="h-3.5 w-3.5 text-violet-400" />
            Subtitle Tracks ({subs.length})
          </div>
          <div className="space-y-1">
            {subs.map((s, idx) => {
              const lang = readTag(s.tags, 'language') ?? 'und';
              const title = readTag(s.tags, 'title');
              const lowerTitle = (title ?? '').toLowerCase();
              const codec = (s.codec_name ?? 'unknown').toLowerCase();
              const isDefault = hasFlag(s.disposition, 'default');
              const isForced = hasFlag(s.disposition, 'forced') || lowerTitle.includes('forced');
              const isSdh =
                hasFlag(s.disposition, 'hearing_impaired') ||
                lowerTitle.includes('sdh') ||
                lowerTitle.includes('hearing impaired');
              const isImage = IMAGE_SUB_CODECS.has(codec);
              const isCommentary =
                hasFlag(s.disposition, 'comment') || lowerTitle.includes('commentary');
              return (
                <div
                  key={s.index ?? idx}
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-slate-800/70 bg-[#070a0f] px-2.5 py-1.5 text-[11px]"
                >
                  <div className="flex items-center gap-2 min-w-0 font-mono">
                    <span className="text-slate-500">#{s.index ?? idx}</span>
                    <span className="text-violet-300 uppercase">{lang}</span>
                    <span className="text-slate-200">{codec}</span>
                    {title && (
                      <span className="font-sans text-slate-400 truncate max-w-[200px]">
                        · {title}
                      </span>
                    )}
                  </div>
                  <div className="flex items-center gap-1 shrink-0">
                    {isDefault && <Badge variant="emerald">default</Badge>}
                    {isForced && <Badge variant="cyan">forced</Badge>}
                    {isImage && <Badge variant="amber">bitmap</Badge>}
                    {isSdh && <Badge variant="neutral">SDH</Badge>}
                    {isCommentary && <Badge variant="amber">commentary</Badge>}
                  </div>
                </div>
              );
            })}
          </div>
        </div>
      )}
    </div>
  );
}
