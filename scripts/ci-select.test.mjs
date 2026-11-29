import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { browserShardCount, ciShardPlan, loadCoverage, loadDurations, parseJobs, phasePlan, phaseShardLabel, runE2e, selectChanges, shardCount, shardPlan, shardResult, shardScenarios, versionOnlyChange } from "./ci-select.mjs";

const skip = { mode: "skip", scenarios: [] };
const full = { mode: "full", scenarios: [] };

test("CI triggers and job names keep pull request checks distinct from pushes", () => {
  const workflow = fs.readFileSync(new URL("../.github/workflows/ci.yml", import.meta.url), "utf8").replace(/\r\n/g, "\n");
  assert.match(workflow, /  workflow_dispatch:\s*\n  push:\s*\n    branches: \[main\]\s*\n    tags: \['\*\*'\]\s*\n  pull_request:/);
  for (const os of ["windows", "macos", "ubuntu"]) {
    assert.ok(workflow.includes(`  test-${os}:\n    name: test (${os}-latest\${{ github.event_name == 'push' && ', push' || '' }})`));
    assert.ok(workflow.includes(`  build-${os}:\n    name: build-${os}\${{ github.event_name == 'push' && ' (push)' || '' }}`));
    assert.ok(workflow.includes(`  e2e-${os}:\n    name: e2e-${os} (\${{ matrix.shard }}\${{ github.event_name == 'push' && ', push' || '' }})`));
  }
  assert.ok(workflow.includes("  select:\n    name: select${{ github.event_name == 'push' && ' (push)' || '' }}"));
});
const researchFile = "scripts/e2e/scenarios/flow-research.mjs";
const researchScenarios = [
  "flow-research-config-pin",
  "flow-research-contradicted",
  "flow-research-legacy",
  "flow-research-lock-cuts",
  "flow-research-owner-resume",
  "flow-research-unchecked",
  "flow-research-unknown",
];

test("documentation and release notes keep only the repository checks", async () => {
  assert.deepEqual(await selectChanges(["docs/verification.md", "README.ru.md", "install/release-notes.json"]), skip);
});

test("a workflow crate selects the e2e scenarios covering that workflow", async () => {
  const files = ["rust/crates/zodchi-flow-research/src/research.rs", "docs/research.md"];
  assert.deepEqual(await selectChanges(files), {
    mode: "selected",
    scenarios: [...researchScenarios, "flow-research-claude", "flow-research-deferred-fixes",
      "flow-research-drain-failed-peer", "flow-research-mixed-batch"].sort(),
  });
  const prompt = await selectChanges(["rust/crates/zodchi-flow-code-package/flows/code-package/v1/write.md"]);
  assert.equal(prompt.mode, "selected");
  assert.ok(prompt.scenarios.includes("flow-entry-local"));
  assert.ok(prompt.scenarios.includes("flow-protected"));
});

test("a scenario file selects its own registered scenarios and combines with other changes", async () => {
  assert.deepEqual(await selectChanges([researchFile]), { mode: "selected", scenarios: researchScenarios });
  const mixed = await selectChanges([researchFile, "rust/crates/zodchi-flow-unity-check/src/lib.rs"]);
  assert.deepEqual(mixed, { mode: "selected", scenarios: [...researchScenarios, "flow-unity-check-resume"] });
  const incident = await selectChanges(["scripts/e2e/scenarios/flow-incident-triage.mjs"]);
  assert.ok(incident.scenarios.includes("flow-incident-triage-fixture-bad-adapter"), "include names registered in loops");
});

test("shared code, harness inputs and unknown paths select the full suite", async () => {
  for (const file of [
    "rust/crates/zodchi-flow-engine/src/lib.rs", "rust/crates/zodchi-flow/src/lib.rs",
    "rust/crates/zodchi-core/src/lib.rs", "rust/crates/zodchi-cli/src/main.rs", "rust/crates/zodchi-server/src/main.rs",
    "rust/crates/zodchi-flow-new/src/lib.rs", "rust/Cargo.lock", "scripts/e2e.mjs", "scripts/e2e/fake-codex.mjs",
    "scripts/e2e/fixtures/incident-triage/cases/stale/skill.md", "roles/incident-classify.md",
    "scripts/e2e/scenarios/flow-missing.mjs", ".github/workflows/ci.yml",
  ]) {
    assert.deepEqual(await selectChanges([researchFile, file]), full, file);
  }
  assert.deepEqual(await selectChanges([]), full);
});

test("version-only recognition preserves all other manifest and lockfile changes", async () => {
  const manifest = '[workspace.package]\nversion = "1.0.3"\n[workspace.dependencies]\nhex = "0.4"\n';
  const json = '{\n  "name": "zodchi",\n  "version": "1.0.3",\n  "private": true\n}\n';
  const lock = [
    'version = 4\n',
    '[[package]]\nname = "zodchi-cli"\nversion = "1.0.3"\ndependencies = ["hex"]\n',
    '[[package]]\nname = "hex"\nversion = "0.4.3"\n',
  ].join("\n");
  const versions = new Set();
  for (const [file, contents, otherChange] of [
    ["rust/Cargo.toml", manifest, ['hex = "0.4"', 'hex = "0.5"']],
    ["rust/Cargo.lock", lock, ['"0.4.3"', '"0.4.4"']],
    ["package.json", json, ['"private": true', '"private": false']],
    ["plugins/claude-code/core/.claude-plugin/plugin.json", json, ['"name": "zodchi"', '"name": "other"']],
  ]) {
    const bump = contents.replace("1.0.3", "1.0.4");
    assert.ok(versionOnlyChange(file, contents, bump), file);
    assert.ok(!versionOnlyChange(file, contents, contents.replace("1.0.3", "invalid")), file);
    assert.ok(!versionOnlyChange(file, contents, bump.replace(...otherChange)), file);
    versions.add(file);
  }
  assert.deepEqual(await selectChanges([...versions, "README.md"], versions), skip);
  assert.deepEqual(await selectChanges([...versions, "rust/crates/zodchi-core/src/lib.rs"], versions), full);
});

test("duration sharding is deterministic, complete and balanced", () => {
  const seconds = { a: 30, b: 20, c: 10, d: 10, e: 5, f: 2, g: 1 };
  const names = Object.keys(seconds);
  const shards = shardScenarios(names, 3, seconds);
  assert.equal(shards.length, 3);
  assert.deepEqual(shards, shardScenarios([...names].reverse(), 3, seconds));
  assert.deepEqual(shards.flat().sort(), [...names].sort());
  const totals = shards.map(shard => shard.reduce((sum, name) => sum + seconds[name], 0));
  assert.ok(Math.max(...totals) <= Math.min(...totals) + Math.max(...Object.values(seconds)));
  assert.deepEqual(shardScenarios(["d", "c", "b", "a"], 2, { a: 1, b: 1, c: 1, d: 1 }), [["a", "c"], ["b", "d"]]);
  assert.deepEqual(shardScenarios(["a", "b", "c", "d"], 3, {}), [["a", "d"], ["b"], ["c"]]);
  assert.deepEqual(shardScenarios(["a", "b", "c"], 2, { a: 0, b: 0, c: 0 }), [["a", "c"], ["b"]]);
});

test("browser and acceptance scenarios share a dedicated serial shard", () => {
  const names = ["a", "browser-one", "b", "acceptance-two", "browser-three", "c"];
  const seconds = Object.fromEntries(names.map(name => [name, 1]));
  const shards = shardScenarios(names, 3, seconds);
  assert.deepEqual(shards, shardScenarios([...names].reverse(), 3, seconds));
  assert.deepEqual(shards.flat().sort(), [...names].sort());
  assert.deepEqual(shards[0], ["acceptance-two", "browser-one", "browser-three"]);
  assert.ok(shards.slice(1).every(shard => shard.every(name => !/browser|acceptance/.test(name))));
  assert.deepEqual(shardScenarios(names, 1, seconds).flat().sort(), [...names].sort());
  assert.deepEqual(shardScenarios(["browser-one", "acceptance-two"], 4, seconds), [["acceptance-two", "browser-one"]]);
  assert.deepEqual(shardScenarios(names, 8, seconds).flat().sort(), [...names].sort());
});

test("committed durations provide the numeric map used by the CLI", () => {
  const seconds = loadDurations();
  assert.ok(seconds && typeof seconds === "object" && !Array.isArray(seconds));
  const entries = Object.entries(seconds);
  assert.ok(entries.length > 0);
  for (const [name, value] of entries) {
    assert.ok(name.length > 0 && Number.isFinite(value) && value >= 0, name);
  }
  const names = entries.map(([name]) => name);
  assert.deepEqual(shardScenarios(names, 4, seconds).flat().sort(), names.sort());
});

test("missing scenario durations use the median of the whole file", () => {
  assert.deepEqual(shardScenarios(["unknown", "known"], 2, { known: 6.5, low: 4, high: 10, extra: 10 }), [["unknown"], ["known"]]);
  assert.deepEqual(shardScenarios(["unknown", "known"], 2, { known: 6.5, low: 4, high: 10 }), [["known"], ["unknown"]]);
});

test("selected plans balance across workers even for small selections", () => {
  const names = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
  const seconds = Object.fromEntries(names.map(name => [name, 1]));
  assert.deepEqual(shardPlan("selected", names.slice(0, 8), 2, seconds), [["a", "c", "e", "g"], ["b", "d", "f", "h"]]);
  assert.deepEqual(shardPlan("selected", names, 2, seconds), [["a", "c", "e", "g", "i"], ["b", "d", "f", "h"]]);
  assert.deepEqual(shardPlan("full", names.slice(0, 2), 2, seconds), [["a"], ["b"]]);
});

test("a repeated selected name runs once", () => {
  const names = ["a", "b", "c", "d", "e", "f", "g", "h", "i"];
  const seconds = { ...Object.fromEntries(names.map(name => [name, 1])), a: 50 };
  const shards = shardPlan("selected", [...names, "a"], 2, seconds);
  assert.deepEqual(shards.flat().sort(), names);
  assert.deepEqual(shardPlan("selected", ["a", "a", "b"], 2, seconds), [["a"], ["b"]]);
});

test("phases isolate browser scenarios and use all workers afterward", () => {
  const names = ["browser-a", "acceptance-b", "a", "b", "c"];
  const phases = phasePlan(names, 3, {});
  assert.deepEqual(phases[0], { number: 1, shards: [["acceptance-b", "browser-a"]] });
  assert.equal(phases[1].number, 2);
  assert.equal(phases[1].shards.length, 3);
  assert.deepEqual(phases.flatMap(phase => phase.shards.flat()).sort(), [...names].sort());
  assert.deepEqual(phasePlan(["a", "b"], 3, {}), [{ number: 2, shards: [["a"], ["b"]] }]);
  assert.deepEqual(phaseShardLabel(phasePlan(["a"], 3, {})[0].number, 0), { display: "Phase 2, shard 1", trace: "phase-2-shard-1" });
  assert.deepEqual(phasePlan(["browser-a"], 3, {}), [{ number: 1, shards: [["browser-a"]] }]);
});

test("CI shard indices cover each selected name exactly once", () => {
  for (const names of [["browser-a", "acceptance-b", "a", "b", "c"], ["a", "b"]]) {
    const shards = ciShardPlan(names, 3, {});
    assert.equal(shards.length, 4);
    assert.deepEqual(shards.flat().sort(), [...names].sort());
    assert.deepEqual(shards, ciShardPlan([...names].reverse(), 3, {}));
    assert.ok(shards[0].every(name => /browser|acceptance/.test(name)));
  }
});

test("CI may split the browser group over several shards", () => {
  const names = ["browser-a", "acceptance-b", "browser-c", "a", "b", "c"];
  const seconds = { "browser-a": 50, "acceptance-b": 30, "browser-c": 20, a: 1, b: 1, c: 1 };
  const shards = ciShardPlan(names, 3, seconds, 2);
  assert.equal(shards.length, 5);
  assert.deepEqual(shards.flat().sort(), [...names].sort());
  assert.ok(shards.slice(0, 2).every(shard => shard.length && shard.every(name => /browser|acceptance/.test(name))));
  assert.ok(shards.slice(2).every(shard => shard.every(name => !/browser|acceptance/.test(name))));
  assert.equal(ciShardPlan(names, 3, seconds).length, 4, "one browser shard by default");
  assert.equal(browserShardCount(undefined), 1);
  assert.equal(browserShardCount("2"), 2);
  for (const value of ["0", "5", "x"]) assert.throws(() => browserShardCount(value), /CI_E2E_BROWSER_SHARDS/);
});

test("shard count uses cores or validates the CI override", () => {
  assert.equal(shardCount(undefined, 1), 2);
  assert.equal(shardCount(undefined, 4), 3);
  assert.equal(shardCount(undefined, 20), 4);
  for (const value of ["1", "2", "8"]) assert.equal(shardCount(value, 4), Number(value));
  for (const value of ["", "0", "9", "-1", "1.5", " 2", "2x"]) {
    assert.throws(() => shardCount(value, 4), /CI_E2E_SHARDS/);
  }
});

test("jobs accepts only integers from one to eight", () => {
  assert.equal(parseJobs(undefined), 1);
  for (const value of ["1", "3", "8"]) assert.equal(parseJobs(value), Number(value));
  for (const value of ["", "0", "9", "-1", "1.5", " 2", "2x"]) {
    assert.throws(() => parseJobs(value), /--jobs/);
  }
});

test("shard process status stays separate from scenario counts", () => {
  assert.deepEqual(shardResult(null, 3, 1), { counts: [0, 0, 0, 0, 3], status: 1 });
  assert.deepEqual(shardResult(null, 3, 2), { counts: [0, 0, 0, 0, 3], status: 2 });
  assert.deepEqual(shardResult(null, 3, 0), { counts: [0, 0, 0, 0, 3], status: 1 });
  assert.deepEqual(shardResult(null, 3, null), { counts: [0, 0, 0, 0, 3], status: 1 });
  assert.deepEqual(shardResult([2, 0, 0, 0, 1], 3, 2), { counts: [2, 0, 0, 0, 1], status: 2 });
  assert.deepEqual(shardResult([1, 1, 0, 1, 0], 3, 2), { counts: [1, 1, 0, 1, 0], status: 1 });
});

const retired = "gateway-wait-keys-first-missing";
const pilot = "flow-isolated-apply";
const selected = (...scenarios) => ({ mode: "selected", scenarios });

test("protected source mappings select Rust ports alongside live Node registrations", async () => {
  const nodeFile = "scripts/e2e/scenarios/gateway-wait-keys-order.mjs";
  const rustFile = "rust/crates/zodchi-e2e/src/scenarios/gateway_jobs.rs";
  assert.deepEqual(await selectChanges([nodeFile]), selected(retired));
  assert.deepEqual(await selectChanges([nodeFile], new Set(), async () => []), selected(retired));
  assert.deepEqual(await selectChanges(["scripts/e2e/scenarios/gateway-batch.mjs"], new Set(), async () => []),
    selected("gateway-batch-submit", "gateway-wait-many"));
  assert.deepEqual(await selectChanges([rustFile]), selected("cli-parallel-jobs", "cli-status", "cli-submit-pipe"));
  assert.deepEqual(await selectChanges(["scripts/e2e/scenarios/gateway-batch-list-fields.mjs"]), selected("gateway-batch-submit"));
  const wave = await selectChanges(["scripts/e2e/scenarios/flow-wave.mjs", rustFile]);
  assert.equal(wave.mode, "selected");
  for (const name of ["flow-wave-validate", "flow-wave-parallel", "cli-status"]) assert.ok(wave.scenarios.includes(name));
  assert.deepEqual(await selectChanges(["rust/crates/zodchi-e2e/src/scenarios/unmapped.rs", nodeFile]), full);
  assert.deepEqual(await selectChanges(["rust/crates/zodchi-e2e/src/harness.rs"]), full);
});

function scratch(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-ci-selector-test-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  return dir;
}

function stubRunners(t) {
  const dir = scratch(t);
  const config = path.join(dir, "config.json");
  const log = path.join(dir, "calls.jsonl");
  const stub = path.join(dir, "runner.mjs");
  fs.writeFileSync(stub, `
    import fs from "node:fs";
    import path from "node:path";
    const [config, log, kind, ...args] = process.argv.slice(2);
    const settings = JSON.parse(fs.readFileSync(config));
    const sentinel = ":ci-list-scenarios:";
    if (kind === "node" && args.includes(sentinel)) {
      if (!settings.breakNodeList) console.error("No scenario " + sentinel + ". Scenarios: " + settings.node.join(", "));
      process.exit(1);
    }
    if (kind === "rust" && args[0] === "--list") {
      console.log(JSON.stringify(settings.rust));
      process.exit(settings.breakRustList ? 1 : 0);
    }
    const out = args[args.indexOf("--out") + 1];
    const binDir = args[args.indexOf("--bin-dir") + 1];
    for (const file of ["zodchi", "zodchi-server"]) {
      fs.accessSync(path.join(binDir, file + (process.platform === "win32" ? ".exe" : "")));
    }
    const names = kind === "rust" ? args.slice(6) : args.slice(7);
    if (!names.length || (kind === "rust" && names.length !== 1)) throw new Error("unfiltered or invalid invocation");
    fs.appendFileSync(log, JSON.stringify({ kind, names, out }) + "\\n");
    fs.mkdirSync(out, { recursive: true });
    const codes = names.map(id => settings.codes?.[id] ?? 0);
    for (const [index, id] of names.entries()) {
      if (kind === "rust" && settings.startupFailure === id) {
        console.error("fixture discovery failed with Bearer synthetic-header");
      }
      if (kind === "rust" && settings.commandFailure === id) {
        fs.writeFileSync(path.join(out, "0.stdout"), "command output zs_synthetic\\n");
        const pending = path.join(out, "pending-0");
        fs.mkdirSync(pending);
        fs.writeFileSync(path.join(pending, "1.stderr"), "command diagnostic Bearer synthetic-header\\n");
        fs.writeFileSync(path.join(out, "private-state.json"), "should stay in scratch");
        const world = args[args.indexOf("--scratch-root") + 1];
        fs.writeFileSync(path.join(world, "2.stderr"), "fixture state should stay in scratch");
      }
      if (settings.missingTrace === id) continue;
      if (kind === "node") {
        fs.writeFileSync(path.join(out, id + ".log"), id);
      } else {
        if (!process.env.ZODCHI_E2E_ROOT) throw new Error("checkout missing");
        fs.writeFileSync(path.join(out, id + ".json"), JSON.stringify({
          scenario: id, verdict: ["pass", "fail", "blocked"][codes[index]],
          commands: [{ stdout: "zs_synthetic", stdoutBytes: [1] }], assertions: [{ name: "stub", passed: true }],
        }));
      }
    }
    process.exit(codes.includes(1) ? 1 : codes.includes(2) ? 2 : 0);
  `);
  for (const name of ["zodchi", "zodchi-server"]) {
    fs.writeFileSync(path.join(dir, name + (process.platform === "win32" ? ".exe" : "")), "");
  }
  const { pinned, ports } = loadCoverage();
  const settings = {
    node: [...pinned.keys()].filter(name => name !== retired).concat("new-node-case"),
    rust: [...ports.keys(), pilot],
  };
  return {
    dir,
    out: path.join(dir, "traces"),
    settings,
    calls: () => fs.existsSync(log) ? fs.readFileSync(log, "utf8").trim().split("\n").map(line => JSON.parse(line)) : [],
    run: (plan, env = {}) => {
      fs.writeFileSync(config, JSON.stringify(settings));
      return runE2e(plan, path.join(dir, "traces"), {
        env: { CI_E2E_SHARDS: "1", CI_E2E_BROWSER_SHARDS: "2", ...env },
        binDir: dir,
        node: [process.execPath, stub, config, log, "node"],
        rust: [process.execPath, stub, config, log, "rust"],
      });
    },
  };
}

test("full CI shards run the complete union once and keep browser shards first", async t => {
  const stubs = stubRunners(t);
  const { ports } = loadCoverage();
  assert.ok(stubs.settings.node.includes(pilot));
  for (let i = 0; i < 3; i++) {
    assert.equal(await stubs.run(full, { CI_E2E_SHARD: String(i) }), 0);
  }
  const calls = stubs.calls();
  const actual = calls.flatMap(({ kind, names }) => names.map(name => [name, kind]));
  const expected = [...new Set([...stubs.settings.node, retired])].map(name => [name, ports.has(name) ? "rust" : "node"]);
  assert.deepEqual(actual.sort(), expected.sort());
  for (const call of calls.filter(call => call.kind === "node")) {
    const browserShard = !call.out.endsWith("shard-2");
    assert.ok(call.names.every(name => /browser|acceptance/.test(name) === browserShard));
  }
  const trace = JSON.parse(fs.readFileSync(path.join(stubs.out, "shard-2", "rust", retired + ".json"), "utf8"));
  assert.equal(trace.commands[0].stdout, "zs_<redacted>");
  assert.equal(trace.commands[0].stdoutBytes, undefined);
  assert.deepEqual(trace.assertions, [{ name: "stub", passed: true }]);
});

test("selected routing uses only the requested names and never invokes an empty subset", async t => {
  const stubs = stubRunners(t);
  assert.equal(await stubs.run(selected(retired, retired, pilot, "new-node-case")), 0);
  assert.equal(await stubs.run(selected(retired)), 0);
  assert.equal(await stubs.run(selected(pilot)), 0);
  assert.equal(await stubs.run(selected(retired), { CI_E2E_SHARD: "0" }), 0);
  assert.equal(await stubs.run(selected()), 0);
  assert.equal(await stubs.run(skip), 0);
  stubs.settings.node = [];
  assert.equal(await stubs.run(selected(retired)), 0);
  assert.deepEqual(stubs.calls().map(({ kind, names }) => [kind, names.sort()]), [
    ["node", [pilot, "new-node-case"]], ["rust", [retired]], ["rust", [retired]], ["node", [pilot]], ["rust", [retired]],
  ]);
});

test("registry failures and missing IDs stop dispatch", async t => {
  const stubs = stubRunners(t);
  await assert.rejects(stubs.run(selected("missing")), /Scenario missing is missing/);
  stubs.settings.node = stubs.settings.node.filter(name => name !== pilot);
  await assert.rejects(stubs.run(full), /flow-isolated-apply is missing/);
  await assert.rejects(stubs.run(selected(pilot)), /flow-isolated-apply is missing/);
  stubs.settings.breakNodeList = true;
  await assert.rejects(stubs.run(full), /Could not list Node scenarios/);
  stubs.settings.breakNodeList = false;
  stubs.settings.breakRustList = true;
  await assert.rejects(stubs.run(selected("new-node-case")), /Could not list Rust scenarios/);
  stubs.settings.breakRustList = false;
  stubs.settings.rust = stubs.settings.rust.filter(name => name !== retired);
  await assert.rejects(stubs.run(selected("new-node-case")), /Configured port .* is missing from the Rust registry/);
  assert.deepEqual(stubs.calls(), []);
});

test("selected coverage requires pinned IDs after a whole module or one registration disappears", async t => {
  const file = "scripts/e2e/scenarios/flow-wave.mjs";
  const removed = "flow-wave-parallel";
  const live = await selectChanges([file]);
  assert.equal(live.mode, "selected");
  assert.ok(live.scenarios.includes(removed));
  const { pinned } = loadCoverage();
  const pinnedInModule = [...pinned].filter(([, source]) => source === file).map(([id]) => id);
  const stubs = stubRunners(t);
  const otherModules = stubs.settings.node.filter(id => !live.scenarios.includes(id));

  for (const [registrations, error] of [
    [[], /Scenario flow-wave-[a-z-]+ is missing/],
    [live.scenarios.filter(id => id !== removed), /Scenario flow-wave-parallel is missing/],
  ]) {
    const plan = await selectChanges([file], new Set(), async () => registrations);
    assert.deepEqual(plan, selected(...[...new Set([...pinnedInModule, ...registrations])].sort()));
    stubs.settings.node = [...otherModules, ...registrations];
    await assert.rejects(stubs.run(plan), error);
  }
  assert.deepEqual(stubs.calls(), []);
});

test("mixed exit status gives failures precedence over blocks and checks successful traces", async t => {
  const stubs = stubRunners(t);
  const plan = selected(retired, pilot);
  stubs.settings.codes = { [retired]: 2 };
  assert.equal(await stubs.run(plan), 2);
  stubs.settings.codes[pilot] = 1;
  assert.equal(await stubs.run(plan), 1);
  stubs.settings.codes = { [pilot]: 2, [retired]: 1 };
  assert.equal(await stubs.run(plan), 1);
  stubs.settings.codes = {};
  stubs.settings.missingTrace = retired;
  assert.equal(await stubs.run(plan), 1);
  stubs.settings.missingTrace = pilot;
  assert.equal(await stubs.run(plan), 1);
  assert.deepEqual(stubs.calls().map(({ names }) => names), [[pilot], [retired], [pilot], [retired],
    [pilot], [retired], [pilot], [retired], [pilot], [retired]]);
});

function rustDiagnostics(stubs, id) {
  const out = path.join(stubs.out, "phase-2-shard-1", "rust");
  const dirs = fs.readdirSync(out).filter(name => name.startsWith(`${id}-diagnostics-`));
  return { out, dirs: dirs.map(name => path.join(out, name)) };
}

test("Rust failures before the scenario receipt publish the harness error and preserve the exit status", async t => {
  const stubs = stubRunners(t);
  stubs.settings.startupFailure = retired;
  stubs.settings.missingTrace = retired;
  stubs.settings.codes = { [retired]: 1 };
  assert.equal(await stubs.run(selected(retired)), 1);
  stubs.settings.codes[retired] = 2;
  assert.equal(await stubs.run(selected(retired)), 2);

  const { out, dirs } = rustDiagnostics(stubs, retired);
  assert.equal(fs.existsSync(path.join(out, `${retired}.json`)), false);
  const exits = dirs.map(dir => {
    const diagnostic = JSON.parse(fs.readFileSync(path.join(dir, "diagnostic.json"), "utf8"));
    assert.equal(diagnostic.scenario, retired);
    assert.match(diagnostic.receiptError, /missing .*scenario receipt/);
    assert.equal(fs.readFileSync(path.join(dir, "runner.stderr"), "utf8"), "fixture discovery failed with Bearer <redacted>\n");
    assert.equal(diagnostic.status, diagnostic.exitCode);
    return diagnostic.exitCode;
  });
  assert.deepEqual(exits.sort(), [1, 2]);
});

test("a failed Rust command keeps redacted stdout and pending stderr with its scenario receipt", async t => {
  const stubs = stubRunners(t);
  stubs.settings.commandFailure = retired;
  stubs.settings.codes = { [retired]: 1 };
  assert.equal(await stubs.run(selected(retired)), 1);

  const { out, dirs } = rustDiagnostics(stubs, retired);
  assert.equal(dirs.length, 1);
  const [dir] = dirs;
  const trace = JSON.parse(fs.readFileSync(path.join(out, `${retired}.json`), "utf8"));
  assert.equal(trace.verdict, "fail");
  assert.equal(trace.commands[0].stdoutBytes, undefined);
  assert.equal(fs.readFileSync(path.join(dir, "0.stdout"), "utf8"), "command output zs_<redacted>\n");
  assert.equal(fs.readFileSync(path.join(dir, "pending-0", "1.stderr"), "utf8"), "command diagnostic Bearer <redacted>\n");
  assert.deepEqual(fs.readdirSync(dir).sort(), ["0.stdout", "diagnostic.json", "pending-0", "runner.stderr", "runner.stdout"]);
});

const smokeBinDir = process.argv[2] === "--smoke" && process.argv[3];
if (process.argv[2] === "--smoke" && !smokeBinDir) throw new Error("--smoke requires the prebuilt binary directory");
if (smokeBinDir) {
  test("prebuilt Rust harness runs a real fake-backed scenario through the CI adapter", async t => {
    const out = scratch(t);
    const id = "cli-status";
    assert.equal(await runE2e(selected(id), out, { binDir: path.resolve(smokeBinDir), env: { CI_E2E_SHARDS: "1" } }), 0);
    const trace = JSON.parse(fs.readFileSync(path.join(out, "phase-2-shard-1", "rust", id + ".json"), "utf8"));
    assert.equal(trace.verdict, "pass");
    assert.ok(trace.commands.length && trace.assertions.length && trace.assertions.every(assertion => assertion.passed));
  });
}
