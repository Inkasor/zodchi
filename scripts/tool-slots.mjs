import { catalog } from './tool-catalog.mjs';

const SLOTS = new Set(['build', 'format', 'analysis', 'lint', 'lsp', 'test']);
const LSP = new Set(['rust-analyzer', 'bsl-analyzer', 'csharp-ls', 'tsc']);

const CARGO = {
  clippy: 'clippy',
  rustfmt: 'fmt',
  'cargo-deny': 'deny',
  'cargo-machete': 'machete',
  'cargo-dylint': 'dylint',
  'cargo-nextest': 'nextest',
};
const PREFIXED = new Set(['cargo-dylint', 'cargo-nextest']);

const ENTRIES = {
  eslint: ['eslint/bin/eslint.js'],
  prettier: ['prettier/bin/prettier.cjs', 'prettier/bin-prettier.js'],
  tsc: ['typescript/bin/tsc'],
  biome: ['@biomejs/biome/bin/biome'],
  oxlint: ['oxlint/bin/oxlint'],
  knip: ['knip/bin/knip.js'],
  depcruise: ['dependency-cruiser/bin/dependency-cruise.mjs'],
};

const has = (args, ...flags) => args.some((arg) => flags.includes(arg.split(/[=:]/)[0]));
const lower = (args) => args.map((arg) => arg.toLowerCase());

const syntaxCheck = (a) => a.length === 2 && (a[0] === '--check' || a[0] === '-c') && !a[1].startsWith('-');
const nodeTest = (a) => {
  const at = a.indexOf('--test');
  return at >= 0
    && a.slice(0, at).every((arg) => arg.startsWith('-') && arg !== '--')
    && !has(a, '-e', '--eval', '-p', '--print', '-c', '--check', '-v');
};

const dotnetSafe = (a) => !has(lower(a), '-?', '/?', '/h', '/help', '-help', '--info', '-version', '/version');
const dotnetRun = (a, command) => a[0] === command && dotnetSafe(a)
  && !has(lower(a), '--list-tests', '-t', '/t', '-target', '/target', '--target');
const dotnetFormat = (a, modes) => {
  const mode = ['whitespace', 'style', 'analyzers'].includes(a[1]) ? a[1] : 'all';
  return a[0] === 'format' && modes.includes(mode) && a.includes('--verify-no-changes') && dotnetSafe(a);
};

const eslint = (a) => !has(a, '--fix', '-v', '--print-config', '--init', '--env-info', '--inspect-config');
const tsc = (a) => !has(lower(a), '-v', '-?', '--init', '--showconfig', '--listfilesonly', '--all', '--clean');
const noEmit = (a) => {
  const at = a.indexOf('--noEmit');
  return at >= 0 && a[at + 1] !== 'false' && tsc(a);
};
const biome = (a, commands) => commands.includes(a[0]) && !has(a, '--write', '--fix', '--apply', '--apply-unsafe');
const bsl = (a) => (a[0] === 'analyze' || a[0] === 'check') && !has(a, '--fix', '--write');
const bslFormat = (a) => a[0] === 'format' && a.includes('--check') && !has(a, '--fix', '--write');
const bslServer = (a) => ['analyze', '--analyze', '-a'].includes(a[0]);
const deny = (a) => a[0] === 'check';
const machete = (a) => !has(a, '--fix', 'help');
const dylint = (a) => {
  const end = a.indexOf('--');
  const own = end < 0 ? a : a.slice(0, end);
  return !has(a, '--fix', '--list', '--new', '--upgrade') && !has(own, 'list', 'new', 'upgrade', 'help');
};
const nextest = (a) => a[0] === 'run' && !has(a, '--no-run', '--list');
const csharpier = (a) => a[0] === 'check';
const oxlint = (a) => !has(a, '--fix', '--fix-suggestions', '--fix-dangerously', '--init', '--print-config', '--rules');
const knip = (a) => !has(a, '--fix', '-f', '--fix-type', '--allow-remove-files', '--init');
const depcruise = (a) => !has(a, '--init', '-i', '--info');

const RULES = {
  cargo: {
    build: (a) => a[0] === 'build' || a[0] === 'check',
    analysis: (a) => a[0] === 'check',
    test: (a) => a[0] === 'test' && !has(a, '--no-run', '--list'),
  },
  rustfmt: {
    format: (a) => a.includes('--check') && !has(a, '--print-config'),
  },
  clippy: {
    lint: (a) => !has(a, '--fix'),
    analysis: (a) => !has(a, '--fix'),
  },
  dotnet: {
    build: (a) => dotnetRun(a, 'build'),
    test: (a) => dotnetRun(a, 'test'),
    format: (a) => dotnetFormat(a, ['all', 'whitespace', 'style']),
    lint: (a) => dotnetFormat(a, ['style', 'analyzers']),
    analysis: (a) => dotnetRun(a, 'build') || dotnetFormat(a, ['analyzers']),
  },
  'bsl-analyzer': { analysis: bsl, lint: bsl, format: bslFormat },
  'bsl-language-server': { analysis: bslServer, lint: bslServer },
  'cargo-deny': { analysis: deny },
  'cargo-machete': { analysis: machete },
  'cargo-dylint': { lint: dylint },
  'cargo-nextest': { test: nextest },
  csharpier: { format: csharpier },
  oxlint: { lint: oxlint },
  knip: { analysis: knip },
  depcruise: { analysis: depcruise },
  node: { test: nodeTest, build: syntaxCheck, analysis: syntaxCheck },
  eslint: { lint: eslint, analysis: eslint },
  prettier: {
    format: (a) => has(a, '--check', '-c', '--list-different', '-l') && !has(a, '--write', '-w', '-v'),
  },
  tsc: { build: tsc, analysis: noEmit },
  biome: {
    format: (a) => biome(a, ['format', 'ci']),
    lint: (a) => biome(a, ['lint', 'check', 'ci']),
    analysis: (a) => biome(a, ['check', 'ci']),
  },
};

function isObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isEntry(id, path) {
  if (!Object.hasOwn(ENTRIES, id) || path === undefined) return false;
  const parts = path.replaceAll('\\', '/').split('/');
  if (parts[0] === '' || parts[0].includes(':') || parts.includes('..')) return false;
  const normalized = `/${parts.join('/')}`;
  return ENTRIES[id].some((entry) => normalized.endsWith(`/node_modules/${entry}`));
}

function toolArgs(id, argv) {
  const command = argv[0].endsWith('.exe') ? argv[0].slice(0, -4) : argv[0];
  if (Object.hasOwn(CARGO, id)) {
    const sub = CARGO[id];
    if (command === 'cargo') return argv[1] === sub ? argv.slice(2) : null;
    if (command === `cargo-${sub}`) {
      if (argv[1] === sub) return argv.slice(2);
      return PREFIXED.has(id) ? null : argv.slice(1);
    }
    if (id === 'clippy') return null;
  }
  if (command === 'node' && isEntry(id, argv[1])) return argv.slice(2);
  return command === id ? argv.slice(1) : null;
}

function matches(id, slot, argv) {
  if (!Array.isArray(argv) || argv.length === 0 || !argv.every((arg) => typeof arg === 'string')) return false;
  const args = toolArgs(id, argv);
  if (args === null || has(args, '--help', '-h', '--version', '-V')) return false;
  return RULES[id][slot](args);
}

export function validateSlots(profile) {
  if (!isObject(profile)) throw new Error('Profile must be an object');
  const tools = profile.tools === undefined ? {} : profile.tools;
  if (!isObject(tools)) throw new Error('Profile tools must be an object mapping slots to tool IDs');

  for (const [slot, id] of Object.entries(tools)) {
    if (!SLOTS.has(slot)) throw new Error(`Unknown tool slot "${slot}", use ${[...SLOTS].join(', ')}`);
    if (typeof id !== 'string' || !Object.hasOwn(catalog, id)) {
      throw new Error(`Slot "${slot}" must name a tool ID from the built-in catalog`);
    }
    const compatible = slot === 'lsp' ? LSP.has(id) : Object.hasOwn(RULES, id) && Object.hasOwn(RULES[id], slot);
    if (!compatible) throw new Error(`Tool "${id}" is not supported for slot "${slot}"`);
  }

  const bound = new Set();
  const checks = Array.isArray(profile.checks) ? profile.checks : [];
  for (const check of checks) {
    if (!isObject(check) || !Object.hasOwn(check, 'slot')) continue;
    const { slot, name, argv } = check;
    if (typeof slot !== 'string' || !Object.hasOwn(tools, slot)) {
      throw new Error(`Check "${name}" uses a slot that is not selected in profile.tools`);
    }
    if (slot === 'lsp') throw new Error(`Check "${name}" cannot bind to lsp, which only probes availability`);
    if (!matches(tools[slot], slot, argv)) {
      throw new Error(`Check "${name}" command does not run "${tools[slot]}" as "${slot}", fix argv or remove the slot`);
    }
    bound.add(slot);
  }

  for (const slot of Object.keys(tools)) {
    if (slot !== 'lsp' && !bound.has(slot)) {
      throw new Error(`Slot "${slot}" has no matching check, add a check with this slot or remove it from tools`);
    }
  }
  return profile;
}

export function slotIds(profile) {
  return [...new Set(Object.values(validateSlots(profile).tools ?? {}))];
}
