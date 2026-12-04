#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { parseJobs, runE2e } from "./ci-select.mjs";

const root = fileURLToPath(new URL("../", import.meta.url));
const exe = name => name + (process.platform === "win32" ? ".exe" : "");
const binaries = ["zodchi", "zodchi-server", "zodchi-e2e", "zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow"];
const usage = `Usage: npm run e2e -- [options] [scenario ...]

Run the native E2E suite, or only the named scenarios.

  --cargo-profile NAME  check (default, builds e2e-check), debug (dev), or release
  --no-build            Use previously built binaries
  --bin-dir DIR         Use a separate candidate directory with --no-build
  --out DIR             Store traces in a new run directory under DIR
                        (default: .agent-tmp/e2e-traces)
  --jobs 1-8            Parallel shards (default: automatic; ZODCHI_E2E_JOBS overrides)
  --keep                Keep native scratch directories after a pass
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
  if (result.status !== 0) {
    const reason = result.error?.message ?? result.signal ?? `exit ${result.status}`;
    console.error(`Cargo build --profile ${profile} failed (${reason}). Build log: ${log}`);
    return { status: 1 };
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

async function main() {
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

  const record = values.record && path.resolve(values.record);
  if (record) {
    const existing = fs.lstatSync(record, { throwIfNoEntry: false });
    if (existing && !existing.isFile()) throw new Error(`--record must name a regular file: ${record}`);
  }
  const scratchRoot = values["scratch-root"] && fs.realpathSync.native(values["scratch-root"]);
  if (scratchRoot && fs.readdirSync(scratchRoot).length) throw new Error("scratch root must be empty");

  let binDir = customBinDir
    ? path.resolve(customBinDir)
    : path.resolve(process.env.CARGO_TARGET_DIR || path.join(root, "rust", "target"), cargoDir);
  const traceRoot = path.resolve(values.out ?? path.join(root, ".agent-tmp", "e2e-traces"));
  fs.mkdirSync(traceRoot, { recursive: true });
  const out = fs.mkdtempSync(path.join(traceRoot, "run-"));
  if (!noBuild) {
    const built = build(buildProfile, out);
    if (built.status !== 0) return built.status;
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
  // The native CI adapter owns scratch retention and publishes the raw receipt to record when requested.
  return runE2e(plan, out, {
    binDir, env, keep: Boolean(values.keep || record), record, scratchRoot,
    ordinaryNativeScratch: !values.keep && !record && !scratchRoot,
    hostOwnsFlowWorkers: process.platform === "win32" && Boolean(process.env.ZODCHI_VERIFY_REPOSITORY),
  });
}

try {
  process.exitCode = await main();
} catch (error) {
  console.error(`E2E: ${error.message}`);
  process.exitCode = 1;
}
