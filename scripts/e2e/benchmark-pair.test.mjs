import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { compareMeasuredPair, measureLane } from './benchmark-pair.mjs';

function fixture(t) {
  const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'benchmark-pair-test-'));
  t.after(() => fs.rmSync(cwd, { recursive: true, force: true }));
  const trace = path.join(cwd, 'trace.json');
  fs.writeFileSync(trace, JSON.stringify({ verdict: 'pass', commands: [{ code: 1 }] }));
  return { cwd, out: cwd, trace, sampler: null };
}

test('unavailable OS counters stay null while the actual exit and trace are reported', async t => {
  const options = fixture(t);
  const command = [process.execPath, '-e', 'process.exit(0)'];
  const { reading } = await measureLane(command, options);
  assert.deepEqual(reading.command, command);
  assert.equal(reading.exit.code, 0);
  assert.ok(Number.isFinite(reading.elapsedMs) && reading.elapsedMs >= 0);
  assert.equal(reading.scenarioVerdict, 'pass');
  assert.equal(reading.recordedCommandCount, 1);
  assert.deepEqual(reading.os, {
    status: 'unavailable',
    reason: 'no OS sampler for this platform',
    peakSampledRssKiB: null,
    peakSampledActiveProcesses: null,
    samples: [],
  });
});

test('a lane process failure blocks the comparison even when its receipt says pass', async t => {
  const options = fixture(t);
  const node = await measureLane([process.execPath, '-e', 'process.exit(0)'], options);
  const rust = await measureLane([process.execPath, '-e', 'console.error("fixture failure"); process.exit(7)'], options);
  assert.equal(rust.reading.exit.code, 7);
  assert.equal(rust.reading.exit.signal, null);
  assert.equal(rust.reading.scenarioVerdict, 'pass');
  assert.match(fs.readFileSync(path.join(options.out, 'stderr.log'), 'utf8'), /fixture failure/);
  assert.throws(() => compareMeasuredPair({ node, rust }, {}), /rust lane did not pass \(exit 7/);
});
