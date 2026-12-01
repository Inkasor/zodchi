use serde_json::{json, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{self, Command},
};
use zodchi_core::{job::LIMIT_PROMPT, util::sha256_hex};
use zodchi_flow_engine::checks;

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    base: String,
    head: String,
    tree: String,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("test", "branch-review").unwrap();
        let repo = root.join("fixture repo");
        let home = root.join("zodchi");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&home).unwrap();
        let mut fixture = Self {
            root,
            repo,
            home,
            base: String::new(),
            head: String::new(),
            tree: String::new(),
        };
        fixture.git(&["init", "-q"]);
        fs::write(fixture.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(fixture.repo.join("guide.md"), "Committed context.\n").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "base"]);
        fixture.base = fixture.git(&["rev-parse", "HEAD"]);
        fs::write(
            fixture.repo.join("change.txt"),
            "A committed change about fixtureinternalword.\n",
        )
        .unwrap();
        fs::write(fixture.repo.join("data.txt"), "A committed fixture.\n").unwrap();
        fixture.commit_candidate();
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(&self.repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.root.join("missing-gitconfig"))
            .args([
                "-c",
                "user.name=Review Fixture",
                "-c",
                "user.email=fixture@localhost",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_string()
    }

    fn commit_candidate(&mut self) {
        self.git(&["add", "."]);
        self.git(&["commit", "-qm", "candidate"]);
        self.head = self.git(&["rev-parse", "HEAD"]);
        self.tree = self.git(&["rev-parse", "HEAD^{tree}"]);
    }

    fn args(&self) -> Value {
        json!({"repo": self.repo, "base": self.base, "head": self.head, "label": "review-fixture",
            "author": "codex/writer", "publicRepo": true,
            "models": {"reviewer": {"candidates": [{"provider": "codex", "model": "reviewer"}]}}})
    }

    fn call(&self, args: &Value, dry_run: bool) -> (i64, Value) {
        self.call_using(args, dry_run, None)
    }

    fn call_using(&self, args: &Value, dry_run: bool, fake: Option<&Path>) -> (i64, Value) {
        let file = self.root.join("args.json");
        fs::write(&file, args.to_string()).unwrap();
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "fixture_driver", "--nocapture"])
            .env("BRANCH_REVIEW_FIXTURE_ARGS", file)
            .env(
                "BRANCH_REVIEW_FIXTURE_MODE",
                if dry_run { "preview" } else { "start" },
            )
            .env("ZODCHI_HOME", &self.home)
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("ZODCHI_CLAUDE_BIN", self.root.join("missing-claude"))
            .env("ZODCHI_BASH", self.root.join("missing-bash"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.root.join("missing-gitconfig"))
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("ZODCHI_GIT_TRACE")
            .current_dir(&self.repo);
        if let Some(fake) = fake {
            command.env("ZODCHI_CODEX_BIN", fake);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            output.status.success(),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let record = stdout
            .lines()
            .find_map(|line| line.strip_prefix("BRANCH_REVIEW_RESULT="))
            .unwrap();
        let record: Value = serde_json::from_str(record).unwrap();
        (record["code"].as_i64().unwrap(), record["result"].clone())
    }

    fn journal(&self, id: &str, run: Value, result: Option<Value>) -> PathBuf {
        let dir = self.home.join("flows").join(id);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("run.json"), run.to_string()).unwrap();
        if let Some(result) = result {
            fs::write(dir.join("result.json"), result.to_string()).unwrap();
            fs::write(
                dir.join("events.jsonl"),
                "{\"kind\":\"finished\",\"step\":\"result\"}\n",
            )
            .unwrap();
        } else {
            fs::write(dir.join("events.jsonl"), "").unwrap();
        }
        dir
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn fixture_driver() {
    let Some(file) = env::var_os("BRANCH_REVIEW_FIXTURE_ARGS") else {
        return;
    };
    let mut args = vec![
        "branch-review".into(),
        "--args".into(),
        file.into_string().unwrap(),
    ];
    if env::var("BRANCH_REVIEW_FIXTURE_MODE").unwrap() == "preview" {
        args.push("--dry-run".into());
    }
    let exit = zodchi_flow::cli(&args).unwrap();
    println!(
        "\nBRANCH_REVIEW_RESULT={}",
        json!({"code": exit.code, "result": exit.result})
    );
}

#[test]
fn preview_reports_pinned_material_without_starting_the_run_or_verification() {
    let fixture = Fixture::new();
    // The real start must hit verification and executor gates. Neither can launch a real action here.
    fs::write(
        fixture.home.join("flow.json"),
        r#"{"server":"fixture-invalid-url"}"#,
    )
    .unwrap();
    fs::write(
        fixture.home.join("private-words.txt"),
        "fixtureinternalword\n",
    )
    .unwrap();
    let index = fs::read(fixture.repo.join(".git/index")).unwrap();
    let mut args = fixture.args();
    args["context"] = json!("guide.md");
    args["exclude"] = json!(["data.txt"]);
    args["checks"] = json!(["exit 99"]);
    args["architecture"] = json!(true);
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 0, "{preview}");
    assert_eq!(preview["dryRun"], true);
    assert_eq!(preview["ready"], true);
    assert_eq!(preview["base"], fixture.base);
    assert_eq!(preview["head"], fixture.head);
    assert_eq!(preview["tree"], fixture.tree);
    assert_eq!(preview["inputSource"], "committed range");
    assert_eq!(preview["includedPaths"], json!(["change.txt"]));
    assert_eq!(preview["excludedPaths"], json!(["data.txt"]));
    assert_eq!(preview["contextPaths"], json!(["guide.md"]));
    assert_eq!(
        preview["coverage"],
        json!({"changedFiles":2,"diffFiles":1,"blobOnlyFiles":1})
    );
    assert_eq!(preview["screening"]["diffLinesWithheld"], 1);
    assert_eq!(preview["screening"]["withheld"][0]["file"], "change.txt");
    assert!(!preview.to_string().contains("fixtureinternalword"));
    assert_eq!(
        preview["reviewScope"]["roles"],
        json!(["code-review", "architecture-review"])
    );
    assert_eq!(preview["verification"]["status"], "planned");
    assert_eq!(preview["prompt"]["pendingLocalVerification"], true);
    assert_eq!(preview["prompt"]["limitBytes"], LIMIT_PROMPT);
    let review = preview["prompt"]["bytesByStep"]["review"].as_u64().unwrap();
    assert!(review > preview["prompt"]["materialBytes"].as_u64().unwrap());
    assert_eq!(
        preview["nextCommand"],
        "zodchi flow branch-review --args <file.json>"
    );
    assert!(preview.get("runId").is_none());
    assert!(!fixture.home.join("flows").exists());
    assert!(!fixture.repo.join(".agent-tmp").exists());
    assert_eq!(fs::read(fixture.repo.join(".git/index")).unwrap(), index);

    let (code, actual) = fixture.call(&args, false);
    assert_eq!(code, 2, "{actual}");
    assert!(
        actual["refused"].as_str().unwrap().contains("Bash"),
        "{actual}"
    );
    args.as_object_mut().unwrap().remove("checks");
    let (code, actual) = fixture.call(&args, false);
    assert_eq!(code, 2, "{actual}");
    assert!(
        actual["refused"]
            .as_str()
            .unwrap()
            .contains("flow server named in flow.json"),
        "{actual}"
    );
}

#[test]
fn oversized_review_reports_the_full_budget_before_model_preflight() {
    let mut fixture = Fixture::new();
    let line = "A large plain fixture line. ".repeat(40) + "\n";
    fs::write(fixture.repo.join("large.txt"), line.repeat(512)).unwrap();
    fixture.commit_candidate();
    let args = fixture.args();
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 2, "{preview}");
    assert_eq!(preview["ready"], false);
    assert!(preview["prompt"]["materialBytes"].as_u64().unwrap() > LIMIT_PROMPT as u64);
    assert!(
        preview["refused"].as_str().unwrap().contains("large.txt"),
        "{preview}"
    );
    assert_eq!(
        preview["includedPaths"],
        json!(["change.txt", "data.txt", "large.txt"])
    );
    assert_eq!(preview["excludedPaths"], json!([]));
    let (code, actual) = fixture.call(&args, false);
    assert_eq!(code, 2, "{actual}");
    assert_eq!(actual["refused"], preview["refused"]);
    assert_eq!(actual["split"], preview["split"]);
    assert!(preview["refused"]
        .as_str()
        .unwrap()
        .contains("single file exceeds the limit"));
    assert!(preview["split"]
        .as_array()
        .unwrap()
        .iter()
        .any(|part| part["oversized"] == true
            && part["files"]
                .as_array()
                .unwrap()
                .contains(&json!("large.txt"))));
    assert!(!fixture.home.join("flows").exists());
}

#[test]
fn preview_resolves_both_roles_and_reports_a_conflict() {
    let fixture = Fixture::new();
    let mut args = fixture.args();
    args["architecture"] = json!(true);
    args["models"]["architect"] =
        json!({"candidates": [{"provider":"codex", "model":"architect"}]});
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 0, "{preview}");
    assert_eq!(preview["models"]["reviewer"]["model"], "reviewer");
    assert_eq!(preview["models"]["architect"]["model"], "architect");
    assert!(preview.get("split").is_none());
    args["models"]["architect"]["candidates"][0]["model"] = json!("reviewer");
    let (code, refused) = fixture.call(&args, true);
    assert_eq!(code, 2, "{refused}");
    assert!(refused["refused"].as_str().unwrap().contains("architect codex/reviewer: requires a model distinct from the authors and earlier reviewers"));
    fs::create_dir_all(fixture.root.join("codex/fake-flow")).unwrap();
    fs::write(fixture.root.join("codex/fake-auth.json"), "{}").unwrap();
    let (code, launch) =
        fixture.call_using(&args, false, Some(&fixture_binaries::binaries().flow_codex));
    assert_eq!(code, 2, "{launch}");
    assert_eq!(
        refused["refused"].as_str().unwrap(),
        format!(
            "{} reviewer is unconfirmed; the live launch confirms it.",
            launch["refused"].as_str().unwrap()
        )
    );
}

#[test]
fn preview_distinguishes_conditional_and_unavoidable_conflicts() {
    let fixture = Fixture::new();
    let mut args = fixture.args();
    args["architecture"] = json!(true);
    args["models"]["reviewer"] = json!({"candidates": [
        {"provider":"codex", "model":"first"},
        {"provider":"codex", "model":"fallback"}
    ]});
    args["models"]["architect"] = json!({"candidates": [
        {"provider":"codex", "model":"first"}
    ]});
    let missing = fixture.root.join("missing-codex");
    let (code, preview) = fixture.call_using(&args, true, Some(&missing));
    assert_eq!(code, 0, "{preview}");
    assert_eq!(preview["models"]["architect"]["model"], "first");
    let conditional = preview["models"]["architect"]["conditional"]
        .as_str()
        .unwrap();
    assert!(
        conditional.contains("reviewer")
            && conditional.contains("codex/first")
            && conditional.contains("live launch decides"),
        "{conditional}"
    );
    assert!(!fixture.root.join("codex").exists());

    // The only other reviewer is an author, so it cannot resolve the conflict.
    args["author"] = json!(["codex/writer", "codex/fallback"]);
    let (code, refused) = fixture.call_using(&args, true, Some(&missing));
    assert_eq!(code, 2, "{refused}");
    assert!(
        refused["refused"]
            .as_str()
            .unwrap()
            .contains("architect codex/first: requires a model distinct"),
        "{refused}"
    );
    assert!(!fixture.root.join("codex").exists());
}

#[test]
fn split_can_fit_after_replacing_a_receipt_with_a_short_diff() {
    let mut fixture = Fixture::new();
    let mut length = LIMIT_PROMPT - 20_000;
    fs::write(
        fixture.repo.join("a.txt"),
        format!("{}\n", "x".repeat(length)),
    )
    .unwrap();
    // A modification has receipts for both old and new blobs, but a tiny diff.
    fs::write(fixture.repo.join("guide.md"), "x\n").unwrap();
    fs::write(
        fixture.repo.join("z.txt"),
        format!("{}\n", "y".repeat(30_000)),
    )
    .unwrap();
    fixture.commit_candidate();
    let mut args = fixture.args();
    args["exclude"] = json!(["change.txt", "data.txt", "guide.md", "z.txt"]);
    let (_, one) = fixture.call(&args, true);
    args["exclude"] = json!(["change.txt", "data.txt", "z.txt"]);
    let (_, two) = fixture.call(&args, true);
    let one_size = one["prompt"]["requiredBytesWithReserve"].as_u64().unwrap() as usize;
    let two_size = two["prompt"]["requiredBytesWithReserve"].as_u64().unwrap() as usize;
    assert!(two_size < one_size, "one={one_size}, two={two_size}");

    // Tune the large diff to put the limit strictly between the two measured sizes.
    let target = LIMIT_PROMPT + (one_size - two_size).div_ceil(2);
    length += target - one_size;
    fs::write(
        fixture.repo.join("a.txt"),
        format!("{}\n", "x".repeat(length)),
    )
    .unwrap();
    fixture.commit_candidate();
    args = fixture.args();
    args["exclude"] = json!(["change.txt", "data.txt", "guide.md", "z.txt"]);
    let (_, one) = fixture.call(&args, true);
    args["exclude"] = json!(["change.txt", "data.txt", "z.txt"]);
    let (_, two) = fixture.call(&args, true);
    assert!(
        one["prompt"]["requiredBytesWithReserve"].as_u64().unwrap() > LIMIT_PROMPT as u64,
        "{one}"
    );
    assert!(
        two["prompt"]["requiredBytesWithReserve"].as_u64().unwrap() <= LIMIT_PROMPT as u64,
        "{two}"
    );

    args["exclude"] = json!(["change.txt", "data.txt"]);
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 2, "{preview}");
    let parts = preview["split"].as_array().unwrap();
    assert_eq!(parts.len(), 2, "{preview}");
    assert_eq!(parts[0]["files"], json!(["a.txt", "guide.md"]));
    assert_eq!(
        parts[0]["sizeBytes"],
        two["prompt"]["requiredBytesWithReserve"]
    );
    assert_eq!(parts[1]["files"], json!(["z.txt"]));
    assert!(
        parts.iter().all(|part| part["oversized"] == false),
        "{preview}"
    );
}

#[test]
fn codex_availability_is_unconfirmed_without_a_provider_probe() {
    let fixture = Fixture::new();
    let mut args = fixture.args();
    args["architecture"] = json!(true);
    args["models"]["architect"] =
        json!({"candidates": [{"provider":"codex", "model":"architect"}]});
    let missing = fixture.root.join("missing-codex");
    let (code, preview) = fixture.call_using(&args, true, Some(&missing));
    assert_eq!(code, 0, "{preview}");
    for role in ["reviewer", "architect"] {
        assert_eq!(
            preview["models"][role]["confirmation"],
            format!("{role} is unconfirmed; the live launch confirms it.")
        );
    }
    assert!(!fixture.root.join("codex").exists());

    args["models"]["architect"]["candidates"][0]["model"] = json!("reviewer");
    let (code, refused) = fixture.call_using(&args, true, Some(&missing));
    assert_eq!(code, 2, "{refused}");
    let reason = refused["refused"].as_str().unwrap();
    assert!(reason.contains("requires a model distinct"), "{reason}");
    assert!(
        reason.contains("reviewer is unconfirmed; the live launch confirms it"),
        "{reason}"
    );
    assert!(!fixture.root.join("codex").exists());
}

#[test]
fn preview_reports_size_and_model_refusals_and_a_usable_split() {
    let mut fixture = Fixture::new();
    let content = ("A sizeable ordinary fixture line. ".repeat(40) + "\n").repeat(160);
    for name in ["part-a.txt", "part-b.txt", "part-c.txt"] {
        fs::write(fixture.repo.join(name), &content).unwrap();
    }
    // The full diff detects this rename; an exclude-based part uses --no-renames.
    fixture.git(&["mv", "guide.md", "renamed-guide.md"]);
    fixture.commit_candidate();
    let mut args = fixture.args();
    args["architecture"] = json!(true);
    args["models"]["architect"] = json!({"candidates": [{"provider":"codex", "model":"reviewer"}]});
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 2, "{preview}");
    let reason = preview["refused"].as_str().unwrap();
    assert!(
        reason.contains("gateway limit") && reason.contains("requires a model distinct"),
        "{reason}"
    );
    let parts = preview["split"].as_array().unwrap();
    assert_eq!(parts.len(), 2, "{preview}");
    let mut paths = Vec::new();
    for part in parts {
        assert!(
            part["sizeBytes"].as_u64().unwrap() <= LIMIT_PROMPT as u64,
            "{part}"
        );
        assert_eq!(part["oversized"], false);
        paths.extend(part["files"].as_array().unwrap().iter().cloned());
        let mut run = args.clone();
        run["exclude"] = json!(preview["includedPaths"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|path| !part["files"].as_array().unwrap().contains(path))
            .cloned()
            .collect::<Vec<_>>());
        let (_, measured) = fixture.call(&run, true);
        assert_eq!(
            measured["prompt"]["requiredBytesWithReserve"], part["sizeBytes"],
            "{measured}"
        );
    }
    assert_eq!(Value::Array(paths), preview["includedPaths"]);
    let (code, launch) = fixture.call(&args, false);
    assert_eq!(code, 2, "{launch}");
    assert_eq!(launch["split"], preview["split"]);
}

#[test]
fn preview_rejects_an_author_as_reviewer_and_screens_split_paths() {
    let mut fixture = Fixture::new();
    fs::write(
        fixture.home.join("private-words.txt"),
        "fixturesecretword\n",
    )
    .unwrap();
    let content = ("Ordinary large line for the fixture. ".repeat(40) + "\n").repeat(400);
    fs::write(fixture.repo.join("fixturesecretword.txt"), content).unwrap();
    fixture.commit_candidate();
    let mut args = fixture.args();
    args["models"]["reviewer"]["candidates"][0]["model"] = json!("writer");
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 2, "{preview}");
    assert!(preview["refused"]
        .as_str()
        .unwrap()
        .contains("requires a model distinct"));
    assert!(!preview["split"].to_string().contains("fixturesecretword"));
    assert!(!preview["refused"]
        .as_str()
        .unwrap()
        .contains("fixturesecretword"));
}

#[test]
fn enabled_claude_is_unconfirmed_without_a_provider_probe() {
    let fixture = Fixture::new();
    fs::write(fixture.home.join("flow.json"), r#"{"claude":true}"#).unwrap();
    fs::write(
        fixture.home.join("claude-preflight.json"),
        json!({"fake-version|fake-account|opus|medium": zodchi_core::util::iso()}).to_string(),
    )
    .unwrap();
    let receipt = fs::read(fixture.home.join("claude-preflight.json")).unwrap();
    let mut args = fixture.args();
    args["models"]["reviewer"] = json!({"candidates": [{"provider":"claude", "model":"opus"}]});
    args["architecture"] = json!(true);
    args["models"]["architect"] =
        json!({"candidates": [{"provider":"codex", "model":"architect"}]});
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 0, "{preview}");
    assert_eq!(preview["models"]["reviewer"]["model"], "opus");
    let note = preview["models"]["reviewer"]["confirmation"]
        .as_str()
        .unwrap();
    assert!(note.contains("reviewer is unconfirmed") && note.contains("live launch confirms"));
    assert_eq!(
        fs::read(fixture.home.join("claude-preflight.json")).unwrap(),
        receipt
    );
    args["models"]["architect"]["candidates"][0] = json!({"provider":"claude", "model":"opus"});
    let (code, refused) = fixture.call(&args, true);
    assert_eq!(code, 2, "{refused}");
    let reason = refused["refused"].as_str().unwrap();
    assert!(
        reason.contains("requires a model distinct")
            && reason.contains("reviewer is unconfirmed; the live launch confirms it")
    );
    assert_eq!(
        fs::read(fixture.home.join("claude-preflight.json")).unwrap(),
        receipt
    );
}

#[test]
fn malformed_fields_and_claim_drift_name_the_fix_or_path() {
    let fixture = Fixture::new();
    let mut args = fixture.args();
    for (key, expected) in [
        ("previousRun", "Use args.previousReview"),
        ("typo", "Unknown branch-review argument: typo"),
    ] {
        args[key] = json!("earlier-run");
        let (code, result) = fixture.call(&args, true);
        assert_eq!(code, 2, "{result}");
        assert!(
            result["refused"].as_str().unwrap().contains(expected),
            "{result}"
        );
        args.as_object_mut().unwrap().remove(key);
    }
    args["context"] = json!("data.txt");
    args["exclude"] = json!(["data.txt"]);
    let (code, result) = fixture.call(&args, true);
    assert_eq!(code, 2, "{result}");
    assert!(result["refused"]
        .as_str()
        .unwrap()
        .contains("data.txt appears in both args.context and args.exclude"));

    let brief = "Review the public fixture.\n";
    let source = fixture.journal(
        "source-fixture",
        json!({"runId": "source-fixture", "workflow": "code-package",
        "base": fixture.base, "repo": fixture.repo, "inputs": {"briefSha256": sha256_hex(brief),
        "args": {"label": "source", "brief": "brief.md", "files": ["change.txt"]}}}),
        Some(json!({"runId": "source-fixture"})),
    );
    fs::write(source.join("brief.md"), brief).unwrap();
    let (code, result) = fixture.call(
        &json!({"repo":fixture.repo,"sourceRun":"source-fixture",
        "head":fixture.head,"label":"review-fixture","publicRepo":true}),
        true,
    );
    assert_eq!(code, 2, "{result}");
    assert!(
        result["refused"]
            .as_str()
            .unwrap()
            .contains("data.txt is outside the approved files"),
        "{result}"
    );
}

#[test]
fn verification_run_routes_by_status_and_exact_tree() {
    let fixture = Fixture::new();
    let mut args = fixture.args();
    args["verificationRun"] = json!("verify-fixture");
    let run = json!({"runId": "verify-fixture", "workflow": "verify", "repo": fixture.repo,
        "tree": fixture.tree, "commit": fixture.head});
    let dir = fixture.journal("verify-fixture", run.clone(), None);
    fs::write(
        dir.join("worker.json"),
        json!({"pid": process::id()}).to_string(),
    )
    .unwrap();
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 2, "{preview}");
    let reason = preview["refused"].as_str().unwrap();
    assert!(
        reason.contains("status running") && reason.contains("zodchi flow wait verify-fixture"),
        "{reason}"
    );
    assert!(
        reason.contains(&format!(
            "run tree {}, target tree {}",
            fixture.tree, fixture.tree
        )),
        "{reason}"
    );
    fs::remove_file(dir.join("worker.json")).unwrap();

    let result = json!({"runId": "verify-fixture", "verdict": "passed", "tree": fixture.tree, "commit": fixture.head,
        "receipt": {"tree": fixture.tree, "head": fixture.head, "commands": [{"command": "exit 0", "exitCode": 0}]}});
    fixture.journal("verify-fixture", run, Some(result));
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 0, "{preview}");
    assert_eq!(preview["verification"]["kind"], "verificationRun");
    assert_eq!(preview["verification"]["status"], "finished");
    assert_eq!(preview["verification"]["tree"], fixture.tree);

    let tree = fixture.git(&["rev-parse", "HEAD~1^{tree}"]);
    let run = json!({"runId": "verify-fixture", "workflow": "verify", "repo": fixture.repo,
        "tree": tree, "commit": fixture.base});
    fixture.journal(
        "verify-fixture",
        run,
        Some(json!({"runId": "verify-fixture", "verdict": "failed"})),
    );
    let (code, preview) = fixture.call(&args, true);
    assert_eq!(code, 2, "{preview}");
    let reason = preview["refused"].as_str().unwrap();
    assert!(
        reason.contains("status finished, verdict failed"),
        "{reason}"
    );
    assert!(
        reason.contains(&format!("run tree {tree}, target tree {}", fixture.tree)),
        "{reason}"
    );
    assert!(
        reason.contains(&format!("zodchi flow verify {} --repo", fixture.head)),
        "{reason}"
    );
}
