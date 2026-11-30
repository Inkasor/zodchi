import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import path from "node:path";
import test from "node:test";
import { compare, scenarios } from "./video-manifest.mjs";

const p = path.posix;
const bytes = text => [...Buffer.from(text)];
const b64 = text => Buffer.from(text).toString("base64");
const sha = text => createHash("sha256").update(text).digest("hex");
const success = 10;

function setReply(entry, body) {
  entry.json = entry.code === 0 ? { ...body, lineSha256: sha(JSON.stringify(body)) } : body;
  entry.stdout = JSON.stringify(entry.json) + "\n";
  entry.stdoutBytes = bytes(entry.stdout);
}

function receipt(side) {
  const root = `/scratch/${side}`;
  const commands = [], observations = [];
  const file = "video/manifest.json";
  const at = side === "node" ? "2026-11-29T17:01:02.001Z" : "2026-11-29T17:10:11.123Z";
  let fixture = p.join(root, "first");
  let tree = [["", "directory"], ["video", "directory"]];
  const init = { id: "demo", format: "short" };
  const mkSpec = fields => JSON.stringify({ api: 1, dir: p.join(fixture, "video"), ...fields });
  const snapshot = name => observations.push({
    name, afterCommands: commands.length, value: { root: fixture, entries: structuredClone(tree) },
  });
  function invoke(spec, code, body, fault = "", create) {
    snapshot("snapshot-before");
    const argv = [`/src/${side}/scripts/e2e/fixtures/video-manifest-v1.mjs`];
    if (spec !== null) argv.push("video-init", spec);
    const entry = {
      program: side === "node" ? process.execPath : "node", argv, cwd: root,
      code, timedOut: false, env: { ZODCHI_VIDEO_FAIL: fault }, stderr: "", stderrBytes: [],
    };
    if (create !== undefined) {
      const manifest = { version: 1, id: "demo", format: "short", status: "draft",
        proposed: { title: create, description: "", prompt: "", voiceText: "" }, deliveryLimitBytes: 20971520,
        sources: [], segments: [], audio: [], costs: [], claims: [], renders: [], chosen: null, publication: null,
        history: [{ at, event: "init", render: null, by: "helper", words: null }] };
      const raw = JSON.stringify(manifest, null, 2) + "\n";
      tree = [["", "directory"], ["video", "directory"], [file, "file", b64(raw)], ["video/renders", "directory"]];
      body = { ok: true, manifest: "manifest.json", manifestSha256: sha(raw), api: 1 };
    }
    setReply(entry, body);
    commands.push(entry);
    snapshot("snapshot-after");
  }
  const refuse = (spec, error, code = 0, fault) => invoke(spec, code,
    code === 0 ? { ok: false, error, api: 1 } : { ok: false, api: 1, error }, fault);
  refuse(mkSpec({ ...init, id: "bad id" }), "id: invalid video id");
  refuse(mkSpec({ ...init, format: "square" }), "format: expected short or long");
  refuse(mkSpec({ format: "long" }), "id: expected string", 2);
  refuse(mkSpec({ api: 2, extra: true }), "expected api 1", 3);
  refuse(null, "expected a video command and one JSON spec", 2);
  refuse(mkSpec({ ...init, extra: false }), "extra: unknown spec field", 2);
  refuse("{", "Expected property name or '}' in JSON at position 1", 2);
  refuse("[]", "expected an object spec", 2);
  refuse("b64:***", "invalid base64 spec", 2);
  refuse(mkSpec(init), "simulated manifest rename failure", 0, "rename");
  invoke("b64:" + b64(mkSpec({ ...init, title: "Demo cut" })), 0, null, "", "Demo cut");
  refuse(mkSpec(init), "manifest.json already exists");
  fixture = p.join(root, "fresh");
  tree = [["", "directory"], ["video", "directory"], ["video/renders", "directory"]];
  refuse(mkSpec(init), "simulated manifest write failure", 0, "write");
  invoke(mkSpec(init), 0, null, "", "");
  const assertions = commands.map(() => ({ name: "video helper exit, reply and fixture checks passed", passed: true }));
  assertions.push({ name: "video scenario assertions passed", passed: true });
  return { scenario: scenarios[0], root, commands, observations, assertions, verdict: "pass" };
}

const pair = () => [receipt("node"), receipt("rust"), "/bin/left/zodchi", "/bin/right/zodchi"];

test("binds only fixture paths, event times and their measured digests", () => {
  compare(...pair());
});

test("rejects a changed reply byte with consistent text, JSON and digest", () => {
  const args = pair();
  const entry = args[1].commands[0];
  const { lineSha256, ...body } = entry.json;
  setReply(entry, { ...body, error: body.error.replace("invalid", "Invalid") });
  assert.throws(() => compare(...args), /command 1 stdout differs/);
});

test("rejects a corrupted lineSha256 even when text and JSON agree", () => {
  const args = pair();
  const entry = args[1].commands[success];
  entry.json.lineSha256 = "0".repeat(64);
  entry.stdout = JSON.stringify(entry.json) + "\n";
  entry.stdoutBytes = bytes(entry.stdout);
  assert.throws(() => compare(...args), /lineSha256 digest/);
});

test("rejects an omitted directory creation even when both lanes omit it", () => {
  const args = pair();
  for (const lane of args.slice(0, 2)) lane.observations[success * 2 + 1].value.entries.pop();
  assert.throws(() => compare(...args), /init renders directory effect/);
});

test("rejects a missing command even when both lanes omit it", () => {
  const args = pair();
  for (const lane of args.slice(0, 2)) {
    lane.commands.splice(4, 1);
    lane.observations.splice(8, 2);
  }
  assert.throws(() => compare(...args), /video command count/);
});

test("rejects reordered filesystem evidence", () => {
  const args = pair();
  const rows = args[1].observations;
  [rows[2], rows[3]] = [rows[3], rows[2]];
  assert.throws(() => compare(...args), /ordered filesystem snapshot/);
});

test("rejects a changed stderr byte", () => {
  const args = pair();
  args[1].commands[0].stderr = "!";
  args[1].commands[0].stderrBytes = bytes("!");
  assert.throws(() => compare(...args), /command 1 stderr differs/);
});

test("rejects a changed manifest byte with consistent manifest and line digests", () => {
  const args = pair();
  const right = args[1];
  const entry = right.commands[success];
  for (const i of [success * 2 + 1, success * 2 + 2, success * 2 + 3]) {
    const row = right.observations[i].value.entries.find(([name]) => name === "video/manifest.json");
    const raw = Buffer.from(row[2], "base64").toString("utf8").replace("Demo cut", "Demo Cut");
    row[2] = b64(raw);
    setReply(entry, { ok: true, manifest: "manifest.json", manifestSha256: sha(raw), api: 1 });
  }
  assert.throws(() => compare(...args), /command 11 stdout differs/);
});
