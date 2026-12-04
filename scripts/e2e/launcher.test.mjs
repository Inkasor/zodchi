import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";

const binaries = ["zodchi", "zodchi-server", "zodchi-e2e", "zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow"];
const exe = name => name + (process.platform === "win32" ? ".exe" : "");

function fixture(t) {
  const work = fs.mkdtempSync(path.join(fs.realpathSync.native(os.tmpdir()), "zodchi launcher "));
  t.after(() => fs.rmSync(work, { recursive: true, force: true, maxRetries: 5 }));
  const scripts = path.join(work, "scripts");
  const launcher = path.join(scripts, "e2e.mjs");
  fs.mkdirSync(scripts);
  fs.copyFileSync(new URL("../e2e.mjs", import.meta.url), launcher);
  // Exercise the CLI independently of the CI registry and platform-specific driver behavior.
  fs.writeFileSync(path.join(scripts, "ci-select.mjs"), `
    export function parseJobs(value = "1") {
      if (!/^[1-8]$/.test(value)) throw new Error("invalid jobs");
      return Number(value);
    }
    export function runE2e(plan, out, { binDir, env, keep, record, scratchRoot }) {
      console.log("dispatch " + JSON.stringify({ plan, out, binDir, keep, record, scratchRoot,
        jobs: env.CI_E2E_SHARDS, shard: env.CI_E2E_SHARD, browserShards: env.CI_E2E_BROWSER_SHARDS }));
      return Number(env.STUB_E2E_STATUS || 0);
    }
  `);
  const preload = path.join(work, "stub-cargo.cjs");
  fs.writeFileSync(preload, `
    const fs = require("node:fs");
    const path = require("node:path");
    const cp = require("node:child_process");
    const spawnSync = cp.spawnSync;
    cp.spawnSync = (program, args, options) => {
      if (program !== "cargo") return spawnSync(program, args, options);
      fs.writeFileSync("cargo-args.json", JSON.stringify(args));
      if (process.env.STUB_CARGO_FAIL) return { status: 101, stdout: "", stderr: "stub cargo error" };
      const dir = path.resolve(process.env.CARGO_TARGET_DIR, "custom-target", args[2]);
      fs.mkdirSync(dir, { recursive: true });
      const stdout = ${JSON.stringify(binaries)}.map(name => {
        const executable = path.join(dir, name + (process.platform === "win32" ? ".exe" : ""));
        fs.writeFileSync(executable, "");
        return JSON.stringify({ reason: "compiler-artifact", executable, target: { name, kind: ["bin"] } });
      }).join("\\n");
      return { status: 0, stdout, stderr: "" };
    };
    require("node:module").syncBuiltinESMExports();
  `);

  const makeBinaries = dir => {
    fs.mkdirSync(dir, { recursive: true });
    for (const name of binaries) fs.writeFileSync(path.join(dir, exe(name)), "");
    return dir;
  };
  const launch = (args, extraEnv = {}) => {
    const proc = spawnSync(process.execPath, ["--require", preload, launcher, ...args], {
      cwd: work,
      env: { ...process.env, CARGO_TARGET_DIR: "cargo target", ...extraEnv },
      encoding: "utf8",
      timeout: 15_000,
    });
    assert.ifError(proc.error);
    const dispatch = /^dispatch (.+)$/m.exec(proc.stdout);
    return { ...proc, dispatch: dispatch && JSON.parse(dispatch[1]) };
  };
  return { work, makeBinaries, launch };
}

test("selected launch uses the custom candidate and keeps the caller's trace files", t => {
  const { work, makeBinaries, launch } = fixture(t);
  const binDir = makeBinaries(path.join(work, "candidate [one]"));
  const traces = path.join(work, "trace [one]");
  fs.mkdirSync(traces);
  const existing = path.join(traces, "previous.txt");
  fs.writeFileSync(existing, "keep me");
  const result = launch(["--no-build", "--bin-dir", "candidate [one]", "--out", "trace [one]", "--jobs", "3",
    "--keep", "cli-status", "flow-entry-local", "cli-status"], {
    CI_E2E_SHARD: "0", CI_E2E_BROWSER_SHARDS: "2", STUB_E2E_STATUS: "2",
  });
  assert.equal(result.status, 2, result.stderr);
  assert.deepEqual(result.dispatch.plan, { mode: "selected", scenarios: ["cli-status", "flow-entry-local"] });
  assert.equal(result.dispatch.binDir, binDir);
  assert.equal(result.dispatch.jobs, "3");
  assert.equal(result.dispatch.shard, undefined);
  assert.equal(result.dispatch.browserShards, undefined);
  assert.equal(result.dispatch.keep, true);
  assert.equal(path.dirname(result.dispatch.out), traces);
  assert.equal(fs.readFileSync(existing, "utf8"), "keep me");
  assert.equal(fs.existsSync(path.join(work, "cargo-args.json")), false);
});

test("builds the locked workspace binaries and routes all scenarios using Cargo's artifact directory", t => {
  const { work, launch } = fixture(t);
  for (const [flags, profile] of [[[], "e2e-check"], [["--cargo-profile", "debug"], "dev"],
    [["--cargo-profile", "release"], "release"]]) {
    const result = launch(flags, { ZODCHI_E2E_JOBS: "1" });
    assert.equal(result.status, 0, result.stderr);
    const cargoArgs = JSON.parse(fs.readFileSync(path.join(work, "cargo-args.json"), "utf8"));
    assert.deepEqual(cargoArgs, ["build", "--profile", profile, "--locked", "--manifest-path",
      path.join(work, "rust", "Cargo.toml"), "-p", "zodchi-cli", "-p", "zodchi-server", "-p", "zodchi-e2e",
      "--bins", "--message-format=json-render-diagnostics"]);
    assert.deepEqual(result.dispatch.plan, { mode: "full", scenarios: [] });
    assert.equal(result.dispatch.binDir, path.join(work, "cargo target", "custom-target", profile));
    assert.equal(result.dispatch.jobs, "1");
  }
});

test("no-build resolves the debug and release directories and reports missing native fakes", t => {
  const { work, makeBinaries, launch } = fixture(t);
  for (const profile of ["debug", "release"]) {
    const binDir = makeBinaries(path.join(work, "cargo target", profile));
    const result = launch(["--no-build", "--cargo-profile", profile, "cli-status"]);
    assert.equal(result.status, 0, result.stderr);
    assert.equal(result.dispatch.binDir, binDir);
  }
  fs.unlinkSync(path.join(work, "cargo target", "release", exe("zodchi-e2e-fake-codex-flow")));
  const missing = launch(["--no-build", "--cargo-profile", "release"]);
  assert.equal(missing.status, 1);
  assert.match(missing.stderr, /Missing binaries.*zodchi-e2e-fake-codex-flow/);
  assert.equal(missing.dispatch, null);
});

test("single-scenario recording passes explicit paths and rejects an occupied scratch root", t => {
  const { work, makeBinaries, launch } = fixture(t);
  makeBinaries(path.join(work, "cargo target", "e2e-check"));
  const scratch = path.join(work, "scratch [one]");
  fs.mkdirSync(scratch);
  const options = ["--no-build", "--record", "raw record.json", "--scratch-root", "scratch [one]"];
  const result = launch([...options, "flow-package-budget"]);
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.dispatch.record, path.join(work, "raw record.json"));
  assert.equal(result.dispatch.scratchRoot, fs.realpathSync.native(scratch));
  assert.equal(result.dispatch.keep, true);
  const other = launch([...options, "flow-package-budget", "cli-status"]);
  assert.equal(other.status, 1);
  assert.match(other.stderr, /--record requires a single scenario/);
  const sentinel = path.join(scratch, "important.txt");
  fs.writeFileSync(sentinel, "keep me");
  const occupied = launch([...options, "flow-package-budget"]);
  assert.equal(occupied.status, 1);
  assert.match(occupied.stderr, /scratch root must be empty/);
  assert.equal(fs.readFileSync(sentinel, "utf8"), "keep me");
});

test("reports the Cargo failure and its log before invoking the suite", t => {
  const { work, launch } = fixture(t);
  const result = launch(["--out", "trace", "cli-status"], { STUB_CARGO_FAIL: "1" });
  assert.equal(result.status, 1);
  assert.match(result.stderr, /Cargo build --profile e2e-check failed \(exit 101\)/);
  assert.equal(result.dispatch, null);
  const traces = path.join(work, "trace");
  const [run] = fs.readdirSync(traces);
  assert.equal(fs.readFileSync(path.join(traces, run, "build.log"), "utf8"), "stub cargo error");
});
