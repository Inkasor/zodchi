import fs from "node:fs";
import path from "node:path";

export default function register({ scenario, flowWorld, gitOut, zodchi, FIXED }) {
  const math = "src/math.mjs";
  const other = "src/other.mjs";
  const get = (f, p) => fs.readFileSync(path.join(f.r, p), "utf8");
  const put = (f, p, text) => fs.writeFileSync(path.join(f.r, p), text);
  const cli = (t, f, args, env = {}) => zodchi(t, f.w, ["flow", ...args], { cwd: f.r, env: { ...f.w.env, ...env } });

  scenario("flow-isolated-line-endings", "private checkouts follow repository line endings instead of global Git config", async (t) => {
    const f = flowWorld(t, "flow-isolated-line-endings");
    fs.writeFileSync(path.join(f.w.home, ".gitconfig"), "[core]\n autocrlf = true\n");
    const original = get(f, math);
    f.answer("write", f.patch([f.modify(math, original, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const check = (crlf) => `node -e 'const s=require("node:fs").readFileSync("${math}","utf8"); if (s !== ${JSON.stringify(crlf ? FIXED.replace(/\n/g, "\r\n") : FIXED)}) process.exit(7)'`;
    const lf = await f.flow(["--args", f.args({ isolated: true, checks: [check(false)] })]);
    t.eq(lf.code, 0, "global autocrlf does not change LF checkout or prevent patches");
    fs.writeFileSync(path.join(f.w.home, ".gitconfig"), "[core]\n autocrlf = false\n");
    gitOut(f.r, ["config", "--local", "core.autocrlf", "true"]);
    f.answer("write", { status: "done", flowWrites: { [math]: FIXED }, summary: "update", criteria: [], questions: [], changedFiles: [], checks: [] });
    f.answer("review 1", f.review("approved"));
    const crlf = await f.flow(["--args", f.args({ mode: "agent", isolated: true, checks: [check(true)] })]);
    t.eq(crlf.code, 0, "repository autocrlf produces CRLF in the check checkout");
    gitOut(f.r, ["config", "--local", "core.autocrlf", "false"]);
    put(f, "local-attributes", "*.mjs text eol=crlf\n");
    gitOut(f.r, ["config", "--local", "core.attributesFile", "local-attributes"]);
    f.answer("write", { status: "done", flowWrites: { [math]: FIXED }, summary: "update", criteria: [], questions: [], changedFiles: [], checks: [] });
    f.answer("review 1", f.review("approved"));
    const relative = await f.flow(["--args", f.args({ mode: "agent", isolated: true, checks: [check(true)] })]);
    t.eq(relative.code, 0, "relative repository attributes produce CRLF in the check checkout");
    fs.writeFileSync(path.join(f.r, ".git", "info", "attributes"), "*.mjs text eol=lf\n");
    f.answer("write", { status: "done", flowWrites: { [math]: FIXED }, summary: "update", criteria: [], questions: [], changedFiles: [], checks: [] });
    f.answer("review 1", f.review("approved"));
    const info = await f.flow(["--args", f.args({ mode: "agent", isolated: true, checks: [check(false)] })]);
    t.eq(info.code, 0, "info attributes take precedence in the check checkout");
  });

  scenario("flow-isolated-apply", "a candidate keeps the live checkout unchanged and the approved commit is applied once after cuts", async (t) => {
    const f = flowWorld(t, "flow-isolated-apply");
    const original = get(f, math);
    put(f, other, "// staged user work\n");
    gitOut(f.r, ["add", "--", other]);
    put(f, other, "// unstaged user work\n");
    const closed = `// final round\n${FIXED}`;
    f.answer("write", f.patch([f.modify(math, original, FIXED)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 1", f.patch([f.modify(math, FIXED, closed)]));
    f.answer("review 2", f.review("approved"));
    const approved = await f.flow(["--args", f.args({ isolated: true })]);
    t.eq([approved.code, approved.json?.application?.status], [0, "pending"], "review and application are separate");
    const { runId, candidate } = approved.json;
    const handoff = await cli(t, f, ["status", runId, "--handoff"]);
    t.eq([handoff.code, handoff.json?.candidate?.commit, handoff.json?.review?.verdict, handoff.json?.application?.status],
      [0, candidate.commit, "approved", "pending"], "another chat can read exact application receipts");
    t.ok(!JSON.stringify(handoff.json).includes("rounds"), "the handoff excludes historical conversation and review prose");
    t.eq([gitOut(f.r, ["rev-parse", "HEAD"]), get(f, math), gitOut(f.r, ["show", `:${math}`])],
      [f.base, original, original.trim()], "approval does not advance the branch or modify project files/index");
    t.eq(gitOut(f.r, ["rev-parse", `${candidate.commit}^`]), f.base, "the cumulative candidate is a single commit on the target base");
    const modelSteps = f.steps();
    put(f, math, "// user's overlapping edit\n");
    const conflict = await cli(t, f, ["apply", runId]);
    t.eq([conflict.code, get(f, math)], [2, "// user's overlapping edit\n"], "application preserves a user's edit in a claimed file");
    put(f, math, original);
    for (const cut of ["candidate files", "candidate index", "candidate branch"]) {
      const interrupted = await cli(t, f, ["apply", runId], { ZODCHI_FLOW_CUT: cut });
      t.eq(interrupted.code, 75, `application interrupted at ${cut}`);
    }
    const applied = await cli(t, f, ["apply", runId]);
    t.eq([applied.code, applied.json?.status, gitOut(f.r, ["rev-parse", "HEAD"]), get(f, math)],
      [0, "applied", candidate.commit, closed], "the exact approved SHA is the only commit to reach the branch");
    t.eq([gitOut(f.r, ["show", `:${other}`]), get(f, other), f.steps()],
      ["// staged user work", "// unstaged user work\n", modelSteps], "application recovery preserves other staging, files and model receipts");
    t.eq((await cli(t, f, ["status", runId])).json?.result?.application?.status ?? null, "applied", "status records completion of application");

    const moved = flowWorld(t, "flow-isolated-apply-moved");
    moved.answer("write", moved.patch([moved.modify(math, get(moved, math), FIXED)]));
    moved.answer("review 1", moved.review("approved"));
    const ready = await moved.flow(["--args", moved.args({ isolated: true })]);
    t.eq(ready.code, 0, "a candidate is approved before the target moves");
    const old = ready.json.candidate.commit;
    gitOut(moved.r, ["commit", "-qm", "empty target commit", "--allow-empty"]);
    const movingFile = "new-on-target.txt";
    put(moved, movingFile, "Commit on the target.\n");
    gitOut(moved.r, ["add", "--", movingFile]);
    gitOut(moved.r, ["commit", "-qm", "unrelated target change"]);
    const tip = gitOut(moved.r, ["rev-parse", "HEAD"]);
    put(moved, other, "Staged work.\n");
    gitOut(moved.r, ["add", "--", other]);
    put(moved, other, "Unstaged work.\n");
    const interrupted = await cli(t, moved, ["apply", ready.json.runId], { ZODCHI_FLOW_CUT: "candidate branch" });
    t.eq(interrupted.code, 75, "the moved application can be interrupted after advancing the branch");
    const landed = await cli(t, moved, ["apply", ready.json.runId]);
    const head = gitOut(moved.r, ["rev-parse", "HEAD"]);
    const parent = gitOut(moved.r, ["rev-parse", "HEAD^"]);
    const tree = gitOut(moved.r, ["rev-parse", "HEAD^{tree}"]);
    t.ok(head !== old, "the candidate is a new commit on the moved target");
    t.eq([landed.code, landed.json?.commit, landed.json?.candidateCommit, landed.json?.tree, parent],
      [0, head, old, tree, tip], "the result records both commits and the recovered tree");
    t.eq(gitOut(moved.r, ["diff-tree", "--no-commit-id", "--name-only", "-r", tip, head]), math,
      "the applied tree changes only the candidate path relative to the new parent");
    t.eq(gitOut(moved.r, ["rev-parse", `HEAD:${math}`]), gitOut(moved.r, ["rev-parse", `${old}:${math}`]),
      "the path uses the exact reviewed blob");
    t.eq(gitOut(moved.r, ["show", "-s", "--format=%an%n%ae%n%aI%n%B", head]), gitOut(moved.r, ["show", "-s", "--format=%an%n%ae%n%aI%n%B", old]),
      "the new commit preserves the author and message");
    t.eq([get(moved, math), get(moved, movingFile), gitOut(moved.r, ["show", `:${other}`]), get(moved, other), moved.steps()],
      [FIXED, "Commit on the target.\n", "Staged work.", "Unstaged work.\n", ["write", "review 1"]], "recovery preserves the target's files and local staging without a new review");
  });

  scenario("flow-isolated-integration", "a private integration ref advances only after checks and lands by fast-forward", async (t) => {
    const f = flowWorld(t, "flow-isolated-integration");
    const original = get(f, math);
    const otherOriginal = get(f, other);
    const approve = async (file, before, after, label) => {
      f.answer("write", f.patch([f.modify(file, before, after)]));
      f.answer("review 1", f.review("approved"));
      // Each candidate is built on the stub base, where test/math.test.mjs fails until clamp is fixed: only the
      // math candidate runs it; the others check with the smoke command, which passes on their own trees.
      const checks = file === math ? ["node test/math.test.mjs"] : ["node smoke.mjs"];
      return f.flow(["--args", f.args({ isolated: true, label, files: [file], checks })]);
    };
    const first = await approve(math, original, FIXED, "integration-first");
    const second = await approve(other, otherOriginal, "// second candidate\n", "integration-second");
    const third = await approve(other, otherOriginal, "// overlapping candidate\n", "integration-overlap");
    const redCandidate = await approve("smoke.mjs", get(f, "smoke.mjs"), "// disjoint red candidate\n", "integration-red");
    t.eq([first.code, second.code, third.code, redCandidate.code], [0, 0, 0, 0], "isolated candidates are approved on the same base");
    const ref = "refs/zodchi/integration/wave";
    const initialArgs = ["integrate", first.json.runId, "--onto", ref, "--from", f.base, "--check", "true"];
    t.eq((await cli(t, f, initialArgs, { ZODCHI_FLOW_CUT: "integration check" })).code, 75, "creating command cuts after its check");
    const one = await cli(t, f, initialArgs);
    t.eq(one.code, 0, "first candidate integrates green");
    const firstTip = gitOut(f.r, ["rev-parse", ref]);
    t.eq(gitOut(f.r, ["rev-parse", `${firstTip}^{tree}`]), first.json.candidate.tree, "the first checked commit contains the approved tree");
    await cli(t, f, ["integrate", first.json.runId, "--onto", ref, "--check", "true"]);
    t.eq(gitOut(f.r, ["rev-parse", ref]), firstTip, "repeating an integrated candidate never moves the ref twice");
    const combinedCheck = `node -e 'const f=require("node:fs"), r=(p)=>f.readFileSync(p,"utf8").replace(/\\r\\n/g,"\\n"); if(r("${math}")!==${JSON.stringify(FIXED)} || r("${other}")!=="// second candidate\\n") process.exit(7)'`;
    const cut = await cli(t, f, ["integrate", second.json.runId, "--onto", ref, "--check", combinedCheck], { ZODCHI_FLOW_CUT: "integration check" });
    t.eq(cut.code, 75, "cut after checking before updating the ref");
    const beforeResume = gitOut(f.r, ["rev-parse", ref]);
    const refCut = await cli(t, f, ["integrate", second.json.runId, "--onto", ref, "--check", combinedCheck], { ZODCHI_FLOW_CUT: "integration ref" });
    t.eq(refCut.code, 75, "cut after updating the ref before finalization");
    const pendingTip = gitOut(f.r, ["rev-parse", ref]);
    const pendingStatus = await cli(t, f, ["integrate", "--status", ref]);
    t.eq([pendingStatus.code, pendingStatus.json?.status, pendingStatus.json?.tip, pendingStatus.json?.checkedTip, pendingStatus.json?.pending?.commit, pendingStatus.json?.pending?.receipt?.ok],
      [0, "pending", pendingTip, pendingTip, pendingTip, true], "status reports the checked ref awaiting finalization");
    t.ok(pendingStatus.json?.reason?.includes("finalization"), "status explains the pending finalization");
    const two = await cli(t, f, ["integrate", second.json.runId, "--onto", ref, "--check", combinedCheck]);
    const tip = gitOut(f.r, ["rev-parse", ref]);
    t.eq([two.code, tip, gitOut(f.r, ["rev-parse", `${tip}^`])], [0, pendingTip, beforeResume], "resume advances exactly once from the checked parent");
    const finalized = await cli(t, f, ["integrate", second.json.runId, "--onto", ref, "--check", combinedCheck]);
    t.eq([finalized.code, finalized.json?.pending, finalized.json?.integrated?.filter((item) => item.runId === second.json.runId).length],
      [0, null, 1], "recovery records the checked integration once");
    t.eq(gitOut(f.r, ["rev-parse", `${tip}:${math}`]), gitOut(f.r, ["rev-parse", `${first.json.candidate.commit}:${math}`]), "the combined tree retains the first candidate's blob");
    t.eq(gitOut(f.r, ["rev-parse", `${tip}:${other}`]), gitOut(f.r, ["rev-parse", `${second.json.candidate.commit}:${other}`]), "the combined tree contains the second candidate's blob");
    t.eq((await cli(t, f, ["integrate", third.json.runId, "--onto", ref, "--check", "true"])).code, 2, "overlapping candidate is refused");
    const red = await cli(t, f, ["integrate", redCandidate.json.runId, "--onto", ref, "--check", "false"]);
    t.eq([red.code, gitOut(f.r, ["rev-parse", ref])], [2, tip], "a failed disjoint candidate leaves the checked tip unchanged");
    const redStatus = await cli(t, f, ["integrate", "--status", ref]);
    const attempt = redStatus.json?.lastRed;
    t.eq([attempt?.runId, attempt?.receipt?.tree, attempt?.receipt?.ok, attempt?.receipt?.evidence?.[0]?.command, attempt?.receipt?.evidence?.[0]?.exitCode],
      [redCandidate.json.runId, attempt?.tree, false, "false", 1], "status records the attempted tree and failed command receipt");
    t.ok(typeof attempt?.tree === "string" && attempt.tree.length > 0, "the failed tree is recorded");
    t.eq((await cli(t, f, ["land", ref])).code, 2, "a red integration cannot land");
    const retry = await cli(t, f, ["integrate", first.json.runId, "--onto", ref, "--from", f.base, "--check", "true"]);
    t.eq([retry.code, retry.json?.status, retry.json?.reason, retry.json?.candidateOutcome, retry.json?.result?.runId],
      [0, "red", red.json.reason, "green", first.json.runId], "retry reports the green candidate and preserves the red queue outcome");
    const recovered = await cli(t, f, ["integrate", redCandidate.json.runId, "--onto", ref, "--check", "true"]);
    t.eq(recovered.code, 0, "a later green attempt restores the queue");
    const finalTip = gitOut(f.r, ["rev-parse", ref]);
    gitOut(f.r, ["update-ref", ref, f.base, finalTip]);
    t.eq((await cli(t, f, ["integrate", first.json.runId, "--onto", ref])).code, 2, "retry refuses a ref that differs from recorded history");
    const driftStatus = await cli(t, f, ["integrate", "--status", ref]);
    t.eq([driftStatus.json?.status, driftStatus.json?.tip, driftStatus.json?.checkedTip], ["drift", f.base, finalTip], "status distinguishes a moved ref from the last checked tip");
    t.ok(driftStatus.json?.reason?.includes("differs"), "status explains ref drift");
    gitOut(f.r, ["update-ref", ref, finalTip, f.base]);
    const status = await cli(t, f, ["integrate", "--status", ref]);
    t.ok(JSON.stringify(status.json).includes(first.json.runId) && JSON.stringify(status.json).includes(second.json.runId), "status records both integrations");
    t.eq((await cli(t, f, ["land", ref, "--expect", f.base])).code, 0, "green integration lands on the unchanged branch");
    t.eq(gitOut(f.r, ["rev-parse", "HEAD"]), finalTip, "landing advances the branch to the checked tip");
    gitOut(f.r, ["commit", "-qm", "branch moved", "--allow-empty"]);
    t.eq((await cli(t, f, ["land", ref])).code, 2, "landing refuses a branch that moved beyond the integration tip");
  });

  scenario("flow-integration-empty-check-plan", "an empty check plan can be corrected without a stuck pending attempt", async (t) => {
    const f = flowWorld(t, "flow-integration-empty-check-plan");
    fs.mkdirSync(path.join(f.r, ".zodchi"), { recursive: true });
    put(f, ".zodchi/verify.json", JSON.stringify({ checks: [] }));
    gitOut(f.r, ["add", "--", ".zodchi/verify.json"]);
    gitOut(f.r, ["commit", "-qm", "empty integration check plan"]);
    f.answer("write", f.patch([f.modify(math, get(f, math), FIXED)]));
    f.answer("review 1", f.review("approved"));
    const ready = await f.flow(["--args", f.args({ isolated: true })]);
    t.eq(ready.code, 0, "candidate is approved with its own checks");
    const ref = "refs/zodchi/integration/no-checks";
    const missing = await cli(t, f, ["integrate", ready.json.runId, "--onto", ref]);
    t.ok(missing.code === 2 && missing.json?.reason?.includes("No integration checks"), "empty integration plan is refused");
    const corrected = await cli(t, f, ["integrate", ready.json.runId, "--onto", ref, "--check", "true"]);
    t.eq(corrected.code, 0, "an explicit check can correct the plan on the same ref");
  });

  scenario("flow-isolated-stops", "failed checks, a refusal and target drift leave the live checkout alone", async (t) => {
    const f = flowWorld(t, "flow-isolated-stops");
    const original = get(f, math);
    const sameCheckout = () => [gitOut(f.r, ["rev-parse", "HEAD"]), get(f, math), gitOut(f.r, ["status", "--porcelain"])];
    const before = sameCheckout();
    f.answer("write", f.patch([f.modify(math, original, "export const clamp = () => 9;\n")]));
    const failed = await f.flow(["--args", f.args({ isolated: true, fixes: 0 })]);
    t.eq([failed.code, sameCheckout()], [2, before], "failed checks never publish the candidate");
    f.answer("write", f.patch([f.modify(math, original, FIXED)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    const rejected = await f.flow(["--args", f.args({ isolated: true, rounds: 1 })]);
    t.eq([rejected.code, rejected.json?.verdict, sameCheckout()], [2, "changes_requested", before], "rejected candidate stays private");
    t.eq((await cli(t, f, ["apply", rejected.json.runId])).code, 2, "application requires approval");
    f.answer("review 1", f.review("approved"));
    const ready = await f.flow(["--args", f.args({ isolated: true })]);
    t.eq(ready.code, 0, "another candidate is approved on the same base");
    put(f, math, `// Committed on the target after review.\n${original}`);
    gitOut(f.r, ["add", "--", math]);
    gitOut(f.r, ["commit", "-qm", "move the target after review"]);
    const moved = sameCheckout();
    const drift = await cli(t, f, ["apply", ready.json.runId]);
    t.ok(drift.json?.reason?.includes("target branch moved"), "application identifies the changed target");
    t.ok(drift.code === 2 && drift.json?.reason?.includes(math), "application refuses and names the overlapping file");
    t.eq(sameCheckout(), moved, "application after branch drift changes neither files nor the index");
  });

  scenario("flow-isolated-successor", "a correction begins at the retained candidate and reviews its entire inherited change", async (t) => {
    const f = flowWorld(t, "flow-isolated-successor");
    const original = get(f, math);
    const otherOriginal = get(f, other);
    f.answer("write", f.patch([f.modify(math, original, FIXED), f.modify(other, otherOriginal, "// inherited change\n")]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F17")]));
    const first = await f.flow(["--args", f.args({ isolated: true, rounds: 1, files: [math, other] })]);
    t.eq(first.json?.verdict ?? null, "changes_requested", "the original findings and candidate are retained");
    const sourceRun = first.json.runId;
    const correction = `// clarify the clamping contract\n${FIXED}`;
    f.answer("write", { status: "done", flowWrites: { [math]: correction }, summary: "close the prior finding", criteria: [], questions: [], changedFiles: [], checks: [] });
    f.answer("review 1", f.review("approved"));
    const refused = await f.flow(["--args", f.args({ label: "correction", isolated: true, sourceRun, files: [other] })]);
    t.ok(refused.json?.refused?.includes(`Claim ${math}`), "the next package claims all inherited edits");
    const fixed = await f.flow(["--args", f.args({ label: "correction", mode: "agent", isolated: true, sourceRun, files: [math, other] })]);
    t.eq([fixed.code, fixed.json?.sourceRun, fixed.json?.seed, get(f, math)], [0, sourceRun, first.json.candidate.commit, original], "the correction uses the retained commit and preserves the live checkout");
    const turns = fs.readFileSync(path.join(f.w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    const review = turns.at(-1).prompt;
    t.ok(review.includes("F17 important") && review.includes("previous-package.json") && review.includes(original.trim()) && review.includes("clarify the clamping contract"), "the reviewer sees the earlier finding and cumulative diff");
    const delta = JSON.parse(review.match(/<attachment path="source-delta.json">\n(.*?)\n<\/attachment>/s)[1]);
    t.eq([delta.seed, delta.changedSinceSeed.map(entry => entry.path), delta.inheritedUnchanged],
      [first.json.candidate.commit, [math], [other]], "the reviewer can distinguish exact inherited paths from the correction");
    t.eq((await cli(t, f, ["apply", fixed.json.runId])).code, 0, "the cumulative correction can be applied");
  });

  scenario("flow-provider-safety-block", "record a provider refusal and stop the frozen run without a second model dispatch", async (t) => {
    const f = flowWorld(t, "flow-provider-safety-block");
    f.answer("write", { flowError: {
      message: "This content was flagged for possible cybersecurity risk. Fixture provider reply."
    } });
    const end = await f.flow(["--args", f.args({ isolated: true })]);
    t.eq(end.code, 2, "a provider refusal stops the flow");
    const id = end.json?.runId;
    t.ok(id, "the stopped run has a journal ID");
    const status = await cli(t, f, ["status", id]);
    t.eq(status.json?.safetyBlock?.step ?? null, "write", "the transport refusal has distinct evidence");
    t.eq([status.json?.status, status.json?.result?.verdict], ["finished", "blocked"], "the code package settles and releases its claim");
    const handoff = await cli(t, f, ["status", id, "--handoff"]);
    t.eq([handoff.code, handoff.json?.safetyBlock?.step, handoff.json?.safetyBlock?.provider],
      [0, "write", "codex"], "surface the precise provider refusal in the handoff");
    t.ok(!JSON.stringify(handoff.json).includes("Fixture provider reply"), "handoff has no raw provider prose");
    const resume = await cli(t, f, ["code-package", "--resume", id, "--rerun", "write", "--detach"]);
    t.eq([resume.code, resume.json?.safetyBlock?.step, f.steps()], [2, "write", ["write"]],
      "the same pinned request is never reissued through a workflow rerun");
  });
}
