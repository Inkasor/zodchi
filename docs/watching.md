# Watch the stages of Flow runs

Use `zodchi flow wait --on stage` to watch one or more detached runs for stage changes, questions, stops, and finishes.
One call returns all the new transitions visible in the selected journals, ordered by journal sequence within each run.
Pass the returned cursor to the next wait. Notify the owner when a run finishes, asks a question, or stops.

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

A provider wait reports `providerWait` with its target, absolute deadline, latest normalized evidence and stop reason.
Progress changes appear as stage events without restarting the stage clock. A live worker can wait quietly between
observations. Expiry stops the run with partial evidence; it does not finish it. To extend that checkpoint, provide a
separate trusted operator approval file to `zodchi flow <workflow> --resume <run-id> --resume-approval <file.json>
[--detach]`. The file contains `waitExtension` with `runId`, `waitKey`, `previousDeadline` and `newDeadline`.
The new absolute RFC 3339 deadline must be later, unexpired and within the enclosing limit. Replaying the same approval
does not add time. Resuming without an extension does not restart an expired wait or change other workflow budgets.
The local `flow wait` timeout only ends the client wait (exit 3); it leaves the worker running.

`--handoff --text` also lists selected models and the models that answered, recorded commit hashes, application
and verification state, and the location of each open finding. Plain `status` and `status --handoff` return JSON.

## List runs and owner actions

```text
zodchi flow runs [--repo <directory>] [--active] [--live] [--short]
zodchi flow attention [--repo <directory>] [--json | --short]
zodchi flow wait --all [--repo <directory>] [--timeout-min N]
```

`--repo` selects journals recorded for one Git repository, including its linked worktrees and paths through
symbolic links. An independent clone has its own journals. The attention count printed by `runs` and `wait --all`
uses the same repository filter.

`runs --active` shows live runs and runs waiting for the owner. `runs --live` shows runs with a live worker.
Both listing commands return JSON by default. `--short` uses the same line format as `status --short`.
`attention --short` adds a cause and the available commands. An approved candidate recorded on an integration
ref offers `flow land <ref>` until it is landed.

Each attention row includes `lastWriteAt` and `ageDays` in whole days. Waiting rows older than seven days have
`"old": true` and appear at the end of the short output under `older than 7 days:`. They stay in the queue.

## Claude Code

For a run pinned to the current Claude Code conversation, the plugin monitor delivers questions, stops and finishes;
no `flow wait` is needed. For an unpinned run, use a background wait. For the first call, use `start` in place of
the cursor if you want the earlier transitions too.

```sh
zodchi flow wait --all --on stage --after "$cursor" --json
```

## Codex

In Codex Desktop, start a code package with `--detach --notify-origin` to request delivery to the originating
conversation. Otherwise use a bounded foreground wait and repeat with the returned cursor after a timeout.

```sh
zodchi flow wait "$run_a" "$run_b" --on stage --after "$cursor" --timeout-min 1 --json
```
