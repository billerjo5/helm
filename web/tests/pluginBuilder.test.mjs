import { test } from 'node:test';
import assert from 'node:assert/strict';
import { runInNewContext } from 'node:vm';
import { buildSource } from '../src/lib/pluginBuilder.ts';

const initial = { medium: 'Video', filters: [], action: 'filter', container: 'mkv',
  encoder: '', preset: 'Fast 1080p30', subtitles: true, arguments: '', codec: 'aac', channels: 2, language: 'eng' };
function generate(params) {
  const exports = {};
  runInNewContext(buildSource({ ...initial, ...params }), { exports }, {timeout: 2000});
  return exports;
}
const input = {video_codec_name: 'h264', video_resolution: '1080p', file_size: 1024, container:'mkv'};
test('builder combines exclusions, resolution and decimal GB filters', () => {
  const { details, plugin } = generate({ filters: [
    { field: 'codec', exclude: true, value: 'av1, hevc' },
    { field: 'resolution', exclude: false, value: '1080p, 720p' },
    { field: 'minGB', exclude: false, value: '1.05' },
  ]});
  assert.equal(details().Operation, 'Filter');
  assert.equal(plugin(input).processFile, true);
  for (const patch of [{ video_codec_name: 'av1' }, {video_resolution: '480p'}, {file_size: 100}]) {
    assert.equal(plugin({...input,...patch}).processFile, false);
  }
  assert.throws(() => generate({language:'xx;'}));
});
test('audio actions choose a matching language or the best untagged stream', () => {
  const audio = (language, channels) => ({codec_type:'audio',codec_name:'aac',tags:{language},channels});
  const file = { ...input, ffProbeData:{streams:[audio('fra',6),audio('und',2),audio('und',6)]} };
  const add = generate({action:'addAudio'}).plugin;
  assert.match(add(file).preset, /-map 0:a:2 -c copy -c:a:3 aac -ac:a:3 2 -metadata:s:a:3 language=eng/);
  file.ffProbeData.streams.push(audio('eng',2));
  assert.equal(add(file).processFile,false);
  assert.match(generate({action:'oneAudio'}).plugin(file).preset, /-map -0:a -map 0:a:3 -c copy$/);
  assert.match(generate({action:'allAudio'}).plugin(file).preset, /-c:a aac$/);
});
test('remux is conditional and HandBrake presets retain independent options', () => {
  const remux = generate({action:'remux'}).plugin;
  assert.equal(remux(input).processFile,false);
  assert.equal(remux({...input,container:'mp4'}).preset,'<io>-map 0 -c copy');
  const hb = generate({action:'handbrake',encoder:'x265'}).plugin(input);
  assert.equal(hb.preset, '-Z "Fast 1080p30" -e x265 --all-subtitles');
  assert.equal(hb.handBrakeMode,true);
});
