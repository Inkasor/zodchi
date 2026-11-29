import fs from "node:fs";
import path from "node:path";

export default function ({ scenario, flowWorld, gitOut, STUB, FIXED, ROOT }) {
  scenario("flow-review-check-records", "review receives the check record for the committed tree, with private text removed", async t => {
    const f = flowWorld(t, "flow-review-check-records");
    const neighbor = "export const other = 'staged elsewhere';\n";
    fs.writeFileSync(path.join(f.r, "src", "other.mjs"), neighbor);
    gitOut(f.r, ["add", "--", "src/other.mjs"], undefined, f.w);
    t.eq(gitOut(f.r, ["diff", "--cached", "--name-only"], undefined, f.w), "src/other.mjs", "a neighboring change is staged");

    const privateWord = "review-fixture-private-word";
    const pemBody = "fixture-body-must-stay-local";
    const keyType = ["PRIVATE", "KEY"].join(" ");
    fs.writeFileSync(path.join(f.w.zhome, "private-words.txt"), privateWord + "\n");
    const gitCheck = "git diff --quiet HEAD -- && git ls-files --error-unmatch src/math.mjs && git rev-parse --show-toplevel 'HEAD^{tree}'";
    const privateCheck = "printf '%s\\n' " +
      [privateWord, `-----BEGIN ${keyType}-----`, pemBody, `-----END ${keyType}-----`, "end of check"]
        .map(line => `'${line}'`).join(" ");
    const change = f.modify("src/math.mjs", STUB, FIXED);
    if (t.recordingFlow) t.observe(f.w, "writerChange", change);
    f.answer("write", f.patch([change]));
    f.answer("review 1", f.review("approved"));
    const args = f.args({ checks: [gitCheck], verify: ["node smoke.mjs", privateCheck] });
    if (t.recordingFlow) t.observeFile(f.w, "args", args);
    const res = await f.flow(["--args", args]);
    t.eq([res.code, res.json?.verdict], [0, "approved"], "the Git-dependent check and both verification commands pass");
    const { checks, commit } = res.json.rounds[0];

    const turns = fs.readFileSync(path.join(f.w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n").map(line => JSON.parse(line));
    const turn = turns.find(turn => turn.step === "review 1");
    if (t.recordingFlow) t.observe(f.w, "reviewTurn", { steps: turns.map(row => row.step), turn });
    const { prompt } = turn;
    const attachment = prompt.match(/<attachment path="verification\.json">\n([\s\S]*?)\n<\/attachment>/);
    t.ok(attachment, "the review has a separate JSON attachment with the engine records");
    const proof = JSON.parse(attachment[1]);
    t.eq([proof.commit, proof.tree], [commit.commit, checks.tree], "the attachment names the checked commit and tree");
    t.eq(proof.tree, gitOut(f.r, ["rev-parse", "HEAD^{tree}"], undefined, f.w), "the real commit has the checked tree");
    t.eq(proof.commands.map(command => [command.check, command.exitCode]), [
      ["checks #1", 0], ["args.verify #1", 0], ["args.verify #2", 0],
    ], "the receipt records a code for each command");
    t.eq(proof.commands[0].command, gitCheck, "the receipt names the Git check");
    t.eq(proof.commands[0].output, ["src/math.mjs", "<candidate>", checks.tree].join("\n"), "Git sees the candidate index and tree");
    t.eq([proof.commands[1].command, proof.commands[1].output], ["node smoke.mjs", "smoke 4"], "the receipt names verify and preserves its output");
    t.ok(proof.commands[2].output.includes("end of check") && proof.commands[2].output.includes("[private text removed]"), "sanitized output preserves public lines");
    t.ok(!prompt.includes(privateWord) && !prompt.includes(pemBody), "neither the command nor output exposes private text");
    const log = fs.readFileSync(checks.evidence[2].log);
    if (t.recordingFlow) t.observe(f.w, "rawPrivateLog", [...log]);
    t.ok(log.toString("utf8").includes(pemBody), "the raw local log is retained");
    t.eq(gitOut(f.r, ["diff", "--cached", "--name-only"], undefined, f.w), "src/other.mjs", "the neighboring staged change is preserved");
    const file = fs.readFileSync(path.join(f.r, "src", "other.mjs"));
    if (t.recordingFlow) t.observe(f.w, "neighborWorktree", [...file]);
    t.eq(file.toString("utf8"), neighbor, "the neighboring worktree file is preserved");
  });
}
