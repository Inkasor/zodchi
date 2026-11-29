import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import path from 'node:path';
import fs from 'node:fs';
import os from 'node:os';
import { fileURLToPath } from 'node:url';
import { buildHarness, compare, compareWaveInputs } from './e2e-pair.mjs';

{
  const make = root => {
    const dir = path.join(root, 'flow-wave-validate');
    const repo = path.join(dir, 'repo');
    const args = ['a', 'b', 'c'].map(name => path.join(dir, `${name}.json`));
    const bytes = value => [...Buffer.from(JSON.stringify(value))];
    return { plan: { path: path.join(dir, 'wave.json'), bytes: bytes({ repo, packages: args.map((file, i) => ({ id: ['a', 'b', 'c'][i], args: file })) }) },
      packages: args.map((file, i) => ({ path: file, bytes: bytes({ repo, files: [`src/${['a', 'b', 'c'][i]}`] }) })) };
  };
  const leftRoot = path.resolve('wave-left'), rightRoot = path.resolve('wave-right');
  const left = make(leftRoot), right = make(rightRoot);
  compareWaveInputs(left, right, leftRoot, rightRoot);
  const changed = structuredClone(right);
  changed.packages[0].bytes = [...Buffer.from(JSON.stringify({ repo: path.join(rightRoot, 'flow-wave-validate', 'repo'), files: ['src/b'] }))];
  assert.throws(() => compareWaveInputs(left, changed, leftRoot, rightRoot), /wave inputs/);
  const missing = structuredClone(right); missing.packages[0].bytes = null;
  assert.throws(() => compareWaveInputs(left, missing, leftRoot, rightRoot), /wave package presence/);
  const leak = structuredClone(right);
  leak.packages[0].bytes = [...Buffer.from(JSON.stringify({ repo: path.join(rightRoot, 'flow-wave-validate', 'repo'), files: [rightRoot] }))];
  assert.throws(() => compareWaveInputs(left, leak, leftRoot, rightRoot), /wave inputs/);
  const wrongPath = structuredClone(right);
  const wrong = path.join(rightRoot, 'flow-wave-validate', 'b.json');
  const wrongPlan = JSON.parse(Buffer.from(wrongPath.plan.bytes).toString());
  wrongPlan.packages[0].args = wrong;
  wrongPath.plan.bytes = [...Buffer.from(JSON.stringify(wrongPlan))];
  wrongPath.packages[0].path = wrong;
  assert.throws(() => compareWaveInputs(left, wrongPath, leftRoot, rightRoot), /wave input path value/);
  // Rewriting the plan at the same path must still be observable at each call.
  const changedPlan = structuredClone(right);
  const planValue = JSON.parse(Buffer.from(changedPlan.plan.bytes).toString());
  planValue.packages[0].after = ['unexpected'];
  changedPlan.plan.bytes = [...Buffer.from(JSON.stringify(planValue))];
  assert.throws(() => compareWaveInputs(left, changedPlan, leftRoot, rightRoot), /wave inputs/);
  const omittedSnapshot = structuredClone(right);
  omittedSnapshot.packages = [];
  assert.throws(() => compareWaveInputs(left, omittedSnapshot, leftRoot, rightRoot), /wave package references/);
  const missingPlans = [structuredClone(left), structuredClone(right)];
  for (const input of missingPlans) { input.plan.bytes = null; input.packages = []; }
  assert.throws(() => compareWaveInputs(...missingPlans, leftRoot, rightRoot), /wave plan missing/);
  const malformed = [structuredClone(left), structuredClone(right)];
  for (const input of malformed) { input.plan.bytes = [...Buffer.from('{}')]; input.packages = []; }
  assert.throws(() => compareWaveInputs(...malformed, leftRoot, rightRoot), /wave plan structure/);
  const bothMissingLeft = structuredClone(left), bothMissingRight = structuredClone(right);
  bothMissingLeft.packages[0].bytes = null;
  bothMissingRight.packages[0].bytes = null;
  assert.throws(() => compareWaveInputs(bothMissingLeft, bothMissingRight, leftRoot, rightRoot), /wave package presence/);
  const unexpectedFile = structuredClone(right);
  const missingPath = path.join(rightRoot, 'flow-wave-validate', 'missing.json');
  const missingPlan = JSON.parse(Buffer.from(unexpectedFile.plan.bytes).toString());
  missingPlan.packages[0].args = missingPath;
  unexpectedFile.plan.bytes = [...Buffer.from(JSON.stringify(missingPlan))];
  unexpectedFile.packages[0].path = missingPath;
  assert.throws(() => compareWaveInputs(left, unexpectedFile, leftRoot, rightRoot), /wave package presence/);
}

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
// The isolated scenario changes checkout exactly once, and arguments must belong
// to that checkout. A switch at different command positions is not parity.
{
  const make = (root, exe) => {
    const name = 'flow-isolated-apply';
    const command = fixtureName => ({ program: exe, cwd: path.join(root, fixtureName, 'repo'),
      argv: ['flow', 'code-package', '--args', path.join(root, fixtureName, 'args-00000000-0000-4000-8000-000000000001.json')],
      code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false });
    return { scenario: name, root, verdict: 'pass', assertions: [{ name: 'checked', passed: true }], commands: [
      { program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false },
      command(name), command(`${name}-moved`),
    ] };
  };
  const left = make(path.resolve('node-root'), nodeExe), right = make(path.resolve('rust-root'), rustExe);
  compare(left, right, nodeExe, rustExe);
  const wrong = structuredClone(right);
  wrong.commands[2].argv[3] = right.commands[1].argv[3];
  assert.throws(() => compare(left, wrong, nodeExe, rustExe), /flow args argv/);
  const switchBack = structuredClone(right);
  switchBack.commands.push(structuredClone(right.commands[1]));
  assert.throws(() => compare(left, switchBack, nodeExe, rustExe), /cwd/);
}
// Exercise wave snapshots through the paired comparator, not just the helper.
{
  const make = (root, exe) => {
    const dir = path.join(root, 'flow-wave-validate'), repo = path.join(dir, 'repo');
    const plan = path.join(dir, 'wave.json'), args = ['a', 'b', 'c'].map(name => path.join(dir, `${name}.json`));
    const bytes = value => [...Buffer.from(JSON.stringify(value))];
    return { scenario: 'flow-wave-validate', root, verdict: 'pass', assertions: [{ name: 'checked', passed: true }], commands: [
      { program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false },
      { program: exe, cwd: repo, argv: ['flow', 'wave', 'validate', plan], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false,
        waveInputs: { plan: { path: plan, bytes: bytes({ repo, packages: args.map((file, i) => ({ id: ['a', 'b', 'c'][i], args: file })) }) }, packages: args.map((file, i) => ({ path: file, bytes: bytes({ repo, files: [`src/${['a', 'b', 'c'][i]}`] }) })) } },
    ] };
  };
  const left = make(path.resolve('node-root'), nodeExe), right = make(path.resolve('rust-root'), rustExe);
  compare(left, right, nodeExe, rustExe);
  const unicodeLeft = make(path.resolve('\u0442\u0435\u0441\u0442-left'), nodeExe), unicodeRight = make(path.resolve('\u0442\u0435\u0441\u0442-right'), rustExe);
  for (const r of [unicodeLeft, unicodeRight]) {
    while (r.commands.length < 5) r.commands.push(structuredClone(r.commands[1]));
    r.commands[4].stderrBytes = [...Buffer.from(`package a args ${path.join(r.root, r.scenario, 'missing.json')}: absent`)];
  }
  compare(unicodeLeft, unicodeRight, nodeExe, rustExe);
  unicodeRight.commands[4].stderrBytes.push(33);
  assert.throws(() => compare(unicodeLeft, unicodeRight, nodeExe, rustExe), /stderrBytes/);
  const changed = structuredClone(right);
  changed.commands[1].waveInputs.packages[0].bytes.push(32);
  assert.throws(() => compare(left, changed, nodeExe, rustExe), /wave inputs/);
  const seed = structuredClone(right);
  seed.commands[0].argv[4] = path.join(seed.root, seed.scenario, 'repo');
  assert.throws(() => compare(left, seed, nodeExe, rustExe), /git argv/);
  for (const record of [left, right]) {
    for (let i = 0; i < 3; i++) record.commands.push(structuredClone(record.commands[1]));
    record.commands[4].stderrBytes = [...Buffer.from(`package a args ${path.join(record.root, record.scenario, 'missing.json')}: missing\n`)];
  }
  compare(left, right, nodeExe, rustExe);
  for (const record of [left, right]) record.commands[4].stderrBytes.push(...Buffer.from(`unrelated ${record.root}`));
  assert.throws(() => compare(left, right, nodeExe, rustExe), /stderrBytes/);
}
// The list path is bound in its diagnostic, but another occurrence in an unrelated
// message must remain visible to the comparator.
{
  const left = structuredClone(a), right = structuredClone(b);
  left.commands[1].stderrBytes.push(...Buffer.from(`\nunrelated: ${left.root}`));
  right.commands[1].stderrBytes.push(...Buffer.from(`\nunrelated: ${right.root}`));
  assert.throws(() => compare(left, right, nodeExe, rustExe), /stderr/);
}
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
  const assertionLeft = structuredClone(left), assertionRight = structuredClone(right);
  assertionLeft.assertions[0].name = `unrelated ${left.root}`;
  assertionRight.assertions[0].name = `unrelated ${right.root}`;
  assert.throws(() => compare(assertionLeft, assertionRight, nodeExe, rustExe), /assertions/);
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
// One-command job records for the binding controls below.
const job = (name, argv, nodeOut, rustOut) => {
  const make = (root, exe, out) => {
    const repo = path.join(root, name, 'repo');
    return { scenario: name, root, verdict: 'pass', assertions: [{ name: 'checked', passed: true }], commands: [
      { program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', repo], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false },
      { program: exe, cwd: repo, argv, code: 0, stdoutBytes: [...Buffer.from(out)], stderrBytes: [], timedOut: false },
    ] };
  };
  return [make(path.resolve('node-root'), nodeExe, nodeOut), make(path.resolve('rust-root'), rustExe, rustOut)];
};
const passes = (...args) => compare(...job(...args), nodeExe, rustExe);
const fails = (pattern, ...args) => assert.throws(() => compare(...job(...args), nodeExe, rustExe), pattern);
// F1: a field that is not bound is compared with its type; a bound field must have its declared type and form.
fails(/stdout/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","durationMs":5}}', '{"job":{"key":"a","durationMs":"5"}}');
fails(/stdout/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","result":{"durationMs":5}}}', '{"job":{"key":"a","result":{"durationMs":6}}}');
passes('cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","workerPid":12,"codexStart":"134"}}', '{"job":{"key":"a","workerPid":34,"codexStart":"567"}}');
fails(/invalid workerPid/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","workerPid":12}}', '{"job":{"key":"a","workerPid":"34"}}');
fails(/invalid createdAt/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","createdAt":"2026-11-28T18:58:49.123Z"}}', '{"job":{"key":"a","createdAt":1764356329123}}');
fails(/invalid codexStart/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","codexStart":"134"}}', '{"job":{"key":"a","codexStart":134}}');
fails(/invalid requestSha256/, 'cli-status', ['wait', '--key', 'a'], `{"job":{"key":"a","requestSha256":"${'a'.repeat(64)}"}}`, `{"job":{"key":"a","requestSha256":"${'B'.repeat(64)}"}}`);
// A null against a value is a difference, not a binding.
fails(/stdout/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","finishedAt":null}}', '{"job":{"key":"a","finishedAt":"2026-11-28T18:58:49.123Z"}}');
// A generated field one level down is not a declared location.
fails(/stdout/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","extra":{"workerPid":1}}}', '{"job":{"key":"a","extra":{"workerPid":2}}}');
// F5: the elapsed seconds of a batched wait are bound by the command form, for every scenario.
for (const name of ['gateway-batch-submit', 'gateway-wait-many']) {
  for (const argv of [['wait', '--all', '--keys', 'a,b', '--wait-sec', '30'], ['wait', '--any', '--list', 'list.json']]) {
    passes(name, argv, '{"mode":"all","jobs":[{"key":"a","elapsedSeconds":1},{"key":"b","elapsedSeconds":0}]}', '{"mode":"all","jobs":[{"key":"a","elapsedSeconds":0},{"key":"b","elapsedSeconds":3}]}');
    fails(/invalid elapsedSeconds/, name, argv, '{"jobs":[{"key":"a","elapsedSeconds":1}]}', '{"jobs":[{"key":"a","elapsedSeconds":"1"}]}');
    fails(/invalid elapsedSeconds/, name, argv, '{"jobs":[{"key":"a","elapsedSeconds":1}]}', '{"jobs":[{"key":"a","elapsedSeconds":1.5}]}');
    fails(/stdout/, name, argv, '{"jobs":[{"key":"a","elapsedSeconds":1}]}', '{"jobs":[{"key":"b","elapsedSeconds":1}]}');
  }
  // A single-key wait reports no elapsed seconds; there they are not bound.
  fails(/stdout/, name, ['wait', '--key', 'a'], '{"elapsedSeconds":1}', '{"elapsedSeconds":0}');
}
passes('gateway-batch-submit', ['status', '--json', 'a'], '[{"key":"a","status":"running","elapsedSeconds":1}]', '[{"key":"a","status":"running","elapsedSeconds":0}]');
passes('cli-status', ['status', 'live', 'done'], 'live running 1s\r\ndone succeeded 12s\r\n', 'live running 0s\r\ndone succeeded 3s\r\n');
fails(/stdout/, 'cli-status', ['status', 'live', 'done'], 'live running 1s\r\n', 'live running 1s\n');
fails(/stdout/, 'cli-status', ['status', 'live', 'done'], 'live running 1s\n', 'live succeeded 1s\n');
// The pid of a queued job before its worker is up is 0 or null; elsewhere a raw 0 is compared as it is.
fails(/stdout/, 'cli-status', ['wait', '--key', 'a'], '{"job":{"key":"a","workerPid":0}}', '{"job":{"key":"a","workerPid":12}}');
// The run root is bound whole, so a verbatim root (a different stimulus to the product) is refused.
{
  const [left, right] = job('cli-status', ['wait', '--key', 'a'], '{}', '{}');
  const verbatim = structuredClone(right);
  const root = `\\\\?\\${right.root}`;
  verbatim.root = root;
  verbatim.commands[0].cwd = root;
  verbatim.commands[0].argv[4] = path.join(root, 'cli-status', 'repo');
  verbatim.commands[1].cwd = path.join(root, 'cli-status', 'repo');
  assert.throws(() => compare(left, verbatim, nodeExe, rustExe), /root form/);
  const first = fixture(`\\\\?\\${path.resolve('rust-root')}`, rustExe);
  assert.throws(() => compare(a, first, nodeExe, rustExe), /root form/);
}
// F2: an earlier queue probe must equal the terminal one byte for byte apart from job.workerPid.
{
  const probe = (exe, repo, pid, eol = '') => ({ program: exe, cwd: repo, argv: ['job', '--key', 'reader-4'], code: 3, stdoutBytes: [...Buffer.from(`{\n  "job": {\n    "key": "reader-4",\n    "status": "queued",\n    "workerPid": ${pid}\n  }\n}\n${eol}`)], stderrBytes: [], timedOut: false });
  const make = (root, exe, pids) => {
    const repo = path.join(root, 'cli-parallel-jobs', 'repo');
    return { scenario: 'cli-parallel-jobs', root, verdict: 'pass', assertions: [{ name: 'checked', passed: true }], commands: [
      { program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', repo], code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false },
      ...pids.map(pid => probe(exe, repo, pid)),
    ] };
  };
  const left = make(path.resolve('node-root'), nodeExe, [77]);
  const right = make(path.resolve('rust-root'), rustExe, ['null', 0, 88]);
  compare(left, right, nodeExe, rustExe);
  const framing = structuredClone(right);
  framing.commands[1] = probe(rustExe, framing.commands[1].cwd, 'null', '\r\n');
  assert.throws(() => compare(left, framing, nodeExe, rustExe), /changed earlier queue probe/);
  const crlf = structuredClone(right);
  crlf.commands[2].stdoutBytes = [...Buffer.from(Buffer.from(crlf.commands[2].stdoutBytes).toString('latin1').replace(/\n/g, '\r\n'), 'latin1')];
  assert.throws(() => compare(left, crlf, nodeExe, rustExe), /changed earlier queue probe/);
  const typed = structuredClone(right);
  typed.commands[1] = probe(rustExe, typed.commands[1].cwd, '"0"');
  assert.throws(() => compare(left, typed, nodeExe, rustExe), /invalid earlier queue probe|changed reader-4:workerPid/);
  const code = structuredClone(right); code.commands[2].code = 0;
  assert.throws(() => compare(left, code, nodeExe, rustExe), /invalid queue probe/);
}
// F3 and F4: the direct submit's recorder captures stderr behind an inherited stream and records a failed spawn.
{
  const { recordingSpawn } = await import(new URL('./e2e/record-submit.mjs', import.meta.url));
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-record-submit-'));
  const record = { commands: [] };
  const forwarded = [];
  const spawnRecorded = recordingSpawn(spawn, { program: process.execPath, record, stderrFile: path.join(temp, 'err'), forward: bytes => forwarded.push(Buffer.from(bytes)) });
  const child = spawnRecorded(process.execPath, ['submit'], { cwd: temp, stdio: ['ignore', 'pipe', 'inherit'] });
  // No file named submit exists yet, so node itself fails with its diagnostic on the inherited stream.
  await new Promise(resolve => child.once('close', resolve));
  assert.equal(record.commands.length, 1);
  assert.ok(record.commands[0].stderrBytes.length > 0, 'a failing child writes its diagnostic to stderr');
  assert.deepEqual(Buffer.concat(forwarded), Buffer.from(record.commands[0].stderrBytes), 'stderr still reaches the inherited stream');
  assert.equal(record.commands[0].code, 1);
  fs.writeFileSync(path.join(temp, 'submit'), "process.stdout.write('{}\\n'); process.stderr.write('diagnostic\\n'); process.exit(4);");
  const second = spawnRecorded(process.execPath, ['submit'], { cwd: temp, stdio: ['ignore', 'pipe', 'inherit'] });
  let stdout = '';
  second.stdout.setEncoding('utf8').on('data', chunk => { stdout += chunk; });
  await new Promise(resolve => second.once('close', resolve));
  assert.equal(stdout, '{}\n', 'the scenario still reads stdout from its pipe');
  assert.deepEqual(record.commands[1], { program: process.execPath, argv: ['submit'], cwd: temp, code: 4, stdout: '{}\n', stderr: 'diagnostic\n', stdoutBytes: [...Buffer.from('{}\n')], stderrBytes: [...Buffer.from('diagnostic\n')], timedOut: false });
  const missing = path.join(temp, 'no-such-program');
  const failed = recordingSpawn(spawn, { program: missing, record, stderrFile: path.join(temp, 'err2'), forward: () => {} })(missing, ['submit'], { cwd: temp, stdio: ['ignore', 'pipe', 'inherit'] });
  const error = await new Promise(resolve => failed.once('error', resolve));
  assert.ok(error);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(record.commands.length, 3, 'a failed spawn is recorded');
  assert.equal(record.commands[2].code, null);
  assert.ok(record.commands[2].error, 'the record carries the spawn error');
  // Other spawns pass through unchanged.
  const other = recordingSpawn(spawn, { program: process.execPath, record, stderrFile: path.join(temp, 'err3') })(process.execPath, ['-e', ''], { stdio: 'ignore' });
  await new Promise(resolve => other.once('close', resolve));
  assert.equal(record.commands.length, 3);
  fs.rmSync(temp, { recursive: true, force: true });
}
// F3 at the comparator: a direct submit whose stderr differs is a difference.
{
  const [left, right] = job('cli-submit-pipe', ['submit', '--role', 'ask', '--key', 'pipe', '--prompt', 'p.md'], '{"job":{"key":"pipe"}}', '{"job":{"key":"pipe"}}');
  compare(left, right, nodeExe, rustExe);
  right.commands[1].stderrBytes = [...Buffer.from('warning\n')];
  assert.throws(() => compare(left, right, nodeExe, rustExe), /step 1 stderrBytes/);
}
// Roots in undeclared diagnostic, JSON and argv locations remain observable differences.
{
  for (const name of ['cli-status', 'cli-submit-pipe', 'gateway-batch-submit', 'gateway-wait-many', 'cli-parallel-jobs']) {
    for (const field of ['stdoutBytes', 'stderrBytes', 'inputBytes']) {
      const [left, right] = job(name, ['wait', '--key', 'a'], '{}', '{}');
      left.commands[1][field] = [...Buffer.from(`unrelated ${left.root}`)];
      right.commands[1][field] = [...Buffer.from(`unrelated ${right.root}`)];
      assert.throws(() => compare(left, right, nodeExe, rustExe), /Bytes/);
    }
    {
      const [left, right] = job(name, ['wait', '--key', 'a'], '{}', '{}');
      left.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ unrelated: left.root }))];
      right.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ unrelated: right.root }))];
      assert.throws(() => compare(left, right, nodeExe, rustExe), /stdoutBytes/);
    }
    const [left, right] = job(name, ['wait', '--key', 'a'], '{}', '{}');
    left.commands[1].argv = [...left.commands[1].argv, `unrelated ${left.root}`];
    right.commands[1].argv = [...right.commands[1].argv, `unrelated ${right.root}`];
    assert.throws(() => compare(left, right, nodeExe, rustExe), /argv/);
  }
}
// Only the listed preflight assertion templates bind their exact list paths.
{
  const [left, right] = job('gateway-wait-many', ['wait', '--key', 'a'], '{}', '{}');
  const name = (r, file) => `refuse wait --list ${path.join(r.root, r.scenario, 'repo', file)}`;
  left.assertions[0].name = name(left, 'form.json');
  right.assertions[0].name = name(right, 'form.json');
  compare(left, right, nodeExe, rustExe);
  left.assertions[0].name = name(left, 'other.json');
  right.assertions[0].name = name(right, 'other.json');
  assert.throws(() => compare(left, right, nodeExe, rustExe), /assertions/);
}
// A declared prompt path is bound only in the submit --prompt position.
{
  const [left, right] = job('gateway-wait-many', ['submit', '--prompt', 'placeholder'], '{}', '{}');
  right.commands[1].argv = [...right.commands[1].argv];
  for (const r of [left, right]) r.commands[1].argv[2] = path.join(r.root, r.scenario, 'prompts', 'plain.md');
  compare(left, right, nodeExe, rustExe);
  for (const r of [left, right]) r.commands[1].argv[2] = path.join(r.root, r.scenario, 'prompts', 'other.md');
  assert.throws(() => compare(left, right, nodeExe, rustExe), /argv/);
  // Identical wrong values must not pass just because the raw strings match.
  for (const r of [left, right]) r.commands[1].argv[2] = path.resolve('outside', 'plain.md');
  assert.throws(() => compare(left, right, nodeExe, rustExe), /prompt argv/);
}
// Fixture paths are bound only at the declared argument and JSON locations.
{
  for (const [name, verb, file] of [['cli-status', 'run', 'done.md'], ['cli-submit-pipe', 'submit', 'pipe.md'], ['cli-parallel-jobs', 'submit', 'reader-1']]) {
    const [left, right] = job(name, [verb, '--prompt', ''], '{}', '{}');
    for (const r of [left, right]) { r.commands[1].argv = [...r.commands[1].argv]; r.commands[1].argv[2] = path.join(r.root, name, 'prompts', file); }
    compare(left, right, nodeExe, rustExe);
  }
  for (const [name, file, prompts] of [['gateway-wait-many', 'held-a-b.json', ['a.md', 'b.md']], ['gateway-batch-submit', 'batch-list-fields.json', ['batch-list-fields-prompt.txt']]]) {
    const [left, right] = job(name, ['submit', '--list', ''], '{}', '{}');
    for (const r of [left, right]) {
      r.commands[1].argv = [...r.commands[1].argv];
      r.commands[1].argv[2] = path.join(r.root, name, 'repo', file);
      r.commands[1].inputBytes = [...Buffer.from(JSON.stringify({ jobs: prompts.map(p => ({ prompt: path.join(r.root, name, 'prompts', p) })) }))];
    }
    compare(left, right, nodeExe, rustExe);
    right.commands[1].inputBytes = [...Buffer.from(JSON.stringify({ jobs: [{ prompt: path.join(right.root, 'unexpected') }] }))];
    assert.throws(() => compare(left, right, nodeExe, rustExe), /inputBytes/);
  }
  const [left, right] = job('gateway-wait-many', ['submit', '--list', ''], '{}', '{}');
  for (const r of [left, right]) {
    r.commands[1].argv = [...r.commands[1].argv];
    r.commands[1].argv[2] = path.join(r.root, r.scenario, 'repo', 'held-a-b.json');
    r.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ jobs: [{ key: 'a', root: path.join(r.root, r.scenario, 'repo'), dir: path.join(r.root, r.scenario, 'repo', '.agent-tmp', 'gateway', 'a') }] }))];
  }
  compare(left, right, nodeExe, rustExe);
  right.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ jobs: [{ key: 'a', root: path.join(right.root, 'unexpected') }] }))];
  assert.throws(() => compare(left, right, nodeExe, rustExe), error => /stdoutBytes: expected .*actual /.test(error.message) && error.message.includes('<root>') && !error.message.includes(right.root));
}
// An extra response shape leaves fixture-local paths visible to the byte comparison.
for (const [argv, declared, extra] of [
  [['wait', '--key', 'a'], row => ({ job: row }), row => ({ jobs: [row] })],
  [['submit', '--list', 'held-a-b.json'], row => ({ jobs: [row] }), row => ({ job: row })],
]) {
  const [left, right] = job('gateway-wait-many', argv, '{}', '{}');
  const row = r => {
    const root = r.commands[1].cwd;
    return { key: 'a', root, dir: path.join(root, '.agent-tmp', 'gateway', 'a') };
  };
  const stdout = (r, additional = {}) => {
    r.commands[1].stdoutBytes = [...Buffer.from(JSON.stringify({ ...declared(row(r)), ...additional }))];
  };
  for (const r of [left, right]) stdout(r);
  compare(left, right, nodeExe, rustExe);
  for (const field of ['root', 'dir']) {
    for (const r of [left, right]) stdout(r, extra({ key: 'a', [field]: row(r)[field] }));
    assert.throws(() => compare(left, right, nodeExe, rustExe), /step 1 stdoutBytes: expected/, `${argv.join(' ')} extra ${field}`);
  }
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
