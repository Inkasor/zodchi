import { spawn, spawnSync } from 'node:child_process';
import * as crypto from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import process from 'node:process';

function decide(measured, frames, row, baseline) {
  const checks = ['edit_build_ms', 'hot_check_ms', 'release_exe_bytes', 'target_bytes'];
  const valid = x => typeof x === 'number' && Number.isFinite(x) && x >= 0;
  if (!frames || !row || !valid(measured.exe_bytes) || !valid(measured.release_build_ms) ||
      checks.some(k => !valid(measured[k]) || !valid(frames[k])))
    return { verdict: 'failed', breaches: [], next_action: 'fix' };
  if (row.baseline !== true && (!baseline || ['hot_check_ms', 'exe_bytes', 'release_exe_bytes', 'target_bytes'].some(k => !valid(baseline[k]))))
    return { verdict: 'failed', breaches: [], next_action: 'fix' };
  const breaches = [];
  const warnings = [];
  const compare = (frame, limit, actual, findings = breaches) => {
    if (actual > limit) findings.push({ frame, limit, actual, excess: actual - limit });
  };
  for (const k of checks) compare(k, frames[k], measured[k]);
  if (row.baseline !== true) {
    compare('hot_check_step', Math.floor(baseline.hot_check_ms * 110 / 100), measured.hot_check_ms, warnings);
    compare('exe_step', Math.floor(baseline.exe_bytes * 110 / 100), measured.exe_bytes);
    compare('release_exe_step', Math.floor(baseline.release_exe_bytes * 110 / 100), measured.release_exe_bytes);
    compare('target_growth_bytes', Math.floor((frames.target_bytes - baseline.target_bytes) / 20), measured.target_bytes - baseline.target_bytes);
  }
  if (!breaches.length) return { verdict: 'green', breaches, warnings, next_action: 'land' };
  const reason = breaches.map(b => b.frame + ' ' + b.actual + ' > ' + b.limit).join(', ');
  return { verdict: 'refused', failed_step: 'frames', reason, breaches, warnings, next_action: 'replan' };
}

if (process.argv.length === 3 && process.argv[2] === '--self-test') {
  const f = { edit_build_ms: 10, hot_check_ms: 1000, release_exe_bytes: 2000, target_bytes: 200 };
  const m = { edit_build_ms: 10, hot_check_ms: 100, release_build_ms: 10, release_exe_bytes: 1000, target_bytes: 100, exe_bytes: 1000 };
  const row = { exe_growth_bytes: 0, target_growth_bytes: 10 };
  const base = { hot_check_ms: 100, exe_bytes: 1000, release_exe_bytes: 1000, target_bytes: 100 };
  const cases = [
    ['equal', m, f, row, base, 'green', null],
    ['release_time', { ...m, release_build_ms: 19893 }, f, row, base, 'green', null],
    ['release_missing', { ...m, release_build_ms: null }, f, row, base, 'failed', null],
    ['working_time', { ...m, edit_build_ms: 15001 }, { ...f, edit_build_ms: 15000 }, row, base, 'refused', 'edit_build_ms'],
    ['release_size', { ...m, release_exe_bytes: 2001 }, f, row, base, 'refused', 'release_exe_bytes'],
    ['hot_over', { ...m, hot_check_ms: 101 }, { ...f, hot_check_ms: 100 }, row, base, 'refused', 'hot_check_ms'],
    ['hot_step', { ...m, hot_check_ms: 111 }, f, row, base, 'green', null, true],
    ['hot_ceiling', { ...m, hot_check_ms: 1000 }, f, row, base, 'green', null, true],
    ['hot_refusal', { ...m, hot_check_ms: 1001 }, f, row, base, 'refused', 'hot_check_ms', true],
    ['hot_and_size', { ...m, hot_check_ms: 111, exe_bytes: 1101 }, f, row, base, 'refused', 'exe_step', true],
    ['hot_step_edge', { ...m, hot_check_ms: 110 }, f, row, base, 'green', null],
    ['two_limits', { ...m, hot_check_ms: 1001, exe_bytes: 1101 }, f, row, base, 'refused', 'hot_check_ms', true],
    ['exe_step', { ...m, exe_bytes: 1101 }, f, row, base, 'refused', 'exe_step'],
    ['release_step', { ...m, release_exe_bytes: 1101 }, f, row, base, 'refused', 'release_exe_step'],
    ['no_trade', { ...m, target_bytes: 106 }, f, row, base, 'refused', 'target_growth_bytes'],
    ['row_without_growth', m, f, {}, base, 'green', null],
    ['missing', { ...m, edit_build_ms: null }, f, row, base, 'failed', null],
    ['no_baseline', m, f, row, null, 'failed', null],
    ['baseline_row', m, f, { baseline: true }, null, 'green', null]
  ];
  let ok = true;
  for (const [name, measured, frames, r, b, verdict, breach, warn = false] of cases) {
    const result = decide(measured, frames, r, b);
    const pass = result.verdict === verdict && (result.breaches[0]?.frame ?? null) === breach &&
      (result.warnings?.[0]?.frame === 'hot_check_step') === warn &&
      (verdict !== 'refused' || (result.failed_step === 'frames' && result.reason.startsWith(breach + ' '))) &&
      (name !== 'two_limits' || result.reason === 'hot_check_ms 1001 > 1000, exe_step 1101 > 1100') &&
      result.next_action === ({ green: 'land', refused: 'replan', failed: 'fix' })[verdict];
    console.log(`${name} ${pass ? 'ok' : 'failed'}`);
    ok &&= pass;
  }
  process.exit(ok ? 0 : 1);
}

function fingerprint(file) {
  const text = fs.readFileSync(file, 'latin1').replace(/\r\n/g, '\n');
  return crypto.createHash('sha256').update(text, 'latin1').digest('hex');
}
function caseFiles(dir = 'cases') {
  if (!fs.existsSync(dir)) return [];
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap(entry => {
    const p = `${dir}/${entry.name}`;
    if (entry.isDirectory()) return caseFiles(p);
    return entry.isFile() && entry.name.endsWith('.case') ? [p] : [];
  });
}
if (process.argv.length === 3 && process.argv[2] === '--freeze') {
  const out = {};
  for (const p of caseFiles().sort()) out[p] = fingerprint(p);
  console.log(JSON.stringify(out, null, 2));
  process.exit(0);
}

const now = () => process.hrtime.bigint();
const elapsed = start => Number((now() - start + 999999n) / 1000000n);
const receipt = {
  piece: process.argv[2] ?? null, verdict: 'failed', failed_step: null, reason: null,
  detail: null, cases: null, case_failures: null, product_starts: null, scenario_output: null, decisions: null,
  prepare_build_ms: null, target_existed: null, cleaned: null, edit_build_ms: null, edit_was_fresh: null,
  hot_check_ms: null, hot_check_runs: null, stages: { format_ms: 'not_run', lint_ms: 'not_run', policy_ms: 'not_run', run_ms: 'not_run', decisions_ms: 'not_run', sizes_ms: 'not_run' },
  exe_bytes: null, release_prepare_ms: null, release_build_ms: null, release_was_fresh: null,
  release_exe_bytes: null, target_bytes: null, untouched_bytes: null, baseline_exe_bytes: null, baseline_target_bytes: null, target_growth_allowed: null, step_limits: null,
  frozen_cases: null,
  limits: null, breaches: [], next_action: 'fix', tools: { rustc: null, cargo: null, node: process.version }
};
let frames, row, baseline = null, hot = null, composition;
const trial = receipt.piece === 'trial';
function inspectTrial(config) {
  const run = process.env.Z3_TRIAL_RUN ?? '';
  const paths = (process.env.Z3_TRIAL_PATHS ?? '').split('\n');
  const sources = fs.readFileSync('config/write.txt', 'utf8').trimEnd().split(/\r?\n/);
  const cases = {}, files = {};
  if (!/^[1-9]\d*$/.test(run)) fail('invalid_run');
  for (const p of paths) {
    if (Object.hasOwn(files, p)) fail('duplicate_input');
    if (/^cases\/base\/[a-z0-9_-]+\.case$/.test(p)) {
      if (Object.hasOwn(config.frozen, p)) fail('existing_case');
      cases[p] = fingerprint(p);
    } else if (!sources.includes(p)) fail('unexpected_source');
    files[p] = crypto.createHash('sha256').update(fs.readFileSync(p)).digest('hex');
  }
  if (!Object.keys(cases).length || paths.length === Object.keys(cases).length) fail('empty_trial');
  return { run, files, cases };
}
function fail(reason) { throw new Error(reason); }
function step(name, fn, record, fixed) {
  const start = now();
  try {
    const value = fn();
    const ms = fixed ?? elapsed(start);
    if (record) record(ms);
    console.log(`step ${name} ${ms} ms ok`);
    return value;
  } catch (e) {
    const ms = fixed ?? elapsed(start);
    if (record) record(ms);
    console.log(`step ${name} ${ms} ms failed`);
    receipt.failed_step = name;
    receipt.reason = e.message || 'error';
    throw e;
  }
}
function spawnAsync(program, args, env) {
  return new Promise(resolve => {
    const child = spawn(program, args, { env });
    const out = [];
    const err = [];
    child.stdout.on('data', d => out.push(d));
    child.stderr.on('data', d => err.push(d));
    child.on('error', error => resolve({ status: null, stdout: '', stderr: '', error }));
    child.on('close', status => resolve({ status, stdout: Buffer.concat(out).toString('utf8'), stderr: Buffer.concat(err).toString('utf8'), error: null }));
  });
}
function command(program, args, env = process.env, scenario = false) {
  const result = spawnSync(program, args, { encoding: 'utf8', env, maxBuffer: 32 * 1024 * 1024 });
  return finish(result, scenario);
}
function finish(result, scenario = false) {
  const failed = result.error || result.status !== 0;
  if (failed) {
    receipt.detail = (result.stderr || result.stdout || result.error?.message || '').slice(0, 2000);
    for (const line of (result.stdout || '').split(/\r?\n/)) {
      let item;
      try { item = JSON.parse(line); } catch { continue; }
      if (item?.reason === 'compiler-message' && item.message?.level === 'error') {
        receipt.detail = item.message.rendered?.slice(0, 2000);
        break;
      }
    }
  }
  if (scenario) {
    const output = result.stdout || '';
    if (failed) receipt.scenario_output = (output + (result.stderr || '') || receipt.detail).slice(0, 2000);
    try {
      const summary = JSON.parse(output.trimEnd().split(/\r?\n/).at(-1));
      receipt.cases = summary.cases;
      receipt.case_failures = summary.failed;
      receipt.product_starts = summary.starts;
    } catch {
      if (!failed) fail('invalid_scenario_output');
    }
    if (failed) fail('scenario_failed');
  }
  if (failed) fail(result.error ? 'command_unavailable' : 'command_failed');
  return result.stdout;
}
function environment(warm) {
  const env = { ...process.env };
  if (warm) env.Z3_EDIT_PROBE = 'warm';
  else delete env.Z3_EDIT_PROBE;
  return env;
}
function artifact(output) {
  let found = null;
  for (const line of output.split(/\r?\n/)) {
    if (!line) continue;
    let item;
    try { item = JSON.parse(line); } catch { fail('invalid_build_output'); }
    if (item.reason === 'compiler-artifact' && item.target?.name === 'zodchi' && item.target?.kind?.includes('bin')) found = item;
  }
  if (!found || typeof found.fresh !== 'boolean') fail('no_edit_evidence');
  return found.fresh;
}
function sizeTree(dir, untouched = null, started = 0) {
  let total = 0;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, entry.name);
    if (entry.isDirectory()) total += sizeTree(p, untouched, started);
    else if (entry.isFile()) {
      const stat = fs.statSync(p);
      total += stat.size;
      if (untouched && p !== path.join('target', 'composition.txt') && p !== path.join('target', 'receipts.jsonl') && stat.mtimeMs < started - 2000) untouched.bytes += stat.size;
    }
  }
  return total;
}
function policy() {
  const lock = fs.readFileSync('engine/Cargo.lock', 'utf8');
  if ((lock.match(/^\s*\[\[package\]\]\s*(?:#.*)?$/gm) || []).length !== 1) fail('lock_packages');
  const toml = fs.readFileSync('engine/Cargo.toml', 'utf8');
  let dependencies = false;
  for (const raw of toml.split(/\r?\n/)) {
    const line = raw.replace(/#.*$/, '').trim();
    if (/^build\s*=/.test(line)) fail('build_key');
    if (/^\[/.test(line)) {
      dependencies = /^\[(?:dependencies|dev-dependencies|build-dependencies)\]\s*$/.test(line);
      if (/^\[(?:dependencies|dev-dependencies|build-dependencies)\./.test(line)) fail('dependencies');
    } else if (dependencies && line) fail('dependencies');
  }
  if (fs.existsSync('engine/build.rs')) fail('build_rs');
  function scan(dir) {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const p = path.join(dir, entry.name);
      if (entry.isDirectory()) scan(p);
      else if (entry.isFile() && /#\[\s*(?:test|cfg\s*\(\s*test\s*\))\s*\]/.test(fs.readFileSync(p, 'utf8'))) fail('rust_tests');
    }
  }
  scan('engine/src');
  scan('engine/scenario');
  const config = JSON.parse(fs.readFileSync('config/frames.json', 'utf8'));
  if (!config.frozen || typeof config.frozen !== 'object' || Array.isArray(config.frozen)) fail('frozen_list_missing');
  if (trial) Object.assign(config.frozen, receipt.trial.cases);
  const files = new Set(caseFiles());
  const all = [...new Set([...files, ...Object.keys(config.frozen)])].sort();
  for (const p of all) {
    if (!files.has(p)) fail(`frozen_case_missing: ${p}`);
    if (!Object.hasOwn(config.frozen, p)) fail(`case_not_frozen: ${p}`);
    if (config.frozen[p] !== fingerprint(p)) fail(`frozen_case_changed: ${p}`);
  }
  receipt.frozen_cases = files.size;
}
const cargoPaths = ['--manifest-path', 'engine/Cargo.toml', '--target-dir', 'target'];
const workArgs = ['build', ...cargoPaths, '--locked', '--offline', '--bins', '--message-format=json'];
const releaseArgs = ['build', ...cargoPaths, '--release', '--locked', '--offline', '--bin', 'zodchi', '--message-format=json'];
const exe = process.platform === 'win32' ? 'zodchi.exe' : 'zodchi';
const scenarioExe = process.platform === 'win32' ? 'z3-cases.exe' : 'z3-cases';
const started = Date.now();
try {
  step('frames', () => {
    if (process.argv.length !== 3 || !receipt.piece) fail('piece_required');
    const config = JSON.parse(fs.readFileSync('config/frames.json', 'utf8'));
    frames = config.frames;
    if (trial) {
      receipt.trial = inspectTrial(config);
      row = {};
    } else {
      if (!config.pieces || !Object.hasOwn(config.pieces, receipt.piece)) fail('unknown_piece');
      row = config.pieces[receipt.piece];
    }
    receipt.limits = { frames, row };
  });
  step('tools', () => {
    receipt.tools.rustc = command('rustc', ['--version']).split(/\r?\n/)[0];
    receipt.tools.cargo = command('cargo', ['--version']).split(/\r?\n/)[0];
  });
  step('composition', () => {
    receipt.target_existed = fs.existsSync('target');
    composition = [fs.readFileSync('engine/Cargo.toml', 'utf8'), fs.readFileSync('engine/Cargo.lock', 'utf8'), receipt.tools.rustc].join('\n');
    receipt.cleaned = false;
    if (receipt.target_existed && (!fs.existsSync('target/composition.txt') || fs.readFileSync('target/composition.txt', 'utf8') !== composition)) {
      if (trial) fail('prepare_build_before_trial');
      command('cargo', ['clean', ...cargoPaths, '--offline']);
      receipt.cleaned = true;
    }
  });
  step('prepare_build', () => {
    command('cargo', workArgs, environment(true));
  }, ms => { receipt.prepare_build_ms = ms; });
  step('stamp', () => fs.writeFileSync('target/composition.txt', composition));
  step('edit_build', () => {
    receipt.edit_was_fresh = artifact(command('cargo', workArgs, environment(false)));
    if (receipt.edit_was_fresh) fail('no_edit_evidence');
  }, ms => { receipt.edit_build_ms = ms; });
  receipt.hot_check_runs = [];
  let bestStages;
  for (let pass = 0; pass < 3; pass++) {
  hot = now();
  const t0 = hot;
  const timed = (program, args, env = process.env) => spawnAsync(program, args, env).then(result => ({ result, ms: elapsed(t0) }));
  const format = timed('rustfmt', ['--check', '--edition', '2021', 'engine/src/lib.rs', 'engine/src/main.rs', 'engine/scenario/main.rs']);
  const lint = timed('cargo', ['clippy', ...cargoPaths, '--locked', '--offline', '--lib', '--bins', '--', '-D', 'warnings']);
  const run = timed(path.resolve('target', 'debug', scenarioExe), ['cases', path.resolve('target', 'debug', exe)]);
  const [f, l, r] = await Promise.all([format, lint, run]);
  step('format', () => finish(f.result), ms => { receipt.stages.format_ms = ms; }, f.ms);
  step('lint', () => finish(l.result), ms => { receipt.stages.lint_ms = ms; }, l.ms);
  step('policy', policy, ms => { receipt.stages.policy_ms = ms; });
  step('run', () => finish(r.result, true), ms => { receipt.stages.run_ms = ms; }, r.ms);
  step('decisions', () => {
    fs.writeFileSync('target/frames.claims', Object.entries(frames).map(([key, value]) => `${key} = ${value}\n`).join(''));
    const result = spawnSync(path.resolve('target', 'debug', exe), ['decisions', 'check', 'config/decisions.txt', 'target/frames.claims'], { encoding: 'utf8', maxBuffer: 32 * 1024 * 1024 });
    if (result.error || result.status !== 0) {
      receipt.detail = (result.status === 1 && !result.error ? result.stdout || '' : result.stderr || '').slice(0, 2000);
      fail(result.status === 1 && !result.error ? 'decision_violated' : 'decisions_unreadable');
    }
    receipt.decisions = (result.stdout || '').trimEnd().split(/\r?\n/).at(-1);
  }, ms => { receipt.stages.decisions_ms = ms; });
  step('sizes', () => {
    receipt.exe_bytes = fs.statSync(path.join('target', 'debug', exe)).size;
    sizeTree('target');
  }, ms => { receipt.stages.sizes_ms = ms; });
  receipt.hot_check_ms = elapsed(hot);
  if (!bestStages || receipt.hot_check_ms < Math.min(...receipt.hot_check_runs))
    bestStages = { ...receipt.stages };
  receipt.hot_check_runs.push(receipt.hot_check_ms);
  hot = null;
  }
  receipt.hot_check_ms = Math.min(...receipt.hot_check_runs);
  receipt.stages = bestStages;
  receipt.hot_check_pass = receipt.hot_check_runs.indexOf(receipt.hot_check_ms) + 1;
  step('release_prepare', () => command('cargo', releaseArgs, environment(true)), ms => { receipt.release_prepare_ms = ms; });
  step('release_build', () => {
    receipt.release_was_fresh = artifact(command('cargo', releaseArgs, environment(false)));
    if (receipt.release_was_fresh) fail('no_edit_evidence');
  }, ms => { receipt.release_build_ms = ms; });
  step('release_sizes', () => {
    receipt.release_exe_bytes = fs.statSync(path.join('target', 'release', exe)).size;
    const untouched = { bytes: 0 };
    receipt.target_bytes = sizeTree('target', untouched, started);
    receipt.untouched_bytes = untouched.bytes;
  });
  step('decide', () => {
    if (trial && JSON.stringify(receipt.trial) !==
        JSON.stringify(inspectTrial(JSON.parse(fs.readFileSync('config/frames.json', 'utf8')))))
      fail('trial_changed');
    if (fs.existsSync('config/baseline.json')) {
      baseline = JSON.parse(fs.readFileSync('config/baseline.json', 'utf8'));
      receipt.baseline_exe_bytes = baseline.exe_bytes ?? null;
      receipt.baseline_target_bytes = baseline.target_bytes ?? null;
    }
    if (row && row.baseline !== true && typeof frames?.target_bytes === 'number' && Number.isFinite(frames.target_bytes) && frames.target_bytes >= 0 && typeof baseline?.target_bytes === 'number' && Number.isFinite(baseline.target_bytes) && baseline.target_bytes >= 0)
      receipt.target_growth_allowed = Math.floor((frames.target_bytes - baseline.target_bytes) / 20);
    if (row && row.baseline !== true && ['hot_check_ms', 'exe_bytes', 'release_exe_bytes'].every(k => typeof baseline?.[k] === 'number' && Number.isFinite(baseline[k]) && baseline[k] >= 0))
      receipt.step_limits = Object.fromEntries(['hot_check_ms', 'exe_bytes', 'release_exe_bytes'].map(k => [k, Math.floor(baseline[k] * 110 / 100)]));
    Object.assign(receipt, decide(receipt, frames, row, baseline));
    if (receipt.verdict === 'failed') fail('missing_decision_input');
  });
} catch {
  if (hot !== null) receipt.hot_check_ms = elapsed(hot);
  receipt.verdict = 'failed';
  receipt.next_action = 'fix';
}
try {
  fs.mkdirSync('target', { recursive: true });
  const line = JSON.stringify(receipt);
  const fd = fs.openSync('target/receipts.jsonl', 'a');
  try { fs.writeSync(fd, line + '\n'); fs.fsyncSync(fd); } finally { fs.closeSync(fd); }
  console.log(line);
} catch {
  receipt.verdict = 'failed';
  receipt.failed_step = 'receipt';
  receipt.reason = 'receipt_write_failed';
  receipt.next_action = 'fix';
  console.log(JSON.stringify(receipt));
}
process.exit(receipt.verdict === 'green' ? 0 : receipt.verdict === 'refused' ? 1 : 2);
