import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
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
