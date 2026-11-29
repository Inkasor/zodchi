import fs from "node:fs";
import path from "node:path";
import { isDeepStrictEqual } from "node:util";

const NESTED_RUSTC_SOURCE = `const { spawnSync } = require("node:child_process");
const child = spawnSync("rustc", ["--version", "private-fixture-tool-arg"], { encoding: "utf8" });
process.stderr.write(child.stderr || child.error?.message || "");
process.exit(child.status ?? 1);`;

export default function register({ scenario, flowWorld, gitOut, zodchi, FIXED, samePath }) {
  scenario("flow-writer-env", "the writer environment and native build guard stay pinned through resume", async (t) => {
    const f = flowWorld(t, "flow-writer-env");
    const toolBin = path.join(f.w.dir, "fixture-tools");
    const ext = process.platform === "win32" ? ".exe" : "";
    fs.mkdirSync(toolBin);
    // Exercise native PATH lookup with executables that need no Rust toolchain in the fixture HOME.
    for (const tool of ["cargo", "rustc"]) {
      const file = path.join(toolBin, tool + ext);
      fs.copyFileSync(process.execPath, file);
      if (process.platform !== "win32") fs.chmodSync(file, 0o755);
    }
    const pathKey = process.platform === "win32"
      ? Object.keys(f.w.env).find(key => key.toUpperCase() === "PATH") ?? "PATH"
      : "PATH";
    f.w.env[pathKey] = [toolBin, f.w.env[pathKey]].filter(Boolean).join(path.delimiter);

    const config = path.join(f.r, ".zodchi", "verify.json");
    const writerEnv = { CARGO_TARGET_DIR: "{writerCache}/target", CARGO_BUILD_JOBS: "4" };
    const privateWord = "fixturewriterlabel";
    const privateName = `${privateWord.toUpperCase()}_BUILD_MODE`;
    const privateValue = "fixture-mode";
    const setup = "node writer-env-fixture.mjs setup";
    const verify = "node writer-env-fixture.mjs verify";
    fs.writeFileSync(path.join(f.w.zhome, "private-words.txt"), `${privateWord}\n`);
    fs.mkdirSync(path.dirname(config), { recursive: true });
    fs.writeFileSync(config, JSON.stringify({
      env: { FLOW_CHECK_CACHE: "{cache}", CARGO_BUILD_JOBS: "6" },
      writerEnv: { ...writerEnv, [privateName]: privateValue },
      writerBlockedTools: ["cargo", "rustc", "cargo"],
      setup: [setup],
    }));
    fs.writeFileSync(path.join(f.r, "writer-env-fixture.mjs"), `import assert from "node:assert/strict";
      import fs from "node:fs";
      import path from "node:path";
      import { spawnSync } from "node:child_process";
      const { CARGO_BUILD_JOBS: jobs, CARGO_TARGET_DIR: target, FLOW_CHECK_CACHE: checkCache } = process.env;
      const spawn = (tool, args, env) => spawnSync(tool, args, { env, encoding: "utf8", timeout: 15000, windowsHide: true });
      if (process.argv[2] === "setup") {
        assert.ok(path.isAbsolute(checkCache));
        assert.equal(jobs, "4");
        assert.equal(path.normalize(target), path.join(checkCache, "writer", "target"));
        assert.ok(fs.statSync(path.dirname(target)).isDirectory());
        fs.writeFileSync(path.join(path.dirname(target), "setup-ready"), "ready");
      } else if (process.argv[2] === "verify") {
        assert.ok(path.isAbsolute(checkCache));
        assert.equal(jobs, "6");
        assert.equal(target, undefined);
        for (const tool of ["cargo", "rustc"]) {
          const expected = fs.realpathSync.native(path.join(${JSON.stringify(toolBin)}, tool + ${JSON.stringify(ext)}));
          const allowed = spawn(tool, ["-p", "require('node:fs').realpathSync.native(process.execPath)"], process.env);
          assert.equal(allowed.status, 0, allowed.stderr || allowed.error?.message);
          assert.equal(allowed.stdout.trim(), expected, tool + " resolves to the permitted fixture executable");
        }
        for (const step of ["write", "write continue 1"]) {
          assert.equal(fs.readFileSync(path.join(checkCache, "writer", step + "-guarded"), "utf8"), "guarded");
        }
      } else {
        // The fake app-server records thread/start config. Apply its shell settings to real child processes.
        const turn = fs.readFileSync(path.join(process.env.CODEX_HOME, "fake-turns.jsonl"), "utf8")
          .trim().split("\\n").map(JSON.parse).at(-1);
        const set = turn.config["shell_environment_policy.set"];
        const env = { ...process.env };
        for (const key of Object.keys(env)) {
          if (process.platform === "win32" && Object.keys(set).some(name => name.toUpperCase() === key.toUpperCase())) {
            delete env[key];
          }
        }
        Object.assign(env, set);
        const denied = (result, tool) => {
          assert.equal(result.status, 126, result.stderr || result.error?.message);
          assert.ok(result.stderr.includes(tool + " is blocked during the writer turn"));
          assert.ok(result.stderr.includes("Flow runs the configured checks after handoff"));
          assert.ok(!result.stderr.includes("receipt could not be recorded"));
        };
        denied(spawn("cargo", ["--version", "private-fixture-tool-arg"], env), "cargo");
        denied(spawn("node", ["-e", ${JSON.stringify(NESTED_RUSTC_SOURCE)}], env), "rustc");
        assert.equal(spawn("node", ["-e", "process.stdout.write('benign')"], env).stdout, "benign");
        const inbox = turn.config["sandbox_workspace_write.writable_roots"].at(-1);
        fs.writeFileSync(path.join(inbox, "0".repeat(32) + ".json"), JSON.stringify({ tool: "node", invokedAtMs: Date.now() }));
        fs.writeFileSync(path.join(inbox, "1".repeat(32) + ".json"), JSON.stringify({
          tool: "cargo", invokedAtMs: Date.now(), path: turn.cwd,
        }));
        fs.writeFileSync(path.join(inbox, "." + "2".repeat(32) + ".tmp"), JSON.stringify({ tool: "cargo", invokedAtMs: Date.now() }));
        fs.writeFileSync(path.join(path.dirname(set.CARGO_TARGET_DIR), turn.step + "-guarded"), "guarded");
      }
    `);
    gitOut(f.r, ["add", "--", ".zodchi/verify.json", "writer-env-fixture.mjs"]);
    gitOut(f.r, ["commit", "-qm", "Declare the writer environment and a setup fixture"]);

    const report = (status, flowWrites) => ({
      status, flowWrites, flowNodeTest: "writer-env-fixture.mjs",
      summary: "Clamp implementation", criteria: [], questions: [], changedFiles: [], checks: [],
    });
    f.answer("write", report("more", { "src/math.mjs": FIXED }));
    f.answer("write continue 1", report("done", {}));
    f.answer("review 1", f.review("approved"));
    const cut = await f.flow(["--args", f.args({ mode: "agent", verify: [verify] })], { ZODCHI_FLOW_CUT: "submit write" });
    t.eq(cut.code, 75, "the package reaches its first writer turn after setup");
    fs.writeFileSync(config, JSON.stringify({ writerEnv: { CARGO_BUILD_JOBS: "1" } }));
    const [id] = fs.readdirSync(path.join(f.w.zhome, "flows"));
    const completed = await f.flow(["--resume", id], { ZODCHI_FLOW_CUT: "writer guard completed write continue 1" });
    t.eq(completed.code, 75, "the continuation invokes the stand-ins before the cut");
    const status = async () => (await zodchi(t, f.w, ["flow", "status", id], { cwd: f.r })).json;
    t.eq((await status()).writerToolDenials?.count, 2, "the first turn projected receipts and the cut interrupted the second projection");
    const result = await f.flow(["--resume", id]);
    t.eq([result.code, result.json?.approved], [0, true], "the resumed package finishes with passing checks");
    const verified = result.json.verification.evidence.filter(e => e.source === "args.verify");
    t.eq(verified.map(e => [e.command, e.exitCode]), [[verify, 0]], "engine verification runs with the check environment");

    const run = JSON.parse(fs.readFileSync(path.join(result.json.journal, "run.json"), "utf8"));
    const checkCache = run.verificationPlan.env.FLOW_CHECK_CACHE;
    const cache = path.join(checkCache, "writer");
    t.eq(run.verificationPlan.writerBlockedTools, ["cargo", "rustc"], "the run retains and deduplicates the tool policy from the base");
    t.ok(samePath(path.dirname(checkCache), path.join(f.w.zhome, "flow-cache")), "the check cache is under the Zodchi home");
    t.ok(samePath(run.verificationPlan.writerCache, cache), "the pinned writer cache uses the same repo slug");
    t.eq(fs.readFileSync(path.join(cache, "setup-ready"), "utf8"), "ready", "setup writes to the resolved writer cache");

    const turns = fs.readFileSync(path.join(f.w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    t.eq(turns.map(turn => turn.step), ["write", "write continue 1", "review 1"], "each turn runs once");
    for (const turn of turns.slice(0, 2)) {
      const env = turn.config["shell_environment_policy.set"];
      const roots = turn.config["sandbox_workspace_write.writable_roots"];
      t.eq(Object.keys(env).sort(), [...Object.keys(writerEnv), privateName, "PATH"].sort(),
        `${turn.step} receives the writer variables and native guard settings`);
      t.eq(env.CARGO_BUILD_JOBS, "4", `${turn.step} receives the pinned job limit`);
      t.ok(samePath(env.CARGO_TARGET_DIR, path.join(cache, "target")), `${turn.step} receives the pinned Cargo target`);
      const token = path.basename(roots[1]);
      const bin = path.join(result.json.journal, "writer-guard-bin", token);
      const [guardPath, normalPath] = env.PATH.split(path.delimiter).map(entry => entry.replace(/^"|"$/g, ""));
      t.ok(samePath(guardPath, bin), `${turn.step} prepends the native stand-ins`);
      t.ok(samePath(normalPath, toolBin), `${turn.step} keeps the normal fixture tools behind the guard`);
      t.ok(roots.length === 2 && samePath(roots[0], cache)
        && samePath(roots[1], path.join(result.json.journal, "writer-guard-inboxes", token)),
      `${turn.step} adds only the per-turn inbox to the existing writer cache root`);
      t.ok(!turn.prompt.includes(token) && !turn.prompt.includes(bin)
        && turn.prompt.includes("Do not build or run tests"), `${turn.step} has the no-build rule with no guard paths or token`);
      t.ok(Object.keys(writerEnv).every(name => turn.prompt.includes(name)) && !turn.prompt.includes(cache),
        `${turn.step} names the variables in the prompt`);
      t.eq(env[privateName], privateValue, `${turn.step} keeps the screened variable in the shell configuration`);
      t.ok(!turn.prompt.toLowerCase().includes(privateWord), `${turn.step} omits the private prefix from the prompt`);
    }
    t.eq(turns[2].config, {}, "the review turn receives neither the writer variables nor the writable root");

    const writers = path.join(f.w.zhome, "flow-writers", id);
    const events = fs.readFileSync(path.join(result.json.journal, "events.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    const writerChecks = events.filter(event => event.kind === "done" && event.result?.checks?.length);
    t.eq(writerChecks.map(event => [event.step, event.result.checks[0].exitCode]),
      [["write", 0], ["write continue 1", 0]], "the guard fixture passes in both writer workspaces");
    const intents = events.filter(event => event.writerBuildGuard?.mode === "native");
    t.eq(intents.map(event => event.step), ["write", "write continue 1"], "both writer turns pin native enforcement");
    t.eq(new Set(intents.map(event => event.writerBuildGuard.token)).size, 2, "each turn has a separate inbox");
    for (const intent of intents) {
      const request = JSON.parse(fs.readFileSync(path.join(result.json.journal, intent.request), "utf8"));
      t.eq(Object.hasOwn(request.role.config["shell_environment_policy.set"], "PATH"), false,
        "the pinned request omits inherited PATH");
    }
    const denials = events.filter(event => event.kind === "writer tool denied");
    const expectedPairs = [["write", "cargo"], ["write", "rustc"], ["write continue 1", "cargo"], ["write continue 1", "rustc"]];
    const byStepThenTool = ([stepA, toolA], [stepB, toolB]) => stepA.localeCompare(stepB) || toolA.localeCompare(toolB);
    t.eq(denials.map(event => [event.step, event.tool]).sort(byStepThenTool), expectedPairs.sort(byStepThenTool),
      "resume projects the complete direct and nested receipts exactly once");
    t.eq(new Set(denials.map(event => event.id)).size, 4, "each invocation gets a unique receipt");
    const fields = ["kind", "id", "runId", "step", "round", "attempt", "tool", "invokedAtMs", "seq", "at"].sort();
    t.ok(denials.every(event => event.runId === id && event.round === 0 && event.attempt === 1
      && isDeepStrictEqual(Object.keys(event).sort(), fields)), "denials contain only the bounded public fields");
    const latest = [...denials].sort((a, b) => b.invokedAtMs - a.invokedAtMs || b.seq - a.seq)[0];
    const expectedDenials = { count: 4, latest };
    t.ok(isDeepStrictEqual((await status()).writerToolDenials, expectedDenials), "status exposes the projected denials");
    t.eq((await f.flow(["--resume", id])).code, 0, "a finished run can be resumed again");
    t.ok(isDeepStrictEqual((await status()).writerToolDenials, expectedDenials), "repeated resume leaves status unchanged");
    t.ok(events.some(event => event.kind === "writer prepared"), "a writer workspace was prepared");
    t.ok(!fs.existsSync(writers), "the finished run has no writer workspace");
    const cleanup = events.find(event => event.kind === "cleanup");
    t.ok(cleanup?.bytesFreed > 0 && cleanup.items.some(item =>
      item.kind === "writer-workspace" && item.removed && samePath(item.path, writers)),
    "the journal records the workspace and its reclaimed bytes");
    const handoff = await zodchi(t, f.w, ["flow", "status", id, "--handoff"], { cwd: f.r });
    t.eq([handoff.code, handoff.json?.status, handoff.json?.verdict],
      [0, "finished", "approved"], "handoff still reports the approved run");
  });
}
