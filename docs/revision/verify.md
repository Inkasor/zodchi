# Verify

Examined at `0c070e5fe5ea10dea413b1e341c28e9ac6a02705`. The observed Windows run was `20261129-174647-ef8b3e`. It checked eighteen paired Node and Rust scenarios in six groups.

| Question | Finding |
|---|---|
| How is a run started? | `zodchi flow verify <commit-or-ref>` accepts `--repo`, `--args`, `--only checks\|verify` and `--detach`. The first positional argument identifies the revision. The parser rejects an unknown selection before starting the run. |
| What did the run do? | It acquired the shared check slot and recorded nine command starts, nine command completions and a final `passed` verdict. The result named the requested commit. The six paired commands produced separate results for each scenario. |
| What did it cost? | The journal recorded zero model submissions. Command records contain elapsed milliseconds. One paired command can run several independent cases, so the command count alone does not measure coverage. |
| What can the operator inspect? | `zodchi flow status <run-id>` identifies the run. After completion, its result lists the commit, executed commands, exit codes and log locations. For this run, each paired comparison also produced the two underlying traces. |
| What still needs checking? | This execution completed normally. It did not exercise recovery with an unknown command outcome or demonstrate what the short status shows while a check holds the slot. An interrupted-run review should capture the status before and after resumption and count repeated commands. |

The parser is in [the verify registry entry](../../rust/crates/zodchi-flow/src/registry/verify.rs). [The verification guide](../verification.md) describes project policy. [The watching guide](../watching.md) documents status and cursor-based waiting.
