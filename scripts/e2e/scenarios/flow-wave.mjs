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

// zodchi flow wave run/resume/status/wait (W2) against the fake flow Codex. Packages of one wave run at the same time
// in one CODEX_HOME, so each brief carries a marker and the writer answers by marker (flowByPrompt in
// scripts/e2e/fake-codex-flow.mjs). Approved nodes are not integrated yet: their dependents stay pending.
function registerRuns({ scenario, flowWorld, gitOut, zodchi, STUB, FIXED }) {
  const math = "src/math.mjs";
  const other = "src/other.mjs";
  const OTHER = "export const other = 1;\n";

  function waveWorld(t, name) {
    const f = flowWorld(t, name);
    gitOut(f.r, ["config", "core.autocrlf", "false"]);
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
    const plan = (packages, extra = {}) => {
      const file = path.join(f.w.dir, "wave.json");
      fs.writeFileSync(file, JSON.stringify({ label: name, repo: f.r, packages, ...extra }));
      return file;
    };
    const write = (answers) => f.answer("write", { flowByPrompt: Object.fromEntries(
      Object.entries(answers).map(([id, answer]) => [`WAVE-NODE-${id}`, answer])) });
    const flows = path.join(f.w.zhome, "flows");
    const packages = () => (fs.existsSync(flows) ? fs.readdirSync(flows) : []).map((id) => {
      const run = path.join(flows, id, "run.json");
      return fs.existsSync(run) ? { id, ...JSON.parse(fs.readFileSync(run, "utf8")) } : null;
    }).filter((run) => run?.workflow === "code-package");
    const events = (id) => fs.readFileSync(path.join(flows, id, "events.jsonl"), "utf8")
      .split("\n").filter(Boolean).map((line) => JSON.parse(line));
    // A reconciler that still supervises a waiting or failed node keeps polling; stop it with the scenario.
    const stopReconciler = (id) => t.cleanups.push(() => {
      const worker = path.join(flows, id, "worker.json");
      if (!fs.existsSync(worker)) return;
      try { process.kill(JSON.parse(fs.readFileSync(worker, "utf8")).pid); } catch { /* already gone */ }
    });
    const status = async (id) => (await wave(["status", id, "--json"])).json;
    const nodeStates = (result) => Object.fromEntries((result?.nodes || []).map((n) => [n.id, n.state]));
    return { f, wave, node, plan, write, packages, events, stopReconciler, status, nodeStates };
  }

  scenario("flow-wave-parallel", "two independent nodes run at the same time and approve; their dependent waits for integration", async (t) => {
    const x = waveWorld(t, "flow-wave-parallel");
    const { f } = x;
    x.write({
      math: f.patch([f.modify(math, STUB, FIXED)]),
      other: f.patch([f.modify(other, OTHER, "export const other = 2;\n")], "other is 2"),
    });
    f.answer("review 1", f.review("approved"));
    const planFile = x.plan([
      { id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) },
      { id: "other", args: x.node("other", [other], ["node smoke.mjs"]) },
      { id: "after", args: x.node("after", ["smoke.mjs"], ["node smoke.mjs"]), after: ["math", "other"] },
    ], { maxParallel: 2 });
    const started = await x.wave(["run", planFile, "--detach"]);
    t.eq([started.code, started.json?.status], [0, "submitted"], "the wave starts detached");
    const id = started.json.runId;
    x.stopReconciler(id);
    const waited = await x.wave(["wait", id, "--timeout-min", "3"], { timeoutMs: 200000 });
    t.eq([waited.code, waited.json?.reconciler, waited.json?.escalations], [0, "finished", []], "the wave finishes without escalations");
    t.eq(x.nodeStates(waited.json), { math: "approved", other: "approved", after: "pending" }, "both roots approve and the dependent stays pending");
    t.ok(/dependents remain pending until integration/.test(waited.json?.integrationLimit || ""), "status says dependents wait for integration");

    const runs = x.packages();
    t.eq(runs.length, 2, "one package run per launched node");
    const byNode = Object.fromEntries(waited.json.nodes.filter((n) => n.runId).map((n) => [n.id, n.runId]));
    t.eq(Object.keys(byNode).sort(), ["math", "other"], "each launched node links its package run");
    t.eq(runs.map((run) => run.id).sort(), Object.values(byNode).sort(), "the linked runs are the package runs");
    for (const run of runs) t.eq(run.inputs?.args?.isolated, true, `package ${run.id} runs isolated`);
    // Both started before either finished: the reconciler launched them in one tick, within maxParallel.
    const span = (runId) => {
      const all = x.events(runId).map((e) => Date.parse(e.at)).filter(Number.isFinite);
      return [Math.min(...all), Math.max(...all)];
    };
    const [a, b] = [span(byNode.math), span(byNode.other)];
    t.ok(a[0] < b[1] && b[0] < a[1], `the two package runs overlap in time (${a} / ${b})`);
    t.eq(gitOut(f.r, ["rev-parse", "HEAD"]), f.base, "the wave leaves the target branch unchanged");

    const shape = await x.wave(["status", id, "--json"]);
    t.eq(shape.code, 0, "status of a finished wave");
    t.eq(Object.keys(shape.json).sort(), ["escalations", "frontier", "integrationLimit", "nodes", "reconciler", "runId"],
      "status has the documented top-level fields");
    t.eq([shape.json.runId, shape.json.reconciler, shape.json.frontier], [id, "finished", []], "status names the wave, its reconciler and the frontier");
    for (const n of shape.json.nodes) {
      t.eq(Object.keys(n).sort(), ["attempts", "cause", "id", "infrastructureUsed", "runId", "state"], `node ${n.id} has the documented fields`);
    }
    t.eq(shape.json.nodes.map((n) => [n.id, n.attempts, n.infrastructureUsed]), [["math", 1, 0], ["other", 1, 0], ["after", 0, 0]],
      "attempts and the infrastructure budget are counted per node");
    t.eq((await x.wave(["status", id])).json, shape.json, "status without --json prints the same JSON");
    const again = await x.wave(["resume", id]);
    t.eq([again.code, x.packages().length], [0, 2], "resuming a finished wave starts nothing");
  });

  scenario("flow-wave-escalation", "a package waiting for the owner is an escalation with its reply command while the other node finishes", async (t) => {
    const x = waveWorld(t, "flow-wave-escalation");
    const { f } = x;
    x.write({
      math: f.patch([f.modify(math, STUB, FIXED)]),
      // Touches a file outside its claim: the package waits for a scope decision.
      other: f.patch([f.modify(other, OTHER, "export const other = 2;\n"), f.modify("smoke.mjs", fs.readFileSync(path.join(f.r, "smoke.mjs"), "utf8"), "// smoke\n")], "other and smoke"),
    });
    f.answer("review 1", f.review("approved"));
    const planFile = x.plan([
      { id: "math", args: x.node("math", [math], ["node test/math.test.mjs"]) },
      { id: "other", args: x.node("other", [other], ["node smoke.mjs"]) },
    ]);
    const started = await x.wave(["run", planFile, "--detach"]);
    t.eq(started.code, 0, "the wave starts detached");
    const id = started.json.runId;
    x.stopReconciler(id);
    const waited = await x.wave(["wait", id, "--timeout-min", "3"], { timeoutMs: 200000 });
    t.eq(waited.code, 2, "wait returns 2 when the wave needs the lead");
    const escalations = waited.json?.escalations || [];
    t.eq(escalations.map((e) => e.node), ["other"], "one escalation, for the waiting node");
    const otherRun = waited.json.nodes.find((n) => n.id === "other")?.runId;
    t.ok(typeof otherRun === "string" && escalations[0].runId === otherRun, "the escalation names the waiting package run");
    t.eq(escalations[0].reply, `zodchi flow reply ${otherRun} --file <text>`, "the escalation carries the exact reply command");
    t.eq(x.nodeStates(waited.json).other, "waiting", "the node is waiting");
    const done = await t.until("the independent node approves", async () => {
      const result = await x.status(id);
      return result?.nodes?.find((n) => n.id === "math")?.state === "approved" && result;
    }, 120000);
    t.eq([done.reconciler, x.nodeStates(done).other, done.escalations.length], ["live", "waiting", 1],
      "the reconciler keeps supervising the waiting node, still one escalation");
    const pkg = await zodchi(t, f.w, ["flow", "status", otherRun], { cwd: f.r, env: f.w.env });
    t.eq(pkg.json?.status, "waiting", "the package itself waits for the owner");
    t.eq(x.packages().length, 2, "no extra package run for either node");
    const flow = (args) => zodchi(t, f.w, ["flow", ...args], { cwd: f.r, env: f.w.env });
    t.eq((await flow(["runs"])).code, 0, "flow runs reads a home with a live wave");
    const attention = await flow(["attention", "--json"]);
    const row = attention.json?.find((item) => item.runId === otherRun);
    t.eq([attention.code, row?.kind, row?.commands?.[0]], [2, "waiting", escalations[0].reply],
      "flow attention lists the waiting package with the same reply command");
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
    const started = await x.wave(["run", planFile, "--detach"]);
    t.eq(started.code, 0, "the wave starts detached");
    const id = started.json.runId;
    x.stopReconciler(id);
    const waited = await x.wave(["wait", id, "--timeout-min", "3"], { timeoutMs: 200000 });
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
    const waited = await x.wave(["wait", id, "--timeout-min", "3"], { timeoutMs: 200000 });
    t.eq([waited.code, x.nodeStates(waited.json).math, waited.json?.nodes?.[0]?.runId], [0, "approved", launched.id],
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
    const unknown = await g.wave(["wait", waveId, "--timeout-min", "2"], { timeoutMs: 150000 });
    t.eq([unknown.code, unknown.json?.escalations?.map((e) => [e.node, e.kind])], [2, [["math", "unknown"]]],
      "an intent without a run is an unknown outcome for the owner");
    t.ok(unknown.json.escalations[0].question?.includes(`(${waveId}, math, 1)`), "the escalation names the launch key");
    t.eq([g.packages().length, g.f.steps()], [0, []], "no package and no model call after the cut");
  });
}
