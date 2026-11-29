import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { createPairScratch } from './pair-scratch.mjs';

const names = ['zodchi.exe', 'zodchi-server.exe'];

function stage(scratch) {
  const bin = path.join(scratch.root, 'node', 'bin');
  fs.mkdirSync(bin, { recursive: true });
  const oracle = Object.fromEntries(names.map(name => {
    fs.writeFileSync(path.join(bin, name), name);
    return [name, createHash('sha256').update(name).digest('hex')];
  }));
  return { bin, result: { verdict: 'pass', executables: { oracle } } };
}

function fixture(t) {
  const parent = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'pair-scratch-test-'));
  t.after(() => fs.rmSync(parent, { recursive: true, force: true }));
  const scratch = createPairScratch(parent);
  return { parent, scratch, ...stage(scratch) };
}

test('removes both verified copies while preserving receipts, traces, and other binaries', t => {
  const { parent, scratch, bin, result } = fixture(t);
  const other = stage(createPairScratch(parent));
  const evidence = [
    [path.join(scratch.root, 'pair.json'), JSON.stringify(result)],
    [path.join(scratch.root, 'node.json'), 'node trace'],
    [path.join(scratch.root, 'rust-out', 'scenario.json'), 'rust trace'],
    [path.join(scratch.root, 'node', 'fixture', 'zodchi-server.exe'), 'service fixture'],
    [path.join(parent, 'checkout', 'flow-check', 'zodchi.exe'), 'source binary'],
  ];
  for (const [file, contents] of evidence) {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, contents);
  }

  scratch.cleanup(result, false);

  assert.deepEqual(fs.readdirSync(bin), []);
  assert.deepEqual(fs.readdirSync(other.bin).sort(), [...names].sort());
  for (const [file, contents] of evidence) assert.equal(fs.readFileSync(file, 'utf8'), contents);
});

test('retains copies when requested and when parity fails', t => {
  const { scratch, bin, result } = fixture(t);
  scratch.cleanup(result, true);
  assert.deepEqual(fs.readdirSync(bin).sort(), [...names].sort());
  scratch.cleanup({ ...result, verdict: 'fail' }, false);
  assert.deepEqual(fs.readdirSync(bin).sort(), [...names].sort());
});

test('refuses an unexpected bin entry before removing either copy', t => {
  const { scratch, bin, result } = fixture(t);
  fs.writeFileSync(path.join(bin, 'extra.exe'), 'extra binary');
  assert.throws(() => scratch.cleanup(result, false), /unexpected entries/);
  assert.deepEqual(fs.readdirSync(bin).sort(), [...names, 'extra.exe'].sort());
});

test('refuses changed bytes or a non-file at a known executable path', t => {
  const { scratch, bin, result } = fixture(t);
  const changed = path.join(bin, names[1]);
  fs.writeFileSync(changed, 'replacement');
  assert.throws(() => scratch.cleanup(result, false), /no longer matches/);
  fs.unlinkSync(changed);
  fs.mkdirSync(changed);
  assert.throws(() => scratch.cleanup(result, false), /expected a private scratch executable/);
  assert.equal(fs.readFileSync(path.join(bin, names[0]), 'utf8'), names[0]);
  assert.ok(fs.statSync(changed).isDirectory());
});

test('refuses a scratch bin redirected into another run', t => {
  const { parent, scratch, bin, result } = fixture(t);
  const other = stage(createPairScratch(parent));
  fs.renameSync(bin, path.join(path.dirname(bin), 'saved-bin'));
  fs.symlinkSync(other.bin, bin, process.platform === 'win32' ? 'junction' : 'dir');

  assert.throws(() => scratch.cleanup(result, false), /expected a plain scratch path/);
  assert.ok(fs.lstatSync(bin).isSymbolicLink());
  assert.deepEqual(fs.readdirSync(other.bin).sort(), [...names].sort());
});
