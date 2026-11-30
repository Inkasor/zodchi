# Rewriting a service with a differential oracle

Use this workflow to establish what a rewrite must preserve and to record the evidence for accepting it. The [comparison prototype](../scripts/e2e/fixtures/oracle-compare.mjs) defines the field-level rules. The [Rust e2e port plan](e2e-rust-port-plan.md) shows how the same approach applies to a test harness.

## Acceptance workflow for 1.0.9

1. **Inventory the old boundary before editing.** Record the source revision and each public entry point and caller. Map each route, command, or exported operation to its inputs, defaults, normal results, failures, ordering and side effects. Include durable writes, outgoing calls, jobs, files and cleanup or retry behavior where observable. Name the scenarios and assertions that prove each item, the supported platforms, and any coverage gaps. Have the owner review and pin this inventory and the workload for the performance comparison before implementation.
2. **Keep the public entry and its side effects stable.** Reach the replacement through the same entry point and use old fixtures and existing data where they affect caller behavior. Keep the invocation, response and error contract, side effects and their order as recorded. Record the new inventory at the candidate revision and reconcile it with the old one item by item. Each change to the boundary or coverage needs an explicit owner disposition.
3. **Run an independent oracle.** Pin the old executable or source revision, adapters, fixture bytes, coverage manifest, comparator and accepted expectations outside the port author's change. Give the two engines separate writable copies of one seed, separate profiles and call logs, and identical fake dependencies. Capture each response and its required effects at the same observation points. The owner reviews the assertion mapping and negative controls, including a changed observation and an omitted assertion. A pin identifies the inputs. The protected review path controls who may change them.
4. **Bound fixes and record the disposition.** Agree a fix-attempt limit before the first run. Start with two attempts unless the owner specifies a different bound. For each attempt record the first divergent scenario, step and field, the correction and the replay receipt. At the limit, stop patching and give the owner the reproducer and raw differences to decide whether to defer or revert the rewrite, approve a specific behavior change, or authorize a further bounded iteration. A blocked run or matching lane failures leave parity unverified.
5. **Record parity and approved changes.** Keep both raw receipts, the invocation, date, platform, oracle and candidate pins, fixture and executable hashes, case and assertion coverage, and gate result. Record each accepted difference as one expectation for the named scenario, step, exact path, old and new values and presence flags. Attach its rationale, approver and review condition. Require each expectation to match exactly once and every applicable case to complete. Missing observations, malformed effects, binding violations, unused expectations and unapproved differences fail acceptance. Record platform exclusions and uncovered cases in the owner's decision.
6. **Apply the Rust quality checks.** Use safe Rust and add `#![forbid(unsafe_code)]` at each crate root with no justified unsafe boundary. Document the safety invariant and justification for any boundary the owner approves. Run Clippy on the affected targets and supported feature sets with warnings denied. For the workspace defaults, use `cargo clippy --locked --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings`. Where the rewrite implements a rule table, add property-based tests for applicable invariants such as coverage, precedence, mutual exclusion and fallback behavior. Retain the scenario examples and independent oracle for externally observable behavior.

## Performance comparison gate

Compare equivalent work only after the pair passes the behavior gate. Before measuring, agree on the workload, the resource measures and any workload-specific budget with the owner. Record the observed differences and the owner's performance disposition before accepting the rewrite. If required evidence is missing, or a result exceeds the agreed budget, leave the performance gate open for the owner. Keep each raw reading and any failure. A single pilot does not establish whole-suite or production performance.

### Reproduce the Node and Rust harness pilot

Use a disposable checkout with the [manifest's pinned Node commit](../scripts/e2e/oracle/manifest.json) available locally. Use a prebuilt directory from the same candidate revision and profile with the binaries from `zodchi-cli`, `zodchi-server` and `zodchi-e2e` (`--bins`). The example uses `rust/target/flow-check`. Run from the candidate checkout on a quiet host with Node and Git on `PATH`.

```text
node scripts/e2e/benchmark-pair.mjs --bin-dir rust/target/flow-check --iterations 3 --host-load "idle before launch"
```

Set `--host-load` to what you observed. Use `--cache-state` to describe deliberate cache preparation. The default is `uncontrolled`. The receipt distinguishes the first pair and repeats and reverses lane order on even iterations. The script leaves caches under host control. Label a run cold or warmed only when the preparation applies to both lanes, and keep those readings separate. Keep the host, load, profile, inputs and iteration count comparable across runs.

The [measurement entry point](../scripts/e2e/benchmark-pair.mjs) uses the existing paired runner's pin selection, isolated profiles and comparator. Each lane initializes a fresh Git repo and exercises the same 24 local `wait` commands against the same candidate CLI bytes. The fixture covers missing keys in a local job list and starts no gateway or model provider. The script uses local Git objects and prebuilt binaries, runs one to ten serial pairs and sets a 60-second deadline on each harness launch. Run in a disposable environment because the deadline kills the direct harness, and a child already launched may briefly outlive it.

Keep `.agent-tmp/benchmark-pair-*/benchmark.json`, both raw traces and the harness logs together. A successful comparison removes its temporary checkout, per-lane homes and staged binaries. A failed comparison retains its scratch directories for diagnosis. The report includes the command and working directory, source pins, SHA-256 fingerprints, elapsed wall time per harness launch, actual exit status or signal, trace verdict, host details and recorded command count. Lane time includes harness startup and fixture work. Checkout setup, builds, hashes and comparison occur outside lane time. A failing lane or comparator leaves the run failed and its readings unsuitable for a speed comparison. The expected individual `wait` exits are checked by the comparator.

On Linux, the sampler attempts a live procfs snapshot every 50 ms. Peak sampled RSS is the largest sum of resident memory for the harness and descendants visible in a snapshot. Peak sampled active processes is the largest visible concurrent count, including the harness. Shared pages can be counted more than once, and short-lived, reparented, inaccessible or detached processes can be missed. These are sampled maxima with collection overhead. A full child process tree measurement requires OS accounting that includes short-lived descendants and defines how memory is aggregated. When sampling is unsupported or no usable snapshot is captured, the OS metrics are `null` with a reason. The trace's recorded command count is available from the harness and measures recorded operations only.

The release lead records the actual observation alongside the acceptance decision using the receipt path, source pins, profile, host and load, cache preparation, pair count, parity result, raw timing and resource readings, and the owner's disposition.

### Windows pilot in 1.0.9

The pilot ran `gateway-wait-keys-first-missing` on Windows x64 with Node 24.19.0. The historical Node harness came from `dd1cee50`, and the native executables and benchmark came from `125c943` in the `flow-check` profile. Each lane recorded 25 commands, and both iterations passed the paired comparison.

| Iteration | Order | Node harness | Rust harness |
| --- | --- | ---: | ---: |
| First | Node, then Rust | 2.75 s | 2.79 s |
| Repeat | Rust, then Node | 8.57 s | 4.13 s |

Other verification ran on the same host and cache state was uncontrolled. The Windows sampler did not report peak memory or process counts. These two observations describe this scenario under that load.

## Why

An earlier rewrite was declared equal after 361 scenarios and 0 differences. That run compared responses and start-up rows only. An independent architecture review found four holes in it, and the design below closes them:

- F1, isolation: each engine must run on its own store, fake state and call log from one versioned seed, so one engine can not feed the other and no request can leave the machine.
- F2, field-scoped binding: an opaque value (an id) is neutralized only at a location the scenario declares, never by "any string that looks like the id", because that hides a real difference.
- F3, differences as executable expectations: an accepted difference is a record that matches one step, one path, one old value and one new value, not a prose note or a pattern.
- F4, a protected coverage manifest: what must be compared is a list the port author does not edit.

F5 (switch and rollback) and F6 (traffic capture) are not part of this feature.

## What lives where

| Piece | Lives in zodchi | Lives in each service |
| --- | --- | --- |
| Comparison module (`compare.mjs`) | now (package 1) | |
| File loading, hashes, scenario selection | package 2 | |
| Runner, report, gate rules, fake server, CLI | package 3 | |
| Workflow that drives a rewrite | package 4 | |
| Adapter (starts an engine, resets it, projects effects) | | yes |
| Seed and fixtures | | yes |
| Scenarios and the coverage manifest | | yes |
| Effect projections (rows, outgoing calls, pending jobs) | | yes |
| Expectations, each with its approver | | yes |

## The contract of `compare.mjs`

The module is pure: it imports nothing, reads no file, starts no process and makes no request.

### The view

A step view is `{ response: { status, headers, body }, effects: { rows, calls, jobs } }`. `headers` holds only the lower-case names the adapter allows. `body` is the parsed JSON when the content type contains `json` (the text if parsing fails), the text otherwise, and `null` when empty. `rows` is `{ table: [row] }`, `jobs` the pending jobs, `calls` the outgoing calls made during this step only. A view is JSON data until `normalizeView` puts bound references into it.

### Paths

A path is the unit of every approval, so it is unambiguous. It is text: segments joined by `.`; a key may be followed by any number of `[n]` (a canonical non-negative integer) or `[*]` suffixes, and a path may start with a suffix. In a key a backslash escapes the next character, and `.`, `[`, `]` and the backslash must be escaped. So the key `a.b` is written `a\.b`, the key `a[0]` is `a\[0\]`, the key `0` is `0` and the array index 0 is `[0]`. The empty text is the root. `parsePath` returns typed segments (`{ key }`, `{ index }`, `{ any: true }`), `formatPath` returns the one canonical text, and two different segment lists never give the same text. A key that is the empty string has no text: `formatPath` and so `diffViews` throw on it, which is a refusal, not a silent merge. `readPaths` expands `[*]`, reads only own properties of plain objects and elements of arrays, and gives nothing for a path that does not exist.

### Binding at declared locations

A step may declare `bind` and `refs`:

- `bind` is `{ NAME: { at, pattern, unique? } }`. `at` is a concrete path starting with `response` or `effects`. The value there must be a string (else `bind-missing`) that matches the pattern as a full-string regular expression (else `bind-pattern`). A name bound already is `bind-rebound`. Unless `unique` is `false` the value must differ from every value bound earlier in the sequence under any name (else `bind-not-unique`). A bind with a violation stores nothing and leaves the raw value in place. A valid bind records the engine's value in the state and replaces the value with a bound reference.
- `refs` is `[{ at, to, template?, persist? }]`: at this location the contract requires the value bound under `to`. The expected text is the `template` (default `{value}`, which must contain `{value}` exactly once, else `ref-template`) with `{value}` replaced by the bound value. The location may use `[*]`; zero matches is `ref-missing`, an unbound `to` is `ref-unbound`, and each matched value must be EQUAL to the expected text (else `ref-mismatch`; never "contains"). An id field uses the default template; a composite field such as a `Location` header declares one, for example `/notes/{value}`.
- `persist: true` applies the same ref in every later step of the sequence, because cumulative effects repeat an earlier row. A persisted ref that matches nothing in a later step is a `ref-missing` violation, so a scenario that removes the row simply does not persist that ref.

Why nothing else is replaced: a string that equals or contains a bound value at an undeclared location is a fact about the service, and an old-engine id there against a new-engine id there IS a difference. A value that merely looks like an id is not replaced either. A bound reference is a private value, not a string and not a plain object; two references are equal when name and template are equal, and the display text `<bound:NAME>` is never read by a comparison, so a literal string with that text is a difference against a real reference. `normalizeView` works on a deep copy, mutates only the state, and returns `{ view, violations }`.

`substitute(request, bound)` replaces `{{NAME}}` in the path, every header value and every body string (never in keys), throws on an unbound name, leaves text that is not of the name grammar alone, and does not scan replaced text again.

### Differences

`diffViews(oldView, newView)` returns `[{ path, old, new, oldAbsent, newAbsent }]` in a fixed order (keys in code-point order, indices ascending). Key order never matters, array order always does. Arrays of different length are one diff at the array path holding both arrays. A key missing on one side has the flag `true` and the value `null` on that side, so a present `null`, a present `{ "$absent": true }` and an absent key are three different things. A literal key `a.b` and a nested `a` then `b` give diffs at different canonical paths.

### Expectations

`createTracker(expectations, scenario)` returns `{ apply(diffs, step), unused() }`. An expectation is `{ id, scenario, step, at, old, new, oldAbsent?, newAbsent? }`. A diff is approved only by an expectation of this scenario whose step equals the step, whose canonical `at` equals the diff's path, whose presence flags equal the diff's and whose `old` and `new` deep-equal the diff's values. A parent path never approves a child diff and a child never a parent. An expectation approves at most one diff, and approves one step only: a cumulative effect that repeats in a later step needs its own expectation there, or the repeat is a mismatch. `apply` is called once per step with all diffs of the step, without deduplication or a cap; a second call for the same step throws. `unused()` lists the expectations that approved nothing, an expectation of a step never applied included.

### The display never decides

`summarizeDiffs(diffs, cap = 50)` drops repeats and cuts the list for DISPLAY only. The verdict of a sequence (any unapproved diff, any violation, any unused expectation) is computed from the full output of `apply`, with `unapproved(diffs)`, never from a displayed list. An approved and an unapproved diff with the same path and values are never merged.

### `targetUrl`

`targetUrl(baseUrl, path)` is called after `substitute` and before any request. The base must be exactly an origin written as `http://127.0.0.1:<port>` (port 1 to 65535, no path, query, fragment or user info; a trailing slash is allowed). The path must start with one `/` and not `//`. The result is the URL built from them, and the function throws unless its protocol, host and port equal the base's; this catches the backslash form, an absolute URL and a scheme-relative one. The runner of package 3 keeps redirects manual and never follows one to another origin.

### `validateEffects`

`validateEffects(effects, seenCalls)` returns `null` for a well-formed projection and the fixed text `effects malformed` otherwise. Well formed: a plain object with exactly `rows`, `calls` and `jobs`; `rows` a plain object whose values are arrays of plain objects; `calls` an array of plain objects with at least `seenCalls` entries; `jobs` an array of plain objects; every value anywhere JSON data (string, finite number, boolean, `null`, array, plain object). A cycle, an `undefined`, a function, `NaN`, a bigint or a symbol is malformed, and the function never throws and never hangs. A projection malformed for both engines is still malformed for each: equal garbage is not equal behavior.

## Constraints on the later packages

- `approver` is free text naming a role, with no expiry and a free-text review condition. It is a record, not proof. A hash pin only shows which bytes CI used. Until the service names one role that alone may change the accepted pin, through a review outside the port author's control, the approvals are not an approval gate, and the docs of package 2 must say so.
- The reusable CLI lives in `plugins/claude-code/domains/web-apps/scripts/`, in the web-apps plugin. Before its invocation is published as a service CI contract, package 3 or later must prove that an installed copy finds the CLI of the matching revision.
- A service's CI runs the CLI from a zodchi checkout pinned to an exact commit; the commit and the CLI call stay in one CI step.
- A service keeps its oracle files in an `oracle/` folder of its own repository, relocatable as a unit. A separate repository is promised only after adapter and fixture resolution is checked too.

## Original oracle package plan

1. Package 1 (this one): `compare.mjs` and one in-memory scenario of the e2e suite.
2. Package 2: file loading and the file formats (scenario, manifest, expectations), hashes and scenario selection.
3. Package 3: runner, report, CLI, fake server and a synthetic example service with a planted bug.
4. Package 4: the workflow that inventories a service's contract, drafts the manifest and the harness, and gates each port on the oracle.
5. Package 5: switch and rollback rehearsal, and measured latency and memory budgets, apart from the exact comparison.

Version 1 does not do generators, traffic capture, engines of other languages beyond the Node adapter, several route groups in one report beyond a list of groups, numeric opaque values (only strings are bound), a time-tolerance rule, or a selection of the affected group computed from changed files. It does not verify the identity of an approver.
