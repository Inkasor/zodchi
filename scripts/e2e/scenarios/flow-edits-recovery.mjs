import fs from "node:fs";
import path from "node:path";

export default function register({ scenario, flowWorld, gitOut, blobOf, zodchi, STUB, FIXED }) {
  const other = "export const other = 1;\n";
  const changedOther = "export const other = 2;\n";
  const edits = (f, path, original, replacements) => ({
    op: "modify", path, from: null, baseBlob: blobOf(f.r, original), content: null, edits: replacements,
  });
  const runId = (f) => fs.readdirSync(path.join(f.w.zhome, "flows"))[0];
  const steps = (t, f, checkpoint) => t.observe(f.w, checkpoint, f.steps());
  const claimStatus = (t, f, checkpoint) => t.observe(f.w, checkpoint, f.claim().status);
  const commits = (t, f) => t.flowGit(f, ["rev-list", `${f.base}..HEAD`]).split("\n").filter(Boolean);
  const readText = (t, f, file, checkpoint) => {
    const bytes = fs.readFileSync(file);
    t.observe(f.w, checkpoint, [...bytes]);
    return bytes.toString("utf8");
  };



  scenario("flow-apply-claim-retry", "a claim conflict retains the patch and retries after the other claim closes", async (t) => {
    const f = flowWorld(t, "flow-apply-claim-retry");
    const normalized = path.resolve(f.r).replaceAll("\\", "/");
    const folded = process.platform === "win32" ? normalized.toLowerCase() : normalized;
    const dir = path.join(f.w.home, ".zodchi", "packages", folded.replace(/[^A-Za-z0-9]/g, "-"));
    fs.mkdirSync(dir, { recursive: true });
    const otherClaim = path.join(dir, "other.json");
    fs.writeFileSync(otherClaim, JSON.stringify({ label: "other", status: "open", files: ["src/other.mjs"] }));
    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED), f.modify("src/other.mjs", other, changedOther)]));
    f.answer("review 1", f.review("approved"));
    const waiting = await f.flow(["--args", f.args({ extendClaim: true })]);
    t.eq([waiting.code, waiting.json.status, claimStatus(t, f, "claimWhileWaiting")], [2, "waiting", "open"], "the conflict parks the run");
    t.ok(waiting.json.question.includes("other"), "the conflicting package is named");
    t.eq(readText(t, f, path.join(f.r, "src/math.mjs"), "mathWhileWaiting"), STUB, "nothing was applied");
    fs.writeFileSync(otherClaim, JSON.stringify({ label: "other", status: "closed", files: ["src/other.mjs"] }));
    const resumed = await f.flow(["--resume", waiting.json.runId]);
    t.eq([resumed.code, resumed.json.approved, steps(t, f, "stepsAfterResume")], [0, true, ["write", "review 1"]], "the saved patch applies without another writer call");
    t.eq(readText(t, f, path.join(f.r, "src/other.mjs"), "otherAfterResume"), changedOther, "the newly available path is applied");
  });



}
