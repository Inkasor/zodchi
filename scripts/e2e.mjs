#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";

const root = fileURLToPath(new URL("../", import.meta.url));
const defaultTraceRoot = path.join(root, ".agent-tmp", "e2e-traces");
const exe = name => name + (process.platform === "win32" ? ".exe" : "");
const binaries = ["zodchi", "zodchi-server", "zodchi-e2e", "zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow"];

function resolveDestination(value) {
  let current = path.resolve(value);
  const suffix = [];
  while (!fs.lstatSync(current, { throwIfNoEntry: false })) {
    const parent = path.dirname(current);
    if (parent === current) break;
    suffix.unshift(path.basename(current));
    current = parent;
  }
  return path.join(fs.realpathSync.native(current), ...suffix);
}

export function explicitDestination(option, value, scratchParent = os.tmpdir()) {
  if (value === undefined) return undefined;
  const original = path.resolve(value);
  if (option === "--record") {
    const info = fs.lstatSync(original, { throwIfNoEntry: false });
    if (info && !info.isFile()) throw new Error(`--record must name a regular file: ${original}`);
  }
  const destination = resolveDestination(original);
  // Check both spellings so a directory alias cannot hide a managed destination.
  const traceRoot = resolveDestination(defaultTraceRoot);
  const tempRoots = [...new Set([scratchParent, os.tmpdir()])].map(resolveDestination);
  for (const candidate of [original, destination]) {
    const trace = path.relative(traceRoot, candidate);
    const insideTrace = !path.isAbsolute(trace) && trace !== ".." && !trace.startsWith(`..${path.sep}`);
    const insideWorld = tempRoots.some(parent => {
      const [name] = path.relative(parent, candidate).split(path.sep);
      return /^(?:zodchi-ci-rust-|zodchi-native-owner-|zodchi-e2e-)/.test(process.platform === "win32" ? name.toLowerCase() : name);
    });
    if (insideTrace || insideWorld) {
      throw new Error(`${option} must be outside managed trace and scratch roots: ${original}`);
    }
  }
  return destination;
}

// spawnSync also returns a null status when the executable could not be launched.
export function interruptedProcess({ signal, error, status }) {
  return Boolean(signal || ["ETIMEDOUT", "EINTR", "ENOBUFS", "ABORT_ERR"].includes(error?.code) ||
    (status === null && !error));
}

const usage = `Usage: npm run e2e -- [options] [scenario ...]

Run the native E2E suite, or only the named scenarios.

  --cargo-profile NAME  check (default, builds e2e-check), debug (dev), or release
  --no-build            Use previously built binaries
  --bin-dir DIR         Use a separate candidate directory with --no-build
  --out DIR             Store traces in a new run directory under DIR
                        (default: .agent-tmp/e2e-traces)
  --jobs 1-8            Parallel shards (default: automatic; ZODCHI_E2E_JOBS overrides)
  --keep                Keep native scratch directories after a pass (also ZODCHI_E2E_KEEP)
  --record FILE         Save the raw native receipt for one scenario (implies one job)
  --scratch-root DIR    With --record, use this existing empty scratch directory
  -h, --help            Show this message`;

function build(profile, out) {
  const log = path.join(out, "build.log");
  const result = spawnSync("cargo", [
    "build", "--profile", profile, "--locked", "--manifest-path", path.join(root, "rust", "Cargo.toml"),
    "-p", "zodchi-cli", "-p", "zodchi-server", "-p", "zodchi-e2e", "--bins",
    "--message-format=json-render-diagnostics",
  ], { encoding: "utf8", maxBuffer: 64 * 1024 * 1024, windowsHide: true });
  fs.writeFileSync(log, (result.stdout ?? "") + (result.stderr ?? "") + (result.error?.message ?? ""));
  if ([-1073741502, 3221225794].includes(result.status)) {
    console.error(`Cargo could not initialize (0xC0000142, exit ${result.status}). Build log: ${log}`);
    return { status: 2 };
  }
  if (result.error || result.signal || result.status !== 0) {
    const reason = result.error?.message ?? result.signal ?? `exit ${result.status}`;
    console.error(`Cargo build --profile ${profile} failed (${reason}). Build log: ${log}`);
    return { status: interruptedProcess(result) ? 3 : 1 };
  }

  // Cargo accounts for configured target directories and target triples in the artifact paths.
  const executables = new Map();
  for (const line of result.stdout.split(/\r?\n/)) {
    if (!line.startsWith("{")) continue;
    const artifact = JSON.parse(line);
    const name = artifact.target?.name;
    if (artifact.reason !== "compiler-artifact" || !artifact.executable ||
        !artifact.target?.kind.includes("bin") || !binaries.includes(name)) continue;
    const file = path.resolve(artifact.executable);
    if (executables.has(name) && executables.get(name) !== file) {
      throw new Error(`Cargo reported multiple executables for ${name}. Build log: ${log}`);
    }
    executables.set(name, file);
  }
  const missing = binaries.filter(name => !executables.has(name));
  if (missing.length) throw new Error(`Cargo did not report executables for ${missing.join(", ")}. Build log: ${log}`);
  const binDir = path.dirname(executables.get("zodchi-e2e"));
  if (binaries.some(name => executables.get(name) !== path.join(binDir, exe(name)))) {
    throw new Error(`Cargo executables must share a binary directory. Build log: ${log}`);
  }
  console.log(`Built binaries: ${binDir}\nBuild log: ${log}`);
  return { status: 0, binDir };
}

export function removeRecordedDirectory(target, { resume = false } = {}) {
  const record = path.join(path.dirname(target), `.zodchi-delete-${path.basename(target)}`);
  if (resume) {
    try {
      if (fs.readFileSync(record, "utf8") !== "zodchi cleanup\n") return;
    } catch (error) {
      if (error.code === "ENOENT") return;
      throw error;
    }
  }
  const info = fs.lstatSync(target, { throwIfNoEntry: false });
  if (info) {
    if (!info.isDirectory() || info.isSymbolicLink()) throw new Error(`Expected a scratch or trace directory: ${target}`);
    try {
      if (!resume) fs.writeFileSync(record, "zodchi cleanup\n");
      // On Windows a process a scenario stopped can hold its folder for some seconds more.
      fs.rmSync(target, { recursive: true, force: true, ...(process.platform === "win32" ? { maxRetries: 12, retryDelay: 250 } : { maxRetries: 5 }) });
    } catch (error) {
      if (fs.lstatSync(target, { throwIfNoEntry: false })) throw error;
    }
  }
  fs.rmSync(record, { force: true });
}

// Only completed runs carry a state marker. Interrupted and explicitly kept runs
// remain untouched; failed runs expire seven days after completion.
export function pruneTraces(base, now = Date.now()) {
  const runs = [];
  for (const entry of fs.readdirSync(base, { withFileTypes: true })) {
    if (!entry.isFile() || !entry.name.startsWith(".zodchi-delete-run-")) continue;
    const target = path.join(base, entry.name.slice(".zodchi-delete-".length));
    try {
      removeRecordedDirectory(target, { resume: true });
    } catch { /* Retry on a later invocation. */ }
  }
  for (const entry of fs.readdirSync(base, { withFileTypes: true })) {
    if (!entry.isDirectory() || !entry.name.startsWith("run-")) continue;
    const dir = path.join(base, entry.name);
    try {
      const marker = JSON.parse(fs.readFileSync(path.join(dir, ".retention.json"), "utf8"));
      if (!["pass", "fail"].includes(marker.state) || !Number.isFinite(marker.finished)) continue;
      runs.push({ dir, state: marker.state, finished: marker.finished });
    } catch { /* Unknown or interrupted runs are protected. */ }
  }
  runs.sort((a, b) => b.finished - a.finished || a.dir.localeCompare(b.dir));
  for (const [index, run] of runs.entries()) {
    if (run.state === "fail" ? now - run.finished < 7 * 86400 * 1000 : index < 3) continue;
    try {
      removeRecordedDirectory(run.dir);
    } catch (error) { console.error(`Could not prune trace: ${error.message}`); }
  }
}

async function main() {
  const { parseJobs, runE2e } = await import("./ci-select.mjs");
  const { values, positionals } = parseArgs({
    allowPositionals: true,
    options: {
      "cargo-profile": { type: "string", default: "check" },
      "no-build": { type: "boolean" },
      "bin-dir": { type: "string" },
      out: { type: "string" },
      jobs: { type: "string" },
      keep: { type: "boolean" },
      record: { type: "string" },
      "scratch-root": { type: "string" },
      help: { type: "boolean", short: "h" },
    },
  });
  if (values.help) {
    console.log(usage);
    return 0;
  }
  for (const name of ["bin-dir", "out", "record", "scratch-root"]) {
    if (values[name] === "") throw new Error(`--${name} requires a path`);
  }

  const profile = values["cargo-profile"];
  if (!/^[A-Za-z0-9_][A-Za-z0-9_-]*$/.test(profile)) throw new Error("--cargo-profile requires a Cargo profile name");
  const buildProfile = profile === "check" ? "e2e-check" : profile === "debug" ? "dev" : profile;
  const cargoDir = ["dev", "test"].includes(buildProfile) ? "debug" : buildProfile === "bench" ? "release" : buildProfile;
  const jobs = values.record ? 1 : parseJobs(values.jobs ?? process.env.ZODCHI_E2E_JOBS ?? String(Math.min(4, Math.max(1, Math.floor(os.availableParallelism() / 2)))));
  console.log(`Jobs: ${jobs}`);
  const noBuild = values["no-build"];
  const customBinDir = values["bin-dir"];
  if (customBinDir && !noBuild) throw new Error("--bin-dir requires --no-build");
  if (values["scratch-root"] && !values.record) throw new Error("--scratch-root requires --record");
  if (values.record && positionals.length !== 1) {
    throw new Error("--record requires a single scenario");
  }

  const keep = Boolean(values.keep || process.env.ZODCHI_E2E_KEEP);
  const record = explicitDestination("--record", values.record);
  const scratchRoot = explicitDestination("--scratch-root", values["scratch-root"]);
  const traceRoot = explicitDestination("--out", values.out) ?? defaultTraceRoot;
  if (scratchRoot && fs.readdirSync(scratchRoot).length) throw new Error("scratch root must be empty");

  let binDir = customBinDir
    ? path.resolve(customBinDir)
    : path.resolve(process.env.CARGO_TARGET_DIR || path.join(root, "rust", "target"), cargoDir);
  fs.mkdirSync(traceRoot, { recursive: true });
  if (!values.out) pruneTraces(traceRoot);
  const out = fs.mkdtempSync(path.join(traceRoot, "run-"));
  const mark = status => {
    if (!keep && !record && status !== 3) {
      try { fs.writeFileSync(path.join(out, ".retention.json"), JSON.stringify({ state: status === 0 ? "pass" : "fail", finished: Date.now() })); }
      catch (error) { console.error(`Could not mark trace: ${error.message}`); }
    }
    return status;
  };
  try {
    if (!noBuild) {
      const built = build(buildProfile, out);
      if (built.status !== 0) return mark(built.status);
      binDir = built.binDir;
    }
    const missing = binaries.filter(name => !fs.statSync(path.join(binDir, exe(name)), { throwIfNoEntry: false })?.isFile());
    if (missing.length) {
      throw new Error(`Missing binaries in ${binDir}: ${missing.map(exe).join(", ")}. Build the suite or use --no-build --bin-dir DIR.`);
    }

    const scenarios = [...new Set(positionals)];
    const plan = { mode: scenarios.length ? "selected" : "full", scenarios };
    const env = { ...process.env, CI_E2E_SHARDS: String(jobs) };
    delete env.CI_E2E_SHARD;
    delete env.CI_E2E_BROWSER_SHARDS;
    console.log(`Traces: ${out}`);
    return mark(await runE2e(plan, out, {
      binDir, env, keep: Boolean(keep || record), record, scratchRoot, managedTrace: !values.out,
      ordinaryNativeScratch: !keep && !record && !scratchRoot,
      hostOwnsFlowWorkers: process.platform === "win32" && Boolean(process.env.ZODCHI_VERIFY_REPOSITORY),
    }));
  } catch (error) {
    console.error(`E2E: ${error.message}`);
    return mark(error.interrupted ? 3 : 1);
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().then(status => { process.exitCode = status; }).catch(error => {
    console.error(`E2E: ${error.message}`);
    process.exitCode = 1;
  });
}
