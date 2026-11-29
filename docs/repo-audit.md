# Compare repositories at pinned commits

`repo-audit` answers the owner's comparison questions using only named files from two local Git commits.

```json
{
  "left": {
    "repo": "/projects/implementation-a",
    "commit": "0123456789abcdef0123456789abcdef01234567",
    "files": ["src/parser.rs"]
  },
  "right": {
    "repo": "/projects/implementation-b",
    "commit": "89abcdef0123456789abcdef0123456789abcdef",
    "files": ["lib/parse.rs", "lib/errors.rs"]
  },
  "questions": ["What does each parser return for empty input?"]
}
```

Use absolute checkout roots and the full object ID of a locally available commit on each side. Use the exact repository-relative file path with forward slashes. A path must identify a regular file in the pinned tree. Directory entries, symlinks and submodules are refused. Git reads raw objects with replacement refs and lazy fetching disabled. Use a Git installation that supports `--no-lazy-fetch`.

Supply one to five questions of up to 4,000 UTF-8 bytes each and one to sixteen distinct UTF-8 files per side, up to 64 KiB per file and 512 KiB for the assembled analyst prompt. The checkout contents can change before or during the run. The workflow uses the specified commit and preserves its source line numbering.

```text
zodchi flow repo-audit --args audit.json --dry-run
zodchi flow repo-audit --args audit.json
zodchi flow status <run-id>
zodchi flow repo-audit --resume <run-id>
```

The dry run shows the questions, resolved checkout roots, commits, paths, blob IDs and line counts. It creates no run and makes no analyst call. Add `--detach` to a regular start or resume to run in the background. See `zodchi flow repo-audit --help` for the catalog entry.

A regular run uses the installed `research-expert` text role in expert mode with a comparison-specific prompt and response schema. It sends only the screened questions and selected, numbered lines. The local Codex expert has no tools. Use the `researchExpert` entry in the global model table or in `args.models` to select a local Codex model and effort. Keep the Zodchi journal, Codex executable and account directories outside both checkouts.

Configure the private-words file as for [research](research.md). The owner can set `"allowNoScrub": true` to authorize a missing or empty file. Screened source lines retain their position as unavailable evidence.

The result points to `repo-audit.json` in the run journal. Each question has findings, gaps, or both. A finding carries citations from both sides. Each citation records the side, literal path, full commit ID and inclusive one-based `startLine` and `endLine`. The workflow checks that each range is within the supplied lines and contains no withheld evidence. Invalid citations stop the run. The report records gaps when the supplied evidence does not answer a question. To include another source, have the owner explicitly approve a revised allowlist and start a new run.

Resume uses the original material and receipts. A safely queued job or saved answer can be recovered under the original key. A missing or ambiguous receipt stops the run with its job key. Inspect that outcome before authorizing a new attempt.
