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
  const observePaths = (t, name, ...files) =>
    t.observeCleanup?.(name, files.map(file => [file, fs.existsSync(file)]));
  const fixturePath = (root, file) => {
    const relative = path.relative(fs.realpathSync(root), fs.realpathSync(file));
    if (!relative || relative === ".." || relative.startsWith(".." + path.sep) || path.isAbsolute(relative)) {
      throw new Error(`cleanup observation outside its fixture: ${file}`);
    }
    return file;
  };
  const fixtureRead = (root, file, encoding = "utf8") => fs.readFileSync(fixturePath(root, file), encoding);
  const stageCommit = (stage) => {
    const head = fixtureRead(stage, path.join(stage, ".git", "HEAD"));
    const ref = /^ref: (refs\/heads\/(?:main|master))\r?\n$/.exec(head)?.[1];
    if (!ref) throw new Error("unexpected check snapshot HEAD");
    const oid = fixtureRead(stage, path.join(stage, ".git", ref)).trim();
    if (!/^[0-9a-f]{40}$/.test(oid)) throw new Error("invalid check snapshot commit");
    const file = path.join(stage, ".git", "objects", oid.slice(0, 2), oid.slice(2));
    return [head, oid, [...fixtureRead(stage, file, null)]];
  };
  const directoryBytes = file => {
    const stat = fs.lstatSync(file);
    if (stat.isSymbolicLink()) return 0;
    return stat.isDirectory()
      ? fs.readdirSync(file).reduce((sum, name) => sum + directoryBytes(path.join(file, name)), 0)
      : stat.size;
  };
  const busySizes = (f, report) => {
    const flows = path.join(f.w.zhome, "flows");
    const [run] = fs.readdirSync(flows).filter(name => /^\d{8}-\d{6}-[0-9a-f]{6}$/.test(name));
    if (!run) throw new Error("missing busy run");
    const journal = path.join(flows, run);
    const expected = [journal, path.join(journal, "tmp"), path.join(f.w.zhome, "flow-writers", run)];
    return report.kept.filter(row => row.reason === "run has a live worker or lock owner").map(row => {
      const file = expected.find(file => samePath(file, row.path));
      if (!file || !fs.lstatSync(file).isDirectory()) throw new Error("unexpected busy keep path");
      return [file, directoryBytes(file)];
    });
  };
  const sweepEvents = (t, f, result) => {
    if (t.observeCleanup && (!/^[0-9]{8}-[0-9]{6}-[0-9a-f]{6}$/.test(result.runId) ||
      !samePath(result.journal, path.join(f.w.zhome, "flows", result.runId)))) {
      throw new Error("cleanup observation has the wrong journal");
    }
    const events = t.observeCleanup
      ? fixtureRead(f.w.zhome, path.join(result.journal, "events.jsonl")).trim().split("\n").map(JSON.parse)
      : readEvents(result.journal);
    return events.filter(event => event.action === "build-cache sweep");
  };
  const flow = (t, f, args, env = {}) => zodchi(t, f.w, ["flow", ...args], {
    cwd: f.r, env: { ...f.w.env, ...env },
  });
  const cleanupWorld = (t, name) => {
    const f = flowWorld(t, name);
    f.w.env.ZODCHI_CHECK_SLOT_DIR = path.join(f.w.dir, "slot");
    return f;
  };
  const packageArgs = (t, f, name, extra) => {
    const args = f.args(extra);
    t.observeCleanup?.(name, [args, fixtureRead(f.w.dir, args)]);
    return ["--args", args];
  };
  const mainRef = f => fixtureRead(f.r, path.join(f.r, ".git", "refs", "heads", "main"));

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
    observePaths(t, "buildAfter", oldFile, fresh);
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
    t.observeCleanup?.("underBase", mainRef(f));
    f.answer("write", f.patch([f.modify(math, STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    if (t.observeCleanup && fs.existsSync(ready)) throw new Error("artifact path already exists before the check");
    const result = await f.flow(packageArgs(t, f, "packageArgs", { checks: ["node make-old.mjs"], verify: [] }));
    t.eq(result.code, 0, "the check completes");
    t.observeCleanup?.("packageHead", mainRef(f));
    const artifact = t.observeCleanup ? fixtureRead(f.w.dir, ready) : fs.readFileSync(ready, "utf8");
    t.ok(fs.existsSync(artifact), "the under-limit cache retains its old artifact");
    if (t.observeCleanup && !samePath(artifact, path.join(result.json.rounds[0].checks.checkout, "target", "debug", "deps", "old"))) {
      throw new Error("artifact path was not produced by the expected check checkout");
    }
    t.observeCleanup?.("artifact", [ready, artifact, fixtureRead(f.w.zhome, artifact)]);
    const sweeps = sweepEvents(t, f, result.json);
    t.ok(!sweeps.length, "no automatic sweep is journaled");
    t.observeCleanup?.("underSweeps", sweeps);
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
      observePaths(t, `before:${path.basename(file) === ".cleanup-partial" ? "partial" : kind}`, file);
      const applied = await flow(t, f, ["cleanup", "--apply"]);
      t.eq([applied.code, applied.json?.bytesFreed], [0, item.sizeBytes], `apply reports the bytes from the ${kind}`);
      t.ok(find(applied.json)?.removed && !fs.existsSync(file), `apply removes the ${kind}`);
      observePaths(t, `after:${path.basename(file) === ".cleanup-partial" ? "partial" : kind}`, file);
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
    observePaths(t, "retiredMove", old, path.join(retired, "journal", "run.json"));
    t.observeCleanup?.("retiredLock", fixtureRead(retired, path.join(retired, "journal", "lock", "owner.json")));
    await reclaim("retired-journal", retired);

    f.answer("write", f.patch([f.modify(math, STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const stagedCut = await f.flow(packageArgs(t, f, "packageArgs"), { ZODCHI_FLOW_CUT: "check export staging" });
    t.eq(stagedCut.code, 75, "the package stops after exporting the candidate and before publishing the checkout");
    const [runId] = fs.readdirSync(flows).filter(name => fs.existsSync(path.join(flows, name, "run.json")));
    const root = path.join(f.w.zhome, "flow-checks");
    const [slug] = fs.readdirSync(root);
    const parent = path.join(root, slug);
    const stageName = fs.readdirSync(parent).find(name => name.startsWith(".p-"));
    t.ok(stageName, "the cut leaves an unpublished export in the repository's check directory");
    const stage = path.join(parent, stageName);
    t.ok(fs.existsSync(path.join(stage, math)) && !fs.existsSync(path.join(parent, "checkout")), "the candidate tree is still staged");
    observePaths(t, "stagePaths", path.join(stage, math), path.join(parent, "checkout"));
    t.observeCleanup?.("stageRun", runId);
    t.observeCleanup?.("stageAlternates", fixtureRead(stage, path.join(stage, ".git", "objects", "info", "alternates")));
    t.observeCleanup?.("stageCommit", stageCommit(stage));
    t.observeCleanup?.("stageMath", fixtureRead(stage, path.join(stage, math)));
    await reclaim("check-stage", stage);
    const resumed = await f.flow(["--resume", runId]);
    t.eq([resumed.code, resumed.json?.approved], [0, true], "the interrupted package stages a new checkout and resumes to approval");
    t.observeCleanup?.("packageHead", mainRef(f));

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
    const evidenceContents = fs.readFileSync(evidence, "utf8");
    const actualPending = fs.readFileSync(pending, "utf8");
    t.eq(evidenceContents, "remaining journal evidence\n", "the partial legacy journal survives");
    t.eq(actualPending, pendingContents, "the pending application receipt survives");
    t.observeCleanup?.("partialRecords", [[evidence, evidenceContents], [pending, actualPending]]);
    fs.unlinkSync(pending);
    await reclaim("retired-journal", partial);
  });
}
