// Installed modules are trusted code with worker account privileges. Arguments supplied
// through Flow inputs are data. Never concatenate them into a shell command.
const fs = require('node:fs');
const path = require('node:path');
const { execFileSync } = require('node:child_process');

// Include file identity and nanosecond change time. A rename can preserve both
// length and modification time. Synthetic editor fixtures have no on-disk source.
function stamp(name) {
  const stat = fs.statSync(name, { bigint: true, throwIfNoEntry: false });
  return stat && [stat.dev, stat.ino, stat.size, stat.mtimeNs, stat.ctimeNs].join('/');
}

function media(file, name) {
  const stat = fs.statSync(name, { throwIfNoEntry: false });
  const height = file.videoHeight;
  const resolution = [2160, 1440, 1080, 720, 576, 480].find(h => height >= h);
  return {
    ...file, _id: name, file: name, fileName: path.basename(name),
    container: file.extension, file_size: file.sizeBytes / (1024 * 1024),
    video_codec_name: file.videoCodec, video_width: file.videoWidth, video_height: height,
    video_resolution: resolution ? resolution + 'p' : undefined,
    bitrate: file.bitrateBps, duration: file.durationSecs,
    mtimeMs: stat?.mtimeMs, createdAtMs: stat?.birthtimeMs,
    ffProbeData: file.ffProbeData,
  };
}

function resolveInputs(specs, config) {
  const inputs = { ...config };
  for (const spec of specs ?? []) {
    if (typeof spec?.name !== 'string' || !spec.name || ['__proto__', 'constructor', 'prototype'].includes(spec.name)) {
      throw new Error('Each input must have a valid name');
    }
    const key = spec.name;
    if (!Object.hasOwn(inputs, key)) inputs[key] = spec.defaultValue;
    const value = inputs[key];
    if (value == null || value === '') {
      if (spec.required) throw new Error('Missing required input ' + key);
      continue;
    }
    const options = spec.inputUI?.options ?? spec.options;
    if (Array.isArray(options) && options.length && !options.some(o => (o?.value ?? o) === value)) {
      throw new Error('Invalid option for ' + key);
    }
    if (spec.type === 'number' && !Number.isFinite(Number(value))) throw new Error('Invalid number for ' + key);
    if (spec.type === 'boolean' && ![true, false, 'true', 'false'].includes(value)) throw new Error('Invalid boolean for ' + key);
  }
  return inputs;
}

function splitArgs(text) {
  const args = [];
  let quote = '', token = '', pending = false;
  for (const c of text.trim()) {
    if (quote) {
      if (c === quote) quote = '';
      else token += c;
    } else if (c === '"' || c === "'") {
      quote = c;
      pending = true;
    } else if (/\s/.test(c)) {
      if (token || pending) args.push(token);
      token = '';
      pending = false;
    } else token += c;
  }
  if (quote) throw new Error('Unclosed preset quote');
  if (token || pending) args.push(token);
  return args;
}

// Permit only known option/value pairs and flags. Additional positional paths,
// inputs, complex filters, output switches and encoder file options are refused.
const ffFlags = new Set(['-an', '-sn', '-dn', '-vn', '-shortest', '-bitexact']);
const ffOptions = /^-(?:map|map_metadata|map_chapters|movflags|threads|loglevel|fflags|probesize|analyzeduration|r|codec|c|vcodec|acodec|b|crf|cq|q|preset|profile|level|tune|pix_fmt|ac|ar|disposition|metadata|maxrate|bufsize|tag|strict)(?::[a-z0-9]+)*$/;
const hbFlags = new Set(['--all-subtitles', '--all-audio', '--markers', '-m', '--subtitle-default', '--optimize']);
const hbOptions = /^(-Z|--preset|-e|--encoder|-q|--quality|-b|--vb|--encoder-preset|--encoder-profile|--encoder-level|--encoder-tune|-a|--audio|-E|--aencoder|-B|--ab|-6|--mixdown|-s|--subtitle|--audio-lang-list|--subtitle-lang-list|-f|--format)$/;
function options(raw, hb) {
  const args = splitArgs(raw);
  for (let i = 0; i < args.length; i++) {
    const key = args[i];
    if ((hb ? hbFlags : ffFlags).has(key)) continue;
    if (!(hb ? hbOptions : ffOptions).test(key) || ++i >= args.length || /^-[a-z-]/i.test(args[i])) {
      throw new Error('Unsupported or incomplete encoder option ' + key);
    }
  }
  return args;
}

function encode(result, input, file) {
  const hb = result.handBrakeMode === true;
  if (hb === (result.FFmpegMode === true)) throw new Error('Select exactly one encoder');
  const extension = (result.container || file.container).replace(/^\./, '');
  if (!/^[a-z0-9]{1,10}$/i.test(extension)) throw new Error('Invalid output container');
  const dest = path.join(input.cacheDir, 'output.' + extension);
  if (typeof result.preset !== 'string' || !result.preset.trim()) throw new Error('Missing encoder preset');
  const parts = result.preset.split('<io>');
  if (parts.length > (hb ? 1 : 2)) throw new Error('Invalid encoder input separator');
  const pre = parts.length === 2 ? options(parts.shift(), false) : [];
  if (pre.some((x, i) => !(i % 2) && !['-threads','-loglevel','-fflags','-probesize','-analyzeduration'].includes(x))) {
    throw new Error('Unsupported pre-input option');
  }
  const post = options(parts[0], hb);
  const args = hb
    ? ['-i', input.workingPath, '-o', dest, ...post]
    : ['-nostdin', '-n', '-hide_banner', ...pre, '-i', input.workingPath, ...post, dest];
  execFileSync(hb ? 'HandBrakeCLI' : 'ffmpeg', args, { stdio: ['ignore', 'ignore', 'inherit'] });
  return dest;
}

async function invoke(input) {
  const mod = require(process.argv[1]);
  if (typeof mod.details !== 'function' || typeof mod.plugin !== 'function') {
    throw new Error('Expected CommonJS details() and plugin() exports');
  }
  const details = await mod.details();
  if (!details || typeof details !== 'object' || Array.isArray(details)) throw new Error('Invalid plugin details');
  if (input.describe) return { branch: 'pass', variables: { metadata: details } };
  const classic = input.runtime === 'classic';
  const host = input.host ?? {};
  const original = media(input.file, input.file.absPath);
  const file = media(host.workingFile ?? input.file, input.workingPath);
  const inputs = resolveInputs(classic ? details.Inputs : details.inputs, input.config);
  const library = host.library ?? {};
  const jobLog = text => console.error(String(text));
  const updateWorker = update => {
    const pct = Number(update?.percentage ?? update?.progress ?? update);
    if (Number.isFinite(pct) && pct >= 0 && pct <= 100) jobLog('HELM_PROGRESS ' + pct);
    if (update?.text) jobLog(update.text);
  };
  const variables = { ...input.variables };
  const args = {
    ...host, inputFileObj: file, originalLibraryFile: original, inputs, variables,
    librarySettings: library, libraryVariables: library.variables ?? {},
    nodeVariables: host.node ?? {}, globalVariables: host.globalVariables ?? {},
    ffmpegPath: 'ffmpeg', handbrakePath: 'HandBrakeCLI', ffprobePath: 'ffprobe',
    homePath: input.cacheDir, workDir: input.cacheDir, cacheDir: input.cacheDir,
    jobLog, updateWorker, deps: { fs, path }, require,
    scanIndividualFile: async arg => {
      const name = fs.realpathSync(arg?.file ?? arg?.path ?? arg);
      if (name !== input.workingPath && name !== input.file.absPath && !name.startsWith(input.cacheDir + path.sep)) {
        throw new Error('Probe target is outside the job');
      }
      const probe = JSON.parse(execFileSync('ffprobe', ['-v', 'error', '-show_streams', '-show_format', '-show_chapters', '-of', 'json', name], { maxBuffer: 16 * 1024 * 1024 }));
      return media({ extension: path.extname(name).slice(1), sizeBytes: fs.statSync(name).size, ffProbeData: probe }, name);
    },
  };
  if (!classic) {
    const result = await mod.plugin(args);
    const n = result?.outputNumber;
    if (!Number.isInteger(n) || n < 1 || n > 8 || (details.outputs?.length && !details.outputs.some(o => Number(o.number) === n))) {
      throw new Error('Invalid or undeclared Flow output number');
    }
    const returned = result.outputFileObj?._id ?? result.outputFileObj?.file ?? input.workingPath;
    const state = result.variables ?? variables;
    if (typeof state !== 'object' || Array.isArray(state)) throw new Error('Invalid Flow variables');
    return { branch: String(n), variables: state, newWorkingPath: returned === input.workingPath ? null : returned };
  }
  const operation = String(details.Operation).toLowerCase();
  if (!['filter','transcode','remux'].includes(operation)) throw new Error('Unsupported Classic operation');
  const result = await mod.plugin(file, library, inputs, args);
  if (typeof result?.processFile !== 'boolean') throw new Error('Expected a boolean processFile decision');
  if (result.newWorkingPath || result.reQueueAfter) throw new Error('Unsupported output or requeue request');
  if (operation === 'filter' && (result.preset || result.FFmpegMode || result.handBrakeMode
      || result.container && result.container !== '.' + file.container)) throw new Error('Classic filter requested encoding');
  const output = result.processFile && operation !== 'filter' ? encode(result, input, file) : null;
  return {
    branch: result.processFile ? 'pass' : 'alt', message: String(result.infoLog ?? '').trim(),
    newWorkingPath: output, variables,
  };
}

console.log = console.info = console.debug = console.error;
const input = JSON.parse(fs.readFileSync(0, 'utf8'));
const sources = input.describe ? [] : [...new Set([input.file.absPath, input.workingPath])];
const stamps = sources.map(stamp);
invoke(input)
  .then(result => {
    if (sources.some((name, i) => stamp(name) !== stamps[i])) {
      throw new Error('An input file changed during plugin execution');
    }
    process.stdout.write(JSON.stringify(result));
  })
  .catch(error => {
    console.error(error.message ?? error);
    process.exitCode = 1;
  });
