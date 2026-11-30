# Research release audit

The source review used commit `d6369703aa00225e3fe78151f6cee85598f0327a`. The Windows execution below used native scenario binaries from `e73befd5855fab43d95b0bdab28624ae547c3a5b` with scripted model responses.

## Public CLI and source boundary

`zodchi flow research --args <file.json> [--detach]` takes `repo`, `tmp`, `label`, `request` and one to five question objects with `file` and optional `title`. The catalog example matches `prepare` and `research_material::stage`. The checkout root gates the workflow at `HEAD` and must ignore `.agent-tmp/`. Evidence is the screened input snapshot, pinned by `inputs.pinSha256`. The pin includes the supplied request, questions, numbered attachments and prior decisions. Source citations resolve only against those attachments. An unreadable attachment is refused in `stage` before journal creation or submission. [Catalog](../../workflows/catalog.json#L4) · [User guide](../research.md) · [Preparation](../../rust/crates/zodchi-flow-research/src/research.rs#L78) · [Input validation](../../rust/crates/zodchi-flow-research/src/research_material.rs#L271)

`zodchi flow research --args <file.json> --dry-run` is a usage error. The registry entry inherits `dry_run: None`. `dispatch` rejects the switch before reading the args file. `flow-entry-local` asserts exit `1`, a diagnostic naming `code-package`, and unchanged state. [Registry](../../rust/crates/zodchi-flow/src/registry/research.rs) · [Dispatch](../../rust/crates/zodchi-flow/src/lib.rs#L387) · [CLI fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_entry_01.rs#L1560)

## Citation, owner decision and restart

- `flow-research-owner-resume` supplies `tools.txt` line 2, `A support at either edge.`, under alias `1-tools.txt:2`. The fixture expert claims that the drawing places a support at each edge. `collect_answer` resolves the numbered excerpt as `F1.1`, and the fixture checker returns `supported`. The fact report preserves that verdict and records the extra checker ID separately. This traces the fixture claim to its source and scripted verdict. [Fixture input](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_research_01.rs#L28) · [Fixture assertions](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_research_01.rs#L230) · [Citation handling](../../rust/crates/zodchi-flow-research/src/research.rs#L1169)
- After the fixture cut at `submit ask q1`, `zodchi flow research --resume <run-id>` reuses the submitted key. The fixture expects one `constraints`, `ask q1` and `check f1` turn each. `decide` records `owner decisions`, the `list.md` draft and numbered decisions. `zodchi flow status <run-id>` exposes the waiting question and list through `draft` and `ownerDecisions`. Reply with `zodchi flow reply <run-id> --file <reply.json>` using a JSON array, for example `[{"n":1,"verdict":"accept"}]`, then resume the same ID. [Owner fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_research_01.rs#L244) · [Decision step](../../rust/crates/zodchi-flow-research/src/research.rs#L1319) · [Status projection](../../rust/crates/zodchi-flow-engine/src/journal.rs#L163)
- After the fixture cut following the atomic ledger write, `decide` recognizes the `apply decisions` intent digest and reuses the write. The fixture expects exit `0`, `approved: true`, one accepted entry and one applied round. The result exposes `list`, `facts`, `unconfirmed`, `decisions` and `decisionsMarkdown`. The retained ledger is `<tmp>/decisions.json`. The journal retains `list.md`, `list.json`, `facts.json` and `decisions.md`. [Owner fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_research_01.rs#L288) · [Ledger write and result](../../rust/crates/zodchi-flow-research/src/research.rs#L1348)
- `flow-research-contradicted` expects exit `2`, `stoppedAt: "facts contradicted"`, a retained fact report and no owner list. The started peer batch drains, and the unstarted facts are marked `unchecked`. Resume returns the frozen result with no repeated model step. `flow-research-unknown` covers unresolved keys and the distinct retry path for a recorded pre-turn failure. [Contradiction fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_research_01.rs#L699) · [Unknown outcome fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_research_02.rs#L412) · [Stop and resume](../../rust/crates/zodchi-flow-research/src/research.rs#L548)

## Limit and remaining evidence

`research::cite` allows at most 40 inclusive lines in an existing numbered attachment. The checker excerpt can include up to two extra lines on either side. An unknown alias, out-of-bounds range or range of 41 or more lines goes to `facts.json.mechanicalNotFound` and the owner list's missing-facts section. The case can still reach owner decisions. Clarify that consequence in the research guide, which currently states only the citation limit. A controlled boundary case should capture the outcome for 40 and 41 cited lines. [Range validation](../../rust/crates/zodchi-flow-research/src/research.rs#L1230) · [Report and list](../../rust/crates/zodchi-flow-research/src/research.rs#L972)

## Windows execution

| Scenario | CLI commands | Passed assertions |
|---|---:|---:|
| `flow-research-owner-resume` | 17 | 46 |
| `flow-research-contradicted` | 3 | 9 |
| `flow-research-unknown` | 11 | 45 |

Run these IDs with `zodchi-e2e --bin-dir <dir> --out <dir> <scenario>` to reproduce the receipts. Each count covers one successful scenario execution. The recorded command traces have no separate slot-wait timing. [Native runner](../../rust/crates/zodchi-e2e/src/main.rs)
