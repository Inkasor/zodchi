import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';

const EFFORTS = {
  codex: ['low', 'medium', 'high', 'xhigh'],
  claude: ['low', 'medium', 'high', 'xhigh', 'max'],
};
const EXECUTABLE = process.platform === 'win32' ? 'zodchi.exe' : 'zodchi';
const BINARIES = [`../bin/${EXECUTABLE}`, `../target/release/${EXECUTABLE}`];
const DIRECT = ['Z3_PROVIDER', 'Z3_MODEL', 'Z3_EFFORT'];
const STAGES = ['plan', 'write', 'review'];
const DEFAULTS = new URL('project-defaults.json', import.meta.url);
const FLAGS = /^--provider (codex|claude) --model (\S+) --effort (\S+)\r?\n?$/;

function fail(message) {
  throw new Error(message);
}

function checked(provider, model, effort) {
  if (!Object.hasOwn(EFFORTS, provider ?? '')) fail('writer provider must be codex or claude');
  if (!model || model.startsWith('--')) fail('writer model is required');
  if (!EFFORTS[provider].includes(effort)) fail('writer effort must be a standard effort of the provider');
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

export function writer(env = process.env, stage = 'write') {
  const {ZODCHI_WORKFLOW: workflow, ZODCHI_PRESET: preset} = env;
  if (!STAGES.includes(stage)) fail('writer stage must be plan, write or review');

  if (workflow === undefined && preset === undefined) {
    if (DIRECT.some((name) => env[name] !== undefined)) {
      return checked(env.Z3_PROVIDER, env.Z3_MODEL, env.Z3_EFFORT);
    }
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
