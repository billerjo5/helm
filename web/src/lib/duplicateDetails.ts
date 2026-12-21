import type { MediaFile } from '../types/helm.ts';

// Keep repeated tracks distinct. A codec list alone loses language, disposition
// and the number of tracks with each codec.
export function trackFields(file: MediaFile) {
  const fields = new Map<string, string>();
  function add(prefix: string, obj: unknown) {
    if (!obj || typeof obj !== 'object' || Array.isArray(obj)) return;
    for (const [key, value] of Object.entries(obj)) {
      if (value != null && typeof value !== 'object') fields.set(prefix + key, String(value));
    }
  }
  add('', {
    Container: file.container, 'Audio codecs': file.audioCodecs.join(', '),
    'Subtitle codecs': file.subtitleCodecs.join(', '), 'Video width': file.videoWidth,
    'Bitrate (bps)': file.bitrateBps, HDR: file.hdrFormat,
  });
  const probe = file.probeJson;
  const format = probe?.format;
  if (format && typeof format === 'object' && 'tags' in format) add('Tag · ', format.tags);
  const seen = new Map<string, number>();
  if (Array.isArray(probe?.streams)) {
    for (const stream of probe.streams) {
      if (!stream || typeof stream !== 'object') continue;
      const type = String(stream.codec_type ?? 'stream');
      const n = (seen.get(type) ?? 0) + 1;
      seen.set(type, n);
      const label = type + ' ' + n + ' · ';
      add(label, stream);
      add(label + 'tag · ', stream.tags);
      add(label + 'flag · ', stream.disposition);
    }
  }
  return fields;
}

export function compareTracks(left: MediaFile, right: MediaFile) {
  const a = trackFields(left);
  const b = trackFields(right);
  return Array.from(new Set([...a.keys(), ...b.keys()]), label => ({
    label, first: a.get(label), second: b.get(label),
  }));
}
