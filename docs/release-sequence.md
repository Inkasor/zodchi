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
main refs, both exact commit SHAs, independent GitHub reviewer login, two
distinct numeric PR Actions workflow IDs, release Actions workflow ID, platform
and the complete set of release asset names. An optional `pullRequest`
pins an existing PR number. Supply `finalCiWorkflow` for a CI release
policy. The inline approval attests to the owner's external decision. The
workflow records the attestation and checks the review in GitHub.

## Evidence and prerequisites

1. Use a same-repository source branch whose exact commit descends from the
   approved main SHA. Configure `origin` fetch and push for the approved
   GitHub repository and authenticate Git and `gh`. Keep the checkout's
   local symbolic `refs/remotes/origin/HEAD` pointing at the local tracking
   branch for the approved main parent throughout the run. The trusted commit
   must already declare a valid `levels.release` policy.
2. The sequence uses the unique PR for that source branch or opens it if
   absent. It requires an independent approval from the pinned reviewer on
   the exact PR head. It checks the latest relevant run for each pinned
   Actions workflow on that head, source branch and PR. Each must have
   completed successfully. The GitHub merge request includes the exact head
   SHA. The resulting commit must be the remote main tip, have the approved
   main commit as its sole parent and have the reviewed tree.
3. The sequence requires the [release gate](verification.md#verify-a-release-commit)
   receipt for the squash commit and tree. For a local policy it runs or resumes
   the linked release verification and validates its engine-owned receipt.
   For CI policy it requires the exact workflow's successful `push` run on
   main at the squash SHA and reports the run ID and attempt in
   `neededEvidence`. The current release verifier cannot issue a CI-bound
   receipt. The sequence stops before tagging, pending a provider in
   `rust/crates/zodchi-flow-engine/src/verify/release.rs` and release-gate tests
   such as `rust/crates/zodchi-flow/tests/release_gate.rs`. If the
   provider needs to declare trusted workflow identities in the committed
   policy, it also needs `rust/crates/zodchi-flow-engine/src/verify/levels.rs`.
   Ordinary verify and PR CI evidence cannot satisfy the release gate.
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

The repository running the release needs both PR workflow identities and a
committed release policy. In this checkout, adding a second PR workflow or
committing a release policy would require changes under `.github/workflows/`
or `.zodchi/verify.json`. Those are separate from the sequence.

## Stops and recovery

Use the same run ID to resume after review, CI or publication evidence becomes
available. A stopped run reports its stage and reason. Status also shows saved
receipts and effects awaiting reconciliation. The journal records the approved
arguments and digest, and each irreversible action has a durable intent and
effect before it starts. A resumed run reconciles a created PR by its marker,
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
ambiguous effects, CI and drift refusals, digest mismatch, and the CI receipt
handoff. The CLI tests exercise the catalog, argument validation and dry-run
routing. CI-enabled release completion also depends on the provider described
above.

