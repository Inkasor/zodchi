// Общий для Codex и Claude жизненный цикл плагина Zodchi на уровне пользователя.
// Скрипт только читает файлы; все изменения выполняет переданный client.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const STRICT_SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-((?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*))?(?:\+([0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*))?$/;

const CATALOGS = {
  codex: ['.agents', 'plugins', 'marketplace.json'],
  claude: ['.claude-plugin', 'marketplace.json'],
};
const RELATIVE_SOURCE = './plugins/zodchi';

// Сообщения этих ошибок не содержат путей и ответов клиента.
class SafeError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

function safeError(code, message) {
  return new SafeError(code, message);
}

function samePath(a, b) {
  const left = path.resolve(a);
  const right = path.resolve(b);
  return process.platform === 'win32' ? left.toLowerCase() === right.toLowerCase() : left === right;
}

function compareSemver(a, b) {
  const left = STRICT_SEMVER.exec(a);
  const right = STRICT_SEMVER.exec(b);
  const compareNumbers = (x, y) => (BigInt(x) === BigInt(y) ? 0 : BigInt(x) > BigInt(y) ? 1 : -1);
  for (let index = 1; index <= 3; index += 1) {
    const result = compareNumbers(left[index], right[index]);
    if (result !== 0) return result;
  }
  if (left[4] === right[4]) return 0;
  if (left[4] === undefined) return 1;
  if (right[4] === undefined) return -1;
  const x = left[4].split('.');
  const y = right[4].split('.');
  for (let index = 0; index < Math.min(x.length, y.length); index += 1) {
    if (x[index] === y[index]) continue;
    const xNumeric = /^\d+$/.test(x[index]);
    const yNumeric = /^\d+$/.test(y[index]);
    if (xNumeric && yNumeric) return compareNumbers(x[index], y[index]);
    if (xNumeric !== yNumeric) return xNumeric ? -1 : 1;
    return x[index] > y[index] ? 1 : -1;
  }
  return Math.sign(x.length - y.length);
}

function lstatNoLink(target) {
  let stat;
  try {
    stat = fs.lstatSync(target);
  } catch {
    throw safeError('E_LINK', 'A required release path is not accessible');
  }
  // Junction в Windows тоже определяется как символическая ссылка.
  if (stat.isSymbolicLink()) throw safeError('E_LINK', 'Links and reparse points are not allowed');
  return stat;
}

// Проверяет всю цепочку предков base и каждый вложенный сегмент.
function assertNoLinks(base, relParts) {
  let ancestor = path.resolve(base);
  for (;;) {
    lstatNoLink(ancestor);
    const parent = path.dirname(ancestor);
    if (parent === ancestor) break;
    ancestor = parent;
  }
  let target = path.resolve(base);
  let stat = lstatNoLink(target);
  for (const part of relParts) {
    target = path.join(target, part);
    stat = lstatNoLink(target);
  }
  return { target, stat };
}

function readJson(base, relParts) {
  const { target, stat } = assertNoLinks(base, relParts);
  if (!stat.isFile()) throw safeError('E_JSON', 'A release manifest is not a regular file');
  try {
    return JSON.parse(fs.readFileSync(target, 'utf8'));
  } catch {
    throw safeError('E_JSON', 'A release manifest cannot be read');
  }
}

function validateCatalog(dir, name) {
  const catalog = readJson(dir, CATALOGS[name]);
  const plugins = catalog?.plugins;
  const entry = Array.isArray(plugins) && plugins.length === 1 ? plugins[0] : null;
  const source = entry?.source;
  const exactSource = name === 'codex'
    ? Boolean(source) && typeof source === 'object' && Object.keys(source).length === 2
      && source.source === 'local' && source.path === RELATIVE_SOURCE
    : source === RELATIVE_SOURCE;
  if (catalog?.name !== 'zodchi-local' || entry?.name !== 'zodchi' || !exactSource) {
    throw safeError('E_FOREIGN_MARKETPLACE', 'The marketplace is not the Zodchi local marketplace');
  }
  if (!assertNoLinks(dir, ['plugins', 'zodchi']).stat.isDirectory()) {
    throw safeError('E_FOREIGN_MARKETPLACE', 'The plugin directory is missing');
  }
}

function readReleaseVersion(root) {
  const manifest = readJson(root, ['plugins', 'zodchi', 'plugin.json']);
  if (manifest?.name !== 'zodchi' || typeof manifest.version !== 'string' || !STRICT_SEMVER.test(manifest.version)) {
    throw safeError('E_RELEASE', 'The release manifest is invalid');
  }
  return manifest.version;
}

function isApprovedSource(source, root, legacyRoot) {
  if (typeof source !== 'string' || !path.isAbsolute(source)) return false;
  if (samePath(source, root)) return true;
  if (typeof legacyRoot === 'string' && path.isAbsolute(legacyRoot) && samePath(source, legacyRoot)) return true;
  const current = path.basename(path.resolve(root));
  const previous = path.basename(path.resolve(source));
  return STRICT_SEMVER.test(current)
    && STRICT_SEMVER.test(previous)
    && samePath(path.dirname(path.resolve(source)), path.dirname(path.resolve(root)))
    && compareSemver(previous, current) < 0;
}

function assertApprovedSource(source, name, root, legacyRoot) {
  if (!isApprovedSource(source, root, legacyRoot)) {
    throw safeError('E_FOREIGN_SOURCE', 'The configured marketplace source is not approved');
  }
  validateCatalog(source, name);
}

function readState(client) {
  let state;
  try {
    state = client.read();
  } catch {
    throw safeError('E_CLIENT_STATE', 'The client state cannot be read');
  }
  const source = state?.source;
  const plugin = state?.plugin;
  const validSource = source === null || (typeof source === 'string' && path.isAbsolute(source));
  const validPlugin = plugin === null
    || (typeof plugin?.version === 'string' && typeof plugin.enabled === 'boolean');
  if (!validSource || !validPlugin) throw safeError('E_CLIENT_STATE', 'The client state is invalid');
  return { source, plugin };
}

function switchSource(name, client, oldSource, root) {
  if (name === 'codex' && oldSource !== null) client.removeSource();
  client.addSource(root);
}

// Восстановление по возможности: исходная ошибка важнее ошибок отката.
function restoreSource(name, client, oldSource, root) {
  let current;
  try { current = client.read().source; } catch { return; }
  if (current !== null && !samePath(current, root)) return;
  if (name === 'codex' && current !== null) {
    try {
      client.removeSource();
    } catch {
      // Источник мог быть уже удалён.
    }
  }
  if (oldSource === null) return;
  try {
    client.addSource(oldSource);
  } catch {
    // Вызывающий получит исходную ошибку.
  }
}

export function syncSkill({ name, root, install = false, client, legacyRoot }) {
  if (name !== 'codex' && name !== 'claude') throw safeError('E_ARGUMENT', 'Unknown client name');
  if (typeof root !== 'string' || !path.isAbsolute(root)) {
    throw safeError('E_ARGUMENT', 'The release root must be absolute');
  }
  const methods = ['read', 'addSource', 'install', 'update'];
  if (name === 'codex') methods.push('removeSource');
  if (methods.some((method) => typeof client?.[method] !== 'function')) {
    throw safeError('E_ARGUMENT', 'The client is incomplete');
  }

  const version = readReleaseVersion(root);
  validateCatalog(root, name);
  const { source, plugin } = readState(client);
  const result = (status) => ({ name, version, status });
  const atRoot = source !== null && samePath(source, root);

  if (plugin === null) {
    if (install !== true) return result('missing');
    if (source !== null) assertApprovedSource(source, name, root, legacyRoot);
  } else if (!plugin.enabled) {
    if (install === true) throw safeError('E_DISABLED', 'The plugin is disabled');
    return result('disabled');
  } else {
    if (!STRICT_SEMVER.test(plugin.version)) {
      throw safeError('E_CLIENT_STATE', 'The installed version is invalid');
    }
    assertApprovedSource(source, name, root, legacyRoot);
    if (compareSemver(plugin.version, version) > 0) {
      throw safeError('E_DOWNGRADE', 'The installed version is newer than the release');
    }
    if (plugin.version === version && atRoot && (!client.matches || client.matches(version))) return result('current');
  }

  let sourceTouched = false;
  try {
    if (!atRoot) {
      sourceTouched = true;
      switchSource(name, client, source, root);
    }
    if (plugin === null) client.install();
    else client.update();
    const after = readState(client);
    if (after.plugin?.version !== version || after.plugin.enabled !== true
      || after.source === null || !samePath(after.source, root) || (client.matches && !client.matches(version))) {
      throw safeError('E_VERIFY', 'The client did not reach the expected state');
    }
  } catch (error) {
    if (sourceTouched) restoreSource(name, client, source, root);
    if (error instanceof SafeError) throw error;
    throw safeError('E_SYNC', 'The plugin synchronization failed');
  }
  return result(plugin === null ? 'installed' : 'updated');
}

export async function syncInstalled(args) {
  const names = args.filter((arg) => arg === 'codex' || arg === 'claude');
  const flags = args.filter((arg) => arg === '--install');
  const name = names.length === 1 ? names[0] : null;
  try {
    if (name === null || flags.length > 1 || names.length + flags.length !== args.length) {
      throw safeError('E_USAGE', 'Usage: project-skills.mjs codex|claude [--install]');
    }
    const scripts = path.dirname(fileURLToPath(import.meta.url));
    const root = path.resolve(scripts, '..');
    const legacyRoot = path.join(process.env.ZODCHI_HOME || path.join(os.homedir(), '.zodchi'), 'zodchi-marketplace');
    const { localClient } = await import(pathToFileURL(path.join(scripts, 'project-skill-client.mjs')).href);
    const client = await localClient(name, root);
    const result = syncSkill({ name, root, install: flags.length === 1, client, legacyRoot });
    fs.writeSync(1, JSON.stringify(result) + '\n');
  } catch (error) {
    const code = error instanceof SafeError ? error.code : 'E_SYNC';
    fs.writeSync(2, JSON.stringify({ name, error: code }) + '\n');
    process.exitCode = 1;
  }
}

function isDirectRun() {
  if (!process.argv[1]) return false;
  try {
    return samePath(fs.realpathSync(process.argv[1]), fs.realpathSync(fileURLToPath(import.meta.url)));
  } catch {
    return false;
  }
}

if (isDirectRun()) await syncInstalled(process.argv.slice(2));
