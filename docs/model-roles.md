# Choosing models for a Flow run

## One-shot expert

Ask an independent expert without a role file. The request and attachments are the material for one tool-free turn;
the gateway screens and journals it like `submit`. Aliases `astra`, `sol`, `terra`, `luna`, `fable`, `opus` and
`sonnet` select the provider automatically. Claude experts require enabling `claudeExperts` in `flow.json`.

```sh
zodchi expert --model astra --prompt question.md --attach evidence.md --out opinion.md --key opinion
```

Use `--frame` to replace the neutral frame, `--schema` for JSON, and `--effort` to choose effort (default `high`).
The `none` effort means no reasoning and is available only for Codex models.
Repeat `--model` to submit multiple jobs before waiting; their keys are `<key>-<model>` and `--out` names a
directory containing a file per model. Without `--out`, answers go to stdout. `--detach` prints the submitted keys;
use `zodchi wait --key <key>` to collect a detached job. Omit `--key` to generate a fresh key.

The same CLI runs from Codex, Claude Code and other terminals. The client that starts it supplies the arguments.
The workflow reads its effective model table in this order, with each later source replacing the roles it lists.

1. The shipped `models.json`.
2. `$ZODCHI_HOME/models.json` (normally `~/.zodchi/models.json`).
3. `.zodchi/models.json` in the chosen repository.
4. The `models` object in that run's argument JSON.

Flow records the selected models, effort and skipped candidates with the run. Continue with the same run ID to reuse
those selections. Use `zodchi flow status <run-id>` to check the run's picks.

## Default OpenAI roles

| Use | Role | Default |
| --- | --- | --- |
| Code package with tools and brief writing | `writer` | Terra 6.1 `xhigh` |
| Scenario selection and visual acceptance | `acceptor` | Terra 6.1 `medium` |
| One-shot patch | `expertWriter` | Astra 6.2 `high` |
| Independent package review | `reviewer` | Sol 6.2 `medium` |
| Research | `researcher` | Luna 6 `max` |
| Architectural review | `architect` | Astra 6.2 `high` |

`design-brief` uses `reviewer` for its independent review by default. Set `models.architect` in its run arguments
for a particular review model. A direct gateway job uses the selected role file and its `--model` and `--effort` overrides.

## A mixed Claude and Codex run

Enable `"claude": true` in the user `flow.json` to use Claude for Flow model steps. Use the following `models` object
in the arguments of a brief or package. Select `opus` in the writer entries when the task calls for it.

```json
{
  "models": {
    "researcher": { "candidates": [{ "provider": "claude", "model": "haiku", "effort": "high" }] },
    "writer": { "candidates": [{ "provider": "claude", "model": "sonnet", "effort": "medium" }] },
    "expertWriter": { "candidates": [{ "provider": "claude", "model": "sonnet", "effort": "medium" }] },
    "reviewer": { "candidates": [{ "provider": "codex", "model": "gpt-6.2-sol", "effort": "medium" }] }
  }
}
```

In `design-brief`, Haiku receives the pinned research material, Sonnet writes the draft and Sol reviews it. Each
model step is a one-shot call. In `code-package` with `"mode": "expert"`, Sonnet or Opus proposes the patch and Sol
reviews it. The engine applies the patch and captures the declared checks. Claude sign-in and the ability to answer
the selected model are checked at the gate. Each listed candidate is tried in order when selecting the roles.

`code-package` with `"mode": "agent"` uses the local Codex worker workspace. For a Claude worker that needs tools,
run the work in the project with Claude Code, then use `zodchi flow branch-review --args <file>` for the one-shot Sol
review of the chosen commits. See [Claude as an executor](flow-claude.md) for the tool-free CLI contract.

To call Sol `max` for a one-shot architectural opinion, choose `--role architecture-review --model gpt-6.2-sol
--effort max` on the direct gateway command. For routine architectural review, the role file already selects Astra
6.2 `high`.

## Project worker windows

Set context and auto-compaction for workers in project agent profiles or in the `config` of a project's work role.
A project can extend the installed `flow-work` role in `.zodchi/roles/flow-work.json`.

```json
{
  "extends": "flow-work",
  "config": {
    "model_context_window": 272000,
    "model_auto_compact_token_limit": 244800,
    "model_auto_compact_token_limit_scope": "total"
  }
}
```

Flow resolves that role from the project and uses the private export for the worker's files. The selected role
settings are saved in the request journal. Expert role files use the client's context and compaction defaults.

## Continue and accept a gateway work job

Work jobs are ephemeral by default. Use `--keep-thread` on the first job to continue its conversation later (a role can also request retention). After each turn, a kept conversation is archived in Codex so it does not appear in the user's thread list; it is unarchived for `--resume`. Flow writer conversations are deleted when their step ends and at the latest when the run ends. To ask a completed or
suspect work job again, write the follow-up to a file and choose a fresh key:

```sh
zodchi run --keep-thread --key prior-key --prompt task.md
zodchi run --resume prior-key --key follow-up-key --prompt follow-up.md
zodchi accept follow-up-key
```

The re-ask is an explicit additional model call. It continues the retained conversation, inherits the stored work
role, model, effort and execution settings, and keeps the new conversation. Explicit role, model, effort, timeout
and other supplied options override the inherited values. Repeating the same request with the same new key reuses
the job; a missing or ineligible thread is refused. Reading a result, completion and re-asking do not accept it.

A `suspect` result contains the answer and `suspectReason` with the rule and its counts. It is terminal and exits
nonzero: the heuristic signals a possible problem, not proof that the task was lost. Inspect the answer before
deciding whether to re-ask or accept it. `zodchi accept <key>` records an explicit, durable and idempotent
acceptance separately from the job's status. Acceptance leaves the result and conversation intact immediately;
ordinary storage cleanup can reclaim accepted jobs later.
