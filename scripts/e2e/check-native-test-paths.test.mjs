import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";

const baseline = ["scripts", "native-test-path-ceilings.json"];
const integration = ["rust", "crates", "fixture", "tests", "lanes.rs"];
const unit = ["rust", "crates", "fixture", "src", "lane_tests.rs"];
const e2e = ["rust", "crates", "zodchi-e2e", "src", "scenarios", "lanes.rs"];
const refresh = "--refresh-native-test-paths";

const id = (parts) => parts.join("/");
const json = (value) => JSON.stringify(value, null, 2) + "\n";
const ceilings = (files = {}) => json({ version: 1, files });
const workspace = 'let workspace = f.home.join("flow-checks-slots/2").join(slug).join("workspace");';
const cache = 'let cache = f.home.join("flow-cache-slots/2").join(slug);';
const log = 'let log = journal.file(&format!("logs/{STEP}/checks-1.log"));';
const directLog = 'let log = journal.file("logs/step/checks-2.log");';
const gitPath = 'let git_path = root.join("src/lib.rs");';

function write(root, parts, text) {
  const file = path.join(root, ...parts);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, text, "utf8");
}

for (const [label, workflow, excluded, expected] of [
  ["standalone command in a run block", '      - run: >-\n          cargo test --workspace --manifest-path rust/Cargo.toml\n\n          echo done\n', false, 0],
  ["aligned sequence", '    - run: cargo test --workspace --manifest-path rust/Cargo.toml\n', false, 0],
  ["excluded crate", '      - run: cargo test --workspace --locked --manifest-path rust/Cargo.toml\n', true, 1],
]) {
  test(`release coverage respects ${label}`, (t) => {
    const root = fixture(t);
    write(root, ["rust", "Cargo.toml"], excluded
      ? '[workspace]\nmembers = []\nexclude = ["crates/fixture"]\n'
      : '[workspace]\nmembers = ["crates/fixture"]\n');
    write(root, ["rust", "crates", "fixture", "Cargo.toml"], '[package]\nname = "fixture"\nversion = "0.0.0"\n');
    write(root, integration, "#[test]\nfn example() {}\n");
    write(root, [".zodchi", "verify.json"], json({ levels: { release: { run: "ci" } } }));
    write(root, [".github", "workflows", "ci.yml"], `jobs:\n  test:\n    steps:\n${workflow}`);
    const result = check(root);
    assert.equal(result.status, expected, result.stdout + result.stderr);
    if (expected) assert.match(result.stderr, /Cargo integration target has no verification command that runs it/);
  });
}

function invoke(root, program, args) {
  const result = spawnSync(program, args, {
    cwd: root, encoding: "utf8", timeout: 5000, windowsHide: true,
  });
  assert.ifError(result.error);
  assert.equal(result.signal, null);
  return result;
}

function git(root, ...args) {
  const result = invoke(root, "git", args);
  assert.equal(result.status, 0, result.stdout + result.stderr);
}

function fixture(t, files = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "zodchi-native-test-paths-"));
  t.after(() => fs.rmSync(root, { recursive: true, force: true, maxRetries: 5 }));
  git(root, "init", "--quiet", "--template=");

  write(root, baseline, ceilings(files));
  write(root, ["scripts", "file-size-ceilings.json"], json({
    limit: 61440, slack: 2048, ceilings: {},
  }));
  fs.copyFileSync(new URL("../check.mjs", import.meta.url), path.join(root, "scripts", "check.mjs"));
  fs.mkdirSync(path.join(root, "roles"));
  write(root, ["models.json"], "{}\n");
  write(root, [".claude-plugin", "marketplace.json"], '{"plugins":[]}\n');

  const skill = "---\nname: zodchi-flow\ndescription: Fixture skill\n---\n";
  for (const parts of [
    [],
    ["plugins", "codex"],
    ["plugins", "claude-code", "core"],
  ]) {
    write(root, [...parts, "skills", "zodchi-flow", "SKILL.md"], skill);
  }
  return root;
}

function check(root, ...args) {
  git(root, "-c", "core.autocrlf=false", "add", "--all", "--force", "--", ".");
  return invoke(root, process.execPath, [path.join(root, "scripts", "check.mjs"), ...args]);
}

function diagnostic(parts, line, family) {
  return `${id(parts)}:${line}: native test path (${family}): join per component`;
}

function expectHits(result, expected) {
  assert.equal(result.status, 1, result.stdout + result.stderr);
  const hits = result.stderr.split(/\r?\n/).filter((line) => line.includes(": native test path ("));
  assert.deepEqual(hits.sort(), expected.sort(), result.stderr);
}

test("reports both lane paths, the recorded log, and both journal literal forms", (t) => {
  const root = fixture(t);
  write(root, integration, [
    workspace,
    cache,
    '"log": self.root.join("logs/checks-1.log").display().to_string(),',
    "",
  ].join("\r\n"));
  write(root, unit, [
    "let log = journal.file(",
    '  &format!("logs/{STEP}/checks-1.log",),',
    ");",
    directLog,
    workspace,
    cache,
    "",
  ].join("\n"));
  write(root, e2e, [
    "let cache = f.home",
    '  .join(/* fixture lane */ "flow-cache-slots/23",);',
    "",
  ].join("\n"));

  expectHits(check(root), [
    diagnostic(integration, 1, "join"),
    diagnostic(integration, 2, "join"),
    diagnostic(integration, 3, "join"),
    diagnostic(unit, 1, "journal.file"),
    diagnostic(unit, 4, "journal.file"),
    diagnostic(unit, 5, "join"),
    diagnostic(unit, 6, "join"),
    diagnostic(e2e, 2, "join"),
  ]);
  assert.equal(fs.readFileSync(path.join(root, ...baseline), "utf8"), ceilings());
});

test("counts any ordinary slash literal passed to join, including a Git path in a new file", (t) => {
  const root = fixture(t);
  write(root, integration, `${gitPath}\n`);
  write(root, unit, [
    'let usage = root.join("flow-checks-usage/2");',
    'let review = root.join("reviews/round-1.json");',
    'let remote = root.join("https://example.invalid/logs/checks-1.log");',
    "",
  ].join("\n"));

  expectHits(check(root), [
    diagnostic(integration, 1, "join"),
    diagnostic(unit, 1, "join"),
    diagnostic(unit, 2, "join"),
    diagnostic(unit, 3, "join"),
  ]);
});

test("leaves component joins, standalone strings, excluded arguments, and production files alone", (t) => {
  const root = fixture(t);
  write(root, integration, [
    'let lane = f.home.join("flow-checks-slots").join("2").join(slug);',
    'let log = f.home.join("logs").join("checks-1.log");',
    'let remote = "https://example.invalid/logs/checks-1.log";',
    'let wire_value = "logs/checks-1.log";',
    'let git_value = "src/lib.rs";',
    'let spelled = root.join(Path::new("fixtures//input.json"));',
    'let raw_arg = root.join(r#"fixtures/input.json"#);',
    'let escaped_arg = root.join("fixtures/\\x69nput.json");',
    'let raw = r#"root.join("logs/checks-1.log")"#;',
    'let cooked = "root.join(\\"logs/checks-1.log\\")";',
    '// root.join("flow-cache-slots/2");',
    '/* outer /* nested */ journal.file("logs/checks-1.log"); */',
    'let data = journal.file("logs/step/report.json");',
    "",
  ].join("\n"));
  write(root, ["rust", "crates", "fixture", "src", "lib.rs"], `${workspace}\n${log}\n`);

  const result = check(root);
  assert.equal(result.status, 0, result.stdout + result.stderr);
  assert.match(result.stdout, /^ok: \d+ files checked$/m);
});

test("a file at its ceiling passes, but allowances cannot be borrowed", (t) => {
  const initial = { [id(integration)]: [2, 1] };
  const root = fixture(t, initial);
  write(root, integration, `${workspace}\n${gitPath}\n${directLog}\n`);
  const green = check(root);
  assert.equal(green.status, 0, green.stdout + green.stderr);

  write(root, integration, `${workspace}\n${directLog}\n${log}\n`);
  write(root, unit, `${cache}\n`);
  expectHits(check(root), [
    diagnostic(integration, 3, "journal.file"),
    diagnostic(unit, 1, "join"),
  ]);
  assert.equal(fs.readFileSync(path.join(root, ...baseline), "utf8"), ceilings(initial));
});

test("refresh lowers ceilings, removes unused entries, and refuses to bless growth", (t) => {
  const gone = ["rust", "crates", "fixture", "tests", "gone.rs"];
  const root = fixture(t, {
    [id(integration)]: [3, 1],
    [id(unit)]: [1, 1],
    [id(gone)]: [1, 0],
    [id(e2e)]: [2, 0],
  });
  write(root, integration, `${workspace}\n`);
  write(root, unit, 'let cache = f.home.join("flow-cache-slots").join("2");\n');
  write(root, e2e, `${cache}\n`);

  const green = check(root, refresh);
  assert.equal(green.status, 0, green.stdout + green.stderr);
  assert.match(green.stdout, /^refreshed native test path baseline$/m);
  const reduced = ceilings({ [id(integration)]: [1, 0], [id(e2e)]: [1, 0] });
  assert.equal(fs.readFileSync(path.join(root, ...baseline), "utf8"), reduced);
  const ordinary = check(root);
  assert.equal(ordinary.status, 0, ordinary.stdout + ordinary.stderr);

  write(root, integration, `${workspace}\n${cache}\n`);
  write(root, e2e, "// The previous hit is gone.\n");
  expectHits(check(root, refresh), [diagnostic(integration, 2, "join")]);
  assert.equal(fs.readFileSync(path.join(root, ...baseline), "utf8"), reduced);
});

test("missing or invalid baseline fails closed and refresh cannot seed it", (t) => {
  const root = fixture(t);
  const file = path.join(root, ...baseline);
  const error = `${id(baseline)}: native test path baseline is missing or invalid`;
  write(root, baseline, ceilings({ [id(integration)]: [-1, 0] }));
  const invalid = check(root);
  assert.equal(invalid.status, 1, invalid.stdout + invalid.stderr);
  assert.ok(invalid.stderr.split(/\r?\n/).includes(error), invalid.stderr);

  fs.rmSync(file);
  const missing = check(root, refresh);
  assert.equal(missing.status, 1, missing.stdout + missing.stderr);
  assert.ok(missing.stderr.split(/\r?\n/).includes(error), missing.stderr);
  assert.equal(fs.existsSync(file), false);
});

test("the static check requires a policy command that runs each Cargo integration target", (t) => {
  const root = fixture(t);
  write(root, ["rust", "Cargo.toml"], '[workspace]\nmembers = ["crates/fixture"]\n');
  write(root, ["rust", "crates", "fixture", "Cargo.toml"], '[package]\nname = "fixture"\nversion = "0.0.0"\nedition = "2021"\n');
  write(root, integration, "#[test]\nfn example() {}\n");
  write(root, ["rust", "crates", "fixture", "tests", "support", "helpers.rs"], "// shared module\n");
  const policy = (command) => write(root, [".zodchi", "verify.json"], json({
    levels: {
      version: 1,
      integration: { areas: [{ paths: ["rust/crates/fixture/"], cargo: ["fixture"], e2e: [], commands: [command] }] },
    },
  }));
  for (const cmd of ["cargo test -p fixture --lib", "cargo test -p another --test lanes", "cargo clippy -p fixture --all-targets", "cargo test -p fixture --test lanes --no-run"]) {
    policy(cmd);
    const result = check(root);
    assert.equal(result.status, 1, cmd + "\n" + result.stdout + result.stderr);
    assert.ok(result.stderr.includes(id(integration)), result.stderr);
  }
  for (const cmd of [
    "cargo test -p fixture --test lanes",
    "cargo test -p fixture --all-targets",
    "cargo test --manifest-path rust/Cargo.toml -p fixture --test lanes",
  ]) {
    policy(cmd);
    const result = check(root);
    assert.equal(result.status, 0, cmd + "\n" + result.stdout + result.stderr);
  }
});

for (const [name, command, expected] of [
  ["coverage accepts a harmless libtest display option", "cargo test -p fixture --test lanes -- --color never", 0],
  ["coverage rejects an explicit manifest that does not exist", "cargo test --manifest-path rust/crates/missing/Cargo.toml -p fixture --test lanes", 1],
]) {
  test(name, (t) => {
    const root = fixture(t);
    write(root, ["rust", "crates", "fixture", "Cargo.toml"], '[package]\nname = "fixture"\nversion = "0.0.0"\nedition = "2021"\n');
    write(root, integration, "#[test]\nfn example() {}\n");
    write(root, ["rust", "crates", "fixture", "tests", "support", "helpers.rs"], "// shared module\n");
    const policy = (command) => write(root, [".zodchi", "verify.json"], json({
      levels: {
        version: 1,
        integration: { areas: [{ paths: ["rust/crates/fixture/"], cargo: ["fixture"], e2e: [], commands: [command] }] },
      },
    }));
    policy(command);
    const result = check(root);
    assert.equal(result.status, expected, command + "\n" + result.stdout + result.stderr);
    if (expected === 1) assert.ok(result.stderr.includes(id(integration)), result.stderr);
  });
}


for (const indent of ["", "  ", "\t"]) test(`explicit aggregate targets replace automatic integration targets (key indent ${JSON.stringify(indent)})`, (t) => {
  const root = fixture(t);
  const manifest = ["rust", "crates", "fixture", "Cargo.toml"];
  const aggregate = ["rust", "crates", "fixture", "tests", "engine", "main.rs"];
  write(root, manifest, `[package]\n${indent}name = "fixture"\n${indent}version = "0.0.0"\n${indent}autotests = false\n[[test]]\n${indent}name = "engine"\n${indent}path = "tests/engine/main.rs"\n`);
  write(root, integration, "#[test]\nfn example() {}\n");
  write(root, aggregate, "// aggregate without modules\n");
  const policy = (command) => write(root, [".zodchi", "verify.json"], json({ levels: { package: [command] } }));
  policy("cargo test -p fixture --test engine");
  let result = check(root);
  assert.equal(result.status, 1, "a test file no target includes is reported\n" + result.stdout + result.stderr);
  assert.ok(result.stderr.includes(id(integration)), result.stderr);
  for (const disabled of [
    '// #[path = "../lanes.rs"]\n// mod lanes;\n',
    '/* #[path = "../lanes.rs"] mod lanes; */\n',
    '/* outer /* inner */ #[path = "../lanes.rs"] mod lanes; */\n',
    'const TEXT: &str = "#[path = \\"../lanes.rs\\"] mod lanes;";\n',
    '#[path = "../lanes.rs"]\n',
  ]) {
    write(root, aggregate, disabled);
    result = check(root);
    assert.equal(result.status, 1, "an include that is not a module declaration does not count\n" + disabled);
  }
  for (const included of [
    '#[path = "../lanes.rs"]\nmod lanes;\n',
    '#[ path = "../lanes.rs" ]\npub(crate) mod lanes ;\n',
    '#[path = "../lanes.rs"]\n#[doc = "See [lanes]."]\nmod lanes;\n',
    '#[path = "../lanes.rs"]\nmod r#type;\n',
  ]) {
    write(root, aggregate, included);
    result = check(root);
    assert.equal(result.status, 0, included + result.stdout + result.stderr);
  }
  policy("cargo test -p fixture --lib");
  result = check(root);
  assert.equal(result.status, 1, result.stdout + result.stderr);
  assert.ok(result.stderr.includes(id(aggregate)), result.stderr);
  assert.ok(!result.stderr.includes(id(integration)), result.stderr);
});

for (const [packageHeader, testHeader] of [
  ["[package]", "[[test]]"],
  ["[package] # crate settings", "[[test]]"],
  ["[package]", "[[test]] # custom target"],
  ["  [package]", "[[test]]"],
  ["[package]", "\t[[test]]"],
]) {
  test(`custom integration target is required with ${packageHeader} and ${testHeader}`, (t) => {
    const root = fixture(t);
    const custom = ["rust", "crates", "fixture", "tests", "custom", "case.rs"];
    write(root, ["rust", "crates", "fixture", "Cargo.toml"],
      `${packageHeader}\nname = "fixture"\nversion = "0.0.0"\nautotests = false\n${testHeader}\nname = "custom"\npath = "tests/custom/case.rs"\n`);
    write(root, custom, "#[test]\nfn example() {}\n");
    write(root, [".zodchi", "verify.json"], json({ levels: { package: ["cargo test -p fixture --lib"] } }));
    const result = check(root);
    assert.equal(result.status, 1, result.stdout + result.stderr);
    assert.ok(result.stderr.includes(id(custom)), result.stderr);
  });
}

for (const [run, workflow, expected] of [
  ["ci", "cargo test --workspace --locked --manifest-path rust/Cargo.toml", 0],
  ["ci", "cargo check --workspace --manifest-path rust/Cargo.toml", 1],
  ["ci", "|\n          cargo check", 1],
  ["local", "cargo test --workspace --locked --manifest-path rust/Cargo.toml", 1],
]) {
  test(`release coverage: ${run}, ${workflow}`, (t) => {
    const root = fixture(t);
    write(root, ["rust", "Cargo.toml"], '[workspace]\nmembers = ["crates/fixture"]\n');
    write(root, ["rust", "crates", "fixture", "Cargo.toml"], '[package]\nname = "fixture"\nversion = "0.0.0"\n');
    write(root, integration, "#[test]\nfn example() {}\n");
    write(root, [".zodchi", "verify.json"], json({ levels: { release: { run } } }));
    write(root, [".github", "workflows", "ci.yml"], `jobs:\n  test:\n    steps:\n      - run: ${workflow}\n`);
    const result = check(root);
    assert.equal(result.status, expected, result.stdout + result.stderr);
    if (expected) assert.match(result.stderr, /Cargo integration target has no verification command that runs it/);
  });
}
