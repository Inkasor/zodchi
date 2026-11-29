import fs from "node:fs";
import path from "node:path";
import crypto from "node:crypto";
import childProcess from "node:child_process";
import { syncBuiltinESMExports } from "node:module";

function initNestedRepo(t, f, gitOut, repo) {
  if (!t.recordingFlow) return gitOut(repo, ["init", "--quiet"]);
  // gitOut returns trimmed text. Observe its one synchronous spawn before that conversion.
  const spawn = childProcess.spawnSync;
  childProcess.spawnSync = (program, argv, options) => {
    const result = spawn(program, argv, { ...options, encoding: "buffer" });
    t.observe(f.w, "nestedGitInit", {
      program, argv, cwd: options.cwd ?? process.cwd(), code: result.status, timedOut: false,
      stdoutBytes: result.stdout && [...result.stdout], stderrBytes: result.stderr && [...result.stderr],
    });
    const decode = stream => stream?.toString(options.encoding) ?? stream;
    return { ...result, output: result.output?.map(decode) ?? result.output,
      stdout: decode(result.stdout), stderr: decode(result.stderr) };
  };
  syncBuiltinESMExports();
  try {
    return gitOut(repo, ["init", "--quiet"]);
  } finally {
    childProcess.spawnSync = spawn;
    syncBuiltinESMExports();
  }
}

function snapshot(dir, known = [".zodchi-audit.json", "first.txt"]) {
  const stat = fs.lstatSync(dir, { throwIfNoEntry: false });
  if (!stat) return null;
  if (!stat.isDirectory()) throw new Error("expected a fixture directory");
  return fs.readdirSync(dir).sort().map(name => {
    const file = path.join(dir, name);
    if (!known.includes(name) || !fs.lstatSync(file).isFile()) throw new Error("unexpected fixture artifact");
    return { path: name, bytes: [...fs.readFileSync(file)] };
  });
}

function flowEntries(f) {
  const dir = path.join(f.w.zhome, "flows");
  const stat = fs.lstatSync(dir, { throwIfNoEntry: false });
  if (!stat) return null;
  if (!stat.isDirectory()) throw new Error("unexpected flows directory type");
  return fs.readdirSync(dir).sort();
}

function journal(f, result) {
  const id = result.json?.runId;
  if (!/^\d{8}-\d{6}-[0-9a-f]{6}$/.test(id)) throw new Error("invalid recorded audit run ID");
  const dir = path.join(f.w.zhome, "flows", id);
  if (!fs.lstatSync(path.dirname(dir)).isDirectory() ||
      result.json.journal !== dir || result.json.inventory !== path.join(dir, "inventory.json")) {
    throw new Error("audit artifacts are outside the expected run");
  }
  return { path: dir, files: snapshot(dir, ["events.jsonl", "inventory.json", "result.json", "run.json"]) };
}

function metadata(root, names) {
  return names.map(name => [name, Number(fs.lstatSync(path.join(root, name), { bigint: true }).mtimeNs / 1000000n)]);
}

function modelTurns(f) {
  const file = path.join(f.w.codex, "fake-turns.jsonl");
  if (!fs.existsSync(file)) return null;
  if (!fs.lstatSync(file).isFile()) throw new Error("expected the fake model log file");
  return [...fs.readFileSync(file)];
}

export default function register({ scenario, flowWorld, gitOut, zodchi }) {
  scenario("flow-workspace-audit-search", "search without publishing private terms or traversing exclusions and links", async t => {
    const f = flowWorld(t, "flow-workspace-audit-search");
    if (t.recordingFlow) t.observe(f.w, "fixtureBase", f.base);
    const root = path.join(f.w.dir, "workspace");
    const term = "QuokkaPrivateFixture";
    const sigmaTerm = "ΟΣ";
    const terms = path.join(f.w.dir, "terms.txt");
    fs.mkdirSync(path.join(root, "excluded", "nested"), { recursive: true });
    fs.writeFileSync(terms, `unused\n${term}\n${sigmaTerm}\n`);
    const matchName = `match-${term}-${sigmaTerm}.txt`;
    fs.writeFileSync(path.join(root, matchName), `${term} ${term.toLowerCase()}\nother\n${term}\n`);
    fs.writeFileSync(path.join(root, "excluded", "nested", "hidden.txt"), term);
    for (const dir of ["cache", "mycache"]) {
      fs.mkdirSync(path.join(root, dir));
      fs.writeFileSync(path.join(root, dir, "item.txt"), sigmaTerm);
    }
    fs.writeFileSync(path.join(root, "binary.bin"), Buffer.concat([Buffer.from([0]), Buffer.from(term)]));
    fs.writeFileSync(path.join(root, "large.txt"), `${term}${"x".repeat(1024 * 1024)}`);
    const outside = path.join(f.w.dir, "outside.txt");
    fs.writeFileSync(outside, term);
    fs.symlinkSync(outside, path.join(root, "outside-link"), "file");
    const args = path.join(f.w.dir, "search.json");
    fs.writeFileSync(args, JSON.stringify({ root, search: { terms, exclude: ["excluded", "**/cache"], maxFileMb: 1 } }));
    if (t.recordingFlow) {
      t.observe(f.w, "searchInput", { path: args, bytes: [...fs.readFileSync(args)] });
      t.observe(f.w, "terms", [...fs.readFileSync(terms)]);
      t.observe(f.w, "beforeStart", flowEntries(f));
      t.observe(f.w, "workspaceTimes", metadata(root, [
        "binary.bin", "cache", "cache/item.txt", "excluded", "excluded/nested", "excluded/nested/hidden.txt",
        "large.txt", matchName, "mycache", "mycache/item.txt", "outside-link",
      ]));
      t.observe(f.w, "outsideLink", fs.readlinkSync(path.join(root, "outside-link")));
    }
    const result = await zodchi(t, f.w, ["flow", "workspace-audit", "--args", args], { cwd: f.r, env: f.w.env });
    t.eq(result.code, 0, "search completes");
    if (t.recordingFlow) t.observe(f.w, "surveyed", journal(f, result));
    const inventory = JSON.parse(fs.readFileSync(result.json.inventory, "utf8"));
    t.eq(inventory.search.files.map(file => [file.path, file.terms]), [
      ["match-[term 2]-[term 3].txt", [{ index: 2, count: 3, lines: [1, 3] }]],
      ["mycache/item.txt", [{ index: 3, count: 1, lines: [1] }]],
    ], "only eligible text files match, with line numbers and term indices");
    t.eq(inventory.search.files[0].pathSha256, crypto.createHash("sha256").update(matchName).digest("hex"), "the redacted path retains a fingerprint of the original");
    const content = fs.readFileSync(path.join(root, matchName));
    if (t.recordingFlow) t.observe(f.w, "matchingBytes", [...content]);
    t.eq([inventory.search.files[0].bytes, inventory.search.files[0].sha256],
      [content.length, crypto.createHash("sha256").update(content).digest("hex")], "matching file size and digest identify the inspected bytes");
    const matchingItem = inventory.items.find(item => item.path === inventory.search.files[0].path);
    t.eq([matchingItem?.state.bytes ?? null, matchingItem?.state.sha256 ?? null],
      [inventory.search.files[0].bytes, inventory.search.files[0].sha256], "inventory and search describe the same bytes");
    t.eq(inventory.search.summary.find(term => term.index === 2), { index: 2, files: 1, matches: 3 }, "summary counts files and matches");
    const journalText = dir => fs.readdirSync(dir, { withFileTypes: true }).map(entry => {
      const file = path.join(dir, entry.name);
      return entry.isDirectory() ? journalText(file) : fs.readFileSync(file, "utf8");
    }).join("\n");
    t.ok(!result.out.toLowerCase().includes(term.toLowerCase()), "stdout contains no term");
    t.ok(!journalText(result.json.journal).toLowerCase().includes(term.toLowerCase()), "journal contains no term");
    t.ok(!result.out.includes(sigmaTerm) && !journalText(result.json.journal).includes(sigmaTerm),
      "stdout and journal redact the term ending in uppercase sigma");

    // Recreate the durable state immediately after journal creation.
    fs.unlinkSync(result.json.inventory);
    fs.unlinkSync(path.join(result.json.journal, "result.json"));
    fs.truncateSync(path.join(result.json.journal, "events.jsonl"));
    if (t.recordingFlow) t.observe(f.w, "beforeResume", journal(f, result));
    const interrupted = await zodchi(t, f.w, ["flow", "workspace-audit", "--resume", result.json.runId], { cwd: f.r, env: f.w.env });
    t.ok(interrupted.code !== 0 && (interrupted.out + interrupted.err).includes("Start a new workspace audit with the original arguments."),
      "resuming an interrupted search requests a restart");
    t.ok(!fs.existsSync(result.json.inventory), "resume writes no inventory without the original search");
    t.ok(!journalText(result.json.journal).includes(term), "the interrupted run does not publish the private filename");
    if (t.recordingFlow) {
      t.observe(f.w, "interrupted", journal(f, result));
      t.observe(f.w, "finalFlows", flowEntries(f));
      t.observe(f.w, "modelTurns", modelTurns(f));
    }
  });

  scenario("flow-workspace-audit-copies", "approve a pinned inventory and copy only the eligible original bytes", async t => {
    const f = flowWorld(t, "flow-workspace-audit-copies");
    if (t.recordingFlow) t.observe(f.w, "fixtureBase", f.base);
    const root = path.join(f.w.dir, "workspace");
    const archive = path.join(f.w.dir, "verified copy");
    fs.mkdirSync(root);
    const nestedRepo = path.join(root, "source repo");
    fs.mkdirSync(path.join(nestedRepo, "worktree-dir"), { recursive: true });
    initNestedRepo(t, f, gitOut, nestedRepo);
    fs.writeFileSync(path.join(nestedRepo, "worktree-dir", "working.txt"), "nested working file");
    fs.writeFileSync(path.join(root, "first.txt"), "original file");
    fs.writeFileSync(path.join(root, "second.txt"), "changes before copying");
    const args = path.join(f.w.dir, "audit.json");
    const reply = path.join(f.w.dir, "reply.json");
    const run = argv => zodchi(t, f.w, ["flow", ...argv], { cwd: f.r, env: f.w.env });
    const term = "QuokkaArchiveÉchantillon";
    const terms = path.join(f.w.dir, "terms.txt");
    fs.writeFileSync(terms, `\uFEFF\n  ${term}  \n`);
    const search = { terms };
    const privateArchive = path.join(f.w.dir, `copy-for-${term.toLowerCase()}`);
    const observeFile = (name, file) => {
      if (t.recordingFlow) t.observe(f.w, name, { path: file, bytes: [...fs.readFileSync(file)] });
    };
    const observeArchive = name => {
      if (t.recordingFlow) t.observe(f.w, name, snapshot(archive));
    };
    if (t.recordingFlow) {
      t.observe(f.w, "terms", [...fs.readFileSync(terms)]);
      t.observe(f.w, "workspaceTimes", metadata(root, ["first.txt", "second.txt", "source repo"]));
      t.observe(f.w, "beforeStart", flowEntries(f));
    }
    fs.writeFileSync(args, JSON.stringify({ root, archive: privateArchive, search }));
    observeFile("refusedInput", args);
    const refused = await run(["workspace-audit", "--args", args]);
    t.eq([refused.code, refused.json?.refused ?? null],
      [2, "The archive destination contains a private term at index 2. Choose a destination without it."],
      "the refusal identifies the private term by its original line index");
    t.ok(!(refused.out + refused.err).toLowerCase().includes(term.toLowerCase()), "the refusal output contains no private term");
    const flows = path.join(f.w.zhome, "flows");
    t.ok(!fs.existsSync(flows) || fs.readdirSync(flows).length === 0, "the refusal creates no audit journal");
    if (t.recordingFlow) {
      t.observe(f.w, "refusedFlows", flowEntries(f));
      t.observe(f.w, "refusedArchive", snapshot(privateArchive));
    }

    fs.writeFileSync(args, JSON.stringify({ root, archive, search }));
    observeFile("cleanInput", args);
    const clean = await run(["workspace-audit", "--args", args]);
    t.eq([clean.code, clean.json?.status ?? null], [2, "waiting"], "search with a clean destination reaches the owner gate");
    if (t.recordingFlow) t.observe(f.w, "clean", journal(f, clean));
    const cleanInventory = JSON.parse(fs.readFileSync(clean.json.inventory, "utf8"));
    t.ok(Object.hasOwn(cleanInventory, "search") && !fs.existsSync(archive), "the clean start publishes the search inventory before copying");
    observeArchive("cleanArchive");

    fs.writeFileSync(args, JSON.stringify({ root, archive }));
    observeFile("openedInput", args);
    const opened = await run(["workspace-audit", "--args", args]);
    t.eq([opened.code, opened.json?.status], [2, "waiting"], "the workflow hands the inventory to the owner");
    const id = opened.json.runId;
    const status = await run(["status", id]);
    t.eq([status.json?.status, status.json?.step], ["waiting", "owner decisions"], "the next process sees the owner gate");
    if (t.recordingFlow) {
      if (id === clean.json.runId) throw new Error("the inventory-only start reused the search journal");
      t.observe(f.w, "opened", journal(f, opened));
    }
    const inventory = JSON.parse(fs.readFileSync(opened.json.inventory, "utf8"));
    t.eq(inventory.items.find(item => item.path === "source repo")?.archivable ?? null, false, "a repository is reported and cannot be picked");
    t.eq(inventory.items.find(item => item.path === "source repo")?.state.kind ?? null, "git", "inventory reports the nested repository");
    t.ok(!Object.hasOwn(inventory, "search"), "an inventory-only run with a nested worktree reports no search work");
    t.ok(!fs.existsSync(archive), "survey creates no archive");
    observeArchive("openedArchive");
    fs.writeFileSync(reply, JSON.stringify({ inventorySha256: "a different inventory", copy: ["first.txt"] }));
    observeFile("staleReply", reply);
    const accepted = await run(["reply", id, "--file", reply]);
    t.eq(accepted.code, 0, "the reply is stored for validation by the resumed workflow");
    const mismatch = await run(["workspace-audit", "--resume", id]);
    t.eq([mismatch.code, mismatch.json?.status], [2, "waiting"], "a stale approval cannot authorize copies");
    t.ok(!fs.existsSync(archive), "no archive from a stale approval");
    observeArchive("staleArchive");
    if (t.recordingFlow) t.observe(f.w, "stale", journal(f, opened));
    fs.writeFileSync(path.join(root, "second.txt"), "new source bytes");
    fs.writeFileSync(reply, JSON.stringify({
      inventorySha256: opened.json.inventorySha256, copy: ["first.txt", "second.txt"],
    }));
    observeFile("approvedReply", reply);
    t.eq((await run(["reply", id, "--file", reply])).code, 0, "record the exact approved selection");
    const copied = await run(["workspace-audit", "--resume", id]);
    t.eq([copied.code, copied.json?.outcome], [2, "partial"], "a changed source is reported and skipped");
    t.eq(copied.json.copies.map(item => item.status), ["verified", "skipped"], "the receipts reflect each actual action");
    observeArchive("copiedArchive");
    const first = fs.readFileSync(path.join(archive, "first.txt"));
    const hash = crypto.createHash("sha256").update(first).digest("hex");
    t.eq([first.toString(), hash], ["original file", copied.json.copies[0].sha256], "the archived bytes match the inventory");
    t.ok(fs.existsSync(path.join(root, "first.txt")) && !fs.existsSync(path.join(archive, "second.txt")), "the approval preserves the original");
    if (t.recordingFlow) {
      t.observe(f.w, "copied", journal(f, copied));
      t.observe(f.w, "retained", ["first.txt", "second.txt", "source repo/worktree-dir/working.txt"].map(name =>
        [name, [...fs.readFileSync(path.join(root, name))]]));
    }
    const replay = await run(["workspace-audit", "--resume", id]);
    t.eq([replay.code, replay.json?.copies], [2, copied.json.copies], "resume returns the original receipt");
    observeArchive("replayArchive");
    if (t.recordingFlow) {
      t.observe(f.w, "replay", journal(f, replay));
      t.observe(f.w, "finalFlows", flowEntries(f));
      t.observe(f.w, "modelTurns", modelTurns(f));
    }
  });
}
