import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const EFFORTS = {
  codex: ['none', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent'],
  claude: ['low', 'medium', 'high', 'xhigh', 'max'],
};
const EXECUTABLE = process.platform === 'win32' ? 'zodchi.exe' : 'zodchi';
const BINARIES = [`../bin/${EXECUTABLE}`, `../target/release/${EXECUTABLE}`];
const DIRECT = ['Z3_PROVIDER', 'Z3_MODEL', 'Z3_EFFORT'];
const STAGES = ['plan', 'write', 'review'];
const DEFAULTS = new URL('project-defaults.json', import.meta.url);
const PERSONAL = 'project-preset.json';
const REPO = fileURLToPath(new URL('..', import.meta.url));
const FIELDS = ['provider', 'model', 'effort'];
const MODEL_ID = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;
const CLAUDE_ALIASES = ['opus', 'sonnet', 'haiku', 'fable'];
const FLAGS = /^--provider (codex|claude) --model (\S+) --effort (\S+)\r?\n?$/;

function fail(message) {
  throw new Error(message);
}

function checked(provider, model, effort) {
  if (!Object.hasOwn(EFFORTS, provider ?? '')) fail('writer provider must be codex or claude');
  if (!model || model.startsWith('--')) fail('writer model is required');
  if (!EFFORTS[provider].includes(effort)) fail('writer effort must be a standard effort of the provider');
  if (!MODEL_ID.test(model)) fail('writer model is invalid');
  const name = model.toLowerCase();
  if (provider === 'codex' && (CLAUDE_ALIASES.includes(name) || name.startsWith('claude-'))) {
    fail('writer model is not supported by the provider');
  }
  return {provider, model, effort};
}

function isFile(file) {
  return fs.statSync(file, {throwIfNoEntry: false})?.isFile() === true;
}

function binary() {
  for (const relative of BINARIES) {
    const file = fileURLToPath(new URL(relative, import.meta.url));
    if (isFile(file)) return file;
  }
  return fail(`${EXECUTABLE} is not available`);
}

function personalHome(env) {
  if (env.ZODCHI_HOME !== undefined) {
    if (!path.isAbsolute(env.ZODCHI_HOME)) fail('ZODCHI_HOME must be an absolute path');
    return env.ZODCHI_HOME;
  }
  const home = userHome(env);
  return home ? path.join(home, '.zodchi') : null;
}

function userHome(env) {
  if (env === process.env) return os.homedir();
  return [env.HOME, env.USERPROFILE].find((value) => value && path.isAbsolute(value)) ?? null;
}

function real(dir) {
  try {
    return fs.realpathSync.native(dir);
  } catch {
    return path.resolve(dir);
  }
}

function variants(dir) {
  return [path.resolve(dir), real(dir)];
}

function inside(root, dir) {
  return variants(root).some((base) => variants(dir).some((candidate) => {
    const relative = path.relative(base, candidate);
    return relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative);
  }));
}

function insideRepo(dir) {
  return inside(REPO, dir);
}

function isFsRoot(dir) {
  return path.parse(dir).root === dir;
}

function same(left, right) {
  return variants(left).some((a) => variants(right).some((b) => path.relative(a, b) === ''));
}

// The target project is the one the CLI runs in, which for an installed CLI is not REPO.
function projectRoots(env) {
  const starts = variants(process.cwd());
  const broad = (dir) => isFsRoot(dir)
    || [os.homedir(), userHome(env)].some((home) => home !== null && same(home, dir));
  const roots = [];
  for (const start of starts) {
    let nearest = true;
    for (let dir = start; ; dir = path.dirname(dir)) {
      if (fs.existsSync(path.join(dir, '.git'))) {
        // A repository of the whole home or drive counts only when it is the project itself.
        if (nearest || !broad(dir)) roots.push(dir);
        nearest = false;
      }
      if (path.dirname(dir) === dir) break;
    }
  }
  if (roots.length > 0) return roots;
  return starts.some(broad) ? [] : starts;
}

function hasKeys(value, keys) {
  return value !== null && typeof value === 'object' && !Array.isArray(value)
    && Object.keys(value).length === keys.length && keys.every((key) => Object.hasOwn(value, key));
}

function personal(env) {
  const home = personalHome(env);
  if (home === null) return null;
  if (insideRepo(home) || projectRoots(env).some((root) => inside(root, home))) {
    fail('personal preset must be outside the repository');
  }

  const file = path.join(home, PERSONAL);
  let stat;
  try {
    stat = fs.lstatSync(file, {throwIfNoEntry: false});
  } catch {
    fail('personal preset cannot be read');
  }
  if (!stat) return null;
  if (stat.isSymbolicLink()) fail('personal preset must not be a symlink');
  if (!stat.isFile()) fail('personal preset must be a regular file');

  let data;
  try {
    data = JSON.parse(fs.readFileSync(file, 'utf8'));
  } catch {
    fail('personal preset is unreadable or malformed');
  }
  if (!hasKeys(data, STAGES)) fail('personal preset must hold exactly the plan, write and review roles');

  return Object.fromEntries(STAGES.map((stage) => {
    const role = data[stage];
    const invalid = `personal preset role ${stage} is invalid`;
    if (!hasKeys(role, FIELDS) || !FIELDS.every((field) => typeof role[field] === 'string')) fail(invalid);
    if (!MODEL_ID.test(role.model)) fail(invalid);
    try {
      return [stage, checked(role.provider, role.model, role.effort)];
    } catch {
      return fail(invalid);
    }
  }));
}

export function selectionInfo(env = process.env) {
  const explicit = env.ZODCHI_WORKFLOW !== undefined || env.ZODCHI_PRESET !== undefined
    || DIRECT.some((name) => env[name] !== undefined);
  const own = explicit ? null : personal(env);
  const source = explicit ? 'explicit' : own ? 'personal' : 'base';
  const roles = Object.fromEntries(STAGES.map((stage) => [stage, own?.[stage] ?? writer(env, stage)]));
  return {source, roles};
}

export function writer(env = process.env, stage = 'write') {
  const {ZODCHI_WORKFLOW: workflow, ZODCHI_PRESET: preset} = env;
  if (!STAGES.includes(stage)) fail('writer stage must be plan, write or review');

  if (workflow === undefined && preset === undefined) {
    if (DIRECT.some((name) => env[name] !== undefined)) {
      return checked(env.Z3_PROVIDER, env.Z3_MODEL, env.Z3_EFFORT);
    }
    const own = personal(env);
    if (own) return own[stage];
    const {provider, model, effort} = JSON.parse(fs.readFileSync(DEFAULTS, 'utf8'))[stage] ?? {};
    return checked(provider, model, effort);
  }
  if (workflow === undefined || preset === undefined) {
    fail('ZODCHI_WORKFLOW and ZODCHI_PRESET must be set together');
  }
  if (DIRECT.some((name) => env[name] !== undefined)) {
    fail('ZODCHI_PRESET cannot be combined with Z3_PROVIDER, Z3_MODEL or Z3_EFFORT');
  }
  if (!path.isAbsolute(workflow) || !isFile(workflow)) {
    fail('ZODCHI_WORKFLOW must name an existing absolute file');
  }
  if (!/^[a-z][a-z0-9_]*$/.test(preset)) fail('ZODCHI_PRESET is invalid');

  const child = spawnSync(binary(), ['workflow', workflow, preset, 'software', stage], {
    encoding: 'utf8',
    shell: false,
    windowsHide: true,
    timeout: 30_000,
    maxBuffer: 1 << 16,
  });
  if (child.error || child.status !== 0) {
    const reason = child.error?.code ?? child.status ?? child.signal;
    const detail = child.stderr?.trim();
    fail(`zodchi workflow failed (${reason})${detail ? `: ${detail}` : ''}`);
  }
  const match = FLAGS.exec(child.stdout);
  if (!match) fail('zodchi workflow returned invalid flags');
  return checked(match[1], match[2], match[3]);
}
