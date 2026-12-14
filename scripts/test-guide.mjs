// Офлайн-интеграционный тест `cycle.mjs project guide` на временных git-репозиториях.
import {test} from 'node:test';
import {firstTask} from './tool-first.mjs';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const DIR = path.dirname(fileURLToPath(import.meta.url));
const CYCLE = path.join(DIR, 'cycle.mjs');
const SOURCE_TOKEN = 'GUIDE_SOURCE_MARKER';
const PRESET_TOKEN = 'GUIDE_PRESET_MARKER';
const OVERRIDES = /^(GIT_|Z3_|ZODCHI_|FAKE_|(NODE_OPTIONS|NODE_TEST_CONTEXT|HOME|USERPROFILE|XDG_CONFIG_HOME|TEMP|TMP|TMPDIR)$)/i;

function pluginVersion() {
  const {version} = JSON.parse(fs.readFileSync(path.join(DIR, '../plugins/zodchi/plugin.json'), 'utf8'));
  assert.ok(typeof version === 'string' && version.length > 0);
  return version;
}

const VERSION = pluginVersion();

// Любой запуск кода проекта оставляет файл-маркер вне репозитория.
function project(marker) {
  return {
    'package.json': JSON.stringify({
      name: 'demo',
      type: 'module',
      scripts: Object.fromEntries(['preinstall', 'install', 'prepare', 'build', 'test', 'lint']
        .map(name => [name, 'node src/index.js'])),
    }),
    'src/index.js': `// ${SOURCE_TOKEN}\nimport fs from 'node:fs';\nfs.writeFileSync(${JSON.stringify(marker)}, 'x');\n`,
  };
}

const profile = name => JSON.stringify({
  version: 1,
  name,
  files: ['src/index.js'],
  checks: [{name: 'syntax-1', slot: 'test', argv: ['node', '--test', 'src/index.js'], timeoutMs: 60000}],
  tools: {test: 'node'},
}, null, 2) + '\n';

function temp(t) {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-guide-')));
  t.after(() => fs.rmSync(dir, {recursive: true, force: true, maxRetries: 5, retryDelay: 100}));
  return dir;
}

function write(root, files) {
  for (const [file, text] of Object.entries(files)) {
    const full = path.join(root, file);
    fs.mkdirSync(path.dirname(full), {recursive: true});
    fs.writeFileSync(full, text);
  }
}

function git(f, ...args) {
  const run = spawnSync('git', args, {
    cwd: f.root,
    env: {...f.env, GIT_CONFIG_NOSYSTEM: '1'},
    encoding: 'utf8',
    windowsHide: true,
    timeout: 60000,
  });
  assert.equal(run.status, 0, run.error?.message ?? run.stderr);
  return run.stdout.trim();
}

function fixture(t, files = {}) {
  const base = temp(t);
  const [root, home, tmp, input] = ['repo', 'home', 'tmp', 'input'].map(name => path.join(base, name));
  const zodchi = path.join(home, 'zodchi');
  for (const dir of [root, zodchi, tmp, input]) fs.mkdirSync(dir, {recursive: true});
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !OVERRIDES.test(key)));
  Object.assign(env, {
    HOME: home, USERPROFILE: home, XDG_CONFIG_HOME: home,
    TEMP: tmp, TMP: tmp, TMPDIR: tmp,
    ZODCHI_HOME: zodchi,
  });
  const marker = path.join(input, 'executed.txt');
  const f = {base, root, home, tmp, input, zodchi, env, marker};
  write(root, {...project(marker), ...files});
  git(f, 'init', '--quiet', '--template=');
  for (const [key, value] of [
    ['user.name', 'Guide Test'],
    ['user.email', ['guide', 'example.invalid'].join('@')],
    ['commit.gpgsign', 'false'],
    ['core.autocrlf', 'false'],
    ['core.hooksPath', '.git/no-hooks'],
  ]) git(f, 'config', '--local', key, value);
  git(f, 'add', '--all');
  git(f, 'commit', '--quiet', '-m', 'init');
  return f;
}

const hash = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

function snapshot(root, skip) {
  return fs.readdirSync(root, {recursive: true})
    .filter(file => file.split(path.sep)[0] !== skip)
    .sort()
    .map(file => {
      const full = path.join(root, file);
      return [file, fs.lstatSync(full).isFile() ? hash(full) : 'dir'];
    });
}

// Порядок полей важен: git status выполняется до хэширования индекса.
function state(f) {
  return {
    head: git(f, 'rev-parse', 'HEAD'),
    status: git(f, 'status', '--porcelain', '--untracked-files=all'),
    staged: git(f, 'diff', '--cached', '--name-only'),
    tree: snapshot(f.root, '.git'),
    index: hash(path.join(f.root, '.git', 'index')),
    home: snapshot(f.home),
  };
}

const isObject = value => value !== null && typeof value === 'object' && !Array.isArray(value);

function strings(value) {
  if (typeof value === 'string') return [value];
  return value !== null && typeof value === 'object' ? Object.values(value).flatMap(strings) : [];
}

function assertGuide(data) {
  assert.ok(isObject(data));
  assert.equal(data.version, VERSION);
  assert.equal(data.readOnly, true);
  assert.ok(isObject(data.preset));
  for (const key of ['source', 'roles']) assert.ok(Object.hasOwn(data.preset, key), `preset.${key}`);
  assert.ok(isObject(data.onboard));
  for (const key of ['status', 'profilePath', 'options', 'checks', 'missing', 'task']) {
    assert.ok(Object.hasOwn(data.onboard, key), `onboard.${key}`);
  }
  const {status, profilePath, options, checks, missing, task} = data.onboard;
  assert.equal(typeof status, 'string');
  assert.ok(profilePath === null || typeof profilePath === 'string');
  assert.ok(Array.isArray(options) && options.every(item => typeof item === 'string'));
  assert.ok(Array.isArray(checks));
  assert.ok(Array.isArray(missing));
  assert.ok(task === null || isObject(task));
  assert.ok(Array.isArray(data.history));
  assert.ok(typeof data.next === 'string' && data.next.length > 0);
  assert.ok(Object.hasOwn(data, 'commands'));
  for (const item of strings(data.commands)) {
    assert.match(item, /^\S+$/);
    assert.equal(path.isAbsolute(item), false, 'абсолютный путь в commands');
  }
}

const commandTokens = data => strings(data.commands);

function assertNoTransfer(data) {
  for (const token of commandTokens(data)) assert.doesNotMatch(token, /^--commit(=|$)/);
}

function assertNoLeak(out, f) {
  const fold = text => process.platform === 'win32' ? text.toLowerCase() : text;
  const haystack = fold(out);
  for (const raw of [SOURCE_TOKEN, PRESET_TOKEN, 'fs.writeFileSync(']) {
    assert.ok(!out.includes(raw), 'утечка: ' + raw);
  }
  for (const dir of [f.base, f.root, f.home, f.zodchi, f.tmp, f.input, os.tmpdir(), os.homedir()]) {
    for (const form of [dir, JSON.stringify(dir).slice(1, -1), dir.replaceAll('\\', '/')]) {
      assert.ok(!haystack.includes(fold(form)), 'в выводе есть абсолютный путь');
    }
  }
  assert.doesNotMatch(out, /(^|[\s"'])([A-Za-z]:[\\/]|\/(tmp|home|Users|var)\/)/);
}

function runGuide(f, ...args) {
  return spawnSync(process.execPath, [CYCLE, 'project', 'guide', ...args], {
    cwd: f.root,
    env: f.env,
    encoding: 'utf8',
    windowsHide: true,
    timeout: 120000,
  });
}

// Каждый запуск проверяет, что guide ничего не менял и не выполнял код проекта.
function guide(f, ...args) {
  const before = state(f);
  const child = runGuide(f, ...args);
  assert.equal(child.error, undefined);
  assert.equal(child.signal, null);
  assert.equal(child.status, 0, child.stderr);
  assert.deepEqual(state(f), before, 'guide изменил проект или home');
  assert.equal(before.staged, '');
  assert.equal(fs.existsSync(f.marker), false, 'guide выполнил код проекта');
  assert.equal(fs.existsSync(path.join(f.root, '.git', 'zodchi-project')), false);
  assertNoLeak(child.stdout + child.stderr, f);
  const data = JSON.parse(child.stdout);
  assertGuide(data);
  return data;
}

test('guide выбирает единственный отслеживаемый профиль', t => {
  const f = fixture(t, {'config/only.json': profile('only-profile')});
  const data = guide(f);
  assert.equal(data.onboard.status, 'selected');
  assert.equal(data.onboard.profilePath, 'config/only.json');
  assert.deepEqual(data.onboard.checks, ['syntax-1']);
  assert.ok(data.onboard.task?.title);
  assert.deepEqual(data.commands.onboard, ['onboard', 'config/only.json']);
});

test('guide при двух профилях просит выбор и принимает явный путь', t => {
  const f = fixture(t, {
    'config/first.json': profile('first-profile'),
    'config/second.json': profile('second-profile'),
  });
  const ambiguous = guide(f);
  assert.equal(ambiguous.onboard.status, 'choose');
  assert.equal(ambiguous.onboard.profilePath, null);
  assert.deepEqual([...ambiguous.onboard.options].sort(), ['config/first.json', 'config/second.json']);

  const chosen = guide(f, 'config/second.json');
  assert.equal(chosen.onboard.status, 'selected');
  assert.equal(chosen.onboard.profilePath, 'config/second.json');
});

test('guide без профиля даёт черновик и не сохраняет его', t => {
  const f = fixture(t);
  const data = guide(f);
  assert.equal(data.onboard.status, 'draft');
  assert.equal(data.onboard.profilePath, null);
  assert.equal(fs.existsSync(path.join(f.root, '.zodchi')), false);
});

test('guide учитывает личный пресет вне репозитория и не раскрывает его путь', t => {
  const f = fixture(t, {'config/only.json': profile('only-profile')});
  const plain = guide(f);
  const roles = path.join(f.zodchi, 'project-preset.json');
  const plan = {provider:'codex',model:'user-model',effort:'medium'};
  fs.writeFileSync(roles, JSON.stringify({...plain.preset.roles,plan}));
  const personal = guide(f);
  assert.equal(plain.preset.source, 'base');
  assert.equal(personal.preset.source, 'personal');
  assert.equal(personal.preset.roles.plan.model, 'user-model');
  assert.ok(personal.preset.roles !== null && typeof personal.preset.roles === 'object');
});

test('guide при сломанном личном пресете направляет к project preset и не даёт запуск', t => {
  const f = fixture(t, {'config/only.json': profile('only-profile')});
  const secret = 'guide-private-value';
  fs.writeFileSync(path.join(f.zodchi, 'project-preset.json'), `{"plan":{"model":"${PRESET_TOKEN}-${secret}"`);
  const data = guide(f);
  assert.match(data.next, /project preset/);
  assert.equal(data.onboard.runnable, false);
  assert.equal(data.commands.work, null);
  assert.ok(!JSON.stringify(data).includes(secret), 'утечка значения личного пресета');
  assertNoTransfer(data);
});

test('guide при выборе профиля и черновике не предлагает запуск и перенос', t => {
  const ambiguous = guide(fixture(t, {
    'config/first.json': profile('first-profile'),
    'config/second.json': profile('second-profile'),
  }));
  const draft = guide(fixture(t));
  for (const [data, status] of [[ambiguous, 'choose'], [draft, 'draft']]) {
    assert.equal(data.onboard.status, status);
    assert.equal(data.onboard.runnable, false);
    assert.equal(data.commands.work, null);
    assertNoTransfer(data);
  }
});

test('guide с годным профилем предлагает проверки без переноса и объясняет его правила', t => {
  const f = fixture(t, {'config/only.json': profile('only-profile')});
  const data = guide(f);
  assert.equal(data.onboard.status, 'selected');
  assert.equal(data.onboard.runnable, true);
  assert.notEqual(data.commands.work, null);
  const work = strings(data.commands.work);
  for (const flag of ['--prove', '--regression']) assert.ok(work.includes(flag), 'нет ' + flag);
  assertNoTransfer(data);
  assert.ok(isObject(data.rules));
  assert.equal(typeof data.rules.transfer, 'string');
  assert.match(data.rules.transfer, /--commit/);
  assert.match(data.rules.transfer, /отдельной команде ведущего/);
  assert.equal(typeof data.rules.proof, 'string');
  assert.match(data.rules.proof, /--prove/);
  assert.match(data.rules.proof, /--regression/);
  assert.equal(data.readOnly, true);
});

test('guide отклоняет неверные аргументы без утечки ввода и побочных эффектов', t => {
  const f = fixture(t, {'config/only.json': profile('only-profile')});
  const token = 'GUIDE_ARG_MARKER';
  for (const args of [['--' + token], ['-x' + token], [''], ['config/only.json', token]]) {
    const before = state(f);
    const child = runGuide(f, ...args);
    assert.equal(child.error, undefined);
    assert.equal(child.signal, null);
    assert.equal(typeof child.status, 'number');
    assert.notEqual(child.status, 0);
    const out = child.stdout + child.stderr;
    assert.ok(!out.includes(token), 'утечка аргумента');
    assertNoLeak(out, f);
    assert.deepEqual(state(f), before, 'guide изменил проект или home');
    assert.equal(fs.existsSync(f.marker), false, 'guide выполнил код проекта');
    assert.equal(fs.existsSync(path.join(f.root, '.git', 'zodchi-project')), false);
  }
});

test('guide describes scripted checks without claiming coverage', () => {
  const why = argv => firstTask({
    version: 1, name: 'example', files: ['src/module.js'],
    checks: [{name: 'accept', argv, timeoutMs: 30000}],
  }, {ready: true}).why;
  for(const file of ['checks/routes.mjs', 'tests/пример.js']) {
    const message = why(['node', file]);
    assert.doesNotMatch(message, /Тестов в профиле нет|вручную|есть запуск тестов/);
    assert.match(message, /скрипт/iu);
    assert.match(message, /покрыт/iu);
  }
  assert.match(why(['node', '--test']), /запуск тестов/);
  assert.match(why(['node', '--check', 'src/module.js']), /синтаксис/);
});

test('guide в черновике отдаёт предложенный профиль со связанными JS-тестами и не сохраняет его', t => {
  const check = "import assert from 'node:assert/strict'\nimport { fly } from '../src/flight.js'\n";
  const f = fixture(t, {
    'package.json': JSON.stringify({
      name: 'demo',
      type: 'module',
      scripts: {test: 'node checks/routes.mjs && node checks/physics.mjs'},
    }),
    // Импорт index.js: любой запуск этого кода оставит маркер, который проверяет guide().
    'src/flight.js': "import './index.js';\nexport function fly(speed) { return speed > 0; }\n",
    'checks/routes.mjs': check,
    'checks/physics.mjs': check,
  });
  const data = guide(f);
  assert.equal(data.onboard.status, 'draft');
  assert.equal(data.onboard.profilePath, null);
  assert.equal(data.onboard.runnable, false);
  assert.equal(data.commands.work, null);
  assertNoTransfer(data);
  assert.equal(data.onboard.saveAs, '.zodchi/profiles/javascript-root.json');
  assert.equal(path.isAbsolute(data.onboard.saveAs), false);

  const suggested = data.onboard.suggestedProfile;
  assert.ok(isObject(suggested), 'нет onboard.suggestedProfile');
  assert.equal(suggested.version, 1);
  assert.equal(suggested.name, 'javascript-root');
  assert.ok(Array.isArray(suggested.files) && suggested.files.length > 0);
  assert.ok(Array.isArray(suggested.checks));
  assert.ok(isObject(suggested.tools));
  for (const file of strings(suggested.files)) assert.equal(path.isAbsolute(file), false);
  assert.deepEqual(suggested.checks.filter(item => /^linked-/.test(item.name)), [
    {name: 'linked-1', argv: ['node', 'checks/routes.mjs'], timeoutMs: 120000},
    {name: 'linked-2', argv: ['node', 'checks/physics.mjs'], timeoutMs: 120000},
  ]);

  const names = suggested.checks.map(item => item.name);
  for (const name of ['linked-1', 'linked-2']) {
    assert.ok(names.includes(name), 'нет в suggestedProfile.checks: ' + name);
    assert.ok(data.onboard.checks.includes(name), 'нет в onboard.checks: ' + name);
  }
  for (const name of data.onboard.checks) assert.ok(names.includes(name), 'лишняя проверка: ' + name);

  assert.equal(fs.existsSync(path.join(f.root, '.zodchi')), false);
  assert.equal(fs.existsSync(path.join(f.root, data.onboard.saveAs)), false);
  assert.equal(fs.existsSync(f.marker), false);
  // Simulate an owner approving the draft verbatim. It must be a working profile.
  write(f.root, {[data.onboard.saveAs]:JSON.stringify(suggested)});
  git(f, 'add', '--', data.onboard.saveAs);
  git(f, 'commit', '-q', '-m', 'Register fixture profile');
  const ready = guide(f);
  assert.equal(ready.onboard.status, 'selected');
  assert.equal(ready.onboard.runnable, true);
  assert.deepEqual(ready.onboard.checks, names);
});
