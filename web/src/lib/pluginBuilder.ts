export type FilterRow = {
  field: 'codec' | 'resolution' | 'minGB' | 'maxGB' | 'createdDays' | 'modifiedDays';
  exclude: boolean;
  value: string;
};
export type Action = 'filter' | 'remux' | 'handbrake' | 'handbrakeCustom' | 'ffmpeg' | 'allAudio' | 'addAudio' | 'oneAudio';
export interface PluginPlan {
  medium: 'Video' | 'Audio';
  filters: FilterRow[];
  action: Action;
  container: string;
  preset: string;
  encoder: string;
  subtitles: boolean;
  arguments: string;
  codec: string;
  language: string;
  channels: number;
}

export function buildSource(plan: PluginPlan) {
  const { medium, filters, action, container, codec, language, channels, encoder } = plan;
  if (!/^[a-z0-9]{1,10}$/i.test(container)) throw new Error('Check the output extension.');
  if (!/^[a-z0-9_]+$/i.test(codec) || !/^[a-z]{3}$/i.test(language) ||
      ![1, 2, 6, 8].includes(channels) || !/^[a-z0-9_]*$/i.test(encoder)) {
    throw new Error('Check encoder, channels and three-letter language code.');
  }
  for (const filter of filters) {
    if (!filter.value.trim() || (!['codec', 'resolution'].includes(filter.field) &&
        (!Number.isFinite(Number(filter.value)) || Number(filter.value) < 0))) {
      throw new Error('Filters need a list or a nonnegative number.');
    }
  }
  if (['ffmpeg', 'handbrakeCustom'].includes(action) && !plan.arguments.trim()) throw new Error('Add encoder arguments.');
  const operation = action === 'filter' ? 'Filter' : action === 'remux' ? 'Remux' : 'Transcode';
  const details = { Operation: operation, Type: medium, Stage: 'Pre-processing', Version: '1.0', Inputs: [] };
  return 'const plan = ' + JSON.stringify(plan, null, 2) + ';\nexports.details = () => (' +
    JSON.stringify(details) + ');\n' + String.raw`
exports.plugin = file => {
  const skip = infoLog => ({processFile: false, infoLog});
  const audio = (file.ffProbeData?.streams || []).filter(s => s.codec_type === 'audio');
  const isVideo = !!file.video_codec_name;
  if ((plan.medium === 'Video') !== isVideo) return skip('Media type does not match');
  for (const rule of plan.filters) {
    const list = rule.value.toLowerCase().split(',').map(s => s.trim()).filter(Boolean);
    const n = Number(rule.value);
    const size = file.file_size * 1048576 / 1e9;
    let match;
    switch (rule.field) {
      case 'codec': match = (isVideo ? [file.video_codec_name] : audio.map(s => s.codec_name)).some(c => list.includes(c)); break;
      case 'resolution': match = list.includes(file.video_resolution); break;
      case 'minGB': match = size >= n; break;
      case 'maxGB': match = size <= n; break;
      case 'createdDays':
      case 'modifiedDays': {
        const stamp = rule.field === 'createdDays' ? file.createdAtMs : file.mtimeMs;
        if (!stamp) throw new Error('Missing timestamp for age filter');
        match = Date.now() - stamp >= n * 86400000;
        break;
      }
      default: throw new Error('Unknown filter');
    }
    if (match === rule.exclude) return skip('Filtered by ' + rule.field);
  }
  if (plan.action === 'filter') return {processFile: true, infoLog: 'All filters matched'};
  const hb = plan.action.startsWith('handbrake');
  let preset = plan.arguments;
  const copy = '<io>-map 0 -c copy';
  if (plan.action === 'remux') {
    if (file.container === plan.container) return skip('Already in target container');
    preset = copy;
  } else if (plan.action === 'handbrake') {
    preset = '-Z ' + JSON.stringify(plan.preset) + (plan.encoder ? ' -e ' + plan.encoder : '') +
      (plan.subtitles ? ' --all-subtitles' : '');
  } else if (['allAudio', 'addAudio', 'oneAudio'].includes(plan.action)) {
    if (!audio.length) return skip('No audio stream');
    const lang = s => (s.tags?.language || 'und').toLowerCase();
    const target = plan.language.toLowerCase();
    const match = s => lang(s) === target && s.codec_name === plan.codec && s.channels === plan.channels;
    const best = predicate => audio.reduce((best, s, i) => predicate(s) &&
      (best < 0 || s.channels > audio[best].channels) ? i : best, -1);
    let index = best(match);
    if (plan.action === 'allAudio') {
      preset = copy + ' -c:a ' + plan.codec;
    } else {
      if (index >= 0 && plan.action === 'addAudio') return skip('Requested track exists');
      if (index < 0) index = best(s => lang(s) === target);
      if (index < 0) index = best(s => lang(s) === 'und');
      if (index < 0) return skip('No matching or untagged audio source');
      const add = plan.action === 'addAudio';
      const out = add ? audio.length : 0;
      preset = '<io>-map 0 ' + (add ? '' : '-map -0:a ') + '-map 0:a:' + index + ' -c copy';
      if (!match(audio[index])) preset += ' -c:a:' + out + ' ' + plan.codec + ' -ac:a:' + out +
        ' ' + plan.channels + ' -metadata:s:a:' + out + ' language=' + target;
    }
  }
  return {processFile: true, container: '.' + plan.container, preset, FFmpegMode: !hb, handBrakeMode: hb};
};
`;
}
