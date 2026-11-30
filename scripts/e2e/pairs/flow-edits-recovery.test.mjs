import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { compare, scenarios } from './flow-edits-recovery.mjs';

const approve = 'flow-edits-approve';
const closeError = 'flow-claim-close-error';
const reconcile = 'flow-index-reconcile-worktree';
const rollback = 'flow-index-rollback';
const math = 'src/math.mjs';
const other = 'src/other.mjs';
const original = 'export const clamp = (x, lo, hi) => x;\n';
const fixed = 'export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n';
const edited = ('// Keep x inside the range.\n' + fixed).replaceAll('\n', '\r\n');
const sideFile = 'export const other = 1;\n';
const checks = ['node test/math.test.mjs'];
const verify = ['node smoke.mjs'];
const steps = ['write', 'review 1'];
const bytes = text => [...Buffer.from(text)];
const json = value => bytes(JSON.stringify(value) + '\n');
const hash = (kind, data) => createHash('sha1').update(Buffer.from(kind + ' ' + data.length + '\0')).update(data).digest('hex');
const blob = text => hash('blob', Buffer.from(text));

function tree(entries) {
  const input = entries.map(([mode, name, oid]) => Buffer.concat([
    Buffer.from(mode + ' ' + name + '\0'), Buffer.from(oid, 'hex'),
  ]));
  return hash('tree', Buffer.concat(input));
}

function candidateTree(contents, sideContents) {
  const check = 'import { clamp } from "../src/math.mjs";\nif (clamp(5, 0, 3) !== 3 || clamp(-1, 0, 3) !== 0) { console.error("clamp is wrong"); process.exit(1); }\nconsole.log("clamp ok");\n';
  return tree([
    ['100644', '.gitignore', blob('.agent-tmp/\n')],
    ['100644', 'REVIEW.md', blob('# Review focus\n\nFlag:\n- A clamp that lets a value out of its range (REVIEW-BASE-MARKER).\n')],
    ['100644', 'smoke.mjs', blob('import { clamp } from "./src/math.mjs";\nconsole.log("smoke", clamp(9, 1, 4));\nprocess.exit(process.argv.includes("--fail") ? 1 : 0);\n')],
    ['40000', 'src', tree([['100644', 'math.mjs', blob(contents)], ['100644', 'other.mjs', blob(sideContents)]])],
    ['40000', 'test', tree([['100644', 'math.test.mjs', blob(check)]])],
  ]);
}

// Independent in-memory receipts with disposable paths and different generated
// values. No scratch artifacts are needed to compare the activation records.
function receipt(lane, scenario) {
  const root = path.resolve(os.tmpdir(), 'zodchi-edits-comparer-fixture-' + lane);
  const dir = path.join(root, scenario);
  const exe = path.join(root, 'bin', process.platform === 'win32' ? 'zodchi.exe' : 'zodchi');
  const repo = path.join(dir, 'repo');
  const home = path.join(dir, 'zodchi-home');
  const run = '20261129-123456-00000' + lane;
  const journal = path.join(home, 'flows', run);
  const args = path.join(dir, 'args-00000000-0000-4000-8000-00000000000' + lane + '.json');
  const slash = repo.split(path.sep).join('/');
  const folded = process.platform === 'win32' ? slash.toLowerCase() : slash;
  const slug = folded.replace(/[^A-Za-z0-9]/gu, '-');
  const digest = createHash('sha256').update(folded).digest('hex').slice(0, 12);
  const checkout = path.join(home, 'flow-checks', slug.slice(-16) + '-' + digest, 'checkout');
  const clampClaim = path.join(dir, 'home', '.zodchi', 'packages', slug, 'clamp.json');
  const seed = String(lane).repeat(40);
  const base = scenario === approve ? 'a'.repeat(39) + lane : seed;
  const commit = 'b'.repeat(39) + lane;
  const candidate = candidateTree(scenario === approve ? edited : fixed,
    scenario === rollback ? 'export const other = 2;\n' : sideFile);
  const paths = scenario === rollback ? [math, other] : [math];
  const cmd = (program, argv, cwd, code, stdout = [], stderr = []) => ({
    program, argv, cwd, code, stdoutBytes: stdout, stderrBytes: stderr, timedOut: false,
  });
  const commands = [cmd('git', ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], root, 0)];
  const observations = [];
  const git = (argv, text) => commands.push(cmd('git', ['-C', repo, ...argv], repo, 0, bytes(text)));
  const start = ['flow', 'code-package', '--args', args];
  const resume = ['flow', 'code-package', '--resume', run];
  const flow = (argv, code, output, progress = '') => commands.push(cmd(exe, argv, repo, code, output ? json(output) : [], bytes(progress)));
  const observe = (name, value) => observations.push({ fixture: scenario, afterCommands: commands.length, name, value });

  const evidence = [
    { command: checks[0], source: 'checks', exitCode: 0, log: journal + path.sep + 'logs/checks-1' + path.sep + 'checks-1.log', ms: lane },
    { command: verify[0], source: 'args.verify', exitCode: 0, log: journal + path.sep + 'logs/checks-1' + path.sep + 'args-verify-1.log', ms: lane + 11 },
  ];
  const verification = { checkout, evidence, tree: candidate };
  const result = {
    runId: run, base, journal, label: 'clamp', workflow: 'code-package',
    verdict: 'approved', approved: true, write: { changed: paths.map(name => slash + '/' + name) },
    verification,
    rounds: [{
      n: 1, verdict: 'approved', checks: { ok: true, ...verification }, verification,
      commit: { commit, parent: base, tree: candidate, files: paths },
      review: { verdict: 'approved', reviewFile: journal + path.sep + 'reviews/review-1.json' },
    }],
    extra: { keep: ['nested', { ms: 17, runId: 'literal' }] },
  };
  const writeLine = run + ': write · codex/fake-writer medium · flow-' + run + '-write\n';
  const reviewLine = run + ': review 1 · codex/fake-reviewer high · flow-' + run + '-review-1\n';
  const cutLine = step => 'zodchi flow: cut after ' + step + ' (ZODCHI_FLOW_CUT)\n';
  const range = base + '..HEAD';
  const labels = ['git init repo', 'the fixture has its baseline commit ' + seed, 'the fixture copy has the seed baseline commit'];

  if (scenario === approve) {
    git(['rev-parse', 'HEAD'], base + '\n');
    flow(start, 75, undefined, writeLine + cutLine('apply write'));
    observe('mathAfterApply', bytes(edited));
    flow(resume, 0, result, reviewLine);
    git(['rev-list', '--count', range], '1\n');
    labels.push(
      'cut after applying both edits', 'only the addressed ranges change and new lines use CRLF',
      'the recorded plan is reconciled, checked and committed once',
    );
  } else if (scenario === closeError) {
    flow(start, 75, undefined, writeLine + reviewLine + cutLine('result'));
    flow(resume, 2, {
      ...result, approved: false, verdict: 'blocked', stoppedAt: 'infrastructure at close claim',
      infra: 'cannot parse claim ' + clampClaim + ': EOF while parsing an object at line 1 column 1',
      claimLeftOpen: clampClaim,
      next: 'Resolve the claim error, then resume this run to finish closing it.',
    });
    flow(resume, 0, result);
    observe('claimAfterResume', 'done');
    git(['rev-list', range], commit + '\n');
    labels.push(
      'cut after saving the result', 'an unreadable claim prevents approval', 'the error includes the actual closure failure',
      'the retry closes the claim and returns the saved verdict',
    );
  } else if (scenario === reconcile) {
    const working = fixed + '// Updated while the run was stopped.\n';
    const newTree = candidateTree(working, sideFile);
    flow(start, 75, undefined, writeLine + cutLine('index 1'));
    flow(resume, 2, {
      runId: run, base, journal, label: 'clamp', workflow: 'code-package',
      write: result.write, verification, rounds: [],
      stoppedAt: 'commit (the work tree changed after the checks)',
      next: 'A claimed file changed in the work tree after the checks of round 1 ran: the checked tree '
        + candidate + ' is not the tree now (' + newTree + '). Nothing was committed.',
    });
    git(['diff', '--cached', '--name-only'], '');
    observe('mathAfterResume', bytes(working));
    git(['rev-list', range], '');
    labels.push(
      'cut after preparing the index', 'the checked tree is stale', 'the unpublished entry is no longer staged',
      "the user's edit stays in the work tree",
    );
  } else {
    flow(start, 75, undefined, writeLine + cutLine('apply write'));
    flow(resume, 75, undefined, cutLine('index 1'));
    flow(resume, 2, {
      runId: run, base, journal, label: 'clamp', workflow: 'code-package',
      write: result.write, verification, rounds: [],
      stoppedAt: 'infrastructure at commit 1',
      infra: 'git update-ref -m zodchi flow clamp: round 1 refs/heads/main ' + commit + ' ' + base
        + " failed (exit code: 128): fatal: in 'prepared' phase, update aborted by the reference-transaction hook",
      next: 'Fix the cause, then resume: zodchi flow code-package --resume ' + run
        + ' (it polls what was submitted), or with --rerun "commit 1" to run that step again under a new key. The claim ' + clampClaim + ' stays open meanwhile.',
    });
    git(['rev-parse', 'HEAD'], base + '\n');
    git(['diff', '--cached', '--name-only'], 'src/math.mjs\nunrelated.mjs\n');
    git(['show', ':src/other.mjs'], sideFile);
    flow(resume, 0, result, reviewLine);
    git(['rev-list', range], commit + '\n');
    labels.push(
      'cut before starting the checks', 'cut after adjusting the index and before moving the branch',
      'the reference transaction did not publish a commit',
      'the candidate version already staged by the user and the unrelated staging survive',
      'the index entry changed by the engine returned to its original blob',
      'after the error is cleared, the saved run finishes without a second writer turn',
    );
  }
  observe('stepsAfterResume', scenario === reconcile ? ['write'] : steps.slice());
  const assertions = labels.map(name => ({ name, passed: true }));
  return { exe, trace: { root, scenario, verdict: 'pass', commands, assertions, observations } };
}

function rustViews(trace) {
  for (const command of trace.commands) {
    for (const field of ['stdout', 'stderr']) {
      const raw = command[field + 'Bytes'];
      if (raw) command[field] = Buffer.from(raw).toString();
    }
  }
  return trace;
}

function pair(edit, { scenario = approve, editBoth = false } = {}) {
  const a = receipt(1, scenario), b = receipt(2, scenario);
  edit?.(b.trace);
  if (editBoth) edit(a.trace);
  return compare(a.trace, rustViews(b.trace), a.exe, b.exe);
}

function output(trace, index, edit) {
  const command = trace.commands[index];
  const value = JSON.parse(Buffer.from(command.stdoutBytes));
  edit(value);
  command.stdoutBytes = json(value);
}

test('exports the six original IDs and accepts independently generated values in their observed roles', () => {
  assert.deepEqual(scenarios, [
    approve, 'flow-edits-refused', reconcile, rollback,
    closeError, 'flow-apply-claim-retry',
  ]);
  for (const scenario of [approve, reconcile, rollback, closeError]) assert.doesNotThrow(() => pair(undefined, { scenario }));
});

const negative = [
  ['missing checkpoint', trace => { trace.observations.shift(); }, /observation count/u],
  ['unexpected checkpoint', trace => { trace.observations.push({}); }, /observation count/u],
  ['swapped checkpoints', trace => { trace.observations.reverse(); }, /observation mathAfterApply/u],
  ['wrong observation fixture', trace => { trace.observations[0].fixture = rollback; }, /observation mathAfterApply/u],
  ['wrong observation command position', trace => { trace.observations[0].afterCommands++; }, /observation mathAfterApply/u],
  ['missing trace bytes', trace => { delete trace.commands[3].stderrBytes; }, /stderr bytes required/u],
  ['reordered commands', trace => { [trace.commands[2], trace.commands[3]] = [trace.commands[3], trace.commands[2]]; }, /args path/u],
  ['changed assertion', trace => { trace.assertions[4].name = 'CRLF checked'; }, /ordered assertions/u],
  ['wrong actual binary', trace => { trace.commands[3].program = 'zodchi'; }, /executable/u],
  ['wrong cwd', trace => { trace.commands[3].cwd = trace.root; }, /cwd/u],
  ['wrong args fixture path', trace => { trace.commands[2].argv[3] = path.join(trace.root, path.basename(trace.commands[2].argv[3])); }, /args path/u],
  ['wrong repeated run', trace => { trace.commands[3].argv[3] = '20261129-123456-abcdef'; }, /argv/u],
  ['LF substituted for original CRLF', trace => {
    trace.observations[0].value = bytes(edited.replaceAll('\r\n', '\n'));
  }, /observation mathAfterApply/u],
  ['wrong number of published commits', trace => { trace.commands[4].stdoutBytes = bytes('2\n'); }, /Git rev-list stdout/u],
  ['wrong check checkout path', trace => output(trace, 3, data => { data.verification.checkout = trace.root; }), /verification.checkout/u],
  ['wrong repeated check duration', trace => output(trace, 3, data => { data.rounds[0].checks.evidence[0].ms++; }), /checks.evidence.0.ms/u],
  ['unexpected published file', trace => output(trace, 3, data => { data.rounds[0].commit.files.push(other); }), /commit tree and paths/u],
  ['changed unknown nested field', trace => output(trace, 3, data => { data.extra.keep[1].ms++; }), /stdoutBytes/u],
  ['duplicate unknown nested field', trace => {
    const command = trace.commands[3];
    command.stdoutBytes = bytes(Buffer.from(command.stdoutBytes).toString().replace('"ms":17', '"ms":17,"ms":17'));
  }, /duplicate JSON field/u],
  ['discarded output line ending', trace => { trace.commands[3].stdoutBytes.pop(); }, /stdoutBytes/u],
];

for (const [label, mutate, message] of negative) {
  test('rejects ' + label, () => assert.throws(() => pair(mutate), message));
}

test('rejects equal failures and the wrong scenario ID', () => {
  assert.throws(() => pair(trace => { trace.verdict = 'fail'; }, { editBoth: true }), /record verdict/u);
  assert.throws(() => pair(trace => { trace.scenario = rollback; }), /scenario ID/u);
});

test('rejects a shared scratch root and a Rust byte view that disagrees with its source', () => {
  const { trace, exe } = receipt(1, approve);
  assert.throws(() => compare(trace, rustViews(structuredClone(trace)), exe, exe), /lane roots must be independent/u);
  const b = receipt(2, approve);
  rustViews(b.trace).commands[2].stderr = '';
  assert.throws(() => compare(trace, b.trace, exe, b.exe), /stderr text view/u);
});

test('requires successful Git probes and preserves rollback index contents and commit identity', () => {
  assert.throws(() => pair(trace => {
    trace.commands[3].code = 128;
  }, { scenario: reconcile }), /Git diff exit/u);
  const options = { scenario: rollback };
  assert.throws(() => pair(trace => {
    trace.commands[5].stdoutBytes = bytes('src/math.mjs\nsrc/other.mjs\nunrelated.mjs\n');
  }, options), /Git diff stdout/u);
  assert.throws(() => pair(trace => {
    trace.commands[6].stdoutBytes = bytes('export const other = 2;\n');
  }, options), /Git show stdout/u);
  assert.throws(() => pair(trace => {
    output(trace, 7, data => { data.rounds[0].commit.commit = 'c'.repeat(40); });
  }, options), /publication reused the prepared commit/u);
  assert.throws(() => pair(trace => {
    trace.commands[8].stdoutBytes.push(...bytes('c'.repeat(40) + '\n'));
  }, options), /single published commit/u);
});

test('binds closure denial and retry to the claim path, saved verdict and recorded turns', () => {
  const options = { scenario: closeError };
  assert.throws(() => pair(trace => {
    output(trace, 2, data => { data.claimLeftOpen = trace.root; });
  }, options), /claimLeftOpen/u);
  assert.throws(() => pair(trace => {
    output(trace, 3, data => { data.extra.keep[1].ms++; });
  }, options), /closure retry reused result/u);
  assert.throws(() => pair(trace => {
    trace.observations[0].value = 'open';
  }, options), /observation claimAfterResume/u);
  assert.throws(() => pair(trace => {
    trace.observations[1].value.push('review 1');
  }, options), /observation stepsAfterResume/u);
});
