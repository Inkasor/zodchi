# Reviewing the core workflows

Review the public command and its normal execution path together. Put the findings for each workflow in `docs/revision/<workflow>.md`. Record the revision examined, the evidence used and any part that still needs an execution check.

| Workflows | What to follow through the public entry point |
|---|---|
| `code-package`, `branch-review`, `verify` | Start from a named revision. Follow a change through its checks, findings and result. Inspect the commands for parallel work, integration and landing where they apply. |
| `research`, `design-brief`, `workspace-audit` | Follow the stated sources through collection, citations, owner questions and the final artifact. Include an unreadable or out-of-scope input. |
| `incident-triage`, `ops-script` | Trace what the workflow observes and which actions need an owner decision. Check the result for a refused or interrupted action. |
| `candidate-acceptance`, `release-acceptance`, `player-acceptance` | Identify the candidate, build and acceptance evidence. Verify which verdict the program can establish and which decision belongs to a person. |

For each workflow:

1. Read its catalog entry, parser and example together. Check the start command, required inputs and public result fields against the implementation. State which commands support preview.
2. Follow a normal run, a refusal and a restart. Record the durable step, what the owner sees in `status` or `attention`, how to reply if required, and whether a completed side effect is reused.
3. Identify the observable evidence for completion. For checks, bind it to the tested commit and tree. For research, trace a finding to the cited source. For human acceptance, identify who supplied the verdict.
4. Measure recorded model submissions, retries, repeated commands and waiting time when a suitable journal is available. Keep slot waiting separate from the time spent running commands. Record missing measurements explicitly.
5. Cite the owning code, the command or scenario used, the result and the smallest remaining correction. A documentation fix can describe existing behavior. A change to execution needs a separate code change and verification.

The [verify review](revision/verify.md) shows the format.
