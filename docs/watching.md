# Watch the stages of Flow runs

Use `zodchi flow wait --on stage` to watch one or more detached runs for stage changes, questions, stops, and finishes.
One call returns all the new transitions visible in the selected journals, ordered by journal sequence within each run.
Report each event, then pass the returned cursor to the next wait.

```text
zodchi flow wait <run-id>... --on stage [--after <cursor>] [--timeout-min N] [--json]
zodchi flow wait --all --on stage [--after <cursor>] [--timeout-min N] [--json]
```

`--all` watches the runs live when the command starts and any runs in the supplied cursor. A stage begins again on a
new round or attempt. The intent, submission, and completion of one model call share a stage. Writer continuations
stay in the writer's current stage. Waiting for the shared check slot counts as `checks`, with `queuedBehind` naming
the holder when the journal identifies it.

| Workflow | Stages |
| --- | --- |
| `code-package` | `writer` for the initial write and check repairs, `checks`, `review`, `close` for work on findings. Checks and review follow a close. |
| `branch-review` | `checks` when running commands, `review`, and `architecture` when the separate architect runs. |
| `research` | `constraints`, `experts`, `fact-check`. |
| `design-brief` | `facts` for planning and source questions, `draft`, `review`. Fixes and follow-up reviews revisit their stages. |
| Other workflows | The recorded step with trailing counters removed. JSON events include `"stageCoverage": "generic"`. |

## The cursor

Copy the entire cursor from the last response. It tracks the position of each run separately. `--after start`
replays the selected journals from the beginning. Omit `--after` to start at the current state and immediately see a
run that is already waiting for an answer, stopped, or finished. A newly selected run missing from a supplied cursor
uses that same current-state baseline. Keep passing the cursor so `--all` can still see a run that finished between
calls. Once a run's finish is delivered, later waits with that cursor skip it.

The default response prints one line per transition with the run identity, state, stage, elapsed time in the
stage, and journal sequence. A stage change names the previous and new stages. Questions, stops, and finishes
have indented details. The last line is `cursor: <cursor>`. On timeout, the output is `timeout` followed by the
cursor line. Pass just the cursor value to `--after`.

Use `--json` for the versioned object with `schemaVersion: 1`, `status`, `events`, and `cursor`.
A response with `status: "changed"` includes events of kind `stage`,
`question`, `stopped`, or `finished`. Each event identifies the run and carries its journal sequence and time.
A stop reported by the worker receipt uses the latest journal state for `seq` and `at`. It can share a sequence
with an earlier event. If the journal is empty, the stop uses `seq: 0` and `at: null`. A finish is delivered after
its result is confirmed and keeps its original sequence, even if a later stop was already delivered.

A response with `status: "timeout"` has an empty `events` array and preserves saved positions for runs that are
still selected. Use the returned cursor to keep any newly selected runs in later waits.

| Exit code | Meaning |
| --- | --- |
| `0` | Stage changes or successful finishes were delivered. |
| `1` | Wrong call, invalid cursor, or every selected run has finished and its finish was already delivered. |
| `2` | At least one question, stop, refusal, or unsuccessful finish was delivered. Read all the events. |
| `3` | The wait timed out. Pass its cursor to continue. |

## Inspect one run

```text
zodchi flow status <run-id> --short [--json]
zodchi flow status <run-id> --handoff --text
```

`--short` prints the current run in the same format as a stage wait, including its round, retry attempt, and check
slot holder when recorded. A waiting run includes its question and reply instructions. A stop includes recorded
command evidence and the log path. A finish names the outcome and shows whether the candidate was applied.
`--short --json` returns a versioned snapshot with these details and commands as argument arrays.

`--handoff --text` also lists selected models and the models that answered, recorded commit hashes, application
and verification state, and the location of each open finding. Plain `status` and `status --handoff` return JSON.

## Claude Code

Call Claude Code's Bash tool with `run_in_background: true` so you can handle other work until the result arrives.
For the first call, use `start` in place of the cursor if you want the earlier transitions too.

```sh
zodchi flow wait --all --on stage --after "$cursor" --json
```

## Codex

Use a bounded foreground wait. On exit `3`, repeat the command with the cursor from the timeout. On exit `0` or
`2`, report the events and continue with the new cursor.

```sh
zodchi flow wait "$run_a" "$run_b" --on stage --after "$cursor" --timeout-min 1 --json
```
