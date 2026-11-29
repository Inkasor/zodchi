// The paired recorder for a direct `zodchi submit` that a scenario spawns itself with stdout piped and stderr
// inherited (cli-submit-pipe). The record is created before the spawn, so a failed spawn is recorded too. Stdout is
// observed as the scenario reads it. Stderr goes to a file, not a pipe, so a detached worker that inherits the handle
// cannot hold the record open; when the child exits, the captured bytes are recorded and then copied to this process's
// stderr, where an inherited stream would have put them. An inherited stream is not evidence of zero bytes.
import fs from "node:fs";
import path from "node:path";
import childProcess from "node:child_process";
import { syncBuiltinESMExports } from "node:module";
import { isDeepStrictEqual } from "node:util";

export function flowFixtureSpawnSync(originalSpawnSync, root) {
  const seed = path.join(root, "flow-seed", "repo");
  const moved = path.join(root, "flow-isolated-apply-moved", "repo");
  const commits = [
    ["-C", seed, "commit", "-q", "-m", "baseline"],
    ["-C", moved, "commit", "-qm", "empty target commit", "--allow-empty"],
    ["-C", moved, "commit", "-qm", "unrelated target change"],
  ];
  const date = "2026-01-01T00:00:00Z";
  return (program, args, options) => {
    if (program === "git" && commits.some(argv => isDeepStrictEqual(argv, args))) {
      const env = { ...(options?.env ?? process.env), GIT_AUTHOR_DATE: date, GIT_COMMITTER_DATE: date };
      return originalSpawnSync(program, args, { ...options, env });
    }
    return originalSpawnSync(program, args, options);
  };
}

// e2e-pair preloads this adapter for the isolated-flow recording. The oracle's
// direct fixture commits get fixed dates without setting dates on the scenario process.
const scratchIndex = process.argv.indexOf("--scratch-root", 2);
if (scratchIndex !== -1 && process.argv.includes("--record") && process.argv.at(-1) === "flow-isolated-apply") {
  const root = fs.realpathSync(process.argv[scratchIndex + 1]);
  childProcess.spawnSync = flowFixtureSpawnSync(childProcess.spawnSync, root);
  syncBuiltinESMExports();
}

export function recordingSpawn(originalSpawn, { program: wanted, record, stderrFile, forward = (bytes) => process.stderr.write(bytes) }) {
  return (program, args, options) => {
    const stdio = options?.stdio;
    if (program !== wanted || args?.[0] !== "submit" || !Array.isArray(stdio) || stdio[1] !== "pipe" || stdio[2] !== "inherit") {
      return originalSpawn(program, args, options);
    }
    const entry = { program, argv: args, cwd: options.cwd, code: null, stdout: "", stderr: "", stdoutBytes: [], stderrBytes: [], timedOut: false };
    record.commands.push(entry);
    const errFd = fs.openSync(stderrFile, "w");
    let child;
    try {
      child = originalSpawn(program, args, { ...options, stdio: [stdio[0], stdio[1], errFd] });
    } catch (error) {
      fs.closeSync(errFd);
      entry.error = String(error);
      throw error;
    }
    fs.closeSync(errFd);
    const chunks = [];
    const push = child.stdout.push;
    child.stdout.push = function (chunk, ...rest) {
      if (chunk !== null) chunks.push(Buffer.from(chunk));
      return push.call(this, chunk, ...rest);
    };
    let finished = false;
    const finish = (code, error) => {
      if (finished) return;
      finished = true;
      const stdout = Buffer.concat(chunks);
      const stderr = fs.readFileSync(stderrFile);
      Object.assign(entry, { code, stdout: stdout.toString("utf8"), stderr: stderr.toString("utf8"), stdoutBytes: [...stdout], stderrBytes: [...stderr] });
      if (error) entry.error = String(error);
      if (stderr.length) forward(stderr);
    };
    child.once("error", (error) => finish(null, error));
    child.once("close", (code) => finish(code));
    return child;
  };
}
