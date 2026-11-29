import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import path from 'node:path';
import test from 'node:test';
import { compare, scenarios } from './flow-asset-round.mjs';

const [resume, gate] = scenarios;
const bytes = text => [...Buffer.from(text)];
const summary = 'Make the shelf support check explicit';
const owner = 'accepted shelf support';

function record(scenario, rust) {
  const root = path.resolve(rust ? 'asset-rust' : 'asset-node');
  const exe = path.join(root, 'bin', 'zodchi');
  const dir = path.join(root, scenario);
  const repo = path.join(dir, 'repo');
  const ledger = path.join(repo, 'asset.ledger.json');
  const journalOf = id => path.join(dir, 'zodchi-home', 'flows', id);
  const base = '1'.repeat(40);
  const commands = [{ program: 'git', cwd: root, argv: ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')],
    code: 0, timedOut: false, stdoutBytes: [], stderrBytes: [], ...(rust ? { stdout: '', stderr: '' } : {}) }];
  const observations = [];
  const observe = (name, value) => observations.push({ fixture: scenario, afterCommands: commands.length, name, value });
  const flow = (argv, code, output, stderr = '') => {
    const stdout = output === undefined ? '' : JSON.stringify(output, null, 2) + '\n';
    commands.push({ program: exe, cwd: repo, argv: ['flow', ...argv], code, timedOut: false, codexBin: '<flow-fixture>',
      stdout, stderr, stdoutBytes: bytes(stdout), stderrBytes: bytes(stderr) });
  };
  const start = (stage, initial, code, output, stderr) => {
    const packageFile = path.join(dir, rust ? 'args-00000000-0000-4000-8000-000000000001.json' : 'args-01234567-89ab-4cde-8f01-23456789abcd.json');
    observe('assetPlanBeforeStart', bytes(JSON.stringify({
      repo, ledger, tmp: path.join(dir, 'asset-output'), label: 'shelf', stage, summary, package: packageFile,
    })));
    observe('ledgerBeforeStart', bytes(JSON.stringify(initial, null, 1) + '\n'));
    flow(['asset-round', '--args', path.join(dir, 'asset.json')], code, output, stderr);
  };
  const names = ['git init repo', 'the fixture has its baseline commit ' + base, 'the fixture copy has the seed baseline commit'];
  const initial = { method: 'timber', rounds: [] };
  if (scenario === gate) {
    const attempts = [
      [2, initial, 'The owner must choose a method for this stage first.'],
      [2, { method: 'timber', lookMethod: { afterRound: 1, name: 'split wood' }, rounds: [
        { n: 1, owner: 'accepted blockout' }, { n: 2, owner: 'revise' }, { n: 3, owner: 'revise' }, { n: 4, owner: 'revise' },
      ] }, 'Three rounds since this method were tried without acceptance. Record a new method before continuing.'],
      [1, { method: 'timber', rounds: [{ n: 1, owner: null }] }, 'The owner still needs to judge the previous asset round.'],
    ];
    for (const [stage, before, refused] of attempts) start(stage, before, 2, { workflow: 'asset-round', approved: false, refused });
    observe('stepsAfterRefusal', []);
    names.push('the look stage needs a selected look method', 'an earlier acceptance does not reset the limit under a new method',
      'the refusal identifies the current method', 'an unjudged prior round spends no model turns');
  } else {
    const parentId = rust ? '20261125-210000-cc1122' : '20261125-220000-bb1122';
    const childId = rust ? '20261125-210001-cc3344' : '20261125-220001-bb3344';
    const time = rust ? '21:00:' : '22:00:';
    const parentJournal = journalOf(parentId);
    const childJournal = journalOf(childId);
    const steps = ['write', 'review 1'];
    const turns = `${childId}: write · codex/fake-writer medium · flow-${childId}-write\n` +
      `${childId}: review 1 · codex/fake-reviewer high · flow-${childId}-review-1\n`;
    start(1, initial, 75, undefined, turns + 'zodchi flow: cut after asset ledger (ZODCHI_FLOW_CUT)\n');
    const row = { n: 1, runId: parentId, label: 'shelf', stage: 1, change: summary,
      startedAt: `2026-11-25T${time}00.100Z`, finishedAt: `2026-11-25T${time}03.000Z`, stoppedAt: null, frames: [], owner: null, rubric: null };
    observe('ledgerAfterCut', { ...initial, rounds: [row] });

    const slash = repo.replaceAll('\\', '/');
    const folded = process.platform === 'win32' ? slash.toLowerCase() : slash;
    const slug = folded.replace(/[^a-z0-9]/gi, '-').slice(-16) + '-' + createHash('sha256').update(folded).digest('hex').slice(0, 12);
    const checkout = path.join(dir, 'zodchi-home', 'flow-checks', slug, 'checkout');
    const tree = '6ac7fb63e688c71a245d52150d6b3277f97c4b80';
    const evidence = [['node test/math.test.mjs', 'checks'], ['node smoke.mjs', 'args.verify']].map(([command, source], i) => ({
      command, source, exitCode: 0, note: '', ms: rust ? 30 + i : 50 + i,
      log: childJournal + path.sep + 'logs/checks-1' + path.sep + `${source.replace('.', '-')}-1.log`,
    }));
    const verification = { checkout, tree, evidence, verifiedBy: 'args.verify', stamp: 'Verified: checks exit 0; args.verify exit 0', note: '' };
    const actualLedger = path.toNamespacedPath(ledger);
    const changed = path.toNamespacedPath(repo).replaceAll('\\', '/').replace(/^\/\//, '/') + '/src/math.mjs';
    const published = { runId: childId, workflow: 'code-package', version: '1', label: 'clamp', mode: 'expert', base,
      journal: childJournal, approved: true, verdict: 'approved', write: { changed: [changed] }, verifiedBy: 'args.verify', verification, rounds: [{
        n: 1, verdict: 'approved', checks: { ...verification, ok: true }, verification,
        review: { verdict: 'approved', reviewFile: childJournal + path.sep + 'reviews/review-1.json' },
        commit: { parent: base, tree, files: ['src/math.mjs'], commit: (rust ? '3' : '4').repeat(40) },
      }] };
    const receipt = { runId: parentId, workflow: 'asset-round', version: '1', round: 1, ledger: actualLedger, journal: parentJournal,
      acceptedPrefix: 'accepted', approved: false, package: { ok: true, runId: childId, output: published }, frames: [], stoppedAt: null };
    const replay = ['asset-round', '--resume', parentId];
    flow(replay, 2, { ...receipt, status: 'waiting', question: "Record the owner's one-line verdict for this exact round." });
    observe('stepsWhileWaiting', steps);
    flow(['reply', parentId, '--file', path.join(dir, 'owner.txt')], 0, { runId: parentId, status: 'ready', step: 'owner verdict',
      ready: true, answeredQuestions: [1], resumeCommand: `zodchi flow asset-round --resume ${parentId} --detach` });
    flow(replay, 0, { ...receipt, owner, approved: true });
    observe('ledgerAfterAcceptance', { ...initial, rounds: [{ ...row, owner }] });
    observe('ownerAfterAcceptance', owner);
    observe('stepsAfterAcceptance', [...steps]);
    names.push('the parent stopped just after recording the ledger row', 'one round awaits its owner',
      'another CLI process sees the same pending round', 'the child model steps ran once', 'the owner verdict is attached to this run',
      'owner acceptance closes exactly one round', 'the ledger holds the exact verdict', 'acceptance never starts the child again');
  }
  return { exe, data: { scenario, root, verdict: 'pass', commands, observations, assertions: names.map(name => ({ name, passed: true })) } };
}

function changeOutput(trace, index, change) {
  const row = trace.commands[index];
  const data = JSON.parse(row.stdout);
  change(data);
  row.stdout = JSON.stringify(data, null, 2) + '\n';
  row.stdoutBytes = bytes(row.stdout);
}

function pair(scenario, change = () => {}, both = false) {
  const left = record(scenario, false);
  const right = record(scenario, true);
  change(right.data);
  if (both) change(left.data);
  compare(left.data, right.data, left.exe, right.exe);
}

test('accepts the resumed owner decision and all three gates', () => {
  assert.deepEqual(scenarios, ['flow-asset-round-resume', 'flow-asset-round-gate']);
  for (const scenario of scenarios) assert.doesNotThrow(() => pair(scenario));
});

test('rejects a reply to the child, a wrong owner verdict and changed child publication', () => {
  assert.throws(() => pair(resume, t => { t.commands[3].argv[2] = JSON.parse(t.commands[2].stdout).package.runId; }, true), /command 3 argv/);
  assert.throws(() => pair(resume, t => changeOutput(t, 3, r => { r.answeredQuestions = []; }), true), /owner reply receipt/);
  assert.throws(() => pair(resume, t => changeOutput(t, 4, r => { r.owner = 'accepted another asset'; }), true), /accepted owner receipt/);
  assert.throws(() => pair(resume, t => changeOutput(t, 4, r => { r.package.output.rounds[0].commit.commit = 'a'.repeat(40); })), /reused child receipt/);
});

test('rejects duplicate child work, publication at a gate and dropped assertions', () => {
  assert.throws(() => pair(resume, t => t.observations.at(-1).value.push('write', 'review 1'), true), /accepted child steps/);
  assert.throws(() => pair(gate, t => changeOutput(t, 2, r => { r.approved = true; }), true), /gate refusal/);
  assert.throws(() => pair(gate, t => t.observations.at(-1).value.push('write'), true), /refusal spent model turns/);
  assert.throws(() => pair(resume, t => t.assertions.pop()), /ordered assertions/);
});

test('checks the exact argument routes and bytes of every gate input', () => {
  assert.throws(() => pair(resume, t => { t.commands[3].argv[4] += '.old'; }), /command 3 argv/);
  assert.throws(() => pair(gate, t => {
    const item = t.observations[2];
    const plan = JSON.parse(Buffer.from(item.value));
    plan.tmp = path.join(t.root, 'outside');
    item.value = bytes(JSON.stringify(plan));
  }), /asset plan bytes/);
  assert.throws(() => pair(gate, t => t.observations[3].value.push(10)), /ledgerBeforeStart bytes/);
  assert.throws(() => pair(resume, t => changeOutput(t, 4, r => { r.ledger += '.old'; })), /ledger path/);
});
