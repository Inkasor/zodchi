import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { setTimeout as pause } from "node:timers/promises";
import { pathToFileURL } from "node:url";

function homeState(dir) {
  const mtime = String(fs.statSync(dir, { bigint: true }).mtimeNs);
  const entries = fs.readdirSync(dir).sort().map((name) => {
    const file = path.join(dir, name);
    const stat = fs.statSync(file, { bigint: true });
    return [name, stat.isDirectory() ? homeState(file)
      : [String(stat.mtimeNs), createHash("sha256").update(fs.readFileSync(file)).digest("hex")]];
  });
  return [mtime, entries];
}

export default function register({ scenario, flowWorld, gitOut, zodchi, STUB, FIXED }) {
  async function checkJournalReaders(t, f) {
    const home = path.join(f.w.dir, "reader-home");
    fs.mkdirSync(home);
    const caller = (args, extraEnv = {}, cwd = f.w.dir) => zodchi(t, f.w, ["flow", ...args], {
      cwd, env: { ...f.w.env, ZODCHI_HOME: home, ...extraEnv }, timeoutMs: 10000,
    });
    const empty = await caller(["runs"]);
    t.eq([empty.code, empty.json], [0, []], "a home without a flows directory has no runs");
    const emptyAttention = await caller(["attention", "--json"]);
    t.eq([emptyAttention.code, emptyAttention.json], [0, []], "attention is empty in a new home");
    t.ok(!fs.existsSync(path.join(home, "flows")), "runs does not create a flows directory");

    const newest = Math.floor(Date.now() / 1000) - 30;
    const old = newest - 7200;
    const leapDay = Date.parse("2020-02-29T12:34:56.500Z") / 1000;
    const seed = (id, event, { workflow = "code-package", label, runAt, eventsAt, result, resultAt, ownerFile, ownerPid, tail = "", isolated = false, repo = f.r }) => {
      const put = (name, contents, at) => {
        const file = path.join(home, "flows", id, name);
        fs.mkdirSync(path.dirname(file), { recursive: true });
        fs.writeFileSync(file, contents);
        if (at !== undefined) fs.utimesSync(file, at, at);
      };
      put("run.json", JSON.stringify({ runId: id, workflow, label, repo, inputs: { args: { isolated } } }), runAt);
      put("events.jsonl", (typeof event === "string" ? event : JSON.stringify(event)) + "\n" + tail, eventsAt);
      if (result !== undefined) put("result.json", JSON.stringify(result), resultAt);
      if (ownerFile) put(ownerFile, JSON.stringify({ pid: ownerPid }));
      return put;
    };
    seed("done", { kind: "finished", step: "result" }, {
      label: "approved fixture", runAt: newest - 20, eventsAt: newest - 10,
      result: { approved: true }, resultAt: newest,
    });
    seed("awaiting", {
      kind: "waiting", step: "review 1", decisions: ["Pick a boundary"], question: "Which boundary?",
      next: "Reply and resume this run.",
    }, { runAt: newest - 10, eventsAt: newest });
    const noLive = await caller(["wait", "--all"]);
    t.eq(noLive.code, 1, "wait --all keeps its error exit when no workers are live");
    t.ok(noLive.err.includes("No live runs to wait for.")
      && noLive.err.includes("1 runs need attention: zodchi flow attention"),
    "wait --all hints about attention even when no workers are live");
    seed("fresh", { kind: "intent", step: "write" }, {
      label: "live fixture", runAt: newest - 60, eventsAt: newest - 70,
      ownerFile: "lock/owner.json", ownerPid: process.pid, tail: '{"kind":',
    });
    seed("damaged", "{bad event", { label: "broken fixture", runAt: newest - 120, eventsAt: newest - 120 });
    const writeStale = seed("stale", { kind: "intent", step: "review 1" }, {
      runAt: old - 10, eventsAt: old, ownerFile: "worker.json", ownerPid: process.pid,
    });
    writeStale("worker.log", "Fresh worker output");
    seed("dead", { kind: "intent", step: "write" }, {
      runAt: leapDay - 10, eventsAt: leapDay, ownerFile: "worker.json", ownerPid: 2147483647,
    });
    seed("candidate", { kind: "finished", step: "result" }, {
      isolated: true, result: { approved: true }, runAt: newest - 5, eventsAt: newest - 5, resultAt: newest - 5,
    });
    seed("applied", [{ kind: "finished", step: "result" }, { kind: "application finished", result: { status: "applied" } }]
      .map(JSON.stringify).join("\n"), { isolated: true, result: { approved: true }, runAt: newest - 5, eventsAt: newest - 5, resultAt: newest - 5 });
    const attention = await caller(["attention", "--json"]);
    t.eq([attention.code, attention.json.map(row => [row.runId, row.kind])],
      [2, [["dead", "interrupted"], ["stale", "stale"], ["candidate", "candidate"], ["awaiting", "waiting"]]],
      "attention orders actionable and stale runs oldest first and excludes applied candidates");
    t.eq(["awaiting", "dead", "candidate"].map(id => attention.json.find(row => row.runId === id).commands), [
      ["zodchi flow reply awaiting --file <text>", "zodchi flow code-package --resume awaiting", "zodchi flow close awaiting --reason <text>"],
      ["zodchi flow code-package --resume dead", "zodchi flow close dead --reason <text>"],
      ["zodchi flow apply candidate"],
    ], "attention gives exact reply, resume, close and apply commands");

    const secondRepo = path.join(f.w.dir, "independent-checkout");
    gitOut(f.w.dir, ["clone", "--quiet", "--local", f.r, secondRepo]);
    t.eq(gitOut(secondRepo, ["rev-parse", "HEAD"]), f.base, "the independent checkout starts at the same commit");
    const worktree = path.join(f.w.dir, "linked-worktree");
    gitOut(f.r, ["worktree", "add", "--quiet", "--detach", worktree, f.base]);
    t.eq(gitOut(worktree, ["rev-parse", "HEAD"]), f.base, "the linked worktree starts at the same commit");
    const alias = path.join(f.w.dir, "worktree-alias");
    fs.symlinkSync(worktree, alias, process.platform === "win32" ? "junction" : "dir");
    seed("foreign", { kind: "intent", step: "write" }, {
      repo: secondRepo, runAt: newest, eventsAt: newest,
    });
    const waitingAt = newest - 8 * 86400;
    seed("old-waiting", { kind: "waiting", step: "write", question: "Still waiting?" }, {
      repo: worktree, runAt: waitingAt, eventsAt: waitingAt,
    });
    const scoped = ["--repo", alias];
    const scopedRuns = await caller(["runs", "--repo", `.${path.sep}${path.basename(alias)}`]);
    t.ok(scopedRuns.code === 0 && scopedRuns.json.some(row => row.runId === "old-waiting")
      && scopedRuns.json.some(row => row.runId === "fresh") && scopedRuns.json.every(row => row.runId !== "foreign"),
      "runs uses the common Git directory across the main checkout, linked worktree and relative alias");
    const foreignRuns = await caller(["runs", "--repo", secondRepo]);
    t.eq([foreignRuns.code, foreignRuns.json.map(row => row.runId)], [0, ["foreign"]],
      "an independent checkout of the same commit has its own runs");
    const scopedAttention = await caller(["attention", ...scoped, "--json"]);
    t.eq([scopedAttention.code, scopedAttention.json.map(row => row.runId)],
      [2, ["dead", "old-waiting", "stale", "candidate", "awaiting"]],
      "attention filters by repository and preserves oldest-first JSON ordering");
    const aged = scopedAttention.json.find(row => row.runId === "old-waiting");
    t.eq([Date.parse(aged.lastWriteAt), aged.ageDays, aged.old], [waitingAt * 1000, 8, true],
      "an eight-day-old waiting run stays visible and is marked old");
    t.ok(scopedAttention.json.filter(row => row.runId !== "old-waiting").every(row => row.old === false),
      "only old waiting runs get the old marker");
    const liveOnly = await caller(["runs", ...scoped, "--live"]);
    t.eq([liveOnly.code, liveOnly.json.map(row => row.runId)], [0, ["fresh", "stale"]], "runs --live includes only live workers");
    t.ok(liveOnly.err.includes("4 runs need attention: zodchi flow attention"),
      "runs --live counts only omitted attention rows from the selected repository");
    const scopedWait = await caller(["wait", "--all", ...scoped, "--timeout-min", "0"]);
    t.ok(scopedWait.code === 3 && scopedWait.err.includes("4 runs need attention: zodchi flow attention"),
      "wait --all scopes its attention hint to the selected repository");
    for (const args of [["runs", "--repo", f.w.dir], ["attention", "--repo", f.w.dir]]) {
      const result = await caller(args, { GIT_CEILING_DIRECTORIES: path.dirname(f.w.dir) });
      t.eq(result.code, 1, "a non-repository directory is a wrong call");
    }

    const runsText = await caller(["runs", ...scoped, "--live", "--short"]);
    const liveStatus = await caller(["status", "fresh", "--short"]);
    t.ok(runsText.code === 0 && runsText.out.trimEnd().split(/\r?\n/).length === 2
      && runsText.out.split(/\r?\n/)[0] === liveStatus.out.trimEnd()
      && runsText.out.includes("stale  code-package  running  review r1"),
      "runs --short uses the short status line for each selected run");
    const attentionText = await caller(["attention", ...scoped, "--short"]);
    const textLines = attentionText.out.trimEnd().split(/\r?\n/);
    const heading = textLines.indexOf("older than 7 days:");
    t.ok(attentionText.code === 2 && heading > 0 && textLines[0].startsWith("dead  code-package  interrupted  writer")
      && textLines[heading + 1].startsWith("old-waiting  code-package  waiting  writer")
      && textLines[heading + 1].includes("Still waiting?")
      && textLines[heading + 2] === "  zodchi flow reply old-waiting --file <text>",
      "attention --short puts old rows last, with the cause and indented commands");

    const ref = "refs/zodchi/integration/attention";
    const root = fs.realpathSync.native(f.r);
    const canonicalRoot = process.platform === "win32" && !root.startsWith("\\\\?\\")
      ? (root.startsWith("\\\\") ? "\\\\?\\UNC\\" + root.slice(2) : "\\\\?\\" + root)
      : root;
    const key = createHash("sha256").update(canonicalRoot + "\n" + ref).digest("hex");
    const integrationDir = path.join(home, "integrations", key);
    fs.mkdirSync(integrationDir, { recursive: true });
    const stateFile = path.join(integrationDir, "state.json");
    const item = { runId: "candidate", commit: f.base };
    const state = { reference: ref, base: f.base, tip: f.base, status: "green", integrated: [], pending: item };
    fs.writeFileSync(stateFile, JSON.stringify(state));
    const pendingAttention = await caller(["attention", ...scoped]);
    t.eq(pendingAttention.json.find(row => row.runId === "candidate")?.kind ?? null, "candidate",
      "a pending integration has not taken the candidate");
    gitOut(f.r, ["update-ref", ref, f.base]);
    fs.writeFileSync(stateFile, JSON.stringify({ ...state, integrated: [item], pending: null }));
    const integrated = await caller(["attention", ...scoped]);
    const integratedRows = integrated.json.filter(row => row.runId === "candidate");
    t.eq(integratedRows.map(row => [row.kind, row.cause, row.commands]),
      [["integrated", "Integrated into " + ref + ", awaiting landing", ["zodchi flow land " + ref]]],
      "a recorded integration replaces apply with a single landing action");
    const land = await caller(["land", ref], {}, f.r);
    t.eq([land.code, land.json?.status], [0, "landed"], "land records a successful fast-forward");
    const afterLanding = await caller(["attention", ...scoped]);
    t.ok(afterLanding.json.every(row => row.runId !== "candidate"), "the landed candidate leaves the queue");
    for (const id of ["foreign", "old-waiting"]) {
      fs.rmSync(path.join(home, "flows", id), { recursive: true });
    }
    fs.rmSync(path.join(home, "flows", "candidate"), { recursive: true });
    fs.rmSync(path.join(home, "flows", "applied"), { recursive: true });

    const snapshot = () => [homeState(home), homeState(f.w.home)];
    const before = snapshot();
    const beforeList = Date.now() / 1000;
    const listed = await caller(["runs"]);
    const afterList = Date.now() / 1000;
    t.eq(listed.code, 0, "a damaged journal does not fail runs");
    t.ok(Array.isArray(listed.json), "runs prints one JSON array");
    const fields = (row) => [row.runId, row.workflow, row.label, row.status, row.step, row.live, row.waiting, row.stale];
    t.eq(listed.json.map(fields), [
      ["awaiting", "code-package", null, "waiting", "review 1", false, "decision", false],
      ["done", "code-package", "approved fixture", "finished", "result", false, null, false],
      ["fresh", "code-package", "live fixture", "running", "write", true, null, false],
      ["damaged", "code-package", "broken fixture", null, null, false, null, false],
      ["stale", "code-package", null, "running", "review 1", true, null, true],
      ["dead", "code-package", null, "interrupted", "write", false, null, false],
    ], "runs reports the journal status and liveness in newest-first order with ties broken by run ID");
    const expectedTimes = [newest, newest, newest - 60, newest - 120, old, leapDay];
    for (const [i, row] of listed.json.entries()) {
      const time = expectedTimes[i];
      t.ok(row.lastWriteAt.endsWith("Z") && Date.parse(row.lastWriteAt) === time * 1000,
        row.runId + " has the UTC timestamp of its newest journal file");
      t.ok(Number.isInteger(row.secondsSinceLastWrite) && row.secondsSinceLastWrite >= Math.floor(beforeList - time)
        && row.secondsSinceLastWrite <= Math.floor(afterList - time), row.runId + " reports the whole-second age of that file");
    }
    t.ok(listed.json[3].error?.includes("broken at line 1") && listed.json.every((row, i) => i === 3 || row.error === null),
      "only the damaged journal gets an error, and the incomplete write on the live run is ignored");
    const active = await caller(["runs", "--active"]);
    t.eq([active.code, active.json.map(fields)], [0, [0, 2, 4].map((i) => fields(listed.json[i]))],
      "runs --active includes live and waiting runs in the same order");
    t.ok(active.err.includes("1 runs need attention: zodchi flow attention"), "runs --active hints about the omitted interrupted run");
    t.eq(snapshot(), before, "runs leaves all file hashes and mtimes in the fixture homes unchanged");

    const done = await caller(["wait", "fresh", "done"]);
    t.eq([done.code, done.json], [0, {
      runId: "done", workflow: "code-package", label: "approved fixture", status: "finished", step: "result", waiting: null,
    }], "wait returns immediately for an approved run even when another named run is live");
    const waiting = await caller(["wait", "awaiting"]);
    t.eq([waiting.code, waiting.json], [2, {
      runId: "awaiting", workflow: "code-package", label: null, status: "waiting", step: "review 1", waiting: "decision",
      question: "Which boundary?", next: "Reply and resume this run.",
    }], "wait immediately reports the owner decision and the recorded next action");
    t.ok(waiting.err.includes("2 runs need attention: zodchi flow attention"), "wait hints about other attention items");
    const dead = await caller(["wait", "dead"]);
    t.eq([dead.code, dead.json?.status], [2, "interrupted"], "a dead worker is an immediate unapproved end");
    const started = performance.now();
    const timeout = await caller(["wait", "--all", "--timeout-min", "0.05"]);
    t.eq([timeout.code, timeout.json?.runs?.map((row) => [row.runId, row.status])],
      [3, [["fresh", "running"], ["stale", "running"]]], "a fractional timeout returns current rows for all initially live runs");
    t.ok(performance.now() - started >= 2900, "wait lets the three-second timeout elapse");
    for (const args of [
      ["runs", "--active", "extra"], ["runs", "--args"], ["wait", "unknown-run"],
      ["wait", "done", "extra"], ["wait", "--all", "done"], ["wait", "done", "--timeout-min", "NaN"],
    ]) {
      t.eq((await caller(args)).code, 1, args.join(" ") + " is a wrong call");
    }
    t.eq(snapshot(), before, "wait also leaves the fixture homes unchanged");

    seed("finished-live-owner", { kind: "finished", step: "result" }, {
      result: { approved: true }, ownerFile: "worker.json", ownerPid: process.pid,
    });
    seed("closed-live-owner", [
      { kind: "waiting", step: "write", question: "Which boundary?" },
      { kind: "closed", step: "write" },
      { kind: "finished", verdict: "closed" },
    ].map((event) => JSON.stringify(event)).join("\n"), {
      result: { verdict: "closed" }, ownerFile: "worker.json", ownerPid: process.pid,
    });
    const terminalRows = await caller(["runs"]);
    t.eq(["closed-live-owner", "finished-live-owner"].map((id) => {
      const row = terminalRows.json.find((item) => item.runId === id);
      return [row?.status, row?.live];
    }), [["closed", true], ["finished", true]], "runs retains terminal rows even with a live-looking owner");
    const activeAfterTerminal = await caller(["runs", "--active"]);
    const activeIds = activeAfterTerminal.json.map((row) => row.runId);
    t.ok(activeAfterTerminal.code === 0 && activeIds.includes("awaiting") && activeIds.includes("fresh")
      && !activeIds.includes("closed-live-owner") && !activeIds.includes("finished-live-owner"),
      "runs --active keeps waiting and live runs but excludes closed and finished runs with live-looking owners");

    const finished = { kind: "finished", step: "result" };
    for (const [workflow, result] of [
      ["candidate-acceptance", { verdict: "pass" }],
      ["ops-script", { ready: true }],
      ["voiceover", { status: "rendered" }],
      ["youtube-publish", { verdict: "private_verified" }],
    ]) {
      seed(workflow, finished, { workflow, result });
      const success = await caller(["wait", workflow]);
      t.eq([success.code, success.json?.status], [0, "finished"], workflow + " reports its recorded success");
    }
    seed("changes", finished, { result: { verdict: "changes_requested", next: "Resolve the findings." } });
    const changes = await caller(["wait", "changes"]);
    t.eq([changes.code, changes.json?.status, changes.json?.next],
      [2, "finished", "Resolve the findings."], "wait reports a finished but unapproved result and its next action");

    const opsId = "ops-to-close";
    seed(opsId, { kind: "waiting", step: "dry 0" }, {
      workflow: "ops-script", ownerFile: "lock/owner.json", ownerPid: 2147483647,
    });
    const cut = await caller(["cancel", opsId, "--reason", "The operator withdrew the request."], {
      ZODCHI_FLOW_CUT: "flow close claim",
    });
    t.eq(cut.code, 75, "cancel on an inactive run starts closure and can be interrupted");
    const recovered = await caller(["ops-script", "--resume", opsId, "--detach"]);
    t.eq([recovered.code, recovered.json?.verdict, recovered.json?.stoppedAt, recovered.json?.reason],
      [2, "closed", "dry 0", "The operator withdrew the request."], "resume completes closure before loading workflow inputs");
    t.ok(!fs.existsSync(path.join(home, "flows", opsId, "lock")), "a closed workflow releases its own run lock");
    const opsWait = await caller(["wait", opsId]);
    t.eq([opsWait.code, opsWait.json?.status], [2, "closed"], "wait reports closure as an unapproved end");

    const receiptId = "receipt-stop";
    const at = "2026-11-28T00:00:00.000Z";
    const putReceipt = seed(receiptId, { kind: "intent", step: "write", seq: 1, at }, {
      ownerFile: "worker.json", ownerPid: process.pid,
    });
    const watchReceipt = (...flags) => caller(["wait", receiptId, "--on", "stage", "--timeout-min", "0", "--json", ...flags]);
    const beforeStop = await watchReceipt("--after", "start");
    t.eq([beforeStop.code, beforeStop.json?.events?.map((event) => [event.kind, event.seq]) ?? null],
      [0, [["stage", 1]]], "the live run delivers its writer stage");
    putReceipt("worker-result.json", JSON.stringify({ status: "stopped", stoppedAt: "worker" }), Date.parse(at) / 1000 + 1);
    const liveWithReceipt = await watchReceipt("--after", beforeStop.json.cursor);
    t.eq([liveWithReceipt.code, liveWithReceipt.json?.cursor ?? null], [3, beforeStop.json.cursor],
      "a worker receipt does not report a stop while the owner is live");
    putReceipt("worker.json", JSON.stringify({ pid: 2147483647 }));
    const receiptState = snapshot();
    const expectedStop = { runId: receiptId, seq: 1, at, workflow: "code-package", label: null, kind: "stopped",
      stage: "writer", round: 0, attempt: 1, stoppedAt: "worker" };
    const stoppedNow = await watchReceipt();
    t.eq([stoppedNow.code, stoppedNow.json?.events ?? null], [2, [expectedStop]],
      "an initial wait sees a receipt-backed stop without a stop record");
    t.eq(stoppedNow.out, JSON.stringify({
      schemaVersion: 1, status: "changed", events: [expectedStop], cursor: stoppedNow.json.cursor,
    }, null, 2) + "\n", "the JSON watcher preserves the receipt event's byte layout");
    const stoppedAfterStage = await watchReceipt("--after", beforeStop.json.cursor);
    t.eq([stoppedAfterStage.code, stoppedAfterStage.json?.events ?? null], [2, [expectedStop]],
      "a saved stage cursor still sees the receipt-backed stop at the same sequence");
    const caughtUp = await watchReceipt("--after", stoppedAfterStage.json.cursor);
    t.eq([caughtUp.code, caughtUp.json], [3, {
      schemaVersion: 1, status: "timeout", events: [], cursor: stoppedAfterStage.json.cursor,
    }], "the cursor delivers the receipt-backed stop once");
    t.eq(snapshot(), receiptState, "watching a receipt-backed stop leaves the fixture home unchanged");

    const legacy = seed("legacy-stop", { kind: "intent", step: "write" }, { runAt: old, eventsAt: old });
    legacy("worker-result.json", JSON.stringify({ status: "stopped", stoppedAt: "worker", next: "Legacy worker advice." }), old + 1);
    const shortLegacy = await caller(["status", "legacy-stop", "--short", "--json"]);
    t.eq([shortLegacy.code, shortLegacy.json?.run?.state, shortLegacy.json?.run?.stop?.next],
      [0, "stopped", "Legacy worker advice."], "a legacy receipt newer than its journal still supplies stop details");
    legacy("events.jsonl", [
      { kind: "intent", step: "write" },
      { kind: "stop", step: "write", stoppedAt: "fixture stop", next: "Use the latest journal advice." },
    ].map(JSON.stringify).join("\n") + "\n", old + 2);
    const legacyBefore = snapshot();
    const updatedLegacy = await caller(["status", "legacy-stop", "--short", "--json"]);
    t.eq([updatedLegacy.code, updatedLegacy.json?.run?.stop?.stoppedAt, updatedLegacy.json?.run?.stop?.next],
      [0, "fixture stop", "Use the latest journal advice."], "a legacy stop uses its newer journal when the receipt is stale");
    t.eq(snapshot(), legacyBefore, "short status leaves the legacy journal unchanged");
  }

  function holdTurnCompletion(t, f) {
    const release = path.join(f.w.dir, "release-held-writer");
    const wrapper = path.join(f.w.dir, "hold-writer.mjs");
    fs.writeFileSync(wrapper, `
      import fs from "node:fs";
      const release = ${JSON.stringify(release)};
      const write = process.stdout.write.bind(process.stdout);
      process.stdout.write = (line, ...args) => {
        if (!String(line).includes('"method":"turn/completed"') || fs.existsSync(release)) {
          return write(line, ...args);
        }
        const poll = setInterval(() => {
          if (fs.existsSync(release)) {
            clearInterval(poll);
            write(line, ...args);
          }
        }, 25);
        return true;
      };
      await import(${JSON.stringify(pathToFileURL(f.w.env.ZODCHI_CODEX_BIN).href)});
    `);
    f.w.env.ZODCHI_CODEX_BIN = wrapper;
    const releaseTurn = () => fs.writeFileSync(release, "");
    t.cleanups.push(releaseTurn);
    return releaseTurn;
  }

  async function checkRemarkDuringWrite(t, { failReview = false } = {}) {
    const f = flowWorld(t, failReview ? "flow-worker-remark-rerun" : "flow-worker-live-remark");
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    const review = f.review("changes_requested", [f.finding("F1")]);
    f.answer("review 1", failReview ? { flowError: { message: "Fixture review failed." } } : review);
    f.answer("close 1", f.patch([f.modify("src/math.mjs", FIXED, `// Keep values in range.\n${FIXED}`)]));
    f.answer("review 2", f.review("approved"));
    const releaseTurn = holdTurnCompletion(t, f);
    const owner = (...args) => zodchi(t, f.w, ["flow", ...args], { cwd: f.r, env: f.w.env });
    const started = await f.flow(["--args", f.args({ rounds: 2 }), "--detach"]);
    t.eq([started.code, started.json?.status], [0, "submitted"], "the fake writer runs in the detached worker");
    const id = started.json.runId;
    await t.until("the fake writer has started its held turn", () => f.steps().includes("write"));
    const message = "Check the upper bound before approving.";
    const file = path.join(f.w.dir, "remark.txt");
    fs.writeFileSync(file, message);
    let remarkId;
    try {
      const remark = await owner("remark", id, "--file", file);
      t.eq([remark.code, remark.json?.step, remark.json?.afterStep], [0, "next model step", "write"],
        "remark explains that delivery follows the active writer turn");
      remarkId = remark.json.remarkId;
      const status = await owner("status", id);
      t.eq([status.code, status.json?.status, status.json?.pendingRemarks?.map(row => [row.remarkId, row.text])],
        [0, "running", [[remarkId, message]]], "status lists the remark while the writer is still running");
    } finally {
      releaseTurn();
    }
    const waited = await owner("wait", id, "--timeout-min", "0.5");
    if (failReview) {
      t.eq([waited.code, waited.json?.status], [2, "stopped"], "the failed review leaves a resumable stop");
      const stopped = await owner("status", id);
      t.eq([stopped.code, stopped.json?.stoppedAt, stopped.json?.pendingRemarks?.map(row => [row.remarkId, row.text])],
        [0, "gateway failed at review 1", [[remarkId, message]]], "status keeps the remark pending after the gateway failure");
      f.answer("review 1", review);
      const rerun = await f.flow(["--resume", id, "--rerun", "review 1"]);
      t.eq([rerun.code, rerun.json?.approved], [0, true], "the rerun completes the package");
    } else {
      t.eq([waited.code, waited.json?.status], [0, "finished"], "the package completes after the fake writer is released");
    }
    const turns = fs.readFileSync(path.join(f.w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    const reviewTurns = failReview ? [["review 1", 1], ["review 1", 1]] : [["review 1", 1]];
    t.eq(turns.map(turn => [turn.step, turn.prompt.split(message).length - 1]),
      [["write", 0], ...reviewTurns, ["close 1", 0], ["review 2", 0]],
      failReview ? "the failed review and its rerun each receive the remark once" : "exactly the next model step receives the remark once");
    t.eq((await owner("status", id)).json?.pendingRemarks ?? [], [], "status clears the delivered remark");
  }

  async function checkCloseAfterFileIntent(t) {
    for (const [cut, step] of [["apply write", "apply write"], ["index 1", "commit 1"]]) {
      const f = flowWorld(t, `flow-worker-close-${cut.replaceAll(" ", "-")}`);
      f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
      const interrupted = await f.flow(["--args", f.args()], { ZODCHI_FLOW_CUT: cut });
      t.eq(interrupted.code, 75, `the worker was cut at ${cut}`);
      const [id] = fs.readdirSync(path.join(f.w.zhome, "flows"));
      const closed = await zodchi(t, f.w, ["flow", "close", id, "--reason", "The owner ended the interrupted run."], { cwd: f.r, env: f.w.env });
      t.eq([closed.code, closed.json?.verdict, closed.json?.unknownOutcome, closed.json?.unknownOutcomeFiles],
        [0, "closed", step, ["src/math.mjs"]], `close reports the step and paths with an unsettled ${cut} intent`);
      t.eq([f.commits(), f.steps(), f.claim()?.status], [[], ["write"], "closed"], "closing leaves the file effects as recorded and makes no new call");
    }
  }

  scenario("flow-worker-reattach", "a detached flow keeps one run and a second caller can inspect and resume it", async (t) => {
    const f = flowWorld(t, "flow-worker-reattach");
    await checkJournalReaders(t, f);
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const gate = path.join(f.w.dir, "worker-gate.mjs");
    const ready = path.join(f.w.dir, "worker-ready");
    const release = path.join(f.w.dir, "worker-release");
    fs.writeFileSync(gate, [
      'import fs from "node:fs";',
      'import { setTimeout as pause } from "node:timers/promises";',
      "const deadline = Date.now() + 30000;",
      "fs.writeFileSync(" + JSON.stringify(ready) + ', "");',
      "while (!fs.existsSync(" + JSON.stringify(release) + ")) {",
      '  if (Date.now() >= deadline) throw new Error("Worker fixture was not released");',
      "  await pause(25);",
      "}",
    ].join("\n"));
    t.cleanups.push(() => fs.writeFileSync(release, ""));
    const gateArg = "'" + gate.replace(/\\/g, "/").replaceAll("'", "'\\''") + "'";
    const start = await f.flow(["--args", f.args({
      verify: ["node smoke.mjs", "node " + gateArg],
    }), "--detach"]);
    t.eq([start.code, start.json.status], [0, "submitted"], "the caller leaves after collecting the run ID");
    const id = start.json.runId;
    const fromAnotherDirectory = (args, options = {}) => zodchi(t, f.w, ["flow", ...args], { cwd: f.w.dir, ...options });
    const attach = await fromAnotherDirectory(["code-package", "--resume", id]);
    t.eq(attach.json.runId, id, "the second caller attaches to the same run");
    const limit = Date.now() + 30000;
    await t.until("the detached worker reached the held verification", () => fs.existsSync(ready), limit - Date.now());
    const journal = path.join(f.w.zhome, "flows", id);
    const liveState = () => [fs.readdirSync(journal).sort(), fs.readFileSync(path.join(journal, "events.jsonl"), "utf8"), f.claim(), f.steps()];
    const beforeClose = liveState();
    const refused = await fromAnotherDirectory(["close", id, "--reason", "The reader tried to close a live run."]);
    t.ok(refused.code === 1 && refused.err.includes(`pid ${start.json.pid}`) && refused.err.includes("flow cancel"),
      "close refuses a live run and names its worker and the cancel command");
    t.eq(liveState(), beforeClose, "refusing to close a live run leaves its journal, claim and model calls alone");
    const watchStages = (cursor, ...flags) => fromAnotherDirectory([
      "wait", id, "--on", "stage", "--after", cursor, "--timeout-min", "0", ...flags,
    ]);
    const firstStages = await watchStages("start", "--json");
    t.eq([firstStages.code, firstStages.json?.schemaVersion ?? null, firstStages.json?.status ?? null], [0, 1, "changed"],
      "the stage wait can replay while a detached worker is still running");
    const stageRows = (result) => result.events.map((event) => [event.kind, event.stage ?? null, event.previousStage ?? null]);
    t.eq(stageRows(firstStages.json), [["stage", "writer", null], ["stage", "checks", "writer"]],
      "writer and checks are reported in order while verification is held");
    const replayText = await watchStages("start");
    const textCursor = replayText.out.trimEnd().split(/\r?\n/).at(-1);
    t.eq([replayText.code, textCursor], [0, `cursor: ${firstStages.json.cursor}`],
      "text replay ends with the same cursor as JSON replay");
    t.ok(replayText.out.includes("writer → checks r1"), "text replay names the stage transition");
    const caughtUp = await watchStages(textCursor.slice("cursor: ".length), "--json");
    t.eq([caughtUp.code, caughtUp.json], [3, {
      schemaVersion: 1, status: "timeout", events: [], cursor: firstStages.json.cursor,
    }], "the cursor from text continues the wait and stays unchanged at timeout");
    const timeoutText = await watchStages(caughtUp.json.cursor);
    t.eq([timeoutText.code, timeoutText.out], [3, `timeout\ncursor: ${caughtUp.json.cursor}\n`],
      "text timeout prints the timeout and cursor");
    const assertShort = async (state, stage, outcome = "") => {
      const text = await fromAnotherDirectory(["status", id, "--short"]);
      const snapshot = await fromAnotherDirectory(["status", id, "--short", "--json"]);
      const run = snapshot.json?.run;
      const [, , , stateColumn, stageColumn, ...rest] = text.out.split(/\r?\n/, 1)[0].split("  ");
      t.eq([text.code, snapshot.code, snapshot.json?.schemaVersion ?? null, run?.state ?? null, run?.stage ?? null],
        [0, 0, 1, state, stage], "short status reports the expected state and stage");
      t.ok(text.out.startsWith(`clamp  ${id}  code-package  `) &&
        stateColumn === state + (outcome ? ` · ${outcome}` : "") &&
        stageColumn?.startsWith(`${run?.stage} r1`) && /^\d{2,}m\d{2}s$/.test(rest.at(-2)) &&
        rest.at(-1) === `#${run?.seq}`, "short text matches the snapshot's stage and journal sequence");
    };
    await assertShort("running", "checks");
    t.eq(liveState(), beforeClose, "stage waits leave the held journal, claim and model calls alone");
    const remaining = Math.max(1, limit - Date.now());
    const waiting = fromAnotherDirectory(["wait", id, "--timeout-min", "0.5"], { timeoutMs: remaining });
    const [held, pending] = await Promise.all([
      fromAnotherDirectory(["runs", "--active"], { timeoutMs: remaining }),
      Promise.race([waiting.then(() => false), pause(250, true)]),
    ]);
    t.eq([held.code, held.json.map((row) => [row.runId, row.label, row.status])], [0, [[id, "clamp", "running"]]],
      "the detached worker is live and has its code-package label before verification is released");
    t.ok(pending, "wait stays pending while the worker is held");
    fs.writeFileSync(release, "");
    const waited = await waiting;
    t.eq([waited.code, waited.json?.runId, waited.json?.label, waited.json?.status], [0, id, "clamp", "finished"],
      "wait returns when the detached worker finishes the same run");
    const inspected = await fromAnotherDirectory(["status", id]);
    const final = inspected.json?.status === "finished" ? inspected.json.result : null;
    t.eq([final?.approved, f.claim().status, f.commits().length, f.steps()],
      [true, "done", 1, ["write", "review 1"]], "detached execution, inspection and resume do not duplicate effects");
    await t.until("the finished worker has published its final receipt", () => fs.existsSync(path.join(journal, "worker-result.json")));
    const beforeFinished = [homeState(journal), f.claim(), f.steps()];
    const handoff = await fromAnotherDirectory(["status", id, "--handoff"]);
    await assertShort("finished", "review", "approved");
    const handoffText = await fromAnotherDirectory(["status", id, "--handoff", "--text"]);
    t.ok(handoffText.code === 0 && handoffText.out.startsWith(`clamp  ${id}  code-package  finished · approved`),
      "the plain handoff is available separately");
    const statusAgain = await fromAnotherDirectory(["status", id]);
    const handoffAgain = await fromAnotherDirectory(["status", id, "--handoff"]);
    t.eq([statusAgain.out, handoffAgain.out], [inspected.out, handoff.out],
      "requesting the new forms preserves every byte of status and handoff JSON");
    const lastStages = await fromAnotherDirectory([
      "wait", "--all", "--on", "stage", "--after", firstStages.json.cursor, "--timeout-min", "0", "--json",
    ]);
    t.eq([lastStages.code, lastStages.json?.status ?? null], [0, "changed"], "a cursor still sees a detached run after its worker exits");
    t.eq(stageRows(lastStages.json), [["stage", "review", "checks"], ["finished", "review", null]],
      "review and finish both come back even when they were recorded between calls");
    t.eq(lastStages.json.events[1].outcome, "approved", "the finish carries the review verdict");
    const watched = [...firstStages.json.events, ...lastStages.json.events];
    const recorded = fs.readFileSync(path.join(journal, "events.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    t.ok(watched.every((event, index) => event.runId === id && event.label === "clamp" && event.workflow === "code-package"
      && Number.isInteger(event.seq) && event.seq > (watched[index - 1]?.seq ?? 0)
      && event.at === recorded.find((record) => record.seq === event.seq)?.at),
      "stage events have strictly increasing journal sequences and their recorded times");
    const fullReplay = await watchStages("start", "--json");
    t.eq([fullReplay.code, fullReplay.json], [0, {
      schemaVersion: 1, status: "changed", events: watched, cursor: lastStages.json.cursor,
    }], "following the cursor delivers the same JSON events as an uninterrupted JSON replay");
    const complete = await watchStages(lastStages.json.cursor);
    t.ok(complete.code === 1 && complete.err.includes("All selected runs have finished"), "a delivered finish ends later waits");
    const damagedCursor = await watchStages(lastStages.json.cursor + ".");
    t.ok(damagedCursor.code === 1 && damagedCursor.err.includes("Invalid stage cursor"), "a damaged cursor is a wrong call");
    t.eq([homeState(journal), f.claim(), f.steps()], beforeFinished, "replaying the finished run leaves its journal unchanged");
    for (const command of ["close", "cancel"]) {
      const ended = await fromAnotherDirectory([command, id, "--reason", "Already reviewed."]);
      t.ok(ended.code === 1 && ended.err.includes(`run ${id} has finished`), `${command} refuses a finished run`);
    }
    t.eq([homeState(journal), f.claim(), f.steps()], beforeFinished, "both refusals leave the finished run unchanged");

    const heldReview = flowWorld(t, "flow-worker-cancel");
    // The isolated checkout must preserve the LF bytes used to hash the fake patches.
    gitOut(heldReview.r, ["config", "core.autocrlf", "false"]);
    heldReview.answer("write", heldReview.patch([heldReview.modify("src/math.mjs", STUB, FIXED)]));
    heldReview.answer("review 1", { flowHang: true });
    const reviewRelease = path.join(heldReview.w.dir, "release-held-review");
    const wrapper = path.join(heldReview.w.dir, "hold-review.mjs");
    fs.writeFileSync(wrapper, `
      import fs from "node:fs";
      setInterval(() => { if (fs.existsSync(${JSON.stringify(reviewRelease)})) process.exit(1); }, 25).unref();
      await import(${JSON.stringify(pathToFileURL(heldReview.w.env.ZODCHI_CODEX_BIN).href)});
    `);
    heldReview.w.env.ZODCHI_CODEX_BIN = wrapper;
    t.cleanups.push(() => fs.writeFileSync(reviewRelease, ""));
    const started = await heldReview.flow(["--args", heldReview.args({ isolated: true }), "--detach"]);
    t.eq([started.code, started.json?.status], [0, "submitted"], "the review can run detached");
    const cancelledId = started.json.runId;
    const cancelledJournal = path.join(heldReview.w.zhome, "flows", cancelledId);
    const file = (name) => path.join(cancelledJournal, name);
    const events = () => fs.readFileSync(file("events.jsonl"), "utf8").split("\n").slice(0, -1).filter(Boolean).map(JSON.parse);
    await t.until("the held review turn started and its submission was recorded", () => heldReview.steps().includes("review 1")
      && events().some((event) => event.kind === "submitted" && event.step === "review 1"));
    const candidateRef = `refs/zodchi/candidates/${cancelledId}/1`;
    const candidate = gitOut(heldReview.r, ["rev-parse", candidateRef]);
    t.ok(/^[0-9a-f]{40}$/.test(candidate), "the isolated review has a retained candidate before cancellation");
    const cancel = (args, options = {}) => zodchi(t, heldReview.w, ["flow", ...args], {
      cwd: heldReview.w.dir, timeoutMs: 10000, ...options,
    });
    const reason = "The owner withdrew the review.";
    const requestedOnly = await cancel(["cancel", cancelledId, "--reason", reason], {
      env: { ...heldReview.w.env, ZODCHI_FLOW_CUT: "flow cancel request" },
    });
    const pendingRequest = JSON.parse(fs.readFileSync(file("shutdown-request.json"), "utf8"));
    t.eq([requestedOnly.code, pendingRequest.kind, pendingRequest.pid, pendingRequest.reason, heldReview.claim()?.status],
      [75, "cancel requested", started.json.pid, reason, "open"], "the cancellation event is durable before the worker is signalled");
    const stillRunning = await cancel(["status", cancelledId]);
    t.eq(stillRunning.json?.status, "running", "a cut before signalling leaves the worker live");
    const cancelStarted = performance.now();
    const cancelled = await cancel(["cancel", cancelledId, "--reason", reason], { timeoutMs: 65000 });
    t.eq([cancelled.code, cancelled.json?.verdict, cancelled.json?.reason, cancelled.json?.stoppedAt, cancelled.json?.unknownOutcome],
      [0, "closed", reason, "review 1", "review 1"], "cancel reports the in-flight review as an unknown outcome");
    t.ok(performance.now() - cancelStarted < 60000, "cancel completes within the worker wait limit");
    const workerExited = () => {
      const pid = started.json.pid;
      try {
        process.kill(pid, 0);
        if (process.platform === "linux") {
          const stat = fs.readFileSync(`/proc/${pid}/stat`, "utf8");
          return stat[stat.lastIndexOf(") ") + 2] === "Z";
        }
        return false;
      } catch (error) {
        return error.code === "ESRCH" || error.code === "ENOENT";
      }
    };
    t.ok(workerExited() && !fs.existsSync(file("lock")), "cancel waits for the worker to exit and releases its lock");
    t.eq([heldReview.claim()?.status, JSON.parse(fs.readFileSync(file("result.json"), "utf8"))],
      ["closed", cancelled.json], "cancel closes the claim and saves the returned result");
    const history = events();
    const requested = history.find((event) => event.kind === "cancel requested");
    const closed = history.find((event) => event.kind === "closed");
    t.ok(requested?.reason === reason && requested.pid === started.json.pid && requested.requestedAt === pendingRequest.at
      && requested.seq < closed?.seq,
      "the cancellation request identifies the worker before the closing event");
    const continued = await cancel(["code-package", "--resume", cancelledId, "--detach"]);
    t.eq([continued.code, continued.json, heldReview.steps()], [2, cancelled.json, ["write", "review 1"]],
      "resume returns the saved unknown outcome without retrying the review");
    const retry = await cancel(["code-package", "--resume", cancelledId, "--rerun", "review 1"]);
    t.eq([retry.code, heldReview.steps()], [1, ["write", "review 1"]], "an explicit rerun cannot repeat a closed review");
    const applied = await cancel(["apply", cancelledId]);
    t.eq([applied.code, applied.json?.status, gitOut(heldReview.r, ["rev-parse", candidateRef]), heldReview.commits()],
      [2, "blocked", candidate, []], "a cancelled isolated candidate stays available and cannot be applied");
    t.eq(cancelled.json?.candidate?.ref, candidateRef, "cancel records the retained candidate even without a saved result");
    await checkRemarkDuringWrite(t);
    await checkRemarkDuringWrite(t, { failReview: true });
    await checkCloseAfterFileIntent(t);
  });

  scenario("flow-owner-reply", "the run waits for an answer, scrubs owner inputs before saving them and resumes the same claim", async (t) => {
    const f = flowWorld(t, "flow-owner-reply");
    f.answer("write", { ...f.patch([]), status: "blocked", questions: ["Which boundary applies?"] });
    const first = await f.flow(["--args", f.args()]);
    const id = first.json.runId;
    t.eq([first.code, first.json.status, f.claim().status], [2, "waiting", "open"], "the decision preserves the run and claim");
    const caller = (args) => zodchi(t, f.w, ["flow", ...args], { cwd: f.w.dir, env: f.w.env });
    const inspected = await caller(["status", id]);
    t.eq(inspected.json.status, "waiting", "the second caller can see the decision");
    const wait = await zodchi(t, f.w, ["flow", "wait", id], { cwd: f.w.dir, timeoutMs: 10000 });
    t.eq([wait.code, wait.json?.runId, wait.json?.status, wait.json?.waiting, wait.json?.question],
      [2, id, "waiting", "question", inspected.json.question], "wait immediately returns the owner's free-form question");
    await caller(["code-package", "--resume", id]);
    t.eq(f.steps(), ["write"], "resume before an answer spends no second turn");
    const privateWord = "SampleSensitiveName";
    const input = path.join(f.w.dir, "input.txt");
    fs.writeFileSync(path.join(f.w.zhome, "private-words.txt"), privateWord + "\n");
    const fixturePayload = "LOCAL_FIXTURE_VALUE";
    const boundary = (tag) => "-----" + tag + " TEST PRIVATE KEY-----";
    const block = [boundary("BEGIN"), fixturePayload, boundary("END")].join("\n");
    fs.writeFileSync(input, "Keep the output integer.\n" + privateWord + "\n" + block);
    const remark = await caller(["remark", id, "--file", input]);
    t.eq([remark.code, remark.json.status], [0, "recorded"], "the steering remark is accepted");
    const persisted = fs.readFileSync(path.join(f.w.zhome, "flows", id, "remarks", remark.json.remarkId + ".json"), "utf8");
    t.ok(!persisted.includes(fixturePayload), "a multiline private key shaped block is scrubbed before persistence");
    fs.writeFileSync(input, "Use the limits from the brief.");
    const reply = await caller(["reply", id, "--file", input]);
    t.eq([reply.code, reply.json.status], [0, "ready"], "the owner explicitly answers");
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const result = await caller(["code-package", "--resume", id]);
    t.eq([result.code, result.json.runId, result.json.verdict, f.claim().status, f.steps()],
      [0, id, "approved", "done", ["write", "write", "review 1"]], "the explicit continuation finishes under the original run ID");
    const next = fs.readFileSync(path.join(f.w.zhome, "flows", id, "requests", `flow-${id}-write-a2.json`), "utf8");
    t.ok(next.includes("Keep the output integer.") && next.includes("Use the limits from the brief.")
      && next.includes("[private text removed]") && !next.includes(privateWord), "the next prompt includes only scrubbed owner input");

    gitOut(f.r, ["config", "core.autocrlf", "false"]);
    f.answer("write", f.patch([f.modify("src/math.mjs", FIXED, `// Keep the clamp in range.\n${FIXED}`)]));
    f.answer("review 1", f.review("changes_requested", [f.finding("F1")]));
    f.answer("close 1", { ...f.patch([]), status: "blocked", questions: ["Should the comment name the limits?"] });
    const waiting = await f.flow(["--args", f.args({ isolated: true, rounds: 2 })]);
    const waitingId = waiting.json.runId;
    t.eq([waiting.code, waiting.json?.status, f.claim()?.status, waiting.json?.openFindings?.length],
      [2, "waiting", "open", 1], "the second run waits for the owner with an open review finding");
    const waitingJournal = path.join(f.w.zhome, "flows", waitingId);
    const earlier = homeState(path.join(f.w.zhome, "flows", id));
    const before = [homeState(waitingJournal), f.claim(), f.steps()];
    for (const args of [["close", waitingId], ["cancel", waitingId], ["close", waitingId, "--reason", "x".repeat(501)]]) {
      t.eq((await caller(args)).code, 1, `${args[0]} rejects a missing or oversized reason`);
    }
    t.eq([homeState(waitingJournal), f.claim(), f.steps()], before, "invalid reasons leave the waiting run unchanged");
    fs.mkdirSync(path.join(waitingJournal, "tmp"), { recursive: true });
    const raw = `The owner deferred the change.\n${privateWord}`;
    const savedReason = "The owner deferred the change.\n[private text removed]";
    const closed = await caller(["close", waitingId, "--reason", raw]);
    const saved = JSON.parse(fs.readFileSync(path.join(waitingJournal, "result.json"), "utf8"));
    t.eq([closed.code, closed.json, saved.verdict, saved.reason, saved.stoppedAt, saved.openFindings, f.claim()?.status],
      [0, saved, "closed", savedReason, "close 1", waiting.json.openFindings, "closed"],
      "close preserves the stopped step and open findings and closes the claim with the screened reason");
    t.eq(saved.candidate, waiting.json.candidate, "close recovers the newest retained candidate from its ref");
    const eventsText = fs.readFileSync(path.join(waitingJournal, "events.jsonl"), "utf8");
    const history = eventsText.trimEnd().split("\n").map(JSON.parse);
    const closing = history.find((event) => event.kind === "closed");
    t.ok(!eventsText.includes(privateWord) && closing?.reason === savedReason && Number.isFinite(Date.parse(closing?.at)),
      "the closed event has a timestamp and records only screened text");
    t.ok(!fs.existsSync(path.join(waitingJournal, "tmp")), "close runs the normal post-run cleanup");
    const status = await caller(["status", waitingId]);
    const runs = await caller(["runs"]);
    const listed = runs.json?.find((run) => run.runId === waitingId);
    t.eq([status.code, status.json?.status, status.json?.event, status.json?.result, runs.code, listed?.status, listed?.live],
      [0, "closed", "closed", saved, 0, "closed", false], "status and runs show the closed run");
    const restored = await caller(["code-package", "--resume", waitingId]);
    t.eq([restored.code, restored.json, f.steps(), homeState(path.join(f.w.zhome, "flows", id))],
      [0, saved, before[2], earlier], "resume prints the saved owner close without a model call or touching the earlier run");
    const afterClose = [homeState(waitingJournal), f.claim(), f.steps()];
    const repeated = await caller(["close", waitingId, "--reason", "A second reason."]);
    t.ok(repeated.code === 1 && repeated.err.includes(`run ${waitingId} has finished`),
      "an explicitly closed run is finished");
    t.eq([homeState(waitingJournal), f.claim(), f.steps()], afterClose, "a repeated close cannot replace the saved reason");

    // Seed a stored claim at the documented 60-character limit. The current
    // new-run parser caps labels at 40 characters.
    const storedId = "stored-code-package";
    const storedLabel = "stored-" + "x".repeat(53);
    const storedJournal = path.join(f.w.zhome, "flows", storedId);
    const storedRunFile = path.join(storedJournal, "run.json");
    const storedRun = JSON.parse(fs.readFileSync(path.join(waitingJournal, "run.json"), "utf8"));
    storedRun.runId = storedId;
    storedRun.inputs.args.label = "../" + storedLabel;
    const claimEvent = history.find((event) => event.kind === "done" && event.step === "claim");
    const storedClaim = path.join(path.dirname(claimEvent.result.file), storedLabel + ".json");
    fs.writeFileSync(storedClaim, JSON.stringify({ ...f.claim(), label: storedLabel, run: storedId, status: "open", closedAt: undefined }));
    fs.mkdirSync(storedJournal);
    fs.writeFileSync(storedRunFile, JSON.stringify(storedRun));
    fs.writeFileSync(path.join(storedJournal, "events.jsonl"), JSON.stringify({ kind: "waiting", step: "write" }) + "\n");
    const beforeInvalid = homeState(storedJournal);
    const invalid = await caller(["cancel", storedId, "--reason", "Stop the stored run."]);
    t.ok(invalid.code === 1 && invalid.err.includes("no valid package label"), "cancel rejects an unsafe stored label");
    t.eq(homeState(storedJournal), beforeInvalid, "an invalid claim identity leaves the run without a shutdown request");

    storedRun.inputs.args.label = storedLabel;
    fs.writeFileSync(storedRunFile, JSON.stringify(storedRun));
    const closedStored = await caller(["close", storedId, "--reason", "Stop the stored run."]);
    const own = JSON.parse(fs.readFileSync(storedClaim, "utf8"));
    t.eq([closedStored.code, closedStored.json?.verdict, own.run, own.status, f.claim()],
      [0, "closed", storedId, "closed", afterClose[1]], "close releases the stored long-label claim and leaves the other claim alone");
    const restoredStored = await caller(["code-package", "--resume", storedId]);
    t.eq([restoredStored.code, restoredStored.json, f.steps()], [0, closedStored.json, afterClose[2]],
      "resume returns the stored long-label result without a model call");

    const resumed = flowWorld(t, "flow-owner-reply-foreground");
    resumed.answer("write", { ...resumed.patch([]), status: "blocked", questions: ["Initial detached question?"] });
    const detached = await resumed.flow(["--args", resumed.args(), "--detach"]);
    const resumedId = detached.json.runId;
    const resumedJournal = path.join(resumed.w.zhome, "flows", resumedId);
    const receiptFile = path.join(resumedJournal, "worker-result.json");
    await t.until("the detached writer has recorded its waiting receipt", () => fs.existsSync(receiptFile));
    const resumedCaller = (args) => zodchi(t, resumed.w, ["flow", ...args], {
      cwd: resumed.r, env: resumed.w.env,
    });
    await t.until("the detached writer has exited", async () => {
      const live = await resumedCaller(["runs", "--live"]);
      return live.code === 0 && live.json.every(row => row.runId !== resumedId);
    });
    const waitingAdvice = JSON.parse(fs.readFileSync(receiptFile, "utf8"));
    t.eq([waitingAdvice.status, waitingAdvice.question], ["waiting", "Initial detached question?"],
      "the receipt contains the detached writer's question");
    const answer = path.join(resumed.w.dir, "answer.txt");
    fs.writeFileSync(answer, "Continue with the requested scope.\n");
    t.eq((await resumedCaller(["reply", resumedId, "--file", answer])).code, 0,
      "the owner answers the detached writer");
    resumed.answer("write", { flowError: { message: "Foreground writer failed." } });
    const releaseTurn = holdTurnCompletion(t, resumed);
    const foreground = resumed.flow(["--resume", resumedId]);
    let failure;
    try {
      await t.until("the resumed writer has started its held turn", () => resumed.steps().length === 2);
      t.eq(JSON.parse(fs.readFileSync(receiptFile, "utf8")), waitingAdvice,
        "the earlier waiting receipt is still on disk while the foreground writer is live");
      const liveStatus = await resumedCaller(["status", resumedId]);
      t.eq([liveStatus.code, liveStatus.json?.status], [0, "running"],
        "plain status reports the live foreground resume as running");
      t.ok(!Object.hasOwn(liveStatus.json, "lastResult"), "plain status omits the earlier waiting receipt during the resume");
    } finally {
      releaseTurn();
      failure = await foreground;
    }
    t.eq(failure.code, 2, "the foreground resume stops the writer");
    t.eq(JSON.parse(fs.readFileSync(receiptFile, "utf8")), waitingAdvice,
      "the detached receipt remains on disk after foreground resume");
    const resumedBefore = homeState(resumedJournal);
    const resumedStatus = await resumedCaller(["status", resumedId, "--short", "--json"]);
    t.eq([resumedStatus.code, resumedStatus.json?.run?.state, resumedStatus.json?.run?.stop?.stoppedAt, resumedStatus.json?.run?.stop?.next],
      [0, "stopped", failure.json?.stoppedAt ?? null, null],
      "short status uses the foreground stop and omits the detached worker's obsolete advice");
    const plainStatus = await resumedCaller(["status", resumedId]);
    t.ok(plainStatus.code === 0 && plainStatus.json?.event === "stop" && !("lastResult" in plainStatus.json),
      "plain status also omits the old worker result");
    const resumedAttention = await resumedCaller(["attention"]);
    const currentRow = resumedAttention.json.find(row => row.runId === resumedId);
    t.ok(currentRow?.kind === "stopped" && !currentRow.cause.includes(waitingAdvice.question),
      "attention reports the foreground stop without the previous question");
    t.eq(homeState(resumedJournal), resumedBefore, "readers leave the resumed run's journal unchanged");
  });
}
