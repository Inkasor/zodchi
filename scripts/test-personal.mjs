import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {selectionInfo, writer} from './project-role.mjs';

const STAGES = ['plan', 'write', 'review'];
const FILE = 'project-preset.json';
const DEFAULTS = JSON.parse(fs.readFileSync(new URL('project-defaults.json', import.meta.url), 'utf8'));

const role = (model) => ({provider: 'codex', model, effort: 'medium'});
const selection = () => Object.fromEntries(STAGES.map((stage) => [stage, role(`test-model-${stage}`)]));

function temporary(t, content) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-personal-'));
  t.after(() => fs.rmSync(dir, {recursive: true, force: true}));
  if (content !== undefined) {
    const text = typeof content === 'string' ? content : JSON.stringify(content);
    fs.writeFileSync(path.join(dir, FILE), text);
  }
  return dir;
}

function rejects(dir) {
  const env = {ZODCHI_HOME: dir};
  for (const run of [() => writer(env, 'plan'), () => selectionInfo(env)]) {
    assert.throws(run, (error) => /personal preset/.test(error.message) && !error.message.includes(dir));
  }
}

test('defaults stay untouched without a home hint', () => {
  for (const stage of STAGES) assert.deepEqual(writer({}, stage), DEFAULTS[stage]);
  assert.equal(selectionInfo({}).source, 'base');
});

test('a home without a preset file keeps the defaults', (t) => {
  const env = {ZODCHI_HOME: temporary(t)};
  for (const stage of STAGES) assert.deepEqual(writer(env, stage), writer({}, stage));
  assert.equal(selectionInfo(env).source, 'base');
});

test('the personal preset takes precedence over the defaults', (t) => {
  const env = {ZODCHI_HOME: temporary(t, selection())};
  for (const stage of STAGES) assert.deepEqual(writer(env, stage), selection()[stage]);
  assert.deepEqual(selectionInfo(env), {source: 'personal', roles: selection()});
});

test('HOME and USERPROFILE locate the .zodchi directory', (t) => {
  const dir = temporary(t);
  fs.mkdirSync(path.join(dir, '.zodchi'));
  fs.writeFileSync(path.join(dir, '.zodchi', FILE), JSON.stringify(selection()));
  for (const env of [{HOME: dir}, {USERPROFILE: dir}]) {
    assert.deepEqual(selectionInfo(env), {source: 'personal', roles: selection()});
  }
});

test('an explicit triplet overrides the personal preset', (t) => {
  const env = {
    ZODCHI_HOME: temporary(t, selection()),
    Z3_PROVIDER: 'claude',
    Z3_MODEL: 'test-model-explicit',
    Z3_EFFORT: 'high',
  };
  const direct = {provider: 'claude', model: 'test-model-explicit', effort: 'high'};
  const info = selectionInfo(env);
  assert.equal(info.source, 'explicit');
  for (const stage of STAGES) assert.deepEqual(info.roles[stage], direct);
});

test('conflict checks are preserved', (t) => {
  const home = temporary(t, selection());
  assert.throws(() => writer({ZODCHI_HOME: home, ZODCHI_WORKFLOW: 'x'}), /must be set together/);
  const env = {ZODCHI_HOME: home, ZODCHI_WORKFLOW: 'x', ZODCHI_PRESET: 'y', Z3_MODEL: 'test-model'};
  assert.throws(() => writer(env), /cannot be combined/);
  assert.throws(() => selectionInfo(env), /cannot be combined/);
});

test('the preset is never read from inside the repository', () => {
  for (const relative of ['..', '.']) {
    const env = {ZODCHI_HOME: fileURLToPath(new URL(relative, import.meta.url))};
    assert.throws(() => writer(env), /outside the repository/);
  }
});

test('ZODCHI_HOME must be absolute', () => {
  for (const home of ['', 'relative']) {
    assert.throws(() => writer({ZODCHI_HOME: home}), /absolute/);
  }
});

test('an invalid preset never falls back to the defaults', (t) => {
  const missing = selection();
  delete missing.review;
  const cases = [
    '{',
    'null',
    [],
    missing,
    {...selection(), extra: role('test-model-extra')},
    {...selection(), review: {...role('test-model'), extra: 'x'}},
    {...selection(), review: {...role('test-model'), provider: 'other'}},
    {...selection(), review: {...role('test-model'), effort: 'huge'}},
    {...selection(), review: role('test model')},
    {...selection(), review: role('--test-model')},
    {...selection(), review: role('test\u0007model')},
    {...selection(), review: role('test:model')},
    {...selection(), review: role('test/model')},
    {...selection(), review: role('a'.repeat(65))},
    {...selection(), review: role('opus')},
    {...selection(), review: role('Sonnet')},
    {...selection(), review: role('claude-test-model')},
  ];
  for (const content of cases) rejects(temporary(t, content));
});

test('a Claude model is rejected for codex in an explicit triplet', () => {
  const env = {Z3_PROVIDER: 'codex', Z3_MODEL: 'haiku', Z3_EFFORT: 'medium'};
  assert.throws(() => writer(env), /not supported/);
  assert.throws(() => selectionInfo(env), /not supported/);
  const claude = {Z3_PROVIDER: 'claude', Z3_MODEL: 'opus', Z3_EFFORT: 'high'};
  assert.deepEqual(writer(claude), {provider: 'claude', model: 'opus', effort: 'high'});
});

function installed(t) {
  const tool = temporary(t);
  const scripts = path.join(tool, 'scripts');
  fs.mkdirSync(scripts);
  for (const name of ['project-role.mjs', 'project-defaults.json']) {
    fs.copyFileSync(new URL(name, import.meta.url), path.join(scripts, name));
  }
  const project = temporary(t);
  fs.mkdirSync(path.join(project, '.git'));
  const nested = path.join(project, 'nested');
  fs.mkdirSync(nested);
  const script = pathToFileURL(path.join(scripts, 'project-role.mjs')).href;
  return {project, nested, script, home: temporary(t)};
}

function launch(script, cwd, home, extra = {}) {
  const code = `
    const module = await import(process.argv[1]);
    const run = (call) => {
      try { return call(); } catch (error) { return {error: error.message}; }
    };
    console.log(JSON.stringify([
      run(() => module.writer(process.env, 'plan')),
      run(() => module.selectionInfo(process.env)),
    ]));
  `;
  const clean = Object.fromEntries(Object.entries(process.env).filter(([name]) => !/^(ZODCHI_|Z3_)/i.test(name)));
  const child = spawnSync(process.execPath, ['--input-type=module', '-e', code, script], {
    cwd,
    env: {...clean, HOME: home, USERPROFILE: home, ...extra},
    encoding: 'utf8',
    shell: false,
    windowsHide: true,
    timeout: 30_000,
  });
  assert.equal(child.status, 0, child.stderr);
  return JSON.parse(child.stdout);
}

function refused(results, dir) {
  for (const result of results) {
    assert.match(result.error, /outside the repository/);
    assert.ok(!result.error.includes(dir));
  }
}

test('an installed CLI rejects a preset inside the target project', (t) => {
  const {project, nested, script, home} = installed(t);
  const local = path.join(project, '.zodchi');
  fs.mkdirSync(local);
  // Malformed on purpose: a "malformed" error would show that the file was read.
  fs.writeFileSync(path.join(local, FILE), '{');
  for (const cwd of [project, nested]) {
    refused(launch(script, cwd, home, {ZODCHI_HOME: local}), project);
  }
  const [plan, info] = launch(script, nested, home, {ZODCHI_HOME: temporary(t, selection())});
  assert.deepEqual(plan, selection().plan);
  assert.deepEqual(info, {source: 'personal', roles: selection()});
});

test('an installed CLI rejects a link that leads into the target project', (t) => {
  const {project, nested, script, home} = installed(t);
  fs.writeFileSync(path.join(nested, FILE), '{');
  const link = path.join(temporary(t), 'link');
  try {
    fs.symlinkSync(nested, link, process.platform === 'win32' ? 'junction' : 'dir');
  } catch {
    t.skip('symlinks are not available');
    return;
  }
  refused(launch(script, project, home, {ZODCHI_HOME: link}), project);
});

test('a home cwd without git keeps the personal preset', (t) => {
  const {script} = installed(t);
  const home = temporary(t);
  fs.mkdirSync(path.join(home, '.zodchi'));
  fs.writeFileSync(path.join(home, '.zodchi', FILE), JSON.stringify(selection()));
  const [plan, info] = launch(script, home, home);
  assert.deepEqual(plan, selection().plan);
  assert.deepEqual(info, {source: 'personal', roles: selection()});
});

test('a directory in place of the preset is rejected', (t) => {
  const dir = temporary(t);
  fs.mkdirSync(path.join(dir, FILE));
  rejects(dir);
});

test('a symlinked preset is rejected', (t) => {
  const target = path.join(temporary(t, selection()), FILE);
  const dir = temporary(t);
  try {
    fs.symlinkSync(target, path.join(dir, FILE), 'file');
  } catch {
    t.skip('symlinks are not available');
    return;
  }
  rejects(dir);
});
