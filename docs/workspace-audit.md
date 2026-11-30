# Workspace audit

The native workflow inventories an explicitly named directory. It records hashes without copying source contents to the journal. The report lists files, directory fingerprints, Git checkout state and unreadable items. Git checkouts and links are available for inspection.

```text
zodchi flow workspace-audit --args /absolute/path/audit.json --detach
zodchi flow status <run-id>
zodchi flow reply <run-id> --file /absolute/path/decision.json
zodchi flow workspace-audit --resume <run-id>
```

Supply an absolute `root`. For a verified archive copy, also name an absolute `archive` path in an existing directory outside the audited root and Git checkouts. That archive path must be new. The workflow waits at the inventory until the owner replies with `{"inventorySha256":"<digest>","copy":["exact-name.txt"]}`. Eligible items are regular top-level files identified as archivable in the report.

With `search` enabled, an archive destination containing a private term is refused before a journal is created, and the refusal identifies the term by its index in the configured list.

The archive contains a copy and the workflow returns its hash. The workflow verifies the source against the inventory before copying and verifies the output after writing. Changed sources are skipped. The native archive step preserves the originals. Use the workspace-audit skill for an owner-authorized removal, including the in-use and duplicate-copy checks.

## Private term search

Optionally add `"search": {"terms": "/absolute/path/terms.txt", "exclude": ["cache", "**/generated"], "maxFileMb": 8}` to the arguments. `terms` may instead be `"private-words"`, using `ZODCHI_DENYLIST` or the Zodchi home `private-words.txt`, as the prompt scrubber does. Terms are nonempty trimmed lines; indices are one-based line numbers in that file, including blank lines. Matching is case-insensitive Unicode lowercase matching. `maxFileMb` defaults to 8 MiB and must be a positive integer. Exclusions are relative paths or globs (`*`, `**`, `?`); matching directories are pruned before search. Search skips links, `.git` internals, files over the limit, files with NUL bytes and non-UTF-8 files.

`inventory.json` gains `search.files`: each matching file has a relative `path`, `pathSha256` (SHA-256 of the original slash-separated relative path), `bytes`, `sha256` and `terms` entries with `index`, `count` and one-based `lines`. `search.summary` gives `index`, `files` and `matches` for each term; `search.uninspected` counts search read failures. Terms and matching text are never recorded. Occurrences in dynamic metadata are replaced with `[term N]`; path fingerprints distinguish redacted paths. The audited root and Zodchi's own journal and home paths are owner- or system-supplied and are not redacted. Keep the terms file locally to map indices back to terms.

When search is enabled, use the `pathSha256` of each eligible top-level item in the archive reply's `copy` array instead of its displayed path; do not send original private names in replies. The archive still uses original names, while receipts use redacted paths.

If a search run was interrupted before writing its inventory, start a new workspace audit with the original arguments. The same restart is required for an older run with no inventory and no record of whether search was enabled.
