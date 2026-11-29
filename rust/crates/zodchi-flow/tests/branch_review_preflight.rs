use serde_json::{json, Value};
use std::{
    env, fs,
    path::PathBuf,
    process::{self, Command},
};
use zodchi_core::{job::LIMIT_PROMPT, util::sha256_hex};
use zodchi_flow::journal::new_run_id;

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
        let root = env::temp_dir().join(format!("branch-review-{}", new_run_id()));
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
                "user.email=fixture@example.test",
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
        let file = self.root.join("args.json");
        fs::write(&file, args.to_string()).unwrap();
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", "fixture_driver", "--nocapture"])
            .env("BRANCH_REVIEW_FIXTURE_ARGS", file)
            .env(
                "BRANCH_REVIEW_FIXTURE_MODE",
                if dry_run { "preview" } else { "start" },
            )
            .env("ZODCHI_HOME", &self.home)
            .env("ZODCHI_BASH", self.root.join("missing-bash"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.root.join("missing-gitconfig"))
            .env_remove("ZODCHI_DENYLIST")
            .env_remove("ZODCHI_GIT_TRACE")
            .current_dir(&self.repo)
            .output()
            .unwrap();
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
    assert!(!fixture.home.join("flows").exists());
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
