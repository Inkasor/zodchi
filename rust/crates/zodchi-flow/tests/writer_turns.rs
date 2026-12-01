//! Writer conversations and their durable turn receipts through the local fake provider.

use serde_json::{json, Value};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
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
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("test", "writer-turns").unwrap();
        let repo = root.join("repo");
        for dir in [
            &repo,
            &root.join("home"),
            &root.join("zodchi"),
            &root.join("codex/fake-flow"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let f = Self { root, repo };
        fs::write(f.root.join("codex/fake-auth.json"), "{}").unwrap();
        f.git(&["init", "-q", "-b", "main"]);
        fs::write(f.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(f.repo.join("code.txt"), "base\n").unwrap();
        f.git(&["add", ".gitignore", "code.txt"]);
        f.git(&["commit", "-qm", "Fixture"]);
        fs::write(
            f.root.join("brief.md"),
            "Edit code.txt. Unique snapshot marker.\n",
        )
        .unwrap();
        f
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env(
                "ZODCHI_ROLES",
                if self.root.join("roles").is_dir() {
                    self.root.join("roles")
                } else {
                    checkout().join("roles")
                },
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost");
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_CONFIG_GLOBAL",
            "ZODCHI_FLOW_CUT",
            "ZODCHI_DENYLIST",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
        ] {
            command.env_remove(key);
        }
        command
    }

    fn git(&self, args: &[&str]) {
        let output = self.command("git").args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn flow(&self, args: &[&str], code: i32, cut: Option<&str>) -> Value {
        let bins = fixture_binaries::binaries();
        let mut command = self.command(&bins.cli);
        command
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex);
        if let Some(cut) = cut {
            command.env("ZODCHI_FLOW_CUT", cut);
        }
        let output = command.output().unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}: {stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_str(&stdout).unwrap_or(Value::Null)
    }

    fn answer(&self, step: &str, status: &str, text: &str) {
        let answer = json!({"status": status, "summary": status, "questions": [], "criteria": [],
            "changedFiles": [], "checks": [], "flowWrites": {"code.txt": text}});
        fs::write(
            self.root
                .join("codex/fake-flow")
                .join(format!("{}.json", step.replace(' ', "-"))),
            answer.to_string(),
        )
        .unwrap();
    }

    fn events(&self, id: &str) -> Vec<Value> {
        fs::read_to_string(self.root.join("zodchi/flows").join(id).join("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn turns(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("codex/fake-turns.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn deletions(&self) -> Vec<Value> {
        fs::read_to_string(self.root.join("codex/fake-thread-deletions.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn start_waiting(&self) -> String {
        let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
        let args = json!({"label":"writer-turns", "repo":self.repo, "brief":self.root.join("brief.md"),
            "files":["code.txt"], "mode":"agent", "continuations":0, "checks":[], "verify":[],
            "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
        let file = self.root.join("args.json");
        fs::write(&file, args.to_string()).unwrap();
        self.answer("write", "more", "first\n");
        let result = self.flow(&["code-package", "--args", file.to_str().unwrap()], 2, None);
        assert_eq!(result["status"], "waiting");
        result["runId"].as_str().unwrap().to_string()
    }

    fn grant(&self, id: &str) {
        let answer = self.root.join("grant.txt");
        fs::write(&answer, "continue 1").unwrap();
        self.flow(&["reply", id, "--file", answer.to_str().unwrap()], 0, None);
    }

    fn workspace(&self, id: &str) -> PathBuf {
        let events = self.events(id);
        PathBuf::from(
            events
                .iter()
                .find(|event| event["kind"] == "writer prepared")
                .unwrap()["snapshot"]["workspace"]
                .as_str()
                .unwrap(),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn writer_continuation_unarchives_and_archives_the_same_thread() {
    let f = Fixture::new();
    let id = f.start_waiting();
    assert!(f.deletions().is_empty());
    f.answer("write continue 1", "done", "finished\n");
    approve_review(&f, 1);
    f.grant(&id);
    f.flow(&["code-package", "--resume", &id], 0, None);
    let rows: Vec<Value> = fs::read_to_string(f.root.join("codex/fake-thread-events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let methods: Vec<&str> = rows
        .iter()
        .map(|row| row["method"].as_str().unwrap())
        .collect();
    let position = methods
        .windows(4)
        .position(|window| {
            window
                == [
                    "thread/archive",
                    "thread/unarchive",
                    "thread/resume",
                    "thread/archive",
                ]
        })
        .expect("writer thread lifecycle");
    let writer = &rows[position..position + 4];
    assert!(writer
        .iter()
        .all(|row| row["threadId"] == writer[0]["threadId"]));
    let deletions = f.deletions();
    assert_eq!(deletions.len(), 1);
    assert_eq!(deletions[0]["threadId"], writer[0]["threadId"]);
    let events = f.events(&id);
    let deleted = events
        .iter()
        .find(|event| event["kind"] == "writer thread deletion")
        .unwrap();
    assert_eq!(deleted["deleted"], true);
    let answer = events
        .iter()
        .find(|event| event["kind"] == "done" && event["step"] == "write continue 1")
        .unwrap();
    assert!(deleted["seq"].as_u64() > answer["seq"].as_u64());
}

#[test]
fn closing_a_waiting_run_deletes_its_retained_thread() {
    let f = Fixture::new();
    let id = f.start_waiting();
    assert!(f.deletions().is_empty());
    f.flow(
        &["close", &id, "--reason", "Finished with this task"],
        0,
        None,
    );
    assert_eq!(f.deletions().len(), 1);
    let events = f.events(&id);
    assert!(events
        .iter()
        .any(|event| event["kind"] == "writer thread deletion" && event["deleted"] == true));
    let status = f.flow(&["status", &id], 0, None);
    assert_eq!(status["status"], "closed");
    let bins = fixture_binaries::binaries();
    let mut process = f
        .command(&bins.flow_codex)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = process.stdin.take().unwrap();
    writeln!(
        input,
        "{}",
        json!({"id": 1, "method": "thread/resume", "params": {"threadId": "thread-1"}})
    )
    .unwrap();
    input.flush().unwrap();
    let mut output = BufReader::new(process.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["error"]["code"], -32600);
    drop(input);
    assert!(process.wait().unwrap().success());
    assert!(zodchi_core::appserver::delete_thread(
        &bins.flow_codex,
        &f.root.join("codex"),
        "thread-1"
    )
    .is_ok());
}

#[test]
fn failed_deletion_is_recorded_without_changing_the_result() {
    for (marker, code) in [
        ("fake-thread-delete-error", "-32603"),
        ("fake-thread-delete-unknown", "-32601"),
    ] {
        let f = Fixture::new();
        let id = f.start_waiting();
        fs::write(f.root.join("codex").join(marker), "on").unwrap();
        f.answer("write continue 1", "done", "finished\n");
        approve_review(&f, 1);
        f.grant(&id);
        f.flow(
            &["code-package", "--resume", &id],
            75,
            Some("submit review 1"),
        );
        let events = f.events(&id);
        let writer = events
            .iter()
            .find(|event| event["kind"] == "writer thread")
            .unwrap();
        let job =
            zodchi_core::job::read_job(Path::new(writer["jobDir"].as_str().unwrap())).unwrap();
        assert_eq!(job["threadDeleted"], false);
        assert!(job["threadDeleteReason"].as_str().unwrap().contains(code));
        let result = f.flow(&["code-package", "--resume", &id], 0, None);
        assert_eq!(result["verdict"], "approved");
        let events = f.events(&id);
        let failed = events
            .iter()
            .find(|event| event["kind"] == "writer thread deletion" && event["deleted"] == false)
            .unwrap();
        assert!(failed["reason"].as_str().unwrap().contains(code));
    }
}

#[test]
fn finishing_a_run_cleans_all_remaining_writer_threads() {
    let f = Fixture::new();
    fs::write(f.root.join("codex/fake-unique-threads"), "on").unwrap();
    let id = f.start_waiting();
    fs::write(f.root.join("codex/fake-thread-delete-error"), "on").unwrap();
    f.answer("write continue 1", "done", "first edit\n");
    f.answer("close 1", "more", "second edit\n");
    fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({
        "verdict":"changes_requested", "summary":"Fix the file", "notVerified":[], "gaps":[],
        "findings":[{"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}]
    }).to_string()).unwrap();
    f.grant(&id);
    let waiting = f.flow(&["code-package", "--resume", &id], 2, None);
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(f.deletions().len(), 1);
    fs::remove_file(f.root.join("codex/fake-thread-delete-error")).unwrap();
    f.answer("close 1 continue 1", "done", "finished\n");
    approve_review(&f, 2);
    f.grant(&id);
    let result = f.flow(&["code-package", "--resume", &id], 0, None);
    assert_eq!(result["verdict"], "approved");
    let events = f.events(&id);
    let successful: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "writer thread deletion" && event["deleted"] == true)
        .collect();
    assert_eq!(successful.len(), 2);
    assert_ne!(successful[0]["threadId"], successful[1]["threadId"]);
    assert_eq!(f.deletions().len(), 3);
}

#[test]
fn accepted_job_reclamation_and_unconfirmed_missing_job_are_distinct() {
    for confirmed in [true, false] {
        let f = Fixture::new();
        let id = f.start_waiting();
        f.answer("write continue 1", "done", "finished\n");
        approve_review(&f, 1);
        f.grant(&id);
        f.flow(
            &["code-package", "--resume", &id],
            75,
            Some("submit review 1"),
        );
        let events = f.events(&id);
        let key = events
            .iter()
            .find(|event| event["kind"] == "intent" && event["role"] == "flow-work")
            .unwrap()["key"]
            .as_str()
            .unwrap()
            .to_owned();
        let cfg = zodchi_core::config::Config::new(Some(&f.workspace(&id))).unwrap();
        let dir = zodchi_core::job::job_dir(&cfg, &key).unwrap();
        assert!(dir.join("accepted.json").exists());
        let job = zodchi_core::job::read_job(&dir).unwrap();
        assert_eq!(job["threadDeleted"], true);
        assert!(job["threadDeleteReason"].is_null());
        let receipt = f
            .root
            .join("zodchi/flows")
            .join(&id)
            .join(format!("writer-acceptance-{key}.json"));
        let receipt_bytes = fs::read(&receipt).unwrap();
        fs::remove_dir_all(&dir).unwrap();
        if confirmed {
            let result = f.flow(&["code-package", "--resume", &id], 0, None);
            assert_eq!(result["approved"], true);
            assert!(f
                .events(&id)
                .iter()
                .any(|event| event["kind"] == "finished"));
            f.flow(&["code-package", "--resume", &id], 0, None);
            assert_eq!(fs::read(&receipt).unwrap(), receipt_bytes);
            assert!(!dir.exists());
        } else {
            fs::remove_file(receipt).unwrap();
            let bins = fixture_binaries::binaries();
            let output = f
                .command(&bins.cli)
                .args(["flow", "code-package", "--resume", &id])
                .env("ZODCHI_CODEX_BIN", &bins.flow_codex)
                .output()
                .unwrap();
            assert!(!output.status.success());
            let message = format!(
                "{}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(message.contains(&format!("No job {key}")), "{message}");
        }
    }
}

#[test]
fn writer_continuations_share_thread_and_replay_receipts() {
    let f = Fixture::new();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"writer-turns", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "continuations":0, "checks":[], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let args_file = f.root.join("args.json");
    fs::write(&args_file, args.to_string()).unwrap();
    f.answer("write", "more", "first\n");
    f.answer("write continue 1", "more", "second\n");
    f.answer("write continue 2", "done", "third\n");
    fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
    let waiting = f.flow(
        &["code-package", "--args", args_file.to_str().unwrap()],
        2,
        None,
    );
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    let answer = f.root.join("reply.txt");
    fs::write(
        &answer,
        "continue 2\ndirection: Preserve the existing edit.",
    )
    .unwrap();
    f.flow(&["reply", id, "--file", answer.to_str().unwrap()], 0, None);
    f.flow(
        &["code-package", "--resume", id],
        75,
        Some("submit review 1"),
    );
    let events = f.events(id);
    let intents: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "intent" && event["role"] == "flow-work")
        .collect();
    let receipts: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "writer turn receipt")
        .collect();
    assert_eq!(intents.len(), 3, "{events:?}");
    assert_eq!(receipts.len(), 3, "{events:?}");
    let workspace = Path::new(
        events
            .iter()
            .find(|event| event["kind"] == "writer prepared")
            .unwrap()["snapshot"]["workspace"]
            .as_str()
            .unwrap(),
    );
    for (index, intent) in intents.iter().enumerate() {
        let key = intent["key"].as_str().unwrap();
        assert_eq!(receipts[index]["jobKey"], key);
        assert!(workspace
            .join(".agent-tmp/gateway")
            .join(key)
            .join("accepted.json")
            .exists());
        if index > 0 {
            assert_ne!(key, intents[index - 1]["key"].as_str().unwrap());
        }
    }
    let reviewer = events
        .iter()
        .find(|event| {
            event["kind"] == "intent"
                && event["step"] == "review 1"
                && event["effect"] == "gateway job"
        })
        .unwrap();
    let request: Value = serde_json::from_slice(
        &fs::read(
            f.root
                .join("zodchi/flows")
                .join(id)
                .join(reviewer["request"].as_str().unwrap()),
        )
        .unwrap(),
    )
    .unwrap();
    assert_ne!(request["keepThread"], true);
    let before = f.turns();
    let writers: Vec<_> = before
        .iter()
        .filter(|turn| {
            turn["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("write"))
        })
        .collect();
    assert_eq!(writers.len(), 3);
    assert!(writers[0]["prompt"]
        .as_str()
        .unwrap()
        .contains("This is the last allowed turn; no continuation turn follows."));
    assert!(writers[1]["prompt"]
        .as_str()
        .unwrap()
        .contains("1 continuation turn remains after this one."));
    assert!(writers[2]["prompt"]
        .as_str()
        .unwrap()
        .contains("This is the last allowed turn; no continuation turn follows."));
    assert!(writers[1]["resumed"].is_string() && writers[1]["resumed"] == writers[2]["resumed"]);
    for turn in &writers[1..] {
        let prompt = turn["prompt"].as_str().unwrap();
        assert!(!prompt.contains("Unique snapshot marker"));
        assert!(prompt.contains(&workspace.display().to_string()));
    }
    assert!(writers[1]["prompt"]
        .as_str()
        .unwrap()
        .contains("Preserve the existing edit."));
    f.flow(&["code-package", "--resume", id], 0, None);
    let after = f.events(id);
    assert_eq!(
        after
            .iter()
            .filter(|event| event["kind"] == "writer turn receipt")
            .count(),
        3
    );
    assert_eq!(
        f.turns()
            .iter()
            .filter(|turn| turn["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("write")))
            .count(),
        3
    );
}

#[test]
fn writer_prompts_report_the_remaining_turns_or_pinned_budget() {
    for (continuations, pinned, last) in [(0, false, 0), (3, false, 3), (0, true, 1)] {
        let f = Fixture::new();
        let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
        let mut args = json!({"label":"writer-budget-prompt", "repo":f.repo, "brief":f.root.join("brief.md"),
            "files":["code.txt"], "mode":"agent", "continuations":continuations, "checks":[], "verify":[],
            "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
        if pinned {
            args["budget"] = json!({"calls": 8});
        }
        let args_file = f.root.join("args.json");
        fs::write(&args_file, args.to_string()).unwrap();
        for n in 0..=last {
            let step = if n == 0 {
                "write".to_string()
            } else {
                format!("write continue {n}")
            };
            let status = if n == last { "done" } else { "more" };
            f.answer(&step, status, &format!("edit {n}\n"));
        }
        fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
        f.flow(
            &["code-package", "--args", args_file.to_str().unwrap()],
            75,
            Some("submit review 1"),
        );
        let turns = f.turns();
        let writers: Vec<_> = turns
            .iter()
            .filter(|turn| {
                turn["step"]
                    .as_str()
                    .is_some_and(|step| step.starts_with("write"))
            })
            .collect();
        assert_eq!(writers.len(), last + 1);
        if pinned {
            for turn in writers {
                assert!(turn["prompt"]
                    .as_str()
                    .unwrap()
                    .contains("This step has a pinned budget and no continuation turn limit."));
            }
        } else if continuations == 0 {
            assert!(writers[0]["prompt"]
                .as_str()
                .unwrap()
                .contains("This is the last allowed turn; no continuation turn follows."));
        } else {
            for (index, expected) in [
                "3 continuation turns remain after this one.",
                "2 continuation turns remain after this one.",
                "1 continuation turn remains after this one.",
                "This is the last allowed turn; no continuation turn follows.",
            ]
            .iter()
            .enumerate()
            {
                assert!(writers[index]["prompt"]
                    .as_str()
                    .unwrap()
                    .contains(*expected));
            }
        }
    }
}

#[test]
fn recreated_workspace_must_match_before_resuming_the_same_thread() {
    let f = Fixture::new();
    let id = f.start_waiting();
    let workspace = f.workspace(&id);
    let held = workspace.with_extension("held");
    fs::rename(&workspace, &held).unwrap();
    let output = f
        .command("git")
        .arg("clone")
        .arg("-q")
        .arg(&held)
        .arg(&workspace)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::write(workspace.join("code.txt"), "first\n").unwrap();
    fs::rename(held.join(".agent-tmp"), workspace.join(".agent-tmp")).unwrap();
    f.answer("write continue 1", "done", "second\n");
    fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
    f.grant(&id);
    f.flow(&["code-package", "--resume", &id], 0, None);
    let turns = f.turns();
    let writers: Vec<_> = turns
        .iter()
        .filter(|turn| {
            turn["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("write"))
        })
        .collect();
    assert_eq!(writers.len(), 2);
    assert!(writers[1]["resumed"].is_string());
    assert!(writers[1]["prompt"]
        .as_str()
        .unwrap()
        .contains(&workspace.display().to_string()));
}

#[test]
fn changed_workspace_stops_before_another_model_call() {
    let f = Fixture::new();
    let id = f.start_waiting();
    let workspace = f.workspace(&id);
    fs::write(workspace.join("code.txt"), "unexpected\n").unwrap();
    f.grant(&id);
    let stopped = f.flow(&["code-package", "--resume", &id], 2, None);
    assert!(stopped["infra"]
        .as_str()
        .unwrap()
        .contains("no longer matches"));
    assert_eq!(f.turns().len(), 1);
    assert_eq!(
        f.events(&id)
            .iter()
            .filter(|event| event["kind"] == "writer turn receipt")
            .count(),
        1
    );
    let key = f
        .events(&id)
        .into_iter()
        .find(|event| event["kind"] == "intent" && event["role"] == "flow-work")
        .unwrap()["key"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!workspace
        .join(".agent-tmp/gateway")
        .join(key)
        .join("accepted.json")
        .exists());
}

#[test]
fn missing_thread_or_account_never_starts_a_cold_turn() {
    for field in ["threadId", "account"] {
        let f = Fixture::new();
        let id = f.start_waiting();
        let events = f.events(&id);
        let key = events
            .iter()
            .find(|event| event["kind"] == "intent" && event["role"] == "flow-work")
            .unwrap()["key"]
            .as_str()
            .unwrap();
        let file = f
            .workspace(&id)
            .join(".agent-tmp/gateway")
            .join(key)
            .join("final.json");
        let mut job: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        job[field] = Value::Null;
        fs::write(file, job.to_string()).unwrap();
        f.grant(&id);
        let stopped = f.flow(&["code-package", "--resume", &id], 2, None);
        let message = stopped["infra"].as_str().unwrap();
        assert!(
            message.contains(if field == "threadId" {
                "thread"
            } else {
                "account"
            }),
            "{message}"
        );
        assert_eq!(f.turns().len(), 1);
        assert_eq!(
            f.events(&id)
                .iter()
                .filter(|event| event["kind"] == "writer turn receipt")
                .count(),
            1
        );
    }
}

#[test]
fn blocked_writer_is_accepted_and_receipts_are_visible() {
    let f = Fixture::new();
    let id = f.start_waiting();
    f.answer("write continue 1", "blocked", "first\n");
    f.grant(&id);
    let result = f.flow(&["code-package", "--resume", &id], 2, None);
    assert_eq!(result["writerTurns"].as_array().unwrap().len(), 2);
    let events = f.events(&id);
    for intent in events
        .iter()
        .filter(|event| event["kind"] == "intent" && event["role"] == "flow-work")
    {
        assert!(f
            .workspace(&id)
            .join(".agent-tmp/gateway")
            .join(intent["key"].as_str().unwrap())
            .join("accepted.json")
            .exists());
    }
    let status = f.flow(&["status", &id], 0, None);
    assert_eq!(status["writerTurns"].as_array().unwrap().len(), 2);
}

#[test]
fn writer_question_stops_without_an_automatic_continuation() {
    let f = Fixture::new();
    let id = f.start_waiting();
    fs::write(
        f.root.join("codex/fake-flow/write-continue-1.json"),
        json!({
            "status":"question", "summary":"Need a choice", "criteria":[],
            "questions":[{"id":"choice", "text":"Which choice?", "options":[]}],
            "changedFiles":[], "checks":[]
        })
        .to_string(),
    )
    .unwrap();
    f.grant(&id);
    let result = f.flow(&["code-package", "--resume", &id], 2, None);
    assert!(result.to_string().contains("Which choice?"));
    assert_eq!(f.turns().len(), 2);
}

#[test]
fn unchanged_continuations_report_effort_and_remain_unaccepted() {
    let f = Fixture::new();
    let id = f.start_waiting();
    f.answer("write continue 1", "more", "first\n");
    f.answer("write continue 2", "more", "first\n");
    let reply = f.root.join("grant-two.txt");
    fs::write(&reply, "continue 2").unwrap();
    f.flow(&["reply", &id, "--file", reply.to_str().unwrap()], 0, None);
    let result = f.flow(&["code-package", "--resume", &id], 2, None);
    let question = result["question"].as_str().unwrap();
    assert!(question.contains("Effort by unchanged turn"), "{question}");
    let events = f.events(&id);
    let intents: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "intent" && event["role"] == "flow-work")
        .collect();
    assert_eq!(intents.len(), 3);
    for intent in &intents[1..] {
        let key = intent["key"].as_str().unwrap();
        assert!(question.contains(key));
    }
    for intent in &intents {
        let key = intent["key"].as_str().unwrap();
        assert!(!f
            .workspace(&id)
            .join(".agent-tmp/gateway")
            .join(key)
            .join("accepted.json")
            .exists());
    }
    assert!(question.contains("selected, not verified actual") || question.contains("actual "));
    f.flow(
        &["close", &id, "--reason", "Owner stopped the run"],
        75,
        Some("flow close claim"),
    );
    for intent in intents {
        let key = intent["key"].as_str().unwrap();
        assert!(f
            .workspace(&id)
            .join(".agent-tmp/gateway")
            .join(key)
            .join("accepted.json")
            .exists());
    }
    f.flow(&["code-package", "--resume", &id], 0, None);
    assert_eq!(f.turns().len(), 3);
}

#[test]
fn failed_turn_is_journaled_once_without_resubmission() {
    let f = Fixture::new();
    let id = f.start_waiting();
    fs::write(
        f.root.join("codex/fake-flow/write-continue-1.json"),
        json!({"flowError":{"message":"fixture turn failed"}}).to_string(),
    )
    .unwrap();
    f.grant(&id);
    let first = f.flow(&["code-package", "--resume", &id], 2, None);
    assert!(first["infra"]
        .as_str()
        .unwrap()
        .contains("fixture turn failed"));
    let before = f.turns();
    assert_eq!(before.len(), 2);
    assert_eq!(
        f.events(&id)
            .iter()
            .filter(|event| event["kind"] == "writer turn receipt")
            .count(),
        2
    );
    f.flow(&["code-package", "--resume", &id], 2, None);
    assert_eq!(f.turns().len(), before.len());
    assert_eq!(
        f.events(&id)
            .iter()
            .filter(|event| event["kind"] == "writer turn receipt")
            .count(),
        2
    );
}

#[test]
fn edit_resets_unchanged_turn_counter() {
    let f = Fixture::new();
    let id = f.start_waiting();
    f.answer("write continue 1", "more", "first\n");
    f.answer("write continue 2", "more", "second\n");
    f.answer("write continue 3", "more", "second\n");
    f.answer("write continue 4", "done", "third\n");
    fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
    let reply = f.root.join("grant-four.txt");
    fs::write(&reply, "continue 4").unwrap();
    f.flow(&["reply", &id, "--file", reply.to_str().unwrap()], 0, None);
    f.flow(&["code-package", "--resume", &id], 0, None);
    let events = f.events(&id);
    let progress: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "writer progress")
        .collect();
    assert_eq!(progress.len(), 4);
    assert_eq!(progress[1]["noProgress"], 1);
    assert_eq!(progress[2]["noProgress"], 0);
    assert_eq!(progress[3]["noProgress"], 1);
}

#[test]
fn outside_scope_stops_before_the_next_continuation() {
    let f = Fixture::new();
    let id = f.start_waiting();
    fs::write(f.root.join("codex/fake-flow/write-continue-1.json"), json!({
        "status":"more", "summary":"more", "questions":[], "criteria":[], "changedFiles":[], "checks":[],
        "flowWrites":{"outside.txt":"out of scope\n"}
    }).to_string()).unwrap();
    let reply = f.root.join("grant-two.txt");
    fs::write(&reply, "continue 2").unwrap();
    f.flow(&["reply", &id, "--file", reply.to_str().unwrap()], 0, None);
    let result = f.flow(&["code-package", "--resume", &id], 2, None);
    assert_eq!(result["status"], "waiting");
    assert!(result.to_string().contains("outside.txt"));
    assert_eq!(f.turns().len(), 2);
}

#[test]
fn suspect_receipt_and_warning_are_visible_without_retry() {
    let f = Fixture::new();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"writer-turns", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "continuations":0, "checks":[], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let args_file = f.root.join("args.json");
    fs::write(&args_file, args.to_string()).unwrap();
    f.answer("write", "done", "first\n");
    f.flow(
        &["code-package", "--args", args_file.to_str().unwrap()],
        75,
        Some("submit write"),
    );
    let id = fs::read_dir(f.root.join("zodchi/flows"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .next()
        .unwrap();
    let events = f.events(&id);
    let key = events
        .iter()
        .find(|event| event["kind"] == "intent" && event["role"] == "flow-work")
        .unwrap()["key"]
        .as_str()
        .unwrap();
    let job = f
        .workspace(&id)
        .join(".agent-tmp/gateway")
        .join(key)
        .join("final.json");
    assert!(!job.parent().unwrap().join("accepted.json").exists());
    for _ in 0..150 {
        if job.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let mut result: Value = serde_json::from_slice(&fs::read(&job).unwrap()).unwrap();
    result["status"] = json!("suspect");
    result["result"]["text"] = json!("What task should I do?");
    result["suspectReason"] = json!({"rule":"fixture", "commandCount":20});
    result["compactionRecovery"] = json!("compaction_signal_undeclared");
    // The fake provider has no usage notification; supply an observed gateway receipt
    // at the recovery boundary to check journal and result propagation.
    let turn = &mut result["turns"][0];
    turn["requestCount"] = json!(3);
    turn["inputUnits"] = json!(30);
    turn["cachedInputUnits"] = json!(9);
    turn["outputUnits"] = json!(12);
    turn["reasoningUnits"] = json!(3);
    turn["usageSource"] = json!("thread/tokenUsage/updated");
    turn["unitKind"] = json!("tokens");
    let expected_turn = turn.clone();
    fs::write(&job, result.to_string()).unwrap();
    let stopped = f.flow(&["code-package", "--resume", &id], 2, None);
    assert!(stopped["infra"]
        .as_str()
        .unwrap()
        .contains("What task should I do?"));
    assert_eq!(stopped["writerTurns"].as_array().unwrap().len(), 1);
    let events = f.events(&id);
    let receipt = events
        .iter()
        .find(|event| event["kind"] == "writer turn receipt")
        .unwrap();
    assert_eq!(receipt["turn"], expected_turn);
    assert_eq!(stopped["writerTurns"][0]["turn"], expected_turn);
    assert_eq!(
        stopped["writerTurnWarnings"][0]["compactionRecovery"],
        "compaction_signal_undeclared"
    );
    f.flow(&["code-package", "--resume", &id], 2, None);
    assert_eq!(f.turns().len(), 1);
    assert_eq!(
        f.events(&id)
            .iter()
            .filter(|event| event["kind"] == "writer turn receipt")
            .count(),
        1
    );
}

#[test]
fn review_fix_starts_a_new_conversation_for_its_round() {
    let f = Fixture::new();
    let id = f.start_waiting();
    f.answer("write continue 1", "done", "second\n");
    f.answer("close 1", "more", "third\n");
    f.answer("close 1 continue 1", "done", "fourth\n");
    fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({
        "verdict":"changes_requested", "summary":"Fix the file", "notVerified":[], "gaps":[],
        "findings":[{"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}]
    }).to_string()).unwrap();
    fs::write(f.root.join("codex/fake-flow/review-2.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
    f.grant(&id);
    let waiting = f.flow(&["code-package", "--resume", &id], 2, None);
    assert_eq!(waiting["status"], "waiting");
    f.grant(&id);
    f.flow(&["code-package", "--resume", &id], 0, None);
    let events = f.events(&id);
    let writer: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "intent" && event["role"] == "flow-work")
        .collect();
    assert_eq!(writer.len(), 4);
    let request = |intent: &Value| -> Value {
        serde_json::from_slice(
            &fs::read(
                f.root
                    .join("zodchi/flows")
                    .join(&id)
                    .join(intent["request"].as_str().unwrap()),
            )
            .unwrap(),
        )
        .unwrap()
    };
    assert!(request(writer[2])["resume"].is_null());
    assert_eq!(request(writer[3])["resume"], writer[2]["key"]);
    assert_ne!(writer[1]["round"], writer[2]["round"]);
}

fn question_answer(f: &Fixture, step: &str, status: &str) {
    fs::write(
        f.root
            .join("codex/fake-flow")
            .join(format!("{}.json", step.replace(' ', "-"))),
        json!({"status":status, "summary":"Need a choice", "criteria":[],
            "questions":[{"id":"choice", "text":"Which choice?", "options":[]}],
            "changedFiles":[], "checks":[], "flowWrites":{"code.txt":"question edit\n"}})
        .to_string(),
    )
    .unwrap();
}

fn answer_owner(f: &Fixture, id: &str) {
    let file = f.root.join("owner-answer.txt");
    fs::write(&file, "Use the blue choice.").unwrap();
    f.flow(&["reply", id, "--file", file.to_str().unwrap()], 0, None);
}

fn approve_review(f: &Fixture, round: u32) {
    fs::write(
        f.root.join(format!("codex/fake-flow/review-{round}.json")),
        json!({
            "verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn continuation_questions_keep_edits_and_deliver_the_answer_once() {
    for status in ["question", "blocked"] {
        let f = Fixture::new();
        let id = f.start_waiting();
        question_answer(&f, "write continue 1", status);
        f.grant(&id);
        let waiting = f.flow(&["code-package", "--resume", &id], 2, None);
        assert!(waiting.to_string().contains("Which choice?"));
        assert!(f.deletions().is_empty());
        assert_eq!(
            fs::read_to_string(f.workspace(&id).join("code.txt")).unwrap(),
            "question edit\n"
        );
        assert!(f
            .events(&id)
            .iter()
            .any(|event| event["kind"] == "writer progress"
                && event["step"] == "write continue 1"
                && event["readySnapshot"].is_object()));
        answer_owner(&f, &id);
        f.answer("write continue 1", "done", "finished\n");
        approve_review(&f, 1);
        f.flow(&["code-package", "--resume", &id], 0, None);
        let turns = f.turns();
        let writers: Vec<_> = turns
            .iter()
            .filter(|turn| turn["step"].as_str().unwrap_or("").starts_with("write"))
            .collect();
        assert_eq!(writers.len(), 3);
        assert_eq!(writers[1]["resumed"], writers[2]["resumed"]);
        assert!(writers[2]["resumed"].is_string());
        assert_eq!(f.deletions().len(), 1);
        assert!(writers[2]["prompt"]
            .as_str()
            .unwrap()
            .contains("Use the blue choice."));
        assert_eq!(
            writers
                .iter()
                .filter(|turn| turn["prompt"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Use the blue choice."))
                .count(),
            1
        );
        assert_eq!(
            writers[2]["prompt"]
                .as_str()
                .unwrap()
                .matches("Use the blue choice.")
                .count(),
            1
        );
        assert_eq!(
            fs::read_to_string(f.repo.join("code.txt")).unwrap(),
            "finished\n"
        );
        f.flow(&["code-package", "--resume", &id], 0, None);
        assert_eq!(f.turns().len(), turns.len());
    }
}

#[test]
fn continuation_answer_allows_a_new_missing_file() {
    let f = Fixture::new();
    let id = f.start_waiting();
    question_answer(&f, "write continue 1", "question");
    f.grant(&id);
    let waiting = f.flow(&["code-package", "--resume", &id], 2, None);
    assert!(waiting.to_string().contains("Which choice?"));

    let new_path = "new-test.txt";
    assert!(!f.workspace(&id).join(new_path).exists());
    assert!(!f.repo.join(new_path).exists());
    let answer = f.root.join("owner-answer.txt");
    fs::write(&answer, "Use the blue choice.").unwrap();
    let allowed = f.root.join("allowed.json");
    fs::write(&allowed, json!([new_path]).to_string()).unwrap();
    f.flow(
        &[
            "reply",
            &id,
            "--file",
            answer.to_str().unwrap(),
            "--allow-files",
            allowed.to_str().unwrap(),
        ],
        0,
        None,
    );
    fs::write(
        f.root.join("codex/fake-flow/write-continue-1.json"),
        json!({"status":"done", "summary":"finished", "questions":[], "criteria":[],
            "changedFiles":[], "checks":[], "flowWrites":{"new-test.txt":"created\n"}})
        .to_string(),
    )
    .unwrap();
    approve_review(&f, 1);
    f.flow(&["code-package", "--resume", &id], 0, None);

    let turns = f.turns();
    let writers: Vec<_> = turns
        .iter()
        .filter(|turn| turn["step"] == "write continue 1")
        .collect();
    assert_eq!(writers.len(), 2);
    assert!(writers[1]["resumed"].is_string());
    assert_eq!(writers[0]["resumed"], writers[1]["resumed"]);
    let prompt = writers[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Use the blue choice."));
    assert!(prompt.contains("Files changed outside the writer since the last turn: none."));
    assert_eq!(
        fs::read_to_string(f.repo.join(new_path)).unwrap(),
        "created\n"
    );
    assert!(f.events(&id).iter().any(|event| {
        event["kind"] == "done" && event["step"] == "checks 1" && event["result"]["ok"] == true
    }));
}

#[test]
fn answered_continuation_requires_its_own_unchanged_snapshot() {
    for missing in [false, true] {
        let f = Fixture::new();
        let id = f.start_waiting();
        question_answer(&f, "write continue 1", "question");
        f.grant(&id);
        f.flow(&["code-package", "--resume", &id], 2, None);
        answer_owner(&f, &id);
        if missing {
            let file = f.root.join("zodchi/flows").join(&id).join("events.jsonl");
            let events = f.events(&id);
            let rows: Vec<_> = events
                .iter()
                .filter(|event| {
                    !(event["kind"] == "writer progress" && event["step"] == "write continue 1")
                })
                .map(Value::to_string)
                .collect();
            fs::write(file, format!("{}\n", rows.join("\n"))).unwrap();
        } else {
            fs::write(f.workspace(&id).join("code.txt"), "external edit\n").unwrap();
        }
        let stopped = f.flow(&["code-package", "--resume", &id], 2, None);
        let message = stopped["infra"].as_str().unwrap();
        if missing {
            assert!(
                message.contains("snapshot for write continue 1 is unavailable"),
                "{message}"
            );
        } else {
            assert!(
                message.contains("no longer matches the recorded end of the preceding turn"),
                "{message}"
            );
        }
        assert_eq!(f.turns().len(), 2);
    }
}

#[test]
fn review_fix_question_on_second_continuation_resumes_its_attempt() {
    for status in ["question", "blocked"] {
        let f = Fixture::new();
        let id = f.start_waiting();
        f.answer("write continue 1", "done", "initial fix\n");
        f.answer("close 1", "more", "close first\n");
        f.answer("close 1 continue 1", "more", "close second\n");
        question_answer(&f, "close 1 continue 2", status);
        fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({
        "verdict":"changes_requested", "summary":"Fix the file", "notVerified":[], "gaps":[],
        "findings":[{"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}]
    }).to_string()).unwrap();
        approve_review(&f, 2);
        f.grant(&id);
        f.flow(&["code-package", "--resume", &id], 2, None);
        f.grant(&id);
        f.flow(&["code-package", "--resume", &id], 2, None);
        f.grant(&id);
        let waiting = f.flow(&["code-package", "--resume", &id], 2, None);
        assert!(waiting.to_string().contains("Which choice?"));
        answer_owner(&f, &id);
        f.answer("close 1 continue 2", "done", "review fixed\n");
        f.flow(&["code-package", "--resume", &id], 0, None);
        let turns = f.turns();
        let close: Vec<_> = turns
            .iter()
            .filter(|turn| turn["step"] == "close 1 continue 2")
            .collect();
        assert_eq!(close.len(), 2);
        assert!(close[0]["resumed"].is_string());
        assert_eq!(close[0]["resumed"], close[1]["resumed"]);
        assert!(close[1]["prompt"]
            .as_str()
            .unwrap()
            .contains("Use the blue choice."));
    }
}

#[test]
fn first_turn_question_delivers_the_owner_answer() {
    let f = Fixture::new();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"writer-first-question", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "continuations":1, "checks":[], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let file = f.root.join("args.json");
    fs::write(&file, args.to_string()).unwrap();
    question_answer(&f, "write", "question");
    let waiting = f.flow(&["code-package", "--args", file.to_str().unwrap()], 2, None);
    let id = waiting["runId"].as_str().unwrap();
    answer_owner(&f, id);
    f.answer("write", "done", "first answer\n");
    approve_review(&f, 1);
    f.flow(&["code-package", "--resume", id], 0, None);
    let turns = f.turns();
    assert_eq!(turns[1]["resumed"], "thread-1");
    assert!(turns[1]["prompt"]
        .as_str()
        .unwrap()
        .contains("Use the blue choice."));
}

#[test]
fn timed_out_turn_starts_a_new_conversation_with_the_task_and_summary() {
    let f = Fixture::new();
    let roles = f.root.join("roles");
    fs::create_dir(&roles).unwrap();
    for entry in fs::read_dir(checkout().join("roles")).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            fs::copy(entry.path(), roles.join(entry.file_name())).unwrap();
        }
    }
    let role_file = roles.join("flow-work.json");
    let mut role: Value = serde_json::from_slice(&fs::read(&role_file).unwrap()).unwrap();
    role["timeoutMin"] = json!(0.025);
    fs::write(role_file, role.to_string()).unwrap();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"writer-timeout", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "continuations":1, "checks":[], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let file = f.root.join("args.json");
    fs::write(&file, args.to_string()).unwrap();
    fs::write(
        f.root.join("codex/fake-flow/write.json"),
        json!({"status":"more", "summary":"ignored",
        "criteria":[], "questions":[], "changedFiles":[], "checks":[],
        "flowWrites":{"code.txt":"before timeout\n"}, "flowHang":true})
        .to_string(),
    )
    .unwrap();
    f.answer("write continue 1", "done", "after timeout\n");
    approve_review(&f, 1);
    let finished = f.flow(&["code-package", "--args", file.to_str().unwrap()], 0, None);
    let id = finished["runId"].as_str().unwrap();
    let turns = f.turns();
    assert_eq!(turns[0]["ephemeral"], false);
    assert_eq!(turns[1]["ephemeral"], false);
    assert!(turns[1]["resumed"].is_null());
    let prompt = turns[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Unique snapshot marker"));
    assert!(prompt.contains("writer's turn timed out"));
    assert!(f
        .events(id)
        .iter()
        .any(|event| event["kind"] == "writer conversation restarted"
            && event["step"] == "write continue 1"
            && event["reason"].as_str().unwrap().contains("timeout")));
    assert_eq!(
        fs::read_to_string(f.repo.join("code.txt")).unwrap(),
        "after timeout\n"
    );
}
