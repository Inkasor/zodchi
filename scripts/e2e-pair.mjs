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

// The root is bound as a whole, so its form must be the one Node's fs.realpathSync gives: a verbatim or device
// path (behind a \\?\ or \\.\ prefix) is a different stimulus to the product, not a value that differs between runs.
const plainRoot = root => !/^[\\/]{2}[?.][\\/]/.test(root);

export function compare(a, b, nodeExe, rustExe) {
  if (a.scenario !== id || b.scenario !== id) return compareJobs(a, b, nodeExe, rustExe);
  const fail = message => { throw new Error(message); };
  const equal = (x, y, field) => { if (!isDeepStrictEqual(x, y)) fail(field); };
  for (const [r, executable] of [[a, nodeExe], [b, rustExe]]) {
    if (r.scenario !== id || r.verdict !== 'pass' || !path.isAbsolute(r.root)) fail('scenario or verdict');
    if (!plainRoot(r.root)) fail('root form');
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

// A bound value in compared text. A raw NUL cannot occur in valid JSON output, so no output can forge it.
const bound = kind => `"\u0000bound:${kind}\u0000"`;

// Rewrites scalar tokens of a JSON text in place, keeping every other byte (whitespace and line endings
// included). `visit(path, token)` returns the replacement or undefined. Returns null for text that is not JSON.
function rewriteJson(text, visit) {
  try { JSON.parse(text); } catch { return null; }
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
  let i = 0; const replacements = [];
  const parse = path => {
    const t = tokens[i++];
    if (t[0] === '{') {
      while (tokens[i][0] !== '}') { const key = JSON.parse(tokens[i++][0]); i++; parse([...path, key]); if (tokens[i][0] === ',') i++; }
      i++; return;
    }
    if (t[0] === '[') { let n = 0; while (tokens[i][0] !== ']') { parse([...path, n++]); if (tokens[i][0] === ',') i++; } i++; return; }
    const replacement = visit(path, t[0]);
    if (replacement !== undefined) replacements.push([t.index, t[0].length, replacement]);
  };
  parse([]);
  for (const [at, length, replacement] of replacements.reverse()) text = text.slice(0, at) + replacement + text.slice(at + length);
  return text;
}

// The generated fields of a job record and the raw token each must be before it is bound. A null token stays
// raw (null against a value is a difference), and so does a zero pid (a job whose worker is not up yet). A
// token of the wrong type or form fails the comparison instead of being bound: a number and a string never
// become the same placeholder. Everything else in a record, result.durationMs of the fake included, is
// compared as it is.
const isoToken = t => /^"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z"$/.test(t) && Number.isFinite(Date.parse(JSON.parse(t)));
const pidToken = t => /^[1-9]\d*$/.test(t) && Number.isSafeInteger(Number(t));
const secondsToken = t => /^(0|[1-9]\d*)$/.test(t) && Number.isSafeInteger(Number(t));
const jobFields = {
  createdAt: isoToken, startedAt: isoToken, finishedAt: isoToken, turnRequestedAt: isoToken, turnStartedAt: isoToken, codexSpawnAt: isoToken,
  workerPid: pidToken, codexPid: pidToken, providerPid: pidToken,
  // The process start time of the Codex child, a decimal string the gateway uses to recognise a reused pid.
  codexStart: t => /^"[0-9]+"$/.test(t),
  // The digest covers the request, whose prompt path contains the run root; its equality pattern is checked apart.
  requestSha256: t => /^"[0-9a-f]{64}"$/.test(t),
};
function bindToken(field, token, validate) {
  if (token === 'null' || (field.endsWith('Pid') && token === '0')) return undefined;
  if (!validate(token)) throw new Error(`invalid ${field}`);
  return bound(field);
}

// Bind only values which necessarily differ between separate invocations, each at its declared location.
// `fields` names the locations for this command (see outputFields). Non-JSON output keeps all its bytes,
// except the elapsed column of status text lines.
function bindBytes(bytes, root, fields = []) {
  let text = Buffer.from(bytes).toString('latin1');
  for (const value of [root, JSON.stringify(root).slice(1, -1)]) {
    text = text.split(Buffer.from(value).toString('latin1')).join('<root>');
  }
  if (fields.length) {
    const rewritten = rewriteJson(text, (path, token) => {
      const parent = path.slice(0, -1), field = path.at(-1);
      // job.<field>: one job record (run, submit, job, wait --key).
      if (fields.includes('job') && parent.length === 1 && parent[0] === 'job' && jobFields[field]) return bindToken(field, token, jobFields[field]);
      // jobs[n].<field>: the records of submit --list.
      if (fields.includes('jobs') && parent.length === 2 && parent[0] === 'jobs' && Number.isInteger(parent[1]) && jobFields[field]) return bindToken(field, token, jobFields[field]);
      // jobs[n].elapsedSeconds: the report of a batched wait (wait --list or wait --keys).
      if (fields.includes('batchElapsed') && parent.length === 2 && parent[0] === 'jobs' && Number.isInteger(parent[1]) && field === 'elapsedSeconds') return bindToken(field, token, secondsToken);
      // [n].elapsedSeconds: the rows of status --json.
      if (fields.includes('statusElapsed') && parent.length === 1 && Number.isInteger(parent[0]) && field === 'elapsedSeconds') return bindToken(field, token, secondsToken);
      return undefined;
    });
    if (rewritten !== null) text = rewritten;
  }
  if (fields.includes('statusText')) {
    // One "<key> <status> <seconds>s" line per job of status: only the seconds are bound.
    text = text.replace(/^(\S+ [a-z]+ )(0|[1-9]\d*)(s\r?)$/gm, '$1\u0000seconds\u0000$3');
  }
  return text;
}

// The binding locations of a command's stdout, chosen by the command's form, the same for every scenario.
function outputFields(c) {
  const [verb] = c.argv;
  const batchedWait = verb === 'wait' && (c.argv.includes('--list') || c.argv.includes('--keys'));
  if (verb === 'submit' && c.argv.includes('--list')) return ['jobs'];
  if (batchedWait) return ['batchElapsed'];
  if (['run', 'submit', 'job', 'wait'].includes(verb)) return ['job'];
  if (verb === 'status') return c.argv.includes('--json') ? ['statusElapsed'] : ['statusText'];
  return [];
}

function validateJobs(r) {
  const seen = new Map();
  for (const c of r.commands.slice(1)) {
    const fields = outputFields(c);
    if (!fields.includes('job') && !fields.includes('jobs')) continue;
    let value;
    try { value = JSON.parse(Buffer.from(c.stdoutBytes).toString('utf8')); } catch { continue; }
    const visit = obj => {
      if (!obj || typeof obj !== 'object' || typeof obj.key !== 'string') return;
      for (const field of Object.keys(jobFields)) {
        const v = obj[field];
        if (v == null || (field.endsWith('Pid') && v === 0)) continue;
        // A generated value is fixed once seen: the same key never reports two creation times or workers.
        const k = `${obj.key}:${field}`;
        if (seen.has(k) && seen.get(k) !== v) throw new Error(`changed ${k}`);
        seen.set(k, v);
      }
    };
    if (fields.includes('job')) visit(value?.job);
    if (fields.includes('jobs') && Array.isArray(value?.jobs)) value.jobs.forEach(visit);
  }
  return seen;
}

// A queue probe repeats `job --key <key>` until the worker is up; how many probes that takes is timing. Only the
// terminal probe (worker up) is compared across sides. Every earlier probe must equal it byte for byte, framing
// included, except job.workerPid, which is null or 0 before the worker is up.
function collapseProbes(r) {
  if (r.scenario !== 'cli-parallel-jobs') return r.commands;
  const commands = [];
  for (let i = 0; i < r.commands.length; i++) {
    const c = r.commands[i];
    const key = c.argv[2];
    if (c.argv.length !== 3 || c.argv[0] !== 'job' || c.argv[1] !== '--key' || !['reader-4', 'writer-2'].includes(key)) { commands.push(c); continue; }
    const probes = [c];
    while (i + 1 < r.commands.length && isDeepStrictEqual(r.commands[i + 1].argv, c.argv)) probes.push(r.commands[++i]);
    for (const probe of probes) {
      let job;
      try { job = JSON.parse(Buffer.from(probe.stdoutBytes).toString('utf8')).job; } catch { throw new Error('invalid queue probe'); }
      if (probe.code !== 3 || job?.key !== key || job.status !== 'queued') throw new Error('invalid queue probe');
    }
    const last = probes.at(-1);
    const withoutPid = (probe, allowed, message) => {
      const text = rewriteJson(Buffer.from(probe.stdoutBytes).toString('latin1'), (path, token) => {
        if (!(path.length === 2 && path[0] === 'job' && path[1] === 'workerPid')) return undefined;
        if (!allowed(token)) throw new Error(message);
        return bound('workerPid');
      });
      if (text === null || !text.includes(bound('workerPid'))) throw new Error(message);
      return text;
    };
    const terminal = withoutPid(last, pidToken, 'invalid terminal queue probe');
    for (const probe of probes.slice(0, -1)) {
      const earlier = withoutPid(probe, t => t === 'null' || t === '0', 'invalid earlier queue probe');
      if (earlier !== terminal || !isDeepStrictEqual(probe.stderrBytes, last.stderrBytes) || probe.timedOut !== last.timedOut || probe.program !== last.program || probe.cwd !== last.cwd) throw new Error('changed earlier queue probe');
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
    if (!plainRoot(r.root)) fail('root form');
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
        const fields = field === 'stdoutBytes' ? outputFields(x) : [];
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
