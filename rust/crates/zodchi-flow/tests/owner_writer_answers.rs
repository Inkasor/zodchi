//! Owner answers are journaled before a writer continuation is resumed.

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use zodchi_core::{
    config::Config,
    util::{GatewayError, Result},
};
use zodchi_flow_code_package::{self as package, Exit, ReplyHooks, ReplyInput};
use zodchi_flow_engine::{
    agent, checks,
    journal::{new_run_id, Journal},
};

const CHARS: usize = 100;
const BYTES: usize = 300;

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

fn checkout() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
}

struct FakeRun {
    root: PathBuf,
    repo: PathBuf,
}

impl FakeRun {
    fn new() -> Self {
        let root = checks::temp_dir("test", "owner-writer-fake").unwrap();
        let repo = root.join("repo");
        for dir in [
            &repo,
            &root.join("home"),
            &root.join("zodchi"),
            &root.join("codex/fake-flow"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let fixture = Self { root, repo };
        fs::write(fixture.root.join("codex/fake-auth.json"), "{}").unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        fs::write(fixture.repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
        fs::write(fixture.repo.join("code.txt"), "base\n").unwrap();
        fixture.git(&["add", ".gitignore", "code.txt"]);
        fixture.git(&["commit", "-qm", "Fixture"]);
        fs::write(fixture.root.join("brief.md"), "Keep the writer's edits.\n").unwrap();
        fixture
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut cmd = Command::new(program.as_ref());
        cmd.current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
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
            cmd.env_remove(key);
        }
        cmd
    }

    fn git(&self, args: &[&str]) {
        let out = self.command("git").args(args).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn flow(&self, args: &[&str], code: i32) -> String {
        self.flow_with_cut(args, code, None)
    }

    fn flow_with_cut(&self, args: &[&str], code: i32, cut: Option<&str>) -> String {
        let bins = fixture_binaries::binaries();
        let mut command = self.command(&bins.cli);
        command
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &bins.flow_codex);
        if let Some(cut) = cut {
            command.env("ZODCHI_FLOW_CUT", cut);
        }
        let out = command.output().unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_eq!(
            out.status.code(),
            Some(code),
            "{args:?}: {stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    fn answer(&self, step: &str, status: &str, text: &str) {
        let answer = json!({"status": status, "flowWrites": {"code.txt": text}, "summary": status,
            "criteria": [], "questions": [], "changedFiles": [], "checks": []});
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

    fn reply(&self, id: &str, text: &str, code: i32) -> String {
        let file = self.root.join("reply.txt");
        fs::write(&file, text).unwrap();
        self.flow(&["reply", id, "--file", file.to_str().unwrap()], code)
    }
}

impl Drop for FakeRun {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn fake_writer_grants_survive_repeated_resume_and_preserve_work() {
    let f = FakeRun::new();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"owner-writer", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "continuations":0, "checks":[], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let args_file = f.root.join("args.json");
    fs::write(&args_file, args.to_string()).unwrap();
    f.answer("write", "more", "initial\n");
    f.answer("write continue 1", "more", "first\n");
    f.answer("write continue 2", "more", "second\n");
    f.answer("write continue 3", "done", "final\n");
    fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
    let first: Value =
        serde_json::from_str(&f.flow(&["code-package", "--args", args_file.to_str().unwrap()], 2))
            .unwrap();
    let id = first["runId"]
        .as_str()
        .unwrap_or_else(|| panic!("launch did not return a run ID: {first}"));
    assert_eq!(first["status"], "waiting");
    let status: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
    assert_eq!(status["reason"], "writer continuation limit");
    let initial = f.events(id);
    for invalid in [
        "continue 0",
        "continue 33",
        "continue x",
        "continue 1\nextra: no",
        "continue 1\n\n",
        "continue 1\0",
    ] {
        f.reply(id, invalid, 1);
        assert_eq!(f.events(id), initial, "{invalid}");
    }
    let bad_encoding = f.root.join("bad-encoding.txt");
    fs::write(&bad_encoding, [0xff]).unwrap();
    f.flow(&["reply", id, "--file", bad_encoding.to_str().unwrap()], 1);
    assert_eq!(f.events(id), initial);
    f.reply(id, "continue 2\ndirection: Keep the first change.", 0);
    let ready: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
    assert_eq!(ready["status"], "ready");
    f.flow_with_cut(
        &["code-package", "--resume", id],
        75,
        Some("submit write continue 1"),
    );
    let stopped: Value =
        serde_json::from_str(&f.flow(&["code-package", "--resume", id], 2)).unwrap();
    assert_eq!(stopped["runId"], id);
    let before = f.events(id);
    f.flow(&["code-package", "--resume", id], 2);
    assert_eq!(f.events(id), before);
    assert_eq!(
        before
            .iter()
            .filter(|e| e["kind"] == "writer grant")
            .count(),
        1
    );
    f.reply(id, "continue 1", 0);
    let finished: Value =
        serde_json::from_str(&f.flow(&["code-package", "--resume", id], 0)).unwrap();
    assert_eq!(finished["runId"], id);
    assert_eq!(finished["approved"], true);
    assert_eq!(
        fs::read_to_string(f.repo.join("code.txt")).unwrap(),
        "final\n"
    );
    let turns: Vec<Value> = fs::read_to_string(f.root.join("codex/fake-turns.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let delivery: Vec<_> = turns
        .iter()
        .filter(|turn| {
            turn["prompt"]
                .as_str()
                .unwrap_or("")
                .contains("Keep the first change.")
        })
        .collect();
    assert_eq!(delivery.len(), 1);
    assert_eq!(delivery[0]["step"], "write continue 1");
    assert_eq!(
        turns
            .iter()
            .filter(|turn| turn["step"].as_str().unwrap_or("").starts_with("write"))
            .count(),
        4
    );
}

#[test]
fn pinned_budget_continues_without_a_writer_grant() {
    let f = FakeRun::new();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"budgeted-writer", "repo":f.repo, "brief":f.root.join("brief.md"),
        "files":["code.txt"], "mode":"agent", "continuations":0, "checks":[], "verify":[],
        "budget":{"calls":3}, "models":{"writer":{"candidates":[model("fake-writer")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}});
    let args_file = f.root.join("args.json");
    fs::write(&args_file, args.to_string()).unwrap();
    f.answer("write", "more", "initial\n");
    f.answer("write continue 1", "more", "first\n");
    f.answer("write continue 2", "more", "second\n");
    let stopped: Value =
        serde_json::from_str(&f.flow(&["code-package", "--args", args_file.to_str().unwrap()], 2))
            .unwrap();
    let id = stopped["runId"]
        .as_str()
        .unwrap_or_else(|| panic!("launch did not return a run ID: {stopped}"));
    let status: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
    assert_eq!(status["reason"], "budget");
    let events = f.events(id);
    assert!(!events
        .iter()
        .any(|event| event["reason"] == "writer continuation limit"));
    assert!(!events.iter().any(|event| event["kind"] == "writer grant"));
    for step in ["write", "write continue 1", "write continue 2"] {
        assert!(events
            .iter()
            .any(|event| event["kind"] == "intent" && event["step"] == step));
    }
}

#[test]
fn fake_stalled_writer_delivers_optional_direction_to_the_resumed_writer() {
    for (choice, direction) in [
        ("continue", None),
        ("continue", Some("Inspect the retained change.")),
        ("rerun", None),
        ("rerun", Some("Inspect the retained change.")),
        ("close", None),
    ] {
        let f = FakeRun::new();
        let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
        let args = json!({"label":"stalled-writer", "repo":f.repo, "brief":f.root.join("brief.md"),
            "files":["code.txt"], "mode":"agent", "continuations":8, "checks":[], "verify":[],
            "models":{"writer":{"candidates":[model("fake-writer"), model("second-writer")]},
                "reviewer":{"candidates":[model("fake-reviewer")]}}});
        let args_file = f.root.join("args.json");
        fs::write(&args_file, args.to_string()).unwrap();
        for step in ["write", "write continue 1", "write continue 2"] {
            f.answer(step, "more", "retained\n");
        }
        fs::write(f.root.join("codex/fake-flow/review-1.json"), json!({"verdict":"approved", "summary":"Approved", "findings":[], "notVerified":[], "gaps":[]}).to_string()).unwrap();
        let stopped: Value = serde_json::from_str(
            &f.flow(&["code-package", "--args", args_file.to_str().unwrap()], 2),
        )
        .unwrap();
        let id = stopped["runId"]
            .as_str()
            .unwrap_or_else(|| panic!("launch did not return a run ID: {stopped}"));
        let status: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
        assert_eq!(status["reason"], "writer no progress");
        if choice == "close" {
            f.flow(&["close", id, "--reason", "Owner stopped the run"], 0);
            let closed: Value = serde_json::from_str(&f.flow(&["status", id], 0)).unwrap();
            assert_eq!(closed["status"], "closed");
            assert!(!f.events(id).iter().any(|event| event["step"] == "review 1"));
            continue;
        }
        f.answer("write continue 2", "done", "retained\n");
        let text = direction.map_or_else(
            || choice.to_string(),
            |line| format!("{choice}\ndirection: {line}"),
        );
        f.reply(id, &text, 0);
        let finished: Value =
            serde_json::from_str(&f.flow(&["code-package", "--resume", id], 0)).unwrap();
        assert_eq!(finished["runId"], id);
        assert_eq!(finished["approved"], true);
        assert_eq!(
            fs::read_to_string(f.repo.join("code.txt")).unwrap(),
            "retained\n"
        );
        let events = f.events(id);
        let intents: Vec<_> = events
            .iter()
            .filter(|event| event["kind"] == "intent" && event["step"] == "write continue 2")
            .collect();
        assert_eq!(intents.len(), 2);
        assert_eq!(
            intents[1]["model"],
            if choice == "rerun" {
                "second-writer"
            } else {
                "fake-writer"
            }
        );
        let turns: Vec<Value> = fs::read_to_string(f.root.join("codex/fake-turns.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let delivered: Vec<_> = turns
            .iter()
            .filter(|turn| {
                turn["prompt"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Inspect the retained change.")
            })
            .collect();
        assert_eq!(delivered.len(), usize::from(direction.is_some()));
        if let Some(turn) = delivered.first() {
            assert_eq!(turn["step"], "write continue 2");
        }
    }
}

#[test]
fn every_question_kind_has_its_commands_and_file_limits() {
    let run = json!({"workflow":"code-package", "inputs":{"args":{"isolated":true}}});
    let cases = [
        (
            json!({"reason":"writer continuation limit", "question":"grant"}),
            "continue <1..32>",
            true,
        ),
        (
            json!({"reason":"writer no progress", "question":"progress"}),
            "direction: <one sentence>",
            true,
        ),
        (
            json!({"reason":"not-converging", "question":"convergence"}),
            "accept",
            true,
        ),
        (
            json!({"reason":"review gaps", "question":"gaps", "gaps":[{"id":"g1-1"}]}),
            "g1-1: accept",
            true,
        ),
        (
            json!({"reason":"scope", "question":"scope", "scope":["extra.txt"]}),
            "extra.txt",
            true,
        ),
        (
            json!({"reason":"protected change", "question":"protected", "scope":["tests/x"]}),
            "tests/x",
            true,
        ),
        (
            json!({"reason":"writer question", "question":"what next?"}),
            "owner's answer",
            true,
        ),
        (
            json!({"reason":"patch refused", "step":"apply write", "question":"resolve", "next":"Resolve the refusal."}),
            "Resolve the refusal.",
            false,
        ),
        (
            json!({"reason":"budget", "question":"budget"}),
            "--add-calls",
            false,
        ),
    ];
    for (mut waiting, needle, has_file) in cases {
        waiting["kind"] = json!("waiting");
        let mut status = json!({"runId":"run", "status":"waiting"});
        package::credits(&run, &[waiting], &mut status, CHARS, BYTES);
        let form = &status["answerForm"];
        assert!(form.to_string().contains(needle), "{form}");
        assert!(form["closeCommand"].is_array(), "{form}");
        if has_file {
            assert_eq!(form["maxChars"], CHARS, "{form}");
            assert_eq!(form["maxBytes"], BYTES, "{form}");
        }
    }
}

fn hooks() -> ReplyHooks {
    ReplyHooks {
        check_reply_open: |_, _| Ok(()),
        no_scope_wait: |id| GatewayError(format!("No scope: {id}")),
        read_input: |path, _| Ok(fs::read_to_string(path)?),
        private_places: |_, _| [(String::new(), "<one>"), (String::new(), "<two>")],
        record_answer: |journal, id, event, _| {
            journal.append(event)?;
            Ok(Exit {
                code: 0,
                result: json!({"runId": id, "status": "ready"}),
            })
        },
        max_chars: CHARS,
        max_bytes: BYTES,
    }
}

fn config(home: PathBuf) -> Config {
    Config {
        root: None,
        jobs_dir: None,
        roles_dir: home.clone(),
        codex_bin: PathBuf::new(),
        accounts: vec![],
        max_parallel_jobs: 1,
        standalone: true,
        home,
    }
}

fn reply(journal: &mut Journal, cfg: &Config, run: &Value, id: &str, text: &str) -> Result<Exit> {
    let file = journal.file("answer.txt");
    fs::write(&file, text)?;
    package::handle_reply(
        journal,
        ReplyInput {
            id,
            config: cfg,
            run,
            file: file.to_str(),
            allow_files: None,
            answered: None,
            no_new_decisions: false,
        },
        &hooks(),
        |_, _, _| unreachable!("expected a choice reply"),
    )
}

#[test]
fn grants_are_validated_before_append_and_direction_is_delivered_once() {
    let home = checks::temp_dir("test", "writer-answers").unwrap();
    let cfg = config(home.clone());
    let id = new_run_id();
    let run = json!({"workflow": "code-package", "version": "1", "inputs": {"args": {}}});
    let mut journal = Journal::create(&home, &id, &run).unwrap();
    journal.append(json!({"kind": "intent", "step": "write", "effect": "gateway job", "role": agent::ROLE})).unwrap();
    journal.append(json!({"kind": "waiting", "step": "write", "writerStep": "write", "reason": "writer continuation limit", "question": "Grant turns"})).unwrap();
    let mut status = json!({"status": "waiting", "runId": id});
    package::credits(&run, journal.events(), &mut status, CHARS, BYTES);
    let form = &status["answerForm"];
    assert_eq!(form["maxChars"], CHARS);
    assert_eq!(form["maxBytes"], BYTES);
    assert!(form["template"]
        .as_str()
        .unwrap()
        .contains("continue <1..32>"));

    let before = journal.snapshot().unwrap();
    for invalid in [
        "continue 0",
        "continue 33",
        "continue x",
        "continue 1\nother: x",
    ] {
        assert!(
            reply(&mut journal, &cfg, &run, &id, invalid).is_err(),
            "{invalid}"
        );
        assert_eq!(journal.snapshot().unwrap(), before);
    }
    reply(
        &mut journal,
        &cfg,
        &run,
        &id,
        "continue 2\ndirection: Inspect the retained work.",
    )
    .unwrap();
    let events = journal.snapshot().unwrap();
    let grant = events.last().unwrap();
    assert_eq!(grant["kind"], "writer grant");
    assert_eq!(grant["turns"], 2);
    assert_eq!(grant["writerDirection"], "Inspect the retained work.");
    assert!(journal
        .pending_remarks_for_role(&events, Some("review"))
        .unwrap()
        .is_empty());
    let remarks = journal
        .pending_remarks_for_role(&events, Some(agent::ROLE))
        .unwrap();
    assert_eq!(remarks.len(), 1);
    let remark_id = remarks[0].id.clone();
    journal.append(json!({"kind": "remarks attached", "step": "write continue 1", "attempt": 1, "remarkIds": [remark_id]})).unwrap();
    assert_eq!(
        journal
            .pending_remarks_for_role(journal.events(), Some(agent::ROLE))
            .unwrap()
            .len(),
        1
    );
    journal
        .append(json!({"kind": "done", "step": "write continue 1", "attempt": 1}))
        .unwrap();
    assert!(journal
        .pending_remarks_for_role(journal.events(), Some(agent::ROLE))
        .unwrap()
        .is_empty());
    checks::remove(&home);
}

#[test]
fn stalled_writer_accepts_legacy_choices_and_optional_direction() {
    let home = checks::temp_dir("test", "stalled-writer-answers").unwrap();
    let cfg = config(home.clone());
    for (answer, choice, direction) in [
        ("continue", "continue", None),
        ("rerun", "rerun", None),
        (
            "continue\ndirection: Check the output.",
            "continue",
            Some("Check the output."),
        ),
        (
            "rerun\ndirection: Check the output.",
            "rerun",
            Some("Check the output."),
        ),
    ] {
        let id = new_run_id();
        let run = json!({"workflow": "code-package", "version": "1", "inputs": {"args": {}}});
        let mut journal = Journal::create(&home, &id, &run).unwrap();
        journal.append(json!({"kind": "waiting", "step": "write continue 1", "reason": "writer no progress", "question": "Choose"})).unwrap();
        let mut status = json!({"status": "waiting", "runId": id});
        package::credits(&run, journal.events(), &mut status, CHARS, BYTES);
        let template = status["answerForm"]["template"].as_str().unwrap();
        assert!(template.contains("continue") && template.contains("rerun"));
        assert!(template.contains("direction: <one sentence> (optional)"));
        assert!(template.contains("Close command:"));
        reply(&mut journal, &cfg, &run, &id, answer).unwrap();
        let events = journal.snapshot().unwrap();
        let event = events.last().unwrap();
        assert_eq!(event["ownerAnswer"], choice);
        assert_eq!(event["writerDirection"].as_str(), direction);
    }
    checks::remove(&home);
}
