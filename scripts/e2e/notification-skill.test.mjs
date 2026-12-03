import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

test("shipped flow skills name the native host commands and fallback", () => {
  const source = new URL("../../skills/zodchi-flow/SKILL.md", import.meta.url);
  const canonical = readFileSync(source, "utf8");
  for (const prefix of ["codex", "claude-code/core"]) {
    const copy = new URL("../../plugins/" + prefix + "/skills/zodchi-flow/SKILL.md", import.meta.url);
    assert.equal(readFileSync(copy, "utf8"), canonical);
  }
  for (const token of ["--notify-origin", "start_code_package", "resume_code_package", "Monitor", "flow wait"]) {
    assert.ok(canonical.includes(token), "missing public host interface " + token);
  }
});
