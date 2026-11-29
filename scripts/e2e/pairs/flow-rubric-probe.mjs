import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import path from 'node:path';

const guard = 'flow-rubric-probe-guard';
const resume = 'flow-rubric-probe-resume';
export const scenarios = [guard, resume];

// afterCommands includes the fixture's git init. Each resumeJobs checkpoint is
// recorded separately so the request files are observed before their waits.
const checkpoints = {
  [guard]: [['seedBaseline', 1], ['guardEffects', 3]],
  [resume]: [
    ['seedBaseline', 1], ['resumeRun', 2], ['resumeJobs', 2], ['mutatedFrame', 2],
    ['resumeJobs', 4], ['resumeJobs', 6], ['resumeFrames', 6],
  ],
};

const seedAssertion = 'the fixture has its baseline commit';
const seedAssertions = ['git init repo', seedAssertion, 'the fixture copy has the seed baseline commit'];
const guardAssertions = [
  'the caller explicitly authorizes the Decisions charge',
  'the refusal names the required authority',
  'all frames are checked before the first submission',
  'the invalid frame is named',
  'no run or paid intent exists',
];
const waitAssertions = [
  'this isolated test has no API key and makes no network call',
  'the job reads the pinned bytes even after an original changes',
];
const resumeAssertions = [
  'the CLI interrupted after submitting the first fixture frame',
  ...waitAssertions,
  'the next CLI advances to the second frame',
  ...waitAssertions,
  'the exact run merges the two frame results',
  'the rubric detects the known defect and passes the sound frame',
  'the matrix identifies the exact supplied paths',
  'resume submits each frame once',
];
const pngHash = '60938aeff26780721e4790e8cc7128438808c8976f544295be548ad6e18a6ad7';
const noApiKey = 'OPENAI_API_KEY is not set where the gateway runs; the API was not asked and nothing was spent.';
const answers = [['pass', 0.98], ['fail', 0.04]];
const equal = (actual, expected, field) => assert.deepStrictEqual(actual, expected, field);
const mark = role => JSON.stringify('\0rubric-probe:' + role);
const hash = text => createHash('sha256').update(text).digest('hex');

function shape(value, keys, field) {
  assert(value && typeof value === 'object' && !Array.isArray(value), field);
  equal(Object.keys(value).sort(), [...keys].sort(), field);
}

function bytes(value, field) {
  assert(Array.isArray(value), field);
  for (const byte of value) assert(Number.isInteger(byte) && byte >= 0 && byte <= 255, field);
  return Buffer.from(value);
}

// Bind only complete scalar tokens at specific JSON paths. Keep all other bytes,
// including field order, unknown fields, whitespace, and line endings.
function jsonText(buffer, field) {
  const text = buffer.toString('utf8');
  assert(Buffer.from(text).equals(buffer), field + ' UTF-8');
  let value;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error(field + ' JSON');
  }
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}[\]:,]/g)];
  const scalars = new Map();
  let i = 0;
  function visit(location) {
    const token = tokens[i++];
    if (token[0] === '{') {
      const keys = new Set();
      while (tokens[i][0] !== '}') {
        const key = JSON.parse(tokens[i++][0]);
        assert(!keys.has(key), field + ' duplicate field ' + [...location, key].join('.'));
        keys.add(key);
        i++; // colon
        visit([...location, key]);
        if (tokens[i][0] === ',') i++;
      }
      i++;
    } else if (token[0] === '[') {
      let index = 0;
      while (tokens[i][0] !== ']') {
        visit([...location, index++]);
        if (tokens[i][0] === ',') i++;
      }
      i++;
    } else {
      scalars.set(JSON.stringify(location), token);
    }
  }
  visit([]);
  return {
    value,
    compact: tokens.map(token => token[0]).join(''),
    bind(fields) {
      const edits = fields.map(([location, expected, role]) => {
        const token = scalars.get(JSON.stringify(location));
        equal(token?.[0], JSON.stringify(expected), field + ' ' + location.join('.'));
        return [token.index, token[0].length, mark(role)];
      });
      let normalized = text;
      for (const [start, length, replacement] of edits.sort((a, b) => b[0] - a[0])) {
        normalized = normalized.slice(0, start) + replacement + normalized.slice(start + length);
      }
      return normalized;
    },
  };
}

function listAt(observation, file, entries, field) {
  shape(observation, ['path', 'entries'], field);
  equal(observation.path, file, field + ' path');
  equal(observation.entries, entries, field + ' entries');
}

function artifactAt(observation, file, field) {
  shape(observation, ['path', 'bytes'], field);
  equal(observation.path, file, field + ' path');
  return bytes(observation.bytes, field + ' bytes');
}

function jobFields(job, key, jobs, repo, request, field) {
  equal(job.key, key, field + ' key');
  equal(job.root, repo, field + ' root');
  equal(job.dir, path.join(jobs, key), field + ' dir');
  equal(job.requestSha256, hash(request.compact), field + ' request digest');
  equal([job.kind, job.mode, job.role, job.model], ['decisions', 'expert', 'upright', 'fixture-model'], field + ' role');
  equal([job.paid, job.credits?.allowed, job.credits?.limitUsedUp, job.credits?.balanceBefore, job.credits?.balanceAfter],
    [true, false, null, null, null], field + ' spend and credit policy');
  equal([job.status, job.error, job.turnRequestedAt, job.turnStartedAt, job.tokens, job.result],
    ['auth_required', noApiKey, null, null, null, null], field + ' no API turn');
  assert(Number.isSafeInteger(job.workerPid) && job.workerPid > 0, field + ' worker PID');
  const times = ['createdAt', 'startedAt', 'finishedAt'];
  const timestamps = times.map(name => {
    const time = job[name];
    assert(typeof time === 'string' && /^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}Z$/.test(time), field + ' ' + name);
    assert(Number.isFinite(Date.parse(time)) && new Date(time).toISOString() === time, field + ' ' + name);
    return time;
  });
  assert(timestamps[0] <= timestamps[1] && timestamps[1] <= timestamps[2], field + ' timestamp order');
  return ['key', 'dir', 'root', 'workerPid', ...times].map(name => [[name], job[name], name]);
}

function cutLog(buffer, id, key, n) {
  const lines = buffer.toString('latin1').split('\n');
  const step = 'frame ' + n;
  const original = Buffer.from(id + ': ' + step + ' · openai/fixture-model  · ' + key).toString('latin1');
  const positions = lines.flatMap((line, index) => line === original ? [index] : []);
  equal(positions.length, 1, step + ' submit diagnostic');
  assert(lines.includes('zodchi flow: cut after submit ' + step + ' (ZODCHI_FLOW_CUT)'), step + ' cut diagnostic');
  lines[positions[0]] = Buffer.from(mark('run') + ': ' + step + ' · openai/fixture-model  · ' + mark('key')).toString('latin1');
  return lines.join('\n');
}

function validateObservations(entries, scenario) {
  assert(Array.isArray(entries), 'observations array');
  const expected = checkpoints[scenario];
  equal(entries.length, expected.length, 'observations count');
  expected.forEach(([name, afterCommands], index) => {
    const entry = entries[index];
    const field = 'observations[' + index + ']';
    shape(entry, ['fixture', 'name', 'afterCommands', 'value'], field);
    equal(entry.fixture, scenario, field + ' fixture');
    equal(entry.name, name, field + ' name and order');
    equal(entry.afterCommands, afterCommands, field + ' afterCommands');
  });
}

function lane(record, exe) {
  const { scenario, root, commands, assertions, observations } = record;
  assert(scenarios.includes(scenario) && record.verdict === 'pass', 'scenario or verdict');
  assert(typeof root === 'string' && path.isAbsolute(root) && path.resolve(root) === root &&
    !/^[\\/]{2}[?.][\\/]/.test(root), 'scratch root');
  assert(typeof exe === 'string' && path.isAbsolute(exe), 'lane executable');
  const isGuard = scenario === guard;
  validateObservations(observations, scenario);
  const values = name => observations.filter(entry => entry.name === name).map(entry => entry.value);
  const [seedBaseline] = values('seedBaseline');
  assert(typeof seedBaseline === 'string' && /^[0-9a-f]{40}(?![\s\S])/.test(seedBaseline), 'seed baseline');
  const names = [...seedAssertions, ...(isGuard ? guardAssertions : resumeAssertions)];
  names[1] += ' ' + seedBaseline;
  equal(assertions, names.map(name => ({ name, passed: true })), 'ordered assertions');

  const dir = path.join(root, scenario);
  const repo = path.join(dir, 'repo');
  const flows = path.join(dir, 'zodchi-home', 'flows');
  const jobs = path.join(repo, '.agent-tmp', 'gateway');
  const start = ['flow', 'rubric-probe', '--args', path.join(dir, 'args.json')];
  const steps = [[['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], 0]];
  let runId;
  let keys;
  if (isGuard) {
    steps.push([start, 2], [start, 2]);
  } else {
    const [resumeRun] = values('resumeRun');
    const entries = resumeRun?.entries;
    assert(Array.isArray(entries) && entries.length === 1 &&
      typeof entries[0] === 'string' && /^\d{8}-\d{6}-[0-9a-f]{6}(?![\s\S])/.test(entries[0]), 'run directory entry');
    [runId] = entries;
    listAt(resumeRun, flows, [runId], 'run directory');
    keys = [1, 2].map(n => 'flow-' + runId + '-frame-' + n);
    const wait = key => ['wait', '--key', key, '--wait-sec', '30'];
    const again = ['flow', 'rubric-probe', '--resume', runId];
    steps.push([start, 75], [wait(keys[0]), 2], [again, 75], [wait(keys[1]), 2], [again, 0]);
  }
  assert(Array.isArray(commands), 'commands');
  equal(commands.length, steps.length, 'command count');
  const compared = steps.map(([argv, code], i) => {
    const command = commands[i];
    const field = 'command ' + i;
    assert(command && typeof command === 'object', field);
    equal(command.program, i === 0 ? 'git' : exe, field + ' executable');
    equal(command.argv, argv, field + ' argv');
    equal(command.cwd, i === 0 ? root : repo, field + ' cwd');
    equal(command.code, code, field + ' exit');
    equal(command.timedOut, false, field + ' timeout');
    const stdout = bytes(command.stdoutBytes, field + ' stdoutBytes');
    const stderr = bytes(command.stderrBytes, field + ' stderrBytes');
    for (const [name, buffer] of [['stdout', stdout], ['stderr', stderr]]) {
      // The Node git-init hook only records bytes. Product commands also record text.
      if (i !== 0 || Object.hasOwn(command, name)) equal(command[name], buffer.toString('utf8'), field + ' ' + name);
    }
    const boundArgv = [...argv];
    if (i === 0) boundArgv[4] = mark('seed repo');
    else if (argv === start) boundArgv[3] = mark('args');
    else if (argv[0] === 'wait') boundArgv[2] = mark('key');
    else boundArgv[3] = mark('run');
    return {
      ...command, program: i === 0 ? 'git' : mark('exe'), argv: boundArgv, cwd: mark(i === 0 ? 'root' : 'repo'),
      stdout: stdout.toString('latin1'), stderr: stderr.toString('latin1'),
      stdoutBytes: stdout.toString('latin1'), stderrBytes: stderr.toString('latin1'),
    };
  });
  function bindOutput(i, text) {
    compared[i].stdout = text;
    compared[i].stdoutBytes = text;
  }
  const normalized = { ...record, root: mark('root'), commands: compared,
    assertions: assertions.map((row, i) => i === 1 ? { ...row, name: seedAssertion } : row),
    observations: observations.map(entry => ({ ...entry, value: mark(entry.name) })) };

  if (isGuard) {
    const [guardEffects] = values('guardEffects');
    assert(Array.isArray(guardEffects), 'guard effects');
    equal(guardEffects.length, 2, 'guard effect count');
    ['args.paid', 'frames[1]'].forEach((reason, index) => {
      const effect = guardEffects[index];
      const field = 'guard ' + (index + 1);
      shape(effect, ['flows', 'jobs'], field + ' effects');
      listAt(effect.flows, flows, null, field + ' flows');
      listAt(effect.jobs, jobs, null, field + ' jobs');
      const output = jsonText(bytes(commands[index + 1].stdoutBytes, field), field);
      equal([output.value.workflow, output.value.approved], ['rubric-probe', false], field + ' refusal');
      assert(String(output.value.refused).includes(reason), field + ' refusal reason');
    });
    return normalized;
  }

  const snapshots = values('resumeJobs');
  keys.forEach((key, index) => {
    const field = 'jobs after step ' + (index * 2 + 1);
    const snapshot = snapshots[index];
    shape(snapshot, ['path', 'entries', 'request', 'requestIsFile'], field);
    equal(snapshot.path, jobs, field + ' path');
    equal(snapshot.request, path.join(jobs, key, 'request.json'), field + ' request path');
    equal(snapshot.requestIsFile, true, field + ' request exists at cut');
    const expected = keys.slice(0, index + 1);
    // A detached worker can briefly be claiming its slot as the cut is observed.
    if (snapshot.entries?.[0] === '.claim.lock') expected.unshift('.claim.lock');
    equal(snapshot.entries, expected, field + ' entries');
  });
  listAt(snapshots[2], jobs, keys, 'jobs after step 5');
  const paths = ['sound.png', 'defect.png'].map(name => path.join(dir, name));
  const [mutatedFrame] = values('mutatedFrame');
  const mutated = artifactAt(mutatedFrame, paths[1], 'mutated frame');
  equal(mutated, Buffer.from('new content from a neighboring editor'), 'mutated frame bytes');
  const [frames] = values('resumeFrames');
  assert(Array.isArray(frames), 'frame artifacts');
  equal(frames.length, keys.length, 'frame artifact count');
  const normalizedFrames = keys.map((key, index) => {
    const frame = frames[index];
    const n = index + 1;
    const field = 'frame ' + n;
    shape(frame, ['request', 'receipt', 'final'], field + ' artifacts');
    // The key is newly present after this frame's cut, before the read-only wait.
    const folder = path.join(jobs, key);
    const request = jsonText(artifactAt(frame.request, path.join(folder, 'request.json'), field + ' request'), field + ' request');
    const image = request.value.images?.[0];
    equal([request.value.images?.length, image?.index, image?.ext, image?.bytes, image?.sha256],
      [1, 0, 'png', 70, pngHash], field + ' request images');
    const questions = request.value.role?.questions;
    const question = questions?.[0];
    equal([request.value.role?.name, request.value.role?.kind, request.value.role?.mode, request.value.role?.model,
      request.value.prompt, request.value.paid, request.value.credits, request.value.resume],
    ['upright', 'decisions', 'expert', 'fixture-model', 'The workshop shelf', true, false, null], field + ' request policy and rubric');
    equal([questions?.length, question?.name, question?.type, question?.instructions, question?.expect],
      [1, 'upright', 'predicate', 'Does the shelf look upright?', true], field + ' request questions');
    const receiptPath = path.join(folder, 'final.json');
    const receipt = jsonText(artifactAt(frame.receipt, receiptPath, field + ' receipt'), field + ' receipt');
    const fields = jobFields(receipt.value, key, jobs, repo, request, field + ' receipt');
    const wait = jsonText(bytes(commands[n * 2].stdoutBytes, field + ' wait'), field + ' wait');
    equal(wait.value.job, receipt.value, field + ' wait receipt');
    bindOutput(n * 2, wait.bind(fields.map(([location, value, role]) => [['job', ...location], value, role])));
    const stderr = cutLog(bytes(commands[n * 2 - 1].stderrBytes, field + ' cut'), runId, key, n);
    compared[n * 2 - 1].stderr = stderr;
    compared[n * 2 - 1].stderrBytes = stderr;
    const final = jsonText(artifactAt(frame.final, receiptPath, field + ' final'), field + ' final');
    const [outcome, agreement] = answers[index];
    equal(final.value, {
      ...receipt.value, status: 'succeeded', error: '', tokens: { inputTokens: 10 },
      result: { data: { verdict: { questions: [{ name: 'upright', outcome, agreement }] } } },
    }, field + ' synthetic final receipt');
    return { request: request.bind([]), receipt: receipt.bind(fields), final: final.bind(fields) };
  });
  normalized.observations.find(entry => entry.name === 'resumeFrames').value = normalizedFrames;
  const done = jsonText(bytes(commands[5].stdoutBytes, 'result'), 'result');
  equal([done.value.approved, done.value.workflow, done.value.label, done.value.role, done.value.inputTokens],
    [true, 'rubric-probe', 'shelf', 'upright', 20], 'result approval and token total');
  equal(done.value.verdicts?.length, 1, 'result verdict count');
  const verdict = done.value.verdicts[0];
  equal([verdict.question, verdict.verdict, verdict.answers?.length], ['upright', 'keep', 2], 'result verdict');
  equal(verdict.answers.map(row => [row.outcome, row.agreement]), answers, 'result frame outcomes');
  bindOutput(5, done.bind([
    [['runId'], runId, 'run'],
    [['journal'], path.join(flows, runId), 'journal'],
    [['file'], path.toNamespacedPath(path.join(dir, 'verdicts', 'rubric-' + runId, 'verdicts.json')), 'report'],
    ...paths.map((file, index) => [['verdicts', 0, 'answers', index, 'frame'], file, 'frame ' + index]),
  ]));
  return normalized;
}

export function compare(left, right, nodeExe, rustExe) {
  equal(left.scenario, right.scenario, 'scenario ID');
  const node = lane(left, nodeExe);
  const rust = lane(right, rustExe);
  for (const [from, to] of [[left.root, right.root], [right.root, left.root]]) {
    const relative = path.relative(from, to);
    assert(relative && (path.isAbsolute(relative) || relative.split(path.sep)[0] === '..'), 'independent scratch roots');
  }
  equal(node, rust, left.scenario + ' record parity');
}
