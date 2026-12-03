import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { runE2e } from "../ci-select.mjs";

const pass = "cli-status";
const peer = "cli-submit-pipe";
const read = file => JSON.parse(fs.readFileSync(file, "utf8"));

function fixture(t, { peerStatus = 0, missing = false, cleanupError = false } = {}) {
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
    work, traces, audit, outside, names, peer, peerStatus, missing, cleanupError,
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
  const completed = JSON.parse(fs.readFileSync(0, "utf8"));
  const released = completed.map(index => names[index]);
  for (const name of released) {
    const trace = JSON.parse(fs.readFileSync(path.join(cfg.traces, name + ".json"), "utf8"));
    assert.equal(trace.verdict, "pass");
    assert.deepEqual(trace.assertions, [{ name: "fixture checked", passed: true }]);
    assert.equal(trace.commands[0].stdoutBytes, undefined);
    assert.equal(trace.commands[0].stdout, "trace");
    assert.equal(fs.readFileSync(path.join(root, name, "world", "events.jsonl"), "utf8"), "{}\n");
  }
  fs.writeFileSync(cfg.audit, JSON.stringify({ root, released }));
  if (cfg.cleanupError) {
    process.exitCode = 1;
  } else if (released.length === names.length) {
    fs.rmSync(root, { recursive: true });
  } else {
    for (const name of released) fs.rmSync(path.join(root, name), { recursive: true });
  }
} else {
  const name = args.at(-1);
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
  const run = plan => runE2e(plan, out, {
    ordinaryNativeScratch: true,
    env: { CI_E2E_SHARDS: "1" },
    rust: [process.execPath, fake, config],
    binDir,
    coverageManifest,
  });
  return { run, audit, traces, sentinel };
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
