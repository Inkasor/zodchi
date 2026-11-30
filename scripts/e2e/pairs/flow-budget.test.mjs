import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import path from 'node:path';
import test from 'node:test';
import { compare, scenarios } from './flow-budget.mjs';

const [budget, noProgress] = scenarios;
const bytes = value => [...Buffer.from(value)];

function command(program, cwd, argv, code, stdout = '', stderr = '', flow = true) {
  return { program, cwd, argv, code, stdout, stderr, stdoutBytes: bytes(stdout), stderrBytes: bytes(stderr), timedOut: false,
    ...(flow ? { codexBin: '<flow-fixture>' } : {}) };
}

function record(scenario, rust) {
  const root = path.resolve(rust ? 'budget-rust' : 'budget-node');
  const exe = path.join(root, 'bin', 'zodchi');
  const dir = path.join(root, scenario);
  const cwd = path.join(dir, 'repo');
  const slash = cwd.replaceAll('\\', '/');
  const folded = process.platform === 'win32' ? slash.toLowerCase() : slash;
  const slug = folded.replace(/[^a-z0-9]/gi, '-').slice(-16) + '-' + createHash('sha256').update(folded).digest('hex').slice(0, 12);
  const args = path.join(dir, rust ? 'args-00000000-0000-4000-8000-000000000001.json' : 'args-aface111-aaaa-4ccc-9ddd-eeeeeeeeeeee.json');
  const runId = rust ? '20261125-024212-aaaaaa' : '20261125-024213-bbbbbb';
  const base = 'a'.repeat(40);
  const journal = path.join(dir, 'zodchi-home', 'flows', runId);
  const limited = scenario === budget;
  const tree = limited ? '6ac7fb63e688c71a245d52150d6b3277f97c4b80' : '573557f5c1cc352b0138054b0ee337e5b1d892a0';
  const checkout = path.join(dir, 'zodchi-home', 'flow-checks', slug, 'checkout');
  const evidence = (limited ? [['node test/math.test.mjs', 'checks', 0], ['node smoke.mjs', 'args.verify', 0]] : [['node test/math.test.mjs', 'checks', 1]])
    .map(([cmd, source, exitCode], i) => ({ command: cmd, source, exitCode, note: '', ms: rust ? 90 + i : 128 + i,
      log: journal + path.sep + (limited ? 'logs/checks-1' : 'logs/checks-1.1') + path.sep + `${source.replace('.', '-')}-1.log` }));
  const verifiedBy = limited ? 'args.verify' : 'none';
  const verification = { ...(limited ? { checkout, tree } : {}), evidence, verifiedBy,
    stamp: limited ? 'Verified: checks exit 0; args.verify exit 0' : 'Verified: none',
    note: limited ? '' : 'not verified by running: the checks of round 1 failed' };
  const checks = { ok: limited, tree, checkout, evidence, ...(limited ? {} : { noProgress: true }) };
  const entry = { runId, base, journal, workflow: 'code-package', version: '1', label: 'clamp', mode: limited ? 'agent' : 'expert',
    write: { changed: [`${slash}/src/math.mjs`] }, verifiedBy, verification };
  const budgetRow = (callLimit, writerCalls, reviewerCalls, checkRuns) => ({ callLimit, writerCalls, reviewerCalls, checkRuns, minutesRemaining: null });
  const commands = [command('git', root, ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], 0, '', '', false)];
  if (!rust) {
    delete commands[0].stdout;
    delete commands[0].stderr;
  }
  const observations = [];
  const observe = (name, value) => observations.push({ fixture: scenario, afterCommands: commands.length, name, value });
  const progress = turn => `${runId}: ${turn} · codex/${turn === 'review 1' ? 'fake-reviewer high' : `fake-writer ${limited ? 'xhigh' : 'medium'}`} · flow-${runId}-${turn.replaceAll(' ', '-')}\n`;
  const flow = (argv, code, result, stderr = '') => commands.push(command(exe, cwd, ['flow', ...argv], code,
    result === undefined ? '' : JSON.stringify(result, null, 2) + '\n', stderr));
  const start = ['code-package', '--args', args];
  const resume = ['code-package', '--resume', runId];
  const names = ['git init repo', 'the fixture has its baseline commit ' + base, 'the fixture copy has the seed baseline commit'];
  if (limited) {
    const steps = ['write', 'write continue 1', 'write continue 2', 'review 1'];
    const question = 'The package budget for new model calls is exhausted.';
    flow(start, 75, undefined, progress(steps[0]) + progress(steps[1]) + 'zodchi flow: cut after submit write continue 1 (ZODCHI_FLOW_CUT)\n');
    flow(resume, 2, { ...entry, rounds: [], status: 'waiting', stoppedAt: 'budget at review 1', question,
      next: `Extend the budget with zodchi flow budget ${runId} --add-calls <n> or --add-minutes <n>, then resume.`, budget: budgetRow(3, 3, 0, 1) }, progress(steps[2]));
    observe('claimWhileWaiting', 'open');
    flow(['status', runId], 0, { runId, repo: cwd, journal, workflow: 'code-package', status: 'waiting', step: 'review 1', event: 'waiting', reason: 'budget', question, budget: budgetRow(3, 3, 0, 1) });
    flow(['budget', runId, '--add-calls', '1'], 0, { runId, status: 'ready', budget: budgetRow(4, 3, 0, 1) });
    const reviewFile = journal + path.sep + 'reviews/review-1.json';
    flow(resume, 0, { ...entry, approved: true, verdict: 'approved', budget: budgetRow(4, 3, 1, 1), rounds: [{
      n: 1, verdict: 'approved', verification, checks, review: { verdict: 'approved', reviewFile },
      commit: { parent: base, commit: (rust ? 'c' : 'd').repeat(40), files: ['src/math.mjs'], tree },
    }] }, progress(steps[3]));
    observe('stepsAfterReview', steps);
    names.push('the first automatic continuation has a submitted key', 'the next unsent call waits for a budget decision',
      'status explains why it is waiting', 'one decision extends the package budget', 'resuming reuses earlier keys and runs the pending review once');
  } else {
    flow(start, 2, { ...entry, stoppedAt: 'checks (same failure on unchanged candidate: checks exit 1)',
      budget: budgetRow(10, 2, 0, 2), rounds: [{ n: 1, checks }] }, progress('write') + progress('fix 1.1'));
    observe('stepsAfterStop', ['write', 'fix 1.1']);
    names.push('the stop names the lack of progress', 'the remaining fixes are spared');
  }
  return { exe, data: { scenario, root, verdict: 'pass', commands, observations, assertions: names.map(name => ({ name, passed: true })) } };
}

function editOutput(record, index, edit) {
  const row = record.commands[index];
  const json = JSON.parse(row.stdout);
  edit(json);
  row.stdout = JSON.stringify(json, null, 2) + '\n';
  row.stdoutBytes = bytes(row.stdout);
}

function pair(scenario, edit = () => {}, both = false) {
  const left = record(scenario, false);
  const right = record(scenario, true);
  edit(right.data);
  if (both) edit(left.data);
  return compare(left.data, right.data, left.exe, right.exe);
}

test('accepts the four-call budget lifecycle and the stopped repair loop', () => {
  assert.deepEqual(scenarios, ['flow-package-budget', 'flow-package-no-progress']);
  for (const scenario of scenarios) assert.doesNotThrow(() => pair(scenario));
});

test('rejects changed usage and publication even when both lanes agree', () => {
  for (const [index, field, value] of [[2, 'writerCalls', 2], [3, 'checkRuns', 2], [4, 'callLimit', 5], [5, 'reviewerCalls', 2]]) {
    assert.throws(() => pair(budget, trace => editOutput(trace, index, r => { r.budget[field] = value; }), true), /budget counts/);
  }
  assert.throws(() => pair(noProgress, t => editOutput(t, 1, r => { r.budget.checkRuns = 3; }), true), /budget counts/);
  assert.throws(() => pair(budget, t => editOutput(t, 5, r => { r.rounds[0].commit.files = ['src/other.mjs']; }), true), /published round evidence/);
  assert.throws(() => pair(noProgress, t => editOutput(t, 1, r => { r.rounds[0].commit = {}; }), true), /failed round publication/);
});

test('rejects changed paths, repeated repair work and dropped assertions', () => {
  assert.throws(() => pair(budget, t => editOutput(t, 5, r => { r.journal += '-other'; })), /journal/);
  assert.throws(() => pair(budget, t => editOutput(t, 2, r => { r.verification.evidence[0].log += '.old'; })), /log/);
  assert.throws(() => pair(noProgress, t => t.observations[0].value.push('fix 1.1')), /steps after stop/);
  assert.throws(() => pair(budget, t => t.assertions.splice(5, 1)), /ordered assertions/);
});

test('preserves JSON wire bytes, unknown fields and required text views', () => {
  assert.throws(() => pair(budget, t => editOutput(t, 4, r => { r.unknown = r.runId; }), true), /command 4 bytes/);
  assert.throws(() => pair(budget, t => {
    const row = t.commands[4];
    row.stdout += ' ';
    row.stdoutBytes = bytes(row.stdout);
  }), /command 4 bytes/);
  assert.throws(() => pair(noProgress, t => { delete t.commands[1].stdout; }), /stdout view/);
  assert.throws(() => pair(noProgress, t => { t.commands[1].timedOut = true; }), /timeout/);
});
