import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  normalizeBasePath,
  joinBasePath,
  isVersionMismatch,
} from '../src/lib/runtime.ts';

test('normalizes nested base paths and builds prefixed API and health URLs', () => {
  assert.equal(normalizeBasePath(''), '');
  assert.equal(normalizeBasePath('/'), '');
  assert.equal(normalizeBasePath('media/tools/'), '/media/tools');
  assert.equal(normalizeBasePath('/media/tools///'), '/media/tools');

  assert.equal(joinBasePath('', '/api/v1/dashboard'), '/api/v1/dashboard');
  assert.equal(joinBasePath('/media/tools', '/api/v1/dashboard'), '/media/tools/api/v1/dashboard');
  assert.equal(joinBasePath('/media/tools/', '/health'), '/media/tools/health');
  assert.equal(joinBasePath('media/tools', 'api/v1/events'), '/media/tools/api/v1/events');
});

test('detects server and web console version mismatch cleanly', () => {
  assert.equal(isVersionMismatch('0.1.0', '0.1.0'), false);
  assert.equal(isVersionMismatch('v0.1.0', '0.1.0'), false);
  assert.equal(isVersionMismatch('0.2.0', '0.1.0'), true);
  assert.equal(isVersionMismatch(undefined, '0.1.0'), false);
});
