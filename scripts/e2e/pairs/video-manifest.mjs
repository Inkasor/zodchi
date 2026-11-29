import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import path from "node:path";

export const scenarios = [
  "video-manifest-init", "video-manifest-check", "video-manifest-renders",
  "video-manifest-status", "video-manifest-paths",
];

const [init, check, allocate, complete, status] = [
  "video-init", "video-check", "video-render-new", "video-render-done", "video-set-status",
];
const refuse = (name, { code = 0, fault = "", raw } = {}) => ({ name, code, ok: false, fault, raw });
const repeat = (step, count) => Array(count).fill(step);
const plans = [
  [
    ...repeat(refuse(init), 2), refuse(init, { code: 2 }), refuse(init, { code: 3 }),
    refuse(null, { code: 2 }), refuse(init, { code: 2 }),
    ...["{", "[]", "b64:***"].map(raw => refuse(init, { code: 2, raw })),
    refuse(init, { fault: "rename" }), { name: init, base64: true }, refuse(init),
    refuse(init, { fault: "write" }), init,
  ],
  [
    refuse(check), refuse(check), init, check, allocate, complete, check,
    ...repeat(check, 14), refuse(allocate), ...repeat(check, 11),
  ],
  [
    init, allocate, allocate, allocate, refuse(allocate),
    refuse(allocate, { fault: "write" }), refuse(allocate, { fault: "rename" }), allocate,
    refuse(complete), refuse(complete), complete, refuse(complete), complete, complete, refuse(complete),
  ],
  [
    init, allocate, refuse(status), complete, ...repeat(refuse(status), 6),
    allocate, complete, refuse(status), allocate, complete, refuse(status),
    allocate, complete, refuse(status), refuse(status), check, check, check, status,
    refuse(status), refuse(status), allocate, complete, ...repeat(refuse(status), 4),
    status, allocate, complete, check,
  ],
  [
    ...repeat(refuse(init), 5), init, refuse(allocate), check, check, allocate,
    refuse(complete), refuse(complete),
  ],
];

const sha = value => createHash("sha256").update(value).digest("hex");
const compact = JSON.stringify;
const pretty = value => JSON.stringify(value, null, 2) + "\n";
const object = value => value !== null && typeof value === "object" && !Array.isArray(value);
const bytes = (value, label) => {
  assert.ok(Array.isArray(value) && value.every(n => Number.isInteger(n) && n >= 0 && n <= 255), label);
  return Buffer.from(value);
};
function utf8(buffer, label) {
  const text = buffer.toString("utf8");
  assert.ok(Buffer.from(text).equals(buffer), label + " UTF-8");
  return text;
}
function decodeBase64(text) {
  assert.equal(typeof text, "string", "base64 string");
  const buffer = Buffer.from(text, "base64");
  assert.equal(buffer.toString("base64"), text, "canonical base64");
  return buffer;
}

function orderedJson(text, serialize, label) {
  const value = JSON.parse(text);
  // Also rejects duplicate keys and changes to whitespace, escaping or framing.
  assert.equal(serialize(value), text, label + " JSON bytes");
  return value;
}

function snapshot(observation, name, afterCommands, root, p) {
  const { value, ...fields } = observation ?? {};
  assert.deepEqual(fields, { name, afterCommands }, "ordered filesystem snapshot");
  assert.deepEqual(Object.keys(value).sort(), ["entries", "root"], "snapshot fields");
  assert.equal(value.root, root, "snapshot fixture");
  const tree = new Map();
  for (const entry of value.entries) {
    const [relative, kind, data] = entry;
    assert.equal(typeof relative, "string", "snapshot path");
    assert.ok(relative === "" || (!p.isAbsolute(relative) && p.normalize(relative) === relative
      && !relative.split(p.sep).some(part => part === ".." || part === "." || part === "")), "relative snapshot path");
    assert.ok(!tree.has(relative), "duplicate snapshot path");
    if (relative) {
      const parent = p.dirname(relative);
      assert.equal(tree.get(parent === "." ? "" : parent)?.[0], "directory", "snapshot parent");
    }
    if (kind === "file") decodeBase64(data);
    else assert.ok(kind === "directory" || (kind === "link" && typeof data === "string"), "snapshot entry type");
    assert.equal(entry.length, kind === "directory" ? 2 : 3, "snapshot entry fields");
    tree.set(relative, entry.slice(1));
  }
  assert.deepEqual(tree.get(""), ["directory"], "fixture root directory");
  assert.deepEqual(tree.get("video"), ["directory"], "video directory");
  return tree;
}

function manifest(tree, file) {
  if (!tree.has(file)) return {};
  const [kind, data] = tree.get(file);
  assert.equal(kind, "file", "manifest entry type");
  const raw = utf8(decodeBase64(data), "manifest");
  // The check scenario explicitly tests one malformed byte.
  if (raw === "{") return { raw };
  return { raw, value: orderedJson(raw, pretty, "manifest") };
}

const eventKey = (event, render) => compact([event, render]);

function normalizedManifest({ raw, value }, clock, sourcePath) {
  if (value === undefined) return raw;
  const normalized = structuredClone(value);
  const bindTime = (row, field, event, render) => {
    const bound = clock.get(eventKey(event, render));
    assert.ok(bound, "unknown manifest event time");
    assert.equal(row[field], bound.time, "manifest event time differs from its original");
    row[field] = bound.token;
  };
  const bindSource = cut => {
    const row = cut?.sources?.[0];
    const bound = sourcePath.get(row?.path);
    if (bound !== undefined) row.path = bound;
    return bound !== undefined;
  };
  bindSource(normalized);
  for (const row of normalized?.history ?? []) bindTime(row, "at", row.event, row.render);
  if (Array.isArray(normalized?.renders)) {
    for (const [i, row] of normalized.renders.entries()) {
      if (!object(row)) continue;
      if (Object.hasOwn(row, "createdAt")) bindTime(row, "createdAt", "render-new", row.id);
      if (Object.hasOwn(row, "doneAt") && row.doneAt !== null) bindTime(row, "doneAt", "render-done", row.id);
      if (bindSource(row.edit)) {
        assert.equal(row.editSha256, sha(compact(value.renders[i].edit)), "frozen edit digest");
        row.editSha256 = sha(compact(row.edit));
      }
    }
  }
  return pretty(normalized);
}

function verifyEffects(before, after, previous, next, file, plan, spec, answer, clock, p, index) {
  if (!plan.ok || plan.name === check) {
    assert.deepEqual([...after], [...before], "refusal/check filesystem effect");
    return;
  }
  const remaining = new Map(after);
  assert.ok(object(next.value) && next.raw !== previous.raw, "missing manifest effect");
  remaining.delete(file);
  const unchanged = new Map(before);
  unchanged.delete(file);
  const renders = p.join("video", "renders");
  let event;
  let render = null;
  if (plan.name === init) {
    assert.ok(!before.has(file), "init overwrites manifest");
    assert.deepEqual(after.get(renders), ["directory"], "init renders directory effect");
    if (!before.has(renders)) remaining.delete(renders);
    event = "init";
  } else if (plan.name === allocate) {
    render = answer.render;
    event = "render-new";
    const folder = p.join(renders, render);
    assert.ok(!before.has(folder) && !after.has(p.join("video", answer.path)), "allocation must reserve new media path");
    assert.deepEqual(after.get(folder), ["directory"], "allocation directory effect");
    remaining.delete(folder);
  } else {
    render = spec.render;
    event = plan.name === complete ? "render-done" : spec.status;
  }
  assert.deepEqual([...remaining], [...unchanged], "unrelated filesystem effect");
  const { history } = next.value;
  assert.ok(Array.isArray(history), "manifest history effect");
  assert.deepEqual(history.slice(0, -1), previous.value?.history ?? [], "prior history preserved in order");
  const last = history.at(-1);
  assert.ok(object(last), "missing appended history effect");
  const owner = plan.name === status;
  assert.deepEqual(last, { at: last.at, event, render, by: owner ? "owner" : "helper",
    words: owner ? spec.ownerWords : null }, "appended history effect");
  assert.match(last.at, /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/u);
  assert.equal(new Date(last.at).toISOString(), last.at, "event timestamp");
  const key = eventKey(event, render);
  assert.ok(!clock.has(key), "repeated event binding");
  clock.set(key, { time: last.at, token: `<event-${index}>` });
}

function linkTarget(data, p) {
  return p === path.win32 && data.startsWith("\\\\?\\") ? data.slice(4) : data;
}

function normalizeTree(tree, file, normalized, targets, p) {
  return [...tree].map(([name, [kind, data]]) => {
    if (kind === "directory") return [name, kind];
    if (kind === "file") return [name, kind, name === file ? Buffer.from(normalized).toString("base64") : data];
    const target = linkTarget(data, p);
    assert.ok(targets.has(target), "unexpected fixture link target");
    return [name, kind, targets.get(target)];
  });
}

function lane(record, side) {
  const { scenario, root, verdict, commands, observations, assertions, error, ...unknown } = record;
  assert.deepEqual(unknown, {}, "record fields");
  assert.equal(verdict, "pass", "video scenario verdict");
  assert.ok(error === undefined || error === null, "scenario error");
  const scenarioIndex = scenarios.indexOf(scenario);
  const plan = plans[scenarioIndex];
  assert.ok(plan, "video scenario");
  const windows = /^[a-z]:\\/iu.test(root);
  const p = windows ? path.win32 : path.posix;
  assert.ok(p.isAbsolute(root) && p.resolve(root) === root, "record root");
  assert.equal(commands.length, plan.length, "video command count");
  assert.equal(observations.length, plan.length * 2, "video filesystem snapshot count");
  assert.ok(assertions.length >= plan.length && assertions.every(row => row.passed === true
    && typeof row.name === "string" && row.name.length), "video assertions");
  if (side === "node") {
    assert.deepEqual(assertions.map(row => row.name), [
      ...repeat("video helper exit, reply and fixture checks passed", plan.length), "video scenario assertions passed",
    ], "Node assertion receipts");
  }
  const helpers = new Set();
  const fixtures = [];
  return plan.map((step, index) => {
    try {
      const expected = { code: 0, ok: true, fault: "", ...(typeof step === "string" ? { name: step } : step) };
      const fixtureIndex = scenarioIndex === 0 && index >= 12 ? 1 : 0;
      const first = observations[index * 2];
      const fixtureRoot = first?.value?.root;
      if (!fixtures[fixtureIndex]) {
        const relative = p.relative(root, fixtureRoot);
        assert.ok(relative && !relative.startsWith(".." + p.sep) && relative !== ".."
          && !p.isAbsolute(relative) && p.join(root, relative) === fixtureRoot, "fixture root containment");
        assert.ok(fixtures.every(f => f.root !== fixtureRoot), "distinct fixture roots");
        fixtures[fixtureIndex] = { root: fixtureRoot, clock: new Map() };
      }
      const fixture = fixtures[fixtureIndex];
      const { clock } = fixture;
      const dir = p.join(fixture.root, "video");
      const file = p.join("video", "manifest.json");
      const outside = p.join(fixture.root, "outside");
      const mediaTarget = p.join(outside, "frames");
      const targets = new Map(scenarioIndex === 4 ? [
        [outside, "<fixture>/outside"], [mediaTarget, "<fixture>/outside/frames"],
      ] : []);
      const sourcePaths = new Map(scenarioIndex === 4 ? [
        [outside, "<fixture>/outside"], [p.join(outside, "missing"), "<fixture>/outside/missing"],
      ] : []);
      const before = snapshot(first, "snapshot-before", index, fixture.root, p);
      const after = snapshot(observations[index * 2 + 1], "snapshot-after", index + 1, fixture.root, p);
      const previous = manifest(before, file);
      const next = manifest(after, file);
      const previousBytes = normalizedManifest(previous, clock, sourcePaths);
      const { program, argv, cwd, code, stdout, stderr, stdoutBytes, stderrBytes, timedOut, env, json, ...extra } = commands[index];
      assert.deepEqual(extra, {}, "command fields");
      const expectedProgram = side === "node" ? process.execPath
        : windows && scenarioIndex < 2 ? "node.exe" : "node";
      assert.equal(program, expectedProgram, "video helper interpreter");
      assert.equal(cwd, root, "helper cwd");
      assert.equal(timedOut, false, "helper timeout");
      assert.equal(code, expected.code, "helper exit");
      assert.deepEqual(env, { ZODCHI_VIDEO_FAIL: expected.fault }, "helper fault injection");
      assert.equal(argv.length, expected.name === null ? 1 : 3, "helper argv length");
      const helper = argv[0];
      assert.ok(p.isAbsolute(helper) && p.resolve(helper) === helper
        && helper.endsWith(p.sep + p.join("scripts", "e2e", "fixtures", "video-manifest-v1.mjs")), "video helper path");
      helpers.add(helper);
      assert.equal(helpers.size, 1, "helper checkout consistency");
      let spec, argument;
      if (expected.name !== null) {
        assert.equal(argv[1], expected.name, "helper command");
        if (expected.raw !== undefined) {
          assert.equal(argv[2], expected.raw, "malformed spec bytes");
          argument = argv[2];
        } else {
          const input = expected.base64 ? utf8(decodeBase64(argv[2].slice(4)), "base64 spec") : argv[2];
          if (expected.base64) assert.ok(argv[2].startsWith("b64:"), "base64 spec prefix");
          spec = orderedJson(input, compact, "spec");
          const badDirs = ["relative", dir + "/../video", dir + "\\..\\video", p.join(dir, "missing")];
          const badDir = scenarioIndex === 4 && index < badDirs.length;
          assert.equal(spec.dir, badDir ? badDirs[index] : dir, "spec directory");
          assert.equal(spec.api, scenarioIndex === 0 && index === 3 ? 2 : 1, "spec API");
          const boundDir = badDir ? ["relative", "<dir>/../video", "<dir>\\..\\video", "<dir>/missing"][index] : "<dir>";
          argument = compact({ ...spec, dir: boundDir });
          if (expected.base64) argument = "b64:" + Buffer.from(argument).toString("base64");
        }
      }
      const output = utf8(bytes(stdoutBytes, "stdout bytes"), "stdout");
      const diagnostics = utf8(bytes(stderrBytes, "stderr bytes"), "stderr");
      assert.equal(stdout, output, "stdout text");
      assert.equal(stderr, diagnostics, "stderr text");
      assert.match(output, /^\{[^\r\n]*\}\r?\n$/u);
      const newline = output.endsWith("\r\n") ? "\r\n" : "\n";
      const answer = orderedJson(output.slice(0, -newline.length), compact, "reply");
      assert.equal(compact(json), compact(answer), "recorded JSON");
      assert.equal(answer.api, 1, "reply API");
      assert.equal(answer.ok, expected.ok, "reply outcome");
      assert.ok(!Object.hasOwn(answer, "plugin"), "unexpected reply plugin");
      if (!expected.ok) assert.ok(typeof answer.error === "string" && answer.error.length, "missing refusal");
      const { lineSha256, ...body } = answer;
      if (code === 0) {
        assert.equal(Object.keys(answer).at(-1), "lineSha256", "lineSha256 position");
        assert.equal(lineSha256, sha(compact(body)), "lineSha256 digest");
      } else assert.ok(!Object.hasOwn(answer, "lineSha256"), "usage reply digest");

      if (expected.ok && expected.name === allocate) {
        assert.match(answer.render, /^r[1-9]\d*$/u);
        assert.ok(["mp4", "wav"].includes(spec.ext), "fixture extension");
        assert.equal(answer.path, `renders/${answer.render}/${answer.render}.${spec.ext}`, "relative render path");
        assert.equal(answer.absolutePath, p.join(dir, answer.path), "absolute render containment");
        body.absolutePath = "<dir>/" + answer.path;
      }
      verifyEffects(before, after, previous, next, file, expected, spec, answer, clock, p, index);
      const nextBytes = normalizedManifest(next, clock, sourcePaths);
      const hasManifestDigest = expected.ok && [init, check, complete, status].includes(expected.name);
      assert.equal(Object.hasOwn(answer, "manifestSha256"), hasManifestDigest, "manifest digest presence");
      if (hasManifestDigest) {
        assert.equal(answer.manifestSha256, sha(next.raw), "manifestSha256 digest");
        body.manifestSha256 = sha(nextBytes);
      }
      if (expected.ok && [allocate, status].includes(expected.name)) {
        const render = expected.name === allocate ? answer.render : spec.render;
        const rowIndex = next.value.renders.findIndex(row => row.id === render);
        assert.ok(rowIndex >= 0, "reply render effect");
        const row = next.value.renders[rowIndex];
        assert.equal(answer.editSha256, sha(compact(row.edit)), "reply edit digest");
        assert.equal(answer.editSha256, row.editSha256, "manifest edit digest");
        body.editSha256 = JSON.parse(nextBytes).renders[rowIndex].editSha256;
      }
      if (scenarioIndex === 4 && [4, 6, 10, 11].includes(index)) {
        const renders = p.join("video", "renders");
        const linked = index < 10 ? renders : index === 10 ? p.join(renders, "r1") : p.join(renders, "r1", "r1.mp4");
        const [kind, target] = before.get(linked) ?? [];
        assert.equal(kind, "link", "missing linked fixture effect");
        assert.equal(linkTarget(target, p), index === 11 ? mediaTarget : outside, "linked fixture target");
        assert.deepEqual(before.get(p.join("outside", "frames")), ["file", Buffer.from("synthetic frames").toString("base64")],
          "outside media bytes");
        assert.equal(answer.error, p.join(fixture.root, linked) + ": links are not allowed", "linked path refusal");
        body.error = "<fixture>/" + linked + ": links are not allowed";
      }
      if (code === 0) body.lineSha256 = sha(compact(body));
      return { command: expected.name, argument, code, env, stdout: compact(body) + newline, stderr,
        before: normalizeTree(before, file, previousBytes, targets, p),
        after: normalizeTree(after, file, nextBytes, targets, p) };
    } catch (error) {
      throw new Error(`${side} ${scenario} command ${index + 1}: ${error.message}`, { cause: error });
    }
  });
}

// The central pair runner passes the product executable paths. These scenarios
// invoke the standalone video helper under Node in both lanes.
export function compare(left, right, _nodeExe, _rustExe) {
  assert.equal(left.scenario, right.scenario, "video scenario identity");
  const actual = lane(left, "node");
  const expected = lane(right, "rust");
  for (const [i, step] of actual.entries()) {
    for (const field of Object.keys(step)) {
      assert.deepEqual(step[field], expected[i][field], `${left.scenario} command ${i + 1} ${field} differs`);
    }
  }
}
