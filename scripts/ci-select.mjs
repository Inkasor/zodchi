// Select CI coverage from the checked-out PR merge and run the existing e2e driver.
import { execFileSync, spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const script = fileURLToPath(import.meta.url);
const root = path.dirname(path.dirname(script));
const runner = path.join(root, "scripts/e2e.mjs");
const scenarioDir = "scripts/e2e/scenarios/";
const full = { mode: "full", scenarios: [] };

const workflowSources = new Map([
  ["acceptance", ["flow-acceptance"]],
  ["asset-round", ["flow-asset-round"]],
  ["branch-review", ["flow-branch-review", ["flow-claude-experts", "flow-branch-review-"]]],
  ["code-package", [
    "flow-agent", "flow-budget", "flow-check-records", "flow-check-slot", "flow-claude",
    "flow-cleanup", "flow-edits-recovery", "flow-entry", "flow-isolated", "flow-project-verify",
    "flow-server", "flow-worker", "flow-writer-env",
  ]],
  ["design-brief", ["flow-design-brief"]],
  ["incident-triage", ["flow-incident-triage"]],
  ["method-question", ["flow-method-question"]],
  ["ops-script", ["flow-ops-script"]],
  ["research", [
    "flow-research", ["flow-claude-experts", "flow-research-"], ["flow-client-plugin", "flow-research-"],
  ]],
  ["rubric-probe", ["flow-rubric-probe"]],
  ["unity-check", ["flow-unity-check"]],
  ["video", ["flow-video", "video-manifest"]],
  ["workspace-audit", ["flow-workspace-audit"]],
  ["youtube-publish", [["flow-video", "flow-youtube-publish-"]]],
]);

// These code-package scenarios are still registered inline in scripts/e2e.mjs.
const inlineCodePackage = [
  "flow-round-exhaustion", "flow-outside-claim", "flow-protected", "flow-protected-worktree",
  "flow-cleaned-job", "flow-no-review-md", "flow-staged-after-commit", "flow-private-checks",
];

const jsonManifests = new Set([
  "package.json",
  "plugins/claude-code/core/.claude-plugin/plugin.json",
  "plugins/claude-code/domains/gamedev-unity/.claude-plugin/plugin.json",
  "plugins/claude-code/domains/web-apps/.claude-plugin/plugin.json",
]);
const versionFiles = new Set(["rust/Cargo.toml", "rust/Cargo.lock", ...jsonManifests]);
const localCrates = new Set([
  "zodchi-cli", "zodchi-core", "zodchi-server", "zodchi-flow", "zodchi-flow-engine", "zodchi-flow-voiceover",
  ...Array.from(workflowSources.keys(), name => "zodchi-flow-" + name),
]);

const stableVersion = /"(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)"/;
const cargoVersion = new RegExp(`^version = ${stableVersion.source}$`, "m");
const manifestVersion = new RegExp(`^(\\[workspace\\.package\\]\\n)version = ${stableVersion.source}$`, "m");
const jsonVersion = new RegExp(`^(\\{\\n  "name": "[^"\\n]+",\\n  "version": )${stableVersion.source},(?=\\n|$)`);

function normalizeVersion(file, text) {
  if (file === "rust/Cargo.toml") return text.replace(manifestVersion, "$1version = \0");
  if (file === "rust/Cargo.lock") {
    return text.split(/(?=^\[\[package\]\]$)/m).map(block => {
      const name = /^\[\[package\]\]\nname = "([^"]+)"$/m.exec(block)?.[1];
      return localCrates.has(name) && !/^(?:source|checksum) = /m.test(block)
        ? block.replace(cargoVersion, "version = \0")
        : block;
    }).join("");
  }
  return text.replace(jsonVersion, "$1\0,");
}

export function versionOnlyChange(file, before, after) {
  return versionFiles.has(file) && before !== after && !before.includes("\0") && !after.includes("\0") &&
    normalizeVersion(file, before) === normalizeVersion(file, after);
}

function isDocumentation(file) {
  if (file.startsWith("docs/") || file === "rust/README.md" || file === scenarioDir + "README.md") return true;
  // Markdown in these trees can be a prompt, a plugin input, or a fixture.
  return file.endsWith(".md") &&
    !/^(?:\.agents|\.claude|\.github|\.zodchi|install|plugins|roles|rust|scripts|skills|workflows)\//.test(file);
}

const scenarioName = /^[a-z0-9][a-z0-9-]*$/;

export async function selectChanges(files, versionOnly = new Set()) {
  if (!files.length) return full;
  const sources = new Set();
  const names = new Set();
  for (const file of files) {
    if (/(?:^|\/)fixtures\//.test(file)) return full;
    if (isDocumentation(file) || file === "install/release-notes.json" || versionOnly.has(file)) continue;

    const crate = /^rust\/crates\/zodchi-flow-([^/]+)\//.exec(file)?.[1];
    if (crate) {
      const mapped = workflowSources.get(crate);
      if (!mapped) return full;
      for (const source of mapped) sources.add(source);
      if (crate === "code-package") for (const name of inlineCodePackage) names.add(name);
      continue;
    }
    const module = file.startsWith(scenarioDir) && /^([a-z0-9-]+)\.mjs$/.exec(file.slice(scenarioDir.length));
    if (!module) return full;
    sources.add(module[1]);
    if (module[1] === "gateway-batch") sources.add("gateway-batch-list-fields");
  }
  if (!sources.size) return { mode: "skip", scenarios: [] };

  try {
    for (const source of sources) {
      const [module, prefix = ""] = Array.isArray(source) ? source : [source];
      const url = pathToFileURL(path.join(root, scenarioDir, module + ".mjs"));
      const { default: register } = await import(url.href);
      const registered = [];
      // Scenario modules register callbacks here. The e2e driver invokes them later.
      await register({ ROOT: root, scenario: name => registered.push(name) });
      const matching = registered.filter(name => name.startsWith(prefix));
      if (!matching.length || !matching.every(name => scenarioName.test(name))) return full;
      for (const name of matching) names.add(name);
    }
  } catch {
    // A deleted scenario file or an unrecognized registration runs the full suite.
    return full;
  }
  return { mode: "selected", scenarios: [...names].sort() };
}

async function selectPullRequest() {
  const git = (...args) => execFileSync("git", args, { cwd: root, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
  const base = "HEAD^1";
  try {
    git("rev-parse", "--verify", "HEAD^2");
    // Disable rename detection so a move also classifies the path it removes.
    const fields = git("diff", "--raw", "--no-renames", "-z", base, "HEAD", "--").split("\0");
    const files = [];
    const versions = new Set();
    for (let i = 0; i < fields.length - 1; i += 2) {
      const modes = /^:(100644|000000) (100644|000000) [0-9a-f]+ [0-9a-f]+ ([ADM])$/.exec(fields[i]);
      const file = fields[i + 1];
      if (!modes || !file) return full;
      files.push(file);
      if (modes[3] === "M" && versionFiles.has(file)) {
        if (versionOnlyChange(file, git("show", `${base}:${file}`), git("show", `HEAD:${file}`))) versions.add(file);
      }
    }
    return await selectChanges(files, versions);
  } catch {
    console.warn("Could not classify the PR diff. Running the full suite.");
    return full;
  }
}

export function durationLookup(seconds) {
  const values = Object.values(seconds).sort((a, b) => a - b);
  const middle = Math.floor(values.length / 2);
  const median = values.length ? (values.length % 2 ? values[middle] : (values[middle - 1] + values[middle]) / 2) : 0;
  return name => Object.hasOwn(seconds, name) ? seconds[name] : median;
}

export function loadDurations() {
  return JSON.parse(fs.readFileSync(path.join(root, "scripts/e2e/durations.json"), "utf8")).seconds;
}

export function shardCount(override, cores) {
  if (override !== undefined) {
    if (!/^[1-8]$/.test(override)) throw new Error("CI_E2E_SHARDS must be an integer from 1 to 8");
    return Number(override);
  }
  return Math.max(2, Math.min(4, cores - 1));
}

export function parseJobs(value) {
  if (value === undefined) return 1;
  if (!/^[1-8]$/.test(value)) throw new Error("--jobs must be an integer from 1 to 8");
  return Number(value);
}

// A shard can fail before it reports any scenario results; keep that status out of the counts.
export function shardResult(counts, size, code) {
  const resultCounts = counts ?? [0, 0, 0, 0, size];
  const status = resultCounts[1] || (code !== 0 && code !== 2) || (!counts && code === 0)
    ? 1 : resultCounts[3] || code === 2 ? 2 : 0;
  return { counts: resultCounts, status };
}

/** Longest first, each to the currently lightest shard; no grouping rule. */
function balance(names, count, seconds) {
  const duration = durationLookup(seconds);
  const sorted = [...names].sort((a, b) => duration(b) - duration(a) || (a < b ? -1 : a > b ? 1 : 0));
  const shards = Array.from({ length: count }, () => []);
  const totals = Array(count).fill(0);
  for (const name of sorted) {
    const lightest = totals.reduce((best, total, i) =>
      total < totals[best] || (total === totals[best] && shards[i].length < shards[best].length) ? i : best, 0);
    shards[lightest].push(name);
    totals[lightest] += duration(name);
  }
  return shards;
}

export function shardScenarios(names, count, seconds) {
  const duration = durationLookup(seconds);
  const sorted = [...names].sort((a, b) => duration(b) - duration(a) || (a < b ? -1 : a > b ? 1 : 0));
  const browser = count > 1 ? sorted.filter(name => /browser|acceptance/.test(name)) : [];
  const remaining = browser.length ? sorted.filter(name => !/browser|acceptance/.test(name)) : sorted;
  const slots = count - (browser.length ? 1 : 0);
  const shards = Array.from({ length: slots }, () => []);
  const totals = Array(slots).fill(0);
  for (const name of remaining) {
    const lightest = totals.reduce((best, total, i) =>
      total < totals[best] || (total === totals[best] && shards[i].length < shards[best].length) ? i : best, 0);
    shards[lightest].push(name);
    totals[lightest] += duration(name);
  }
  return [...(browser.length ? [browser] : []), ...shards.filter(shard => shard.length)];
}

export function shardPlan(mode, names, count, seconds) {
  // A repeated name ran once in one runner; in two shards it could run twice.
  const unique = [...new Set(names)];
  return shardScenarios(unique, count, seconds);
}

/** Browser/acceptance shards come first (indices 0 .. browserCount-1), then the other shards. On separate CI runners
 *  the browser scenarios do not share a machine with anything, so their group may be split as well. */
export function ciShardPlan(names, count, seconds, browserCount = 1) {
  const unique = [...new Set(names)];
  const browser = unique.filter(name => /browser|acceptance/.test(name));
  const rest = unique.filter(name => !/browser|acceptance/.test(name));
  const browserShards = balance(browser, browserCount, seconds);
  const shards = shardScenarios(rest, count, seconds);
  while (shards.length < count) shards.push([]);
  return [...browserShards, ...shards];
}

export function browserShardCount(value) {
  if (value === undefined || value === "") return 1;
  if (!/^[1-4]$/.test(value)) throw new Error("CI_E2E_BROWSER_SHARDS must be an integer from 1 to 4");
  return Number(value);
}

export function phasePlan(names, count, seconds) {
  const [browser, ...rest] = ciShardPlan(names, count, seconds);
  return [...(browser.length ? [{ number: 1, shards: [browser] }] : []), ...(rest.some(shard => shard.length) ? [{ number: 2, shards: rest.filter(shard => shard.length) }] : [])];
}

export function phaseShardLabel(number, index) {
  return { display: `Phase ${number}, shard ${index + 1}`, trace: `phase-${number}-shard-${index + 1}` };
}

function listAllScenarios() {
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-ci-list-"));
  try {
    // The runner prints its complete registry for an unknown name, before any build or scenario.
    const sentinel = ":ci-list-scenarios:";
    const listing = spawnSync(process.execPath, [runner, "--no-build", "--out", path.join(scratch, "traces"), sentinel], {
      cwd: root,
      encoding: "utf8",
      env: { ...process.env, TMP: scratch, TEMP: scratch, TMPDIR: scratch },
      timeout: 30_000,
    });
    const prefix = `No scenario ${sentinel}. Scenarios: `;
    const message = listing.stderr?.trim();
    if (listing.status !== 1 || !message?.startsWith(prefix)) return [];
    const names = message.slice(prefix.length).split(", ");
    return names.every(name => scenarioName.test(name)) ? [...new Set(names)] : [];
  } finally {
    fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 3 });
  }
}

function runShard(names, out) {
  const args = [runner, "--cargo-profile", "dev", "--no-build", "--out", out];
  if (process.platform === "win32") {
    // The driver treats --bin-dir as a source and copies binaries into its own scratch directory on Windows.
    const target = process.env.CARGO_TARGET_DIR || "rust/target";
    args.push("--bin-dir", path.resolve(root, target, "debug"));
  }
  return new Promise(resolve => {
    const child = spawn(process.execPath, [...args, ...names], { cwd: root, stdio: "inherit" });
    child.once("error", error => {
      console.error(error.message);
      resolve(1);
    });
    child.once("exit", code => resolve(code === 0 || code === 2 ? code : 1));
  });
}

async function runE2e(plan, out) {
  const count = shardCount(process.env.CI_E2E_SHARDS, os.availableParallelism?.() ?? os.cpus().length);
  const seconds = loadDurations();
  const duration = durationLookup(seconds);
  const names = plan.mode === "selected" ? plan.scenarios : listAllScenarios();
  if (!names.length && plan.mode !== "selected") {
    console.warn("Scenario listing unavailable. Running the driver with its default full suite.");
    if (process.env.CI_E2E_SHARD !== undefined) throw new Error("Cannot distribute an unavailable scenario listing");
    return await runShard([], path.join(out, "shard-1"));
  }
  const index = process.env.CI_E2E_SHARD;
  if (index !== undefined) {
    const browserCount = browserShardCount(process.env.CI_E2E_BROWSER_SHARDS);
    if (!/^(0|[1-9][0-9]?)$/.test(index) || Number(index) >= count + browserCount) {
      throw new Error("CI_E2E_SHARD must be from 0 to CI_E2E_BROWSER_SHARDS + CI_E2E_SHARDS - 1");
    }
    const shard = ciShardPlan(names, count, seconds, browserCount)[Number(index)];
    console.log(`CI shard ${index}: ${shard.length} scenarios: ${shard.join(", ")}`);
    return shard.length ? await runShard(shard, path.join(out, `shard-${index}`)) : 0;
  }
  const phases = phasePlan(names, count, seconds);
  for (const { number, shards } of phases) for (const [i, shard] of shards.entries()) {
    const expected = shard.reduce((total, name) => total + duration(name), 0);
    console.log(`${phaseShardLabel(number, i).display}: ${shard.length} scenarios, expected ${Number(expected.toFixed(1))} seconds: ${shard.join(", ")}`);
  }
  const results = [];
  for (const { number, shards } of phases) {
    results.push(...await Promise.all(shards.map((shard, i) => runShard(shard, path.join(out, phaseShardLabel(number, i).trace)))));
  }
  return results.includes(1) ? 1 : Math.max(0, ...results);
}

if (process.argv[1] && path.resolve(process.argv[1]) === script) {
  const [command, out] = process.argv.slice(2);
  if (command === "select") {
    const plan = process.env.GITHUB_EVENT_NAME === "pull_request" ? await selectPullRequest() : full;
    console.log(`CI coverage: ${plan.mode}${plan.scenarios.length ? " (" + plan.scenarios.join(", ") + ")" : ""}`);
    fs.appendFileSync(process.env.GITHUB_OUTPUT, `mode=${plan.mode}\nplan=${JSON.stringify(plan)}\n`);
  } else if (command === "run" && out) {
    const plan = JSON.parse(process.env.CI_E2E_PLAN);
    process.exitCode = await runE2e(plan, out);
  } else {
    throw new Error("Expected select or run <trace-directory>");
  }
}
