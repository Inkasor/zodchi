import assert from "node:assert/strict";
import fs from "node:fs";
import { test } from "node:test";
import { browserShardCount, ciShardPlan, loadDurations, parseJobs, phasePlan, phaseShardLabel, selectChanges, shardCount, shardPlan, shardResult, shardScenarios, versionOnlyChange } from "./ci-select.mjs";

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
