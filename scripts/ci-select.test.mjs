import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { browserShardCount, ciShardPlan, loadCoverage, loadDurations, parseJobs, phasePlan, phaseShardLabel, runE2e, scenarioSummary, selectChanges, shardCount, shardPlan, shardResult, shardScenarios, versionOnlyChange } from "./ci-select.mjs";

const skip = { mode: "skip", scenarios: [] };
const full = { mode: "full", scenarios: [] };
const selected = (...scenarios) => ({ mode: "selected", scenarios });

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
  const research = await selectChanges(files);
  assert.equal(research.mode, "selected");
  const related = ["flow-claude-experts", "flow-client-plugin"].map(name => "scripts/e2e/scenarios/" + name + ".mjs");
  const own = (await selectChanges([researchFile])).scenarios;
  const relatedResearch = (await selectChanges(related)).scenarios.filter(id => id.startsWith("flow-research-"));
  assert.deepEqual(research.scenarios, [...new Set([...own, ...relatedResearch])].sort());
  for (const id of [...researchScenarios, "flow-research-claude", "flow-research-deferred-fixes",
    "flow-research-drain-failed-peer", "flow-research-mixed-batch"]) {
    assert.ok(research.scenarios.includes(id), id);
  }
  const prompt = await selectChanges(["rust/crates/zodchi-flow-code-package/flows/code-package/v1/write.md"]);
  assert.equal(prompt.mode, "selected");
  assert.ok(prompt.scenarios.includes("flow-entry-local"));
  assert.ok(prompt.scenarios.includes("flow-protected"));
});

test("a scenario file selects its own registered scenarios and combines with other changes", async () => {
  const research = await selectChanges([researchFile]);
  assert.equal(research.mode, "selected");
  for (const id of researchScenarios) assert.ok(research.scenarios.includes(id), id);
  const unityFile = "rust/crates/zodchi-flow-unity-check/src/lib.rs";
  const unity = await selectChanges([unityFile]);
  assert.equal(unity.mode, "selected");
  assert.ok(unity.scenarios.includes("flow-unity-check-resume"));
  const mixed = await selectChanges([researchFile, unityFile]);
  assert.deepEqual(mixed, selected(...[...new Set([...research.scenarios, ...unity.scenarios])].sort()));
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

test("ordinary selection ingests the protected manifest and keeps pinned source mappings", async () => {
  const nodeFile = "scripts/e2e/scenarios/gateway-wait-keys-order.mjs";
  const batchFile = "scripts/e2e/scenarios/gateway-batch.mjs";
  const companionFile = "scripts/e2e/scenarios/gateway-batch-list-fields.mjs";
  const { pinned, ports } = loadCoverage();
  assert.equal(pinned.get("gateway-wait-keys-first-missing"), nodeFile);
  assert.equal(pinned.get("gateway-batch-submit"), batchFile);
  assert.equal(pinned.get("gateway-wait-many"), batchFile);
  assert.equal(pinned.get("flow-isolated-apply"), "scripts/e2e/scenarios/flow-isolated.mjs");

  const sourceCases = [[nodeFile, [nodeFile]], [batchFile, [batchFile, companionFile]], [companionFile, [companionFile]]];
  for (const [file, sources] of sourceCases) {
    const names = [...pinned].filter(([, source]) => sources.includes(source)).map(([id]) => id).sort();
    assert.deepEqual(await selectChanges([file], new Set(), async () => []), names.length ? selected(...names) : full);
    const live = new Set(names);
    for (const source of sources) {
      const url = new URL("../" + source, import.meta.url);
      if (fs.existsSync(url)) {
        const { default: register } = await import(url.href);
        await register({ scenario: id => live.add(id) });
      }
    }
    assert.deepEqual(await selectChanges([file]), live.size ? selected(...[...live].sort()) : full);
  }
  const waveFile = "scripts/e2e/scenarios/flow-wave.mjs";
  const wave = await selectChanges([waveFile]);
  assert.equal(wave.mode, "selected");
  for (const name of ["flow-wave-validate", "flow-wave-parallel"]) assert.ok(wave.scenarios.includes(name));
  const rustFiles = new Set([...ports.values()].map(port => port.file));
  for (const file of rustFiles) {
    const names = [...ports].filter(([, port]) => port.file === file).map(([id]) => id).sort();
    assert.deepEqual(await selectChanges([file]), selected(...names), file);
    assert.deepEqual(await selectChanges([waveFile, file]),
      selected(...[...new Set([...wave.scenarios, ...names])].sort()), file);
  }
  assert.deepEqual(await selectChanges(["rust/crates/zodchi-e2e/src/scenarios/unmapped.rs", nodeFile]), full);
  assert.deepEqual(await selectChanges(["rust/crates/zodchi-e2e/src/harness.rs"]), full);
});

function scratch(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-ci-selector-test-"));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  return dir;
}

test("the production manifest routes every historical ID to a Rust source", () => {
  const { pinned, ports, nativeOnly } = loadCoverage();
  assert.equal(nativeOnly, true);
  assert.deepEqual([...ports.keys()], [...pinned.keys()]);
  const manifest = JSON.parse(fs.readFileSync(new URL("./e2e/oracle/manifest.json", import.meta.url)));
  for (const row of manifest.scenarios) {
    // A row without a Node source is a scenario written in Rust from the start: nothing to replay.
    if (row.source === undefined) assert.equal(row.nodeReplayRevision, undefined, row.id);
    else assert.match(row.nodeReplayRevision, /^[a-f0-9]{40}$/);
  }
});

const retired = "fixture-retired";
const migrating = "fixture-migrating";
const addition = "new-node-case";
const browserCase = "fixture-browser";
const acceptanceCase = "fixture-acceptance";
const migratingSource = "scripts/e2e/scenarios/fixture-migrating.mjs";
// Use checked-in source files so the fixture exercises the real file and receipt validation.
// The IDs and routing decisions belong only to this fixture.
const fixtureRust = {
  file: "rust/crates/zodchi-e2e/src/scenarios/gateway_jobs.rs",
  parity: "2026-01-01 Windows x64 Node/Rust paired run; synthetic receipt; commit 123abcd; flow verify fixture-run",
};

function writeCoverage(dir, rust = { ...fixtureRust, provisional: true }) {
  const coverageManifest = path.join(dir, "coverage.json");
  fs.writeFileSync(coverageManifest, JSON.stringify({ scenarios: [
    { id: retired, source: "scripts/e2e.mjs", rust: fixtureRust },
    { id: migrating, source: migratingSource, rust },
  ] }));
  return coverageManifest;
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
    if (kind === "rust" && settings.scratchLog) fs.writeFileSync(settings.scratchLog, path.dirname(path.dirname(out)));
    const binDir = args[args.indexOf("--bin-dir") + 1];
    const binaries = ["zodchi", "zodchi-server"];
    if (kind === "rust") binaries.push("zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow");
    for (const file of binaries) {
      fs.accessSync(path.join(binDir, file + (process.platform === "win32" ? ".exe" : "")));
    }
    const names = kind === "rust" ? args.slice(6) : args.slice(7);
    if (!names.length || (kind === "rust" && names.length !== 1) ||
        names.some(id => !settings[kind].includes(id))) throw new Error("unfiltered or invalid invocation");
    const hostOwnsFlowWorkers = process.env.ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS;
    fs.appendFileSync(log, JSON.stringify({ kind, names, out, hostOwnsFlowWorkers }) + "\\n");
    fs.mkdirSync(out, { recursive: true });
    const codes = names.map(id => settings.codes?.[id] ?? 0);
    for (const [index, id] of names.entries()) {
      if (kind === "rust" && settings.startupFailure === id) {
        console.error("timed out waiting for fixture discovery with Bearer synthetic-header");
      }
      if (kind === "rust" && settings.runnerStderr) {
        process.stderr.write(settings.runnerStderr);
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
    process.exitCode = codes.includes(1) ? 1 : codes.includes(2) ? 2 : codes[0];
  `);
  for (const name of ["zodchi", "zodchi-server", "zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow"]) {
    fs.writeFileSync(path.join(dir, name + (process.platform === "win32" ? ".exe" : "")), "");
  }
  const coverageManifest = writeCoverage(dir);
  const settings = {
    node: [migrating, addition, browserCase, acceptanceCase],
    rust: [retired, migrating],
  };
  return {
    dir,
    out: path.join(dir, "traces"),
    settings,
    coverageManifest,
    calls: () => fs.existsSync(log) ? fs.readFileSync(log, "utf8").trim().split("\n").map(line => JSON.parse(line)) : [],
    run: (plan, env = {}, options = {}) => {
      fs.writeFileSync(config, JSON.stringify(settings));
      return runE2e(plan, path.join(dir, "traces"), {
        ...options,
        env: { CI_E2E_SHARDS: "1", CI_E2E_BROWSER_SHARDS: "2", ...env },
        binDir: dir,
        node: [process.execPath, stub, config, log, "node"],
        rust: [process.execPath, stub, config, log, "rust"],
        coverageManifest,
      });
    },
  };
}

test("full CI shards run the complete union once and keep browser shards first", async t => {
  const stubs = stubRunners(t);
  const shardDirs = [0, 1, 2, 3].map(i => path.join(stubs.out, `shard-${i}`));
  for (const i of shardDirs.keys()) {
    assert.equal(await stubs.run(full, { CI_E2E_SHARD: String(i), CI_E2E_SHARDS: "2" }), 0);
  }
  const calls = stubs.calls();
  const actual = calls.flatMap(({ kind, names }) => names.map(name => [name, kind]));
  const expected = [[retired, "rust"], ...[migrating, addition, browserCase, acceptanceCase].map(id => [id, "node"])];
  assert.deepEqual(actual.sort(), expected.sort());
  for (const { kind, names, out } of calls) {
    if (kind !== "node") continue;
    // Windows runners give the temp folder a short 8.3 name; compare resolved paths.
    const shard = shardDirs.findIndex(dir => fs.realpathSync.native(dir) === fs.realpathSync.native(out));
    assert.notEqual(shard, -1, `${out} is one of the shard folders`);
    assert.ok(names.every(name => /browser|acceptance/.test(name) === (shard < 2)));
  }
  const rustShards = shardDirs.filter(dir => fs.existsSync(path.join(dir, "rust", `${retired}.json`)));
  assert.equal(rustShards.length, 1, "exactly one shard publishes the Rust receipt");
  const [rustShard] = rustShards;
  assert.ok(shardDirs.indexOf(rustShard) >= 2, "the Rust receipt is in a non-browser shard");
  const trace = JSON.parse(fs.readFileSync(path.join(rustShard, "rust", `${retired}.json`), "utf8"));
  assert.equal(trace.commands[0].stdout, "zs_<redacted>");
  assert.equal(trace.commands[0].stdoutBytes, undefined);
  assert.deepEqual(trace.assertions, [{ name: "stub", passed: true }]);
  assert.ok(Number.isInteger(trace.elapsedMs) && trace.elapsedMs >= 0);

  const plan = selected(browserCase, retired, migrating, retired);
  for (const i of shardDirs.keys()) {
    assert.equal(await stubs.run(plan, { CI_E2E_SHARD: String(i), CI_E2E_SHARDS: "2" }), 0);
  }
  const selectedCalls = stubs.calls().slice(calls.length).flatMap(({ kind, names }) => names.map(id => [id, kind]));
  assert.deepEqual(selectedCalls.sort(), [[browserCase, "node"], [migrating, "node"], [retired, "rust"]]);
});

test("selected routing uses only the requested names and never invokes an empty subset", async t => {
  const stubs = stubRunners(t);
  assert.equal(await stubs.run(selected(retired, retired, migrating, addition)), 0);
  assert.equal(await stubs.run(selected(retired)), 0);
  assert.equal(await stubs.run(selected(migrating)), 0);
  assert.equal(await stubs.run(selected(retired), { CI_E2E_SHARD: "0" }), 0);
  assert.equal(await stubs.run(selected()), 0);
  assert.equal(await stubs.run(skip), 0);
  stubs.settings.node = [];
  assert.equal(await stubs.run(selected(retired)), 0);
  assert.deepEqual(stubs.calls().map(({ kind, names }) => [kind, names.sort()]), [
    ["node", [migrating]], ["node", [addition]], ["rust", [retired]], ["rust", [retired]], ["node", [migrating]], ["rust", [retired]],
  ]);
});

test("scenario result lines and slowest summary include elapsed seconds", async t => {
  const stubs = stubRunners(t);
  const lines = [];
  const original = console.log;
  console.log = (...args) => lines.push(args.join(" "));
  try {
    stubs.settings.codes = { [migrating]: 2 };
    assert.equal(await stubs.run(selected(retired, migrating, addition)), 2);
  } finally {
    console.log = original;
  }
  assert.match(lines.join("\n"), new RegExp(`Rust ${retired}: exit 0 in \\d+\\.\\d s`));
  assert.match(lines.join("\n"), new RegExp(`Node ${migrating}: exit 2 in \\d+\\.\\d s`));
  const summary = lines.find(line => line.startsWith("Scenario summary:"));
  assert.match(summary, /^Scenario summary: 3 scenarios, total \d+\.\d s; slowest: /);
  const entries = summary.split("slowest: ")[1].split(", ");
  assert.equal(entries.length, 3);
  assert.deepEqual(entries.map(entry => entry.split(" ")[0]).sort(), [retired, migrating, addition].sort());
  const seconds = entries.map(entry => Number(entry.split(" ")[1]));
  assert.deepEqual(seconds, [...seconds].sort((a, b) => b - a));
});

test("blocked Node scenario without a trace keeps the blocked status", async t => {
  const stubs = stubRunners(t);
  stubs.settings.codes = { [migrating]: 2 };
  stubs.settings.missingTrace = migrating;
  assert.equal(await stubs.run(selected(migrating, addition)), 2);
});

test("summary totals all scenarios and lists only the five slowest in order", () => {
  const timings = [3, 6, 1, 5, 2, 4].map(value => ({ name: `case-${value}`, elapsedMs: value * 1000 }));
  assert.equal(scenarioSummary(timings),
    "Scenario summary: 6 scenarios, total 21.0 s; slowest: case-6 6.0 s, case-5 5.0 s, case-4 4.0 s, case-3 3.0 s, case-2 2.0 s");
});

test("the host lifetime opt-in reaches only Windows Rust scenario invocations", async t => {
  const stubs = stubRunners(t);
  const plan = selected(retired, addition);
  const inherited = process.env.ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS;
  assert.equal(await stubs.run(plan), 0);
  assert.equal(await stubs.run(plan, {}, { hostOwnsFlowWorkers: true }), 0);
  assert.deepEqual(stubs.calls().map(({ kind, hostOwnsFlowWorkers }) => [kind, hostOwnsFlowWorkers]), [
    ["node", inherited],
    ["rust", inherited],
    ["node", inherited],
    ["rust", process.platform === "win32" ? "1" : inherited],
  ]);
  assert.equal(process.env.ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS, inherited);
});

test("one scenario stays selectable as it verifies and then retires from Node", async t => {
  const stubs = stubRunners(t);
  stubs.settings.node = [migrating, browserCase];
  const selectSource = () => selectChanges([migratingSource], new Set(),
    async () => stubs.settings.node.filter(id => id === migrating), stubs.coverageManifest);

  for (const [rust, node, runner] of [
    [{ ...fixtureRust, provisional: true }, [migrating, browserCase], "node"],
    [fixtureRust, [migrating, browserCase], "rust"],
    [fixtureRust, [browserCase], "rust"],
  ]) {
    writeCoverage(stubs.dir, rust);
    stubs.settings.node = node;
    const start = stubs.calls().length;
    const plan = await selectSource();
    assert.deepEqual(plan, selected(migrating));
    assert.equal(await stubs.run(plan), 0);
    assert.deepEqual(stubs.calls().slice(start).map(({ kind, names }) => [kind, names]), [[runner, [migrating]]]);
  }

  // Only the browser case remains on Node after the last ordinary case retires.
  const start = stubs.calls().length;
  assert.equal(await stubs.run(full), 0);
  assert.deepEqual(stubs.calls().slice(start).map(({ kind, names }) => [kind, names]).sort(), [
    ["node", [browserCase]], ["rust", [migrating]], ["rust", [retired]],
  ]);

  // A subsequent ordinary Node addition joins the full plan without a manifest edit.
  stubs.settings.node.push(addition);
  const withAddition = stubs.calls().length;
  assert.equal(await stubs.run(full), 0);
  assert.deepEqual(stubs.calls().slice(withAddition).map(({ kind, names }) => [kind, names]).sort(), [
    ["node", [browserCase]], ["node", [addition]], ["rust", [migrating]], ["rust", [retired]],
  ]);
});

test("registry failures and missing IDs stop dispatch", async t => {
  const stubs = stubRunners(t);
  await assert.rejects(stubs.run(selected("missing")), /Scenario missing is missing/);
  stubs.settings.node = stubs.settings.node.filter(name => name !== migrating);
  await assert.rejects(stubs.run(full), /Scenario fixture-migrating is missing/);
  await assert.rejects(stubs.run(selected(migrating)), /Scenario fixture-migrating is missing/);
  stubs.settings.breakNodeList = true;
  await assert.rejects(stubs.run(full), /Could not list Node scenarios/);
  stubs.settings.breakNodeList = false;
  stubs.settings.breakRustList = true;
  await assert.rejects(stubs.run(selected(addition)), /Could not list Rust scenarios/);
  stubs.settings.breakRustList = false;
  for (const [kind, label] of [["node", "Node"], ["rust", "Rust"]]) {
    stubs.settings[kind].push(stubs.settings[kind][0]);
    await assert.rejects(stubs.run(selected(addition)), new RegExp("duplicate IDs in the " + label));
    stubs.settings[kind].pop();
  }
  stubs.settings.rust = stubs.settings.rust.filter(name => name !== retired);
  await assert.rejects(stubs.run(selected(addition)), /Configured port fixture-retired is missing from the Rust registry/);
  assert.deepEqual(stubs.calls(), []);
});

test("a Rust-only manifest checks both directions and never invokes the Node registry", async t => {
  const stubs = stubRunners(t);
  const manifest = JSON.parse(fs.readFileSync(stubs.coverageManifest));
  manifest.runner = "rust";
  manifest.scenarios.find(row => row.id === migrating).rust = { file: fixtureRust.file };
  fs.writeFileSync(stubs.coverageManifest, JSON.stringify(manifest));
  stubs.settings.breakNodeList = true;
  assert.equal(await stubs.run(full), 0);
  assert.ok(stubs.calls().every(call => call.kind === "rust"));
  stubs.settings.rust.push("unmapped");
  await assert.rejects(stubs.run(full), /unmapped is missing from the coverage manifest/);
});

test("single Rust recording preserves native receipt fields at the requested path", async t => {
  const stubs = stubRunners(t);
  const record = path.join(stubs.dir, "raw record.json");
  const scratchRoot = fs.mkdtempSync(path.join(stubs.dir, "world-"));
  assert.equal(await stubs.run(selected(retired), {}, { record, scratchRoot }), 0);
  const receipt = JSON.parse(fs.readFileSync(record));
  assert.equal(receipt.scenario, retired);
  assert.deepEqual(receipt.commands[0].stdoutBytes, [1]);
  assert.equal(receipt.elapsedMs, undefined, "the recording stays the unchanged native receipt");
  await assert.rejects(stubs.run(full, {}, { record, scratchRoot }), /requires one selected scenario/);
});

test("a failed native shard keeps the failed case and releases its other scratch copies", async t => {
  const stubs = stubRunners(t);
  const manifest = JSON.parse(fs.readFileSync(stubs.coverageManifest));
  manifest.runner = "rust";
  fs.writeFileSync(stubs.coverageManifest, JSON.stringify(manifest));
  stubs.settings.codes = { [retired]: 1 };
  stubs.settings.scratchLog = path.join(stubs.dir, "shard-dir");
  assert.equal(await stubs.run(full), 1);
  const scratch = fs.realpathSync(fs.readFileSync(stubs.settings.scratchLog, "utf8"));
  assert.equal(path.dirname(scratch), fs.realpathSync(os.tmpdir()));
  assert.match(path.basename(scratch), /^zodchi-ci-rust-[a-zA-Z0-9]+$/);
  t.after(() => fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 5 }));
  assert.ok(fs.existsSync(path.join(scratch, retired, "out", retired + ".json")));
  assert.ok(!fs.existsSync(path.join(scratch, migrating)));
  assert.ok(!fs.existsSync(path.join(scratch, "bin")));
});

test("selected coverage requires pinned IDs after a whole module or one registration disappears", async t => {
  const stubs = stubRunners(t);
  const selectSource = registrations => selectChanges([migratingSource], new Set(),
    async () => registrations, stubs.coverageManifest);
  assert.deepEqual(await selectSource([migrating, addition]), selected(migrating, addition));
  for (const registrations of [[], [addition]]) {
    const plan = await selectSource(registrations);
    assert.deepEqual(plan, selected(migrating, ...registrations));
    stubs.settings.node = [browserCase, ...registrations];
    await assert.rejects(stubs.run(plan), /Scenario fixture-migrating is missing/);
  }
  assert.deepEqual(stubs.calls(), []);
});

test("a manifest requires unique IDs, an accepted parity receipt and a real Rust source file", t => {
  const dir = scratch(t);
  for (const rust of [{ file: fixtureRust.file }, { ...fixtureRust, parity: fixtureRust.parity.replace("synthetic", "pending") }]) {
    const manifest = writeCoverage(dir, rust);
    const { pinned, ports } = loadCoverage(manifest);
    assert.ok(pinned.has(migrating));
    assert.deepEqual([...ports.keys()], [retired]);
  }
  const manifest = writeCoverage(dir, { ...fixtureRust, file: "rust/crates/zodchi-e2e/src/scenarios/missing_fixture.rs" });
  assert.throws(() => loadCoverage(manifest), /missing Rust file for configured port fixture-migrating/);
  const data = JSON.parse(fs.readFileSync(writeCoverage(dir), "utf8"));
  data.scenarios.push(data.scenarios[0]);
  fs.writeFileSync(manifest, JSON.stringify(data));
  assert.throws(() => loadCoverage(manifest), /duplicate scenario in the oracle manifest: fixture-retired/);
});

test("a scenario born in Rust is listed without a Node source only in a Rust-only manifest", t => {
  const manifest = path.join(scratch(t), "coverage.json");
  const born = "fixture-born-in-rust";
  const write = (runner, rust = { file: fixtureRust.file }) => fs.writeFileSync(manifest, JSON.stringify({
    runner,
    scenarios: [{ id: retired, source: "scripts/e2e.mjs", rust: fixtureRust }, { id: born, rust }],
  }));
  write("rust");
  const { pinned, ports } = loadCoverage(manifest);
  assert.deepEqual([...pinned.keys()], [retired, born]);
  assert.deepEqual(ports.get(born), { source: undefined, file: fixtureRust.file });
  write("rust", { file: "rust/crates/zodchi-e2e/src/scenarios/missing_fixture.rs" });
  assert.throws(() => loadCoverage(manifest), /missing Rust file for configured port fixture-born-in-rust/);
  write(undefined, fixtureRust);
  assert.throws(() => loadCoverage(manifest), /Invalid source mapping or missing Rust file for configured port fixture-born-in-rust/);
});

test("mixed exit status gives failures precedence over blocks and checks successful traces", async t => {
  const stubs = stubRunners(t);
  const plan = selected(retired, migrating);
  stubs.settings.codes = { [retired]: 2 };
  assert.equal(await stubs.run(plan), 2);
  stubs.settings.codes[migrating] = 1;
  assert.equal(await stubs.run(plan), 1);
  stubs.settings.codes = { [migrating]: 2, [retired]: 1 };
  assert.equal(await stubs.run(plan), 1);
  stubs.settings.codes = {};
  stubs.settings.missingTrace = retired;
  assert.equal(await stubs.run(plan), 1);
  stubs.settings.missingTrace = migrating;
  assert.equal(await stubs.run(plan), 1);
  assert.deepEqual(stubs.calls().map(({ names }) => names), [[migrating], [retired], [migrating], [retired],
    [migrating], [retired], [migrating], [retired], [migrating], [retired]]);
});

function rustDiagnostics(stubs, id) {
  const out = path.join(stubs.out, "phase-2-shard-1", "rust");
  const dirs = fs.readdirSync(out).filter(name => name.startsWith(`${id}-diagnostics-`));
  return { out, dirs: dirs.map(name => path.join(out, name)) };
}

test("Rust failures before the scenario receipt publish the harness error and preserve the exit status", async t => {
  const stubs = stubRunners(t);
  const consoleError = t.mock.method(console, "error", () => {});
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
    const reason = "timed out waiting for fixture discovery with Bearer <redacted>";
    assert.equal(fs.readFileSync(path.join(dir, "runner.stderr"), "utf8"), reason + "\n");
    const messages = consoleError.mock.calls.map(call => call.arguments.join(" "));
    assert.ok(messages.some(line => line.includes(reason) && line.includes(path.basename(dir))));
    assert.equal(diagnostic.status, diagnostic.exitCode);
    return diagnostic.exitCode;
  });
  assert.deepEqual(exits.sort(), [1, 2]);
});

test("long Rust stderr keeps redacted context and the terminal error with a bounded console diagnostic", async t => {
  const stubs = stubRunners(t);
  const consoleError = t.mock.method(console, "error", () => {});
  const initial = "fixture discovery started with zs_initial-secret\n";
  const head = initial + "x".repeat(16 * 1024 - initial.length - 8) + "zs_head-split-secret\n";
  const tailStart = "arer\nsplit-tail-secret\n";
  const fixtureHomePath = path.win32.join("C:", "Users", "fixture-reviewer", "case");
  const terminal = `assertion failed: fixture discovery under ${fixtureHomePath} with Bearer terminal-secret ` +
    "detail ".repeat(50) + '{"payload":"synthetic-payload"}\n';
  // Include the lookbehind bytes in the window so the read itself starts mid-prefix.
  const tail = tailStart + "x".repeat(48 * 1024 + 6 - tailStart.length - terminal.length - 1) + "\n" + terminal;
  stubs.settings.runnerStderr = head + "omitted context\n".repeat(2000) + "Be" + tail;
  stubs.settings.missingTrace = retired;
  stubs.settings.codes = { [retired]: 7 };
  assert.equal(await stubs.run(selected(retired)), 1);

  const { dirs } = rustDiagnostics(stubs, retired);
  assert.equal(dirs.length, 1);
  const [dir] = dirs;
  const stderr = fs.readFileSync(path.join(dir, "runner.stderr"), "utf8");
  assert.ok(Buffer.byteLength(stderr) <= 64 * 1024);
  assert.match(stderr, /^fixture discovery started with zs_<redacted>\n/);
  assert.match(stderr, /\[diagnostic truncated\]\n<redacted>\n/);
  assert.match(stderr, /assertion failed: fixture discovery under <home>\\case with Bearer <redacted>/);
  assert.doesNotMatch(stderr, /initial-secret|head-split-secret|split-tail-secret|terminal-secret|fixture-reviewer|omitted context/);
  const diagnostic = JSON.parse(fs.readFileSync(path.join(dir, "diagnostic.json"), "utf8"));
  assert.equal(diagnostic.status, 1);
  assert.equal(diagnostic.exitCode, 7);

  const messages = consoleError.mock.calls.map(call => call.arguments.join(" "));
  const message = messages.find(line => line.includes(path.basename(dir)));
  assert.ok(message, "terminal message locates the diagnostics artifact");
  assert.match(message, /assertion failed: fixture discovery under <home>\\case with Bearer <redacted>/);
  assert.ok(message.split(". Diagnostics: ")[0].length <= 270);
  assert.doesNotMatch(messages.join("\n"),
    /initial-secret|head-split-secret|split-tail-secret|terminal-secret|fixture-reviewer|synthetic-payload|omitted context/);
});

test("a failed Rust command keeps redacted stdout and pending stderr with its scenario receipt", async t => {
  const stubs = stubRunners(t);
  const consoleError = t.mock.method(console, "error", () => {});
  stubs.settings.commandFailure = retired;
  stubs.settings.runnerStderr = 'git failed (Some(128)): fixture discovery failed with Bearer synthetic-header\n{"payload":"synthetic-payload"}\n';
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
  assert.match(fs.readFileSync(path.join(dir, "runner.stderr"), "utf8"), /fixture discovery failed with Bearer <redacted>/);
  const messages = consoleError.mock.calls.map(call => call.arguments.join(" ")).join("\n");
  assert.match(messages, /git failed \(Some\(128\)\)\. Diagnostics: /);
  assert.ok(messages.includes(path.basename(dir)));
  assert.doesNotMatch(messages, /fixture discovery failed|synthetic-header|synthetic-payload/);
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

import { selectAffected } from './ci-select.mjs';
const affectedRoot = path.resolve('rust');
const metadata = { workspace_root: affectedRoot, workspace_members: ['a', 'b', 'c'], packages: ['a', 'b', 'c'].map(id => ({ id, name: id, manifest_path: path.join(affectedRoot, id, 'Cargo.toml') })), resolve: { nodes: [{ id: 'a', deps: [] }, { id: 'b', deps: [{ pkg: 'a', dep_kinds: [{ kind: null }] }] }, { id: 'c', deps: [{ pkg: 'b', dep_kinds: [{ kind: 'dev' }] }] }] } };
const select = paths => selectAffected('base', paths, metadata);
test('package change', () => assert.deepEqual(select(['rust/c/src/lib.rs']).packages, ['c']));
test('shared dependency selects dependents', () => assert.deepEqual(select(['rust/a/src/lib.rs']).packages, ['a', 'b', 'c']));
test('dev edge selects dependent', () => assert.deepEqual(select(['rust/b/src/lib.rs']).packages, ['b', 'c']));
test('root input selects workspace', () => assert.equal(select(['rust/Cargo.lock']).whole, true));
test('unmapped rust path selects workspace', () => assert.equal(select(['rust/unknown']).whole, true));
test('docs only selects nothing', () => { const result = select(['rust/c/README.md']); assert.deepEqual(result.packages, []); assert.equal(result.node, false); });
test('outside rust selects node', () => assert.equal(select(['docs/readme.md']).node, true));

test('workflow markdown selects its owner', () => assert.deepEqual(select(['rust/c/flows/write.md']).packages, ['c']));
test('cross-crate move selects both sides', () => assert.deepEqual(select(['rust/a/src/moved.rs', 'rust/c/src/moved.rs']).packages, ['a', 'b', 'c']));
