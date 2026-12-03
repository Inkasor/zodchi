import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

test("dev and inherited test builds default to line tables only", () => {
  const here = path.dirname(fileURLToPath(import.meta.url));
  const manifest = readFileSync(path.join(here, "..", "..", "rust", "Cargo.toml"), "utf8");
  const sections = manifest.split(/(?=^[ \t]*\[)/m);
  const dev = sections.find(section => /^[ \t]*\[profile\.dev\][ \t]*(?:#[^\r\n]*)?\r?\n/.test(section));
  const settings = (dev ?? "")
    .split(/\r?\n/)
    .slice(1)
    .map(line => line.replace(/#.*$/, "").trim())
    .filter(Boolean);

  assert.deepEqual(
    settings,
    ['debug = "line-tables-only"'],
    '[profile.dev] must contain only debug = "line-tables-only"',
  );
  assert.doesNotMatch(
    manifest,
    /^[ \t]*\[profile\.(?:dev\.|test(?:\.|\]))/m,
    "dev must not have subprofile overrides and test must inherit dev",
  );
});
