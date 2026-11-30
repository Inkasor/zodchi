import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import path from 'node:path';
import fs from 'node:fs';
import os from 'node:os';
import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { buildHarness, compare, compareWaveInputs, pairRunnerEnvs, recordNodeOracle, selectNodeOracle } from './e2e-pair.mjs';
import { flowFixtureSpawnSync } from './e2e/record-submit.mjs';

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

// A retired registration, its imported fixture and the recorder exist only at the approved commit.
{
  const runnerSettings = env => Object.fromEntries(Object.entries(env).filter(([key]) =>
    /^(?:GIT_.*|ZODCHI_E2E_ROOT|ZODCHI_PAIR_TEST_AMBIENT)$/i.test(key)));
  const profileSettings = env => Object.fromEntries(['HOME', 'USERPROFILE', 'APPDATA', 'LOCALAPPDATA']
    .map(key => [key, env[key]]));
  const temp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi retired pair ')));
  try {
    const checkout = path.join(temp, 'candidate checkout');
    const bin = path.join(checkout, 'candidate binaries');
    const exe = path.join(bin, process.platform === 'win32' ? 'zodchi.exe' : 'zodchi');
    const entry = 'scripts/e2e.mjs';
    const input = 'scripts/e2e/fixture.txt';
    const manifest = 'scripts/e2e/oracle/manifest.json';
    fs.mkdirSync(path.join(checkout, 'scripts/e2e/oracle'), { recursive: true });
    fs.mkdirSync(bin);
    const productBytes = Buffer.from([0, 42, 255, 10]);
    fs.writeFileSync(exe, productBytes);
    const put = (file, text) => fs.writeFileSync(path.join(checkout, file), text);
    const git = (...args) => {
      const result = spawnSync('git', ['-c', 'user.name=Pair Fixture', '-c', 'user.email=pair@localhost',
        '-c', 'commit.gpgSign=false', ...args], { cwd: checkout, encoding: 'utf8', windowsHide: true });
      assert.equal(result.status, 0, result.error?.message ?? result.stderr);
      return result.stdout.trim();
    };
    const commit = message => {
      git('add', '--', 'scripts');
      git('commit', '-qm', message);
      return git('rev-parse', 'HEAD');
    };
    const retired = `console.error('No scenario ' + process.argv.at(-1)); process.exitCode = 1;\n`;
    git('init', '-q', '--template=', '--initial-branch=candidate');
    put(entry, retired);
    const baseline = commit('predates registration');
    put(entry, 'console.log("scenario completed without recorder");\n');
    const unrecorded = commit('predates recording');

    put(input, 'approved fixture\n');
    put(entry, `
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
const root = path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const git = (...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8' }).trim();
assert.equal(path.relative(root, fs.realpathSync(git('rev-parse', '--show-toplevel'))), '');
assert.equal(git('status', '--porcelain'), '');
assert.equal(git('rev-parse', '--abbrev-ref', 'HEAD'), 'HEAD');
assert.equal(fs.readFileSync(new URL('./e2e/fixture.txt', import.meta.url), 'utf8').trim(), 'approved fixture');
const scenario = ${JSON.stringify(scenario)};
assert.equal(process.argv.at(-1), scenario);
assert.ok(process.argv.includes('--no-build'));
const option = name => process.argv[process.argv.indexOf(name) + 1];
const candidate = path.join(option('--bin-dir'), path.basename(${JSON.stringify(exe)}));
const scratch = fs.realpathSync(option('--scratch-root'));
const command = process.platform === 'win32' ? path.join(scratch, 'bin', path.basename(candidate)) : candidate;
if (command !== candidate) {
  fs.mkdirSync(path.dirname(command));
  fs.copyFileSync(candidate, command);
}
const fixture = ${fixture.toString()};
const runnerSettings = ${runnerSettings.toString()};
const profileSettings = ${profileSettings.toString()};
const oracleHead = git('rev-parse', 'HEAD');
assert.equal(git('ls-remote', root, 'HEAD'), oracleHead + '\\tHEAD');
fs.writeFileSync(option('--record'), JSON.stringify({
  ...fixture(scratch, command), oracleHead, binaryBytes: [...fs.readFileSync(command)],
  runnerEnv: runnerSettings(process.env), profileEnv: profileSettings(process.env)
}));
`);
    const reference = commit('registered and recorded');
    put(entry, retired);
    put(input, 'wrong candidate fixture\n');
    const writeManifest = (pin, base = baseline) => put(manifest, JSON.stringify({
      nodeRevision: base,
      scenarios: [{ id: scenario, ...(pin === undefined ? {} : { nodeReplayRevision: pin }) }],
    }));
    writeManifest(undefined);
    const candidate = commit('retire the registration');
    put(entry, retired + '// dirty candidate bytes\n');
    const branch = git('symbolic-ref', 'HEAD');
    const index = fs.readFileSync(path.join(checkout, '.git/index'));
    const before = Buffer.from(retired + '// dirty candidate bytes\n');
    const ambient = { ...process.env, GIT_ALLOW_PROTOCOL: 'https', GIT_CONFIG_COUNT: '1', ZODCHI_PAIR_TEST_AMBIENT: 'inherited' };
    const replay = (pinned = false) => {
      const run = fs.mkdtempSync(path.join(temp, 'replay '));
      try {
        const oracle = selectNodeOracle(checkout, run, scenario, pinned);
        const env = pairRunnerEnvs(checkout, run, oracle, ambient);
        return { oracle, data: recordNodeOracle(checkout, run, oracle, bin, env.node), env, run };
      } finally {
        assert.ok(!fs.readdirSync(run).some(name => name.startsWith('node-source-')));
      }
    };
    assert.equal(selectNodeOracle(checkout, temp, scenario).mode, 'live');
    assert.throws(() => replay(), /Node scenario failed/);
    assert.throws(() => replay(true), new RegExp(`Node scenario failed.*${baseline}`));

    writeManifest(reference);
    const { oracle, data, env, run } = replay();
    assert.deepEqual(oracle, { scenario, mode: 'pinned', revision: reference, candidateRevision: candidate });
    assert.equal(data.oracleHead, reference);
    assert.deepEqual(Buffer.from(data.binaryBytes), productBytes);
    assert.deepEqual(data.runnerEnv, runnerSettings(env.rust));
    assert.equal(data.runnerEnv.GIT_ALLOW_PROTOCOL, 'file');
    assert.equal(data.runnerEnv.GIT_CONFIG_NOSYSTEM, '1');
    assert.equal(data.runnerEnv.GIT_CONFIG_GLOBAL, path.join(run, 'no-git-config'));
    assert.equal(data.runnerEnv.ZODCHI_E2E_ROOT, checkout);
    assert.ok(!Object.hasOwn(data.runnerEnv, 'GIT_CONFIG_COUNT'));
    assert.ok(!Object.hasOwn(data.runnerEnv, 'ZODCHI_PAIR_TEST_AMBIENT'));
    assert.deepEqual(data.profileEnv, profileSettings(env.node));
    for (const [name, nodePath] of Object.entries(data.profileEnv)) {
      assert.equal(nodePath, path.join(run, 'node-home'));
      assert.equal(env.rust[name], path.join(run, 'rust-home'));
    }
    const separateRoot = path.join(temp, 'rust fixture');
    assert.notEqual(data.root, separateRoot);
    const actualNodeExe = process.platform === 'win32' ? path.join(data.root, 'bin', path.basename(exe)) : exe;
    compare(data, fixture(separateRoot, exe), actualNodeExe, exe);
    assert.equal(replay(true).data.oracleHead, reference);

    writeManifest(undefined, reference);
    assert.equal(replay(true).data.oracleHead, reference);
    writeManifest(undefined, null);
    assert.throws(() => replay(true), /full .* in nodeRevision/);
    for (const invalid of [null, 'HEAD', reference.slice(0, 12)]) {
      writeManifest(invalid, reference);
      assert.throws(() => replay(true), /full .* in nodeReplayRevision/);
    }
    writeManifest('f'.repeat(40), reference);
    assert.throws(() => replay(), /locally available oracle commit/);
    writeManifest(git('rev-parse', 'HEAD^{tree}'), reference);
    assert.throws(() => replay(), /is a tree, expected a commit/);
    writeManifest(baseline, reference);
    assert.throws(() => replay(), /Node scenario failed/);
    writeManifest(unrecorded, reference);
    assert.throws(() => replay(), /did not produce a recording/);
    put(manifest, JSON.stringify({ scenarios: [{ id: scenario }, { id: scenario }] }));
    assert.throws(() => replay(true), /found 2/);
    put(manifest, `{"scenarios":[{"id":"${scenario}","nodeReplayRevision":"${baseline}","nodeReplayRevision":"${reference}"}]}`);
    assert.throws(() => replay(), /ambiguous oracle manifest field/);
    assert.throws(() => selectNodeOracle(checkout, temp, 'unimplemented'), /no paired comparator/);

    assert.equal(git('rev-parse', 'HEAD'), candidate);
    assert.equal(git('symbolic-ref', 'HEAD'), branch);
    assert.deepEqual(fs.readFileSync(path.join(checkout, '.git/index')), index);
    assert.deepEqual(fs.readFileSync(path.join(checkout, entry)), before);
    assert.equal(fs.readFileSync(path.join(checkout, input), 'utf8'), 'wrong candidate fixture\n');
    assert.deepEqual(fs.readFileSync(exe), productBytes);
  } finally {
    fs.rmSync(temp, { recursive: true, force: true, maxRetries: 3 });
  }
}

const nodeExe = path.resolve('node-exe'); const rustExe = path.resolve('rust-exe');
const a = fixture(path.resolve('node-root'), nodeExe); const b = fixture(path.resolve('rust-root'), rustExe);
compare(a, b, nodeExe, rustExe);
{
  const root = path.resolve('isolated-root');
  const seed = path.join(root, 'flow-seed', 'repo');
  const moved = path.join(root, 'flow-isolated-apply-moved', 'repo');
  const options = { env: { FIXTURE_VALUE: 'kept' } };
  const spawn = flowFixtureSpawnSync((program, argv, opts) => opts, root);
  const expected = { ...options.env, GIT_AUTHOR_DATE: '2026-01-01T00:00:00Z', GIT_COMMITTER_DATE: '2026-01-01T00:00:00Z' };
  for (const args of [['-C', seed, 'commit', '-q', '-m', 'baseline'],
    ['-C', moved, 'commit', '-qm', 'empty target commit', '--allow-empty'],
    ['-C', moved, 'commit', '-qm', 'unrelated target change']]) {
    assert.deepEqual(spawn('git', args, options).env, expected);
  }
  assert.equal(spawn('zodchi', ['flow', 'apply', '20261129-120000-000001'], options), options);
  assert.equal(spawn('git', ['-C', moved, 'commit', '-q', '-m', 'baseline'], options), options);
  assert.equal(spawn('git', ['-C', moved, 'commit-tree', 'a'.repeat(40)], options), options);
}
// Small isolated-flow records retain the real command sequence and Git object relationships.
{
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-isolated-pair-')));
  const name = 'flow-isolated-apply', math = 'src/math.mjs', branch = 'refs/heads/main';
  const checks = ['node test/math.test.mjs', 'node smoke.mjs'];
  const bytes = text => [...Buffer.from(text)];
  const encode = data => bytes(JSON.stringify(data, null, 2) + '\n');
  const write = (file, contents) => {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, contents);
  };
  const put = (file, data) => write(file, JSON.stringify(data));
  const date = '2026-01-01T00:00:00Z';
  const gitAt = (author, committer, repo, ...args) => {
    const result = spawnSync('git', ['-C', repo, ...args], {
      encoding: 'utf8', windowsHide: true, env: { ...process.env, GIT_AUTHOR_DATE: author, GIT_COMMITTER_DATE: committer },
    });
    assert.equal(result.status, 0, result.stderr || result.error?.message);
    return result.stdout.trim();
  };
  const git = (...args) => gitAt(date, date, ...args);
  try {
    const template = path.join(tmp, 'template');
    fs.mkdirSync(template);
    git(template, 'init', '-q', '-b', 'main', '--template=');
    git(template, 'config', 'user.name', 'Fixture');
    git(template, 'config', 'user.email', 'fixture' + '@' + 'example.org');
    git(template, 'config', 'core.autocrlf', 'false');
    git(template, 'config', 'commit.gpgsign', 'false');
    const tree = (file, text) => {
      write(path.join(template, file), text);
      git(template, 'add', '--', file);
      return git(template, 'write-tree');
    };
    const commit = (tree, parent, message) => git(template, 'commit-tree', tree, '-p', parent, '-m', message);
    write(path.join(template, 'src/other.mjs'), 'export const other = 1;\n');
    git(template, 'add', 'src/other.mjs');
    const baseTree = tree(math, 'export const clamp = x => x;\n');
    const base = git(template, 'commit-tree', baseTree, '-m', 'baseline');
    git(template, 'update-ref', branch, base);
    const fixed = 'export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n';
    const trees = [tree(math, fixed), tree(math, '// final round\n' + fixed)];
    git(template, 'reset', '--hard', base);
    const empty = commit(baseTree, base, 'empty target commit');
    const tip = commit(tree('new-on-target.txt', 'Commit on the target.\n'), empty, 'unrelated target change');
    const movedTree = tree(math, fixed);
    git(template, 'reset', '--hard', base);

    const make = (side, exe, elapsed, { authorDelay = 0, committerDelay = 0 } = {}) => {
      const at = seconds => new Date(Date.UTC(2026, 0, 2, 0, 0, seconds)).toISOString().replace('.000Z', 'Z');
      const generatedDate = at(elapsed);
      const generated = (tree, parent, message) =>
        gitAt(generatedDate, generatedDate, template, 'commit-tree', tree, '-p', parent, '-m', message);
      const candidates = trees.map(tree => generated(tree, base, 'clamp'));
      const stage1 = generated(trees[0], base, 'clamp: round 1');
      const stages = [stage1, generated(trees[1], stage1, 'clamp: round 2')];
      const landed = gitAt(at(elapsed + authorDelay), at(elapsed + committerDelay), template,
        'commit-tree', movedTree, '-p', tip, '-m', 'clamp');
      const root = path.join(tmp, side), seed = path.join(root, 'flow-seed', 'repo');
      fs.cpSync(template, seed, { recursive: true });
      const command = (program, cwd, argv, code, stdoutBytes, stderr = '') =>
        ({ program, cwd, argv, code, stdoutBytes, stderrBytes: bytes(stderr), timedOut: false });
      const commands = [command('git', root, ['-c', 'init.defaultBranch=main', 'init', '-q', seed], 0, [])];
      for (const moved of [false, true]) {
        const dir = path.join(root, name + (moved ? '-moved' : '')), repo = path.join(dir, 'repo'), home = path.join(dir, 'zodchi-home');
        const runId = '20261129-120000-' + (elapsed + Number(moved)).toString(16).padStart(6, '0');
        const journal = path.join(home, 'flows', runId), workspace = path.join(home, 'flow-candidates', runId);
        const args = path.join(dir, 'args-00000000-0000-4000-8000-' + String(elapsed).padStart(12, '0') + '.json');
        const slash = repo.replaceAll('\\', '/');
        const folded = /^[A-Za-z]:\//.test(slash) ? slash.toLowerCase() : slash;
        const slug = folded.replace(/[^A-Za-z0-9]/gu, '-').slice(-16) + '-' + createHash('sha256').update(folded).digest('hex').slice(0, 12);
        const checkout = path.join(home, 'flow-checks', slug, 'checkout');
        const last = moved ? 0 : 1;
        const candidate = { commit: candidates[last], tree: trees[last], ref: 'refs/zodchi/candidates/' + runId + '/' + (last + 1), round: last + 1 };
        const rounds = trees.slice(0, last + 1).map((tree, i) => {
          const n = i + 1;
          const verdict = i === last ? 'approved' : 'changes_requested';
          const reviewFile = journal + path.sep + 'reviews/review-' + n + '.json';
          put(reviewFile, { verdict });
          const evidence = checks.map((command, j) => {
            const log = journal + path.sep + 'logs/checks-' + n + path.sep + ['checks-1.log', 'args-verify-1.log'][j];
            write(log, ['clamp ok\n', 'smoke 4\n'][j]);
            return { command, source: ['checks', 'args.verify'][j], exitCode: 0, log, ms: elapsed + i + j, note: '' };
          });
          return { n, checks: { ok: true, tree, checkout, evidence }, commit: {
            commit: candidates[i], parent: base, tree, staging: { commit: stages[i], parent: i ? stage1 : base, tree, files: [math] },
          }, review: { verdict, reviewFile }, verification: { tree, checkout, evidence }, verdict };
        });
        const pkg = { runId, journal, base, rounds, workspace, targetBranch: branch,
          write: { changed: [workspace + '/' + math] }, verification: rounds.at(-1).verification, candidate,
          verdict: 'approved', approved: true, application: { status: 'pending', command: 'zodchi flow apply ' + runId } };
        const applied = { runId, status: 'applied', branch, commit: moved ? landed : candidate.commit, tree: moved ? movedTree : candidate.tree };
        if (moved) applied.candidateCommit = candidate.commit;
        fs.cpSync(template, repo, { recursive: true });
        fs.cpSync(template, workspace, { recursive: true });
        git(repo, 'reset', '--hard', applied.commit);
        git(workspace, 'update-ref', 'refs/heads/flow-candidate', stages[last]);
        rounds.forEach(({ n, commit }) => git(repo, 'update-ref', 'refs/zodchi/candidates/' + runId + '/' + n, commit.commit));
        put(args, { label: 'clamp', brief: path.join(dir, 'brief.md'), repo, files: [math], checks: [checks[0]], verify: [checks[1]], isolated: true });
        put(path.join(journal, 'run.json'), { runId, repo, base, branch, isolated: true });
        put(path.join(journal, 'result.json'), pkg);
        write(path.join(journal, 'events.jsonl'), [
          { kind: 'application intent', step: 'apply candidate', parent: moved ? tip : base, commit: applied.commit, tree: applied.tree },
          { kind: 'application finished', step: 'apply candidate', result: applied },
        ].map(row => JSON.stringify(row) + '\n').join(''));
        const cli = (argv, code, data, stderr) => commands.push(command(exe, repo, ['flow', ...argv], code, data ? encode(data) : [], stderr));
        const turns = moved ? ['write', 'review 1'] : ['write', 'review 1', 'close 1', 'review 2'];
        const progress = turns.map(turn => {
          const model = turn.startsWith('review') ? 'fake-reviewer high' : 'fake-writer medium';
          return runId + ': ' + turn + ' · codex/' + model + ' · flow-' + runId + '-' + turn.replace(' ', '-') + '\n';
        }).join('');
        cli(['code-package', '--args', args], 0, pkg, progress);
        const status = { runId, repo, journal };
        if (!moved) {
          cli(['status', runId, '--handoff'], 0, { ...status, resultFile: path.join(journal, 'result.json'), base,
            candidate, review: { verdict: 'approved' }, application: { status: 'pending' } });
          cli(['apply', runId], 2, { runId, status: 'blocked', reason: "Application would overwrite local work at src/math.mjs." });
        }
        for (const cut of moved ? ['branch'] : ['files', 'index', 'branch'])
          cli(['apply', runId], 75, null, 'zodchi flow: cut after candidate ' + cut + ' (ZODCHI_FLOW_CUT)\n');
        cli(['apply', runId], 0, applied);
        if (!moved) cli(['status', runId], 0, { ...status, result: { ...pkg, application: applied } });
      }
      const assertions = Array.from({ length: 24 }, (_, i) => ({
        name: i === 1 ? 'the fixture has its baseline commit ' + base : 'assertion ' + i, passed: true,
      }));
      return { root, scenario: name, commands, assertions, verdict: 'pass' };
    };
    const left = make('node', nodeExe, 200), right = make('rust', rustExe, 300);
    const output = (r, i) => JSON.parse(Buffer.from(r.commands[i].stdoutBytes));
    const leftPackage = output(left, 1), rightPackage = output(right, 1);
    assert.notEqual(leftPackage.candidate.commit, rightPackage.candidate.commit);
    assert.notEqual(leftPackage.rounds[1].commit.staging.commit, rightPackage.rounds[1].commit.staging.commit);
    assert.notEqual(output(left, 11).commit, output(right, 11).commit);
    compare(left, right, nodeExe, rustExe);
    const reauthored = make('reauthored', rustExe, 400, { authorDelay: 1 });
    assert.throws(() => compare(left, reauthored, nodeExe, rustExe), /applied commit metadata/);
    const laterCommitter = make('later-committer', rustExe, 500, { committerDelay: 1 });
    assert.throws(() => compare(left, laterCommitter, nodeExe, rustExe), /applied commit metadata/);
    const earlier = rightPackage.rounds[0].commit.commit;
    const approved = rightPackage.candidate.commit;
    const fail = (pattern, mutate) => {
      const altered = structuredClone(right);
      mutate(altered);
      assert.throws(() => compare(left, altered, nodeExe, rustExe), pattern);
    };
    const changeOutput = (r, i, change) => {
      const data = output(r, i);
      change(data);
      r.commands[i].stdoutBytes = encode(data);
    };
    fail(/flow args argv/, r => { r.commands[9].argv[3] = r.commands[1].argv[3]; });
    fail(/cwd/, r => { r.commands[11].cwd = r.commands[1].cwd; });
    fail(/step 10 argv/, r => { r.commands[10].argv[2] = r.commands[7].argv[2]; });
    fail(/step 2 argv/, r => { r.commands[2].argv.reverse(); });
    fail(/step 5 stderrBytes/, r => { r.commands[5].stderrBytes = r.commands[4].stderrBytes; });
    fail(/invalid runId/, r => changeOutput(r, 1, pkg => { pkg.runId = 'not-a-run'; }));
    fail(/stderrBytes progress/, r => {
      r.commands[1].stderrBytes = bytes(Buffer.from(r.commands[1].stderrBytes).toString().replace('-review-1', '-review-2'));
    });
    fail(/candidate\.ref/, r => changeOutput(r, 2, status => { status.candidate.ref = status.candidate.ref.replace(/2$/, '1'); }));
    fail(/evidence\.0\.log/, r => changeOutput(r, 1, pkg => {
      pkg.rounds[0].checks.evidence[0].log = pkg.rounds[1].checks.evidence[0].log;
    }));
    fail(/checkout/, r => changeOutput(r, 1, pkg => {
      pkg.rounds[0].checks.checkout = pkg.rounds[0].checks.checkout.replace(r.root, left.root);
    }));
    fail(/applied candidate/, r => changeOutput(r, 7, receipt => { receipt.commit = earlier; }));
    fail(/moved candidateCommit/, r => changeOutput(r, 11, receipt => { receipt.candidateCommit = approved; }));
    fail(/applied branch/, r => changeOutput(r, 11, receipt => { receipt.commit = approved; }));
    fail(/completed status result/, r => changeOutput(r, 8, status => { status.result.application.commit = earlier; }));
    fail(/invalid check ms/, r => changeOutput(r, 1, pkg => { pkg.rounds[0].checks.evidence[0].ms = '1'; }));
    fail(/repeated check ms/, r => changeOutput(r, 8, status => { status.result.verification.evidence[0].ms++; }));
    fail(/step 3 stdoutBytes/, r => { r.commands[3].stdoutBytes.push(32); });
    fail(/assertions/, r => { r.assertions[5].name = 'changed assertion'; });
    const [withLeftText, withRightText] = [left, right].map(r => {
      const copy = structuredClone(r);
      changeOutput(copy, 3, receipt => { receipt.reason += ' ' + receipt.runId + ' in ' + r.root; });
      return copy;
    });
    assert.throws(() => compare(withLeftText, withRightText, nodeExe, rustExe), /step 3 stdoutBytes/);
    const [withLeftCommit, withRightCommit] = [left, right].map(r => {
      const copy = structuredClone(r);
      changeOutput(copy, 3, receipt => { receipt.reason += ' ' + output(r, 1).candidate.commit; });
      return copy;
    });
    assert.throws(() => compare(withLeftCommit, withRightCommit, nodeExe, rustExe), /step 3 stdoutBytes/);
    // A record can agree byte for byte on the claims and still name a ref that
    // does not lead to the reviewed object in its repository.
    const pkg = JSON.parse(Buffer.from(right.commands[1].stdoutBytes));
    git(right.commands[1].cwd, 'update-ref', pkg.candidate.ref, earlier);
    assert.throws(() => compare(left, right, nodeExe, rustExe), /candidate ref/);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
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
{
  const scenario = 'cli-commands';
  const bytes = text => [...Buffer.from(text)];
  const json = value => bytes(JSON.stringify(value, null, 2));
  const gateway = 'repo/.agent-tmp/gateway';
  const make = (root, exe, checkout, pid, at, nativeFixture = false) => {
    const roles = path.join(checkout, 'roles');
    const roleNames = ['architecture-review', 'art-critic', 'checkout-review', 'code-patch', 'code-review',
      'flow-brief', 'flow-patch', 'flow-work', 'package-work', 'text'];
    const roleFiles = roleNames.map(role => [`${role}.json`, json({ mode: 'expert', model: 'fake-model', effort: 'low' })]);
    const signed = path.join(root, scenario), unsigned = path.join(root, `${scenario}-unsigned`);
    const signedHome = path.join(signed, 'codex-home');
    const fake = nativeFixture
      ? path.join(path.dirname(exe), 'zodchi-e2e-fake-codex' + (process.platform === 'win32' ? '.exe' : ''))
      : path.join(checkout, 'scripts', 'e2e', 'fake-codex.mjs');
    const command = (dir, argv, code, stdoutBytes, stderrBytes = []) => {
      const git = argv[0] === '-c';
      return { program: git ? 'git' : exe, argv, cwd: git ? root : path.join(dir, 'repo'), code, stdoutBytes, stderrBytes,
        timedOut: false, env: { HOME: path.join(dir, 'home'), USERPROFILE: path.join(dir, 'home'), ZODCHI_HOME: path.join(dir, 'zodchi-home'),
          CODEX_HOME: path.join(dir, 'codex-home'), ZODCHI_ROLES: argv[0] === 'roles' ? roles : path.join(dir, 'roles'), ZODCHI_CODEX_BIN: fake,
          ZODCHI_CHECK_SLOT_DIR: path.join(dir, 'check-slot'), GIT_TERMINAL_PROMPT: '0', LC_ALL: 'C', TZ: 'UTC' } };
    };
    const init = dir => command(dir, ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(dir, 'repo')], 0, []);
    const account = { name: 'default', codexHome: signedHome, connected: true, email: 't***@example.org', plan: 'plus',
      ordinaryUsageAllowed: true, primary: { usedPercent: 1 }, secondary: null, credits: { hasCredits: false, balance: '0' } };
    const request = { role: { name: 'ask', kind: 'text', mode: 'expert', model: 'fake-model', effort: 'low', instructions: '',
      outputSchema: null, timeoutMin: 30 }, prompt: 'hi\n', images: [], credits: false, paid: false, resume: null };
    const time = new Date(at);
    const start = process.platform === 'win32' ? String(BigInt(time.valueOf()) * 10000n + 116444736000000000n)
      : time.toUTCString().replace(/^(\w+), (\d+) (\w+) (\d+) ([\d:]+) GMT$/, '$1 $3 $2 $5 $4');
    const job = { key: 's1', role: 'ask', kind: 'text', mode: 'expert', status: 'auth_required',
      requestSha256: createHash('sha256').update(JSON.stringify(request)).digest('hex'), root: path.join(unsigned, 'repo'),
      dir: path.join(unsigned, gateway, 's1'), workerPid: pid + 2, codexPid: pid + 3, codexStart: start,
      createdAt: at, startedAt: at, codexSpawnAt: at, finishedAt: at, turnRequestedAt: null, turnStartedAt: null,
      account: null, accountsSkipped: [{ account: 'default', reason: 'not signed in to a ChatGPT subscription' }],
      error: "Codex is not signed in to a ChatGPT subscription. Sign in yourself: codex login (with CODEX_HOME set to the account's home)." };
    const exits = bytes(`${pid}\n${pid + 1}\n`);
    const commands = [init(signed), command(signed, ['help'], 0, bytes('Usage: zodchi\n')),
      command(signed, ['frobnicate'], 1, bytes('Usage: zodchi\n')),
      command(signed, ['roles'], 0, json(roleNames.map(role => ({ role, kind: 'text', mode: 'expert', model: 'fake-model', effort: 'low',
        description: 'Shipped rôle', source: path.join(roles, `${role}.json`) })))),
      { ...command(signed, ['account'], 0, json({ ...account, accounts: [account] })), fakeExitedBytes: bytes(`${pid}\n`) },
      { ...command(signed, ['check', '--role', 'ask'], 0, json({ role: 'ask', account: 'default', ok: true, sandbox: 'read-only' })), fakeExitedBytes: exits },
      init(unsigned), command(unsigned, ['run', '--role', 'ask', '--key', 's1', '--prompt', path.join(unsigned, 'prompts', 'p.md'),
        '--wait-sec', '60'], 2, json({ job, created: true }))];
    const effects = { 'codex-stderr.log': [], 'final.json': json(job), 'job.json': json(job), 'request.json': json(request),
      'worker.lock': json({ pid: pid + 2, start }) };
    const observe = (dir, connected) => ({ dir, codexFiles: connected ? ['fake-auth.json', 'fake-exited'] : ['fake-exited'],
      jobs: connected ? null : ['s1'], jobFiles: connected ? null : Object.keys(effects), files: {
        'repo/.git/HEAD': bytes('ref: refs/heads/main\n'), 'repo/.gitignore': bytes('.agent-tmp/\n'),
        'roles/ask.json': bytes('{"description":"plain text","mode":"expert","model":"fake-model","effort":"low"}'),
        'codex-home/fake-auth.json': connected ? bytes('{}') : null, 'codex-home/fake-turns.jsonl': null,
        'codex-home/fake-exited': connected ? exits : bytes(`${pid + 3}\n`), 'prompts/p.md': connected ? null : bytes('hi\n'),
        ...Object.fromEntries(Object.entries(effects).map(([name, value]) => [`${gateway}/s1/${name}`, connected ? null : value])),
      } });
    const assertions = ['git init repo', 'help prints the usage', 'an unknown command exits 1', 'roles prints a list',
      'every role of this repository loads', 'the repository has its roles (10)', 'account shows the sign-in, masked',
      'check opens the thread of the role and starts no turn', 'no turn ran', 'git init repo',
      'without a sign-in the job ends auth_required'].map(name => ({ name, passed: true }));
    return { scenario, root, verdict: 'pass', commands, assertions, shippedRoles: { dir: roles, files: roleFiles },
      worlds: [observe(signed, true), observe(unsigned, false)] };
  };
  const left = make(path.resolve('node-cli'), nodeExe, path.resolve('pinned-source'), 100, '2026-11-29T12:01:00.000Z');
  const right = make(path.resolve('rust-cli'), rustExe, path.resolve('candidate-source'), 200, '2026-11-29T12:01:01.000Z', true);
  compare(left, right, nodeExe, rustExe);
  const editOutput = (r, i, edit) => {
    const value = JSON.parse(Buffer.from(r.commands[i].stdoutBytes));
    edit(value);
    r.commands[i].stdoutBytes = json(value);
  };
  for (const [pattern, edit] of [
    [/step 4 fixture env/, r => { r.commands[4].env.ZODCHI_CODEX_BIN = left.commands[4].env.ZODCHI_CODEX_BIN; }],
    [/step 4 fixture env/, r => {
      const signed = r.commands[4].env, unsigned = r.commands[7].env;
      [signed.CODEX_HOME, unsigned.CODEX_HOME] = [unsigned.CODEX_HOME, signed.CODEX_HOME];
    }],
    [/masked signed account/, r => editOutput(r, 4, account => {
      account.codexHome = account.accounts[0].codexHome = r.commands[7].env.CODEX_HOME;
    })],
    [/role list/, r => editOutput(r, 3, roles => roles.reverse())],
    [/role source/, r => editOutput(r, 3, roles => { roles[0].source = path.join(left.shippedRoles.dir, 'architecture-review.json'); })],
    [/step 3 stdoutBytes/, r => editOutput(r, 3, roles => { roles[0].model = 'wrong-model'; })],
    [/shipped role bytes/, r => { r.shippedRoles.files[0][1] = json({ frame: 'changed.md' }); }],
    [/step 7 exit/, r => { r.commands[7].code = 1; }],
    [/zero fake turns/, r => { r.worlds[1].files['codex-home/fake-turns.jsonl'] = bytes('{"prompt":"hi"}\n'); }],
    [/worker.lock PID/, r => { r.worlds[1].files[`${gateway}/s1/worker.lock`] = json({ pid: 999, start: 'unused' }); }],
    [/final.json and CLI job/, r => editOutput(r, 7, report => { report.job.finishedAt = '2026-11-29T12:01:02.000Z'; })],
    [/step 2 stderrBytes/, r => { r.commands[2].stderrBytes = [255]; }],
    [/unsigned job file effects/, r => { r.worlds[1].files[`${gateway}/s1/codex-stderr.log`] = bytes('changed\n'); }],
  ]) {
    const changed = structuredClone(right);
    edit(changed);
    assert.throws(() => compare(left, changed, nodeExe, rustExe), pattern);
  }
}
{
  const nodeSource = path.resolve('historical-source');
  const native = path.join(path.dirname(rustExe), 'zodchi-e2e-fake-codex-flow' + (process.platform === 'win32' ? '.exe' : ''));
  const oracle = path.join(nodeSource, 'scripts', 'e2e', 'fake-codex-flow.mjs');
  const recorded = (program, codexBin) => ({
    scenario: 'flow-method-question-resume', commands: [{ program, codexBin }],
  });
  for (const [left, right] of [[native, native], [oracle, oracle], [undefined, native]]) {
    assert.throws(() => compare(recorded(nodeExe, left), recorded(rustExe, right), nodeExe, rustExe, nodeSource), /wrong Flow fixture/);
  }
}
if (process.argv.includes('--unit-only')) process.exit(0);
const run = (...args) => spawnSync(process.execPath, [pair, ...args, scenario], { encoding: 'utf8' });
const positive = run();
assert.equal(positive.status, 0, positive.stderr);
const receipt = positive.stdout.match(/^pair result: (.+)\r?$/m);
assert.ok(receipt, positive.stdout);
const result = JSON.parse(fs.readFileSync(receipt[1], 'utf8'));
assert.equal(result.scenario, scenario);
assert.equal(result.verdict, 'pass');
assert.match(result.oracle.revision, /^[a-f0-9]{40}$/);
assert.equal(result.comparator.revision, result.harness.revision);
assert.match(result.comparator.sha256, /^[a-f0-9]{64}$/);
assert.match(result.harness.sha256, /^[a-f0-9]{64}$/);
assert.deepEqual(result.executables.oracle, result.executables.candidate);
assert.deepEqual(result.executables.rust, result.executables.candidate);
assert.equal(Object.keys(result.executables.candidate).length, 2);
for (const hash of Object.values(result.executables.candidate)) assert.match(hash, /^[a-f0-9]{64}$/);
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
