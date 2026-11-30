import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { compare, scenarios } from "./flow-check-records.mjs";

const [fork, scenario] = scenarios;
const gitCheck = "git diff --quiet HEAD -- && git ls-files --error-unmatch src/math.mjs && git rev-parse --show-toplevel 'HEAD^{tree}'";
const privateWord = "review-fixture-private-word";
const body = "fixture-body-must-stay-local";
const type = ["PRIVATE", "KEY"].join(" ");
const privateLines = [privateWord, "-----BEGIN " + type + "-----", body, "-----END " + type + "-----", "end of check"];
const privateCheck = "printf '%s\\n' " + privateLines.map(line => "'" + line + "'").join(" ");
const neighbor = "export const other = 'staged elsewhere';\n";
const fixed = "export const clamp = (x, lo, hi) => Math.min(hi, Math.max(lo, x));\n";
const staged = ["diff", "--cached", "--name-only"];
const branch = "refs/heads/main";
const names = [
  "the fixture copy has the seed baseline commit",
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
];

const array = text => [...Buffer.from(text)];
const stringify = value => JSON.stringify(value, null, 2);
const slash = file => file.replaceAll("\\", "/");
function put(file, content) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, content);
}

function fixture(root, second) {
  const dir = path.join(root, scenario);
  const seed = path.join(root, "flow-seed", "repo");
  const repo = path.join(dir, "repo");
  const dist = path.join(dir, "zodchi-home");
  const run = "20260101-00000" + second + "-abcdef";
  const timestamp = "2026-01-01T00:00:0" + second + ".000Z";
  const executable = path.join(root, "product", "zodchi" + (process.platform === "win32" ? ".exe" : ""));
  const args = path.join(dir, "args-00000000-0000-4000-8000-00000000000" + second + ".json");
  const git = (cwd, argv, time = "2026-01-01T00:00:00.000Z") => {
    const result = spawnSync("git", argv, {
      cwd, windowsHide: true, env: { ...process.env, GIT_CONFIG_GLOBAL: path.join(root, "absent-git-config"),
        GIT_CONFIG_NOSYSTEM: "1", GIT_AUTHOR_DATE: time, GIT_COMMITTER_DATE: time, TZ: "UTC" },
    });
    assert.equal(result.status, 0, result.stderr?.toString());
    return result.stdout.toString("utf8");
  };
  const recorded = (program, argv, cwd, stdout = "", stderr = "") => ({
    program, argv, cwd, code: 0, timedOut: false, stdoutBytes: array(stdout), stderrBytes: array(stderr),
    ...(program !== "git" && { stdout, stderr }),
  });
  const init = ["-c", "init.defaultBranch=main", "init", "-q", seed];
  const boot = git(root, init);
  git(seed, ["config", "user.name", "Fixture"]);
  git(seed, ["config", "user.email", "fixture" + "@" + "example.org"]);
  git(seed, ["config", "core.autocrlf", "false"]);
  put(path.join(seed, "src", "math.mjs"), "export const clamp = x => x;\n");
  put(path.join(seed, "src", "other.mjs"), "export const other = 1;\n");
  git(seed, ["add", "-A"]);
  git(seed, ["commit", "-qm", "baseline"]);
  const base = git(seed, ["rev-parse", "HEAD"]).trim();
  const baseBlob = git(seed, ["rev-parse", "HEAD:src/math.mjs"]).trim();
  fs.cpSync(seed, repo, { recursive: true });
  put(path.join(repo, "src", "other.mjs"), neighbor);
  const add = ["add", "--", "src/other.mjs"];
  const added = git(repo, add);
  const before = git(repo, staged);
  put(path.join(repo, "src", "math.mjs"), fixed);
  git(repo, ["commit", "-qm", "clamp: round 1", "--only", "--", "src/math.mjs"], timestamp.replace(".000", ""));
  const commit = git(repo, ["rev-parse", "HEAD"]).trim();
  const treeOut = git(repo, ["rev-parse", "HEAD^{tree}"]);
  const tree = treeOut.trim();
  const after = git(repo, staged);

  const input = { label: "clamp", brief: path.join(dir, "brief.md"), repo, files: ["src/math.mjs"],
    checks: [gitCheck], verify: ["node smoke.mjs", privateCheck] };
  const argsText = JSON.stringify(input);
  put(args, argsText);
  const journal = path.join(dist, "flows", run);
  const folded = process.platform === "win32" ? slash(repo).toLowerCase() : repo;
  const hash = createHash("sha256").update(folded).digest("hex");
  const slug = folded.replace(/[^A-Za-z0-9]/g, "-").slice(-16) + "-" + hash.slice(0, 12);
  const checkout = path.join(dist, "flow-checks", slug, "checkout");
  const evidence = [gitCheck, "node smoke.mjs", privateCheck].map((command, i) => ({
    command, source: i ? "args.verify" : "checks", exitCode: 0,
    log: journal + path.sep + "logs/checks-1" + path.sep + (i ? "args-verify-" + i : "checks-1") + ".log",
    ms: 5 * second + i, note: "",
  }));
  const outputs = ["src/math.mjs\n" + slash(checkout) + "\n" + tree + "\n", "smoke 4\n", privateLines.join("\n") + "\n"];
  evidence.forEach((entry, i) => put(entry.log, outputs[i]));
  const checks = { ok: true, tree, checkout, evidence };
  const verification = { tree, checkout, evidence, verifiedBy: "checks+verify" };
  const data = { verdict: "approved", approved: true, mode: "expert", runId: run, journal, base,
    write: { changed: [slash(repo) + "/src/math.mjs"] },
    rounds: [{ n: 1, verdict: "approved", review: { verdict: "approved", reviewFile: journal + path.sep + "reviews/review-1.json" },
      commit: { commit, tree, parent: base, files: ["src/math.mjs"] }, checks, verification }],
    verification };
  const resultFile = path.join(journal, "result.json");
  put(resultFile, stringify(data));
  put(path.join(journal, "run.json"), stringify({
    runId: run, repo, base, branch, isolated: false, createdAt: timestamp, inputs: { args: input, brief: input.brief },
  }));
  const events = [{ kind: "intent", effect: "run checks", step: "checks 1", tree, round: 1, attempt: 1 }];
  for (const [i, result] of evidence.entries()) {
    const identity = { step: "checks 1", attempt: 1, tree, commandIndex: i + 1, pid: second + i, at: timestamp };
    const start = process.platform === "win32" ? "134116992000000000" : "Thu Jan  1 00:00:01 2026";
    const job = process.platform === "win32" ? "Global\\zodchi-check-" + "a".repeat(32) : null;
    events.push({ ...identity, kind: "check started", start, job }, { ...identity, kind: "check ended", result });
  }
  const eventsFile = path.join(journal, "events.jsonl");
  put(eventsFile, events.map(event => JSON.stringify(event)).join("\n") + "\n");

  const proof = { commit, tree, verifiedBy: verification.verifiedBy,
    commands: evidence.map(({ command, ms }, i) => ({
      check: ["checks #1", "args.verify #1", "args.verify #2"][i],
      command: i === 2 ? "[private text removed]" : command, ms, exitCode: 0,
      output: ["src/math.mjs\n<candidate>\n" + tree, "smoke 4", "[private text removed]\nend of check"][i],
    })),
  };
  const turn = { step: "review 1", at: timestamp, pid: 100 + second,
    cwd: path.join(repo, ".agent-tmp", "gateway", "flow-" + run + "-review-1"),
    prompt: "Step: review 1 (code-package v1, run " + run + ')\n<attachment path="verification.json">\n' +
      stringify(proof) + "\n</attachment>\n" };
  const turnsFile = path.join(dir, "codex-home", "fake-turns.jsonl");
  const saveTurn = () => put(turnsFile, '{"step":"write"}\n' + JSON.stringify(turn) + "\n");
  saveTurn();
  const progress = run + ": write · codex/fake-writer medium · flow-" + run + "-write\n" +
    run + ": review 1 · codex/fake-reviewer high · flow-" + run + "-review-1\n";
  const gitRecord = (argv, stdout) => recorded("git", ["-C", repo, ...argv], repo, stdout);
  const observation = (name, afterCommands, value) => ({ fixture: scenario, name, afterCommands, value });
  const record = {
    scenario, verdict: "pass", root,
    commands: [
      recorded("git", init, root, boot), gitRecord(add, added), gitRecord(staged, before),
      recorded(executable, ["flow", "code-package", "--args", args], repo, stringify(data) + "\n", progress),
      gitRecord(["rev-parse", "HEAD^{tree}"], treeOut), gitRecord(staged, after),
    ],
    assertions: ["git init repo", "the fixture has its baseline commit " + base, ...names].map(name => ({ name, passed: true })),
    observations: [
      observation("writerChange", 3, { op: "modify", path: "src/math.mjs", from: null, baseBlob, content: fixed }),
      observation("args", 3, array(argsText)), observation("reviewTurn", 4, { steps: ["write", "review 1"], turn }),
      observation("rawPrivateLog", 5, array(outputs[2])), observation("neighborWorktree", 6, array(neighbor)),
    ],
  };
  return { executable, record, evidence, data, events, eventsFile, resultFile, proof, turn, saveTurn };
}

test("compares independent fixtures and rejects command, assertion and artifact drift", t => {
  const temp = fs.realpathSync.native(fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-check-records-")));
  t.after(() => fs.rmSync(temp, { recursive: true, force: true }));
  const lanes = ["node", "native"].map((name, i) => {
    const root = path.join(temp, name);
    fs.mkdirSync(root);
    return fixture(root, i + 1);
  });
  const [left, right] = lanes;
  const compareWith = record => compare(left.record, record, left.executable, right.executable);
  compareWith(right.record);

  function rejects(mutate, error) {
    const record = structuredClone(right.record);
    mutate(record);
    assert.throws(() => compareWith(record), error);
  }
  rejects(record => { record.scenario = fork; }, /scenario ID/);
  rejects(record => { record.verdict = "fail"; }, /scenario verdict/);
  rejects(record => { record.commands.pop(); }, /command count/);
  rejects(record => { record.commands[3].program = left.executable; }, /executable at 3/);
  rejects(record => { record.commands[3].argv[3] = left.record.commands[3].argv[3]; }, /args path/);
  rejects(record => { record.commands[3].cwd = left.record.commands[3].cwd; }, /cwd at 3/);
  rejects(record => { record.commands[4].timedOut = true; }, /exit at 4/);
  rejects(record => { record.commands[2].stderrBytes.push(42); }, /command bytes or fields at 2/);
  rejects(record => { record.assertions[4].name += " changed"; }, /ordered assertions/);
  rejects(record => { record.observations.splice(1, 1); }, /observation count/);
  rejects(record => { record.observations.push(record.observations[0]); }, /observation count/);
  rejects(record => { [record.observations[1], record.observations[2]] = [record.observations[2], record.observations[1]]; }, /observation position/);
  rejects(record => { record.observations[0].value.baseBlob = "a".repeat(40); }, /writer patch input/);
  rejects(record => { record.observations[3].value.push(42); }, /recorded private log/);
  rejects(record => { record.observations[4].value[0] ^= 1; }, /neighbor contents/);
  rejects(record => { record.observations[2].value.turn.prompt += "drift"; }, /recorded review turn/);

  const prompt = right.turn.prompt;
  const oldProof = stringify(right.proof);
  right.proof.extraReceipt = { output: "changed" };
  right.turn.prompt = prompt.replace(oldProof, stringify(right.proof));
  right.saveTurn();
  assert.throws(() => compareWith(right.record), /ordered observations/);
  right.turn.prompt = prompt;
  right.saveTurn();

  const [start, end] = right.events.splice(1, 2);
  const saveEvents = () => put(right.eventsFile, right.events.map(event => JSON.stringify(event)).join("\n") + "\n");
  saveEvents();
  assert.throws(() => compareWith(right.record), /check journal event count/);
  right.events.splice(1, 0, start, end);
  saveEvents();

  const command = right.record.commands[3];
  function saveResult() {
    put(right.resultFile, stringify(right.data));
    command.stdout = stringify(right.data) + "\n";
    command.stdoutBytes = array(command.stdout);
  }
  const log = right.evidence[2].log;
  right.evidence[2].log = right.evidence[1].log;
  saveResult();
  assert.throws(() => compareWith(right.record), /evidence\.2\.log/);
  right.evidence[2].log = log;
  saveResult();

  right.data.extraEvidence = { kept: "drift" };
  saveResult();
  assert.throws(() => compareWith(right.record), /command bytes or fields at 3/);
  delete right.data.extraEvidence;
  saveResult();
  put(right.evidence[1].log, "smoke 5\n");
  assert.throws(() => compareWith(right.record), /ordered check logs/);
});
