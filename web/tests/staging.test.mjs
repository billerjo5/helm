import {test} from 'node:test';
import assert from 'node:assert/strict';
import {previewReviews, sizeComparison, submitReviews} from '../src/lib/staging.ts';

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

test('preview loads the exact selected versions across pages and refuses missing details', async () => {
  const files = Array.from({length: 201}, (_, i) => ({id: String(i), stagedAt: 'stamp-' + i}));
  const calls = [];
  const result = await previewReviews(files, async versions => {
    calls.push(Object.keys(versions).length);
    return Object.fromEntries(Object.entries(versions).map(([id, stamp]) => {
      assert.equal(stamp, 'stamp-' + id);
      return [id, {subtitlesOnly: true, files: [{name: id + '.eng.srt', action: 'replace'}]}];
    }));
  });
  assert.deepEqual(calls, [200, 1]);
  assert.equal(result['200'].files[0].name, '200.eng.srt');
  await assert.rejects(previewReviews(files, async () => ({})), /Incomplete/);
});
