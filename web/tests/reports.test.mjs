import test from 'node:test';
import assert from 'node:assert/strict';
import { cancellationTargets, requestCancellations, formatJobDuration, parseJobHash, parseJobSteps } from '../src/lib/reports.ts';

test('formatJobDuration computes seconds, minutes, hours and handles active jobs', () => {
  assert.equal(formatJobDuration('2026-06-15T10:00:00Z', null), 'In progress');
  assert.equal(formatJobDuration('2026-06-15T10:00:00Z', '2026-06-15T10:00:12.500Z'), '12.5s');
  assert.equal(formatJobDuration('2026-06-15T10:00:00Z', '2026-06-15T10:03:05Z'), '3m 5s');
  assert.equal(formatJobDuration('2026-06-15T10:00:00Z', '2026-06-15T12:15:00Z'), '2h 15m');
});

test('parseJobSteps groups runner commands and helm markers with node and slot metadata', () => {
  const log = [
    '[helm] Starting transcode on node=gpu-box-1 slot=gpu',
    '$ ffmpeg -i clip.mkv -c:v hevc_nvenc out.mkv',
    'frame=100 fps=60',
    '[helm] Verifying output integrity',
    'ok',
  ].join('\n');
  const steps = parseJobSteps(log, { nodeId: 'embedded-local', workerSlot: 'cpu', jobType: 'transcode' });
  assert.equal(steps.length, 3);
  assert.equal(steps[0].nodeId, 'gpu-box-1');
  assert.equal(steps[0].workerSlot, 'gpu');
  assert.equal(steps[1].label, 'Runner Command');
  assert.match(steps[1].command, /ffmpeg -i clip\.mkv/);
  assert.equal(steps[2].label, 'Verifying output integrity');
});

test('parseJobHash extracts valid job UUIDs only', () => {
  const id = '12345678-1234-4123-8123-123456789abc';
  assert.equal(parseJobHash(`#job/${id}`), id);
  assert.equal(parseJobHash('#job/not-a-uuid'), null);
  assert.equal(parseJobHash('#performance?range=7d'), null);
});

test('cancellation uses only confirmed running IDs and reports races and failures independently', async () => {
  const jobs = ['a','b','c','d'].map(id => ({id,status:id === 'd' ? 'completed' : 'running'}));
  const snapshot = cancellationTargets(jobs);
  jobs[0].id = 'replacement';
  const sent = [];
  const result = await requestCancellations(snapshot.map(j => j.id), async id => {
    sent.push(id);
    if (id === 'b') throw new Error('offline');
    return {cancelled:id === 'a'};
  });
  assert.deepEqual(sent,['a','b','c']);
  assert.deepEqual(result,{requested:1,unsignalled:['c'],failed:['b']});
});
