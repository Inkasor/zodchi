use serde_json::{json, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use zodchi_core::util::read_stored;
use zodchi_flow_engine::{boundary::CUT_EXIT, journal::new_run_id};

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

const PATH: &str = "src/parse[1].txt";
const LEFT: &str = "parse left pinned\nreturn zero\n";
const RIGHT: &str = "parse right pinned\nreturn error\n";

// A child test process supplies its own environment and lets the workflow cut at journal boundaries.
#[test]
fn fixture_cli() {
    let Ok(args) = env::var("ZODCHI_REPO_AUDIT_FIXTURE_ARGS") else {
        return;
    };
    let args: Vec<String> = serde_json::from_str(&args).unwrap();
    let (code, result) = match zodchi_flow::cli(&args) {
        Ok(exit) => (exit.code, exit.result),
        Err(err) => (2, json!({"error":err.0})),
    };
    println!("AUDIT_RESULT={result}");
    if code != 0 {
        std::process::exit(i32::from(code));
    }
}

struct Fixture {
    root: PathBuf,
    args: Value,
}

impl Fixture {
    fn new() -> Self {
        let root = env::temp_dir().join(format!("zodchi-audit-{}", new_run_id()));
        let mut args = json!({
            "questions":["How is empty input handled?", "Is the return value logged?"],
            "allowNoScrub":true,
        });
        for (side, body) in [("left", LEFT), ("right", RIGHT)] {
            let repo = root.join(side);
            fs::create_dir_all(repo.join("src")).unwrap();
            git(&repo, &["init", "-q"]);
            fs::write(repo.join(PATH), body).unwrap();
            fs::write(repo.join("src/extra.txt"), "OUTSIDE_ALLOWLIST\n").unwrap();
            git(&repo, &["add", "--", "."]);
            let blob = git(&repo, &["hash-object", "src/extra.txt"]);
            git(
                &repo,
                &[
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    &format!("120000,{blob},source-link"),
                ],
            );
            git(&repo, &["commit", "-qm", "pinned fixture"]);
            let commit = git(&repo, &["rev-parse", "HEAD"]);
            args[side] = json!({"repo":repo,"commit":commit,"files":[PATH]});
        }
        fs::create_dir_all(root.join("codex/fake-flow")).unwrap();
        fs::write(root.join("codex/fake-auth.json"), "{}").unwrap();
        Self { root, args }
    }

    fn answer(&self) -> Value {
        let citation = |side: &str| {
            json!({
                "side":side,"path":PATH,"commit":self.args[side]["commit"],"startLine":2,"endLine":2,
            })
        };
        json!({"answers":[
            {"question":1,"findings":[{"claim":"Left returns zero and right returns an error.",
                "citations":[citation("left"), citation("right")]}],"gaps":[]},
            {"question":2,"findings":[],"gaps":["Logging is outside the supplied evidence."]},
        ]})
    }

    fn script_answer(&self, answer: &Value) {
        put_json(&self.root.join("codex/fake-flow/compare.json"), answer);
    }

    fn run(&self, args: &[&str], cut: Option<&str>) -> Output {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.current_dir(&self.root)
            .args(["--exact", "fixture_cli", "--nocapture"])
            .env("ZODCHI_REPO_AUDIT_FIXTURE_ARGS", json!(args).to_string())
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("ZODCHI_CODEX_BIN", &fixture_binaries::binaries().flow_codex)
            .env("ZODCHI_DENYLIST", self.root.join("private-words.txt"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env_remove("OPENAI_API_KEY")
            .env_remove("ZODCHI_FLOW_CUT");
        if let Some(cut) = cut {
            cmd.env("ZODCHI_FLOW_CUT", cut);
        }
        cmd.output().unwrap()
    }

    fn start(&self, args: &Value, dry: bool, cut: Option<&str>) -> Output {
        let file = self.root.join("args.json");
        put_json(&file, args);
        let mut argv = vec!["repo-audit", "--args", file.to_str().unwrap()];
        if dry {
            argv.push("--dry-run");
        }
        self.run(&argv, cut)
    }

    fn journal(&self) -> PathBuf {
        let runs: Vec<_> = fs::read_dir(self.root.join("zodchi/flows"))
            .unwrap()
            .filter_map(|row| {
                row.ok()
                    .map(|row| row.path())
                    .filter(|p| p.join("run.json").is_file())
            })
            .collect();
        assert_eq!(runs.len(), 1);
        runs[0].clone()
    }

    fn resume(&self, journal: &Path, cut: Option<&str>) -> Output {
        let id = journal.file_name().unwrap().to_str().unwrap();
        self.run(&["repo-audit", "--resume", id], cut)
    }

    fn turns(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("codex/fake-turns.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .env_remove("GIT_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_WORK_TREE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .args([
            "-c",
            "user.name=Audit Fixture",
            "-c",
            "user.email=audit@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}

fn put_json(file: &Path, value: &Value) {
    fs::write(file, value.to_string()).unwrap();
}

fn result(out: Output, code: i32) -> Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        out.status.code(),
        Some(code),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let row = stdout
        .lines()
        .find_map(|line| line.split_once("AUDIT_RESULT=").map(|(_, row)| row))
        .expect("fixture CLI result");
    serde_json::from_str(row).unwrap()
}

#[test]
fn preview_and_comparison_use_pinned_blobs() {
    let fixture = Fixture::new();
    let help = Command::new(&fixture_binaries::binaries().cli)
        .args(["flow", "repo-audit", "--help"])
        .current_dir(&fixture.root)
        .env("ZODCHI_HOME", fixture.root.join("zodchi"))
        .output()
        .unwrap();
    assert!(
        help.status.success(),
        "{}",
        String::from_utf8_lossy(&help.stderr)
    );
    let entry: Value = serde_json::from_slice(&help.stdout).unwrap();
    assert_eq!(entry["required"], json!(["left", "right", "questions"]));
    let preview = result(fixture.start(&fixture.args, true, None), 0);
    assert_eq!(preview["sides"]["left"]["files"][0]["lineCount"], 2);
    assert_eq!(preview["sides"]["right"]["files"][0]["path"], PATH);
    assert!(preview["dryRun"] == true);
    assert!(!preview.to_string().contains("return zero"));
    assert!(!fixture.root.join("zodchi/flows").exists());
    assert!(fixture.turns().is_empty());
    let help = result(fixture.run(&["repo-audit", "--help"], None), 0);
    assert_eq!(help["name"], "repo-audit");
    assert!(help["commands"]["dryRun"].is_string());
    assert_eq!(help["stages"]["labels"], json!(["comparison", "report"]));
    let catalog = result(fixture.run(&["list"], None), 0);
    assert!(catalog["workflows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["name"] == "repo-audit"));

    let left = fixture.root.join("left");
    fs::write(left.join(PATH), "NEW_HEAD\n").unwrap();
    git(&left, &["commit", "-qam", "new head"]);
    fs::write(left.join(PATH), "DIRTY_WORKTREE\n").unwrap();
    let expected = fixture.answer();
    fixture.script_answer(&expected);
    let start = result(fixture.start(&fixture.args, false, None), 0);
    let report = read_stored(Path::new(start["report"].as_str().unwrap())).unwrap();
    assert_eq!(report["answers"], expected["answers"]);
    assert_eq!(
        report["sides"]["left"]["commit"],
        fixture.args["left"]["commit"]
    );
    let turn = fixture.turns();
    assert_eq!(turn.len(), 1);
    let prompt = turn[0]["prompt"].as_str().unwrap();
    for pinned in [
        "parse left pinned",
        "parse right pinned",
        "return zero",
        "return error",
    ] {
        assert!(prompt.contains(pinned));
    }
    for excluded in ["NEW_HEAD", "DIRTY_WORKTREE", "OUTSIDE_ALLOWLIST"] {
        assert!(!prompt.contains(excluded));
    }
    let id = start["runId"].as_str().unwrap();
    let status = result(fixture.run(&["status", id], None), 0);
    assert_eq!(status["status"], "finished");
    assert_eq!(status["result"]["report"], start["report"]);
}

#[test]
fn rejects_invalid_sources_and_citations() {
    let fixture = Fixture::new();
    for path in ["../src/extra.txt", "src/*.txt", "source-link", "src"] {
        let mut args = fixture.args.clone();
        args["left"]["files"] = json!([path]);
        assert!(result(fixture.start(&args, true, None), 2)["error"].is_string());
    }
    let mut args = fixture.args.clone();
    args["left"]["commit"] = json!(&fixture.args["left"]["commit"].as_str().unwrap()[..8]);
    assert!(result(fixture.start(&args, true, None), 2)["error"].is_string());
    assert!(fixture.turns().is_empty());

    let mut answer = fixture.answer();
    answer["answers"][0]["findings"][0]["citations"][0]["endLine"] = json!(3);
    fixture.script_answer(&answer);
    let stopped = result(fixture.start(&fixture.args, false, None), 2);
    assert_eq!(stopped["stoppedAt"], "invalid answer at compare");
    assert!(!fixture.journal().join("repo-audit.json").exists());
    assert_eq!(result(fixture.resume(&fixture.journal(), None), 2), stopped);
    assert_eq!(fixture.turns().len(), 1);
}

#[test]
fn resumes_queued_and_completed_receipts_without_duplicate_submission() {
    let fixture = Fixture::new();
    fixture.script_answer(&fixture.answer());
    let first = fixture.start(&fixture.args, false, Some("submit compare"));
    assert_eq!(first.status.code(), Some(CUT_EXIT), "{first:?}");
    let journal = fixture.journal();
    assert!(fixture.turns().is_empty());
    let mut expanded = fixture.args.clone();
    expanded["left"]["files"] = json!([PATH, "src/extra.txt"]);
    let file = fixture.root.join("expanded.json");
    put_json(&file, &expanded);
    let id = journal.file_name().unwrap().to_str().unwrap();
    let refused = fixture.run(
        &[
            "repo-audit",
            "--resume",
            id,
            "--args",
            file.to_str().unwrap(),
        ],
        None,
    );
    assert!(result(refused, 2)["error"]
        .as_str()
        .unwrap()
        .contains("args differ"));
    assert!(fixture.turns().is_empty());
    let second = fixture.resume(&journal, Some("complete compare"));
    assert_eq!(second.status.code(), Some(CUT_EXIT), "{second:?}");
    assert_eq!(fixture.turns().len(), 1);
    let started = result(fixture.resume(&journal, None), 0);
    assert!(Path::new(started["report"].as_str().unwrap()).is_file());
    assert_eq!(result(fixture.resume(&journal, None), 0), started);
    assert_eq!(fixture.turns().len(), 1);
    let events = fs::read_to_string(journal.join("events.jsonl")).unwrap();
    assert_eq!(
        events
            .lines()
            .filter(|line| line.contains("\"kind\":\"intent\""))
            .count(),
        1
    );
}

#[test]
fn missing_receipt_leaves_unknown_outcome_without_resubmission() {
    let fixture = Fixture::new();
    fixture.script_answer(&fixture.answer());
    let out = fixture.start(&fixture.args, false, Some("intent compare"));
    assert_eq!(out.status.code(), Some(CUT_EXIT), "{out:?}");
    let journal = fixture.journal();
    let stopped = result(fixture.resume(&journal, None), 2);
    assert_eq!(stopped["stoppedAt"], "unknown outcome at compare");
    assert!(stopped["jobKey"].is_string());
    assert_eq!(result(fixture.resume(&journal, None), 2), stopped);
    assert!(!journal.join("gateway").exists());
    assert!(fixture.turns().is_empty());
}

#[test]
fn unknown_gateway_result_stops_under_the_original_key() {
    let fixture = Fixture::new();
    fixture.script_answer(&fixture.answer());
    let out = fixture.start(&fixture.args, false, Some("submit compare"));
    assert_eq!(out.status.code(), Some(CUT_EXIT), "{out:?}");
    let journal = fixture.journal();
    let key = format!(
        "flow-{}-compare",
        journal.file_name().unwrap().to_str().unwrap()
    );
    let job = journal.join("gateway").join(&key);
    let mut receipt = read_stored(&job.join("job.json")).unwrap();
    receipt["status"] = json!("unknown");
    put_json(&job.join("final.json"), &receipt);
    let stopped = result(fixture.resume(&journal, None), 2);
    assert_eq!(stopped["stoppedAt"], "unknown outcome at compare");
    assert_eq!(stopped["jobKey"], key);
    assert_eq!(result(fixture.resume(&journal, None), 2), stopped);
    assert!(fixture.turns().is_empty());
}
