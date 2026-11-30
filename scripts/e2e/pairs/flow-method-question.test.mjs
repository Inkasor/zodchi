import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";
import { compare, scenarios } from "./flow-method-question.mjs";

const [resume, validation] = scenarios;
const steps = ["real 1", "games 1", "fold"];
const ids = ["20261129-141201-000001", "20261129-141202-000002", "20261129-141203-000003"];
const models = {
  researcher: { provider: "codex", model: "gpt-6-luna", effort: "max" },
  methodEditor: { provider: "codex", model: "gpt-6.2-sol", effort: "medium" },
};
const real = id => `${id}: real 1 · codex/gpt-6-luna max · flow-${id}-real-1\n`;
const games = id => `${id}: games 1 · codex/gpt-6-luna max · flow-${id}-games-1\n`;
const fold = id => `${id}: fold · codex/gpt-6.2-sol medium · flow-${id}-fold\n`;
const draftText = [
  "# Method options for shelf",
  "",
  "## The facts",
  "- **documented** Two supports carry the shelf. [real-1.1]",
  "## How others build it",
  "- **documented** Share one shelf mesh. [games-1.1]",
  "  - Limit — Fixed silhouette",
  "- **inferred** Reuse the mesh with variants. [games-1.1]",
  "  - Limit — Extra setup",
  "## What follows for us",
  "- **inferred** Model both supports first. [real-1.1] [games-1.1]",
  "## Not settled",
  "- How is the shelf supported? — The clearance above the shelf is open.",
  "## Evidence",
  "- [games-1.1] Repeated shelves share one mesh. (Game implementations). https://example.org/runtime",
  "- [real-1.1] Two supports carry the shelf. (Real-world construction). https://example.org/structure",
  "  > Two supports carry the shelf.",
  "",
].join("\n");

const byteList = value => [...Buffer.from(value)];
const sha = value => createHash("sha256").update(value).digest("hex");
const jsonText = value => JSON.stringify(value, null, 2) + "\n";
function setStdout(command, text) {
  command.stdout = text;
  command.stdoutBytes = byteList(text);
}
function setStderr(command, text) {
  command.stderr = text;
  command.stderrBytes = byteList(text);
}
const observation = (record, name) => record.observations.find(item => item.name === name);
const effect = (record, name) => observation(record, name).value;

// Synthetic independent records have no dependencies on a built executable or a checkout.
function fixture(scenario, lane) {
  const root = path.resolve(os.tmpdir(), `method-question-${lane}`);
  const executable = path.join(root, "bin", "zodchi" + (process.platform === "win32" ? ".exe" : ""));
  const dir = path.join(root, scenario);
  const repo = path.join(dir, "repo");
  const output = path.join(dir, "method output");
  const argFile = path.join(dir, "method-args.json");
  const journalOf = id => path.join(dir, "zodchi-home", "flows", id);
  const draftOf = id => path.join(output, `method-${id}`, "options.md");
  const runIds = ids.map(id => lane === "node" ? id : id.slice(0, -1) + "f");
  const [id] = runIds;
  const head = (lane === "node" ? "a" : "b").repeat(40);
  const command = (argv, code, { stdout = "", stderr = "" } = {}) => ({
    program: executable, argv, cwd: dir, code, stdout, stderr,
    stdoutBytes: byteList(stdout), stderrBytes: byteList(stderr), timedOut: false,
  });
  const init = {
    program: "git", argv: ["-c", "init.defaultBranch=main", "init", "-q", path.join(root, "flow-seed", "repo")],
    cwd: root, code: 0, stdoutBytes: [], stderrBytes: [], timedOut: false,
    ...(lane === "rust" && { stdout: "", stderr: "" }),
  };
  const args = ["flow", "method-question", "--args", argFile];
  const input = {
    repo, tmp: output, label: "shelf",
    context: "A workshop shelf for a small first-person room.\nINTERNAL-LABEL-174",
    realLife: ["How is the shelf supported?"],
    games: ["How do game implementations reuse this shelf?"],
  };
  const observations = [];
  const observe = (name, afterCommands, value) => observations.push({ fixture: scenario, afterCommands, name, value });
  const initialArgs = byteList(JSON.stringify(input));
  const commands = [init];
  const names = ["git init repo", `the fixture has its baseline commit ${head}`, "the fixture copy has the seed baseline commit"];
  if (scenario === resume) {
    const journal = journalOf(id);
    const draft = path.toNamespacedPath(draftOf(id));
    const material = { context: "A workshop shelf for a small first-person room.\n[private text removed]", questions: [] };
    const run = {
      runId: id, workflow: "method-question", createdAt: `2026-11-29T14:12:01.${lane === "node" ? "100" : "200"}Z`,
      repo, output: path.dirname(draft), head, pair: models,
      inputs: {
        argsSha256: sha(JSON.stringify(Object.fromEntries(Object.keys(input).sort().map(key => [key, input[key]])))),
        materialSha256: sha(JSON.stringify(material)), material,
      },
    };
    observe("fresh", 1, true);
    observe("initialArgs", 1, initialArgs);
    observe("startRunIds", 2, [id]);
    observe("journalPath", 3, path.join(journal, "run.json"));
    observe("journal", 3, byteList(jsonText(run)));
    observe("reorderedArgs", 3, byteList(JSON.stringify(Object.fromEntries(Object.entries(input).reverse()))));
    observe("draftBeforeResume", 3, { path: draftOf(id), exists: false });
    observe("completedSteps", 4, [...steps]);
    observe("draftPath", 4, draft);
    observe("draft", 4, byteList(draftText));
    observe("replayedSteps", 6, [...steps]);
    const result = {
      runId: id, outcome: "drafted", journal, head, file: draft, sha256: sha(draftText), models,
      answers: ["real-1", "games-1"].map(step => journal + path.sep + `answers/${step}.json`),
      sheet: { realFacts: [{ text: "Two supports carry the shelf.", findings: ["real-1.1"] }] },
      extension: { runId: "literal and stable" },
    };
    const again = ["flow", "method-question", "--resume", id];
    commands.push(
      command(args, 75, { stderr: "zodchi flow: cut after start method question (ZODCHI_FLOW_CUT)\n" }),
      command(again, 75, { stderr: real(id) + games(id) + "zodchi flow: cut after submit games 1 (ZODCHI_FLOW_CUT)\n" }),
      command([...again, "--args", argFile], 0, { stdout: jsonText(result), stderr: fold(id) }),
      command(["flow", "status", id], 0, { stdout: jsonText({ runId: id, repo, journal, status: "finished", result }) }),
      command([...again], 0, { stdout: jsonText(result) }),
    );
    names.push(
      "the worker was cut as soon as the run became visible",
      "the next process continued and cut after the second submission",
      "the journal holds scrubbed input",
      "the next CLI continues the same run",
      "each step ran once",
      "both research answers are available",
      "the sheet labels evidence and inference",
      "the sheet names its sources",
      "the draft includes direct evidence and unresolved research",
      "the draft prints the trade-offs for the two choices",
      "status returns the exact receipt",
      "completed run is read without new calls",
    );
  } else {
    observe("initialArgs", 1, initialArgs);
    observe("disabledSteps", 2, []);
    observe("invalidSourceSteps", 3, ["real 1"]);
    observe("emptySheetSteps", 4, ["real 1", ...steps]);
    observe("validationRuns", 5, [[], ...runIds.map(runId => [runId])]);
    observe("unsupportedCitationSteps", 5, ["real 1", ...steps, ...steps]);
    observe("unsupportedDraft", 5, { path: draftOf(runIds[2]), exists: false });
    commands.push(command([...args], 2, { stdout: jsonText({
      approved: false, refused: "Workflow method-question requires the gamedev-unity domain in .zodchi/workflows.json.",
    }) }));
    const reasons = [
      "The answer needs clean findings with a traceable source and excerpt, and an explicit list of gaps.",
      "Cover the real-world evidence in The facts. A side without findings is shown as unresolved.",
      "The sheet needs a sourced or inferred statement for each realFacts entry.",
    ];
    runIds.forEach((runId, index) => {
      const step = index === 0 ? "real 1" : "fold";
      commands.push(command([...args], 2, {
        stdout: jsonText({
          runId, journal: journalOf(runId), approved: false, stoppedAt: `invalid answer at ${step}`, models,
          infra: `the answer of job flow-${runId}-${step.replace(" ", "-")} does not hold: ${reasons[index]}`,
        }),
        stderr: real(runId) + (index === 0 ? "" : games(runId) + fold(runId)),
      }));
    });
    names.push(
      "a disabled domain spends no turns",
      "the run stops before synthesis when a citation is untraceable",
      "an empty answer cannot publish a sheet",
      "an invented citation blocks publication",
      "the unsupported draft stays out of the output",
    );
  }
  const assertions = names.map(name => ({ name, passed: true }));
  return { executable, record: { scenario, root, verdict: "pass", commands, assertions, observations } };
}

function lanes(scenario) {
  const left = fixture(scenario, "node");
  const right = fixture(scenario, "rust");
  return { left, right, check: () => compare(left.record, right.record, left.executable, right.executable) };
}

test("both original families accept independent passing captures", () => {
  assert.deepEqual(scenarios, ["flow-method-question-resume", "flow-method-question-validation"]);
  for (const scenario of scenarios) lanes(scenario).check();
});

const controls = [
  [resume, "empty command trace", r => { r.commands.length = 0; }, /command count/],
  [resume, "failed lane", r => { r.verdict = "fail"; }, /verdict/],
  [resume, "another scenario", r => { r.scenario = validation; }, /lane scenario/],
  [resume, "wrong executable", r => { r.commands[3].program = path.join(r.root, "zodchi"); }, /program/],
  [resume, "wrong argument path", r => { r.commands[3].argv[5] += ".bak"; }, /argv/],
  [resume, "wrong working directory", r => { r.commands[4].cwd = r.root; }, /cwd/],
  [resume, "wrong status exit", r => { r.commands[4].code = 2; }, /exit/],
  [resume, "timed out cut", r => { r.commands[2].timedOut = true; }, /timeout/],
  [resume, "changed cut stderr bytes", r => {
    setStderr(r.commands[2], r.commands[2].stderr + "extra\n");
  }, /stderr/],
  [resume, "changed progress model", r => {
    setStderr(r.commands[3], r.commands[3].stderr.replace("gpt-6.2-sol", "unrelated-model"));
  }, /stderr content/],
  [resume, "progress repeated during replay", r => {
    setStderr(r.commands[5], r.commands[3].stderr);
  }, /stderr line count/],
  [resume, "different progress line endings", r => {
    setStderr(r.commands[3], r.commands[3].stderr.replace("\n", "\r\n"));
  }, /stderr differs/],
  [validation, "wrong run in progress job key", r => {
    const [[first], [second]] = effect(r, "validationRuns").slice(1);
    setStderr(r.commands[2], r.commands[2].stderr.replace(`flow-${first}`, `flow-${second}`));
  }, /stderr content/],
  [validation, "missing progress line", r => { setStderr(r.commands[2], ""); }, /stderr line count/],
  [validation, "swapped research progress", r => {
    const [id] = effect(r, "validationRuns")[2];
    setStderr(r.commands[3], games(id) + real(id) + fold(id));
  }, /stderr content/],
  [resume, "changed assertion order", r => { [r.assertions[4], r.assertions[5]] = [r.assertions[5], r.assertions[4]]; }, /assertion 4 name/],
  [resume, "equal argument bytes across restart", r => { observation(r, "reorderedArgs").value = effect(r, "initialArgs"); }, /reorderedArgs on-disk bytes/],
  [resume, "missing sheet bytes", r => { observation(r, "draft").value = null; }, /draft bytes/],
  [resume, "unrelated sheet", r => { observation(r, "draftPath").value += ".copy"; }, /draft receipt path/],
  [resume, "preexisting sheet", r => { effect(r, "draftBeforeResume").exists = true; }, /draftBeforeResume exists/],
  [resume, "changed exact sheet bytes", r => { effect(r, "draft").push(10); }, /draft digest/],
  [resume, "wrong citation scope", r => { observation(r, "draft").value = byteList(draftText.replace("shelf mesh. [games-1.1]", "shelf mesh. [real-1.1]")); }, /draft evidence/],
  [resume, "missing inspected effect", r => { r.observations.splice(4, 1); }, /observations count/],
  [resume, "unexpected inspected effect", r => { r.observations.push({ fixture: resume, afterCommands: 6, name: "extra", value: [] }); }, /observations count/],
  [resume, "flat observations object", r => { r.observations = Object.fromEntries(r.observations.map(item => [item.name, item.value])); }, /observations count/],
  [resume, "wrong observation fixture", r => { observation(r, "draft").fixture = validation; }, /observations 9 fixture/],
  [resume, "wrong observation command position", r => { observation(r, "journal").afterCommands--; }, /observations 4 afterCommands/],
  [resume, "duplicate observation name", r => { observation(r, "draft").name = "draftPath"; }, /observations 9 name/],
  [resume, "swapped observations at the same command", r => {
    [r.observations[8], r.observations[9]] = [r.observations[9], r.observations[8]];
  }, /observations 8 name/],
  [resume, "wrong journal path", r => { observation(r, "journalPath").value += ".stale"; }, /journal path/],
  [resume, "step repeated after restart", r => { effect(r, "replayedSteps").push("fold"); }, /replayed steps/],
  [resume, "different status receipt", r => {
    const status = JSON.parse(r.commands[4].stdout);
    status.result.head = "e".repeat(40);
    setStdout(r.commands[4], jsonText(status));
  }, /status receipt/],
  [resume, "changed unknown nested field across lanes", r => {
    for (const index of [3, 4, 5]) {
      const value = JSON.parse(r.commands[index].stdout);
      (value.result ?? value).extension.runId = "changed";
      setStdout(r.commands[index], jsonText(value));
    }
  }, /stdout/],
  [resume, "changed JSON wire formatting", r => { setStdout(r.commands[3], JSON.stringify(JSON.parse(r.commands[3].stdout)) + "\n"); }, /stdout/],
  [resume, "duplicate scoped field", r => {
    const command = r.commands[3];
    setStdout(command, command.stdout.replace('"outcome": "drafted",', '"outcome": "drafted", "outcome": "drafted",'));
  }, /duplicate field/],
  [validation, "missing failure case", r => { r.commands.splice(3, 1); }, /command count/],
  [validation, "fold failures swapped", r => { [r.commands[3], r.commands[4]] = [r.commands[4], r.commands[3]]; }, /runId/],
  [validation, "changed stopped reason", r => {
    const value = JSON.parse(r.commands[3].stdout);
    value.infra += " changed";
    setStdout(r.commands[3], jsonText(value));
  }, /infra/],
  [validation, "same run used for two cases", r => {
    const runs = effect(r, "validationRuns");
    runs[3] = runs[2];
  }, /reused validation run id/],
  [validation, "invented output path", r => { effect(r, "unsupportedDraft").path += ".other"; }, /unsupportedDraft path/],
  [validation, "unsupported draft was published", r => { effect(r, "unsupportedDraft").exists = true; }, /unsupportedDraft exists/],
];

for (const [scenario, label, mutate, error] of controls) {
  test(`rejects ${label}`, () => {
    const { check, right } = lanes(scenario);
    mutate(right.record);
    assert.throws(check, error);
  });
}

test("equal failures and shared scratch do not count as parity", () => {
  const { left, check } = lanes(resume);
  assert.throws(() => compare(left.record, left.record, left.executable, left.executable), /lane roots/);
  assert.throws(() => {
    left.record.verdict = "fail";
    compare(left.record, left.record, left.executable, left.executable);
  }, /verdict/);
  assert.throws(check, /verdict/);
});

test("generated IDs outside the declared receipt fields are compared literally", () => {
  const { left, right, check } = lanes(resume);
  for (const { record } of [left, right]) {
    for (const index of [3, 4, 5]) {
      const command = record.commands[index];
      const value = JSON.parse(command.stdout);
      (value.result ?? value).extension.runId = effect(record, "startRunIds")[0];
      setStdout(command, jsonText(value));
    }
  }
  assert.throws(check, /stdout/);
});
