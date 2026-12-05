---
name: zodchi-flow
description: Choose, start, supervise, resume, and report Zodchi Flow workflows in Codex or Claude Code. Use for work the user wants to run through Zodchi, including code packages and reviews.
---

# Run a Zodchi workflow

Zodchi assists the lead model and owner; they decide and supervise the work. Keep commands and answers short. Follow project instructions. Discover the installed workflows with `zodchi flow list`, then `zodchi flow <workflow> --help`. When constructing args, use `zodchi flow <workflow> --args-schema` if supported. Use the installed binary's actual forms and fields; if the schema flag is unavailable, say so rather than inventing a schema. Use `zodchi flow guide --repo "<directory>"` for the selected worktree when needed.

## Start

For code packages, put the brief and args JSON in the project's ignored `.agent-tmp/`. Include the goal, complete intended writable scope with exact paths, acceptance criteria, verification and review boundary. Use absolute `repo` and `brief` paths and relative `files`. Follow the committed verification plan or supply scoped commands in the args. Preview with `zodchi flow code-package --args "<args-file>" --dry-run`. Use the workflow's configured model policy, not an unreviewed writer/reviewer pairing.

In ordinary Claude Code, prefer the authorized original-session MCP tools `start_code_package` (with `operationId` and `args`) and `resume_code_package` (with `operationId` and `runId`). Reuse the same operation identity on retries. The packaged native Monitor delivers notices to the originating plugin session with public standard client permissions; channels configuration, developer flags, hooks, private APIs, environment overrides and passing an ID between chats are not part of the default.

In supported Codex Desktop, start and resume detached code packages from the originating shell:

```text
zodchi flow code-package --args "<args-file>" --detach --notify-origin
zodchi flow code-package --resume <run-id> --detach --notify-origin
```

A queued notice is not proof of visible delivery. Never pass another conversation ID or duplicate an uncertain submission. If notification is unavailable and no submission occurred, use the ordinary detached start. Once a run ID exists, inspect or resume that run; use the ordinary detached resume if needed:

```text
zodchi flow code-package --args "<args-file>" --detach
zodchi flow code-package --resume <run-id> --detach
```

For other workflows and hosts, use the installed workflow's reported start form and save the run ID. Never pipe a detached start into `grep` or another filter: retain its receipt and run ID.

## Supervise and decide

Do not start a wait while the originating monitor is delivering. In Claude Code, if `ownerDelivery` is `claude-code`, let the monitor report questions, stops and completions. If it is `other-conversation`, consult that conversation or inspect `zodchi flow status <run-id>`. For an unpinned Claude Code run, use one background `zodchi flow wait <run-id>` and report when it returns. Background attention and status calls may be used as needed.

In Codex, use `zodchi flow wait <run-id> --timeout-min 1` in the foreground and repeat on timeout (exit 3). For unpinned runs or Codex, stage progress can be watched with `zodchi flow wait <run-id> --on stage --after "<cursor>" --timeout-min 1 --json`; use `start` for earlier transitions and carry the returned cursor forward. See [Watching Flow runs](https://github.com/Inkasor/zodchi/blob/main/docs/watching.md).

Do not parse `events.jsonl` for progress. Use `zodchi flow runs --active`, `zodchi flow attention --short`, or `zodchi flow status <run-id>`. Keep the owner informed of questions, stops and finishes. Do not restart a waiting or uncertain run; inspect or resume it.

Show the recorded question and copy the run's offered reply form; do not assume it accepts `--answered`. Use `--allow-files` only for the exact approved paths, supplied as a JSON array. Use `zodchi flow remark <run-id> --file "<note-file>"` for context for the next model step. Resume the same journal with the applicable original-session tool or Desktop form above; otherwise use `zodchi flow <workflow> --resume <run-id>`, adding `--detach` when supported and following the wait rules. If a worker holds the run, wait. Before a supported explicit rerun, show the stopped step and evidence and request the owner's decision; then use the offered rerun form.

## Report

For an error, state the problem and the exact next supported command using available context; do not invent flags. For a known run, `zodchi flow status <run-id>` may be appropriate. For the final result, use `zodchi flow status <run-id> --handoff --text` and briefly report the verdict, selected and actually answering models distinctly when shown, checks, application state and open decisions. Use detailed status for receipts, logs and artifacts. Apply an approved isolated package with `zodchi flow apply <run-id>` only when the task calls for it; inspect the recorded application state.

## Reference

Details: [Flow guide](https://github.com/Inkasor/zodchi/blob/main/docs/flow.md). Save the run ID and follow the wait instructions. Once a run ID exists, wait or check status on that run instead of starting another package. In Claude Code the wait is one background tool call; in Codex, Repeat on timeout (exit 3).

- Start any workflow: `zodchi flow <workflow> --args "<args-file>" --detach`
- Answer: `zodchi flow reply <run-id> --file "<answer-file>"`; approve paths: `zodchi flow reply <run-id> --allow-files "<paths.json>"`
- Rerun a step after the owner's decision: `zodchi flow <workflow> --resume <run-id> --rerun "<step>"`
