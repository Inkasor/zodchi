import { createHash } from 'node:crypto';
import path from 'node:path';
import { isDeepStrictEqual } from 'node:util';

const copies = 'flow-workspace-audit-copies';
const search = 'flow-workspace-audit-search';
export const scenarios = [copies, search];

const privateTerm = 'QuokkaPrivateFixture';
const sigma = 'ΟΣ';
const archiveTerm = 'QuokkaArchiveÉchantillon';
const matchName = 'match-' + privateTerm + '-' + sigma + '.txt';
const redactedName = 'match-[term 2]-[term 3].txt';
const matchText = privateTerm + ' ' + privateTerm.toLowerCase() + '\nother\n' + privateTerm + '\n';
const refusal = 'The archive destination contains a private term at index 2. Choose a destination without it.';
const restart = 'The audit inventory is unavailable. Start a new workspace audit with the original arguments.';
const sha = value => createHash('sha256').update(value).digest('hex');
const runId = /^\d{8}-\d{6}-[0-9a-f]{6}$/;
const oid = /^[0-9a-f]{40}$/;
const iso = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/;

const assertionNames = {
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

function requireValue(ok, label) {
  if (!ok) throw new Error('workspace audit ' + label);
}

function equal(actual, expected, label) {
  requireValue(isDeepStrictEqual(actual, expected), label);
}

function bytes(value, label) {
  requireValue(Array.isArray(value) && value.every(x => Number.isInteger(x) && x >= 0 && x <= 255), label + ' bytes');
  return Buffer.from(value);
}

function utf8(raw, label) {
  const text = raw.toString('utf8');
  requireValue(Buffer.from(text).equals(raw), label + ' UTF-8');
  return text;
}

function fields(value, expected, label) {
  requireValue(value && typeof value === 'object' && !Array.isArray(value), label + ' object');
  for (const [key, field] of Object.entries(expected)) equal(value[key], field, label + ' ' + key);
}

// Visit exact scalar locations and preserve all unbound bytes, including key order and whitespace.
function jsonText(text, label, check) {
  let value;
  try { value = JSON.parse(text); } catch { throw new Error('workspace audit ' + label + ' JSON'); }
  const bindings = new Map();
  check(value, (keys, expected, role = keys.join('.')) => {
    const actual = keys.reduce((row, key) => row?.[key], value);
    equal(actual, expected, label + ' ' + keys.join('.'));
    bindings.set(JSON.stringify(keys), { expected, role });
  });
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
  const replacements = [];
  let i = 0;
  const walk = keys => {
    const token = tokens[i++];
    if (token[0] === '{') {
      const seen = new Set();
      while (tokens[i][0] !== '}') {
        const key = JSON.parse(tokens[i++][0]);
        requireValue(!seen.has(key), label + ' duplicate JSON field');
        seen.add(key);
        i++;
        walk([...keys, key]);
        if (tokens[i][0] === ',') i++;
      }
      i++;
    } else if (token[0] === '[') {
      let index = 0;
      while (tokens[i][0] !== ']') {
        walk([...keys, index++]);
        if (tokens[i][0] === ',') i++;
      }
      i++;
    } else {
      const key = JSON.stringify(keys);
      if (bindings.has(key)) {
        const { expected, role } = bindings.get(key);
        equal(token[0], JSON.stringify(expected), label + ' generated token encoding');
        replacements.push([token.index, token[0].length, '\0' + role + '\0']);
        bindings.delete(key);
      }
    }
  };
  walk([]);
  equal(bindings.size, 0, label + ' unvisited field');
  for (const [start, length, replacement] of replacements.reverse()) {
    text = text.slice(0, start) + replacement + text.slice(start + length);
  }
  return { value, text };
}

const jsonBytes = (raw, label, check) => jsonText(utf8(raw, label), label, check);
const now = (value, label) => {
  requireValue(typeof value === 'string' && iso.test(value) && Number.isFinite(Date.parse(value)) &&
    new Date(value).toISOString() === value, label + ' timestamp');
  return Date.parse(value);
};

function command(row, program, cwd, argv, code, label) {
  fields(row, { program, cwd, argv, code, timedOut: false }, label);
  const { stdoutBytes, stderrBytes, stdout, stderr, ...rest } = row;
  const out = bytes(stdoutBytes, label + ' stdout');
  const err = bytes(stderrBytes, label + ' stderr');
  // Node's shared git-init record only includes bytes. Where decoded text is present it must agree.
  if (program !== 'git' || Object.hasOwn(row, 'stdout')) equal(stdout, out.toString('utf8'), label + ' stdout text');
  if (program !== 'git' || Object.hasOwn(row, 'stderr')) equal(stderr, err.toString('utf8'), label + ' stderr text');
  return {
    ...rest, program: program === 'git' ? 'git' : '<zodchi>', cwd: '<cwd>',
    argv: ['<validated argv>'], stdout: out, stderr: err,
  };
}

function validateInput(row, name, file, value, replacements) {
  fields(row, { path: file }, name);
  const raw = bytes(row.bytes, name);
  equal(raw, Buffer.from(JSON.stringify(value)), name + ' contents');
  return {
    ...row, path: '<input>',
    bytes: jsonBytes(raw, name, (_, bind) => {
      for (const [keys, expected] of replacements) bind(keys, expected);
    }).text,
  };
}

// The directory fingerprint embeds all child states, including their fixture mtimes.
function inventory(raw, root, kind, rawTimes) {
  const isSearch = kind === 'search';
  const tree = isSearch ? {
    'binary.bin': Buffer.concat([Buffer.from([0]), Buffer.from(privateTerm)]),
    cache: { 'item.txt': sigma },
    excluded: { nested: { 'hidden.txt': privateTerm } },
    'large.txt': privateTerm + 'x'.repeat(1024 * 1024),
    [matchName]: matchText,
    mycache: { 'item.txt': sigma },
    'outside-link': null,
  } : { 'first.txt': 'original file', 'second.txt': 'changes before copying', 'source repo': null };
  const timePaths = [];
  function collectTimes(rows, prefix) {
    for (const [name, entry] of Object.entries(rows)) {
      timePaths.push(prefix + name);
      if (entry && typeof entry === 'object' && !Buffer.isBuffer(entry)) collectTimes(entry, prefix + name + '/');
    }
  }
  collectTimes(tree, '');
  equal(rawTimes?.map(row => row[0]), timePaths, 'workspace timestamp paths');
  requireValue(rawTimes.every(row => row.length === 2 && Number.isSafeInteger(row[1]) && row[1] >= 0), 'workspace timestamp shape');
  const times = new Map(rawTimes);
  function state(entry, relative) {
    const changedAtMs = times.get(relative);
    if (typeof entry === 'string' || Buffer.isBuffer(entry)) {
      return { kind: 'file', bytes: Buffer.byteLength(entry), changedAtMs, sha256: sha(entry), verdict: 'ASK' };
    }
    if (entry === null) return isSearch ? { kind: 'link', verdict: 'ASK', changedAtMs } :
      { kind: 'git', verdict: 'KEEP', dirtyPaths: 1, changedAtMs };
    const rows = Object.entries(entry).map(([name, child]) => ({ name, state: state(child, relative + '/' + name) }));
    return { kind: 'directory', bytes: rows.reduce((n, row) => n + row.state.bytes, 0),
      changedAtMs, children: rows.length, sha256: sha(JSON.stringify(rows)), verdict: 'ASK' };
  }
  return jsonBytes(raw, 'inventory', (data, bind) => {
    bind(['root'], root);
    equal(data.uninspected, 0, 'inventory uninspected count');
    equal(data.items?.map(row => row.path), Object.keys(tree).map(name => name === matchName ? redactedName : name), 'inventory paths');
    const hasSearch = kind !== 'plain';
    data.items.forEach((item, i) => {
      const [name, entry] = Object.entries(tree)[i];
      const expected = state(entry, name);
      fields(item.state, expected, 'inventory ' + name + ' state');
      bind(['items', i, 'state', 'changedAtMs'], expected.changedAtMs, 'mtime:' + name);
      if (expected.kind === 'directory') bind(['items', i, 'state', 'sha256'], expected.sha256, 'dir:' + name);
      if (expected.kind === 'git') requireValue(typeof item.state.status === 'string' && item.state.status.startsWith('## '),
        'nested Git branch status');
      equal(item.archivable, expected.kind === 'file', 'inventory archivable ' + name);
      if (hasSearch) equal(item.pathSha256, sha(name), 'inventory path fingerprint ' + name);
      else requireValue(!Object.hasOwn(item, 'pathSha256'), 'inventory unexpected path fingerprint');
    });
    if (isSearch) {
      const hits = [
        { path: redactedName, pathSha256: sha(matchName), bytes: Buffer.byteLength(matchText), sha256: sha(matchText),
          terms: [{ index: 2, count: 3, lines: [1, 3] }] },
        { path: 'mycache/item.txt', pathSha256: sha('mycache/item.txt'), bytes: Buffer.byteLength(sigma), sha256: sha(sigma),
          terms: [{ index: 3, count: 1, lines: [1] }] },
      ];
      equal(data.search?.files?.length, hits.length, 'search match count');
      hits.forEach((hit, i) => fields(data.search.files[i], hit, 'search match ' + i));
      equal(data.search.summary, [
        { index: 1, files: 0, matches: 0 }, { index: 2, files: 1, matches: 3 }, { index: 3, files: 1, matches: 1 },
      ], 'search summary');
      equal(data.search.uninspected, 0, 'search uninspected count');
    } else if (hasSearch) {
      fields(data.search, { files: [], summary: [{ index: 2, files: 0, matches: 0 }], uninspected: 0 }, 'archive search');
    } else {
      requireValue(!Object.hasOwn(data, 'search'), 'inventory-only search state');
    }
  });
}

const ownerStep = 'owner decisions';
const ownerQuestion = (digest, by) => 'Approve copies by precise inventory item ' + by +
  '. Reply with a JSON object containing inventorySha256 "' + digest +
  '" and copy, an array of names marked archivable. An empty array keeps everything.';

// The recorder uses array position for order. Counts include the shared seed init.
// The nested Git init is captured as an observation.
const observationSequence = {
  [search]: [
    [1, 'fixtureBase', 'searchInput', 'terms', 'beforeStart', 'workspaceTimes', 'outsideLink'],
    [2, 'surveyed', 'matchingBytes', 'beforeResume'],
    [3, 'interrupted', 'finalFlows', 'modelTurns'],
  ],
  [copies]: [
    [1, 'fixtureBase', 'nestedGitInit', 'terms', 'workspaceTimes', 'beforeStart', 'refusedInput'],
    [2, 'refusedFlows', 'refusedArchive', 'cleanInput'],
    [3, 'clean', 'cleanArchive', 'openedInput'],
    [5, 'opened', 'openedArchive', 'staleReply'],
    [7, 'staleArchive', 'stale', 'approvedReply'],
    [9, 'copiedArchive', 'copied', 'retained'],
    [10, 'replayArchive', 'replay', 'finalFlows', 'modelTurns'],
  ],
};

function indexObservations(fixture, rows) {
  const expected = observationSequence[fixture].flatMap(([afterCommands, ...names]) =>
    names.map(name => ({ fixture, afterCommands, name })));
  requireValue(Array.isArray(rows) && rows.length === expected.length, 'observation count');
  for (const [i, metadata] of expected.entries()) {
    const label = 'observation ' + i + ' (' + metadata.name + ')';
    fields(rows[i], metadata, label);
    requireValue(Object.hasOwn(rows[i], 'value'), label + ' value');
  }
  return new Map(rows.map(row => [row.name, row.value]));
}

function observeLane(record, exe) {
  const { scenario, root, verdict, commands, assertions, observations, ...extra } = record;
  requireValue(scenarios.includes(scenario) && verdict === 'pass', 'scenario and passing verdict');
  requireValue(typeof root === 'string' && path.isAbsolute(root) &&
    !/^[\\/]{2}[?.][\\/]/.test(root) && path.resolve(root) === root, 'scratch root');
  requireValue(typeof exe === 'string' && path.isAbsolute(exe), 'expected CLI executable path');
  const dir = path.join(root, scenario);
  const workspace = path.join(dir, 'workspace');
  const repo = path.join(dir, 'repo');
  const flows = path.join(dir, 'zodchi-home', 'flows');
  const archive = path.join(dir, 'verified copy');
  const canonical = process.platform === 'win32' ? path.toNamespacedPath : x => x;
  const auditRoot = canonical(workspace);
  const auditArchive = canonical(archive);
  const terms = path.join(dir, 'terms.txt');
  const args = path.join(dir, scenario === search ? 'search.json' : 'audit.json');
  const reply = path.join(dir, 'reply.json');
  const o = indexObservations(scenario, observations);
  const seen = {};
  const steps = [];
  const take = (name, verify) => {
    requireValue(o.has(name), 'missing observation ' + name);
    const value = o.get(name);
    seen[name] = verify(value);
    return value;
  };
  const exact = (name, value) => take(name, actual => { equal(actual, value, name); return actual; });
  const absentFlows = name => take(name, value => {
    requireValue(value === null || isDeepStrictEqual(value, []), name + ' unexpected run');
    return value;
  });
  const rawText = (name, value) => take(name, raw => {
    equal(bytes(raw, name), Buffer.from(value), name);
    return raw;
  });
  const count = scenario === search ? 3 : 10;
  requireValue(Array.isArray(commands) && commands.length === count, 'command count');
  steps.push(command(commands[0], 'git', root,
    ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(root, 'flow-seed', 'repo')], 0, 'seed init'));
  const base = take('fixtureBase', value => {
    requireValue(typeof value === 'string' && oid.test(value), 'seed baseline commit shape');
    return '<fixture base>';
  });
  const expectedAssertions = ['git init repo', 'the fixture has its baseline commit ' + base,
    'the fixture copy has the seed baseline commit', ...assertionNames[scenario]];
  equal(assertions, expectedAssertions.map(name => ({ name, passed: true })), 'ordered assertions');
  absentFlows('beforeStart');
  exact('modelTurns', null);
  const add = (argv, code, label) => {
    const step = command(commands[steps.length], exe, repo, ['flow', ...argv], code, label);
    steps.push(step);
    return step;
  };
  const times = take('workspaceTimes', value => {
    requireValue(Array.isArray(value) && value.every(row => Array.isArray(row)), 'workspace times');
    return value.map(row => row[0]);
  });
  const start = ['workspace-audit', '--args', args];
  const resume = run => ['workspace-audit', '--resume', run.id];
  const responds = (step, label, check) => {
    const result = jsonBytes(step.stdout, label, check);
    step.stdout = result.text;
    return result.value;
  };
  const runs = new Set();
  const newRun = (step, role) => {
    const data = JSON.parse(utf8(step.stdout, role));
    requireValue(typeof data?.runId === 'string' && runId.test(data.runId) && !runs.has(data.runId), role + ' run ID');
    runs.add(data.runId);
    return { id: data.runId, journal: path.join(flows, data.runId), role, data, eventTimes: [] };
  };
  const bindRun = (run, bind) => bind(['runId'], run.id, run.role + ':id');
  const bindJournal = (run, bind) => bind(['journal'], run.journal, run.role + ':journal');
  const bindDigest = (run, keys, bind) => bind(keys, run.digest, run.role + ':inventory digest');
  const bindQuestion = (run, bind) => bind(['question'], run.question, run.role + ':owner question');
  const checkResult = (run, data, bind, mode) => {
    bindRun(run, bind);
    bindJournal(run, bind);
    bind(['inventory'], path.join(run.journal, 'inventory.json'), run.role + ':inventory');
    bindDigest(run, ['inventorySha256'], bind);
    fields(data, { workflow: 'workspace-audit', version: '1', items: run.itemCount, approved: mode === 'survey' }, 'audit result');
    if (mode === 'survey') equal(data.outcome, 'inventoried', 'search outcome');
    if (mode === 'waiting') {
      equal(data.status, 'waiting', 'audit status');
      bindQuestion(run, bind);
    }
    if (mode === 'copied') {
      equal(data.outcome, 'partial', 'copy outcome');
      equal(data.copies?.length, 2, 'copy receipt count');
      fields(data.copies[0], { status: 'verified', path: 'first.txt', sha256: sha('original file') }, 'verified receipt');
      bind(['copies', 0, 'copy'], path.join(auditArchive, 'first.txt'), 'verified archive path');
      fields(data.copies[1], { status: 'skipped', path: 'second.txt', reason: 'The source changed since inventory.' }, 'skipped receipt');
    }
  };

  function checkpoint(name, run, input, kind, expectedEvents, mode, expectedResult) {
    take(name, observed => {
      fields(observed, { path: run.journal }, name);
      const fileNames = ['events.jsonl', ...(mode ? ['inventory.json'] : []),
        ...(expectedResult ? ['result.json'] : []), 'run.json'];
      equal(observed.files?.map(row => row.path), fileNames, name + ' journal artifacts');
      const file = key => bytes(observed.files.find(row => row.path === key).bytes, name + ' ' + key);
      const recorded = jsonBytes(file('run.json'), name + ' run.json', (value, bind) => {
        bindRun(run, bind);
        bind(['repo'], auditRoot, 'audited root');
        if (scenario === copies) bind(['archive'], auditArchive, 'archive destination');
        else equal(value.archive, null, 'search without archive');
        fields(value, { workflow: 'workspace-audit', version: '1', searchRequired: kind !== 'plain' }, 'run descriptor');
        const created = now(value.createdAt, 'createdAt');
        const eventDate = value.createdAt.slice(0, 19).replace(/\D/g, '');
        const idDate = run.id.slice(0, 15).replace('-', '');
        const idTime = Date.parse(idDate.replace(/^(\d{4})(\d\d)(\d\d)(\d\d)(\d\d)(\d\d)$/, '$1-$2-$3T$4:$5:$6Z'));
        requireValue(eventDate === idDate || (created >= idTime && created - idTime < 2000), 'run ID creation time');
        if (run.createdAt === undefined) run.createdAt = value.createdAt;
        bind(['createdAt'], run.createdAt, run.role + ':creation time');
        const sort = (_, x) => x && typeof x === 'object' && !Array.isArray(x)
          ? Object.fromEntries(Object.keys(x).sort().map(k => [k, x[k]])) : x;
        bind(['inputs', 'argsSha256'], sha(JSON.stringify(input, sort)), run.role + ':args digest');
      });
      if (run.runText === undefined) run.runText = file('run.json');
      equal(file('run.json'), run.runText, name + ' unchanged run descriptor');
      const normalized = { 'run.json': recorded.text };
      if (mode) {
        const raw = file('inventory.json');
        if (run.inventoryBytes === undefined) run.inventoryBytes = raw;
        equal(raw, run.inventoryBytes, name + ' unchanged inventory');
        const result = inventory(raw, auditRoot, kind, times);
        run.digest = sha(JSON.stringify(result.value));
        run.itemCount = result.value.items.length;
        run.question = ownerQuestion(run.digest, kind === 'plain' ? 'name' : 'pathSha256 (search is enabled)');
        normalized['inventory.json'] = result.text;
      }
      const eventText = utf8(file('events.jsonl'), name + ' events.jsonl');
      const lines = eventText.split('\n');
      equal(lines.pop(), '', name + ' event line terminator');
      equal(lines.length, expectedEvents.length, name + ' event count');
      normalized['events.jsonl'] = lines.map((line, i) => jsonText(line, name + ' event ' + (i + 1), (row, bind) => {
        const [kind, step, ownerAnswer] = expectedEvents[i];
        fields(row, { kind, step, seq: i + 1 }, 'journal event');
        const time = now(row.at, 'journal event');
        requireValue(time >= Date.parse(run.eventTimes[i - 1] ?? run.createdAt), 'journal event time order');
        if (run.eventTimes[i] === undefined) run.eventTimes[i] = row.at;
        bind(['at'], run.eventTimes[i], run.role + ':event time ' + i);
        if (kind === 'waiting') bindQuestion(run, bind);
        if (ownerAnswer !== undefined) {
          if (i === 1) equal(row.ownerAnswer, ownerAnswer, 'stale reply recorded verbatim');
          else bind(['ownerAnswer'], ownerAnswer, 'approved reply with pinned digest');
        }
        if (kind === 'intent') {
          equal(row.attempt, 1, 'archive attempt');
          bindDigest(run, ['inventorySha256'], bind);
        }
      }).text).join('\n') + (lines.length ? '\n' : '');
      if (expectedResult) {
        normalized['result.json'] = jsonBytes(file('result.json'), name + ' saved result', (data, bind) => {
          equal(data, expectedResult, name + ' saved result matches command');
          checkResult(run, data, bind, mode);
        }).text;
      }
      if (scenario === search) for (const row of observed.files) {
        const text = utf8(bytes(row.bytes, row.path), row.path);
        requireValue(!text.toLowerCase().includes(privateTerm.toLowerCase()) && !text.includes(sigma), name + ' journal redaction');
      }
      return { ...observed, path: '<' + run.role + ' journal>', files: observed.files.map(row => ({
        ...row, bytes: normalized[row.path],
      })) };
    });
  }

  const writeInput = (name, input) => {
    const bound = [[['root'], workspace]];
    if (input.archive) bound.push([['archive'], input.archive]);
    if (input.search) bound.push([['search', 'terms'], terms]);
    take(name, row => validateInput(row, name, args, input, bound));
  };

  if (scenario === search) {
    const input = { root: workspace, search: { terms, exclude: ['excluded', '**/cache'], maxFileMb: 1 } };
    writeInput('searchInput', input);
    rawText('terms', 'unused\n' + privateTerm + '\n' + sigma + '\n');
    take('outsideLink', target => {
      const outside = path.join(dir, 'outside.txt');
      requireValue(target === outside || target === canonical(outside), 'outside link target');
      return '<outside target>';
    });
    const survey = add(start, 0, 'search start');
    const run = newRun(survey, 'search');
    requireValue(!survey.stdout.toString('utf8').toLowerCase().includes(privateTerm.toLowerCase()) &&
      !survey.stdout.toString('utf8').includes(sigma), 'search stdout redaction');
    checkpoint('surveyed', run, input, 'search', [['finished', 'result']], 'survey', run.data);
    rawText('matchingBytes', matchText);
    responds(survey, 'search stdout', (data, bind) => checkResult(run, data, bind, 'survey'));
    checkpoint('beforeResume', run, input, 'search', []);
    const interrupted = add(resume(run), 1, 'interrupted search resume');
    equal(interrupted.stdout, Buffer.alloc(0), 'interrupted search stdout');
    equal(utf8(interrupted.stderr, 'interrupted search stderr'), restart + '\n', 'interrupted search restart diagnostic');
    checkpoint('interrupted', run, input, 'search', []);
    requireValue(isDeepStrictEqual(seen.beforeResume, seen.interrupted), 'interrupted search artifacts changed');
    take('finalFlows', value => {
      equal(value, [run.id], 'search runs');
      return ['search'];
    });
  } else {
    take('nestedGitInit', row => command(row, 'git', root, ['-C', path.join(workspace, 'source repo'), 'init', '--quiet'], 0, 'nested Git init'));
    rawText('terms', '\uFEFF\n  ' + archiveTerm + '  \n');
    const refusedInput = { root: workspace, archive: path.join(dir, 'copy-for-' + archiveTerm.toLowerCase()), search: { terms } };
    writeInput('refusedInput', refusedInput);
    const refused = add(start, 2, 'private destination');
    requireValue(!(refused.stdout.toString('utf8') + refused.stderr.toString('utf8')).toLowerCase()
      .includes(archiveTerm.toLowerCase()), 'archive refusal redaction');
    responds(refused, 'refusal stdout', data => fields(data, { workflow: 'workspace-audit', approved: false, refused: refusal }, 'refusal'));
    absentFlows('refusedFlows');
    exact('refusedArchive', null);
    const waiting = [['waiting', ownerStep]];
    const cleanInput = { root: workspace, archive, search: { terms } };
    writeInput('cleanInput', cleanInput);
    const cleanStep = add(start, 2, 'clean destination');
    const clean = newRun(cleanStep, 'clean');
    checkpoint('clean', clean, cleanInput, 'clean', waiting, 'waiting');
    responds(cleanStep, 'clean stdout', (data, bind) => checkResult(clean, data, bind, 'waiting'));
    exact('cleanArchive', null);
    const openInput = { root: workspace, archive };
    writeInput('openedInput', openInput);
    const openStep = add(start, 2, 'open inventory');
    const run = newRun(openStep, 'opened');
    const status = add(['status', run.id], 0, 'owner gate');
    checkpoint('opened', run, openInput, 'plain', waiting, 'waiting');
    responds(openStep, 'opened stdout', (data, bind) => checkResult(run, data, bind, 'waiting'));
    responds(status, 'status stdout', (data, bind) => {
      bindRun(run, bind);
      bindJournal(run, bind);
      bindQuestion(run, bind);
      bind(['repo'], auditRoot, 'audited root');
      bind(['answerForm', 'command'], 'zodchi flow reply ' + run.id + ' --file <answer.txt>', 'status reply command');
      fields(data, { status: 'waiting', step: ownerStep, event: 'waiting', workflow: 'workspace-audit', version: '1' }, 'status');
      equal(data.answerForm.kind, 'free-text', 'status reply form');
    });
    exact('openedArchive', null);
    const stale = { inventorySha256: 'a different inventory', copy: ['first.txt'] };
    const approved = { inventorySha256: run.digest, copy: ['first.txt', 'second.txt'] };
    const replyTo = (name, input, bound) => {
      take(name, row => validateInput(row, name, reply, input, bound));
      responds(add(['reply', run.id, '--file', reply], 0, name), name + ' stdout', (data, bind) => {
        bindRun(run, bind);
        bind(['resumeCommand'], 'zodchi flow workspace-audit --resume ' + run.id + ' --detach', 'reply resume command');
        fields(data, { status: 'ready', step: ownerStep, answeredQuestions: [1], ready: true }, name + ' receipt');
      });
    };
    replyTo('staleReply', stale, []);
    const staleResume = add(resume(run), 2, 'stale resume');
    const staleEvents = [...waiting, ['rerun', ownerStep, JSON.stringify(stale)], ...waiting];
    checkpoint('stale', run, openInput, 'plain', staleEvents, 'waiting');
    responds(staleResume, 'stale resume stdout', (data, bind) => checkResult(run, data, bind, 'waiting'));
    exact('staleArchive', null);
    replyTo('approvedReply', approved, [[['inventorySha256'], run.digest]]);
    const done = add(resume(run), 2, 'approved resume');
    const result = responds(done, 'approved stdout', (data, bind) => checkResult(run, data, bind, 'copied'));
    const finished = [...staleEvents, ['rerun', ownerStep, JSON.stringify(approved)], ['intent', 'archive'], ['finished', 'result']];
    const archiveAt = name => take(name, rows => {
      equal(rows?.map(row => row.path), ['.zodchi-audit.json', 'first.txt'], name + ' contents');
      equal(bytes(rows[1].bytes, name), Buffer.from('original file'), name + ' copied bytes');
      const marker = jsonBytes(bytes(rows[0].bytes, name), name + ' marker', (data, bind) => {
        bindRun(run, bind);
        bindDigest(run, ['inventorySha256'], bind);
      });
      return [{ ...rows[0], bytes: marker.text }, rows[1]];
    });
    archiveAt('copiedArchive');
    checkpoint('copied', run, openInput, 'plain', finished, 'copied', result);
    exact('retained', [
      ['first.txt', [...Buffer.from('original file')]],
      ['second.txt', [...Buffer.from('new source bytes')]],
      ['source repo/worktree-dir/working.txt', [...Buffer.from('nested working file')]],
    ]);
    responds(add(resume(run), 2, 'receipt replay'), 'replay stdout', (data, bind) => {
      equal(data, result, 'original replay result');
      checkResult(run, data, bind, 'copied');
    });
    archiveAt('replayArchive');
    checkpoint('replay', run, openInput, 'plain', finished, 'copied', result);
    equal(seen.replayArchive, seen.copiedArchive, 'archive unchanged on replay');
    equal(seen.replay, seen.copied, 'journal unchanged on replay');
    take('finalFlows', value => {
      equal(value, [clean.id, run.id].sort(), 'copy runs');
      return ['clean', 'opened'];
    });
  }
  const checked = observations.map(row => {
    requireValue(Object.hasOwn(seen, row.name), 'unchecked observation ' + row.name);
    return { ...row, value: seen[row.name] };
  });
  return { scenario, extra, steps, observations: checked };
}

export function compare(left, right, nodeExe, rustExe) {
  requireValue(left && right && left.scenario === right.scenario, 'pair identity');
  const a = observeLane(left, nodeExe);
  const b = observeLane(right, rustExe);
  requireValue(path.relative(left.root, right.root) !== '', 'independent scratch roots');
  equal(a.extra, b.extra, 'record fields');
  a.steps.forEach((step, i) => equal(step, b.steps[i], 'ordered command ' + i + ' bytes and fields'));
  a.observations.forEach((row, i) => equal(row, b.observations[i], 'paired observation ' + row.name));
}
