import test, { after } from 'node:test';
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, sep } from 'node:path';
import { readProfile } from './project-profile.mjs';
import { drafts } from './tool-drafts.mjs';
import { recommend } from './tool-recommend.mjs';
import { validateSlots } from './tool-slots.mjs';

const base = realpathSync.native(mkdtempSync(join(tmpdir(), 'zodchi-recommend-')));
const globalConfig = join(base, 'gitconfig');
writeFileSync(globalConfig, '');
for (const key of ['GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE', 'GIT_COMMON_DIR']) delete process.env[key];
Object.assign(process.env, {
  GIT_CEILING_DIRECTORIES: base,
  GIT_CONFIG_GLOBAL: globalConfig,
  GIT_CONFIG_NOSYSTEM: '1',
});
after(() => rmSync(base, { recursive: true, force: true, maxRetries: 3 }));

const FILES = {
  rust: ['Cargo.toml', 'Cargo.lock', 'src/main.rs'],
  typescript: ['package.json', 'tsconfig.json', 'src/index.ts'],
  javascript: ['package.json', 'src/index.js'],
  unity: ['Assets/Game.cs', 'Packages/manifest.json', 'ProjectSettings/ProjectVersion.txt'],
  dotnet: ['App.csproj', 'Program.cs'],
  bsl: ['Configuration.xml', 'src/CommonModules/Sample/Ext/Module.bsl'],
};

const git = (root, ...args) => execFileSync('git', args, { cwd: root, encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] });

function write(root, path, content) {
  const full = join(root, path);
  mkdirSync(dirname(full), { recursive: true });
  writeFileSync(full, content);
}

function content(path) {
  if (path.endsWith('.json')) return '{}\n';
  if (path === 'Cargo.toml') return '[package]\nname = \'fixture\'\nversion = \'0.1.0\'\n';
  return '// fixture\n';
}

function project(files) {
  const root = mkdtempSync(join(base, 'project-'));
  for (const path of files) write(root, path, content(path));
  return root;
}

function init(root) {
  git(root, 'init', '--quiet');
  git(root, 'config', '--local', 'user.name', 'Fixture');
  git(root, 'config', '--local', 'user.email', 'fixture.invalid');
}

function commit(root) {
  git(root, 'add', '--all');
  git(root, 'commit', '--quiet', '-m', 'fixture');
}

function draft(kind) {
  const found = drafts(FILES[kind]).find((item) => item.kind === kind);
  assert.ok(found, `missing ${kind} draft`);
  return structuredClone(found);
}

const addProfile = (root, path, profile) => write(root, path, `${JSON.stringify(profile, null, 2)}\n`);

function snapshot(root) {
  const worktree = readdirSync(root, { recursive: true })
    .map(String)
    .filter((path) => path !== '.git' && !path.startsWith(`.git${sep}`))
    .sort()
    .map((path) => {
      const full = join(root, path);
      return [path, statSync(full).isFile() ? readFileSync(full).toString('base64') : null];
    });
  if (!existsSync(join(root, '.git'))) return { worktree };
  return {
    worktree,
    index: git(root, 'ls-files', '--stage'),
    refs: git(root, 'for-each-ref'),
    status: git(root, '--no-optional-locks', 'status', '--porcelain=v1', '--untracked-files=all'),
  };
}

function inspect(root) {
  const before = snapshot(root);
  const result = recommend(root);
  assert.equal(result.then, undefined);
  assert.deepEqual(recommend(root), result);
  assert.deepEqual(snapshot(root), before);
  assert.ok(['selected', 'choose', 'draft', 'unknown'].includes(result.status));
  assert.ok(Array.isArray(result.candidates));
  assert.ok(Array.isArray(result.drafts));
  assert.ok(Array.isArray(result.notes) && result.notes.every((note) => typeof note === 'string'));
  return result;
}

function assertSelected(result, path) {
  assert.equal(result.status, 'selected');
  assert.equal(result.candidates.length, 1);
  const [candidate] = result.candidates;
  assert.equal(candidate.path, path);
  assert.equal(typeof candidate.score, 'number');
  assert.ok([candidate.path, candidate.name].includes(result.selected));
}

function assertNothingSelected(result) {
  assert.ok(['draft', 'unknown'].includes(result.status));
  assert.equal(result.selected, null);
  assert.ok(result.notes.length > 0);
}

test('directory without a repository is reported and left untouched', () => {
  const root = project(FILES.rust);
  assertNothingSelected(inspect(root));
  assert.equal(existsSync(join(root, '.git')), false);
});

test('repository before the first commit is reported and left untouched', () => {
  const root = project(FILES.rust);
  init(root);
  assertNothingSelected(inspect(root));
});

function inspectUncommitted(files) {
  const root = project(files);
  init(root);
  const result = inspect(root);
  assert.equal(result.status, 'unknown');
  assert.equal(result.selected, null);
  assert.deepEqual(result.candidates, []);
  assert.deepEqual(result.drafts, []);
  assert.ok(result.notes.some((note) => note.includes('Сделайте первый коммит')));
  assert.equal(git(root, 'ls-files', '--stage'), '');
  return result;
}

for (const [kind, files] of Object.entries(FILES)) {
  test(`${kind} kind is tentative before the first commit`, () => {
    assert.deepEqual(inspectUncommitted(files).tentativeKinds, [kind]);
  });
}

test('generated solution files do not add dotnet to a Unity project', () => {
  const result = inspectUncommitted([...FILES.unity, 'Game.sln', 'Assembly-CSharp.csproj']);
  assert.deepEqual(result.tentativeKinds, ['unity']);
});

test('nested files and directories named as markers give no tentative kind', () => {
  const result = inspectUncommitted([
    'Assets/readme.txt',
    'Cargo.toml/readme.txt',
    'sub/App.csproj',
    'sub/Configuration.xml',
    'sub/package.json',
    'sub/tsconfig.json',
  ]);
  assert.deepEqual(result.tentativeKinds, []);
  assert.equal(result.notes.length, 1);
});

test('BSL draft keeps Cyrillic paths with spaces and is a readable profile', () => {
  const paths = ['CommonModules/ОбменЭДО/Ext/Module.bsl', 'Документы и отчёты/Реализация Товаров.bsl'];
  const root = project(paths);
  init(root);
  commit(root);
  const result = inspect(root);
  assert.equal(result.status, 'draft');
  const found = result.drafts.find((item) => item.kind === 'bsl');
  assert.ok(found, 'missing bsl draft');
  assert.deepEqual([...found.profile.files].sort(), [...paths].sort());
  addProfile(root, '.zodchi/profile.json', found.profile);
  commit(root);
  assert.deepEqual(readProfile(root, '.zodchi/profile.json').files, found.profile.files);
});

test('.NET draft leaves out test sources with Cyrillic and capitalised names', () => {
  const found = drafts([
    'App.csproj',
    'Заказ.cs',
    'ЗаказTests.cs',
    'ЭДОTests.cs',
    'HTTPTests.cs',
    'ЗаказTests/Помощник.cs',
    'ЭДОTests/Помощник.cs',
  ]).find((item) => item.kind === 'dotnet');
  assert.ok(found, 'missing dotnet draft');
  assert.deepEqual(found.profile.files, ['Заказ.cs']);
});

// Returns the test hint of the root JavaScript draft for a committed fixture.
function testHint(script, files) {
  const root = project([]);
  write(root, 'package.json', `${JSON.stringify({ scripts: { test: script } })}\n`);
  for (const [path, body] of Object.entries(files)) write(root, path, body);
  init(root);
  commit(root);
  return inspect(root).drafts.find((item) => item.profile.name === 'javascript-root')?.testHint;
}

test('test hint finds a test script and a source with Cyrillic names', () => {
  const hint = testHint('node tests/Заказ.js', {
    'src/Заказ.js': 'export const total = 1;\n',
    'tests/Заказ.js': "import assert from 'node:assert';\nimport { total } from '../src/Заказ.js';\n",
  });
  assert.equal(hint?.file, 'src/Заказ.js');
});

test('test hint ranks a Cyrillic source by its imported names', () => {
  const hint = testHint('node tests/Заказ.js && node tests/other.js', {
    'src/Заказ.js': 'export const total = 1;\nexport const count = 2;\n',
    'src/other.js': 'export const other = 1;\n',
    'tests/Заказ.js': "import assert from 'node:assert';\nimport { total, count } from '../src/Заказ.js';\n",
    'tests/other.js': "import assert from 'node:assert';\nimport { other } from '../src/other.js';\n",
  });
  assert.equal(hint?.file, 'src/Заказ.js');
});

test('single tracked profile is selected and an untracked one is ignored', () => {
  const root = project(FILES.rust);
  init(root);
  const { profile } = draft('rust');
  addProfile(root, '.zodchi/profile.json', profile);
  commit(root);
  addProfile(root, '.zodchi/profiles/untracked.json', profile);
  assertSelected(inspect(root), '.zodchi/profile.json');
});

test('several tracked profiles require a choice', () => {
  const root = project(FILES.rust);
  init(root);
  const { profile } = draft('rust');
  const paths = ['.zodchi/profiles/a.json', '.zodchi/profiles/b.json'];
  for (const path of paths) addProfile(root, path, profile);
  commit(root);
  const result = inspect(root);
  assert.equal(result.status, 'choose');
  assert.equal(result.selected, null);
  assert.deepEqual(result.candidates.map((item) => item.path).sort(), paths);
});

test('dirty worktree keeps its changes', () => {
  const root = project(FILES.rust);
  init(root);
  addProfile(root, '.zodchi/profile.json', draft('rust').profile);
  commit(root);
  write(root, 'src/main.rs', '// changed\n');
  write(root, 'notes.txt', 'untracked\n');
  assertSelected(inspect(root), '.zodchi/profile.json');
});

test('profile commands are never executed', () => {
  const root = project(FILES.rust);
  init(root);
  write(root, 'marker.mjs', 'import { writeFileSync } from \'node:fs\';\nwriteFileSync(\'ran.txt\', \'ran\');\n');
  const { profile } = draft('rust');
  const check = { ...profile.checks[0], name: 'marker', argv: ['node', 'marker.mjs'] };
  delete check.slot;
  delete profile.tools;
  profile.checks = [check];
  addProfile(root, '.zodchi/profile.json', profile);
  commit(root);
  assertSelected(inspect(root), '.zodchi/profile.json');
  assert.equal(existsSync(join(root, 'ran.txt')), false);
});

for (const [kind, files] of Object.entries(FILES)) {
  test(`${kind} draft has valid slot bindings and is a readable profile`, () => {
    assert.deepEqual(drafts([...files].reverse()), drafts(files));
    const { profile, notes } = draft(kind);
    assert.ok(Array.isArray(notes) && notes.every((note) => typeof note === 'string'));
    assert.equal(profile.version, 1);
    assert.ok(Array.isArray(profile.checks));
    assert.doesNotThrow(() => validateSlots(profile));
    if (kind === 'unity') {
      for (const check of profile.checks) assert.doesNotMatch(String(check.argv?.[0]), /unity/i);
    }
    const root = project(files);
    init(root);
    addProfile(root, '.zodchi/profile.json', profile);
    commit(root);
    assertSelected(inspect(root), '.zodchi/profile.json');
  });
}
