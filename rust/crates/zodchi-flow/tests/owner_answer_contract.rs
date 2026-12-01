//! Exercise invalid structured answers through the CLI with a local fake provider.

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use zodchi_flow_engine::checks;

#[path = "support/fixture_binaries.rs"]
mod fixture_binaries;

const SOURCE: &str = "export const limit = 10;";
const MODEL_INPUT: &str = "the copper sundial in the garden";
const RAW_REPLY: &str = "the apple trees are flowering";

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
        let root = checks::temp_dir("test", "model-answer").unwrap();
        let repo = root.join("repo");
        for dir in [
            &repo,
            &root.join("codex/fake-flow"),
            &root.join("home"),
            &root.join("zodchi"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        let fixture = Self { root, repo };
        fixture.write("codex/fake-auth.json", &json!({}));
        fixture.git(&["init", "-q"]);
        fs::write(fixture.repo.join("limit.mjs"), format!("{SOURCE}\n")).unwrap();
        fixture.git(&["add", "limit.mjs"]);
        fixture.git(&["commit", "-qm", "Fixture source"]);
        fixture
    }

    fn command(&self, program: impl AsRef<Path>) -> Command {
        let mut command = Command::new(program.as_ref());
        command
            .current_dir(&self.repo)
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env("ZODCHI_HOME", self.root.join("zodchi"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("ZODCHI_ROLES", checkout().join("roles"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Flow fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@localhost")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_NAME", "Flow fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@localhost")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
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
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn flow(&self, args: &[&str], code: i32) -> Value {
        let binaries = fixture_binaries::binaries();
        let output = self
            .command(&binaries.cli)
            .arg("flow")
            .args(args)
            .env("ZODCHI_CODEX_BIN", &binaries.flow_codex)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{args:?}: {stdout}\n{stderr}"
        );
        for marker in [MODEL_INPUT, RAW_REPLY] {
            assert!(
                !stdout.contains(marker) && !stderr.contains(marker),
                "{args:?} leaked {marker}"
            );
        }
        serde_json::from_str(&stdout).unwrap()
    }

    fn write(&self, file: &str, data: &Value) -> PathBuf {
        let path = self.root.join(file);
        fs::write(&path, data.to_string()).unwrap();
        path
    }

    fn answer(&self, step: &str, data: Value) {
        self.write(
            &format!("codex/fake-flow/{}.json", step.replace(' ', "-")),
            &data,
        );
    }

    fn jsonl(&self, file: &str) -> Vec<Value> {
        fs::read_to_string(self.root.join(file))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn events(&self, id: &str) -> Vec<Value> {
        self.jsonl(&format!("zodchi/flows/{id}/events.jsonl"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn invalid_reply_does_not_append_and_valid_reply_resumes_the_same_run() {
    let fixture = Fixture::new();
    let question = "Which value does the module export?";
    let alias = "repo1/limit.mjs";
    let args = fixture.write(
        "args.json",
        &json!({
            "label": "limit", "goal": "Document the limit.",
            "repos": [fixture.repo], "out": fixture.root.join("brief.md"),
            "questions": [{"question": question, "files": []}],
        }),
    );
    fixture.answer(
        "plan",
        json!({"questions": [{"question": question, "files": [alias]}]}),
    );
    fixture.answer("facts 1", json!({
        "facts": [{"claim": "The module exports a limit of ten.", "file": alias, "line": 1, "quote": SOURCE}],
        "unknowns": [],
    }));
    let markdown = "# Limit\n\n## Review boundary\nKeep the change to the limit.\n\n## Checks\nRead the exported value.";
    fixture.answer(
        "draft",
        json!({"markdown": markdown, "unverified": [], "ownerDecisions": [{
            "question": "Which value?", "options": ["Ten", "Another"], "default": "Ten",
        }]}),
    );
    let waiting = fixture.flow(&["design-brief", "--args", args.to_str().unwrap()], 2);
    assert_eq!(waiting["status"], "waiting");
    let id = waiting["runId"].as_str().unwrap();
    let before = fixture.events(id);
    let answer = fixture.root.join("answer.txt");
    for invalid in [&b"\xff"[..], &b"answer\0"[..]] {
        fs::write(&answer, invalid).unwrap();
        let binaries = fixture_binaries::binaries();
        let output = fixture
            .command(&binaries.cli)
            .args(["flow", "reply", id, "--file", answer.to_str().unwrap()])
            .env("ZODCHI_CODEX_BIN", &binaries.flow_codex)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert_eq!(fixture.events(id), before);
    }
    fs::write(&answer, "Use ten.\n").unwrap();
    let reply = fixture.flow(
        &[
            "reply",
            id,
            "--file",
            answer.to_str().unwrap(),
            "--answered",
            "all",
        ],
        0,
    );
    assert_eq!(reply["runId"], id);
    let events = fixture.events(id);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "rerun" && event["ownerAnswer"] == "Use ten.")
            .count(),
        1
    );
    fixture.answer(
        "draft",
        json!({"markdown": markdown, "unverified": [], "ownerDecisions": []}),
    );
    fixture.answer("review", json!({"verdict": "blocked", "summary": "A source check is missing.", "notVerified": [],
        "findings": [{"id": "F1", "severity": "important", "location": "limit.mjs:1", "problem": "A source check is missing."}]}));
    let resumed = fixture.flow(&["design-brief", "--resume", id], 2);
    assert_eq!(resumed["runId"], id);
    assert!(
        fixture
            .events(id)
            .iter()
            .filter(|event| event["kind"] == "done" && event["step"] == "draft")
            .count()
            >= 2
    );
}
