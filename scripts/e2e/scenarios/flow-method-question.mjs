import fs from "node:fs";
import path from "node:path";

const fileEntryExists = file => fs.lstatSync(file, { throwIfNoEntry: false }) !== undefined;
const runIdShape = /^\d{8}-\d{6}-[0-9a-f]{6}$/;

export default function register({ scenario, flowWorld, gitOut, zodchi }) {
  const names = ["real 1", "games 1", "fold"];
  const answer = (claim, page) => ({
    answer: claim, findings: [{ claim, source: "https://example.org/" + page, quote: claim }], notFound: [],
  });
  const row = (text, kind, findings) => ({ text, kind, findings });
  function fixture(t, name) {
    const f = flowWorld(t, name);
    const flow = (args, env = {}) => zodchi(t, f.w, ["flow", ...args], {
      cwd: f.w.dir, env: { ...f.w.env, ...env },
    });
    f.answer("real 1", { ...answer("Two supports carry the shelf.", "structure"), notFound: ["The clearance above the shelf is open."] });
    f.answer("games 1", answer("Repeated shelves share one mesh.", "runtime"));
    const sheet = {
      realFacts: [row("Two supports carry the shelf.", "documented", ["real-1.1"])],
      constructions: [
        { ...row("Share one shelf mesh.", "documented", ["games-1.1"]), cost: "One mesh", strength: "Low memory", limit: "Fixed silhouette" },
        { ...row("Reuse the mesh with variants.", "inferred", ["games-1.1"]), cost: "Two variants", strength: "Flexible sizing", limit: "Extra setup" },
      ],
      constructionGap: "",
      follows: [row("Model both supports first.", "inferred", ["real-1.1", "games-1.1"])],
      unsettled: [row("The silhouette from behind is still open.", "inferred", [])],
    };
    f.answer("fold", sheet);
    const input = {
      repo: f.r, tmp: path.join(f.w.dir, "method output"), label: "shelf",
      context: "A workshop shelf for a small first-person room.\nINTERNAL-LABEL-174",
      realLife: ["How is the shelf supported?"], games: ["How do game implementations reuse this shelf?"],
    };
    const file = path.join(f.w.dir, "method-args.json");
    fs.writeFileSync(file, JSON.stringify(input));
    fs.writeFileSync(path.join(f.w.zhome, "private-words.txt"), "INTERNAL-LABEL-174\n");
    return { f, flow, file, input, sheet };
  }

  scenario("flow-method-question-resume", "resume the research and synthesis across processes with pinned inputs and citations", async t => {
    const { f, flow, file, input } = fixture(t, "flow-method-question-resume");
    const flows = path.join(f.w.zhome, "flows");
    const output = path.join(f.w.dir, "method output");
    if (t.recordingFlow) {
      const fresh = !fileEntryExists(flows) && !fileEntryExists(output);
      t.observe(f.w, "fresh", fresh);
      if (!fresh) throw new Error("method-question scratch already contains run artifacts");
      t.observeFile(f.w, "initialArgs", file);
    }
    const start = await flow(["method-question", "--args", file], { ZODCHI_FLOW_CUT: "start method question" });
    t.eq(start.code, 75, "the worker was cut as soon as the run became visible");
    const runIds = fs.readdirSync(flows);
    const [id] = runIds;
    const journal = path.join(flows, id);
    const runFile = path.join(journal, "run.json");
    let startedJournal;
    if (t.recordingFlow) {
      t.observe(f.w, "startRunIds", runIds);
      if (runIds.length !== 1 || !runIdShape.test(id)
        || !fs.lstatSync(journal).isDirectory() || !fs.lstatSync(runFile).isFile()
        || fs.realpathSync(runFile) !== runFile) {
        throw new Error("the start cut did not create the expected run journal");
      }
      startedJournal = fs.readFileSync(runFile);
      if (JSON.parse(startedJournal.toString("utf8")).runId !== id) {
        throw new Error("the start cut journal has a different run id");
      }
    }
    const cut = await flow(["method-question", "--resume", id], { ZODCHI_FLOW_CUT: "submit games 1" });
    t.eq(cut.code, 75, "the next process continued and cut after the second submission");
    if (t.recordingFlow && (!fs.lstatSync(runFile).isFile() || fs.realpathSync(runFile) !== runFile)) {
      throw new Error("the submission cut replaced the pinned run journal");
    }
    const runBytes = fs.readFileSync(runFile);
    if (t.recordingFlow) {
      if (!startedJournal.equals(runBytes)) throw new Error("the submission cut changed the run pin");
      t.observe(f.w, "journalPath", runFile);
      t.observeFile(f.w, "journal", runFile);
    }
    t.ok(!runBytes.toString("utf8").includes("INTERNAL-LABEL-174"), "the journal holds scrubbed input");
    fs.writeFileSync(file, JSON.stringify(Object.fromEntries(Object.entries(input).reverse())));
    const draftFile = path.join(output, "method-" + id, "options.md");
    if (t.recordingFlow) {
      t.observeFile(f.w, "reorderedArgs", file);
      const exists = fileEntryExists(draftFile);
      t.observe(f.w, "draftBeforeResume", { path: draftFile, exists });
      if (exists) throw new Error("the options sheet already exists before synthesis");
    }
    const done = await flow(["method-question", "--resume", id, "--args", file]);
    t.eq([done.code, done.json?.runId, done.json?.outcome], [0, id, "drafted"], "the next CLI continues the same run");
    const steps = f.steps();
    if (t.recordingFlow) t.observe(f.w, "completedSteps", steps);
    t.eq(steps, names, "each step ran once");
    t.eq(done.json.answers.length, 2, "both research answers are available");
    if (t.recordingFlow) {
      if (![draftFile, path.toNamespacedPath(draftFile)].includes(done.json.file)
        || !fs.lstatSync(draftFile).isFile()
        || fs.realpathSync(draftFile) !== draftFile) {
        throw new Error("the completed run did not publish its own options sheet");
      }
      t.observe(f.w, "draftPath", done.json.file);
      t.observeFile(f.w, "draft", done.json.file);
    }
    const sheetBytes = fs.readFileSync(done.json.file);
    const sheet = sheetBytes.toString("utf8");
    t.ok(sheet.includes("**documented** Two supports") && sheet.includes("**inferred** Model both"), "the sheet labels evidence and inference");
    t.ok(sheet.includes("https://example.org/structure") && sheet.includes("https://example.org/runtime"), "the sheet names its sources");
    t.ok(sheet.includes("> Two supports carry the shelf.") && sheet.includes("The clearance above the shelf is open."), "the draft includes direct evidence and unresolved research");
    t.ok(sheet.includes("Fixed silhouette") && sheet.includes("Extra setup"), "the draft prints the trade-offs for the two choices");
    const status = await flow(["status", id]);
    t.eq([status.json?.status, status.json?.result?.sha256], ["finished", done.json.sha256], "status returns the exact receipt");
    const replay = await flow(["method-question", "--resume", id]);
    const replayed = f.steps();
    if (t.recordingFlow) t.observe(f.w, "replayedSteps", replayed);
    t.eq([replay.code, replay.json?.sha256, replayed], [0, done.json.sha256, names], "completed run is read without new calls");
  });

  scenario("flow-method-question-validation", "the domain gate and answer checks refuse untraceable sources, empty sheets, and unsupported citations", async t => {
    const { f, flow, file, sheet } = fixture(t, "flow-method-question-validation");
    const flows = path.join(f.w.zhome, "flows");
    const seen = new Set();
    const validationRuns = [];
    const recordRuns = receipt => {
      const current = fileEntryExists(flows) ? fs.readdirSync(flows) : [];
      const added = current.filter(id => !seen.has(id));
      if ([...seen].some(id => !current.includes(id))
        || (receipt === undefined ? added.length !== 0 : (
          added.length !== 1 || added[0] !== receipt.runId || !runIdShape.test(added[0])
          || !fs.lstatSync(path.join(flows, added[0])).isDirectory()
        ))) {
        throw new Error("method-question validation observed an unexpected run directory");
      }
      for (const id of added) seen.add(id);
      validationRuns.push(added);
    };
    const config = path.join(f.r, ".zodchi", "workflows.json");
    fs.mkdirSync(path.dirname(config), { recursive: true });
    const select = domains => {
      fs.writeFileSync(config, JSON.stringify({ domains }));
      gitOut(f.r, ["add", "--", ".zodchi/workflows.json"]);
      gitOut(f.r, ["commit", "-qm", "configure workflow domains"]);
    };
    select([]);
    if (t.recordingFlow) {
      if (fileEntryExists(flows)) throw new Error("method-question scratch already contains runs");
      t.observeFile(f.w, "initialArgs", file);
    }
    const refused = await flow(["method-question", "--args", file]);
    if (t.recordingFlow) recordRuns();
    const disabledSteps = f.steps();
    if (t.recordingFlow) t.observe(f.w, "disabledSteps", disabledSteps);
    t.eq([refused.code, disabledSteps], [2, []], "a disabled domain spends no turns");
    select(["gamedev-unity"]);

    f.answer("real 1", {
      answer: "A loose claim.",
      findings: [{ claim: "A loose claim.", quote: "It might work.", source: "unknown" }],
      notFound: [],
    });
    const invalidSource = await flow(["method-question", "--args", file]);
    if (t.recordingFlow) recordRuns(invalidSource.json);
    const invalidSourceSteps = f.steps();
    if (t.recordingFlow) t.observe(f.w, "invalidSourceSteps", invalidSourceSteps);
    t.eq([invalidSource.code, invalidSource.json?.stoppedAt, invalidSourceSteps], [2, "invalid answer at real 1", ["real 1"]],
      "the run stops before synthesis when a citation is untraceable");

    f.answer("real 1", answer("Two supports carry the shelf.", "structure"));
    f.answer("fold", { realFacts: [], constructions: [], follows: [], unsettled: [] });
    const empty = await flow(["method-question", "--args", file]);
    if (t.recordingFlow) recordRuns(empty.json);
    const emptySheetSteps = f.steps();
    if (t.recordingFlow) t.observe(f.w, "emptySheetSteps", emptySheetSteps);
    t.eq([empty.code, empty.json?.stoppedAt, emptySheetSteps], [2, "invalid answer at fold", ["real 1", ...names]],
      "an empty answer cannot publish a sheet");

    f.answer("fold", { ...sheet, realFacts: [row("Unsupported claim", "documented", ["missing.1"])] });
    const blocked = await flow(["method-question", "--args", file]);
    if (t.recordingFlow) {
      recordRuns(blocked.json);
      t.observe(f.w, "validationRuns", validationRuns);
    }
    const unsupportedCitationSteps = f.steps();
    if (t.recordingFlow) t.observe(f.w, "unsupportedCitationSteps", unsupportedCitationSteps);
    t.eq([blocked.code, blocked.json?.stoppedAt, unsupportedCitationSteps], [2, "invalid answer at fold", ["real 1", ...names, ...names]],
      "an invented citation blocks publication");
    const draft = path.join(f.w.dir, "method output", "method-" + blocked.json.runId, "options.md");
    if (t.recordingFlow) t.observe(f.w, "unsupportedDraft", { path: draft, exists: fileEntryExists(draft) });
    t.ok(!fs.existsSync(draft), "the unsupported draft stays out of the output");
  });
}
