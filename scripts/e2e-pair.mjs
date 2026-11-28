#!/usr/bin/env node
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';

const project = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const id = 'gateway-wait-keys-first-missing';
const scenarios = [id, 'cli-status', 'cli-submit-pipe', 'gateway-batch-submit', 'gateway-wait-many', 'cli-parallel-jobs'];
const suffix = process.platform === 'win32' ? '.exe' : '';
const target = path.resolve(process.env.CARGO_TARGET_DIR || path.join(project, 'rust', 'target'));

export function compare(a, b, nodeExe, rustExe) {
  if (a.scenario !== id || b.scenario !== id) return compareJobs(a, b, nodeExe, rustExe);
  const fail = message => { throw new Error(message); };
  const equal = (x, y, field) => { if (!isDeepStrictEqual(x, y)) fail(field); };
  for (const [r, executable] of [[a, nodeExe], [b, rustExe]]) {
    if (r.scenario !== id || r.verdict !== 'pass' || !path.isAbsolute(r.root)) fail('scenario or verdict');
    if (r.commands.length !== 25 || r.assertions.length !== 49) fail('step count');
    if (r.assertions.some(x => x.passed !== true)) fail('assertion failed');
    const repo = path.join(r.root, id, 'repo');
    const list = path.join(repo, 'wait-keys-order.json');
    const git = r.commands[0];
    for (const [i, command] of r.commands.entries()) {
      for (const field of ['stdoutBytes', 'stderrBytes', ...(i ? ['inputBytes'] : [])]) {
        if (!Array.isArray(command[field]) || command[field].some(byte => !Number.isInteger(byte) || byte < 0 || byte > 255)) fail(`step ${i} ${field}`);
      }
    }
    equal(git.program, 'git', 'git executable');
    equal(git.cwd, r.root, 'git cwd');
    equal(git.argv, ['-c', 'init.defaultBranch=main', 'init', '-q', repo], 'git argv');
    for (let i = 1; i < 25; i++) {
      const c = r.commands[i]; const any = i % 2 === 1;
      const mode = any ? '--any' : '--all';
      const keys = any ? 'present,missing1,missing2,missing3' : 'missing3,present,missing2,missing1';
      const missing = any ? 'missing1' : 'missing3';
      equal(c.program, executable, `step ${i} executable`);
      equal(c.cwd, repo, `step ${i} cwd`);
      equal(c.argv, ['wait', mode, '--list', list, '--keys', keys], `step ${i} argv`);
      equal(c.code, 1, `step ${i} exit`);
      equal(c.inputBytes, [...Buffer.from('{"jobs":[{"key":"present"}]}')], `step ${i} input bytes`);
      if (!Buffer.from(c.stderrBytes).includes(Buffer.from(`${list}: no entry for '${missing}'`))) fail(`step ${i} diagnostic`);
    }
  }
  equal(a.assertions, b.assertions, 'assertions');
  for (let i = 0; i < 25; i++) {
    const x = a.commands[i], y = b.commands[i];
    equal(x.timedOut, false, `step ${i} Node timeout`);
    equal(y.timedOut, false, `step ${i} Rust timeout`);
    equal(x.code, y.code, `step ${i} exit`);
    equal(x.stdoutBytes, y.stdoutBytes, `step ${i} stdout`);
    if (i === 0) equal(x.stderrBytes, y.stderrBytes, 'git stderr');
    else {
      const missing = i % 2 ? 'missing1' : 'missing3';
      const bind = (r, c) => {
        const bytes = Buffer.from(c.stderrBytes);
        const needle = Buffer.from(`${path.join(r.root, id, 'repo', 'wait-keys-order.json')}: no entry for '${missing}'`);
        const at = bytes.indexOf(needle);
        if (at < 0) fail(`step ${i} diagnostic`);
        return [...Buffer.concat([bytes.subarray(0, at), Buffer.from(`<list>: no entry for '${missing}'`), bytes.subarray(at + needle.length)])];
      };
      equal(bind(a, x), bind(b, y), `step ${i} stderr`);
    }
  }
}

// Bind only values which necessarily differ between separate invocations. Keep
// all other bytes intact, including invalid UTF-8 and JSON whitespace.
function bindBytes(bytes, root, fields = []) {
  let text = Buffer.from(bytes).toString('latin1');
  for (const value of [root, JSON.stringify(root).slice(1, -1)]) {
    text = text.split(Buffer.from(value).toString('latin1')).join('<root>');
  }
  // Tokenize JSON while retaining the original bytes and whitespace. Only scalar
  // values at declared response paths are replaced.
  if (fields.length) {
    try {
      JSON.parse(text);
      const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
      let i = 0; const replacements = [];
      const parse = path => {
        const t = tokens[i++];
        if (t[0] === '{') {
          while (tokens[i][0] !== '}') { const key = JSON.parse(tokens[i++][0]); i++; parse([...path, key]); if (tokens[i][0] === ',') i++; }
          i++; return;
        }
        if (t[0] === '[') { let n = 0; while (tokens[i][0] !== ']') { parse([...path, n++]); if (tokens[i][0] === ',') i++; } i++; return; }
        const parent = path.slice(0, -1), field = path.at(-1);
        const job = (fields.includes('job') && isDeepStrictEqual(parent, ['job'])) || (fields.includes('jobs') && parent.length === 2 && parent[0] === 'jobs' && Number.isInteger(parent[1]));
        const elapsed = fields.includes('elapsed') && ((parent.length === 1 && Number.isInteger(parent[0])) || (parent.length === 2 && parent[0] === 'jobs' && Number.isInteger(parent[1])));
        if ((job && /^(createdAt|startedAt|finishedAt|turnRequestedAt|turnStartedAt|codexSpawnAt|workerPid|codexPid|providerPid|durationMs|requestSha256)$/.test(field) && t[0] !== 'null' && t[0] !== '0') || (elapsed && field === 'elapsedSeconds')) replacements.push([t.index, t[0].length, '"<volatile>"']);
      };
      parse([]);
      for (const [at, length, replacement] of replacements.reverse()) text = text.slice(0, at) + replacement + text.slice(at + length);
    } catch { /* Non-JSON output is compared byte for byte. */ }
  }
  if (fields.includes('statusText')) {
    text = text.replace(/(\b(?:live|done) (?:running|succeeded) )\d+(s\r?\n)/g, '$1<number>$2');
  }
  return text;
}

// Only stdout of commands which return job records or elapsed reports may vary.
function outputFields(scenario, c) {
  const verb = c.argv[0];
  const fields = [];
  const jobCommands = {
    'cli-status': ['run', 'submit', 'job', 'wait'],
    'cli-submit-pipe': ['submit', 'wait'],
    'gateway-batch-submit': ['submit', 'wait'],
    'gateway-wait-many': ['submit', 'wait'],
    'cli-parallel-jobs': ['submit', 'job', 'wait'],
  };
  if (jobCommands[scenario]?.includes(verb)) {
    if (verb === 'submit' && c.argv.includes('--list')) fields.push('jobs');
    else if (!(verb === 'wait' && c.argv.includes('--list'))) fields.push('job');
  }
  if (scenario === 'cli-status' && verb === 'status') fields.push('elapsed', 'statusText');
  if (scenario === 'gateway-wait-many' && verb === 'wait' && (c.argv.includes('--list') || c.argv.includes('--keys'))) fields.push('elapsed');
  return fields;
}

function validateJobs(r) {
  const seen = new Map();
  for (const c of r.commands.slice(1)) {
    const fields = outputFields(r.scenario, c);
    if (!fields.includes('job') && !fields.includes('jobs')) continue;
    let value;
    try { value = JSON.parse(Buffer.from(c.stdoutBytes).toString('utf8')); } catch { continue; }
    const visit = obj => {
      if (!obj || typeof obj !== 'object') return;
      if (typeof obj.key === 'string') {
        for (const field of ['requestSha256', 'createdAt', 'startedAt', 'finishedAt', 'turnRequestedAt', 'turnStartedAt', 'codexSpawnAt', 'workerPid', 'codexPid', 'providerPid']) {
          const v = obj[field];
          if (v == null || (field.endsWith('Pid') && v === 0 && c.argv[0] === 'job')) continue;
          if (field.endsWith('Pid') && (!Number.isSafeInteger(v) || v <= 0)) throw new Error(`invalid ${field}`);
          if (field.endsWith('At') && (typeof v !== 'string' || !/^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}\.[0-9]{3}Z$/.test(v) || !Number.isFinite(Date.parse(v)))) throw new Error(`invalid ${field}`);
          if (field === 'requestSha256' && (typeof v !== 'string' || !/^[a-f0-9]{64}$/.test(v))) throw new Error('invalid requestSha256');
          const k = `${obj.key}:${field}`;
          if (seen.has(k) && seen.get(k) !== v) throw new Error(`changed ${k}`);
          seen.set(k, v);
        }
      }
    };
    if (fields.includes('job')) visit(value?.job);
    if (fields.includes('jobs') && Array.isArray(value?.jobs)) value.jobs.forEach(visit);
  }
  return seen;
}

function collapseProbes(r) {
  if (r.scenario !== 'cli-parallel-jobs') return r.commands;
  const commands = [];
  for (let i = 0; i < r.commands.length; i++) {
    const c = r.commands[i];
    const key = c.argv[2];
    if (c.argv.length !== 3 || c.argv[0] !== 'job' || c.argv[1] !== '--key' || !['reader-4', 'writer-2'].includes(key)) { commands.push(c); continue; }
    let last = c;
    const validateProbe = probe => {
      let job;
      try { job = JSON.parse(Buffer.from(probe.stdoutBytes).toString('utf8')).job; } catch { throw new Error('invalid queue probe'); }
      if (probe.code !== 3 || job?.key !== key || job.status !== 'queued' || !(job.workerPid == null || (Number.isSafeInteger(job.workerPid) && job.workerPid >= 0))) throw new Error('invalid queue probe');
    };
    validateProbe(last);
    const earlier = [];
    while (i + 1 < r.commands.length && isDeepStrictEqual(r.commands[i + 1].argv, c.argv)) { earlier.push(last); last = r.commands[++i]; validateProbe(last); }
    let job;
    try { job = JSON.parse(Buffer.from(last.stdoutBytes).toString('utf8')).job; } catch { throw new Error('invalid queue probe'); }
    if (last.code !== 3 || job?.key !== key || job.status !== 'queued' || !Number.isSafeInteger(job.workerPid) || job.workerPid <= 0) throw new Error('invalid terminal queue probe');
    for (const probe of earlier) {
      const prior = JSON.parse(Buffer.from(probe.stdoutBytes).toString('utf8'));
      if (!(prior.job.workerPid == null || prior.job.workerPid === 0)) throw new Error('invalid earlier queue probe');
      const terminal = JSON.parse(Buffer.from(last.stdoutBytes).toString('utf8'));
      delete prior.job.workerPid; delete terminal.job.workerPid;
      if (!isDeepStrictEqual(prior, terminal) || !isDeepStrictEqual(probe.stderrBytes, last.stderrBytes)) throw new Error('changed earlier queue probe');
    }
    commands.push(last);
  }
  return commands;
}

function compareJobs(a, b, nodeExe, rustExe) {
  const fail = message => { throw new Error(message); };
  const equal = (x, y, field) => { if (!isDeepStrictEqual(x, y)) fail(field); };
  if (!scenarios.slice(1).includes(a.scenario) || a.scenario !== b.scenario) fail('scenario');
  const observations = [];
  for (const [r, exe] of [[a, nodeExe], [b, rustExe]]) {
    if (r.verdict !== 'pass' || !path.isAbsolute(r.root) || !r.commands.length || !r.assertions.length) fail('record');
    if (r.assertions.some(x => x.passed !== true)) fail('assertion failed');
    const repo = path.join(r.root, r.scenario, 'repo');
    equal(r.commands[0].program, 'git', 'git executable');
    equal(r.commands[0].cwd, r.root, 'git cwd');
    equal(r.commands[0].argv, ['-c', 'init.defaultBranch=main', 'init', '-q', repo], 'git argv');
    r.commands.forEach((c, i) => {
      if (i) {
        equal(c.program, exe, `step ${i} executable`);
        equal(c.cwd, repo, `step ${i} cwd`);
      }
      equal(c.timedOut, false, `step ${i} timeout`);
      for (const field of ['stdoutBytes', 'stderrBytes', ...(c.inputBytes === undefined ? [] : ['inputBytes'])]) {
        if (!Array.isArray(c[field]) || c[field].some(n => !Number.isInteger(n) || n < 0 || n > 255)) fail(`step ${i} ${field}`);
      }
    });
    observations.push(validateJobs(r));
  }
  const digestKeys = [...observations[0].keys()].filter(k => k.endsWith(':requestSha256') && observations[1].has(k));
  for (const x of digestKeys) for (const y of digestKeys) {
    if ((observations[0].get(x) === observations[0].get(y)) !== (observations[1].get(x) === observations[1].get(y))) fail('requestSha256 equality');
  }
  const ac = collapseProbes(a), bc = collapseProbes(b);
  equal(ac.length, bc.length, 'step count');
  const bind = (s, root) => s.split(root).join('<root>');
  equal(a.assertions.map(x => ({...x, name: bind(x.name, a.root)})), b.assertions.map(x => ({...x, name: bind(x.name, b.root)})), 'assertions');
  for (let i = 0; i < ac.length; i++) {
    const x = ac[i], y = bc[i];
    equal(x.argv.map(s => bind(s, a.root)), y.argv.map(s => bind(s, b.root)), `step ${i} argv`);
    equal(x.code, y.code, `step ${i} exit`);
    for (const field of ['stdoutBytes', 'stderrBytes', 'inputBytes']) {
      if (x[field] === undefined || y[field] === undefined) equal(x[field], y[field], `step ${i} ${field}`);
      else {
        const fields = field === 'stdoutBytes' ? outputFields(a.scenario, x) : [];
        let left = bindBytes(x[field], a.root, fields), right = bindBytes(y[field], b.root, fields);
        if (a.scenario === 'gateway-batch-submit' && x.argv[0] === 'submit' && x.argv.includes('--quiet') && x.argv.includes('--list') && field === 'stdoutBytes') {
          const normalize = s => {
            if (!/^plain (queued|running|succeeded)\r?\nattached (queued|running|succeeded)\r?\nstructured (queued|running|succeeded)\r?\n$/.test(s)) throw new Error('invalid quiet submission');
            return s.replace(/ (queued|running|succeeded)(\r?\n)/g, ' <state>$2');
          };
          left = normalize(left); right = normalize(right);
        }
        equal(left, right, `step ${i} ${field}`);
      }
    }
  }
}

export function buildHarness() {
  const build = spawnSync('cargo', ['build', '--offline', '--locked', '-p', 'zodchi-e2e', '--message-format=json'], { cwd: path.join(project, 'rust'), encoding: 'utf8' });
  if (build.status !== 0) throw new Error(`Rust harness build failed: ${build.error?.message || build.stderr || build.status}`);
  const artifacts = build.stdout.trim().split('\n').map(line => JSON.parse(line));
  const harness = artifacts.find(x => x.reason === 'compiler-artifact' && x.target?.name === 'zodchi-e2e' && x.executable)?.executable;
  if (!harness) throw new Error('Cargo did not report the harness executable');
  return harness;
}

function main() {
  const args = process.argv.slice(2);
  const mutationIndex = args.indexOf('--mutate');
  const mutation = mutationIndex < 0 ? null : args.splice(mutationIndex, 2)[1];
  if (args.length !== 1 || !scenarios.includes(args[0])) throw new Error(`expected one of: ${scenarios.join(', ')}`);
  const id = args[0];
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-pair-'));
  const nodeRoot = path.join(temp, 'node'); const rustRoot = path.join(temp, 'rust');
  const nodeOut = path.join(temp, 'node-out'); const rustOut = path.join(temp, 'rust-out');
  for (const dir of [nodeRoot, rustRoot, nodeOut, rustOut]) fs.mkdirSync(dir);
  const bin = path.join(target, 'flow-check');
  const record = path.join(temp, 'node.json');
  const harness = buildHarness();
  const node = spawnSync(process.execPath, [path.join(project, 'scripts/e2e.mjs'), '--no-build', '--bin-dir', bin, '--out', nodeOut, '--record', record, '--scratch-root', nodeRoot, id], { cwd: nodeRoot, stdio: 'inherit' });
  if (node.status !== 0) throw new Error(`Node scenario failed: ${node.status}; ${temp}`);
  const rustArgs = ['--bin-dir', bin, '--out', rustOut, '--scratch-root', rustRoot];
  if (mutation) rustArgs.push('--mutate', mutation);
  rustArgs.push(id);
  const rust = spawnSync(harness, rustArgs, { cwd: rustRoot, stdio: 'inherit' });
  if (rust.status !== 0) throw new Error(`Rust scenario failed: ${rust.error?.message || rust.status}; ${temp}`);
  const nodeExe = process.platform === 'win32' ? path.join(nodeRoot, 'bin', `zodchi${suffix}`) : path.join(bin, `zodchi${suffix}`);
  const rustExe = path.join(bin, `zodchi${suffix}`);
  if (!fs.readFileSync(nodeExe).equals(fs.readFileSync(rustExe))) throw new Error('scratch executable bytes');
  compare(JSON.parse(fs.readFileSync(record)), JSON.parse(fs.readFileSync(path.join(rustOut, `${id}.json`))), nodeExe, rustExe);
  console.log(`parity: ${id}`);
}
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { main(); } catch (e) { console.error(e.message); process.exitCode = 1; }
}
