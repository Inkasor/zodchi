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
