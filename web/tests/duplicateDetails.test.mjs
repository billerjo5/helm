import test from 'node:test';
import assert from 'node:assert/strict';
import { compareTracks } from '../src/lib/duplicateDetails.ts';

const sub = language => ({codec_type:'subtitle', codec_name:'subrip', tags:{language}, disposition:{forced:1}});
const file = (...streams) => ({audioCodecs:[], subtitleCodecs:['subrip'], probeJson:{streams}});
test('isolates a single differing tag on the second subtitle stream', () => {
  const rows = compareTracks(file(sub('eng'),sub('spa')),file(sub('eng'),sub('jpn')));
  assert.deepEqual(rows.filter(row => row.first !== row.second), [
    {label:'subtitle 2 · tag · language', first:'spa', second:'jpn'},
  ]);
});
test('reports tracks present only on the right and handles missing probe details', () => {
  const rows = compareTracks({...file(),probeJson:null},file(sub('eng')));
  assert.deepEqual(rows.find(r => r.label.endsWith('flag · forced')),
    {label:'subtitle 1 · flag · forced', first:undefined, second:'1'});
});
