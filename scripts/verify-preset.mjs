import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const args = process.argv.slice(2);
if (args.length !== 1 || !args[0]) {
  console.error('Usage: node verify-preset.mjs PATH');
  process.exit(2);
}
const target = path.resolve(args[0]);
const expected = {
  source: 'base',
  roles: {
    plan: { provider: 'codex', model: 'gpt-6.3-astra', effort: 'high' },
    write: { provider: 'codex', model: 'gpt-6.1-terra', effort: 'medium' },
    review: { provider: 'codex', model: 'gpt-6.3-astra', effort: 'high' },
  },
};

const fixture = fs.mkdtempSync(path.join(os.tmpdir(), 'zodchi-preset-'));
try {
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !/^(ZODCHI|Z3)_/i.test(key)));
  env.ZODCHI_HOME = path.join(fixture, 'home');
  const cwd=path.join(fixture,'work');
  fs.mkdirSync(cwd);
  fs.mkdirSync(env.ZODCHI_HOME);
  const script = target.toLowerCase().endsWith('.mjs');
  const run = spawnSync(script ? process.execPath : target, [...(script ? [target] : []), 'project', 'preset'], {
    cwd,
    env,
    encoding: 'utf8',
    timeout: 60000,
    windowsHide: true,
  });
  if (run.error || run.signal || run.status !== 0) {
    console.error(run.error || `Project preset failed: ${run.signal || run.status}`);
    console.error(run.stderr || run.stdout || '');
    process.exitCode = 1;
  } else {
    try {
      assert.deepStrictEqual(JSON.parse(run.stdout), expected);
    } catch (error) {
      console.error(error.message);
      console.error('Unexpected project preset: ' + run.stdout);
      process.exitCode = 1;
    }
  }
} finally {
  fs.rmSync(fixture, { recursive: true, force: true });
}
