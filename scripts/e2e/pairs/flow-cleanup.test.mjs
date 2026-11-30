import assert from "node:assert/strict";
import path from "node:path";
import test from "node:test";
import { createHash } from "node:crypto";
import { compare, scenarios } from "./flow-cleanup.mjs";

const bytes = text => [...Buffer.from(text)];
const windowsRoot = "C:" + path.win32.sep;
const binary = id => path.win32.join(windowsRoot, "built", id, "zodchi.exe");
const base = "a".repeat(40);
const command = "flow-cleanup-command";
const buildCache = "flow-cleanup-build-cache";
const underLimit = "flow-cleanup-under-limit";
const math = "src/math.mjs";
const leaf = "target/debug/deps/old";

function record(scenario, lane, names) {
  const root = path.win32.join(windowsRoot, "disposable-" + lane);
  const dir = path.win32.join(root, scenario);
  const repo = path.win32.join(dir, "repo");
  const exe = binary(lane);
  const commands = [{
    program: "git", cwd: root,
    argv: ["-c", "init.defaultBranch=main", "init", "-q", path.win32.join(root, "flow-seed", "repo")],
    code: 0, timedOut: false, stdoutBytes: [], stderrBytes: [],
  }];
  const run = (argv, output, stderr = "") => commands.push({
    program: exe, cwd: repo, argv: ["flow", ...argv],
    code: 0, timedOut: false, stdoutBytes: bytes(JSON.stringify(output, null, 2) + "\n"), stderrBytes: bytes(stderr),
  });
  return {
    run, dir, repo,
    data: { scenario, root, verdict: "pass", commands, observations: {}, assertions: [
      "git init repo", "the fixture has its baseline commit " + base,
      "the fixture copy has the seed baseline commit", ...names,
    ].map(name => ({ name, passed: true })) },
  };
}

function buildRecord(lane) {
  const { data, dir, run } = record(buildCache, lane, [
    "preview counts only the old artifact", "sweep succeeds", "sweep keeps fresh artifacts",
  ]);
  const writer = path.win32.join(dir, "zodchi-home", "flow-cache", "fixture", "writer");
  for (const apply of [false, true]) {
    run(apply ? ["cleanup", "--apply"] : ["cleanup"], {
      apply, items: [{ kind: "build-cache", path: writer, sizeBytes: 12, removed: apply, reason: "inactive build artifacts" }],
      bytesFreed: apply ? 12 : 0, totalBytes: 12, kept: [], errors: [],
    });
  }
  data.observations.buildAfter = [[path.win32.join(writer, leaf), false],
    [path.win32.join(writer, "target/debug/deps/fresh"), true]];
  return data;
}

function limitRecord(lane) {
  const { data, dir, repo, run } = record(underLimit, lane, [
    "the check completes", "the under-limit cache retains its old artifact", "no automatic sweep is journaled",
  ]);
  const home = path.win32.join(dir, "zodchi-home");
  const id = "20261129-150000-" + (lane === "node" ? "111aaa" : "222bbb");
  const journal = path.win32.join(home, "flows", id);
  const slash = repo.replaceAll("\\", "/").toLowerCase();
  const slug = slash.replace(/[^a-z0-9]/g, "-").slice(-16) + "-"
    + createHash("sha256").update(slash).digest("hex").slice(0, 12);
  const checkout = path.win32.join(home, "flow-checks", slug, "checkout");
  const tree = (lane === "node" ? "a" : "b").repeat(40);
  const evidence = [{ command: "node make-old.mjs", source: "checks", exitCode: 0,
    log: path.win32.join(journal, "logs", "checks-1", "checks-1.log"), ms: lane === "node" ? 22 : 46 }];
  const verification = { checkout, evidence, tree };
  const args = path.win32.join(dir, "args-00000000-0000-4000-8000-000000000001.json");
  run(["code-package", "--args", args], {
    runId: id, journal, base, approved: true, verdict: "approved", verification,
    rounds: [{ n: 1, verdict: "approved", checks: { ...verification, ok: true },
      review: { verdict: "approved", reviewFile: path.win32.join(journal, "reviews", "review-1.json") },
      commit: { commit: "f".repeat(40), parent: base, tree, files: [math] }, verification }],
    write: { changed: [repo + "/" + math] },
  }, id + ": write · codex/fake-writer medium · flow-" + id + "-write\n"
    + id + ": review 1 · codex/fake-reviewer high · flow-" + id + "-review-1\n");
  data.observations.artifact = [path.win32.join(dir, "artifact-path.txt"), path.win32.join(checkout, leaf), "old artifact"];
  data.observations.underSweeps = [];
  data.observations.underBase = base + "\n";
  data.observations.packageHead = "f".repeat(40) + "\n";
  data.observations.packageArgs = [args, JSON.stringify({
    label: "clamp", files: [math], repo, brief: path.win32.join(dir, "brief.md"), checks: ["node make-old.mjs"], verify: [],
  })];
  return data;
}

const join = path.win32.join;
const archiveDate = "2026-11-29";

function report(fixture, flags, items = [], kept = []) {
  fixture.run(["cleanup", ...flags], {
    apply: flags.includes("--apply"), items, kept, errors: [],
    totalBytes: items.reduce((total, row) => total + row.sizeBytes, 0),
    bytesFreed: items.reduce((total, row) => total + (row.removed && !row.movedTo ? row.sizeBytes : 0), 0),
  });
}

function commandPackage(fixture, runId, check) {
  const { data, dir, repo, run } = fixture;
  const home = join(dir, "zodchi-home");
  const journal = join(home, "flows", runId);
  const workspace = join(home, "flow-candidates", runId);
  const foldedRepo = repo.replaceAll("\\", "/").toLowerCase();
  const claimSlug = foldedRepo.replace(/[^a-z0-9]/g, "-");
  const slug = claimSlug.slice(-16) + "-" + createHash("sha256").update(foldedRepo).digest("hex").slice(0, 12);
  const checkout = join(home, "flow-checks", slug, "checkout");
  const candidate = "c".repeat(40);
  const tree = "d".repeat(40);
  const staging = "e".repeat(40);
  const args = join(dir, "args-00000000-0000-4000-8000-000000000001.json");
  const checks = [check ?? "node test/math.test.mjs"];
  const verify = check ? [] : ["node smoke.mjs"];
  const evidence = [...checks, ...verify].map((command, i) => ({
    command, source: i === 0 ? "checks" : "args.verify", exitCode: 0, ms: 10,
    log: join(journal, "logs", "checks-1", i === 0 ? "checks-1.log" : "args-verify-1.log"),
  }));
  const verification = { checkout, evidence, tree };
  const commit = { commit: candidate, parent: base, tree, files: [math] };
  const isolated = check ? {} : {
    workspace, targetBranch: "refs/heads/main",
    candidate: { commit: candidate, tree, round: 1, ref: "refs/zodchi/candidates/" + runId + "/1" },
    application: { status: "pending", command: "zodchi flow apply " + runId },
  };
  if (!check) commit.staging = { commit: staging, parent: base, tree, files: [math] };
  const argsReceipt = [args, JSON.stringify({
    label: "clamp", files: [math], repo, brief: join(dir, "brief.md"), checks, verify,
    ...(!check && { isolated: true }),
  })];
  if (check) {
    Object.assign(data.observations, { busyArgs: argsReceipt, busyBase: base + "\n", busyHead: candidate + "\n" });
  } else {
    Object.assign(data.observations, { packageArgs: argsReceipt, candidateRefs: [candidate + "\n", staging + "\n"] });
  }
  run(["code-package", "--args", args], {
    runId, journal, base, approved: true, verdict: "approved", verification, ...isolated,
    rounds: [{ n: 1, verdict: "approved", checks: { ...verification, ok: true }, verification, commit,
      review: { verdict: "approved", reviewFile: join(journal, "reviews", "review-1.json") } }],
    write: { changed: [join(check ? repo : workspace, math)] },
  }, runId + ": write · codex/fake-writer medium · flow-" + runId + "-write\n"
    + runId + ": review 1 · codex/fake-reviewer high · flow-" + runId + "-review-1\n");
  return { home, journal, claimSlug, slug, candidate, tree };
}

function commandRecord(lane, sharedBatch) {
  const fixture = record(command, lane, []);
  const { data, dir, run } = fixture;
  const seen = data.observations;
  const assertions = (...names) => data.assertions.push(...names.map(name => ({ name, passed: true })));
  const runId = "20261129-150000-" + (lane === "node" ? "111aaa" : "222bbb");
  const { home, journal, claimSlug, candidate, tree } = commandPackage(fixture, runId);
  assertions("an isolated candidate is approved");
  run(["apply", runId], null, "zodchi flow: cut after candidate files (ZODCHI_FLOW_CUT)\n");
  Object.assign(data.commands.at(-1), { code: 75, stdoutBytes: [] });
  assertions("application is interrupted after recording its pending receipt", "the pending receipt points at this run",
    "the interrupted application owns the shared claim");

  const legacy = join(dir, "home", ".zodchi", "packages");
  const claim = join(legacy, claimSlug, "clamp.json");
  const pending = join(legacy, claimSlug, "applications", "pending.json");
  const saved = { run: runId, label: "clamp", base, files: [math], brief: join(dir, "brief.md"),
    openedAt: "2026-11-29T15:00:00.000Z" };
  const receipt = JSON.stringify({ ...saved, status: "open" });
  const closed = JSON.stringify({ ...saved, status: "done", closedAt: "2026-11-29T15:01:00.000Z" });
  const pendingReceipt = JSON.stringify({ runId });
  const row = (kind, path, sizeBytes, reason = "stale fixture") => ({ kind, path, sizeBytes, reason, removed: false });
  const receiptRows = claimReceipt => [
    row("claim", claim, Buffer.byteLength(claimReceipt)), row("pending-application", pending, Buffer.byteLength(pendingReceipt)),
  ];
  seen.cutRecords = seen.defaultRecords = [[claim, receipt], [pending, pendingReceipt]];
  report(fixture, ["--claims", "--apply"], [], receiptRows(receipt).map(item => ({ ...item, reason: "another journal home" })));
  assertions("cleanup runs from the default profile while the custom home owns the run",
    "the default profile reports clamp.json without archiving it", "the default profile preserves clamp.json",
    "the default profile reports pending.json without archiving it", "the default profile preserves pending.json");

  const checks = join(home, "flow-checks");
  const cache = join(home, "flow-cache");
  const packages = join(home, "packages");
  const gone = "deleted-repository-fixture";
  const existing = "existing-repository-fixture";
  const stage = join(checks, gone + ".stage-.p-deadbeef");
  const temp = "zodchi-flow-" + runId + "-verify-0123abcd";
  const stale = join(packages, "another-checkout", "stale.json");
  const staleContents = JSON.stringify({ run: "missing-run", label: "stale", status: "open", files: [math] });
  const repositoryRecord = JSON.stringify({ path: join(dir, "deleted-repository"), lastUsed: "2000-01-01T00:00:00.000Z" });
  const journalBytes = '{"runId":"old-unreferenced","workflow":"code-package"}'
    + '{"kind":"finished","verdict":"blocked","at":"2000-01-01T00:00:00.000Z"}\n'
    + '{"approved":false,"verdict":"blocked"}';
  const targets = [
    row("check-cache", join(checks, gone), Buffer.byteLength(repositoryRecord + "check cache payloadabandoned stageread-only cache file")),
    row("check-cache", join(cache, gone), Buffer.byteLength("writer cache payload")),
    row("writer-workspace", join(home, "flow-writers", runId), Buffer.byteLength("export default 1;\n")),
    row("check-temp", join(dir, "check-temp", temp), Buffer.byteLength("interrupted check\n")),
    row("journal", join(home, "flows", "old-unreferenced"), Buffer.byteLength(journalBytes)),
    row("claim", stale, Buffer.byteLength(staleContents)),
  ];
  const archive = (root, batchTime, file) => join(root, ".removed", archiveDate,
    "20261129-" + batchTime + "-" + runId.slice(-6), path.win32.relative(root, file));
  const staleDestination = archive(packages, "150100", stale);
  const flags = ["--journals", "--retention-days", "1", "--claims"];
  report(fixture, flags, targets);
  const [goneCheck, goneCache, writers, tempCheck, unused] = targets.map(item => item.path);
  seen.previewPaths = [goneCheck, goneCache, stage, writers, tempCheck, unused, stale].map(file => [file, true]);
  assertions("the default invocation is a dry run", "preview reports the deleted repository cache and its size",
    "preview reports the deleted repository cache and its size", "the existing repository cache is kept",
    "preview retains the marker and counts the stage only in its cache", "preview lists and keeps " + runId,
    "preview lists and keeps " + temp, "preview lists and keeps old-unreferenced", "preview lists and keeps stale.json",
    "the journal referenced by pending.json is ineligible even past retention");
  report(fixture, [...flags, "--apply"], targets.map(item => ({
    ...item, removed: true, ...(item.path === stale && { movedTo: staleDestination }),
  })));
  report(fixture, []);
  seen.staleArchive = [staleDestination, staleContents];
  seen.applyPaths = [[goneCheck, false], [goneCache, false], [stage, false], [join(checks, existing), true],
    [join(cache, existing), true], [writers, false], [tempCheck, false], [unused, false], [stale, false], [journal, true], [pending, true]];
  assertions("cleanup reports the bytes it reclaimed", "apply removes the deleted repository cache",
    "apply removes the deleted repository cache", "cache removal also removes the abandoned stage marker",
    "cleanup can scan again after removing the stage marker", "apply keeps the existing repository cache",
    "cleanup removes " + runId, "cleanup removes " + temp, "cleanup removes old-unreferenced", "cleanup removes stale.json",
    "the stale claim is archived under packages", "the archived claim retains its contents", "the journal and pending application survive cleanup");

  run(["apply", runId], { runId, status: "applied", branch: "refs/heads/main", tree, commit: candidate });
  seen.appliedHead = candidate;
  assertions("the interrupted application reaches the approved commit");
  seen.sharedRecords = [[claim, closed], [pending, pendingReceipt]];
  report(fixture, ["--claims"], receiptRows(closed));
  assertions("the custom home can preview its stale shared records",
    "preview lists and keeps the shared clamp.json after its journal disappears",
    "preview lists and keeps the shared pending.json after its journal disappears");
  const destinations = [archive(legacy, "150200", claim), archive(legacy, sharedBatch ? "150200" : "150201", pending)];
  report(fixture, ["--claims", "--apply"], receiptRows(closed).map((item, i) => ({
    ...item, removed: true, movedTo: destinations[i],
  })));
  seen.sharedArchives = seen.sharedRecords.map(([, contents], i) => [destinations[i], contents, false]);
  assertions("the owning custom home can archive the stale shared records");
  for (const file of [claim, pending]) assertions("cleanup archives the shared " + path.win32.basename(file),
    "the shared record is archived in the default profile", "the archived record retains its contents");
  seen.inspectionGuard = "windows";

  const busy = record("flow-cleanup-busy-cache", lane, []);
  const busyId = runId.replace("150000", "150300");
  const { home: busyHome, slug } = commandPackage(busy, busyId, "node wait-check.mjs");
  const completed = busy.data.commands.pop();
  const busyCheck = join(busyHome, "flow-checks", slug);
  const busyCache = join(busyHome, "flow-cache", slug);
  const writer = join(busyCache, "writer");
  const old = join(writer, leaf);
  report(busy, ["--apply"]);
  busy.run(["cleanup", "--apply"], {
    apply: true, items: [{ path: writer, kind: "build-cache", sizeBytes: 9, reason: "inactive build artifacts", removed: false }],
    kept: [], errors: [writer + ": the check slot is busy or has an unsettled child"], totalBytes: 9, bytesFreed: 0,
  });
  busy.data.commands.at(-1).code = 2;
  busy.data.commands.push(completed);
  data.commands.push(...busy.data.commands.slice(1));
  Object.assign(seen, busy.data.observations, {
    busyRecord: [join(busy.dir, "check-ready"), "ready", join(busyCheck, "repository.json"),
      JSON.stringify({ path: busy.repo, lastUsed: "2026-11-29T15:03:00.000Z" })],
    busyKeptBefore: [], busyKeptAfter: [], busyCaches: [[busyCheck, true], [busyCache, true]],
    busyBuild: [[old, true]], busyAfter: [[old, false]],
    busyCheckoutBytes: [join(busyCheck, "checkout"), 2400],
    busySweeps: [{ path: join(busyCheck, "checkout"), at: "2026-11-29T15:04:00.000Z", seq: 4,
      kind: "cleanup", action: "build-cache sweep", error: null, bytesBefore: 2400, bytesAfter: 2400 },
    { path: writer, at: "2026-11-29T15:04:00.000Z", seq: 5,
      kind: "cleanup", action: "build-cache sweep", error: null, bytesBefore: 9, bytesAfter: 0 }],
  });
  assertions("the fixture copy has the seed baseline commit", "checkout publication preserves the repository record",
    "cleanup runs while the check slot is busy", "cleanup keeps both directories of a busy cache",
    "the busy slot protects build artifacts", "the over-limit cache is swept after the check", "the automatic sweep records its byte counts");
  return data;
}

function comparePair(left, right) {
  return compare(left, right, binary("node"), binary("rust"));
}

function changeJson(data, index, change) {
  const spawned = data.commands[index];
  const value = JSON.parse(Buffer.from(spawned.stdoutBytes));
  change(value);
  spawned.stdoutBytes = bytes(JSON.stringify(value, null, 2) + "\n");
}

test("registers the original IDs and compares independent Windows fixture records", () => {
  assert.deepEqual(scenarios, ["flow-cleanup-command", "flow-cleanup-interrupted", buildCache, underLimit]);
  assert.doesNotThrow(() => comparePair(buildRecord("node"), buildRecord("rust")));
  assert.doesNotThrow(() => comparePair(limitRecord("node"), limitRecord("rust")));
});

test("compares two archived rows with matching batch grouping across lanes", () => {
  assert.doesNotThrow(() => comparePair(commandRecord("node", true), commandRecord("rust", true)));
  assert.doesNotThrow(() => comparePair(commandRecord("node", false), commandRecord("rust", false)));
  assert.throws(() => comparePair(commandRecord("node", true), commandRecord("rust", false)), /lane evidence/);
});

test("rejects a reused batch and a wrong destination even when archive observations agree with the report", () => {
  const left = commandRecord("node", true);
  const cases = [
    [right => {
      const earlier = right.observations.staleArchive[0].split(path.win32.sep).at(-3);
      const destination = right.observations.sharedArchives[1][0].split(path.win32.sep);
      destination[destination.indexOf(".removed") + 2] = earlier;
      return destination.join(path.win32.sep);
    }, /archive batch reused across cleanup calls/],
    [right => right.observations.sharedArchives[1][0] + ".bak", /pending archive path/],
  ];
  for (const [destination, error] of cases) {
    const right = commandRecord("rust", true);
    const changed = destination(right);
    const commandIndex = right.commands.findLastIndex(step => step.argv.join(" ") === "flow cleanup --claims --apply");
    changeJson(right, commandIndex, report => { report.items[1].movedTo = changed; });
    right.observations.sharedArchives[1][0] = changed;
    assert.throws(() => comparePair(left, right), error);
  }
});

test("binds the busy diagnostic and both sweep events to the measured fixture", () => {
  for (const mutate of [
    r => { r.commands.at(-2).code = 0; },
    r => { changeJson(r, r.commands.length - 2, report => { report.errors = ["slot busy"]; }); },
    r => { r.observations.busyCheckoutBytes[1]++; },
    r => { r.observations.busySweeps[0].bytesAfter--; },
    r => { r.observations.busySweeps.pop(); },
  ]) {
    const right = commandRecord("rust", true);
    mutate(right);
    assert.throws(() => comparePair(commandRecord("node", true), right));
  }
});

test("rejects command, report, observation and assertion drift", () => {
  const cases = [
    ["code", r => { r.commands[1].code = 3; }],
    ["timeout", r => { r.commands[1].timedOut = true; }],
    ["binary", r => { r.commands[1].program = "zodchi.exe"; }],
    ["argv", r => { r.commands[1].argv.push("--apply"); }],
    ["cwd", r => { r.commands[1].cwd = r.root; }],
    ["missing bytes", r => { delete r.commands[1].stdoutBytes; }],
    ["stderr", r => { r.commands[1].stderrBytes.push(42); }],
    ["unknown command field", r => { r.commands[1].extra = "drift"; }],
    ["swapped steps", r => { [r.commands[1], r.commands[2]] = [r.commands[2], r.commands[1]]; }],
    ["missing command", r => { r.commands.pop(); }],
    ["changed asserted value", r => { r.assertions.at(-1).passed = false; }],
    ["same assertion count", r => { r.assertions.at(-1).name = "another assertion"; }],
    ["missing observation", r => { delete r.observations.buildAfter; }],
    ["new observation", r => { r.observations.other = false; }],
    ["swapped effects", r => { r.observations.buildAfter.reverse(); }],
    ["wrong Windows path", r => { r.observations.buildAfter[0][0] = r.root + "\\outside"; }],
    ["changed effect", r => { r.observations.buildAfter[0][1] = true; }],
    ["unknown output field", r => changeJson(r, 1, json => { json.items[0].newField = "different"; })],
    ["changed report size", r => changeJson(r, 1, json => { json.items[0].sizeBytes++; json.totalBytes++; })],
    ["unexpected report item", r => changeJson(r, 1, json => { json.kept.push({ ...json.items[0], path: r.root }); })],
    ["missing report item", r => changeJson(r, 1, json => { json.items = []; json.totalBytes = 0; })],
    ["duplicate JSON key", r => {
      const text = Buffer.from(r.commands[1].stdoutBytes).toString();
      r.commands[1].stdoutBytes = bytes(text.replace('"apply": false,', '"apply": true, "apply": false,'));
    }],
  ];
  for (const [name, mutate] of cases) {
    const right = buildRecord("rust");
    mutate(right);
    assert.throws(() => comparePair(buildRecord("node"), right), undefined, name);
  }
});

test("rejects mutually failing records and shared scratch roots", () => {
  const failed = [buildRecord("node"), buildRecord("rust")];
  for (const record of failed) record.verdict = "fail";
  assert.throws(() => comparePair(...failed), /verdict/);
  const shared = buildRecord("node");
  assert.throws(() => compare(shared, structuredClone(shared), binary("node"), binary("node")), /independent/);
});

test("binds the artifact to the specific check checkout and validates repeated references", () => {
  const cases = [
    ["swapped marker and artifact", record => { record.observations.artifact.reverse(); }],
    ["external artifact", record => { record.observations.artifact[1] = path.win32.join(windowsRoot, "other", "old"); }],
    ["changed artifact bytes", record => { record.observations.artifact[2] = "new artifact"; }],
    ["sweep occurred", record => { record.observations.underSweeps.push({ action: "build-cache sweep" }); }],
    ["different evidence value", record => changeJson(record, 1, value => { value.rounds[0].checks.evidence[0].ms++; })],
    ["different output path", record => changeJson(record, 1, value => { value.rounds[0].checks.evidence[0].log += ".new"; })],
    ["different repeated tree", record => changeJson(record, 1, value => { value.rounds[0].verification.tree = "e".repeat(40); })],
    ["changed ref evidence", record => { record.observations.packageHead = "e".repeat(40) + "\n"; }],
    ["wrong args file", record => { record.observations.packageArgs[0] += ".bak"; }],
    ["unexpected package data", record => changeJson(record, 1, value => { value.unknown = value.journal; })],
  ];
  for (const [name, mutate] of cases) {
    const right = limitRecord("rust");
    mutate(right);
    assert.throws(() => comparePair(limitRecord("node"), right), undefined, name);
  }
});
