# Verification

How `code-package` decides that a change works, and how a repository tells it
what matters. Running the real thing matters more than tests, one reviewer
with a written focus beats stacked reviewers, and a change must not edit the
checks that judge it.

## What the workflow does

The activity log in `code-package` and `design-brief` names the model doing
each task, its effort, the package label and the brief title when available.
The line before a gateway call includes its job key. A review line gives
the round limit, followed by the verdict and the number of blocking findings.
Checks report pass or fail. A design brief starts with its label and gains
its title after the writer produces the draft.

In these two workflows the first gateway step submits the job, or waits on its
recorded key after a resume. That command waits at most nine minutes. If the job
is still live, the step returns `pending`. Each follow-up wait has its own step,
such as `write export wait 1`, and uses the same key.
Its log entry gives the status and up to three public progress lines or recent
action types. A job without a progress file or actions reports its status alone.
The original step label remains the one to use with `args.rerun`.

In agent mode, the workflow waits for each Codex writer job to reach a final
status before handing its changes to another writer or to checks. A timeout
or a successful `more` answer allows up to `args.continuations` extra jobs
per writing step (default 2, or 0 to stop at the first handoff). Every work
job keeps its thread. The next job uses a new key and resumes the previous
job's thread. If a timeout left no thread ID, it starts from the uncommitted
checkout and the previous prompt. The workflow combines the changed files
reported by all turns. A `question` or a `more` answer containing questions
goes to the lead. At the continuation limit the claim is marked `awaiting`.
`stoppedAt` names the last job and `next` gives the write step and attempt
for `args.rerun`. Raising `args.continuations` also lets the run continue.
An `unknown` outcome waits for a human decision.

Every code-package writer, including the tool-free expert and any repair or continuation, must hand off without
building or running tests. Flow runs the package's declared checks after handoff. For wave packages, the lead runs
end-to-end verification after integration. A project can pin `writerBlockedTools` to intercept named tools through
the local agent writer's PATH, including PATH inherited by child processes. Hosts and executors without native guard
support report rule-only enforcement. When supported guard preparation fails, Flow stops before the writer turn.
Denials appear in the run journal and in `zodchi flow status <id>`. See [Flow verification policy](flow.md#check-command-environment).

On Windows, `0xC0000142` (`3221225794` or `-1073741502`) is
`STATUS_DLL_INIT_FAILED`. It records a process initialization failure.
An `EPERM` when creating a test fixture link indicates an unavailable prerequisite.
Work roles record the command and exit code and leave the affected checks
unverified. The project runner provides authoritative verification on the candidate tree.
For a standalone `mode: work` job, the lead runs the declared verification on the
candidate. Directly observed Windows initialization failures appear in `actions.json`
and in the job's `actions.startupFailures` count.

The Zodchi E2E runner reports a Windows startup failure as `BLOCKED` and stops
that suite. It reports a denied fixture link as `BLOCKED` for the affected scenario.
Return code 2 records incomplete verification. A recorded test failure still returns 1.

1. **Cheap checks first, then the slow run.** After each write the runner
   runs `args.checks` (build, lint, fast tests), then the slow run of the
   real program: the commands in `args.verify`, else the repository's skill
   `.claude/skills/verify/SKILL.md`. A failure caused by the code goes back
   to the writer. The runner reports each command, its exit code and the path
   of its log or trace (`verification.evidence`). The caller prepares the
   [interpreter and dependencies](flow.md#check-command-environment) used by these commands.
2. **What verified it.** `verifiedBy` is `args.verify`, `verify skill` or
   `checks`, the slowest of these that ran and passed. When none exists, it
   is `none` and the result says "not verified by running".
3. **Protected checks.** After each write the workflow compares the package
   diff with the base commit. A change to, or deletion of, an existing file
   under `test/`, `tests/`, `e2e/` or `.claude/skills/verify/`, of
   `REVIEW.md`, or of a path in `args.protect` stops the package before review
   with the list (`protectedChanged`), unless `args.allowCheckChanges` lists
   those paths (`checkChanges`). New files are allowed. The writer is told this
   rule up front.
4. **REVIEW.md from the base commit.** The review request carries `REVIEW.md`
   as of the base commit (`git show <base>:REVIEW.md`, attached as
   `REVIEW.base.md`, never dropped for size), so the package cannot change
   what judges it. When the base has none, the review prompt says so.
5. **Severities.** Findings are `important` (blocks), `nit` (does not block)
   or `pre-existing` (was there before the change; does not block). Older
   words are read as `blocking` = `important`, `should_fix` and `note` =
   `nit`. Only `important` findings block approval and count against the
   stop rule; the package `verdict` follows that rule, and the reviewer's own
   word stays in `rounds[].review.verdict`.
6. **A stamp on every commit.** Each round's commit message ends with
   `Verified: <how>`, for example
   `Verified: args.verify exit 0`, or `Verified: none`.
   `git log --grep "Verified: none"` lists the commits nothing ran.
7. **Flaky checks.** Neither the writer nor the runner may skip a check, add
   a sleep or repeatedly run it until it passes. Flow retries a timed-out check once.
   A check that fails without a cause
   in the change is reported as flaky with its log, and the package stops;
   deleting a flaky test is the lead's decision (`args.allowCheckChanges`).

## Committed verification levels for code-package

A project's `.zodchi/verify.json` can set `projectLevel` to `prototype`, `working`,
`production` or `enterprise`. A brief may state `Level: <name>`; the reviewer applies
the must-fix rule for the level Flow supplies, falling back to the brief's level when
Flow supplies none. For a managed package, Flow checks the starting tree before
the first writer turn, so a broken base is reported separately from the writer's changes.

In this repository, `packageSelection` maps changed paths to Cargo packages and their
workspace dependents. The package rounds run the configured checks and selected
pre-review lint and library unit tests. Heavy integration suites and full workspace
verification run in CI before release. The policy's `package`, `preReview`, `integration`
and `release` levels specify the commands and their coverage.

By default, checks use one Git-reconciled checkout and Cargo target per repository,
with one round at a time there. Eligible checks can use policy-enabled dedicated
lanes with separate checkouts and caches; see the [check-slot guidance](flow.md).
`ZODCHI_CHECK_SLOTS` limits concurrent rounds. Each round gets a short temporary folder; leftovers are measured and
removed. Status reports the round's CPU and write accounting when available.

A repository can opt in by committing a `levels` object in `.zodchi/verify.json`.
The trusted base selects the mode. A package started from a retained candidate
requires the same policy blob in its seed. Flow pins the mode, base, seed and
blob and requires the committed policy and saved plan when resuming. It reads
commands from Git objects, so working-tree edits and policy edits in the
candidate cannot select their own commands. Changes to the policy file still
require the usual protected-path approval.

```json
{
  "tools": ["node", "cargo"],
  "writerBlockedTools": ["cargo", "rustc"],
  "levels": {
    "version": 1,
    "package": ["node --check scripts/e2e.mjs"],
    "integration": {
      "areas": [
        {
          "paths": ["rust/crates/example/", "scripts/e2e/scenarios/example.mjs"],
          "cargo": ["example"],
          "e2e": ["example-flow"],
          "commands": ["cargo test --manifest-path rust/Cargo.toml -p example", "node scripts/e2e.mjs example-flow"]
        }
      ],
      "fallback": {
        "cargo": [],
        "e2e": ["example-smoke"],
        "commands": ["node scripts/e2e.mjs example-smoke"]
      }
    },
    "release": { "run": "local", "commands": ["npm run verify:release"] }
  }
}
```

- `package` is a nonempty command array. Maintainers declare
  the commands appropriate for package checks. The engine runs the declared commands and
  keeps the existing writer no-build rule and configured native tool denial.
  Existing `tools`, `cache`, `env`, `writerEnv` and `writerBlockedTools` still apply.
- `integration.areas` is an ordered list. Each area matches exact,
  case-sensitive Git paths or directory prefixes ending in `/`. Each coverage
  entry declares `cargo`, `e2e` and a nonempty `commands` array. At least one of
  `cargo` or `e2e` must contain an ID. Integration commands are explicit in this
  version. The engine records the selected IDs for the integration runner.
- `integration.fallback` has the same coverage fields, with at most eight
  entries per list. It contributes coverage when any changed path is unmapped
  or the diff is empty. Flow combines all matching areas and then the fallback,
  deduplicating each list in order of first occurrence.
- `release` declares `{ "run": "local", "commands": [...] }` with a nonempty
  command array, or `"run": "ci"` with the `github` policy described below.

The candidate plan comes from the Git diff between the target base and actual
candidate tree. Both sides of a rename and the paths of deleted files count.
Before starting checks, the journal records the trust commit, seed, policy
blob, diff endpoints, tree, commands, coverage IDs, and uncovered paths.
Resume and retry use that same selection. A missing or inconsistent plan after
checks have started stops the run. Check fixes and later rounds each get a plan
for their own candidate tree.

Managed packages use `levels.package` in place of legacy `setup`, `checks`,
`verify` and `full`. Command overrides in package args are refused. A solo
package runs its package commands and selected `preReview` checks before review,
then the selected integration commands, and uses the normal commit and review route.
A wave also runs package and selected `preReview` checks; it defers integration and
reports `integrationVerification.status: deferred` with the exact plan and
empty integration receipts. Its `verification.evidence` reports what ran in
the package. With `packageSelection`, Flow selects the always and matching area
checks, then narrows Cargo commands to affected packages; selection can leave no
`preReview` commands to run. Repositories using the legacy manifest and old journal plans
retain their existing behavior. Standalone `zodchi flow verify` without
`--release` continues to use its legacy fields and explicit overrides.

## Verify a release commit

```sh
zodchi flow verify <revision> --release [--repo <dir>] [--detach]
zodchi flow verify --resume <run-id>
```

Flow resolves the revision to a commit and reads `.zodchi/verify.json` from the
commit at the repository's local `refs/remotes/origin/HEAD`. Keep that trusted
default-branch reference current before starting release verification. Flow
requires the reference and a valid `levels` policy and resolves both commits
locally. It takes the release commands, tool requirements, cache paths and
environment from the trusted policy. `--args` and `--only` are unavailable in
release mode.

A local release run executes every `levels.release.commands` entry in order in
an isolated checkout of the selected commit. JSON output includes `runId`,
`verdict`, `commit`, `tree`, `releasePlan`, and `commands`. The plan includes
the trusted policy commit and blob, execution mode and ordered commands for
local mode. Each outcome includes its command, exit code, duration, log path
and note. A passing run exits with code 0 and includes `releaseReceipt`.
Detached starts return a run ID for status and resume.

Flow reuses a passing receipt for the same checkout, release commit and policy
commit and blob. A squash creates a new commit and needs its own verification,
even when Git reports the same tree. An interrupted run keeps its run ID. Flow
uses durable completed outcomes and resumes pending commands when their
checkout is still available. An uncertain command stops the run with code 2.
Inspect its journal and logs, then use `--resume <run-id> --rerun verify` if
repeating the commands is safe. To retry a completed red run, start release
verification again.

For GitHub CI, commit the provider settings inside `levels.release` on the
trusted branch. Use the GitHub REST API's numeric repository and workflow IDs,
the workflow file path, the protected release branch, the exact Actions job
names and the exact step names that run the required work. Declare every
required job or shard and include jobs for all three platforms.

```json
{
  "run": "ci",
  "github": {
    "repository": "example/project",
    "repositoryId": 123456789,
    "workflowId": 98765432,
    "workflowPath": ".github/workflows/release-checks.yml",
    "branch": "main",
    "checks": [
      { "name": "test (windows-latest)", "os": "windows", "runnerLabel": "windows-latest", "steps": ["Full tests"] },
      { "name": "test (ubuntu-latest)", "os": "linux", "runnerLabel": "ubuntu-latest", "steps": ["Full tests"] },
      { "name": "test (macos-latest)", "os": "macos", "runnerLabel": "macos-latest", "steps": ["Full tests"] }
    ]
  }
}
```

`runnerLabel` is the job's GitHub runner label for the declared OS. Hosted
labels begin with `windows-`, `ubuntu-` or `macos-` respectively. A
self-hosted runner can use its Windows, Linux or macOS label. Keep the
workflow and its release branch under the repository's normal review and
branch protection. Configure the workflow to check out the push SHA, run full
verification in each required job and propagate step failures.

After a squash, let the push to the declared branch trigger the workflow on
the final commit. Run `verify <final-sha> --release` from a checkout that
contains the commit. Flow reads GitHub using `gh api` on `github.com`. Use a
GitHub CLI version with `gh api --paginate --slurp` and authentication with
read access to Actions and repository contents. Flow examines the latest
matching push run and its current attempt. It requires the exact SHA and
tree, a successful completed workflow, and successful completed jobs and
steps within the current push attempt.

Pending, red, cancelled, missing or unreadable evidence produces
`verdict: waiting-ci` and exit code 2. Inspect `infra` and `ciEvidence` for
the reason and any available run, job and check IDs and conclusions. After
addressing a failed check, rerun all jobs of the push run in GitHub so the
required jobs appear together in the new attempt. Use
`zodchi flow verify --resume <run-id>` to refresh the same verification.
Existing `{ "run": "ci" }` declarations keep their waiting behavior. After
committing provider settings and updating `origin/HEAD`, start a new release
verification to pin the new policy.

A passing configured CI run emits a version 2 receipt with `ciEvidence`
and an empty command outcome list. Local receipts retain version 1 and
their command outcomes. A release consumer can resolve an engine
`verify::release::Target` and call `require_receipt` with the Flow home and
run ID. The method validates the stored receipt against the pinned target
and durable journal evidence. A completed CI receipt records the provider
attempt observed when Flow issued it.
Ordinary verification, package checks, queue drain, land and local packaging
builds issue no release receipt. Local packaging builds remain available on
their existing entry points.

## Writing REVIEW.md

`REVIEW.md` sits at the root of the repository: what the owner would flag in
a pull request, and what not. One line per rule, each with its reason:

```markdown
# Review focus

Flag:
- A database query inside a loop over request items: the list pages time out (PR 214).
- Money as a float: totals drift by a cent (incident 2026-03).

Do not flag:
- Naming and formatting: the formatter owns them.
- Edge cases of inputs the API layer already rejects.
```

Write what the owner would flag, not general good practice. The "Do not
flag" list matters as much: it stops a review from finding a new hypothetical
case every round. When a review missed a real bug, add a line; remove rules
that never fire.

## Writing a verify skill

`.claude/skills/verify/SKILL.md` tells the runner how to start the app and
drive one real flow: the commands in order and what success looks like. Keep
it fast (one flow, a minute or two), reliable (no sleeps: wait for a port, a
log line or a page element; fixed test data) and evidence-making (each command
writes a log, a browser flow saves a trace or screenshot). It stops what it
started.

```markdown
---
name: verify
description: Start the app on a fresh database and place one order through the browser.
---

1. `npm run build` (exit 0).
2. `npm run start -- --port 4100 > $LOG_DIR/app.log 2>&1 &`; wait until `curl -s localhost:4100/health` prints `ok`.
3. `npx playwright test e2e/order.spec.ts --trace on --output $LOG_DIR/trace` (exit 0).
4. Stop the app.
```

A repository without a skill can pass the same commands as `args.verify`.

## How zodchi itself is verified

Every PR reports the required checks `test (windows-latest)`, `test (macos-latest)` and `test (ubuntu-latest)`
from [the CI workflow](../.github/workflows/ci.yml). Each runs `node scripts/check.mjs` for the repository checks
and publish guard, plus `node scripts/ci-select.test.mjs` for the coverage rules.

- PRs with only documentation, release notes or version bumps finish after the repository checks and coverage
  selection. The selector compares the checked-out PR merge commit with its first parent. For version files it
  checks the contents on both sides, including workspace package versions in the lockfile.
- Code PRs run all locked workspace Rust tests. The gateway binaries and Rust tests share the `dev` profile
  because the Rust integration tests also request binaries in that profile. The cache restores the Cargo registry,
  git dependencies and `rust/target` by runner OS, Rust toolchain and lockfile contents.
- A change in a mapped workflow crate or an e2e scenario file selects the scenarios that cover it. Changes to the
  engine, facade, core, CLI, server, e2e driver or fixtures run the full suite. Unmapped paths also run the full
  suite. Markdown used as workflow or plugin input follows those coverage rules.
- Pushes to `main` and tags, and manual runs, run the full suite on every OS. Feature branches run CI through a pull request.
  Check the full run on the release revision before tagging it. The selector distributes scenarios by recorded duration and assigns browser and acceptance scenarios to dedicated shards.

The Rust harness runs the built binaries with the native gateway and Flow Codex fixtures, including the installer round trip in a
scratch home on full runs. The suite writes one trace per scenario, and CI uploads the shard directories together
as the OS's trace artifact. To run the full suite locally, use `npm run e2e` or the
[verify skill](../.claude/skills/verify/SKILL.md).

Before a release, by hand: `npm run e2e:release -- --disposable` (`scripts/e2e-release.mjs`). A headless Claude Code
session with the plugins of the working tree runs the real `code-package` on a throwaway fixture repository (a `clamp`
function, its check and a smoke command); the review goes through the candidate gateway to the fake Codex with a
scripted approval. It spends model tokens: a cap passed to `claude -p --max-budget-usd` (default 3 USD; the run refuses
to start when the flag is missing or a limit is not a finite positive number), a pinned model, a wall-clock deadline,
only `ANTHROPIC_API_KEY` in an allow-listed environment, no retry.

Where it runs: a dedicated, disposable container or VM with no checkout but the one it runs from, no credential store
mounted and outbound network only to the model service. `--disposable` states that, always (`CI=true` does not count).
Known limit: the harness cannot prove that the machine is disposable; `--disposable` is the operator's word for it. Run it
only where that word is true. The release run moves to `zodchi flow`, which keeps writers without a shell.
The session runs with permissions bypassed, as the user who started the run, so its shell can reach whatever the
container holds; the script cannot limit the network or the file system, which is the container's job. It refuses
when it sees a machine that is not disposable: a credential store in the real home (`.ssh`, `.git-credentials`,
`.netrc`, `.aws`, `.config/gh`, `.codex`, `.zodchi`, a Claude sign-in) or a Git credential kept in the checkout
(`http.*.extraheader`, `credential.*`; the probe's output is never logged, and a probe that fails refuses too). What
the session is given is staged in the scratch folder read-only (on POSIX the folders too): the plugin, the roles, the
gateway binary, the fake Codex the gateway runs and the model table; each is hashed before the launch (an input that
cannot be hashed stops the run) and again after it.

Time is bounded: at the deadline the session's process tree (its process group on POSIX) is killed and the result of
the kill is logged; the run waits at most a minute more for its exit. After the session, every process whose command
line names the scratch folder (a detached gateway worker, the fake) is killed; one that survives stops the run. Every
other command of the harness has its own time limit.

It decides by:
- the session itself: it started and exited 0 before the deadline, its JSON reports success, and it carries a cost
  receipt (`total_cost_usd`, positive, within the cap); a missing or malformed receipt fails the run. The staged inputs
  are unchanged after it. A session that fails any of this ends the run there: its result, commits and tree are not
  judged and no command of the fixture runs.
- the workflow result: shape and terminal status, apart from the session's exit; the evidence of the cheap check and
  then the verify command, each from its source with exit code 0 and naming its log, a non-empty file in the
  package's scratch folder.
- the final committed tree (`git archive` of the branch tip): the harness reruns the cheap check, the new test and the
  smoke command itself, and runs its own acceptance check, written outside the fixture only after the session has
  ended. The baseline test and smoke command are unchanged at the tip, HEAD is the tip, no file is changed or new and
  uncommitted (ignored ones aside), and from the baseline to the tip the commits change exactly `src/math.mjs`
  (modified) and `test/clamp.test.mjs` (added: the brief requires this new test, which the protected-check rule must
  let through).
- the `Verified:` stamp of the branch tip, and the review turn that the fake Codex received with the baseline
  `REVIEW.md`.

`ops-script` in check mode joins in version 2.

The fake Codex keeps an invocation log (`fake-turns.jsonl` in its Codex home) and holds a turn whose prompt holds
`HOLD:<name>` until the scenario writes `fake-release-<name>` (a sign-in start likewise until `fake-login-release`), so
a scenario counts executions and waits for a condition, never for time. The markers it waits for (`fake-entered-<name>`
with the Codex pid, `fake-login-started` with the loginId) are written whole, through a rename.

### Workflow scenarios

Run selected end-to-end scenarios by passing their names to `node scripts/e2e.mjs --no-build`.

| Area | Scenarios |
| --- | --- |
| Package entry and real process evidence | `flow-entry-local`, `flow-entry-failing-verify`, `flow-review-check-records` |
| Private candidate and recovery | `flow-isolated-stops`, `flow-isolated-successor` |
| Research, owner reply and brief publication | `flow-design-brief-private-jobs`, `flow-design-brief-decision`, `flow-design-brief-unsafe-evidence` |
| Plugin packaging and stale cache detection | `flow-client-plugin`, `flow-release-bundle`, `install-plugins-stale-other-workflow` |

Run the full suite with `npm run e2e`. Look up an ID in `scripts/e2e/oracle/manifest.json` for its Rust implementation and historical Node revision. Test cases that exercise Node itself still launch the Node executable.
