import { lstatSync, realpathSync, statSync } from 'node:fs';
import { dirname, extname, isAbsolute, join, relative, resolve, sep } from 'node:path';

const NPM = {
  tsc: ['typescript/bin/tsc'],
  prettier: ['prettier/bin/prettier.cjs'],
  eslint: ['eslint/bin/eslint.js'],
  biome: ['@biomejs/biome/bin/biome'],
  oxlint: ['oxlint/bin/oxlint'],
  knip: ['knip/bin/knip.js'],
  depcruise: ['dependency-cruiser/bin/dependency-cruiser.mjs', 'dependency-cruiser/bin/dependency-cruise.mjs'],
};

const OVERRIDES = {
  eslint: { variable: 'ZODCHI_TOOL_ESLINT', script: 'eslint/bin/eslint.js' },
  'bsl-language-server': { variable: 'ZODCHI_TOOL_BSL_LANGUAGE_SERVER' },
};

const real = (path) => realpathSync.native(path);

function inside(base, target) {
  const rest = relative(base, target);
  return !isAbsolute(rest) && rest !== '..' && !rest.startsWith(`..${sep}`);
}

function inProject(path) {
  return inside(resolve(process.cwd()), path) || inside(real(process.cwd()), path);
}

function endsWithEntry(path, script) {
  const fold = (value) => (process.platform === 'win32' ? value.toLowerCase() : value);
  return fold(path.replaceAll('\\', '/')).endsWith(fold(`/${script}`));
}

function trustedDir(dir) {
  try {
    return !inProject(dir) && !inProject(real(dir));
  } catch {
    return false;
  }
}

function regularFile(path, root) {
  try {
    if (inProject(path)) return null;
    const target = real(path);
    if (inProject(target) || !inside(real(root), target)) return null;
    return statSync(target).isFile() ? target : null;
  } catch {
    return null;
  }
}

function hasShim(path) {
  try {
    return lstatSync(path).isFile();
  } catch {
    return false;
  }
}

const nodeEntry = (script) => ({ file: process.execPath, prefix: [script] });

function fromOverride(value, script) {
  if (!isAbsolute(value)) return null;
  const path = resolve(value);

  if (script === undefined) {
    if (extname(path).toLowerCase() !== '.exe') return null;
    const target = regularFile(path, dirname(path));
    if (target === null || extname(target).toLowerCase() !== '.exe') return null;
    return { file: target, prefix: [] };
  }

  if (!endsWithEntry(path, script)) return null;
  const target = regularFile(path, dirname(dirname(dirname(path))));
  if (target === null || !endsWithEntry(target, script)) return null;
  return nodeEntry(target);
}

export function entry(id, dirs) {
  if (Object.hasOwn(OVERRIDES, id)) {
    const { variable, script } = OVERRIDES[id];
    const value = process.env[variable];
    if (value !== undefined) return fromOverride(value, script);
  }
  if (!Object.hasOwn(NPM, id) || !Array.isArray(dirs)) return null;

  for (const dir of dirs) {
    if (typeof dir !== 'string' || !isAbsolute(dir)) continue;
    const root = resolve(dir);
    if (!trustedDir(root) || !hasShim(join(root, `${id}.cmd`))) continue;
    for (const script of NPM[id]) {
      const target = regularFile(join(root, 'node_modules', ...script.split('/')), root);
      if (target !== null && endsWithEntry(target, script)) return nodeEntry(target);
    }
    return null;
  }
  return null;
}
