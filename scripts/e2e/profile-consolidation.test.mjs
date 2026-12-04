import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const binaries = [
  "zodchi", "zodchi-server", "zodchi-e2e", "zodchi-e2e-fake-codex", "zodchi-e2e-fake-codex-flow",
];
const exe = name => name + (process.platform === "win32" ? ".exe" : "");

function fixture(t) {
  const work = fs.mkdtempSync(path.join(fs.realpathSync.native(os.tmpdir()), "zodchi-profile-"));
  t.after(() => fs.rmSync(work, { recursive: true, force: true, maxRetries: 5 }));
  const dir = path.join(work, "scripts");
  fs.mkdirSync(dir);
  const launcher = path.join(dir, "e2e.mjs");
  const source = path.join(path.dirname(fileURLToPath(import.meta.url)), "..", "e2e.mjs");
  fs.copyFileSync(source, launcher);
  fs.writeFileSync(path.join(dir, "ci-select.mjs"), `
    export function parseJobs() { return 1; }
    export function runE2e(plan, out, { binDir }) {
      console.log("dispatch " + JSON.stringify({ plan, binDir }));
      return 0;
    }
  `);
  const preload = path.join(work, "cargo.cjs");
  fs.writeFileSync(preload, `
    const fs = require("node:fs");
    const path = require("node:path");
    const cp = require("node:child_process");
    const real = cp.spawnSync;
    cp.spawnSync = (program, args, options) => {
      if (program !== "cargo") return real(program, args, options);
      fs.appendFileSync(path.join(process.cwd(), "calls.jsonl"), JSON.stringify(args) + "\\n");
      const dir = path.join(process.cwd(), "configured target", args[2]);
      fs.mkdirSync(dir, { recursive: true });
      const stdout = ${JSON.stringify(binaries)}.map(name => {
        const executable = path.join(dir, name + (process.platform === "win32" ? ".exe" : ""));
        fs.writeFileSync(executable, "");
        return JSON.stringify({ reason: "compiler-artifact", executable, target: { name, kind: ["bin"] } });
      }).join("\\n");
      return { status: 0, stdout, stderr: "" };
    };
    require("node:module").syncBuiltinESMExports();
  `);
  const calls = path.join(work, "calls.jsonl");
  const launch = flags => {
    const result = spawnSync(process.execPath, ["--require", preload, launcher, ...flags], {
      cwd: work,
      env: Object.fromEntries(Object.entries(process.env)
        .filter(([key]) => key.toUpperCase() !== "CARGO_TARGET_DIR")),
      encoding: "utf8",
      timeout: 10_000,
    });
    assert.ifError(result.error);
    assert.equal(result.status, 0, result.stderr);
    const dispatch = /^dispatch (.+)$/m.exec(result.stdout);
    assert.ok(dispatch, result.stdout);
    return JSON.parse(dispatch[1]);
  };
  return { work, calls, launch };
}

test("check and debug use their respective profiles and release remains a true release build", t => {
  const { work, calls, launch } = fixture(t);
  const cases = [
    [[], "e2e-check"],
    [["--cargo-profile", "check"], "e2e-check"],
    [["--cargo-profile", "debug"], "dev"],
    [["--cargo-profile", "release"], "release"],
    [["--cargo-profile", "flow-check"], "flow-check"],
  ];
  for (const [flags, profile] of cases) {
    assert.deepEqual(launch([...flags, "cli-status"]), {
      plan: { mode: "selected", scenarios: ["cli-status"] },
      binDir: path.join(work, "configured target", profile),
    });
  }
  assert.deepEqual(
    fs.readFileSync(calls, "utf8").trimEnd().split("\n").map(line => JSON.parse(line)),
    cases.map(([, profile]) => [
      "build", "--profile", profile, "--locked", "--manifest-path",
      path.join(work, "rust", "Cargo.toml"), "-p", "zodchi-cli", "-p", "zodchi-server", "-p", "zodchi-e2e",
      "--bins", "--message-format=json-render-diagnostics",
    ]),
  );
});

test("no-build follows the same alias and does not spawn Cargo", t => {
  const { work, calls, launch } = fixture(t);
  for (const directory of ["e2e-check", "debug", "release", "flow-check"]) {
    const dir = path.join(work, "rust", "target", directory);
    fs.mkdirSync(dir, { recursive: true });
    for (const name of binaries) fs.writeFileSync(path.join(dir, exe(name)), "");
  }
  for (const [flags, directory] of [
    [[], "e2e-check"],
    [["--cargo-profile", "check"], "e2e-check"],
    [["--cargo-profile", "debug"], "debug"],
    [["--cargo-profile", "dev"], "debug"],
    [["--cargo-profile", "release"], "release"],
    [["--cargo-profile", "flow-check"], "flow-check"],
  ]) {
    assert.equal(
      launch(["--no-build", ...flags, "cli-status"]).binDir,
      path.join(work, "rust", "target", directory),
    );
  }
  assert.equal(fs.existsSync(calls), false);
});
