# zodchi flow

The same Rust engine and local journal serve Codex, Claude Code and any terminal. `zodchi flow list` shows the catalog.

For a failed CI build or a session journal investigation, follow the [operator recipes](flow-recipes.md).

In `code-package`, models propose changes and review them. The engine owns the claim, edits, process checks and commit.
Model steps can use Codex, a [Zodchi server](flow-server.md), or [Claude as an enabled executor](flow-claude.md).

## Find the right command for a repository

```sh
zodchi flow guide --repo <directory>
zodchi flow guide --repo <directory> --json
```

The guide works before the first run, without sign-in or a model call. It creates no journal and leaves the
repository and Zodchi home unchanged. It identifies the running build and the Git worktree selected by
`--repo`, shows workflows enabled by the committed domain configuration, and points to their runnable help.
An empty Git worktree shows no commit or committed settings, with all installed domains available by default.
Use workflow help and the code-package preview to evaluate the inputs of a specific run. Model candidates come
from the configured role table. The run handoff records which picks were selected and which models answered
when that evidence is available.

Text is the default. The JSON object has `schemaVersion: 1` and the same six sections, `target`, `routes`,
`project`, `supervise`, `recover`, and `work`. Command templates are argument arrays. The guide gives
commands for preview, detached start, stage waits with a cursor, and recording an answer before resuming the
same run ID. See [Watch the stages of Flow runs](watching.md) for the cursor and exit codes.

The work section summarizes current runs and items needing attention for the selected repository. It reads
`runs --repo` and `attention --repo` and shows run IDs, workflows, and states. An available reader with no
matching items returns an empty list. A build without a scoped reader reports it as unsupported. A read that
fails reports it as unavailable. Use a displayed run ID with `status` for journal details.

## Three ways to start it

The same `zodchi flow code-package --args <file>` run starts three ways, and all three reach the same engine, journal
and result. The shared skill directs agents to `zodchi flow guide --repo <directory>` and the selected workflow's
help. Agents preview the package and start it with `--detach`. In Claude Code, the plugin monitor delivers questions,
stops and finishes to the originating conversation without a wait. In Codex Desktop, use `--detach --notify-origin`.
Other detached runs can use `flow wait`. A detached start returns promptly even when its output is piped.
Use `zodchi flow status <run-id> --handoff --text` to report the outcome and detailed status to inspect receipts.
Resume an interrupted run with its recorded ID.

| Way | Skill | Model steps |
|---|---|---|
| 1. From a Codex session (Codex first) | [`zodchi-flow`](../skills/zodchi-flow/SKILL.md) in the Zodchi plugin | the local gateway or the [company server](flow-server.md) configured in `flow.json` |
| 2. From a Codex session with Claude roles | the same skill | `"claude": true` in `flow.json` and a Claude candidate first for `expertWriter` ([flow-claude.md](flow-claude.md)) |
| 3. From a Claude Code session (Claude first) | the same skill in the Zodchi plugin | as in 1 or 2, by the person's `flow.json` and `models.json` |

The shared plugin supplies the same workflow catalog and skills to both clients.

## Running it

Run `zodchi flow code-package --help` for the brief template (`briefTemplate`), JSON args example (`example`),
and commands. Include the review boundary from the template and put the brief and args in the project's ignored
`.agent-tmp/` directory.

Reviewer repair is experimental and off by default in 1.0.11. Set `args.reviewRepair` to `true` to allow an eligible reviewer to propose edits for the checked candidate. Flow applies
an admitted repair, runs the repair checks and asks `repairConfirmer` to assess that exact checked result. Configure
`models.repairConfirmer` with a model independent of the reviewer; a missing, unavailable or identical confirmer is
refused at start. Omitted, null and false keep the ordinary review path. A completed run reuses its saved evidence.

Flow retries a timed-out check once and answers reviewer evidence gaps it can resolve from its own evidence;
unresolved decisions still go to the owner.

From anywhere, with the repository named in the args:

```sh
zodchi flow code-package --args package.json
```

```json
{
  "label": "export-csv",
  "brief": "/abs/path/brief.md",
  "repo": "/abs/path/repo",
  "files": ["src/export.mjs", "test/export.test.mjs"],
  "checks": ["npm ci", "node test/export.test.mjs"],
  "verify": ["node scripts/smoke.mjs"]
}
```

It prints the result JSON. See [CLI output and exit codes](#cli-output-and-exit-codes) for the exit contract.

The engine validates arguments before claiming files.

| Field | Meaning |
|---|---|
| `label`, `brief`, `repo`, `files` | as in `code-package`: the package name, its brief, the repository (the top of a Git work tree) and the files it may change, each by itself (a folder is refused) |
| `reviewContext` | Optional list of relative paths to committed UTF-8 source files the reviewer needs. Flow screens them and reads their copies from each candidate commit. The write claim is controlled by `files`. The context files together can use up to half the gateway prompt limit. |
| `setup` | commands to prepare each fresh writer workspace in agent mode. A nonempty list overrides project `setup` |
| `checks` | cheap checks, run in order after each write; a command string or `{ "cmd": ... }`. A command passes on exit code 0 and nothing else: a `pass` rule in words is refused |
| `verify` | the slow run of the real program, the same way, run only when every cheap check passed |
| `rounds` | review rounds at most, default 3 |
| `fixes` | how many times a failed check goes back to the writer, default 1 |
| `protect`, `allowCheckChanges` | more protected paths and the exact approved paths the package may change. For example, `"allowCheckChanges": ["tests/math.mjs"]` |
| `mode` | `expert` (default), or `agent` for a local Codex work role with a private workspace |
| `continuations` | extra writer turns for each agent writing step, default 2, range 0 to 32. Use `"continuations": 16` for a step expected to need many turns |
| `browser` | Agent mode opt-in. `{"executable":"/absolute/path/to/chromium"}` pins the browser for writer shells. Optional `variable` defaults to `ZODCHI_ACCEPTANCE_CHROMIUM`. See [Browser input for an agent writer](#browser-input-for-an-agent-writer). |
| `isolated` | `true` keeps writes, checks, and review on a private candidate. Apply the approved commit explicitly with `zodchi flow apply <run-id>` |
| `budget` | `{ "calls": N, "minutes": M }` limits new model submissions, including review and gateway retries. `minutes` is optional. In agent mode the budget replaces the per-step continuation limit |
| `sourceRun` | a finished isolated code package whose retained candidate seeds a correction on the same target branch and base. Declare every inherited changed path in `files` |
| `models` | role table entries for this run (`expertWriter` in expert mode, `writer` in agent mode, `reviewer` in either) |
| `extendClaim` | `true`: legacy preauthorization in expert mode. The default waits for an explicit scope decision before application |
| `checkTimeoutMin` | time limit in minutes of one setup or check command, default 60 |
| `allowInputLines` | `["path:line", …]` lines at the base commit that the input check refuses but the owner has checked are not secrets (a test fixture, for example). The engine keeps their content digests, allows the same content at every gate of the run, and journals path, line and digest, never the text. Invalid entries are reported together; if an entry names a passing line, the report also lists currently refused locations in the named files. Private words and key blocks cannot be allowed |
| `wave` | `true` for a package in a parallel wave. Flow runs the cheap checks and leaves end-to-end verification to wave integration. The reviewer sees that policy and the result says `verifiedBy: "wave-integration"`. |
| `kind` | `"code"` (default) or `"analysis"`; analysis tasks take the `hardWriter` pick of the role table |
| `tmp`, `commit: true` | accepted for compatibility; the journal replaces `tmp` |

Refused in version 1, each with its reason: `hard`, `branch` (check out the
branch first), `fixIgnore` (commit `.agent-tmp/` in `.gitignore` first), `closeShouldFix`, `rerun` (use
`--rerun`), `commit: false`. A repository with a verify skill (`.claude/skills/verify/SKILL.md`) and no
`args.verify` or committed project verification configuration is refused. Pass the skill's commands or declare
the plan in `.zodchi/verify.json`.

## CLI output and exit codes

`zodchi --usage` prints one JSON document without writing files or calling a model. It describes commands and flags,
including the installed flow catalog, along with recognized environment variable names, configuration paths and keys,
and exit codes. Each flag has a `name` and a `valueKind`. A `boolean` flag takes no following value.

Set `ZODCHI_AGENT=1` for machine-readable stderr in any workflow mode. `zodchi status --json` also enables this
when stdout is redirected. Each stderr line is a JSON object. A warning has the shape
`{"warning":{"kind":"config","message":"..."}}`. A command that reports a failure on stderr ends with a single
error envelope containing `error.kind`, `error.message`, `error.hint` and `error.exitCode`. The error kinds are
`wrong-call`, `sign-in`, `limit`, `refused`, `infra` and `not-found`.
Messages and hints in the envelope omit local paths, credentials and provider diagnostics. Job and flow results
continue to appear on stdout, including the existing `refused` field.

`zodchi flow youtube-publish connect` sends the Google consent prompt and URL to the controlling terminal in
agent mode. If it cannot open a terminal, it reports `sign-in` and exits 3 before starting consent.

| Code | Meaning |
|---|---|
| 0 | Success or approval. `submit` returns 0 once the job is stored. |
| 1 | Command failure or wrong call. The managed launcher checks the flow start syntax before taking the update lock. |
| 2 | Refused, stopped, not approved or another terminal job status. `status` also returns 2 for a bad call or unknown job key. |
| 3 | In agent mode, `run` or a flow start, resume or wait needs sign-in. Stderr has `error.kind: "sign-in"`. |
| 3 | A job is still running in `run`, `wait` or `job`, or a `flow wait` timed out. Read the status on stdout. |

For a stored job, `wait` and `job` report `auth_required` as a terminal job status with code 2. If the account for a
resumed Codex thread is missing from `accounts.json`, `run` returns code 2 and the job result names the missing
account. Outside CLI agent mode, sign-in failures keep their existing exit code and diagnostic. After signing
in for a stopped flow, follow the result's `next` instructions.

## Browser input for an agent writer

An agent-mode package may opt in with `"browser": {"executable": "/absolute/path/to/chromium"}`. The default
variable is `ZODCHI_ACCEPTANCE_CHROMIUM`. To use a project-specific name, set `"variable": "APP_TEST_CHROME"`.
The name must match `[A-Z_][A-Z0-9_]*` and have at most 128 characters. Names inherited by the reduced check
environment, such as `PATH` and `TEMP`, are reserved along with `ZODCHI_ACCEPTANCE_FRAMES`.

The engine pins the regular file's resolved path and SHA-256 in the run and checks it before new writer jobs,
including on resume. Only writer shells receive the configured variable. Keep the executable installed at the
same path and restore the same bytes if a resumed run reports a changed pin.

Project setup can install the project's Node and Playwright dependencies in the isolated workspace. Browser tests
must pass the configured variable as Playwright's `executablePath` and select `headless: true`. Flow verifies the
candidate after the writer hands off.

## Managing a run

Before a run, `zodchi flow code-package --args <file> --dry-run` runs every gate of a real start (arguments, repository, claim conflicts, input check, verification plan, model table and routes) and prints what would happen: the claim, the models with their routes, the prompt sections with byte sizes, and the checks. It makes no model call, no claim and no journal, and refuses exactly as a real start would.

To end a run without another model step, use `zodchi flow close <run-id> --reason <text>` for a waiting or stopped run, or `zodchi flow cancel <run-id> --reason <text>` for a live one. Both close the claim and write a `closed` result. If a model step was submitted and has no outcome, the result says `unknownOutcome` and nothing is retried. `zodchi flow runs --active` lists live runs, and `zodchi flow wait <run-id>` (or `--all`) blocks until a run finishes, stops or needs the owner.

While a run waits on any owner question, `zodchi flow reply <run-id> --allow-files <file.json>` approves extra paths for the current round in advance. The apply step then goes on without a second stop, and an approved protected path counts as `allowCheckChanges` for this run. A `flow remark` sent while a model step runs reaches the next model step of the run; `flow status` lists pending remarks.

Local Codex steps can spend ChatGPT credits once the subscription limit is used up, when `~/.zodchi/flow.json` has `"credits": true` (off by default; a flow server decides this for itself). Each step's balance before and after is copied into the journal, and `result.credits` and `flow status` show what the run spent.


`zodchi flow list` lists available workflows. Add `--detach` to start a worker and receive a run ID immediately.
`zodchi flow list --repo <directory>` applies the project's committed
`.zodchi/workflows.json`. The file uses an array such as `{"domains":["web-apps"]}`. Core workflows
are available in every project. Projects without the file can use any installed domain.
`zodchi flow status <run-id>` reads the same journal from any directory. A second client using `--resume` gets
the status of an active worker. An interrupted run can resume using the recorded inputs and steps.

Use `zodchi flow status <run-id> --handoff` to read the candidate, review verdict, full check receipts
and application state. It carries paths to the original evidence for targeted inspection.
An explicit Codex safety refusal that reaches Zodchi is recorded as `safetyBlock` with the step and job key.
The pinned request ends there. A desktop conversation can stop while a detached worker finishes. Check its
run ID and verified receipts before starting any new work.

A detached
start receipt is a submission, and the journal reports the verdict when the worker finishes.
If the Windows job hosting the caller prevents breakaway, the start receipt explains the refusal and keeps the
run ID for a foreground resume or for another terminal.

The Windows CI E2E selector sets `ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS=1` for the Rust scenarios. This opts Flow
into asynchronous workers launched without requesting breakaway. The host must provide a job that its children
inherit and keep that job open until the scenarios finish. Closing a job configured to kill its processes also
ends those workers. The local launcher does the same on Windows when run as a Flow check command, because the
check's job object hosts the scenario for its whole duration.

Use `zodchi flow remark <run-id> --file <text>` to record input for the next newly prepared model step. Flow
filters configured private words and recognizable credential patterns before writing the remark. A blocked
writer can leave a question and an open claim. Record the owner's answer with `zodchi flow reply <run-id> --file <text>`
and then resume. A plain resume while waiting reuses the recorded writer result.

Text replies and remarks must contain nonblank UTF-8 text without NUL characters. The file can contain up to
8,000 Unicode characters and 32,768 bytes, including surrounding whitespace and line endings. If a design-brief
reply exceeds either limit, shorten or summarize the answer and retry `zodchi flow reply <run-id> --file <text>`
with the revised file.
Video and YouTube media replies use a JSON decision file with an 8,192-byte limit for the entire file.
The `ownerWords` field must contain nonblank text without NUL characters and can contain up to 2,000 characters.

`zodchi flow status <run-id>` shows the current question and its answer form, including the applicable limits,
command flags and close command. Put only the selected form in the UTF-8 file; pass flags to the command, not in
the file. Structured forms reject malformed, extra, empty or improperly repeated fields, invalid UTF-8, NUL and files over
either limit before recording the answer. Direction fields are optional single-line text: give one sentence.
Use `zodchi flow close <run-id> --reason <text>` to close a run instead of answering, when offered.

For an agent writer's continuation limit, the file contains `continue <N>`, with N from 1 to 32. An optional
second line is `direction: <one sentence>`. Each grant adds turns to that step; a separately pinned budget still
limits submissions. At a no-progress stop, use `continue` to reset the counter or `rerun` to select another
writer from the role table, with the same optional direction line. Submit either form with
`zodchi flow reply <run-id> --file <answer.txt>` and resume the same run. Completed journaled steps are reused.

At the code-package check fix limit, the writer can receive at most three fixes per check-fix episode across all replies.
While writer fixes remain, answer `fix <N>` within the offered range, optionally followed by `direction: <one sentence>`.
After three failed writer fixes, answer `expert` for one expert fix, optionally with `model: <provider model effort>`
and `direction: <one sentence>`. If that fix fails, only close or redefine the package.
At the review round limit, `expert` requests the one additional expert round;
optional following lines are `model: <provider> <model> <effort>` and `direction: <one sentence>`. If no model is
specified, Flow uses the proposed available hardWriter model. The expert must differ from the reviewer. An isolated
package may instead answer `accept`; after the expert round it may accept or close, while a non-isolated package
can close. The question and status show the choices available at that point.

At design-brief review clarifications, answer `accept` (the earlier `Accept with clarifications` is also accepted),
`stop`, or `revise` followed by `answer: <owner instruction>` on the next line. Revise supplies the instruction to
one extra fix and review pair in the same run. If offered, `--answered <numbers|all>` and `--no-new-decisions` are
reply command flags, not answer-file fields.

### Withheld review lines

Lines matching the private-word list are withheld from review: base lines are replaced with placeholders, while
added lines require an owner decision. `zodchi flow status <run-id> --operator` reports the number of base lines
withheld. Check logs reach review as excerpts, and long logs are compacted.

Code-package can stop at candidate privacy choice before review when a checked candidate contains withheld lines
written by the package. The question names each location, reason and opaque digest without showing its contents.
To approve selected entries, put `allow` on the first line and repeat `line: <file>:<line>:<digest>` for the exact
displayed entries. To ask the writer to correct selected entries in the same run, put `revise` first and repeat
`line: <file>:<line>`. Use the reply command above and resume; Flow checks and screens the corrected candidate
again before review. Answer in bounded batches if needed: unnamed lines remain withheld and the question recurs.
The allowance is tied to the run, candidate and exact line bytes. It is separate from path approval with
`--allow-files <file.json>`; approving a path does not approve a withheld line. Existing base material and other
screening failures retain their own stop behavior.

Branch-review's review privacy choice covers added lines in the reviewed commits relative to the pinned base.
The question gives the location, reason and digest, not the withheld text. Its answer file accepts `allow` with
one or more `line: <file>:<line>:<digest>` entries, or the single word `stop`. Copy displayed entries exactly;
unnamed lines remain unresolved, so approvals can be submitted in batches. Approval applies to this run and pinned
head and exact line bytes. Submit with `zodchi flow reply <run-id> --file <answer.txt>` and resume the review, or
use the close command. The original branch is not changed by this decision.

Each new model job in Codex opens an ephemeral thread. In agent mode the writer works in a private export of
the candidate and uses local tools to read and edit the claimed files. The writer stays on its current step while
the scope and time limit permit. A `more` result hands the workspace and the writer's summary
to the next job. After a timed-out turn has stopped, the next job inspects the same workspace for saved edits.
A question or continuation limit leaves the run waiting. Flow compares the files with the original snapshot, applies changes via
the usual blob and scope checks, and performs verification before an independent review. Changes outside the claim
pause before application. The owner can ask the writer to continue in the same workspace within scope.
The writer can return a structured `scopeRequest` for another path. Flow automatically claims and journals an
unclaimed, non-protected path for an eligible change kind in the same Cargo crate, or the same parent directory
outside crates; the Cargo lockfile is also eligible. The total diff must stay within 1,000 lines. Eligible kinds are
module declaration, test registration, sibling test, Cargo lockfile and caller. Other requests, including protected
test and check files, go to the owner with the failed rule. An explicit approval is also available for the same run:
`zodchi flow reply <run-id> --allow-files <file.json>`. The file is an array of the proposed relative paths.
On resume, Flow checks the added paths for conflicting claims and drift before applying the recorded result.
The agent writer requires the local gateway. Either chat client can start it.

The distribution's role table ships Terra 6.1 `low` for writers and Sol 6.2 `xhigh` for reviewers of ordinary code packages. Existing
user-owned role tables keep their choices. A run's `models` override can request a one-off expert.

The committed `.zodchi/verify.json` can declare default `checks` and `verify` command lists. Explicit package
lists override those defaults. Flow pins the effective commands and settings in the journal and keeps project
verification files protected.

- `tools` checks command availability on PATH before any model submission. Use a command name such as
  `"node"` for all platforms, or `{ "name": "dlltool", "os": "windows" }` for one OS. Supported selectors
  are `windows`, `linux` and `macos`. When `cargo` is listed with `dlltool` and `as` as Windows tools,
  Flow waives the two GNU tools when it can confirm an MSVC host and build target. The probe uses the pinned
  `env`, including `RUSTUP_TOOLCHAIN` and `CARGO_BUILD_TARGET`. Literal profile options such as
  `--config profile.release.lto=false` allow the waiver. An unresolved override in a Cargo configuration file
  or verification command keeps the GNU requirements. [Windows setup](install.md#windows-prerequisites)
- `cache` lists up to 16 relative build output folders, for example `["rust/target"]`. Use paths without dot
  segments. A folder survives between check steps if both candidates declare and ignore it and neither tree
  has tracked files there. Flow replaces all other checkout contents and any sibling fixtures.
- `env` holds up to 16 non-secret string values, for example `{ "PIP_CACHE_DIR": "{cache}/pip" }`. Names use
  letters, digits and underscores, with a letter or underscore first. Names are case-insensitively unique.
  Inherited names such as `PATH` and `CARGO_HOME`, `LOG_DIR` and the `ZODCHI_` prefix are reserved.
  Values must fit on one line. Flow expands `{cache}` to `<home>/flow-cache/<repo-slug>` and pins the
  resulting values in the journal.
- `writerEnv` sets variables for the agent writer and its `setup` commands. It follows the `env` rules and also
  reserves the configured browser variable. Setup receives both sets, with `writerEnv` taking precedence on shared
  names. Checks and verification use `env`. Flow pins the effective writer variables in the journal.
- `writerBlockedTools` lists up to 16 bare command names such as `["cargo", "rustc"]`. Each name starts with an ASCII
  letter or digit and can also contain `-`, `_` or `+`, up to 64 characters. Paths, extensions and Zodchi executable
  names are reserved. Flow deduplicates the pinned list, using lowercase on Windows. A missing list leaves the
  writer's shell configuration as before.

In `writerEnv` values, `{writerCache}` resolves to `<home>/flow-cache/<repo-slug>/writer`, using the same repository
slug as `{cache}`. Flow creates the folder when used and adds it to the writer's Codex sandbox writable roots.
Set build-specific variables such as `CARGO_BUILD_JOBS` in `env` for the verifier.

Writers hand off code without building or testing in every round, including repairs and continuations. A local Codex
agent with a configured tool list receives native stand-ins at the front of its shell PATH. Child processes that inherit
that PATH also find the stand-ins, including native `.exe` lookup on Windows. Absolute executable paths, a replaced PATH,
shell aliases or functions, and commands resolved earlier by the host's executable search are outside this guard's
coverage. The written rule applies to every invocation. Tool-free experts and executors without native support proceed
under the written rule, with rule-only enforcement reported at turn start and in the journal when the list is configured.
A failure to prepare supported stand-ins stops the turn before submission.

Each invocation that reaches a stand-in exits nonzero and writes a small receipt to that turn's inbox outside the
checkout. Flow grants write access to the inbox itself and keeps the stand-ins outside the writer's added writable
roots. Flow projects valid completed receipts once, after the turn or on resume. The standard `zodchi flow status <id>`
response for guarded runs includes `writerToolDenials.count` and `writerToolDenials.latest`. The denial records contain
the invocation ID, run and turn coordinates, tool basename and time. Inherited PATH is applied only to the private
gateway job, outside the saved Flow request and prompt.

`ZODCHI_CHECK_SLOTS` accepts 1 through 8 and defaults to 1. It caps the lanes a run can use; it does not guarantee a dedicated workspace. Count 1 uses only lane 1 and keeps the legacy checkout and build cache. A check can use a dedicated checkout and cache on lanes 2–8 only when its policy and recorded workspace allow it. Shared and nested checks do not get a dedicated workspace merely by using a numbered lock. Outer checks and writer setup share admission across homes that select the same lock-directory set. Each older waiter that can run reserves one lane and its workspace; younger work can use a non-conflicting lane without waiting for an ineligible waiter. Short status for a run with a recorded project level shows the active wait’s duration and reason, and held lanes out of permitted lanes when occupancy is known. A run without a recorded project level keeps the legacy wait format.

All outer runs and cleanup for a home must use the same effective directory selection, whether
using defaults or an override. A caller probes only its selected directories and home. A verified
same-home mismatch can be refused, but no diagnostic proves that no mismatch exists. A Shared holder
using another override can be invisible, including an older Shared engine without higher mirrors.
Drain incompatible selections, including pinned runs, before upgrading.
On Windows every launch for an account takes the lock in `%LOCALAPPDATA%\zodchi\locks\` first and records its
holder there. Launches that can write to `%ProgramData%\zodchi\locks\` then take the machine-wide lock and
mirror the holder receipt there. This lets elevated and ordinary launches for one account share a slot.
On Unix, all launches for a user share `/tmp/zodchi-<uid>/` with mode `0700`, whether or not they set
`XDG_RUNTIME_DIR`.
`ZODCHI_CHECK_SLOT_DIR` is a test and advanced override for the slot directory.
Check batches pass a private descendant slot directory and a marker to their setup, check and verify commands, so
nested runs share that directory with each other without waiting for their ancestor's slot. Each nested
holder provides a fresh descendant directory to its own commands, even when its own slot was selected by an override.
Descendant recovery retains its recovery root and `KEEP` behavior.

Older pinned runs continue or resume on their old engine with Shared rules and legacy storage. With a common
selection the old and new locks remain compatible; older binaries do not necessarily participate in FIFO.
For a new-engine resume, an absent `workspaceSlot` means legacy storage. A recorded dedicated lane must be
available and its export must match for pending commands; the batch does not move the work to another lane.

Slot 1 keeps `<home>/flow-checks/<repo-slug>/checkout` and `<home>/flow-cache/<repo-slug>`.
Lanes 2–8 use `<home>/flow-checks-slots/<n>/<slug>/workspace/checkout` and
`<home>/flow-cache-slots/<n>/<slug>`. Extra caches start cold. A free eligible lane with a recorded warm hint
is preferred, followed by the lowest eligible free number; admission neither waits for a warm lane nor seeds
one cache from another. The repository slug includes a digest to distinguish similar paths.

After settlement and during explicit cleanup apply, extra lanes can be swept or retired even after the count
is reduced or unset. Legacy maintenance is unchanged. The extra pass skips nested and busy cases and does not
wait for a lock; synchronous I/O and the idle guard can still take time.

`zodchi flow status <run-id>` records `waiting for the check slot` in `event`. The `step` is the check step,
optionally followed by ` (held by <run-id>)` when the locked receipt identifies a verified process. The wait row
records the holder's home when known; an unverified holder or ticket is not named. This is attribution at wait
recording, not continuous revalidation. Command time limits begin after admission. Writer and reviewer turns can
proceed while another run holds the slot. On Windows the shell starts inside a job object. Flow settles processes
left running before recording the command result and releasing the slot.

Check commands receive `LOG_DIR` for their artifacts and `ZODCHI_VERIFY_REPOSITORY` for locating declared inputs
in the source checkout. Run commands and write generated files in the exported candidate. The export has a
parent folder for materializing fixtures or pinned sibling sources during that step. An optional
`full: { "run": "local", "commands": [...] }` runs once on the reviewed candidate tree before the final result.
With `full: { "run": "ci" }`, the result records pending CI.

In agent mode, declare `setup` in the committed `.zodchi/verify.json` or run args. For a pnpm project, use
`"setup": ["CI=true corepack pnpm install --frozen-lockfile"]` and ignore `node_modules/` in Git. Flow pins this
list and runs it before the first writer turn in each private `write`, `fix` and `close` workspace. Continuations
and owner replies reuse the prepared workspace. Keep the install command in `checks` or `full.commands` as needed
for their separate exports.

The local engine runs setup with the same reduced environment and timeout as checks, with the host account's
network and filesystem access. Supply trusted commands that write generated files only to Git-ignored paths.
Every command's exit code and log are in the journal. A setup failure stops before the writer, leaves its claim
open and reports the failing command's log. After fixing the environment, retry the named step, for example
`zodchi flow code-package --resume <run-id> --rerun "setup write"`. The run retains its pinned commands.

### Check command environment

Flow runs `checks` and `verify` in Bash with the launching process's `PATH` and a limited set of environment
variables. The caller provides the interpreter and installs the project's dependencies. For Python, activate the
project virtual environment in the shell that starts or resumes Zodchi before using `python -m pytest`. You can
also invoke the interpreter by its quoted absolute path. In a `.venv` directory, it is typically `Scripts/python.exe`
on Windows and `bin/python` on Unix. Relative paths in the command resolve from the candidate checkout.
Set additional non-secret variables in `env` or in the command itself.

Zodchi's own default verification uses `node scripts/e2e.mjs --cargo-profile check` with an incremental
build. Cargo reserves the name `check`, so the script builds the `flow-check` profile and copies the
executables Cargo reports for the configured target into `rust/target/check/` or `$CARGO_TARGET_DIR/check/`.
The suite defaults to `release` when the option is omitted. For explicit release verification, pass Cargo
a `--target-dir` separate from the one holding the running CLI. After the build succeeds, point
`--no-build --bin-dir` at that target directory's `release/` subdirectory. On Windows, the suite runs the
check profile or an explicit `--bin-dir` from temporary copies so its detached workers leave the build
artifacts available to Cargo.

### Applying a private candidate

Use `zodchi flow integrate` or `zodchi flow land` to queue approved packages onto a branch. Interrupted application
can be reconciled using the recorded application plan.

Use `"isolated": true` to keep the target work tree, index and branch out of writing and review. The result
identifies the cumulative candidate commit and its tree. Rejected candidates and candidates with failed checks
stay available under service refs. An approval reports `application.status: pending` and keeps the exact SHA
that was reviewed. On the original branch and base, run `zodchi flow apply <run-id>`. It reserves the scope,
checks the target files and index, applies the recorded tree and advances the branch to that SHA. If HEAD or a
claimed file changed, inspect the conflict before retrying. After an interrupted application, use the same
`apply` command to reconcile the files, index and branch with their recorded states. `flow status` reports the
application receipt. Ordinary packages without `isolated` retain their original round-by-round commit behavior.

`flow apply` exports files using only repository settings for line endings. Git uses local
`core.autocrlf` and `core.eol`, `.gitattributes` from the tree being applied, `info/attributes`, and the
local `core.attributesFile` setting, with relative paths anchored at the repository root. The preflight skips
symlinked worktree `.gitattributes` files and stages the exported bytes in a trial worktree. It uses an
explicit `core.attributesFile` setting and ignores Git's default user attributes file when the setting is unset.
On Unix, the preflight misses the trial copy of the attributes file when an absolute `core.attributesFile`
path goes through a missing directory followed by `..` and the patch creates that directory and writes the file.

A correction with `sourceRun` keeps the original comparison base, starts from the retained commit, and gives
its new writer and independent reviewer the original brief and prior findings. A correction has its own run ID,
scope, verification and budget. Use `--resume` for a live, paused or interrupted run.

### Extending a package budget

`budget.calls` includes a reservation for every new gateway key. A restart can still poll a submitted key and
replay recorded answers after the budget is spent. `budget.minutes` measures wall time from the first reservation,
including waits. The time limit stops new submissions and lets a running job finish. When `flow status` reports
`reason: budget`, use `zodchi flow budget <run-id> --add-calls <n>` or `--add-minutes <n>`, then resume. A time
extension starts from the later of the previous deadline and now. Scope decisions and retries of unknown jobs
retain their separate commands. In budgeted packages, a repeated failure with the same diagnostic and unchanged
candidate tree ends the check repair loop early.

The result keeps the fields of the JavaScript workflow: `label`, `mode`, `models`, `rounds[]`, `write`, `verdict`,
`approved`, `openFindings`, `verifiedBy`, `verification` (`evidence[]` with `command`, `source`, `exitCode`, `log`),
`next`, `stoppedAt`, `refused`, `question`, `questions`, `conflicts`, `claimAdded`, `protectedChanged`. It adds
`runId`, `journal`, `base`, `skipped` (candidates passed over, with reasons), `outsideClaim` and `infra`.

## Branch review

`zodchi flow branch-review --args <file.json>` reviews the exact committed trees selected by `base` and the
current `HEAD` of `repo`, or the commit supplied in `head`. Give a `label` and list the authors as `provider/model` in `author`. An optional
absolute `brief` supplies the intended behavior. Use `context` to attach committed files around the diff.
`architecture: true` adds a separate architect. The engine selects independent models and records the
comparison, review material, and workflow version before the first review. Starting a worker and resuming the run
use the same flags as code-package. Review inputs come from those pinned files on each continuation.

Run `zodchi flow branch-review --args <file.json> --dry-run` to validate the inputs and assemble the screened
review material before starting. The JSON preview reports the resolved base, head and candidate tree, the input
source, approved files, diff and blob-only paths, context files, screening coverage, verification binding and
the next command. Pin the reported base and head in the args before starting if the original refs can move.
For a `sourceRun` review, pin `head` and let the source package supply the base.

The preview measures the assembled UTF-8 material and the initial prompt for each requested review role. It
reports the start gate's reserve and the gateway byte limit. Local verification will add a receipt after the
commands pass. The preview reads local inputs and committed Git objects. Model selection and account checks,
verification commands, and journal creation happen at start. Exit 0 means the prepared inputs fit the review
gate. Exit 2 reports a refusal. An oversized preview still reports the complete coverage and byte counts.

For a fork with a remote named `upstream`, the review uses `.zodchi/allowed-words.txt` from the base commit for terminology in the diff and verification evidence. Set `"publicRepo": true` to apply public screening for a public review. Credential screening applies in both modes. Recognized environment variable lookups and HTTP header names in regular source can remain visible. The result and handoff report the number of affected diff lines in `screening.diffLinesWithheld` and list their file, diff line, reason and scope in `screening.withheld`. The reviewer can report missing evidence in `notVerified` and independently decides its verdict.

Set `exclude` to changed Git paths whose diff contents are too large to include, for example
`"exclude": ["tests/copy_restore_frozen.json"]`. The full commit range and file list stay pinned. The review material
and result record the omitted paths, their change type, and the before and after Git blobs and byte counts. Attach
verification for the omitted data on the exact candidate tree. Size refusals report the
largest contributions and the byte limit. A local review checks the gateway's Git ignore requirement before it starts.

For repeat review, give `sourceRun` and an explicit `head` in place of `base`. The source package supplies its
base, brief, claimed paths, writers and its previous verdict and findings. `author` can name additional authors
of the correction. Review refuses a candidate that contains paths outside the original package. An optional
`verificationRun` attaches recorded passing commands only if their checked tree matches `head`. A refusal
reports the run's journal status, its recorded tree and the target tree. Wait for a matching active run or
use the reported `zodchi flow verify` command to check the pinned head and supply the new passing run ID.
The workflow submits independent review jobs and records its verdict.

To follow up on a finished `branch-review`, keep the same repository, base and `sourceRun` if used, and set
`previousReview` to the most recent review's run ID. The reviewer receives earlier findings and open evidence gaps
with the revisions they refer to. Set `rounds` on the first review to cap the chain at 1, 2 or 3 rounds. The default
is 3. Each linked round reports `reviewRound` and `reviewLimit`.

To verify a committed candidate in `branch-review`, supply `checks` or `verify` as lists of trusted commands. Flow
runs them in the shared check checkout of `head`, with access to the complete candidate tree. The fast `checks`
must pass before `verify` starts. Commands use the same [check environment](#check-command-environment) as
`code-package`, including `tools`, `cache` and `env` from the committed comparison base. A failed command stops
the run before review. Successful commands attach the exact commit and
tree, exit codes and screened log excerpts to the review. Full logs stay in the run journal. Resume reuses
completed verification.

When the coordinator runs checks in their own checkout, set `verificationFile` to the absolute path of a UTF-8 JSON receipt.
Set `tree` to the value from `git rev-parse 'HEAD^{tree}'` for the checked commit. Optionally give its commit hash
in `head`. Include `commands` as an array of objects with `command`, `exitCode` of 0, and optional `output` text.
Run the commands against the candidate tree and record their actual exit codes. Flow checks the receipt against
the pinned tree and attaches it with `provenance: "coordinator"`. The result records its SHA-256. Choose
`verificationFile`, `verificationRun` or local commands for each review.

The Rust implementations of `branch-review` and `design-brief` can resume version 1 journals from
the original shared CLI. They verify the original definition digest and reuse the recorded steps.

### Verify a commit

`zodchi flow verify <commit-or-ref> [--repo <dir>] [--args <file.json>] [--only checks|verify] [--detach]`
runs the committed `.zodchi/verify.json` plan in the shared check checkout without a claim or model call.
Use trusted commands in the committed configuration and args file.
The repository defaults to the current Git checkout. An args JSON object can replace the matching project
command lists with nonempty `setup`, `checks` and `verify` lists, replace `tools`, or override individual
`env` entries. Setup runs before either
selection. `--only checks` runs the cheap checks. `--only verify` runs the verify commands and any local
`full.commands`. Without `--only`, verification follows successful cheap checks. Select at least one check
or verify command. Setup and verification receive the verification environment (`env`) and use a
60-minute limit per command.

The result reports `commit`, `tree`, the journal path and `runId`, and `commands` with their source, exit
code, elapsed milliseconds, screened `output` and full `log` path. A passing result exits 0, a failed run
exits 2, and a wrong call exits 1. Use `status` or `wait` with the run ID returned by `--detach`. Pass a
passing run's ID as `verificationRun` to a branch review of the same tree, or save the result's `receipt`
object as the review's `verificationFile`.

Discover the catalog with `zodchi flow list` (or `list --repo <directory>` for enabled domains), `zodchi flow --help`, and `zodchi flow <workflow> --help`. These commands return JSON without starting a run.

## UI acceptance

Use `candidate-acceptance` for a local candidate, `release-acceptance` for a deployed web version and `player-acceptance` for a prepared Windows player. Browser acceptance requires an explicit `browser.executable`; candidate acceptance supports either managed fixture steps or committed Node tests. Both journal the approved scenario, real process receipts and captured frames. The browser supports headless and a private Windows desktop. Optional scenario selection and visual review use Terra 6.1 `medium` by default. See [UI acceptance](acceptance.md).

## Client packages

Follow the [installation guide](install.md) to set up the CLI and the plugin in both clients. Browser acceptance uses Node.js for its [Playwright driver](acceptance.md).

When upgrading a local development install, save its existing `bin/zodchi` (Windows `bin/zodchi.exe`) under another name after its active processes finish. Reuse the same Zodchi home for your project settings and journals. The installer preserves an existing launcher when its bytes differ from the new one.

Before a new Flow, the launcher checks the latest stable release of the installed major version. It verifies the GitHub digest, platform, archive and file hashes before activating the CLI and selected client plugins together. The previous release handles the request when an update fails. Existing runs use the executable pinned in their journal. The launcher retains installed releases for that purpose.

For contributors, use the [source build](install-from-source.md). `zodchi release build --out <new-directory> --archive` produces the same release format, and `zodchi release marketplace --out <new-directory>` builds just the client plugin. Run these commands with the binary built from the source being packaged.

## What it does

1. **Gate**, with no effect: the args, the brief, a Git work tree with a commit on a checked-out branch, `.agent-tmp/`
   ignored, no uncommitted change in a claimed file, the gateway roles `flow-patch` and `code-review` installed, the
   Codex subscription usable (`zodchi account`), and the writer/reviewer pair.
2. **Pair.** From `~/.zodchi/models.json`, the repository's `.zodchi/models.json` and `args.models` (a later table
   replaces a role of an earlier one): the first `expertWriter` candidate, in order, that has a `reviewer` candidate
   of another model; Claude candidates count only when Claude is enabled ([flow-claude.md](flow-claude.md)). The pair is pinned for the whole run and
   recorded with every candidate skipped and why. No pair: refused.
3. **Claim**, in `~/.zodchi/packages/<repository>/<label>.json`. The engine checks this claim under a lock before reserving the package's files.
4. **Write.** The writer is an expert gateway call (role `flow-patch`, no tools, no shell). Its prompt carries the
   brief, the rules (the checks named by source and number, `checks #1`, never by their command lines) and each
   claimed file with the blob id of its current content (a claimed path Git keeps as a link stops the run: its
   target is not shown); it answers with a structured
   patch: create, modify, delete or rename, each against the recorded blob. New runs pin writer patch schema 2.
   A localized `modify` supplies `edits: [{ "old": "...", "new": "..." }]` and `content: null`. The engine resolves
   each nonempty old fragment exactly once in the original text after matching its uniform line endings, and rejects overlaps.
   Use full `content` for complete replacements and new files. Existing runs retain their saved schema.
5. **Apply.** The engine checks the patch whole before writing a byte: plain relative paths (no `..`, no absolute
   path, nothing under `.git/` or `.agent-tmp/`), no link on the way, every path claimed (else refused, or the claim
   extended with `extendClaim`), no existing protected check changed (`test/`, `tests/`, `e2e/`,
   `.claude/skills/verify/`, `REVIEW.md`, `args.protect`, as of the base commit; else the package stops before review
   with `protectedChanged`), and every blob id equal to the file now (else `stale patch`). Then it writes the files;
   a modified file keeps its exact permission bits, a renamed one takes its source's (on Unix saved in the plan and
   compared on recovery; Git's executable bit follows either way). Before
   it writes, the branch of the run must be checked out and the claim still this run's open claim.
6. **Checks.** The candidate tree (the last commit with the claimed paths from the work tree) is written as a Git
   tree (refused if it differs from the last commit anywhere but at the claimed files) and compared with the base:
   an existing protected check changed, deleted or with another mode, by the patch or by anybody, stops the package
   before the checks with `protectedChanged`. The separate Git checkout gets a fresh index and a
   local HEAD with that exact tree. It reads objects from the source repository and keeps its own index and refs. There
   the cheap checks run with bash, in order, each to its end, then the verify commands when they all passed; each
   with its real exit code and its log in the journal. A command starts only after its pid and start time are in
   the journal (bash waits for the engine's word on stdin), and its end is journaled too. The environment is cut down to what programs need to start (paths, home, temporary folder, locale):
   tokens and keys in the caller's environment do not reach a check. A failure goes back to the writer with the
   end of its log, up to `args.fixes` times: the command by source and number, the temporary folder, the journal,
   the repository and the home folder replaced by `<tmp>`, `<journal>`, `<repo>` and `~`, and every line that may
   hold a credential (password, token, key, secret, cookie, a URL with a user) left out; the raw logs stay in the
   journal.
7. **Commit**, by the engine only: after rechecking that the branch is where the run left it, that the claim is
   still open with every file, and that the work tree still gives the checked tree, the checked tree is committed
   on the branch (`git commit-tree`, then `git update-ref` from the expected parent), so the commit holds the claimed
   paths only. Its message is `<label>: round N` and `Verified: <source> exit <codes>; ...`, sources and exit codes
   only. The index entries of the claimed files follow the commit before the branch moves (staged work in them that
   is neither the parent's nor the commit's stops the run first). Nothing is pushed.
8. **Review**, an expert gateway call (role `code-review`, the reviewer of the pair) with the diff from the base, the
   brief, `REVIEW.md` of the base commit (never dropped), the previous review, and `verification.json`. That attachment
   maps each check to its command, exit code and a bounded log excerpt, and names the reviewed commit and matching
   checked tree. The engine removes private paths, private words and credential lines from the command and output
   before sending them. In agent mode, `writer-checks.json` carries up to twelve recent workspace checks that the
   writer reported in this round, screened before review. The review also receives the claimed regular files as
   the reviewed commit holds them (never a link).
   These copies are dropped first, the largest first, when the request would pass the gateway's 512 KB, and named in a "Not attached
   for size" line. Severities and the verdict rule are those of `docs/verification.md`.
9. **Close** the important findings with the same writer, then checks, commit and review again, until approval, a
   blocked review or `rounds` rounds.

A new finding after the first round is deferred when it has no blocker reason and is outside the latest fix: a line
within three lines of a new-side hunk, or a file without a usable line that the fix changed, counts as part of the fix.
Deferred findings remain deferred; if any are still open on approval, `deferredFindings` lists their ID, severity,
first round and finding text, and the status and next action call out their follow-up.

## The journal

`~/.zodchi/flows/<run-id>/` (or `$ZODCHI_HOME/flows/`), outside the repository and every folder a model or a check
is pointed at:

- `run.json`: run id, workflow and version, repository, base commit and branch, the inputs (the args as given, the
  brief's hash), the pinned pair with the skipped candidates, the policy.
- `brief.md`, `REVIEW.base.md`: the brief and the base REVIEW.md as the run read them; a resumed run uses these.
- `events.jsonl`: before each effect an `intent` (step, round, attempt, input digest, the effect, the gateway key or
  the expected commit parent and tree), a `submitted` line once the gateway took a job, and after it a `done` with
  the validated answer or the Git receipt; a `made` line with the commit id between `git commit-tree` and moving
  the branch; a `check started` line with the pid and start time of each check command and a `check ended` line
  with its result and candidate tree when it completes; `stop`, `rerun`, `closing` (the result is saved and the claim is about to be
  closed) and `finished` lines. A record cut in the middle of its write can only be the last one: a resume drops it from the
  file (under the lock) before it writes; a record that does not read anywhere else stops the resume.
- `requests/` (the exact request of each gateway job), `plans/` (each applied patch with its blobs before and after,
  written and synced before its intent),
  `reviews/`, `logs/` (one log per setup or check command), `result.json` once the run has finished. An agent
  `writer prepared` event records the workspace and its successful `setup.evidence`, when configured. The writer's
  own `checks` are in its model receipt.
- `lock/`: the process working on the run (pid and start time). One at a time; a lock whose process is gone is taken
  over.

## Recovery

`zodchi flow code-package --resume <run-id>` runs the machine again from the start, in the repository the run pinned
(whatever folder it is started from), with the saved brief and base REVIEW.md (a run that had one stops without
it). Each step comes back from the journal when it has a `done`; otherwise:

- a local model call with an `intent` is looked up and waited for under its stored key, including after a cut before
  the submission receipt was saved. An absent or unreadable job leaves an unknown outcome. A job that failed before its model turn started
  is asked again under the next key (`-r2`, `-r3`, at most two); any other end of a job is not asked again by
  itself. A writer turn with an `intent` or a `done` is replayed before any claimed file is read.
- an apply with an `intent` reads its saved plan (missing, damaged or not matching the intent's digest: an unknown
  outcome), checks the branch and the claim, and compares every file with the blobs before and after: all after, it
  is done; each before or after, applying again finishes it; a link on the way or anything else is an unknown
  outcome.
- a commit with an `intent` compares the branch tip with the expected parent: the tip is the parent, the commit is
  made; the tip is the exact commit of the `made` line, it is taken as the receipt; anything else (a commit of the
  same tree made by hand included) is an unknown outcome. Taking the receipt checks that the claim, with every path
  it was extended by, is still this run's, and never touches the index: its entries followed the commit before the
  branch moved, so an entry that differs from the commit now is somebody's staging, left as it is and named in the
  receipt's `indexLeft`.
- checks without a `done` take the slot and recover the command results recorded for the same candidate tree.
  A resume with pending commands continues in the original checkout, including files generated by earlier commands.
  A command with an uncertain result, or a checkout another run replaced before all needed results were saved,
  stops for an explicit `--rerun`. The operating system releases the slot when its holder dies. The next holder
  settles the previous command's Unix process group or Windows job object before using the export.
- writer setup without a `writer prepared` or failure receipt stops any recorded commands still running and retries
  in a fresh export. A prepared workspace is reused. A recorded failure waits for `--rerun "setup <step>"`.
- a run with a saved `result.json` returns it; when the cut came after the `closing` line, the claim of this run is
  closed as the result says first.

What neither the journal, Git nor the gateway can settle (a job that ended `unknown`, a file changed by somebody
else in the middle of an apply, a branch that moved during a commit, a submitted job whose folder is gone) stops the
run with `stoppedAt: "unknown outcome at <step>"`, keeps the claim open and is never retried silently. An
infrastructure failure (the gateway refused, a job failed after its turn started, an answer outside the schema)
stops with `infrastructure at <step>`, `gateway <status> at <step>` or `invalid answer at <step>`, the claim open.
After looking, `--resume <run-id> --rerun "<step>"` runs that step again under a new key (`-a2`, ...); `--rerun`
must name the step the run stopped at. It can spend again. Use `zodchi flow status <run-id>` to inspect the stopped
step and the gateway lookup diagnostic, then use `zodchi flow code-package --resume <run-id> --rerun "<step>"`
if you choose a new attempt. A finished run resumed returns its result and runs nothing. `--args` with
`--resume` must be the args the run started with.

Gateway work jobs are ephemeral by default; use `--keep-thread` on the first job to retain its conversation. A kept
conversation is hidden in Codex between turns. Flow writer conversations are deleted when their step ends and at the
latest when the run ends. For a gateway work job with a retained thread, `zodchi run --resume <prior-key> --key <new-key> --prompt <file>`
re-asks on that thread under a new job key. This is a new model submission and can spend again; it is distinct from
resuming a Flow run. To explicitly accept a terminal gateway job after inspection, use `zodchi accept <key>`.
Acceptance does not call a model or change the job's status.

The local gateway sweeps terminal jobs after seven days on new submissions to the same job store. If the matching
Flow intent is still awaiting a durable disposition, the sweep keeps the original response. The next sweep can
reclaim it after Flow records the answer or a known failure, or the owner reruns the step or explicitly closes the
run. The sweep keeps a response if the matching journal is damaged, unreadable, or exceeds the 16 MiB event-file
read limit. Flow cleanup keeps run-owned evidence while a local gateway
outcome is unresolved. Use the run's original `ZODCHI_HOME` for recovery and sweeping. New Flow jobs record the
owning home's fingerprint. For older jobs, protection depends on the journal being in the home used for the sweep.

The server retains jobs under its own policy. Local Flow journals are unavailable to it, including while the client
is disconnected. Restore the pinned server and account to look up the original key. If the server has already
expired that key, local Flow cannot recover its answer. The server executor's existing replay window applies only
when it can check the pinned origin and account and the journal has no submission receipt.

`ZODCHI_FLOW_CUT=<step>` (for example `submit write`, `commit 1`, or `result` between the saved result and the
closing of the claim) ends the process with exit code 75 right after that effect and before its receipt is
journaled, as a crash would. It exists for the recovery scenarios of the end-to-end suite.

## Verification of the engine

`node scripts/e2e.mjs` runs `zodchi flow` against the native `zodchi-e2e-fake-codex-flow` fixture, which answers each
model turn by its step from a scripted file, on a throwaway fixture repository (a `clamp` stub, its test, a smoke
command and a REVIEW.md):

| Scenario | What a user would see |
|---|---|
| `flow-approve` | write, apply, the cheap check then verify on the export, one commit of the claimed file with `Verified: checks exit 0; args.verify exit 0`, a review carrying the base REVIEW.md, approval, the claim closed `done`; the skipped candidates with reasons; a resumed finished run runs nothing |
| `flow-review-check-records` | Git checks see the exact candidate tree and index while the neighboring staged change stays in the checkout. The review receives commands, exit codes and sanitized output bound to the published commit's tree |
| `flow-close-round` | a review with an important finding, the close round, a second commit and a second review that sees the first, approval |
| `flow-round-exhaustion` | important findings in every review: `stop rule: 2 review rounds without approval`, the findings open, the claim `stopped` |
| `flow-outside-claim` | unsupported options and a pass rule in words refused before any claim or model call; a patch naming an unclaimed file refused whole, nothing applied, committed or reviewed |
| `flow-agent-scope` | an agent writer's extra path waits for an owner reply. Also checks unsigned Codex jobs, flow starts, expiry during a flow, account fallback after an auth RPC error, and pending jobs with exit 3 and empty stderr |
| `flow-protected` | a patch editing an existing test: `protectedChanged`, stopped before review, the test unchanged |
| `flow-failing-verify` | the cheap check passes, verify exits 1: no commit, no review, `verifiedBy: "none"` with both exit codes |
| `flow-resume-cuts` | a cut right after the write submission and one right after the commit, each `--resume` going on: one model turn per step, one commit, one intent each |
| `flow-protected-worktree` | a claimed test edited in the work tree while the run is cut: `protected checks changed at checks 1`, no check run, nothing committed |
| `flow-cleaned-job` | a cut after the write submission, then the job folder removed: `unknown outcome at write`, the model asked once, the claim open |
| `flow-no-review-md` | a base with neither REVIEW.md nor a verify skill passes the gate and runs to approval; the review judges by the brief |
| `flow-cut-result` | a cut after the result is saved and before the claim is closed: resume returns the approval and closes the claim `done`, nothing runs again |
| `flow-claim-close-error` | resume reports a claim error and returns the saved verdict only after closure succeeds, with no new model turn |
| `flow-staged-after-commit` | a cut right after the commit, then the parent's version staged by hand: resume records the commit, leaves that staging alone and names it in `indexLeft` |
| `flow-index-rollback` | a failed ref update after the index was prepared restores only the index paths changed by the engine |
| `flow-index-reconcile-worktree` | resume restores the prepared index before deciding that the checked tree has changed |
| `flow-edits-approve`, `flow-edits-refused` | exact substitutions preserve line endings and resume by recorded blobs. Missing, ambiguous, overlapping, stale and protected changes stop before any file is written |
| `flow-private-checks` | commands with private text are redacted in the review evidence. The fixing writer gets the failed check's log with `<tmp>` for the export folder and a credential line left out |
| `flow-check-slot-homes` | checks in different Zodchi homes serialize and record the holder's run ID and home. Windows exercises both the machine-wide lock and per-user contention with a ProgramData fallback. Unix sets `XDG_RUNTIME_DIR` only for the first run and uses `ZODCHI_TEST_CHECK_SLOT_TMP` to give the default selector a private temporary root during verification |
| `flow-cleanup-interrupted` | the next cleanup reports and removes a retired journal and an unpublished export, then the interrupted package resumes |

## Known limits of version 1

- **No network or file system isolation for checks.** A check runs as the user, in a separate export with a
  reduced environment, but it can reach the network and read whatever the user can read (the home folder with its
  credential stores included). Isolating the network is not available on every operating system the gateway runs
  on; run untrusted checks in a container or VM.
- The export starts with the candidate tree and the declared, Git-ignored cache folders. A check can prepare
  additional dependencies with commands such as `npm ci`.
- Codex executors through the local gateway in this page's runs; a company server and Claude roles are in
  [flow-server.md](flow-server.md) and [flow-claude.md](flow-claude.md). The skills of the three ways above are
  instructions for an agent, not part of the engine: an agent that ignores them is not stopped by them. The JavaScript
  workflows are unchanged and keep their own runs.
- One expert writer turn per step. Required context over 512 KB stops
  with `context too large at <step>` before anything is submitted.
- Blob ids in a patch are those of the bytes in the work tree (`git hash-object --no-filters`).
- What a fixing writer sees of a failed check is cleaned of the known private folders and of lines with credential
  words, not of every possible secret: a check that prints a private value without such a word passes it on.

## Open review points (version 1)

- F9 (important), src/git.rs: The writer view and optional reviewer copies now exclude tracked links, but candidate_tree can still stage a claimed regular file that was replaced by a symlink after the writer request.
- F10 (important), src/patch.rs: Fresh writes use the exact saved destination mode, but the plan does not record before modes.
- F12 (important), src/checks.rs: Check commands outside code-package and branch-review can still open the stdin gate
  without a process start time.
- F19 (important), src/journal.rs: After a partial append fails, halt_infra tries to append a stop record to the same file.
- F16 (important), src/code_package.rs: Direct command strings are gone from the prompt templates, but the engine truncates raw logs before sanitizing them and forwards whatever the marker list does not recognize.
- F20 (important), src/checks.rs: Failure to create a log or launch bash returns a null exit code as an ordinary check failure rather than an infrastructure stop.
- F13 (nit), src/code_package.rs: The release CLI still honors inherited ZODCHI_FLOW_CUT, now including the result boundary.

## Model steps through a server

See [flow-server.md](flow-server.md).

## Claude as an executor

See [flow-claude.md](flow-claude.md).

## The entry points

The native entry scenarios exercise the release CLI with scripted model fixtures. The server, Claude, and failed
verification scenarios build package inputs from public workflow help. They launch from another directory with
an args path containing spaces. The pre-release run exercises the entry points with real Codex and Claude sessions.
For changes to entry guidance or skill distribution, rerun the scenarios below. Pass each scenario ID
to `zodchi-e2e --bin-dir <bin-dir> --out <trace-dir> <scenario>` with the candidate binaries.

| Scenario | What a user would see |
|---|---|
| `flow-entry-local` | both skill copies match the canonical skill. The local gateway starts a package from another directory, reports the result, and handles resume and refusals. This scenario also covers CLI diagnostics and the release update lock. |
| `flow-entry-cut`, `flow-entry-cut-result` | a cut after write submission or after saving the result resumes the same run, uses one model turn per step, and closes the claim. |
| `flow-entry-failing-verify` | failed verification yields `verifiedBy: "none"` with command exit codes and logs in `verification.evidence`. The handoff reports failed verification. |
| `flow-entry-server` | the guide leads to package help and the preview leaves local state intact. The server runs both model steps and the token stays out of results and commits. |
| `flow-entry-claude` | a failed Claude write stops the run. The guide's rerun command targets the step named in `stoppedAt` and the same run reaches approval. |
| `flow-workflow-help` | the read-only CLI help exposes the workflow catalog, package commands, and brief template. |
| `flow-client-plugin` | Codex and Claude Code receive the same canonical skill, catalog, and hooks from a real release archive. |
| `flow-release-bundle` | the installed CLI serves the bundled package help. Skill printing and export use the selected release's bytes, with idempotent export, conflict refusal, and forced replacement. |
