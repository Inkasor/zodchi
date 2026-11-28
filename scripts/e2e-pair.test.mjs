import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import path from 'node:path';
import fs from 'node:fs';
import os from 'node:os';
import { fileURLToPath } from 'node:url';
import { buildHarness, compare } from './e2e-pair.mjs';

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
for (const name of ['cli-status', 'cli-submit-pipe', 'gateway-batch-submit', 'gateway-wait-many', 'cli-parallel-jobs']) {
  const record = (root, exe) => {
    const repo = path.join(root, name, 'repo');
    return { scenario: name, root, verdict: 'pass', assertions: [{ name: 'checked', passed: true }], commands: [
      { program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', repo], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false },
      { program: exe, cwd: repo, argv: ['wait', '--key', 'a'], code: 0, stdoutBytes: [...Buffer.from('{"elapsedSeconds":2,"key":"a"}')], stderrBytes: [], inputBytes: [...Buffer.from('{"jobs":[]}')], timedOut: false },
    ] };
  };
  const left = record(path.resolve('node-root'), nodeExe), right = record(path.resolve('rust-root'), rustExe);
  right.commands[1].stdoutBytes = [...Buffer.from('{"elapsedSeconds":2,"key":"a"}')];
  compare(left, right, nodeExe, rustExe);
  const timestampLeft = structuredClone(left), timestampRight = structuredClone(right);
  timestampLeft.commands[1].stdoutBytes = [...Buffer.from('{"job":{"createdAt":"2026-11-28T18:58:49.123Z","key":"a"}}')];
  timestampRight.commands[1].stdoutBytes = [...Buffer.from('{"job":{"createdAt":"2027-01-02T03:04:05.678Z","key":"a"}}')];
  compare(timestampLeft, timestampRight, nodeExe, rustExe);
  timestampRight.commands[1].stdoutBytes = [...Buffer.from('{"job":{"createdAt":"2027-01-02T03:04:05.678Z","key":"b"}}')];
  assert.throws(() => compare(timestampLeft, timestampRight, nodeExe, rustExe), /stdout/);
  for (const mutate of [
    r => { r.commands[1].argv[0] = 'submit'; },
    r => { r.commands[1].cwd = r.root; },
    r => { r.commands[1].program = 'other'; },
    r => { r.commands[1].code = 1; },
    r => { r.commands[1].timedOut = true; },
    r => { r.commands[1].inputBytes.push(32); },
    r => { r.commands[1].stdoutBytes.push(255); },
    r => { r.commands[1].stderrBytes.push(255); },
    r => { r.commands.pop(); },
    r => { r.assertions.pop(); },
  ]) {
    const changed = structuredClone(right); mutate(changed);
    assert.throws(() => compare(left, changed, nodeExe, rustExe), undefined, name);
  }
}
{
  const make = (root, exe, states) => {
    const repo = path.join(root, 'gateway-batch-submit', 'repo');
    return { scenario: 'gateway-batch-submit', root, verdict: 'pass', assertions: [{ name: 'checked', passed: true }], commands: [
      { program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', repo], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false },
      { program: exe, cwd: repo, argv: ['submit', '--list', path.join(repo, 'submit.json'), '--quiet'], code: 0, stdoutBytes: [...Buffer.from(states)], stderrBytes: [], timedOut: false },
    ] };
  };
  const left = make(path.resolve('node-root'), nodeExe, 'plain queued\nattached running\nstructured succeeded\n');
  const right = make(path.resolve('rust-root'), rustExe, 'plain running\nattached succeeded\nstructured queued\n');
  compare(left, right, nodeExe, rustExe);
  right.commands[1].stdoutBytes = [...Buffer.from('plain failed\nattached succeeded\nstructured queued\n')];
  assert.throws(() => compare(left, right, nodeExe, rustExe), /invalid quiet/);
}
{
  const make = (root, exe, digest) => {
    const repo = path.join(root, 'cli-parallel-jobs', 'repo');
    const job = (pid, sha) => [...Buffer.from(JSON.stringify({ job: { key: 'reader-4', status: 'queued', workerPid: pid, requestSha256: sha } }))];
    const probe = { program: exe, cwd: repo, argv: ['job', '--key', 'reader-4'], code: 3, stdoutBytes: job(123, digest), stderrBytes: [], timedOut: false };
    return { scenario: 'cli-parallel-jobs', root, verdict: 'pass', assertions: [{ name: 'checked', passed: true }], commands: [
      { program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', repo], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false }, probe,
    ] };
  };
  const left = make(path.resolve('node-root'), nodeExe, 'a'.repeat(64));
  const right = make(path.resolve('rust-root'), rustExe, 'b'.repeat(64));
  right.commands.splice(1, 0, structuredClone(right.commands[1]));
  right.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ job: { key: 'reader-4', status: 'queued', workerPid: 0, requestSha256: 'b'.repeat(64) } }))];
  compare(left, right, nodeExe, rustExe);
  const diagnostic = structuredClone(right); diagnostic.commands[1].stderrBytes.push(65);
  assert.throws(() => compare(left, diagnostic, nodeExe, rustExe), /earlier queue probe/);
  const distinctLeft = structuredClone(left), distinctRight = structuredClone(left);
  distinctRight.root = right.root;
  distinctRight.commands[0] = structuredClone(right.commands[0]);
  distinctRight.commands[1] = structuredClone(right.commands[2]);
  for (const [record, exe, digest] of [[distinctLeft, nodeExe, 'c'], [distinctRight, rustExe, 'b']]) {
    const command = structuredClone(record.commands[1]);
    command.program = exe; command.argv = ['job', '--key', 'other'];
    command.stdoutBytes = [...Buffer.from(JSON.stringify({ job: { key: 'other', status: 'queued', workerPid: 123, requestSha256: digest.repeat(64) } }))];
    record.commands.push(command);
  }
  assert.throws(() => compare(distinctLeft, distinctRight, nodeExe, rustExe), /requestSha256 equality/);
  const nested = structuredClone(left); nested.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ job: { key: 'reader-4', status: 'queued', workerPid: 123, requestSha256: 'a'.repeat(64), extra: { createdAt: 'one' } } }))];
  const nestedOther = structuredClone(right); nestedOther.commands.splice(1, 1); nestedOther.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ job: { key: 'reader-4', status: 'queued', workerPid: 123, requestSha256: 'b'.repeat(64), extra: { createdAt: 'two' } } }))];
  assert.throws(() => compare(nested, nestedOther, nodeExe, rustExe), /stdout/);
  const zero = structuredClone(right);
  zero.commands[2].stdoutBytes = [...Buffer.from(JSON.stringify({ job: { key: 'reader-4', status: 'queued', workerPid: 0, requestSha256: 'b'.repeat(64) } }))];
  assert.throws(() => compare(left, zero, nodeExe, rustExe), /queue probe/);
  const changed = structuredClone(right);
  changed.commands[2].stdoutBytes = [...Buffer.from(JSON.stringify({ job: { key: 'reader-4', status: 'queued', workerPid: 123, requestSha256: 'c'.repeat(64) } }))];
  assert.throws(() => compare(left, changed, nodeExe, rustExe), /changed.*requestSha256/);
}
if (process.argv.includes('--unit-only')) process.exit(0);
const run = (...args) => spawnSync(process.execPath, [pair, ...args, scenario], { encoding: 'utf8' });
const positive = run();
assert.equal(positive.status, 0, positive.stderr);
const project = path.resolve(path.dirname(pair), '..');
const target = path.resolve(process.env.CARGO_TARGET_DIR || path.join(project, 'rust', 'target'));
const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-relative-bin-'));
const harness = buildHarness();
const standalone = spawnSync(harness, ['--bin-dir', path.relative(project, path.join(target, 'flow-check')), '--out', temp, scenario], { cwd: project, encoding: 'utf8' });
assert.equal(standalone.status, 0, standalone.stderr || standalone.error?.message);
for (const [mutation, expected] of [['order', 'step 1 argv'], ['omit', 'step count'], ['diagnostic', 'step 1 stderr'], ['cwd', 'step 1 cwd'], ['executable', 'step 1 executable']]) {
  const result = run('--mutate', mutation);
  assert.equal(result.status, 1, mutation);
  assert.ok(result.stderr.includes(expected), `${mutation}: ${result.stderr}`);
}
