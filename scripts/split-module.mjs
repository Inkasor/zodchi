#!/usr/bin/env node
// Splits a large Rust module into child modules by moving whole functions, byte for byte.
//
//   node split-module.mjs <parent.rs> <map.json>            report only
//   node split-module.mjs <parent.rs> <map.json> --write [--tests-only=a,b]    perform the move
//   node split-module.mjs <parent.rs> --verify <git-rev>    compare every function with its text at <git-rev>
//
// The map is an array of {"item": "Type::method" | "function", "module": "name", "line"?: n}. A moved private
// function becomes `pub(super)`; nothing else in an item changes. Child modules are `<parent>/<name>.rs`, start
// with `use super::*;`, and the parent gets `mod <name>;` plus `use self::<name>::*;` when free functions moved.
// The source must be formatted by rustfmt: items are found by brace depth at line starts.
import fs from "node:fs";
import path from "node:path";
import { execFileSync } from "node:child_process";

/** Brace depth and string state at the start of every line, and the last significant character of every line. */
function scan(text) {
  const lines = text.split("\n");
  const depth = [], inside = [], last = [];
  let d = 0, i = 0, state = null, hashes = 0, comment = 0;
  for (let n = 0; n < lines.length; n++) {
    const s = lines[n];
    depth.push(d);
    inside.push(state !== null || comment > 0);
    let sig = "";
    for (i = 0; i < s.length; i++) {
      const c = s[i];
      if (comment > 0) {
        if (c === "/" && s[i + 1] === "*") { comment++; i++; } else if (c === "*" && s[i + 1] === "/") { comment--; i++; }
        continue;
      }
      if (state === "str") {
        if (c === "\\") i++; else if (c === '"') { state = null; sig = '"'; }
        continue;
      }
      if (state === "raw") {
        if (c === '"' && s.slice(i + 1, i + 1 + hashes) === "#".repeat(hashes)) { i += hashes; state = null; sig = '"'; }
        continue;
      }
      if (c === "/" && s[i + 1] === "/") break;
      if (c === "/" && s[i + 1] === "*") { comment++; i++; continue; }
      if (c === '"') { state = "str"; continue; }
      if (c === "r" && !/[A-Za-z0-9_]/.test(s[i - 1] === "b" ? s[i - 2] ?? "" : s[i - 1] ?? "")) {
        const m = /^r(#*)"/.exec(s.slice(i));
        if (m) { hashes = m[1].length; state = "raw"; i += m[0].length - 1; continue; }
      }
      if (c === "'") {
        if (s[i + 1] === "\\") { const end = s.indexOf("'", i + 3); if (end > 0) { i = end; sig = "'"; continue; } }
        else if (s[i + 2] === "'") { i += 2; sig = "'"; continue; }
        else if (s[i + 3] === "'" && s.charCodeAt(i + 1) >= 0xd800 && s.charCodeAt(i + 1) < 0xdc00) { i += 3; sig = "'"; continue; }
        continue; // a lifetime
      }
      if (c === "{") d++; else if (c === "}") d--;
      if (c.trim()) sig = c;
    }
    last.push(sig);
  }
  return { lines, depth, inside, last };
}

const FN = /^(pub(\([^)]*\))?\s+)?(default\s+)?(const\s+)?(async\s+)?(unsafe\s+)?(extern\s+"[^"]*"\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)/;
const isLead = (t) => t.startsWith("#[") || t.startsWith("//") || t.startsWith("/*");

/** Items of the region [from, to) whose lines start at depth `d`. */
function items(src, from, to, d) {
  const { lines, depth, inside, last } = src;
  const out = [];
  let n = from;
  while (n < to) {
    const t = lines[n].trim();
    if (!t || depth[n] !== d || inside[n]) { n++; continue; }
    // the header: the first line that is not an attribute or a comment (an attribute may span lines)
    let h = n, open = 0;
    for (; h < to; h++) {
      const x = lines[h].trim();
      if (open > 0) { open += count(x, "[") - count(x, "]"); continue; }
      if (x.startsWith("#[") || x.startsWith("#![")) { open = Math.max(0, count(x, "[") - count(x, "]")); continue; }
      if (!x || isLead(x)) continue;
      break;
    }
    if (h >= to) break;
    let e = h;
    for (; e < to; e++) {
      const after = e + 1 < lines.length ? depth[e + 1] : d;
      if (after === d && !inside[e + 1] && (last[e] === "}" || last[e] === ";")) break;
    }
    let start = h;
    while (start > n && lines[start - 1].trim() && depth[start - 1] === d) start--;
    if (start > n) { /* comment banners above a blank line stay where they are */ } else start = n;
    // lead lines directly above the header belong to the item; anything separated by a blank line does not
    let s2 = h;
    while (s2 > start && lines[s2 - 1].trim()) s2--;
    const head = lines[h].trim();
    const m = FN.exec(head);
    const impl = /^(unsafe\s+)?impl\b/.test(head);
    let bodyFrom = -1, header = "";
    if (impl) {
      let k = h;
      while (k < e && depth[k + 1] === d) k++;
      bodyFrom = k + 1;
      header = lines.slice(h, k + 1).join("\n");
    }
    out.push({ start: s2, head: h, end: e, kind: m ? "fn" : impl ? "impl" : "other", name: m ? m[8] : "", vis: m ? m[1] || "" : "", bodyFrom, header });
    n = e + 1;
  }
  return out;
}

const count = (s, c) => s.split(c).length - 1;

function implType(header) {
  let s = header.replace(/\s+/g, " ").replace(/^(unsafe )?impl/, "").trim();
  if (s.startsWith("<")) { let a = 0, i = 0; for (; i < s.length; i++) { if (s[i] === "<") a++; else if (s[i] === ">" && s[i - 1] !== "-") { a--; if (a === 0) break; } } s = s.slice(i + 1).trim(); }
  let flat = "", a = 0;
  for (const c of s) { if (c === "<") a++; else if (c === ">") a--; else if (a === 0) flat += c; }
  const trait = /\sfor\s/.test(flat);
  const name = /([A-Za-z_][A-Za-z0-9_]*)\s*(where\b|\{|$)/.exec(flat.replace(/\sfor\s.*$/, "").trim() + " {");
  return { trait, type: name ? name[1] : "?" };
}

/** Every function of the file: free ones and methods of inherent impls. */
function functions(text) {
  const src = scan(text);
  const top = items(src, 0, src.lines.length, 0);
  const fns = [];
  for (const it of top) {
    if (it.kind === "fn") fns.push({ ...it, key: it.name, impl: null });
    if (it.kind !== "impl") continue;
    const { trait, type } = implType(it.header);
    if (trait) continue;
    for (const m of items(src, it.bodyFrom, it.end, 1)) if (m.kind === "fn") fns.push({ ...m, key: `${type}::${m.name}`, impl: it });
  }
  return { src, top, fns };
}

const normal = (s) => s.replace(/pub\(super\)\s*/g, "").replace(/\s+/g, "").replace(/,(?=[)\]}>])/g, "");

function verify(parent, rev) {
  const rel = execFileSync("git", ["ls-files", "--full-name", parent]).toString().trim();
  const before = functions(execFileSync("git", ["show", `${rev}:${rel}`], { maxBuffer: 1e9 }).toString());
  const dir = parent.replace(/\.rs$/, "");
  const files = [parent, ...(fs.existsSync(dir) ? fs.readdirSync(dir).filter((f) => f.endsWith(".rs")).map((f) => path.join(dir, f)) : [])];
  const now = new Map();
  for (const f of files) {
    const cur = functions(fs.readFileSync(f, "utf8"));
    for (const fn of cur.fns) {
      const text = normal(cur.src.lines.slice(fn.start, fn.end + 1).join("\n"));
      now.set(fn.key, [...(now.get(fn.key) ?? []), { text, file: path.basename(f) }]);
    }
  }
  let bad = 0, moved = 0;
  for (const fn of before.fns) {
    const text = normal(before.src.lines.slice(fn.start, fn.end + 1).join("\n"));
    const hit = (now.get(fn.key) ?? []).findIndex((c) => c.text === text);
    if (hit < 0) { bad++; console.log(`DIFFERENT OR MISSING: ${fn.key} (line ${fn.start + 1} at ${rev})`); continue; }
    const [c] = now.get(fn.key).splice(hit, 1);
    if (c.file !== path.basename(parent)) moved++;
  }
  const extra = [...now.entries()].flatMap(([k, v]) => v.map((c) => `${k} in ${c.file}`));
  for (const x of extra) console.log(`NEW FUNCTION: ${x}`);
  console.log(`${before.fns.length} functions at ${rev}; ${moved} moved, ${before.fns.length - moved - bad} in place, ${bad} different or missing, ${extra.length} new`);
  process.exit(bad || extra.length ? 1 : 0);
}

function main() {
  const [parent, second, ...rest] = process.argv.slice(2);
  if (second === "--verify") return verify(parent, rest[0]);
  const write = rest.includes("--write");
  // --tests-only=a,b: the compiler found the glob of these children unused outside the parent's tests
  const testsOnly = (rest.find((a) => a.startsWith("--tests-only=")) ?? "=").split("=")[1].split(",").filter(Boolean);
  const map = JSON.parse(fs.readFileSync(second, "utf8"));
  const text = fs.readFileSync(parent, "utf8").replace(/\r\n/g, "\n");
  const { src, top, fns } = functions(text);
  const { lines } = src;
  const byModule = new Map();
  const problems = [];
  const taken = new Set();
  for (const entry of map) {
    let hits = fns.filter((f) => f.key === entry.item && !taken.has(f));
    if (entry.line) hits = hits.filter((f) => entry.line - 1 >= f.start && entry.line - 1 <= f.end);
    if (hits.length !== 1) { problems.push(`${entry.item}: ${hits.length ? "ambiguous (" + hits.map((h) => h.head + 1).join(", ") + ")" : "not found"}`); continue; }
    taken.add(hits[0]);
    byModule.set(entry.module, [...(byModule.get(entry.module) ?? []), hits[0]]);
  }
  const size = (f) => lines.slice(f.start, f.end + 1).join("\n").length + 1;
  const drop = new Set();
  const dir = parent.replace(/\.rs$/, "");
  const withFree = [];
  const report = [];
  for (const [module, list] of [...byModule.entries()].sort()) {
    list.sort((a, b) => a.start - b.start);
    let out = "use super::*;\n";
    const free = list.filter((f) => !f.impl);
    if (free.length) withFree.push(module);
    const render = (f) => {
      const body = lines.slice(f.start, f.end + 1);
      if (!f.vis) { const at = f.head - f.start; body[at] = body[at].replace(/^(\s*)/, "$1pub(super) "); }
      return body.join("\n");
    };
    let open = null;
    for (const f of list) {
      for (let n = f.start; n <= f.end; n++) drop.add(n);
      if (f.impl !== open) { if (open) out += "}\n"; open = f.impl; out += "\n" + (open ? open.header + "\n" : ""); } else out += "\n";
      out += render(f) + "\n";
    }
    if (open) out += "}\n";
    report.push([module, list.length, out.length]);
    if (write) {
      const file = path.join(dir, `${module}.rs`);
      if (fs.existsSync(file)) throw new Error(`${file} exists`);
      fs.mkdirSync(dir, { recursive: true });
      fs.writeFileSync(file, out);
    }
  }
  // the parent: drop the moved lines (with one neighbouring blank line), drop impls left empty, declare the modules
  const kept = [];
  for (let n = 0; n < lines.length; n++) {
    if (drop.has(n)) { if (drop.has(n + 1) || !drop.has(n - 1)) continue; if (kept.length && !kept[kept.length - 1].trim() && !(lines[n + 1] ?? "").trim()) kept.pop(); continue; }
    kept.push(lines[n]);
  }
  let result = kept.join("\n").replace(/^((?:[ \t]*(?:#\[[^\n]*\]|\/\/\/[^\n]*)\n)*)impl[^{;]*\{\s*\}\n/gm, "");
  const first = top.find((t) => !lines[t.head].trim().startsWith("#!["));
  const anchor = lines.slice(0, first ? first.start : 0).join("\n");
  // a child module is private: what was `pub` or `pub(crate)` keeps its path through an explicit re-export
  // (a conditional function keeps its condition on the re-export)
  const reexports = [];
  const condition = (f) => lines.slice(f.start, f.head).map((l) => l.trim()).filter((l) => l.startsWith("#[cfg(") || l.startsWith("#[doc(hidden)")).join("\n");
  for (const [module, list] of [...byModule.entries()].sort()) {
    for (const vis of ["pub", "pub(crate)"]) {
      const groups = new Map();
      for (const f of list.filter((f) => !f.impl && f.vis.trim() === vis)) groups.set(condition(f), [...(groups.get(condition(f)) ?? []), f.name]);
      for (const [attrs, names] of [...groups.entries()].sort()) reexports.push(`${attrs ? attrs + "\n" : ""}${vis} use self::${module}::{${names.sort().join(", ")}};`);
    }
  }
  // a glob for the private free functions of a child: plain when the parent or a sibling names one of them, for
  // tests only when just the parent's test module does, none when nobody outside the child does
  const testAt = result.search(/^#\[cfg\(test\)\]\nmod tests\b/m);
  const production = testAt < 0 ? result : result.slice(0, testAt);
  const testCode = testAt < 0 ? "" : result.slice(testAt);
  const bodies = new Map([...byModule.entries()].map(([m, list]) => [m, list.map((f) => lines.slice(f.start, f.end + 1).join("\n")).join("\n")]));
  const globs = [];
  for (const m of withFree.sort()) {
    const names = byModule.get(m).filter((f) => !f.impl && !f.vis).map((f) => f.name);
    if (!names.length) continue;
    const named = (text) => names.some((n) => new RegExp(`\\b${n}\\b`).test(text));
    const elsewhere = production + [...bodies.entries()].filter(([other]) => other !== m).map(([, text]) => text).join("\n");
    if (named(elsewhere) && !testsOnly.includes(m)) globs.push(`use self::${m}::*;`);
    else if (named(testCode)) globs.push(`#[cfg(test)]\nuse self::${m}::*;`);
  }
  const decl = [...byModule.keys()].sort().map((m) => `mod ${m};`).join("\n") + "\n\n" + [...globs, ...reexports].join("\n") + "\n\n";
  result = result.slice(0, anchor.length ? anchor.length + 1 : 0) + decl + result.slice(anchor.length ? anchor.length + 1 : 0);
  if (write) fs.writeFileSync(parent, result);
  const kb = (n) => (n / 1024).toFixed(0).padStart(4) + " KB";
  console.log(`${path.basename(parent)}: ${kb(text.length)} now, ${kb(result.length)} after; ${fns.length} functions, ${taken.size} moved`);
  for (const [m, n, bytes] of report) console.log(`  ${m.padEnd(22)} ${String(n).padStart(4)} functions ${kb(bytes)}`);
  const left = fns.filter((f) => !taken.has(f)).sort((a, b) => size(b) - size(a));
  console.log(`largest functions left in the parent: ${left.slice(0, 12).map((f) => `${f.key} ${kb(size(f)).trim()}`).join("; ")}`);
  const others = top.filter((t) => t.kind !== "fn").map((t) => [t, size(t)]).sort((a, b) => b[1] - a[1]);
  console.log(`largest other items: ${others.slice(0, 8).map(([t, s]) => `${lines[t.head].trim().slice(0, 50)} ${kb(s).trim()}`).join("; ")}`);
  for (const p of problems) console.log(`PROBLEM ${p}`);
  if (problems.length) process.exit(1);
}

main();
