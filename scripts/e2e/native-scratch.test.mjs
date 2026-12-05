import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { runE2e } from "../ci-select.mjs";

const pass = "cli-status";
const peer = "cli-submit-pipe";
const read = file => JSON.parse(fs.readFileSync(file, "utf8"));

function fixture(t, { peerStatus = 0, missing = false, cleanupError = false, interrupted = false } = {}) {
  const work = fs.mkdtempSync(path.join(fs.realpathSync.native(os.tmpdir()), "zodchi native scratch test "));
  t.after(() => fs.rmSync(work, { recursive: true, force: true, maxRetries: 5 }));
  const out = path.join(work, "traces");
  const traces = path.join(out, "phase-2-shard-1", "rust");
  const audit = path.join(work, "owner.json");
  const outside = path.join(work, "other job");
  const sentinel = path.join(outside, "important.txt");
  const binDir = path.join(work, "candidate");
  const names = [pass, peer];
  fs.mkdirSync(outside);
  fs.writeFileSync(sentinel, "keep me");
  fs.mkdirSync(binDir);
  for (const name of ["zodchi", "zodchi-server", "zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow"]) {
    fs.writeFileSync(path.join(binDir, name + (process.platform === "win32" ? ".exe" : "")), name);
  }
  const coverageManifest = path.join(work, "coverage.json");
  fs.writeFileSync(coverageManifest, JSON.stringify({
    runner: "rust",
    scenarios: names.map(id => ({
      id,
      rust: { file: ["rust", "crates", "zodchi-e2e", "src", "scenarios", "gateway_jobs.rs"].join("/") },
    })),
  }));
  const config = path.join(work, "config.json");
  fs.writeFileSync(config, JSON.stringify({
    work, traces, audit, outside, names, peer, peerStatus, missing, cleanupError, interrupted,
  }));
  const fake = path.join(work, "fake.mjs");
  fs.writeFileSync(fake, String.raw`
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
const cfg = JSON.parse(fs.readFileSync(process.argv[2], "utf8"));
const args = process.argv.slice(3);
if (args[0] === "--list") {
  console.log(JSON.stringify(cfg.names));
} else if (args[0] === "--ordinary-scratch-owner") {
  const names = args.slice(1);
  const root = fs.mkdtempSync(path.join(cfg.work, "owned-"));
  fs.writeSync(1, JSON.stringify(root) + "\n");
  const request = fs.readFileSync(0, "utf8");
  if (!request) {
    fs.writeFileSync(cfg.audit, JSON.stringify({ root, abandoned: true }));
    process.exit(0);
  }
  const completed = JSON.parse(request);
  const released = completed.filter(index => index >= 0).map(index => names[index]);
  const failed = completed.filter(index => index < 0).map(index => names[-index - 1]);
  for (const name of released) {
    const trace = JSON.parse(fs.readFileSync(path.join(cfg.traces, name + ".json"), "utf8"));
    assert.equal(trace.verdict, "pass");
    assert.deepEqual(trace.assertions, [{ name: "fixture checked", passed: true }]);
    assert.equal(trace.commands[0].stdoutBytes, undefined);
    assert.equal(trace.commands[0].stdout, "trace");
    assert.equal(fs.readFileSync(path.join(root, name, "world", "events.jsonl"), "utf8"), "{}\n");
  }
  fs.writeFileSync(cfg.audit, JSON.stringify({ root, released, failed }));
  if (cfg.cleanupError) {
    process.exitCode = 1;
  } else if (released.length === names.length) {
    fs.rmSync(root, { recursive: true });
  } else {
    for (const name of released) fs.rmSync(path.join(root, name), { recursive: true });
  }
} else {
  const name = args.at(-1);
  assert.equal(process.env.TMPDIR, cfg.work);
  assert.equal(process.env.TMP, cfg.work);
  assert.equal(process.env.TEMP, cfg.work);
  if (name === cfg.peer && cfg.interrupted) process.kill(process.pid, "SIGTERM");
  const raw = args[args.indexOf("--out") + 1];
  const world = args[args.indexOf("--scratch-root") + 1];
  fs.writeFileSync(path.join(world, "events.jsonl"), "{}\n");
  const code = name === cfg.peer ? cfg.peerStatus : 0;
  if (code !== 0) fs.writeSync(2, "assertion failed: fixture checked\n");
  if (name !== cfg.peer || !cfg.missing) {
    fs.writeFileSync(path.join(raw, name + ".json"), JSON.stringify({
      scenario: name,
      root: cfg.outside,
      verdict: ["pass", "fail", "blocked"][code],
      commands: [{ stdout: "trace", stdoutBytes: [116] }],
      assertions: [{ name: "fixture checked", passed: code === 0 }],
    }));
  }
  process.exitCode = code;
}
`);
  const run = (plan, options) => runE2e(plan, out, {
    ordinaryNativeScratch: true,
    env: { CI_E2E_SHARDS: "1" },
    rust: [process.execPath, fake, config],
    binDir,
    coverageManifest,
    scratchParent: work,
    ...options,
  });
  return { run, audit, traces, sentinel, work, binDir, coverageManifest };
}

function launcherFixture(t) {
  const { work, binDir, coverageManifest } = fixture(t);
  const scripts = path.join(work, "scripts");
  const oracle = path.join(scripts, "e2e", "oracle");
  fs.mkdirSync(oracle, { recursive: true });
  fs.copyFileSync(coverageManifest, path.join(oracle, "manifest.json"));
  const source = path.join(work, read(coverageManifest).scenarios[0].rust.file);
  fs.mkdirSync(path.dirname(source), { recursive: true });
  fs.writeFileSync(source, "");
  for (const name of ["e2e.mjs", "ci-select.mjs"]) {
    fs.copyFileSync(new URL("../" + name, import.meta.url), path.join(scripts, name));
  }
  fs.writeFileSync(path.join(binDir, process.platform === "win32" ? "zodchi-e2e.exe" : "zodchi-e2e"), "");
  const launch = (args, childResult) => {
    const preload = path.join(work, "subprocess.cjs");
    fs.writeFileSync(preload, `
      require("node:child_process").spawnSync = () => (${JSON.stringify(childResult ?? {})});
      require("node:module").syncBuiltinESMExports();
    `);
    const env = { ...process.env, TMPDIR: work, TEMP: work, TMP: work };
    delete env.ZODCHI_E2E_KEEP;
    const result = spawnSync(process.execPath, ["--require", preload, path.join(scripts, "e2e.mjs"), ...args], {
      cwd: work, env, encoding: "utf8", timeout: 60_000,
    });
    assert.ifError(result.error);
    return result;
  };
  return { work, binDir, launch, traceRoot: path.join(work, ".agent-tmp", "e2e-traces") };
}

test("selected passing scenarios release their owned shard after publishing their traces", async t => {
  const { run, audit, traces, sentinel } = fixture(t);
  assert.equal(await run({ mode: "selected", scenarios: [pass, peer] }), 0);
  const { root, released } = read(audit);
  assert.deepEqual([...released].sort(), [pass, peer].sort());
  assert.equal(fs.existsSync(root), false);
  assert.equal(read(path.join(traces, `${pass}.json`)).verdict, "pass");
  assert.equal(fs.readFileSync(sentinel, "utf8"), "keep me");
});

test("an old failure expires even when fewer than three runs exist", async t => {
  const { pruneTraces } = await import("../e2e.mjs");
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-traces-test-"));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const now = Date.now();
  for (const [name, state, age] of [["run-recent", "pass", 0], ["run-old", "fail", 8]]) {
    const dir = path.join(base, name);
    fs.mkdirSync(dir);
    fs.writeFileSync(path.join(dir, ".retention.json"), JSON.stringify({ state, finished: now - age * 86400000 }));
  }
  pruneTraces(base, now);
  assert.deepEqual(fs.readdirSync(base), ["run-recent"]);
});

test("full dispatch keeps a blocked world with a diagnostic receipt when raw JSON is absent", async t => {
  const { run, audit, traces, sentinel } = fixture(t, { peerStatus: 2, missing: true });
  assert.equal(await run({ mode: "full", scenarios: [] }), 2);
  const { root, released } = read(audit);
  assert.deepEqual(released, [pass]);
  assert.equal(fs.existsSync(path.join(root, pass)), false);

  const world = path.join(root, peer, "world");
  const raw = path.join(root, peer, "out");
  const directories = fs.readdirSync(traces).filter(name => name.startsWith(`${peer}-diagnostics-`));
  assert.equal(directories.length, 1);
  const receipt = read(path.join(traces, directories[0], "diagnostic.json"));
  assert.equal(receipt.status, 2);
  assert.equal(receipt.receiptError, "missing regular scenario receipt");
  assert.deepEqual(receipt.evidence, { world, raw });
  assert.equal(fs.readFileSync(path.join(world, "events.jsonl"), "utf8"), "{}\n");
  assert.match(fs.readFileSync(path.join(raw, "runner.stderr"), "utf8"), /fixture checked/);
  assert.equal(fs.readFileSync(sentinel, "utf8"), "keep me");
});

test("a zero exit without a usable receipt does not authorize release", async t => {
  const { run, audit, traces } = fixture(t, { missing: true });
  assert.equal(await run({ mode: "selected", scenarios: [pass, peer] }), 1);
  const { root, released } = read(audit);
  assert.deepEqual(released, [pass]);
  assert.equal(fs.existsSync(path.join(root, peer, "world", "events.jsonl")), true);
  assert.equal(fs.existsSync(path.join(traces, `${peer}.json`)), false);
});

test("an owner cleanup error is not reported as a clean pass", async t => {
  const { run, audit, traces, sentinel } = fixture(t, { cleanupError: true });
  assert.equal(await run({ mode: "selected", scenarios: [pass] }), 1);
  const { root } = read(audit);
  assert.deepEqual(read(path.join(traces, "scratch-cleanup.json")), {
    error: "native scratch cleanup incomplete",
    root,
  });
  assert.equal(read(path.join(traces, `${pass}.json`)).verdict, "pass");
  assert.equal(fs.readFileSync(sentinel, "utf8"), "keep me");
});

test("an interrupted scenario preserves its world while releasing completed peers", { skip: process.platform === "win32" }, async t => {
  const { run, audit } = fixture(t, { interrupted: true });
  assert.equal(await run({ mode: "selected", scenarios: [pass, peer] }), 3);
  const { root, released } = read(audit);
  assert.deepEqual(released, [pass]);
  assert.equal(fs.existsSync(path.join(root, peer, "world")), true);
});

test("confirmed failures are reported independently from passing scenarios", async t => {
  const { run, audit } = fixture(t, { peerStatus: 1 });
  assert.equal(await run({ mode: "selected", scenarios: [pass, peer] }), 1);
  const { root, released, failed } = read(audit);
  assert.deepEqual(released, [pass]);
  assert.deepEqual(failed, [peer]);
  assert.equal(fs.existsSync(path.join(root, peer, "world")), true);
});

test("scratch expiry ignores unrecorded retry directories", async t => {
  const { expireAdapterScratch } = await import("../ci-select.mjs");
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-expiry-test-"));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const unrelated = path.join(base, "zodchi-delete-ci-operator");
  const retry = path.join(base, "zodchi-ci-rust-retry");
  fs.mkdirSync(unrelated);
  fs.mkdirSync(retry);
  fs.writeFileSync(path.join(base, ".zodchi-delete-zodchi-ci-rust-retry"), "zodchi cleanup\n");
  expireAdapterScratch(base);
  assert.equal(fs.existsSync(unrelated), true);
  assert.equal(fs.existsSync(retry), false);
});

test("explicit trace and receipt destinations are rejected before creating output or pruning", t => {
  const { work, launch, traceRoot } = launcherFixture(t);
  const dir = path.join(traceRoot, "run-old");
  fs.mkdirSync(dir, { recursive: true });
  const record = path.join(traceRoot, ".zodchi-delete-run-old");
  fs.writeFileSync(record, "zodchi cleanup\n");
  const receipt = path.join(dir, "..receipt");
  fs.writeFileSync(receipt, "original");
  const external = path.join(work, "external");
  for (const flags of [["--record", receipt], ["--out", external, "--record", receipt],
    ["--out", traceRoot], ["--out", path.join(dir, "nested")]]) {
    const result = launch([...flags, pass]);
    assert.equal(result.status, 1, result.stderr);
    assert.match(result.stderr, /outside managed trace and scratch roots/);
    assert.equal(fs.readFileSync(receipt, "utf8"), "original");
    assert.equal(fs.existsSync(external), false);
    assert.deepEqual(fs.readdirSync(dir), ["..receipt"]);
    assert.equal(fs.readFileSync(record, "utf8"), "zodchi cleanup\n");
  }
});

test("trace pruning ignores bare retry names", async t => {
  const { pruneTraces } = await import("../e2e.mjs");
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-traces-test-"));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const dir = path.join(base, "run-old");
  fs.mkdirSync(dir);
  fs.mkdirSync(path.join(base, "delete-run-operator"));
  fs.writeFileSync(path.join(dir, ".retention.json"), JSON.stringify({ state: "fail", finished: 0 }));
  pruneTraces(base, Date.now());
  assert.equal(fs.existsSync(dir), false);
  assert.equal(fs.existsSync(path.join(base, "delete-run-operator")), true);
});

test("an existing receipt symlink is rejected before its target is opened", t => {
  const { work, launch, traceRoot } = launcherFixture(t);
  const target = path.join(work, "receipt.json");
  const link = path.join(work, "receipt-link");
  fs.writeFileSync(target, "original");
  fs.symlinkSync(target, link, "file");
  const result = launch(["--record", link, pass]);
  assert.equal(result.status, 1, result.stderr);
  assert.match(result.stderr, /--record must name a regular file/);
  assert.equal(fs.readFileSync(target, "utf8"), "original");
  assert.equal(fs.existsSync(traceRoot), false);
});

test("managed scratch destinations and directory aliases are rejected before the startup sweep", async t => {
  const { work, run } = fixture(t);
  const plan = { mode: "selected", scenarios: [pass] };
  const outside = path.join(work, "record.json");
  for (const prefix of ["zodchi-ci-rust-", "zodchi-native-owner-", "zodchi-e2e-"]) {
    const world = path.join(work, prefix + "old");
    const empty = path.join(world, "empty");
    fs.mkdirSync(empty, { recursive: true });
    const marker = path.join(world, ".zodchi-e2e-failed");
    fs.writeFileSync(marker, "failed\n");
    fs.utimesSync(marker, new Date(0), new Date(0));
    const alias = path.join(work, "alias-" + prefix);
    fs.symlinkSync(world, alias, process.platform === "win32" ? "junction" : "dir");
    for (const options of [{ record: path.join(alias, "..receipt") }, { record: outside, scratchRoot: empty }]) {
      await assert.rejects(run(plan, options), /outside managed trace and scratch roots/);
      assert.ok(fs.existsSync(marker));
    }
    await assert.rejects(runE2e(plan, path.join(alias, "traces"), { scratchParent: work }), /--out must be outside/);
    assert.ok(fs.existsSync(empty));
  }
});

test("only completed build and registry failures mark their trace", t => {
  const { work, binDir, launch } = launcherFixture(t);
  for (const [stage, args] of [["build", []], ["list", ["--no-build", "--bin-dir", binDir]]]) {
    for (const [name, error, signal, expected] of [
      ["missing", { code: "ENOENT", message: "executable missing" }, null, 1],
      ["signal", null, "SIGTERM", 3],
      ["timeout", { code: "ETIMEDOUT", message: "timed out" }, null, 3],
    ]) {
      const base = path.join(work, stage + "-" + name);
      const result = launch([...args, "--out", base, pass], { status: null, signal, error });
      assert.equal(result.status, expected, result.stderr);
      assert.match(result.stderr, stage === "build" ? /Cargo build/ : /Could not list Rust scenarios/);
      const [dir] = fs.readdirSync(base);
      const marker = path.join(base, dir, ".retention.json");
      if (expected === 1) assert.equal(read(marker).state, "fail");
      else assert.equal(fs.existsSync(marker), false);
    }
  }
});

test("a busy passing adapter world is retried after a mixed shard", async t => {
  const { work, run } = fixture(t, { peerStatus: 1 });
  const original = fs.rmSync;
  let busyWorld;
  const removal = t.mock.method(fs, "rmSync", (target, options) => {
    if (path.basename(target) === pass && path.basename(path.dirname(target)).startsWith("zodchi-ci-rust-")) {
      busyWorld = target;
      throw new Error("fixture file still in use");
    }
    return original(target, options);
  });
  assert.equal(await run({ mode: "selected", scenarios: [pass, peer] }, { ordinaryNativeScratch: false }), 1);
  removal.mock.restore();
  const shard = path.dirname(busyWorld);
  const record = path.join(shard, ".zodchi-delete-" + pass);
  assert.equal(fs.readFileSync(record, "utf8"), "zodchi cleanup\n");
  const failure = path.join(shard, peer, ".zodchi-e2e-failed");
  assert.ok(fs.existsSync(failure));
  const { expireAdapterScratch } = await import("../ci-select.mjs");
  expireAdapterScratch(work);
  assert.equal(fs.existsSync(busyWorld), false);
  assert.equal(fs.existsSync(record), false);
  assert.ok(fs.existsSync(failure));
});

test("kept and recorded adapter worlds survive subsequent sweeps", async t => {
  const { expireAdapterScratch } = await import("../ci-select.mjs");
  const { work, run } = fixture(t, { peerStatus: 1 });
  const record = path.join(work, "receipt.json");
  const plan = { mode: "selected", scenarios: [peer] };
  assert.equal(await run(plan, { keep: true }), 1);
  assert.equal(await run(plan, { record }), 1);
  expireAdapterScratch(work, Date.now() + 8 * 86400000);
  const shards = fs.readdirSync(work).filter(name => name.startsWith("zodchi-ci-rust-"));
  assert.equal(shards.length, 2);
  for (const shard of shards) {
    const world = path.join(work, shard, peer, "world");
    assert.equal(fs.readFileSync(path.join(world, "events.jsonl"), "utf8"), "{}\n");
  }
  assert.equal(read(record).verdict, "fail");
});

test("trace pruning retries only a recorded deletion", async t => {
  const { pruneTraces } = await import("../e2e.mjs");
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-traces-test-"));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  fs.mkdirSync(path.join(base, "run-partial"));
  fs.writeFileSync(path.join(base, ".zodchi-delete-run-partial"), "zodchi cleanup\n");
  pruneTraces(base);
  assert.deepEqual(fs.readdirSync(base), []);
});

test("trace retention protects recent failures and unknown runs", async t => {
  const { pruneTraces } = await import("../e2e.mjs");
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-traces-test-"));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const now = Date.now();
  const day = 86400 * 1000;
  for (const [name, state, age] of [["run-a", "pass", 0], ["run-b", "pass", 1], ["run-c", "pass", 2], ["run-d", "fail", 3], ["run-e", "fail", 8], ["run-f", "pass", 9]]) {
    const dir = path.join(base, name);
    fs.mkdirSync(dir);
    fs.writeFileSync(path.join(dir, ".retention.json"), JSON.stringify({ state, finished: now - age * day }));
  }
  fs.mkdirSync(path.join(base, "run-interrupted"));
  pruneTraces(base, now);
  assert.deepEqual(fs.readdirSync(base).sort(), ["run-a", "run-b", "run-c", "run-d", "run-interrupted"]);
});


test("adapter expiry removes only old completed failures", async t => {
  const { expireAdapterScratch } = await import("../ci-select.mjs");
  const base = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-expiry-test-"));
  t.after(() => fs.rmSync(base, { recursive: true, force: true }));
  const now = Date.now();
  for (const name of ["old", "recent", "interrupted"]) {
    const dir = path.join(base, `zodchi-ci-rust-${name}`);
    fs.mkdirSync(dir);
    if (name !== "interrupted") {
      const marker = path.join(dir, ".zodchi-e2e-failed");
      fs.writeFileSync(marker, "failed");
      const age = name === "old" ? 8 : 1;
      fs.utimesSync(marker, new Date(now - age * 86400000), new Date(now - age * 86400000));
    }
  }
  expireAdapterScratch(base, now);
  assert.deepEqual(fs.readdirSync(base).sort(), ["zodchi-ci-rust-interrupted", "zodchi-ci-rust-recent"]);
});
