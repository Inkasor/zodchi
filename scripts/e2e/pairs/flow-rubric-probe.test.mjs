import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import path from 'node:path';
import { test } from 'node:test';
import { compare, scenarios } from './flow-rubric-probe.mjs';

const [guard, resume] = scenarios;
const root = path.resolve('disposable-rubric-fixtures');
const nodeExe = path.join(root, 'node-bin', 'zodchi');
const rustExe = path.join(root, 'rust-bin', 'zodchi');
const pngHash = '60938aeff26780721e4790e8cc7128438808c8976f544295be548ad6e18a6ad7';
const asBytes = text => [...Buffer.from(text)];
const artifact = (file, text) => ({ path: file, bytes: asBytes(text) });
const list = (file, entries) => ({ path: file, entries });
const pretty = value => JSON.stringify(value, null, 2) + '\n';

function fixture(scenario, left) {
  const lane = left ? 'node' : 'rust';
  const scratch = path.join(root, lane);
  const dir = path.join(scratch, scenario);
  const repo = path.join(dir, 'repo');
  const jobs = path.join(repo, '.agent-tmp', 'gateway');
  const flows = path.join(dir, 'zodchi-home', 'flows');
  const run = left ? '20261129-101234-123abc' : '20261129-101235-456def';
  const seed = (left ? 'a' : 'b').repeat(40);
  const names = ['git init repo', 'the fixture has its baseline commit ' + seed, 'the fixture copy has the seed baseline commit'];
  const commands = [];
  const observations = [];
  function observe(name, value) {
    observations.push({ fixture: scenario, afterCommands: commands.length, name, value });
  }
  function command(argv, code, stdout = '', stderr = '') {
    const git = commands.length === 0;
    commands.push({
      program: git ? 'git' : left ? nodeExe : rustExe, argv, cwd: git ? scratch : repo, code, timedOut: false,
      ...(!git || !left ? { stdout, stderr } : {}), stdoutBytes: asBytes(stdout), stderrBytes: asBytes(stderr),
    });
  }
  command(['-c', 'init.defaultBranch=main', 'init', '-q', path.join(scratch, 'flow-seed', 'repo')], 0);
  observe('seedBaseline', seed);
  const start = ['flow', 'rubric-probe', '--args', path.join(dir, 'args.json')];
  if (scenario === guard) {
    command(start, 2, pretty({ workflow: 'rubric-probe', approved: false, refused: 'Set args.paid to true.' }));
    command(start, 2, pretty({ workflow: 'rubric-probe', approved: false, refused: 'args.frames[1] is incomplete.' }));
    observe('guardEffects', [1, 2].map(() => ({ flows: list(flows, null), jobs: list(jobs, null) })));
    names.push(
      'the caller explicitly authorizes the Decisions charge',
      'the refusal names the required authority',
      'all frames are checked before the first submission',
      'the invalid frame is named',
      'no run or paid intent exists',
    );
  } else {
    const keys = [1, 2].map(n => 'flow-' + run + '-frame-' + n);
    const again = ['flow', 'rubric-probe', '--resume', run];
    const framePaths = ['sound.png', 'defect.png'].map(name => path.join(dir, name));
    const answers = [{ outcome: 'pass', agreement: 0.98 }, { outcome: 'fail', agreement: 0.04 }];
    const frames = keys.map((key, i) => {
      const step = 'frame ' + (i + 1);
      command(i === 0 ? start : again, 75, '',
        run + ': ' + step + ' · openai/fixture-model  · ' + key + '\n' +
        'zodchi flow: cut after submit ' + step + ' (ZODCHI_FLOW_CUT)\n');
      names.push(i === 0 ? 'the CLI interrupted after submitting the first fixture frame' : 'the next CLI advances to the second frame');
      const folder = path.join(jobs, key);
      if (i === 0) observe('resumeRun', list(flows, [run]));
      observe('resumeJobs', {
        ...list(jobs, [...(left && i === 0 ? ['.claim.lock'] : []), ...keys.slice(0, i + 1)]),
        request: path.join(folder, 'request.json'), requestIsFile: true,
      });
      if (i === 0) observe('mutatedFrame', artifact(framePaths[1], 'new content from a neighboring editor'));
      const request = {
        role: { name: 'upright', kind: 'decisions', mode: 'expert', model: 'fixture-model',
          questions: [{ name: 'upright', type: 'predicate', instructions: 'Does the shelf look upright?', expect: true }] },
        prompt: 'The workshop shelf', images: [{ index: 0, ext: 'png', bytes: 70, sha256: pngHash }],
        credits: false, paid: true, resume: null,
      };
      const job = {
        key, dir: folder, root: repo, role: 'upright', kind: 'decisions', mode: 'expert', model: 'fixture-model',
        paid: true, credits: { allowed: false, limitUsedUp: null, balanceBefore: null, balanceAfter: null },
        status: 'auth_required',
        error: 'OPENAI_API_KEY is not set where the gateway runs; the API was not asked and nothing was spent.',
        turnRequestedAt: null, turnStartedAt: null, tokens: null, result: null,
        workerPid: (left ? 1000 : 2000) + i, requestSha256: createHash('sha256').update(JSON.stringify(request)).digest('hex'),
        createdAt: '2026-11-29T10:12:34.000Z', startedAt: '2026-11-29T10:12:35.000Z',
        finishedAt: left ? '2026-11-29T10:12:36.000Z' : '2026-11-29T10:12:36.555Z',
      };
      command(['wait', '--key', key, '--wait-sec', '30'], 2, pretty({ job }));
      names.push('this isolated test has no API key and makes no network call', 'the job reads the pinned bytes even after an original changes');
      const final = {
        ...job, status: 'succeeded', error: '', tokens: { inputTokens: 10 },
        result: { data: { verdict: { questions: [{ name: 'upright', ...answers[i] }] } } },
      };
      const file = path.join(folder, 'final.json');
      return { request: artifact(path.join(folder, 'request.json'), pretty(request)),
        receipt: artifact(file, pretty(job)), final: artifact(file, JSON.stringify(final)) };
    });
    command(again, 0, pretty({
      runId: run, workflow: 'rubric-probe', label: 'shelf', role: 'upright', approved: true, inputTokens: 20,
      journal: path.join(flows, run),
      file: path.toNamespacedPath(path.join(dir, 'verdicts', 'rubric-' + run, 'verdicts.json')),
      verdicts: [{ question: 'upright', verdict: 'keep', answers: answers.map((answer, i) => ({ frame: framePaths[i], ...answer })) }],
    }));
    observe('resumeJobs', list(jobs, [...keys]));
    observe('resumeFrames', frames);
    names.push(
      'the exact run merges the two frame results', 'the rubric detects the known defect and passes the sound frame',
      'the matrix identifies the exact supplied paths', 'resume submits each frame once',
    );
  }
  return { scenario, root: scratch, verdict: 'pass', commands, assertions: names.map(name => ({ name, passed: true })), observations };
}

function editStdout(command, edit) {
  const data = JSON.parse(command.stdout);
  edit(data);
  command.stdout = pretty(data);
  command.stdoutBytes = asBytes(command.stdout);
}

function editArtifact(observation, edit) {
  const data = JSON.parse(Buffer.from(observation.bytes));
  edit(data);
  observation.bytes = asBytes(pretty(data));
}

const observed = (record, name, occurrence = 0) =>
  record.observations.filter(entry => entry.name === name)[occurrence].value;

test('exports the two original cases and accepts independent matching records', () => {
  assert.deepEqual(scenarios, ['flow-rubric-probe-guard', 'flow-rubric-probe-resume']);
  for (const id of scenarios) compare(fixture(id, true), fixture(id, false), nodeExe, rustExe);
});

test('rejects incomplete or unsuccessful guard evidence even when both lanes agree', () => {
  for (const [edit, error] of [
    [r => { r.verdict = 'fail'; }, /verdict/],
    [r => { r.commands.length = 0; }, /command count/],
    [r => { delete r.commands[0]; }, /command 0/],
    [r => { r.assertions[4].name = 'another passing assertion'; }, /ordered assertions/],
    [r => { r.assertions[4].passed = false; }, /ordered assertions/],
    [r => { observed(r, 'guardEffects')[0].jobs.entries = ['unapproved-job']; }, /guard 1 jobs entries/],
    [r => { r.observations.pop(); }, /observations count/],
  ]) {
    const left = fixture(guard, true), right = fixture(guard, false);
    edit(left);
    edit(right);
    assert.throws(() => compare(left, right, nodeExe, rustExe), error);
  }
  assert.throws(() => compare(fixture(guard, true), fixture(resume, false), nodeExe, rustExe), /scenario ID/);
});

test('rejects a shared scratch root', () => {
  const left = fixture(guard, true);
  assert.throws(() => compare(left, structuredClone(left), nodeExe, nodeExe), /independent scratch roots/);
});

test('rejects flat, duplicate, misplaced, reordered and mistimed observations', () => {
  for (const [edit, error] of [
    [r => { r.observations = { seedBaseline: observed(r, 'seedBaseline') }; }, /observations array/],
    [r => { r.observations[3].name = 'resumeRun'; }, /observations\[3\] name and order/],
    [r => { r.observations[2].fixture = guard; }, /observations\[2\] fixture/],
    [r => { [r.observations[1], r.observations[3]] = [r.observations[3], r.observations[1]]; }, /observations\[1\] name and order/],
    [r => { [r.observations[2], r.observations[4]] = [r.observations[4], r.observations[2]]; }, /observations\[2\] afterCommands/],
    [r => { r.observations[3].afterCommands = 1; }, /observations\[3\] afterCommands/],
  ]) {
    const left = fixture(resume, true), right = fixture(resume, false);
    edit(left);
    edit(right);
    assert.throws(() => compare(left, right, nodeExe, rustExe), error);
  }
});

test('compares generated-looking strings literally outside the known JSON fields', () => {
  const left = fixture(resume, true), right = fixture(resume, false);
  for (const record of [left, right]) {
    editStdout(record.commands[5], value => { value.extra = { description: value.runId }; });
  }
  assert.throws(() => compare(left, right, nodeExe, rustExe), /record parity/);
});

test('rejects command drift and wrong executable, arguments, cwd, exit or byte records', () => {
  for (const [edit, error] of [
    [r => { r.commands[2].program = nodeExe; }, /executable/],
    [r => { r.commands[2].argv[2] = r.commands[4].argv[2]; }, /argv/],
    [r => { r.commands[2].cwd = path.dirname(r.commands[2].cwd); }, /cwd/],
    [r => { r.commands[2].code = 0; }, /exit/],
    [r => { r.commands[2].timedOut = true; }, /timeout/],
    [r => { delete r.commands[2].stdoutBytes; }, /stdoutBytes/],
    [r => { delete r.commands[2].stdoutBytes[0]; }, /stdoutBytes/],
    [r => { r.commands[5].stdoutBytes.push(10); }, /stdout/],
    [r => { r.commands[1].stderr += 'extra diagnostic\n'; r.commands[1].stderrBytes = asBytes(r.commands[1].stderr); }, /record parity/],
    [r => editStdout(r.commands[5], value => { value.extra = { runId: value.runId }; }), /record parity/],
    [r => {
      r.commands[5].stdout = r.commands[5].stdout.replace('"approved": true', '"approved": false, "approved": true');
      r.commands[5].stdoutBytes = asBytes(r.commands[5].stdout);
    }, /duplicate field/],
  ]) {
    const right = fixture(resume, false);
    edit(right);
    assert.throws(() => compare(fixture(resume, true), right, nodeExe, rustExe), error);
  }
});

test('rejects misplaced, changed, premature, additional and duplicate artifacts', () => {
  for (const [edit, error] of [
    [r => { observed(r, 'resumeRun').path = path.join(r.root, 'flows'); }, /run directory path/],
    [r => { observed(r, 'resumeJobs').entries.push(observed(r, 'resumeJobs', 1).entries[1]); }, /jobs after step 1 entries/],
    [r => { observed(r, 'resumeJobs', 1).requestIsFile = false; }, /request exists at cut/],
    [r => { observed(r, 'resumeJobs', 2).entries.push('extra'); }, /jobs after step 5 entries/],
    [r => { observed(r, 'mutatedFrame').bytes = asBytes('previous'); }, /mutated frame bytes/],
    [r => { observed(r, 'resumeFrames').reverse(); }, /request path/],
    [r => { delete observed(r, 'resumeFrames')[1].receipt; }, /frame 2 artifacts/],
    [r => editArtifact(observed(r, 'resumeFrames')[1].request, value => { value.images[0].sha256 = '0'.repeat(64); }), /request images/],
    [r => editArtifact(observed(r, 'resumeFrames')[1].request, value => { value.credits = true; }), /request policy/],
    [r => editArtifact(observed(r, 'resumeFrames')[1].receipt, value => { value.requestSha256 = '0'.repeat(64); }), /request digest/],
    [r => editArtifact(observed(r, 'resumeFrames')[1].receipt, value => { value.paid = false; }), /spend and credit policy/],
    [r => editArtifact(observed(r, 'resumeFrames')[1].receipt, value => { value.workerPid = -1; }), /worker PID/],
    [r => editStdout(r.commands[4], value => { value.job.finishedAt = '2026-11-29T10:12:36.123Z'; }), /wait receipt/],
    [r => editArtifact(observed(r, 'resumeFrames')[1].final, value => { value.tokens.inputTokens = 11; }), /synthetic final receipt/],
    [r => editStdout(r.commands[5], value => { value.file = path.join(r.root, 'verdicts.json'); }), /result file/],
    [r => editStdout(r.commands[5], value => { value.verdicts[0].answers[1].frame = value.verdicts[0].answers[0].frame; }), /answers.1.frame/],
    [r => editStdout(r.commands[5], value => { value.inputTokens = 10; }), /token total/],
  ]) {
    const right = fixture(resume, false);
    edit(right);
    assert.throws(() => compare(fixture(resume, true), right, nodeExe, rustExe), error);
  }
});
