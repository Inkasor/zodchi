---
name: zodchi-flow
description: Choose, start, supervise, resume, and report Zodchi Flow workflows in Codex or Claude Code. Use for work the user wants to run through Zodchi, including code packages and reviews.
---

# Run a Zodchi workflow

## Choose and start

Run `zodchi flow guide --repo "<directory>"` for the selected Git worktree. Use `zodchi flow list` for the installed catalog and `zodchi flow <workflow> --help` for inputs and commands. Follow the project instructions and use the [Flow guide](https://github.com/Inkasor/zodchi/blob/main/docs/flow.md) for workflow details.

For `code-package`, put the brief and args JSON in the project's ignored `.agent-tmp/`. Include the goal, exact writable paths, acceptance criteria, verification and review boundary in the brief. Use absolute `repo` and `brief` paths and relative `files`. Follow the committed verification plan or supply the scoped commands in the args. Preview with `zodchi flow code-package --args "<args-file>" --dry-run`.

For ordinary Claude Code, prefer the authorized original-session MCP tools `start_code_package` (with `operationId` and `args`) and `resume_code_package` (with `operationId` and `runId`). The packaged native Monitor delivers asynchronous notices to the current originating plugin session using public standard client permissions. Channels configuration, developer flags, hooks, private APIs, environment overrides, and passing an ID between chats are not part of the default. Reuse the same operation identity on retries; if the outcome is uncertain, do not create a replacement package.

In Codex Desktop, when the installed CLI supports it, start and resume detached code packages from the originating shell:

```text
zodchi flow code-package --args "<args-file>" --detach --notify-origin
zodchi flow code-package --resume <run-id> --detach --notify-origin
```

A queued notice is not proof of visible Desktop acceptance. Never supply another conversation ID, and do not duplicate a paid call after an uncertain submit. If notification is unavailable and no package was submitted, use the ordinary detached start without `--notify-origin`. Once a run ID exists, wait or check status on that run instead of starting another package; use the ordinary detached resume when needed:

```text
zodchi flow code-package --args "<args-file>" --detach
zodchi flow code-package --resume <run-id> --detach
```

For other hosts and workflows, start with `zodchi flow <workflow> --args "<args-file>" --detach` when supported. Save the run ID and follow the delivery instructions below.

## Wait and inspect

- In Claude Code, when the detached start or resume answer has `ownerDelivery` set to `claude-code`, do not run `zodchi flow wait`: the monitor reports questions, stops, and completions. When the answer has `ownerDelivery` set to `other-conversation`, the original conversation retains delivery; consult it or inspect `zodchi flow status <run-id>`. For an unpinned run, run `zodchi flow wait <run-id>` as a background tool call and report when it returns. Use background `zodchi flow attention --short` and `zodchi flow status <run-id>` as needed without blocking the main chat.
- In Codex, run `zodchi flow wait <run-id> --timeout-min 1` in the foreground. Repeat on timeout (exit 3).
- For unpinned runs or in Codex, for progress by stage use `zodchi flow wait <run-id> --on stage --after "<cursor>" --timeout-min 1 --json`. Use `start` for earlier transitions and carry the returned cursor forward. See [Watching Flow runs](https://github.com/Inkasor/zodchi/blob/main/docs/watching.md).
- Use `zodchi flow runs --active` to find live and waiting runs, `zodchi flow attention --short` for pending actions, and `zodchi flow status <run-id>` for details after a wait. Keep the owner informed through finishes, questions, and stops.

## Record a decision and resume

Show the recorded question and use the reply form offered by the run. Record the owner's answer with `zodchi flow reply <run-id> --file "<answer-file>"`. For an approved scope extension, use `zodchi flow reply <run-id> --allow-files "<paths.json>"` with a JSON array of the exact approved paths. Use `zodchi flow remark <run-id> --file "<note-file>"` for context for the next model step.

Resume the same journal using the original-session MCP tool or Desktop form above when applicable; otherwise use `zodchi flow <workflow> --resume <run-id>`, adding `--detach` when supported and following the wait instructions again. If a live worker holds the run, wait for it. When the run calls for an explicit retry, show the stopped step and evidence to the owner. Use `zodchi flow <workflow> --resume <run-id> --rerun "<step>"` after their decision if the workflow supports it. Use Flow commands to manage the journal and its model steps.

## Report the outcome

Read `zodchi flow status <run-id> --handoff --text` for the verdict, actual models, recorded commits, verification and application state, and open decisions. Use detailed status for check receipts, logs, and artifacts. A detached start receipt records submission. When the task calls for applying an approved isolated package, use `zodchi flow apply <run-id>` and inspect the recorded application state.
