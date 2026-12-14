import { test, before, after } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { fileURLToPath } from 'node:url';
import { syncSkill } from './project-skills.mjs';

// Офлайн-тесты жизненного цикла плагина: клиенты codex и claude заменены фейком.
const repo = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const OLD = '1.0.14';
const NEW = '1.0.15';
const PLUGIN = path.join('plugins', 'zodchi');
const NAMES = ['codex', 'claude'];
// Два настоящих каталога marketplace: сначала codex, затем claude.
const MARKETPLACES = [
  path.join('.agents', 'plugins', 'marketplace.json'),
  path.join('.claude-plugin', 'marketplace.json'),
];

let tmp;
let foreign;
let oldRoot;
let newRoot;
let siblingRoot;
let legacyLocal;

function makeRelease(version, marketplaces, directory = version) {
  const release = path.join(tmp, directory);
  for (const relative of [PLUGIN, ...marketplaces]) {
    const target = path.join(release, relative);
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.cpSync(path.join(repo, relative), target, { recursive: true });
  }
  for (const manifest of ['plugin.json', '.claude-plugin/plugin.json', '.codex-plugin/plugin.json']) {
    const file = path.join(release, PLUGIN, manifest);
    const data = JSON.parse(fs.readFileSync(file, 'utf8'));
    data.version = version;
    fs.writeFileSync(file, JSON.stringify(data, null, 2) + '\n');
  }
  return release;
}

before(() => {
  tmp = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-skills-')));
  foreign = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-foreign-')));
  for (const relative of MARKETPLACES) {
    const stat = fs.lstatSync(path.join(repo, relative), { throwIfNoEntry: false });
    assert.ok(stat?.isFile() && !stat.isSymbolicLink(), 'ожидаются два манифеста marketplace');
  }
  oldRoot = makeRelease(OLD, MARKETPLACES);
  newRoot = makeRelease(NEW, MARKETPLACES);

  // Соседний semver-каталог с чужим marketplace.
  siblingRoot = makeRelease('1.0.13', MARKETPLACES);
  fs.mkdirSync(path.join(siblingRoot, 'plugins', 'other'), { recursive: true });
  const [codexCatalog, claudeCatalog] = MARKETPLACES;
  const otherSources = [
    [codexCatalog, { source: 'local', path: './plugins/other' }],
    [claudeCatalog, './plugins/other'],
  ];
  for (const [relative, source] of otherSources) {
    const catalog = { name: 'other-local', plugins: [{ name: 'other', source }] };
    fs.writeFileSync(path.join(siblingRoot, relative), JSON.stringify(catalog, null, 2) + '\n');
  }

  // Legacy-корень не является semver-соседом нового релиза.
  legacyLocal = makeRelease(OLD, MARKETPLACES, path.join('legacy', 'zodchi-marketplace'));
});

after(() => {
  for (const directory of [tmp, foreign]) {
    if (directory) fs.rmSync(directory, { recursive: true, force: true });
  }
});

function readVersion(sourceDir, name) {
  const folder = name === 'codex' ? '.codex-plugin' : '.claude-plugin';
  return JSON.parse(fs.readFileSync(path.join(sourceDir, PLUGIN, folder, 'plugin.json'), 'utf8')).version;
}

function fakeClient({ name, source = null, plugin = null, failUpdate = false, failInstall = false, stale = null }) {
  const state = { source, plugin: plugin && { ...plugin }, stale: Boolean(stale) };
  const calls = [];
  const client = {
    calls,
    read() {
      return { source: state.source, plugin: state.plugin && { ...state.plugin } };
    },
    addSource(value) {
      calls.push(['addSource', value]);
      state.source = value;
    },
    removeSource() {
      calls.push(['removeSource']);
      state.source = null;
    },
    install() {
      calls.push(['install']);
      if (failInstall) throw new Error('fake install failure');
      state.plugin = { enabled: true, version: readVersion(state.source, name) };
    },
    update() {
      calls.push(['update']);
      if (failUpdate) throw new Error('fake update failure');
      state.plugin.version = readVersion(state.source, name);
      state.stale = stale === 'always';
    },
  };
  // matches есть только у клиента с проверкой кэша; его вызовы не записываются.
  if (stale) client.matches = (version) => state.plugin?.version === version && !state.stale;
  return client;
}

function run({ name, client, install, legacyRoot = oldRoot }) {
  const options = { name, root: newRoot, client, legacyRoot };
  if (install !== undefined) options.install = install;
  try {
    const result = syncSkill(options);
    return { result, error: result?.error };
  } catch (error) {
    return { result: undefined, error };
  }
}

const methods = (client) => client.calls.map(([method]) => method);

function assertSamePath(actual, expected) {
  assert.equal(typeof actual, 'string');
  assert.equal(fs.realpathSync.native(actual), fs.realpathSync.native(expected));
}

const oldPlugin = () => ({ enabled: true, version: OLD });

test('codex: включённый плагин старой версии перенаправляется на новый источник', () => {
  const client = fakeClient({ name: 'codex', source: oldRoot, plugin: oldPlugin() });
  const { error } = run({ name: 'codex', client });
  assert.ifError(error);
  const called = methods(client);
  const removed = called.indexOf('removeSource');
  const added = called.indexOf('addSource');
  assert.ok(removed >= 0 && added > removed && called.indexOf('update') > added);
  assert.ok(!called.includes('install'));
  assertSamePath(client.read().source, newRoot);
  assert.deepEqual(client.read().plugin, { enabled: true, version: NEW });
});

test('claude: включённый плагин старой версии обновляется без удаления источника', () => {
  const client = fakeClient({ name: 'claude', source: oldRoot, plugin: oldPlugin() });
  const { error } = run({ name: 'claude', client });
  assert.ifError(error);
  const called = methods(client);
  const added = called.indexOf('addSource');
  assert.ok(added >= 0 && called.indexOf('update') > added);
  assert.ok(!called.includes('removeSource'));
  assert.ok(!called.includes('install'));
  assertSamePath(client.read().source, newRoot);
  assert.deepEqual(client.read().plugin, { enabled: true, version: NEW });
});

test('codex: неудачная свежая установка удаляет только что добавленный источник, если исходного не было', () => {
  const client = fakeClient({ name: 'codex', failInstall: true });
  const { error } = run({ name: 'codex', client, install: true });
  assert.equal(error?.code, 'E_SYNC');
  assert.deepEqual(methods(client), ['addSource', 'install', 'removeSource']);
  assert.deepEqual(client.read(), { source: null, plugin: null });
});

for (const name of NAMES) {
  test(`${name}: автоматическая синхронизация не устанавливает отсутствующий плагин`, () => {
    for (const source of [null, oldRoot]) {
      const client = fakeClient({ name, source });
      run({ name, client });
      assert.ok(!methods(client).includes('install'));
      assert.equal(client.read().plugin, null);
    }
  });

  test(`${name}: автоматическая синхронизация не устанавливает и не включает отключённый плагин`, () => {
    const client = fakeClient({ name, source: oldRoot, plugin: { enabled: false, version: OLD } });
    run({ name, client });
    assert.ok(!methods(client).includes('install'));
    assert.equal(client.read().plugin.enabled, false);
  });

  test(`${name}: явная свежая установка регистрирует источник и устанавливает плагин`, () => {
    const client = fakeClient({ name });
    const { error } = run({ name, client, install: true });
    assert.ifError(error);
    const called = methods(client);
    const added = called.indexOf('addSource');
    assert.ok(added >= 0 && called.indexOf('install') > added);
    assert.ok(!called.includes('removeSource'));
    assertSamePath(client.read().source, newRoot);
    assert.deepEqual(client.read().plugin, { enabled: true, version: NEW });
  });

  test(`${name}: чужой источник отклоняется без изменений`, () => {
    const client = fakeClient({ name, source: foreign, plugin: oldPlugin() });
    const initial = client.read();
    const { error } = run({ name, client });
    assert.ok(error);
    assert.deepEqual(client.calls, []);
    assert.deepEqual(client.read(), initial);
  });

  test(`${name}: неудачное обновление возвращает ошибку и восстанавливает прежний источник`, () => {
    const client = fakeClient({ name, source: oldRoot, plugin: oldPlugin(), failUpdate: true });
    const { error } = run({ name, client });
    assert.ok(error);
    assert.ok(methods(client).includes('update'));
    assertSamePath(client.read().source, oldRoot);
    assert.deepEqual(client.read().plugin, oldPlugin());
  });

  test(`${name}: повторный запуск на текущей версии ничего не делает`, () => {
    const client = fakeClient({ name, source: newRoot, plugin: { enabled: true, version: NEW } });
    const initial = client.read();
    for (let attempt = 0; attempt < 2; attempt += 1) {
      const { error } = run({ name, client });
      assert.ifError(error);
      assert.deepEqual(client.calls, []);
      assert.deepEqual(client.read(), initial);
    }
  });

  test(`${name}: понижение версии отклоняется без изменений`, () => {
    const client = fakeClient({ name, source: oldRoot, plugin: { enabled: true, version: '1.0.16' } });
    const initial = client.read();
    const { error } = run({ name, client });
    assert.equal(error?.code, 'E_DOWNGRADE');
    assert.deepEqual(client.calls, []);
    assert.deepEqual(client.read(), initial);
  });

  test(`${name}: устаревший кэш при совпадающей версии обновляется`, () => {
    const client = fakeClient({ name, source: newRoot, plugin: { enabled: true, version: NEW }, stale: 'once' });
    const { result, error } = run({ name, client });
    assert.ifError(error);
    assert.equal(result.status, 'updated');
    assert.deepEqual(methods(client), ['update']);
    assertSamePath(client.read().source, newRoot);
    assert.deepEqual(client.read().plugin, { enabled: true, version: NEW });
    assert.equal(client.matches(NEW), true);
  });

  test(`${name}: кэш, оставшийся устаревшим после обновления, возвращает ошибку`, () => {
    const client = fakeClient({ name, source: newRoot, plugin: { enabled: true, version: NEW }, stale: 'always' });
    const { error } = run({ name, client });
    assert.equal(error?.code, 'E_VERIFY');
    assert.deepEqual(methods(client), ['update']);
    assertSamePath(client.read().source, newRoot);
    assert.equal(client.matches(NEW), false);
  });

  test(`${name}: чужой marketplace в соседнем semver-каталоге запрещён`, () => {
    const client = fakeClient({ name, source: siblingRoot, plugin: oldPlugin() });
    const initial = client.read();
    const { error } = run({ name, client });
    assert.equal(error?.code, 'E_FOREIGN_MARKETPLACE');
    assert.deepEqual(client.calls, []);
    assert.deepEqual(client.read(), initial);
  });

  test(`${name}: legacy-корень с local-каталогом поддерживается`, () => {
    const rejected = fakeClient({ name, source: legacyLocal, plugin: oldPlugin() });
    assert.equal(run({ name, client: rejected }).error?.code, 'E_FOREIGN_SOURCE');
    assert.deepEqual(rejected.calls, []);

    const client = fakeClient({ name, source: legacyLocal, plugin: oldPlugin() });
    const { result, error } = run({ name, client, legacyRoot: legacyLocal });
    assert.ifError(error);
    assert.equal(result.status, 'updated');
    const expected = name === 'codex' ? ['removeSource', 'addSource', 'update'] : ['addSource', 'update'];
    assert.deepEqual(methods(client), expected);
    assertSamePath(client.read().source, newRoot);
    assert.deepEqual(client.read().plugin, { enabled: true, version: NEW });
  });
}
