#!/usr/bin/env node
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { isDeepStrictEqual, parseArgs } from 'node:util';
import { compare, pairRunnerEnvs, selectNodeOracle } from '../e2e-pair.mjs';

const script = fileURLToPath(import.meta.url);
const project = path.resolve(path.dirname(script), '../..');
const scenario = 'gateway-wait-keys-first-missing';
const suffix = process.platform === 'win32' ? '.exe' : '';
const timeoutMs = 60_000;
const intervalMs = 50;
const sha256 = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

function linuxReading(root) {
  const pids = new Set([root]);
  let rssKiB = 0;
  try {
    for (const pid of pids) {
      const proc = `/proc/${pid}`;
      const rss = fs.readFileSync(`${proc}/status`, 'utf8').match(/^VmRSS:\s+(\d+) kB$/m);
      if (!rss) return null;
      rssKiB += Number(rss[1]);
      for (const task of fs.readdirSync(`${proc}/task`)) {
        const children = fs.readFileSync(`${proc}/task/${task}/children`, 'utf8');
        for (const child of children.matchAll(/\d+/g)) pids.add(Number(child[0]));
      }
    }
  } catch (error) {
    if (error.code) return null;
    throw error;
  }
  return { rssKiB, activeProcesses: pids.size };
}

function summarizeSamples(samples, sampler) {
  if (!samples.length) {
    return {
      status: 'unavailable',
      reason: sampler ? 'no readable live process snapshots' : 'no OS sampler for this platform',
      peakSampledRssKiB: null,
      peakSampledActiveProcesses: null,
      samples,
    };
  }
  return {
    status: 'sampled',
    source: 'Linux procfs, live descendants including harness',
    intervalMs,
    peakSampledRssKiB: Math.max(...samples.map(row => row.rssKiB)),
    peakSampledActiveProcesses: Math.max(...samples.map(row => row.activeProcesses)),
    samples,
  };
}

export async function measureLane(command, { cwd, env, out, trace, sampler = process.platform === 'linux' ? linuxReading : null }) {
  const stdout = fs.openSync(path.join(out, 'stdout.log'), 'w');
  let stderr;
  let elapsedMs;
  let exit;
  const samples = [];
  try {
    stderr = fs.openSync(path.join(out, 'stderr.log'), 'w');
    const start = performance.now();
    const child = spawn(command[0], command.slice(1), { cwd, env, windowsHide: true, stdio: ['ignore', stdout, stderr] });
    let timedOut = false;
    let error = null;
    const deadline = setTimeout(() => {
      timedOut = true;
      child.kill('SIGKILL');
    }, timeoutMs);
    const poll = sampler && child.pid ? setInterval(() => {
      const offsetMs = performance.now() - start;
      const reading = sampler(child.pid);
      if (reading) samples.push({ offsetMs, ...reading });
    }, intervalMs) : null;
    exit = await new Promise(resolve => {
      child.on('error', failure => { error = { code: failure.code ?? null, message: failure.message }; });
      child.once('close', (code, signal) => {
        elapsedMs = performance.now() - start;
        clearTimeout(deadline);
        clearInterval(poll);
        resolve({ code, signal, timedOut, error });
      });
    });
  } finally {
    fs.closeSync(stdout);
    if (stderr !== undefined) fs.closeSync(stderr);
  }

  let record;
  let traceError = null;
  try {
    record = JSON.parse(fs.readFileSync(trace, 'utf8'));
  } catch (error) {
    traceError = error.code ?? error.message;
  }
  return {
    record,
    reading: {
      command, cwd, elapsedMs, exit, trace, traceError,
      scenarioVerdict: record?.verdict ?? null,
      recordedCommandCount: Array.isArray(record?.commands) ? record.commands.length : null,
      os: summarizeSamples(samples, sampler),
    },
  };
}

export function compareMeasuredPair(lanes, context) {
  for (const name of ['node', 'rust']) {
    const { reading } = lanes[name];
    const { code, signal, timedOut, error } = reading.exit;
    if (code !== 0 || signal || timedOut || error || reading.scenarioVerdict !== 'pass') {
      throw new Error(`${name} lane did not pass (exit ${code}, signal ${signal}, verdict ${reading.scenarioVerdict})`);
    }
  }
  compare(lanes.node.record, lanes.rust.record, context.nodeCli, context.rustCli, context.source);
}

function git(cwd, env, args) {
  const result = spawnSync('git', args, { cwd, env, timeout: timeoutMs, windowsHide: true, encoding: 'utf8' });
  if (result.status !== 0) throw new Error(result.error?.message || result.stderr.trim() || `git exit ${result.status}`);
  return result.stdout.trim();
}

async function main() {
  const { values } = parseArgs({ options: {
    'bin-dir': { type: 'string' },
    iterations: { type: 'string', default: '1' },
    'cache-state': { type: 'string', default: 'uncontrolled' },
    'host-load': { type: 'string', default: 'unrecorded' },
  } });
  const iterations = Number(values.iterations);
  if (!values['bin-dir'] || !Number.isInteger(iterations) || iterations < 1 || iterations > 10) {
    throw new Error('usage: node scripts/e2e/benchmark-pair.mjs --bin-dir DIR [--iterations 1..10] [--cache-state NOTE] [--host-load NOTE]');
  }
  const bin = fs.realpathSync(values['bin-dir']);
  const rustCli = path.join(bin, `zodchi${suffix}`);
  const harness = path.join(bin, `zodchi-e2e${suffix}`);
  const server = path.join(bin, `zodchi-server${suffix}`);
  const binaryHashes = () => ({ cli: sha256(rustCli), server: sha256(server), harness: sha256(harness) });
  const scratch = path.join(project, '.agent-tmp');
  fs.mkdirSync(scratch, { recursive: true });
  const root = fs.mkdtempSync(path.join(fs.realpathSync(scratch), 'benchmark-pair-'));
  const source = path.join(root, 'node-source');
  const receipt = path.join(root, 'benchmark.json');
  const report = {
    command: [process.execPath, ...process.argv.slice(1)],
    cwd: process.cwd(), scenario, iterations, timeoutMs, verdict: 'fail', pairs: [],
    startedAt: new Date().toISOString(), cacheState: values['cache-state'],
    host: {
      platform: process.platform, release: os.release(), arch: process.arch, cpu: os.cpus()[0]?.model ?? null,
      logicalCpus: os.cpus().length, totalMemoryBytes: os.totalmem(), node: process.version,
      loadAverage: process.platform === 'win32' ? null : os.loadavg(), loadNote: values['host-load'],
    },
  };
  const save = () => fs.writeFileSync(receipt, JSON.stringify(report, null, 2) + '\n');
  console.log(`benchmark receipt: ${receipt}`);
  try {
    const oracle = selectNodeOracle(project, root, scenario, true);
    report.oracle = oracle;
    report.fingerprints = {
      benchmark: sha256(script), comparator: sha256(path.join(project, 'scripts/e2e-pair.mjs')),
      node: sha256(process.execPath), ...binaryHashes(),
    };
    const setup = path.join(root, 'setup');
    fs.mkdirSync(setup);
    const gitEnv = { ...pairRunnerEnvs(project, setup, oracle).node, GIT_TERMINAL_PROMPT: '0' };
    // Local shared objects keep setup separate from the timed commands and avoid a network fetch.
    git(project, gitEnv, ['clone', '--shared', '--no-checkout', '--template=', '--', project, source]);
    git(source, gitEnv, ['checkout', '--detach', '--quiet', oracle.revision]);
    if (git(source, gitEnv, ['rev-parse', 'HEAD']) !== oracle.revision) throw new Error('wrong oracle checkout');
    const entry = path.join(source, 'scripts/e2e.mjs');
    for (let i = 0; i < iterations; i++) {
      const pairDir = path.join(root, `pair-${i + 1}`);
      fs.mkdirSync(pairDir);
      const env = pairRunnerEnvs(project, pairDir, oracle);
      const order = i % 2 === 0 ? ['node', 'rust'] : ['rust', 'node'];
      const pair = { iteration: i + 1, phase: i === 0 ? 'first' : 'repeat', order, verdict: 'fail', lanes: {} };
      report.pairs.push(pair);
      const lanes = {};
      let nodeCli = rustCli;
      for (const name of order) {
        const cwd = path.join(pairDir, name);
        const out = path.join(pairDir, `${name}-out`);
        fs.mkdirSync(cwd);
        fs.mkdirSync(out);
        const trace = path.join(out, `${scenario}.json`);
        const common = ['--bin-dir', bin, '--out', out, '--scratch-root', cwd, scenario];
        const command = name === 'node'
          ? [process.execPath, entry, '--no-build', '--record', trace, ...common]
          : [harness, ...common];
        lanes[name] = await measureLane(command, { cwd, env: env[name], out, trace });
        pair.lanes[name] = lanes[name].reading;
        save();
      }
      if (process.platform === 'win32') nodeCli = path.join(pairDir, 'node', 'bin', path.basename(rustCli));
      compareMeasuredPair(lanes, { nodeCli, rustCli, source });
      if (process.platform === 'win32') {
        const copies = path.join(pairDir, 'node', 'bin');
        if (sha256(nodeCli) !== report.fingerprints.cli ||
            sha256(path.join(copies, path.basename(server))) !== report.fingerprints.server) {
          throw new Error('oracle executable copies differ from the measured binaries');
        }
      }
      const { cli, server: serverHash, harness: harnessHash } = report.fingerprints;
      if (!isDeepStrictEqual(binaryHashes(), { cli, server: serverHash, harness: harnessHash })) {
        throw new Error('prebuilt executable bytes changed during measurement');
      }
      pair.verdict = 'pass';
    }
    const scratchDirs = [source, setup];
    for (let i = 1; i <= iterations; i++) {
      const pairDir = path.join(root, `pair-${i}`);
      for (const name of ['node', 'rust', 'node-home', 'rust-home']) {
        scratchDirs.push(path.join(pairDir, name));
      }
    }
    for (const dir of scratchDirs) {
      if (!fs.existsSync(dir)) continue;
      const relative = path.relative(root, fs.realpathSync(dir));
      if (!relative || relative.startsWith('..') || path.isAbsolute(relative)) {
        throw new Error('Scratch directory is outside the current benchmark run');
      }
      fs.rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
    }
    report.verdict = 'pass';
  } catch (error) {
    report.error = error.message;
    throw error;
  } finally {
    save();
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === script) {
  main().catch(error => { console.error(error.message); process.exitCode = 1; });
}
