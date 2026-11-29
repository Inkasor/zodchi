import { createHash } from "node:crypto";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";

const resume = "flow-method-question-resume";
const validation = "flow-method-question-validation";
export const scenarios = [resume, validation];

const steps = ["real 1", "games 1", "fold"];
const checkpoints = {
  [resume]: [
    ["fresh", 1], ["initialArgs", 1], ["startRunIds", 2], ["journalPath", 3],
    ["journal", 3], ["reorderedArgs", 3], ["draftBeforeResume", 3], ["completedSteps", 4],
    ["draftPath", 4], ["draft", 4], ["replayedSteps", 6],
  ],
  [validation]: [
    ["initialArgs", 1], ["disabledSteps", 2], ["invalidSourceSteps", 3], ["emptySheetSteps", 4],
    ["validationRuns", 5], ["unsupportedCitationSteps", 5], ["unsupportedDraft", 5],
  ],
};
const baseline = "the fixture has its baseline commit ";
const copied = "the fixture copy has the seed baseline commit";
const assertionNames = {
  [resume]: [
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
  ],
  [validation]: [
    "a disabled domain spends no turns",
    "the run stops before synthesis when a citation is untraceable",
    "an empty answer cannot publish a sheet",
    "an invented citation blocks publication",
    "the unsupported draft stays out of the output",
  ],
};

function requireThat(condition, label) {
  if (!condition) throw new Error(`method-question ${label}`);
}

function equal(actual, expected, label) {
  requireThat(isDeepStrictEqual(actual, expected), label);
}

function keys(value, expected, label) {
  requireThat(value && typeof value === "object" && !Array.isArray(value), label);
  equal(Object.keys(value).sort(), [...expected].sort(), label);
}

function bytes(value, label) {
  requireThat(Array.isArray(value) && value.every(byte => Number.isInteger(byte) && byte >= 0 && byte <= 255), label);
  return Buffer.from(value);
}

const sha256 = value => createHash("sha256").update(value).digest("hex");

// Bind complete scalar tokens at declared JSON locations. Compare the remaining bytes,
// including key spelling, order, whitespace and unknown fields, exactly as emitted.
function jsonEvidence(raw, label) {
  const text = raw.toString("utf8");
  requireThat(raw.equals(Buffer.from(text)), `${label} UTF-8`);
  let value;
  try {
    value = JSON.parse(text);
  } catch {
    throw new Error(`method-question ${label} JSON`);
  }
  const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
  const scalars = new Map();
  let i = 0;
  function read(location) {
    const token = tokens[i++];
    if (token[0] === "{") {
      const seen = new Set();
      while (tokens[i][0] !== "}") {
        const key = JSON.parse(tokens[i++][0]);
        requireThat(!seen.has(key), `${label} duplicate field ${[...location, key].join(".")}`);
        seen.add(key);
        i++;
        read([...location, key]);
        if (tokens[i][0] === ",") i++;
      }
      i++;
    } else if (token[0] === "[") {
      let index = 0;
      while (tokens[i][0] !== "]") {
        read([...location, index++]);
        if (tokens[i][0] === ",") i++;
      }
      i++;
    } else {
      scalars.set(JSON.stringify(location), token);
    }
  }
  read([]);
  return {
    value,
    bind(fields) {
      const replacements = fields.map(([location, expected, role]) => {
        const token = scalars.get(JSON.stringify(location));
        equal(token?.[0], JSON.stringify(expected), `${label} ${location.join(".")}`);
        return [token.index, token[0].length, `"\0${role}\0"`];
      });
      let comparable = text;
      for (const [index, length, replacement] of replacements.sort(([a], [b]) => b - a)) {
        comparable = comparable.slice(0, index) + replacement + comparable.slice(index + length);
      }
      return comparable;
    },
  };
}

function absPath(value) {
  return typeof value === "string" && path.isAbsolute(value) && path.normalize(value) === value
    && !/^[\\/]{2}[?.][\\/]/.test(value);
}

function runTime(id) {
  const match = typeof id === "string"
    && /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})-[0-9a-f]{6}$/.exec(id);
  requireThat(match && match[0] === id, "run id shape");
  const [, year, month, day, hour, minute, second] = match;
  const stamp = `${year}-${month}-${day}T${hour}:${minute}:${second}.000Z`;
  const time = Date.parse(stamp);
  requireThat(Number.isFinite(time) && new Date(time).toISOString() === stamp, "run id time");
  return time;
}

function readSnapshot(observation, label) {
  const raw = bytes(observation, `${label} bytes`);
  requireThat(raw.length > 0, `${label} empty`);
  return raw;
}

// Only the two ID positions on a verified progress line may vary across lanes.
function bindStderr(raw, label, id, turns, models, diagnostic) {
  const eols = raw.toString("latin1").match(/\r?\n/g) ?? [];
  equal(eols.length, turns.length + Number(diagnostic !== undefined), `${label} stderr line count`);
  const details = turns.map(turn => {
    const pick = models?.[turn === "fold" ? "methodEditor" : "researcher"];
    equal(pick?.provider, "codex", `${label} stderr ${turn} provider`);
    for (const field of ["model", "effort"]) {
      requireThat(typeof pick[field] === "string" && /^[\w.-]+$/.test(pick[field]),
        `${label} stderr ${turn} ${field}`);
    }
    return [turn, `codex/${pick.model} ${pick.effort}`, turn.replace(" ", "-")];
  });
  const render = run => {
    const lines = details.map(([turn, model, slug]) => `${run}: ${turn} · ${model} · flow-${run}-${slug}`);
    if (diagnostic !== undefined) lines.push(diagnostic);
    return Buffer.from(lines.map((line, index) => line + eols[index]).join(""));
  };
  equal(raw, render(id), `${label} stderr content`);
  return render("\0run\0");
}

function absent(observation, file, role) {
  keys(observation, ["path", "exists"], role);
  equal(observation.path, file, `${role} path`);
  equal(observation.exists, false, `${role} exists`);
  return { ...observation, path: role };
}

function normalize(record, executable) {
  const { scenario, root, verdict, commands, assertions, observations } = record;
  requireThat(scenarios.includes(scenario) && verdict === "pass", "scenario or verdict");
  requireThat(absPath(root) && absPath(executable), "root or executable path");
  const dir = path.join(root, scenario);
  const repo = path.join(dir, "repo");
  const output = path.join(dir, "method output");
  const args = path.join(dir, "method-args.json");
  const journalOf = id => path.join(dir, "zodchi-home", "flows", id);
  const draftOf = id => path.join(output, `method-${id}`, "options.md");
  const initialArgv = ["flow", "method-question", "--args", args];
  const normalized = { ...record, root: "<root>" };
  const names = ["git init repo", baseline, copied, ...assertionNames[scenario]];
  requireThat(Array.isArray(assertions) && assertions.length === names.length, "assertion count");
  const head = assertions[1]?.name?.slice(baseline.length);
  requireThat(/^[0-9a-f]{40}$/.test(head), "fixture baseline commit shape");
  normalized.assertions = names.map((name, index) => {
    const assertion = assertions[index];
    equal(assertion?.name, index === 1 ? name + head : name, `assertion ${index} name`);
    equal(assertion.passed, true, `assertion ${index} verdict`);
    return { ...assertion, name };
  });
  const resumeRun = scenario === resume;
  const expectedEffects = checkpoints[scenario];
  requireThat(Array.isArray(observations) && observations.length === expectedEffects.length, "observations count");
  for (const [index, [name, afterCommands]] of expectedEffects.entries()) {
    const item = observations[index];
    const label = `observations ${index}`;
    keys(item, ["fixture", "afterCommands", "name", "value"], label);
    equal(item.fixture, scenario, `${label} fixture`);
    equal(item.afterCommands, afterCommands, `${label} afterCommands`);
    equal(item.name, name, `${label} name`);
  }
  const raw = Object.fromEntries(observations.map(({ name, value }) => [name, value]));
  const effects = { ...raw };

  const input = {
    repo, tmp: output, label: "shelf",
    context: "A workshop shelf for a small first-person room.\nINTERNAL-LABEL-174",
    realLife: ["How is the shelf supported?"],
    games: ["How do game implementations reuse this shelf?"],
  };
  const inputFields = [[["repo"], repo, "repo"], [["tmp"], output, "output"]];
  function argFile(name, entries) {
    const rawBytes = readSnapshot(raw[name], name);
    equal(rawBytes, Buffer.from(JSON.stringify(Object.fromEntries(entries))), `${name} on-disk bytes`);
    effects[name] = jsonEvidence(rawBytes, name).bind(inputFields);
    return rawBytes;
  }
  const originalArgs = argFile("initialArgs", Object.entries(input));

  const expectedCount = resumeRun ? 6 : 5;
  requireThat(Array.isArray(commands) && commands.length === expectedCount, "command count");
  normalized.commands = [];
  function command(index, argv, comparableArgv, code) {
    const item = commands[index];
    const label = `command ${index}`;
    const git = index === 0;
    equal(item?.program, git ? "git" : executable, `${label} program`);
    equal(item.argv, argv, `${label} argv`);
    equal(item.cwd, git ? root : dir, `${label} cwd`);
    equal(item.code, code, `${label} exit`);
    equal(item.timedOut, false, `${label} timeout`);
    const stdout = bytes(item.stdoutBytes, `${label} stdoutBytes`);
    const stderr = bytes(item.stderrBytes, `${label} stderrBytes`);
    for (const [name, buffer] of [["stdout", stdout], ["stderr", stderr]]) {
      // Git init on the Node side only records bytes. Rust also supplies display text.
      if (!git || Object.hasOwn(item, name)) equal(item[name], buffer.toString("utf8"), `${label} ${name} text`);
    }
    const row = {
      ...item, program: git ? "git" : "<executable>", argv: comparableArgv,
      cwd: git ? "<root>" : "<fixture>", stdout: stdout.toString("utf8"), stderr: stderr.toString("utf8"),
    };
    normalized.commands.push(row);
    return {
      stdout,
      json() { return jsonEvidence(stdout, `${label} stdoutBytes`); },
      bind(comparable) { row.stdoutBytes = row.stdout = comparable; },
      checkStderr({ id, turns = [], models, cut } = {}) {
        const diagnostic = cut === undefined ? undefined : `zodchi flow: cut after ${cut} (ZODCHI_FLOW_CUT)`;
        const comparable = bindStderr(stderr, label, id, turns, models, diagnostic);
        row.stderrBytes = [...comparable];
        row.stderr = comparable.toString("utf8");
      },
    };
  }
  const gitArgs = ["-c", "init.defaultBranch=main", "init", "-q"];
  command(0, [...gitArgs, path.join(root, "flow-seed", "repo")], [...gitArgs, "<seed>"], 0);
  const startArgs = ["flow", "method-question", "--args", "<args>"];

  if (resumeRun) {
    equal(raw.fresh, true, "fresh start");
    requireThat(Array.isArray(raw.startRunIds) && raw.startRunIds.length === 1, "start run inventory");
    const [id] = raw.startRunIds;
    const startedAt = runTime(id);
    effects.startRunIds = ["<run>"];
    const journal = journalOf(id);
    const draft = draftOf(id);
    equal(raw.journalPath, path.join(journal, "run.json"), "journal path");
    effects.journalPath = "<run.json>";
    const savedInput = jsonEvidence(readSnapshot(raw.journal, "journal"), "journal");
    requireThat(!JSON.stringify(savedInput.value).includes("INTERNAL-LABEL-174"), "journal private input");
    const created = savedInput.value?.createdAt;
    const createdAt = Date.parse(created);
    requireThat(Number.isFinite(createdAt) && new Date(createdAt).toISOString() === created
      && createdAt >= startedAt && createdAt - startedAt <= 120000, "journal creation time");
    const resultPath = raw.draftPath;
    const namespaced = path.toNamespacedPath(draft);
    requireThat(resultPath === draft || resultPath === namespaced, "draft receipt path");
    const pathForm = resultPath === draft ? "" : "verbatim ";
    const sheet = readSnapshot(raw.draft, "draft");
    const digest = sha256(sheet);
    const markdown = sheet.toString("utf8");
    for (const line of [
      "- **documented** Two supports carry the shelf. [real-1.1]",
      "- **documented** Share one shelf mesh. [games-1.1]",
      "- **inferred** Reuse the mesh with variants. [games-1.1]",
      "- **inferred** Model both supports first. [real-1.1] [games-1.1]",
      "- [games-1.1] Repeated shelves share one mesh. (Game implementations). https://example.org/runtime",
      "- [real-1.1] Two supports carry the shelf. (Real-world construction). https://example.org/structure",
      "  > Two supports carry the shelf.",
      "- How is the shelf supported? — The clearance above the shelf is open.",
      "  - Limit — Fixed silhouette",
      "  - Limit — Extra setup",
    ]) requireThat(markdown.split("\n").includes(line), `draft evidence: ${line}`);
    effects.draftPath = `<${pathForm}draft>`;
    effects.draftBeforeResume = absent(raw.draftBeforeResume, draft, "draftBeforeResume");
    const reorderedArgs = argFile("reorderedArgs", Object.entries(input).reverse());
    requireThat(!originalArgs.equals(reorderedArgs), "reordered arguments did not change bytes");
    const canonical = Object.fromEntries(Object.entries(input).sort(([a], [b]) => a < b ? -1 : 1));
    const material = savedInput.value?.inputs?.material;
    requireThat(typeof material?.context === "string" && Array.isArray(material.questions), "journal material");
    const materialDigest = savedInput.value?.inputs?.materialSha256;
    equal(materialDigest, sha256(JSON.stringify(material)), "journal material digest");
    effects.journal = savedInput.bind([
      [["runId"], id, "run"], [["repo"], repo, "repo"], [["head"], head, "seed head"],
      [["createdAt"], created, "created time"],
      [["output"], path.dirname(resultPath), `${pathForm}output directory`],
      [["inputs", "argsSha256"], sha256(JSON.stringify(canonical)), "argument digest"],
    ]);
    equal(raw.completedSteps, steps, "completed steps");
    equal(raw.replayedSteps, steps, "replayed steps");

    const resumeArgs = ["flow", "method-question", "--resume", id];
    const boundResume = ["flow", "method-question", "--resume", "<run>"];
    const start = command(1, initialArgv, startArgs, 75);
    const cut = command(2, resumeArgs, boundResume, 75);
    equal(start.stdout.length, 0, "start cut stdout");
    equal(cut.stdout.length, 0, "submission cut stdout");
    const doneCommand = command(3, [...resumeArgs, "--args", args], [...boundResume, "--args", "<args>"], 0);
    const statusCommand = command(4, ["flow", "status", id], ["flow", "status", "<run>"], 0);
    const replayCommand = command(5, resumeArgs, boundResume, 0);
    const done = doneCommand.json();
    const status = statusCommand.json();
    const replay = replayCommand.json();
    const models = savedInput.value?.pair;
    equal(done.value?.models, models, "pinned models");
    start.checkStderr({ cut: "start method question" });
    cut.checkStderr({ id, turns: steps.slice(0, 2), models, cut: "submit games 1" });
    doneCommand.checkStderr({ id, turns: [steps[2]], models });
    statusCommand.checkStderr();
    replayCommand.checkStderr();
    // PathBuf joins the answers names as single components containing a slash.
    const answerPath = name => journal + path.sep + "answers/" + name + ".json";
    const resultFields = [
      [["runId"], id, "run"], [["journal"], journal, "journal"], [["head"], head, "seed head"],
      [["file"], resultPath, `${pathForm}draft`],
      [["answers", 0], answerPath("real-1"), "real answer"],
      [["answers", 1], answerPath("games-1"), "games answer"],
    ];
    equal(done.value?.outcome, "drafted", "draft outcome");
    equal(done.value?.answers?.length, 2, "research answer count");
    equal(done.value?.sha256, digest, "draft digest");
    equal(replay.value, done.value, "replay receipt");
    equal(status.value?.status, "finished", "status outcome");
    equal(status.value?.result, done.value, "status receipt");
    doneCommand.bind(done.bind(resultFields));
    replayCommand.bind(replay.bind(resultFields));
    statusCommand.bind(status.bind([
      [["runId"], id, "run"], [["repo"], repo, "repo"], [["journal"], journal, "journal"],
      ...resultFields.map(([location, value, role]) => [["result", ...location], value, role]),
    ]));
  } else {
    const runGroups = raw.validationRuns;
    requireThat(Array.isArray(runGroups) && runGroups.length === 4, "validation run inventory");
    equal(runGroups[0], [], "domain gate run inventory");
    const ids = runGroups.slice(1).map(group => {
      requireThat(Array.isArray(group) && group.length === 1, "validation run inventory");
      runTime(group[0]);
      return group[0];
    });
    equal(new Set(ids).size, 3, "reused validation run id");
    effects.validationRuns = [[], ["<invalid source run>"], ["<empty sheet run>"], ["<unsupported citation run>"]];
    equal(raw.disabledSteps, [], "disabled steps");
    equal(raw.invalidSourceSteps, ["real 1"], "invalid source steps");
    equal(raw.emptySheetSteps, ["real 1", ...steps], "empty sheet steps");
    equal(raw.unsupportedCitationSteps, ["real 1", ...steps, ...steps], "unsupported citation steps");
    const gateCommand = command(1, initialArgv, startArgs, 2);
    gateCommand.checkStderr();
    const gate = gateCommand.json();
    equal(gate.value?.approved, false, "domain gate approval");
    equal(gate.value?.refused, "Workflow method-question requires the gamedev-unity domain in .zodchi/workflows.json.", "domain gate reason");
    const stopped = ["invalid answer at real 1", "invalid answer at fold", "invalid answer at fold"];
    const reasons = [
      "The answer needs clean findings with a traceable source and excerpt, and an explicit list of gaps.",
      "Cover the real-world evidence in The facts. A side without findings is shown as unresolved.",
      "The sheet needs a sourced or inferred statement for each realFacts entry.",
    ];
    ids.forEach((id, index) => {
      const row = command(index + 2, initialArgv, startArgs, 2);
      const result = row.json();
      equal(result.value?.approved, false, `validation ${index} approval`);
      equal(result.value?.stoppedAt, stopped[index], `validation ${index} stoppedAt`);
      const step = index === 0 ? "real-1" : "fold";
      row.bind(result.bind([
        [["runId"], id, `validation run ${index}`],
        [["journal"], journalOf(id), `validation journal ${index}`],
        [["infra"], `the answer of job flow-${id}-${step} does not hold: ${reasons[index]}`, `validation reason ${index}`],
      ]));
      row.checkStderr({ id, turns: index === 0 ? [steps[0]] : steps, models: result.value?.models });
    });
    effects.unsupportedDraft = absent(raw.unsupportedDraft, draftOf(ids[2]), "unsupportedDraft");
  }
  normalized.observations = observations.map(item => ({ ...item, value: effects[item.name] }));
  return normalized;
}

export function compare(left, right, nodeExe, rustExe) {
  requireThat(left && right && left.scenario === right.scenario, "lane scenario");
  const a = normalize(left, nodeExe);
  const b = normalize(right, rustExe);
  const nested = (parent, child) => {
    const relative = path.relative(parent, child);
    return relative === "" || (!path.isAbsolute(relative) && relative !== ".." && !relative.startsWith(".." + path.sep));
  };
  requireThat(!nested(left.root, right.root) && !nested(right.root, left.root), "lane roots overlap");
  for (const [index, command] of a.commands.entries()) {
    keys(b.commands[index], Object.keys(command), `command ${index} fields differ`);
    for (const [field, value] of Object.entries(command)) {
      equal(b.commands[index][field], value, `command ${index} ${field} differs`);
    }
  }
  for (const [index, observation] of a.observations.entries()) {
    equal(b.observations[index], observation, `observation ${observation.name} differs`);
  }
  equal(b, a, "record fields or assertions differ");
}
