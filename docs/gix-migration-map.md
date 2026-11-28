# Moving the engine's Git operations in-process for 1.0.7

## G1 implementation

G1 pins `gix = 0.91.0` with default features disabled. `sha1` supplies the
local object hash; `revision` enables object peeling for tree comparisons;
`blob-diff` enables the tree-diff API. Transport, TLS and credentials features
are not enabled. The `gix` crate nevertheless has unconditional
`gix-protocol` and `gix-transport` dependencies; the latter's default feature
set is empty, without a blocking, async, or HTTP client. The program remains
the default and the oracle in `both`.
The first tree-diff implementation accepts full SHA-1 IDs and flat ASCII
paths only; other cases fall back to Git. Blob hashing remains read-only.

### Measured in G1 / open items

Windows, rustc 1.100.0, release profile (`lto = true`, `strip = true`):
clean and incremental before/after timings and stripped executable sizes are
to be measured by the lead outside the sandbox.
Clean builds were started in fresh target directories; baseline archive extraction
via `tar` twice failed at process startup with `0xC0000142`, and PowerShell
extraction succeeded. Complete measurements before the rollout budget decision. Trace-based starts
removed per round are also to be measured by the lead. The five named both-backend
scenarios failed before completion; logs show Bash startup failure `0xC0000142`.

`cargo tree --offline --locked -p gix` shows unconditional `gix-protocol`
0.69.0 and `gix-transport` 0.63.0; the selected gix tree contains no TLS,
HTTP client, or `cc` crate. This does not describe the whole workspace:
`zodchi-core` already depends on `native-tls`. A completed clean build is still
needed to confirm build steps on this machine.

Start with reads of refs, object headers, raw blobs and immutable trees. These feed candidate identity, scope and review decisions and have small, directly comparable outputs. Leave publication, checkout and presentation of patches on the program until each has its own differential test. A local fetch is the slowest single trace row, but replacing it also takes responsibility for object connectivity and ref publication.

## How to read the inventory

Locations below are Rust source basenames under `rust/crates`. Unqualified method names belong to `zodchi-flow-engine/src/git.rs`. Counts marked **T** are process starts at particular caller lines across the entire supplied Windows scenario, including retries and repeated apply commands. The event in the frequency column gives the multiplier for a round. A round that skips that event incurs zero calls. Several callers share methods through `track_caller`. A batch request, an engine operation and a Git process start have different denominators.

API names below refer to gix 0.91.0 as a research baseline. Repository method names can be checked in the published API. **Verify** means the proposed composition, feature gate or Git behavior needs a spike even when the underlying method exists. None of these mappings has passed the Zodchi oracle yet. [Repository API](https://docs.rs/gix/0.91.0/gix/struct.Repository.html) · [Feature graph](https://docs.rs/crate/gix/0.91.0/features)

### Execution contract for every row

* `Git::new` stores the root and initializes a lazy reader. `command` runs Git with `-C root -c core.quotepath=false`, prompts disabled and literal pathspecs enabled. It removes inherited `GIT_INDEX_FILE`, `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR` and `GIT_OBJECT_DIRECTORY`, then applies caller overrides. Inherited alternate-object directories can still matter. Open/discover with equivalent settings and trust boundaries. Test nested directories, bare and linked worktrees, misleading inherited variables, includes/conditional includes and system/global/local/worktree/command config precedence.
* `with_preview` restores its thread-local flag on exit. All nested commands get `GIT_OPTIONAL_LOCKS=0`, `GIT_NO_LAZY_FETCH=1`, `-c core.fsmonitor=false`. In preview compare index bytes and mtime, refs, object store, monitor and transport call logs before/after, including on missing promisor objects. Outside preview Git can fetch missing objects. Route unsupported repos to Git before mutation.
* `output_untraced/output` support binary stdin/stdout, stderr and unsuccessful status. `run_env/run` return lossy UTF-8 stdout or an error including command, status and trimmed stderr. `test` maps 0/1/other to true/false/error. No generic gix equivalent for arbitrary argv. Keep the program adapter, including spawn/I/O failures, while replacing typed operations. Count elapsed calls at the original caller and label backend and batch hits separately.
* For each row run the same method on independent writable copies of one seed, with separate alternate stores, homes, environment, indexes and fake hook/filter logs. Fix both identities, dates, timezone, locale and object format. Compare the method result (including order, missing value versus error and caller-visible diagnostic class), plus resulting worktree bytes/types/modes, staged entries and flags, refs/reflogs and reachable object IDs/bytes for writes. Compare crash/retry effects at the same journal cut. Keep expected differences field-specific and the coverage manifest independent of the port. [Differential oracle design](rewrite-with-oracle.md)
* Cross the applicable rows with loose/packed objects and refs, alternate chains, replacement refs, shallow boundaries, sparse index/checkout and partial clones. Compare SHA-1 and SHA-256 or dispatch the latter to Git. For every worktree/index operation include CRLF/LF/mixed and binary bytes, `core.autocrlf`, `core.eol`, staged and working `.gitattributes`, required clean/smudge filters and LFS pointer bytes versus materialized content. Include `core.filemode`, executable changes, `core.symlinks=false` link placeholders, gitlinks, case-only names, literal glob characters, non-ASCII, tabs/newlines and long Windows paths. For raw-object operations those same fixtures must produce stored bytes and modes without filter execution.

## Operation table

| Operation, caller and command | Frequency | gix mapping | Parity risk and differential assertion |
|---|---|---|---|
| Reader startup and `batch`: list `refs/replace/` with `for-each-ref --format=%(refname)`, probe `cat-file --batch-check=%(objectmode)` with empty stdin, then `cat-file --batch-command` for info/contents (OID, type, size, optional mode). | Replacement probe per new reader, mode probe once per process (T9), one child per eligible reader, many requests. | Repository ODB, `find_header/find_object`, tree lookup for mode. Protocol and capability probes disappear once all consumers move. | Existing replacements or probe failure disable batching. Root/preview changes reset reader, CR/LF/NUL expressions bypass it, missing/ambiguous answers fall back, malformed/dead child disables it. Compare against one-shot answers after ref moves and replacements, including a replacement added mid-session (current startup probe checks only once). Windows job object and Linux parent-death signal bound child lifetime, macOS takes one-shot path. |
| `rev`: batch info for simple expressions, otherwise `rev-parse --verify --quiet --end-of-options`. Catalog, plans, pin, recovery and checks resolve HEAD, branch/ref, peeled commit/tree, first parent and index expressions. | Per selected revision and each live-tip guard. | `rev_parse_single`, verify revspec coverage. | Re-read mutable refs/index on each boundary. Compare exact hex ID or error for abbreviated/ambiguous names, tags, unborn/detached HEAD, replacements, shallow parent and `:path` after restaging. |
| `branch` / candidate.branch_tip: `symbolic-ref -q HEAD`. Candidate.latest enumerates `for-each-ref --format=%(refname) refs/zodchi/candidates/<id>/`, chooses largest numeric round, resolves commit/tree. | Per branch guard T16. Per latest lookup (also reader prefix probes, distinguish by argument). | `head_name`, `references` prefix iterator, verify symbolic chain semantics. | Compare fully qualified name or None (non-success/empty stdout), numeric rounds 2/10, malformed names, no refs, packed/loose shadow and concurrent branch change between guards. |
| `entry_at/exists_at`: eligible batch info on commit:path, fallback `ls-tree -z commit -- path` with exact-name check. `show`: regular blob only, batch contents by ID or `cat-file blob id`. Review size queries in code_package and branch_review use `cat-file -s`. | Per claimed, screened, configured or attached path, including before/after lookups. | `find_tree` and tree entry traversal, `find_blob/find_header`. | Compare mode/type/id tuple, existence, byte length and exact binary bytes. Missing path versus unreadable tree, nested colon treeish, directory, gitlink and link (show yields None), replacement objects and borrowed blobs. |
| Recursive listings: design_material `ls-tree -r --full-tree -l -z head`, verify shared-build eligibility `ls-tree -r --name-only -z tree`. | Once per applicable design import or eligibility scan. | gix tree traversal + header sizes, verify listing order. | Compare ordered paths and parsed mode/type/OID/size including gitlinks and unusual names, and eligibility on lookup failure. |
| `blob_of/blob_of_file` for patch, writer guards: `hash-object --no-filters --stdin`, no write. File variant reads disk first. | Per pre/post image or guard, T4 at patch.rs:521. | `gix_object` object hash using repo hash kind (verify helper). | Compare raw hash on CRLF, pointer, binary and empty input, no new object, absent file gives None, other read errors propagate. |
| `changes`: `diff-tree -r -z --name-status --no-renames --ignore-submodules=none from to`. code_package finish also uses `diff --name-only --no-renames parent commit`. | Each tree validation, pin/source check or finish. T7+7+3 diff-tree at candidate, package_source and code_package. | `diff_tree_to_tree`, disable rewrites, project leaf changes. | Compare ordered status/path pairs, type/mode-only changes, rename as D+A, gitlink updates despite config. For name-only compare actual line quoting and splitting. |
| `index_mode/tracked_link`: `ls-files -s -z -- path`, first exact name. Check commit mode first, short-circuit if link. | Per path/mode guard. | `open_index`, gix-index entries by path/stage. | Compare first matching stage/mode, absent or conflicted entry, regular on disk with index or commit mode 120000. |
| `staged_paths` / candidate.index_transition: `diff --cached --name-only -z --no-renames base -- paths`. | Once per nonempty selection per comparison, T7+7 against distinct trees. | Fresh gix-index versus tree-derived index, verify path selection. | Compare ordered paths for staged deletion, mode, intent-to-add, conflicts, sparse dirs, unrelated staging, empty list (no call). Compare recovery decision for both bases. |
| `reset_index_paths`: `reset -q --no-refresh base -- paths`. | Each nonempty restoration before publication or resume, T3 at code_package:2648. | Replace selected entries from tree under user-index lock, verify extensions/flags. Keep Git initially. | Compare stages and mode/OID after partial reset, untouched staged entries and worktree bytes, no broad stat refresh, same lock failure and retry outcome. |
| `overlay_tree`: read candidate entries, `read-tree parent`, NUL `update-index -z --index-info` (zero ID deletes), `write-tree`, then `changes`. | Once per moved-tip combination, entries per approved path. | `edit_tree` on parent and write (verify file/directory collision behavior). | Private random `GIT_INDEX_FILE`, clean up after operation. Exact regular-blob modes and OIDs, reject other kinds, sorted actual changed paths must equal requested list. Compare tree ID, rejection and untouched user index. |
| `candidate_tree`: private `read-tree parent`, `add -A -f -- present`, optional `update-index --chmod=+x -- ...`, `write-tree`, check stray paths with `changes`. | Per proposed/check/writer tree, T9 write-tree, T3 add at one caller. | `index_from_tree`, filter_pipeline, write_blob, gix-index and tree writer (verify full add semantics). | Force-add ignored files, skip absent on both sides, preserve renamed executable, deletions, case-folded claim check. Compare tree IDs, clean filter calls/errors, disk/index isolation and scratch residue on failures. |
| `copy_commit`: `cat-file commit candidate`, validate literal tree/parent prefix and author header, replace first two lines, `hash-object -t commit -w --stdin`. | Once when rebuilding approved commit on a changed parent. | `find_object` and raw typed ODB write, verify validation. | Compare complete un-reencoded metadata/message and new OID, including unusual encoding and trailing LF. Reject wrong tree/base and extra parent. No signing or ref update. |
| `export/export_paths`: private `read-tree tree`, `checkout-index -f --prefix=dir/ -a` or `-- paths`. | Per fresh exported workspace or subset, empty selection only creates dir. | `index_from_tree` + gix-worktree-state checkout, verify selected paths and destination attributes. | Compare directory contents, smudged bytes, executability, symlink targets/placeholders, long paths, sparse paths, failures and absence of user-index changes. |
| Discovery: `rev-parse --show-toplevel` in checks, candidate reuse, code_package, acceptance plan, branch_review, verify, design_brief/material, asset_round, incident_triage, method_question, research, rubric_probe, unity_check. Direct zodchi-core/config.git_top uses Git in cwd with its own inherited environment. | Per workflow/root validation and on gateway discovery. T4 at checks:397. | gix discovery + work_dir, verify env/ownership and canonicalization. | Compare caller's canonical root or refusal/None from subdir, bare, linked worktree, moved/symlinked root and outside repo. |
| `init_snapshot` (candidate.prepare, checks/verify, review, acceptance): `rev-parse --show-object-format` and `--path-format=absolute --git-path objects`, `init --quiet --template= --object-format fmt`, write objects/info/alternates and copy fork marker. | Two queries and one init per new snapshot. T4 queries at candidate.prepare, T6 queries and T3 init at the checks caller. | `object_hash`, repo object store location, gix init options (verify hash/template support), explicit alternate file. | Compare format, absolute source ODB in linked worktree, shared reads and private writes, empty template, initial refs, failure on broken alternate. Test second-level alternate and reopen after temp-dir rename. |
| `is_fork/copy_fork_marker`: `remote`, optionally `config --local remote.upstream.skipDefaultUpdate true`. Candidate.prepare copies effective `config --get` user.name/email (fallback), core.autocrlf/eol (if present), sets local values and commit.gpgsign=false. | Per new snapshot/writer. T5 remote, T4 each identity reads, identity writes and line-ending reads across two preparations. | `remote_names/config_snapshot`, gix-config locked local writes (verify). | Compare upstream name with marker only, no URL/refspec leakage, effective values and exact fallback for blank/missing keys, precedence and repeated keys. Reopen snapshot and exercise actual add/reset. |
| Candidate.prepare `symbolic-ref HEAD refs/heads/flow-candidate`. Snapshot materialization `reset --hard --quiet --no-recurse-submodules <base/head>` in prepare, checkout_for_checks, verify, branch_review and acceptance/candidate. | Set HEAD once per fresh candidate, hard reset per checkout (T2 prepare, T3 checks caller). | gix-ref symbolic update + checkout/index/ref transaction (verify), keep Git. | Compare HEAD symbolic target, branch tip, reflogs, clean staged tree, working bytes and modes through filters, submodule stays unpopulated, partial failures. |
| `checkout_for_checks` creates parentless `-c user.name=Zodchi -c user.email=flow@localhost -c commit.gpgsign=false commit-tree tree -m …`. candidate.pin creates `commit-tree tree -p base -m label` unless base tree equal or ref already pinned. code_package publication uses `commit-tree tree -p parent -F -` with message bytes. | One per verification snapshot, new changed pin (T3), or new publication intent. | `new_commit/new_commit_as` or encode gix-object Commit and write only (verify). | Fixed Git author/committer env, timezone, message cleanup/newline and encoding. Compare raw commit/OID, parent count, no implicit HEAD movement. Preserve effective signing behavior at each site, fallback for signing. |
| candidate.pin `update-ref ref commit` then project `fetch --no-tags --no-write-fetch-head --no-recurse-submodules -- stage ref:ref`, verify commit/tree/base. Publication candidate.apply and code_package use `update-ref -m reason branch new expected-old`. | Per new pin T3 each, CAS per successful application/round or recovery. | `edit_references` / gix-ref expected old OID and reflog. Local fetch needs transport, negotiation, connectivity and ref update, keep program. | Test identical/existing/diverged pin, stale expected parent, locks, hook refusal, reflog identity/message and cut after CAS. Remove stage and prove all objects readable from project, no FETCH_HEAD/tag/submodule effects. |
| `dirty`: `status --porcelain=v1 -z -uall`. workspace_audit uses `-c core.fsmonitor=false --no-optional-locks status --porcelain=v1 --branch`. | Each cleanliness gate, each discovered Git directory for audit. | `status` with gix-status + dirwalk, verify porcelain projections. | Compare exact path vector including both sides consumed for R/C, ignore/tracked/untracked, submodule dirt, staged/worktree distinctions. Audit compares header and number of remaining lines or absent status. Monitor and index side effects matter. |
| branch_review `merge-base --is-ancestor base head`. | Once for review with package source. | `is_ancestor`, verify shallow/replace support. | Same true/false/error for equal commits, merges, unrelated, truncated and invalid history. |
| code_package.review_material and branch_review.review_diff: patch plus `--raw -z` for same trees, `diff --no-color --no-ext-diff --no-textconv`. Package uses literal claims and --no-renames. Branch review optionally switches literal pathspecs off for `:(exclude,literal)` exclusions and disables renames then. Oversize prompt measures individual file patches. | Two invocations per material/range, one extra per included file on oversize branch review. | gix-diff has structural and blob diff primitives. No confirmed byte-equivalent Git patch renderer, keep program. | Compare entire ordered raw and patch byte streams as consumed, paired rename headers, modes, abbreviated IDs, diff algorithm/config, binary attributes, quoting, hunk context and final screened attachments/digests. |
| agent.rs writer baseline: export then `init -q --template= -b flow-writer`, copy marker, `add -f -A -- .`, `-c user.name=… -c user.email=… -c commit.gpgsign=false commit -q --no-verify --allow-empty -m …`, `diff --quiet --exit-code`. Collect mode changes via `diff HEAD --summary --no-renames`. | Once per new writer workspace, summary per inspection. | Init, index, filters, commit and status/diff composition (verify), keep program initially. | Compare branch, even empty root commit, tree, effective identity and worktree/index clean decision, mode-change summary and exec list. Record actual hooks including post-commit; --no-verify bypasses only specified hooks. |
| code_package, incident_triage, method_question, research and rubric_probe gates, plus direct zodchi-core/job.ensure_ignored: `check-ignore -q -- .agent-tmp/gateway/`, literal pathspecs off. checks.ignored_cache: `-c core.excludesFile= check-ignore --no-index -q -- entry/`, same override. | Once per gate/job and per considered cache directory. | `excludes`/gix-worktree ignore stack (verify index handling). | Compare 0/1/error with tracked dirs, nested negation, trailing slash, global excludes and .git/info/exclude. Compare each workflow gate on nonzero exit. Core job distinguishes status 1 from an operational error. |
| checks.rs discovers Git installation via direct `git --exec-path` for tool discovery. | Per find_bash on Windows when ZODCHI_BASH is unset or empty. | No equivalent for location of the installed program's helpers. | Keep Git, compare path or fallback when absent. |
| zodchi-cli/build.rs: symbolic HEAD, absolute `rev-parse --git-path` for HEAD/index/packed-refs/reftable/loose branch, `ls-files -z --cached --others --exclude-standard`, verify HEAD^{commit}, porcelain status with normal untracked. release/bundle.rs checks `rev-parse --show-prefix`, verified HEAD and same status. | Zero per engine round, per build/provenance or release. | Keep Git. Analogues are repo paths, prefix, head, index + dirwalk/status. | Both disable optional locks and remove four repo/index env vars. Compare Cargo watch set, revision stamp/dirty suffix, top-level and clean release decisions including linked worktrees, ignored output and absent Git. |

The direct Git clients in Rust integration tests (guards, core, characterization and child_adapter), reader tests and Git fixture commands in the JS e2e driver/scenarios remain independent program oracles. Build, release, CI selection and the publish guard in scripts/check.mjs also have their own Git lifecycle. Their starts earn no engine migration credit.

## Rollout budget

Use the supplied post-batch trace (13.3 s inclusive Git time out of 20.9 s). The earlier 282-start, 11.8 s excerpt and the 157-scenario, 1,341.5 s serial ledger describe different samples. For a first estimate use 40 ms per eliminated Windows process, capped at measured inclusive time for the selected rows. Deduct repository opening, traversal and writes when measured. Below are disjoint examples from the top 25 only. Each suite illustration assumes **ten equivalents of that group's counted calls** spread over the suite, a sensitivity case, not an observed workload. [E2E measurement ledger](e2e-speed-plan.md)

| Order and adoption gate | Counted starts in isolated-apply | Gross isolated estimate | Illustrative serial suite |
|---|---|---|---|
| 1. Branch/prefix queries, raw hashing, tree changes and header/entry reads. Retire the reader probes only once all batch consumers migrate. | 16 symbolic-ref + 7 for-each-ref + 17 diff-tree + 4 hash-object = 44, then 9 mode probes | ~1.76 s across the four command groups (1.765 s inclusive), plus up to 0.338 s for probes. Batch-served reads contribute zero starts. | ~17–21 s |
| 2. Discovery, snapshot format/path, effective config reads and fork lookup, once linked-worktree and alternate fixtures pass. | 4 top-level + 10 snapshot rev-parse + 8 config reads + 5 remote = 27 | ~1.00 s (1.000 s inclusive) | ~10 s |
| 3. Compare staged paths read-only. Gate private tree editing separately on exact tree IDs. Enable candidate write-tree only after private-index compatibility. | 14 cached diffs, then 9 private write-tree | ~0.56 s + ~0.36 s | ~5.6 + 3.6 s |
| 4. Private commit creation and pin ref write after metadata/reflog/hook parity. | 3 commit-tree + 3 update-ref | ~0.24 s | ~2.4 s |
| Retain fetch, hard/path resets, add, init, local config writes, porcelain/patch/checkout and live ref publication until independently justified. Keep tool/build/release commands. | Fetch alone T3 / 658 ms. Starting three processes accounts for ~120 ms at the nominal rate. | 0 s budgeted | 0 s |

Group 1's seven for-each-ref starts at candidate.rs:173 are reader replacement probes reached via rev(reference). Credit their 265 ms only when the reader can retire alongside its mode probes. Before that point the branch, hash and tree-diff rows alone represent 37 starts, roughly 1.48 s. For suite budgeting collect counts by backend, site and argv shape with Cargo excluded, including resumes and skipped stages. For group g, serial saving is the sum of its eliminated calls times the measured old-minus-new cost on each platform. For parallel runs use the change in the longest shard. There is no full-suite group histogram in either trace. The isolated projection totals roughly 4.3 seconds before library costs; neither all 13.3 seconds nor that projection multiplied by 157 is a defensible suite forecast.

## Dependency and first-package questions

Use `default-features = false`. Price `sha1`, `revision` and `index` first, test `sha256` for format parity. Verify the feature gate on tree diff/editor at the chosen version. Add `attributes`, `excludes`, `dirwalk`, `status`, `blob-diff` or `worktree-mutation` only for a group that uses it. Keep transport, HTTP/TLS, credentials and optional native acceleration out of the estimate. Allow roughly **tens of seconds to a few minutes** extra for a clean optimized build and **1–5 MiB** extra stripped binary as planning estimates. These are unmeasured and depend on shared crates, target, LTO and selected features.

1. Which compatible version and feature closure fits the workspace MSRV and release lockfile? For win32-x64, linux-x64, darwin-arm64 and darwin-x64 expect the local-only Rust implementation to be viable without compiling additional C sources. Verify each on its actual release triple with the existing linker/SDK. A Rust implementation alone does not establish a C-free transitive graph or remove existing workspace native dependencies. Record before/after clean and incremental Cargo timings, feature trees, native build steps and stripped artifact bytes on all four.
2. Which repositories require early dispatch to Git? Exercise SHA-256, alternate chains, reftable, split/sparse indexes, partial/shallow clones and live replace refs. Can handles observe config, refs, index and alternates as freshly as the one-shot oracle while preserving preview's read-only guarantees?
3. Can the library reproduce filter configuration, EOL/encoding conversion, LFS failure modes, case-only renames, long Windows paths and link/executable handling at each actual checkout/add site? If a hook, external filter, signer or lazy fetch would run, compare its exact invocation, ordering and failure effects with Git. Include reference-transaction and post-index-change hooks, templates and core.hooksPath. Retain Git for an unsupported path, selecting it before any library write.
4. Which index extensions survive a path reset, which locks and reflog entries survive a cut, and can an interrupted pin be retried without an incomplete reachable graph? Replay cuts after files/index/branch and a moved target before enabling publication.
5. How much latency remains after opening the repo and checking fallback conditions? Count starts and time typed operations on isolated-apply, one read-heavy review, a writer/check-heavy round and the full serial suite. Preserve program-only and dual-oracle modes for rollout and rollback.

## Source evidence for the inventory

The reviewed `rust/crates` tree ID is `c0a9269de4bf08017e91c492f9009dee864a2344`. Run these searches from the checkout root in PowerShell. They start from the executable name and wrapper entry points, independently of the subcommands listed in the operation table. Searching all receivers catches calls on snapshots and multiline method chains. Follow variable arguments back to their builders. The final search locates typed consumers, including trace sites that inherit their source location through `track_caller`.

```powershell
git rev-parse HEAD:rust/crates
rg -n -C 2 -g '*.rs' '\x22git\x22' rust/crates
rg -n -C 5 -g '*.rs' '(\.|Git::)(run_env|run|output|test)\(' rust/crates
rg -n -C 3 -g '*.rs' 'DIFF_ARGS|let mut (args|chmod|checkout) =|\bgit\(' rust/crates
$wrapper = 'rust/crates/zodchi-flow-engine/src/git.rs'
$methods = (Select-String -Path $wrapper -Pattern '^    pub(?:\(crate\))? fn (\w+)').Matches | ForEach-Object { $_.Groups[1].Value }
rg -n -g '*.rs' ('(\.|Git::)(' + ($methods -join '|') + ')\b') rust/crates
```

The executable-name search finds six production launch sites (including the shared engine launcher), five test launch sites, two trace fields and the workspace-audit result label. For the broader method search, inspect the receiver. For example, `batch.run` dispatches checks and `self.agent.run` in youtube_publish sends a request.

### Matching source excerpts

Line numbers are local to each file under `rust/crates`. The extracts include both direct arguments and the construction of dynamic commands. Repeated discovery and ignore probes share operation rows above.

```text
zodchi-flow-engine/src/git.rs
 371  match self.output(&["for-each-ref", "--format=%(refname)", "refs/replace/"], &[], None) {
 376  let modes = *MODES.get_or_init(|| self.output(&["cat-file", "--batch-check=%(objectmode)"], &[], Some(b"")).is_ok_and(|o| o.status.success()));
 377  let format = if modes { "--batch-command=%(objectname) %(objecttype) %(objectsize) %(objectmode)" } else { "--batch-command=%(objectname) %(objecttype) %(objectsize)" };
 379  command.args(["cat-file", format]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
 459  let mut c = command_without_window("git");
 460  c.arg("-C").arg(&self.root).args(["-c", "core.quotepath=false"]);
 462  c.env("GIT_TERMINAL_PROMPT", "0").env("GIT_LITERAL_PATHSPECS", "1");
 463  for key in ["GIT_INDEX_FILE", "GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"] {
 472  c.env("GIT_OPTIONAL_LOCKS", "0").env("GIT_NO_LAZY_FETCH", "1").args(["-c", "core.fsmonitor=false"]);
 488  c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
 500  let out = self.output(args, env, stdin)?;
 509  self.run_env(args, &[], None)
 515  let out = self.output(args, &[], None)?;
 529  Ok(self.run(&["rev-parse", "--verify", "--quiet", "--end-of-options", what])?.trim().to_string())
 535  let out = self.output(&["symbolic-ref", "-q", "HEAD"], &[], None)?;
 543  let text = self.run(&["status", "--porcelain=v1", "-z", "-uall"])?;
 571  let out = self.run(&["ls-tree", "-z", commit, "--", path])?;
 603  let out = self.output(&["cat-file", "blob", &id], &[], None)?;
 613  let out = self.run(&["ls-files", "-s", "-z", "--", path])?;
 622  let mut args = vec!["diff", "--cached", "--name-only", "-z", "--no-renames", base, "--"];
 630  let mut args = vec!["reset", "-q", "--no-refresh", base, "--"];
 648  let out = self.run(&["diff-tree", "-r", "-z", "--name-status", "--no-renames", "--ignore-submodules=none", from, to])?;
 674  let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
 675  let tree = self.run_env(&["read-tree", parent], &env, None)
 676  .and_then(|_| self.run_env(&["update-index", "-z", "--index-info"], &env, Some(entries.as_bytes())))
 677  .and_then(|_| self.run_env(&["write-tree"], &env, None));
 694  let original = self.output(&["cat-file", "commit", candidate], &[], None)?;
 704  Ok(self.run_env(&["hash-object", "-t", "commit", "-w", "--stdin"], &[], Some(&bytes))?.trim().to_owned())
 710  Ok(self.run_env(&["hash-object", "--no-filters", "--stdin"], &[], Some(bytes))?.trim().to_string())
 732  self.run_env(&["read-tree", parent], &env, None)?;
 740  let mut args = vec!["add", "-A", "-f", "--"];
 743  let mut chmod = vec!["update-index", "--chmod=+x", "--"];
 746  let tree = moded.and_then(|_| self.run_env(&["write-tree"], &env, None));
 769  let mut checkout = vec!["checkout-index", "-f", &prefix];
 778  let done = self.run_env(&["read-tree", tree], &env, None)
 779  .and_then(|_| self.run_env(&checkout, &env, None));
 793  "commit-tree", tree, "-m", "Flow verification snapshot",
 795  snapshot.run(&["reset", "--hard", "--quiet", "--no-recurse-submodules", head.trim()])?;
 801  let format = self.run(&["rev-parse", "--show-object-format"])?;
 802  let objects = self.run(&["rev-parse", "--path-format=absolute", "--git-path", "objects"])?;
 804  snapshot.run(&["init", "--quiet", "--template=", "--object-format", format.trim()])?;
 805  std::fs::write(dir.join(".git/objects/info/alternates"), objects)?;
 813  Ok(self.run(&["remote"])?.lines().any(|name| name == "upstream"))
 819  target.run(&["config", "--local", "remote.upstream.skipDefaultUpdate", "true"])?;

zodchi-flow-code-package/src/candidate.rs
  26  let refs = project.run(&["for-each-ref", "--format=%(refname)", &prefix])?;
  40  let top = stage.run(&["rev-parse", "--show-toplevel"])?;
  53  for (key, fallback) in [("user.name", "Zodchi"), ("user.email", "flow@localhost")] {
  54  let value = project.run(&["config", "--get", key]).unwrap_or_default();
  56  "config",
  65  for key in ["core.autocrlf", "core.eol"] {
  66  if let Ok(value) = project.run(&["config", "--get", key]) {
  67  snapshot.run(&["config", key, value.trim()])?;
  70  snapshot.run(&["config", "commit.gpgsign", "false"])?;
  71  snapshot.run(&["symbolic-ref", "HEAD", BRANCH])?;
  73  "reset",
 107  .run(&["commit-tree", tree, "-p", base, "-m", label])?
 111  stage.run(&["update-ref", &reference, &commit])?;
 113  "fetch",
 114  "--no-tags",
 115  "--no-write-fetch-head",
 116  "--no-recurse-submodules",
 117  "--",
 122  &format!("{reference}:{reference}"),
 169  let changes = git.changes(base, commit)?;
 173  || git.rev(reference)? != commit
 285  "update-ref",
 347  if git.branch()?.as_deref() != Some(branch) {
 362  let from_base = git.staged_paths(base, paths)?;
 363  let from_candidate = git.staged_paths(commit, paths)?;

zodchi-flow-code-package/src/code_package.rs
 754  let size = git.run(&["cat-file", "-s", &blob])?.trim().parse::<u64>()
 874  let length = git.run(&["cat-file", "-s", &blob])?.trim().parse::<usize>()
 933  let top_raw = git.run(&["rev-parse", "--show-toplevel"]).ok();
 991  match git.output(&["check-ignore", "-q", "--", ".agent-tmp/gateway/"], &[("GIT_LITERAL_PATHSPECS", "0".into())], None)?.status.code() {
2461  let tree = self.git.candidate_tree(&self.head, &self.claimed, &self.exec, &scratch);
2508  |staging| self.git.checkout_for_checks(&tree, staging));
2621  let made = self.git.run_env(&["commit-tree", &tree, "-p", &parent, "-F", "-"], &[], Some(message.as_bytes()));
2648  let changed = self.git.reset_index_paths(&commit, &from_commit);
2651  let moved = self.git.run(&["update-ref", "-m", &format!("zodchi flow {}: round {n}", self.args.label), &self.branch, &commit, &parent]);
2722  let files = self.git.run(&["diff", "--name-only", "--no-renames", parent, commit]);
3137  let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--no-renames", &self.base, candidate, "--"];
3139  let diff = self.git.run(&args)?;
3140  args.splice(1..1, ["--raw", "-z"]);
3141  let raw = self.git.run(&args)?;

zodchi-flow-engine/src/agent.rs
  74  writer.run(&["init", "-q", "--template=", "-b", "flow-writer"])?;
  76  writer.run(&["add", "-f", "-A", "--", "."])?;
  77  writer.run(&[
  78  "-c",
  79  "user.name=Zodchi",
  80  "-c",
  81  "user.email=flow@localhost",
  82  "-c",
  83  "commit.gpgsign=false",
  84  "commit",
  85  "-q",
  86  "--no-verify",
  87  "--allow-empty",
  88  "-m",
  89  "Flow writer workspace",
  91  if !writer.test(&["diff", "--quiet", "--exit-code"])? {
 224  .run(&["diff", "HEAD", "--summary", "--no-renames"])?

zodchi-flow-engine/src/checks.rs
  75  if let Ok(out) = command_without_window("git").arg("--exec-path").output() {
 397  let top = git.run(&["rev-parse", "--show-toplevel"])?;
 608  let out = snapshot.output(&["-c", "core.excludesFile=", "check-ignore", "--no-index", "-q", "--", &format!("{entry}/")],
 609  &[("GIT_LITERAL_PATHSPECS", "0".into())], None)?;

zodchi-flow-engine/src/verify.rs
 324  let top = Git::new(&directory).run(&["rev-parse", "--show-toplevel"])?;
 432  snapshot.run(&["reset", "--hard", "--quiet", "--no-recurse-submodules", commit])?;
 569  let files = git.run(&["ls-tree", "-r", "--name-only", "-z", tree]).ok()?;

zodchi-flow-engine/src/package_source.rs
 120  for (status, path) in git.changes(seed, head)? {

zodchi-flow-engine/src/patch.rs
 521  let now = git.blob_of_file(path)?;

zodchi-flow-branch-review/src/branch_review.rs
  31  const DIFF_ARGS: &[&str] = &["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
 108  let mut args = DIFF_ARGS.to_vec();
 110  args.extend(["--raw", "-z"]);
 113  args.extend([base, head, "--"]);
 114  return git.run(&args);
 116  let pathspecs: Vec<_> = excluded.iter().map(|path| format!(":(exclude,literal){path}")).collect();
 117  args.extend(["--no-renames", base, head, "--"]);
 119  git.run_env(&args, &[("GIT_LITERAL_PATHSPECS", "0".into())], None)
 147  let bytes = git.run(&["cat-file", "-s", &blob])?.trim().parse::<u64>()
 266  snapshot.run(&["reset", "--hard", "--quiet", "--no-recurse-submodules", head])?;
 382  let top = git.run(&["rev-parse", "--show-toplevel"])?;
 418  if source.is_some() && !git.test(&["merge-base", "--is-ancestor", &base, &head])? {
 607  let mut args = DIFF_ARGS.to_vec();
 608  args.extend(["--no-renames", &base, &head, "--", file]);
 609  let diff = git.run(&args)?;

zodchi-flow-acceptance/src/acceptance/candidate.rs
  74  snapshot.run(&["reset", "--hard", "--quiet", "--no-recurse-submodules", head])?;

zodchi-flow-acceptance/src/acceptance/plan.rs
 450  if fs::canonicalize(git.run(&["rev-parse", "--show-toplevel"])?.trim())? != repo {

zodchi-flow-design-brief/src/design_material.rs
  90  let top = git.run(&["rev-parse", "--show-toplevel"])?;
  96  let paths = git.run(&["ls-tree", "-r", "--full-tree", "-l", "-z", &head])?;

zodchi-flow-design-brief/src/design_brief.rs
 117  if fs::canonicalize(git.run(&["rev-parse", "--show-toplevel"])?.trim())?

zodchi-flow-asset-round/src/asset_round.rs
 149  if fs::canonicalize(git.run(&["rev-parse", "--show-toplevel"])?.trim())? != repo {

zodchi-flow-unity-check/src/unity_check.rs
  99  if fs::canonicalize(git.run(&["rev-parse", "--show-toplevel"])?.trim())? != repo {

zodchi-flow-incident-triage/src/incident_triage.rs
 591  let top = git.run(&["rev-parse", "--show-toplevel"])?;
 599  &["check-ignore", "-q", "--", ".agent-tmp/gateway/"],
 600  &[("GIT_LITERAL_PATHSPECS", "0".into())],

zodchi-flow-method-question/src/method_question.rs
 119  let top = git.run(&["rev-parse", "--show-toplevel"])?;
 127  &["check-ignore", "-q", "--", ".agent-tmp/gateway/"],
 128  &[("GIT_LITERAL_PATHSPECS", "0".into())],

zodchi-flow-research/src/research.rs
 124  if fs::canonicalize(git.run(&["rev-parse", "--show-toplevel"])?.trim())? != repo {
 130  &["check-ignore", "-q", "--", ".agent-tmp/gateway/"],
 131  &[("GIT_LITERAL_PATHSPECS", "0".into())],

zodchi-flow-rubric-probe/src/rubric_probe.rs
  88  let top = git.run(&["rev-parse", "--show-toplevel"])?;
  95  &["check-ignore", "-q", "--", ".agent-tmp/gateway/"],
  96  &[("GIT_LITERAL_PATHSPECS", "0".into())],

zodchi-flow-workspace-audit/src/workspace_audit.rs
 183  .run(&[
 184  "-c",
 185  "core.fsmonitor=false",
 186  "--no-optional-locks",
 187  "status",
 188  "--porcelain=v1",
 189  "--branch",

zodchi-core/src/config.rs
  88  let out = command_without_window("git").arg("-C").arg(cwd).args(["rev-parse", "--show-toplevel"]).output().ok()?;

zodchi-core/src/job.rs
  78  let status = command_without_window("git").arg("-C").arg(root).env("GIT_LITERAL_PATHSPECS", "0")
  79  .args(["check-ignore", "-q", "--", ".agent-tmp/gateway/"]).status();

zodchi-cli/build.rs
   8  let mut command = Command::new("git");
  41  let branch = git(source, &["symbolic-ref", "--quiet", "HEAD"]);
  42  let mut args = vec!["rev-parse", "--path-format=absolute"];
  43  for path in ["HEAD", "index", "packed-refs", "reftable"] {
  44  args.extend(["--git-path", path]);
  47  args.extend(["--git-path", branch.trim()]);
  49  let git_paths = git(source, &args)?;
  66  "ls-files",
  67  "-z",
  68  "--cached",
  69  "--others",
  70  "--exclude-standard",
  77  let commit = git(source, &["rev-parse", "--verify", "HEAD^{commit}"])?;
  80  &["status", "--porcelain", "--untracked-files=normal"],

zodchi-cli/src/release/bundle.rs
 140  let mut command = command_without_window("git");
 157  if !git(source, &["rev-parse", "--show-prefix"])?.is_empty() {
 160  git(source, &["rev-parse", "--verify", "HEAD^{commit}"])
 167  &["status", "--porcelain", "--untracked-files=normal"],
```
