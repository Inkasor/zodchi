import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

export default function ({ scenario, world, repo, prompt, zodchi, ZODCHI, ROOT }) {
  scenario("cli-expert", "one-shot experts submit, deliver, resume and reject unknown models", async (t) => {
    const w = world("cli-expert");
    const cwd = repo(t, w);
    const cli = (args) => zodchi(t, w, args, { cwd });
    const question = prompt(w, "expert.md", "Step: expert (fixture)\nGive an opinion.");
    const out = path.join(w.dir, "opinion.md");
    const single = await cli(["expert", "--model", "astra", "--key", "expert-one", "--prompt", question, "--out", out]);
    t.eq(single.code, 0, "single expert succeeds");
    t.ok(fs.readFileSync(out, "utf8").length > 0, "single answer is delivered");
    t.eq((await cli(["expert", "--model", "astra", "--key", "expert-one", "--prompt", question, "--out", out])).code, 0, "same key resumes the answer");
    const turns = () => fs.readFileSync(path.join(w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    t.eq(turns().length, 1, "reusing the key starts no second model turn");
    const usage = await cli(["--usage"]);
    const expert = usage.json.commands.find((command) => command.name === "expert");
    t.ok(expert.flags.some((flag) => flag.name === "--model" && flag.repeatable) && expert.flags.some((flag) => flag.name === "--detach"), "usage describes expert flags");
    const unknown = await cli(["expert", "--model", "unknown", "--prompt", question]);
    t.eq(unknown.code, 1, "unknown model is refused");
    t.ok(unknown.err.includes("astra"), "diagnostic lists allowed models");
    w.env.ZODCHI_AGENT = "1";
    const unknownAgent = await cli(["expert", "--model", "private-unknown", "--prompt", question]);
    t.eq(JSON.parse(unknownAgent.err).error.kind, "wrong-call", "agent unknown model is a wrong call");
    t.ok(unknownAgent.err.includes("astra") && !unknownAgent.err.includes("private-unknown"), "agent diagnostic lists choices without the rejected name");
    delete w.env.ZODCHI_AGENT;
    const pendingPrompt = prompt(w, "pending.md", "HOLD:expert-pending");
    try {
      const pending = await cli(["expert", "--model", "sol", "--prompt", pendingPrompt, "--wait-sec", "0"]);
      t.eq(pending.code, 3, "unkeyed pending expert exits 3");
      const key = pending.err.match(/Pending job: (\S+)/)?.[1];
      t.ok(Boolean(key), "pending diagnostic supplies the generated key");
      fs.writeFileSync(path.join(w.codex, "fake-release-expert-pending"), "");
      t.eq((await cli(["wait", "--key", key, "--wait-sec", "60"])).code, 0, "generated key collects the pending job");
    } finally {
      fs.writeFileSync(path.join(w.codex, "fake-release-expert-pending"), "");
    }
    const detached = await cli(["expert", "--model", "sol", "--key", "expert-detached", "--prompt", question, "--detach"]);
    t.eq(detached.code, 0, "detached expert is submitted");
    t.eq((await cli(["wait", "--key", "expert-detached", "--wait-sec", "60"])).code, 0, "wait resumes the detached job");
    const home = path.join(w.dir, "claude-fixture");
    fs.mkdirSync(path.join(home, "answers"), { recursive: true });
    fs.writeFileSync(path.join(home, "fake-auth.json"), "{}");
    fs.writeFileSync(path.join(home, "answers", "expert.json"), "Claude opinion");
    w.env.FAKE_CLAUDE_HOME = home;
    w.env.ZODCHI_CLAUDE_BIN = path.join(ROOT, "scripts", "e2e", "fake-claude.mjs");
    fs.writeFileSync(path.join(w.zhome, "flow.json"), JSON.stringify({ claude: true, claudeExperts: true }));
    const dir = path.join(w.dir, "opinions");
    const parallelPrompt = prompt(w, "parallel.md", "Step: expert (fixture)\nHOLD:expert-parallel");
    const bothPromise = cli(["expert", "--model", "astra", "--model", "fable", "--key", "experts", "--prompt", parallelPrompt, "--out", dir]);
    let both;
    try {
      await t.until("Codex entered the held expert turn", () => fs.existsSync(path.join(w.codex, "fake-entered-expert-parallel")));
      await t.until("Claude started before Codex completes", () => fs.existsSync(path.join(home, "calls.jsonl")) && fs.readFileSync(path.join(home, "calls.jsonl"), "utf8").includes('"kind":"call"'));
    } finally {
      fs.writeFileSync(path.join(w.codex, "fake-release-expert-parallel"), "");
      both = await bothPromise;
    }
    t.eq(both.code, 0, "both experts succeed");
    t.ok(fs.existsSync(path.join(dir, "astra.md")) && fs.existsSync(path.join(dir, "fable.md")), "one answer per model");
    const calls = fs.readFileSync(path.join(home, "calls.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    t.ok(calls.some((call) => call.kind === "call" && call.model === "fable"), "Claude receives the selected model");
    const badOut = path.join(w.dir, "not-a-directory");
    fs.writeFileSync(badOut, "file");
    const deliveryPrompt = prompt(w, "delivery-pending.md", "Step: expert (fixture)\nHOLD:expert-delivery");
    try {
      const delivery = await cli(["expert", "--model", "fable", "--model", "astra", "--prompt", deliveryPrompt, "--out", badOut, "--wait-sec", "5"]);
      t.ok(delivery.code !== 0 && delivery.code !== 3, "delivery error precedes the pending result");
      const key = delivery.err.match(/Pending job: (\S+)/)?.[1];
      t.ok(Boolean(key) && key.endsWith("-astra"), "delivery error still reports the generated pending key");
      const completedKey = delivery.err.match(/Undelivered job: (\S+)/)?.[1];
      t.ok(Boolean(completedKey) && completedKey.endsWith("-fable"), "delivery error reports the completed key");
      const recovered = path.join(w.dir, "recovered-opinion.md");
      t.eq((await cli(["wait", "--key", completedKey, "--out", recovered, "--wait-sec", "60"])).code, 0, "wait delivers the completed answer after delivery error");
      t.ok(fs.readFileSync(recovered, "utf8").length > 0, "recovered answer is written");
      fs.writeFileSync(path.join(w.codex, "fake-release-expert-delivery"), "");
      t.eq((await cli(["wait", "--key", key, "--wait-sec", "60"])).code, 0, "wait recovers the pending job after delivery error");
    } finally {
      fs.writeFileSync(path.join(w.codex, "fake-release-expert-delivery"), "");
    }
    const agentDeliveryPrompt = prompt(w, "agent-delivery.md", "Step: expert (fixture)\nHOLD:agent-delivery");
    try {
      w.env.ZODCHI_AGENT = "1";
      const delivery = await cli(["expert", "--model", "fable", "--model", "astra", "--prompt", agentDeliveryPrompt, "--out", badOut, "--wait-sec", "5"]);
      const error = JSON.parse(delivery.err).error;
      t.ok(delivery.code !== 0 && error.kind === "infra", "agent delivery error is one JSON envelope");
      t.ok(error.pendingJobs.length === 1 && error.pendingJobs[0].endsWith("-astra"), "agent delivery error carries the pending key");
      t.ok(error.undeliveredJobs.length === 1 && error.undeliveredJobs[0].endsWith("-fable"), "agent delivery error carries the completed key");
      delete w.env.ZODCHI_AGENT;
      const recovered = path.join(w.dir, "agent-recovered-opinion.md");
      t.eq((await cli(["wait", "--key", error.undeliveredJobs[0], "--out", recovered, "--wait-sec", "60"])).code, 0, "agent delivery key recovers the answer");
      t.ok(fs.readFileSync(recovered, "utf8").length > 0, "agent recovered answer is written");
      fs.writeFileSync(path.join(w.codex, "fake-release-agent-delivery"), "");
      t.eq((await cli(["wait", "--key", error.pendingJobs[0], "--wait-sec", "60"])).code, 0, "agent pending key recovers the job");
    } finally {
      delete w.env.ZODCHI_AGENT;
      fs.writeFileSync(path.join(w.codex, "fake-release-agent-delivery"), "");
    }
    const agentSignInPrompt = prompt(w, "agent-sign-in.md", "Step: expert (fixture)\nHOLD:agent-sign-in");
    try {
      fs.unlinkSync(path.join(home, "fake-auth.json"));
      w.env.ZODCHI_AGENT = "1";
      const signIn = await cli(["expert", "--model", "fable", "--model", "astra", "--prompt", agentSignInPrompt, "--wait-sec", "5"]);
      const { error } = JSON.parse(signIn.err);
      t.eq([signIn.code, error.kind, error.exitCode], [3, "sign-in", 3], "agent sign-in error is one JSON envelope with the existing exit code");
      t.ok(error.pendingJobs.length === 1 && error.pendingJobs[0].endsWith("-astra"), "agent sign-in error carries the pending key");
      delete w.env.ZODCHI_AGENT;
      fs.writeFileSync(path.join(w.codex, "fake-release-agent-sign-in"), "");
      t.eq((await cli(["wait", "--key", error.pendingJobs[0], "--wait-sec", "60"])).code, 0, "agent sign-in pending key recovers the job");
    } finally {
      delete w.env.ZODCHI_AGENT;
      fs.writeFileSync(path.join(home, "fake-auth.json"), "{}");
      fs.writeFileSync(path.join(w.codex, "fake-release-agent-sign-in"), "");
    }
    for (const detach of [false, true]) {
      const tag = detach ? "partial-detach" : "partial-attached";
      const partialPrompt = prompt(w, `${tag}.md`, `HOLD:${tag}`);
      try {
        const partial = await cli(["expert", "--model", "astra", "--model", "fable", "--effort", "ultra", "--prompt", partialPrompt, ...(detach ? ["--detach"] : [])]);
        t.ok(partial.code !== 0, `${tag}: second submission is rejected`);
        t.eq(partial.out, "", `${tag}: stdout contains no receipt or answer`);
        const key = partial.err.match(/Accepted job: (\S+)/)?.[1];
        t.ok(Boolean(key) && key.endsWith("-astra"), `${tag}: accepted generated key is reported`);
        fs.writeFileSync(path.join(w.codex, `fake-release-${tag}`), "");
        t.eq((await cli(["wait", "--key", key, "--wait-sec", "60"])).code, 0, `${tag}: wait recovers the accepted job`);
      } finally {
        fs.writeFileSync(path.join(w.codex, `fake-release-${tag}`), "");
      }
    }
    const agentPartialPrompt = prompt(w, "partial-agent.md", "HOLD:partial-agent");
    try {
      w.env.ZODCHI_AGENT = "1";
      const partial = await cli(["expert", "--model", "astra", "--model", "fable", "--effort", "ultra", "--prompt", agentPartialPrompt]);
      const error = JSON.parse(partial.err).error;
      t.ok(partial.code !== 0 && error.kind === "wrong-call", "agent partial submission is one JSON error");
      t.eq(partial.out, "", "agent partial submission has no stdout receipt");
      t.ok(error.acceptedJobs.length === 1 && error.acceptedJobs[0].endsWith("-astra"), "agent error carries the accepted key");
      delete w.env.ZODCHI_AGENT;
      fs.writeFileSync(path.join(w.codex, "fake-release-partial-agent"), "");
      t.eq((await cli(["wait", "--key", error.acceptedJobs[0], "--wait-sec", "60"])).code, 0, "agent accepted key recovers the job");
    } finally {
      delete w.env.ZODCHI_AGENT;
      fs.writeFileSync(path.join(w.codex, "fake-release-partial-agent"), "");
    }
    const schema = path.join(w.dir, "schema.json");
    fs.writeFileSync(schema, JSON.stringify({ type: "object", properties: { codexHome: { type: "string" } }, required: ["codexHome"] }));
    fs.writeFileSync(path.join(home, "answers", "expert.json"), JSON.stringify({ codexHome: "claude" }));
    const structured = await cli(["expert", "--model", "astra", "--model", "fable", "--key", "expert-json", "--prompt", question, "--schema", schema]);
    t.eq(structured.code, 0, "multiple structured experts succeed");
    const answers = JSON.parse(structured.out);
    t.ok(typeof answers.astra.codexHome === "string" && answers.fable.codexHome === "claude", "stdout is one object of model JSON values");

    fs.writeFileSync(path.join(home, "answers", "expert.exit"), "1");
    const mixedPrompt = prompt(w, "mixed.md", "Step: expert (fixture)\nHOLD:expert-mixed");
    try {
      const mixed = await cli(["expert", "--model", "astra", "--model", "fable", "--key", "expert-mixed", "--prompt", mixedPrompt, "--wait-sec", "5"]);
      t.eq(mixed.code, 3, "pending takes precedence over a later failed model");
      t.ok(mixed.err.includes("expert-mixed-astra"), "mixed outcome reports the pending key");
      const failed = await cli(["job", "--key", "expert-mixed-fable"]);
      t.eq(failed.json.job.status, "failed", "the later model actually failed");
    } finally {
      fs.writeFileSync(path.join(w.codex, "fake-release-expert-mixed"), "");
    }
  });
  scenario("cli-submit-pipe", "the caller gets stdout EOF while the detached job is still running", async (t) => {
    const w = world("cli-submit-pipe");
    const cwd = repo(t, w);
    const key = "pipe";
    const args = ["--role", "ask", "--key", key, "--prompt", prompt(w, "pipe.md", "HOLD:pipe")];
    const child = spawn(ZODCHI, ["submit", ...args], {
      cwd, env: w.env, windowsHide: true, stdio: ["ignore", "pipe", "inherit"],
    });
    let stdout = "";
    let eofAt;
    child.stdout.setEncoding("utf8").on("data", (chunk) => { stdout += chunk; });
    child.stdout.on("end", () => { eofAt = performance.now(); });
    const exit = new Promise((resolve, reject) => {
      child.once("exit", resolve);
      child.once("error", reject);
    });
    let timer;
    const release = () => fs.writeFileSync(path.join(w.codex, "fake-release-pipe"), "");
    try {
      await t.until("the detached worker entered the fake turn", () => fs.existsSync(path.join(w.codex, "fake-entered-pipe")));
      const enteredAt = performance.now();
      // Give the fake a six-second turn. Even a submit that blocks on its child has a finite end.
      timer = setTimeout(release, 6000);
      t.eq(await exit, 0, "submit process exited successfully");
      await t.until("stdout reached EOF", () => eofAt, 8000);
      const elapsed = Math.round(eofAt - enteredAt);
      t.ok(elapsed < 3000, `pipe closed well before the six-second turn ended (offset ${elapsed} ms)`);
      t.eq(JSON.parse(stdout).job.key, key, "the pipe carries the usual JSON");
      const again = await zodchi(t, w, ["submit", "--quiet", ...args], { cwd });
      t.eq(again.code, 0, "quiet submit reads the same running job");
      t.ok(/^pipe running\r?\n$/.test(again.out), "quiet stdout is exactly one key/status line");
      const final = await zodchi(t, w, ["wait", "--key", key, "--wait-sec", "60"], { cwd });
      t.eq(final.code, 0, "the worker completed after its caller exited");
    } finally {
      clearTimeout(timer);
      release();
    }
    const turns = fs.readFileSync(path.join(w.codex, "fake-turns.jsonl"), "utf8").trim().split("\n");
    t.eq(turns.length, 1, "repeat submit ran the model once");
  });

  scenario("cli-status", "poll running and finished keys together, and diagnose unknown keys and bad calls", async (t) => {
    const w = world("cli-status");
    const cwd = repo(t, w);
    const cli = (args) => zodchi(t, w, args, { cwd });
    const done = await cli(["run", "--role", "ask", "--key", "done", "--prompt", prompt(w, "done.md", "finish"), "--wait-sec", "10"]);
    t.eq(done.code, 0, "the first job finished");
    try {
      const sub = await cli(["submit", "--role", "ask", "--key", "live", "--prompt", prompt(w, "live.md", "HOLD:live")]);
      t.eq(sub.code, 0, "the second job was submitted");
      await t.until("the second job is running", () => fs.existsSync(path.join(w.codex, "fake-entered-live")));
      const lines = await cli(["status", "live", "done"]);
      t.eq(lines.code, 0, "polling succeeds for both states");
      t.ok(/^live running \d+s\r?\ndone succeeded \d+s\r?\n$/.test(lines.out), "one elapsed time and status per key, in order");
      const json = await cli(["status", "done", "--json", "live"]);
      t.eq(json.code, 0, "JSON poll succeeds");
      t.eq(json.json.map(({ key, status }) => [key, status]), [["done", "succeeded"], ["live", "running"]], "one ordered JSON array");
      t.ok(json.json.every((row) => Number.isInteger(row.elapsedSeconds) && row.elapsedSeconds >= 0), "JSON elapsed times are seconds");
      const mixed = await cli(["status", "live", "missing", "done"]);
      t.eq(mixed.code, 2, "a missing key makes the poll exit 2");
      t.ok(mixed.err.includes("No job missing") && /^live running \d+s\r?\ndone succeeded \d+s\r?\n$/.test(mixed.out), "the missing key is diagnosed and both known keys are printed");
      for (const args of [[], ["--json"], ["--root"], ["--bad", "live"]]) {
        t.eq((await cli(["status", ...args])).code, 2, "a malformed status call exits 2");
      }
      for (const args of [["job"], ["wait", "--wait-sec", "0"]]) {
        t.eq((await cli([...args, "--key", "live"])).code, 3, "existing running-job exit code");
      }
    } finally {
      fs.writeFileSync(path.join(w.codex, "fake-release-live"), "");
    }
    t.eq((await cli(["wait", "--key", "live", "--wait-sec", "60"])).code, 0, "the second job finished");
  });
}
