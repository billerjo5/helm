// Invoked by the existing plugin runner for explicitly installed, trusted CommonJS filters.
// Just like a native Node plugin, this process has the worker account's permissions.
const fs = require('node:fs');

async function run() {
  const input = JSON.parse(fs.readFileSync(0, 'utf8'));
  // Keep ordinary plugin logging separate from the one JSON protocol frame.
  console.log = console.info = console.debug = console.error;
  const mod = require(process.argv[1]);
  if (typeof mod.details !== 'function' || typeof mod.plugin !== 'function') {
    throw new Error('Expected CommonJS details() and plugin() exports');
  }
  const details = await mod.details();
  if (details?.Operation !== 'Filter') {
    throw new Error('Only Classic filters with Operation "Filter" are supported');
  }
  const defaults = Object.create(null);
  for (const spec of details.Inputs ?? []) {
    if (!spec || typeof spec.name !== 'string' || !spec.name) {
      throw new Error('Each Classic input needs a name');
    }
    defaults[spec.name] = spec.defaultValue;
  }
  const f = input.file;
  if (input.workingPath !== f.absPath) {
    throw new Error('Place Classic filters before working-file changes so metadata matches the input');
  }
  const file = {
    _id: f.absPath, file: f.absPath, fileName: f.fileName,
    container: f.extension, file_size: f.sizeBytes / (1024 * 1024),
    video_codec_name: f.videoCodec, video_width: f.videoWidth, video_height: f.videoHeight,
    bitrate: f.bitrateBps, duration: f.durationSecs, ffProbeData: f.ffProbeData,
  };
  const result = await mod.plugin(file, {}, { ...defaults, ...input.config }, {});
  if (typeof result?.processFile !== 'boolean') {
    throw new Error('Classic filter must return a boolean processFile decision');
  }
  if (result.preset || result.handBrakeMode || result.FFmpegMode || result.reQueueAfter
      || result.newWorkingPath || result.container && result.container !== '.' + f.extension) {
    throw new Error('Classic filters cannot request encoding, output changes or requeue');
  }
  process.stdout.write(JSON.stringify({
    branch: result.processFile ? 'pass' : 'alt',
    message: String(result.infoLog ?? '').trim(),
  }));
}

run().catch(error => {
  console.error(error.message ?? error);
  process.exitCode = 1;
});
