#!/usr/bin/env node
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual } from 'node:util';

const project = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const id = 'gateway-wait-keys-first-missing';
const suffix = process.platform === 'win32' ? '.exe' : '';
const target = path.resolve(process.env.CARGO_TARGET_DIR || path.join(project, 'rust', 'target'));

export function compare(a, b, nodeExe, rustExe) {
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

function main() {
  const args = process.argv.slice(2);
  const mutationIndex = args.indexOf('--mutate');
  const mutation = mutationIndex < 0 ? null : args.splice(mutationIndex, 2)[1];
  if (args.length !== 1 || args[0] !== id) throw new Error(`expected ${id}`);
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-pair-'));
  const nodeRoot = path.join(temp, 'node'); const rustRoot = path.join(temp, 'rust');
  const nodeOut = path.join(temp, 'node-out'); const rustOut = path.join(temp, 'rust-out');
  for (const dir of [nodeRoot, rustRoot, nodeOut, rustOut]) fs.mkdirSync(dir);
  const bin = path.join(target, 'flow-check');
  const record = path.join(temp, 'node.json');
  const build = spawnSync('cargo', ['build', '--offline', '--locked', '-p', 'zodchi-e2e', '--message-format=json'], { cwd: path.join(project, 'rust'), encoding: 'utf8' });
  if (build.status !== 0) throw new Error(`Rust harness build failed: ${build.error?.message || build.stderr || build.status}`);
  const artifacts = build.stdout.trim().split('\n').map(line => JSON.parse(line));
  const harness = artifacts.find(x => x.reason === 'compiler-artifact' && x.target?.name === 'zodchi-e2e' && x.executable)?.executable;
  if (!harness) throw new Error('Cargo did not report the harness executable');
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
