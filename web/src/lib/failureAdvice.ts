// Specific failures precede generic device and decoder errors. Never infer a
// corrupt source from an unknown error, a failed mount or a missing decoder.
type Rule = [RegExp, string, string];
const rules: Rule[] = [
  [/no space left on device|disk (?:is )?full|disk quota exceeded|insufficient disk space/i,
    'Storage is full', 'Check free space and quota on both the cache and output volumes before retrying.'],
  [/permission denied|operation not permitted|access is denied|read-only file system/i,
    'Access denied', 'Check the worker account’s read access to the source and write access to the cache and destination.'],
  [/error while loading shared libraries|cannot open shared object file|library not loaded:|(?:failed to|cannot) load (?:lib(?!nvcuvid)\S+|nvencodeapi)/i,
    'Missing runtime library', 'Check the named library and its dependencies inside the worker environment.'],
  [/stream map .*matches no streams|invalid stream specifier|matches no streams|unable to map stream/i,
    'Stream mapping failed', 'Compare the selected track index or language with the input streams. Mark a track optional only if it may be absent.'],
  [/subtitle encoding currently only possible|bitmap to text|cannot convert .*subtitle|subtitle conversion|only text to text/i,
    'Subtitle conversion failed', 'Check for bitmap subtitles. Preserve them in a compatible container or convert them with OCR first.'],
  [/could not find tag for codec|codec .*not (?:currently )?supported in container|muxer does not support|not compatible with output codec/i,
    'Container and codec mismatch', 'Check the named stream. Choose a compatible container or encode that track to a supported format.'],
  [/invalid encoder type|encoder type .*mismatch|incorrect codec type|is not an? (video|audio|subtitle) encoder/i,
    'Wrong encoder type', 'Match each audio, video and subtitle codec option to its stream type.'],
  [/unknown (?:option|argument)|unrecognized option|option .*not found|option not found/i,
    'Unknown FFmpeg option', 'Check spelling and support in the worker’s FFmpeg build. Check whether the option belongs before or after the input.'],
  [/error setting option|unable to parse option value|value .*out of range|invalid value for|error applying option/i,
    'Invalid option value', 'Check the reported setting against the encoder’s allowed values and units.'],
  [/unable to (?:choose|find) a suitable output format|invalid output (?:file ?name|path)|output file .*same as input/i,
    'Invalid output name or format', 'Check the filename extension, muxer and output directory. Use a separate destination for generated media.'],
  [/cannot init cuda|cuinit.*failed|cuda_error_no_device|no (?:nvenc )?capable devices found|driver does not support the required nvenc|openencodesessionex failed/i,
    'NVIDIA encoder unavailable', 'Verify driver compatibility, GPU visibility and available encoding sessions on the selected worker.'],
  [/initializeencoder failed|nvenc.*(?:invalid param|unsupported|not supported|invalid preset|incompatible)|(?:10 bit|b frames?).*not supported.*nvenc/i,
    'Unsupported NVENC settings', 'Check the GPU’s supported codec, profile, bit depth, resolution and preset. Test the encoder with defaults.'],
  [/failed to (?:initialise|initialize|open) (?:vaapi|a va display|mfx|vpl)|no va display|vaapi.*(?:failed|unsupported)|qsv.*(?:failed|unsupported)|amf.*failed|error initializing an mfx session/i,
    'Intel or AMD acceleration failed', 'Verify render device access and VAAPI, QSV or AMF driver support on this worker.'],
  [/impossible to convert between the formats|invalid output format .*hwframe|hwupload.*(?:required|failed)|hwdownload.*failed/i,
    'GPU pixel format mismatch', 'Check the filter chain’s pixel formats and the upload or download step where frames move between CPU and GPU.'],
  [/no device available for decoder|unknown decoder .*_(?:cuvid|qsv)|hardware decoder .*not available|cannot load libnvcuvid/i,
    'Hardware decoder unavailable', 'Check hardware decode support for this codec and bit depth. Test software decoding with the same input.'],
  [/failed setup for format|hardware accelerator failed|hardware decoding .*fail|cuvid.*(?:decode|failed)|hwaccel .*failed/i,
    'GPU decoding failed', 'Try software decode on a copy. Check the worker driver and available GPU memory before retrying hardware decode.'],
  [/unknown encoder|encoder .*not found|encoder .*not available|requested encoder .*not enabled/i,
    'Encoder unavailable', 'Check the worker’s encoder list and select an installed encoder or route to a capable worker.'],
  [/unknown decoder|decoder .*not found|decoder .*not available|decoding requested, but no decoder/i,
    'Decoder unavailable', 'Check the input codec and verify the worker’s FFmpeg build includes its decoder.'],
  [/no video (?:stream|track|found)|does not contain any video|video stream .*not found/i,
    'No video stream', 'Inspect the source streams. Use an audio-only policy for audio files and exclude unrelated sidecars.'],
  [/moov atom not found|invalid data found when processing input|corrupt(?:ed)? (?:input|packet|frame)|file ended prematurely|truncated (?:file|input)/i,
    'Possibly damaged or incomplete input', 'Confirm the transfer finished and run a health check on a copy before changing the original.'],
];

export function failureAdvice(message: string) {
  const rule = rules.find(([pattern]) => pattern.test(message));
  return rule ? {cause: rule[1], remedy: rule[2]} : null;
}
