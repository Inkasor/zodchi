import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import fs from 'node:fs';
import os from 'node:os';
import { fileURLToPath } from 'node:url';
import { compare } from './e2e-pair.mjs';

const pair = path.join(path.dirname(fileURLToPath(import.meta.url)), 'e2e-pair.mjs');
const scenario = 'gateway-wait-keys-first-missing';
// Synthetic records exercise byte mismatches which decode to the same UTF-8 text.
function fixture(root, exe) {
  const repo = path.join(root, scenario, 'repo');
  const list = path.join(repo, 'wait-keys-order.json');
  const commands = [{ program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', repo], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false }];
  const assertions = Array.from({ length: 49 }, (_, i) => ({ name: String(i), passed: true }));
  for (let i = 1; i < 25; i++) {
    const any = i % 2 === 1;
    commands.push({ program: exe, cwd: repo, argv: ['wait', any ? '--any' : '--all', '--list', list, '--keys', any ? 'present,missing1,missing2,missing3' : 'missing3,present,missing2,missing1'], code: 1, stdoutBytes: [], stderrBytes: [...Buffer.from(`${list}: no entry for '${any ? 'missing1' : 'missing3'}'`)], inputBytes: [...Buffer.from('{"jobs":[{"key":"present"}]}')], timedOut: false });
  }
  return { scenario, root, commands, assertions, verdict: 'pass' };
}
const nodeExe = path.resolve('node-exe'); const rustExe = path.resolve('rust-exe');
const a = fixture(path.resolve('node-root'), nodeExe); const b = fixture(path.resolve('rust-root'), rustExe);
compare(a, b, nodeExe, rustExe);
for (const field of ['stdoutBytes', 'stderrBytes', 'inputBytes']) {
  const left = structuredClone(a); const right = structuredClone(b);
  left.commands[1][field].push(0xff);
  right.commands[1][field].push(...Buffer.from('\uFFFD'));
  assert.throws(() => compare(left, right, nodeExe, rustExe), /bytes|stdout|stderr/);
}
const timed = structuredClone(b); timed.commands[1].timedOut = true;
assert.throws(() => compare(a, timed, nodeExe, rustExe), /timeout/);
if (process.argv.includes('--unit-only')) process.exit(0);
const run = (...args) => spawnSync(process.execPath, [pair, ...args, scenario], { encoding: 'utf8' });
const positive = run();
assert.equal(positive.status, 0, positive.stderr);
const project = path.resolve(path.dirname(pair), '..');
const target = path.resolve(process.env.CARGO_TARGET_DIR || path.join(project, 'rust', 'target'));
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-relative-bin-'));
const harness = path.join(target, 'debug', `zodchi-e2e${process.platform === 'win32' ? '.exe' : ''}`);
const standalone = spawnSync(harness, ['--bin-dir', path.relative(project, path.join(target, 'flow-check')), '--out', temp, scenario], { cwd: project, encoding: 'utf8' });
assert.equal(standalone.status, 0, standalone.stderr || standalone.error?.message);
for (const [mutation, expected] of [['order', 'step 1 argv'], ['omit', 'step count'], ['diagnostic', 'step 1 stderr'], ['cwd', 'step 1 cwd'], ['executable', 'step 1 executable']]) {
  const result = run('--mutate', mutation);
  assert.equal(result.status, 1, mutation);
  assert.ok(result.stderr.includes(expected), `${mutation}: ${result.stderr}`);
}
