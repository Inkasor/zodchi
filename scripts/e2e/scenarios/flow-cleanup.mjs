import fs from "node:fs";
import path from "node:path";

export default function register({ scenario, flowWorld, gitOut, zodchi, samePath, FIXED, STUB }) {
  const math = "src/math.mjs";
  const write = (file, contents) => {
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, contents);
  };
  const readEvents = (journal) => fs.readFileSync(path.join(journal, "events.jsonl"), "utf8")
    .trim().split("\n").map(JSON.parse);
  const flow = (t, f, args, env = {}) => zodchi(t, f.w, ["flow", ...args], {
    cwd: f.r, env: { ...f.w.env, ...env },
  });
  const cleanupWorld = (t, name) => {
    const f = flowWorld(t, name);
    f.w.env.ZODCHI_CHECK_SLOT_DIR = path.join(f.w.dir, "slot");
    return f;
  };

  scenario("flow-cleanup-build-cache", "preview and sweep old build artifacts", async (t) => {
    const f = cleanupWorld(t, "flow-cleanup-build-cache");
    const root = path.join(f.w.zhome, "flow-cache", "fixture", "writer");
    write(path.join(f.w.zhome, "flow-checks", "fixture", "repository.json"), JSON.stringify({ path: f.r }));
    const oldFile = path.join(root, "target", "debug", "deps", "old");
    const fresh = path.join(root, "target", "debug", "deps", "fresh");
    write(oldFile, "old artifact");
    write(fresh, "fresh artifact");
    const old = new Date(Date.now() - 48 * 3600_000);
    fs.utimesSync(oldFile, old, old);
    const preview = await flow(t, f, ["cleanup"]);
    const item = preview.json?.items.find(entry => entry.kind === "build-cache" && samePath(entry.path, root));
    t.eq(item?.sizeBytes, Buffer.byteLength("old artifact"), "preview counts only the old artifact");
    const applied = await flow(t, f, ["cleanup", "--apply"]);
    t.eq(applied.code, 0, "sweep succeeds");
    t.ok(!fs.existsSync(oldFile) && fs.existsSync(fresh), "sweep keeps fresh artifacts");
  });

  scenario("flow-cleanup-under-limit", "leave old artifacts when the cache is under its limit", async (t) => {
    const f = cleanupWorld(t, "flow-cleanup-under-limit");
    const ready = path.join(f.w.dir, "artifact-path.txt");
    write(path.join(f.r, "make-old.mjs"), `
import fs from "node:fs";
import path from "node:path";
const file = path.join(process.cwd(), "target", "debug", "deps", "old");
fs.mkdirSync(path.dirname(file), { recursive: true });
fs.writeFileSync(file, "old artifact");
const old = new Date(Date.now() - 48 * 3600_000);
fs.utimesSync(file, old, old);
fs.writeFileSync(${JSON.stringify(ready)}, file);
`);
    gitOut(f.r, ["add", "--", "make-old.mjs"]);
    gitOut(f.r, ["commit", "-qm", "Add cache fixture"]);
    f.answer("write", f.patch([f.modify(math, STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const result = await f.flow(["--args", f.args({ checks: ["node make-old.mjs"], verify: [] })]);
    t.eq(result.code, 0, "the check completes");
    t.ok(fs.existsSync(fs.readFileSync(ready, "utf8")), "the under-limit cache retains its old artifact");
    t.ok(!readEvents(result.json.journal).some(event => event.action === "build-cache sweep"), "no automatic sweep is journaled");
  });

  scenario("flow-cleanup-command", "preview and reclaim disk space while preserving an interrupted application", async (t) => {
    const f = cleanupWorld(t, "flow-cleanup-command");
    gitOut(f.r, ["config", "core.autocrlf", "false"]);
    f.answer("write", f.patch([f.modify(math, STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const approved = await f.flow(["--args", f.args({ isolated: true })]);
    t.eq([approved.code, approved.json?.application?.status], [0, "pending"], "an isolated candidate is approved");
    const { runId, journal, candidate } = approved.json;
    const cut = await flow(t, f, ["apply", runId], { ZODCHI_FLOW_CUT: "candidate files" });
    t.eq(cut.code, 75, "application is interrupted after recording its pending receipt");
    const legacyPackages = path.join(f.w.home, ".zodchi", "packages");
    const [slug] = fs.readdirSync(legacyPackages);
    const shared = path.join(legacyPackages, slug);
    const pending = path.join(shared, "applications", "pending.json");
    const claim = path.join(shared, "clamp.json");
    const pendingContents = fs.readFileSync(pending, "utf8");
    const claimContents = fs.readFileSync(claim, "utf8");
    t.eq(JSON.parse(pendingContents).runId, runId, "the pending receipt points at this run");
    t.eq([JSON.parse(claimContents).run, JSON.parse(claimContents).status],
      [runId, "open"], "the interrupted application owns the shared claim");

    const old = new Date(Date.now() - 3 * 86_400_000).toISOString();
    const events = readEvents(journal).map(event => event.kind === "finished" ? { ...event, at: old } : event);
    write(path.join(journal, "events.jsonl"), events.map(event => JSON.stringify(event)).join("\n") + "\n");
    const unused = path.join(f.w.zhome, "flows", "old-unreferenced");
    write(path.join(unused, "run.json"), JSON.stringify({ runId: "old-unreferenced", workflow: "code-package" }));
    write(path.join(unused, "events.jsonl"), JSON.stringify({ kind: "finished", verdict: "blocked", at: old }) + "\n");
    write(path.join(unused, "result.json"), JSON.stringify({ approved: false, verdict: "blocked" }));

    const writers = path.join(f.w.zhome, "flow-writers", runId);
    write(path.join(writers, "old-writer", "node_modules", "fixture.js"), "export default 1;\n");
    const tempRoot = path.join(f.w.dir, "check-temp");
    const temp = path.join(tempRoot, `zodchi-flow-${runId}-verify-0123abcd`);
    write(path.join(temp, "left-over"), "interrupted check\n");
    const packages = path.join(f.w.zhome, "packages");
    const stale = path.join(packages, "another-checkout", "stale.json");
    const staleClaim = { run: "missing-run", label: "stale", status: "open", files: [math] };
    write(stale, JSON.stringify(staleClaim));

    const checkRoot = path.join(f.w.zhome, "flow-checks");
    const cacheRoot = path.join(f.w.zhome, "flow-cache");
    const gone = "deleted-repository-fixture";
    const goneCheck = path.join(checkRoot, gone);
    const goneCache = path.join(cacheRoot, gone);
    write(path.join(goneCheck, "repository.json"), JSON.stringify({ path: path.join(f.w.dir, "deleted-repository"), lastUsed: old }));
    write(path.join(goneCheck, "checkout", "payload"), "check cache payload");
    const stage = path.join(goneCheck, ".p-deadbeef");
    const marker = path.join(checkRoot, `${gone}.stage-.p-deadbeef`);
    write(path.join(stage, "payload"), "abandoned stage");
    write(marker, "");
    const readOnly = path.join(goneCheck, "checkout", "read-only");
    write(readOnly, "read-only cache file");
    if (process.platform === "win32") fs.chmodSync(readOnly, 0o444);
    write(path.join(goneCache, "payload"), "writer cache payload");
    const existing = "existing-repository-fixture";
    const existingCheck = path.join(checkRoot, existing);
    const existingCache = path.join(cacheRoot, existing);
    write(path.join(existingCheck, "repository.json"), JSON.stringify({ path: f.r, lastUsed: old }));
    write(path.join(existingCache, "payload"), "keep existing repository cache");

    const flags = ["cleanup", "--journals", "--retention-days", "1", "--claims"];
    const env = { TEMP: tempRoot, TMP: tempRoot, TMPDIR: tempRoot };
    const defaultCleanup = await flow(t, f, ["cleanup", "--claims", "--apply"], { ...env, ZODCHI_HOME: "" });
    t.eq(defaultCleanup.code, 0, "cleanup runs from the default profile while the custom home owns the run");
    for (const [file, contents] of [[claim, claimContents], [pending, pendingContents]]) {
      t.ok(defaultCleanup.json?.kept.some(item => samePath(item.path, file) && item.reason.includes("journal home")),
        `the default profile reports ${path.basename(file)} without archiving it`);
      t.eq(fs.readFileSync(file, "utf8"), contents, `the default profile preserves ${path.basename(file)}`);
    }

    const preview = await flow(t, f, flags, env);
    t.eq([preview.code, preview.json?.bytesFreed], [0, 0], "the default invocation is a dry run");
    const lookup = (report, file) => report.items.find(item => samePath(item.path, file));
    for (const file of [goneCheck, goneCache]) {
      const item = lookup(preview.json, file);
      t.ok(item?.kind === "check-cache" && item.sizeBytes > 0 && !item.removed && fs.existsSync(file),
        "preview reports the deleted repository cache and its size");
    }
    t.ok(!lookup(preview.json, existingCheck) && !lookup(preview.json, existingCache), "the existing repository cache is kept");
    t.ok(fs.existsSync(marker) && !lookup(preview.json, stage), "preview retains the marker and counts the stage only in its cache");
    for (const file of [writers, temp, unused, stale]) {
      t.ok(fs.existsSync(file) && lookup(preview.json, file)?.removed === false, `preview lists and keeps ${path.basename(file)}`);
    }
    t.ok(!lookup(preview.json, journal), "the journal referenced by pending.json is ineligible even past retention");
    const applied = await flow(t, f, [...flags, "--apply"], env);
    t.ok(applied.code === 0 && applied.json?.bytesFreed > 0, "cleanup reports the bytes it reclaimed");
    for (const file of [goneCheck, goneCache]) {
      t.ok(lookup(applied.json, file)?.removed && !fs.existsSync(file), "apply removes the deleted repository cache");
    }
    t.ok(!fs.existsSync(marker), "cache removal also removes the abandoned stage marker");
    const repeated = await flow(t, f, ["cleanup"], env);
    t.eq(repeated.code, 0, "cleanup can scan again after removing the stage marker");
    t.ok(fs.existsSync(existingCheck) && fs.existsSync(existingCache), "apply keeps the existing repository cache");
    for (const file of [writers, temp, unused, stale]) {
      t.ok(!fs.existsSync(file) && lookup(applied.json, file)?.removed === true, `cleanup removes ${path.basename(file)}`);
    }
    const destination = lookup(applied.json, stale).movedTo;
    t.eq(path.relative(packages, destination).split(path.sep)[0], ".removed", "the stale claim is archived under packages");
    t.eq(JSON.parse(fs.readFileSync(destination, "utf8")), staleClaim, "the archived claim retains its contents");
    t.ok(fs.existsSync(journal) && fs.existsSync(pending), "the journal and pending application survive cleanup");

    const resumed = await flow(t, f, ["apply", runId]);
    t.eq([resumed.code, resumed.json?.status, gitOut(f.r, ["rev-parse", "HEAD"])],
      [0, "applied", candidate.commit], "the interrupted application reaches the approved commit");

    fs.renameSync(journal, path.join(f.w.dir, "retired-journal"));
    const sharedRecords = [claim, pending].map(file => [file, fs.readFileSync(file, "utf8")]);
    const sharedPreview = await flow(t, f, ["cleanup", "--claims"], env);
    t.eq(sharedPreview.code, 0, "the custom home can preview its stale shared records");
    for (const [file, contents] of sharedRecords) {
      t.ok(lookup(sharedPreview.json, file)?.removed === false && fs.readFileSync(file, "utf8") === contents,
        `preview lists and keeps the shared ${path.basename(file)} after its journal disappears`);
    }

    const sharedCleanup = await flow(t, f, ["cleanup", "--claims", "--apply"], env);
    t.eq(sharedCleanup.code, 0, "the owning custom home can archive the stale shared records");
    for (const [file, contents] of sharedRecords) {
      const item = lookup(sharedCleanup.json, file);
      t.ok(item?.removed && !fs.existsSync(file), `cleanup archives the shared ${path.basename(file)}`);
      t.eq(path.relative(legacyPackages, item.movedTo).split(path.sep)[0], ".removed",
        "the shared record is archived in the default profile");
      t.eq(fs.readFileSync(item.movedTo, "utf8"), contents, "the archived record retains its contents");
    }

    // Exercise inspection failures only where this process is subject to Unix mode bits.
    if (process.platform !== "win32") {
      const errors = cleanupWorld(t, "flow-cleanup-cache-inspection-errors");
      const checks = path.join(errors.w.zhome, "flow-checks");
      const caches = path.join(errors.w.zhome, "flow-cache");
      const blockedCheck = path.join(checks, "blocked-writer");
      const blockedWriter = path.join(caches, "blocked-writer", "unreadable");
      const unrelated = path.join(checks, "unrelated-unreadable");
      const target = path.join(checks, "removable-cache");
      for (const dir of [blockedCheck, target]) {
        write(path.join(dir, "repository.json"), JSON.stringify({ path: path.join(errors.w.dir, "missing"), lastUsed: old }));
      }
      write(path.join(blockedWriter, "payload"), "unreadable writer cache");
      write(path.join(unrelated, "payload"), "unreadable unrelated cache");
      write(path.join(target, ".p-deadbeef", "payload"), "abandoned stage");
      const targetMarker = path.join(checks, "removable-cache.stage-.p-deadbeef");
      write(targetMarker, "");
      fs.chmodSync(blockedWriter, 0);
      fs.chmodSync(unrelated, 0);
      try {
        let denied = false;
        try { fs.readdirSync(blockedWriter); } catch (error) { denied = error.code === "EACCES"; }
        if (denied) {
          const result = await flow(t, errors, ["cleanup", "--apply"]);
          t.ok(result.json?.errors.length > 0, "inspection failures remain reported");
          t.ok(fs.existsSync(path.join(blockedCheck, "repository.json")), "an unmeasurable writer cache retains its repository record");
          t.ok(!fs.existsSync(target) && !fs.existsSync(targetMarker), "an unrelated unreadable cache does not block removal of a staged cache");
        }
      } finally {
        fs.chmodSync(blockedWriter, 0o755);
        fs.chmodSync(unrelated, 0o755);
      }
    }

    const busy = cleanupWorld(t, "flow-cleanup-busy-cache");
    const ready = path.join(busy.w.dir, "check-ready");
    const release = path.join(busy.w.dir, "check-release");
    write(path.join(busy.r, "wait-check.mjs"), `
import fs from "node:fs";
fs.writeFileSync(${JSON.stringify(ready)}, "ready");
const deadline = Date.now() + 45000;
while (!fs.existsSync(${JSON.stringify(release)})) {
  if (Date.now() >= deadline) throw new Error("check timed out");
  await new Promise(resolve => setTimeout(resolve, 25));
}
`);
    gitOut(busy.r, ["add", "--", "wait-check.mjs"]);
    gitOut(busy.r, ["commit", "-qm", "Add waiting check"]);
    busy.answer("write", busy.patch([busy.modify(math, STUB, FIXED)]));
    busy.answer("review 1", busy.review("approved"));
    write(path.join(busy.w.zhome, "flow.json"), JSON.stringify({ cacheLimitGb: 0 }));
    const running = busy.flow(["--args", busy.args({ checks: ["node wait-check.mjs"], verify: [] })]);
    let oldBuild;
    try {
      await t.until("the check holds its slot", () => fs.existsSync(ready));
      const busyRoot = path.join(busy.w.zhome, "flow-checks");
      const busySlug = fs.readdirSync(busyRoot)[0];
      const busyCheck = path.join(busyRoot, busySlug);
      const busyCache = path.join(busy.w.zhome, "flow-cache", busySlug);
      const record = path.join(busyCheck, "repository.json");
      const saved = fs.readFileSync(record, "utf8");
      t.ok(samePath(JSON.parse(saved).path, busy.r), "checkout publication preserves the repository record");
      write(record, JSON.stringify({ path: path.join(busy.w.dir, "missing-repository"), lastUsed: old }));
      write(path.join(busyCache, "payload"), "busy cache");
      const protectedResult = await flow(t, busy, ["cleanup", "--apply"]);
      t.eq(protectedResult.code, 0, "cleanup runs while the check slot is busy");
      t.ok(fs.existsSync(busyCheck) && fs.existsSync(busyCache), "cleanup keeps both directories of a busy cache");
      oldBuild = path.join(busyCache, "writer", "target", "debug", "deps", "old");
      write(oldBuild, "old build");
      const oldTime = new Date(Date.now() - 48 * 3600_000);
      fs.utimesSync(oldBuild, oldTime, oldTime);
      await flow(t, busy, ["cleanup", "--apply"]);
      t.ok(fs.existsSync(oldBuild), "the busy slot protects build artifacts");
      write(record, saved);
    } finally {
      write(release, "release");
      const completed = await running;
      t.ok(!fs.existsSync(oldBuild), "the over-limit cache is swept after the check");
      t.ok(readEvents(completed.json.journal).some(event => event.action === "build-cache sweep" && event.bytesBefore > event.bytesAfter),
        "the automatic sweep records its byte counts");
    }
  });

  scenario("flow-cleanup-interrupted", "reclaim a retired journal and an unpublished check export left by process exits", async (t) => {
    const f = cleanupWorld(t, "flow-cleanup-cut");
    const flows = path.join(f.w.zhome, "flows");
    const reclaim = async (kind, file) => {
      const find = report => report.items.find(item => item.kind === kind && samePath(item.path, file));
      const preview = await flow(t, f, ["cleanup"]);
      t.eq([preview.code, preview.json?.bytesFreed], [0, 0], `the default cleanup previews the ${kind}`);
      const item = find(preview.json);
      t.ok(item?.sizeBytes > 0 && !item.removed && fs.existsSync(file), `preview reports the size of the ${kind}`);
      const applied = await flow(t, f, ["cleanup", "--apply"]);
      t.eq([applied.code, applied.json?.bytesFreed], [0, item.sizeBytes], `apply reports the bytes from the ${kind}`);
      t.ok(find(applied.json)?.removed && !fs.existsSync(file), `apply removes the ${kind}`);
    };
    const oldId = "old-unreferenced";
    const old = path.join(flows, oldId);
    write(path.join(old, "run.json"), JSON.stringify({ runId: oldId, workflow: "code-package" }));
    write(path.join(old, "events.jsonl"), JSON.stringify({ kind: "finished", verdict: "blocked", at: "2000-01-01T00:00:00.000Z" }) + "\n");
    write(path.join(old, "result.json"), JSON.stringify({ runId: oldId, approved: false, verdict: "blocked" }));
    const retiredCut = await flow(t, f, ["cleanup", "--journals", "--retention-days", "1", "--apply"], { ZODCHI_FLOW_CUT: "journal retired" });
    t.eq(retiredCut.code, 75, "cleanup stops immediately after retiring the journal");
    const retiredName = fs.readdirSync(flows).find(name => name.startsWith(".cleanup-"));
    t.ok(retiredName, "the cut leaves a retirement directory");
    const retired = path.join(flows, retiredName);
    t.ok(!fs.existsSync(old) && fs.existsSync(path.join(retired, "journal", "run.json")), "the journal was moved into the retirement directory");
    await reclaim("retired-journal", retired);

    f.answer("write", f.patch([f.modify(math, STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const stagedCut = await f.flow(["--args", f.args()], { ZODCHI_FLOW_CUT: "check export staging" });
    t.eq(stagedCut.code, 75, "the package stops after exporting the candidate and before publishing the checkout");
    const [runId] = fs.readdirSync(flows).filter(name => fs.existsSync(path.join(flows, name, "run.json")));
    const root = path.join(f.w.zhome, "flow-checks");
    const [slug] = fs.readdirSync(root);
    const parent = path.join(root, slug);
    const stageName = fs.readdirSync(parent).find(name => name.startsWith(".p-"));
    t.ok(stageName, "the cut leaves an unpublished export in the repository's check directory");
    const stage = path.join(parent, stageName);
    t.ok(fs.existsSync(path.join(stage, math)) && !fs.existsSync(path.join(parent, "checkout")), "the candidate tree is still staged");
    await reclaim("check-stage", stage);
    const resumed = await f.flow(["--resume", runId]);
    t.eq([resumed.code, resumed.json?.approved], [0, true], "the interrupted package stages a new checkout and resumes to approval");

    const partial = path.join(flows, ".cleanup-partial");
    const evidence = path.join(partial, "journal", "events.jsonl");
    const pending = path.join(f.w.zhome, "packages", "legacy-repo", "applications", "pending.json");
    const pendingContents = JSON.stringify({ runId: "legacy-cut-run" });
    write(evidence, "remaining journal evidence\n");
    write(pending, pendingContents);
    const protectedCleanup = await flow(t, f, ["cleanup", "--claims", "--apply"]);
    t.eq([protectedCleanup.code, protectedCleanup.json?.bytesFreed], [0, 0], "cleanup preserves the unfinished retirement and its possible reference");
    t.ok(protectedCleanup.json.kept.some(item => item.kind === "retired-journal" && samePath(item.path, partial)),
      "cleanup reports the unidentified retirement as kept");
    t.eq(fs.readFileSync(evidence, "utf8"), "remaining journal evidence\n", "the partial legacy journal survives");
    t.eq(fs.readFileSync(pending, "utf8"), pendingContents, "the pending application receipt survives");
    fs.unlinkSync(pending);
    await reclaim("retired-journal", partial);
  });
}
