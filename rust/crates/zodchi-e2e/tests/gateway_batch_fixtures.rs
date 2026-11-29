//! Explicit full-product trial from the repository root.
//!
//! ```text
//! cargo build --locked --manifest-path rust/Cargo.toml --profile flow-check -p zodchi-cli -p zodchi-server -p zodchi-e2e
//! cargo test --locked --manifest-path rust/Cargo.toml --profile flow-check -p zodchi-e2e --test gateway_batch_fixtures --no-run
//! <reported test executable> --ignored --exact pinned_gateway_batch_fixtures --nocapture
//! ```
//!
//! Set ZODCHI_GATEWAY_BATCH_BIN_DIR to the absolute prebuilt binary directory
//! (normally rust/target/flow-check).
//! Set ZODCHI_FAKE_CODEX_ORACLE_REPO and ZODCHI_FAKE_CODEX_NODE as for
//! pinned_gateway_wire. Git must be on PATH. The trial prints its retained
//! proof directory, including when a lane or comparison fails.

use std::{env, path::PathBuf, process::Command};

fn absolute_env(name: &str) -> PathBuf {
    let path = PathBuf::from(env::var_os(name).unwrap_or_else(|| panic!("set {name}")));
    assert!(path.is_absolute(), "{name} must be absolute: {path:?}");
    path
}

#[test]
#[ignore = "requires prebuilt product binaries, pinned Node, and the independent oracle repository"]
fn pinned_gateway_batch_fixtures() {
    let node = absolute_env("ZODCHI_FAKE_CODEX_NODE");
    let oracle = absolute_env("ZODCHI_FAKE_CODEX_ORACLE_REPO");
    let bin = absolute_env("ZODCHI_GATEWAY_BATCH_BIN_DIR");
    let checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut command = Command::new(&node);
    command
        .env_clear()
        .env("PATH", env::var_os("PATH").expect("Git must be on PATH"));
    for key in [
        "SystemRoot",
        "WINDIR",
        "SYSTEMDRIVE",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    let status = command
        .args(["--input-type=module", "-e", TRIAL, "--"])
        .arg(checkout)
        .arg(oracle)
        .arg(bin)
        .arg(&node)
        .status()
        .unwrap_or_else(|error| panic!("start pinned Node at {node:?}: {error}"));
    assert!(status.success(), "fixture trial exited {status}");
}

// Run the historical comparator directly on the two Rust harness records.
// The additional checks use the same path, digest, process and time bindings
// as the historical job receipts, with turn/exit identities from the wire test.
const TRIAL: &str = r##"
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const [checkout, oracle, bin, node] = process.argv.slice(1).map(p => fs.realpathSync(p));
const scenario = 'gateway-batch-submit';
const pin = '2ed39929707e66f5ea7874395b7bb20063aaa417:scripts/e2e/fake-codex.mjs';
const digest = '6ef8d85a524f0583ef18fb79c7f9a57acc96e89be2fb8b51a853c1f169af78be';
const suffix = process.platform === 'win32' ? '.exe' : '';
const executable = name => path.join(bin, name + suffix);
const cli = executable('zodchi');
const harness = executable('zodchi-e2e');
const native = executable('zodchi-e2e-fake-codex');
const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'zodchi-gateway-batch-'));
const script = path.join(root, 'fake-codex.mjs');
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const read = file => fs.readFileSync(file, 'utf8');
const json = file => JSON.parse(read(file));
const parseOutput = command => JSON.parse(Buffer.from(command.stdoutBytes).toString('utf8'));
const pid = n => Number.isInteger(n) && n > 0 && n <= 0xffffffff;
const keys = ['plain', 'attached', 'structured', 'k1', 'k2'];
const prompts = [
  'marker-plain\n', 'marker-attached\n\n<attachment path="notes.md">\nattachment-marker\n</attachment>\n',
  'marker-structured\n', 'fresh-marker\n', 'original-marker\n',
];
const destinations = keys.map(key => `delivered/${key}${key === 'structured' ? '.json' : '.txt'}`);
const dates = ['createdAt', 'startedAt', 'codexSpawnAt', 'turnRequestedAt', 'turnStartedAt', 'finishedAt'];
const processEnv = {
  ...Object.fromEntries(Object.entries(process.env).filter(([key]) =>
    /^(SYSTEMROOT|WINDIR|SYSTEMDRIVE)$/i.test(key))),
  PATH: [path.dirname(node), ...process.env.PATH.split(path.delimiter).filter(p => path.isAbsolute(p))]
    .join(path.delimiter),
  LANG: 'C', LC_ALL: 'C', TZ: 'UTC',
  GIT_CONFIG_NOSYSTEM: '1', GIT_CONFIG_GLOBAL: path.join(root, 'no-git-config'),
  GIT_NO_LAZY_FETCH: '1', GIT_ALLOW_PROTOCOL: '',
};

function profile(home) {
  fs.mkdirSync(home);
  return Object.fromEntries(
    ['HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA', 'TEMP', 'TMP', 'TMPDIR'].map(key => [key, home]),
  );
}

function timestamp(value) {
  const time = Date.parse(value);
  assert(Number.isFinite(time) && new Date(time).toISOString() === value, `invalid ISO timestamp ${value}`);
  return time;
}

function processTime(value, from, to) {
  const windows = suffix === '.exe';
  assert.equal(typeof value, 'string');
  if (windows) assert.match(value, /^[1-9]\d{16,17}$/);
  else assert.match(value, /^[A-Z][a-z]{2} [A-Z][a-z]{2} +\d{1,2} \d{2}:\d{2}:\d{2} \d{4}$/);
  const ms = windows
    ? Number((BigInt(value) - 116444736000000000n) / 10000n)
    : Date.parse(value + ' UTC');
  assert(ms >= from - 1000 && ms <= to + 1000, `process start outside job interval: ${value}`);
}

function checkWait(command, jobs, written) {
  assert.equal(command.code, 0);
  assert.deepEqual(command.stderrBytes, []);
  const rows = keys.map((key, index) => {
    const job = jobs[key];
    return {
      key, status: 'succeeded',
      elapsedSeconds: Math.floor((timestamp(job.finishedAt) - timestamp(job.createdAt)) / 1000),
      written: written[index],
    };
  });
  const expected = { mode: 'all', jobs: rows, done: keys, pending: [] };
  assert.deepEqual(parseOutput(command), expected);
  assert.equal(Buffer.from(command.stdoutBytes).toString('utf8'), JSON.stringify(expected, null, 2) + '\n');
}

function checkLaneFixtures(record, delivery, fixture) {
  const [git, ...commands] = record.commands;
  assert.equal(git.program, 'git');
  assert(!Object.hasOwn(git, 'codexBin'), 'Git is outside the fixture trial');
  assert(commands.length > 0, 'expected CLI commands in the trial');
  const check = (command, label) => {
    assert.equal(command.program, cli, `${label} CLI executable`);
    assert(Object.hasOwn(command, 'codexBin'), `${label} missing ZODCHI_CODEX_BIN receipt`);
    assert.equal(command.codexBin, fixture, `${label} wrong ZODCHI_CODEX_BIN executable`);
    return command.codexBin;
  };
  commands.forEach((command, index) => check(command, `step ${index + 1}`));
  return check(delivery, 'delivery wait');
}

function inspect(record, delivery, started, finished) {
  const world = path.join(record.root, scenario);
  const repo = path.join(world, 'repo');
  const gateway = path.join(repo, '.agent-tmp', 'gateway');
  const home = path.join(world, 'codex-home');
  const roles = path.join(world, 'roles');
  assert.deepEqual(fs.readdirSync(gateway).sort(), [...keys].sort(), 'exact set of stored jobs');
  assert.deepEqual(fs.readdirSync(home).sort(), ['fake-auth.json', 'fake-exited', 'fake-turns.jsonl']);
  assert.equal(read(path.join(home, 'fake-auth.json')), '{}');
  const lines = name => {
    const rows = read(path.join(home, name)).split('\n');
    assert.equal(rows.pop(), '', `complete lines in ${name}`);
    assert.equal(rows.length, keys.length, `exact count in ${name}`);
    return rows;
  };
  const turns = lines('fake-turns.jsonl').map(line => ({ line, value: JSON.parse(line) }));
  const exited = lines('fake-exited');
  const jobs = {};
  const effects = { roles: fs.readdirSync(roles).sort().map(name => [name, read(path.join(roles, name))]), jobs: {} };
  for (const [index, key] of keys.entries()) {
    const dir = path.join(gateway, key);
    assert.deepEqual(fs.readdirSync(dir).sort(),
      ['codex-stderr.log', 'final.json', 'job.json', 'request.json', 'worker.lock'], key);
    assert.equal(read(path.join(dir, 'codex-stderr.log')), '', `${key} fixture stderr`);
    const requestBytes = read(path.join(dir, 'request.json'));
    const request = JSON.parse(requestBytes);
    const role = key === 'structured' ? 'structured' : 'ask';
    assert.deepEqual([request.prompt, request.role.name, request.role.model, request.role.effort],
      [prompts[index], role, 'fake-model', 'low']);
    const finalBytes = read(path.join(dir, 'final.json'));
    assert.equal(read(path.join(dir, 'job.json')), finalBytes, `${key} terminal receipt`);
    const job = jobs[key] = JSON.parse(finalBytes);
    assert.deepEqual([job.key, job.root, job.dir, job.status, job.role, job.account, job.error],
      [key, repo, dir, 'succeeded', role, 'default', null]);
    assert.equal(job.requestSha256, sha(JSON.stringify(request)), `${key} request digest`);
    const lockBytes = read(path.join(dir, 'worker.lock'));
    const lock = JSON.parse(lockBytes);
    assert.equal(lockBytes, JSON.stringify(lock), `${key} worker receipt bytes`);
    assert(pid(job.workerPid) && pid(job.codexPid) && job.workerPid !== job.codexPid, key);
    assert.equal(lock.pid, job.workerPid, `${key} worker identity`);
    const times = dates.map(field => timestamp(job[field]));
    assert(times.every((time, i) => time >= (times[i - 1] ?? started) && time <= finished),
      `${key} job time order`);
    processTime(lock.start, times[0], times[1]);
    processTime(job.codexStart, times[2], times.at(-1));
    const matched = turns.filter(turn => turn.value.pid === job.codexPid);
    assert.equal(matched.length, 1, `${key} turn for recorded child`);
    const at = matched[0].value.at;
    assert(timestamp(at) >= times[3] && timestamp(at) <= times.at(-1), `${key} turn time`);
    const expectedTurn = { pid: job.codexPid, at, prompt: request.prompt, schema: role === 'structured', image: false };
    assert.equal(matched[0].line, JSON.stringify(expectedTurn), `${key} complete turn receipt`);
    assert.equal(exited.filter(value => value === String(job.codexPid)).length, 1, `${key} exit marker`);

    const structured = role === 'structured';
    const answer = structured ? JSON.stringify({ codexHome: home }) : `CODEX_HOME=${home}`;
    const data = structured ? { codexHome: home } : null;
    assert.deepEqual(job.result, { text: answer, data, images: [], durationMs: 5 }, `${key} product result`);
    const delivered = read(path.join(repo, destinations[index]));
    assert.equal(delivered, structured ? JSON.stringify(data, null, 2) + '\n' : answer, `${key} delivered bytes`);
    const boundHome = '<codex-home>';
    assert.equal(finalBytes, JSON.stringify(job, null, 2), `${key} final receipt bytes`);
    const normalized = {
      ...job, root: '<repo>', dir: `<gateway>/${key}`, workerPid: '<worker>', codexPid: '<child>',
      codexStart: '<process-start>',
      ...Object.fromEntries(dates.map(field => [field, '<time>'])),
      result: {
        ...job.result,
        text: structured ? JSON.stringify({ codexHome: boundHome }) : `CODEX_HOME=${boundHome}`,
        data: structured ? { codexHome: boundHome } : null,
      },
    };
    effects.jobs[key] = {
      requestBytes, job: JSON.stringify(normalized), lock: { ...lock, pid: '<worker>', start: '<process-start>' },
      turn: { ...expectedTurn, pid: '<child>', at: '<time>' },
      delivered: structured ? JSON.stringify(normalized.result.data, null, 2) + '\n' : normalized.result.text,
    };
  }
  assert.equal(new Set(keys.map(key => jobs[key].codexPid)).size, keys.length, 'one distinct app-server per job');
  const initialWait = record.commands.find(c => c.argv[0] === 'wait' && c.argv.includes('--keys'));
  assert.deepEqual(initialWait.argv, ['wait', '--all', '--keys', keys.join(','), '--wait-sec', '30']);
  checkWait(initialWait, jobs, keys.map(() => []));

  const list = path.join(repo, 'trial-delivery.json');
  assert.deepEqual([delivery.program, delivery.cwd, delivery.timedOut], [cli, repo, false]);
  assert.deepEqual(delivery.argv, ['wait', '--all', '--list', list, '--wait-sec', '30']);
  assert.equal(Buffer.from(delivery.inputBytes).toString('utf8'),
    JSON.stringify({ jobs: keys.map((key, i) => ({ key, out: destinations[i] })) }));
  checkWait(delivery, jobs, destinations.map(name => [path.join(repo, name)]));

  // A detached worker may advance k2 before submit reads its receipt. Check
  // the snapshot against the independently verified final receipt before
  // binding the fields that depend on when that read occurred.
  const submit = record.commands.find(c => c.argv[0] === 'submit' && c.argv.includes('--key') && c.argv.includes('k2'));
  const early = parseOutput(submit);
  assert.equal(early.created, true);
  const final = jobs.k2;
  const snapshot = early.job;
  assert.deepEqual(Object.keys(snapshot), Object.keys(final));
  assert(['queued', 'running', 'succeeded'].includes(snapshot.status), 'k2 submit status');
  const changing = ['workerPid', ...dates.slice(1), 'codexPid', 'codexStart', 'account', 'servers', 'result', 'tokens'];
  for (const [name, value] of Object.entries(snapshot)) {
    if (name === 'status') continue;
    if (snapshot.status !== 'succeeded' && changing.includes(name) && value === null) continue;
    if (snapshot.status !== 'succeeded' && name === 'credits') {
      assert.deepEqual(value, {
        ...final.credits,
        limitUsedUp: value.limitUsedUp === null ? null : final.credits.limitUsedUp,
        balanceBefore: value.balanceBefore === null ? null : final.credits.balanceBefore,
        balanceAfter: value.balanceAfter === null ? null : final.credits.balanceAfter,
      }, 'k2 submit credits');
      continue;
    }
    assert.deepEqual(value, final[name], `k2 submit ${name}`);
  }
  assert.equal(snapshot.startedAt === null, snapshot.status === 'queued');
  assert.equal(snapshot.finishedAt !== null, snapshot.status === 'succeeded');
  assert.equal(snapshot.result !== null, snapshot.status === 'succeeded');
  assert.equal(Buffer.from(submit.stdoutBytes).toString('utf8'), JSON.stringify(early, null, 2) + '\n');
  early.job = { ...snapshot, status: '<validated-progress>', credits: final.credits };
  for (const name of changing) early.job[name] = final[name];
  // The historical comparator binds the generated job fields. The result
  // itself was verified above against this lane's exact home and output.
  early.job.result = effects.jobs.k2.delivered;
  // The historical stdout binding accepts Windows ticks. The receipt
  // checks above also validate the Unix process-start representation.
  if (!suffix) early.job.codexStart = null;
  submit.stdoutBytes = [...Buffer.from(JSON.stringify(early, null, 2) + '\n')];
  return effects;
}

function lane(name, fixture, override) {
  const scratch = path.join(root, name);
  const out = path.join(root, name + '-out');
  fs.mkdirSync(scratch);
  fs.mkdirSync(out);
  const started = Date.now();
  const run = spawnSync(harness, ['--bin-dir', bin, '--out', out, '--scratch-root', scratch, scenario], {
    cwd: scratch,
    env: {
      ...processEnv, ...profile(path.join(root, name + '-profile')),
      ZODCHI_E2E_ROOT: checkout,
      ...(override ? { ZODCHI_E2E_GATEWAY_BATCH_FIXTURE: fixture }
        : { ZODCHI_E2E_GATEWAY_BATCH_DELIVERY: '1' }),
    },
  });
  fs.writeFileSync(path.join(out, 'harness.stdout'), run.stdout ?? '');
  fs.writeFileSync(path.join(out, 'harness.stderr'), run.stderr ?? '');
  proof.lanes[name] = { fixture, out, scratch, code: run.status, signal: run.signal };
  assert.ifError(run.error);
  assert.equal(run.status, 0, `${name} harness exit (see ${out})`);
  const record = json(path.join(out, scenario + '.json'));
  assert.equal(record.root, scratch);
  const finished = Date.now();
  const delivery = json(path.join(out, 'delivery', 'command.json'));
  proof.lanes[name].actualCodexBin = checkLaneFixtures(record, delivery, fixture);
  return { record, delivery, effects: inspect(record, delivery, started, finished) };
}

const proof = { pin, node, verdict: 'fail', lanes: {} };
console.log(`gateway batch fixture proof: ${root}`);
try {
  assert.equal(process.version, 'v24.19.0');
  assert.equal(fs.realpathSync(process.execPath), node);
  assert.equal(path.basename(node).toLowerCase(), 'node' + suffix);
  // Windows can resolve a sibling or system executable before searching PATH.
  if (suffix) {
    const system = process.env.SystemRoot ?? process.env.SYSTEMROOT ?? process.env.WINDIR;
    assert(system, 'SystemRoot is required on Windows');
    for (const dir of [bin, system, path.join(system, 'System32'), path.join(system, 'System')]) {
      const candidate = path.join(dir, 'node.exe');
      if (fs.existsSync(candidate)) assert.equal(fs.realpathSync(candidate), node, `shadow Node at ${candidate}`);
    }
  }
  const git = spawnSync('git', ['--no-replace-objects', '-C', oracle, 'cat-file', 'blob', pin], {
    cwd: root, env: { ...processEnv, ...profile(path.join(root, 'git-profile')) }, timeout: 10000,
  });
  assert.ifError(git.error);
  assert.equal(git.status, 0, git.stderr?.toString());
  assert.equal(git.stderr.length, 0);
  assert.equal(sha(git.stdout), digest);
  fs.writeFileSync(script, git.stdout);
  const hashes = () => Object.fromEntries(
    [node, script, cli, executable('zodchi-server'), harness, native].map(file => [file, sha(fs.readFileSync(file))]),
  );
  proof.hashes = hashes();
  const comparator = path.join(checkout, 'scripts/e2e-pair.mjs');
  proof.comparatorSha256 = sha(fs.readFileSync(comparator));
  const { compare } = await import(pathToFileURL(comparator).href);
  const original = lane('original', script, true);
  assert.deepEqual(hashes(), proof.hashes, 'input bytes after original lane');
  const candidate = lane('native', native);
  assert.deepEqual(hashes(), proof.hashes, 'input bytes after native lane');
  compare(original.record, candidate.record, cli, cli);
  const compareEffects = (expected, actual) => assert.deepEqual(actual, expected, 'job and delivery effects differ');
  compareEffects(original.effects, candidate.effects);

  const changedTrace = structuredClone(candidate.record);
  const rejected = changedTrace.commands.find(command => command.code === 1);
  rejected.code = 0;
  assert.throws(() => compare(original.record, changedTrace, cli, cli), /step \d+ exit/);
  const changedEffect = structuredClone(candidate.effects);
  changedEffect.jobs.structured.delivered += 'changed';
  assert.throws(() => compareEffects(original.effects, changedEffect), /job and delivery effects differ/);
  const wrongFixture = structuredClone(candidate.record);
  wrongFixture.commands[1].codexBin = script;
  assert.throws(() => checkLaneFixtures(wrongFixture, candidate.delivery, native),
    /step 1 wrong ZODCHI_CODEX_BIN executable/);
  const missingReceipt = structuredClone(candidate.delivery);
  delete missingReceipt.codexBin;
  assert.throws(() => checkLaneFixtures(candidate.record, missingReceipt, native),
    /delivery wait missing ZODCHI_CODEX_BIN receipt/);
  proof.negativeControls = [
    'rejected command exit changed', 'structured delivery bytes changed',
    'wrong fixture executable receipt', 'missing delivery fixture receipt',
  ];
  proof.verdict = 'pass';
} catch (error) {
  proof.error = String(error);
  throw error;
} finally {
  fs.writeFileSync(path.join(root, 'pair.json'), JSON.stringify(proof, null, 2) + '\n');
}
"##;
