# Release sequence

Use this workflow with an existing release-owner decision covering a stable
version and an exact reviewed GitHub pull request head. It uses the local Git,
GitHub CLI and Zodchi, and makes no model calls.

```sh
zodchi flow release-sequence --args release.json --dry-run
zodchi flow release-sequence --args release.json
zodchi flow status <run-id>
zodchi flow release-sequence --resume <run-id>
```

The dry run validates the argument shape and prints the ordered steps and
pinned targets without opening a checkout or contacting GitHub. Both start and
resume accept an optional `--detach`. Resume uses the original plan. Flow
keeps one sequence per GitHub repository and version in its journal home.

Use the [catalog example](../workflows/catalog.json) as the argument template.
Set `repo` to the absolute checkout root. The owner-approved `releasePlan`
includes the approval reference, GitHub repository, version, full source and
main refs, both exact commit SHAs, independent GitHub reviewer login, one or
more distinct numeric PR Actions workflow IDs, release Actions workflow ID,
platform and the complete set of release asset names. An optional
`pullRequest` pins an existing PR number. The inline approval attests to the
owner's external decision. The workflow separately checks the review in GitHub.

For this repository, replace the catalog's example IDs with the numeric IDs
for [Checks](../.github/workflows/ci.yml) and
[Release](../.github/workflows/release.yml). Use Checks as the only
`prCiWorkflows` entry and key `prCiJobs` by that ID with the three protected
job names `test (windows-latest)`, `test (macos-latest)` and
`test (ubuntu-latest)`. The Release workflow publishes from the version tag.
A repository with multiple PR workflows lists all required workflow IDs and
can declare job names for any of them.

## Evidence and prerequisites

1. Use a same-repository source branch whose exact commit descends from the
   approved main SHA. Configure `origin` fetch and push for the approved
   GitHub repository and authenticate Git and `gh`. Keep the checkout's
   local symbolic `refs/remotes/origin/HEAD` pointing at the local tracking
   branch for the approved main parent throughout the run. The trusted commit
   must already declare a valid `levels.release` policy. For GitHub CI,
   commit `levels.release.github` on that trusted parent, including the
   repository ID, workflow ID and path, branch, and required push jobs and
   steps described in the [release verifier guide](verification.md#verify-a-release-commit).
   Set `finalCiWorkflow` to the committed workflow ID. The current
   [project policy](../.zodchi/verify.json) declares CI mode. It needs
   provider settings on the approved parent before a release can start.
2. The sequence uses the unique PR for that source branch or opens it if
   absent. It requires an independent approval from the pinned reviewer on
   the exact PR head. It checks the latest relevant run for each pinned
   Actions workflow on that head, source branch and PR. Each must have
   completed successfully. If `prCiJobs` lists jobs for a workflow, every
   named job must have a unique successful result in that run's current
   attempt at the same head. Flow reads all run and job pages with
   `gh api --paginate --slurp`. The GitHub merge request includes the exact
   head SHA. The resulting commit must be the remote main tip, have the
   approved main commit as its sole parent and have the reviewed tree.
3. The sequence requires the [release gate](verification.md#verify-a-release-commit)
   receipt for the squash commit and tree. It runs or resumes the linked
   release verifier and requires its engine-owned receipt. For configured
   GitHub CI, the verifier checks the committed policy's required jobs and
   steps and confirms the exact squash SHA and tree. The sequence matches the
   receipt's repository and workflow IDs and its run and attempt against the
   latest successful `push` run on the approved main branch. While the
   verifier is waiting, `neededEvidence` reports its run ID and any observed
   Actions evidence. Resume the sequence to refresh that verification.
4. After the gate passes, the sequence pushes an annotated `vX.Y.Z` tag
   or recognizes the matching annotated tag on resume. It verifies the
   release workflow's successful tag push run on the same commit, and
   requires a published stable release and the exact asset set with GitHub
   SHA-256 metadata. It downloads the selected platform's CLI and bundle and
   checks both sizes and digests. The other assets are checked against
   published metadata. The release workflow publishes using the tag trigger.
5. The native release installer runs against an isolated managed Zodchi home
   in the run journal. It registers no clients. The sequence checks the
   installed binary and launcher against the published CLI digest and checks
   the managed release report and executable's version.

## Stops and recovery

Use the same run ID to resume after review, CI or publication evidence becomes
available. A stopped run reports its stage and reason. Status also shows saved
receipts and effects awaiting reconciliation. The journal records the approved
arguments and digest, and each irreversible action has a durable intent and
effect before it starts. If the linked verifier already issued a passing
receipt and GitHub subsequently supersedes its attempt, the sequence stops
before tagging and reports the mismatch. The saved verification run stays
pinned. A resumed run reconciles a created PR by its marker,
the squash by the pinned PR and parent/tree, the tag by its object and peeled
commit, and installation by the independently read isolated launcher and
binary. If matching evidence is missing, inspect the effect in GitHub or the
isolated home. Resume checks for the outcome without repeating the action.
The sequence accepts no forced rerun.

Keep main at the squash commit until installation is verified. GitHub's merge
endpoint compares the PR head but has no parameter for the expected main SHA.
The sequence checks main before sending the merge and checks the parent and
tree afterward. A concurrent main update can leave a merged PR and prevent
the release. Review and resolve that outcome before beginning another release.
A conflicting preexisting PR or tag, moved ref, red CI or digest mismatch
stops the run. Preserve an inconsistent download for inspection before
restoring the expected file.

The release-sequence tests use disposable journals and a fake remote for
ambiguous effects, CI and drift refusals, digest mismatch, and resuming a
pending verification through the provider receipt format. The CLI tests
exercise the catalog, argument validation and dry-run routing.

