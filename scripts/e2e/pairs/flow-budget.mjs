import { createHash } from 'node:crypto';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';

const budget = 'flow-package-budget';
const noProgress = 'flow-package-no-progress';
export const scenarios = Object.freeze([budget, noProgress]);

export function requireThat(condition, label) {
  if (!condition) throw new Error(label);
}

export function equal(actual, expected, label) {
  requireThat(isDeepStrictEqual(actual, expected), `${label} differs`);
}

export const marker = role => `\0${role}\0`;
const oid = /^[0-9a-f]{40}$/;
const uuidArgs = /^args-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.json$/;
const rustArgs = 'args-00000000-0000-4000-8000-000000000001.json';
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);

export function packageArgs(file, lane) {
  requireThat(typeof file === 'string', 'package args file');
  const name = path.basename(file);
  requireThat(lane.rust ? name === rustArgs : uuidArgs.test(name), 'package args filename');
  equal(file, path.join(lane.dir, name), 'package args path');
  return file;
}

export function timestamp(value, label) {
  const time = typeof value === 'string' ? Date.parse(value) : NaN;
  requireThat(Number.isFinite(time) && new Date(time).toISOString() === value, label);
  return time;
}

export function runTime(id, label) {
  const match = typeof id === 'string' && /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})-[0-9a-f]{6}$/.exec(id);
  requireThat(match && match[0] === id, label);
  const [, y, m, d, h, min, s] = match;
  return timestamp(`${y}-${m}-${d}T${h}:${min}:${s}.000Z`, label);
}

function bytes(value, label) {
  requireThat(Array.isArray(value) && Array.from(value).every(b => Number.isInteger(b) && b >= 0 && b <= 255), `${label} bytes`);
  return Buffer.from(value);
}

function utf8(raw, label) {
  const text = raw.toString('utf8');
  requireThat(raw.equals(Buffer.from(text)), `${label} UTF-8`);
  return text;
}

// Parse for semantic checks and bind scalar tokens at declared JSON paths.
// Keep the spelling, order and whitespace of all other bytes, including unknown fields.
function jsonReceipt(raw, label) {
  const text = utf8(raw, label);
  const data = JSON.parse(text);
  requireThat(object(data), `${label} JSON object`);
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
  const scalars = new Map();
  const replacements = [];
  let at = 0;
  function visit(location) {
    const token = tokens[at++];
    if (token[0] === '{') {
      const seen = new Set();
      while (tokens[at][0] !== '}') {
        const key = JSON.parse(tokens[at++][0]);
        requireThat(!seen.has(key), `${label} duplicate JSON field ${[...location, key].join('.')}`);
        seen.add(key);
        at++;
        visit([...location, key]);
        if (tokens[at][0] === ',') at++;
      }
      at++;
    } else if (token[0] === '[') {
      let index = 0;
      while (tokens[at][0] !== ']') {
        visit([...location, index++]);
        if (tokens[at][0] === ',') at++;
      }
      at++;
    } else {
      scalars.set(JSON.stringify(location), token);
    }
  }
  visit([]);
  return {
    data,
    bind(location, expected, role = location.join('.')) {
      const key = JSON.stringify(location);
      const token = scalars.get(key);
      requireThat(token && token[0] === JSON.stringify(expected), `${label} ${location.join('.')}`);
      scalars.delete(key);
      replacements.push([token.index, token[0].length, marker(role)]);
    },
    comparable() {
      let result = text;
      for (const [offset, size, value] of replacements.sort(([a], [b]) => b - a)) {
        result = result.slice(0, offset) + value + result.slice(offset + size);
      }
      return result;
    },
  };
}

const absolute = value => typeof value === 'string' && path.isAbsolute(value) && path.resolve(value) === value
  && value !== path.parse(value).root && !/^[\\/]{2}[?.][\\/]/.test(value);

// The dispatcher has already checked the lane-specific fake path and bound it to <flow-fixture>.
export function flowLane(record, exe, rust, assertionNames) {
  const { root, scenario, commands, assertions, observations, ...metadata } = record;
  requireThat(absolute(root) && absolute(exe), 'lane root or executable path');
  equal(record.verdict, 'pass', 'record verdict');
  const baseline = 'the fixture has its baseline commit ';
  const base = assertions?.[1]?.name?.slice(baseline.length);
  requireThat(typeof base === 'string' && oid.test(base), 'seed baseline OID');
  equal(assertions, ['git init repo', baseline + base, 'the fixture copy has the seed baseline commit', ...assertionNames]
    .map(name => ({ name, passed: true })), 'ordered assertions');
  requireThat(Array.isArray(commands) && Array.isArray(observations), 'commands and observations');

  const dir = path.join(root, scenario);
  const repo = path.join(dir, 'repo');
  const home = path.join(dir, 'zodchi-home');
  const comparable = [];
  const effects = [];
  let index = 0;
  function command(argv, boundArgv, code, git = false) {
    const label = `command ${index}`;
    const row = commands[index++];
    requireThat(object(row), `${label} missing`);
    const { program, argv: actualArgv, cwd, code: exit, timedOut, stdout, stderr, stdoutBytes, stderrBytes, ...fields } = row;
    equal(program, git ? 'git' : exe, `${label} executable`);
    equal(actualArgv, argv, `${label} argv`);
    equal(cwd, git ? root : repo, `${label} cwd`);
    equal(exit, code, `${label} exit`);
    equal(timedOut, false, `${label} timeout`);
    equal(fields.codexBin, git ? undefined : '<flow-fixture>', `${label} fixture identity`);
    const out = bytes(stdoutBytes, `${label} stdout`);
    const err = bytes(stderrBytes, `${label} stderr`);
    for (const [field, value, raw] of [['stdout', stdout, out], ['stderr', stderr, err]]) {
      // Only Node's seed initialization omits the decoded views.
      if (!git || rust || Object.hasOwn(row, field)) equal(value, raw.toString('utf8'), `${label} ${field} view`);
    }
    const compared = { ...fields, argv: boundArgv, stdoutBytes: out, stderrBytes: err };
    comparable.push(compared);
    return {
      empty() { equal(out.length, 0, `${label} stdout`); },
      json(check) {
        const receipt = jsonReceipt(out, `${label} stdout`);
        check(receipt.data, receipt.bind);
        compared.stdoutBytes = receipt.comparable();
      },
      progress(run, turns = [], cut, agent = false) {
        const text = utf8(err, `${label} stderr`);
        const lines = text.match(/[^\n]*\n|[^\n]+$/g) ?? [];
        const expected = turns.map(turn => {
          const model = turn === 'review 1' ? 'fake-reviewer high' : `fake-writer ${agent ? 'xhigh' : 'medium'}`;
          const render = id => `${id}: ${turn} · codex/${model} · flow-${id}-${turn.replaceAll(' ', '-')}`;
          return [render(run), render(marker('model run'))];
        });
        if (agent) {
          // The fixture may run with a configured writer guard. Check its placement and keep its mode/reason.
          for (let i = 0, position = 0; i < turns.length; i++, position++) {
            if (turns[i] === 'review 1') continue;
            const line = lines[position + 1]?.replace(/\r?\n$/, '') ?? '';
            const prefix = `${run}: ${turns[i]} · `;
            const detail = line.startsWith(prefix) ? line.slice(prefix.length) : '';
            if (detail === 'native writer build guard active' ||
                detail === 'rule-only writer build enforcement (host does not support native writer stand-ins)') {
              expected.splice(++position, 0, [line, marker('model run') + line.slice(run.length)]);
            }
          }
        }
        if (cut) {
          const diagnostic = `zodchi flow: cut after ${cut} (ZODCHI_FLOW_CUT)`;
          expected.push([diagnostic, diagnostic]);
        }
        equal(lines.length, expected.length, `${label} stderr line count`);
        compared.stderrBytes = lines.map((line, i) => {
          const eol = line.match(/\r?\n$/)?.[0];
          requireThat(eol, `${label} stderr line ending`);
          equal(line, expected[i][0] + eol, `${label} stderr line ${i}`);
          return expected[i][1] + eol;
        }).join('');
      },
    };
  }

  const init = ['-c', 'init.defaultBranch=main', 'init', '-q'];
  command([...init, path.join(root, 'flow-seed', 'repo')], [...init, marker('seed repo')], 0, true).empty();
  return {
    dir, repo, rust, base,
    journal: id => path.join(home, 'flows', id),
    checkout: checkCheckout(repo, home),
    argAt: i => commands[index]?.argv?.[i],
    flow(argv, boundArgv, code) { return command(['flow', ...argv], ['flow', ...boundArgv], code); },
    observe(name, check) {
      const row = observations[effects.length];
      requireThat(object(row), `observation ${name} missing`);
      equal({ ...row, value: null }, { fixture: scenario, afterCommands: index, name, value: null }, `observation ${name} checkpoint`);
      requireThat(Object.hasOwn(row, 'value'), `observation ${name} value`);
      const result = check(row.value);
      effects.push(result === undefined ? row.value : result);
    },
    observeBytes(name, expected) {
      this.observe(name, value => {
        equal(bytes(value, name), Buffer.from(expected), `${name} bytes`);
        return marker(name);
      });
    },
    result() {
      equal(commands.length, index, 'command count');
      equal(observations.length, effects.length, 'observation count');
      return { base, metadata, commands: comparable, observations: effects };
    },
  };
}

function checkCheckout(repo, home) {
  const slash = repo.replaceAll('\\', '/');
  const folded = /^[a-z]:\//i.test(slash) ? slash.toLowerCase() : slash;
  const slug = folded.replace(/[^A-Za-z0-9]/gu, '-').slice(-16);
  const hash = createHash('sha256').update(folded).digest('hex').slice(0, 12);
  return path.join(home, 'flow-checks', `${slug}-${hash}`, 'checkout');
}

const math = 'src/math.mjs';
const check = 'node test/math.test.mjs';
const smoke = 'node smoke.mjs';
const fixed = 'export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n';
const broken = 'export const clamp = () => 9;\n';

// The fixture tree's bytes are shared by both runners. Apart from math.mjs,
// a successful child or budgeted package must leave the seed entries intact.
function candidateTree(mathSource) {
  function hash(kind, content) {
    return createHash('sha1').update(`${kind} ${content.length}\0`).update(content).digest();
  }
  function tree(entries) {
    return hash('tree', Buffer.concat(entries.flatMap(([mode, name, content]) => [
      Buffer.from(`${mode} ${name}\0`), typeof content === 'string' ? hash('blob', Buffer.from(content)) : content,
    ])));
  }
  return tree([
    ['100644', '.gitignore', '.agent-tmp/\n'],
    ['100644', 'REVIEW.md', '# Review focus\n\nFlag:\n- A clamp that lets a value out of its range (REVIEW-BASE-MARKER).\n'],
    ['100644', 'smoke.mjs', 'import { clamp } from "./src/math.mjs";\nconsole.log("smoke", clamp(9, 1, 4));\nprocess.exit(process.argv.includes("--fail") ? 1 : 0);\n'],
    ['40000', 'src', tree([['100644', 'math.mjs', mathSource], ['100644', 'other.mjs', 'export const other = 1;\n']])],
    ['40000', 'test', tree([['100644', 'math.test.mjs', 'import { clamp } from "../src/math.mjs";\nif (clamp(5, 0, 3) !== 3 || clamp(-1, 0, 3) !== 0) { console.error("clamp is wrong"); process.exit(1); }\nconsole.log("clamp ok");\n']])],
  ]).toString('hex');
}

const checkedTrees = { passed: candidateTree(fixed), failed: candidateTree(broken) };

export function packageReceipt(data, bind, lane, { run, mode, outcome, prefix = [], repo = lane.repo }) {
  const journal = lane.journal(run);
  const at = (fields, value, role) => bind([...prefix, ...fields], value, role);
  equal([data?.workflow, data?.version, data?.label, data?.mode], ['code-package', '1', 'clamp', mode], 'package identity');
  at(['runId'], run, 'package run');
  at(['journal'], journal, 'package journal');
  at(['base'], lane.base, 'seed base');

  const passed = outcome !== 'failed';
  const paused = outcome === 'paused';
  equal([data.approved, data.verdict, data.rounds?.length],
    [outcome === 'published' ? true : undefined, outcome === 'published' ? 'approved' : undefined, paused ? 0 : 1],
    'package publication');
  const changed = repo.replaceAll('\\', '/').replace(/^\/\//, '/') + '/' + math;
  equal(data.write?.changed?.length, 1, 'changed paths count');
  at(['write', 'changed', 0], changed, 'changed math path');
  const round = data.rounds?.[0];
  const checked = paused ? data.verification : round?.checks;
  const evidence = checked?.evidence;
  equal(evidence?.length, passed ? 2 : 1, 'check evidence count');
  const verifiedBy = passed ? 'args.verify' : 'none';
  const stamp = passed ? 'Verified: checks exit 0; args.verify exit 0' : 'Verified: none';
  const note = passed ? '' : 'not verified by running: the checks of round 1 failed';
  equal([data.verifiedBy, data.verification?.verifiedBy, data.verification?.stamp, data.verification?.note],
    [verifiedBy, verifiedBy, stamp, note], 'verification outcome');
  const tree = checkedTrees[passed ? 'passed' : 'failed'];
  const logDir = journal + path.sep + (passed ? 'logs/checks-1' : 'logs/checks-1.1');
  function verification(fields, value, hasCheckout) {
    if (hasCheckout) {
      equal(value?.tree, tree, 'checked tree');
      at([...fields, 'checkout'], lane.checkout, 'check checkout');
    }
    equal(value?.evidence, evidence, 'repeated check evidence');
    for (const [index, row] of evidence.entries()) {
      const [cmd, source, log, exit] = index === 0 ? [check, 'checks', 'checks-1.log', passed ? 0 : 1]
        : [smoke, 'args.verify', 'args-verify-1.log', 0];
      equal([row.command, row.source, row.exitCode, row.note], [cmd, source, exit, ''], 'check evidence command');
      requireThat(Number.isSafeInteger(row.ms) && row.ms >= 0, 'check duration');
      at([...fields, 'evidence', index, 'log'], logDir + path.sep + log, `check log ${index}`);
      at([...fields, 'evidence', index, 'ms'], row.ms, `check duration ${index}`);
    }
  }
  verification(['verification'], data.verification, passed);
  if (paused) return;
  equal([round.n, round.checks?.ok], [1, passed], 'check round outcome');
  verification(['rounds', 0, 'checks'], round.checks, true);
  if (!passed) {
    equal([round.checks.noProgress, round.review, round.commit, round.verdict],
      [true, undefined, undefined, undefined], 'failed round publication');
    return;
  }
  verification(['rounds', 0, 'verification'], round.verification, true);
  equal([round.verdict, round.review?.verdict, round.commit?.files, round.commit?.tree],
    ['approved', 'approved', [math], tree], 'published round evidence');
  equal(round.verification, data.verification, 'published verification receipt');
  const commit = round.commit?.commit;
  requireThat(typeof commit === 'string' && oid.test(commit) && commit !== lane.base, 'published commit OID');
  at(['rounds', 0, 'commit', 'commit'], commit, 'published commit');
  at(['rounds', 0, 'commit', 'parent'], lane.base, 'seed base');
  at(['rounds', 0, 'review', 'reviewFile'], journal + path.sep + 'reviews/review-1.json', 'review file');
}

const budgetAssertions = [
  'the first automatic continuation has a submitted key',
  'the next unsent call waits for a budget decision',
  'status explains why it is waiting',
  'one decision extends the package budget',
  'resuming reuses earlier keys and runs the pending review once',
];
const progressAssertions = ['the stop names the lack of progress', 'the remaining fixes are spared'];
const turns = ['write', 'write continue 1', 'write continue 2', 'review 1'];

function counts(data, callLimit, writerCalls, reviewerCalls, checkRuns) {
  equal(data.budget, { callLimit, writerCalls, reviewerCalls, checkRuns, minutesRemaining: null }, 'package budget counts');
}

function normalize(record, exe, rust) {
  const limited = record.scenario === budget;
  const lane = flowLane(record, exe, rust, limited ? budgetAssertions : progressAssertions);
  const args = packageArgs(lane.argAt(3), lane);
  const start = lane.flow(['code-package', '--args', args], ['code-package', '--args', marker('package args')], limited ? 75 : 2);
  if (!limited) {
    let run;
    start.json((data, bind) => {
      run = data.runId;
      runTime(run, 'no-progress run ID');
      counts(data, 10, 2, 0, 2);
      equal(data.stoppedAt, 'checks (same failure on unchanged candidate: checks exit 1)', 'no-progress stop');
      packageReceipt(data, bind, lane, { run, mode: 'expert', outcome: 'failed' });
    });
    start.progress(run, ['write', 'fix 1.1']);
    lane.observe('stepsAfterStop', value => equal(value, ['write', 'fix 1.1'], 'steps after stop'));
    return lane.result();
  }

  const run = lane.argAt(3);
  runTime(run, 'budget run ID');
  start.empty();
  start.progress(run, turns.slice(0, 2), 'submit write continue 1', true);
  const replay = ['code-package', '--resume', run];
  const boundReplay = ['code-package', '--resume', marker('package run')];
  const pause = lane.flow(replay, boundReplay, 2);
  let waiting;
  pause.json((data, bind) => {
    waiting = data;
    counts(data, 3, 3, 0, 1);
    equal([data.status, data.stoppedAt, data.question], ['waiting', 'budget at review 1', 'The package budget for new model calls is exhausted.'], 'budget wait');
    bind(['next'], `Extend the budget with zodchi flow budget ${run} --add-calls <n> or --add-minutes <n>, then resume.`);
    packageReceipt(data, bind, lane, { run, mode: 'agent', outcome: 'paused' });
  });
  pause.progress(run, [turns[2]], undefined, true);
  lane.observe('claimWhileWaiting', value => equal(value, 'open', 'waiting claim'));

  const status = lane.flow(['status', run], ['status', marker('package run')], 0);
  status.json((data, bind) => {
    counts(data, 3, 3, 0, 1);
    equal([data.workflow, data.status, data.step, data.event, data.reason, data.question],
      ['code-package', 'waiting', 'review 1', 'waiting', 'budget', waiting.question], 'waiting status receipt');
    equal(data.result, undefined, 'waiting has no published result');
    bind(['runId'], run, 'package run');
    bind(['repo'], lane.repo, 'repo');
    bind(['journal'], lane.journal(run), 'package journal');
  });
  status.progress(run);

  const extend = lane.flow(['budget', run, '--add-calls', '1'], ['budget', marker('package run'), '--add-calls', '1'], 0);
  extend.json((data, bind) => {
    counts(data, 4, 3, 0, 1);
    equal(data.status, 'ready', 'budget extension status');
    bind(['runId'], run, 'package run');
  });
  extend.progress(run);

  const finished = lane.flow(replay, boundReplay, 0);
  finished.json((data, bind) => {
    counts(data, 4, 3, 1, 1);
    equal(data.verification, waiting.verification, 'resume reused earlier check evidence');
    packageReceipt(data, bind, lane, { run, mode: 'agent', outcome: 'published' });
  });
  finished.progress(run, [turns[3]]);
  lane.observe('stepsAfterReview', value => equal(value, turns, 'steps after review'));
  return lane.result();
}

export function compareLanes(left, right, nodeExe, rustExe, supported, normalizeLane) {
  requireThat(supported.includes(left?.scenario) && left.scenario === right?.scenario, 'lane scenario');
  const a = normalizeLane(left, nodeExe, false);
  const b = normalizeLane(right, rustExe, true);
  const outside = (from, to) => {
    const rel = path.relative(from, to);
    return rel === '..' || rel.startsWith('..' + path.sep) || path.isAbsolute(rel);
  };
  requireThat(outside(left.root, right.root) && outside(right.root, left.root), 'independent lane roots');
  // Both fixtures author the same baseline with a fixed Git date.
  equal(a.base, b.base, 'seed baseline OID');
  equal(a.metadata, b.metadata, 'record fields');
  for (const [i, command] of a.commands.entries()) {
    equal(command, b.commands[i], `command ${i} bytes or fields`);
  }
  equal(a.observations, b.observations, 'ordered observations');
}

export function compare(left, right, nodeExe, rustExe) {
  compareLanes(left, right, nodeExe, rustExe, scenarios, normalize);
}
