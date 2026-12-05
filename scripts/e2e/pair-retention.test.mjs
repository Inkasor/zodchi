import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import { syncBuiltinESMExports } from 'node:module';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { finishPair } from '../e2e-pair.mjs';
import { createPairScratch } from './pair-scratch.mjs';

const scenario = 'flow-wave-validate';
const suffix = process.platform === 'win32' ? '.exe' : '';
const encode = value => [...Buffer.from(JSON.stringify(value))];
const digest = text => createHash('sha256').update(text).digest('hex');

function inventory(file) {
  const stat = fs.lstatSync(file);
  if (!stat.isDirectory()) return { files: 1, dirs: 0, bytes: stat.size };
  const total = { files: 0, dirs: 1, bytes: 0 };
  for (const name of fs.readdirSync(file)) {
    const child = inventory(path.join(file, name));
    for (const key of Object.keys(total)) total[key] += child[key];
  }
  return total;
}

function git(cwd, ...args) {
  const result = childProcess.spawnSync('git', [
    '-c', 'user.name=Fixture', '-c', 'user.email=fixture@localhost',
    '-c', 'commit.gpgsign=false', '-c', 'core.autocrlf=false',
    '-c', `core.hooksPath=${path.join(cwd, 'no-hooks')}`, ...args,
  ], { cwd, encoding: 'utf8', windowsHide: true });
  assert.equal(result.status, 0, result.error?.message ?? result.stderr);
  return result.stdout.trim();
}

function workspace(t) {
  const parent = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-pair-retention-test-')));
  t.after(() => fs.rmSync(parent, { recursive: true, force: true, maxRetries: 3 }));
  const template = path.join(parent, 'seed-template');
  fs.mkdirSync(template);
  git(template, 'init', '-q', '--template=', '--initial-branch=main');
  fs.mkdirSync(path.join(template, 'src'));
  for (let i = 0; i < 12; i++) {
    fs.writeFileSync(path.join(template, 'src', `fixture-${i}.txt`), Buffer.alloc(32 * 1024, 65 + i));
  }
  git(template, 'add', '--', 'src');
  git(template, 'commit', '-qm', 'fixture baseline');
  const revision = git(template, 'rev-parse', 'HEAD');
  return { parent, template, revision };
}

function makePair({ parent, template, revision }, alterRight) {
  const scratch = createPairScratch(parent);
  const sources = [];
  const evidence = new Map();

  function write(file, data) {
    fs.writeFileSync(file, data);
    evidence.set(file, fs.readFileSync(file));
  }

  function lane(name) {
    const root = scratch.createLane(name);
    const seed = path.join(root, 'flow-seed', 'repo');
    fs.mkdirSync(path.dirname(seed));
    fs.cpSync(template, seed, { recursive: true });
    sources.push(seed);

    const dir = path.join(root, scenario);
    const repo = path.join(dir, 'repo');
    fs.mkdirSync(repo, { recursive: true });
    const plan = path.join(dir, 'wave.json');
    const packages = ['a', 'b', 'c'].map(id => ({ id, args: path.join(dir, `${id}.json`) }));
    const planBytes = encode({ repo, packages });
    write(plan, Buffer.from(planBytes));
    const inputs = packages.map(({ id, args }) => {
      const bytes = encode({ repo, files: [path.posix.join('src', `${id}.mjs`)] });
      write(args, Buffer.from(bytes));
      return { path: args, bytes };
    });
    const exe = path.join(scratch.root, `${name}-build`, `zodchi${suffix}`);
    const stdoutBytes = [...Buffer.from('{"ok":true}\n')];
    const stderrBytes = [...Buffer.from('fixture note\n')];
    const record = {
      scenario, root, verdict: 'pass',
      assertions: [{ name: `the fixture has its baseline commit ${revision}`, passed: true }],
      commands: [
        {
          program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', seed],
          timedOut: false, code: 0, stdoutBytes: [], stderrBytes: [],
        },
        {
          program: exe, cwd: repo, argv: ['flow', 'wave', 'validate', plan],
          timedOut: false, code: 0, stdoutBytes, stderrBytes,
          waveInputs: { plan: { path: plan, bytes: planBytes }, packages: inputs },
        },
      ],
    };
    if (name === 'rust') alterRight?.(record);
    const out = path.join(scratch.root, `${name}-out`);
    fs.mkdirSync(out);
    write(path.join(out, '1.stdout'), Buffer.from(stdoutBytes));
    write(path.join(out, '1.stderr'), Buffer.from(stderrBytes));
    const raw = name === 'node' ? path.join(scratch.root, 'node.json' ) : path.join(out, `${scenario}.json`);
    write(raw, JSON.stringify(record, null, 2) + '\n');
    return { exe, record: JSON.parse(fs.readFileSync(raw, 'utf8')) };
  }

  const node = lane('node');
  const rust = lane('rust');
  const candidate = { [`zodchi${suffix}`]: digest('cli'), [`zodchi-server${suffix}`]: digest('server') };
  const result = {
    scenario, mutation: null, verdict: 'fail',
    oracle: { mode: 'pinned', revision },
    comparator: { revision, sha256: digest('comparator') },
    harness: { revision, sha256: digest('harness') },
    executables: { node: digest('node'), candidate, oracle: { ...candidate }, rust: { ...candidate } },
  };
  const comparison = { left: node.record, right: rust.record, nodeExe: node.exe, rustExe: rust.exe };
  return { scratch, sources, evidence, result, comparison, receipt: path.join(scratch.root, 'pair.json') };
}

function accept(pair, options = {}) {
  return finishPair(pair.scratch, pair.result, pair.comparison, { keepBinaries: true, ...options });
}

function assertEvidence(pair, expected) {
  assert.deepEqual(JSON.parse(fs.readFileSync(pair.receipt, 'utf8')), expected);
  for (const [file, bytes] of pair.evidence) assert.deepEqual(fs.readFileSync(file), bytes, file);
}

function measureAcceptance(t, pair, keepScratch, rows) {
  const counts = {};
  const metadataBudget = 3 * rows + 32;
  const budget = {
    lstatSync: metadataBudget, statSync: metadataBudget, realpathSync: metadataBudget,
    readdirSync: rows + 8, rmSync: 2,
    readFileSync: 0, openSync: 0, cpSync: 0, copyFileSync: 0, writeFileSync: 0,
    git: 2, otherChild: process.platform === 'win32' && !keepScratch ? 1 : 0,
  };
  const bump = operation => {
    const actual = (counts[operation] ?? 0) + 1;
    counts[operation] = actual;
    assert.ok(actual <= budget[operation],
      `source operation ${operation}; rows=${rows}; actual=${actual}; budget=${budget[operation]}`);
  };
  const inSource = file => typeof file === 'string' && pair.sources.some(root => {
    const relative = path.relative(root, file);
    return relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative);
  });
  const monitored = [
    'lstatSync', 'statSync', 'readdirSync', 'rmSync', 'readFileSync',
    'openSync', 'cpSync', 'copyFileSync', 'writeFileSync',
  ];
  const mocks = [];
  try {
    for (const operation of monitored) {
      const original = fs[operation];
      mocks.push(t.mock.method(fs, operation, (...args) => {
        if (inSource(args[0])) bump(operation);
        return original(...args);
      }));
    }
    const realpath = fs.realpathSync;
    const wrappedRealpath = (...args) => {
      if (inSource(args[0])) bump('realpathSync');
      return realpath(...args);
    };
    wrappedRealpath.native = (...args) => {
      if (inSource(args[0])) bump('realpathSync');
      return realpath.native(...args);
    };
    mocks.push(t.mock.method(fs, 'realpathSync', wrappedRealpath));
    fs.realpathSync.native = wrappedRealpath.native;
    const spawnSync = childProcess.spawnSync;
    mocks.push(t.mock.method(childProcess, 'spawnSync', (...args) => {
      bump(args[0] === 'git' ? 'git' : 'otherChild');
      return spawnSync(...args);
    }));
    syncBuiltinESMExports();

    const outcome = accept(pair, { keepScratch });
    assert.equal(outcome.cleanupError, null);
  } finally {
    for (const mock of mocks.reverse()) mock.mock.restore();
    syncBuiltinESMExports();
  }
  assert.equal(counts.git, 2, 'both live seed HEADs were read by the comparator');
  assert.equal(counts.rmSync ?? 0, keepScratch ? 0 : 2);
  if (keepScratch) {
    for (const operation of monitored.concat('realpathSync')) assert.equal(counts[operation] ?? 0, 0, operation);
  }
  return counts;
}

test('accepted wave pairs retain raw evidence and remove only the two seed repositories by default', t => {
  const fixture = workspace(t);
  for (const keepScratch of [true, false]) {
    const pair = makePair(fixture);
    const expected = { ...pair.result, verdict: 'pass' };
    const before = inventory(pair.scratch.root);
    const seed = pair.sources.map(inventory).reduce((a, b) => ({
      files: a.files + b.files, dirs: a.dirs + b.dirs, bytes: a.bytes + b.bytes,
    }));
    assert.ok(seed.files >= 24);
    assert.ok(seed.bytes >= 2 * 12 * 32 * 1024);
    for (const source of pair.sources) assert.ok(fs.existsSync(path.join(source, '.git', 'objects')));
    const operations = measureAcceptance(t, pair, keepScratch, seed.files + seed.dirs);
    const after = inventory(pair.scratch.root);
    const receiptBytes = fs.statSync(pair.receipt).size;
    t.diagnostic(JSON.stringify({ keepScratch, before, after, seed, operations }));
    assertEvidence(pair, expected);
    assert.deepEqual(after, {
      files: before.files + 1 - (keepScratch ? 0 : seed.files),
      dirs: before.dirs - (keepScratch ? 0 : seed.dirs),
      bytes: before.bytes + receiptBytes - (keepScratch ? 0 : seed.bytes),
    });
    for (const source of pair.sources) assert.equal(fs.existsSync(source), keepScratch);
    assert.ok(fs.existsSync(path.join(fixture.template, '.git', 'objects')));
  }
});

test('comparison failure publishes a failure receipt and keeps both seeds', t => {
  const pair = makePair(workspace(t), record => { record.commands[1].stdoutBytes.push(32); });
  const expected = { ...pair.result, error: '' };
  assert.throws(() => accept(pair), /step 1 stdoutBytes/);
  const failure = JSON.parse(fs.readFileSync(pair.receipt, 'utf8'));
  assert.match(failure.error, /step 1 stdoutBytes/);
  assertEvidence(pair, { ...expected, error: failure.error });
  for (const source of pair.sources) assert.ok(fs.existsSync(path.join(source, '.git', 'objects')));
});

test('a passing pair refuses a replaced lane even when the records still compare', t => {
  const pair = makePair(workspace(t));
  const expected = { ...pair.result, verdict: 'pass' };
  const node = pair.comparison.left.root;
  const displaced = path.join(pair.scratch.root, 'displaced-node');
  fs.renameSync(node, displaced);
  fs.cpSync(displaced, node, { recursive: true });

  assert.equal(accept(pair).cleanupError, 'pair scratch lane was replaced: node');
  assertEvidence(pair, expected);
  for (const source of pair.sources) assert.ok(fs.existsSync(path.join(source, '.git', 'objects')));
  assert.ok(fs.existsSync(path.join(displaced, 'flow-seed', 'repo', '.git', 'objects')));
});

test('a link in the second seed refuses compaction before either seed is removed', t => {
  const fixture = workspace(t);
  const pair = makePair(fixture);
  const expected = { ...pair.result, verdict: 'pass' };
  const foreign = path.join(fixture.parent, 'foreign');
  fs.mkdirSync(foreign);
  const marker = path.join(foreign, 'keep.txt');
  fs.writeFileSync(marker, 'foreign evidence\n');
  fs.symlinkSync(foreign, path.join(pair.sources[1], 'foreign-link'),
    process.platform === 'win32' ? 'junction' : 'dir');

  assert.match(accept(pair).cleanupError, /^pair scratch tree is not plain(?:$|:)/);
  assertEvidence(pair, expected);
  for (const source of pair.sources) assert.ok(fs.existsSync(path.join(source, '.git', 'objects')));
  assert.equal(fs.readFileSync(marker, 'utf8'), 'foreign evidence\n');
});

test('a receipt publication failure cannot authorize compaction', t => {
  const pair = makePair(workspace(t));
  fs.mkdirSync(pair.receipt);
  assert.throws(() => accept(pair), /^Error: pair receipt publication failed:/);
  for (const source of pair.sources) assert.ok(fs.existsSync(path.join(source, '.git', 'objects')));
});
