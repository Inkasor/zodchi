import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import zlib from "node:zlib";
import { pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { execFileSync, spawnSync } from "node:child_process";

export default function register({ scenario, scratch, ROOT, ZODCHI, flowWorld, run, FIXED, STUB, zodchi, FAKE_FLOW, samePath }) {
  const catalogFile = "workflows/catalog.json";
  const release = (args) => JSON.parse(execFileSync(ZODCHI, ["release", ...args], {
    cwd: ROOT, encoding: "utf8", windowsHide: true,
  }));
  let builtBundle;
  const releaseBundle = () => builtBundle ??= release(["build", "--out", path.join(scratch, "flow-release"), "--archive"]);

  function researchFixture(t, name, count = 1) {
    const f = flowWorld(t, name);
    const file = name => path.join(f.w.dir, name);
    const tmp = path.join(f.r, ".agent-tmp", "working-notes");
    const args = file("research.json");
    const attachment = file("source.txt");
    fs.writeFileSync(attachment, "Both shelves are level.");
    fs.writeFileSync(args, JSON.stringify({ repo: f.r, tmp, label: "shelves", request: f.brief,
      questions: Array.from({ length: count }, (_, i) => ({ file: f.brief, title: `Shelf ${i + 1}` })),
      attachments: [attachment], allowNoScrub: true }));
    f.answer("constraints", { complete: true, constraints: [] });
    const call = (argv, env = {}) => zodchi(t, f.w, ["flow", ...argv], { cwd: f.r, env: { ...f.w.env, ...env } });
    const flows = path.join(f.w.zhome, "flows");
    return { f, file, args, tmp, flows, attachment, call };
  }

  scenario("flow-research-drain-failed-peer", "an unknown expert drains a pre-turn failure without a retry", async t => {
    const { f, file, args, flows, call } = researchFixture(t, "research-drain", 3);
    const release = file("release");
    t.cleanups.push(() => fs.writeFileSync(release, ""));
    f.answer("ask q1", { flowHang: true });
    f.w.env.ZODCHI_CODEX_BIN = file("disconnect.mjs");
    fs.writeFileSync(f.w.env.ZODCHI_CODEX_BIN, `
      import fs from "node:fs";
      if (process.cwd().endsWith("-ask-q2")) process.exit(1);
      if (process.cwd().endsWith("-ask-q1")) {
        setInterval(() => { if (fs.existsSync(${JSON.stringify(release)})) process.exit(1); }, 25).unref();
      }
      await import(${JSON.stringify(pathToFileURL(FAKE_FLOW).href)});
    `);
    t.eq((await call(["research", "--args", args], { ZODCHI_FLOW_CUT: "submit ask q2" })).code, 75, "both experts were submitted");
    const [id] = fs.readdirSync(flows);
    const final = q => path.join(f.r, ".agent-tmp", "gateway", `flow-${id}-ask-q${q}`, "final.json");
    await t.until("first expert received its turn", () => f.steps().includes("ask q1"));
    await t.until("peer failed before requesting its turn", () => fs.existsSync(final(2)));
    const peer = JSON.parse(fs.readFileSync(final(2), "utf8"));
    t.eq([peer.status, peer.turnRequestedAt, peer.turnStartedAt], ["failed", null, null], "the peer alone qualifies for retry");
    fs.writeFileSync(release, "");
    await t.until("first transport closed", () => fs.existsSync(final(1)));
    const result = await call(["research", "--resume", id]);
    t.eq([result.code, result.json?.jobKey], [2, `flow-${id}-ask-q1`], "the unknown key stops the round");
    const events = fs.readFileSync(path.join(flows, id, "events.jsonl"), "utf8").trim().split("\n").map(JSON.parse);
    t.eq(events.filter(e => e.kind === "intent").map(e => e.step), ["constraints", "ask q1", "ask q2"], "no retry intent or later wave was started");
  });

  scenario("flow-research-mixed-batch", "split long excerpts and keep unique verdicts in a partial answer", async t => {
    const { f, args, attachment, call } = researchFixture(t, "research-mixed");
    fs.writeFileSync(attachment, "a".repeat(51000));
    f.answer("ask q1", { items: [{ group: "Shelf", text: "Use two supports.", replaces: [] }], assumptions: [],
      facts: Array.from({ length: 12 }, (_, i) => ({ claim: `Shelf ${i + 1} is level.`, source: "1-source.txt:1" })) });
    const row = (n, verdict = "supported") => ({ id: `F1.${n}`, verdict, note: "Checked line one." });
    f.answer("check f1", { verdicts: [row(1, "contradicted"), row(2), row(2), row(99), ...Array.from({ length: 7 }, (_, i) => row(i + 4))] });
    f.answer("check f2", { verdicts: [row(11), row(12)] });
    const result = await call(["research", "--args", args]);
    t.eq([result.code, result.json?.stoppedAt], [2, "facts contradicted"], "a contradiction survives its mixed batch");
    const report = JSON.parse(fs.readFileSync(result.json.facts, "utf8"));
    t.eq(report.extraIds, ["F1.99"], "unexpected IDs are recorded separately");
    t.eq(report.verdicts.filter(r => r.verdict === "unchecked").map(r => r.id), ["F1.2", "F1.3"], "only the duplicate and missing IDs are unchecked");
    t.eq(report.verdicts.filter(r => r.verdict === "supported").length, 9, "both sized batches keep their supported facts");
  });

  scenario("flow-research-deferred-fixes", "apply long owner fixes and resolve an earlier open replacement", async t => {
    const { f, file, args, tmp, flows, call } = researchFixture(t, "research-fixes");
    const tmpWithDot = process.platform === "win32"
      ? `${f.r}/.\\.agent-tmp\\working-notes`
      : `${f.r}${path.sep}.${path.sep}.agent-tmp${path.sep}working-notes`;
    const researchArgs = JSON.parse(fs.readFileSync(args, "utf8"));
    researchArgs.tmp = tmpWithDot;
    fs.writeFileSync(args, JSON.stringify(researchArgs));
    fs.mkdirSync(tmp, { recursive: true });
    const canonicalTmp = fs.realpathSync.native(tmp);
    const ledger = path.join(tmp, "decisions.json");
    fs.writeFileSync(ledger, JSON.stringify({ version: 1, appliedRounds: [1], entries: [
      { id: "1.1", n: 1, round: 1, kind: "proposal", state: "accepted", text: "Use one shelf.", decidedInRound: 1 },
    ] }));
    const deny = path.join(f.w.zhome, "private-words.txt");
    fs.writeFileSync(deny, "opening-only-word");
    const item = (n, replaces = []) => ({ text: `Shelf plan ${n}.`, group: "Shelves", replaces });
    f.answer("ask q1", { items: [item(1), item(2), item(3), item(4), item(5, ["1.1"])], assumptions: [], facts: [] });
    t.eq((await call(["research", "--args", args], { ZODCHI_FLOW_CUT: "submit constraints" })).code, 75, "cut before the fresh expert request");
    const [id] = fs.readdirSync(flows);
    fs.writeFileSync(deny, "");
    fs.writeFileSync(file("note"), `Use oak.\nopening-only-word\n${canonicalTmp}\n${tmpWithDot}`);
    t.eq((await call(["remark", id, "--file", file("note")])).code, 0, "owner remark recorded after the cut");
    t.eq((await call(["research", "--resume", id])).json?.status, "waiting", "owner list ready");
    const request = JSON.parse(fs.readFileSync(path.join(flows, id, "requests", `flow-${id}-ask-q1.json`), "utf8"));
    t.ok(request.prompt.includes("Use oak.") && !request.prompt.includes("opening-only-word") && !request.prompt.includes(canonicalTmp) && !request.prompt.includes(tmpWithDot) && !request.prompt.includes("working-notes"),
      "the saved fresh request applies pinned privacy to remarks");
    const reply = file("reply.json");
    const fixes = Array.from({ length: 4 }, (_, i) => ({ n: i + 1, verdict: "fix", text: String(i).repeat(500) }));
    fs.writeFileSync(reply, JSON.stringify(fixes));
    t.eq((await call(["reply", id, "--file", reply])).code, 0, "all four long corrections fit one reply");
    t.eq((await call(["research", "--resume", id])).code, 0, "corrections applied");
    const entries = () => JSON.parse(fs.readFileSync(ledger, "utf8")).entries;
    t.eq(entries().slice(1, 5).map(e => e.text), fixes.map(fix => fix.text), "all owner corrections persisted");
    t.eq(entries()[5].state, "open", "replacement deferred");
    f.answer("ask q1", { items: [item(6)], assumptions: [], facts: [] });
    fs.writeFileSync(deny, "opening-only-word");
    const next = await call(["research", "--args", args]);
    t.eq(next.json?.status, "waiting", "next list ready");
    fs.writeFileSync(reply, JSON.stringify([{ id: "2.5", verdict: "accept" }]));
    t.eq((await call(["reply", next.json.runId, "--file", reply])).code, 0, "accept the earlier open proposal");
    t.eq((await call(["research", "--resume", next.json.runId])).code, 0, "next round completed");
    t.eq([entries()[0].state, entries()[0].supersededBy, entries()[5].state], ["superseded", "2.5", "accepted"], "deferred replacement supersedes the original");
  });

  scenario("flow-workflow-help", "catalog help is read-only and exposes every installed workflow", async (t) => {
    const env = { ...process.env, ZODCHI_HOME: path.join(scratch, "help-empty-home") };
    const call = (args) => spawnSync(ZODCHI, ["flow", ...args], { cwd: ROOT, env, encoding: "utf8", windowsHide: true });
    const list = call(["list"]);
    t.eq(list.status, 0, "catalog succeeds without an account");
    const catalog = JSON.parse(list.stdout);
    t.eq(catalog.workflows.length, 18, "all workflows remain available");
    const help = call(["--help"]);
    t.eq(help.status, 0, "general help succeeds");
    t.ok(isDeepStrictEqual(JSON.parse(help.stdout).catalog, catalog), "general help uses the shared catalog");
    for (const entry of catalog.workflows) {
      const result = call([entry.name, "--help"]);
      t.eq(result.status, 0, `${entry.name} help succeeds`);
      t.ok(isDeepStrictEqual(JSON.parse(result.stdout), entry), `${entry.name} help is the catalog entry`);
      t.ok(entry.purpose && entry.limits && entry.required.length && entry.docs, `${entry.name} describes its contract`);
    }
    for (const name of ["candidate-acceptance", "release-acceptance", "player-acceptance"]) {
      const example = catalog.workflows.find(entry => entry.name === name).example;
      t.ok(example.repo && example.label && example.scenarios[0].steps[0].expect, `${name} has a structural check example`);
      if (name !== "player-acceptance") t.ok(example.browser.executable, `${name} pins Chromium explicitly`);
    }
    const candidate = catalog.workflows.find(entry => entry.name === "candidate-acceptance");
    t.eq(candidate.required, ["repo", "head", "label", "browser.executable", "scenarios"], "candidate unconditional fields exclude fixture");
    t.ok(isDeepStrictEqual(candidate.conditional, [
      { when: { fixture: "absent" }, required: ["scenarios[].test"] },
      { when: { fixture: "present" }, required: ["fixture.script", "scenarios[].steps"] },
    ]), "candidate describes committed tests and fixture steps separately");
    for (const [name, alternatives] of Object.entries({
      "branch-review": [["base", "author"], ["sourceRun", "head"]],
      "method-question": [["realLife"], ["games"]],
      "asset-round": [["package"], ["check"], ["export"], ["unity"], ["rubric"]],
      "video": [["brief", "variants"], ["adopt"]],
    })) t.eq(catalog.workflows.find(entry => entry.name === name).anyOf, alternatives, `${name} describes input alternatives`);
    const branch = JSON.parse(call(["branch-review", "--help"]).stdout);
    t.eq(branch.required, ["repo", "label"], "branch review requires only common fields unconditionally");
    t.eq(branch.anyOf, [["base", "author"], ["sourceRun", "head"]], "branch review help describes initial and repeat forms");
    t.ok(branch.limits.includes("author may name additional authors"), "repeat review help makes additional authors optional");
    const code = JSON.parse(call(["code-package", "--help"]).stdout);
    const text = value => typeof value === "string" && value.trim().length > 0;
    const object = value => value !== null && typeof value === "object" && !Array.isArray(value);
    const detailed = [
      code, branch,
      ...["research", "design-brief", "verify", "workspace-audit", "incident-triage", "ops-script",
        "candidate-acceptance", "release-acceptance", "player-acceptance"]
        .map(name => catalog.workflows.find(entry => entry.name === name)),
    ];
    for (const entry of detailed) {
      for (const field of ["useWhen", "avoidWhen", "result"]) {
        t.ok(text(entry[field]), `${entry.name} has ${field} guidance`);
      }
      t.ok(object(entry.inputs) && Object.keys(entry.inputs).length > 0 && Object.values(entry.inputs).every(text),
        `${entry.name} describes each input`);
      t.ok(Array.isArray(entry.rules) && entry.rules.length > 0 && entry.rules.every(text),
        `${entry.name} describes launch rules`);
      t.ok(Array.isArray(entry.refusals) && entry.refusals.length > 0 &&
        entry.refusals.every(refusal => object(refusal) && text(refusal.reason) && text(refusal.fix)),
        `${entry.name} gives a reason and fix for each refusal`);
      t.ok(Array.isArray(entry.answerForms), `${entry.name} declares its answer forms`);
      t.ok(object(entry.commands) && ["start", "resume", "inspect"].every(key => text(entry.commands[key])),
        `${entry.name} gives commands to start, resume and inspect`);
      t.ok(entry.answerForms.every(form => object(form) && text(form.kind) && text(form.command) && text(form.file)),
        `${entry.name} gives a command and file format for each reply`);
      const { coverage, labels, description } = entry.stages;
      if (["code-package", "branch-review", "research", "design-brief"].includes(entry.name)) {
        t.eq(coverage, "declared", `${entry.name} exposes the engine's stage mapping`);
        t.ok(labels.length > 0 && labels.every(text) && new Set(labels).size === labels.length,
          `${entry.name} has unique declared stage labels`);
      } else {
        t.eq(coverage, "generic", `${entry.name} derives stage labels from recorded steps`);
        t.ok(labels === undefined && text(description), `${entry.name} describes dynamic stages`);
      }
    }
    const verify = detailed.find(entry => entry.name === "verify");
    t.ok(verify.commands.start.startsWith("zodchi flow verify <commit-or-ref>"), "verify starts with a positional commit");
    t.ok(text(verify.positionals["commit-or-ref"]) && verify.inputs["commit-or-ref"] === undefined,
      "verify distinguishes its positional commit from JSON overrides");
    t.ok(text(code.inputs.allowCheckChanges), "package help covers protected check changes");
    t.ok(text(branch.inputs.previousReview), "branch review help names the previous review input");
    t.ok(code.answerForms.length > 0 &&
      code.answerForms.every(form => object(form) && text(form.kind) && text(form.command) && text(form.file)),
      "package help describes the command and answer file for waiting runs");
    t.eq(branch.answerForms, [], "branch review has no waiting questions");
    t.ok(text(code.commands.dryRun) && text(code.commands.apply), "package help gives preview and apply commands");
    t.ok(Array.isArray(code.briefTemplate) && code.briefTemplate.every(text), "package help gives a template as lines");
    t.eq(code.briefTemplate.filter(line => line.startsWith("#")), [
      "# Brief: <package name>", "## Goal", "## Files", "## Done", "## Checks", "## Verify", "## Review boundary",
    ], "package brief template has all seven headings");
    t.eq(call(["not-a-workflow", "--help"]).status, 1, "unknown workflow is rejected");
    t.ok(!fs.existsSync(env.ZODCHI_HOME), "help does not create a journal or check an account");
    const repo = path.join(scratch, "help-domain-repo");
    fs.mkdirSync(path.join(repo, ".zodchi"), { recursive: true });
    fs.writeFileSync(path.join(repo, ".zodchi", "workflows.json"), JSON.stringify({ domains: ["video"] }));
    fs.writeFileSync(path.join(repo, ".zodchi", "models.json"), JSON.stringify({ roles: {} }));
    const git = (...args) => execFileSync("git", args, { cwd: repo, encoding: "utf8", windowsHide: true });
    git("init", "-q");
    git("add", ".zodchi/workflows.json", ".zodchi/models.json");
    git("-c", "user.name=Flow Test", "-c", "user.email=flow-test", "commit", "-qm", "configure domains");
    const project = call(["list", "--repo", repo]);
    t.eq(project.status, 0, "repository catalog succeeds");
    t.ok(isDeepStrictEqual(JSON.parse(project.stdout).workflows,
      catalog.workflows.filter(entry => ["core", "video"].includes(entry.domain))),
      "repository catalog contains exactly core and configured video entries");

    const guide = (directory, ...options) => call(["guide", "--repo", directory, ...options]);
    const snapshot = (directory) => {
      if (!fs.existsSync(directory)) return null;
      return fs.readdirSync(directory).sort().map(name => {
        const file = path.join(directory, name);
        const stat = fs.statSync(file);
        return [name, stat.mtimeMs, stat.isDirectory() ? snapshot(file)
          : crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex")];
      });
    };
    // Worktree settings differ from HEAD and contain a marker that must stay out of the guide.
    fs.writeFileSync(path.join(repo, ".zodchi", "workflows.json"), JSON.stringify({ domains: ["web-apps"] }));
    fs.writeFileSync(path.join(repo, ".zodchi", "verify.json"), JSON.stringify({ env: { FIXTURE: "private-plan-value" } }));
    const initialRepo = snapshot(repo);
    const raw = guide(repo, "--json");
    t.eq(raw.status, 0, "guide works before account or journal creation");
    const report = JSON.parse(raw.stdout);
    const sections = ["target", "routes", "project", "supervise", "recover", "work"];
    t.eq(Object.keys(report), ["schemaVersion", ...sections], "guide has six versioned sections");
    t.eq(report.schemaVersion, 1, "guide schema version");
    t.ok(samePath(report.target.repo, repo), "guide resolves the selected repository");
    t.eq(report.target.head, git("rev-parse", "HEAD").trim(), "guide identifies the selected commit");
    const version = spawnSync(ZODCHI, ["--version"], { cwd: ROOT, env, encoding: "utf8", windowsHide: true });
    t.eq(`zodchi ${report.target.build.version}`, version.stdout.trim(), "guide identifies the running build");
    t.eq(report.project.enabledDomains, ["core", "video"], "guide uses the committed domain configuration");
    t.ok(report.project.disabledDomains.includes("web-apps"), "guide identifies an installed disabled domain");
    t.eq(report.project.settingsAtHead.find(setting => setting.path === ".zodchi/verify.json").state,
      "absent", "an uncommitted plan does not appear as project policy");
    t.eq(report.project.settingsAtHead.filter(setting => setting.path === ".zodchi/models.json").map(setting => setting.state),
      ["committed"], "guide inventories the committed repository role table");
    t.eq(report.routes.workflows.map(route => route.name), JSON.parse(project.stdout).workflows.map(entry => entry.name),
      "guide routes match the enabled catalog");
    t.eq(report.routes.workflows.find(route => route.name === "verify").command.slice(0, 5),
      ["zodchi", "flow", "verify", "<commit-or-ref>", "--repo"], "verify takes a positional commit");
    t.eq(report.supervise.dryRun, ["zodchi", "flow", "code-package", "--args", "<file.json>", "--dry-run"],
      "preview is an argument array");
    t.eq(report.supervise.wait, ["zodchi", "flow", "wait", "<run-id>", "--on", "stage", "--after", "<cursor>", "--json"],
      "guide supplies the stage cursor command");
    t.eq(report.recover.resume, ["zodchi", "flow", "<workflow>", "--resume", "<run-id>"],
      "the resume template uses the existing run ID");
    const plain = guide(repo);
    t.eq(plain.status, 0, "guide defaults to text");
    t.eq(plain.stdout.split(/\r?\n/).filter(line => sections.includes(line)), sections, "text has the same six sections");
    for (const needle of [report.target.head, ...report.routes.workflows.map(route => route.purpose),
      report.supervise.wait.join(" "), report.recover.reply.join(" "), report.recover.resume.join(" ")]) {
      t.ok(plain.stdout.includes(needle), `text shows ${needle}`);
    }
    t.ok(![raw.stdout, plain.stdout].some(output => output.includes("private-plan-value")), "guide omits raw project config");
    for (const flags of [[], ["--repo"], ["--repo", repo, "--repo", repo],
      ["--repo", repo, "--json", "--json"], ["--repo", repo, "--detach"], ["--repo", path.join(repo, "missing")]]) {
      const bad = call(["guide", ...flags]);
      t.eq([bad.status, bad.stdout], [1, ""], `guide rejects ${flags.join(" ") || "missing --repo"}`);
    }
    const broken = path.join(scratch, "guide broken repo");
    fs.mkdirSync(broken);
    fs.writeFileSync(path.join(broken, ".git"), "gitdir: missing-git-directory\n");
    const badRepo = guide(broken, "--json");
    t.eq([badRepo.status, badRepo.stdout], [1, ""], "guide rejects an unreadable Git worktree");
    t.ok(badRepo.stderr.includes("readable Git worktree"), "guide identifies the invalid scope");
    t.eq(snapshot(repo), initialRepo, "guide leaves the repository tree and Git metadata unchanged");
    t.ok(!fs.existsSync(env.ZODCHI_HOME), "guide leaves a missing home absent");

    const empty = path.join(scratch, "guide empty repo");
    fs.mkdirSync(empty);
    execFileSync("git", ["init", "-q"], { cwd: empty, windowsHide: true });
    const emptyBefore = snapshot(empty);
    const unborn = guide(empty, "--json");
    t.eq(unborn.status, 0, "guide works in a Git project before the first commit");
    const emptyReport = JSON.parse(unborn.stdout);
    t.eq(emptyReport.target.head, null, "empty project has no selected commit");
    t.ok(emptyReport.project.settingsAtHead.every(setting => setting.state === "absent"),
      "empty project has no committed settings");
    t.eq(emptyReport.project.disabledDomains, [], "all installed domains are enabled by default");
    t.eq(guide(empty, "--json").stdout, unborn.stdout, "empty project JSON is stable");
    t.eq(snapshot(empty), emptyBefore, "guide leaves the empty Git project unchanged");
    t.ok(!fs.existsSync(env.ZODCHI_HOME), "guide still leaves a missing home absent");

    // Real journal readers can exercise repository selection without any model jobs.
    const seed = (id, record, events, result) => {
      const journal = path.join(env.ZODCHI_HOME, "flows", id);
      fs.mkdirSync(journal, { recursive: true });
      fs.writeFileSync(path.join(journal, "run.json"), JSON.stringify({ runId: id, ...record }));
      fs.writeFileSync(path.join(journal, "events.jsonl"), events.map(event => JSON.stringify(event)).join("\n") + "\n");
      if (result) fs.writeFileSync(path.join(journal, "result.json"), JSON.stringify(result));
    };
    for (const [id, directory] of [["guide-selected", repo], ["guide-unrelated", empty]]) {
      seed(id, {
        workflow: "code-package", repo: fs.realpathSync(directory), label: "private-journal-label",
        inputs: { args: { repo: fs.realpathSync(directory) } },
      }, [{
        kind: "waiting", step: "write", question: "private-journal-question",
      }]);
    }
    const initialHome = snapshot(env.ZODCHI_HOME);
    const withWork = guide(repo, "--json");
    t.eq(withWork.status, 0, "guide succeeds even when work needs attention");
    const work = JSON.parse(withWork.stdout).work;
    const workText = guide(repo).stdout;
    for (const name of ["runs", "attention"]) {
      const scoped = call([name, "--repo", repo]);
      const code = name === "runs" ? 0 : 2;
      t.eq(scoped.status, code, `scoped ${name} opens the selected journal`);
      t.eq(JSON.parse(scoped.stdout).map(row => [row.runId, row.workflow, name === "runs" ? row.status : row.kind]),
        [["guide-selected", "code-package", "waiting"]], `scoped ${name} reports only the selected waiting run`);
      const global = call([name]);
      t.eq(global.status, code, `unscoped ${name} preserves its exit code`);
      t.eq(JSON.parse(global.stdout).map(row => row.runId).sort(), ["guide-selected", "guide-unrelated"],
        `unscoped ${name} still reads both repositories`);
      const short = call([name, "--repo", repo, "--short"]);
      t.eq(short.status, code, `scoped ${name} text preserves its exit code`);
      t.ok(short.stdout.startsWith("private-journal-label  guide-selected  code-package  waiting") && !short.stdout.includes("guide-unrelated"),
        `scoped ${name} renders the selected run as text`);
      t.ok(object(work[name]) && object(report.work[name]), `guide includes the ${name} section`);
      t.eq(work[name], {
        command: ["zodchi", "flow", name, "--repo", report.target.repo],
        state: "available",
        items: [{ runId: "guide-selected", workflow: "code-package", state: "waiting" }],
      }, `guide reports the scoped ${name}`);
      t.eq(report.work[name], { command: work[name].command, state: "available", items: [] },
        `guide distinguishes an empty ${name} result from an unavailable reader`);
      t.ok(workText.includes("guide-selected  code-package  waiting"), "text shows the matching work item");
    }
    const attentionJson = call(["attention", "--repo", repo, "--short", "--json"]);
    t.eq(attentionJson.status, 2, "explicit attention JSON preserves the attention exit code");
    t.eq(JSON.parse(attentionJson.stdout).map(row => row.runId), ["guide-selected"], "explicit JSON takes precedence over short text");
    for (const output of [withWork.stdout, withWork.stderr, workText]) {
      t.ok(!["guide-unrelated", "private-journal-label", "private-journal-question", env.ZODCHI_HOME].some(marker => output.includes(marker)),
        "guide output omits unrelated activity and private journal details");
    }
    t.eq(snapshot(env.ZODCHI_HOME), initialHome, "guide leaves existing journals and the home unchanged");
    t.eq(snapshot(repo), initialRepo, "guide with existing work still leaves the repository unchanged");

    for (const [id, directory, label] of [["selected-candidate", repo, "selected-node"], ["foreign-candidate", empty, "foreign-node"]]) {
      seed(id, { workflow: "code-package", repo: fs.realpathSync(directory), inputs: { args: { isolated: true, label } } },
        [{ kind: "finished", step: "result" }], { approved: true });
    }
    seed("mixed-wave", { workflow: "wave", inputs: { repo: fs.realpathSync(empty) } }, [
      { kind: "wave-launch-run", node: "selected", attempt: 1, runId: "selected-candidate" },
      { kind: "wave-launch-intent", node: "foreign", attempt: 1, label: "foreign-node" },
      { kind: "stop", stoppedAt: "wave checks" },
    ]);
    for (const [directory, ids] of [[repo, ["guide-selected", "selected-candidate"]],
      [empty, ["foreign-candidate", "guide-unrelated", "mixed-wave"]]]) {
      const selectedRuns = call(["runs", "--repo", directory]);
      t.eq(selectedRuns.status, 0, "runs can scope a home with a mixed wave record");
      t.eq(JSON.parse(selectedRuns.stdout).map(row => row.runId).sort(), ids,
        "a wave row follows its frozen target and package rows follow their own repositories");
      const selectedAttention = call(["attention", "--repo", directory, "--json"]);
      t.eq(selectedAttention.status, 2, "scoped attention reports the mixed wave's actionable work");
      const rows = JSON.parse(selectedAttention.stdout);
      t.eq(rows.map(row => row.runId).sort(), ids, "wave ownership does not add rows from another repository");
      t.eq(rows.filter(row => row.kind === "candidate").map(row => row.commands), [["zodchi flow wave status mixed-wave"]],
        "a wave-owned candidate points to its owner even when the wave row is outside the scope");
    }

    const ref = "refs/zodchi/integration/guide-fixture";
    seed("integrated-candidate", { workflow: "code-package", repo: fs.realpathSync(repo), inputs: { args: { isolated: true } } },
      [{ kind: "finished", step: "result" }], { approved: true });
    const integration = path.join(env.ZODCHI_HOME, "integrations", "guide-fixture");
    fs.mkdirSync(integration, { recursive: true });
    fs.writeFileSync(path.join(integration, "state.json"), JSON.stringify({
      reference: ref, status: "red", integrated: [{ runId: "integrated-candidate", commit: report.target.head }],
    }));
    const recorded = call(["attention", "--repo", repo, "--json"]);
    t.eq(recorded.status, 2, "a red integration remains in attention");
    t.eq(JSON.parse(recorded.stdout).filter(row => row.kind === "integrated").map(row => row.commands),
      [[`zodchi flow integrate --status ${ref}`]], "attention opens the integration record when landing would be refused");
    const mixedWork = guide(repo, "--json");
    t.eq(mixedWork.status, 0, "guide reports scoped work from a mixed home");
    t.eq(JSON.parse(mixedWork.stdout).work.attention.items.map(item => [item.runId, item.state]).sort(), [
      ["guide-selected", "waiting"], ["integrated-candidate", "integrated"], ["selected-candidate", "candidate"],
    ], "guide preserves integrated state and omits other repositories' rows");

    const unreadableHome = path.join(scratch, "guide-unreadable-home");
    fs.mkdirSync(unreadableHome);
    fs.writeFileSync(path.join(unreadableHome, "flows"), "private-journal-store");
    const unreadable = spawnSync(ZODCHI, ["flow", "guide", "--repo", repo, "--json"], {
      cwd: ROOT, env: { ...env, ZODCHI_HOME: unreadableHome }, encoding: "utf8", windowsHide: true,
    });
    t.eq(unreadable.status, 0, "guide can describe a valid repository when the journal store cannot be read");
    const unavailable = JSON.parse(unreadable.stdout).work;
    for (const name of ["runs", "attention"]) {
      t.ok(object(unavailable[name]), `guide includes the unavailable ${name} section`);
      t.eq(unavailable[name], { command: work[name].command, state: "unavailable" },
        `guide marks failed ${name} reads as unavailable`);
    }
  });

  scenario("flow-startup-release-note", "startup hook exposes only short public build notes", async (t) => {
    const home = path.join(scratch, "notes-empty-home");
    const env = { ...process.env, ZODCHI_HOME: home };
    const invoke = (args) => spawnSync(ZODCHI, ["release", "notes", ...args], {
      cwd: ROOT, env, input: JSON.stringify({ hook_event_name: "SessionStart", source: "startup", cwd: "private-marker" }),
      encoding: "utf8", windowsHide: true,
    });
    const direct = invoke([]);
    t.eq(direct.status, 0, "notes command succeeds");
    const facts = JSON.parse(direct.stdout);
    t.eq(facts.channel, "direct", "unmanaged binary reports direct");
    t.ok(facts.highlights.length > 0, "public highlights are present");
    const hook = invoke(["--hook"]);
    t.eq(hook.status, 0, "hook command succeeds");
    const output = JSON.parse(hook.stdout).hookSpecificOutput;
    t.eq(output.hookEventName, "SessionStart", "hook event shape");
    for (const hint of ["zodchi flow list", "zodchi flow <workflow> --help", "candidate-acceptance", "candidate build", "release-acceptance", "deployed release"]) {
      t.ok(output.additionalContext.includes(hint), `startup note includes ${hint}`);
    }
    t.ok(output.additionalContext.length < 500 && !hook.stdout.includes("private-marker") && !hook.stdout.includes(home), "context is short and private input stays private");
    t.ok(!fs.existsSync(home), "notes do not create a home");
  });

  scenario("flow-client-plugin", "both client manifests share the same portable skills and release version", async (t) => {
    const output = path.join(scratch, "shared-client-plugin");
    const built = release(["marketplace", "--out", output]);
    const read = (file) => fs.readFileSync(path.join(built.root, file), "utf8");
    const hookBytes = read("hooks/hooks.json");
    t.eq(hookBytes, fs.readFileSync(path.join(ROOT, "install/session-start-hooks.json"), "utf8"), "both registrations share the source hook bytes");
    const hook = JSON.parse(hookBytes).hooks.SessionStart[0];
    t.eq([hook.matcher, hook.hooks[0].command, hook.hooks[0].timeout], ["startup", "zodchi release notes --hook", 5], "startup hook invokes the installed CLI");
    const portable = JSON.parse(read("plugin.json"));
    const codex = JSON.parse(read(".codex-plugin/plugin.json"));
    const claude = JSON.parse(read(".claude-plugin/plugin.json"));
    t.eq([portable.name, codex.name, claude.name], ["zodchi", "zodchi", "zodchi"], "the package has one identity");
    t.eq([portable.version, codex.version, claude.version], [built.version, built.version, built.version], "claims the same version");
    t.eq(codex.skills, "./skills/", "Codex reads the bundled skills");
    const catalog = JSON.parse(read(`assets/${catalogFile}`));
    const list = await run(t, ZODCHI, ["flow", "list"], { cwd: ROOT });
    t.eq(list.code, 0, "the CLI lists the public catalog");
    t.ok(isDeepStrictEqual(catalog, list.json), "the marketplace publishes the full public catalog");
    for (const entry of catalog.workflows) {
      const doc = entry.docs.split("#")[0];
      t.eq(read(doc), fs.readFileSync(path.join(ROOT, doc), "utf8"), `${doc} is installed`);
    }
    t.eq(read("docs/flow.md"), fs.readFileSync(path.join(ROOT, "docs/flow.md"), "utf8"), "the installed skill can reach the shared branch-review contract");
    t.eq(fs.readdirSync(path.join(built.root, "assets/workflows")), ["catalog.json"], "the catalog is data for the native workflows");
    t.ok(!fs.existsSync(path.join(built.root, "workflows")), "the clients use the engine instead of auto-loading its workflow source");
    const git = (...args) => execFileSync("git", args, { cwd: ROOT, encoding: "utf8", windowsHide: true }).trim();
    const commit = git("status", "--porcelain", "--untracked-files=normal") ? null : git("rev-parse", "HEAD");
    t.eq(JSON.parse(read("zodchi-build.json")).sourceCommit, commit, "both clients receive the checked source revision when the tree is clean");
    const market = (file) => JSON.parse(fs.readFileSync(path.join(output, file), "utf8")).plugins[0];
    t.eq(market(".agents/plugins/marketplace.json").source.path, market(".claude-plugin/marketplace.json").source,
      "both local marketplaces point to the same installation payload");

    const driftSource = path.join(scratch, "catalog-drift-source");
    fs.mkdirSync(path.join(driftSource, "workflows"), { recursive: true });
    for (const file of ["package.json", "LICENSE", "models.json", "roles"]) {
      fs.cpSync(path.join(ROOT, file), path.join(driftSource, file), { recursive: true });
    }
    const drift = JSON.parse(fs.readFileSync(path.join(ROOT, catalogFile), "utf8"));
    drift.workflows[0].purpose += " Fixture source drift.";
    fs.writeFileSync(path.join(driftSource, catalogFile), JSON.stringify(drift));
    for (const command of ["marketplace", "build"]) {
      const driftOutput = path.join(scratch, `catalog-drift-${command}`);
      const refused = await run(t, ZODCHI, ["release", command, "--out", driftOutput], { cwd: driftSource });
      t.eq([refused.code, fs.existsSync(driftOutput)], [1, false], `release ${command} leaves no output after source drift`);
      t.ok(refused.err.includes("The CLI and marketplace contain different workflow catalogs."),
        `release ${command} identifies the catalog mismatch`);
    }

    // The fake clients implement marketplace add and plugin install in isolated directories.
    // Each reads its own registration, so a missing or incorrect source cannot pass by
    // inspecting only the builder's returned root.
    const fixture = path.join(scratch, "plugin-client-fixture");
    const bin = path.join(fixture, "bin");
    fs.mkdirSync(bin, { recursive: true });
    const clientScript = path.join(fixture, "client.cjs");
    fs.writeFileSync(clientScript, `
      const fs = require('node:fs'), path = require('node:path');
      const client = path.basename(process.execPath).toLowerCase().startsWith('codex') ? 'codex' : 'claude';
      const args = process.argv.slice(1), dir = path.join(process.env.FAKE_CLIENT_HOME, client);
      args[0] = path.basename(args[0]); // Node resolves its would-be script argument to an absolute path.
      fs.mkdirSync(dir, { recursive: true });
      if (args[0] !== 'plugin') process.exit(2);
      if (args[1] === 'marketplace' && args[2] === 'add') fs.writeFileSync(path.join(dir, 'market'), args[3]);
      else if (args[1] === 'marketplace' && args[2] === 'remove') { /* no previous registration */ }
      else if ((client === 'codex' && args[1] === 'add') || (client === 'claude' && args[1] === 'install')) {
        if (args[2] !== 'zodchi@zodchi-local') process.exit(3);
        const market = fs.readFileSync(path.join(dir, 'market'), 'utf8');
        const manifest = client === 'codex' ? '.agents/plugins/marketplace.json' : '.claude-plugin/marketplace.json';
        const entry = JSON.parse(fs.readFileSync(path.join(market, manifest), 'utf8')).plugins.find(p => p.name === 'zodchi');
        const source = client === 'codex' ? entry.source.path : entry.source;
        fs.cpSync(path.resolve(market, source), path.join(dir, 'installed'), { recursive: true });
      } else process.exit(4);
      process.exit(0);
    `);
    const ext = process.platform === "win32" ? ".exe" : "";
    for (const client of ["codex", "claude"]) fs.copyFileSync(process.execPath, path.join(bin, client + ext));
    const bundle = releaseBundle();
    const env = { ...process.env, ZODCHI_HOME: path.join(fixture, "home"), FAKE_CLIENT_HOME: fixture,
      CODEX_HOME: path.join(fixture, "codex-config"), CLAUDE_CONFIG_DIR: path.join(fixture, "claude-config"),
      ZODCHI_CODEX_BIN: path.join(bin, "codex" + ext), NODE_OPTIONS: `--require "${clientScript.replace(/\\/g, "/")}"` };
    const pathKey = Object.keys(env).find(key => key.toUpperCase() === "PATH") || "PATH";
    env[pathKey] = bin + path.delimiter + env[pathKey];
    const installed = spawnSync(ZODCHI, ["release", "install", "--archive", bundle.archive, "--sha256", bundle.sha256, "--clients", "codex,claude"],
      { cwd: fixture, env, encoding: "utf8", windowsHide: true });
    t.log(installed.stderr);
    t.eq(installed.status, 0, "installation registers both isolated clients");
    for (const client of ["codex", "claude"]) {
      t.eq(fs.readFileSync(path.join(fixture, client, "installed", "hooks", "hooks.json")).toString("hex"),
        fs.readFileSync(path.join(ROOT, "install/session-start-hooks.json")).toString("hex"), `${client} installs the source hook bytes`);
      const installedCatalog = JSON.parse(fs.readFileSync(path.join(fixture, client, "installed", "assets", catalogFile), "utf8"));
      t.ok(isDeepStrictEqual(installedCatalog, catalog), `${client} installs the full public catalog from the release bundle`);
    }
    for (const name of built.skills) {
      const file = `skills/${name}/SKILL.md`;
      t.eq(read(file), fs.readFileSync(path.join(ROOT, file), "utf8"), `${name} is packaged from the common source`);
    }
  });
  scenario("flow-release-bundle", "the binary, catalog and both native manifests travel together in a versioned bundle", async (t) => {
    const built = releaseBundle();
    const output = built.root;
    const receipt = JSON.parse(fs.readFileSync(path.join(output, "release.json"), "utf8"));
    const read = (file) => JSON.parse(fs.readFileSync(path.join(output, "marketplace", "plugins", "zodchi", file), "utf8"));
    t.eq([read(".codex-plugin/plugin.json").version, read(".claude-plugin/plugin.json").version, receipt.version],
      Array(3).fill(built.version), "the CLI builder required the same version used by both client manifests");
    const sha256 = bytes => crypto.createHash("sha256").update(bytes).digest("hex");
    const check = (file, digest) => sha256(fs.readFileSync(path.join(output, file))) === digest;
    t.ok(receipt.sha256[built.cli] && Object.entries(receipt.sha256).every(([file, digest]) => check(file, digest)),
      "the bundle records the digest of its CLI and each bundled file");
    t.eq(receipt.sha256[built.cli], sha256(fs.readFileSync(ZODCHI)), "the bundle contains the running executable");
    const env = { ...process.env, ZODCHI_HOME: path.join(scratch, "empty-bundle-home") };
    delete env.ZODCHI_ROLES;
    const explicitOutput = path.join(scratch, "explicit-source-bundle");
    const explicit = await run(t, ZODCHI, ["release", "build", "--source", ROOT, "--out", explicitOutput], { cwd: scratch, env });
    t.eq(explicit.code, 0, "the executable from the source checkout can build with --source");
    t.ok(fs.readFileSync(path.join(explicitOutput, built.cli)).equals(fs.readFileSync(ZODCHI)),
      "the explicit-source bundle also contains the running executable");
    const roles = execFileSync(path.join(output, built.cli), ["roles"], { env, cwd: scratch, encoding: "utf8", windowsHide: true });
    t.ok(roles.includes("flow-work") && roles.includes("code-review"), "the bundled executable finds its own roles using an empty home");

    const install = (digest, env) => spawnSync(ZODCHI, ["release", "install", "--archive", built.archive, "--sha256", digest], {
      cwd: scratch, env, encoding: "utf8", windowsHide: true,
    });
    const rejected = install("0".repeat(64), env);
    t.eq(rejected.status, 1, "a rejected archive returns an error");
    t.ok(rejected.stderr.includes("digest") && !fs.existsSync(env.ZODCHI_HOME), "a bad digest leaves the install home untouched");
    const pathKey = Object.keys(env).find(key => key.toUpperCase() === "PATH") || "PATH";
    env[pathKey] = scratch;
    const installed = install(built.sha256, env);
    t.log(installed.stderr);
    t.eq(installed.status, 0, "the archive installs without Node or Cargo on PATH");
    const { launcher, version, root } = JSON.parse(installed.stdout);
    t.eq([version, path.basename(root)], [built.version, built.version], "the installed release has an immutable version directory");
    const call = (args) => execFileSync(launcher, args, { env, cwd: scratch, encoding: "utf8", windowsHide: true });
    const otherNotes = JSON.parse(execFileSync(ZODCHI, ["release", "notes"], { env, cwd: scratch, encoding: "utf8", windowsHide: true }));
    t.eq(otherNotes.channel, "direct", "another executable does not claim the selected stable build");
    const stableNotes = JSON.parse(call(["release", "notes"]));
    t.eq([stableNotes.channel, stableNotes.version], ["stable", version], "selected stable child identifies itself");
    t.eq(call(["--version"]).trim(), "zodchi " + version, "the launcher starts the verified native binary");
    const installedCatalog = JSON.parse(call(["flow", "list"]));
    t.ok(isDeepStrictEqual(installedCatalog, read(`assets/${catalogFile}`)), "the installed CLI lists the full packaged catalog");
    const sourceCatalog = JSON.parse(fs.readFileSync(path.join(ROOT, catalogFile), "utf8"));
    const withoutStages = {
      ...installedCatalog,
      workflows: installedCatalog.workflows.map(({ stages, ...entry }) => entry),
    };
    t.ok(isDeepStrictEqual(withoutStages, sourceCatalog), "the installed catalog matches the source after removing workflow stages");
    t.ok(call(["roles"]).includes("code-review"), "installed roles travel with the executable");

    // Give the installed fixture distinct bytes to verify that skill export reads the selected release.
    const skillFile = "marketplace/plugins/zodchi/skills/zodchi-flow/SKILL.md";
    const installedSkill = path.join(root, skillFile);
    const skillBytes = Buffer.from(
      `${fs.readFileSync(installedSkill, "utf8")}\nInstalled fixture instructions.\n`.replace(/\r?\n/g, "\r\n"),
    );
    fs.writeFileSync(installedSkill, skillBytes);
    receipt.sha256[skillFile] = sha256(skillBytes);
    fs.writeFileSync(path.join(root, "release.json"), JSON.stringify(receipt));

    const invoke = (program, ...args) => run(t, program, ["release", ...args], { cwd: scratch, env });
    const expectPrint = (result, bytes, label) => {
      const body = bytes.toString("utf8").replace(/\r\n/g, "\n").replace(/^---\n[\s\S]*?\n---\n/, "").trim();
      const sourceOfTruth = "`zodchi flow list` and `zodchi flow <workflow> --help` are the source of truth.";
      t.eq(result.code, 0, label);
      t.eq(result.out.replace(/\r\n/g, "\n"), `# Zodchi ${version}\n\n${body}\n\n${sourceOfTruth}\n`,
        "print includes the heading, that release's skill body without front matter, and the CLI hints");
    };
    expectPrint(await invoke(launcher, "skill", "--print"), skillBytes, "the installed release prints its fixture skill");
    expectPrint(await invoke(path.join(output, built.cli), "skill", "--print"), fs.readFileSync(path.join(output, skillFile)),
      "the portable executable prints its own skill even with an installed release in ZODCHI_HOME");

    const skillsDir = "other agent skills";
    fs.mkdirSync(path.join(scratch, skillsDir));
    const exportedFile = path.join(scratch, skillsDir, "zodchi-flow", "SKILL.md");
    const exported = await invoke(launcher, "skill", "--into", skillsDir);
    t.eq([exported.code, exported.json?.version], [0, version], "export reports the installed version");
    t.ok(samePath(exported.json.skill, exportedFile), "export reports the destination file");
    t.ok(fs.readFileSync(exportedFile).equals(skillBytes), "export copies the installed bytes including front matter");
    fs.utimesSync(exportedFile, 946684800, 946684800);
    const mtime = fs.statSync(exportedFile).mtimeMs;
    const repeated = await invoke(launcher, "skill", "--into", skillsDir);
    t.ok(isDeepStrictEqual([repeated.code, repeated.json, fs.statSync(exportedFile).mtimeMs], [0, exported.json, mtime]),
      "an identical skill returns the same receipt without rewriting the file");

    fs.writeFileSync(exportedFile, "Custom instructions.\n");
    const refused = await invoke(launcher, "skill", "--into", skillsDir);
    t.eq([refused.code, fs.readFileSync(exportedFile, "utf8")], [1, "Custom instructions.\n"], "an edited skill is left intact");
    t.ok(refused.err.includes(exported.json.skill), "the refusal names the conflicting file");
    const forced = await invoke(launcher, "skill", "--into", skillsDir, "--force");
    t.ok(isDeepStrictEqual([forced.code, forced.json], [0, exported.json]), "force exports to the same destination");
    t.ok(fs.readFileSync(exportedFile).equals(skillBytes), "force replaces the edited skill with the installed bytes");

    const missingDir = path.join(scratch, "missing skills directory");
    const missing = await invoke(launcher, "skill", "--into", missingDir);
    t.eq([missing.code, fs.existsSync(missingDir)], [1, false], "export requires an existing skills directory");
    const usage = "zodchi release skill --print | --into <skills-dir> [--force]";
    for (const args of [["--print", "--into", skillsDir], ["--print", "--force"], ["--into"]]) {
      const invalid = await invoke(launcher, "skill", ...args);
      t.eq([invalid.code, invalid.err.includes(usage)], [1, true], `wrong call lists the skill usage (${args.join(" ")})`);
    }
    const help = await invoke(launcher, "--help");
    t.ok((help.out + help.err).includes(usage), "release help lists both skill export modes");
  });

  scenario("flow-dev-revision", "the local launcher selects the newest DEV archive and an existing run keeps its build", async (t) => {
    const f = flowWorld(t, "dev-revision");
    const location = path.join(scratch, "dev-package");
    fs.mkdirSync(location);
    const packed = releaseBundle();
    const sha256 = bytes => crypto.createHash("sha256").update(bytes).digest("hex");
    const invoke = (program, args) => run(t, program, args, { cwd: f.r, env: { ...f.w.env, ZODCHI_AGENT: "0" } });
    const metadata = "marketplace/plugins/zodchi/zodchi-build.json";
    const archiveFor = (commit, cli) => {
      const payload = JSON.parse(zlib.gunzipSync(fs.readFileSync(packed.archive)));
      const record = JSON.stringify({ sourceCommit: commit });
      payload.files[metadata] = Buffer.from(record).toString("base64");
      payload.manifest.sha256[metadata] = sha256(record);
      payload.files[packed.cli] = cli.toString("base64");
      payload.manifest.sha256[packed.cli] = sha256(cli);
      const archive = path.join(location, commit + ".json.gz");
      const bytes = zlib.gzipSync(JSON.stringify(payload));
      fs.writeFileSync(archive, bytes);
      return ["release", "dev", "--archive", archive, "--sha256", sha256(bytes)];
    };
    const fixtureCli = (revision) => {
      // Give each fixture its own executable revision without another Cargo build.
      const cli = fs.readFileSync(path.join(packed.root, packed.cli));
      const prefix = "\0ZODCHI_BUILD_COMMIT=";
      const start = cli.indexOf(prefix);
      const end = cli.indexOf(0, start + prefix.length);
      t.ok(start >= 0 && end > start + prefix.length, "the CLI contains its build record");
      const oldStamp = Buffer.from(cli.subarray(start, end + 1));
      const stamp = Buffer.from(`${prefix}${revision}\0`);
      const dirty = revision.endsWith("-dirty");
      if (!dirty) t.ok(stamp.length <= oldStamp.length, "the fixture revision fits the embedded build record");
      for (let at = start; at !== -1; at = cli.indexOf(oldStamp, at + oldStamp.length)) {
        cli.fill(0, at, at + oldStamp.length);
        if (!dirty) stamp.copy(cli, at);
      }
      // The archive validator only reads this fixture, so append the longer dirty stamp.
      if (dirty) return Buffer.concat([cli, stamp]);
      if (process.platform !== "darwin") return cli;
      // macOS validates the modified executable's signature before running it.
      const file = path.join(location, `fixture-${revision}`);
      fs.writeFileSync(file, cli, { mode: 0o755 });
      execFileSync("codesign", ["--force", "--sign", "-", file]);
      return fs.readFileSync(file);
    };
    const activate = async (commit, args) => {
      const result = await invoke(ZODCHI, args);
      t.eq(result.code, 0, "activate DEV build " + commit.slice(0, 7));
      return result.json;
    };
    const sourceCommit = JSON.parse(fs.readFileSync(path.join(packed.root, metadata), "utf8")).sourceCommit;
    const firstCommit = sourceCommit ?? "a".repeat(40);
    const secondCommit = (firstCommit.startsWith("b") ? "c" : "b").repeat(firstCommit.length);
    const bin = path.join(f.w.zhome, "bin");
    const launcherName = process.platform === "win32" ? "zodchi.exe" : "zodchi";
    const backupName = process.platform === "win32" ? "zodchi-before-dev.exe" : "zodchi-before-dev";
    fs.mkdirSync(bin);
    fs.writeFileSync(path.join(bin, launcherName), "previous local executable");
    const firstArchive = sourceCommit
      ? ["release", "dev", "--archive", packed.archive, "--sha256", packed.sha256]
      : archiveFor(firstCommit, fixtureCli(firstCommit));
    const first = await activate(firstCommit, firstArchive);
    t.eq(fs.readFileSync(path.join(bin, backupName), "utf8"), "previous local executable", "the previous launcher is saved");

    const wrongOutput = path.join(location, "wrong-source-bundle");
    const wrongBuild = await invoke(first.launcher, ["release", "build", "--source", f.r, "--out", wrongOutput, "--archive"]);
    t.eq([wrongBuild.code, fs.existsSync(wrongOutput)], [1, false], "a launcher from a different revision cannot package the source checkout");
    t.ok(wrongBuild.err.includes(firstCommit) && wrongBuild.err.includes(f.base), "the refusal names the executable and checkout commits");
    const freshCli = path.join(f.r, "rust", "target", "release", launcherName);
    t.ok(wrongBuild.err.includes(freshCli) && wrongBuild.err.includes("release build"), "the refusal gives the command to run with the source checkout's executable");

    const mislabeled = await invoke(ZODCHI, archiveFor(f.base, fs.readFileSync(first.cli)));
    t.eq(mislabeled.code, 1, "a correct digest cannot make a mislabeled DEV executable installable");
    t.ok(mislabeled.err.includes(firstCommit) && mislabeled.err.includes(f.base), "the refusal names the executable and archive commits");
    t.ok(!fs.existsSync(path.join(f.w.zhome, "dev-builds", f.base)), "a mislabeled archive leaves no build directory");
    const dirtyRevision = `${f.base}-dirty`;
    const dirty = await invoke(ZODCHI, archiveFor(f.base, fixtureCli(dirtyRevision)));
    t.eq([dirty.code, fs.existsSync(path.join(f.w.zhome, "dev-builds", f.base))], [1, false],
      "a dirty CLI cannot install under its clean commit");
    t.ok(dirty.err.includes(`sourceCommit is ${f.base}.`) && dirty.err.includes(dirtyRevision),
      "the refusal names the clean archive commit and the dirty executable revision");
    const stillFirst = await invoke(first.launcher, ["release", "current"]);
    t.eq([stillFirst.code, stillFirst.json?.sourceCommit], [0, firstCommit], "a mislabeled archive leaves the selected build in place");

    f.answer("write", f.patch([f.modify("src/math.mjs", STUB, FIXED)]));
    f.answer("review 1", f.review("approved"));
    const runStart = await invoke(first.launcher, ["flow", "code-package", "--args", f.args()]);
    t.eq(runStart.code, 0, "a new run starts through the local DEV launcher");
    const id = runStart.json.runId;
    const journal = JSON.parse(fs.readFileSync(path.join(f.w.zhome, "flows", id, "run.json"), "utf8"));
    t.eq(journal.buildCommit, firstCommit, "the run records the source revision of its own binary");

    const second = await activate(secondCommit, archiveFor(secondCommit, fixtureCli(secondCommit)));
    t.eq(second.launcher, first.launcher, "switching the DEV selection keeps the same launcher");
    const notes = await invoke(second.launcher, ["release", "notes"]);
    t.eq([notes.json.channel, notes.json.sourceCommit], ["dev", secondCommit], "notes identify the selected DEV child");
    const current = await invoke(second.launcher, ["release", "current"]);
    t.eq([current.json.channel, current.json.sourceCommit], ["dev", secondCommit], "new calls select the second build");
    const unavailable = first.cli + ".unavailable";
    fs.renameSync(first.cli, unavailable);
    try {
      const missing = await invoke(second.launcher, ["flow", "code-package", "--resume", id]);
      t.eq(missing.code, 1, "resume requires the original binary");
      t.ok(missing.err.includes(firstCommit), "the error identifies the missing pinned build");
    } finally {
      fs.renameSync(unavailable, first.cli);
    }
    const resumed = await invoke(second.launcher, ["flow", "code-package", "--resume", id]);
    t.eq([resumed.code, resumed.json.runId, resumed.json.verdict], [0, id, "approved"], "resume uses the original run after switching");
    t.eq(f.steps(), ["write", "review 1"], "resume submitted no new model calls");
  });
}
