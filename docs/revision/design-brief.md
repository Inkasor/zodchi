# Design brief release audit

The source review used commit `d6369703aa00225e3fe78151f6cee85598f0327a`. The Windows execution below used native scenario binaries from `e73befd5855fab43d95b0bdab28624ae547c3a5b` with scripted model responses.

## Public CLI and input gates

`zodchi flow design-brief --args <file.json> [--detach]` requires `label`, a nonblank `goal`, one or more absolute checkout roots in `repos`, and an absolute `out` path. The catalog example satisfies these requirements. Optional `questions` can name pinned files. `design_material::capture` enumerates eligible blobs from each checkout's `HEAD^{commit}` under `repo1/`, `repo2/` and subsequent aliases. `read_source` reads from the recorded commit. `prepare` records the digest of `material.json`. A foreign file at `out` yields exit `2` with `refused` before any model step. `flow-design-brief-unsafe-evidence` also covers a worktree-only path excluded from the pinned source. [Catalog](../../workflows/catalog.json#L289) · [User guide and example](../design-brief.md) · [Preparation](../../rust/crates/zodchi-flow-design-brief/src/design_brief.rs#L61) · [Source capture](../../rust/crates/zodchi-flow-design-brief/src/design_material.rs#L76) · [Refusal fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_design_brief_02.rs#L474)

`zodchi flow design-brief --args <file.json> --dry-run` is unsupported. The registry entry inherits `dry_run: None`, and the shared parser rejects the switch before reading args. This is source evidence for design-brief's preview behavior. [Registry](../../rust/crates/zodchi-flow/src/registry/design_brief.rs) · [Dispatch](../../rust/crates/zodchi-flow/src/lib.rs#L387)

| Input | Source validation and fixture evidence |
| --- | --- |
| Supplied questions | `capture_task` accepts up to eight. |
| Individual source, context or template | `MAX_SOURCE` is one third of the 512 KiB prompt limit, rounded down to **174,762 bytes**. An oversized explicit file hint is refused with its alias and size. `flow-design-brief-private-jobs` asserts this at 174,763 bytes. |
| Assembled goal and screened context | `task_material` checks **262,144 UTF-8 bytes** (half the prompt limit). The same fixture expects refusal for an oversized multibyte goal before a run or turn starts. |
| Owner text reply, including a source extract | `input::read_input_from` checks **2,000 characters** and **8,192 bytes** on the raw UTF-8 file before screening. |

[Prompt limit](../../rust/crates/zodchi-core/src/job.rs#L23) · [Material limits](../../rust/crates/zodchi-flow-design-brief/src/design_material.rs#L150) · [Reply validation](../../rust/crates/zodchi-flow/src/input.rs#L12) · [Limit fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_design_brief_02.rs#L124)

## Evidence, owner decisions and restart

- In `flow-design-brief-decision`, the claim that clamp returns its input cites `repo1/src/math.mjs` line 1, `export const clamp = (x, lo, hi) => x;`. `retain_verified_facts` checks the verbatim excerpt against that visible line, saves the full trimmed line and records rejected citation positions and reasons. `flow-design-brief-unsafe-evidence` covers a mismatched quote, an explicit owner choice to continue with the gap and a blocked review that prevents publication. [Pinned fixture text](../../rust/crates/zodchi-e2e/src/flow_world.rs#L10) · [Claim fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_design_brief_02.rs#L599) · [Citation validation](../../rust/crates/zodchi-flow-design-brief/src/design_material.rs#L615) · [Refusal fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_design_brief_02.rs#L474)
- `flow-design-brief-large-source` expects a wait at `facts 1` when the planned source is oversized and no readable material remains. The question names the alias and asks for `zodchi flow reply <run-id> --file <extract.txt>`. Resume with `zodchi flow design-brief --resume <run-id>` to use the screened extract as `owner-source.md`. With only verified context facts, `repository evidence` waits for `Continue anyway`, `Add sources` or `Stop` before drafting. The fixture checks those choices through `zodchi flow status <run-id>`. [Source selection and wait](../../rust/crates/zodchi-flow-design-brief/src/design_brief.rs#L851) · [Large-source fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_design_brief_01.rs#L707)
- In `flow-design-brief-decision`, exit `2` and `status: "waiting"` expose `question`, `ownerDecisions` and the draft path when available. A default must match a displayed option. Reply with `--file <answer.txt>` and optionally `--answered 1,3` or `--answered all`, then resume. The scripted review requests a fix, then approves with a nit. The durable `review clarifications` step asks the owner to accept or stop. The fixture expects no publication if the owner chooses `Stop`. [Owner wait](../../rust/crates/zodchi-flow-design-brief/src/design_brief.rs#L724) · [Reply handling](../../rust/crates/zodchi-flow/src/input.rs#L181) · [Decision fixture](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_design_brief_02.rs#L182)
- After acceptance and the fixture cut at `publish design brief`, resume uses completed steps and recognizes the digest of the existing output. The fixture expects six scripted turns in total through recovery, exit `0`, `approved: true` and one accepted fact. `save_result` retains `candidate.md` and returns `verdict`, `candidate`, `review`, `reviewedSha256`, fact counts and the approved `path`. The fixture compares the published Markdown, including its single ownership marker, and file SHA-256 with the reviewed result. [Publication and result](../../rust/crates/zodchi-flow-design-brief/src/design_brief.rs#L1435) · [Restart assertions](../../rust/crates/zodchi-e2e/src/scenarios/port_flow_design_brief_02.rs#L338)

Update the argument guide with the eight-question cap, the exact assembled byte cap and the reply byte cap alongside its character cap. Also document the context-only owner gate, which can apply after an extract provides a valid citation. These are documentation corrections to the current implementation.

## Windows execution

| Scenario | CLI commands | Passed assertions |
|---|---:|---:|
| `flow-design-brief-screened-evidence` | 8 | 30 |
| `flow-design-brief-stopped-reply` | 8 | 11 |
| `flow-design-brief-decision` | 11 | 28 |

Run these IDs with `zodchi-e2e --bin-dir <dir> --out <dir> <scenario>` to reproduce the receipts. Each count covers one successful scenario execution. The recorded command traces have no separate slot-wait timing. [Native runner](../../rust/crates/zodchi-e2e/src/main.rs)
