import {test} from 'node:test';
import assert from 'node:assert/strict';
import {suggestMediaName} from '../src/lib/mediaNames.ts';

const file = {relativePath:'AVC/ShowX264.ÉAVC.720p.H.264.AAC.mkv', videoCodec:'hevc', videoHeight:1080, audioCodecs:['opus']};
test('change only standalone media tokens in the filename', () => {
  assert.equal(suggestMediaName(file,false,false),'AVC/ShowX264.ÉAVC.720p.HEVC.AAC.mkv');
  assert.equal(suggestMediaName(file,true,true),'AVC/ShowX264.ÉAVC.1080p.HEVC.OPUS.mkv');
});
test('preserve ambiguous audio tags and missing or unknown metadata', () => {
  const multi={...file, audioCodecs:['aac','opus'],videoCodec:null,videoHeight:null};
  assert.equal(suggestMediaName(multi,true,true),file.relativePath);
  assert.equal(suggestMediaName({...file,relativePath:'Movie.mkv'},true,true),'Movie.mkv');
});
