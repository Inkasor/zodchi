// Select CI coverage from the checked-out PR merge and dispatch the mixed e2e suite.
import { execFileSync, spawn, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { explicitDestination, interruptedProcess, removeRecordedDirectory } from "./e2e.mjs";

const script = fileURLToPath(import.meta.url);
const root = path.dirname(path.dirname(script));

export function selectAffected(base, paths, metadata) {
  const node = paths.some(file => !file.startsWith("rust/"));
  const fallback = reason => ({ base, whole: true, reason, packages: [], node });
  if (!metadata?.resolve?.nodes || !metadata?.packages || !metadata?.workspace_members) return fallback("metadata unavailable");
  if (paths.some(file => /^(?:rust\/Cargo\.(?:toml|lock)$|rust\/\.cargo\/|(?:rust\/)?rust-toolchain)/.test(file))) return fallback("root build input");
  const members = new Set(metadata.workspace_members);
  const packages = metadata.packages.filter(pkg => members.has(pkg.id)).map(pkg => ({ ...pkg, dir: path.dirname(pkg.manifest_path) }));
  const selected = new Set();
  for (const file of paths) {
    if (!file.startsWith("rust/") || /(?:^|\/)README\.md$/i.test(file)) continue;
    const absolute = path.resolve(root, file);
    const owner = packages.filter(pkg => absolute === pkg.dir || absolute.startsWith(pkg.dir + path.sep)).sort((a, b) => b.dir.length - a.dir.length)[0];
    if (!owner) return fallback("unmapped rust path");
    selected.add(owner.id);
  }
  let changed;
  do {
    changed = false;
    for (const item of metadata.resolve.nodes) {
      if (members.has(item.id) && !selected.has(item.id) && item.deps.some(dep => selected.has(dep.pkg) && dep.dep_kinds.some(kind => [null, "normal", "build", "dev"].includes(kind.kind)))) {
        selected.add(item.id); changed = true;
      }
    }
  } while (changed);
  return { base, whole: false, reason: "affected packages", packages: packages.filter(pkg => selected.has(pkg.id)).map(pkg => pkg.name).sort(), node };
}

function affectedFromGit(base) {
  try {
    execFileSync("git", ["merge-base", "--is-ancestor", base, "HEAD"], { cwd: root, stdio: "ignore" });
    const paths = execFileSync("git", ["diff", "--no-renames", "--name-only", "-z", base, "HEAD"], { cwd: root, encoding: "utf8" }).split("\0").filter(Boolean);
    try {
      const metadata = JSON.parse(execFileSync("cargo", ["metadata", "--format-version", "1", "--locked", "--offline", "--all-features", "--manifest-path", "rust/Cargo.toml"], { cwd: root, encoding: "utf8" }));
      return selectAffected(base, paths, metadata);
    } catch { return { base, whole: true, reason: "metadata unavailable", packages: [], node: paths.some(file => !file.startsWith("rust/")) }; }
  } catch { return { base, whole: true, reason: "base is not an ancestor", packages: [], node: true }; }
}
const runner = path.join(root, "scripts/e2e.mjs");
const scenarioDir = "scripts/e2e/scenarios/";
const rustScenarioDir = "rust/crates/zodchi-e2e/src/scenarios/";
const oracleManifest = path.join(root, "scripts/e2e/oracle/manifest.json");
const full = { mode: "full", scenarios: [] };
const batchSources = ["gateway-batch", "", "gateway-batch-list-fields"];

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
// Accepted parity cites the paired run, candidate commit and verification receipt.
const parityReceipt = /^\d{4}-\d{2}-\d{2} .+ Node\/Rust paired run; .+; commit [0-9a-f]{7,40}; flow verify \S+$/;

// Programmatic callers can provide a fixture file that goes through the same manifest checks.
export function loadCoverage(coverageManifest = oracleManifest) {
  const { scenarios, runner: manifestRunner } = JSON.parse(fs.readFileSync(coverageManifest, "utf8"));
  const nativeOnly = manifestRunner === "rust";
  if (manifestRunner !== undefined && !nativeOnly) throw new Error("Unsupported e2e manifest runner");
  const pinned = new Map();
  const ports = new Map();
  for (const { id, source, rust, provisional } of scenarios) {
    if (typeof id !== "string" || !scenarioName.test(id) || pinned.has(id)) {
      throw new Error(`Invalid or duplicate scenario in the oracle manifest: ${id}`);
    }
    pinned.set(id, source);
    if (!nativeOnly && (provisional || rust?.provisional || typeof rust?.file !== "string" || !rust.file.trim() ||
        typeof rust.parity !== "string" || !parityReceipt.test(rust.parity) ||
        /\b(?:provisional|unproven|pending|fail(?:ed|ure)?|blocked|skip(?:ped)?)\b/i.test(rust.parity))) continue;
    // A scenario written in Rust from the start has no Node source: its row leaves `source` out.
    const bornInRust = nativeOnly && source === undefined;
    if ((!bornInRust && !/^scripts\/e2e(?:\.mjs|\/scenarios\/[a-z0-9-]+\.mjs)$/.test(source)) ||
        typeof rust?.file !== "string" || !rust.file.startsWith(rustScenarioDir) || !/^[a-z0-9_-]+\.rs$/.test(rust.file.slice(rustScenarioDir.length)) ||
        !fs.statSync(path.join(root, rust.file), { throwIfNoEntry: false })?.isFile()) {
      throw new Error(`Invalid source mapping or missing Rust file for configured port ${id}: ${rust?.file}`);
    }
    ports.set(id, { source, file: rust.file });
  }
  return { pinned, ports, nativeOnly };
}

async function readRegistrations(file) {
  const module = path.join(root, file);
  if (!fs.existsSync(module)) return [];
  const { default: register } = await import(pathToFileURL(module).href);
  const registered = [];
  // Scenario modules register callbacks here. The e2e driver invokes them later.
  await register({ ROOT: root, scenario: name => registered.push(name) });
  return registered;
}

export async function selectChanges(files, versionOnly = new Set(), readSource = readRegistrations, coverageManifest) {
  if (!files.length) return full;
  const { pinned, ports } = loadCoverage(coverageManifest);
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
    if (file.startsWith(rustScenarioDir)) {
      const mapped = [...ports].filter(([, port]) => port.file === file);
      if (!mapped.length) return full;
      for (const [id] of mapped) names.add(id);
      continue;
    }
    const module = file.startsWith(scenarioDir) && /^([a-z0-9-]+)\.mjs$/.exec(file.slice(scenarioDir.length));
    if (!module) return full;
    sources.add(module[1] === "gateway-batch" ? batchSources : module[1]);
  }
  try {
    for (const source of sources) {
      const [module, prefix = "", companion] = Array.isArray(source) ? source : [source];
      const matching = [];
      for (const name of companion ? [module, companion] : [module]) {
        const file = scenarioDir + name + ".mjs";
        const registered = await readSource(file);
        matching.push(...registered.filter(id => id.startsWith(prefix)));
        // Keep pinned IDs required even if their Node registration disappears.
        for (const [id, pinnedSource] of pinned) {
          if (pinnedSource === file && id.startsWith(prefix)) matching.push(id);
        }
      }
      if (!matching.length || !matching.every(name => scenarioName.test(name))) return full;
      for (const name of matching) names.add(name);
    }
  } catch {
    // If a module cannot be inspected, let the full suite check coverage.
    return full;
  }
  return names.size ? { mode: "selected", scenarios: [...names].sort() } : { mode: "skip", scenarios: [] };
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

function checkedRegistry(names, label) {
  if (!Array.isArray(names) || !names.every(name => typeof name === "string" && scenarioName.test(name)) ||
      new Set(names).size !== names.length) {
    throw new Error(`Invalid or duplicate IDs in the ${label} scenario listing`);
  }
  return new Set(names);
}

function listingError(label, listing) {
  const reason = listing.error?.code ?? listing.signal ?? `exit ${listing.status}`;
  const error = new Error(`Could not list ${label} scenarios: ${reason}`);
  error.interrupted = interruptedProcess(listing);
  return error;
}

function listNodeScenarios(node) {
  const scratch = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-ci-list-"));
  try {
    // The runner prints its complete registry for an unknown name, before any build or scenario.
    const sentinel = ":ci-list-scenarios:";
    const [program, ...args] = node;
    const listing = spawnSync(program, [...args, "--no-build", "--out", path.join(scratch, "traces"), sentinel], {
      cwd: root,
      encoding: "utf8",
      env: { ...process.env, TMP: scratch, TEMP: scratch, TMPDIR: scratch },
      timeout: 30_000,
    });
    const prefix = `No scenario ${sentinel}. Scenarios:`;
    const message = listing.stderr?.trim();
    if (listing.error || listing.signal || listing.status !== 1 || (message !== prefix && !message?.startsWith(prefix + " "))) {
      throw listingError("Node", listing);
    }
    const names = message.slice(prefix.length).trim();
    return checkedRegistry(names ? names.split(", ") : [], "Node");
  } finally {
    fs.rmSync(scratch, { recursive: true, force: true, maxRetries: 3 });
  }
}

function listRustScenarios([program, ...args]) {
  const listing = spawnSync(program, [...args, "--list"], { cwd: root, encoding: "utf8", timeout: 30_000 });
  if (listing.error || listing.signal || listing.status !== 0) {
    throw listingError("Rust", listing);
  }
  let names;
  try {
    names = JSON.parse(listing.stdout);
  } catch {
    throw new Error("Could not parse the Rust scenario listing");
  }
  return checkedRegistry(names, "Rust");
}

const combinedStatus = codes => codes.includes(3) ? 3 : codes.includes(1) ? 1 : codes.includes(2) ? 2 : 0;
const exe = name => name + (process.platform === "win32" ? ".exe" : "");

function runChild([program, ...prefix], args, env = process.env, stdio = "inherit") {
  return new Promise(resolve => {
    const child = spawn(program, [...prefix, ...args], { cwd: root, env, stdio, windowsHide: true });
    let spawnError;
    child.once("error", error => {
      spawnError = error;
    });
    child.once("close", (exitCode, signal) => {
      if (spawnError || signal || exitCode === null) {
        const interrupted = interruptedProcess({ signal, status: exitCode, error: spawnError });
        resolve({ status: interrupted ? 3 : 1, exitCode, signal, error: spawnError?.message });
      } else if (exitCode === -1073741502 || exitCode === 3221225794) {
        const error = `${path.basename(program)} could not initialize (0xC0000142, exit ${exitCode})`;
        resolve({ status: 2, exitCode, signal, error });
      } else {
        resolve({ status: exitCode === 0 || exitCode === 2 ? exitCode : 1, exitCode, signal });
      }
    });
  });
}

async function runNodeShard(names, out, { node, binDir, timings }) {
  if (!names.length) return 0;
  for (const name of names) fs.rmSync(path.join(out, `${name}.log`), { force: true });
  const codes = [];
  const missing = [];
  for (const name of names) {
    const start = performance.now();
    const result = await runChild(node, ["--cargo-profile", "dev", "--no-build", "--bin-dir", binDir, "--out", out, name]);
    const elapsedMs = Math.round(performance.now() - start);
    timings.push({ name, elapsedMs });
    console.log(`Node ${name}: exit ${result.exitCode ?? result.signal ?? "unavailable"} in ${(elapsedMs / 1000).toFixed(1)} s`);
    if (result.error) console.error(shortDiagnostic(redact(result.error)));
    codes.push(result.status);
    if (result.status === 0 && !fs.existsSync(path.join(out, `${name}.log`))) missing.push(name);
  }
  if (missing.length) console.error(`Missing Node traces: ${missing.join(", ")}`);
  return combinedStatus([...codes, ...(missing.length ? [1] : [])]);
}

export function scenarioSummary(timings) {
  const slowest = [...timings].sort((a, b) => b.elapsedMs - a.elapsedMs).slice(0, 5);
  return `Scenario summary: ${timings.length} scenarios, total ${(timings.reduce((sum, item) => sum + item.elapsedMs, 0) / 1000).toFixed(1)} s; slowest: ${slowest.map(item => `${item.name} ${(item.elapsedMs / 1000).toFixed(1)} s`).join(", ")}`;
}

const homePaths = [os.homedir(), process.env.HOME, process.env.USERPROFILE].filter(home => home && home.length > 3);
const homePrefixes = new RegExp([
  String.raw`[a-z]:[/\\]+Users[/\\]+[^/\\\r\n"']+`,
  String.raw`/(?:home|Users)/[^/\r\n"']+|/root(?=/|$)`,
  ...new Set(homePaths.map(home => home.split(/[/\\]/)
    .map(part => part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")).join("[/\\\\]+"))),
].join("|"), "gi");

const redact = text => text.replace(homePrefixes, "<home>")
  .replace(/zs_[A-Za-z0-9_-]+/g, "zs_<redacted>").replace(/(Bearer\s+)\S+/gi, "$1<redacted>");

function displayPath(file) {
  const relative = path.relative(root, file);
  return redact(path.isAbsolute(relative) || relative === ".." || relative.startsWith(".." + path.sep) ? file : relative);
}

function shortDiagnostic(text) {
  return text.replace(/[\x00-\x1f\x7f-\x9f\u2028\u2029]/g, " ").trim().replace(/^(.{240}).+$/u, "$1…");
}

function runnerSummary(stderr) {
  const lines = stderr.trimEnd().split(/\r?\n/);
  // The harness displays an io::Error. Git errors and panics can include raw
  // subprocess output or assertion values on subsequent lines.
  if (lines.some(line => /^thread .* panicked at /.test(line))) return "runner panicked";
  const git = lines.map(line => /^git(?: hash-object)? failed \((?:Some\(-?\d+\)|None)\)(?=:)/.exec(line)?.[0]).findLast(Boolean);
  if (git) return git;
  const terminal = lines.at(-1);
  if (/^(?:assertion failed: |timed out waiting for |command timed out$|STATUS_DLL_INIT_FAILED$)/.test(terminal)) {
    return shortDiagnostic(terminal.split(/[{\[]/, 1)[0]);
  }
  const osError = /\(os error -?\d+\)$/.exec(terminal);
  return osError ? `runner I/O error ${osError[0]}` : "";
}

function expectedPlatformSkip(name, record) {
  if (process.platform !== "win32") {
    return ["cli-job-object-without-breakaway", "cli-worker-outlives-job-object"].includes(name) && record.skip === "Windows only";
  }
  if (name === "server-stop") return record.reason === "POSIX signals and processes only";
  return name === "cli-worker-outlives-job-object" && [
    "the job object around this process cannot be read",
    "the job object around this process forbids breakaway, so no worker can leave one here",
  ].includes(record.skip);
}

function publishRustTrace(name, raw, trace, code, elapsedMs) {
  const receipt = path.join(raw, `${name}.json`);
  if (!fs.lstatSync(raw, { throwIfNoEntry: false })?.isDirectory() ||
      !fs.lstatSync(receipt, { throwIfNoEntry: false })?.isFile()) {
    throw new Error("missing regular scenario receipt");
  }
  const contents = fs.readFileSync(receipt, "utf8");
  let record;
  try {
    record = JSON.parse(contents);
  } catch {
    throw new Error("invalid JSON in scenario receipt");
  }
  const platformSkip = code === 0 && record?.verdict === "skip" && expectedPlatformSkip(name, record);
  if (record?.scenario !== name || !Array.isArray(record.commands) || !Array.isArray(record.assertions) ||
      (!platformSkip && record.verdict !== ["pass", "fail", "blocked"][code])) {
    throw new Error("scenario receipt disagrees with the Rust runner");
  }
  // Keep raw byte arrays and input snapshots for the local parity oracle.
  const rawFields = new Set(["stdoutBytes", "stderrBytes", "inputBytes", "waveInputs"]);
  record.elapsedMs = elapsedMs;
  const sanitized = JSON.stringify(record, (key, value) => {
    if (rawFields.has(key)) return undefined;
    return typeof value === "string" ? redact(value) : value;
  }, 2);
  fs.writeFileSync(trace, sanitized + "\n");
}

const logLimit = 64 * 1024;
const headLimit = logLimit / 4;
const tailLimit = logLimit - headLimit;
const tailContext = 6; // Enough to see a Bearer prefix crossing the tail boundary.
const truncationMarker = "[diagnostic truncated]\n";

function boundedExcerpt(head, tail) {
  const beginning = Buffer.from(head);
  if (tail === undefined && beginning.length <= logLimit) return head;
  const headWindow = beginning.subarray(0, headLimit);
  const start = headWindow.subarray(0, headWindow.lastIndexOf(10) + 1);
  const end = Buffer.from(tail ?? head);
  const offset = Math.max(0, end.length - (logLimit - start.length - truncationMarker.length));
  const tailWindow = end.subarray(offset);
  const firstBreak = tailWindow.indexOf(10);
  const suffix = offset === 0 || end[offset - 1] === 10
    ? tailWindow
    : tailWindow.subarray(firstBreak === -1 ? tailWindow.length : firstBreak + 1);
  return start.toString("utf8") + truncationMarker + suffix.toString("utf8");
}

function publishRustLog(source, target) {
  try {
    const fd = fs.openSync(source, "r");
    let excerpt;
    try {
      const size = fs.fstatSync(fd).size;
      const read = (length, position) => {
        const buffer = Buffer.alloc(length);
        const count = fs.readSync(fd, buffer, 0, length, position);
        return buffer.toString("utf8", 0, count);
      };
      if (size <= logLimit) {
        excerpt = boundedExcerpt(redact(read(size, 0)));
      } else {
        const head = read(headLimit, 0);
        const tailOffset = Math.max(headLimit, size - tailLimit - tailContext);
        const tail = read(size - tailOffset, tailOffset);
        const firstBreak = tail.indexOf("\n");
        // Keep whole lines at the cuts. The discarded partial line can end with a
        // Bearer prefix (even when split by the cut), followed by a token on the next line.
        const before = firstBreak === -1 ? "" : tail.slice(0, firstBreak).trimEnd().toLowerCase();
        let end = firstBreak === -1 ? "" : redact(tail.slice(firstBreak + 1));
        if (end && (before.endsWith("bearer") || "bearer".endsWith(before))) {
          end = end.replace(/^(\s*)\S+/, "$1<redacted>");
        }
        excerpt = boundedExcerpt(redact(head.slice(0, head.lastIndexOf("\n") + 1)), end);
      }
    } finally {
      fs.closeSync(fd);
    }
    fs.writeFileSync(target, excerpt);
    return excerpt;
  } catch (error) {
    console.error(`Could not publish Rust log: ${shortDiagnostic(redact(error.message))}`);
    return "";
  }
}

function syncNativeTrace(file) {
  const sync = target => {
    const fd = fs.openSync(target, "r+");
    try { fs.fsyncSync(fd); } finally { fs.closeSync(fd); }
  };
  sync(file);
  if (process.platform !== "win32") {
    const fd = fs.openSync(path.dirname(file), "r");
    try { fs.fsyncSync(fd); } finally { fs.closeSync(fd); }
  }
}

function publishRustDiagnostics(name, raw, out, result, receiptError, evidence = undefined) {
  const diagnostic = fs.mkdtempSync(path.join(out, `${name}-diagnostics-`));
  const receipt = path.join(diagnostic, "diagnostic.json");
  fs.writeFileSync(receipt,
    JSON.stringify({ scenario: name, ...result, error: result.error && redact(result.error), receiptError, evidence }, null, 2) + "\n");
  if (evidence) syncNativeTrace(receipt);
  let stderr = "";
  if (fs.lstatSync(raw, { throwIfNoEntry: false })?.isDirectory()) {
    // The harness puts command streams in --out or a direct pending-N subdirectory.
    // The isolated world is a sibling of --out. Only regular, known log paths are published.
    const commandLog = /^\d+\.(?:stdout|stderr)$/;
    for (const entry of fs.readdirSync(raw, { withFileTypes: true })) {
      const source = path.join(raw, entry.name);
      if (entry.isFile() && (commandLog.test(entry.name) || /^runner\.(?:stdout|stderr)$/.test(entry.name) || entry.name === `${name}.log`)) {
        const excerpt = publishRustLog(source, path.join(diagnostic, entry.name));
        if (entry.name === "runner.stderr") stderr = excerpt;
      } else if (entry.isDirectory() && /^pending-\d+$/.test(entry.name)) {
        const logs = fs.readdirSync(source, { withFileTypes: true }).filter(log => log.isFile() && commandLog.test(log.name));
        if (!logs.length) continue;
        const target = path.join(diagnostic, entry.name);
        fs.mkdirSync(target);
        for (const log of logs) publishRustLog(path.join(source, log.name), path.join(target, log.name));
      }
    }
  }
  const reason = (result.status === 0 && receiptError) || (result.error && shortDiagnostic(redact(result.error))) ||
    runnerSummary(stderr) || receiptError || (result.status === 2 ? "runner blocked" : "runner failed");
  console.error(`Rust ${name}: ${reason}. Diagnostics: ${displayPath(diagnostic)}`);
}

const standardUserCases = new Set([
  "flow-ops-script", "flow-ops-script-resume", "flow-ops-script-scoped-repair",
  "flow-ops-script-no-repair-on-tools", "flow-ops-script-recovery",
]);

async function runRustScenario(name, scratch, out, rust, binDir, { record, scratchRoot, scratchParent, hostOwnsFlowWorkers, timings, ordinaryNativeScratch = false }) {
  const raw = path.join(scratch, name, "out");
  const world = scratchRoot || path.join(scratch, name, "world");
  const trace = path.join(out, `${name}.json`);
  fs.mkdirSync(raw, { recursive: true });
  if (scratchRoot) {
    if (fs.readdirSync(world).length) throw new Error("scratch root must be empty");
  } else {
    fs.mkdirSync(world);
  }
  fs.rmSync(trace, { force: true });

  // File-backed capture avoids waiting for a detached worker to close an inherited pipe.
  const stdout = fs.openSync(path.join(raw, "runner.stdout"), "w");
  let result;
  try {
    const stderr = fs.openSync(path.join(raw, "runner.stderr"), "w");
    try {
      const env = { ...process.env, ZODCHI_E2E_ROOT: root, TMPDIR: scratchParent, TMP: scratchParent, TEMP: scratchParent };
      if (process.platform === "win32" && hostOwnsFlowWorkers) {
        env.ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS = "1";
      }
      const handles = ["inherit", stdout, stderr];
      const start = performance.now();
      if (process.platform === "win32" && hostOwnsFlowWorkers &&
          env.CI_E2E_WINDOWS_STANDARD_USER === "1" && standardUserCases.has(name)) {
        result = await runChild(["pwsh"], ["-NoProfile", "-NonInteractive", "-File",
          path.join(root, "scripts/ci-windows-ops.ps1"), "-Harness", rust[0], "-Bin", binDir,
          "-Trace", raw, "-Scratch", world, "-Scenario", name], env, handles);
      } else {
        result = await runChild(rust, ["--bin-dir", binDir, "--out", raw, "--scratch-root", world, name],
          env, handles);
      }
      result.elapsedMs = Math.round(performance.now() - start);
      timings.push({ name, elapsedMs: result.elapsedMs });
    } finally {
      fs.closeSync(stderr);
    }
  } finally {
    fs.closeSync(stdout);
  }

  const { status: code } = result;
  let receiptError = null;
  try {
    publishRustTrace(name, raw, trace, code, result.elapsedMs);
    if (ordinaryNativeScratch) {
      try { syncNativeTrace(trace); } catch { throw new Error("could not sync native trace"); }
    }
    if (record) {
      // The recording is the native receipt byte for byte; the elapsed time goes to the trace.
      fs.copyFileSync(path.join(raw, name + ".json"), record);
    }
  } catch (error) {
    receiptError = shortDiagnostic(redact(error.message));
  }
  if (code !== 0 || receiptError !== null) {
    try {
      publishRustDiagnostics(name, raw, out, result, receiptError, ordinaryNativeScratch ? { world, raw } : undefined);
    } catch (error) {
      console.error(`Could not publish Rust diagnostics for ${name}: ${shortDiagnostic(redact(error.message))}`);
      if (ordinaryNativeScratch) console.error(`Retained native scratch: ${scratch}`);
    }
  }
  console.log(`Rust ${name}: exit ${result.exitCode ?? result.signal ?? "unavailable"} in ${(result.elapsedMs / 1000).toFixed(1)} s`);
  return code === 0 && receiptError !== null ? 1 : code;
}

function stageRustBin(scratch, binDir) {
  if (process.platform !== "win32") return binDir;
  const runBinDir = path.join(scratch, "bin");
  fs.mkdirSync(runBinDir);
  for (const name of ["zodchi", "zodchi-server", "zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow"].map(exe)) {
    fs.copyFileSync(path.join(binDir, name), path.join(runBinDir, name));
  }
  return runBinDir;
}

function nativeRootIdentity(rootPath) {
  if (typeof rootPath !== "string" || !path.isAbsolute(rootPath)) throw new Error("invalid native scratch root");
  const info = fs.lstatSync(rootPath, { bigint: true });
  if (!info.isDirectory() || info.isSymbolicLink() || path.relative(rootPath, fs.realpathSync.native(rootPath)) !== "") {
    throw new Error("invalid native scratch root");
  }
  return info;
}

async function openNativeScratch([program, ...prefix], names, scratchParent) {
  const child = spawn(program, [...prefix, "--ordinary-scratch-owner", ...names], {
    cwd: root, windowsHide: true, stdio: ["pipe", "pipe", "inherit"],
    env: { ...process.env, TMPDIR: scratchParent, TMP: scratchParent, TEMP: scratchParent },
  });
  let failure;
  let announced;
  let readyDone = false;
  let completionStarted = false;
  let settleReady;
  const ready = new Promise((resolve, reject) => { settleReady = { resolve, reject }; });
  const fail = error => {
    failure ||= error;
    if (!readyDone) {
      readyDone = true;
      settleReady.reject(error);
    }
  };
  const closed = new Promise(resolve => {
    child.once("error", fail);
    child.once("close", (code, signal) => {
      if (!readyDone) fail(new Error("native scratch owner closed before ready"));
      if (!completionStarted) fail(new Error("native scratch owner closed before completion"));
      resolve({ code, signal });
    });
  });
  child.stdin?.on("error", fail);
  let bytes = Buffer.alloc(0);
  child.stdout?.on("error", fail);
  child.stdout?.on("data", chunk => {
    if (readyDone) return fail(new Error("unexpected native scratch owner output"));
    bytes = Buffer.concat([bytes, chunk]);
    if (bytes.length > 16384) return fail(new Error("native scratch owner output too long"));
    const newline = bytes.indexOf(10);
    if (newline < 0) return;
    if (newline !== bytes.length - 1) return fail(new Error("unexpected native scratch owner output"));
    try {
      announced = JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes.subarray(0, newline)));
      const identity = nativeRootIdentity(announced);
      readyDone = true;
      settleReady.resolve(identity);
    } catch (error) { fail(error); }
  });
  if (!child.stdin || !child.stdout) fail(new Error("native scratch owner pipes unavailable"));
  let identity;
  try {
    identity = await ready;
  } catch (error) {
    child.stdin?.end();
    await closed;
    if (typeof announced === "string") error.root = announced;
    throw error;
  }
  let finished = false;
  return {
    root: announced,
    async finish(completed) {
      if (finished) throw new Error("native scratch owner already finished");
      finished = true;
      let changed = false;
      try {
        const current = nativeRootIdentity(announced);
        changed = current.dev !== identity.dev || current.ino !== identity.ino;
      } catch { changed = true; }
      completionStarted = true;
      if (changed || failure || completed === null) {
        child.stdin.end();
        await closed;
        if (changed || failure) throw new Error("native scratch cleanup incomplete");
        return;
      }
      const written = new Promise(resolve => {
        child.stdin.end(JSON.stringify(completed) + "\n", error => resolve(!error));
      });
      const writeSucceeded = await written;
      const result = await closed;
      if (changed || failure || !writeSucceeded || result.code !== 0 || result.signal) throw new Error("native scratch cleanup incomplete");
    },
  };
}

async function runOrdinaryRustShard(names, out, { rust, binDir, scratchParent, hostOwnsFlowWorkers, timings }) {
  let owner;
  let runBinDir;
  try {
    fs.mkdirSync(out, { recursive: true });
    owner = await openNativeScratch(rust, names, scratchParent);
    runBinDir = stageRustBin(owner.root, binDir);
  } catch (error) {
    if (owner) {
      try { await owner.finish(null); } catch { /* retain the announced root */ }
    }
    console.error(`native scratch setup failed${owner?.root || error.root ? `: ${owner?.root || error.root}` : ""}`);
    return 3;
  }
  const completed = [];
  const results = [];
  for (const [index, name] of names.entries()) {
    try {
      const result = await runRustScenario(name, owner.root, out, rust, runBinDir,
        { hostOwnsFlowWorkers, timings, scratchParent, ordinaryNativeScratch: true });
      results.push(result);
      if (result === 0) completed.push(index);
      else if (result !== 3) completed.push(-index - 1);
    } catch {
      results.push(3);
      const raw = path.join(owner.root, name, "out");
      const world = path.join(owner.root, name, "world");
      try {
        publishRustDiagnostics(name, raw, out, { status: 1, error: "native scenario setup or capture failed" },
          null, { world, raw });
      } catch {
        console.error(`native scenario setup or capture failed; retained native scratch: ${owner.root}`);
      }
    }
  }
  try {
    await owner.finish(completed);
  } catch {
    const receipt = path.join(out, "scratch-cleanup.json");
    try {
      fs.writeFileSync(receipt, JSON.stringify({ error: "native scratch cleanup incomplete", root: owner.root }, null, 2) + "\n");
      syncNativeTrace(receipt);
    } catch { console.error(`Could not publish cleanup receipt; retained native scratch: ${owner.root}`); }
    console.error(`native scratch cleanup incomplete: ${owner.root}`);
    return combinedStatus(results) || 1;
  }
  return combinedStatus(results);
}

// Only the adapter's completed, failed scratch roots are eligible for expiry.
function retryScratchRemovals(parent, prefix = "") {
  for (const entry of fs.readdirSync(parent, { withFileTypes: true })) {
    if (!entry.isFile() || !entry.name.startsWith(".zodchi-delete-" + prefix)) continue;
    const name = entry.name.slice(".zodchi-delete-".length);
    if (!name || name === "." || name === "..") continue;
    const target = path.join(parent, name);
    try {
      removeRecordedDirectory(target, { resume: true });
    } catch { /* Keep the record for a later attempt. */ }
  }
}

export function expireAdapterScratch(parent, now = Date.now()) {
  retryScratchRemovals(parent, "zodchi-ci-rust-");
  for (const entry of fs.readdirSync(parent, { withFileTypes: true })) {
    if (!entry.isDirectory() || !entry.name.startsWith("zodchi-ci-rust-")) continue;
    const dir = path.join(parent, entry.name);
    try {
      retryScratchRemovals(dir);
      for (const child of fs.readdirSync(dir, { withFileTypes: true })) {
        if (!child.isDirectory()) continue;
        const target = path.join(dir, child.name);
        try {
          const marker = fs.lstatSync(path.join(target, ".zodchi-e2e-failed"));
          if (marker.isFile() && now - marker.mtimeMs >= 7 * 86400 * 1000) removeRecordedDirectory(target);
        } catch { /* Unknown scenario state stays protected. */ }
      }
      let owned = false;
      try { owned = fs.readFileSync(path.join(dir, ".zodchi-owner"), "utf8") === "adapter scratch\n"; } catch { /* Legacy root. */ }
      if (owned &&
          fs.readdirSync(dir).every(name => name === "bin" || name === ".zodchi-owner")) {
        removeRecordedDirectory(dir);
        continue;
      }
      const marker = fs.lstatSync(path.join(dir, ".zodchi-e2e-failed"));
      if (marker.isFile() && now - marker.mtimeMs >= 7 * 86400 * 1000) removeRecordedDirectory(dir);
    } catch { /* Missing markers and busy directories remain protected. */ }
  }
}

async function runRustShard(names, out, { rust, binDir, keep, record, scratchRoot, scratchParent, hostOwnsFlowWorkers, timings, ordinaryNativeScratch = false }) {
  if (!names.length) return 0;
  if (ordinaryNativeScratch && !keep && !record && !scratchRoot) {
    return runOrdinaryRustShard(names, out, { rust, binDir, scratchParent, hostOwnsFlowWorkers, timings });
  }
  const scratch = fs.mkdtempSync(path.join(scratchParent, "zodchi-ci-rust-"));
  const cleanupErrors = [];
  const busyFolders = [];
  function cleanup(action) {
    try { action(); } catch (error) {
      // A Windows folder still held by a process a scenario left behind is reported, not failed;
      // its deletion record stays for a later prune. Finding that process is 1.0.12 debt.
      if (process.platform === "win32" && (error.code === "EPERM" || error.code === "EBUSY")) busyFolders.push(error.message);
      else cleanupErrors.push(error.message);
    }
  }
  let status;
  try {
    fs.mkdirSync(out, { recursive: true });
    const runBinDir = stageRustBin(scratch, binDir);
    const results = [];
    for (const name of names) {
      const result = await runRustScenario(name, scratch, out, rust, runBinDir, { record, scratchRoot, scratchParent, hostOwnsFlowWorkers, timings });
      results.push(result);
      if (!keep && !record) {
        const target = path.join(scratch, name);
        if (result === 0) cleanup(() => removeRecordedDirectory(target));
        else if (result !== 3) cleanup(() => fs.writeFileSync(path.join(target, ".zodchi-e2e-failed"), "failed\n"));
      }
    }
    status = combinedStatus(results);
  } finally {
    if (status === 0 && !keep && !record) {
      cleanup(() => removeRecordedDirectory(scratch));
    } else {
      if (status !== undefined && !keep && !record) {
        if (process.platform === "win32") cleanup(() => removeRecordedDirectory(path.join(scratch, "bin")));
        cleanup(() => fs.writeFileSync(path.join(scratch, ".zodchi-owner"), "adapter scratch\n"));
      }
      console.log(`Kept Rust scratch for inspection: ${displayPath(scratch)}`);
    }
    for (const message of busyFolders) console.error(`Scratch folder still busy (kept): ${message}`);
    for (const message of cleanupErrors) console.error(`Scratch cleanup incomplete: ${message}`);
  }
  return combinedStatus([status, cleanupErrors.length ? 1 : 0]);
}

async function runShard(names, out, runners, ports) {
  try {
    const node = await runNodeShard(names.filter(name => !ports.has(name)), out, runners);
    const rust = await runRustShard(names.filter(name => ports.has(name)), path.join(out, "rust"), runners);
    return combinedStatus([node, rust]);
  } catch (error) {
    console.error(`Shard did not finish: ${shortDiagnostic(redact(error.message))}`);
    return 3;
  }
}

export async function runE2e(plan, out, {
  env = process.env,
  binDir = path.resolve(env.CI_E2E_BIN_DIR || path.resolve(root, env.CARGO_TARGET_DIR || "rust/target", "debug")),
  node = [process.execPath, runner],
  rust = [path.join(binDir, exe("zodchi-e2e"))],
  coverageManifest,
  hostOwnsFlowWorkers = false,
  keep = false, record, scratchRoot, scratchParent = os.tmpdir(), ordinaryNativeScratch = false, managedTrace = false,
} = {}) {
  if (!managedTrace) out = explicitDestination("--out", out, scratchParent);
  record = explicitDestination("--record", record, scratchParent);
  scratchRoot = explicitDestination("--scratch-root", scratchRoot, scratchParent);
  try { expireAdapterScratch(scratchParent); } catch (error) { console.error(`Could not expire scratch: ${error.message}`); }
  if (plan.mode === "skip") {
    console.log("Scenario summary: 0 scenarios, total 0.0 s; slowest: ");
    return 0;
  }
  if (!["full", "selected"].includes(plan.mode) || !Array.isArray(plan.scenarios)) {
    throw new Error("Invalid CI e2e plan");
  }
  if ((record || scratchRoot) && (plan.mode !== "selected" || plan.scenarios.length !== 1 || !record)) {
    throw new Error("Recording requires one selected scenario and a destination file");
  }
  const { pinned, ports, nativeOnly } = loadCoverage(coverageManifest);
  const nodeNames = nativeOnly ? new Set() : listNodeScenarios(node);
  const rustNames = ports.size ? listRustScenarios(rust) : new Set();
  for (const id of ports.keys()) {
    if (!rustNames.has(id)) throw new Error(`Configured port ${id} is missing from the Rust registry`);
  }
  if (nativeOnly) for (const id of rustNames) {
    if (!pinned.has(id)) throw new Error(`Rust scenario ${id} is missing from the coverage manifest`);
  }
  const available = new Set([...nodeNames, ...ports.keys()]);
  const required = plan.mode === "full" ? pinned.keys() : plan.scenarios;
  for (const id of required) {
    if (!available.has(id)) throw new Error(`Scenario ${id} is missing from the eligible CI registries`);
  }
  const names = plan.mode === "selected" ? plan.scenarios : [...available];
  const count = shardCount(env.CI_E2E_SHARDS, os.availableParallelism?.() ?? os.cpus().length);
  const seconds = loadDurations();
  const duration = durationLookup(seconds);
  const timings = [];
  const runners = { node, rust, binDir, keep: Boolean(keep || record || env.ZODCHI_E2E_KEEP), record, scratchRoot, scratchParent, hostOwnsFlowWorkers, ordinaryNativeScratch, timings };
  const summary = () => {
    console.log(scenarioSummary(timings));
  };
  const traces = path.resolve(out);
  const index = env.CI_E2E_SHARD;
  if (index !== undefined) {
    const browserCount = browserShardCount(env.CI_E2E_BROWSER_SHARDS);
    if (!/^(0|[1-9][0-9]?)$/.test(index) || Number(index) >= count + browserCount) {
      throw new Error("CI_E2E_SHARD must be from 0 to CI_E2E_BROWSER_SHARDS + CI_E2E_SHARDS - 1");
    }
    const shard = ciShardPlan(names, count, seconds, browserCount)[Number(index)];
    console.log(`CI shard ${index}: ${shard.length} scenarios: ${shard.join(", ")}`);
    const result = await runShard(shard, path.join(traces, `shard-${index}`), runners, ports);
    summary();
    return result;
  }
  const phases = phasePlan(names, count, seconds);
  for (const { number, shards } of phases) for (const [i, shard] of shards.entries()) {
    const expected = shard.reduce((total, name) => total + duration(name), 0);
    console.log(`${phaseShardLabel(number, i).display}: ${shard.length} scenarios, expected ${Number(expected.toFixed(1))} seconds: ${shard.join(", ")}`);
  }
  const results = [];
  for (const { number, shards } of phases) {
    results.push(...await Promise.all(shards.map((shard, i) =>
      runShard(shard, path.join(traces, phaseShardLabel(number, i).trace), runners, ports))));
  }
  summary();
  return combinedStatus(results);
}

if (process.argv[1] && path.resolve(process.argv[1]) === script) {
  const [command, out] = process.argv.slice(2);
  if (command === "affected" && out) {
    console.log(JSON.stringify(affectedFromGit(out)));
  } else if (command === "select") {
    const plan = process.env.GITHUB_EVENT_NAME === "pull_request" ? await selectPullRequest() : full;
    console.log(`CI coverage: ${plan.mode}${plan.scenarios.length ? " (" + plan.scenarios.join(", ") + ")" : ""}`);
    fs.appendFileSync(process.env.GITHUB_OUTPUT, `mode=${plan.mode}\nplan=${JSON.stringify(plan)}\n`);
  } else if (command === "run" && out) {
    const plan = JSON.parse(process.env.CI_E2E_PLAN);
    // The CI step waits for every Rust scenario while the runner's Windows job stays open.
    process.exitCode = await runE2e(plan, out, { hostOwnsFlowWorkers: true });
  } else {
    throw new Error("Expected select or run <trace-directory>");
  }
}
