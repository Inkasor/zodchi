import { createHash } from 'node:crypto';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';

export const scenarios = Object.freeze([
  'flow-edits-approve',
  'flow-edits-refused',
  'flow-index-reconcile-worktree',
  'flow-index-rollback',
  'flow-claim-close-error',
  'flow-apply-claim-retry',
]);

const [approve, refused, reconcile, rollback, closeError, claimRetry] = scenarios;
const math = 'src/math.mjs';
const other = 'src/other.mjs';
const check = 'test/math.test.mjs';
const stub = 'export const clamp = (x, lo, hi) => x;\n';
const fixed = 'export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n';
const otherBefore = 'export const other = 1;\n';
const otherAfter = 'export const other = 2;\n';
const checkBefore = 'import { clamp } from "../src/math.mjs";\nif (clamp(5, 0, 3) !== 3 || clamp(-1, 0, 3) !== 0) { console.error("clamp is wrong"); process.exit(1); }\nconsole.log("clamp ok");\n';
const checkAfter = checkBefore.replace('clamp ok', 'verified clamp');
const crlf = text => text.replaceAll('\n', '\r\n');
const crlfFixed = crlf('// Keep x inside the range.\n' + fixed);
const userText = fixed + '// Updated while the run was stopped.\n';
const checks = ['node test/math.test.mjs'];
const verify = ['node smoke.mjs'];
const writeOnly = ['write'];
const steps = ['write', 'review 1'];
const applied = { [math]: fixed };
const both = { ...applied, [other]: otherAfter };
const pending = { status: 'waiting' };
const stopStale = 'commit (the work tree changed after the checks)';
const stopCommit = 'infrastructure at commit 1';
const stopClose = 'infrastructure at close claim';

const start = (code, state = {}) => ({ kind: 'start', code, turns: writeOnly, ...state });
const resume = (code, state = {}) => ({ kind: 'resume', code, ...state });
const approved = published => resume(0, { verdict: 'approved', published, turns: ['review 1'] });
const probe = (argv, stdout) => ({ kind: 'git', argv, stdout });
const observe = (name, value) => ({ kind: 'observation', name, value });
const file = (name, text) => observe(name, [...Buffer.from(text)]);
const resumedSteps = (value = steps) => observe('stepsAfterResume', value);
const countFromBase = ['rev-list', 'BASE..HEAD'];

const source = {
  '.gitignore': '.agent-tmp/\n',
  'REVIEW.md': '# Review focus\n\nFlag:\n- A clamp that lets a value out of its range (REVIEW-BASE-MARKER).\n',
  'smoke.mjs': 'import { clamp } from "./src/math.mjs";\nconsole.log("smoke", clamp(9, 1, 4));\nprocess.exit(process.argv.includes("--fail") ? 1 : 0);\n',
  [math]: stub, [other]: otherBefore, [check]: checkBefore,
};

// A checkpoint is read at its position in this sequence. Only command entries
// advance afterCommands. File observations are the raw bytes of the named
// fixture file, steps are ordered turn names, and claim observations are status
// strings. The activation does not capture other scratch files or setup Git.
const layouts = {
  [approve]: [{
    fixture: approve,
    actions: [
      probe(['rev-parse', 'HEAD'], 'crlf base'),
      start(75, { cut: 'apply write' }),
      file('mathAfterApply', crlfFixed),
      approved({ [math]: crlfFixed }),
      probe(['rev-list', '--count', 'BASE..HEAD'], '1\n'),
      resumedSteps(),
    ],
    assertions: [
      'cut after applying both edits',
      'only the addressed ranges change and new lines use CRLF',
      'the recorded plan is reconciled, checked and committed once',
    ],
  }],
  [refused]: [
    ...[
      ['absent', 'no exact match'],
      ['ambiguous', 'matches more than once'],
      ['overlap', 'edits overlap'],
      ['stale', 'stale patch'],
    ].map(([variant, reason]) => ({
      fixture: 'flow-edits-' + variant,
      actions: [
        start(2, { ...pending, reason }),
        probe(countFromBase, ''),
        observe('stepsAfterRefusal', writeOnly),
        observe('claimAfterRefusal', 'open'),
        resume(2, { ...pending, reason, repeatRefusal: true }),
        resumedSteps(writeOnly),
        file('mathAfterResume', stub),
        file('otherAfterResume', otherBefore),
      ],
      assertions: [variant, variant, variant, variant, 'the conflicting file is untouched', 'the earlier valid change was not applied'],
    })),
    {
      fixture: 'flow-edits-folder',
      actions: [
        start(2, { ...pending, question: 'folder' }),
        observe('claimWhileWaiting', 'open'),
        file('mathWhileWaiting', stub),
      ],
      assertions: ['a folder path retains the whole patch', 'the folder refusal is explained', 'the valid change is not applied early'],
    },
    {
      fixture: 'flow-edits-protected',
      actions: [
        file('checkBeforeWrite', checkBefore),
        start(2, { ...pending, protected: true }),
        file('checkWhileWaiting', checkBefore),
      ],
      assertions: ["a protected edit waits for the owner's decision", 'the check is untouched'],
    },
    ...['allow', 'drop'].map(decision => {
      const text = decision === 'allow' ? checkAfter : checkBefore;
      const published = decision === 'allow' ? { ...applied, [check]: text } : applied;
      return {
        fixture: 'flow-edits-protected-' + decision,
        actions: [
          file('checkBeforeWrite', checkBefore),
          start(2, { ...pending, protected: true }),
          { kind: 'reply', code: 0, decision },
          approved(published),
          resumedSteps(),
          file('checkAfterResume', text),
        ],
        assertions: [
          'the expert patch awaits a decision', 'the owner decision is recorded',
          'the saved expert patch is replayed', 'the decision controls the check edit',
        ],
      };
    }),
  ],
  [reconcile]: [{
    fixture: reconcile,
    actions: [
      start(75, { cut: 'index 1' }),
      resume(2, { stoppedAt: stopStale, checked: applied }),
      probe(['diff', '--cached', '--name-only'], ''),
      file('mathAfterResume', userText),
      probe(countFromBase, ''),
      resumedSteps(writeOnly),
    ],
    assertions: [
      'cut after preparing the index', 'the checked tree is stale', 'the unpublished entry is no longer staged',
      "the user's edit stays in the work tree",
    ],
  }],
  [rollback]: [{
    fixture: rollback,
    actions: [
      start(75, { cut: 'apply write' }),
      resume(75, { cut: 'index 1' }),
      resume(2, { stoppedAt: stopCommit, checked: both }),
      probe(['rev-parse', 'HEAD'], 'base'),
      probe(['diff', '--cached', '--name-only'], math + '\nunrelated.mjs\n'),
      probe(['show', ':' + other], otherBefore),
      approved(both),
      probe(countFromBase, 'commit'),
      resumedSteps(),
    ],
    assertions: [
      'cut before starting the checks', 'cut after adjusting the index and before moving the branch',
      'the reference transaction did not publish a commit',
      'the candidate version already staged by the user and the unrelated staging survive',
      'the index entry changed by the engine returned to its original blob',
      'after the error is cleared, the saved run finishes without a second writer turn',
    ],
  }],
  [closeError]: [{
    fixture: closeError,
    actions: [
      start(75, { cut: 'result', turns: steps }),
      resume(2, { verdict: 'blocked', published: applied, stoppedAt: stopClose }),
      resume(0, { verdict: 'approved', published: applied }),
      observe('claimAfterResume', 'done'),
      probe(countFromBase, 'commit'),
      resumedSteps(),
    ],
    assertions: [
      'cut after saving the result', 'an unreadable claim prevents approval', 'the error includes the actual closure failure',
      'the retry closes the claim and returns the saved verdict',
    ],
  }],
  [claimRetry]: [{
    fixture: claimRetry,
    actions: [
      start(2, { ...pending, reason: 'claim conflict', question: 'other', conflicts: ['other: ' + other] }),
      observe('claimWhileWaiting', 'open'),
      file('mathWhileWaiting', stub),
      approved(both),
      resumedSteps(),
      file('otherAfterResume', otherAfter),
    ],
    assertions: [
      'the conflict parks the run', 'the conflicting package is named', 'nothing was applied',
      'the saved patch applies without another writer call', 'the newly available path is applied',
    ],
  }],
};

const runShape = /^\d{8}-\d{6}-[0-9a-f]{6}$/u;
const argsShape = /^args-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.json$/u;
const oidShape = /^[0-9a-f]{40}$/u;
const marker = name => '\0' + name + '\0';
const isObject = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const requireThat = (condition, label) => { if (!condition) throw new Error(label); };
const equal = (actual, expected, label) => requireThat(isDeepStrictEqual(actual, expected), label + ' differs');

function bytes(value, label) {
  requireThat(Array.isArray(value) && Array.from(value).every(n => Number.isInteger(n) && n >= 0 && n <= 255), label + ' bytes required');
  return Buffer.from(value);
}

function utf8(value, label) {
  const raw = bytes(value, label);
  const text = raw.toString('utf8');
  requireThat(Buffer.from(text).equals(raw), label + ' invalid UTF-8');
  return text;
}

// Replace only validated scalar tokens. Keep original spacing, escapes, field
// order and line endings. A NUL sentinel cannot collide with a valid raw token.
function jsonBytes(raw, label, visit) {
  const text = utf8(raw, label);
  let data;
  try { data = JSON.parse(text); } catch { throw new Error(label + ' invalid JSON'); }
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/gu)];
  const bindings = new Map();
  visit(data, (field, value, role = field.join('.')) => {
    const key = JSON.stringify(field);
    requireThat(!bindings.has(key), label + ' repeated binding ' + role);
    bindings.set(key, { value, role });
  });
  const changes = [];
  let at = 0;
  function walk(field) {
    const token = tokens[at++];
    if (token[0] === '{') {
      const seen = new Set();
      while (tokens[at][0] !== '}') {
        const key = JSON.parse(tokens[at++][0]);
        requireThat(!seen.has(key), label + ' duplicate JSON field ' + [...field, key].join('.'));
        seen.add(key);
        at++;
        walk([...field, key]);
        if (tokens[at][0] === ',') at++;
      }
      at++;
    } else if (token[0] === '[') {
      let index = 0;
      while (tokens[at][0] !== ']') {
        walk([...field, index++]);
        if (tokens[at][0] === ',') at++;
      }
      at++;
    } else {
      const key = JSON.stringify(field);
      const binding = bindings.get(key);
      if (binding) {
        equal(token[0], JSON.stringify(binding.value), label + ' ' + field.join('.'));
        changes.push([token.index, token[0].length, marker(binding.role)]);
        bindings.delete(key);
      }
    }
  }
  walk([]);
  requireThat(bindings.size === 0, label + ' missing bound field');
  let compared = text;
  for (const [at, length, replacement] of changes.reverse()) {
    compared = compared.slice(0, at) + replacement + compared.slice(at + length);
  }
  return { data, compared };
}

function gitHash(type, content) {
  return createHash('sha1').update(type + ' ' + content.length + '\0').update(content).digest('hex');
}

function treeHash(files) {
  const entries = new Map();
  for (const [name, text] of Object.entries(files)) {
    const [first, ...rest] = name.split('/');
    if (!rest.length) entries.set(first, text);
    else {
      if (!entries.has(first)) entries.set(first, {});
      entries.get(first)[rest.join('/')] = text;
    }
  }
  const names = [...entries.keys()].sort((a, b) => (
    Buffer.compare(Buffer.from(a + (isObject(entries.get(a)) ? '/' : '')), Buffer.from(b + (isObject(entries.get(b)) ? '/' : '')))
  ));
  return gitHash('tree', Buffer.concat(names.flatMap(name => {
    const entry = entries.get(name);
    const dir = isObject(entry);
    const oid = dir ? treeHash(entry) : gitHash('blob', Buffer.from(entry));
    return [Buffer.from((dir ? '40000 ' : '100644 ') + name + '\0'), Buffer.from(oid, 'hex')];
  })));
}

function command(record, program, argv, cwd, code, rust, label) {
  requireThat(isObject(record), label + ' command required');
  equal(record.program, program, label + ' executable');
  equal(record.argv, argv, label + ' argv');
  equal(record.cwd, cwd, label + ' cwd');
  equal(record.code, code, label + ' exit');
  equal(record.timedOut, false, label + ' timeout');
  // Rust also serializes decoded views of these byte arrays. Validate the
  // views against their source before comparing the byte-bearing fields.
  const { stdout, stderr, ...receipt } = record;
  for (const [field, view] of [['stdout', stdout], ['stderr', stderr]]) {
    const raw = bytes(record[field + 'Bytes'], label + ' ' + field);
    if (rust || Object.hasOwn(record, field)) equal(view, raw.toString('utf8'), label + ' ' + field + ' text view');
  }
  return receipt;
}

function fixturePaths(root, fixture, base) {
  const dir = path.join(root, fixture);
  const repo = path.join(dir, 'repo');
  const home = path.join(dir, 'zodchi-home');
  const slash = repo.replaceAll('\\', '/');
  const folded = process.platform === 'win32' ? slash.toLowerCase() : slash;
  const slug = folded.replace(/[^A-Za-z0-9]/gu, '-');
  const digest = createHash('sha256').update(folded).digest('hex').slice(0, 12);
  return {
    dir, repo, home, slash, base, measured: new Map(),
    claim: path.join(dir, 'home', '.zodchi', 'packages', slug, 'clamp.json'),
    checkout: path.join(home, 'flow-checks', slug.slice(-16) + '-' + digest, 'checkout'),
  };
}

function flowArgv(row, f, spec, label) {
  if (spec.kind === 'start') {
    const file = row.argv?.[3];
    requireThat(typeof file === 'string' && argsShape.test(path.basename(file))
      && file === path.join(f.dir, path.basename(file)), label + ' args path');
    return [
      ['flow', 'code-package', '--args', file],
      ['flow', 'code-package', '--args', marker('args file')],
    ];
  }
  if (spec.kind === 'reply') {
    const flag = spec.decision === 'allow' ? '--allow-files' : '--file';
    return [
      ['flow', 'reply', f.run, flag, path.join(f.dir, 'protected-decision.txt')],
      ['flow', 'reply', marker('run'), flag, marker('decision file')],
    ];
  }
  return [
    ['flow', 'code-package', '--resume', f.run],
    ['flow', 'code-package', '--resume', marker('run')],
  ];
}

function verification(data, bind, f, prefix, checked, label) {
  requireThat(isObject(data), label + ' verification required');
  equal(data.tree, checked, label + ' verification tree');
  bind([...prefix, 'checkout'], f.checkout, 'checkout');
  const evidence = data.evidence;
  equal(evidence?.length, 2, label + ' evidence count');
  for (const [i, source] of ['checks', 'args.verify'].entries()) {
    const entry = evidence[i];
    equal([entry?.command, entry?.source, entry?.exitCode], [[checks[0], verify[0]][i], source, 0], label + ' check ' + source);
    const p = [...prefix, 'evidence', i];
    const log = f.journal + path.sep + 'logs/checks-1' + path.sep + ['checks-1.log', 'args-verify-1.log'][i];
    bind([...p, 'log'], log, 'checks log ' + source);
    requireThat(Number.isSafeInteger(entry.ms) && entry.ms >= 0, label + ' check duration ' + source);
    if (!f.measured.has(source)) f.measured.set(source, entry.ms);
    bind([...p, 'ms'], f.measured.get(source), 'check duration ' + source);
  }
}

function packageOutput(raw, f, spec, label) {
  return jsonBytes(raw, label, (data, bind) => {
    requireThat(isObject(data), label + ' result object');
    bind(['runId'], f.run, 'run');
    if (spec.kind === 'reply') {
      equal([data.status, data.step, data.answeredQuestions], ['ready', 'apply write', [1]], label + ' owner reply');
      equal(data.ready, true, label + ' reply ready');
      if (spec.decision === 'allow') equal(data.allowFiles, [check], label + ' permitted protected path');
      else requireThat(!Object.hasOwn(data, 'allowFiles'), label + ' drop reply allowed a path');
      bind(['resumeCommand'], 'zodchi flow code-package --resume ' + f.run + ' --detach');
      return;
    }
    equal([data.workflow, data.label], ['code-package', 'clamp'], label + ' package identity');
    bind(['base'], f.base);
    bind(['journal'], f.journal);
    if (spec.status) equal(data.status, spec.status, label + ' result status');
    if (spec.stoppedAt) equal(data.stoppedAt, spec.stoppedAt, label + ' stoppedAt');
    if (spec.reason) requireThat(typeof data.stoppedAt === 'string' && data.stoppedAt.includes(spec.reason), label + ' refusal reason');
    if (spec.question) requireThat(typeof data.question === 'string' && data.question.includes(spec.question), label + ' refusal question');
    if (spec.protected) {
      equal(data.protectedChanged, [check], label + ' protected path');
      equal(data.stoppedAt, 'protected checks changed at apply write', label + ' protected stop');
    }
    if (spec.conflicts) equal(data.conflicts, spec.conflicts, label + ' claim conflicts');
    if (spec.verdict) equal([data.approved, data.verdict], [spec.verdict === 'approved', spec.verdict], label + ' verdict');
    const changed = Object.keys(spec.published ?? spec.checked ?? {}).sort();
    equal(data.write?.changed?.length, changed.length, label + ' changed paths count');
    for (const [i, name] of changed.entries()) {
      bind(['write', 'changed', i], f.slash + '/' + name, 'changed ' + name);
    }

    const tree = treeHash({ ...source, ...spec.checked, ...spec.published });
    if (spec.published || spec.checked) verification(data.verification, bind, f, ['verification'], tree, label);
    const rounds = data.rounds;
    equal(rounds?.length, spec.published ? 1 : 0, label + ' rounds count');
    if (spec.published) {
      const [round] = rounds;
      equal([round?.n, round?.verdict, round?.checks?.ok, round?.review?.verdict], [1, 'approved', true, 'approved'], label + ' round outcomes');
      verification(round.checks, bind, f, ['rounds', 0, 'checks'], tree, label);
      verification(round.verification, bind, f, ['rounds', 0, 'verification'], tree, label);
      equal([round.commit?.tree, round.commit?.files], [tree, changed], label + ' commit tree and paths');
      const commit = round.commit?.commit;
      requireThat(typeof commit === 'string' && oidShape.test(commit) && commit !== f.base, label + ' published commit OID');
      f.commit ??= commit;
      if (f.failedCommit) equal(commit, f.failedCommit, label + ' publication reused the prepared commit');
      bind(['rounds', 0, 'commit', 'parent'], f.base, 'base');
      bind(['rounds', 0, 'commit', 'commit'], f.commit, 'commit');
      bind(['rounds', 0, 'review', 'reviewFile'], f.journal + path.sep + 'reviews/review-1.json', 'review file');
    }

    if (spec.status === 'waiting' && !spec.protected) {
      bind(['next'], 'Resolve the refusal, then resume run ' + f.run + ', or close it.');
    }
    if (spec.verdict === 'blocked') {
      bind(['claimLeftOpen'], f.claim);
      bind(['infra'], 'cannot parse claim ' + f.claim + ': EOF while parsing an object at line 1 column 1');
      equal(data.next, 'Resolve the claim error, then resume this run to finish closing it.', label + ' closure recovery instructions');
    }
    if (spec.stoppedAt === stopCommit) {
      const prefix = 'git update-ref -m zodchi flow clamp: round 1 refs/heads/main ';
      requireThat(typeof data.infra === 'string' && data.infra.startsWith(prefix), label + ' reference transaction command');
      const commit = data.infra.slice(prefix.length, prefix.length + 40);
      requireThat(oidShape.test(commit) && commit !== f.base, label + ' failed update commit OID');
      const attempt = prefix + commit + ' ' + f.base + ' failed (';
      requireThat(data.infra.startsWith(attempt), label + ' reference transaction parent');
      const failure = data.infra.slice(attempt.length);
      requireThat(/^exit (?:status|code): 128\): fatal: (?:ref updates aborted by hook|in 'prepared' phase, update aborted by the reference-transaction hook)$/u.test(failure), label + ' reference transaction error');
      f.failedCommit = commit;
      bind(['infra'], data.infra, 'ref update error ' + failure);
      bind(['next'], 'Fix the cause, then resume: zodchi flow code-package --resume ' + f.run
        + ' (it polls what was submitted), or with --rerun "commit 1" to run that step again under a new key. The claim ' + f.claim + ' stays open meanwhile.');
    }
    if (spec.stoppedAt === stopStale) {
      const now = treeHash({ ...source, [math]: userText });
      equal(data.next, 'A claimed file changed in the work tree after the checks of round 1 ran: the checked tree '
        + tree + ' is not the tree now (' + now + '). Nothing was committed.', label + ' stale tree diagnostic');
    }
  });
}

function stderr(raw, f, spec, label) {
  const text = utf8(raw, label + ' stderr');
  requireThat(!text.includes('\0'), label + ' invalid stderr');
  const lines = text.match(/[^\n]*\n|[^\n]+$/gu) ?? [];
  const turns = [];
  let cuts = 0;
  const compared = lines.map((line, i) => {
    const eol = line.match(/\r?\n$/u)?.[0] ?? '';
    const content = line.slice(0, line.length - eol.length);
    if (content.startsWith('zodchi flow: cut after ')) {
      equal(content, 'zodchi flow: cut after ' + spec.cut + ' (ZODCHI_FLOW_CUT)', label + ' cut diagnostic');
      requireThat(i === lines.length - 1 && eol, label + ' cut diagnostic position');
      cuts++;
    }
    for (const [j, turn] of steps.entries()) {
      const model = ['fake-writer medium', 'fake-reviewer high'][j];
      const progress = run => run + ': ' + turn + ' · codex/' + model + ' · flow-' + run + '-' + turn.replace(' ', '-');
      if (content === progress(f.run)) {
        turns.push(turn);
        return progress(marker('run')) + eol;
      }
    }
    return line;
  }).join('');
  equal(turns, spec.turns ?? [], label + ' model progress');
  equal(cuts, spec.cut ? 1 : 0, label + ' cut diagnostic count');
  return compared;
}

function gitProbe(row, spec, f, rust, label) {
  const argv = ['-C', f.repo, ...spec.argv.map(arg => arg === 'BASE..HEAD' ? f.base + '..HEAD' : arg)];
  const checked = command(row, 'git', argv, f.repo, 0, rust, label);
  const stdout = utf8(row.stdoutBytes, label + ' stdout');
  let compared = stdout;
  switch (spec.stdout) {
    case 'crlf base': {
      const oid = stdout.slice(0, 40);
      requireThat(oidShape.test(oid) && oid !== f.base, label + ' CRLF baseline OID');
      equal(stdout, oid + '\n', label + ' CRLF baseline');
      f.base = oid;
      compared = marker('CRLF base') + '\n';
      break;
    }
    case 'base':
      equal(stdout, f.base + '\n', label + ' HEAD at baseline');
      compared = marker('base') + '\n';
      break;
    case 'commit':
      requireThat(f.commit, label + ' published commit required');
      equal(stdout, f.commit + '\n', label + ' single published commit');
      compared = marker('commit') + '\n';
      break;
    default:
      equal(stdout, spec.stdout, label + ' stdout');
  }
  return { ...checked, cwd: marker('repo'), argv: ['-C', marker('repo'),
    ...spec.argv.map(arg => arg === 'BASE..HEAD' ? marker('base') + '..HEAD' : arg),
  ], stdoutBytes: compared };
}

function lane(record, executable, rust) {
  const { scenario, root, commands, assertions, observations, ...metadata } = record;
  const fixtures = layouts[scenario];
  equal(record.verdict, 'pass', 'record verdict');
  requireThat(typeof root === 'string' && path.isAbsolute(root) && path.resolve(root) === root
    && root !== path.parse(root).root && !/^[\\/]{2}[?.][\\/]/u.test(root), 'lane root form');
  requireThat(typeof executable === 'string' && path.isAbsolute(executable), 'lane executable path required');
  const actions = fixtures.flatMap(f => f.actions);
  requireThat(Array.isArray(commands) && commands.length === 1 + actions.filter(a => a.kind !== 'observation').length, 'command count');
  requireThat(Array.isArray(observations) && observations.length === actions.filter(a => a.kind === 'observation').length, 'observation count');
  requireThat(Array.isArray(assertions), 'assertions required');

  const baseline = 'the fixture has its baseline commit ';
  const name = assertions[1]?.name;
  const seed = typeof name === 'string' && name.startsWith(baseline) ? name.slice(baseline.length) : null;
  requireThat(typeof seed === 'string' && oidShape.test(seed), 'seed baseline assertion OID');
  const expected = ['git init repo', baseline + seed];
  for (const f of fixtures) expected.push('the fixture copy has the seed baseline commit', ...f.assertions);
  equal(assertions, expected.map(name => ({ name, passed: true })), 'ordered assertions');

  const init = command(commands[0], 'git', ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], root, 0, rust, 'seed init');
  const compared = [{ ...init, cwd: marker('root'), argv: [...init.argv.slice(0, -1), marker('seed repo')] }];
  const runIds = new Set();
  let index = 1;
  let checkpoint = 0;
  for (const layout of fixtures) {
    const f = fixturePaths(root, layout.fixture, seed);
    for (const spec of layout.actions) {
      if (spec.kind === 'observation') {
        const name = spec.name;
        equal(observations[checkpoint++], { fixture: layout.fixture, afterCommands: index, name, value: spec.value },
          layout.fixture + ' observation ' + name + ' after ' + index + ' commands');
        continue;
      }

      const label = layout.fixture + ' command ' + index;
      const row = commands[index++];
      if (spec.kind === 'git') {
        compared.push(gitProbe(row, spec, f, rust, label + ' Git ' + spec.argv[0]));
        continue;
      }

      requireThat(isObject(row), label + ' command required');
      if (spec.kind === 'start') {
        // The first write progress line is present even when start is cut
        // before a JSON result. stderr() checks its full spelling and role.
        const run = utf8(row.stderrBytes, label + ' stderr').split(':', 1)[0];
        requireThat(runShape.test(run) && !runIds.has(run), label + ' fixture run ID');
        f.run = run;
        f.journal = path.join(f.home, 'flows', f.run);
        runIds.add(run);
      }
      const [argv, comparedArgv] = flowArgv(row, f, spec, label);
      const checked = command(row, executable, argv, f.repo, spec.code, rust, label);

      let stdout;
      if (spec.cut) {
        equal(row.stdoutBytes, [], label + ' cut stdout');
      } else {
        stdout = packageOutput(row.stdoutBytes, f, spec, label + ' stdout');
        if (spec.status === 'waiting') {
          if (spec.repeatRefusal) equal(row.stdoutBytes, f.refusal, label + ' saved refusal');
          else f.refusal = row.stdoutBytes;
        }
        if (spec.verdict === 'blocked') {
          const { claimLeftOpen, infra, next, stoppedAt, ...result } = stdout.data;
          f.blockedResult = result;
        } else if (f.blockedResult) {
          equal(f.blockedResult, { ...stdout.data, approved: false, verdict: 'blocked' },
            label + ' closure retry reused result');
        }
      }
      compared.push({
        ...checked, program: marker('zodchi'), cwd: marker('repo'), argv: comparedArgv,
        stdoutBytes: stdout?.compared ?? '', stderrBytes: stderr(row.stderrBytes, f, spec, label),
      });
    }
  }
  return { compared, metadata };
}

export function compare(left, right, nodeExe, rustExe) {
  requireThat(isObject(left) && isObject(right) && scenarios.includes(left.scenario) && right.scenario === left.scenario, 'scenario ID differs or is unsupported');
  const a = lane(left, nodeExe, false);
  const b = lane(right, rustExe, true);
  const outside = (from, to) => {
    const rel = path.relative(from, to);
    return rel === '..' || rel.startsWith('..' + path.sep) || path.isAbsolute(rel);
  };
  requireThat(outside(left.root, right.root) && outside(right.root, left.root), 'lane roots must be independent');
  equal(a.metadata, b.metadata, 'record metadata');
  for (const [i, value] of a.compared.entries()) {
    const other = b.compared[i];
    equal(Object.keys(value).sort(), Object.keys(other).sort(), 'command ' + i + ' fields');
    for (const [field, actual] of Object.entries(value)) {
      equal(actual, other[field], 'command ' + i + ' ' + field);
    }
  }
}
