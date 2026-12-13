import { spawnSync } from 'node:child_process';
import { accessSync, constants, lstatSync, mkdtempSync, realpathSync, rmSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { delimiter, extname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { catalog } from './tool-catalog.mjs';
import { inspect } from './tool-doctor.mjs';

const windows = process.platform === 'win32';

// Allowlist only, so tokens and other secrets never reach the package manager
const forwarded = [
  'SystemRoot', 'SystemDrive', 'windir', 'ComSpec', 'PATHEXT', 'TEMP', 'TMP', 'TMPDIR',
  'HOME', 'USERPROFILE', 'HOMEDRIVE', 'HOMEPATH', 'APPDATA', 'LOCALAPPDATA', 'ProgramData',
  'ProgramFiles', 'ProgramFiles(x86)', 'ProgramW6432', 'PROCESSOR_ARCHITECTURE',
  'NUMBER_OF_PROCESSORS', 'CARGO_HOME', 'RUSTUP_HOME', 'LANG'
];

function real(path) {
  try {
    return realpathSync(path);
  } catch {
    return resolve(path);
  }
}

function inside(base, target) {
  const rel = relative(base, target);
  return rel === '' || (rel !== '..' && !rel.startsWith(`..${sep}`) && !isAbsolute(rel));
}

function trustedDirs(cwd) {
  return (process.env.PATH ?? '')
    .split(delimiter)
    .map((entry) => entry.replace(/^"(.*)"$/, '$1'))
    .filter((entry) => (windows ? /^[a-z]:[\\/]/i.test(entry) : isAbsolute(entry)))
    .filter((entry) => !inside(cwd, real(entry)));
}

function fileName(name) {
  if (/[\\/:]/.test(name)) return null;
  if (!windows) return name;
  const extension = extname(name).toLowerCase();
  if (extension === '') return `${name}.exe`;
  return extension === '.exe' || extension === '.com' ? name : null;
}

function usable(candidate, cwd) {
  try {
    const entry = lstatSync(candidate);
    if (!entry.isFile() && !entry.isSymbolicLink()) return false;
    let target;
    try {
      target = realpathSync(candidate);
    } catch {
      // Windows app execution aliases are links that cannot always be resolved
      return windows && entry.isSymbolicLink();
    }
    if (inside(cwd, target) || !statSync(target).isFile()) return false;
    if (!windows) accessSync(candidate, constants.X_OK);
    return true;
  } catch {
    return false;
  }
}

function findManager(name, dirs, cwd) {
  const file = fileName(name);
  if (!file) return null;
  // The unresolved path is returned because proxy executables depend on their own name
  return dirs.map((dir) => join(dir, file)).find((candidate) => usable(candidate, cwd)) ?? null;
}

function childEnv(dirs) {
  const env = { PATH: dirs.join(delimiter) };
  for (const key of forwarded) {
    if (process.env[key] !== undefined) env[key] = process.env[key];
  }
  return env;
}

function check(id) {
  const result = inspect([id]).find((item) => item.id === id);
  if (!result) throw new Error(`Tool check returned no result for ${id}. Run doctor and retry`);
  return result;
}

function run(command) {
  const cwd = real(process.cwd());
  const dirs = trustedDirs(cwd);
  const manager = findManager(command[0], dirs, cwd);
  const shown = JSON.stringify(command);
  if (!manager) {
    throw new Error(`No directly executable ${command[0]} found in trusted PATH directories. Run this command manually ${shown}`);
  }
  // An empty working directory keeps project configuration away from the manager
  const workdir = mkdtempSync(join(tmpdir(), 'zodchi-install-'));
  try {
    const result = spawnSync(manager, command.slice(1), {
      cwd: workdir,
      env: childEnv(dirs),
      shell: false,
      stdio: 'inherit',
      timeout: 30 * 60 * 1000
    });
    if (result.error || result.status !== 0) {
      const reason = result.error?.code ?? result.signal ?? `exit code ${result.status}`;
      throw new Error(`Installer failed with ${reason}. Check its output and run this command manually ${shown}`);
    }
  } finally {
    try {
      rmSync(workdir, { recursive: true, force: true });
    } catch {
      process.stderr.write(`Warning, temporary directory was not removed ${workdir}\n`);
    }
  }
}

export function install(id, yes = false) {
  if (typeof id !== 'string' || !Object.hasOwn(catalog, id)) {
    throw new Error(`Unknown tool id ${JSON.stringify(id)}. Choose one individual id from the built-in catalog`);
  }

  const before = check(id);
  if (before.state === 'ok' || before.state === 'present') {
    return { id, state: 'ready', command: null };
  }
  if (before.state === 'old' || before.state === 'broken') {
    process.stderr.write(`Warning, ${id} is ${before.state}. Installing may change the existing copy\n`);
  } else if (before.state !== 'missing') {
    throw new Error(`Unsupported state for ${id}. Run doctor and retry`);
  }

  const recipe = catalog[id].install;
  if (!Array.isArray(recipe) || recipe.length === 0 || !recipe.every((part) => typeof part === 'string' && part !== '')) {
    const hint = catalog[id].hint ?? 'Follow the official installation instructions of the tool';
    throw new Error(`No automatic installer for ${id}. Install or repair it manually. ${hint}`);
  }

  const command = [...recipe];
  process.stderr.write(`Install command for ${id} ${JSON.stringify(command)}\n`);
  if (yes !== true) return { id, state: 'planned', command };

  run(command);

  const after = check(id);
  if (after.state !== 'ok' && after.state !== 'present') {
    throw new Error(`Installer finished but ${id} is still ${after.state}. Reopen the terminal and run doctor again`);
  }
  return { id, state: 'installed', command };
}
