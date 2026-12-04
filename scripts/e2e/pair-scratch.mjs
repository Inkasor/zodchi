import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';

const executableNames = ['zodchi.exe', 'zodchi-server.exe'];

function plainStat(file) {
  const stat = fs.lstatSync(file, { bigint: true });
  if (stat.isSymbolicLink() || path.relative(file, fs.realpathSync(file)) !== '') {
    throw new Error(`expected a plain scratch path at ${file}`);
  }
  return stat;
}

const sameEntry = (a, b) => a.dev === b.dev && a.ino === b.ino;

function refuseReparsePoints(paths, trees = []) {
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
function Check-Tree($file) {
  $item = Get-Item -LiteralPath $file -Force
  if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'reparse point' }
  if ($item.PSIsContainer) {
    foreach ($child in (Get-ChildItem -LiteralPath $file -Force)) { Check-Tree $child.FullName }
  }
}
foreach ($tree in (ConvertFrom-Json -InputObject $env:ZODCHI_PAIR_CLEANUP_TREES)) { Check-Tree $tree }
`], {
    env: { ...process.env, ZODCHI_PAIR_CLEANUP_PATHS: JSON.stringify(paths), ZODCHI_PAIR_CLEANUP_TREES: JSON.stringify(trees) },
    encoding: 'utf8', windowsHide: true, timeout: 60000,
  });
  if (result.error?.code === 'ETIMEDOUT') throw new Error('reparse point check timed out after 60 s');
  if (result.status !== 0) throw new Error(result.error?.message || result.stderr?.trim() || 'reparse point check failed');
}

export function createPairScratch(parent) {
  const root = fs.mkdtempSync(path.join(parent, 'zodchi-pair-'));
  const owner = fs.lstatSync(root, { bigint: true });
  const node = path.join(root, 'node');
  const bin = path.join(node, 'bin');
  const dirs = [root, node, bin];
  const files = executableNames.map(name => path.join(bin, name));
  const lanes = new Map();

  function createLane(name) {
    if (!['node', 'rust'].includes(name) || lanes.has(name)) throw new Error('invalid or already created pair scratch lane');
    const dir = path.join(root, name);
    fs.mkdirSync(dir);
    const stat = plainStat(dir);
    if (!stat.isDirectory()) throw new Error(`expected a scratch directory at ${dir}`);
    lanes.set(name, stat);
    return dir;
  }

  function cleanup(result, keepBinaries, keepScratch = false) {
    if (keepScratch || result.verdict !== 'pass') return;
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

    const eligible = ['flow-wave-validate', 'flow-isolated-apply'].includes(result.scenario) && result.mutation === null;
    const selected = [];
    if (eligible) {
      let rootStat;
      try { rootStat = plainStat(root); } catch { throw new Error(`scratch root was replaced at ${root}`); }
      if (!rootStat.isDirectory() || !sameEntry(owner, rootStat)) throw new Error(`scratch root was replaced at ${root}`);
      for (const name of ['node', 'rust']) {
        if (!lanes.has(name)) throw new Error(`pair scratch lane is not owned: ${name}`);
        const lane = path.join(root, name);
        let laneStat;
        try { laneStat = plainStat(lane); } catch { throw new Error(`pair scratch lane was replaced: ${name}`); }
        if (!laneStat.isDirectory() || !sameEntry(lanes.get(name), laneStat)) throw new Error(`pair scratch lane was replaced: ${name}`);
        try {
          const seed = path.join(lane, 'flow-seed');
          const repo = path.join(seed, 'repo');
          const seedStat = plainStat(seed), repoStat = plainStat(repo), gitStat = plainStat(path.join(repo, '.git'));
          if (![seedStat, repoStat, gitStat].every(stat => stat.isDirectory())) throw new Error('not a directory');
          const walk = dir => {
            for (const entry of fs.readdirSync(dir)) {
              const child = path.join(dir, entry), stat = fs.lstatSync(child);
              if (stat.isSymbolicLink() || (!stat.isDirectory() && !stat.isFile())) throw new Error('not plain');
              if (stat.isDirectory()) walk(child);
            }
          };
          if (process.platform !== 'win32') walk(repo);
          selected.push({ lane, laneStat, seed, seedStat, repo, repoStat });
        } catch { throw new Error(`pair scratch tree is not plain: ${lane}`); }
      }
    }
    const removeBins = process.platform === 'win32' && !keepBinaries;
    if (!removeBins && !selected.length) return;
    const originalDirs = removeBins ? checkDirs() : [];
    if (removeBins) {
      const entries = fs.readdirSync(bin);
      if (entries.length !== executableNames.length || !executableNames.every(name => entries.includes(name))) {
        throw new Error(`unexpected entries in scratch bin at ${bin}`);
      }
    }
    if (process.platform === 'win32') {
      const ancestors = [];
      for (let dir = parent; dir !== path.dirname(dir); dir = path.dirname(dir)) ancestors.unshift(dir);
      try { refuseReparsePoints([...ancestors, root, ...selected.flatMap(x => [x.lane, x.seed, x.repo]), ...(removeBins ? [...dirs, ...files] : [])], selected.map(x => x.repo)); }
      catch (error) { if (selected.length) throw new Error(`pair scratch tree is not plain: ${error.message}`); throw error; }
    }
    let copies = [];
    if (removeBins) {
    // Validate both copies before unlinking either one.
    copies = files.map((file, index) => {
      const stat = plainStat(file);
      if (!stat.isFile() || stat.nlink !== 1n) throw new Error(`expected a private scratch executable at ${file}`);
      const sha256 = createHash('sha256').update(fs.readFileSync(file)).digest('hex');
      if (sha256 !== result.executables?.oracle?.[executableNames[index]]) {
        throw new Error(`scratch executable no longer matches the receipt at ${file}`);
      }
      return stat;
    });
    }
    for (const item of selected) {
      try {
        if (!sameEntry(owner, plainStat(root)) || !sameEntry(item.laneStat, plainStat(item.lane)) ||
            !sameEntry(item.seedStat, plainStat(item.seed)) || !sameEntry(item.repoStat, plainStat(item.repo))) throw new Error('changed');
      } catch { throw new Error(`pair scratch changed before removal: ${item.repo}`); }
      try { fs.rmSync(item.repo, { recursive: true, force: false, maxRetries: 3 }); }
      catch (error) { throw new Error(`pair scratch removal failed: ${error.message}`); }
    }
    if (!removeBins) return;
    for (const [index, file] of files.entries()) {
      try {
        if (!checkDirs().every((stat, i) => sameEntry(stat, originalDirs[i]))) {
          throw new Error(`scratch directory was replaced for ${file}`);
        }
        const current = plainStat(file);
        if (!sameEntry(current, copies[index]) || current.ctimeNs !== copies[index].ctimeNs || current.nlink !== 1n) {
          throw new Error(`scratch executable was replaced at ${file}`);
        }
      } catch (error) {
        if (eligible) throw new Error(`pair scratch changed before removal: ${file}`);
        throw error;
      }
      try { fs.unlinkSync(file); } catch (error) { throw new Error(`pair scratch removal failed: ${error.message}`); }
    }
  }

  return { root, createLane, cleanup };
}
