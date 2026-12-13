import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {required, classify, inspect} from './tool-doctor.mjs';
import {catalog} from './tool-catalog.mjs';
import {entry as scriptEntry} from './tool-entry.mjs';

const UNAVAILABLE = new Set(['missing', 'broken', 'old']);
const OVERRIDES = {
  claude: 'ZODCHI_CLAUDE_BIN',
  codex: 'ZODCHI_CODEX_BIN',
  eslint: 'ZODCHI_TOOL_ESLINT',
  'bsl-language-server': 'ZODCHI_TOOL_BSL_LANGUAGE_SERVER'
};

const absolute = value => path.isAbsolute(value) &&
  (process.platform !== 'win32' || path.parse(value).root.length > 1);

function real(value) {
  try { return fs.realpathSync.native(value); } catch { return path.resolve(value); }
}

function within(parent, child) {
  const rel = path.relative(parent, child);
  return !path.isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + path.sep);
}

function inProject(value) {
  const cwd = real(process.cwd()), target = real(value);
  // Домашний каталог и корень диска не считаются проектом, как и в tool-doctor.
  const broad = path.dirname(cwd) === cwd || within(cwd, real(os.homedir()));
  return broad ? path.relative(cwd, target) === '' : within(cwd, target);
}

const unsafeDir = dir => !absolute(dir) || inProject(dir);
const unsafeFile = file => inProject(path.dirname(file)) || inProject(path.dirname(real(file)));

function unsafeReason(id, dirs) {
  // inspect создаёт временный каталог: он не должен оказаться в проекте.
  if (unsafeDir(os.tmpdir())) return 'Укажите в TEMP, TMP или TMPDIR абсолютный путь вне проекта';

  const key = Object.hasOwn(OVERRIDES, id) ? OVERRIDES[id] : null;
  const explicit = key ? process.env[key] : undefined;
  if (explicit && (!absolute(explicit) || unsafeFile(explicit))) {
    return 'Укажите в ' + key + ' абсолютный путь вне проекта';
  }

  if (catalog[id].group === 'rust') {
    for (const name of ['CARGO_HOME', 'RUSTUP_HOME']) {
      if (process.env[name] && unsafeDir(process.env[name])) {
        return 'Укажите в ' + name + ' абсолютный путь вне проекта';
      }
    }
    if (/[\\/]/.test(process.env.RUSTUP_TOOLCHAIN ?? '')) {
      return 'Укажите в RUSTUP_TOOLCHAIN имя набора инструментов, а не путь';
    }
  }

  // cargo сам запускает cargo-clippy, поэтому проверяем и этот файл.
  if (id === 'clippy') {
    const cargoHome = process.env.CARGO_HOME || path.join(os.homedir(), '.cargo');
    const file = process.platform === 'win32' ? 'cargo-clippy.exe' : 'cargo-clippy';
    const found = [path.join(cargoHome, 'bin'), ...dirs].map(dir => path.join(dir, file));
    if (found.some(candidate => fs.existsSync(candidate) && unsafeFile(candidate))) {
      return 'Уберите ссылку cargo-clippy, ведущую в проект';
    }
  }

  if (id !== 'claude' && id !== 'codex') {
    try {
      const script = scriptEntry(id, dirs);
      if (script && [script.file, ...(script.prefix ?? [])].filter(absolute).some(unsafeFile)) {
        return 'Точка входа находится в проекте. Используйте установку вне проекта';
      }
    } catch {
      return 'Не удалось безопасно определить точку входа, проверьте установку';
    }
  }
  return null;
}

const unresolved = (id, state, hint) => ({id, state, version: null, hint, install: null});

export function kit(profile) {
  const ids = required(profile);
  // inspect independently excludes project paths. Never change the caller's PATH.
  const dirs = (process.env.PATH ?? '').split(path.delimiter).filter(dir => !unsafeDir(dir));
  const known = new Map();
  const safe = [];
  for (const id of ids) {
    if (!Object.hasOwn(catalog, id)) {
      known.set(id, unresolved(id, 'missing',
        'Инструмента нет в доверенном каталоге, он не проверялся и не запускался'));
      continue;
    }
    const reason = unsafeReason(id, dirs);
    if (reason) known.set(id, unresolved(id, 'broken', reason));
    else safe.push(id);
  }
  for (const row of inspect(safe)) known.set(row.id, row);
  const rows = classify(profile, undefined, ids.map(id => known.get(id)));

  // missing содержит все недоступные инструменты: missing, broken и old.
  const missing = rows.filter(row => UNAVAILABLE.has(row.state)).map(row => row.id);
  return {
    ready: missing.length === 0,
    tools: rows.map(({id, state, version, hint, install}) => ({id, state, version, hint, install})),
    slots: Object.fromEntries(Object.entries(profile.tools ?? {}).filter(([, id]) => ids.includes(id))),
    missing
  };
}
