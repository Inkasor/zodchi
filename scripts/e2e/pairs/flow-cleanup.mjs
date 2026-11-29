import path from "node:path";
import { createHash } from "node:crypto";
import { isDeepStrictEqual } from "node:util";
import { inflateSync } from "node:zlib";

export const scenarios = [
  "flow-cleanup-command",
  "flow-cleanup-interrupted",
  "flow-cleanup-build-cache",
  "flow-cleanup-under-limit",
];

const [command, interrupted, buildCache, underLimit] = scenarios;
const math = "src/math.mjs";
const oid = /^[0-9a-f]{40}$/;
const runId = /^\d{8}-\d{6}-[0-9a-f]{6}$/;
const stageName = /^\.p-[0-9a-f]{8}$/;
const argsName = /^args-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\.json$/;
const marker = role => "\0" + role + "\0";
const length = value => Buffer.byteLength(value);
const sha = (algorithm, value) => createHash(algorithm).update(value).digest("hex");
const byteArray = value => Array.isArray(value) && value.every(n => Number.isInteger(n) && n >= 0 && n <= 255);
const timestamp = value => typeof value === "string" && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/.test(value)
  && Number.isFinite(Date.parse(value));

function requireValue(condition, label) {
  if (!condition) throw new Error(label);
}

function equal(actual, expected, label) {
  if (!isDeepStrictEqual(actual, expected)) {
    throw new Error(label + " differs");
  }
}

function utf8(bytes, label) {
  requireValue(byteArray(bytes), label + " bytes");
  const buffer = Buffer.from(bytes);
  const text = buffer.toString("utf8");
  requireValue(Buffer.from(text).equals(buffer), label + " UTF-8");
  return text;
}

// Bind exact scalar locations while retaining the JSON spelling, order and framing everywhere else.
function jsonText(text, visit) {
  const value = JSON.parse(text);
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
  let cursor = 0;
  const replacements = [];
  function read(parts) {
    const token = tokens[cursor++];
    if (token[0] === "{") {
      const keys = new Set();
      while (tokens[cursor][0] !== "}") {
        const key = JSON.parse(tokens[cursor++][0]);
        requireValue(!keys.has(key), "duplicate JSON key " + [...parts, key].join("."));
        keys.add(key);
        cursor++;
        read([...parts, key]);
        if (tokens[cursor][0] === ",") cursor++;
      }
      cursor++;
    } else if (token[0] === "[") {
      let index = 0;
      while (tokens[cursor][0] !== "]") {
        read([...parts, index++]);
        if (tokens[cursor][0] === ",") cursor++;
      }
      cursor++;
    } else {
      const replacement = visit(value, parts, JSON.parse(token[0]));
      if (replacement !== undefined) replacements.push([token.index, token[0].length, JSON.stringify(replacement)]);
    }
  }
  read([]);
  for (const [index, count, value] of replacements.reverse()) {
    text = text.slice(0, index) + value + text.slice(index + count);
  }
  return text;
}

function boundJson(text, define) {
  const fields = new Map();
  const bind = (parts, expected, canonical) => fields.set(JSON.stringify(parts), { expected, canonical });
  define(JSON.parse(text), bind);
  const result = jsonText(text, (_, parts, actual) => {
    const key = JSON.stringify(parts);
    const field = fields.get(key);
    if (!field) return;
    equal(actual, field.expected, "JSON " + parts.join("."));
    fields.delete(key);
    return field.canonical;
  });
  equal(fields.size, 0, "missing JSON fields " + [...fields.keys()].join(", "));
  return result;
}

function lane(record, exe) {
  const { scenario, root, commands, assertions, verdict, observations, ...extra } = record;
  requireValue(scenarios.includes(scenario) && verdict === "pass", "cleanup scenario or verdict");
  requireValue(typeof root === "string", "scratch root");
  const windows = /^[a-z]:[\\/]/i.test(root);
  const p = windows ? path.win32 : path.posix;
  const join = p.join;
  requireValue(p.isAbsolute(root) && p.resolve(root) === root, "scratch root form");
  const slash = value => windows ? value.replaceAll("\\", "/") : value;
  const folded = value => windows ? slash(value).toLowerCase() : value;
  function at(actual, expected, label) {
    requireValue(typeof actual === "string" && folded(actual) === folded(expected), label + " path");
  }
  const name = new Set();
  function observed(key) {
    requireValue(observations && Object.hasOwn(observations, key), "missing observation " + key);
    name.add(key);
    return observations[key];
  }
  function paths(key, expected) {
    const rows = observed(key);
    requireValue(Array.isArray(rows) && rows.length === expected.length, key + " rows");
    expected.forEach(([file, exists], i) => {
      requireValue(Array.isArray(rows[i]) && rows[i].length === 2, key + " row");
      at(rows[i][0], file, key + " " + i);
      equal(rows[i][1], exists, key + " exists " + i);
    });
  }

  const result = [];
  const assertionNames = [];
  let index = 0;
  function assertionsAt(...names) { assertionNames.push(...names); }
  function step(argv, cwd, code, program = exe) {
    const label = "command " + index;
    const entry = commands?.[index++];
    requireValue(entry && typeof program === "string" && program.length > 0, label + " missing");
    const { program: actual, argv: args, cwd: reported, code: exit, timedOut, stdout, stderr,
      stdoutBytes, stderrBytes, ...unknown } = entry;
    equal(actual, program, label + " binary");
    at(reported, cwd, label + " cwd");
    equal(args, argv, label + " argv");
    equal(exit, code, label + " exit");
    equal(timedOut, false, label + " timeout");
    requireValue(byteArray(stdoutBytes) && byteArray(stderrBytes), label + " bytes");
    const output = { stdout: Buffer.from(stdoutBytes), stderr: Buffer.from(stderrBytes), unknown };
    if (stdout !== undefined) equal(stdout, output.stdout.toString("utf8"), label + " stdout text");
    if (stderr !== undefined) equal(stderr, output.stderr.toString("utf8"), label + " stderr text");
    result.push(output);
    return output;
  }

  const seed = /^the fixture has its baseline commit ([0-9a-f]{40})$/.exec(assertions?.[1]?.name)?.[1];
  requireValue(seed, "fixture baseline assertion");
  const git = step(["-c", "init.defaultBranch=main", "init", "-q", join(root, "flow-seed", "repo")], root, 0, "git");
  equal(git.stdout.length, 0, "git init stdout");
  assertionsAt("git init repo", "the fixture has its baseline commit " + seed);

  function fixture(id) {
    assertionsAt("the fixture copy has the seed baseline commit");
    const dir = join(root, id);
    const repo = join(dir, "repo");
    const home = join(dir, "zodchi-home");
    const legacy = join(dir, "home", ".zodchi", "packages");
    const foldedRepo = folded(repo);
    const claimSlug = foldedRepo.replace(/[^a-z0-9]/giu, "-");
    const slug = claimSlug.slice(-16) + "-" + sha("sha256", foldedRepo).slice(0, 12);
    const parent = join(home, "flow-checks", slug);
    return { dir, repo, home, legacy, claimSlug, slug, parent, checkout: join(parent, "checkout"),
      flow: (args, code = 0) => step(["flow", ...args], repo, code) };
  }

  const f = fixture(scenario === interrupted ? "flow-cleanup-cut" : scenario);
  const replay = new Set();
  function checkedRef(text, label) {
    const value = /^([0-9a-f]{40})\n$/.exec(text)?.[1];
    requireValue(value, label + " ref");
    return value;
  }

  function packageStep(world, { resume, cut, isolated = false, check, stagedTree, busy = false } = {}) {
    const kind = resume ? "--resume" : "--args";
    const arg = resume ?? commands?.[index]?.argv?.[3];
    if (!resume) {
      requireValue(typeof arg === "string" && argsName.test(p.basename(arg)), "package args filename");
      at(arg, join(world.dir, p.basename(arg)), "package args");
      const [file, text, ...rest] = observed(busy ? "busyArgs" : "packageArgs");
      at(file, arg, "observed args");
      equal(rest, [], "args observation fields");
      jsonText(text, () => undefined);
      const args = JSON.parse(text);
      at(args.repo, world.repo, "args repo");
      at(args.brief, join(world.dir, "brief.md"), "args brief");
      equal([args.label, args.files, args.checks, args.verify, args.isolated],
        ["clamp", [math], check ? [check] : ["node test/math.test.mjs"],
          check ? [] : ["node smoke.mjs"], isolated ? true : undefined], "package args contents");
      result.push({ ...args, repo: marker("args repo"), brief: marker("args brief") });
    }
    const out = world.flow(["code-package", kind, arg], cut ? 75 : 0);
    if (cut) {
      cutOutput(out, cut, ["write"], resume ?? observed("stageRun"));
      return;
    }
    const text = utf8([...out.stdout], "package stdout");
    const data = JSON.parse(text);
    const run = data.runId;
    requireValue(runId.test(run) && !replay.has(run), "package runId");
    replay.add(run);
    if (resume) equal(run, resume, "resumed run");
    const journal = join(world.home, "flows", run);
    const workspace = isolated ? join(world.home, "flow-candidates", run) : world.repo;
    const base = data.base;
    const round = data.rounds?.[0];
    equal(data.rounds?.length, 1, "package rounds");
    equal([data.approved, data.verdict, round.n, round.verdict, round.checks?.ok, round.review?.verdict],
      [true, "approved", 1, "approved", true, "approved"], "package result");
    const candidate = round.commit?.commit;
    const tree = round.commit?.tree;
    requireValue(oid.test(base) && oid.test(candidate) && oid.test(tree) && candidate !== base, "package objects");
    equal(base, check ? checkedRef(observed(busy ? "busyBase" : "underBase"), "fixture base") : seed, "package base");
    if (stagedTree) equal(tree, stagedTree, "staged and resumed tree");
    const refs = isolated ? observed("candidateRefs") : [observed(busy ? "busyHead" : "packageHead")];
    requireValue(Array.isArray(refs) && refs.length === (isolated ? 2 : 1), "candidate refs");
    equal(checkedRef(refs[0], "candidate"), candidate, "candidate ref commit");
    equal(round.commit.parent, base, "candidate parent");
    equal(isolated ? round.commit.staging?.files : round.commit.files, [math], "candidate files");
    out.stdout = boundJson(text, (_, bind) => {
      const bound = (keys, expected, role) => bind(keys, expected, marker(role));
      const pathField = (keys, actual, expected, role) => {
        at(actual, expected, role);
        bound(keys, actual, role);
      };
      bound(["runId"], run, "run");
      pathField(["journal"], data.journal, journal, "journal");
      if (check) bound(["base"], base, "fixture commit");
      if (check) bound(["rounds", 0, "commit", "parent"], base, "fixture commit");
      bound(["rounds", 0, "commit", "commit"], candidate, "candidate commit");
      if (check) bound(["rounds", 0, "commit", "tree"], tree, "fixture tree");
      if (isolated) {
        pathField(["workspace"], data.workspace, workspace, "candidate workspace");
        equal(data.targetBranch, "refs/heads/main", "candidate target branch");
        equal([data.candidate?.tree, data.candidate?.round, data.application?.status], [tree, 1, "pending"], "isolated candidate");
        bound(["candidate", "commit"], candidate, "candidate commit");
        bound(["candidate", "ref"], "refs/zodchi/candidates/" + run + "/1", "candidate ref");
        bound(["application", "command"], "zodchi flow apply " + run, "apply command");
        equal([round.commit.staging.parent, round.commit.staging.tree], [base, tree], "staging parent and tree");
        bound(["rounds", 0, "commit", "staging", "commit"], checkedRef(refs[1], "staging"), "staging commit");
      }
      equal(data.write?.changed?.length, 1, "write paths");
      pathField(["write", "changed", 0], data.write.changed[0], join(workspace, math), "changed source");
      pathField(["rounds", 0, "review", "reviewFile"], round.review.reviewFile,
        join(journal, "reviews", "review-1.json"), "review file");
      const measured = round.checks.evidence;
      const checks = check ? [[check, "checks", "checks-1.log"]] : [
        ["node test/math.test.mjs", "checks", "checks-1.log"], ["node smoke.mjs", "args.verify", "args-verify-1.log"],
      ];
      for (const [keys, receipt] of [
        [["rounds", 0, "checks"], round.checks], [["rounds", 0, "verification"], round.verification],
        [["verification"], data.verification],
      ]) {
        pathField([...keys, "checkout"], receipt?.checkout, world.checkout, "check checkout");
        requireValue(receipt.tree === tree, "verification tree");
        if (check) bound([...keys, "tree"], tree, "fixture tree");
        equal(receipt.evidence?.length, checks.length, "check evidence length");
        checks.forEach(([cmd, source, log], i) => {
          const row = receipt.evidence[i];
          equal([row.command, row.source, row.exitCode], [cmd, source, 0], "check evidence");
          const fields = [...keys, "evidence", i];
          pathField([...fields, "log"], row.log, join(journal, "logs", "checks-1", log), "check log " + source);
          requireValue(Number.isSafeInteger(row.ms) && row.ms >= 0, "check duration");
          bound([...fields, "ms"], measured[i].ms, "duration " + source);
        });
      }
    });
    progress(out, resume ? ["review 1"] : ["write", "review 1"], run);
    return { data, run, journal, candidate, base, tree };
  }

  function progress(out, turns, run, cut) {
    const text = utf8([...out.stderr], "flow stderr");
    requireValue(runId.test(run), "progress runId");
    const lines = turns.map(turn => {
      const model = turn.startsWith("review") ? "fake-reviewer high" : "fake-writer medium";
      return [run + ": " + turn + " · codex/" + model + " · flow-" + run + "-" + turn.replace(" ", "-"),
        marker("run") + ": " + turn + " · codex/" + model + " · flow-" + marker("run") + "-" + turn.replace(" ", "-")];
    });
    if (cut) lines.push([cut, cut]);
    const endings = text.match(/\r?\n/g) ?? [];
    equal(endings.length, lines.length, "progress lines");
    equal(text, lines.map(([line], i) => line + endings[i]).join(""), "progress diagnostic");
    out.stderr = lines.map(([, line], i) => line + endings[i]).join("");
  }
  function cutOutput(out, point, turns = [], run = "20000101-000000-000000") {
    equal(out.stdout.length, 0, "cut stdout");
    progress(out, turns, run, "zodchi flow: cut after " + point + " (ZODCHI_FLOW_CUT)");
  }

  const batches = new Set();
  function cleanup(world, flags, catalog, { required = [], diagnostic, verify, liveRows } = {}) {
    const out = world.flow(["cleanup", ...flags], diagnostic ? 2 : 0);
    const text = utf8([...out.stdout], "cleanup stdout");
    out.stdout = boundJson(text, (report, bind) => {
      const apply = flags.includes("--apply");
      equal(report.apply, apply, "cleanup mode");
      const reportBatches = new Map();
      let delta = 0;
      let freedDelta = 0;
      let listed = 0;
      let freed = 0;
      for (const section of ["items", "kept"]) {
        const seen = new Set();
        requireValue(Array.isArray(report[section]), "cleanup " + section);
        report[section].forEach((row, i) => {
          const entry = catalog.find(entry => typeof row.path === "string" && folded(row.path) === folded(entry.file));
          requireValue(entry && !seen.has(entry.role), "unexpected cleanup " + section + " path " + row.path);
          seen.add(entry.role);
          const keys = [section, i];
          bind([...keys, "path"], row.path, marker(entry.role));
          if (Object.hasOwn(row, "movedTo")) {
            requireValue(entry.archive && apply && section === "items" && row.removed === true, "unexpected archive");
            entry.destination = row.movedTo;
            const batch = archive(entry, row.movedTo);
            if (!reportBatches.has(batch)) {
              requireValue(!batches.has(batch), entry.role + " archive batch reused across cleanup calls");
              batches.add(batch);
              reportBatches.set(batch, reportBatches.size);
            }
            // Keep each report's grouping when comparing generated batch IDs across lanes.
            bind([...keys, "movedTo"], row.movedTo, marker(entry.role + " archive batch " + reportBatches.get(batch)));
          }
          requireValue(Number.isSafeInteger(row.sizeBytes) && row.sizeBytes >= 0, "cleanup byte size");
          if (entry.size !== undefined) equal(row.sizeBytes, entry.size, entry.role + " size");
          if (entry.delta) bind([...keys, "sizeBytes"], row.sizeBytes, row.sizeBytes - entry.delta);
          if (liveRows && section === "kept" && row.reason === "run has a live worker or lock owner") {
            const [file, size, ...rest] = liveRows.shift() ?? [];
            requireValue(entry.live && !rest.length, "unexpected live size measurement");
            at(file, entry.file, "measured live directory");
            equal(size, row.sizeBytes, "measured live size");
            bind([...keys, "sizeBytes"], row.sizeBytes, marker(entry.role + " measured size"));
          }
          if (section === "items") {
            listed += row.sizeBytes;
            delta += entry.delta ?? 0;
            if (row.removed && !Object.hasOwn(row, "movedTo")) {
              freed += row.sizeBytes;
              freedDelta += entry.delta ?? 0;
            }
          }
        });
        for (const [where, role, kind, removed, reason] of required) {
          if (section !== where) continue;
          requireValue(seen.has(role), "missing cleanup " + role);
          const entry = catalog.find(row => row.role === role);
          const row = report[section].find(row => folded(row.path) === folded(entry.file));
          equal([row.kind, row.removed], [kind, removed], "cleanup " + role);
          if (reason) requireValue(row.reason.includes(reason), role + " reason");
          if (removed && entry.archive) requireValue(Object.hasOwn(row, "movedTo"), "missing archive " + role);
        }
      }
      equal(report.totalBytes, listed, "cleanup total bytes");
      equal(report.bytesFreed, apply ? freed : 0, "cleanup bytes freed");
      if (delta) bind(["totalBytes"], report.totalBytes, report.totalBytes - delta);
      if (freedDelta) bind(["bytesFreed"], report.bytesFreed, report.bytesFreed - freedDelta);
      requireValue(Array.isArray(report.errors), "cleanup errors");
      if (diagnostic) diagnostic(report.errors, bind);
      else equal(report.errors, [], "cleanup errors");
      if (liveRows) equal(liveRows.length, 0, "unmatched live sizes");
      verify?.(report);
    });
  }

  function archive(entry, destination) {
    requireValue(typeof destination === "string", entry.role + " archive destination");
    const [dot, date, batch, ...rest] = p.relative(entry.archive, destination).split(p.sep);
    requireValue(dot === ".removed" && /^\d{4}-\d\d-\d\d$/.test(date) && runId.test(batch)
      && batch.startsWith(date.replaceAll("-", "") + "-"), entry.role + " archive batch");
    at(destination, join(entry.archive, dot, date, batch, p.relative(entry.archive, entry.file)), entry.role + " archive");
    requireValue(rest.length > 0, entry.role + " archive suffix");
    return batch;
  }

  const entry = (role, file, fields) => ({ role, file, ...fields });
  const item = (role, kind, removed) => ["items", role, kind, removed];
  const kept = (role, kind, reason) => ["kept", role, kind, false, reason];

  if (scenario === buildCache) {
    const writer = join(f.home, "flow-cache", "fixture", "writer");
    const entries = [entry("writer", writer, { size: length("old artifact") })];
    cleanup(f, [], entries, { required: [item("writer", "build-cache", false)] });
    cleanup(f, ["--apply"], entries, { required: [item("writer", "build-cache", true)] });
    paths("buildAfter", [[join(writer, "target/debug/deps/old"), false], [join(writer, "target/debug/deps/fresh"), true]]);
    assertionsAt("preview counts only the old artifact", "sweep succeeds", "sweep keeps fresh artifacts");
  } else if (scenario === underLimit) {
    packageStep(f, { check: "node make-old.mjs" });
    const [ready, artifact, bytes, ...rest] = observed("artifact");
    at(ready, join(f.dir, "artifact-path.txt"), "artifact marker");
    at(artifact, join(f.checkout, "target/debug/deps/old"), "retained artifact");
    equal([bytes, rest], ["old artifact", []], "retained artifact contents");
    equal(observed("underSweeps"), [], "under-limit sweeps");
    assertionsAt("the check completes", "the under-limit cache retains its old artifact", "no automatic sweep is journaled");
  } else if (scenario === interrupted) {
    const flows = join(f.home, "flows");
    const old = join(flows, "old-unreferenced");
    const retiredFile = observed("retiredMove")?.[1]?.[0];
    requireValue(typeof retiredFile === "string", "retired journal path");
    const retiredName = p.basename(p.dirname(p.dirname(retiredFile)));
    requireValue(retiredName.startsWith(".cleanup-") && retiredName.endsWith("--old-unreferenced")
      && runId.test(retiredName.slice(9, -18)), "retirement directory name");
    const retired = join(flows, retiredName);
    paths("retiredMove", [[old, false], [join(retired, "journal", "run.json"), true]]);
    cutOutput(f.flow(["cleanup", "--journals", "--retention-days", "1", "--apply"], 75), "journal retired");
    assertionsAt("cleanup stops immediately after retiring the journal", "the cut leaves a retirement directory",
      "the journal was moved into the retirement directory");
    function reclaim(key, kind, file, fields) {
      const entries = [entry(key, file, fields)];
      paths("before:" + key, [[file, true]]);
      cleanup(f, [], entries, { required: [item(key, kind, false)] });
      cleanup(f, ["--apply"], entries, { required: [item(key, kind, true)] });
      paths("after:" + key, [[file, false]]);
      assertionsAt("the default cleanup previews the " + kind, "preview reports the size of the " + kind,
        "apply reports the bytes from the " + kind, "apply removes the " + kind);
    }
    function journalSize(value, hasRun) {
      return length(JSON.stringify({ runId: "old-unreferenced", workflow: "code-package" }))
        + length(JSON.stringify({ kind: "finished", verdict: "blocked", at: value }) + "\n")
        + length(JSON.stringify({ ...(hasRun && { runId: "old-unreferenced" }), approved: false, verdict: "blocked" }));
    }
    const retiredLock = observed("retiredLock");
    const normalizedLock = boundJson(retiredLock, (data, bind) => {
      requireValue(Number.isSafeInteger(data.pid) && data.pid > 0, "retired lock process ID");
      requireValue(typeof data.start === "string" && (windows ? /^\d+$/.test(data.start) : /^[A-Za-z0-9: ]+$/.test(data.start)),
        "retired lock process start");
      requireValue(timestamp(data.at), "retired lock timestamp");
      at(data.executable, exe, "retiring executable");
      bind(["pid"], data.pid, marker("retired lock pid"));
      bind(["start"], data.start, marker("retired lock start"));
      bind(["at"], data.at, marker("retired lock timestamp"));
      bind(["executable"], data.executable, marker("retiring binary"));
    });
    result.push(normalizedLock);
    reclaim("retired-journal", "retired-journal", retired, {
      size: journalSize("2000-01-01T00:00:00.000Z", true) + length(retiredLock),
      delta: length(retiredLock) - length(normalizedLock),
    });
    const run = observed("stageRun");
    requireValue(runId.test(run), "staged run");
    packageStep(f, { cut: "check export staging" });
    assertionsAt("the package stops after exporting the candidate and before publishing the checkout",
      "the cut leaves an unpublished export in the repository's check directory", "the candidate tree is still staged");
    const stageFile = observed("stagePaths")?.[0]?.[0];
    requireValue(typeof stageFile === "string", "staged source path");
    const stageBase = p.basename(p.dirname(p.dirname(stageFile)));
    requireValue(stageName.test(stageBase), "stage name");
    const stage = join(f.parent, stageBase);
    paths("stagePaths", [[join(stage, math), true], [f.checkout, false]]);
    const alternates = observed("stageAlternates");
    requireValue(typeof alternates === "string" && /\r?\n$/.test(alternates), "stage object store");
    at(alternates.trimEnd(), join(f.repo, ".git", "objects"), "stage object store");
    const [head, snapshot, bytes, ...rest] = observed("stageCommit");
    requireValue(/^ref: refs\/heads\/(?:main|master)\r?\n$/.test(head) && oid.test(snapshot) && !rest.length && byteArray(bytes), "stage snapshot");
    const object = inflateSync(Buffer.from(bytes), { maxOutputLength: 4096 });
    equal(sha("sha1", object), snapshot, "stage snapshot object hash");
    const commit = /^commit (\d+)\0tree ([a-f0-9]{40})\nauthor Zodchi <flow@localhost> \d{10} [+-]\d{4}\ncommitter Zodchi <flow@localhost> \d{10} [+-]\d{4}\n\nFlow verification snapshot\n$/.exec(object.toString());
    requireValue(commit && Number(commit[1]) === object.length - object.indexOf(0) - 1, "stage snapshot format");
    equal(observed("stageMath"), "export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n", "staged source bytes");
    reclaim("check-stage", "check-stage", stage, { delta: length(alternates.trimEnd()) + bytes.length });
    packageStep(f, { resume: run, stagedTree: commit[2] });
    assertionsAt("the interrupted package stages a new checkout and resumes to approval");
    const partial = join(flows, ".cleanup-partial");
    const evidence = "remaining journal evidence\n";
    const pending = join(f.home, "packages", "legacy-repo", "applications", "pending.json");
    const rows = observed("partialRecords");
    requireValue(Array.isArray(rows) && rows.length === 2, "partial records");
    for (const [i, file, bytes] of [[0, join(partial, "journal/events.jsonl"), evidence], [1, pending, '{"runId":"legacy-cut-run"}']]) {
      requireValue(Array.isArray(rows[i]) && rows[i].length === 2, "partial record");
      at(rows[i][0], file, "partial record");
      equal(rows[i][1], bytes, "partial record bytes");
    }
    cleanup(f, ["--claims", "--apply"], [entry("partial", partial), entry("partial pending", pending)], {
      required: [kept("partial", "retired-journal")], verify: report => equal(report.bytesFreed, 0, "protected retirement bytes"),
    });
    assertionsAt("cleanup preserves the unfinished retirement and its possible reference",
      "cleanup reports the unidentified retirement as kept", "the partial legacy journal survives", "the pending application receipt survives");
    reclaim("partial", "retired-journal", partial, { size: length(evidence) });
    result.push({ stageHead: head, stageAlternatesEol: /\r?\n$/.exec(alternates)[0], stageTree: commit[2] });
  } else {
    commandScenario();
  }

  equal(commands.length, index, "command count");
  equal(Object.keys(observations).sort(), [...name].sort(), "unexpected observations");
  equal(assertions?.length, assertionNames.length, "assertion count");
  assertions.forEach((assertion, i) => {
    const { name, passed, ...unknown } = assertion;
    equal([name, passed], [assertionNames[i], true], "assertion " + i + " " + assertionNames[i]);
    result.push({ unknown });
  });
  return { result, extra };

  function commandScenario() {
    const approved = packageStep(f, { isolated: true });
    const { run, journal, candidate, base, tree } = approved;
    assertionsAt("an isolated candidate is approved");
    cutOutput(f.flow(["apply", run], 75), "candidate files");
    assertionsAt("application is interrupted after recording its pending receipt", "the pending receipt points at this run",
      "the interrupted application owns the shared claim");

    const packages = join(f.home, "packages");
    const claim = entry("claim", join(f.legacy, f.claimSlug, "clamp.json"), { archive: f.legacy });
    const pending = entry("pending", join(f.legacy, f.claimSlug, "applications", "pending.json"), { archive: f.legacy });
    const stale = entry("stale", join(packages, "another-checkout", "stale.json"), { archive: packages });
    const corresponding = [claim, pending];
    const archives = observed("sharedArchives");
    requireValue(Array.isArray(archives) && archives.length === 2, "shared archives");
    function records(key) {
      const records = observed(key);
      requireValue(Array.isArray(records) && records.length === 2, key + " rows");
      return records.map((row, i) => {
        requireValue(Array.isArray(row) && row.length === 2 && typeof row[1] === "string", key + " row");
        at(row[0], corresponding[i].file, key);
        return row[1];
      });
    }

    function receipt(text, opened) {
      return boundJson(text, (data, bind) => {
        equal([data.label, data.status, data.base, data.files], ["clamp", opened ? "open" : "done", base, [math]], "claim fields");
        equal(data.run, run, "claim run");
        at(data.brief, join(f.dir, "brief.md"), "claim brief");
        requireValue(timestamp(data.openedAt), "claim openedAt");
        bind(["run"], run, marker("run"));
        bind(["brief"], data.brief, marker("brief"));
        bind(["openedAt"], data.openedAt, marker("openedAt"));
        if (!opened) {
          requireValue(timestamp(data.closedAt) && data.closedAt >= data.openedAt, "claim closedAt");
          bind(["closedAt"], data.closedAt, marker("closedAt"));
        }
      });
    }

    const cut = records("cutRecords");
    equal(JSON.parse(cut[1]), { runId: run }, "cut pending receipt");
    const pendingBytes = boundJson(cut[1], (_, bind) => bind(["runId"], run, marker("run")));
    equal(records("defaultRecords"), cut, "default-profile preserved bytes");
    const openClaim = receipt(cut[0], true);
    claim.size = length(cut[0]);
    claim.delta = claim.size - length(openClaim);
    pending.size = length(cut[1]);
    pending.delta = pending.size - length(pendingBytes);
    cleanup(f, ["--claims", "--apply"], corresponding, { required: [
      kept(claim.role, "claim", "journal home"), kept(pending.role, "pending-application", "journal home"),
    ] });
    assertionsAt("cleanup runs from the default profile while the custom home owns the run",
      "the default profile reports clamp.json without archiving it", "the default profile preserves clamp.json",
      "the default profile reports pending.json without archiving it", "the default profile preserves pending.json");

    const checks = join(f.home, "flow-checks");
    const cache = join(f.home, "flow-cache");
    const gone = "deleted-repository-fixture";
    const missingRepo = join(f.dir, "deleted-repository");
    const absentRecord = length(JSON.stringify({ path: missingRepo, lastUsed: "2000-01-01T00:00:00.000Z" }));
    const goneCheck = entry("deleted check", join(checks, gone), {
      size: absentRecord + length("check cache payloadabandoned stageread-only cache file"),
      delta: length(JSON.stringify(missingRepo)),
    });
    const goneCache = entry("deleted writer cache", join(cache, gone), { size: length("writer cache payload") });
    const staleText = observed("staleArchive")?.[1];
    const staleValue = { run: "missing-run", label: "stale", status: "open", files: [math] };
    equal(staleText, JSON.stringify(staleValue), "archived stale claim bytes");
    stale.size = length(staleText);
    const writers = entry("old writer", join(f.home, "flow-writers", run), { size: length("export default 1;\n") });
    const temp = entry("old temporary check", join(f.dir, "check-temp", "zodchi-flow-" + run + "-verify-0123abcd"),
      { size: length("interrupted check\n") });
    const unused = entry("unreferenced journal", join(f.home, "flows", "old-unreferenced"), { size:
      length('{"runId":"old-unreferenced","workflow":"code-package"}')
      + length('{"kind":"finished","verdict":"blocked","at":"2000-01-01T00:00:00.000Z"}\n')
      + length('{"approved":false,"verdict":"blocked"}') });
    const retained = [entry("referenced journal", journal), entry("candidate workspace", join(f.home, "flow-candidates", run)),
      entry("referenced journal tmp", join(journal, "tmp")), ...corresponding];
    const targets = [[goneCheck, "check-cache"], [goneCache, "check-cache"], [writers, "writer-workspace"],
      [temp, "check-temp"], [unused, "journal"], [stale, "claim"]];
    const catalog = [...retained, ...targets.map(([entry]) => entry)];
    const markerFile = join(checks, gone + ".stage-.p-deadbeef");
    const flags = ["--journals", "--retention-days", "1", "--claims"];
    function targetCleanup(apply) {
      cleanup(f, apply ? [...flags, "--apply"] : flags, catalog, {
        required: targets.map(([entry, kind]) => item(entry.role, kind, apply)),
        verify: report => requireValue(report.items.every(row => targets.some(([entry]) => folded(row.path) === folded(entry.file))),
          "unexpected cleanup target"),
      });
    }
    targetCleanup(false);
    paths("previewPaths", [goneCheck.file, goneCache.file, markerFile, writers.file, temp.file, unused.file, stale.file].map(file => [file, true]));
    assertionsAt("the default invocation is a dry run", "preview reports the deleted repository cache and its size",
      "preview reports the deleted repository cache and its size", "the existing repository cache is kept",
      "preview retains the marker and counts the stage only in its cache",
      "preview lists and keeps " + run, "preview lists and keeps " + p.basename(temp.file),
      "preview lists and keeps old-unreferenced", "preview lists and keeps stale.json",
      "the journal referenced by pending.json is ineligible even past retention");
    targetCleanup(true);
    cleanup(f, [], retained, { verify: report => equal(report.items.length, 0, "repeat cleanup targets") });
    assertionsAt("cleanup reports the bytes it reclaimed", "apply removes the deleted repository cache",
      "apply removes the deleted repository cache", "cache removal also removes the abandoned stage marker",
      "cleanup can scan again after removing the stage marker", "apply keeps the existing repository cache",
      "cleanup removes " + run, "cleanup removes " + p.basename(temp.file), "cleanup removes old-unreferenced", "cleanup removes stale.json",
      "the stale claim is archived under packages", "the archived claim retains its contents",
      "the journal and pending application survive cleanup");
    const staleArchive = observed("staleArchive");
    equal(staleArchive.length, 2, "stale archive fields");
    at(staleArchive[0], stale.destination, "stale archive observation");
    const existing = "existing-repository-fixture";
    paths("applyPaths", [[goneCheck.file, false], [goneCache.file, false], [markerFile, false],
      [join(checks, existing), true], [join(cache, existing), true], [writers.file, false], [temp.file, false],
      [unused.file, false], [stale.file, false], [journal, true], [pending.file, true]]);

    const applied = f.flow(["apply", run]);
    applied.stdout = boundJson(utf8([...applied.stdout], "application stdout"), (data, bind) => {
      equal([data.status, data.branch, data.tree], ["applied", "refs/heads/main", tree], "applied candidate");
      bind(["runId"], run, marker("run"));
      bind(["commit"], candidate, marker("candidate commit"));
    });
    equal(observed("appliedHead"), candidate, "applied HEAD");
    assertionsAt("the interrupted application reaches the approved commit");

    const saved = records("sharedRecords");
    const closed = receipt(saved[0], false);
    equal(JSON.parse(saved[0]).openedAt, JSON.parse(cut[0]).openedAt, "claim creation timestamp");
    equal(saved[1], cut[1], "resumed pending receipt");
    claim.size = length(saved[0]);
    claim.delta = claim.size - length(closed);
    const shared = removed => [item(claim.role, "claim", removed), item(pending.role, "pending-application", removed)];
    cleanup(f, ["--claims"], corresponding, { required: shared(false) });
    assertionsAt("the custom home can preview its stale shared records",
      "preview lists and keeps the shared clamp.json after its journal disappears",
      "preview lists and keeps the shared pending.json after its journal disappears");
    cleanup(f, ["--claims", "--apply"], corresponding, { required: shared(true) });
    assertionsAt("the owning custom home can archive the stale shared records");
    for (const [i, record] of corresponding.entries()) {
      const [file, contents, sourceExists, ...rest] = archives[i];
      at(file, record.destination, "shared archive");
      equal([contents, sourceExists, rest], [saved[i], false, []], "shared archive bytes");
      assertionsAt("cleanup archives the shared " + p.basename(record.file),
        "the shared record is archived in the default profile", "the archived record retains its contents");
    }
    result.push({ openClaim, closed, pendingBytes });

    equal(observed("inspectionGuard"), windows ? "windows" : "unix", "inspection platform guard");
    if (!windows) {
      const inspection = fixture("flow-cleanup-cache-inspection-errors");
      const denied = observed("inspectionDenied");
      requireValue(typeof denied === "boolean", "inspection permission guard");
      result.push({ inspectionDenied: denied });
      if (denied) {
        const inspectionChecks = join(inspection.home, "flow-checks");
        const blockedCheck = join(inspectionChecks, "blocked-writer");
        const target = join(inspectionChecks, "removable-cache");
        const blockedWriter = join(inspection.home, "flow-cache", "blocked-writer");
        const unrelated = join(inspectionChecks, "unrelated-unreadable");
        const missingSize = length(JSON.stringify(join(inspection.dir, "missing")));
        cleanup(inspection, ["--apply"], [entry("target", target, { delta: missingSize }),
          entry("blocked check", blockedCheck, { delta: missingSize }), entry("blocked writer", blockedWriter)], {
          required: [item("target", "check-cache", true)],
          diagnostic(errors, bind) {
            requireValue(errors.length > 0, "missing inspection diagnostics");
            errors.forEach((error, i) => {
              const candidates = [[join(blockedWriter, "unreadable"), "blocked writer"], [blockedWriter, "writer root"],
                [unrelated, "unrelated unreadable"]];
              const location = candidates.find(([file]) => error.includes(file + ":"));
              requireValue(location && /Permission denied \(os error 13\)$/.test(error), "inspection diagnostic path");
              const [file, role] = location;
              const at = error.indexOf(file);
              bind(["errors", i], error, error.slice(0, at) + marker(role) + error.slice(at + file.length));
            });
          },
        });
        paths("inspectionPaths", [[join(blockedCheck, "repository.json"), true], [target, false],
          [join(inspectionChecks, "removable-cache.stage-.p-deadbeef"), false]]);
        assertionsAt("inspection failures remain reported", "an unmeasurable writer cache retains its repository record",
          "an unrelated unreadable cache does not block removal of a staged cache");
      }
    }

    const busy = fixture("flow-cleanup-busy-cache");
    const busyHome = join(busy.home, "flow-cache", busy.slug);
    const busyWriter = join(busyHome, "writer");
    const busyArtifact = join(busyWriter, "target/debug/deps/old");
    const busyRun = JSON.parse(utf8(commands?.[index + 2]?.stdoutBytes, "busy result")).runId;
    requireValue(runId.test(busyRun), "busy runId");
    const busyJournal = join(busy.home, "flows", busyRun);
    const busyEntries = [entry("busy check", busy.parent), entry("busy cache", busyHome), entry("busy writer", busyWriter),
      entry("busy journal", busyJournal, { live: true }), entry("busy journal tmp", join(busyJournal, "tmp"), { live: true }),
      entry("busy writer workspace", join(busy.home, "flow-writers", busyRun), { live: true })];
    const [ready, readyText, recordFile, savedRecord, ...rest] = observed("busyRecord");
    at(ready, join(busy.dir, "check-ready"), "busy marker");
    equal([readyText, rest], ["ready", []], "busy marker bytes");
    at(recordFile, join(busy.parent, "repository.json"), "repository record");
    result.push(boundJson(savedRecord, (data, bind) => {
      at(data.path, busy.repo, "repository publication");
      requireValue(timestamp(data.lastUsed), "repository lastUsed");
      bind(["path"], data.path, marker("busy repo"));
      bind(["lastUsed"], data.lastUsed, marker("lastUsed"));
    }));
    function busyCleanup(key, options) {
      const rows = observed(key);
      requireValue(Array.isArray(rows), key + " sizes");
      cleanup(busy, ["--apply"], busyEntries, { liveRows: [...rows], ...options });
    }
    busyCleanup("busyKeptBefore", { verify: report => equal(report.items, [], "busy cache removal plan") });
    paths("busyCaches", [[busy.parent, true], [busyHome, true]]);
    busyCleanup("busyKeptAfter", {
      required: [item("busy writer", "build-cache", false)],
      verify: report => equal([report.items.length, report.items[0].sizeBytes, report.items[0].reason],
        [1, length("old build"), "inactive build artifacts"], "protected build cache"),
      diagnostic(errors, bind) {
        const suffix = ": the check slot is busy or has an unsettled child";
        equal(errors, [busyWriter + suffix], "protected build diagnostic");
        bind(["errors", 0], errors[0], marker("busy writer") + suffix);
      },
    });
    paths("busyBuild", [[busyArtifact, true]]);
    const completed = packageStep(busy, { check: "node wait-check.mjs", busy: true });
    equal(completed.run, busyRun, "busy completed runId");
    paths("busyAfter", [[busyArtifact, false]]);
    const sweeps = observed("busySweeps");
    requireValue(Array.isArray(sweeps) && sweeps.length === 2, "busy sweep events");
    const [checkoutPath, checkoutBytes, ...unexpected] = observed("busyCheckoutBytes");
    at(checkoutPath, busy.checkout, "measured checkout");
    requireValue(!unexpected.length && Number.isSafeInteger(checkoutBytes) && checkoutBytes > 0, "measured checkout bytes");
    for (const [i, [file, before, after]] of [[busy.checkout, checkoutBytes, checkoutBytes], [busyWriter, length("old build"), 0]].entries()) {
      const { path: swept, at: time, bytesBefore, bytesAfter, ...sweep } = sweeps[i];
      at(swept, file, "sweep path");
      requireValue(timestamp(time) && Number.isSafeInteger(sweep.seq) && sweep.seq > 0, "sweep event metadata");
      equal([sweep.kind, sweep.action, sweep.error, bytesBefore, bytesAfter],
        ["cleanup", "build-cache sweep", null, before, after], "busy sweep result");
      result.push(sweep);
    }
    equal(sweeps[1].seq, sweeps[0].seq + 1, "busy sweep sequence");
    assertionsAt("checkout publication preserves the repository record", "cleanup runs while the check slot is busy",
      "cleanup keeps both directories of a busy cache", "the busy slot protects build artifacts",
      "the over-limit cache is swept after the check", "the automatic sweep records its byte counts");
  }
}

export function compare(left, right, nodeExe, rustExe) {
  requireValue(left && right && left.scenario === right.scenario, "cleanup scenario ID");
  const a = lane(left, nodeExe);
  const b = lane(right, rustExe);
  const normalized = root => /^[a-z]:[\\/]/i.test(root) ? root.replaceAll("\\", "/").toLowerCase() : root;
  const roots = [left.root, right.root].map(normalized);
  requireValue(roots[0] !== roots[1] && !roots[0].startsWith(roots[1] + "/")
    && !roots[1].startsWith(roots[0] + "/"), "cleanup scratch roots must be independent");
  equal(a.extra, b.extra, "record fields");
  equal(a.result.length, b.result.length, "lane observation count");
  a.result.forEach((value, i) => equal(value, b.result[i], "lane evidence " + i));
}
