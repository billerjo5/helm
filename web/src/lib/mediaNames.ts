import type { MediaFile } from '../types/helm.ts';

// Suggest edits to existing release tags only. Keep the directory, extension,
// punctuation, and substrings embedded in a title exactly as supplied.
export function suggestMediaName(file: Pick<MediaFile, 'relativePath' | 'videoCodec' | 'videoHeight' | 'audioCodecs'>,
  includeResolution: boolean, includeAudio: boolean) {
  const path = file.relativePath;
  const start = path.lastIndexOf('/') + 1;
  const end = path.lastIndexOf('.');
  if (end <= start) return path;
  const codec = file.videoCodec?.toLowerCase();
  const video = codec === 'h264' ? 'H264' : codec === 'hevc' || codec === 'h265' ? 'HEVC'
    : codec === 'av1' ? 'AV1' : codec === 'vp9' ? 'VP9' : undefined;
  const audio = file.audioCodecs.length === 1 ? file.audioCodecs[0].toUpperCase() : '';
  const height = file.videoHeight;
  const stem = path.slice(start, end).replace(
    /(?<![\p{L}\p{N}])(h\.?26[45]|x26[45]|hevc|avc|av1|vp9|\d{3,4}p|aac|ac3|eac3|opus|flac|truehd)(?![\p{L}\p{N}])/giu,
    tag => {
      if (/^\d/.test(tag)) return includeResolution && height && height > 0 ? height + 'p' : tag;
      if (/^(aac|ac3|eac3|opus|flac|truehd)$/i.test(tag)) {
        return includeAudio && /^[A-Z0-9]{1,12}$/.test(audio) ? audio : tag;
      }
      return video ?? tag;
    },
  );
  return path.slice(0, start) + stem + path.slice(end);
}
