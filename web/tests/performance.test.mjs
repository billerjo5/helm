import test from 'node:test';
import assert from 'node:assert/strict';
import { readFilters, queryString, performanceCsv } from '../src/lib/performance.ts';

test('performance links round trip filters and ignore unknown options', () => {
  const settings = {range:'180d', groupBy:'jobType', jobType:'health_check', libraryId:'a & b',nodeId:'n/1',limit:'50'};
  assert.deepEqual(readFilters('#performance?' + queryString(settings)),settings);
  assert.deepEqual(readFilters('#performance?range=other&limit=-1&groupBy=constructor'),readFilters(''));
  assert.doesNotMatch(queryString(readFilters('')), /libraryId|nodeId|jobType/);
});
test('exports align fields by header, quote names and neutralize spreadsheet formulas', () => {
  const report = {from:'start',until:'end',current:{jobs:0,meanSecs:null},
    groups:[{id:'1',name:' =SUM(1,2)"',metrics:{meanSecs:null,jobs:2}}]};
  assert.equal(performanceCsv(report).split('\r\n')[1], '"start","end","1","\' =SUM(1,2)""",2,');
});
