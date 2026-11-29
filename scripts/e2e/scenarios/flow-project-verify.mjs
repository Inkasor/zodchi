import fs from "node:fs";
import path from "node:path";

export default function register({ scenario, flowWorld, gitOut, zodchi, STUB, FIXED }) {
  function configure(f, value) {
    const file = path.join(f.r, ".zodchi", "verify.json");
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, JSON.stringify(value));
    gitOut(f.r, ["add", "--", ".zodchi/verify.json"]);
    gitOut(f.r, ["commit", "-qm", "Declare project verification"]);
    return file;
  }

  const readJsonl = (file) => fs.readFileSync(file, "utf8").trim().split("\n").map(JSON.parse);
  const eventsFile = (result) => path.join(result.json.journal, "events.jsonl");
  const gapStates = (gaps) => gaps.map(({ id, state }) => [id, state]);
  const options = ["accept", "attach context or verification", "review again"];
  const cli = (t, f, args, env = {}) => zodchi(t, f.w, args, { cwd: f.r, env: { ...f.w.env, ...env } });

  function reply(t, f, id, text, env) {
    const file = path.join(f.w.dir, "gap-reply.txt");
    fs.writeFileSync(file, text);
    return cli(t, f, ["flow", "reply", id, "--file", file], env);
  }

  function gapWorld(t, name) {
    const f = flowWorld(t, name);
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    return f;
  }

  const gap = (what, why, writerCloseable = false) => ({ what, why, writerCloseable });
  const blocked = (f, gaps) => ({ ...f.review("blocked"), gaps });

  async function mixedGaps(t) {
    const f = gapWorld(t, "flow-project-verify-mixed-gaps");
    const writer = gap("Evidence for the lower bound", "Show a lower-bound check.", true);
    const owner = gap("Expected production limits", "Only the owner knows the production limits.");
    f.answer("review 1", blocked(f, [writer, owner]));
    f.answer("close 1", f.patch([f.modify("src/math.mjs", FIXED, "// Keep limits inclusive.\n" + FIXED)]));
    f.answer("review 2", blocked(f, [{ ...writer, what: "  EVIDENCE FOR  the lower bound  " }, owner]));
    f.answer("close 2", f.patch([], "The lower-bound assertion in test/math.test.mjs passed."));
    f.answer("review 3", blocked(f, [owner]));

    const wait = await f.flow(["--args", f.args({ rounds: 4, budget: { calls: 6 } })]);
    t.eq([wait.code, wait.json.status, f.claim().status], [2, "waiting", "open"], "unsettled evidence waits with the claim open");
    t.eq(wait.json.rounds.map(({ verdict }) => verdict), ["changes_requested", "changes_requested", "blocked"],
      "both writer rounds precede the owner question");
    t.eq(f.steps(), ["write", "review 1", "close 1", "review 2", "close 2", "review 3"],
      "the writer is asked again while another round remains");
    const events = readJsonl(eventsFile(wait));
    for (const round of [1, 2]) {
      const done = events.findIndex((event) => event.kind === "done" && event.step === `review ${round}`);
      // 1.0.8: each review first records its findings ledger, then its gaps.
      t.eq(events.slice(done + 1, done + 4).map((event) => [event.kind, event.step]),
        [["findings ledger", `review ${round}`], ["gaps", `review ${round}`], ["intent", `close ${round}`]], "the next action is a writer round");
      t.eq(gapStates(events[done + 2].gaps), [["g1-1", "finding"], ["g1-2", "open"]],
        "the unresolved 'what' keeps its ID despite capitalization and whitespace changes");
    }
    const turns = readJsonl(path.join(f.w.codex, "fake-turns.jsonl"));
    for (const { prompt } of turns.filter((turn) => turn.step.startsWith("close "))) {
      t.ok(prompt.includes("g1-1 important evidence gap") && !prompt.includes("g1-2 important evidence gap"),
        "only the evidence the writer can supply becomes a finding");
    }
    const review3 = events.find((event) => event.kind === "gaps" && event.step === "review 3");
    t.eq(gapStates(review3.gaps), [["g1-2", "open"], ["g1-1", "superseded"]], "omitting the writer gap supersedes it");
    const questions = events.filter((event) => event.kind === "waiting");
    t.eq(questions.map(({ step, gaps, options }) => [step, gaps.map(({ id }) => id), options]),
      [["review gaps 3", ["g1-2"], options]], "only the remaining owner gap reaches the owner, even with a writer round available");
    const id = wait.json.runId;
    const status = await cli(t, f, ["flow", "status", id]);
    t.eq([status.code, status.json.question], [0, wait.json.question], "status carries the owner question and reply options");

    const request = events.find((event) => event.kind === "intent" && event.step === "review 1").request;
    const schema = JSON.parse(fs.readFileSync(path.join(wait.json.journal, request), "utf8")).role.outputSchema;
    for (const shape of [schema, schema.properties.findings.items, schema.properties.gaps.items]) {
      t.eq([shape.additionalProperties, [...shape.required].sort()], [false, Object.keys(shape.properties).sort()],
        "every property is required on each strict object schema");
    }
    t.eq(schema.properties.gaps.items.properties.writerCloseable.type, "boolean", "the reviewer gets a boolean closeability field");

    t.eq((await reply(t, f, id, "g1-2: accept\n")).code, 0, "the owner can accept a gap");
    const done = await f.flow(["--resume", id]);
    t.eq([done.code, done.json.verdict, done.json.rounds[2].review.verdict, f.claim().status],
      [0, "approved", "blocked", "done"], "acceptance unblocks the candidate and keeps the reviewer's verdict");
    const applied = readJsonl(eventsFile(done)).find((event) => event.kind === "gaps" && event.step === "review gaps 3");
    t.eq(gapStates(applied.gaps), [["g1-2", "accepted"]], "the acceptance is journaled");
    t.eq([done.json.budget.writerCalls, done.json.budget.reviewerCalls, f.steps()],
      [3, 3, ["write", "review 1", "close 1", "review 2", "close 2", "review 3"]], "accepting a gap spends no model call");
  }

  async function attachedEvidence(t) {
    const f = gapWorld(t, "flow-project-verify-gap-context");
    // The owner allows credits: the review after a gap reply asks for them like every other step.
    fs.writeFileSync(path.join(f.w.zhome, "flow.json"), JSON.stringify({ credits: true }));
    const first = gap("Owner sign-off", "The reviewer has no sign-off.");
    const second = gap("Boundary fixture coverage", "The reviewer needs another check receipt.", true);
    f.answer("review 1", blocked(f, [first, second]));
    f.answer("review 2", blocked(f, [second, { ...first, what: "OWNER SIGN-OFF" }]));
    const wait = await f.flow(["--args", f.args({ rounds: 1, budget: { calls: 2 } })]);
    const id = wait.json.runId;
    t.eq([wait.code, gapStates(wait.json.openGaps), f.steps()],
      [2, [["g1-1", "open"], ["g1-2", "open"]], ["write", "review 1"]],
      "with no writer rounds left both gaps need a reply");
    const file = eventsFile(wait);
    // Treat a partial last line like a cut while appending a reply. An invalid reply must leave it alone.
    fs.appendFileSync(file, '{"kind":"rerun"');
    const before = fs.readFileSync(file);
    for (const [text, problem] of [
      ["g1-1: accept\ng1-2: review again\ng1-9: accept", "Unknown review gap g1-9"],
      ["g1-1: accept\ng1-2: accept\ng1-1: review again", "Repeated review gap g1-1"],
      ["g1-1: accept", "Missing decision for review gap g1-2"],
    ]) {
      const refused = await reply(t, f, id, text);
      t.ok(refused.code === 1 && refused.err.includes(problem), "the invalid reply is refused");
      t.ok(fs.readFileSync(file).equals(before), "a refused reply leaves the journal unchanged");
    }

    const material = "  Verification: the boundary fixture passed.\nReceipt 42 confirms inclusive limits.";
    const recorded = await reply(t, f, id,
      `g1-1: accept\nThe sign-off needs no further review.\ng1-2: attach context or verification\n${material}\n`);
    t.eq([recorded.code, recorded.json.status], [0, "ready"], "one reply addresses both gaps");
    const budget = await f.flow(["--resume", id]);
    t.eq([budget.code, budget.json.stoppedAt, budget.json.budget.reviewerCalls, f.steps()],
      [2, "budget at review 2", 1, ["write", "review 1"]], "a gap review waits at the normal budget limit");
    const applied = readJsonl(file).find((event) => event.kind === "gaps" && event.step === "review gaps 1");
    t.eq(gapStates(applied.gaps), [["g1-1", "accepted"], ["g1-2", "context attached"]],
      "the accept and attach choices are applied to their own gaps");
    t.eq((await cli(t, f, ["flow", "budget", id, "--add-calls", "1"])).code, 0, "one more call fits the extended budget");

    const again = await f.flow(["--resume", id]);
    t.eq([again.code, gapStates(again.json.openGaps), again.json.budget.reviewerCalls, f.steps()],
      [2, [["g1-2", "open"]], 2, ["write", "review 1", "review 2"]],
      "the same unresolved gap survives the review and the accepted one stays waived");
    const credited = readJsonl(file).filter((event) => event.kind === "intent" && event.step.startsWith("review "))
      .map((event) => [event.step, JSON.parse(fs.readFileSync(path.join(again.json.journal, event.request), "utf8")).credits]);
    t.eq(credited, [["review 1", true], ["review 2", true]], "the review after the gap reply asks for credits too");
    const { prompt } = readJsonl(path.join(f.w.codex, "fake-turns.jsonl")).find((turn) => turn.step === "review 2");
    const attachment = prompt.match(/<attachment path="owner-gap-reply\.json">\n([^\n]+)\n<\/attachment>/);
    t.ok(attachment, "the reviewer receives a dedicated attachment for the reply");
    t.eq(JSON.parse(attachment[1]).decisions.map((decision) => [decision.id, decision.option, decision.material ?? null]),
      [["g1-1", "accept", null], ["g1-2", "attach context or verification", material]], "multiline evidence belongs to the selected gap");
    t.eq((await reply(t, f, id, "g1-2: accept")).code, 0, "the remaining gap can be resolved independently");
    const done = await f.flow(["--resume", id]);
    t.eq([done.code, done.json.approved, done.json.budget.reviewerCalls, f.steps()],
      [0, true, 2, ["write", "review 1", "review 2"]], "both decisions are replayed without another call");
  }

  async function reviewAgainAfterCuts(t) {
    const f = gapWorld(t, "flow-project-verify-gap-resume");
    const old = { ...f.review("blocked"), summary: "The old reviewer could not confirm the fixture result." };
    f.answer("review 1", old);
    f.answer("review 2", { ...f.review("approved"), gaps: [] });
    const wait = await f.flow(["--args", f.args({ rounds: 1, budget: { calls: 3 } })]);
    const id = wait.json.runId;
    const file = eventsFile(wait);
    t.eq([wait.code, gapStates(wait.json.openGaps), wait.json.openGaps[0].what], [2, [["g1-0", "open"]], old.summary],
      "the decoder accepts the old answer and the owner sees its summary");
    t.ok(options.every((option) => wait.json.question.includes(`<gap id>: ${option}`)), "the owner question shows all three options");

    const replyCut = await reply(t, f, id, "g1-0: review again\n", { ZODCHI_FLOW_CUT: "review gap reply" });
    t.eq([replyCut.code, f.steps()], [75, ["write", "review 1"]], "the reply is durable before any new review");
    const answer = readJsonl(file).at(-1);
    t.eq([answer.kind, answer.step, answer.ownerAnswer[0].option], ["rerun", "review gaps 1", "review again"],
      "the journal has the owner's decision");

    const intentCut = await f.flow(["--resume", id], { ZODCHI_FLOW_CUT: "intent review 2" });
    t.eq([intentCut.code, f.steps()], [75, ["write", "review 1"]], "resume reserves a reviewer key before dispatch");
    const beforeDispatch = readJsonl(file);
    const intent = beforeDispatch.at(-1);
    t.eq([intent.kind, intent.step, intent.gapReplySeq], ["intent", "review 2", answer.seq], "the intent binds the reply to the new review");
    t.eq(gapStates(beforeDispatch.find((event) => event.kind === "gaps" && event.step === answer.step).gaps),
      [["g1-0", "review again"]], "the review-again decision is applied before the intent");
    const reserved = await cli(t, f, ["flow", "status", id]);
    t.eq([reserved.json.jobKey, reserved.json.budget.callLimit, reserved.json.budget.reviewerCalls],
      [intent.key, 3, 2], "the durable intent reserves one call before dispatch");

    const submitCut = await f.flow(["--resume", id], { ZODCHI_FLOW_CUT: "submit review 2" });
    t.eq(submitCut.code, 75, "resume dispatches the recorded key and cuts before the outcome is recorded");
    t.eq(readJsonl(file), beforeDispatch, "submission needs no second intent and leaves no recorded outcome yet");
    const job = await cli(t, f, ["wait", "--key", intent.key, "--wait-sec", "60"]);
    t.eq([job.code, job.json.job.key, f.steps()], [0, intent.key, ["write", "review 1", "review 2"]],
      "the executor finished one re-review under the reserved key");

    const done = await f.flow(["--resume", id]);
    t.eq([done.code, done.json.approved, done.json.budget.callLimit, done.json.budget.writerCalls,
      done.json.budget.reviewerCalls, done.json.budget.checkRuns, f.steps()],
      [0, true, 3, 1, 2, 1, ["write", "review 1", "review 2"]], "outcome recovery uses the same key and the same budget charge");
    const events = readJsonl(file);
    t.eq(events.filter((event) => event.kind === "intent" && event.step === "review 2").map((event) => event.key),
      [intent.key], "the reply has exactly one durable review intent");
    t.eq(events.find((event) => event.kind === "done" && event.step === "review 1").result, old,
      "the old-format blocked review remains in the journal");
  }

  async function reviewAgainAfterFailure(t) {
    const f = gapWorld(t, "flow-project-verify-gap-rerun");
    f.answer("review 1", blocked(f, [gap("Owner sign-off", "The reviewer has no sign-off.")]));
    f.answer("review 2", { flowError: { message: "Fixture re-review failed." } });
    const wait = await f.flow(["--args", f.args({ rounds: 1, budget: { calls: 4 } })]);
    const id = wait.json.runId;
    const file = eventsFile(wait);
    t.eq((await reply(t, f, id, "g1-1: review again")).code, 0, "the owner requests another review");
    const answer = readJsonl(file).at(-1);

    const failed = await f.flow(["--resume", id]);
    t.eq([failed.code, failed.json.stoppedAt, failed.json.budget.reviewerCalls, f.claim().status, f.steps()],
      [2, "gateway failed at review 2", 2, "open", ["write", "review 1", "review 2"]],
      "the failed re-review spends one call and leaves the claim open");
    t.ok(failed.json.next.includes('--rerun "review 2"'), "the stop tells the owner how to retry under a new key");
    const first = readJsonl(file).find((event) => event.kind === "intent" && event.step === "review 2");

    f.answer("review 2", { ...f.review("approved"), gaps: [] });
    const resumed = await f.flow(["--resume", id]);
    t.eq([resumed.code, resumed.json.stoppedAt, resumed.json.budget.reviewerCalls, f.steps()],
      [2, "gateway failed at review 2", 2, ["write", "review 1", "review 2"]],
      "a plain resume reads the failed outcome without spending another call");

    const done = await f.flow(["--resume", id, "--rerun", "review 2"]);
    t.eq([done.code, done.json.approved, done.json.budget.callLimit, done.json.budget.writerCalls,
      done.json.budget.reviewerCalls, f.claim().status, f.steps()],
      [0, true, 4, 1, 3, "done", ["write", "review 1", "review 2", "review 2"]],
      "an explicit rerun completes the review with exactly one additional charged call");
    const intents = readJsonl(file).filter((event) => event.kind === "intent" && event.step === "review 2");
    t.eq(intents.map(({ attempt, key, gapReplySeq }) => [attempt, key, gapReplySeq]),
      [[1, first.key, answer.seq], [2, `${first.key}-a2`, answer.seq]], "the new key is bound to the original reply");
  }

  async function blockedWithFindings(t) {
    const f = gapWorld(t, "flow-project-verify-blocked-findings");
    f.answer("review 1", { ...f.review("blocked", [f.finding("F1")]), gaps: [gap("Owner sign-off", "No sign-off is attached.")] });
    const result = await f.flow(["--args", f.args()]);
    t.eq([result.code, result.json.stoppedAt, f.claim().status, f.steps()],
      [2, "review verdict blocked", "stopped", ["write", "review 1"]], "blocked with findings still finishes directly");
    const events = readJsonl(eventsFile(result));
    const review = events.findIndex((event) => event.kind === "intent" && event.step === "review 1");
    // 1.0.8: the review records its findings ledger after it is done.
    t.eq(events.slice(review).filter((event) => event.kind !== "cleanup").map((event) => event.kind),
      ["intent", "submitted", "done", "findings ledger", "closing", "finished"],
      "blocked with findings keeps its existing journal sequence");
  }

  const lint = "node --check src/math.mjs";
  const target = "node test/math.test.mjs";
  const fail = "node smoke.mjs --fail";
  const policyPath = ".zodchi/verify.json";
  const fallback = "node --check misc/added.mjs";
  const area = (paths, cargo, e2e, commands) => ({ paths, cargo, e2e, commands });
  function tiered() {
    return {
      setup: [fail], checks: [fail], verify: [fail], full: { run: "local", commands: [fail] },
      tools: ["node"], writerEnv: { FLOW_LEVELS_WRITER: "preserved" }, writerBlockedTools: ["cargo"],
      levels: {
        version: 1, package: [lint],
        integration: {
          areas: [area(["src/math.mjs"], ["math"], ["math-test"], [target])],
          fallback: { cargo: [], e2e: ["smoke-fallback"], commands: [fallback] },
        },
        release: { run: "local", commands: [fail] },
      },
    };
  }

  async function tieredSolo(t) {
    const f = flowWorld(t, "flow-project-verify-tiered-solo");
    const config = tiered();
    const renamed = "node --check lib/renamed.mjs";
    const deleted = `node -e 'if (require("node:fs").existsSync("extra/remove.mjs")) process.exit(1)'`;
    config.levels.integration.areas.push(
      area(["src/old.mjs"], ["old"], [], ["node smoke.mjs"]),
      area(["lib/"], ["new"], ["rename-test"], [renamed]),
      area(["extra/"], [], ["delete-test"], [deleted]),
    );
    const content = "export const fixture = 1;\n";
    fs.mkdirSync(path.join(f.r, "extra"));
    for (const file of ["src/old.mjs", "extra/remove.mjs"]) fs.writeFileSync(path.join(f.r, file), content);
    gitOut(f.r, ["add", "--", "src/old.mjs", "extra/remove.mjs"]);
    gitOut(f.r, ["commit", "-qm", "Add coverage paths for the fixture"]);
    const file = configure(f, config);
    const base = gitOut(f.r, ["rev-parse", "HEAD"]);
    const blob = gitOut(f.r, ["rev-parse", `HEAD:${policyPath}`]);

    for (const key of ["checks", "verify", "setup"]) {
      const override = await f.flow(["--args", f.args({ mode: "agent", checks: [], verify: [], [key]: [fail] })]);
      t.ok(override.code === 2 && override.json?.refused?.includes(`args.${key}`), `tiered code-package refuses raw ${key} commands`);
    }
    const standaloneArgs = path.join(f.w.dir, "standalone.json");
    fs.writeFileSync(standaloneArgs, JSON.stringify({ setup: ["node --check smoke.mjs"], checks: [lint] }));
    const standalone = await cli(t, f, ["flow", "verify", base, "--only", "checks", "--args", standaloneArgs]);
    t.eq([standalone.code, standalone.json?.commands?.map(e => [e.command, e.exitCode])],
      [0, [["node --check smoke.mjs", 0], [lint, 0]]], "standalone verify still honors explicit overrides");

    const baseBlob = f.modify("src/old.mjs", content, content).baseBlob;
    f.answer("write", f.patch([
      f.modify("src/math.mjs", STUB, FIXED),
      { op: "rename", from: "src/old.mjs", path: "lib/renamed.mjs", baseBlob, content: null },
      { op: "delete", from: null, path: "extra/remove.mjs", baseBlob, content: null },
      { op: "create", from: null, path: "misc/added.mjs", baseBlob: null, content },
    ]));
    f.answer("review 1", f.review("approved"));
    fs.writeFileSync(file, JSON.stringify({ levels: null }));
    const cut = await f.flow(["--args", f.args({
      files: ["src/math.mjs", "src/old.mjs", "lib/renamed.mjs", "extra/remove.mjs", "misc/added.mjs"], checks: [], verify: [],
    })], { ZODCHI_FLOW_CUT: "integration plan checks 1" });
    t.eq(cut.code, 75, "an uncommitted policy is ignored, and the selection is durable before checks");
    const flows = path.join(f.w.zhome, "flows");
    const id = fs.readdirSync(flows).find(name => readJsonl(path.join(flows, name, "events.jsonl"))
      .some(event => event.kind === "integration plan"));
    const journal = path.join(flows, id);
    const events = path.join(journal, "events.jsonl");
    const runFile = path.join(journal, "run.json");
    const originalRun = fs.readFileSync(runFile, "utf8");
    const first = readJsonl(events).find(event => event.kind === "integration plan");
    const { plan } = first;
    const commands = [target, "node smoke.mjs", renamed, deleted, fallback];
    t.eq([plan.before, plan.after, [plan.policy.trust, plan.policy.seed, plan.policy.blob], plan.changedPaths, plan.uncoveredPaths, plan.fallback], [
      base, plan.tree, [base, base, blob],
      ["extra/remove.mjs", "lib/renamed.mjs", "misc/added.mjs", "src/math.mjs", "src/old.mjs"], ["misc/added.mjs"], true,
    ], "both rename endpoints, the deletion and the fallback are recorded against the exact Git tree");
    t.eq([plan.cargo, plan.e2e, plan.commands], [["math", "old", "new"], ["math-test", "rename-test", "delete-test", "smoke-fallback"], commands],
      "the plan includes all selected areas and the bounded fallback");

    for (const field of ["verificationPolicy", "verificationPlan"]) {
      const run = JSON.parse(originalRun);
      if (field === "verificationPolicy") run[field].blob = "missing";
      else delete run[field];
      fs.writeFileSync(runFile, JSON.stringify(run));
      const denied = await f.flow(["--resume", id]);
      t.ok(denied.code !== 0 && /pinned tiered-v1 verification policy or package plan/.test(denied.err),
        `resume stops with a missing or malformed ${field}`);
    }
    const noPolicy = { ...JSON.parse(originalRun), base: f.base, seed: f.base };
    fs.writeFileSync(runFile, JSON.stringify(noPolicy));
    const missing = await f.flow(["--resume", id]);
    t.ok(missing.code !== 0 && /pinned tiered-v1 policy is missing/.test(missing.err), "an admitted run requires the policy in its pinned Git object");
    fs.writeFileSync(runFile, originalRun);
    const receiptCut = await f.flow(["--resume", id], { ZODCHI_FLOW_CUT: "checks 1 project.levels.package #1" });
    t.eq(receiptCut.code, 75, "the first package check finishes before the second cut");
    const continued = await f.flow(["--resume", id], { ZODCHI_FLOW_CUT: "checks 1 project.levels.integration.verify #1" });
    t.eq(continued.code, 75, "the next resume reaches the first integration receipt");
    t.eq(readJsonl(events).filter(e => e.kind === "check ended" && e.step === "checks 1").map(e => e.result.command),
      [lint, target], "the resume reuses the package check receipt");
    const missingSelection = readJsonl(events).map(event => event.kind === "integration plan" ? { ...event, kind: "fixture removed plan" } : event);
    fs.writeFileSync(events, missingSelection.map(JSON.stringify).join("\n") + "\n");
    const noSelection = await f.flow(["--resume", id]);
    t.ok(noSelection.code === 2 && noSelection.json?.infra?.includes("saved integration plan for checks 1 is missing"),
      "check recovery stops when its saved selection is missing");
    const restored = readJsonl(events).map(event => event.kind === "fixture removed plan" ? first : event);
    fs.writeFileSync(events, restored.map(JSON.stringify).join("\n") + "\n");
    const result = await f.flow(["--resume", id, "--rerun", "checks 1"]);
    t.eq([result.code, result.json?.approved, result.json?.verifiedBy, result.json?.fullVerification],
      [0, true, "project.levels.integration.verify", undefined], "managed solo runs targeted checks and follows normal publication");
    t.eq(result.json.verification.evidence.map(e => [e.command, e.exitCode]), [lint, ...commands].map(command => [command, 0]),
      "only the committed package and integration commands ran and passed");
    t.eq([result.json.integrationVerification.status, result.json.integrationVerification.plan, gitOut(f.r, ["rev-parse", "HEAD^{tree}"])],
      ["passed", plan, plan.tree], "published solo tree and recovered selection agree");
    const replayed = readJsonl(events);
    t.eq(replayed.filter(event => event.kind === "integration plan"), [first], "resume and explicit retry use the exact single intent");
    t.eq(replayed.filter(event => event.kind === "check ended" && event.step === "checks 1" && event.attempt === 2).length, 6,
      "the explicit retry runs the complete frozen selection");
    t.eq(replayed.find(event => event.step === "write" && event.writerBuildGuard)?.writerBuildGuard?.mode, "rule-only",
      "the tool-free writer keeps the no-build rule");
  }

  async function tieredWave(t) {
    const f = flowWorld(t, "flow-project-verify-tiered-wave");
    const config = tiered();
    const file = configure(f, { ...config, levels: { ...config.levels, version: 2 } });
    const malformed = await f.flow(["--args", f.args({ checks: [], verify: [], wave: true })]);
    t.ok(malformed.code === 2 && malformed.json?.refused?.includes("expected version 1"), "a malformed opt-in stops at admission");
    fs.writeFileSync(path.join(f.r, "guard-fixture.mjs"), `import assert from "node:assert/strict";
      import { spawnSync } from "node:child_process";
      import fs from "node:fs";
      import path from "node:path";
      const turn = fs.readFileSync(path.join(process.env.CODEX_HOME, "fake-turns.jsonl"), "utf8").trim().split("\\n").map(JSON.parse).at(-1);
      const set = turn.config["shell_environment_policy.set"];
      assert.equal(set.FLOW_LEVELS_WRITER, "preserved");
      const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => key.toUpperCase() !== "PATH"));
      const command = process.platform === "win32" ? "cargo.exe" : "cargo";
      const guard = set.PATH.split(path.delimiter)[0].replace(/^"|"$/g, "");
      const result = spawnSync(path.join(guard, command), ["--version"], { env: { ...env, ...set }, encoding: "utf8", timeout: 15000 });
      assert.equal(result.status, 126, result.stderr || result.error?.message);
      assert.match(result.stderr, /cargo is blocked during the writer turn/);
    `);
    gitOut(f.r, ["add", "--", "guard-fixture.mjs"]);
    gitOut(f.r, ["commit", "-qm", "Add native writer denial fixture"]);
    configure(f, config);
    const changed = JSON.stringify({ levels: { ...config.levels, package: [fail] } });
    f.answer("write", { status: "done", summary: "Wave candidate", criteria: [], questions: [], changedFiles: [], checks: [],
      flowWrites: { "src/math.mjs": FIXED, [policyPath]: changed }, flowNodeTest: "guard-fixture.mjs" });
    f.answer("review 1", f.review("approved"));
    const result = await f.flow(["--args", f.args({ mode: "agent", isolated: true, wave: true, files: ["src/math.mjs", policyPath],
      allowCheckChanges: [policyPath], checks: [], verify: [],
    })]);
    t.eq([result.code, result.json?.approved, result.json?.verifiedBy, result.json?.fullVerification],
      [0, true, "project.levels.package", undefined], "the wave runs only the committed no-build subset");
    t.eq(result.json?.verification?.evidence?.map(e => [e.command, e.exitCode]), [[lint, 0]],
      "the wave uses the original package command");
    t.eq([result.json?.integrationVerification?.status, result.json?.integrationVerification?.evidence,
      result.json?.integrationVerification?.plan?.uncoveredPaths, fs.readFileSync(file, "utf8")],
      ["deferred", [], [policyPath], JSON.stringify(config)], "wave integration remains deferred on a private candidate");
    const events = readJsonl(eventsFile(result));
    t.ok(events.some(event => event.kind === "writer tool denied" && event.tool === "cargo"), "managed agent still has physical W1 denial");
    t.ok(!events.some(event => event.step?.startsWith("setup ") || event.step === "verify full"), "the wave has no setup or full verification step");
  }

  scenario("flow-project-verify", "legacy and tiered verification stay pinned through review, evidence gaps and resume", async (t) => {
    const f = flowWorld(t, "flow-project-verify");
    const file = configure(f, {
      checks: ["node --check src/math.mjs"],
      verify: ["node test/math.test.mjs"],
      full: { run: "local", commands: ["node smoke.mjs"] },
    });
    const base = gitOut(f.r, ["rev-parse", "HEAD"]);
    const closed = "// The result stays inside the range.\n" + FIXED;
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 1", f.patch([f.modify("src/math.mjs", FIXED, closed)]));
    f.answer("review 2", f.review("approved"));
    const cut = await f.flow(["--args", f.args({ checks: [], verify: [] })], { ZODCHI_FLOW_CUT: "apply write" });
    t.eq(cut.code, 75, "the package has pinned the verification plan");
    fs.writeFileSync(file, JSON.stringify({ verify: ["node smoke.mjs --fail"] }));
    const [id] = fs.readdirSync(path.join(f.w.zhome, "flows"));
    const result = await f.flow(["--resume", id]);
    t.eq([result.code, result.json.verdict, result.json.verifiedBy], [0, "approved", "project.verify"], "uses the plan from the recorded base");
    t.eq(result.json.rounds.map(round => round.verdict), ["changes_requested", "approved"], "the second round is approved");
    t.ok(/F1 important src\/math\.mjs:1/.test(result.json.rounds[0].review.findings[0]), "the finding is read with its severity");
    t.eq(gitOut(f.r, ["log", "--format=%s", `${base}..HEAD`]).split("\n"), ["clamp: round 2", "clamp: round 1"], "one commit per round");
    t.eq(fs.readFileSync(path.join(f.r, "src", "math.mjs"), "utf8"), closed, "the close round's patch is in place");
    const turns = fs.readFileSync(path.join(f.w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    const close = turns.find(turn => turn.step === "close 1");
    t.ok(close.prompt.includes("F1 important") && close.prompt.includes('<attachment path="review-1.json">'), "the writer got the finding and the review");
    const second = turns.find(turn => turn.step === "review 2");
    t.ok(second.prompt.includes('<attachment path="review-1.json">'), "the second review sees the first");
    for (const round of result.json.rounds) {
      t.eq(round.checks.evidence.map((command) => command.source), ["project.checks", "project.verify"],
        "each round runs only the two targeted lists");
    }
    t.eq(result.json.fullVerification.evidence.map((command) => [command.source, command.exitCode]),
      [["project.full", 0]], "the accepted tree receives one full check receipt");
    t.eq(result.json.fullVerification.tree, result.json.rounds[1].commit.tree, "full checks use the exact commit tree");
    t.eq(f.steps(), ["write", "review 1", "close 1", "review 2"], "the cut and verification add no model calls");
    const events = readJsonl(eventsFile(result));
    t.ok(!events.some((event) => event.kind === "gaps" || event.kind === "waiting"), "ordinary approval adds no gap events");

    await mixedGaps(t);
    await attachedEvidence(t);
    await reviewAgainAfterCuts(t);
    await reviewAgainAfterFailure(t);
    await blockedWithFindings(t);
    await tieredSolo(t);
    await tieredWave(t);
  });

  scenario("flow-project-verify-ci", "scoped verification overrides the default and records pending CI separately", async (t) => {
    const f = flowWorld(t, "flow-project-verify-ci");
    configure(f, { verify: ["node smoke.mjs --fail"], full: { run: "ci" } });
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const result = await f.flow(["--args", f.args()]);
    t.eq([result.code, result.json.verifiedBy, result.json.fullVerification], [0, "args.verify", { status: "pending_ci" }],
      "the package uses the supplied scoped command and leaves a CI status");
  });

  scenario("flow-project-verify-inputs", "missing project tools are reported before writing and checks locate inputs from an isolated export", async (t) => {
    const f = flowWorld(t, "flow-project-verify-inputs");
    configure(f, { tools: ["fixture-missing-tool"], verify: ["node smoke.mjs"] });
    const stopped = await f.flow(["--args", f.args({ checks: [], verify: [] })]);
    t.ok(stopped.json?.refused?.includes("fixture-missing-tool"), "the missing tool is an environment error");
    t.eq(f.steps(), [], "no model is called before the tool check");
    configure(f, {
      tools: ["node"],
      verify: [`node -e 'const fs = require("node:fs"); const p = require("node:path"); const s = process.env.ZODCHI_VERIFY_REPOSITORY; if (fs.realpathSync(s) === fs.realpathSync(".") || !fs.existsSync(p.join(s,".zodchi","verify.json"))) process.exit(2);'`],
    });
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const passed = await f.flow(["--args", f.args({ checks: [], verify: [] })]);
    t.eq([passed.code, passed.json?.rounds?.[0]?.checks?.evidence?.[0]?.exitCode], [0, 0], "the check receives the source locator and runs in the distinct candidate");
  });
}
