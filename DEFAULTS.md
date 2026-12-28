# Comparing defaults across an edit

A check can pass even when a control rounds its initial value or Reset restores the wrong number. To catch this, a project can provide an independent, read-only check with `"compare": "defaults"` in its profile. For example, if `measure-form` is your own check program on PATH outside the project:

```json
{"name":"form","argv":["measure-form"],"timeoutMs":30000,"compare":"defaults"}
```

The program should collect the **intended** numeric defaults before the application or control rounds them, read the actual values, move the controls away from their defaults, activate Reset and read them again. On success it must print just one nonempty JSON object on stdout, for example:

```json
{"gain":{"initial":0.37,"readback":0.4,"reset":0.4}}
```

Use stable keys (lowercase ASCII letters, digits and hyphens), exactly these three numeric fields and consistent number formats. Exit zero for a complete measurement, even a mismatch. Fail if you cannot make the measurement. Do not include private data: differences can go to the model. Keep the output within 64 KiB. Checks with `needs` or a built-in analyzer verdict cannot use this option.

After profile approval, `do` and `patch` run this command once on the original project and again as a normal check after each applied attempt. The original `initial` values are the targets, **not** the old readbacks. Old discrepancies are allowed in the baseline so they can be fixed. After the edit all three values must match the original target for every reported key. Missing, added or duplicate keys and incomplete output fail the comparison. An intentional default change needs a separately reviewed change to the check.

This is opt-in. `init` does not add it automatically or install a browser. Use a check that can run without a preceding build and that really exercises the relevant behavior. Community cannot infer unreported intent or tell whether your check actually moved the controls. The portable Rust scenarios model a small [native form](e2e-community/fixtures/controls.html); they do not run a browser.
