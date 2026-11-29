import fs from "node:fs";
import path from "node:path";

export default function register(context) {
  const { scenario, flowWorld, zodchi } = context;
  registerRuns(context);

  scenario("flow-wave-empty", "an empty wave finishes and can be observed without changing it", async t => {
    const f = flowWorld(t, "flow-wave-empty");
    const planFile = path.join(f.w.dir, "wave-empty.json");
    fs.writeFileSync(planFile, JSON.stringify({ label: "empty", repo: f.r, packages: [] }));
    const wave = args => zodchi(t, f.w, ["flow", "wave", ...args], { cwd: f.r, env: f.w.env });
    const started = await wave(["run", planFile, "--detach"]);
    t.eq(started.code, 0, "empty wave starts");
    const id = started.json?.runId;
    t.ok(typeof id === "string" && id.length > 0, "the wave has a durable id");
    const waited = await wave(["wait", id, "--timeout-min", "0.5"]);
    t.eq(waited.code, 0, "waiting for a finished wave succeeds");
    const status = await wave(["status", id, "--json"]);
    t.eq(status.code, 0, "finished wave remains observable");
    t.eq(status.json?.frontier, [], "finished empty wave has no frontier");
  });

  scenario("flow-wave-validate", "validate wave layers, dependencies and parallel claims", async t => {
    const f = flowWorld(t, "flow-wave-validate");
    const planFile = path.join(f.w.dir, "wave.json");
    const args = (name, files) => {
      const file = path.join(f.w.dir, `${name}.json`);
      fs.writeFileSync(file, JSON.stringify({ label: name, brief: "brief", repo: f.r, files }));
      return file;
    };
    const a = args("a", ["src/a"]), b = args("b", ["src/b"]), c = args("c", ["src/c"]);
    const plan = { label: "wave", repo: f.r, packages: [
      { id: "a", args: a }, { id: "b", args: b, after: ["a"] }, { id: "c", args: c, after: ["b"] },
    ] };
    const run = async () => {
      fs.writeFileSync(planFile, JSON.stringify(plan));
      return zodchi(t, f.w, ["flow", "wave", "validate", planFile], { cwd: f.r, env: f.w.env });
    };
    let result = await run();
    t.eq(result.code, 0, "valid plan accepted");
    t.eq(result.json?.layers, [["a"], ["b"], ["c"]], "layers are reported");
    t.eq(result.json?.frontier, ["a"], "frontier is reported");
    plan.packages[0].after = ["c"];
    t.ok((await run()).code !== 0, "cycle refused");
    plan.packages[0].after = ["unknown"];
    t.ok((await run()).code !== 0, "unknown dependency refused");
    plan.packages[0].after = [];
    plan.packages[0].args = path.join(f.w.dir, "missing.json");
    t.ok((await run()).code !== 0, "missing args refused");
    plan.packages[0].args = a;
    fs.writeFileSync(b, JSON.stringify({ label: "b", brief: "brief", repo: f.r, files: ["src/a"] }));
    plan.packages[1].after = [];
    t.ok((await run()).code !== 0, "parallel overlap refused");
    plan.derived = ["src/a"];
    t.eq((await run()).code, 0, "derived overlap accepted");
    plan.derived = [];
    plan.packages[1].after = ["a"];
    t.eq((await run()).code, 0, "ordered overlap accepted");
  });
}

// zodchi flow wave run/resume/status/wait/land/retry/skip against the fake flow Codex. Packages of one wave run at the
// same time in one CODEX_HOME, so each brief carries a marker and the writer answers by marker (flowByPrompt in
// scripts/e2e/fake-codex-flow.mjs). W3: approved nodes integrate onto refs/zodchi/integration/<wave-id>, dependents
// start from that tip, a complete wave runs the project verification and a branch-review (step "review") of the tip,
// and wave land fast-forwards the target branch.
function registerRuns({ scenario, flowWorld, gitOut, zodchi, STUB, FIXED }) {
  const math = "src/math.mjs";
  const other = "src/other.mjs";
  const OTHER = "export const other = 1;\n";
  const SMOKE = 'import { clamp } from "./src/math.mjs";\nconsole.log("smoke", clamp(9, 1, 4));\nprocess.exit(process.argv.includes("--fail") ? 1 : 0);\n';

  function waveWorld(t, name, verify = { checks: ["node smoke.mjs"] }) {
    const f = flowWorld(t, name);
    gitOut(f.r, ["config", "core.autocrlf", "false"]);
    // The final verification of a wave runs the project plan (.zodchi/verify.json) on the integration tip.
    fs.mkdirSync(path.join(f.r, ".zodchi"), { recursive: true });
    fs.writeFileSync(path.join(f.r, ".zodchi", "verify.json"), JSON.stringify(verify));
    gitOut(f.r, ["add", "--", ".zodchi/verify.json"]);
    gitOut(f.r, ["commit", "-qm", "project verification plan"]);
    const base = gitOut(f.r, ["rev-parse", "HEAD"]);
    const wave = (args, opts = {}) => zodchi(t, f.w, ["flow", "wave", ...args], {
      cwd: f.r, ...opts, env: { ...f.w.env, ...(opts.env || {}) },
    });
    const node = (id, files, checks, extra = {}) => {
      const brief = path.join(f.w.dir, `brief-${id}.md`);
      fs.writeFileSync(brief, `# Brief: ${id}\n\nMarker WAVE-NODE-${id}. Change ${files.join(", ")} only.\n`);
      const args = path.join(f.w.dir, `args-${id}.json`);
      fs.writeFileSync(args, JSON.stringify({ label: `wave-${id}`, brief, repo: f.r, files, checks, verify: ["node smoke.mjs"], ...extra }));
      return args;
    };
    // The integration check is the smoke command unless a scenario names another.
    const plan = (packages, extra = {}) => {
      const file = path.join(f.w.dir, "wave.json");
      fs.writeFileSync(file, JSON.stringify({ label: name, repo: f.r, packages, check: ["node smoke.mjs"], ...extra }));
      return file;
    };
    const byMarker = (answers) => ({ flowByPrompt: Object.fromEntries(
      Object.entries(answers).map(([id, answer]) => [`WAVE-NODE-${id}`, answer])) });
    const write = (answers) => f.answer("write", byMarker(answers));
    const flows = path.join(f.w.zhome, "flows");
    const runs = (workflow) => (fs.existsSync(flows) ? fs.readdirSync(flows) : []).map((id) => {
      const run = path.join(flows, id, "run.json");
      return fs.existsSync(run) ? { id, ...JSON.parse(fs.readFileSync(run, "utf8")) } : null;
    }).filter((run) => run?.workflow === workflow);
    const packages = () => runs("code-package");
    const events = (id) => fs.readFileSync(path.join(flows, id, "events.jsonl"), "utf8")
      .split("\n").filter(Boolean).map((line) => JSON.parse(line));
    // A reconciler that still supervises a running node keeps polling; stop it with the scenario.
    const stopReconciler = (id) => t.cleanups.push(() => {
      const worker = path.join(flows, id, "worker.json");
      if (!fs.existsSync(worker)) return;
      try { process.kill(JSON.parse(fs.readFileSync(worker, "utf8")).pid); } catch { /* already gone */ }
    });
    const status = async (id) => (await wave(["status", id, "--json"])).json;
    const nodeStates = (result) => Object.fromEntries((result?.nodes || []).map((n) => [n.id, n.state]));
    const show = (rev, file) => gitOut(f.r, ["show", `${rev}:${file}`]) + "\n";
    const start = async (planFile) => {
      const started = await wave(["run", planFile, "--detach"]);
      t.eq([started.code, started.json?.status], [0, "submitted"], "the wave starts detached");
      stopReconciler(started.json.runId);
      return started.json.runId;
    };
    // A failed or unknown node names its package run; that run's own status says where and why it stopped (a wave
    // reports only its projection), so the trace keeps it for a failure seen only on another machine.
    const diagnose = async (result) => {
      for (const n of result?.nodes || []) {
        if (!["failed", "unknown"].includes(n.state) || !n.runId) continue;
        const own = await zodchi(t, f.w, ["flow", "status", n.runId], { cwd: f.r, env: f.w.env });
        // A worker that stopped before its first step says why only in its receipt (lastResult).
        const j = own.json || {}, last = j.lastResult || {};
        t.log(`node ${n.id} (${n.state}) package ${n.runId}: ${JSON.stringify({ status: j.status, step: j.step ?? null,
          stoppedAt: j.stoppedAt ?? last.stoppedAt ?? null, infra: j.infra ?? last.infra ?? null, what: j.what ?? last.what ?? null,
          verdict: j.verdict ?? last.verdict ?? null })}`);
      }
    };
    // A wait that timed out says nothing about why a node did not move; the trace keeps each unfinished node's own
    // status, the tail of its package journal, its worker receipt and whether its recorded worker process still runs.
    const tail = (file, lines) => fs.existsSync(file) ? fs.readFileSync(file, "utf8").split("\n").filter(Boolean).slice(-lines) : null;
    const read = (file) => fs.existsSync(file) ? fs.readFileSync(file, "utf8").trim() : null;
    const dumpUnfinished = async (id, result) => {
      const own = await zodchi(t, f.w, ["flow", "status", id], { cwd: f.r, env: f.w.env });
      t.log(`wave ${id} flow status (exit ${own.code}): ${JSON.stringify(own.json)}`);
      for (const n of result?.nodes || []) {
        if (["integrated", "skipped"].includes(n.state) || !n.runId) continue;
        const dir = path.join(flows, n.runId);
        const pkg = await zodchi(t, f.w, ["flow", "status", n.runId], { cwd: f.r, env: f.w.env });
        t.log(`node ${n.id} (${n.state}) package ${n.runId} status (exit ${pkg.code}): ${JSON.stringify(pkg.json)}`);
        t.log(`node ${n.id} events tail: ${JSON.stringify(tail(path.join(dir, "events.jsonl"), 8))}`);
        for (const name of ["worker.json", "lock/owner.json", "worker-result.json", "result.json"]) {
          t.log(`node ${n.id} ${name}: ${read(path.join(dir, name))}`);
        }
        const pid = (() => { try { return JSON.parse(read(path.join(dir, "worker.json")) || "{}").pid; } catch { return null; } })();
        if (pid && process.platform !== "win32") {
          const ps = (await import("node:child_process")).spawnSync("ps", ["-o", "pid=,ppid=,stat=,lstart=,command=", "-p", String(pid)], { encoding: "utf8" });
          t.log(`node ${n.id} worker process ${pid}: ${JSON.stringify((ps.stdout || "").trim() || `ps exit ${ps.status}`)}`);
        }
      }
    };
    const waitFor = async (id, minutes = 4) => {
      const waited = await wave(["wait", id, "--timeout-min", String(minutes)], { timeoutMs: minutes * 60000 + 30000 });
      await diagnose(waited.json);
      if (waited.code === 3) await dumpUnfinished(id, waited.json);
      return waited;
    };
    return { f, base, wave, node, plan, byMarker, write, runs, packages, events, stopReconciler, status, nodeStates, show, start, waitFor };
  }

  scenario("flow-wave-parallel", "two nodes run at the same time and integrate green, their dependent starts from the integration tip, the wave is verified, reviewed and landed", async (t) => {
    const x = waveWorld(t, "flow-wave-parallel");
    const { f } = x;
    const AFTER = `// after both\n${SMOKE}`;
    x.write({
      math: f.patch([f.modify(math, STUB, FIXED)]),
      other: f.patch([f.modify(other, OTHER, "export const other = 2;\n")], "other is 2"),
      after: f.patch([f.modify("smoke.mjs", SMOKE, AFTER)], "smoke notes the dependency"),
    });
    f.answer("review 1", f.review("approved"));
    f.answer("review", f.review("approved"));
    const planFile = x.plan([
      { id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) },
      { id: "other", args: x.node("other", [other], ["node smoke.mjs"]) },
      { id: "after", args: x.node("after", ["smoke.mjs"], ["node smoke.mjs"]), after: ["math", "other"] },
    ], { maxParallel: 2 });
    const id = await x.start(planFile);
    const waited = await x.waitFor(id);
    t.eq([waited.code, waited.json?.reconciler, waited.json?.escalations], [0, "finished", []], "the wave finishes without escalations");
    // W3 changed this expectation: the dependent no longer stays pending, it starts once both roots are integrated.
    t.eq(x.nodeStates(waited.json), { math: "integrated", other: "integrated", after: "integrated" }, "every node is integrated");

    const runs = x.packages();
    t.eq(runs.length, 3, "one package run per node");
    const byNode = Object.fromEntries(waited.json.nodes.map((n) => [n.id, n.runId]));
    t.eq(runs.map((run) => run.id).sort(), Object.values(byNode).sort(), "the linked runs are the package runs");
    for (const run of runs) t.eq(run.inputs?.args?.isolated, true, `package ${run.id} runs isolated`);
    const label = (node) => runs.find((run) => run.id === byNode[node]).inputs.args.label;
    for (const node of ["math", "other", "after"]) {
      t.ok(new RegExp(`^w${id.slice(-6)}-${node}-a1-[0-9a-f]{8}$`).test(label(node)) && label(node).length <= 40, `the label keeps the node readable (${label(node)})`);
    }
    // Both started before either finished: the reconciler launched them in one tick, within maxParallel.
    const span = (runId) => {
      const all = x.events(runId).map((e) => Date.parse(e.at)).filter(Number.isFinite);
      return [Math.min(...all), Math.max(...all)];
    };
    const [a, b] = [span(byNode.math), span(byNode.other)];
    t.ok(a[0] < b[1] && b[0] < a[1], `the two package runs overlap in time (${a} / ${b})`);

    const ref = `refs/zodchi/integration/${id}`;
    const tip = gitOut(f.r, ["rev-parse", ref]);
    const done = x.events(id).filter((e) => e.kind === "wave-integrate-done");
    t.eq(done.map((e) => [e.outcome, e.receipt?.ok, e.receipt?.tree === e.tree]), [["green", true, true], ["green", true, true], ["green", true, true]],
      "each node integrates with a green receipt on its exact tree");
    t.eq(done.at(-1).node, "after", "the dependent integrates last");
    t.eq([done.at(-1).commit, gitOut(f.r, ["rev-parse", `${tip}^{tree}`])], [tip, done.at(-1).tree], "the tip is the dependent's checked commit");
    const afterRun = runs.find((run) => run.id === byNode.after);
    t.eq(afterRun.base, gitOut(f.r, ["rev-parse", `${ref}^`]), "the dependent's package started from the integration tip of its dependencies");
    t.eq([x.show(afterRun.base, math), x.show(afterRun.base, other)], [FIXED, "export const other = 2;\n"], "that base contains both dependencies");
    t.eq(runs.filter((run) => run.id !== byNode.after).map((run) => run.base), [x.base, x.base], "the roots started from the frozen base");
    t.eq([x.show(tip, math), x.show(tip, other), x.show(tip, "smoke.mjs")], [FIXED, "export const other = 2;\n", AFTER], "the tip combines the three candidates");

    t.eq([waited.json.final?.verify?.verdict, waited.json.final?.review?.verdict], ["passed", "approved"], "the tip passed the full verification and the branch-review");
    const [review] = x.runs("branch-review");
    t.eq([review?.base, review?.head, review?.authors], [x.base, tip, ["codex/fake-writer"]], "the review compares the tip with the base and names the package writers");
    t.ok(review.pair?.reviewer?.model !== "fake-writer", "the final reviewer differs from the package writers");
    t.eq(x.runs("verify").map((run) => run.commit), [tip], "the full verification ran on the tip");
    t.eq(gitOut(f.r, ["rev-parse", "HEAD"]), x.base, "the wave leaves the target branch unchanged until it lands");

    const shape = await x.wave(["status", id, "--json"]);
    t.eq(shape.code, 0, "status of a finished wave");
    // W3 changed the status shape: integration, final and landed replace the W2 integration limit.
    t.eq(Object.keys(shape.json).sort(), ["escalations", "final", "frontier", "integration", "landed", "nodes", "reconciler", "runId"],
      "status has the documented top-level fields");
    t.eq([shape.json.runId, shape.json.reconciler, shape.json.frontier, shape.json.landed], [id, "finished", [], false], "status names the wave, its reconciler and the frontier");
    t.eq([shape.json.integration.reference, shape.json.integration.base, shape.json.integration.tip], [ref, x.base, tip], "status names the integration ref");
    for (const n of shape.json.nodes) {
      t.eq(Object.keys(n).sort(), ["attempts", "cause", "id", "infrastructureUsed", "runId", "state", "workUsed"], `node ${n.id} has the documented fields`);
    }
    t.eq(shape.json.nodes.map((n) => [n.id, n.attempts, n.infrastructureUsed, n.workUsed]), [["math", 1, 0, 0], ["other", 1, 0, 0], ["after", 1, 0, 0]],
      "attempts and both budgets are counted per node");
    t.eq((await x.wave(["status", id])).json, shape.json, "status without --json prints the same JSON");

    const attention = await zodchi(t, f.w, ["flow", "attention", "--json"], { cwd: f.r, env: f.w.env });
    const rows = (attention.json || []).filter((row) => Object.values(byNode).includes(row.runId));
    t.ok(rows.length > 0 && rows.every((row) => row.commands.length === 1 && row.commands[0] === `zodchi flow wave status ${id}`),
      "attention points a wave package to the wave, never to flow apply");

    const again = await x.wave(["resume", id]);
    t.eq([again.code, x.packages().length], [0, 3], "resuming a finished wave starts nothing");
    const landed = await x.wave(["land", id]);
    t.eq([landed.code, landed.json?.status, landed.json?.commit], [0, "landed", tip], "wave land fast-forwards the target");
    t.eq([gitOut(f.r, ["rev-parse", "HEAD"]), gitOut(f.r, ["status", "--porcelain"])], [tip, ""], "the branch is at the reviewed tip with a clean checkout");
    t.eq((await x.wave(["land", id])).code, 0, "landing again is a no-op");
    t.eq((await x.status(id)).landed, true, "status reports the landing");
  });

  scenario("flow-wave-final-retry", "a final review failure requires a fresh verify and approval before landing", async (t) => {
    const x = waveWorld(t, "flow-wave-final-retry");
    const { f } = x;
    x.write({ math: f.patch([f.modify(math, STUB, FIXED)]) });
    f.answer("review 1", f.review("approved"));
    f.answer("review", f.review("changes_requested", [f.finding("F1")]));
    const planFile = x.plan([{ id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) }]);
    const id = await x.start(planFile);
    const failed = await x.waitFor(id);
    t.eq([failed.code, failed.json.final?.review?.verdict], [2, "changes_requested"], "final review escalates");
    t.eq((await x.wave(["land", id])).code, 2, "unapproved wave cannot land");
    const tip = failed.json.integration.tip;
    f.answer("review", f.review("approved"));
    t.eq((await x.wave(["retry", id, "--final"])).code, 0, "retry recorded");
    t.eq((await x.wave(["resume", id], { timeoutMs: 240000 })).code, 0, "final stage succeeds");
    const status = await x.status(id);
    t.eq([status.integration.tip, status.final?.verify?.verdict, status.final?.review?.verdict], [tip, "passed", "approved"], "same tip is freshly verified and approved");
    t.eq(x.runs("verify").map((run) => run.commit), [tip, tip], "both final attempts verify the tip");
    t.eq(x.runs("branch-review").length, 2, "retry starts a distinct review");
    t.eq((await x.wave(["land", id])).code, 0, "approved retry can land");
  });

  scenario("flow-wave-final-amend", "a fix starts at the failed final tip and requires fresh checks", async (t) => {
    const x = waveWorld(t, "flow-wave-final-amend");
    const { f } = x;
    x.write({ math: f.patch([f.modify(math, STUB, FIXED)]), fix: f.patch([f.modify(other, OTHER, "export const other = 2;\n")]) });
    f.answer("review 1", f.review("approved"));
    f.answer("review", f.review("changes_requested", [f.finding("F1")]));
    const id = await x.start(x.plan([{ id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) }]));
    const failed = await x.waitFor(id);
    t.eq([failed.code, failed.json.final?.review?.verdict], [2, "changes_requested"], "final review escalates");
    const oldTip = failed.json.integration.tip;
    const fix = x.node("fix", [other], []);
    t.eq((await x.wave(["amend", id, "--args", fix])).code, 0, "fix is recorded");
    fs.writeFileSync(fix, "{}");
    f.answer("review", f.review("approved"));
    t.eq((await x.wave(["resume", id], { timeoutMs: 240000 })).code, 0, "fix and final stage succeed");
    const status = await x.status(id);
    t.ok(status.integration.tip !== oldTip, "fix advances the integration tip");
    t.eq([status.integration.generation, status.integration.base, status.integration.reference],
      [2, oldTip, `refs/zodchi/integration/${id}-g2`], "amend starts a numbered generation at the checked tip");
    t.eq(gitOut(f.r, ["rev-parse", `refs/zodchi/integration/${id}`]), oldTip, "the previous generation stays at its checked tip");
    t.eq([status.final?.verify?.verdict, status.final?.review?.verdict], ["passed", "approved"], "new tip is verified and approved");
    const fixRun = x.packages().find((run) => run.inputs?.args?.base === oldTip);
    t.ok(fixRun, "fix package uses the prior integration tip as its base");
    t.eq(x.show(status.integration.tip, other), "export const other = 2;\n", "approved fix was integrated");
    t.eq((await x.wave(["land", id])).code, 0, "reviewed fix can land");
  });

  scenario("flow-wave-integration-cut", "an interrupted integration resumes exactly once on its checked tree", async (t) => {
    for (const point of ["integration check", "integration ref"]) {
      const x = waveWorld(t, `flow-wave-cut-${point.replaceAll(" ", "-")}`);
      x.write({ math: x.f.patch([x.f.modify(math, STUB, FIXED)]) });
      x.f.answer("review 1", x.f.review("approved"));
      x.f.answer("review", x.f.review("approved"));
      const planFile = x.plan([{ id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) }]);
      const cut = await x.wave(["run", planFile], { env: { ZODCHI_FLOW_CUT: point }, timeoutMs: 240000 });
      t.eq(cut.code, 75, `cut at ${point}`);
      const id = cut.json?.runId || x.runs("wave").at(-1)?.id;
      t.ok(id, "the interrupted wave is recorded");
      const resumed = await x.wave(["resume", id], { timeoutMs: 240000 });
      t.eq(resumed.code, 0, `resume after ${point}`);
      const records = x.events(id).filter(e => e.kind === "wave-integrate-done" && e.outcome === "green");
      t.eq(records.length, 1, "one integration result");
      const tip = gitOut(x.f.r, ["rev-parse", `refs/zodchi/integration/${id}`]);
      t.eq([tip, gitOut(x.f.r, ["rev-parse", `${tip}^{tree}`])], [records[0].commit, records[0].receipt.tree], "the published commit is the checked tree");
      t.eq(gitOut(x.f.r, ["rev-parse", `${tip}^`]), x.base, "the candidate was integrated once");
    }
  });

  scenario("flow-wave-rework", "a red integration check starts a charged rework attempt that integrates on the second try", async (t) => {
    const x = waveWorld(t, "flow-wave-rework", { checks: ["node test/math.test.mjs"] });
    const { f } = x;
    const WRONG = "export const clamp = (x, lo, hi) => lo;\n";
    // The rework brief carries its own heading; the first matching marker answers.
    f.answer("write", { flowByPrompt: {
      "Rework after a red integration": f.patch([f.modify(math, STUB, FIXED)], "clamp fixed after the red integration"),
      "WAVE-NODE-math": f.patch([f.modify(math, STUB, WRONG)], "clamp returns lo"),
    } });
    f.answer("review 1", f.review("approved"));
    f.answer("review", f.review("approved"));
    // The package checks only the smoke command, so the wrong clamp is approved; the integration check catches it.
    const planFile = x.plan([{ id: "math", args: x.node("math", [math], ["node smoke.mjs"]) }], { check: ["node test/math.test.mjs"] });
    const id = await x.start(planFile);
    const waited = await x.waitFor(id);
    t.eq([waited.code, waited.json?.reconciler, x.nodeStates(waited.json)], [0, "finished", { math: "integrated" }], "the node integrates on its second attempt");
    t.eq(waited.json.nodes.map((n) => [n.attempts, n.workUsed]), [[2, 1]], "the rework is charged to the node's work budget");
    const done = x.events(id).filter((e) => e.kind === "wave-integrate-done");
    t.eq(done.map((e) => [e.attempt, e.outcome]), [[1, "red"], [2, "green"]], "the first integration is red, the rework green");
    t.ok(done[0].checks?.[0]?.command === "node test/math.test.mjs" && done[0].checks[0].exitCode !== 0, "the red record names the failing check");
    const runs = x.packages().sort((p, q) => p.inputs.args.label.localeCompare(q.inputs.args.label));
    t.eq(runs.map((run) => run.inputs.args.label.split("-")[2]), ["a1", "a2"], "the attempts have their own labels");
    const brief = fs.readFileSync(runs[1].inputs.brief, "utf8");
    t.ok(brief.includes("WAVE-NODE-math") && brief.includes("node test/math.test.mjs") && brief.includes("clamp is wrong"),
      "the rework brief carries the frozen brief and the failing check output");
    const ref = `refs/zodchi/integration/${id}`;
    t.eq([runs[1].base, gitOut(f.r, ["rev-parse", `${ref}^`])], [x.base, x.base], "the red integration left the ref unmoved: the rework started from the same tip");
    t.eq(x.show(ref, math), FIXED, "the integrated tip has the corrected clamp");
    t.eq((await x.wave(["land", id])).code, 0, "the reworked wave lands");
  });

  scenario("flow-wave-skip-retry", "a wave with a failed node stops as escalated; skip and retry move it on", async (t) => {
    const x = waveWorld(t, "flow-wave-skip-retry");
    const { f } = x;
    x.write({
      math: f.patch([f.modify(math, STUB, FIXED)]),
      other: f.patch([f.modify(other, OTHER, "export const other = 2;\n")], "other is 2"),
    });
    f.answer("review 1", x.byMarker({ math: f.review("changes_requested", [f.finding("F1")]), other: f.review("approved") }));
    f.answer("review", f.review("approved"));
    const planFile = x.plan([
      { id: "math", args: x.node("math", [math], ["node test/math.test.mjs"], { rounds: 1 }) },
      { id: "other", args: x.node("other", [other], ["node smoke.mjs"]) },
      { id: "leaf", args: x.node("leaf", ["smoke.mjs"], ["node smoke.mjs"]), after: ["math"] },
    ]);
    const id = await x.start(planFile);
    const stopped = await x.waitFor(id);
    t.eq(stopped.code, 2, "wait returns 2 for the escalated wave");
    const quiet = await t.until("the reconciler stops as escalated", async () => {
      const result = await x.status(id);
      return result?.reconciler === "escalated" && result;
    }, 60000);
    t.eq(x.nodeStates(quiet), { math: "failed", other: "integrated", leaf: "blocked-by" }, "the independent node integrated before the stop");
    t.eq(quiet.escalations.map((e) => [e.node, e.reply]), [["math", `zodchi flow wave retry ${id} math --reason <text> or zodchi flow wave skip ${id} math --reason <text>`]],
      "one escalation with the node-level owner commands");
    t.ok(x.events(id).some((e) => e.kind === "wave-escalated"), "the stop is journaled");

    const refusedRetry = await x.wave(["retry", id, "other", "--reason", "not failed"]);
    t.eq([refusedRetry.code, refusedRetry.json?.status], [2, "refused"], "an integrated node cannot be retried");
    t.eq((await x.wave(["skip", id, "other", "--reason", "integrated"])).code, 2, "an integrated node cannot be skipped");
    const skipped = await x.wave(["skip", id, "leaf", "--reason", "not needed in this wave"]);
    t.eq([skipped.code, x.nodeStates(skipped.json).leaf], [0, "skipped"], "the owner skips the blocked leaf");
    f.answer("review 1", x.byMarker({ math: f.review("approved") }));
    const retried = await x.wave(["retry", id, "math", "--reason", "the finding is addressed by the brief"]);
    t.eq([retried.code, x.nodeStates(retried.json).math, retried.json?.next], [0, "rework", `zodchi flow wave resume ${id} --detach`], "the owner retries the failed node");
    t.eq((await x.wave(["resume", id, "--detach"])).code, 0, "the wave resumes detached");
    const waited = await x.waitFor(id);
    t.eq([waited.code, waited.json?.reconciler], [0, "finished"], "the wave finishes after the owner's decisions");
    t.eq(x.nodeStates(waited.json), { math: "integrated", other: "integrated", leaf: "skipped" }, "the retried node integrates; the skipped one stays out");
    t.eq(waited.json.nodes.map((n) => [n.id, n.attempts, n.workUsed]), [["math", 2, 1], ["other", 1, 0], ["leaf", 0, 0]], "the retry is charged, never reset");
    t.eq(x.packages().length, 3, "two attempts of math and one of other; the skipped leaf never starts");
    t.ok(x.packages().find((run) => run.inputs.args.label.includes("-math-a2-")) && fs.readFileSync(x.packages().find((run) => run.inputs.args.label.includes("-math-a2-")).inputs.brief, "utf8")
      .includes("the finding is addressed by the brief"), "the retry's brief carries the owner's reason");
  });

  scenario("flow-wave-land-moved", "wave land refuses when the target moved; resume integrates onto the new target, then land fast-forwards", async (t) => {
    const x = waveWorld(t, "flow-wave-land-moved");
    const { f } = x;
    x.write({ other: f.patch([f.modify(other, OTHER, "export const other = 2;\n")], "other is 2") });
    f.answer("review 1", f.review("approved"));
    f.answer("review", f.review("approved"));
    const planFile = x.plan([{ id: "other", args: x.node("other", [other], ["node smoke.mjs"]) }]);
    const id = await x.start(planFile);
    const first = await x.waitFor(id);
    t.eq([first.code, first.json?.reconciler], [0, "finished"], "the wave finishes");
    const firstTip = gitOut(f.r, ["rev-parse", `refs/zodchi/integration/${id}`]);
    fs.writeFileSync(path.join(f.r, "notes.txt"), "moved\n");
    gitOut(f.r, ["add", "--", "notes.txt"]);
    gitOut(f.r, ["commit", "-qm", "move the target during the wave"]);
    const moved = gitOut(f.r, ["rev-parse", "HEAD"]);
    const refused = await x.wave(["land", id]);
    t.eq([refused.code, refused.json?.status], [2, "refused"], "land refuses a moved target");
    t.ok(/moved/.test(refused.json?.reason || "") && refused.json.reason.includes(`zodchi flow wave resume ${id}`), "the refusal names the resume");
    t.eq(gitOut(f.r, ["rev-parse", "HEAD"]), moved, "the refused landing leaves the branch alone");
    t.eq((await x.wave(["resume", id, "--detach"])).code, 0, "the wave resumes onto the new target");
    const second = await x.waitFor(id);
    t.eq([second.code, second.json?.reconciler, second.json?.integration?.generation, second.json?.integration?.base], [0, "finished", 2, moved],
      "a second integration generation is based on the moved target");
    const ref = `refs/zodchi/integration/${id}-g2`;
    const tip = gitOut(f.r, ["rev-parse", ref]);
    t.eq([second.json.integration.reference, gitOut(f.r, ["rev-parse", `${tip}^`])], [ref, moved], "the node was integrated again onto the moved target");
    t.eq(x.packages().length, 1, "re-integration starts no new package");
    t.eq(x.runs("branch-review").length, 2, "the new tip is reviewed again before landing");
    t.eq(gitOut(f.r, ["rev-parse", `refs/zodchi/integration/${id}`]), firstTip, "the first generation's ref is left as it was");
    const landed = await x.wave(["land", id]);
    t.eq([landed.code, gitOut(f.r, ["rev-parse", "HEAD"])], [0, tip], "the wave lands the reviewed tip by fast-forward");
    t.eq([x.show("HEAD", other), x.show("HEAD", "notes.txt")], ["export const other = 2;\n", "moved\n"], "the landed tip keeps the target's commit and the node's change");
  });

  scenario("flow-wave-escalation", "a package waiting for the owner is an escalation with its reply command while the other node finishes", async (t) => {
    const x = waveWorld(t, "flow-wave-escalation");
    const { f } = x;
    x.write({
      math: f.patch([f.modify(math, STUB, FIXED)]),
      // Touches a file outside its claim: the package waits for a scope decision.
      other: f.patch([f.modify(other, OTHER, "export const other = 2;\n"), f.modify("smoke.mjs", SMOKE, "// smoke\n")], "other and smoke"),
    });
    f.answer("review 1", f.review("approved"));
    const planFile = x.plan([
      { id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) },
      { id: "other", args: x.node("other", [other], ["node smoke.mjs"]) },
    ]);
    const id = await x.start(planFile);
    const waited = await x.waitFor(id, 3);
    t.eq(waited.code, 2, "wait returns 2 when the wave needs the lead");
    const escalations = waited.json?.escalations || [];
    t.eq(escalations.map((e) => e.node), ["other"], "one escalation, for the waiting node");
    const otherRun = waited.json.nodes.find((n) => n.id === "other")?.runId;
    t.ok(typeof otherRun === "string" && escalations[0].runId === otherRun, "the escalation names the waiting package run");
    // W3: a scope wait is answered with the allowed files.
    t.eq([escalations[0].kind, escalations[0].reply], ["scope", `zodchi flow reply ${otherRun} --allow-files <file.json>`], "the escalation carries the exact scope reply command");
    t.eq(x.nodeStates(waited.json).other, "waiting", "the node is waiting");
    // W3 changed this expectation: the independent node integrates, then the reconciler stops as escalated instead of
    // supervising the waiting node.
    const done = await t.until("the independent node integrates and the reconciler stops", async () => {
      const result = await x.status(id);
      return result?.nodes?.find((n) => n.id === "math")?.state === "integrated" && result?.reconciler === "escalated" && result;
    }, 120000);
    t.eq([x.nodeStates(done).other, done.escalations.length], ["waiting", 1], "still one escalation");
    const pkg = await zodchi(t, f.w, ["flow", "status", otherRun], { cwd: f.r, env: f.w.env });
    t.eq(pkg.json?.status, "waiting", "the package itself waits for the owner");
    t.eq(x.packages().length, 2, "no extra package run for either node");
    const flow = (args) => zodchi(t, f.w, ["flow", ...args], { cwd: f.r, env: f.w.env });
    t.eq((await flow(["runs"])).code, 0, "flow runs reads a home with a wave");
    const attention = await flow(["attention", "--json"]);
    const row = attention.json?.find((item) => item.runId === otherRun);
    t.eq([attention.code, row?.kind, row?.commands?.[0]], [2, "waiting", `zodchi flow reply ${otherRun} --file <text>`],
      "flow attention lists the waiting package with its reply command");
  });

  scenario("flow-wave-failure", "a failed node blocks its dependent with a single escalation", async (t) => {
    const x = waveWorld(t, "flow-wave-failure");
    const { f } = x;
    x.write({ math: f.patch([f.modify(math, STUB, FIXED)]) });
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 1", f.patch([f.modify(math, FIXED, `// clamp\n${FIXED}`)], "comment added"));
    f.answer("review 2", f.review("changes_requested", [f.finding("F1")]));
    const planFile = x.plan([
      { id: "math", args: x.node("math", [math], ["node test/math.test.mjs"], { rounds: 2 }) },
      { id: "dep", args: x.node("dep", [other], ["node smoke.mjs"]), after: ["math"] },
      { id: "leaf", args: x.node("leaf", ["smoke.mjs"], ["node smoke.mjs"]), after: ["dep"] },
    ]);
    const id = await x.start(planFile);
    const waited = await x.waitFor(id, 3);
    t.eq(waited.code, 2, "wait returns 2 for a failed node");
    t.eq(x.nodeStates(waited.json), { math: "failed", dep: "blocked-by", leaf: "blocked-by" }, "failure propagates to every dependent");
    t.eq(waited.json.nodes.filter((n) => n.state === "blocked-by").map((n) => n.cause), ["math", "math"], "dependents name the root cause");
    t.eq(waited.json.escalations.map((e) => [e.node, e.kind]), [["math", "failed"]], "one escalation for the root cause");
    t.ok(/changes_requested/.test(waited.json.escalations[0].cause || ""), "the escalation carries the package verdict");
    t.eq(x.packages().length, 1, "blocked nodes never start");
  });

  scenario("flow-wave-resume", "a reconciler cut after a launch intent or after a launch never starts a second package for the node", async (t) => {
    const x = waveWorld(t, "flow-wave-resume");
    const { f } = x;
    x.write({ math: f.patch([f.modify(math, STUB, FIXED)]) });
    f.answer("review 1", f.review("approved"));
    f.answer("review", f.review("approved"));
    const planFile = x.plan([{ id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) }]);

    // Cut after the package was launched, before its run was linked: resume finds it by its launch label.
    const cut = await x.wave(["run", planFile], { env: { ZODCHI_FLOW_CUT: "wave launch run" } });
    t.eq(cut.code, 75, "the reconciler is cut after the launch");
    const [launched] = x.packages();
    t.ok(launched, "the package was launched before the cut");
    const waves = fs.readdirSync(path.join(f.w.zhome, "flows")).filter((id) => id !== launched.id);
    t.eq(waves.length, 1, "one wave journal");
    const id = waves[0];
    x.stopReconciler(id);
    const intents = x.events(id).filter((e) => e.kind === "wave-launch-intent");
    t.eq(intents.map((e) => [e.node, e.attempt, e.label]), [["math", 1, launched.inputs.args.label]], "the intent's label is the package's label");
    t.eq(x.events(id).filter((e) => e.kind === "wave-launch-run").length, 0, "the run was not linked before the cut");
    const resumed = await x.wave(["resume", id, "--detach"]);
    t.eq(resumed.code, 0, "the wave resumes detached");
    const waited = await x.waitFor(id);
    // W3 changed this expectation: the approved node is integrated before the wave finishes.
    t.eq([waited.code, x.nodeStates(waited.json).math, waited.json?.nodes?.[0]?.runId], [0, "integrated", launched.id],
      "the resumed reconciler links the launched package and finishes");
    t.eq(x.packages().map((run) => run.id), [launched.id], "no second package run");
    t.eq(x.events(id).filter((e) => e.kind === "wave-launch-run").map((e) => e.runId), [launched.id], "the run is linked once");

    // Cut after the intent, before the launch: the outcome is unknown and goes to the owner, never relaunched.
    const g = waveWorld(t, "flow-wave-resume-intent");
    g.write({ math: g.f.patch([g.f.modify(math, STUB, FIXED)]) });
    g.f.answer("review 1", g.f.review("approved"));
    const intentPlan = g.plan([{ id: "math", args: g.node("math", [math], ["node test/math.test.mjs"]) }]);
    const early = await g.wave(["run", intentPlan], { env: { ZODCHI_FLOW_CUT: "wave launch intent" } });
    t.eq([early.code, g.packages().length], [75, 0], "the reconciler is cut after the intent, before any package");
    const [waveId] = fs.readdirSync(path.join(g.f.w.zhome, "flows"));
    g.stopReconciler(waveId);
    t.eq((await g.wave(["resume", waveId, "--detach"])).code, 0, "the wave resumes detached");
    const unknown = await g.waitFor(waveId, 2);
    t.eq([unknown.code, unknown.json?.escalations?.map((e) => [e.node, e.kind])], [2, [["math", "unknown"]]],
      "an intent without a run is an unknown outcome for the owner");
    t.ok(unknown.json.escalations[0].question?.includes(`(${waveId}, math, 1)`), "the escalation names the launch key");
    // W3: the owner is offered node-level commands, not closing the whole wave.
    t.eq(unknown.json.escalations[0].reply, `zodchi flow wave retry ${waveId} math --reason <text> or zodchi flow wave skip ${waveId} math --reason <text>`,
      "the escalation suggests retrying or skipping the node");
    t.eq([g.packages().length, g.f.steps()], [0, []], "no package and no model call after the cut");
  });
}
