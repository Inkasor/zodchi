# Waves: coordinating dependent packages

Status: 1.0.8 implementation and wave tail work. Sources: a source audit of Stably AI's Orca orchestration layer (task graph, supervision, messaging, parallelism, egress, sandbox), Matt Pocock's skills `to-tickets`, `implement-spec`, `chief-of-staff` and `software-factory` (1.3.2), and two independent expert opinions (Astra 6.2 high, Fable 5.2 high) on 2026-11-28.

## Why

Large work runs as several `code-package` runs. Today the lead keeps the dependencies in its head, launches packages, waits with `flow wait`, applies candidates in a sensible order, serializes packages that share a file, and finds at the end that packages approved one by one do not compile together. The lead's background watcher can die without anyone noticing.

## Principles

1. **Done is proven by the program, never reported by a model.** A dependency is satisfied when its candidate is integrated on the wave's integration ref and the integration check passed on that exact tree. A worker's "done" (Orca) or a closed ticket (trackers) is not evidence.
2. **Status is derived, not stored.** `derive(plan, journals) -> state` is a pure function over the wave journal and the package journals. No status column that a command can set to anything (Orca's task status is all-to-all).
3. **No database, no daemon.** The wave is a journaled run like any other: an editable plan file, a wave journal for the wave's own decisions (launch, integrate, escalation, answer, plan revision), and the package journals for package outcomes. A killed process loses nothing; `flow wave resume` reconciles.
4. **Failure propagates.** A failed, closed or unknown dependency marks its dependents `blocked-by(<id>)` with one escalation per root cause (Orca leaves them pending forever).
5. **Budgets never reset.** Each plan node has an infrastructure budget (process lost, start failed) and a work budget (round limit, not converging, red integration, stall). `flow wave retry <node> --reason` adds to the budget and keeps the count.
6. **Unknown effects are never repeated automatically.** Probeable effects (a commit, a ref move, a file write) are checked by the engine and settled without a retry; opaque ones go to the owner.
7. **The lead plans; the owner decides exceptions.** The lead writes the plan, briefs and scope changes. The owner decides unknown effects, extra files and landing. Lead and owner share one OS user, so an owner decision is a record unless it is confirmed in an interactive terminal (`owner-only` questions).

## Data

**Plan** (`wave.json`, reviewable in Git):

```json
{ "label": "billing", "repo": "/abs/app", "maxParallel": 2,
  "check": ["cargo check --workspace --locked"],
  "derived": ["rust/Cargo.lock"],
  "packages": [
    { "id": "engine", "args": "packages/engine.json" },
    { "id": "stripe", "args": "packages/stripe.json", "after": ["engine"] },
    { "id": "registry", "args": "packages/registry.json", "after": ["engine", "stripe"] } ] }
```

At start the wave freezes the resolved inputs (plan, each brief and args file, their digests, repository, target ref, base commit) into the wave journal.

**Node states (derived):** `pending`, `ready`, `running`, `waiting`, `held`, `approved`, `integrating`, `integrated`, `rework`, `failed`, `blocked-by`, `broken` and `skipped`.

**Attempts:** a node's attempts are package runs, linked in the wave journal by a stable `(wave, node, attempt)` key written as an intent before the launch, so a cut between intent and launch finds the run instead of starting a second one.

## Integration

Approved candidates go through the private integration ref `refs/zodchi/integration/<wave>` one at a time (`flow integrate`, 1.0.8 I1): overlay on the tip, run the wave's `check` on the exact tree through the check slot, move the ref by compare-and-swap only when green. A red integration blames the last candidate, which gets a rework round with the check output; dependents wait. Dependents start from a green tip that contains their dependencies. Files listed as `derived` (lockfiles) are not claimed by packages; the integration step regenerates them.

The wave ends with a full check and an independent `branch-review` of the integration tip against the base, then `flow land` fast-forwards the target branch, only if the target did not move (otherwise integrate the new target first).

An interrupted integration resumes from its persisted intent. The checked receipt must match the candidate commit's tree and parent before the compare-and-swap; an already moved ref is accepted only at that commit. A settled final failure can be retried with `wave retry <id> --final`, followed by `wave resume <id> --detach`. This journals a new final attempt at the same tip and runs verification and review again; an unknown review must first be inspected.

While an integration is open, its node in `wave status` shows `integrationStartedAt` from the integration intent and `checkTimeoutMin`, the frozen per-command check limit (60 minutes by default). An integration runs synchronously: continuations already observed in a reconciler pass are dispatched before it starts, while answers recorded during that integration are observed after it returns.

For a change to the tip, use `wave amend <id> --args <file>` after a settled final failure, then resume. The wave snapshots the fix arguments and brief and starts a numbered generation based on the current checked tip, retaining its integrated dependencies. The amendment event records the screened first paragraph of the brief's Goal section as its reason, bounded like an owner answer; old events without a reason retain a placeholder in the final review brief. It starts the isolated fix package on that tip and integrates its approved result on the new generation's ref using the normal checks and node budgets. The changed tip must pass final verification and branch review before landing. A fix node can be inspected, retried or skipped using the normal node commands; retries consume its work budget.

Three settled final reviews that do not approve stop ordinary final retries and amendments across all generations. The owner may use `wave amend <id> --args <file.json> --expert` once at that limit, choosing the stronger writer through `models.hardWriter`; the expert amendment uses `kind: "analysis"` and has one final review. A moved target starts a new integration and final verification, but does not grant another review at the limit, even when the previous tip was approved. Below the limit the new tip is reviewed as usual. At the limit the owner can request the unused expert amendment or, when verification passed, use `wave accept <id> --reason <text>`. Acceptance is also available after a settled non-approving review with passing verification. It records the owner's reason and open important findings; when the retargeted tip has no review, its review ID is null and findings are marked unreadable. The accepted tip can then be landed and is never described as approved. Failed verification and an unknown review cannot be accepted.

### Local branch queue

`zodchi flow integrate --enqueue <run-id> --onto refs/heads/<branch>` adds an approved package to the local branch FIFO. `zodchi flow integrate --drain refs/heads/<branch>` checks the next package on the private epoch ref using the policy at the recorded target base. Inspect the queue with `zodchi flow integrate --queue-status refs/heads/<branch>`.

From the clean checkout of the target branch, run:

```text
zodchi flow land <queue-ref> --onto refs/heads/<branch> --tip <green-commit>
```

Use `queue.batch.reference` and `tip` from the drain or queue status result. The command checks the epoch ref, exact commit and check receipts against the policy at `queue.batch.base`. The target must still be at that base. A queued tail or a settled red or conflict hold can follow the green prefix. An unresolved check or private ref update blocks publication until it is reconciled.

Landing records an intent before running `git merge --ff-only`. That invocation uses its own Git hooks directory to verify the original target tip during the ref transaction and writes a unique reflog action. If interrupted, repeat the exact command. A clean target at the base can still fast-forward. A target already at the green tip needs the matching reflog entry before the command records success. If Git stopped with a dirty checkout or the branch moved independently, inspect the checkout and ref history before proceeding.

Publication saves the receipt and removes the checked prefix in one queue update. The remaining packages keep their positions relative to one another, including arrivals before publication finishes. The next epoch uses the landed tip as its base and carries forward any settled hold and its check evidence. Use the existing `integrate --skip` or `integrate --replace` owner commands for those holds. The queue retains both owner decisions and landing receipts. An exact retry of a completed landing returns the recorded result while the target is still at that commit.

## Program-enforced rules

- the plan is acyclic; every `args` exists and names the wave's repository; every package is `isolated: true`;
- packages that may run at the same time have disjoint files (prefix-aware); an overlap needs an `after` edge or a `derived` entry; a file held by an outside claim makes the node `held`, with the holder named, not failed;
- one open attempt per node ("what stops two runs doing the same work");
- at most `maxParallel` nodes running (default 2 on a 16 GB machine); checks keep the machine-wide slot;
- integration one candidate at a time, in an order consistent with the graph;
- `land` only after approval of the same tip or its recorded acceptance by the owner.

## Supervision and escalation

- Package runs are independent processes, not children of the wave process. The wave process is a reconciler: kill it, `flow wave resume` picks up.
- Signals: process identity, age of the last journal event by phase, writer diff hash (no change over K continuations = stall), review findings trend (1.0.8 H1). Stalls are notices; hard budgets stop a run at an effect boundary in a resumable state.
- `flow wave wait <id>` is a replaceable observer; it returns exit 2 when the wave needs the lead, 3 on timeout, and 0 when finished. Status reports escalation details; unrelated nodes keep running where possible.
- A node's work budget allows two charged attempts after the first. Retry records a new attempt and does not reset that count; skip abandons a node and blocks its dependents.
- A waiting node holds its claim but no model session, slot or process.
- After an owner answers or grants a package decision, the reconciler resumes the ready package without charging its work or infrastructure budget. The resume intent records `reason: "answered"` and the package answer sequence; a dispatch marker prevents a lost response from being repeated blindly. If the launched worker is subsequently lost without a new state event, normal interruption and infrastructure budget rules apply. If the reconciler is stopped before dispatch, `wave status` reports an `answered` escalation with the detached wave resume command.

## What we do not take

From Orca: worker self-reported success, an all-to-all status table, silent dependents after a failure, a bypassable circuit breaker, gates any coordinator can resolve without a record, a shared default worktree, full-access agents and a readable owner token, telemetry. From Matt Pocock's skills: a merger agent (the engine overlays), the tracker as the source of state (tickets are an input to the plan), autonomous triggers before the local wave is reliable.

What we take: from Orca the separation of the graph from attempts, compare-and-set transitions, proven versus uncertain liveness, first-answer-wins questions; from Matt Pocock vertical slices, prefactoring first, expand–migrate–contract, `Blocked by` as plan input, a final review, brakes and loop limits, and the question "what stops two runs doing the same work" as a plan check.

## Commands

`zodchi flow wave validate <plan>`, `wave run <plan> [--detach]`, `wave resume <id> [--detach]`, `wave status <id> [--json]`, `wave wait <id> [--timeout-min <minutes>]`, `wave retry <id> <node> --reason <text>`, `wave retry <id> --final`, `wave amend <id> --args <file>`, `wave amend <id> --args <file.json> --expert`, `wave accept <id> --reason <text>`, `wave skip <id> <node> --reason <text>`, and `wave land <id>`.

Wave validation and run startup check claimed files against the package input gate at the wave base, reporting refused locations without their contents; reviewed exceptions may be listed in `allowInputLines`. A line introduced by an earlier package cannot be known at validation and is checked when the later package launches.

## Build order in 1.0.8

1. Done in wave 1: review ledger and not-converging stop (H1), `flow attention` (A1), integration ref with `integrate`/`land` (I1), `zodchi expert` (E1).
2. W1: plan format, `validate` (cycles, disjointness, args), `derive` with property tests on recorded journals.
3. W2: `run`/`resume`/`status`/`wait` with launch intents, `maxParallel`, claim holding, failure propagation, budgets.
4. W3: integration of approved nodes through I1, rework on red, final review and `land`; owner retry and skip.
