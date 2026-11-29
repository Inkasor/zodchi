import fs from "node:fs";
import path from "node:path";

export default function register({ scenario, flowWorld, gitOut, zodchi, FIXED }) {
  const math = "src/math.mjs";
  const cli = (t, f, args, env = {}) => zodchi(t, f.w, ["flow", ...args], { cwd: f.r, env: { ...f.w.env, ...env } });
  const original = f => fs.readFileSync(path.join(f.r, math), "utf8");

  scenario("flow-review-ledger-apply-refusal-reply", "a stale patch requires resolving the refusal before resuming", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-apply-refusal-reply");
    f.answer("write", f.patch([f.modify(math, FIXED, "// This patch expects the fix already applied.\n" + FIXED)]));
    const stopped = await f.flow(["--args", f.args()]);
    t.eq([stopped.code, stopped.json?.status ?? null], [2, "waiting"], "the stale patch parks the run");
    const id = stopped.json.runId;
    const status = await cli(t, f, ["status", id]);
    const command = `zodchi flow code-package --resume ${id} --detach`;
    t.eq([status.json?.reason ?? null, status.json?.answerForm?.kind ?? null, status.json?.answerForm?.command ?? null],
      ["stale patch", "resolve-and-resume", command], "status directs the owner to resolve the patch and resume");

    const journal = path.join(status.json.journal, "events.jsonl");
    const before = fs.readFileSync(journal);
    const replyFile = path.join(f.w.dir, "stale-patch-answer.txt");
    fs.writeFileSync(replyFile, "Please continue.");
    const reply = await cli(t, f, ["reply", id, "--file", replyFile], { ZODCHI_AGENT: "0" });
    t.eq([reply.code, reply.out], [1, ""], "text produces no success receipt for an apply refusal");
    t.ok(reply.err.includes("Resolve the stale patch") && reply.err.includes(command), "the refusal explains how to proceed");
    t.ok(before.equals(fs.readFileSync(journal)), "the refused text leaves the journal unchanged");
    const after = await cli(t, f, ["status", id]);
    t.eq([after.json?.status ?? null, after.json?.question ?? null], ["waiting", status.json.question], "the same apply refusal remains");
  });

  scenario("flow-review-ledger-writer-question-receipt", "a writer reply only identifies a known single question", async (t) => {
    for (const count of [1, 2]) {
      const f = flowWorld(t, `flow-review-ledger-writer-questions-${count}`);
      const questions = ["Which boundary applies (lower | upper)?", "Which numeric inputs should be supported?"].slice(0, count);
      f.answer("write", { ...f.patch([]), status: "blocked", questions });
      const waiting = await f.flow(["--args", f.args()]);
      t.eq([waiting.code, waiting.json?.question ?? null], [2, questions.join(" | ")], "the writer's question text is preserved");
      const id = waiting.json.runId;
      const status = await cli(t, f, ["status", id]);
      t.eq([status.json?.answerForm?.kind ?? null, status.json?.answerForm?.command ?? null],
        ["free-text", `zodchi flow reply ${id} --file <answer.txt>`], "writer questions accept free text");
      const replyFile = path.join(f.w.dir, "writer-answer.txt");
      const answer = "Use the limits from the brief.";
      fs.writeFileSync(replyFile, answer);
      const reply = await cli(t, f, ["reply", id, "--file", replyFile]);
      t.eq([reply.code, reply.json?.ready ?? null, reply.json?.answeredQuestions ?? null],
        [0, true, count === 1 ? [1] : []], "the receipt identifies a question only when its number is known");
      if (count === 2) {
        t.eq(reply.json?.freeTextRecorded ?? null, true, "the compound reply confirms unnumbered free text");
      }
      const journal = fs.readFileSync(path.join(status.json.journal, "events.jsonl"), "utf8").trim().split("\n").map(line => JSON.parse(line));
      t.eq(journal.at(-1)?.ownerAnswer ?? null, answer, "the full reply is recorded as the writer's answer");
    }
  });

  scenario("flow-review-ledger-deferred", "a later non-blocker is deferred and the ledger survives resume", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-deferred");
    const first = `// first fix\n${FIXED}`;
    const second = `// second fix\n${FIXED}`;
    f.answer("write", f.patch([f.modify(math, original(f), FIXED)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 1", f.patch([f.modify(math, FIXED, first)]));
    const deferred = { ...f.finding("F2"), location: "src/other.mjs:1" };
    f.answer("review 2", f.review("changes_requested", [f.finding("F1"), deferred]));
    f.answer("close 2", f.patch([f.modify(math, first, second)]));
    f.answer("review 3", f.review("changes_requested", [deferred]));
    const cut = await f.flow(["--args", f.args({ isolated: true, rounds: 4 })], { ZODCHI_FLOW_CUT: "commit 2" });
    t.eq(cut.code, 75, "interrupt after the first review");
    const id = f.claim().run;
    const result = await f.flow(["--resume", id]);
    t.eq([result.code, result.json?.approved], [0, true], "closing the original finding approves the candidate");
    const ledger = result.json?.findings ?? [];
    const f1 = ledger.find(x => x.id === "F1");
    const f2 = ledger.find(x => x.id === "F2");
    t.eq([f1?.firstRound, f2?.firstRound, f2?.deferred], [1, 2, true], "the resumed ledger retains the original and deferred finding");
    t.ok(JSON.stringify(f1?.history).includes("closed"), "the ledger records closure");
    t.eq(result.json?.openFindings, [], "a deferred important finding is not an actionable open finding");
    t.ok(f2?.history?.some(x => x.round === 3 && x.state === "open"), "the deferred finding remains visible in the ledger");
    const status = await cli(t, f, ["status", id]);
    t.ok(JSON.stringify(status.json).includes('"F2"'), "status exposes the retained finding");
  });

  scenario("flow-review-ledger-continue-once", "continue permits only one more round even when the count falls", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-continue-once");
    const versions = [FIXED, ...[1, 2, 3].map(n => `// fix ${n}\n${FIXED}`)];
    f.answer("write", f.patch([f.modify(math, original(f), versions[0])]));
    for (let n = 1; n <= 3; n++) {
      f.answer(`review ${n}`, f.review("changes_requested", [f.finding("F1"), f.finding("F2")]));
      f.answer(`close ${n}`, f.patch([f.modify(math, versions[n - 1], versions[n])]));
    }
    f.answer("review 4", f.review("changes_requested", [f.finding("F1")]));
    const stopped = await f.flow(["--args", f.args({ isolated: true, rounds: 6 })]);
    t.eq(stopped.json?.status, "waiting", "the first convergence decision is requested");
    const id = f.claim().run;
    const replyFile = path.join(f.w.dir, "continue-answer.txt");
    fs.writeFileSync(replyFile, "continue");
    const reply = await cli(t, f, ["reply", id, "--file", replyFile]);
    t.eq(reply.code, 0, "continue is recorded");
    const resumed = await f.flow(["--resume", id]);
    t.eq(resumed.json?.status, "waiting", "the owner is asked again after one round");
    t.ok(JSON.stringify(resumed.json).includes("F1"), "the remaining finding is shown");
    t.ok(!f.steps().includes("close 4"), "no further writer turn runs without a decision");
  });

  scenario("flow-review-ledger-continue-accepted-gap", "accepting a gap does not authorize another round", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-continue-accepted-gap");
    const versions = [FIXED, ...[1, 2, 3].map(n => `// fix ${n}\n${FIXED}`)];
    f.answer("write", f.patch([f.modify(math, original(f), versions[0])]));
    for (let n = 1; n <= 3; n++) {
      f.answer(`review ${n}`, f.review("changes_requested", [f.finding("F1")]));
      f.answer(`close ${n}`, f.patch([f.modify(math, versions[n - 1], versions[n])]));
    }
    f.answer("review 4", { ...f.review("blocked"), gaps: [{ what: "Missing evidence", why: "Owner decision needed", writerCloseable: false }] });
    const stopped = await f.flow(["--args", f.args({ isolated: true, rounds: 6 })]);
    t.eq(stopped.json?.status, "waiting", "the first convergence decision is requested");
    const id = f.claim().run;
    const replyFile = path.join(f.w.dir, "continue-gap-answer.txt");
    fs.writeFileSync(replyFile, "continue");
    t.eq((await cli(t, f, ["reply", id, "--file", replyFile])).code, 0, "continue is recorded");
    const gap = await f.flow(["--resume", id]);
    t.eq(gap.json?.status, "waiting", "the owner is asked about the gap");
    t.ok(JSON.stringify(gap.json).includes("g4-1"), "the gap is identified");
    const status = await cli(t, f, ["status", id]);
    const form = status.json?.answerForm;
    const template = "g4-1: accept\n<one or more lines of explanation>";
    t.eq(form?.command ?? null, `zodchi flow reply ${id} --file <answer.txt>`, "status shows how to reply to this run");
    t.eq(form?.options ?? null, ["accept", "attach context or verification", "review again"], "status lists the accepted options");
    t.eq(form?.template ?? null, template, "status shows the answer template for the open gap");
    const short = await cli(t, f, ["status", id, "--short"], { ZODCHI_AGENT: "1" });
    const unindent = text => text.split(/\r?\n/).map(line => line.replace(/^    /, "")).join("\n");
    t.ok(short.code === 0 && short.out.startsWith(`clamp  ${id}  code-package  waiting`) &&
      unindent(short.out).includes(status.json.question) && unindent(short.out).includes(template) &&
      short.out.includes(form.command) && short.out.includes(`zodchi flow code-package --resume ${id} --detach`),
    "short status prints the full question, answer file template, reply and resume commands in agent mode");
    const shortJson = await cli(t, f, ["status", id, "--short", "--json"], { ZODCHI_AGENT: "1" });
    const question = shortJson.json?.run?.questions?.[0];
    t.eq([shortJson.code, question?.question ?? null, question?.answerForm?.template ?? null, question?.answerForm?.command ?? null],
      [0, status.json.question, template, ["zodchi", "flow", "reply", id, "--file", "<answer.txt>"]],
      "short JSON exposes the same question and template with an argument array for the reply");

    const eventFile = path.join(status.json.journal, "events.jsonl");
    const before = fs.readFileSync(eventFile);
    fs.writeFileSync(replyFile, "accept g4-1");
    const args = ["reply", id, "--file", replyFile];
    const invalid = await cli(t, f, args, { ZODCHI_AGENT: "0" });
    t.eq(invalid.code, 1, "a malformed gap answer fails");
    t.eq(invalid.out, "", "a malformed gap answer has no success receipt");
    t.ok(invalid.err.includes("Line 1") && invalid.err.includes(template), "the error identifies the wrong line and shows the template");
    t.ok(invalid.err.includes("g4-1: accept, attach context or verification, review again"), "the error lists the open gap and its options");
    const agent = await cli(t, f, args, { ZODCHI_AGENT: "1" });
    t.eq([agent.code, JSON.parse(agent.err).error.kind], [1, "wrong-call"], "agent mode reports a wrong call");
    t.ok(before.equals(fs.readFileSync(eventFile)), "the malformed answer leaves the journal unchanged");
    const stillWaiting = await cli(t, f, ["status", id]);
    t.eq([stillWaiting.json?.status ?? null, stillWaiting.json?.question ?? null], ["waiting", status.json.question], "the same question remains open");

    fs.writeFileSync(replyFile, "g4-1: accept");
    const reply = await cli(t, f, args);
    t.eq(reply.code, 0, "the gap acceptance is recorded");
    t.eq([reply.json?.ready ?? null, reply.json?.answeredGaps ?? null, reply.json?.resumeCommand ?? null],
      [true, ["g4-1"], `zodchi flow code-package --resume ${id} --detach`], "the receipt confirms the gap and how to resume");
    const resumed = await f.flow(["--resume", id]);
    t.eq([resumed.json?.status, resumed.json?.stoppedAt], ["waiting", "not-converging"], "the owner is asked again after the authorized round");
    t.ok(JSON.stringify(resumed.json).includes("F1"), "the earlier finding remains open");
    t.ok(!f.steps().includes("close 4"), "no further writer turn runs without a decision");
    fs.writeFileSync(replyFile, "accept");
    t.eq((await cli(t, f, args)).code, 0, "the owner accepts the isolated candidate with its open finding");
    const finished = await f.flow(["--resume", id]);
    const candidate = finished.json?.candidate?.commit;
    t.ok(finished.code === 0 && typeof candidate === "string" && /^[0-9a-f]{40,64}$/.test(candidate),
      "accepting the candidate finishes the same run with its full commit hash");
    const handoff = await cli(t, f, ["status", id, "--handoff", "--text"]);
    t.ok(handoff.code === 0 && handoff.out.includes("reviewer: codex/fake-reviewer high (answered)") &&
      handoff.out.includes(`candidate commit: ${candidate}`) &&
      handoff.out.includes("finding: F1 important src/math.mjs:1"),
    "the finished handoff names the reviewer who answered, candidate commit and open finding");
  });

  scenario("flow-review-ledger-continue-writer-gap", "a writer-closeable gap after continue goes to the writer", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-continue-writer-gap");
    const versions = [FIXED, ...[1, 2, 3, 4].map(n => `// fix ${n}\n${FIXED}`)];
    f.answer("write", f.patch([f.modify(math, original(f), versions[0])]));
    for (let n = 1; n <= 3; n++) {
      f.answer(`review ${n}`, f.review("changes_requested", [f.finding("F1")]));
      f.answer(`close ${n}`, f.patch([f.modify(math, versions[n - 1], versions[n])]));
    }
    f.answer("review 4", { ...f.review("blocked"), gaps: [{ what: "Missing evidence", why: "Supply a check", writerCloseable: true }] });
    f.answer("close 4", f.patch([f.modify(math, versions[3], versions[4])]));
    f.answer("review 5", f.review("approved"));
    const stopped = await f.flow(["--args", f.args({ isolated: true, rounds: 6 })]);
    t.eq([stopped.json?.status, stopped.json?.stoppedAt], ["waiting", "not-converging"], "the first convergence decision is requested");
    const id = f.claim().run;
    const replyFile = path.join(f.w.dir, "continue-writer-gap-answer.txt");
    fs.writeFileSync(replyFile, "continue");
    t.eq((await cli(t, f, ["reply", id, "--file", replyFile])).code, 0, "continue is recorded");
    const resumed = await f.flow(["--resume", id]);
    t.ok(f.steps().includes("close 4"), "the writer is asked to close the gap before another convergence decision");
    t.eq([resumed.code, resumed.json?.approved], [0, true], "the candidate is approved after the writer closes the gap and review succeeds");
  });

  scenario("flow-review-ledger-unused-id", "a new regression uses an ID beyond a closed deferred finding", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-unused-id");
    const first = `// first fix\n${FIXED}`;
    const second = `// second fix\n${FIXED}`;
    const third = `// third fix\n${FIXED}`;
    const deferred = { ...f.finding("F2"), location: "src/other.mjs:1" };
    f.answer("write", f.patch([f.modify(math, original(f), FIXED)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1"), f.finding("F4")]));
    f.answer("close 1", f.patch([f.modify(math, FIXED, first)]));
    f.answer("review 2", f.review("changes_requested", [f.finding("F1"), deferred]));
    f.answer("close 2", f.patch([f.modify(math, first, second)]));
    f.answer("review 3", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 3", f.patch([f.modify(math, second, third)]));
    f.answer("review 4", f.review("changes_requested", [{ ...f.finding("F3"), location: `${math}:1` }]));
    const result = await f.flow(["--args", f.args({ isolated: true, rounds: 4 })]);
    t.ok(!result.json?.approved, "the new regression blocks approval");
    const ledger = result.json?.findings ?? [];
    t.eq([ledger.find(x => x.id === "F2")?.history?.at(-1)?.state, ledger.find(x => x.id === "F3")?.deferred], ["closed", false], "the closed deferred ID and new regression remain distinct");
    const calls = fs.readFileSync(path.join(f.w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n").map(line => JSON.parse(line));
    const prompt = calls.find(call => call.step === "review 4")?.prompt ?? "";
    const ids = prompt.match(/<attachment path="used-finding-ids.json">\n([\s\S]*?)\n<\/attachment>/)?.[1];
    t.ok(ids && JSON.parse(ids).includes("F2"), "the reviewer sees the closed deferred ID as reserved");
  });

  scenario("flow-review-ledger-gap-after-flat-count", "a writer-closeable gap cannot trigger convergence acceptance", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-gap-after-flat-count");
    const first = `// first fix\n${FIXED}`;
    const second = `// second fix\n${FIXED}`;
    f.answer("write", f.patch([f.modify(math, original(f), FIXED)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 1", f.patch([f.modify(math, FIXED, first)]));
    f.answer("review 2", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 2", f.patch([f.modify(math, first, second)]));
    f.answer("review 3", { ...f.review("blocked"), gaps: [{ what: "Missing evidence", why: "Supply a check", writerCloseable: true }] });
    f.answer("close 3", f.patch([], "Supplied the evidence."));
    f.answer("review 4", f.review("approved"));
    const result = await f.flow(["--args", f.args({ isolated: true, rounds: 5 })]);
    t.eq([result.code, result.json?.approved], [0, true], "the writer closes the gap before approval");
    t.ok(f.steps().includes("close 3"), "the gap is routed to the writer");
    t.ok(!JSON.stringify(result.json).includes("not-converging"), "the gap does not offer convergence acceptance");
    t.ok(result.json?.findings?.some(x => x.id === "F1"), "the earlier finding survives the gap review");
  });

  scenario("flow-review-ledger-not-converging", "two rounds without a decrease wait for the owner", async (t) => {
    const f = flowWorld(t, "flow-review-ledger-not-converging");
    const first = `// first fix\n${FIXED}`;
    const second = `// second fix\n${FIXED}`;
    f.answer("write", f.patch([f.modify(math, original(f), FIXED)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 1", f.patch([f.modify(math, FIXED, first)]));
    f.answer("review 2", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 2", f.patch([f.modify(math, first, second)]));
    f.answer("review 3", f.review("changes_requested", [f.finding("F1")]));
    const stopped = await f.flow(["--args", f.args({ isolated: true, rounds: 5 })]);
    const text = JSON.stringify(stopped.json);
    t.eq(stopped.json?.status, "waiting", "the owner can decide before the round limit");
    for (const word of ["not-converging", "F1", "accept", "continue", "close"]) {
      t.ok(text.includes(word), `the question includes ${word}`);
    }
    t.ok(text.includes("history"), "the question includes finding history");
    const id = f.claim().run;
    const replyFile = path.join(f.w.dir, "convergence-answer.txt");
    fs.writeFileSync(replyFile, "accept");
    const reply = await cli(t, f, ["reply", id, "--file", replyFile]);
    t.eq(reply.code, 0, "the isolated candidate can be accepted");
    const resumed = await f.flow(["--resume", id]);
    t.eq([resumed.json?.approved, resumed.json?.ownerDecision], [true, "accept"], "the decision survives resume");
    t.ok(resumed.json?.findings?.some(x => x.id === "F1"), "accepted findings remain in the result");
  });
}
