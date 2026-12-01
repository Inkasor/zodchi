//! Branch-review preflight contracts and the real Git, CLI, and journal boundaries.

use serde_json::{json, Map, Value};
use std::{env, fs, path::Path, process::Command};
use zodchi_core::{job::LIMIT_PROMPT, util::sha256_hex};
use zodchi_flow_branch_review::{
    branch_review_budget, branch_review_preflight, BudgetRefusal, PreflightDecision, PreviewModels,
    SplitInput,
};
use zodchi_flow_engine::models::CLAUDE_ENTRY;

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

// The shared harness has no environment override for the one missing-Bash invocation,
// so this file loads the fixture module a second time, next to the harness that owns it.
#[allow(dead_code, clippy::duplicate_mod)]
#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

// `fixture_binaries` builds the fixture programs from the checkout of its parent module.
fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

fn candidates(provider: &str, names: &[&str]) -> Value {
    json!({"candidates": names.iter().map(|name| {
        json!({"provider": provider, "model": name, "effort": "medium"})
    }).collect::<Vec<_>>()})
}

fn table(reviewer: Value, architect: Value, claude: bool) -> Map<String, Value> {
    let mut table = json!({
        "reviewer": reviewer,
        "architect": architect,
        "@sources": {"reviewer": "fixture reviewer", "architect": "fixture architect"}
    })
    .as_object()
    .unwrap()
    .clone();
    table.insert(CLAUDE_ENTRY.to_string(), json!({"enabled": claude}));
    table
}

fn preview_facts<'a>(
    table: &'a Map<String, Value>,
    authors: &'a [String],
    architecture: bool,
    role_checks: &'a [Result<(), String>],
) -> PreviewModels<'a> {
    PreviewModels {
        table: Ok(table),
        authors,
        architecture,
        role_checks,
    }
}

#[test]
fn preview_model_contract() {
    let distinct = "requires a model distinct from the authors and earlier reviewers";
    let note = "reviewer is unconfirmed; the live launch confirms it.";
    let cases = [
        (
            "distinct Codex",
            "codex",
            &["reviewer"][..],
            "codex",
            "architect",
            false,
            false,
            None,
        ),
        (
            "Codex conflict",
            "codex",
            &["reviewer"][..],
            "codex",
            "reviewer",
            false,
            false,
            Some("codex/reviewer"),
        ),
        (
            "conditional",
            "codex",
            &["first", "fallback"][..],
            "codex",
            "first",
            false,
            false,
            None,
        ),
        (
            "fallback is an author",
            "codex",
            &["first", "fallback"][..],
            "codex",
            "first",
            false,
            true,
            Some("codex/first"),
        ),
        (
            "enabled Claude",
            "claude",
            &["opus"][..],
            "codex",
            "architect",
            true,
            false,
            None,
        ),
        (
            "Claude conflict",
            "claude",
            &["opus"][..],
            "claude",
            "opus",
            true,
            false,
            Some("claude/opus"),
        ),
    ];
    for (name, rp, reviewers, ap, architect, claude, fallback_author, conflict) in cases {
        let table = table(
            candidates(rp, reviewers),
            candidates(ap, &[architect]),
            claude,
        );
        let mut authors = vec!["codex/writer".into()];
        if fallback_author {
            authors.push("codex/fallback".into());
        }
        let role_checks = [Ok(()), Ok(()), Ok(())];
        let PreflightDecision::Preview {
            models,
            refusal,
            split,
        } = branch_review_preflight(
            None,
            Some(preview_facts(&table, &authors, true, &role_checks)),
        )
        else {
            panic!("{name}: expected a preview after supplying role observations");
        };
        assert!(split.is_none(), "{name}");
        if let Some(candidate) = conflict {
            assert!(models.is_none(), "{name}");
            assert_eq!(
                refusal.unwrap(),
                format!(
                    "No available candidate for architect. architect {candidate}: {distinct} \
                     (role source: fixture architect). For a different candidate, configure \
                     args.models.architect.candidates. {note}"
                ),
                "{name}"
            );
        } else {
            assert!(refusal.is_none(), "{name}: {refusal:?}");
            let models = models.unwrap();
            assert_eq!(models["reviewer"]["model"], reviewers[0], "{name}");
            assert_eq!(models["architect"]["model"], architect, "{name}");
            assert_eq!(models["reviewer"]["confirmation"], note, "{name}");
            assert_eq!(
                models["architect"]["confirmation"],
                "architect is unconfirmed; the live launch confirms it.",
                "{name}"
            );
            if name == "conditional" {
                assert_eq!(
                    models["architect"]["conditional"],
                    "architect is conditional: codex/first conflicts with the unconfirmed \
                     reviewer candidate codex/first; the live launch decides."
                );
            } else {
                assert!(models["architect"].get("conditional").is_none(), "{name}");
            }
        }
    }

    let table = table(
        candidates("codex", &["first", "fallback"]),
        candidates("codex", &["first"]),
        false,
    );
    assert!(matches!(
        branch_review_preflight(None, Some(preview_facts(&table, &[], true, &[]))),
        PreflightDecision::NeedsRole("code-review")
    ));
    assert!(matches!(
        branch_review_preflight(
            None,
            Some(preview_facts(&table, &[], true, &[Ok(()), Ok(())])),
        ),
        PreflightDecision::NeedsRole("architecture-review")
    ));
    assert!(matches!(
        branch_review_preflight(None, None),
        PreflightDecision::Launch
    ));
}

fn budget(
    needed: usize,
    paths: &[String],
    receipt_bytes: &[usize],
    largest: &str,
    measure: &dyn Fn(usize, usize) -> zodchi_core::util::Result<usize>,
) -> BudgetRefusal {
    branch_review_budget(
        needed,
        Some(SplitInput {
            paths,
            receipt_bytes,
            unsupported: &[],
            largest,
            measure,
        }),
    )
    .unwrap()
    .expect("over-budget material")
}

#[test]
fn budget_and_model_refusals_compose_only_in_preview() {
    let limit = LIMIT_PROMPT;
    let material = limit + 4096;
    let needed = material + 1024;
    let paths = ["change.txt", "data.txt", "large.txt"].map(String::from);
    let measured = [
        [limit / 8, limit / 4, needed],
        [0, limit / 8, needed],
        [0, 0, needed],
    ];
    let budget = budget(
        needed,
        &paths,
        &[64; 3],
        "large.txt (400000 bytes)",
        &|start, end| Ok(measured[start][end - 1]),
    );
    assert!(budget
        .reason
        .contains(&format!("needs {needed} bytes with its reserve")));
    assert!(budget
        .reason
        .contains(&format!("gateway limit {limit} bytes")));
    assert!(budget.reason.contains("large.txt (400000 bytes)"));
    assert!(budget.reason.contains("A single file exceeds the limit"));
    assert_eq!(
        budget.split,
        json!([
            {"sizeBytes": limit / 4, "files": ["change.txt", "data.txt"], "oversized": false},
            {"sizeBytes": needed, "files": ["large.txt"], "oversized": true}
        ])
    );

    let good = table(candidates("codex", &["reviewer"]), json!({}), false);
    let author = table(candidates("codex", &["writer"]), json!({}), false);
    let authors = ["codex/writer".to_string()];
    for (table, checks, model_refusal) in [
        (&good, &[Ok(())][..], None),
        (
            &author,
            &[][..],
            Some(
                "No available candidate for reviewer. reviewer codex/writer: requires a model \
             distinct from the authors and earlier reviewers (role source: fixture reviewer). \
             For a different candidate, configure args.models.reviewer.candidates.",
            ),
        ),
    ] {
        let PreflightDecision::Preview {
            models,
            refusal,
            split,
        } = branch_review_preflight(
            Some(&budget),
            Some(preview_facts(table, &authors, false, checks)),
        )
        else {
            panic!("expected preview, including when there is also a budget refusal");
        };
        assert_eq!(split.as_ref(), Some(&budget.split));
        let expected = model_refusal.map_or_else(
            || budget.reason.clone(),
            |reason| format!("{} {reason}", budget.reason),
        );
        assert_eq!(refusal.as_deref(), Some(expected.as_str()));
        assert_eq!(models.is_none(), model_refusal.is_some());
    }
    let PreflightDecision::Refused { reason, split } = branch_review_preflight(Some(&budget), None)
    else {
        panic!("an oversized launch must stop before model preflight");
    };
    assert_eq!(reason, budget.reason);
    assert_eq!(split, budget.split);
}

#[test]
fn split_can_cross_an_oversized_prefix_when_its_receipt_can_disappear() {
    let limit = LIMIT_PROMPT;
    let paths = ["a.txt", "guide.md", "z.txt"].map(String::from);
    let one = limit + 40;
    let two = limit - 10;
    let full = limit + 60;
    let z = limit / 5;
    let measured = [[one, two, full], [0, limit / 4, limit + 80], [0, 0, z]];
    let alone = budget(one, &paths[..1], &[0], "a.txt", &|_, _| Ok(one));
    assert_eq!(
        alone.split,
        json!([{"sizeBytes": one, "files": ["a.txt"], "oversized": true}])
    );
    for fitting in [two, limit] {
        assert!(branch_review_budget(fitting, None).unwrap().is_none());
    }
    let combined = budget(full, &paths, &[0, 64, 0], "a.txt", &|start, end| {
        Ok(measured[start][end - 1])
    });
    assert_eq!(
        combined.split,
        json!([
            {"sizeBytes": two, "files": ["a.txt", "guide.md"], "oversized": false},
            {"sizeBytes": z, "files": ["z.txt"], "oversized": false}
        ])
    );
}

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("guide.md"), "Committed context.\n").unwrap();
    harness::git(repo, &["add", "."]);
    harness::git(repo, &["commit", "-qm", "base"]);
    fs::write(
        repo.join("change.txt"),
        "A committed change about fixtureinternalword.\n",
    )
    .unwrap();
    fs::write(repo.join("data.txt"), "A committed fixture.\n").unwrap();
    harness::git(repo, &["add", "."]);
    harness::git(repo, &["commit", "-qm", "candidate"]);
}

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("branch-review-preflight", seed),
        "Review the public fixture.\n",
    )
}

fn args(f: &Scenario) -> Value {
    json!({
        "repo": f.repo(), "base": f.git(&["rev-parse", "HEAD^"]),
        "head": f.git(&["rev-parse", "HEAD"]), "label": "review-fixture",
        "author": "codex/writer", "publicRepo": true,
        "models": {"reviewer": candidates("codex", &["reviewer"])}
    })
}

fn preview(f: &Scenario, args: &Value, code: i32) -> Value {
    let file = f.root().join("preview-args.json");
    fs::write(&file, args.to_string()).unwrap();
    f.invoke(&[
        "flow",
        "branch-review",
        "--args",
        file.to_str().unwrap(),
        "--dry-run",
    ])
    .expect_code(code)
    .json()
}

fn reason(result: &Value) -> &str {
    result["refused"].as_str().unwrap()
}

fn start_without_bash(f: &Scenario, args: &Value) -> Value {
    let file = f.root().join("no-bash-args.json");
    fs::write(&file, args.to_string()).unwrap();
    let binaries = fixture_binaries::binaries();
    let mut command = Command::new(&binaries.cli);
    command.current_dir(f.repo()).env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
    ] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
    ] {
        command.env(key, f.root().join("home"));
    }
    for key in ["TMPDIR", "TEMP", "TMP"] {
        command.env(key, f.root().join("tmp"));
    }
    let output = command
        .env("ZODCHI_HOME", f.root().join("zodchi"))
        .env("CODEX_HOME", f.root().join("codex"))
        .env("ZODCHI_CHECK_SLOT_DIR", f.root().join("slot"))
        .env("ZODCHI_ROLES", f.root().join("roles"))
        .env("ZODCHI_CODEX_BIN", &binaries.flow_codex)
        .env("ZODCHI_BASH", f.root().join("missing-bash"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", f.root().join("missing-gitconfig"))
        .args(["flow", "branch-review", "--args", file.to_str().unwrap()])
        .output()
        .unwrap();
    harness::Out::from(output).expect_code(2).json()
}

#[test]
fn preview_keeps_pins_and_does_not_run_gates() {
    let f = scenario();
    let home = f.root().join("zodchi");
    let codex = f.root().join("codex");
    fs::remove_dir_all(&codex).unwrap();
    fs::write(
        home.join("flow.json"),
        r#"{"server":"fixture-invalid-url","claude":true}"#,
    )
    .unwrap();
    fs::write(home.join("private-words.txt"), "fixtureinternalword\n").unwrap();
    let receipt = home.join("claude-preflight.json");
    let original_receipt =
        json!({"fake-version|fake-account|opus|medium": zodchi_core::util::iso()}).to_string();
    fs::write(&receipt, &original_receipt).unwrap();

    let index = f.repo().join(".git/index");
    let original_index = fs::read(&index).unwrap();
    let tree = f.git(&["rev-parse", "HEAD^{tree}"]);
    let mut args = args(&f);
    args["context"] = json!("guide.md");
    args["exclude"] = json!(["data.txt"]);
    args["checks"] = json!(["exit 99"]);
    args["architecture"] = json!(true);
    args["models"]["reviewer"] = candidates("claude", &["opus"]);
    args["models"]["architect"] = candidates("codex", &["architect"]);

    let out = preview(&f, &args, 0);
    assert_eq!(out["dryRun"], true);
    assert_eq!(out["ready"], true);
    assert_eq!(out["base"], args["base"]);
    assert_eq!(out["head"], args["head"]);
    assert_eq!(out["tree"], tree);
    assert_eq!(out["inputSource"], "committed range");
    assert_eq!(out["includedPaths"], json!(["change.txt"]));
    assert_eq!(out["excludedPaths"], json!(["data.txt"]));
    assert_eq!(out["contextPaths"], json!(["guide.md"]));
    assert_eq!(
        out["coverage"],
        json!({"changedFiles":2,"diffFiles":1,"blobOnlyFiles":1})
    );
    assert_eq!(out["screening"]["diffLinesWithheld"], 1);
    assert_eq!(out["screening"]["withheld"][0]["file"], "change.txt");
    assert!(!out.to_string().contains("fixtureinternalword"));
    assert_eq!(
        out["reviewScope"]["roles"],
        json!(["code-review", "architecture-review"])
    );
    assert_eq!(out["verification"]["status"], "planned");
    assert_eq!(out["prompt"]["pendingLocalVerification"], true);
    assert_eq!(out["prompt"]["limitBytes"], LIMIT_PROMPT);
    assert!(
        out["prompt"]["bytesByStep"]["review"].as_u64().unwrap()
            > out["prompt"]["materialBytes"].as_u64().unwrap()
    );
    assert_eq!(
        out["nextCommand"],
        "zodchi flow branch-review --args <file.json>"
    );
    assert_eq!(out["models"]["reviewer"]["model"], "opus");
    for role in ["reviewer", "architect"] {
        assert_eq!(
            out["models"][role]["confirmation"],
            format!("{role} is unconfirmed; the live launch confirms it.")
        );
    }
    assert!(out.get("runId").is_none());
    assert!(!codex.exists());
    assert_eq!(fs::read(&receipt).unwrap(), original_receipt.as_bytes());

    args["models"]["architect"] = candidates("claude", &["opus"]);
    let out = preview(&f, &args, 2);
    assert!(reason(&out).contains("requires a model distinct"));
    assert!(reason(&out).contains("reviewer is unconfirmed; the live launch confirms it"));
    assert!(!codex.exists());
    assert_eq!(fs::read(&receipt).unwrap(), original_receipt.as_bytes());
    assert!(!home.join("flows").exists());
    assert!(!f.repo().join(".agent-tmp").exists());
    assert_eq!(fs::read(index).unwrap(), original_index);

    args["models"]["reviewer"] = candidates("codex", &["reviewer"]);
    args["models"].as_object_mut().unwrap().remove("architect");
    let out = start_without_bash(&f, &args);
    assert!(reason(&out).contains("Bash"), "{out}");
    args.as_object_mut().unwrap().remove("checks");
    let out = f.start("branch-review", args.clone()).expect_code(2).json();
    assert!(
        reason(&out).contains("flow server named in flow.json"),
        "{out}"
    );

    fs::remove_file(home.join("flow.json")).unwrap();
    args["models"]["architect"] = candidates("codex", &["reviewer"]);
    let refused = preview(&f, &args, 2);
    assert!(reason(&refused).contains(
        "architect codex/reviewer: requires a model distinct from the authors and earlier reviewers"
    ));
    assert!(!codex.exists());
    fs::create_dir_all(codex.join("fake-flow")).unwrap();
    fs::write(codex.join("fake-auth.json"), "{}").unwrap();
    let launch = f.start("branch-review", args).expect_code(2).json();
    assert_eq!(
        reason(&refused),
        format!(
            "{} reviewer is unconfirmed; the live launch confirms it.",
            reason(&launch)
        )
    );
}

#[test]
fn split_matches_excluded_cli_previews() {
    let f = scenario();
    let mut args = args(&f);
    let home = f.root().join("zodchi");
    let content = ("A sizeable ordinary fixture line. ".repeat(40) + "\n").repeat(160);
    for name in ["part-a.txt", "part-b.txt", "part-c.txt"] {
        fs::write(f.repo().join(name), &content).unwrap();
    }
    f.git(&["mv", "guide.md", "renamed-guide.md"]);
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "split candidate"]);
    args["head"] = json!(f.git(&["rev-parse", "HEAD"]));
    args["architecture"] = json!(true);
    args["models"]["architect"] = candidates("codex", &["reviewer"]);

    let out = preview(&f, &args, 2);
    assert_eq!(out["ready"], false);
    assert!(
        reason(&out).contains("gateway limit")
            && reason(&out).contains("requires a model distinct")
    );
    let parts = out["split"].as_array().unwrap();
    let included = out["includedPaths"].as_array().unwrap();
    assert_eq!(parts.len(), 2, "{out}");
    let mut covered = Vec::new();
    for part in parts {
        assert!(
            part["sizeBytes"].as_u64().unwrap() <= LIMIT_PROMPT as u64,
            "{part}"
        );
        assert_eq!(part["oversized"], false);
        let paths = part["files"].as_array().unwrap();
        covered.extend(paths.iter().cloned());
        let mut narrowed = args.clone();
        narrowed["exclude"] = json!(included
            .iter()
            .filter(|path| !paths.contains(path))
            .collect::<Vec<_>>());
        let measured = preview(&f, &narrowed, 2); // The architect still conflicts.
        assert_eq!(
            measured["prompt"]["requiredBytesWithReserve"], part["sizeBytes"],
            "{measured}"
        );
        assert!(measured.get("split").is_none(), "{measured}");
    }
    assert_eq!(Value::Array(covered), out["includedPaths"]);
    let launch = f.start("branch-review", args.clone()).expect_code(2).json();
    assert_eq!(launch["split"], out["split"]);
    assert!(reason(&launch).contains("gateway limit"));
    assert!(!reason(&launch).contains("requires a model distinct"));
    assert!(!home.join("flows").exists());
}

// A test of its own, so that it runs next to the split scenario above instead of after it.
#[test]
fn oversized_private_path_is_screened_in_preview_and_launch() {
    let f = scenario();
    let mut args = args(&f);
    let home = f.root().join("zodchi");
    fs::write(home.join("private-words.txt"), "fixturesecretword\n").unwrap();
    let large = ("A large plain fixture line. ".repeat(40) + "\n").repeat(512);
    fs::write(f.repo().join("fixturesecretword.txt"), large).unwrap();
    f.git(&["add", "."]);
    f.git(&["commit", "-qm", "oversized private path"]);
    args["base"] = args["head"].clone();
    args["head"] = json!(f.git(&["rev-parse", "HEAD"]));
    args["architecture"] = json!(false);
    let out = preview(&f, &args, 2);
    assert_eq!(out["ready"], false);
    assert!(out["prompt"]["materialBytes"].as_u64().unwrap() > LIMIT_PROMPT as u64);
    assert_eq!(out["excludedPaths"], json!([]));
    assert_eq!(out["split"].as_array().unwrap().len(), 1);
    assert_eq!(out["split"][0]["files"], out["includedPaths"]);
    assert_eq!(out["split"][0]["oversized"], true);
    assert!(reason(&out).contains("A single file exceeds the limit"));
    assert!(!reason(&out).contains("fixturesecretword"));
    assert!(!out["split"].to_string().contains("fixturesecretword"));
    let launch = f.start("branch-review", args).expect_code(2).json();
    assert_eq!(launch["refused"], out["refused"]);
    assert_eq!(launch["split"], out["split"]);
    assert!(!home.join("flows").exists());
}

fn journal(f: &Scenario, id: &str, run: &Value, result: Option<Value>) -> std::path::PathBuf {
    let dir = f.root().join("zodchi/flows").join(id);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("run.json"), run.to_string()).unwrap();
    let events = if let Some(result) = result {
        fs::write(dir.join("result.json"), result.to_string()).unwrap();
        "{\"kind\":\"finished\",\"step\":\"result\"}\n"
    } else {
        ""
    };
    fs::write(dir.join("events.jsonl"), events).unwrap();
    dir
}

#[test]
fn journal_evidence_routes_by_status_and_exact_tree() {
    let f = scenario();
    let mut args = args(&f);
    for (key, expected) in [
        ("previousRun", "Use args.previousReview"),
        ("typo", "Unknown branch-review argument: typo"),
    ] {
        args[key] = json!("earlier-run");
        let out = preview(&f, &args, 2);
        assert!(reason(&out).contains(expected), "{out}");
        args.as_object_mut().unwrap().remove(key);
    }
    args["context"] = json!("data.txt");
    args["exclude"] = json!(["data.txt"]);
    let out = preview(&f, &args, 2);
    assert!(reason(&out).contains("data.txt appears in both args.context and args.exclude"));
    for key in ["context", "exclude"] {
        args.as_object_mut().unwrap().remove(key);
    }

    let brief = "Review the public fixture.\n";
    let source_id = "source-fixture";
    let source = journal(
        &f,
        source_id,
        &json!({"runId": source_id, "workflow": "code-package", "base": args["base"],
            "repo": f.repo(), "inputs": {"briefSha256": sha256_hex(brief),
            "args": {"label": "source", "brief": "brief.md", "files": ["change.txt"]}}}),
        Some(json!({"runId": source_id})),
    );
    fs::write(source.join("brief.md"), brief).unwrap();
    let out = preview(
        &f,
        &json!({"repo": f.repo(), "sourceRun": source_id,
        "head": args["head"], "label": "review-fixture", "publicRepo": true}),
        2,
    );
    assert!(
        reason(&out).contains("data.txt is outside the approved files"),
        "{out}"
    );

    let tree = f.git(&["rev-parse", "HEAD^{tree}"]);
    let id = "verify-fixture";
    args["verificationRun"] = json!(id);
    let run = json!({"runId": id, "workflow": "verify", "repo": f.repo(),
        "tree": tree, "commit": args["head"]});
    let dir = journal(&f, id, &run, None);
    fs::write(
        dir.join("worker.json"),
        json!({"pid": std::process::id()}).to_string(),
    )
    .unwrap();
    let out = preview(&f, &args, 2);
    assert!(reason(&out).contains("status running"));
    assert!(reason(&out).contains("zodchi flow wait verify-fixture"));
    assert!(reason(&out).contains(&format!("run tree {tree}, target tree {tree}")));
    fs::remove_file(dir.join("worker.json")).unwrap();

    journal(
        &f,
        id,
        &run,
        Some(json!({"runId": id, "verdict": "passed", "tree": tree,
        "commit": args["head"], "receipt": {"tree": tree, "head": args["head"],
        "commands": [{"command": "exit 0", "exitCode": 0}]}})),
    );
    let out = preview(&f, &args, 0);
    assert_eq!(out["verification"]["kind"], "verificationRun");
    assert_eq!(out["verification"]["status"], "finished");
    assert_eq!(out["verification"]["tree"], tree);

    let wrong_tree = f.git(&["rev-parse", "HEAD^1^{tree}"]);
    journal(
        &f,
        id,
        &json!({"runId": id, "workflow": "verify", "repo": f.repo(),
        "tree": wrong_tree, "commit": args["base"]}),
        Some(json!({"runId": id, "verdict": "failed"})),
    );
    let out = preview(&f, &args, 2);
    assert!(reason(&out).contains("status finished, verdict failed"));
    assert!(reason(&out).contains(&format!("run tree {wrong_tree}, target tree {tree}")));
    let head = args["head"].as_str().unwrap();
    assert!(reason(&out).contains(&format!("zodchi flow verify {head} --repo")));
}
