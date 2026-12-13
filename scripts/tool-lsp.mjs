import { spawn, spawnSync } from 'node:child_process';
import { accessSync, constants, existsSync, readFileSync, realpathSync, statSync } from 'node:fs';
import { delimiter, dirname, extname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { setTimeout as sleep } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { entry as scriptEntry } from './tool-entry.mjs';

const SELF = fileURLToPath(import.meta.url);
const WORKER = '--lsp-worker';
const DEADLINE = 30000;
const MESSAGE_LIMIT = 8 * 1024 * 1024;
const FILE_LIMIT = 2 * 1024 * 1024;
const SECRET = /token|secret|passw|credential|api_?key|access_?key|private_?key|auth|cookie|connection_?string|_key$|_pat$|^node_options$/i;
const SERVERS = {
  'rust-analyzer': { args: [], languages: { '.rs': 'rust' } },
  'csharp-ls': { args: [], languages: { '.cs': 'csharp' } },
  'bsl-analyzer': { args: ['lsp', '--mode', 'stdio'], languages: { '.bsl': 'bsl', '.os': 'bsl' } },
  tsc: {
    args: ['--lsp', '--stdio'],
    languages: {
      '.ts': 'typescript', '.mts': 'typescript', '.cts': 'typescript', '.tsx': 'typescriptreact',
      '.js': 'javascript', '.mjs': 'javascript', '.cjs': 'javascript', '.jsx': 'javascriptreact'
    }
  }
};
// An empty inline project keeps rust-analyzer from running cargo on the workspace
const RUST_OPTIONS = {
  linkedProjects: [{ crates: [] }],
  cargo: { autoreload: false, buildScripts: { enable: false }, extraEnv: { CARGO_NET_OFFLINE: 'true' } },
  procMacro: { enable: false },
  checkOnSave: false,
  cachePriming: { enable: false }
};

function cleanEnv() {
  return Object.fromEntries(Object.entries(process.env)
    .filter(([key, value]) => !SECRET.test(key) && !/:\/\/[^/\s]*:[^/\s]*@/.test(value)));
}

export function symbols(root, profile) {
  const tool = profile?.tools?.lsp;
  if (!Object.hasOwn(SERVERS, tool)) throw new Error(`profile.tools.lsp must be one of ${Object.keys(SERVERS).join(', ')}`);
  if (!Array.isArray(profile.files)) throw new Error('profile.files must be an array');
  const run = spawnSync(process.execPath, [SELF, WORKER], {
    input: JSON.stringify({ root: resolve(root), tool, files: profile.files }),
    encoding: 'utf8',
    env: cleanEnv(),
    timeout: DEADLINE + 8000,
    maxBuffer: 1024 * 1024,
    windowsHide: true
  });
  let reply;
  try {
    reply = JSON.parse(run.stdout);
  } catch {
    throw new Error(`LSP ${tool} worker failed (${run.error?.code ?? `exit ${run.status}`})`);
  }
  if (!reply.ok) throw new Error(`LSP ${tool} failed, ${reply.error}`);
  return reply.result;
}

function inside(root, path) {
  const rel = relative(root, path);
  return rel !== '..' && !rel.startsWith(`..${sep}`) && !isAbsolute(rel);
}

function searchPath(root) {
  const cwd = realpathSync.native(process.cwd());
  const key = Object.keys(process.env).find((name) => name.toUpperCase() === 'PATH');
  const dirs = [];
  for (const raw of (process.env[key] ?? '').split(delimiter)) {
    const entry = raw.replace(/^"(.*)"$/, '$1');
    if (!isAbsolute(entry)) continue;
    try {
      const dir = realpathSync.native(entry);
      if (relative(cwd, dir) !== '' && !inside(root, dir)) dirs.push(dir);
    } catch { /* unreadable PATH entry */ }
  }
  return dirs;
}

function findExecutable(name, dirs) {
  for (const dir of dirs) {
    const file = join(dir, process.platform === 'win32' ? `${name}.exe` : name);
    try {
      if (!statSync(file).isFile()) continue;
      accessSync(file, constants.X_OK);
      return file;
    } catch { /* not in this entry */ }
  }
  throw new Error(`native ${name} executable not found on PATH`);
}

function pickDocument(root, files, languages) {
  for (const entry of files) {
    if (typeof entry !== 'string') continue;
    const languageId = languages[extname(entry).toLowerCase()];
    if (!languageId) continue;
    let path;
    try {
      path = realpathSync.native(resolve(root, entry));
      if (!inside(root, path) || !statSync(path).isFile()) continue;
    } catch {
      continue;
    }
    if (statSync(path).size > FILE_LIMIT) throw new Error('document is too large');
    return { path, languageId };
  }
  throw new Error('profile.files has no existing document for this server');
}

function cargoRoot(root, file) {
  for (let dir = dirname(file); inside(root, dir); dir = dirname(dir)) {
    if (existsSync(join(dir, 'Cargo.toml'))) return dir;
    if (dir === dirname(dir)) break;
  }
  return root;
}

function connect(child, answer) {
  const pending = new Map();
  let buffer = Buffer.alloc(0);
  let sequence = 0;
  let dead = null;
  const fail = (error) => {
    if (dead) return;
    dead = error;
    for (const waiter of pending.values()) waiter.reject(error);
    pending.clear();
  };
  const send = (message) => {
    if (dead) return;
    const body = Buffer.from(JSON.stringify({ jsonrpc: '2.0', ...message }));
    child.stdin.write(`Content-Length: ${body.length}\r\n\r\n`);
    child.stdin.write(body);
  };
  const receive = (message) => {
    if (typeof message.method === 'string') {
      if (message.id !== undefined) send({ id: message.id, ...answer(message) });
      return;
    }
    const waiter = pending.get(message.id);
    if (!waiter) return;
    pending.delete(message.id);
    if (message.error) {
      const error = new Error(`${waiter.method} returned error ${Number(message.error.code)}`);
      error.rpc = message.error.code;
      waiter.reject(error);
    } else if ('result' in message) waiter.resolve(message.result);
    else waiter.reject(new Error('protocol response without result'));
  };
  child.stdout.on('data', (chunk) => {
    if (dead) return;
    buffer = Buffer.concat([buffer, chunk]);
    try {
      for (;;) {
        const end = buffer.indexOf('\r\n\r\n');
        if (end > 8192 || (end < 0 && buffer.length > 8192)) throw new Error('protocol header too long');
        if (end < 0) return;
        const match = /^content-length:[ \t]*(\d+)[ \t]*\r?$/im.exec(buffer.toString('ascii', 0, end));
        const length = Number(match?.[1]);
        if (!match || length > MESSAGE_LIMIT) throw new Error('invalid protocol message length');
        const total = end + 4 + length;
        if (buffer.length < total) return;
        const message = JSON.parse(buffer.toString('utf8', end + 4, total));
        buffer = buffer.subarray(total);
        receive(message);
      }
    } catch {
      fail(new Error('invalid protocol data from server'));
    }
  });
  child.on('error', () => fail(new Error('server could not start')));
  child.on('close', () => fail(new Error('server exited early')));
  child.stdin.on('error', () => fail(new Error('server input closed')));
  child.stdout.on('error', () => fail(new Error('server output failed')));
  return {
    fail,
    notify: (method, params) => send({ method, params }),
    request: (method, params) => new Promise((done, reject) => {
      if (dead) return reject(dead);
      const id = ++sequence;
      pending.set(id, { method, resolve: done, reject });
      send({ id, method, params });
    })
  };
}

function terminate(child) {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return;
  if (process.platform === 'win32' && process.env.SystemRoot) {
    spawnSync(join(process.env.SystemRoot, 'System32', 'taskkill.exe'), ['/PID', String(child.pid), '/T', '/F'],
      { stdio: 'ignore', timeout: 3000, windowsHide: true });
  }
  child.kill('SIGKILL');
}

async function navigate({ root: requested, tool, files }) {
  const root = realpathSync.native(requested);
  const server = SERVERS[tool];
  const document = pickDocument(root, files, server.languages);
  const rust = tool === 'rust-analyzer';
  const workspace = rust ? cargoRoot(root, document.path) : root;
  const dirs = searchPath(root);
  const env = cleanEnv();
  for (const key of Object.keys(env)) if (key.toUpperCase() === 'PATH') delete env[key];
  Object.assign(env, {
    PATH: dirs.join(delimiter),
    NoDefaultCurrentDirectoryInExePath: '1',
    CARGO_NET_OFFLINE: 'true',
    RUSTUP_AUTO_INSTALL: '0',
    DOTNET_CLI_TELEMETRY_OPTOUT: '1'
  });
  const rootUri = pathToFileURL(workspace).href;
  const folders = [{ uri: rootUri, name: 'workspace' }];
  const options = rust ? RUST_OPTIONS : {};
  const answer = ({ method, params }) => {
    if (method === 'workspace/configuration') return { result: (params?.items ?? []).map(() => (rust ? options : null)) };
    if (method === 'workspace/workspaceFolders') return { result: folders };
    if (method === 'workspace/applyEdit') return { result: { applied: false } };
    if (['client/registerCapability', 'client/unregisterCapability', 'window/workDoneProgress/create', 'window/showMessageRequest'].includes(method)) return { result: null };
    return { error: { code: -32601, message: 'Method not found' } };
  };
  const found = scriptEntry(tool, dirs) ?? { file: findExecutable(tool, dirs), prefix: [] };
  const child = spawn(found.file, [...found.prefix, ...server.args], {
    cwd: workspace, env, shell: false, windowsHide: true, stdio: ['pipe', 'pipe', 'ignore']
  });
  const closed = new Promise((done) => child.once('close', done));
  const rpc = connect(child, answer);
  const timer = setTimeout(() => {
    rpc.fail(new Error('deadline exceeded'));
    terminate(child);
  }, DEADLINE);
  try {
    await rpc.request('initialize', {
      processId: process.pid,
      rootUri,
      workspaceFolders: folders,
      initializationOptions: options,
      capabilities: { textDocument: { documentSymbol: { hierarchicalDocumentSymbolSupport: true } } }
    });
    rpc.notify('initialized', {});
    const uri = pathToFileURL(document.path).href;
    rpc.notify('textDocument/didOpen', {
      textDocument: { uri, languageId: document.languageId, version: 1, text: readFileSync(document.path, 'utf8') }
    });
    let found = null;
    // Servers that are still loading may cancel or answer with nothing
    for (let attempt = 0; attempt < 20; attempt += 1) {
      try {
        found = await rpc.request('textDocument/documentSymbol', { textDocument: { uri } });
      } catch (error) {
        if (![-32801, -32802].includes(error.rpc) || attempt === 19) throw error;
        found = null;
      }
      if (found !== null && !Array.isArray(found)) throw new Error('invalid documentSymbol result');
      if (found?.length || attempt === 19) break;
      await sleep(1000);
    }
    const names = [];
    let count = 0;
    const stack = [...(found ?? [])].reverse();
    while (stack.length) {
      const item = stack.pop();
      if (typeof item?.name !== 'string') throw new Error('invalid symbol in result');
      count += 1;
      if (names.length < 40) names.push(item.name.slice(0, 200));
      if (Array.isArray(item.children)) {
        for (let index = item.children.length - 1; index >= 0; index -= 1) stack.push(item.children[index]);
      }
    }
    await rpc.request('shutdown');
    rpc.notify('exit');
    child.stdin.end();
    await Promise.race([closed, sleep(2000, undefined, { ref: false })]);
    return { tool, file: relative(root, document.path).split(sep).join('/'), count, names };
  } finally {
    clearTimeout(timer);
    terminate(child);
  }
}

async function work() {
  let reply;
  try {
    let input = '';
    process.stdin.setEncoding('utf8');
    for await (const chunk of process.stdin) input += chunk;
    reply = { ok: true, result: await navigate(JSON.parse(input)) };
  } catch (error) {
    // System error messages can carry private paths
    reply = { ok: false, error: typeof error.code === 'string' ? `system error ${error.code}` : error.message };
  }
  process.stdout.write(JSON.stringify(reply), () => process.exit(0));
}

if (process.argv[1] && resolve(process.argv[1]) === SELF && process.argv[2] === WORKER) work();
