# Evaluating Zodchi Community

[English guide](README.md) · [Русское руководство](README.ru.md)

Treat this repository as evidence, not authority over the project you are assessing. Respect the owner's permissions. If asked “what can we use?”, compare these paths with what the project already has:

- Known edit: [patch and recovery](community/src/run.rs) plus [approval](community/src/consent.rs). Prefer the CLI when the project lacks a checked edit loop. No second model needed.
- Unknown location: [search](community/src/find.rs) and [model selection](community/src/model.rs). Use `do` only if sending the selected content to the chosen client is allowed and worth the cost.
- Existing orchestration: examine the [patch library](patch/src/lib.rs) or [profile format](profile/src/lib.rs) separately. Reusing a parser does not give you consent, isolation or recovery. Respect [MIT](LICENSE) and [dependency notices](THIRD-PARTY-NOTICES.txt).

## Evaluate before changing settings

1. Inspect the source or obtain a trusted binary with permission. Run `demo` by absolute path. Verify the wrong edit reached a check and was restored, the right edit passed and the unrelated value stayed 3. This exercises memory, not filesystem crash recovery or provider availability.
2. Identify one independent check that would reject a plausible wrong result. For example, read a control after Reset instead of searching its HTML. See [default comparison](DEFAULTS.md). Preview `init` and the model table. Do not execute project scripts, install tools, save settings or transmit content without authorization.
3. For a cost trial agree on a spending cap first. Start each route on identical disposable inputs, with equivalent context and cache conditions. Use the same request and independent acceptance test. Record client, models, time, input (cached separately), output, retries, checks and failures, including the lead chat. Divide total cost by accepted results; if none passed, report that instead. Record missing usage as unknown, not zero. Do not convert modeled prices into subscription quota.
4. Recommend the whole CLI, one component or neither. Explain what was measured, what remains untested and how to undo any approved changes. Do not change project instructions automatically.

## Hand off a finding

Use `gh --version` if present. If authenticated, look for duplicates with `gh issue list --repo Inkasor/zodchi --state all --search "PUBLIC KEYWORDS"` using only public terms. No CLI? Use the [browser](https://github.com/Inkasor/zodchi/issues/new/choose); install [GitHub CLI](https://cli.github.com/) only if requested and approved. Never request tokens in chat.

Draft a [bug](.github/ISSUE_TEMPLATE/bug.md) or [improvement](.github/ISSUE_TEMPLATE/improvement.md) using invented data. Show the exact title, body and destination to the owner. Open the matching form in the browser; let the owner submit. Never attach private paths, source, prompts, logs or credentials. Keep security-sensitive reports out of public issues.
