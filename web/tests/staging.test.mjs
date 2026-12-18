import {test} from 'node:test';
import assert from 'node:assert/strict';
import {sizeComparison, submitReviews} from '../src/lib/staging.ts';

test('review more than 200 exact versions and retain failures', async () => {
  const files = Array.from({length: 413}, (_, i) => ({id:String(i), stagedAt:'candidate-' + i}));
  const calls = [];
  const results = await submitReviews(files, async versions => {
    calls.push(Object.keys(versions).length);
    return {results:Object.entries(versions).map(([fileId, stamp]) => {
      assert.equal(stamp,'candidate-' + fileId);
      return {fileId, ok:fileId!=='200'};
    })};
  }, () => {});
  assert.deepEqual(calls, [200,200,13]);
  assert.equal(results.length,413);
  assert.equal(results[200].ok,false);
});

test('show exact signed delta and handle empty original', () => {
  assert.equal(sizeComparison(400,300),'75.00% of original · -100 bytes');
  assert.equal(sizeComparison(0,100),'+100 bytes');
});
