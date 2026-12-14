import {sourcePolicy} from './quality.mjs';
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const problems=[];
const bad=(f,m)=>problems.push(path.relative(ROOT,f)+": "+m);
function failIfProblems(){if(problems.length){console.error(problems.join("\n"));process.exit(1)}}
const tracked=execFileSync("git",["ls-files","-z"],{cwd:ROOT,encoding:"utf8"}).split("\0").filter(Boolean).map(p=>path.join(ROOT,p));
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
const denyFile = process.env.ZODCHI_CHECK_DENYLIST || process.env.ZODCHI_DENYLIST || path.join(os.homedir(), ".zodchi", "private-words.txt");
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
let privateWords;
try {
  privateWords = words(denyFile);
} catch {
  console.error("error: could not read the private deny-list");
  process.exit(1);
}
const deny = privateWords.filter(w => !allowed.includes(w.toLowerCase()));
for (const f of tracked) {
  const rel = path.relative(ROOT, f).replace(/\\/g, "/");
  if (ALLOW[1].test(rel) || rel === "LICENSE" || rel === ".zodchi/allowed-words.txt") continue;
  const buf = fs.readFileSync(f);
  if (rel === "plugins/zodchi/LICENSE" && buf.equals(fs.readFileSync(path.join(ROOT,"LICENSE")))) continue;
  if (buf.includes(0)) continue;
  const text = buf.toString("utf8");
  for (const [re, what] of PATTERNS) for (const m of text.matchAll(re)) {
    if (ALLOW[0].test(m[0])) continue;
    if (what === "a Windows path" && /^[A-Za-z]:[\\/]{1,2}$/.test(m[0])) continue;
    bad(f,what);
  }
  const lower = text.toLowerCase();
  for (const w of deny) if (lower.includes(w.toLowerCase())) bad(f, "a word from the private deny-list");
}
if (!deny.length) console.log("note: no private deny-list words to check; only generic patterns were checked");
if (allowed.length) console.log(`note: ${allowed.length} word(s) allowed by .zodchi/allowed-words.txt in this fork`);

try { sourcePolicy(ROOT,tracked.map(p=>path.relative(ROOT,p).replaceAll(path.sep,"/"))); }
catch(error){ problems.push(error.message) }
failIfProblems();
console.log(`ok: ${tracked.length} files checked`);
