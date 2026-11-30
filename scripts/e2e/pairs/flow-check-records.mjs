import fs from "node:fs";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { isDeepStrictEqual } from "node:util";

const fork = "flow-fork-publish-guard";
const review = "flow-review-check-records";
export const scenarios = [fork, review];

const moves = ["src/math.mjs", "src/other.mjs", "test/math.test.mjs", "smoke.mjs"];
const support = [
  "src/clamp.rs", "models.json", "roles/.keep", ".claude-plugin/marketplace.json",
  ".zodchi/allowed-words.txt", "scripts/check.mjs", "plugins/codex/skills/zodchi-flow/SKILL.md",
  "plugins/claude-code/core/skills/zodchi-flow/SKILL.md",
];
const staged = ["diff", "--cached", "--name-only"];
const treeProbe = ["rev-parse", "HEAD^{tree}"];
const branch = "refs/heads/main";
const stageBranch = "refs/heads/flow-candidate";
const privateWord = "review-fixture-private-word";
const pemBody = "fixture-body-must-stay-local";
const pemType = ["PRIVATE", "KEY"].join(" ");
const privateLines = [privateWord, "-----BEGIN " + pemType + "-----", pemBody, "-----END " + pemType + "-----", "end of check"];
const privateCheck = "printf '%s\\n' " + privateLines.map(line => "'" + line + "'").join(" ");
const gitCheck = "git diff --quiet HEAD -- && git ls-files --error-unmatch src/math.mjs && git rev-parse --show-toplevel 'HEAD^{tree}'";
const boundary = 'test "$(git remote)" = upstream && ! git config --local --get remote.upstream.url && ! git config --local --get remote.upstream.fetch';
const neighbor = "export const other = 'staged elsewhere';\n";
const fixed = "export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n";
const reviewSteps = ["write", "review 1"];
const assertions = {
  [fork]: [
    "the real publish guard approves the isolated candidate copy",
    "the snapshot has the fork marker without either remote connection",
    "the committed allow-list actually took effect",
  ],
  [review]: [
    "a neighboring change is staged",
    "the Git-dependent check and both verification commands pass",
    "the review has a separate JSON attachment with the engine records",
    "the attachment names the checked commit and tree",
    "the real commit has the checked tree",
    "the receipt records a code for each command",
    "the receipt names the Git check",
    "Git sees the candidate index and tree",
    "the receipt names verify and preserves its output",
    "sanitized output preserves public lines",
    "neither the command nor output exposes private text",
    "the raw local log is retained",
    "the neighboring staged change is preserved",
    "the neighboring worktree file is preserved",
  ],
};

const runId = /^\d{8}-\d{6}-[a-f0-9]{6}$/;
const argsName = /^args-[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}\.json$/;
const oid = /^[a-f0-9]{40}$/;
const iso = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/;
const slash = file => file.replaceAll("\\", "/");
const sha = text => createHash("sha256").update(text).digest("hex");
const fail = label => { throw new Error("flow check records " + label); };
const requireThat = (condition, label) => { if (!condition) fail(label); };
const equal = (value, expected, label) => requireThat(isDeepStrictEqual(value, expected), label);
const timestamp = value => typeof value === "string" && iso.test(value) && Number.isFinite(Date.parse(value));

function bytes(value, label) {
  requireThat(Array.isArray(value) && value.every(n => Number.isInteger(n) && n >= 0 && n <= 255), label + " bytes");
  return Buffer.from(value);
}

function utf8(buffer, label) {
  const text = buffer.toString("utf8");
  equal(Buffer.from(text), buffer, label + " UTF-8");
  return text;
}

function json(text, label) {
  try { return JSON.parse(text); }
  catch { return fail(label + " JSON"); }
}

// Bind only the listed scalar tokens. Comparing the rest of the text also
// catches changes to formatting, escapes, key order and unknown fields.
function bindings(data, label) {
  const fields = new Map();
  function bind(keys, expected, role = keys.join(".")) {
    equal(keys.reduce((value, key) => value?.[key], data), expected, label + " " + keys.join("."));
    fields.set(JSON.stringify(keys), { expected, role });
  }
  function rewrite(text) {
    const tokens = [...text.matchAll(/"(?:\\.|[^"\\])*"|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[{}\[\]:,]/g)];
    const replacements = [];
    let index = 0;
    function visit(keys) {
      const token = tokens[index++];
      if (token[0] === "{") {
        const seen = new Set();
        while (tokens[index][0] !== "}") {
          const key = JSON.parse(tokens[index++][0]);
          requireThat(!seen.has(key), label + " duplicate key " + key);
          seen.add(key);
          index++;
          visit([...keys, key]);
          if (tokens[index][0] === ",") index++;
        }
        index++;
      } else if (token[0] === "[") {
        let item = 0;
        while (tokens[index][0] !== "]") {
          visit([...keys, item++]);
          if (tokens[index][0] === ",") index++;
        }
        index++;
      } else {
        const field = fields.get(JSON.stringify(keys));
        if (field) {
          equal(token[0], JSON.stringify(field.expected), label + " scalar " + field.role);
          replacements.push([token.index, token[0].length, "\0" + field.role + "\0"]);
        }
      }
    }
    visit([]);
    equal(replacements.length, fields.size, label + " bound field count");
    for (const [offset, length, value] of replacements.reverse()) {
      text = text.slice(0, offset) + value + text.slice(offset + length);
    }
    return text;
  }
  return { bind, rewrite };
}

function scratch(root) {
  return file => {
    const relative = path.relative(root, file);
    requireThat(relative && !path.isAbsolute(relative) && relative !== ".." && !relative.startsWith(".." + path.sep),
      "artifact path " + file);
    equal(fs.realpathSync.native(file), path.resolve(file), "artifact route " + relative);
    return file;
  };
}

function context(record, executable) {
  const id = record.scenario;
  const isolated = id === fork;
  requireThat(record.verdict === "pass", "scenario verdict");
  const { root } = record;
  const dir = path.join(root, id);
  const repo = path.join(dir, "repo");
  const home = path.join(dir, "home");
  const zhome = path.join(dir, "zodchi-home");
  const seed = path.join(root, "flow-seed", "repo");
  const rel = isolated ? "src/clamp.rs" : "src/math.mjs";
  const expectedGit = isolated ? [
    ...moves.map(from => ["mv", "--", from, "scripts/e2e/fixtures/" + from]),
    ["add", "--", ...support], ["commit", "-qm", "fixture publish guard"],
    ["remote", "add", "upstream", "https://upstream.example.test/fixture.git"],
    ["remote", "add", "origin", "https://origin.example.test/fixture.git"],
  ] : [["add", "--", "src/other.mjs"], staged, null, treeProbe, staged];
  const flowIndex = isolated ? 9 : 3;
  if (isolated) expectedGit.push(null);
  requireThat(Array.isArray(record.commands), "commands");
  equal(record.commands.length, expectedGit.length + 1, "command count");
  const args = record.commands[flowIndex].argv?.[3];
  requireThat(typeof args === "string" && argsName.test(path.basename(args)) &&
    args === path.join(dir, path.basename(args)), "args path");
  const commands = record.commands.map((command, i) => {
    const flow = i === flowIndex;
    equal(command.program, flow ? executable : "git", "executable at " + i);
    equal(command.cwd, i ? repo : root, "cwd at " + i);
    equal(command.argv, flow ? ["flow", "code-package", "--args", args] : i
      ? ["-C", repo, ...expectedGit[i - 1]] : ["-c", "init.defaultBranch=main", "init", "-q", seed], "argv at " + i);
    equal([command.code, command.timedOut, command.error], [0, false, undefined], "exit at " + i);
    const { stdout, stderr, stdoutBytes, stderrBytes, ...fields } = command;
    const out = bytes(stdoutBytes, "stdout at " + i);
    const err = bytes(stderrBytes, "stderr at " + i);
    // Node's sync Git recorder only emits bytes. The harness also carries
    // decoded text, which must agree with those bytes wherever it is present.
    if (flow || stdout !== undefined) equal(stdout, out.toString("utf8"), "stdout text at " + i);
    if (flow || stderr !== undefined) equal(stderr, err.toString("utf8"), "stderr text at " + i);
    return {
      ...fields, program: flow ? "zodchi" : "git", cwd: i ? "<repo>" : "<root>",
      argv: flow ? ["flow", "code-package", "--args", "<args>"]
        : i ? ["-C", "<repo>", ...expectedGit[i - 1]] : [...command.argv.slice(0, -1), "<seed>"],
      stdoutBytes: out, stderrBytes: err,
    };
  });
  if (!isolated) {
    for (const i of [2, 5]) equal(commands[i].stdoutBytes.toString("utf8").trim(), "src/other.mjs", "staged path at " + i);
  }
  const flowArgs = isolated ? {
    mode: "agent", isolated: true, checks: ["node scripts/check.mjs", boundary], verify: ["git diff --quiet HEAD --"],
  } : { checks: [gitCheck], verify: ["node smoke.mjs", privateCheck] };
  const expectedArgs = { label: "clamp", brief: path.join(dir, "brief.md"), repo, files: [rel], ...flowArgs };
  const steps = isolated ? [["args", 9], ["allowListLog", 10]] : [
    ["writerChange", 3], ["args", 3], ["reviewTurn", 4], ["rawPrivateLog", 5], ["neighborWorktree", 6],
  ];
  requireThat(Array.isArray(record.observations), "observations");
  equal(record.observations.length, steps.length, "observation count");
  const observations = record.observations.map((item, index) => {
    equal([item.fixture, item.name, item.afterCommands], [id, ...steps[index]], "observation position " + index);
    requireThat(Object.hasOwn(item, "value"), "missing observation value " + index);
    return { ...item };
  });
  const argsObservation = observations[isolated ? 0 : 1];
  const argsBytes = bytes(argsObservation.value, "args observation");
  const argsText = utf8(argsBytes, "args observation");
  const argsValue = json(argsText, "args observation");
  equal(argsValue, expectedArgs, "args contents");
  bindings(argsValue, "args observation").rewrite(argsText);
  argsObservation.value = { ...expectedArgs, brief: "<brief>", repo: "<repo>" };
  if (!isolated) equal(bytes(observations[4].value, "neighbor observation"), Buffer.from(neighbor), "neighbor contents");
  return { isolated, root, dir, repo, home, zhome, seed, rel, args, argsBytes, expectedArgs, flowIndex, commands, observations, flowArgs };
}

function observe(record, executable) {
  const f = context(record, executable);
  const { isolated, root, dir, repo, home, zhome, seed, rel, args, argsBytes, expectedArgs, flowIndex, commands, observations, flowArgs } = f;
  const route = scratch(root);
  const read = (file, label) => {
    requireThat(fs.lstatSync(route(file)).isFile(), label + " regular file");
    return fs.readFileSync(file);
  };
  const readJson = (file, label) => json(utf8(read(file, label), label), label);
  const rows = file => utf8(read(file, file), file).trimEnd().split("\n").map(line => json(line, file));
  const gitEnv = {
    ...Object.fromEntries(Object.entries(process.env).filter(([key]) =>
      /^(?:PATH|PATHEXT|COMSPEC|WINDIR|SYSTEMROOT|SYSTEMDRIVE|TMP|TEMP|TMPDIR|LANG|LC_.*)$/i.test(key))),
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_CONFIG_GLOBAL: path.join(root, "no-comparator-git-config"),
    GIT_NO_REPLACE_OBJECTS: "1",
    GIT_NO_LAZY_FETCH: "1",
    GIT_OPTIONAL_LOCKS: "0",
    GIT_ALLOW_PROTOCOL: "",
  };
  const git = (repo, ...argv) => {
    const result = spawnSync("git", ["-C", route(repo), ...argv], {
      windowsHide: true, env: gitEnv,
    });
    equal(result.status, 0, "Git artifact " + argv.join(" "));
    return utf8(result.stdout, "Git artifact " + argv[0]);
  };
  const rev = (repo, spec) => git(repo, "rev-parse", "--verify", "--end-of-options", spec).trim();
  const base = rev(seed, "HEAD");
  requireThat(oid.test(base), "baseline object");
  equal(record.assertions, [
    "git init repo", "the fixture has its baseline commit " + base, "the fixture copy has the seed baseline commit",
    ...assertions[record.scenario],
  ].map(name => ({ name, passed: true })), "ordered assertions");
  equal(read(args, "args artifact"), argsBytes, "recorded args artifact");

  const flow = commands[flowIndex];
  const stdout = utf8(flow.stdoutBytes, "package stdout");
  const data = json(stdout, "package stdout");
  const run = data?.runId;
  requireThat(typeof run === "string" && runId.test(run), "run ID");
  const journal = path.join(zhome, "flows", run);
  const workspace = path.join(zhome, "flow-candidates", run);
  const ref = "refs/zodchi/candidates/" + run + "/1";
  const repoSpelling = slash(repo);
  const folded = /^[A-Za-z]:\//.test(repoSpelling) ? repoSpelling.toLowerCase() : repoSpelling;
  const slug = folded.replace(/[^A-Za-z0-9]/gu, "-").slice(-16) + "-" + sha(folded).slice(0, 12);
  const checkout = path.join(zhome, "flow-checks", slug, "checkout");
  const { bind, rewrite } = bindings(data, "package stdout");
  bind(["runId"], run);
  bind(["journal"], journal);
  bind(["write", "changed", 0], (isolated ? workspace : repoSpelling) + "/" + rel);
  equal(data.write.changed.length, 1, "changed files");
  const packageBase = isolated ? rev(repo, "HEAD") : base;
  if (isolated) equal(rev(repo, "HEAD^"), base, "fork fixture parent");
  equal([data.verdict, data.approved, data.base, data.mode, data.rounds?.length],
    ["approved", true, packageBase, isolated ? "agent" : "expert", 1], "approved package");
  const receiptBytes = utf8(read(path.join(journal, "run.json"), "run receipt"), "run receipt");
  const receipt = json(receiptBytes, "run receipt");
  equal([receipt.runId, receipt.repo, receipt.base, receipt.branch, receipt.isolated, receipt.inputs?.args],
    [run, repo, packageBase, branch, isolated, expectedArgs], "run receipt identity and input");
  requireThat(timestamp(receipt.createdAt), "run receipt timestamp");
  const runFields = bindings(receipt, "run receipt");
  runFields.bind(["runId"], run);
  runFields.bind(["repo"], repo);
  runFields.bind(["createdAt"], receipt.createdAt);
  runFields.bind(["inputs", "brief"], expectedArgs.brief);
  runFields.bind(["inputs", "args", "repo"], repo);
  runFields.bind(["inputs", "args", "brief"], expectedArgs.brief);
  equal(readJson(path.join(journal, "result.json"), "result receipt"), data, "result receipt");

  const round = data.rounds[0];
  equal([round.n, round.verdict, round.review?.verdict, round.checks?.ok], [1, "approved", "approved", true], "round verdict");
  bind(["rounds", 0, "review", "reviewFile"], journal + path.sep + "reviews/review-1.json");
  const commit = round.commit?.commit;
  const tree = round.checks.tree;
  requireThat(typeof commit === "string" && oid.test(commit) && typeof tree === "string" && oid.test(tree), "checked object IDs");
  equal([round.commit.tree, round.commit.parent], [tree, packageBase], "checked commit receipt");
  const metadata = [];
  function checkedCommit(at, actual, label) {
    requireThat(typeof actual === "string" && oid.test(actual), label + " object ID");
    const raw = git(at, "cat-file", "commit", actual);
    const prefix = "tree " + tree + "\nparent " + packageBase + "\n";
    requireThat(raw.startsWith(prefix), label + " tree and parent");
    const actor = /^(author [^\n]+) (0|[1-9]\d*) ([+-]\d{4})\n(committer [^\n]+) (0|[1-9]\d*) ([+-]\d{4})\n/.exec(raw.slice(prefix.length));
    requireThat(actor && [actor[2], actor[5]].every(n => Number.isSafeInteger(Number(n))), label + " commit dates");
    metadata.push([actor[1], actor[3], actor[4], actor[6], raw.slice(prefix.length + actor[0].length)]);
    equal(git(at, "diff-tree", "--no-commit-id", "--name-only", "-r", "-z", packageBase, actual), rel + "\0", label + " changed path");
  }
  checkedCommit(repo, commit, "reviewed commit");
  bind(["rounds", 0, "commit", "commit"], commit, "commit");
  if (isolated) {
    bind(["workspace"], workspace);
    equal(data.targetBranch, branch, "target branch");
    bind(["candidate", "ref"], ref);
    bind(["candidate", "commit"], commit, "commit");
    bind(["application", "command"], "zodchi flow apply " + run);
    equal([data.candidate.tree, data.candidate.round, data.application.status, rev(repo, ref)], [tree, 1, "pending", commit], "pinned candidate");
    const staging = round.commit.staging?.commit;
    equal([round.commit.staging?.parent, round.commit.staging?.tree, round.commit.staging?.files, rev(workspace, stageBranch)],
      [packageBase, tree, [rel], staging], "staging commit receipt");
    checkedCommit(workspace, staging, "staging commit");
    bind(["rounds", 0, "commit", "staging", "commit"], staging, "staging commit");
  } else {
    equal([rev(repo, "HEAD"), round.commit.files], [commit, [rel]], "committed file and HEAD");
    equal(commands[4].stdoutBytes.toString("utf8").trim(), tree, "observed HEAD tree");
    equal(observations[0].value, {
      op: "modify", path: rel, from: null, baseBlob: rev(seed, "HEAD:" + rel), content: fixed,
    }, "writer patch input");
    equal(git(repo, "show", commit + ":" + rel), fixed, "reviewed patch content");
  }

  const evidence = round.checks.evidence;
  const expectedChecks = [...flowArgs.checks, ...flowArgs.verify];
  requireThat(Array.isArray(evidence), "check evidence");
  equal(evidence.length, expectedChecks.length, "check count");
  for (const [keys, checks] of [
    [["rounds", 0, "checks"], round.checks],
    [["rounds", 0, "verification"], round.verification],
    [["verification"], data.verification],
  ]) {
    equal([checks?.tree, checks?.evidence], [tree, evidence], "repeated check receipt " + keys.join("."));
    bind([...keys, "checkout"], checkout, "check checkout");
    evidence.forEach((row, i) => {
      const cheap = i < flowArgs.checks.length;
      const source = cheap ? "checks" : "args.verify";
      const number = cheap ? i + 1 : i - flowArgs.checks.length + 1;
      const log = journal + path.sep + "logs/checks-1" + path.sep + source.replace(".", "-") + "-" + number + ".log";
      equal([row.command, row.source, row.exitCode], [expectedChecks[i], source, 0], "check command " + i);
      requireThat(Number.isSafeInteger(row.ms) && row.ms >= 0, "check duration " + i);
      bind([...keys, "evidence", i, "log"], log, "check log " + i);
      bind([...keys, "evidence", i, "ms"], row.ms, "check duration " + i);
    });
  }
  const events = rows(path.join(journal, "events.jsonl"));
  const checks = events.filter(event => ["check started", "check ended"].includes(event.kind));
  equal(checks.length, evidence.length * 2, "check journal event count");
  const checkIntent = events.filter(event => event.kind === "intent" && event.effect === "run checks");
  equal(checkIntent.length, 1, "check journal intent count");
  equal([checkIntent[0].step, checkIntent[0].tree, checkIntent[0].attempt, checkIntent[0].round],
    ["checks 1", tree, 1, 1], "check journal intent");
  requireThat(events.indexOf(checkIntent[0]) < events.indexOf(checks[0]), "check intent precedes check commands");
  const checkEvents = [];
  const logs = evidence.map((row, i) => {
    const [start, end] = checks.slice(i * 2, i * 2 + 2);
    equal([start.kind, end.kind], ["check started", "check ended"], "check journal order " + i);
    requireThat(Number.isSafeInteger(start.pid) && start.pid > 0, "check PID " + i);
    for (const event of [start, end]) {
      equal([event.step, event.attempt, event.tree, event.commandIndex, event.pid], ["checks 1", 1, tree, i + 1, start.pid], "check journal identity " + i);
      requireThat(timestamp(event.at), "check event date " + i);
    }
    equal(end.result, row, "check log provenance " + i);
    const startFormat = process.platform === "win32" ? /^\d+$/ : /^[A-Za-z0-9 ]+ \d{2}:\d{2}:\d{2} \d{4}$/;
    requireThat(typeof start.start === "string" && startFormat.test(start.start), "check process start " + i);
    requireThat(process.platform === "win32" ? /^Global\\zodchi-check-[a-f0-9]{32}$/.test(start.job) : start.job === null, "check containment " + i);
    checkEvents.push(
      { ...start, at: "<time>", pid: "<pid>", start: "<process start>", job: start.job === null ? null : "<job>" },
      { ...end, at: "<time>", pid: "<pid>", result: { ...end.result, log: "<log>", ms: "<duration>" } },
    );
    return read(row.log, "check log " + i);
  });

  if (isolated) {
    equal(bytes(observations[1].value, "allow-list observation"), logs[0], "recorded allow-list log");
    const text = utf8(logs[0], "allow-list log");
    requireThat(text.includes("word(s) allowed"), "allow-list report");
    const prefix = "note: no private deny-list at " + path.join(home, ".zodchi", "private-words.txt") + "; only generic patterns were checked";
    requireThat(text.startsWith(prefix + "\n") || text.startsWith(prefix + "\r\n"), "allow-list log deny-list location");
    logs[0] = Buffer.from("note: no private deny-list at <deny-list>; only generic patterns were checked" + text.slice(prefix.length));
    observations[1].value = logs[0];
  } else {
    equal(bytes(observations[3].value, "private log observation"), logs[2], "recorded private log");
    requireThat(utf8(logs[2], "private log").includes(pemBody), "retained private log");
    const log = utf8(logs[0], "Git check log");
    const lines = log.match(/^src\/math\.mjs(\r?\n)([^\r\n]+)(\r?\n)([a-f0-9]{40})(\r?\n)$/);
    requireThat(lines, "Git check log structure");
    equal([lines[2], lines[4]], [slash(checkout), tree], "Git check log path and tree");
    logs[0] = Buffer.from("src/math.mjs" + lines[1] + "<checkout>" + lines[3] + tree + lines[5]);
    equal(read(path.join(repo, "src", "other.mjs"), "neighbor artifact"), Buffer.from(neighbor), "recorded neighboring worktree");
    const turns = rows(path.join(dir, "codex-home", "fake-turns.jsonl"));
    const observed = observations[2].value;
    equal(turns.map(turn => turn.step), reviewSteps, "model turn order");
    equal([observed.steps, observed.turn], [reviewSteps, turns[1]], "recorded review turn");
    observations[2].value = { ...observed, turn: reviewTurn(observed.turn, repo, run, commit, tree, round.verification) };
  }
  flow.stdoutBytes = Buffer.from(rewrite(stdout));
  flow.stderrBytes = Buffer.from(progress(utf8(flow.stderrBytes, "progress"), run, isolated));
  return {
    ...record, root: "<root>", commands, observations, checkEvents, logs, metadata,
    runReceipt: runFields.rewrite(receiptBytes),
  };
}

function reviewTurn(turn, repo, run, commit, tree, verification) {
  requireThat(Number.isSafeInteger(turn.pid) && turn.pid > 0, "review turn PID");
  requireThat(timestamp(turn.at), "review turn timestamp");
  const key = "flow-" + run + "-review-1";
  equal(turn.cwd, path.join(repo, ".agent-tmp", "gateway", key), "review turn cwd");
  const header = "Step: review 1 (code-package v1, run " + run + ")\n";
  const prompt = turn.prompt;
  requireThat(typeof prompt === "string" && prompt.startsWith(header), "review turn header");
  requireThat(!prompt.includes(privateWord) && !prompt.includes(pemBody), "private text in review");
  const marker = '<attachment path="verification.json">\n';
  const begin = prompt.indexOf(marker);
  requireThat(begin >= 0 && prompt.indexOf(marker, begin + marker.length) < 0, "review proof attachment");
  const start = begin + marker.length;
  const end = prompt.indexOf("\n</attachment>", start);
  requireThat(end >= start, "review proof attachment terminator");
  const body = prompt.slice(start, end);
  const proof = json(body, "review proof");
  const { bind, rewrite } = bindings(proof, "review proof");
  bind(["commit"], commit);
  equal(proof.tree, tree, "review proof tree");
  equal(proof.verifiedBy, verification.verifiedBy, "review proof verification source");
  equal(proof.commands?.map(row => [row.check, row.exitCode]), [
    ["checks #1", 0], ["args.verify #1", 0], ["args.verify #2", 0],
  ], "review proof command order and exits");
  equal([proof.commands[0].command, proof.commands[0].output], [gitCheck, "src/math.mjs\n<candidate>\n" + tree], "review Git check receipt");
  equal([proof.commands[1].command, proof.commands[1].output], ["node smoke.mjs", "smoke 4"], "review smoke receipt");
  requireThat(proof.commands[2].output?.includes("end of check") && proof.commands[2].output.includes("[private text removed]"), "review sanitized output");
  verification.evidence.forEach((row, i) => bind(["commands", i, "ms"], row.ms));
  const normalized = "Step: review 1 (code-package v1, run \0run\0)\n" +
    prompt.slice(header.length, start) + rewrite(body) + prompt.slice(end);
  return { ...turn, cwd: "<review job>", at: "<time>", pid: "<pid>", prompt: normalized };
}

function progress(text, run, isolated) {
  const lines = text.match(/[^\n]*\n/g) ?? [];
  equal(lines.join(""), text, "stderr progress line endings");
  const prefix = [
    run + ": write · codex/fake-writer " + (isolated ? "xhigh" : "medium") + " · flow-" + run + "-write",
    run + ": review 1 · codex/fake-reviewer high · flow-" + run + "-review-1",
  ];
  const write = lines.findIndex(line => line.startsWith(prefix[0] + "\n") || line.startsWith(prefix[0] + "\r\n"));
  const review = lines.findIndex(line => line.startsWith(prefix[1] + "\n") || line.startsWith(prefix[1] + "\r\n"));
  requireThat(write === 0 && review > write, "stderr model progress");
  return lines.map((line, i) => {
    for (const [index, envelope, role] of [[write, prefix[0], "write"], [review, prefix[1], "review"]]) {
      if (i === index) return "\0" + role + " progress\0" + line.slice(envelope.length);
    }
    // The guard reports its mode on the write turn. Preserve the message.
    if (i === write + 1 && i < review &&
        (line.startsWith(run + ": write · native writer build guard active") ||
         line.startsWith(run + ": write · rule-only writer build enforcement ("))) {
      return "\0run\0" + line.slice(run.length);
    }
    return line;
  }).join("");
}

export function compare(left, right, nodeExe, rustExe) {
  requireThat(scenarios.includes(left?.scenario), "unsupported scenario");
  equal(left.scenario, right?.scenario, "scenario ID");
  for (const { root } of [left, right]) {
    requireThat(typeof root === "string" && path.resolve(root) === root && !/^[\\/]{2}[?.][\\/]/.test(root), "root form");
    equal(fs.realpathSync.native(root), root, "root route");
  }
  const separation = path.relative(left.root, right.root);
  const reverse = path.relative(right.root, left.root);
  const outside = p => path.isAbsolute(p) || p === ".." || p.startsWith(".." + path.sep);
  requireThat(outside(separation) && outside(reverse), "independent scratch roots");
  const a = observe(left, nodeExe);
  const b = observe(right, rustExe);
  for (const [i, command] of a.commands.entries()) {
    equal(command, b.commands[i], "command bytes or fields at " + i);
  }
  equal(a.observations, b.observations, "ordered observations");
  equal(a.logs, b.logs, "ordered check logs");
  equal(a.checkEvents, b.checkEvents, "ordered check journal records");
  equal(a.metadata, b.metadata, "commit metadata");
  // Also compare additional record fields carried by the runners.
  equal(a, b, "record fields");
}
