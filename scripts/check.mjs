#!/usr/bin/env node
// Repository checks, run before every commit and push: `npm run check`.
//   1. JavaScript is limited to tests and the Playwright browser adapter;
//   2. every agent has frontmatter with name and description, and names are unique per install;
//   3. every JSON file parses, every role's frame and schema exist;
//   4. publish guard: no machine paths, e-mail addresses, keys or tokens, and none of the words in the
//      private deny-list (one per line) at $ZODCHI_DENYLIST or ~/.zodchi/private-words.txt, which never enters the repo.
//      A private fork may list its own words in .zodchi/allowed-words.txt (docs/fork.md); the list counts only in a
//      checkout with a remote named `upstream`, and anywhere else the file itself is a problem.
//   7. source files stay small: a file may not pass the limit of scripts/file-size-ceilings.json, and a file already
//      over it may not grow past its recorded size. `node scripts/check.mjs --refresh-size-ceilings` records the
//      present sizes of the files over the limit; it lowers a recorded size and never raises one.
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const flowSkill = path.join(ROOT, "skills/zodchi-flow/SKILL.md");
const distributedFlowSkills = [
  "plugins/codex/skills/zodchi-flow/SKILL.md",
  "plugins/claude-code/core/skills/zodchi-flow/SKILL.md",
].map(rel => path.join(ROOT, rel));
const refreshFlowSkills = "node scripts/check.mjs --refresh-flow-skills";
if (process.argv.length === 3 && process.argv[2] === "--refresh-flow-skills") {
  for (const file of distributedFlowSkills) fs.copyFileSync(flowSkill, file);
  process.exit(0);
}

const problems = [];
const bad = (file, msg, line) => problems.push(`${path.relative(ROOT, file).replace(/\\/g, "/")}${line === undefined ? "" : `:${line}`}: ${msg}`);
function failIfProblems() {
  if (problems.length) { console.error(problems.join("\n")); console.error(`\n${problems.length} problem(s)`); process.exit(1); }
}

// The `#[path = "..."]` values that sit on real `mod name;` declarations of a Rust source.
// Comments (nested block comments included) are dropped and string/char literals are replaced
// by numbered placeholders before matching, so text inside them cannot look like code.
function rustPathIncludes(source) {
  const strings = [];
  let out = "";
  for (let i = 0; i < source.length;) {
    const rest = source.slice(i);
    if (rest.startsWith("//")) {
      const end = source.indexOf("\n", i);
      i = end < 0 ? source.length : end;
      continue;
    }
    if (rest.startsWith("/*")) {
      let depth = 0;
      while (i < source.length) {
        if (source.startsWith("/*", i)) { depth++; i += 2; }
        else if (source.startsWith("*/", i)) { depth--; i += 2; if (depth === 0) break; }
        else i++;
      }
      out += " ";
      continue;
    }
    const raw = /^b?r(#*)"/.exec(rest);
    if (raw && !/[A-Za-z0-9_]/.test(source[i - 1] || "")) {
      const close = '"' + raw[1];
      const end = source.indexOf(close, i + raw[0].length);
      const stop = end < 0 ? source.length : end;
      strings.push(source.slice(i + raw[0].length, stop));
      out += `"\u0000${strings.length - 1}"`;
      i = stop + close.length;
      continue;
    }
    if (source[i] === '"' || (source[i] === "b" && source[i + 1] === '"' && !/[A-Za-z0-9_]/.test(source[i - 1] || ""))) {
      let j = source[i] === "b" ? i + 2 : i + 1;
      let value = "";
      while (j < source.length && source[j] !== '"') {
        if (source[j] === "\\") { value += source[j + 1] ?? ""; j += 2; } else value += source[j++];
      }
      strings.push(value);
      out += `"\u0000${strings.length - 1}"`;
      i = j + 1;
      continue;
    }
    const char = /^'(?:\\(?:x[0-9A-Fa-f]{2}|u\{[0-9A-Fa-f]+\}|.)|[^\\'\n])'/.exec(rest);
    if (char) { out += "' '"; i += char[0].length; continue; }
    out += source[i++];
  }
  const attr = String.raw`#\s*\[[^\]]*\]\s*`;
  const include = new RegExp(String.raw`#\s*\[\s*path\s*=\s*"\u0000(\d+)"\s*\]\s*(?:${attr})*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+(?:r#)?[A-Za-z_][A-Za-z0-9_]*\s*;`, "g");
  return [...out.matchAll(include)].map(m => strings[Number(m[1])]);
}

// 8. Ratchet slash-joined native test paths without admitting new occurrences.
function isNativeTestSource(rel) {
  const parts = rel.split("/");
  return parts.length >= 4 && parts[0] === "rust" && parts[1] === "crates" &&
    !rel.includes("\\") && parts.every(part => part && part !== "." && part !== "..") &&
    rel.endsWith(".rs") &&
    (parts[2] === "zodchi-e2e" || parts.slice(3, -1).includes("tests") || rel.endsWith("_tests.rs"));
}
function scanNativeTestPaths(text) {
  if (!text.includes("/") || (!text.includes("join") && !text.includes("journal"))) return [];
  const lex = /\s+|\/\/[^\n]*|\/\*|(?:br|cr|r)(#*)"|(?:b|c)?"(?:[^"\\]|\\[\s\S])*"|b?'(?:[^'\\\r\n]|\\(?:u\{[\da-fA-F_]+\}|x[\da-fA-F]{2}|[^\r\n]))'|(?:r#)?(?:\p{XID_Start}|_)\p{XID_Continue}*|[\s\S]/uy;
  const edges = /\/\*|\*\//g;
  const tokens = [];
  let line = 1;
  while (lex.lastIndex < text.length) {
    const start = lex.lastIndex;
    const match = lex.exec(text);
    let value = match[0];
    let skip = /^\s/.test(value) || value.startsWith("//");
    if (value === "/*") {
      let depth = 1;
      edges.lastIndex = lex.lastIndex;
      while (depth) {
        const edge = edges.exec(text);
        if (!edge) break;
        depth += edge[0] === "/*" ? 1 : -1;
      }
      lex.lastIndex = depth ? text.length : edges.lastIndex;
      value = text.slice(start, lex.lastIndex);
      skip = true;
    } else if (match[1] !== undefined) {
      const close = '"' + match[1];
      const end = text.indexOf(close, lex.lastIndex);
      lex.lastIndex = end === -1 ? text.length : end + close.length;
      value = text.slice(start, lex.lastIndex);
    }
    if (!skip) tokens.push({ value, line });
    for (let at = value.indexOf("\n"); at !== -1; at = value.indexOf("\n", at + 1)) line++;
  }
  const directory = "[A-Za-z0-9_-][A-Za-z0-9_.-]*";
  const plainLog = `logs/(?:${directory}/)*checks-[0-9]+\\.log`;
  const formattedLog = `logs/(?:(?:${directory}|\\{[A-Za-z_][A-Za-z0-9_]*\\})/)*checks-[0-9]+\\.log`;
  const joinLiteral = /^"[^"\\]*\/[^"\\]*"$/;
  const journalLiteral = new RegExp(`^"${plainLog}"$`);
  const formatLiteral = new RegExp(`^"${formattedLog}"$`);
  const token = i => tokens[i]?.value ?? "";
  const afterComma = i => token(i) === "," ? i + 1 : i;
  const hits = [];
  for (let i = 0; i < tokens.length; i++) {
    if (token(i) === "join" && token(i - 1) === "." && token(i + 1) === "(" &&
        joinLiteral.test(token(i + 2)) && token(afterComma(i + 3)) === ")") hits.push({ kind: 0, line: tokens[i].line });
    if (token(i) !== "journal" || token(i + 1) !== "." || token(i + 2) !== "file" || token(i + 3) !== "(") continue;
    const direct = journalLiteral.test(token(i + 4)) && token(afterComma(i + 5)) === ")";
    const macroClose = afterComma(i + 9);
    const formatted = token(i + 4) === "&" && token(i + 5) === "format" && token(i + 6) === "!" &&
      token(i + 7) === "(" && formatLiteral.test(token(i + 8)) && token(macroClose) === ")" &&
      token(afterComma(macroClose + 1)) === ")";
    if (direct || formatted) hits.push({ kind: 1, line: tokens[i].line });
  }
  return hits;
}
const nativePathFile = path.join(ROOT, "scripts", "native-test-path-ceilings.json");
function loadNativePathBaseline(file) {
  try {
    if (!fs.lstatSync(file).isFile()) throw new Error();
    const baseline = JSON.parse(fs.readFileSync(file, "utf8"));
    if (!baseline || Array.isArray(baseline) || typeof baseline !== "object" ||
        Object.keys(baseline).sort().join(",") !== "files,version" || baseline.version !== 1 ||
        !baseline.files || Array.isArray(baseline.files) || typeof baseline.files !== "object") throw new Error();
    for (const [rel, counts] of Object.entries(baseline.files)) {
      if (!isNativeTestSource(rel) || !Array.isArray(counts) || counts.length !== 2 ||
          !counts.every(n => Number.isSafeInteger(n) && n >= 0) || !counts.some(n => n > 0)) throw new Error();
    }
    return baseline;
  } catch {
    bad(file, "native test path baseline is missing or invalid");
    return null;
  }
}
function checkNativePathHits(file, rel, text, baseline) {
  const counts = [0, 0];
  const ceiling = Object.hasOwn(baseline.files, rel) ? baseline.files[rel] : [0, 0];
  for (const hit of scanNativeTestPaths(text)) {
    counts[hit.kind]++;
    if (counts[hit.kind] > ceiling[hit.kind]) bad(file, `native test path (${hit.kind === 0 ? "join" : "journal.file"}): join per component`, hit.line);
  }
  return counts;
}
function writeNativePathBaseline(file, baseline) {
  let dir;
  try {
    dir = fs.mkdtempSync(path.join(path.dirname(file), ".native-path-refresh-"));
    const tempFile = path.join(dir, "baseline.json");
    fs.writeFileSync(tempFile, JSON.stringify(baseline, null, 2) + "\n", { encoding: "utf8", flag: "wx" });
    fs.renameSync(tempFile, file);
  } catch { bad(file, "could not replace native test path baseline"); }
  finally {
    if (dir) {
      try { fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 }); }
      catch { bad(file, "could not clean up native test path refresh"); }
    }
  }
}
function refreshNativeTestPaths(file) {
  failIfProblems();
  const baseline = loadNativePathBaseline(file);
  failIfProblems();
  const files = {};
  const seen = new Set();
  for (const source of tracked) {
    const rel = path.relative(ROOT, source).replace(/\\/g, "/");
    if (!isNativeTestSource(rel) || seen.has(rel)) continue;
    seen.add(rel);
    try {
      const buf = fs.readFileSync(source);
      if (buf.includes(0)) continue;
      const counts = checkNativePathHits(source, rel, buf.toString("utf8"), baseline);
      if (counts.some(n => n > 0)) files[rel] = counts;
    } catch { bad(source, "could not read Rust test source for native test path refresh"); }
  }
  failIfProblems();
  writeNativePathBaseline(file, { version: 1, files: Object.fromEntries(Object.entries(files).sort(([a], [b]) => a < b ? -1 : a > b ? 1 : 0)) });
  failIfProblems();
  console.log("refreshed native test path baseline");
  process.exit(0);
}
// -z: NUL-separated and unquoted, so names with spaces or non-ASCII letters come through as they are.
const tracked = execFileSync("git", ["ls-files", "-z", "--cached", "--others", "--exclude-standard"], { cwd: ROOT, encoding: "utf8", windowsHide: true })
  .split("\0").filter(Boolean).map(f => path.join(ROOT, f));
for (const f of tracked.filter(f => !fs.existsSync(f))) problems.push(`${path.relative(ROOT, f)}: listed by git but not on disk (commit or restore the deletion)`);
tracked.splice(0, tracked.length, ...tracked.filter(f => fs.existsSync(f)));
if (process.argv.length === 3 && process.argv[2] === "--refresh-native-test-paths") refreshNativeTestPaths(nativePathFile);

// Integration targets must be selected by a verification command that runs them.
function cargoCommandArgs(command) {
  // Join adjacent literal segments of a shell word. Stop at unsupported shell syntax.
  const parts = /[ \t]+|"([^"\r\n$`]*?)"|'([^'\r\n]*)'|([^\s"';&|<>()$`#]+)/y;
  const args = [];
  let word = null;
  while (parts.lastIndex < command.length) {
    const part = parts.exec(command);
    if (!part) return null;
    const literal = part[1] ?? part[2] ?? part[3];
    if (literal !== undefined) word = (word ?? "") + literal;
    else if (word !== null) {
      args.push(word);
      word = null;
    }
  }
  if (word !== null) args.push(word);
  return args;
}

function cargoGlob(pattern) {
  let regex = "^";
  for (let i = 0; i < pattern.length; i++) {
    const ch = pattern[i];
    if (ch === "*") regex += ".*";
    else if (ch === "?") regex += ".";
    else if (ch === "[") {
      const negated = pattern[i + 1] === "!";
      const start = i + (negated ? 2 : 1);
      const end = pattern.indexOf("]", start + 1);
      if (end === -1) return null;
      const group = pattern.slice(start, end).replace(/[\\\]^]/g, "\\$&");
      regex += "[" + (negated ? "^" : "") + group + "]";
      i = end;
    } else regex += ch.replace(/[\\^$.*+?()[\]{}|]/g, "\\$&");
  }
  try { return new RegExp(regex + "$"); } catch { return null; }
}

function parseCargoTest(command) {
  const args = cargoCommandArgs(command);
  if (args?.[0] !== "cargo" || args[1] !== "test") return null;
  const selection = { packages: [], excluded: [], tests: [], manifest: null, workspace: false, broad: false, targeted: false };
  const patterns = new Map([["--package", selection.packages], ["--exclude", selection.excluded], ["--test", selection.tests]]);
  for (let i = 2; i < args.length; i++) {
    const arg = args[i];
    if (arg === "--") {
      // Only credit harness options known to leave the set of runnable tests intact.
      let colorSeen = false;
      for (let j = i + 1; j < args.length; j++) {
        if (["--nocapture", "--no-capture", "--show-output", "--include-ignored", "--quiet", "-q"].includes(args[j])) continue;
        if (args[j] === "--test-threads") {
          if (!/^[1-9]\d*$/.test(args[j + 1] || "")) return null;
          j++;
          continue;
        }
        if (/^--test-threads=[1-9]\d*$/.test(args[j])) continue;
        if (args[j] === "--color") {
          if (colorSeen || !/^(auto|always|never)$/.test(args[j + 1] || "")) return null;
          colorSeen = true;
          j++;
          continue;
        }
        if (/^--color=(auto|always|never)$/.test(args[j])) {
          if (colorSeen) return null;
          colorSeen = true;
          continue;
        }
        return null;
      }
      break;
    }
    if (["--workspace", "--all"].includes(arg)) selection.workspace = true;
    else if (["--tests", "--all-targets"].includes(arg)) selection.broad = true;
    else if (["--lib", "--bins", "--examples", "--benches"].includes(arg)) selection.targeted = true;
    else if (["--locked", "--offline", "--frozen", "--release", "-r", "--all-features", "--no-default-features",
      "--no-fail-fast", "--quiet", "-q", "--verbose", "-v", "-vv"].includes(arg)) continue;
    else {
      const equals = arg.indexOf("=");
      let flag = equals < 0 ? arg : arg.slice(0, equals);
      let value = equals < 0 ? undefined : arg.slice(equals + 1);
      const short = arg.match(/^-(p|F|j)(?:=)?(.*)$/);
      if (short) {
        flag = { p: "--package", F: "--features", j: "--jobs" }[short[1]];
        value = arg.length === 2 ? undefined : short[2];
      }
      const otherTarget = ["--bin", "--example", "--bench"].includes(flag);
      if (!patterns.has(flag) && !otherTarget && !["--manifest-path", "--profile", "--features", "--jobs",
        "--target", "--target-dir", "--color", "--message-format"].includes(flag)) return null;
      value ??= args[++i];
      if (!value || value.startsWith("-")) return null;
      if (patterns.has(flag)) {
        const pattern = cargoGlob(value);
        if (!pattern) return null;
        patterns.get(flag).push(pattern);
        if (flag === "--test") selection.targeted = true;
      } else if (flag === "--manifest-path") {
        if (selection.manifest) return null;
        try { selection.manifest = fs.realpathSync.native(path.resolve(ROOT, value)); }
        catch { return null; }
      } else if (otherTarget) selection.targeted = true;
    }
  }
  if (selection.excluded.length && !selection.workspace) return null;
  return selection;
}

function readCargoWorkspace(manifest) {
  try {
    const root = fs.realpathSync.native(manifest);
    const metadata = JSON.parse(execFileSync("cargo", [
      "metadata", "--format-version", "1", "--no-deps", "--offline", "--locked", "--manifest-path", manifest,
    ], { cwd: ROOT, encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], windowsHide: true, maxBuffer: 16 * 1024 * 1024 }));
    if (fs.realpathSync.native(path.join(metadata.workspace_root, "Cargo.toml")) !== root) return null;
    const memberIds = new Set(metadata.workspace_members);
    const defaultIds = new Set(metadata.workspace_default_members);
    const members = new Set();
    const defaultMembers = new Set();
    for (const pkg of metadata.packages) {
      if (!memberIds.has(pkg.id)) continue;
      const file = fs.realpathSync.native(pkg.manifest_path);
      members.add(file);
      if (defaultIds.has(pkg.id)) defaultMembers.add(file);
    }
    return { root, members, defaultMembers };
  } catch {
    // An unresolved workspace cannot establish coverage for an explicit manifest.
    return null;
  }
}

const policyFile = path.join(ROOT, ".zodchi", "verify.json");
if (fs.existsSync(policyFile)) {
  const policy = JSON.parse(fs.readFileSync(policyFile, "utf8"));
  const integration = policy.levels?.integration;
  const commands = [
    ...(integration?.areas || []).flatMap(area => area.commands || []),
    ...(integration?.fallback?.commands || []),
    ...(policy.levels?.preReview?.always || []).map(item => item.cmd),
    ...Object.values(policy.levels?.preReview?.areas || {}).flat().map(item => item.cmd),
    ...(policy.levels?.package || []),
  ].filter(cmd => typeof cmd === "string").map(parseCargoTest).filter(Boolean);
  const workspaceManifest = path.join(ROOT, "rust", "Cargo.toml");
  const release = policy.levels?.release;
  const workflowPath = path.resolve(ROOT, release?.github?.workflowPath || ".github/workflows/ci.yml");
  let ciWorkspaceCoverage = false;
  if (release?.run === "ci" && fs.existsSync(workflowPath)) {
    const workflow = fs.readFileSync(workflowPath, "utf8");
    ciWorkspaceCoverage = workflow.split(/\r?\n/).some(line => {
      const command = line.trim().replace(/^-\s+/, "").replace(/^run:\s*/, "");
      return /^cargo\s+test\s/.test(command) &&
        /\s--workspace(?:\s|$)/.test(command) &&
        /\s--manifest-path\s+rust\/Cargo\.toml(?:\s|$)/.test(command);
    });
  }
  const workspace = ciWorkspaceCoverage || commands.some(cmd => cmd.manifest) ? readCargoWorkspace(workspaceManifest) : null;
  const validCommands = commands.filter(({ manifest }) =>
    !manifest || (workspace && (manifest === workspace.root || workspace.members.has(manifest))));
  const runsTarget = (selection, packageName, target, memberManifest) => {
    if (selection.manifest && !workspace.members.has(memberManifest)) return false;
    if (selection.excluded.some(pattern => pattern.test(packageName))) return false;
    if (selection.packages.length) {
      if (!selection.packages.some(pattern => pattern.test(packageName))) return false;
    } else if (!selection.workspace) {
      const selected = selection.manifest === workspace?.root
        ? workspace.defaultMembers.has(memberManifest) : selection.manifest === memberManifest;
      if (!selected) return false;
    }
    return selection.broad || !selection.targeted || selection.tests.some(pattern => pattern.test(target));
  };
  const crates = new Map();
  for (const file of tracked) {
    const rel = path.relative(ROOT, file).replace(/\\/g, "/");
    const manifestMatch = rel.match(/^(rust\/crates\/[^/]+)\/Cargo\.toml$/);
    if (manifestMatch && !crates.has(manifestMatch[1])) crates.set(manifestMatch[1], []);
    const match = rel.match(/^(rust\/crates\/[^/]+)\/tests\/([^/]+)(?:\.rs|\/main\.rs)$/);
    if (!match) continue;
    if (!crates.has(match[1])) crates.set(match[1], []);
    crates.get(match[1]).push({ file, target: match[2] });
  }
  for (const [crate, discovered] of crates) {
    const manifest = path.join(ROOT, crate, "Cargo.toml");
    if (!fs.existsSync(manifest)) continue;
    const text = fs.readFileSync(manifest, "utf8");
    const packageSection = text.match(/^[ \t]*\[package\][ \t]*(?:#.*)?\r?$([\s\S]*?)(?=^[ \t]*\[|$(?![\s\S]))/m)?.[1] || "";
    const name = packageSection.match(/^[ \t]*name\s*=\s*["']([^"']+)["']/m)?.[1];
    const auto = !/^[ \t]*autotests\s*=\s*false\s*(?:#.*)?$/m.test(packageSection);
    const targets = new Map(auto ? discovered.map(({ file, target }) => [target, file]) : []);
    for (const section of text.split(/^[ \t]*\[\[test\]\][ \t]*(?:#.*)?\r?$/m).slice(1)) {
      const body = section.split(/^[ \t]*\[/m)[0];
      const target = body.match(/^[ \t]*name\s*=\s*["']([^"']+)["']/m)?.[1];
      const targetPath = body.match(/^[ \t]*path\s*=\s*["']([^"']+)["']/m)?.[1];
      if (target) targets.set(target, targetPath ? path.join(ROOT, crate, targetPath) : path.join(ROOT, crate, "tests", `${target}.rs`));
    }
    if (!auto) {
      // Without automatic targets a test file runs only as an explicit target or as a module
      // that an explicit target includes with #[path]; anything else is silently skipped.
      const key = file => path.resolve(file).toLowerCase();
      const covered = new Set([...targets.values()].map(key));
      for (const file of targets.values()) {
        if (!fs.existsSync(file)) continue;
        for (const include of rustPathIncludes(fs.readFileSync(file, "utf8"))) {
          covered.add(key(path.join(path.dirname(file), include)));
        }
      }
      for (const { file } of discovered) {
        if (!covered.has(key(file))) bad(file, "Integration test file is neither a Cargo test target nor included by one");
      }
    }
    const memberManifest = fs.realpathSync.native(manifest);
    for (const [target, file] of targets) {
      if (name && !(ciWorkspaceCoverage && workspace?.members.has(memberManifest)) && !validCommands.some(cmd => runsTarget(cmd, name, target, memberManifest))) bad(file, "Cargo integration target has no verification command that runs it");
    }
  }
}

// 1. Keep the CLI and plugins free of JavaScript outside the Playwright adapter.
const browserDriver = "rust/crates/zodchi-flow-acceptance/src/acceptance/browser_driver.mjs";
for (const file of tracked.filter(file => /\.[cm]?js$/i.test(file))) {
  const relative = path.relative(ROOT, file).replace(/\\/g, "/");
  const test = relative.startsWith("scripts/e2e/") || [
    "scripts/check.mjs", "scripts/e2e.mjs", "scripts/e2e-release.mjs",
    "scripts/e2e-pair.mjs", "scripts/e2e-pair.test.mjs",
    "scripts/ci-select.mjs", "scripts/ci-select.test.mjs", "scripts/split-module.mjs",
  ].includes(relative);
  if (relative !== browserDriver && !test) {
    bad(file, "JavaScript is limited to tests and the Playwright adapter");
  }
}

// 2. agents
const agentNames = new Map();
for (const f of tracked.filter(f => /[\\/]agents[\\/][^\\/]+\.md$/.test(f))) {
  const fm = fs.readFileSync(f, "utf8").match(/^---\r?\n([\s\S]*?)\r?\n---/);
  if (!fm) { bad(f, "no frontmatter"); continue; }
  const name = (fm[1].match(/^name:\s*(.+)$/m) || [])[1]?.trim();
  if (!name || !/^description:\s*\S/m.test(fm[1])) bad(f, "frontmatter needs name and description");
  if (name && name !== path.basename(f, ".md")) bad(f, `name "${name}" differs from the file name`);
  if (agentNames.has(name)) bad(f, `agent name also used by ${path.relative(ROOT, agentNames.get(name))}`);
  agentNames.set(name, f);
}

// 3. JSON and roles
for (const f of tracked.filter(f => f.endsWith(".json"))) {
  try { JSON.parse(fs.readFileSync(f, "utf8")); } catch (e) { bad(f, `JSON: ${e.message}`); }
}
const rolesDir = path.join(ROOT, "roles");
for (const f of fs.readdirSync(rolesDir).filter(n => n.endsWith(".json") && !/\.(schema|questions)\.json$/.test(n))) {
  const role = JSON.parse(fs.readFileSync(path.join(rolesDir, f), "utf8"));
  for (const k of ["frame", "schema", "questions"]) if (role[k] && !fs.existsSync(path.join(rolesDir, role[k]))) bad(path.join(rolesDir, f), `${k} ${role[k]} is missing`);
}
const models = JSON.parse(fs.readFileSync(path.join(ROOT, "models.json"), "utf8"));
for (const [name, r] of Object.entries(models.roles || {})) {
  if (!Array.isArray(r.candidates) || !r.candidates.length) bad(path.join(ROOT, "models.json"), `role ${name} has no candidates`);
  for (const c of r.candidates || []) if (!["claude", "codex"].includes(c.provider) || !c.model) bad(path.join(ROOT, "models.json"), `role ${name}: bad candidate ${JSON.stringify(c)}`);
}

// 5. Every marketplace entry is a plugin folder with a matching manifest.
const market = JSON.parse(fs.readFileSync(path.join(ROOT, ".claude-plugin", "marketplace.json"), "utf8"));
for (const p of market.plugins || []) {
  const dir = path.join(ROOT, p.source);
  const manifestFile = path.join(dir, ".claude-plugin", "plugin.json");
  if (!fs.existsSync(manifestFile)) { bad(path.join(ROOT, ".claude-plugin", "marketplace.json"), `plugin ${p.name}: no ${p.source}/.claude-plugin/plugin.json`); continue; }
  const own = JSON.parse(fs.readFileSync(manifestFile, "utf8"));
  if (own.name !== p.name) bad(manifestFile, `name "${own.name}" differs from the marketplace entry "${p.name}"`);
}

// 6. Skills have matching frontmatter and both Flow distributions ship the canonical file.
for (const f of tracked.filter(f => /[\\/]skills[\\/][^\\/]+[\\/]SKILL\.md$/.test(f))) {
  const m = fs.readFileSync(f, "utf8").match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n([\s\S]*)$/);
  if (!m) { bad(f, "no frontmatter"); continue; }
  const name = (m[1].match(/^name:\s*(.+)$/m) || [])[1]?.trim();
  if (!name || !/^description:\s*\S/m.test(m[1])) bad(f, "frontmatter needs name and description");
  if (name && name !== path.basename(path.dirname(f))) bad(f, `name "${name}" differs from the folder name`);
}
if (!fs.existsSync(flowSkill)) {
  bad(flowSkill, "the canonical zodchi-flow skill is missing");
} else {
  const source = fs.readFileSync(flowSkill);
  for (const file of distributedFlowSkills) {
    if (!fs.existsSync(file) || !fs.readFileSync(file).equals(source)) {
      bad(file, `refresh the distributed zodchi-flow skill with \`${refreshFlowSkills}\``);
    }
  }
}

// 7. Source files stay small. Sizes are counted with LF line ends, so a checkout's line-end setting does not matter.
const sizeFile = path.join(ROOT, "scripts", "file-size-ceilings.json");
const sizes = JSON.parse(fs.readFileSync(sizeFile, "utf8"));
const sourceSize = (f) => Buffer.byteLength(fs.readFileSync(f, "utf8").replace(/\r\n/g, "\n"));
const sources = tracked.filter(f => /\.(rs|[cm]?js|ts|ps1|sh|py)$/i.test(f)).map(f => [path.relative(ROOT, f).replace(/\\/g, "/"), sourceSize(f)]);
const kb = (n) => `${(n / 1024).toFixed(1)} KB`;
if (process.argv.length === 3 && process.argv[2] === "--refresh-size-ceilings") {
  const ceilings = {};
  for (const [rel, size] of sources.sort()) if (size > sizes.limit) ceilings[rel] = Math.min(size, sizes.ceilings[rel] ?? size);
  fs.writeFileSync(sizeFile, JSON.stringify({ ...sizes, ceilings }, null, 2) + "\n");
  console.log(`${Object.keys(ceilings).length} file(s) over ${kb(sizes.limit)} recorded`);
  process.exit(0);
}
const split = "put the new code into a separate module (scripts/split-module.mjs moves existing functions)";
const nativePathBaseline = loadNativePathBaseline(nativePathFile);
const nativePathSeen = new Set();
for (const [rel, size] of sources) {
  const ceiling = sizes.ceilings[rel];
  if (ceiling === undefined && size > sizes.limit) bad(path.join(ROOT, rel), `${kb(size)}: a source file may not pass ${kb(sizes.limit)}; ${split}`);
  if (ceiling !== undefined && size > ceiling + sizes.slack) bad(path.join(ROOT, rel), `${kb(size)}: this file is over the limit and may only shrink (recorded ${kb(ceiling)}); ${split}`);
}

// 4. publish guard
const PATTERNS = [
  [/\b[A-Za-z]:[\\/](?!\/)[^\s"'`]*/g, "a Windows path"],
  [/(?:\/Users\/|\/home\/)[A-Za-z0-9._-]+/g, "a home directory path"],
  [/[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}/g, "an e-mail address"],
  [/\b(?:sk-[A-Za-z0-9_-]{20,}|gh[pousr]_[A-Za-z0-9]{30,}|xox[abp]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16})\b/g, "a key or token"],
  [/-----BEGIN [A-Z ]*PRIVATE KEY-----/g, "a private key"],
  [/"(?:access_token|refresh_token|id_token|api_key)"\s*:\s*"[^"]{8,}"/g, "a stored credential"],
];
// Allowed on purpose: the placeholder addresses of git attribution and the guard's own patterns.
const ALLOW = [/noreply@anthropic\.com/, /^scripts\/check\.mjs$/];
const denyFile = process.env.ZODCHI_DENYLIST || path.join(os.homedir(), ".zodchi", "private-words.txt");
const words = (file) => fs.existsSync(file) ? fs.readFileSync(file, "utf8").split(/\r?\n/).map(s => s.trim()).filter(s => s && !s.startsWith("#")) : [];
const allowFile = path.join(ROOT, ".zodchi", "allowed-words.txt");
let allowed = [];
if (fs.existsSync(allowFile)) {
  let remotes = [];
  try { remotes = execFileSync("git", ["remote"], { cwd: ROOT, encoding: "utf8", windowsHide: true }).split(/\r?\n/).map(s => s.trim()); } catch { /* no git: not a fork */ }
  // Only a fork (a checkout that pulls from `upstream`) may name its own words; in the public repository or its CI
  // clone the file would silently switch the deny-list off, so there it is a problem of its own.
  if (remotes.includes("upstream")) allowed = words(allowFile).map(w => w.toLowerCase());
  else bad(allowFile, "an allow-list of private words outside a fork (no remote named upstream)");
}
const deny = words(denyFile).filter(w => !allowed.includes(w.toLowerCase()));
for (const f of tracked) {
  const rel = path.relative(ROOT, f).replace(/\\/g, "/");
  if (ALLOW[1].test(rel) || rel === "LICENSE" || rel === ".zodchi/allowed-words.txt") continue;
  let buf;
  try {
    buf = fs.readFileSync(f);
  } catch (error) {
    if (!nativePathBaseline && f === nativePathFile) continue;
    throw error;
  }
  if (buf.includes(0)) continue;
  const text = buf.toString("utf8");
  if (nativePathBaseline && isNativeTestSource(rel) && !nativePathSeen.has(rel)) {
    nativePathSeen.add(rel);
    checkNativePathHits(f, rel, text, nativePathBaseline);
  }
  for (const [re, what] of PATTERNS) for (const m of text.matchAll(re)) {
    if (ALLOW[0].test(m[0])) continue;
    if (what === "a Windows path" && /^[A-Za-z]:[\\/]$/.test(m[0])) continue;
    bad(f, `${what}: ${m[0].slice(0, 60)}`);
  }
  const lower = text.toLowerCase();
  for (const w of deny) if (lower.includes(w.toLowerCase())) bad(f, "a word from the private deny-list");
}
if (!deny.length) console.log(`note: no private deny-list at ${denyFile}; only generic patterns were checked`);
if (allowed.length) console.log(`note: ${allowed.length} word(s) allowed by .zodchi/allowed-words.txt in this fork`);

failIfProblems();
console.log(`ok: ${tracked.length} files checked`);
