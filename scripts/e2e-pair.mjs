#!/usr/bin/env node
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { isDeepStrictEqual } from 'node:util';
import { createPairScratch } from './e2e/pair-scratch.mjs';
import * as assetRound from './e2e/pairs/flow-asset-round.mjs';
import * as budget from './e2e/pairs/flow-budget.mjs';
import * as checkRecords from './e2e/pairs/flow-check-records.mjs';
import * as cleanup from './e2e/pairs/flow-cleanup.mjs';
import * as editsRecovery from './e2e/pairs/flow-edits-recovery.mjs';
import * as methodQuestion from './e2e/pairs/flow-method-question.mjs';
import * as rubricProbe from './e2e/pairs/flow-rubric-probe.mjs';
import * as workspaceAudit from './e2e/pairs/flow-workspace-audit.mjs';
import * as videoManifest from './e2e/pairs/video-manifest.mjs';

const project = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const id = 'gateway-wait-keys-first-missing';
const isolated = 'flow-isolated-apply';
const cliCommands = 'cli-commands';
const flowComparators = new Map();
for (const group of [assetRound, budget, checkRecords, cleanup, editsRecovery, methodQuestion, rubricProbe, workspaceAudit]) {
  for (const scenario of group.scenarios) {
    if (flowComparators.has(scenario)) throw new Error(`duplicate comparator for ${scenario}`);
    flowComparators.set(scenario, group.compare);
  }
}
const scenarios = [id, 'cli-status', 'cli-submit-pipe', 'gateway-batch-submit', 'gateway-wait-many', 'cli-parallel-jobs', 'flow-wave-validate', isolated, cliCommands, ...flowComparators.keys(), ...videoManifest.scenarios];
const suffix = process.platform === 'win32' ? '.exe' : '';
const target = path.resolve(process.env.CARGO_TARGET_DIR || path.join(project, 'rust', 'target'));
const manifestFile = 'scripts/e2e/oracle/manifest.json';
const binaries = ['zodchi', 'zodchi-server'].map(name => name + suffix);

// The root is bound as a whole, so its form must be the one Node's fs.realpathSync gives: a verbatim or device
// path (behind a \\?\ or \\.\ prefix) is a different stimulus to the product, not a value that differs between runs.
const plainRoot = root => !/^[\\/]{2}[?.][\\/]/.test(root);

// Formatting is diagnostic only; comparison always uses the original values.
function mismatch(field, expected, actual, roots) {
  const display = value => {
    if (field.includes('Bytes') && Array.isArray(value)) value = Buffer.from(value).toString('utf8');
    else if (field.includes('Bytes') && typeof value === 'string') value = Buffer.from(value, 'latin1').toString('utf8');
    let text = JSON.stringify(value) ?? String(value);
    for (const root of roots) {
      const escaped = JSON.stringify(root).slice(1, -1);
      const twiceEscaped = JSON.stringify(escaped).slice(1, -1);
      text = text.split(twiceEscaped).join('<root>');
      text = text.split(escaped).join('<root>');
    }
    return text;
  };
  return `${field}: expected ${display(expected)}; actual ${display(actual)}`;
}

function bindFlowFixture(record, executable, expected) {
  const commands = record.commands.map((command, index) => {
    if (command.program !== executable) {
      if (Object.hasOwn(command, 'codexBin')) throw new Error(`unexpected fixture on command ${index}`);
      return command;
    }
    if (command.codexBin !== expected) throw new Error(`wrong Flow fixture on command ${index}`);
    return { ...command, codexBin: '<flow-fixture>' };
  });
  return { ...record, commands };
}

export function compare(a, b, nodeExe, rustExe, nodeSource = project) {
  if (videoManifest.scenarios.includes(a.scenario) || videoManifest.scenarios.includes(b.scenario)) {
    for (const [lane, source] of [[a, nodeSource], [b, project]]) {
      const helper = path.join(source, 'scripts', 'e2e', 'fixtures', 'video-manifest-v1.mjs');
      if (lane.commands.some(command => command.argv?.[0] !== helper)) throw new Error('video helper belongs to another checkout');
    }
    return videoManifest.compare(a, b, nodeExe, rustExe);
  }
  const flowCompare = flowComparators.get(a.scenario) ?? flowComparators.get(b.scenario);
  if (flowCompare) {
    const left = bindFlowFixture(a, nodeExe, path.join(nodeSource, 'scripts', 'e2e', 'fake-codex-flow.mjs'));
    const right = bindFlowFixture(b, rustExe, path.join(path.dirname(rustExe), 'zodchi-e2e-fake-codex-flow' + suffix));
    return flowCompare(left, right, nodeExe, rustExe);
  }
  if (a.scenario === cliCommands || b.scenario === cliCommands) return compareCliCommands(a, b, nodeExe, rustExe);
  if (a.scenario === isolated && b.scenario === isolated) return compareIsolated(a, b, nodeExe, rustExe);
  if (a.scenario !== id || b.scenario !== id) return compareJobs(a, b, nodeExe, rustExe);
  const fail = message => { throw new Error(message); };
  const equal = (x, y, field) => { if (!isDeepStrictEqual(x, y)) fail(mismatch(field, x, y, [a.root, b.root])); };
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
function rewriteJson(text, visit, visitKey) {
  try { JSON.parse(text); } catch { return null; }
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
  let i = 0; const replacements = [];
  const parse = path => {
    const t = tokens[i++];
    if (t[0] === '{') {
      while (tokens[i][0] !== '}') {
        const key = JSON.parse(tokens[i++][0]);
        const field = [...path, key];
        visitKey?.(field);
        i++;
        parse(field);
        if (tokens[i][0] === ',') i++;
      }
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

const flowRun = /^\d{8}-\d{6}-[0-9a-f]{6}(?![\s\S])/;
const flowArgs = /^args-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.json(?![\s\S])/;
const oid = /^[0-9a-f]{40}(?![\s\S])/;
const math = 'src/math.mjs';
const branch = 'refs/heads/main';
const stagingBranch = 'refs/heads/flow-candidate';
const checkCommands = ['node test/math.test.mjs', 'node smoke.mjs'];

function flowCheckout(home, repo) {
  const slash = repo.replaceAll('\\', '/');
  const folded = /^[A-Za-z]:\//.test(slash) ? slash.toLowerCase() : slash;
  const name = folded.replace(/[^A-Za-z0-9]/gu, '-').slice(-16);
  const digest = createHash('sha256').update(folded).digest('hex').slice(0, 12);
  return path.join(home, 'flow-checks', name + '-' + digest, 'checkout');
}

function compareIsolated(a, b, nodeExe, rustExe) {
  const equal = (x, y, label) => {
    if (!isDeepStrictEqual(x, y)) throw new Error(mismatch(label, x, y, [a.root, b.root]));
  };
  const read = (file, label) => {
    try { return fs.readFileSync(file); } catch (error) { throw new Error(label + ': ' + error.code); }
  };
  const parse = (bytes, label) => {
    const text = Buffer.from(bytes).toString('utf8');
    if (Buffer.from(text).equals(Buffer.from(bytes))) {
      try { return JSON.parse(text); } catch {}
    }
    throw new Error(label + ' JSON');
  };
  const observe = (r, exe) => {
    equal(r.verdict, 'pass', 'verdict');
    if (!path.isAbsolute(r.root) || !plainRoot(r.root) || path.resolve(r.root) !== r.root) throw new Error('root form');
    equal(r.commands.length, 12, 'step count');
    equal(r.assertions.length, 24, 'assertion count');
    if (r.assertions.some(x => x.passed !== true)) throw new Error('assertion failed');
    const seed = path.join(r.root, 'flow-seed', 'repo');
    const fixtures = [isolated, isolated + '-moved'].map(name => {
      const dir = path.join(r.root, name);
      return { dir, repo: path.join(dir, 'repo'), home: path.join(dir, 'zodchi-home') };
    });
    const steps = r.commands.map((c, i) => {
      const label = 'step ' + i;
      equal(c.program, i ? exe : 'git', label + ' executable');
      equal(c.cwd, i ? fixtures[Number(i >= 9)].repo : r.root, label + ' cwd');
      equal(c.timedOut, false, label + ' timeout');
      equal(c.code, [0, 0, 0, 2, 75, 75, 75, 0, 0, 0, 75, 0][i], label + ' exit');
      for (const field of ['stdoutBytes', 'stderrBytes']) {
        if (!Array.isArray(c[field]) || c[field].some(n => !Number.isInteger(n) || n < 0 || n > 255))
          throw new Error(label + ' ' + field);
      }
      return { ...c, stdout: Buffer.from(c.stdoutBytes).toString('latin1'), stderr: Buffer.from(c.stderrBytes).toString('latin1') };
    });
    equal(steps[0].argv, ['-c', 'init.defaultBranch=main', 'init', '-q', seed], 'git argv');

    // Validate each complete token against its origin, then keep all surrounding bytes.
    // The map keys describe exact JSON paths, including each array index.
    function output(i, check) {
      const label = 'step ' + i + ' stdoutBytes';
      const c = steps[i];
      const fields = new Map();
      const bind = (p, value, kind) => fields.set(JSON.stringify(p), { value, kind });
      const data = parse(c.stdoutBytes, label);
      check(data, bind);
      const visited = new Set();
      c.stdout = rewriteJson(c.stdout, (p, token) => {
        const key = JSON.stringify(p);
        const field = fields.get(key);
        if (!field) return;
        if (visited.has(key)) throw new Error(label + ' duplicate ' + p.join('.'));
        visited.add(key);
        const decoded = Buffer.from(token, 'latin1').toString('utf8');
        equal(decoded, JSON.stringify(field.value), label + ' ' + p.join('.'));
        return bound('flow:' + field.kind);
      });
      equal(visited.size, fields.size, label + ' missing field');
      return data;
    }

    const approved = (pkg, f, prefix, bind, pending) => {
      const at = (p, v, kind) => bind([...prefix, ...p], v, kind ?? p.join('.'));
      at(['runId'], f.run, 'run');
      at(['journal'], f.journal);
      at(['workspace'], f.workspace);
      at(['write', 'changed', 0], f.workspace + '/' + math);
      equal(pkg.write?.changed?.length, 1, 'write.changed count');
      equal(pkg.base, f.base, 'package base');
      equal(pkg.rounds?.length, f.rounds, 'round count');
      equal(pkg.targetBranch, branch, 'target branch');
      equal(pkg.verdict, 'approved', 'package verdict');
      equal(pkg.approved, true, 'package approved');
      const checks = (p, value, n, measured) => {
        at([...p, 'checkout'], f.checkout, 'check checkout');
        equal(value?.evidence?.length, checkCommands.length, 'check evidence count');
        value.evidence.forEach((row, k) => {
          const source = ['checks', 'args.verify'][k];
          equal([row.command, row.source, row.exitCode], [checkCommands[k], source, 0], 'check evidence');
          // PathBuf joins this directory as a single component containing a slash.
          const expected = f.journal + path.sep + 'logs/checks-' + n + path.sep + ['checks-1.log', 'args-verify-1.log'][k];
          at([...p, 'evidence', k, 'log'], expected, 'check log ' + n + ':' + source);
          if (!Number.isSafeInteger(row.ms) || row.ms < 0) throw new Error('invalid check ms');
          const key = n + ':' + source;
          if (measured) f.measured.set(key, row.ms);
          equal(row.ms, f.measured.get(key), 'repeated check ms');
          at([...p, 'evidence', k, 'ms'], row.ms, 'check ms');
        });
      };
      pkg.rounds.forEach((round, j) => {
        const n = j + 1;
        equal(round.n, n, 'round number');
        equal(round.verdict, n === f.rounds ? 'approved' : 'changes_requested', 'round verdict');
        equal(round.review?.verdict, round.verdict, 'review verdict');
        equal(round.checks?.ok, true, 'checks verdict');
        checks(['rounds', j, 'checks'], round.checks, n, pending);
        checks(['rounds', j, 'verification'], round.verification, n, false);
        at(['rounds', j, 'review', 'reviewFile'], f.journal + path.sep + 'reviews/review-' + n + '.json', 'review ' + n);
        // isolatedEvidence proves these generated IDs from the candidate refs and staging chain.
        at(['rounds', j, 'commit', 'commit'], round.commit.commit, 'candidate ' + n);
        at(['rounds', j, 'commit', 'staging', 'commit'], round.commit.staging.commit, 'staging ' + n);
        if (j) at(['rounds', j, 'commit', 'staging', 'parent'], pkg.rounds[j - 1].commit.staging.commit, 'staging ' + j);
      });
      checks(['verification'], pkg.verification, f.rounds, false);
      const last = pkg.rounds.at(-1).commit;
      equal([pkg.candidate?.round, pkg.candidate?.commit, pkg.candidate?.tree], [f.rounds, last?.commit, last?.tree], 'approved candidate');
      at(['candidate', 'commit'], last.commit, 'candidate ' + f.rounds);
      at(['candidate', 'ref'], f.ref, 'candidate ref');
      if (pending) {
        equal(pkg.application?.status, 'pending', 'pending application');
        at(['application', 'command'], 'zodchi flow apply ' + f.run, 'application command');
      } else {
        at(['application', 'runId'], f.run, 'run');
        at(['application', 'commit'], last.commit, 'candidate ' + f.rounds);
      }
    };

    for (const [j, f] of fixtures.entries()) {
      const i = j ? 9 : 1;
      const c = steps[i];
      const args = c.argv[3];
      if (typeof args !== 'string' || !flowArgs.test(path.basename(args)) || args !== path.join(f.dir, path.basename(args)))
        throw new Error('step ' + i + ' flow args argv');
      equal(c.argv, ['flow', 'code-package', '--args', args], 'step ' + i + ' argv');
      f.package = output(i, (pkg, bind) => {
        if (typeof pkg?.runId !== 'string' || !flowRun.test(pkg.runId)) throw new Error('invalid runId');
        Object.assign(f, {
          run: pkg.runId, base: pkg.base, rounds: j ? 1 : 2, checkout: flowCheckout(f.home, f.repo),
          journal: path.join(f.home, 'flows', pkg.runId), workspace: path.join(f.home, 'flow-candidates', pkg.runId),
          measured: new Map(), args,
        });
        f.ref = 'refs/zodchi/candidates/' + f.run + '/' + f.rounds;
        approved(pkg, f, [], bind, true);
      });
      // This progress message is the only stderr envelope with generated references.
      const turns = j ? ['write', 'review 1'] : ['write', 'review 1', 'close 1', 'review 2'];
      const eols = c.stderr.match(/\r?\n/g) ?? [];
      const progress = run => turns.map((turn, k) => {
        const model = turn.startsWith('review') ? 'fake-reviewer high' : 'fake-writer medium';
        return run + ': ' + turn + ' · codex/' + model + ' · flow-' + run + '-' + turn.replace(' ', '-') + eols[k];
      }).join('');
      equal(eols.length, turns.length, 'step ' + i + ' stderrBytes progress count');
      equal(c.stderr, Buffer.from(progress(f.run)).toString('latin1'), 'step ' + i + ' stderrBytes progress');
      c.stderr = Buffer.from(progress('\u0000run\u0000')).toString('latin1');
    }
    const [first, moved] = fixtures;
    if (first.run === moved.run) throw new Error('reused flow runId');
    equal(moved.base, first.base, 'copied fixture base');
    for (const [i, verb, trailing] of [[2, 'status', ['--handoff']], [3, 'apply', []], [4, 'apply', []],
      [5, 'apply', []], [6, 'apply', []], [7, 'apply', []], [8, 'status', []], [10, 'apply', []], [11, 'apply', []]]) {
      equal(steps[i].argv, ['flow', verb, (i >= 9 ? moved : first).run, ...trailing], 'step ' + i + ' argv');
    }
    for (const [i, cut] of [[4, 'files'], [5, 'index'], [6, 'branch'], [10, 'branch']]) {
      equal(steps[i].stdout, '', 'step ' + i + ' stdoutBytes cut');
      const diagnostic = 'zodchi flow: cut after candidate ' + cut + ' (ZODCHI_FLOW_CUT)';
      if (![diagnostic + '\n', diagnostic + '\r\n'].includes(steps[i].stderr))
        throw new Error('step ' + i + ' stderrBytes cut');
    }
    const status = (f, bind) => {
      bind(['runId'], f.run, 'run');
      bind(['repo'], f.repo, 'repo');
      bind(['journal'], f.journal, 'journal');
    };
    output(2, (data, bind) => {
      status(first, bind);
      bind(['resultFile'], path.join(first.journal, 'result.json'), 'result file');
      bind(['candidate', 'ref'], first.ref, 'candidate ref');
      bind(['candidate', 'commit'], first.package.candidate.commit, 'candidate ' + first.rounds);
      equal([data.base, data.candidate?.commit, data.candidate?.tree], [first.base, first.package.candidate.commit, first.package.candidate.tree], 'handoff candidate');
      equal([data.review?.verdict, data.application?.status], ['approved', 'pending'], 'handoff verdict');
    });
    output(3, (data, bind) => {
      bind(['runId'], first.run, 'run');
      equal(data.status, 'blocked', 'conflict status');
    });
    for (const [i, f] of [[7, first], [11, moved]]) {
      f.applied = output(i, (data, bind) => {
        bind(['runId'], f.run, 'run');
        equal([data.status, data.branch], ['applied', branch], 'application status');
        if (i === 7) {
          equal([data.commit, data.tree], [f.package.candidate.commit, f.package.candidate.tree], 'applied candidate');
        } else {
          equal(data.candidateCommit, f.package.candidate.commit, 'moved candidateCommit');
          if (data.commit === data.candidateCommit) throw new Error('moved application reused the candidate');
          bind(['candidateCommit'], f.package.candidate.commit, 'candidate ' + f.rounds);
        }
        bind(['commit'], data.commit, i === 7 ? 'candidate ' + f.rounds : 'moved application');
      });
    }
    output(8, (data, bind) => {
      status(first, bind);
      approved(data.result, first, ['result'], bind, false);
      equal(data.result, { ...first.package, application: first.applied }, 'completed status result');
    });
    equal(r.assertions[1]?.name, 'the fixture has its baseline commit ' + first.base, 'seed baseline assertion');
    return { steps, fixtures, seed };
  };

  const left = observe(a, nodeExe), right = observe(b, rustExe);
  equal(a.assertions, b.assertions, 'assertions');
  left.steps.forEach((x, i) => {
    const y = right.steps[i];
    equal(x.stdout, y.stdout, 'step ' + i + ' stdoutBytes');
    equal(x.stderr, y.stderr, 'step ' + i + ' stderrBytes');
    equal(x.inputBytes, y.inputBytes, 'step ' + i + ' inputBytes');
  });
  equal(isolatedEvidence(left, read, parse, equal), isolatedEvidence(right, read, parse, equal), 'flow fixture evidence');
}

function isolatedEvidence({ seed, fixtures }, read, parse, equal) {
  // The harness scratch directories are still live. Resolve the exact objects
  // from their own repositories rather than accepting an ID from stdout alone.
  const git = (repo, ...args) => {
    const result = spawnSync('git', ['-C', repo, ...args], { windowsHide: true });
    if (result.status !== 0) throw new Error('flow Git evidence ' + args[0] + ': ' + (result.error?.code ?? result.status));
    return result.stdout;
  };
  const rev = (repo, spec) => git(repo, 'rev-parse', '--verify', '--end-of-options', spec).toString('utf8').trim();
  const object = (repo, commit, parent, tree, label) => {
    for (const id of [commit, parent, tree]) {
      if (typeof id !== 'string' || !oid.test(id)) throw new Error(label + ' invalid object ID');
    }
    const bytes = git(repo, 'cat-file', 'commit', commit);
    const prefix = Buffer.from('tree ' + tree + '\nparent ' + parent + '\n');
    equal(bytes.subarray(0, prefix.length), prefix, label + ' parent and tree');
    const metadata = bytes.subarray(prefix.length);
    if (!metadata.subarray(0, 7).equals(Buffer.from('author '))) throw new Error(label + ' commit metadata');
    return metadata;
  };
  // Independent runs author commits at different times. Preserve the exact
  // identities, offsets, extra headers and message across runs.
  const comparableMetadata = (metadata, label) => {
    const headers = /^(author [^\r\n]* <[^>\r\n]*>) (0|[1-9]\d*) ([+-]\d{4})\n(committer [^\r\n]* <[^>\r\n]*>) (0|[1-9]\d*) ([+-]\d{4})\n/.exec(metadata.toString('latin1'));
    if (!headers || ![headers[2], headers[5]].every(date => Number.isSafeInteger(Number(date))))
      throw new Error(label + ' invalid commit dates');
    return [headers[1], headers[3], headers[4], headers[6], metadata.subarray(headers[0].length)];
  };
  const base = rev(seed, 'HEAD');
  return fixtures.map((f, i) => {
    const pkg = f.package;
    const applied = f.applied;
    equal(f.base, base, 'seed HEAD');
    equal(parse(read(f.args, 'flow args'), 'flow args'), {
      label: 'clamp', brief: path.join(f.dir, 'brief.md'), repo: f.repo, files: [math],
      checks: [checkCommands[0]], verify: [checkCommands[1]], isolated: true,
    }, 'flow args file');
    const run = parse(read(path.join(f.journal, 'run.json'), 'run receipt'), 'run receipt');
    equal([run.runId, run.repo, run.base, run.branch, run.isolated], [f.run, f.repo, base, branch, true], 'run receipt');
    equal(parse(read(path.join(f.journal, 'result.json'), 'result receipt'), 'result receipt'), pkg, 'result receipt');
    const receipts = [];
    const changed = (repo, from, to) => git(repo, 'diff-tree', '--no-commit-id', '--name-only', '-r', '-z', from, to).toString('utf8');
    let staging = base;
    let approvedMetadata;
    for (const round of pkg.rounds) {
      const label = 'round ' + round.n;
      const commit = round.commit;
      equal([commit.parent, commit.staging.parent], [base, staging], label + ' parents');
      equal([round.checks.tree, round.verification.tree, commit.staging.tree], [commit.tree, commit.tree, commit.tree], label + ' trees');
      equal(commit.staging.files, [math], label + ' staged paths');
      equal(rev(f.repo, 'refs/zodchi/candidates/' + f.run + '/' + round.n), commit.commit, label + ' candidate ref');
      approvedMetadata = object(f.repo, commit.commit, base, commit.tree, label + ' candidate');
      staging = commit.staging.commit;
      const stagedMetadata = object(f.workspace, staging, commit.staging.parent, commit.tree, label + ' staging');
      equal(changed(f.repo, base, commit.commit), math + '\0', label + ' candidate paths');
      equal(changed(f.workspace, commit.staging.parent, staging), math + '\0', label + ' staging paths');
      receipts.push(comparableMetadata(approvedMetadata, label + ' candidate'), comparableMetadata(stagedMetadata, label + ' staging'));
      for (const row of round.checks.evidence) receipts.push(read(row.log, label + ' check log'));
      receipts.push(read(round.review.reviewFile, label + ' review receipt'));
    }
    equal(rev(f.workspace, stagingBranch), staging, 'staging head');
    equal(pkg.verification.tree, pkg.candidate.tree, 'verified candidate tree');
    equal(rev(f.repo, branch), applied.commit, 'applied branch');
    equal(rev(f.repo, 'HEAD'), applied.commit, 'applied HEAD');
    const parent = i ? rev(f.repo, 'HEAD^') : base;
    const metadata = object(f.repo, applied.commit, parent, applied.tree, 'applied commit');
    // The moved application calls Git::copy_commit in zodchi-flow-engine/src/git.rs.
    // It rewrites the tree and parent lines and hashes the remaining bytes unchanged,
    // so the approved commit's committer timestamp is preserved within the run.
    equal(metadata, approvedMetadata, 'applied commit metadata');
    equal(changed(f.repo, parent, applied.commit), math + '\0', 'applied paths');
    const reviewed = git(f.repo, 'show', pkg.candidate.commit + ':' + math);
    equal(git(f.repo, 'show', 'HEAD:' + math), reviewed, 'applied blob');
    equal(git(f.repo, 'show', ':' + math), reviewed, 'applied index blob');
    equal(read(path.join(f.repo, math), 'applied file'), reviewed, 'applied file bytes');
    if (i) {
      equal(rev(f.repo, 'HEAD~3'), base, 'moved target ancestry');
      const empty = rev(f.repo, 'HEAD~2');
      equal(changed(f.repo, base, empty), '', 'empty target commit paths');
      equal(changed(f.repo, empty, parent), 'new-on-target.txt\0', 'moved target paths');
      receipts.push(empty, parent, read(path.join(f.repo, 'new-on-target.txt'), 'moved target file'));
    }
    const journal = read(path.join(f.journal, 'events.jsonl'), 'application journal').toString('utf8');
    const events = journal.trimEnd().split(/\r?\n/).map(line => parse(Buffer.from(line), 'journal row'));
    const transition = events.filter(e => ['application intent', 'application finished'].includes(e.kind));
    equal(transition.map(e => [e.kind, e.step]), [
      ['application intent', 'apply candidate'], ['application finished', 'apply candidate'],
    ], 'application journal transitions');
    equal([transition[0].parent, transition[0].commit, transition[0].tree], [parent, applied.commit, applied.tree], 'application intent');
    equal(transition[1].result, applied, 'application finished receipt');
    receipts.push(git(f.repo, 'show', ':src/other.mjs'), read(path.join(f.repo, 'src/other.mjs'), 'unclaimed file'));
    return receipts;
  });
}

// The generated fields of a job record and the raw token each must be before it is bound. A null token stays
// raw (null against a value is a difference), and so does a zero pid (a job whose worker is not up yet). A
// token of the wrong type or form fails the comparison instead of being bound: a number and a string never
// become the same placeholder. Everything else in a record, result.durationMs of the fake included, is
// compared as it is.
const isoToken = t => /^"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z"$/.test(t) && Number.isFinite(Date.parse(JSON.parse(t)));
const pidToken = t => /^[1-9]\d*$/.test(t) && Number.isSafeInteger(Number(t));

function compareCliCommands(a, b, nodeExe, rustExe) {
  const fail = field => { throw new Error(`${cliCommands} ${field}`); };
  const equal = (x, y, field) => { if (!isDeepStrictEqual(x, y)) fail(mismatch(field, x, y, [a.root, b.root])); };
  const bytes = (value, field) => {
    if (!Array.isArray(value) || value.some(n => !Number.isInteger(n) || n < 0 || n > 255)) fail(field);
    return Buffer.from(value);
  };
  const jsonBytes = (value, field, bind) => {
    const raw = bytes(value, field);
    const text = raw.toString('utf8');
    if (!Buffer.from(text).equals(raw)) fail(`${field} UTF-8`);
    const keys = new Set();
    const comparable = rewriteJson(text, bind ?? (() => {}), location => {
      const key = JSON.stringify(location);
      if (keys.has(key)) fail(`${field} duplicate field ${location.join('.')}`);
      keys.add(key);
    });
    if (comparable === null) fail(`${field} JSON`);
    return { value: JSON.parse(text), comparable };
  };
  const assertions = count => [
    'git init repo', 'help prints the usage', 'an unknown command exits 1', 'roles prints a list',
    'every role of this repository loads', `the repository has its roles (${count})`, 'account shows the sign-in, masked',
    'check opens the thread of the role and starts no turn', 'no turn ran', 'git init repo',
    'without a sign-in the job ends auth_required',
  ].map(name => ({ name, passed: true }));
  const inspect = (r, exe, nativeFixture) => {
    if (r.scenario !== cliCommands || r.verdict !== 'pass' || !path.isAbsolute(r.root) || !plainRoot(r.root)) fail('scenario, root or verdict');
    if (r.commands.length !== 8 || r.worlds?.length !== 2) fail('step or world count');
    const { dir: roles, files: roleFiles } = r.shippedRoles ?? {};
    if (typeof roles !== 'string' || !path.isAbsolute(roles) || !plainRoot(roles) || path.basename(roles) !== 'roles' || !Array.isArray(roleFiles)) fail('shipped roles provenance');
    for (const [name, content] of roleFiles) {
      if (name !== path.basename(name) || name === '.' || name === '..') fail('shipped role name');
      bytes(content, 'shipped role bytes');
    }
    const names = roleFiles.map(([name]) => name);
    equal(names, [...new Set(names)].sort(), 'shipped role files');
    const roleNames = names.filter(name => name.endsWith('.json') && !name.endsWith('.schema.json') && !name.endsWith('.questions.json')).map(name => name.slice(0, -5));
    if (roleNames.length < 10) fail('shipped role count');
    equal(r.assertions, assertions(roleNames.length), 'assertions');
    const [signed, unsigned] = [cliCommands, `${cliCommands}-unsigned`].map(name => path.join(r.root, name));
    const fake = nativeFixture
      ? path.join(path.dirname(exe), 'zodchi-e2e-fake-codex' + suffix)
      : path.join(path.dirname(roles), 'scripts', 'e2e', 'fake-codex.mjs');
    const gitInit = dir => ['-c', 'init.defaultBranch=main', 'init', '-q', path.join(dir, 'repo')];
    const steps = [gitInit(signed), ['help'], ['frobnicate'], ['roles'], ['account'], ['check', '--role', 'ask'], gitInit(unsigned),
      ['run', '--role', 'ask', '--key', 's1', '--prompt', path.join(unsigned, 'prompts', 'p.md'), '--wait-sec', '60']];
    const output = r.commands.map((c, i) => {
      const git = i === 0 || i === 6;
      const dir = i < 6 ? signed : unsigned;
      equal(c.program, git ? 'git' : exe, `step ${i} executable`);
      equal(c.argv, steps[i], `step ${i} argv`);
      equal(c.cwd, git ? r.root : path.join(dir, 'repo'), `step ${i} cwd`);
      equal(c.env, { HOME: path.join(dir, 'home'), USERPROFILE: path.join(dir, 'home'), ZODCHI_HOME: path.join(dir, 'zodchi-home'),
        CODEX_HOME: path.join(dir, 'codex-home'), ZODCHI_ROLES: i === 3 ? roles : path.join(dir, 'roles'), ZODCHI_CODEX_BIN: fake,
        ZODCHI_CHECK_SLOT_DIR: path.join(dir, 'check-slot'), GIT_TERMINAL_PROMPT: '0', LC_ALL: 'C', TZ: 'UTC' }, `step ${i} fixture env`);
      equal(c.code, i === 2 ? 1 : i === 7 ? 2 : 0, `step ${i} exit`);
      equal(c.timedOut, false, `step ${i} timeout`);
      bytes(c.stderrBytes, `step ${i} stderrBytes`);
      return bytes(c.stdoutBytes, `step ${i} stdoutBytes`).toString('latin1');
    });
    if (!output[1].includes('Usage: zodchi')) fail('help usage');
    const parseOutput = (i, bind) => {
      const { value, comparable } = jsonBytes(r.commands[i].stdoutBytes, `step ${i} stdoutBytes`, bind);
      output[i] = comparable;
      return value;
    };
    const at = (location, ...fields) => isDeepStrictEqual(location, fields);
    const roleRows = parseOutput(3, location => location.length === 2 && Number.isInteger(location[0]) && location[1] === 'source' ? bound('role source') : undefined);
    if (!Array.isArray(roleRows)) fail('role list');
    equal(roleRows.map(row => row.role), roleNames, 'role list');
    for (const row of roleRows) {
      if (row.error) fail(`role error ${row.role}`);
      equal(row.source, path.join(roles, `${row.role}.json`), 'role source');
    }
    const account = parseOutput(4, location => at(location, 'codexHome') || at(location, 'accounts', 0, 'codexHome') ? bound('signed Codex home') : undefined);
    const { accounts, ...first } = account;
    equal(accounts, [first], 'account rows');
    equal([first.name, first.codexHome, first.connected, first.plan, first.email],
      ['default', path.join(signed, 'codex-home'), true, 'plus', 't***@example.org'], 'masked signed account');
    const check = parseOutput(5);
    equal([check.role, check.ok, check.sandbox, check.account], ['ask', true, 'read-only', 'default'], 'check result');

    const gateway = 'repo/.agent-tmp/gateway';
    const jobFiles = ['codex-stderr.log', 'final.json', 'job.json', 'request.json', 'worker.lock'];
    const ask = [...Buffer.from('{"description":"plain text","mode":"expert","model":"fake-model","effort":"low"}')];
    const observations = r.worlds.map((world, i) => {
      equal(world.dir, i === 0 ? signed : unsigned, 'world identity');
      equal(world.codexFiles, i === 0 ? ['fake-auth.json', 'fake-exited'] : ['fake-exited'], 'Codex home files');
      equal(world.jobs, i === 0 ? null : ['s1'], 'gateway jobs');
      equal(world.jobFiles, i === 0 ? null : jobFiles, 's1 files');
      const file = name => world.files[name];
      equal(file('repo/.git/HEAD'), [...Buffer.from('ref: refs/heads/main\n')], 'Git HEAD');
      equal(file('repo/.gitignore'), [...Buffer.from('.agent-tmp/\n')], 'gitignore bytes');
      equal(file('roles/ask.json'), ask, 'fixture ask role bytes');
      equal(file('codex-home/fake-auth.json'), i === 0 ? [123, 125] : null, 'fake sign-in file');
      equal(file('codex-home/fake-turns.jsonl'), null, 'zero fake turns');
      equal(file('prompts/p.md'), i === 0 ? null : [104, 105, 10], 'prompt bytes');
      const exited = bytes(file('codex-home/fake-exited'), 'fake-exited bytes').toString('latin1').split('\n');
      if (exited.pop() !== '' || exited.length !== (i === 0 ? 2 : 1) || !exited.every(pidToken)) fail('fake-exited PIDs');
      if (i === 0) {
        equal(r.commands[4].fakeExitedBytes, [...Buffer.from(`${exited[0]}\n`)], 'account fake-exited checkpoint');
        equal(r.commands[5].fakeExitedBytes, file('codex-home/fake-exited'), 'check fake-exited checkpoint');
      }
      const files = Object.fromEntries(jobFiles.map(name => [name, file(`${gateway}/s1/${name}`)]));
      if (i === 0) equal(Object.values(files), jobFiles.map(() => null), 'signed job file absence');
      return { files, exited };
    });

    const { files, exited } = observations[1];
    const generated = ['createdAt', 'startedAt', 'codexSpawnAt', 'finishedAt', 'workerPid', 'codexPid', 'codexStart'];
    const jobBindings = ['root', 'dir', ...generated];
    const report = parseOutput(7, location => location.length === 2 && location[0] === 'job' && jobBindings.includes(location[1]) ? bound(location[1]) : undefined);
    const job = report.job;
    equal([report.created, job.key, job.role, job.status, job.turnRequestedAt, job.turnStartedAt], [true, 's1', 'ask', 'auth_required', null, null], 'unsigned job outcome');
    equal(job.root, path.join(unsigned, 'repo'), 'unsigned job root');
    equal(job.dir, path.join(unsigned, gateway, 's1'), 'unsigned job dir');
    equal(job.codexPid, Number(exited[0]), 'unsigned job Codex PID from fake-exited');
    const final = jsonBytes(files['final.json'], 'final.json bytes', location => location.length === 1 && jobBindings.includes(location[0]) ? bound(location[0]) : undefined);
    equal(final.value, job, 'final.json and CLI job');
    equal(files['job.json'], files['final.json'], 'job.json and final.json bytes');
    const lock = jsonBytes(files['worker.lock'], 'worker.lock bytes', location => at(location, 'pid') || at(location, 'start') ? bound(location[0]) : undefined);
    if (!pidToken(String(lock.value.pid)) || !Number.isInteger(lock.value.pid)) fail('worker.lock PID');
    equal(job.workerPid, lock.value.pid, 'unsigned job worker.lock PID');
    const dates = generated.slice(0, 4).map(field => {
      if (!isoToken(JSON.stringify(job[field]) ?? '')) fail(`job ${field}`);
      return Date.parse(job[field]);
    });
    const [created, started, spawned, finished] = dates;
    if (created > started || started > spawned || spawned > finished) fail('job timestamp order');
    // ps lstart has second precision. Windows process start uses FILETIME ticks.
    const processTime = (value, from, to, field) => {
      const windows = process.platform === 'win32';
      const ms = typeof value !== 'string' ? NaN : windows
        ? (/^[1-9]\d{16,17}$/.test(value) ? Number((BigInt(value) - 116444736000000000n) / 10000n) : NaN)
        : (/^[A-Z][a-z]{2} [A-Z][a-z]{2} +\d{1,2} \d{2}:\d{2}:\d{2} \d{4}$/.test(value) ? Date.parse(value + ' UTC') : NaN);
      if (!Number.isFinite(ms) || ms < from - 1000 || ms > to + 1000) fail(field);
    };
    processTime(lock.value.start, created, started, 'worker.lock process start');
    processTime(job.codexStart, spawned, finished, 'Codex process start');
    const request = jsonBytes(files['request.json'], 'request.json bytes');
    equal([request.value.prompt, request.value.role.name, request.value.role.model, request.value.role.effort],
      ['hi\n', 'ask', 'fake-model', 'low'], 'stored request input');
    equal(job.requestSha256, createHash('sha256').update(JSON.stringify(request.value)).digest('hex'), 'stored request digest');
    return { output, roleFiles, jobEffects: [final.comparable, lock.comparable, request.comparable,
      [...bytes(files['codex-stderr.log'], 'codex-stderr.log bytes')]] };
  };
  if (a.root === b.root) fail('independent roots');
  const left = inspect(a, nodeExe, false), right = inspect(b, rustExe, true);
  equal(left.roleFiles.map(([name]) => name), right.roleFiles.map(([name]) => name), 'shipped role files');
  for (const [i, [name, content]] of left.roleFiles.entries()) {
    if (!Buffer.from(content).equals(Buffer.from(right.roleFiles[i][1]))) fail(`shipped role bytes ${name}`);
  }
  for (const [i, stdout] of left.output.entries()) {
    equal(stdout, right.output[i], `step ${i} stdoutBytes`);
    equal(a.commands[i].stderrBytes, b.commands[i].stderrBytes, `step ${i} stderrBytes`);
  }
  equal(left.jobEffects, right.jobEffects, 'unsigned job file effects');
}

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

// Wave inputs are captured before each invocation, including missing package files.
// Only the plan's repo and packages[*].args, and each args file's repo, are paths.
export function compareWaveInputs(a, b, leftRoot, rightRoot) {
  const normalize = (inputs, root) => {
    const dir = path.join(root, 'flow-wave-validate');
    const repo = path.join(dir, 'repo');
    const plan = path.join(dir, 'wave.json');
    if (!inputs || inputs.plan?.path !== plan || !Array.isArray(inputs.packages)) throw new Error('wave input paths');
    // Every invocation in this scenario writes the plan immediately before the
    // command. Equal missing plans are not evidence of equivalent stimuli.
    if (inputs.plan.bytes === null || inputs.plan.bytes === undefined) throw new Error('wave plan missing');
    const rewrite = (bytes, visitor) => {
      if (bytes === null) return null;
      if (!Array.isArray(bytes) || bytes.some(n => !Number.isInteger(n) || n < 0 || n > 255)) throw new Error('wave input bytes');
      const text = Buffer.from(bytes).toString('utf8');
      if (!Buffer.from(text, 'utf8').equals(Buffer.from(bytes))) return Buffer.from(bytes).toString('latin1');
      return rewriteJson(text, visitor) ?? text;
    };
    const expected = ['a.json', 'b.json', 'c.json', 'missing.json'].map(file => path.join(dir, file));
    const pathToken = (token, allowed) => {
      let value;
      try { value = JSON.parse(token); } catch { throw new Error('wave input path token'); }
      if (!allowed.includes(value)) throw new Error('wave input path value');
      return bound(`wave:${path.basename(value)}`);
    };
    const planBytes = rewrite(inputs.plan.bytes, (p, token) => {
      if (p.length === 1 && p[0] === 'repo') return pathToken(token, [repo]);
      if (p.length === 3 && p[0] === 'packages' && Number.isInteger(p[1]) && p[2] === 'args') {
        // The fixture changes only package a to missing.json; b and c retain
        // their own files. Do not bind an arbitrary package-to-file mapping.
        const allowed = [[expected[0], expected[3]], [expected[1]], [expected[2]]][p[1]];
        if (!allowed) throw new Error('wave package index');
        return pathToken(token, allowed);
      }
    });
    const packages = inputs.packages.map(item => {
      if (!expected.includes(item.path)) throw new Error('wave package path');
      if (item.path === expected[3] ? item.bytes !== null : item.bytes == null) throw new Error('wave package presence');
      return { path: path.basename(item.path), bytes: rewrite(item.bytes, (p, token) => {
        if (p.length === 1 && p[0] === 'repo') return pathToken(token, [repo]);
      }) };
    });
    if (inputs.plan.bytes !== null) {
      let parsed;
      try { parsed = JSON.parse(Buffer.from(inputs.plan.bytes).toString('utf8')); } catch { throw new Error('wave plan JSON'); }
      if (parsed?.repo !== repo || !Array.isArray(parsed.packages) || parsed.packages.length !== 3 ||
          parsed.packages.some((item, i) => item?.id !== ['a', 'b', 'c'][i] || typeof item.args !== 'string')) {
        throw new Error('wave plan structure');
      }
      const referenced = Array.isArray(parsed?.packages) ? parsed.packages.filter(item => typeof item?.args === 'string').map(item => path.resolve(repo, item.args)) : [];
      if (!isDeepStrictEqual(inputs.packages.map(item => item.path), referenced)) throw new Error('wave package references');
    } else if (inputs.packages.length) throw new Error('wave package references');
    return { planBytes, packages };
  };
  if (!isDeepStrictEqual(normalize(a, leftRoot), normalize(b, rightRoot))) throw new Error('wave inputs');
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
  const equal = (x, y, field) => { if (!isDeepStrictEqual(x, y)) fail(mismatch(field, x, y, [a.root, b.root])); };
  if (!scenarios.slice(1).includes(a.scenario) || a.scenario !== b.scenario) fail('scenario');
  const observations = [];
  for (const [r, exe] of [[a, nodeExe], [b, rustExe]]) {
    if (r.verdict !== 'pass' || !path.isAbsolute(r.root) || !r.commands.length || !r.assertions.length) fail('record');
    if (!plainRoot(r.root)) fail('root form');
    if (r.assertions.some(x => x.passed !== true)) fail('assertion failed');
    const repo = path.join(r.root, r.scenario, 'repo');
    equal(r.commands[0].program, 'git', 'git executable');
    equal(r.commands[0].cwd, r.root, 'git cwd');
    const initRepo = r.scenario.startsWith('flow-') ? path.join(r.root, 'flow-seed', 'repo') : repo;
    equal(r.commands[0].argv, ['-c', 'init.defaultBranch=main', 'init', '-q', initRepo], 'git argv');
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
  const argv = (c, r, index) => c.argv.map((value, position) => {
    const repo = path.join(r.root, r.scenario, 'repo');
    const initRepo = r.scenario.startsWith('flow-') ? path.join(r.root, 'flow-seed', 'repo') : repo;
    if (index === 0 && position === 4 && value === initRepo) return '<init-repo>';
    if (r.scenario === 'flow-wave-validate' && position === 3 && c.argv.slice(0, 3).join(' ') === 'flow wave validate') {
      if (value !== path.join(r.root, r.scenario, 'wave.json')) fail('wave plan argv');
      return '<wave-plan>';
    }
    if (r.scenario === 'gateway-batch-submit' && ['submit', 'wait'].includes(c.argv[0]) && position > 0 && c.argv[position - 1] === '--list') {
      const files = ['batch-list-fields.json', 'submit.json', 'duplicate.json', 'role.json', 'prompt.json', 'out.json', 'mixed.json', 'field.json', 'sibling.json', 'conflict.json'];
      const file = files.find(file => value === path.join(repo, file));
      if (!file && c.argv[0] === 'wait' && !path.isAbsolute(value)) return value;
      if (!file) fail('submit list argv');
      return `<repo>/${file}`;
    }
    if (['gateway-wait-many', 'gateway-batch-submit', 'cli-status', 'cli-submit-pipe', 'cli-parallel-jobs'].includes(r.scenario) && ['run', 'submit'].includes(c.argv[0]) && position > 0 && c.argv[position - 1] === '--prompt') {
      const files = { 'gateway-wait-many': ['plain.md', 'fail.md', 'original.md', 'changed.md', 'fresh.md'], 'gateway-batch-submit': ['original.md', 'changed.md', 'fresh.md'], 'cli-status': ['done.md', 'live.md'], 'cli-submit-pipe': ['pipe.md'], 'cli-parallel-jobs': ['reader-1', 'reader-2', 'reader-3', 'reader-4', 'm-second', 'a-third', 'default-1', 'default-2', 'default-3', 'default-4', 'default-5', 'writer-1', 'writer-2'] };
      for (const file of files[r.scenario]) {
        if (value === path.join(r.root, r.scenario, 'prompts', file)) return `<prompts>/${file}`;
      }
      if (!path.isAbsolute(value)) return value;
      fail('prompt argv');
    }
    // Only absolute list arguments used by the wait-many fixture are bound.
    if (r.scenario === 'gateway-wait-many' && position > 0 && c.argv[position - 1] === '--list') {
      for (const file of ['same.json', 'siblings.json', 'form.json', 'empty.json', 'repeat.json', 'held-a-b.json', 'held-c-d.json', 'held-e.json', 'subset.json', 'mixed.json', 'unwritable.json', 'submit.json', 'conflict.json', 'prompt.json', 'role.json', 'out.json', 'field.json', 'sibling.json']) {
        if (value === path.join(repo, file)) return `<repo>/${file}`;
      }
      // Some preflight commands deliberately pass a relative path. It is
      // literal input, not a root binding.
      if (path.isAbsolute(value)) fail('wait list argv');
    }
    return value;
  });
  // Only the list paths in these preflight assertion names are generated.
  const assertions = r => r.assertions.map(assertion => {
    if (r.scenario.startsWith('flow-') && assertion.name.startsWith('the fixture has its baseline commit ')) {
      const seed = path.join(r.root, 'flow-seed', 'repo');
      const result = spawnSync('git', ['-C', seed, 'rev-parse', 'HEAD'], { encoding: 'utf8' });
      const commit = result.stdout?.trim();
      if (result.status !== 0 || !/^[0-9a-f]{40}$/.test(commit || '') || assertion.name !== `the fixture has its baseline commit ${commit}`) fail('seed baseline assertion');
      return { ...assertion, name: 'the fixture has its baseline commit <seed>' };
    }
    if (r.scenario !== 'gateway-wait-many') return assertion;
    const repo = path.join(r.root, r.scenario, 'repo');
    for (const [prefix, file, suffix] of [
      ['refuse wait --list ', 'form.json', ''],
      ['refuse wait --all --any --list ', 'form.json', ''],
      ['refuse wait --all --list ', 'form.json', ' --out wrong.md'],
      ['refuse wait --all --list ', 'empty.json', ''],
      ['refuse wait --all --list ', 'repeat.json', ''],
    ]) {
      if (assertion.name === prefix + path.join(repo, file) + suffix)
        return { ...assertion, name: prefix + `<repo>/${file}` + suffix };
    }
    return assertion;
  });
  equal(assertions(a), assertions(b), 'assertions');
  for (let i = 0; i < ac.length; i++) {
    const x = ac[i], y = bc[i];
    if (a.scenario === 'flow-wave-validate' && x.argv.slice(0, 3).join(' ') === 'flow wave validate') {
      compareWaveInputs(x.waveInputs, y.waveInputs, a.root, b.root);
    }
    equal(argv(x, a, i), argv(y, b, i), `step ${i} argv`);
    equal(x.code, y.code, `step ${i} exit`);
    for (const field of ['stdoutBytes', 'stderrBytes', 'inputBytes']) {
      if (x[field] === undefined || y[field] === undefined) equal(x[field], y[field], `step ${i} ${field}`);
      else {
        const fields = field === 'stdoutBytes' ? outputFields(x) : [];
        const jobOutput = fields.includes('job'), jobsOutput = fields.includes('jobs');
        const fixtureBytes = (bytes, r, c) => {
          const repo = path.join(r.root, r.scenario, 'repo');
          const list = c.argv[c.argv.indexOf('--list') + 1];
          const file = path.basename(list || '');
          let text = Buffer.from(bytes).toString('latin1');
          const jsonPath = (token, expected, label) => {
            // JSON strings are decoded from UTF-8 before matching; preserve the other bytes.
            let value;
            try { value = JSON.parse(Buffer.from(token, 'latin1').toString('utf8')); } catch { return; }
            if (value === expected) return JSON.stringify(`\u0000fixture:${label}\u0000`);
          };
          if (field === 'stdoutBytes' && r.scenario === 'cli-parallel-jobs' && isDeepStrictEqual(c.argv, ['roles'])) {
            const roles = ['ask', 'builder', 'judge', 'picture', 'structured'];
            text = rewriteJson(text, (p, token) => {
              if (p.length === 2 && Number.isInteger(p[0]) && p[1] === 'source' && roles[p[0]])
                return jsonPath(token, path.join(r.root, r.scenario, 'roles', `${roles[p[0]]}.json`), `role:${roles[p[0]]}`);
            }) ?? text;
          }
          if (jobOutput || jobsOutput) {
            let parsed;
            try { parsed = JSON.parse(Buffer.from(bytes).toString('utf8')); } catch {}
            text = rewriteJson(text, (p, token) => {
              const key = c.argv[c.argv.indexOf('--key') + 1];
              const answerKeys = { 'cli-status': ['done', 'live'], 'cli-submit-pipe': ['pipe'], 'gateway-wait-many': ['a', 'b', 'e'],
                'cli-parallel-jobs': ['reader-1', 'reader-2', 'reader-3', 'reader-4', 'm-second', 'a-third', 'default-1', 'default-2', 'default-3', 'default-4', 'default-5', 'writer-1', 'writer-2'] };
              if (jobOutput && ['run', 'job', 'wait'].includes(c.argv[0]) && c.argv.includes('--key') && answerKeys[r.scenario]?.includes(key) && parsed?.job?.key === key &&
                  p.length === 3 && p[0] === 'job' && p[1] === 'result' && p[2] === 'text')
                return jsonPath(token, `CODEX_HOME=${path.join(r.root, r.scenario, 'codex-home')}`, 'codex-home');
              const single = jobOutput && p.length === 2 && p[0] === 'job';
              const multiple = jobsOutput && p.length === 3 && p[0] === 'jobs' && Number.isInteger(p[1]);
              if (!single && !multiple) return;
              const row = single ? parsed?.job : parsed?.jobs?.[p[1]];
              const fieldName = p.at(-1);
              if (fieldName === 'root') return jsonPath(token, repo, 'job-root');
              if (fieldName === 'dir' && typeof row?.key === 'string' && /^[a-zA-Z0-9_-]+$/.test(row.key))
                return jsonPath(token, path.join(repo, '.agent-tmp', 'gateway', row.key), `job-dir:${row.key}`);
            }) ?? text;
          }
          if (field === 'inputBytes' && c.argv.includes('--list')) {
            const promptFiles = r.scenario === 'gateway-wait-many' ? {
              'held-a-b.json': ['a.md', 'b.md'], 'held-c-d.json': ['c.md', 'd.md'], 'held-e.json': ['e.md'],
            } : r.scenario === 'gateway-batch-submit' ? {
              'batch-list-fields.json': ['batch-list-fields-prompt.txt'], 'conflict.json': ['fresh.md', 'changed.md', 'changed.md'],
            } : {};
            const names = promptFiles[file];
            if (names && list === path.join(repo, file)) text = rewriteJson(text, (p, token) => {
              if (p.length === 3 && p[0] === 'jobs' && Number.isInteger(p[1]) && p[2] === 'prompt' && names[p[1]])
                return jsonPath(token, path.join(r.root, r.scenario, 'prompts', names[p[1]]), `prompt:${names[p[1]]}`);
            }) ?? text;
          }
          if (field === 'stdoutBytes' && r.scenario === 'gateway-wait-many' && c.argv[0] === 'wait') {
            const outputs = { 'held-a-b.json': ['a.out', 'b.out'], 'held-c-d.json': ['c.out', 'd.out'], 'subset.json': ['subset/b'], 'mixed.json': ['failed.out', 'mixed.out'] };
            const names = outputs[file];
            if (names && list === path.join(repo, file)) text = rewriteJson(text, (p, token) => {
              if (p.length === 4 && p[0] === 'jobs' && Number.isInteger(p[1]) && p[2] === 'written' && p[3] === 0 && names[p[1]])
                return jsonPath(token, path.join(repo, names[p[1]]), `written:${names[p[1]]}`);
            }) ?? text;
          }
          if (field === 'stderrBytes' && r.scenario === 'gateway-batch-submit' && c.argv[0] === 'submit') {
            const diagnostics = { 'batch-list-fields.json': "unknown field 'roel'", 'mixed.json': '--list excludes --key', 'duplicate.json': "repeated job key 'duplicate-0'" };
            if (diagnostics[file] && list === path.join(repo, file)) {
              const needle = Buffer.from(`${list}: ${diagnostics[file]}`).toString('latin1');
              text = text.replace(needle, `<${file}>: ${diagnostics[file]}`);
            }
          }
          if (field === 'stderrBytes' && r.scenario === 'gateway-wait-many' && c.argv[0] === 'wait' && list === path.join(repo, file)) {
            const diagnostics = {
              'same.json': [`x and text-job both write ${path.join(repo, 'Output.md')}`, 'x and text-job both write <Output.md>'],
              'siblings.json': [`x and text-job both write ${path.join(repo, 'img', 'p-2.png')}`, 'x and text-job both write <img/p-2.png>'],
              'repeat.json': [`${list}: repeated job key 'x'`, "<repeat.json>: repeated job key 'x'"],
            };
            if (diagnostics[file]) text = text.replace(Buffer.from(diagnostics[file][0]).toString('latin1'), diagnostics[file][1]);
          }
          if (field === 'stderrBytes' && r.scenario === 'cli-status' && c.argv[0] === 'status' && c.argv.includes('missing')) {
            const diagnostic = `No job missing in ${path.join(repo, '.agent-tmp', 'gateway')}.`;
            text = text.replace(Buffer.from(diagnostic).toString('latin1'), 'No job missing in <gateway>.');
          }
          if (field === 'stderrBytes' && r.scenario === 'gateway-wait-many' && c.argv[0] === 'wait' && c.argv.includes('b,missing-job')) {
            const diagnostic = `No job missing-job in ${path.join(repo, '.agent-tmp', 'gateway')}.`;
            text = text.replace(Buffer.from(diagnostic).toString('latin1'), 'No job missing-job in <gateway>.');
          }
          if (field === 'stderrBytes' && r.scenario === 'gateway-batch-submit' && c.argv[0] === 'submit' && list === path.join(repo, file)) {
            const diagnostics = {
              'role.json': [`role-2: No role missing-role: looked in ${path.join(repo, '.zodchi', 'roles')}, ${path.join(repo, '.codex', 'gateway')}, ${path.join(r.root, r.scenario, 'roles')}.`, 'role-2: No role missing-role: looked in <roles>.'],
              'out.json': [`out-0 and out-2 both write ${path.join(repo, 'ANSWER.md')}`, 'out-0 and out-2 both write <answer>'],
              'sibling.json': [`sibling-0 and sibling-2 both write ${path.join(repo, 'img', 'p-12.png')}`, 'sibling-0 and sibling-2 both write <image>'],
            };
            if (diagnostics[file]) text = text.replace(Buffer.from(diagnostics[file][0]).toString('latin1'), diagnostics[file][1]);
          }
          return text;
        };
        let left = bindBytes(Buffer.from(fixtureBytes(x[field], a, x), 'latin1'), a.root, fields), right = bindBytes(Buffer.from(fixtureBytes(y[field], b, y), 'latin1'), b.root, fields);
        if (a.scenario === 'flow-wave-validate' && field === 'stderrBytes' && i === 4) {
          const bindMissing = (text, r) => {
            const bytes = Buffer.from(text, 'latin1');
            const diagnostic = Buffer.from(`package a args ${path.join(r.root, r.scenario, 'missing.json')}: `, 'utf8');
            const at = bytes.indexOf(diagnostic);
            if (at < 0 || bytes.indexOf(diagnostic, at + 1) !== -1) fail('wave missing args diagnostic');
            return Buffer.concat([bytes.subarray(0, at), Buffer.from('package a args <missing>: '), bytes.subarray(at + diagnostic.length)]).toString('latin1');
          };
          left = bindMissing(left, a); right = bindMissing(right, b);
        }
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
  const build = spawnSync('cargo', ['build', '--offline', '--locked', '--profile', 'flow-check', '-p', 'zodchi-e2e', '--bins', '--message-format=json'], { cwd: path.join(project, 'rust'), encoding: 'utf8' });
  if (build.status !== 0) throw new Error(`Rust harness build failed: ${build.error?.message || build.stderr || build.status}`);
  const artifacts = build.stdout.trim().split('\n').map(line => JSON.parse(line));
  const harness = artifacts.find(x => x.reason === 'compiler-artifact' && x.target?.name === 'zodchi-e2e' && x.executable)?.executable;
  if (!harness) throw new Error('Cargo did not report the harness executable');
  return harness;
}

// Read the protected manifest in the candidate. A row pin also opts that ID in
// after retirement. Explicit baseline replay is available for the other rows.
export function selectNodeOracle(checkout, temp, scenario, pinned = false) {
  if (!scenarios.includes(scenario)) throw new Error(`no paired comparator for ${scenario}`);
  const text = fs.readFileSync(path.join(checkout, manifestFile), 'utf8');
  const manifest = JSON.parse(text);
  const keys = new Set();
  rewriteJson(text, () => {}, field => {
    const key = JSON.stringify(field);
    if (keys.has(key)) throw new Error(`ambiguous oracle manifest field ${field.join('.')}`);
    keys.add(key);
  });
  if (!Array.isArray(manifest?.scenarios)) throw new Error('oracle manifest requires a scenarios array');
  const rows = manifest.scenarios.filter(row => row?.id === scenario);
  if (rows.length !== 1) throw new Error(`expected one oracle manifest row for ${scenario}, found ${rows.length}`);
  const explicit = Object.hasOwn(rows[0], 'nodeReplayRevision');
  const env = oracleGitEnv(temp);
  const candidateRevision = oracleGit(checkout, env, ['rev-parse', '--verify', 'HEAD'], 'candidate HEAD');
  if (!explicit && !pinned) return { scenario, mode: 'live', revision: candidateRevision, candidateRevision };

  const field = explicit ? 'nodeReplayRevision' : 'nodeRevision';
  const revision = (explicit ? rows[0] : manifest)[field];
  if (typeof revision !== 'string' || !oid.test(revision)) {
    throw new Error(`${scenario} needs a full 40-character lowercase commit SHA in ${field}`);
  }
  const type = oracleGit(checkout, env, ['cat-file', '-t', revision], `locally available oracle commit ${revision} for ${scenario}`);
  if (type !== 'commit') throw new Error(`oracle pin ${revision} for ${scenario} is a ${type}, expected a commit`);
  return { scenario, mode: 'pinned', revision, candidateRevision };
}

function isolatedGitEnv(temp, env) {
  return {
    ...Object.fromEntries(Object.entries(env).filter(([key]) =>
      /^(?:PATH|PATHEXT|COMSPEC|WINDIR|SYSTEMROOT|SYSTEMDRIVE|TMP|TEMP|TMPDIR|LANG|LC_.*)$/i.test(key))),
    GIT_CONFIG_NOSYSTEM: '1',
    GIT_CONFIG_GLOBAL: path.join(temp, 'no-git-config'),
    GIT_NO_REPLACE_OBJECTS: '1',
    GIT_NO_LAZY_FETCH: '1',
    GIT_OPTIONAL_LOCKS: '0',
  };
}

const profileEnv = home => ({ HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home });

function oracleGitEnv(temp) {
  return { ...isolatedGitEnv(temp, process.env), ...profileEnv(path.join(temp, 'no-oracle-home')), GIT_ALLOW_PROTOCOL: '' };
}

export function pairRunnerEnvs(checkout, temp, oracle, env = process.env) {
  if (oracle.mode === 'pinned' || oracle.scenario === cliCommands) {
    const common = { ...isolatedGitEnv(temp, env), GIT_ALLOW_PROTOCOL: 'file', ZODCHI_E2E_ROOT: checkout };
    // Each runner gets a fresh profile, including for tools that use APPDATA.
    const runner = name => {
      const home = path.join(temp, `${name}-home`);
      fs.mkdirSync(home);
      return { ...common, ...profileEnv(home) };
    };
    return { node: runner('node'), rust: runner('rust') };
  }
  const live = oracle.scenario === isolated
    ? Object.fromEntries(Object.entries(env).filter(([key]) => !/^GIT_(AUTHOR|COMMITTER)_DATE$/i.test(key)))
    : env;
  return { node: live, rust: live };
}

function verifyCliCheckout(record, source) {
  const dir = path.join(fs.realpathSync(source), 'roles');
  const files = fs.readdirSync(dir).sort().map(name => [name, [...fs.readFileSync(path.join(dir, name))]]);
  if (!isDeepStrictEqual(record.shippedRoles, { dir, files })) throw new Error('cli-commands recorded roles differ from the lane checkout');
}

const roleReceipt = ({ shippedRoles: { dir, files } }) => ({
  dir, sha256: createHash('sha256').update(JSON.stringify(files)).digest('hex'),
});

function oracleGit(cwd, env, args, label) {
  const result = spawnSync('git', ['-c', 'core.warnAmbiguousRefs=true', ...args], {
    cwd, env: { ...env, LC_ALL: 'C' }, encoding: 'utf8', windowsHide: true,
  });
  if (result.status !== 0 || /ambiguous ref|refname .* ambiguous/i.test(result.stderr ?? '')) {
    throw new Error(`${label}: ${result.error?.message || result.stderr?.trim() || result.status}`);
  }
  return result.stdout.replace(/\r?\n$/, '');
}

function checkoutOracle(checkout, source, env, revision) {
  const objects = oracleGit(checkout, env, ['rev-parse', '--path-format=absolute', '--git-path', 'objects'], 'candidate object directory');
  if (!path.isAbsolute(objects) || /[\r\n]/.test(objects)) throw new Error('invalid candidate object directory');
  oracleGit(source, env, ['init', '--quiet', '--template=', '--object-format=sha1'], 'initialize private oracle repository');
  // A private Git index and HEAD support fixtures that run git at their source
  // root (for example, marketplace builds). Only object reads reach the candidate.
  fs.writeFileSync(path.join(source, '.git', 'objects', 'info', 'alternates'), objects + '\n');
  oracleGit(source, env, ['checkout', '--detach', '--quiet', revision], `check out oracle commit ${revision}`);
  const head = oracleGit(source, env, ['rev-parse', '--verify', 'HEAD'], 'oracle HEAD');
  const root = oracleGit(source, env, ['rev-parse', '--show-toplevel'], 'oracle Git source root');
  if (head !== revision || path.relative(fs.realpathSync(source), fs.realpathSync(root)) !== '') {
    throw new Error(`incorrect Git source root or HEAD for oracle ${revision}`);
  }
}

export function recordNodeOracle(checkout, temp, oracle, bin, env, sourceReceipt, scratch) {
  const { scenario, mode, revision } = oracle;
  const pinned = mode === 'pinned';
  const nodeRoot = path.join(temp, 'node');
  const nodeOut = path.join(temp, 'node-out');
  const record = path.join(temp, 'node.json');
  if (scratch && scratch.root === temp) scratch.createLane('node');
  else fs.mkdirSync(nodeRoot);
  fs.mkdirSync(nodeOut);
  const source = pinned ? fs.mkdtempSync(path.join(temp, 'node-source-')) : checkout;
  try {
    if (pinned) checkoutOracle(checkout, source, oracleGitEnv(temp), revision);
    const entry = path.join(source, 'scripts/e2e.mjs');
    const adapter = path.join(source, 'scripts/e2e/record-submit.mjs');
    for (const file of [entry, ...(['cli-submit-pipe', isolated].includes(scenario) ? [adapter] : [])]) {
      if (!fs.lstatSync(file, { throwIfNoEntry: false })?.isFile()) {
        throw new Error(`Node oracle ${revision} for ${scenario} is missing ${path.relative(source, file)}`);
      }
    }
    const preload = scenario === isolated ? ['--import', pathToFileURL(adapter).href] : [];
    const node = spawnSync(process.execPath, [...preload, entry, '--no-build', '--bin-dir', bin, '--out', nodeOut,
      '--record', record, '--scratch-root', nodeRoot, scenario], { cwd: nodeRoot, env, stdio: 'inherit' });
    if (node.status !== 0) throw new Error(`Node scenario failed for ${scenario} at ${revision}: ${node.error?.message || node.status}`);
    if (!fs.existsSync(record)) throw new Error(`Node oracle ${revision} did not produce a recording for ${scenario}`);
    const data = JSON.parse(fs.readFileSync(record, 'utf8'));
    if (data?.scenario !== scenario || data.root !== fs.realpathSync(nodeRoot) || data.verdict !== 'pass' ||
        !Array.isArray(data.commands) || !data.commands.length || !Array.isArray(data.assertions) || !data.assertions.length) {
      throw new Error(`Node oracle ${revision} did not produce a passing recording for ${scenario}`);
    }
    if (scenario === cliCommands) verifyCliCheckout(data, source);
    if (sourceReceipt) sourceReceipt.checkout = source;
    return data;
  } finally {
    if (pinned) fs.rmSync(source, { recursive: true, force: true, maxRetries: 3 });
  }
}

const sha256File = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');
const binHashes = dir => Object.fromEntries(binaries.map(name => [name, sha256File(path.join(dir, name))]));

function writePairReceipt(receipt, result) {
  let fd;
  try {
    fd = fs.openSync(receipt, 'wx');
    try {
      fs.writeFileSync(fd, JSON.stringify(result, null, 2) + '\n');
      fs.fsyncSync(fd);
    } finally { fs.closeSync(fd); }
  } catch (error) { throw new Error(`pair receipt publication failed: ${error.message}`); }
}

export function finishPair(scratch, result, comparison, options = {}) {
  const receipt = path.join(scratch.root, 'pair.json');
  try {
    compare(comparison.left, comparison.right, comparison.nodeExe, comparison.rustExe, comparison.nodeSource);
    result.verdict = 'pass';
  } catch (error) {
    result.verdict = 'fail';
    result.error = error.message;
    writePairReceipt(receipt, result);
    throw new Error(`${error.message}; ${receipt}`);
  }
  writePairReceipt(receipt, result);
  try { scratch.cleanup(result, !!options.keepBinaries, !!options.keepScratch); }
  catch (error) { return { cleanupError: error.message }; }
  return { cleanupError: null };
}

function help() {
  console.log(`Usage: node scripts/e2e-pair.mjs [--pinned] [--keep-binaries] [--keep-scratch] [--mutate NAME] SCENARIO

Paired scenarios: ${scenarios.join(', ')}

To retire an ID, set nodeReplayRevision on its row in ${manifestFile}
to the full lowercase 40-character Git commit that last recorded that scenario.
Run: node scripts/e2e-pair.mjs --pinned SCENARIO

The row pin also enables replay for ordinary runs of that ID. Without a row pin,
ordinary runs use the live Node suite and --pinned uses the manifest's nodeRevision.
The exact commit must already be available locally. Both runners use the candidate
flow-check binaries. Pinned replay uses the same Git settings and separate scratch
profiles for both runners. Node uses fixture files from the pin and Rust uses
fixture files from the candidate checkout. The run's output directory contains
pair.json and raw records.

On Windows, successful pairs remove the two verified Node scratch executable
copies after writing pair.json. Use --keep-binaries to retain them for debugging.
Passing unmutated flow-wave-validate and flow-isolated-apply pairs remove only
the two lane flow-seed/repo trees; records, logs and other workspaces remain.
For raw replay, pass --keep-scratch on the original pair invocation; it retains
both seed trees and executable copies.`);
}

function main() {
  const args = process.argv.slice(2);
  if (args.length === 1 && ['--help', '-h'].includes(args[0])) return help();
  const pinnedIndex = args.indexOf('--pinned');
  if (pinnedIndex >= 0) args.splice(pinnedIndex, 1);
  const mutationIndex = args.indexOf('--mutate');
  const mutation = mutationIndex < 0 ? null : args.splice(mutationIndex, 2)[1];
  const keepIndex = args.indexOf('--keep-binaries');
  if (keepIndex >= 0) args.splice(keepIndex, 1);
  const scratchIndex = args.indexOf('--keep-scratch');
  if (scratchIndex >= 0) args.splice(scratchIndex, 1);
  if (args.length !== 1 || !scenarios.includes(args[0])) throw new Error(`expected one of: ${scenarios.join(', ')}`);
  const id = args[0];
  const scratch = createPairScratch(fs.realpathSync(os.tmpdir()));
  const temp = scratch.root;
  const nodeRoot = path.join(temp, 'node'); const rustRoot = path.join(temp, 'rust');
  const rustOut = path.join(temp, 'rust-out');
  const bin = path.join(target, 'flow-check');
  const result = { scenario: id, mutation, verdict: 'fail' };
  const receipt = path.join(temp, 'pair.json');
  let comparison;
  try {
    scratch.createLane('rust');
    fs.mkdirSync(rustOut);
    const oracle = selectNodeOracle(project, temp, id, pinnedIndex >= 0);
    const env = pairRunnerEnvs(project, temp, oracle);
    result.oracle = { mode: oracle.mode, revision: oracle.revision };
    result.comparator = { revision: oracle.candidateRevision, sha256: sha256File(fileURLToPath(import.meta.url)) };
    const harness = buildHarness();
    result.harness = { revision: oracle.candidateRevision, sha256: sha256File(harness) };
    result.executables = { node: sha256File(process.execPath), candidate: binHashes(bin) };
    const nodeSource = {};
    const left = recordNodeOracle(project, temp, oracle, bin, env.node, nodeSource, scratch);
    const nodeBin = process.platform === 'win32' ? path.join(nodeRoot, 'bin') : bin;
    result.executables.oracle = binHashes(nodeBin);
    result.executables.rust = binHashes(bin);
    if (!isDeepStrictEqual(result.executables.oracle, result.executables.candidate) ||
        !isDeepStrictEqual(result.executables.rust, result.executables.candidate)) throw new Error('scratch executable bytes');

    const rustArgs = ['--bin-dir', bin, '--out', rustOut, '--scratch-root', rustRoot];
    if (mutation) rustArgs.push('--mutate', mutation);
    rustArgs.push(id);
    const rust = spawnSync(harness, rustArgs, { cwd: rustRoot, env: env.rust, stdio: 'inherit' });
    if (rust.status !== 0) throw new Error(`Rust scenario failed: ${rust.error?.message || rust.status}`);
    if (!isDeepStrictEqual(binHashes(bin), result.executables.candidate)) throw new Error('candidate executable bytes changed');
    const right = JSON.parse(fs.readFileSync(path.join(rustOut, `${id}.json`)));
    if (id === cliCommands) {
      verifyCliCheckout(right, project);
      result.roles = { node: roleReceipt(left), rust: roleReceipt(right) };
    }
    comparison = { left, right, nodeExe: path.join(nodeBin, binaries[0]), rustExe: path.join(bin, binaries[0]), nodeSource: nodeSource.checkout };
  } catch (error) {
    result.error = error.message;
    writePairReceipt(receipt, result);
    throw new Error(`${error.message}; ${receipt}`);
  }
  const { cleanupError } = finishPair(scratch, result, comparison, { keepBinaries: keepIndex >= 0, keepScratch: scratchIndex >= 0 });
  if (cleanupError) console.warn(`pair scratch cleanup failed: ${cleanupError}; ${receipt}`);
  console.log(`pair result: ${receipt}`);
  console.log(`parity: ${id}`);
}
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { main(); } catch (e) { console.error(e.message); process.exitCode = 1; }
}
