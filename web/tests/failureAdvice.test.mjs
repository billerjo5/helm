import test from 'node:test';
import assert from 'node:assert/strict';
import { failureAdvice } from '../src/lib/failureAdvice.ts';

test('route common failures to a specific recovery step and retain unknown errors', () => {
  for (const [message, cause] of [
    ["Stream map '0:a:3' matches no streams.", 'Stream mapping failed'],
    ['Could not find tag for codec ass in stream #3', 'Container and codec mismatch'],
    ['Subtitle encoding currently only possible from text to text or bitmap to bitmap', 'Subtitle conversion failed'],
    ["Unknown encoder 'libx265'", 'Encoder unavailable'],
    ["Unknown decoder 'dca'", 'Decoder unavailable'],
    ['Invalid encoder type for audio', 'Wrong encoder type'],
    ["Unrecognized option 'foo'", 'Unknown FFmpeg option'],
    ['Error setting option crf to value 999', 'Invalid option value'],
    ['Unable to choose a suitable output format for out', 'Invalid output name or format'],
    ['[h264_nvenc] OpenEncodeSessionEx failed', 'NVIDIA encoder unavailable'],
    ['[hevc_nvenc] InitializeEncoder failed: invalid param', 'Unsupported NVENC settings'],
    ['Error initializing an MFX session', 'Intel or AMD acceleration failed'],
    ['Impossible to convert between the formats supported by filters', 'GPU pixel format mismatch'],
    ['error while loading shared libraries: libva.so', 'Missing runtime library'],
    ['open /out: Permission denied', 'Access denied'],
    ['No space left on device', 'Storage is full'],
    ['No video streams found', 'No video stream'],
    ['moov atom not found', 'Possibly damaged or incomplete input'],
    ["Unknown decoder 'h264_cuvid'", 'Hardware decoder unavailable'],
    ['Failed setup for format cuda', 'GPU decoding failed'],
  ]) {
    const advice = failureAdvice(message);
    assert.equal(advice?.cause, cause, message);
    assert.ok(advice.remedy.length > 20);
  }
  assert.equal(failureAdvice('cancelled at user request'), null);
});
