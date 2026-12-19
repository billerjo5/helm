import test from 'node:test';
import assert from 'node:assert/strict';
import {
  HELP_TOPICS,
  PAGE_HINTS,
  UNRAID_INTEL_QSV_GUIDE,
  UNRAID_NVIDIA_GUIDE,
  computeSetupSteps,
  validateHelpTarget,
} from '../src/lib/help.ts';

test('validateHelpTarget accepts codec names and rejects shell metacharacters', () => {
  assert.equal(validateHelpTarget('hevc_nvenc'), null);
  assert.equal(validateHelpTarget('libx265'), null);
  assert.notEqual(validateHelpTarget(''), null);
  assert.notEqual(validateHelpTarget('libx264; id'), null);
  assert.notEqual(validateHelpTarget('../passwd'), null);
  assert.notEqual(validateHelpTarget('-version'), null);
});

test('help topics include both ffmpeg and handbrake and platform guides are populated', () => {
  assert.ok(HELP_TOPICS.some((t) => t.tool === 'ffmpeg' && t.topic === 'version'));
  assert.ok(HELP_TOPICS.some((t) => t.tool === 'handbrake' && t.topic === 'version'));
  assert.ok(UNRAID_NVIDIA_GUIDE.length >= 4);
  assert.ok(UNRAID_INTEL_QSV_GUIDE.length >= 4);
  assert.ok(PAGE_HINTS.dashboard.tips.length >= 1);
  assert.ok(PAGE_HINTS.reports.tips.length >= 1);
});

test('computeSetupSteps tracks live completion progress accurately', () => {
  const fresh = computeSetupSteps({ hasFfmpeg: true, librariesCount: 0, totalFiles: 0, totalJobs: 0 });
  assert.equal(fresh.filter((s) => s.done).length, 1);

  const active = computeSetupSteps({ hasFfmpeg: true, librariesCount: 2, totalFiles: 50, totalJobs: 3 });
  assert.equal(active.filter((s) => s.done).length, 5);
});
