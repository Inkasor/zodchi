import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import path from 'node:path';
import { test } from 'node:test';
import { compare, scenarios } from './flow-workspace-audit.mjs';

const [copies, search] = scenarios;
const term = 'QuokkaPrivateFixture';
const sigmas = 'ΟΣ';
const matchName = 'match-QuokkaPrivateFixture-ΟΣ.txt';
const redacted = 'match-[term 2]-[term 3].txt';
const matchText = 'QuokkaPrivateFixture quokkaprivatefixture\nother\nQuokkaPrivateFixture\n';
const owner = 'owner decisions';
const bytes = text => [...Buffer.from(text)];
const sha = text => createHash('sha256').update(text).digest('hex');
const pretty = value => JSON.stringify(value, null, 2) + '\n';

const names = {
  [search]: [
    'search completes',
    'only eligible text files match, with line numbers and term indices',
    'the redacted path retains a fingerprint of the original',
    'matching file size and digest identify the inspected bytes',
    'inventory and search describe the same bytes',
    'summary counts files and matches',
    'stdout contains no term',
    'journal contains no term',
    'stdout and journal redact the term ending in uppercase sigma',
    'resuming an interrupted search requests a restart',
    'resume writes no inventory without the original search',
    'the interrupted run does not publish the private filename',
  ],
  [copies]: [
    'the refusal identifies the private term by its original line index',
    'the refusal output contains no private term',
    'the refusal creates no audit journal',
    'search with a clean destination reaches the owner gate',
    'the clean start publishes the search inventory before copying',
    'the workflow hands the inventory to the owner',
    'the next process sees the owner gate',
    'a repository is reported and cannot be picked',
    'inventory reports the nested repository',
    'an inventory-only run with a nested worktree reports no search work',
    'survey creates no archive',
    'the reply is stored for validation by the resumed workflow',
    'a stale approval cannot authorize copies',
    'no archive from a stale approval',
    'record the exact approved selection',
    'a changed source is reported and skipped',
    'the receipts reflect each actual action',
    'the archived bytes match the inventory',
    'the approval preserves the original',
    'resume returns the original receipt',
  ],
};

// In-memory fixtures exercise the comparator without invoking the scenario, product or filesystem.
function fixture(scenario, lane) {
  const root = path.resolve('disposable-audit-' + lane);
  const dir = path.join(root, scenario);
  const repo = path.join(dir, 'repo');
  const program = path.join(root, 'bin', process.platform === 'win32' ? 'zodchi.exe' : 'zodchi');
  const workspace = path.join(dir, 'workspace');
  const archive = path.join(dir, 'verified copy');
  const terms = path.join(dir, 'terms.txt');
  const audited = path.toNamespacedPath(workspace);
  const destination = path.toNamespacedPath(archive);
  const flows = path.join(dir, 'zodchi-home', 'flows');
  const base = String(lane).repeat(40);
  const row = (program, argv, cwd, code, stdout = '', stderr = '') => ({
    program, argv, cwd, code, timedOut: false, stdout, stderr, stdoutBytes: bytes(stdout), stderrBytes: bytes(stderr),
  });
  const commands = [row('git', ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], root, 0)];
  const push = (argv, code, value, err) => commands.push(row(program, ['flow', ...argv], repo, code, value ? pretty(value) : '', err));
  const assertions = ['git init repo', 'the fixture has its baseline commit ' + base,
    'the fixture copy has the seed baseline commit', ...names[scenario]].map(name => ({ name, passed: true }));
  const workspaceTimes = [];
  const observations = { fixtureBase: base, beforeStart: null, modelTurns: null, workspaceTimes };
  const mtime = 1700000000000 + 1000 * lane;
  const reads = (names, build) => names.map(name => [name, build(name)]);
  const time = name => {
    const stamp = mtime + workspaceTimes.length;
    workspaceTimes.push([name, stamp]);
    return stamp;
  };
  const file = (name, content) => ({
    kind: 'file', bytes: Buffer.byteLength(content), changedAtMs: time(name), sha256: sha(content), verdict: 'ASK',
  });
  const folder = (name, children) => {
    const changedAtMs = time(name);
    const states = children().map(([name, state]) => ({ name, state }));
    return { kind: 'directory', bytes: states.reduce((n, row) => n + row.state.bytes, 0), changedAtMs,
      children: states.length, sha256: sha(JSON.stringify(states)), verdict: 'ASK' };
  };
  const items = (rows, withSearch) => rows.map(([name, state]) => ({
    path: name === matchName ? redacted : name, state, archivable: state.kind === 'file',
    ...(withSearch ? { pathSha256: sha(name) } : {}),
  }));
  const isoAt = index => new Date(Date.UTC(2026, 0, 1, 0, 0, 0, 10 * lane + index)).toISOString();
  const run = (number, input, report) => {
    const runId = '20260101-000000-' + (lane * 100 + number).toString(16).padStart(6, '0');
    const journal = path.join(flows, runId);
    const inventorySha256 = sha(JSON.stringify(report));
    const identity = { runId, workflow: 'workspace-audit', version: '1' };
    const result = { ...identity, journal, inventory: path.join(journal, 'inventory.json'), inventorySha256, items: report.items.length };
    const sorted = (_, value) => value && typeof value === 'object' && !Array.isArray(value)
      ? Object.fromEntries(Object.entries(value).sort(([left], [right]) => left.localeCompare(right))) : value;
    const runInfo = { ...identity, release: '1.2.3', createdAt: isoAt(0), repo: audited, archive: input.archive ? destination : null,
      searchRequired: Boolean(input.search), inputs: { argsSha256: sha(JSON.stringify(input, sorted)) } };
    const artifacts = (events, value, hasInventory = true) => {
      const lines = events.map(([kind, step, extra], i) =>
        JSON.stringify({ kind, step, ...extra, seq: i + 1, at: isoAt(i + 1) }) + '\n').join('');
      const texts = { 'events.jsonl': lines, ...(hasInventory ? { 'inventory.json': pretty(report) } : {}),
        ...(value ? { 'result.json': pretty(value) } : {}), 'run.json': pretty(runInfo) };
      return { path: journal, files: Object.entries(texts).map(([path, text]) => ({ path, bytes: bytes(text) })) };
    };
    const method = input.search ? 'pathSha256 (search is enabled)' : 'name';
    const question = 'Approve copies by precise inventory item ' + method +
      '. Reply with a JSON object containing inventorySha256 "' + inventorySha256 +
      '" and copy, an array of names marked archivable. An empty array keeps everything.';
    return { runId, result, artifacts, question, journal, inventorySha256,
      resume: ['workspace-audit', '--resume', runId], waiting: ['waiting', owner, { question }] };
  };
  const argsFile = path.join(dir, scenario === search ? 'search.json' : 'audit.json');
  const start = ['workspace-audit', '--args', argsFile];
  const inputAt = (name, value, dest = argsFile) => { observations[name] = { path: dest, bytes: bytes(JSON.stringify(value)) }; };

  if (scenario === search) {
    const input = { root: workspace, search: { terms, exclude: ['excluded', '**/cache'], maxFileMb: 1 } };
    inputAt('searchInput', input);
    const report = { root: audited, items: items([
      ['binary.bin', file('binary.bin', '\0' + term)],
      ['cache', folder('cache', () => [['item.txt', file('cache/item.txt', sigmas)]])],
      ['excluded', folder('excluded', () => [['nested', folder('excluded/nested', () => [['hidden.txt', file('excluded/nested/hidden.txt', term)]])]])],
      ['large.txt', file('large.txt', term + 'x'.repeat(1024 * 1024))],
      [matchName, file(matchName, matchText)],
      ['mycache', folder('mycache', () => [['item.txt', file('mycache/item.txt', sigmas)]])],
      ['outside-link', { kind: 'link', verdict: 'ASK', changedAtMs: time('outside-link') }],
    ], true), uninspected: 0, search: {
      files: [
        { path: redacted, pathSha256: sha(matchName), bytes: Buffer.byteLength(matchText), sha256: sha(matchText),
          terms: [{ index: 2, count: 3, lines: [1, 3] }] },
        { path: 'mycache/item.txt', pathSha256: sha('mycache/item.txt'), bytes: Buffer.byteLength(sigmas), sha256: sha(sigmas),
          terms: [{ index: 3, count: 1, lines: [1] }] },
      ],
      summary: [{ index: 1, files: 0, matches: 0 }, { index: 2, files: 1, matches: 3 }, { index: 3, files: 1, matches: 1 }],
      uninspected: 0,
    } };
    const searched = run(1, input, report);
    const output = { ...searched.result, approved: true, outcome: 'inventoried' };
    push(start, 0, output);
    push(searched.resume, 1, null,
      'The audit inventory is unavailable. Start a new workspace audit with the original arguments.\n');
    Object.assign(observations, {
      terms: bytes('unused\n' + term + '\n' + sigmas + '\n'),
      matchingBytes: bytes(matchText), outsideLink: path.join(dir, 'outside.txt'),
      surveyed: searched.artifacts([['finished', 'result']], output),
      beforeResume: searched.artifacts([], null, false), interrupted: searched.artifacts([], null, false),
      finalFlows: [searched.runId],
    });
  } else {
    const cleanInput = { root: workspace, archive, search: { terms } };
    const plainInput = { root: workspace, archive };
    inputAt('refusedInput', { root: workspace, archive: path.join(dir, 'copy-for-quokkaarchiveéchantillon'), search: { terms } });
    inputAt('cleanInput', cleanInput);
    inputAt('openedInput', plainInput);
    const rows = [
      ['first.txt', file('first.txt', 'original file')],
      ['second.txt', file('second.txt', 'changes before copying')],
      ['source repo', { kind: 'git', verdict: 'KEEP', status: '## No commits yet on master', dirtyPaths: 1, changedAtMs: time('source repo') }],
    ];
    const clean = run(1, cleanInput, { root: audited, items: items(rows, true), uninspected: 0,
      search: { files: [], summary: [{ index: 2, files: 0, matches: 0 }], uninspected: 0 } });
    const opened = run(2, plainInput, { root: audited, items: items(rows, false), uninspected: 0 });
    const waiting = run => ({ ...run.result, status: 'waiting', question: run.question, approved: false });
    const status = { runId: opened.runId, status: 'waiting', step: owner, event: 'waiting', question: opened.question,
      journal: opened.journal, repo: audited, workflow: 'workspace-audit', version: '1',
      answerForm: { kind: 'free-text', command: 'zodchi flow reply ' + opened.runId + ' --file <answer.txt>' } };
    const stale = { inventorySha256: 'a different inventory', copy: ['first.txt'] };
    const approved = { inventorySha256: opened.inventorySha256, copy: ['first.txt', 'second.txt'] };
    const replyFile = path.join(dir, 'reply.json');
    inputAt('staleReply', stale, replyFile);
    inputAt('approvedReply', approved, replyFile);
    const reply = ['reply', opened.runId, '--file', replyFile];
    const ready = { runId: opened.runId, status: 'ready', step: owner, answeredQuestions: [1], ready: true,
      resumeCommand: 'zodchi flow workspace-audit --resume ' + opened.runId + ' --detach' };
    const staleEvents = [opened.waiting, ['rerun', owner, { ownerAnswer: JSON.stringify(stale) }], opened.waiting];
    const doneEvents = [...staleEvents, ['rerun', owner, { ownerAnswer: JSON.stringify(approved) }],
      ['intent', 'archive', { attempt: 1, inventorySha256: opened.inventorySha256 }], ['finished', 'result']];
    const done = { ...opened.result, outcome: 'partial', approved: false, copies: [
      { path: 'first.txt', copy: path.join(destination, 'first.txt'), sha256: sha('original file'), status: 'verified' },
      { path: 'second.txt', status: 'skipped', reason: 'The source changed since inventory.' },
    ] };
    const archiveRows = () => [
      { path: '.zodchi-audit.json', bytes: bytes(JSON.stringify({ runId: opened.runId, inventorySha256: opened.inventorySha256 })) },
      { path: 'first.txt', bytes: bytes('original file') },
    ];
    push(start, 2, { workflow: 'workspace-audit', approved: false,
      refused: 'The archive destination contains a private term at index 2. Choose a destination without it.' });
    push(start, 2, waiting(clean));
    push(start, 2, waiting(opened));
    push(['status', opened.runId], 0, status);
    push(reply, 0, ready);
    push(opened.resume, 2, waiting(opened));
    push(reply, 0, ready);
    push(opened.resume, 2, done);
    push(opened.resume, 2, done);
    Object.assign(observations, {
      nestedGitInit: row('git', ['-C', path.join(workspace, 'source repo'), 'init', '--quiet'], root, 0),
      terms: bytes('\uFEFF\n  QuokkaArchiveÉchantillon  \n'),
      refusedFlows: null, refusedArchive: null, cleanArchive: null, openedArchive: null, staleArchive: null,
      clean: clean.artifacts([clean.waiting]), opened: opened.artifacts([opened.waiting]),
      stale: opened.artifacts(staleEvents), copied: opened.artifacts(doneEvents, done), replay: opened.artifacts(doneEvents, done),
      copiedArchive: archiveRows(), replayArchive: archiveRows(), finalFlows: [clean.runId, opened.runId].sort(),
      retained: reads(['first.txt', 'second.txt', 'source repo/worktree-dir/working.txt'], name =>
        bytes({ 'first.txt': 'original file', 'second.txt': 'new source bytes',
          'source repo/worktree-dir/working.txt': 'nested working file' }[name])),
    });
  }
  const checkpoints = scenario === search ? [
    [1, 'fixtureBase', 'searchInput', 'terms', 'beforeStart', 'workspaceTimes', 'outsideLink'],
    [2, 'surveyed', 'matchingBytes', 'beforeResume'],
    [3, 'interrupted', 'finalFlows', 'modelTurns'],
  ] : [
    [1, 'fixtureBase', 'nestedGitInit', 'terms', 'workspaceTimes', 'beforeStart', 'refusedInput'],
    [2, 'refusedFlows', 'refusedArchive', 'cleanInput'],
    [3, 'clean', 'cleanArchive', 'openedInput'],
    [5, 'opened', 'openedArchive', 'staleReply'],
    [7, 'staleArchive', 'stale', 'approvedReply'],
    [9, 'copiedArchive', 'copied', 'retained'],
    [10, 'replayArchive', 'replay', 'finalFlows', 'modelTurns'],
  ];
  const ordered = checkpoints.flatMap(([afterCommands, ...names]) =>
    names.map(name => ({ fixture: scenario, afterCommands, name, value: observations[name] })));
  return { record: { scenario, root, verdict: 'pass', commands, assertions, observations: ordered }, program };
}

const observation = (record, name) => record.observations.find(row => row.name === name);

function checkPair(scenario, drift, pattern) {
  const a = fixture(scenario, 1);
  const b = fixture(scenario, 2);
  const run = () => compare(a.record, b.record, a.program, b.program);
  if (!drift) return assert.doesNotThrow(run);
  drift(b.record, a.record);
  assert.throws(run, pattern);
}

function mutateOutput(command, change) {
  const value = JSON.parse(command.stdout);
  change(value);
  command.stdout = pretty(value);
  command.stdoutBytes = bytes(command.stdout);
}

function mutateInventory(checkpoint, change) {
  const file = checkpoint.files.find(row => row.path === 'inventory.json');
  const value = JSON.parse(Buffer.from(file.bytes));
  change(value);
  file.bytes = bytes(pretty(value));
}

test('the two workspace audit IDs accept independent complete records', () => {
  assert.deepEqual(scenarios, ['flow-workspace-audit-copies', 'flow-workspace-audit-search']);
  for (const scenario of scenarios) checkPair(scenario);
});

test('rejects an omitted snapshot, an unexpected artifact and a journal from the wrong run', () => {
  checkPair(search, r => { r.observations = r.observations.filter(row => row.name !== 'beforeResume'); }, /observation count/);
  checkPair(search, r => { delete observation(r, 'beforeResume').value; }, /beforeResume\) value/);
  checkPair(search, r => { observation(r, 'interrupted').value.files.push({ path: 'inventory.json', bytes: [] }); }, /journal artifacts/);
  checkPair(copies, r => {
    const clean = observation(r, 'clean');
    const opened = observation(r, 'opened');
    [clean.value, opened.value] = [opened.value, clean.value];
  }, /clean path/);
});

test('rejects reordered, mistimed, wrong-fixture and duplicate observations', () => {
  checkPair(search, r => {
    const rows = r.observations;
    const i = rows.indexOf(observation(r, 'surveyed'));
    [rows[i], rows[i + 1]] = [rows[i + 1], rows[i]];
  }, /surveyed\) name/);
  checkPair(copies, r => { observation(r, 'stale').afterCommands -= 1; }, /stale\) afterCommands/);
  checkPair(copies, r => { observation(r, 'cleanArchive').fixture = search; }, /cleanArchive\) fixture/);
  checkPair(search, r => { observation(r, 'beforeResume').name = 'surveyed'; }, /beforeResume\) name/);
});

test('rejects changed search counts, line numbers, digests and outside-link targets', () => {
  checkPair(search, r => mutateInventory(observation(r, 'surveyed').value, i => { i.search.files[0].terms[0].count = 2; }), /search match 0 terms/);
  checkPair(search, r => mutateInventory(observation(r, 'surveyed').value, i => { i.search.files[0].terms[0].lines = [1, 2]; }), /search match 0 terms/);
  checkPair(search, r => mutateInventory(observation(r, 'surveyed').value, i => { i.items[1].state.sha256 = '0'.repeat(64); }), /cache state sha256/);
  checkPair(search, r => { observation(r, 'outsideLink').value = path.join(r.root, 'wrong.txt'); }, /outside link target/);
});

test('rejects wrong command, executable, timeout, bytes and reordered assertions', () => {
  checkPair(search, r => { r.commands[1].program = 'zodchi'; }, /search start program/);
  checkPair(search, r => { r.commands[2].timedOut = true; }, /interrupted search resume timedOut/);
  checkPair(copies, r => { r.commands[7].argv[4] += '.wrong'; }, /approvedReply argv/);
  checkPair(copies, r => { r.commands[8].stderrBytes.push(32); }, /approved resume stderr text/);
  checkPair(copies, r => { [r.assertions[3], r.assertions[4]] = [r.assertions[4], r.assertions[3]]; }, /ordered assertions/);
  checkPair(search, (r, a) => { r.verdict = a.verdict = 'fail'; }, /passing verdict/);
});

test('rejects archive path drift, changed bytes, lost originals and extra model turns', () => {
  checkPair(copies, r => mutateOutput(r.commands[8], x => { x.copies[0].copy += '.wrong'; }), /copies\.0\.copy/);
  checkPair(copies, r => mutateOutput(r.commands[7], x => { x.resumeCommand += ' --wrong'; }), /resumeCommand/);
  checkPair(copies, r => { observation(r, 'copiedArchive').value[1].bytes[0] = 88; }, /copied bytes/);
  checkPair(copies, r => { observation(r, 'retained').value.pop(); }, /retained/);
  checkPair(copies, r => { observation(r, 'modelTurns').value = bytes('{"step":"write"}\n'); }, /modelTurns/);
});

test('preserves unknown JSON fields and bytes outside the validated bindings', () => {
  checkPair(copies, r => mutateOutput(r.commands[1], x => { x.extra = { unchanged: 'drift' }; }), /ordered command 1/);
  checkPair(copies, r => { observation(r, 'copied').extra = { changed: true }; }, /paired observation copied/);
  checkPair(copies, r => {
    r.commands[1].stdout += ' ';
    r.commands[1].stdoutBytes = bytes(r.commands[1].stdout);
  }, /ordered command 1/);
});
