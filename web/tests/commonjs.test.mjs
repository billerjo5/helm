import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const adapter = fileURLToPath(new URL('../../crates/helm-flow/src/commonjs.cjs', import.meta.url));

function invoke(t, script, config = {}, mock) {
  const dir = mkdtempSync(join(tmpdir(), 'helm-module-'));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const source = join(dir, 'test.mp4');
  const module = join(dir, 'module.cjs');
  writeFileSync(module, script);
  writeFileSync(source, 'original');
  // The production adapter uses node -e to pass the absolute module path as argv[1].
  return spawnSync(process.execPath, [...(mock ? ['--require', mock] : []), '-e', 'require(' + JSON.stringify(adapter) + ')', module], {
    encoding: 'utf8',
    timeout: 5000,
    input: JSON.stringify({
      file: { absPath: source, extension: 'mp4', sizeBytes: 8 },
      workingPath: source, cacheDir: dir, config, runtime: 'classic',
    }),
  });
}

test('same-size replacement with preserved modification time rejects the decision', t => {
  const result = invoke(t, `
    exports.details = () => ({Operation:'Filter'});
    exports.plugin = file => {
      const fs = require('node:fs');
      const stat = fs.statSync(file.file);
      fs.writeFileSync(file.file + '.other', 'replaced');
      fs.utimesSync(file.file + '.other', stat.atime, stat.mtime);
      fs.renameSync(file.file + '.other', file.file);
      return {processFile:true};
    };
  `);
  assert.equal(result.status, 1);
  assert.match(result.stderr, /input file changed/);
  assert.equal(result.stdout, '');
});

test('presets reach only the requested encoder, with one managed input and output', t => {
  for (const config of [
    { hb: true, preset: '-Z "Fast 1080p30" -e x265 --all-subtitles' },
    { hb: false, preset: '-map 0 -map 0:a:0 -c copy -c:a:1 aac -ac:a:1 2 -metadata:s:a:1 language=eng' },
    { hb: false, preset: '-map 0 -map -0:a -map 0:a:1 -c copy' },
  ]) {
    // This fixture checks argument handling even when HandBrakeCLI isn't installed.
    const dir = mkdtempSync(join(tmpdir(), 'helm-tools-'));
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const mock = join(dir, 'mock.cjs');
    writeFileSync(mock, `require('node:child_process').execFileSync = (tool, args) => {
      console.error(JSON.stringify({ tool, args }));
    };`);
    const result = invoke(t, `
      exports.details = () => ({Operation:'Transcode'});
      exports.plugin = (_, lib, inputs) => ({
        processFile:true, container:'.mkv', handBrakeMode:inputs.hb,
        FFmpegMode:!inputs.hb, preset:inputs.preset,
      });
    `, config, mock);
    assert.equal(result.status, 0, result.stderr);
    const { tool, args } = JSON.parse(result.stderr);
    assert.equal(tool, config.hb ? 'HandBrakeCLI' : 'ffmpeg');
    assert.equal(args.filter(v => v === '-i').length, 1);
    assert.equal(args.filter(v => v.endsWith('output.mkv')).length, 1);
    if (config.hb) assert.equal(args[args.indexOf('-Z') + 1], 'Fast 1080p30');
  }
});
