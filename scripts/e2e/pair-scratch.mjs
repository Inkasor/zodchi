import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';

const executableNames = ['zodchi.exe', 'zodchi-server.exe'];

function plainStat(file) {
  const stat = fs.lstatSync(file, { bigint: true });
  if (stat.isSymbolicLink() || path.relative(file, fs.realpathSync.native(file)) !== '') {
    throw new Error(`expected a plain scratch path at ${file}`);
  }
  return stat;
}

const sameEntry = (a, b) => a.dev === b.dev && a.ino === b.ino;

function refuseReparsePoints(paths) {
  // Node's lstat identifies symlinks and junctions, but does not expose every reparse tag.
  const powershell = path.join(process.env.SystemRoot, 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe');
  const result = spawnSync(powershell, ['-NoLogo', '-NoProfile', '-NonInteractive', '-Command', `
$ErrorActionPreference = 'Stop'
foreach ($file in (ConvertFrom-Json -InputObject $env:ZODCHI_PAIR_CLEANUP_PATHS)) {
  if ([IO.File]::GetAttributes($file) -band [IO.FileAttributes]::ReparsePoint) {
    [Console]::Error.WriteLine('Reparse point at ' + $file)
    exit 1
  }
}
`], {
    env: { ...process.env, ZODCHI_PAIR_CLEANUP_PATHS: JSON.stringify(paths) },
    encoding: 'utf8', windowsHide: true, timeout: 10000,
  });
  if (result.status !== 0) throw new Error(result.error?.message || result.stderr?.trim() || 'reparse point check failed');
}

export function createPairScratch(parent) {
  const root = fs.mkdtempSync(path.join(parent, 'zodchi-pair-'));
  const owner = fs.lstatSync(root, { bigint: true });
  const node = path.join(root, 'node');
  const bin = path.join(node, 'bin');
  const dirs = [root, node, bin];
  const files = executableNames.map(name => path.join(bin, name));

  function cleanup(result, keepBinaries) {
    if (keepBinaries || result.verdict !== 'pass') return;
    if (!path.isAbsolute(root) || /^[\\/]{2}[?.][\\/]/.test(root)) {
      throw new Error(`expected an absolute plain scratch root at ${root}`);
    }
    function checkDirs() {
      const current = dirs.map(dir => {
        const stat = plainStat(dir);
        if (!stat.isDirectory()) throw new Error(`expected a scratch directory at ${dir}`);
        return stat;
      });
      if (!sameEntry(owner, current[0])) throw new Error(`scratch root was replaced at ${root}`);
      return current;
    }

    const originalDirs = checkDirs();
    const entries = fs.readdirSync(bin);
    if (entries.length !== executableNames.length || !executableNames.every(name => entries.includes(name))) {
      throw new Error(`unexpected entries in scratch bin at ${bin}`);
    }
    if (process.platform === 'win32') {
      const ancestors = [];
      for (let dir = parent; dir !== path.dirname(dir); dir = path.dirname(dir)) ancestors.unshift(dir);
      refuseReparsePoints([...ancestors, ...dirs, ...files]);
    }

    // Validate both copies before unlinking either one.
    const copies = files.map((file, index) => {
      const stat = plainStat(file);
      if (!stat.isFile() || stat.nlink !== 1n) throw new Error(`expected a private scratch executable at ${file}`);
      const sha256 = createHash('sha256').update(fs.readFileSync(file)).digest('hex');
      if (sha256 !== result.executables?.oracle?.[executableNames[index]]) {
        throw new Error(`scratch executable no longer matches the receipt at ${file}`);
      }
      return stat;
    });
    for (const [index, file] of files.entries()) {
      if (!checkDirs().every((stat, i) => sameEntry(stat, originalDirs[i]))) {
        throw new Error(`scratch directory was replaced for ${file}`);
      }
      const current = plainStat(file);
      if (!sameEntry(current, copies[index]) || current.ctimeNs !== copies[index].ctimeNs || current.nlink !== 1n) {
        throw new Error(`scratch executable was replaced at ${file}`);
      }
      fs.unlinkSync(file);
    }
  }

  return { root, cleanup };
}
