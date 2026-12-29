# Zodchi Community

[Русский](README.ru.md) · [Download](https://github.com/Inkasor/zodchi/releases) · [For agents](FOR-AGENT.md) · [Feedback](https://github.com/Inkasor/zodchi/issues/new/choose)

**Spend less of your main chat's context on file searches and repeated edits.** Use that conversation to decide how a game, form or report should work. When it's time to change the project, Zodchi Community helps your assistant make a small edit and verify it on your computer.

Say you ask: “Reset the sound effects to 37% but leave the music alone.” If your assistant knows the edit, it can check it without another model call. If it needs to find the files, it can delegate the work to a less expensive model. You stay in the same chat and see what changed and which checks passed.

**Free · Open source · [MIT](LICENSE)**. Standalone for Windows, macOS and Linux. No Git required. Model calls use your client's allowance.

```mermaid
flowchart LR
  A[Your chat] -->|Known edit| B[patch · no model]
  A -->|Task only| C[do · find and edit]
  B --> D{Project checks}
  C --> D
  D -->|Pass| E[Show changes]
  D -->|Fail| F[Restore original]
```

## What can it save?

On familiar code, three tasks with `patch` cost an estimated **$0.43 instead of $1.18**, about 64% less. On unfamiliar code `do` also cost less, but some results needed more work.

| Three game tasks in Codex | Without Community | With Community | Accepted without / with |
|---|---:|---:|---:|
| Familiar code, `patch` | $1.18 | $0.43 | 6/6 · 3/3 |
| Unfamiliar code, `do` | $1.80 | $0.67 | 9/9 · 4/6 |

Historical trials, not measurements of this release. Costs are normalized to a three-task series in a 140k-token session, including lead chat and cache, excluding initial warm-up. Acceptance counts cover all attempts. These are modeled prices, not invoices or subscription quota savings.

Per accepted result, familiar code cost about 39¢ without Community and 14¢ with `patch`; unfamiliar code cost 60¢ and 34¢ with `do`. This includes failed attempts but not future rework. Token savings were not measured separately.

<details><summary>Agent: test the benefit on this project</summary>

Look for equivalent checks and rollback first. Agree on a spending cap. Compare the usual workflow with Community from identical starting states on the same task with one independent acceptance criterion. Count the lead chat, searches, retries and failures. Show time and cost per accepted result. Say if the evidence shows no advantage. [Method](FOR-AGENT.md).

</details>

## Try before installing

[Download the archive for your system](https://github.com/Inkasor/zodchi/releases), extract it and ask: **“Show me Zodchi rejecting a wrong edit and accepting the right one. Don't install anything.”** The `demo` needs no project, Rust, network or model login.

<details><summary>Agent: run the demo</summary>

Verify the source of the binary. From the extracted directory run `./zodchi-community demo` (PowerShell: `.\zodchi-community.exe demo`). Check the exit code and output: 374 failed an actual check, the original was restored, 375 passed, the neighboring limit stayed 3 and model calls were zero. This is an in-memory exercise, not a test of disk recovery or model quality.

</details>

## Install

Ask: **“Show me where Community will go and which skills it will add. Ask me first.”** For `do`, sign in to Codex or Claude Code in the environment where the program runs. Use the Linux build inside WSL.

<details><summary>Agent: install with consent</summary>

Run the binary by absolute path with `install`. Show the destinations. With consent repeat with `install --yes` to install the program and skills, not permissions. Optionally preview `install --codex-rules` and confirm separately with `install --yes --codex-rules` for Codex prompts for `do` and `patch`. Stop if existing files differ. Do not replace them. Restart the assistant after installation.

</details>

## Who does the work?

Your lead model (for example, Astra) stays in the chat. `patch` calls no model. `do` can use a different model for each role. A more capable delegate may reduce the savings.

| Role | Codex | Claude Code |
|---|---|---|
| Search `search` | gpt-6-luna · high | claude-haiku-5-5 · medium |
| JS, TS, Python `simple` | gpt-6-luna · high | claude-haiku-5-5 · medium |
| Other `ordinary` | gpt-6.1-terra · medium | claude-sonnet-5-6 · low |
| 1C, OneScript `strong` | gpt-6.3-astra · medium | claude-sonnet-5-6 · low |

These are defaults. `zodchi-community models` shows effective settings. Detecting a client does not verify login or model availability.

<details><summary>Agent: suggest settings</summary>

Show `models`, compare with the table and ask which subscriptions are available. Offer to keep the defaults or change one role. For example, with permission: `zodchi-community models --set simple codex:gpt-6.1-terra:medium`. Verify with `models`. `models --reset` clears all user overrides. `ZODCHI_COMMUNITY_MODEL` takes precedence across roles. With default routing, explicitly named files that exceed the simple model's window can move to the ordinary tier.

</details>

## First time in a project

Ask: **“Connect Community. Show me which checks fit this project and what each will catch.”** You decide which commands to allow. You may decline any missing tool.

<details><summary>Agent: preview, try and save checks</summary>

1. Run `init`. Show models, commands, sources, `isolation`, `try_argv` and `check`. A null `try_argv` means no trial. `--browser` and `--no-browser` change selection, not permission.
2. With consent repeat with `--try PLAN`, substituting `plan`. This does not save a profile. Show the results.
3. After approval for future runs replace `--try PLAN` with `--write RECEIPT` using the returned `receipt`. This saves only passing checks without repeating them. Keep the same project and flags. Restart at preview if anything changes.
4. For a refused existing profile show the entire `review`. Only after approval use `init --trust REVIEW` with the `approval` digest. Do not edit project instructions without separate consent.

</details>

## Example: change the retry delay

In our Rust test project, the `contract` check requires a 375 ms delay and exactly three attempts. With the profile already approved, the agent passes this to `zodchi-community patch` on standard input:

```text
*** Begin Patch
*** Update File: retry.rs
@@
-pub const DELAY: u32 = 125;
+pub const DELAY: u32 = 375;
*** End Patch
```

With 374 instead of 375 compilation fails and `retry.rs` is restored byte for byte. With 375 the result is `state: changed`, `calls: 0`. The check reads both constants but does not measure elapsed time.

## What a passing check means

- A **build** catches incompatible code. **Linters and analyzers** flag suspicious patterns. They don't know the author's intent.
- A **test** can verify a calculation. A **browser scenario** can press Reset and read both actual controls. Finding `37` in the source proves neither. [Compare defaults](DEFAULTS.md).
- Check `checks` and `not_run`: for example, the 1C analyzer skips edits with no changed modules. If nothing applies, the edit rolls back. After interruption or conflict inspect recovery before retrying.

For 1C projects, a `bsl-analyzer analyze` check with JSONL output can include `"codes": ["UnresolvedBareCall"]`. Review the extra codes before approving the profile. Community compares the result with the original modules. Try this on your configuration first: the analyzer may lack project metadata.

## Safety

Checks run project code, including scripts and plugins. Under `isolation: none` they run with your rights. `do` sends selected content to the provider. Filters cannot guarantee that secrets are absent. Review the profile and protect additional paths. Community never commits or pushes. [Approval and limits](SAFETY.md).

## Feedback

[Report a bug](https://github.com/Inkasor/zodchi/issues/new?template=bug.md) · [Suggest an improvement](https://github.com/Inkasor/zodchi/issues/new?template=improvement.md). Your agent can prepare a synthetic example and open the form. **You submit it.** Keep secrets, private code and vulnerabilities out of public issues.

<details><summary>Agent: prepare feedback or uninstall Community</summary>

For feedback check `gh --version`, look for duplicates, preview the text and open the browser form. Without `gh`, the browser is enough. Install the CLI only with consent. [Details](FOR-AGENT.md).

Before removal check for pending recovery. Show the list and ask first. Remove only installed `skills/zodchi-community` under `~/.codex`, `~/.claude`, `~/.freehand`, optional `~/.codex/rules/zodchi-community.rules` and `ZodchiCommunity` under `%LOCALAPPDATA%`, `~/Library/Application Support` or `${XDG_DATA_HOME:-~/.local/share}`. Do not automatically remove project profiles.

</details>

## Thanks

[Meet the people behind the reports, tests and proposed fixes](THANKS.md) that helped improve Community.

## Build it yourself

From the workspace root, run `cargo build --locked --release -p zodchi-community`. The program is `target/release/zodchi-community` (`.exe` on Windows).

With Rust, rustfmt, Clippy and the locked crates already available locally, you can inspect and verify the entire workspace offline:

```sh
cargo metadata --offline --locked --format-version 1
cargo fmt --all -- --check
cargo clippy --offline --locked --workspace --all-targets
cargo build --offline --locked --workspace
cargo run --offline --locked -p zodchi-e2e-community
```

The last command runs the full Rust scenario executable. `cargo test` is not a substitute. The scenarios use local fixtures and Rust stand-ins for both clients, without a subscription or a Git checkout.

## License

See the [MIT license](LICENSE) and [third-party notices](THIRD-PARTY-NOTICES.txt) for the locked dependencies. Keep both files with copies you distribute.
