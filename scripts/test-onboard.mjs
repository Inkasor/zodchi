// Интеграционные тесты `tools.mjs onboard`: только временные git-репозитории, без зависимостей.
import {test} from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {createHash} from 'node:crypto';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import {anchor} from './tool-anchor.mjs';
import {kit} from './tool-kit.mjs';

const CLI = fileURLToPath(new URL('./tools.mjs', import.meta.url));
const ENV = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^GIT_/i.test(key)));
const SENTINEL = "import fs from 'node:fs';\nfs.writeFileSync('executed.txt', 'x');\n";
const NODE_PROJECT = {
  'package.json': JSON.stringify({
    name: 'demo',
    type: 'module',
    scripts: Object.fromEntries(['preinstall', 'install', 'prepare', 'build', 'test', 'lint']
      .map(name => [name, 'node src/index.js'])),
  }),
  'src/index.js': SENTINEL,
};

const profile = name => JSON.stringify({
  version: 1,
  name,
  files: ['src/index.js'],
  checks: [{name: 'syntax-1', slot: 'build', argv: ['node', '--check', 'src/index.js'], timeoutMs: 60000}],
  tools: {build: 'node'},
}, null, 2) + '\n';

function temp(t) {
  const dir = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'onboard-test-')));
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

function git(root, ...args) {
  const run = spawnSync('git', args, {
    cwd: root,
    env: {...ENV, GIT_CONFIG_NOSYSTEM: '1'},
    encoding: 'utf8',
    windowsHide: true,
    timeout: 60000,
  });
  assert.equal(run.status, 0, run.error?.message ?? run.stderr);
}

function repo(t, files, {commit = true} = {}) {
  const root = temp(t);
  git(root, 'init', '--quiet', '--template=');
  for (const [key, value] of [
    ['user.name', 'Onboard Test'],
    ['user.email', ['onboard','example.invalid'].join('@')],
    ['commit.gpgsign', 'false'],
    ['core.autocrlf', 'false'],
    ['core.hooksPath', '.git/no-hooks'],
  ]) git(root, 'config', '--local', key, value);
  write(root, files);
  if (commit) {
    git(root, 'add', '--all');
    git(root, 'commit', '--quiet', '-m', 'init');
  }
  return root;
}

function snapshot(root) {
  return fs.readdirSync(root, {recursive: true}).sort().map(file => {
    const full = path.join(root, file);
    const stat = fs.lstatSync(full);
    return [file, stat.isFile() ? createHash('sha256').update(fs.readFileSync(full)).digest('hex') : 'dir'];
  });
}

// Каждый запуск заодно проверяет, что в каталоге проекта ничего не изменилось.
function run(root, ...choice) {
  const before = snapshot(root);
  const child = spawnSync(process.execPath, [CLI, 'onboard', ...choice], {
    cwd: root,
    env: ENV,
    encoding: 'utf8',
    windowsHide: true,
    timeout: 120000,
  });
  assert.equal(child.error, undefined);
  assert.deepEqual(snapshot(root), before, 'onboard изменил проект или выполнил его код');
  return child;
}

function onboard(root, status, ...choice) {
  const child = run(root, ...choice);
  assert.equal(child.status, 0, child.stderr);
  const data = JSON.parse(child.stdout);
  assert.equal(data.command, 'onboard');
  assert.equal(data.status, status);
  assert.equal(typeof data.profile, 'object');
  assert.ok(Array.isArray(data.options) && data.options.every(item => typeof item === 'string'));
  for (const [field, keys] of [
    ['kit', ['tools', 'ready', 'missing']],
    ['task', ['title', 'files', 'checks', 'success', 'next']],
  ]) {
    assert.equal(typeof data[field], 'object', field);
    if (data[field] !== null) {
      for (const key of keys) assert.ok(Object.hasOwn(data[field], key), `${field}.${key}`);
    }
  }
  return data;
}

test('onboard prioritizes direct test imports without enabling or executing package scripts', t => {
  const root = repo(t, {
    ...NODE_PROJECT,
    'package.json': JSON.stringify({scripts:{test:'node checks/one.mjs && node checks/two.mjs && node checks/bad.mjs; echo unsafe'}}),
    ...Object.fromEntries(Array.from({length:10},(_,i)=>['src/a'+i+'.js',SENTINEL])),
    'src/zoom.js': SENTINEL,
    ...Object.fromEntries(['one','two','bad'].map(name=>['checks/'+name+'.mjs',
      "import assert from 'node:assert/strict'\nimport { zoom } from '../src/zoom.js'\n"+SENTINEL])),
  });
  const data = onboard(root,'draft');
  assert.deepEqual(data.task.testHint,{file:'src/zoom.js',tests:['checks/one.mjs','checks/two.mjs'],executed:false});
  assert.deepEqual(data.profile.files,['src/zoom.js']);
  assert.deepEqual(data.profile.checks.map(c=>c.argv),[['node','--check','src/zoom.js']]);
  assert.deepEqual(data.suggestedProfile, {...data.profile, checks:[
    ...data.profile.checks,
    {name:'linked-1',argv:['node','checks/one.mjs'],timeoutMs:120000},
    {name:'linked-2',argv:['node','checks/two.mjs'],timeoutMs:120000}
  ]});
});

test('Node-проект без профиля получает черновик', t => {
  const data = onboard(repo(t, NODE_PROJECT), 'draft');
  assert.notEqual(data.profile, null);
  assert.equal(data.suggestedProfile, undefined);
  assert.match(JSON.stringify(data.profile), /javascript-root/);
});

test('каталог без git даёт unknown', t => {
  const root = temp(t);
  write(root, NODE_PROJECT);
  assert.equal(onboard(root, 'unknown').profile, null);
});

test('репозиторий без коммита даёт unknown', t => {
  assert.equal(onboard(repo(t, NODE_PROJECT, {commit: false}), 'unknown').profile, null);
});

test('единственный чистый отслеживаемый профиль выбирается', t => {
  const root = repo(t, {...NODE_PROJECT, 'config/only.json': profile('only-profile')});
  const data = onboard(root, 'selected');
  assert.notEqual(data.profile, null);
  assert.match(JSON.stringify(data.profile), /only-profile/);
});

test('при двух профилях нужен выбор, явный путь его делает', t => {
  const root = repo(t, {
    ...NODE_PROJECT,
    'config/first.json': profile('first-profile'),
    'config/second.json': profile('second-profile'),
  });
  const ambiguous = onboard(root, 'choose');
  assert.equal(ambiguous.profile, null);
  assert.equal(ambiguous.options.length, 2);
  assert.deepEqual(ambiguous.alternatives.map(item => item.choice), ambiguous.options);
  assert.ok(ambiguous.alternatives.every(item => item.tools.includes('node') && item.task));

  const chosen = onboard(root, 'selected', 'config/second.json');
  assert.notEqual(chosen.profile, null);
  assert.match(JSON.stringify(chosen.profile), /second-profile/);
});

test('недопустимый выбор завершается с ошибкой', t => {
  const root = repo(t, {...NODE_PROJECT, 'config/only.json': profile('only-profile')});
  for (const choice of ['config/missing.json', '../outside.json']) {
    const child = run(root, choice);
    assert.equal(typeof child.status, 'number');
    assert.notEqual(child.status, 0, choice);
  }
});

test('задача привязана к условию в исходнике, код проекта не запускается', t => {
  const root = repo(t, {...NODE_PROJECT, 'src/index.js': SENTINEL +
    '// export function fake(n) {return n>20}\nexport function delivery(total) { return total >= 5000 ? 0 : 300; }\n'});
  const data = onboard(root, 'draft');
  assert.equal(data.task.anchor.symbol, 'delivery');
  assert.equal(data.task.anchor.line, 4);
  assert.match(data.task.why, /4999, 5000, 5001/);
  assert.match(data.task.why, /синтаксис/);
  assert.deepEqual(data.task.files, ['src/index.js']);
  assert.ok(data.kit.tools.some(tool => tool.id === 'node'));
});

test('изменённый профиль не принимается даже при явном выборе', t => {
  const root = repo(t, {...NODE_PROJECT, 'config/one.json': profile('one')});
  write(root, {'config/one.json':profile('changed')});
  assert.deepEqual(onboard(root, 'choose').options, []);
  assert.equal(run(root, 'config/one.json').status, 1);
});

test('подсказка учитывает стрелочные функции и пропускает закрытые файлы', t => {
  const dir = temp(t);
  write(dir, {'secret.js':'export function leak(n){return n>4}', 'main.js':'export const delivery = total => total >= 5000 ? 0 : 300;'});
  const spot = anchor(dir,{files:['secret.js','../other.js','main.js']});
  assert.equal(spot.symbol,'delivery');
  assert.match(spot.example,/4999, 5000, 5001/);
});

test('неизвестная команда не запускается и не считается установленной', () => {
  const result = kit({checks:[{argv:['unlisted-local-check']}]});
  assert.equal(result.ready,false);
  assert.ok(result.missing.includes('unlisted-local-check'));
});
