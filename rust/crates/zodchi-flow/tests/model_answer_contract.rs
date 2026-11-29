//! Exercise invalid structured answers through the CLI with a local fake provider.

use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
use zodchi_core::util::sha256_hex;
use zodchi_flow_engine::{gateway, journal::new_run_id, review_contract::check_review};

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
        let root = std::env::temp_dir().join(format!("zodchi-model-answer-{}", new_run_id()));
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

    fn final_receipt(&self, key: &str) -> Vec<u8> {
        let repo = self.repo.canonicalize().unwrap();
        let digest = sha256_hex(repo.to_string_lossy().as_bytes());
        fs::read(
            self.root
                .join(format!("zodchi/local-jobs/{digest}/{key}/final.json")),
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn malformed_review_names_the_field_without_quoting_its_value() {
    let mut review = json!({"verdict": "blocked"});
    assert!(check_review(&review).unwrap_err().contains("findings"));
    let finding = json!({"id": "F1", "severity": "important", "location": "limit.mjs:1", "problem": "Evidence is missing."});
    review["findings"] = json!([finding.clone(), {
        "id": "F2", "severity": "important", "location": "limit.mjs:1", "problem": [RAW_REPLY],
    }]);
    let error = check_review(&review).unwrap_err();
    assert!(error.contains("findings[2].problem") && !error.contains(RAW_REPLY));
    review["findings"] = json!([finding]);
    assert_eq!(check_review(&review), Ok(()));
}

#[test]
fn design_brief_revalidates_saved_answers_until_an_explicit_rerun() {
    let fixture = Fixture::new();
    let question = "Which value does the module export?";
    let alias = "repo1/limit.mjs";
    let args = fixture.write(
        "args.json",
        &json!({
            "label": "limit", "goal": format!("Document the limit. {MODEL_INPUT}"),
            "repos": [fixture.repo], "out": fixture.root.join("brief.md"),
            "questions": [{"question": question, "files": []}],
        }),
    );
    fixture.answer(
        "plan",
        json!({"questions": [{"question": question, "files": [alias]}]}),
    );
    let bad_facts = json!({"facts": [], "unknowns": {"text": RAW_REPLY}});
    fixture.answer("facts 1", bad_facts.clone());
    let markdown = "# Limit\n\n## Review boundary\nKeep the change to the limit.\n\n## Checks\nRead the exported value.";
    let bad_draft = json!({"markdown": markdown, "ownerDecisions": [{
        "question": "Which limit?", "options": ["Ten", [RAW_REPLY]], "default": "Ten",
    }]});
    fixture.answer("draft", bad_draft.clone());
    fixture.answer(
        "review",
        json!({"verdict": "blocked", "summary": RAW_REPLY, "notVerified": []}),
    );

    let facts_stop = fixture.flow(&["design-brief", "--args", args.to_str().unwrap()], 2);
    let id = facts_stop["runId"].as_str().unwrap();
    let resume = ["design-brief", "--resume", id];
    let mut stopped = facts_stop.clone();
    for (step, field, original, replacement) in [
        (
            "facts 1",
            "unknowns",
            bad_facts,
            json!({
                "facts": [{"claim": "The module exports a limit of ten.", "file": alias, "line": 1, "quote": SOURCE}],
                "unknowns": [],
            }),
        ),
        (
            "draft",
            "ownerDecisions[1].options[2]",
            bad_draft,
            json!({
                "markdown": markdown, "ownerDecisions": [], "unverified": [],
            }),
        ),
    ] {
        assert_eq!(
            stopped["stoppedAt"],
            format!("invalid answer at {step}"),
            "{}",
            stopped
        );
        let key = gateway::base_key(id, step, 1);
        let original_receipt = fixture.final_receipt(&key);
        let receipt: Value = serde_json::from_slice(&original_receipt).unwrap();
        assert_eq!(receipt["result"]["data"], original);
        let step_arg = if step == "facts 1" {
            "\"facts 1\""
        } else {
            step
        };
        let reason = stopped["infra"].as_str().unwrap();
        assert!(reason.contains(field) && reason.contains(&key), "{reason}");
        assert!(
            reason.contains(&format!("`zodchi flow design-brief --resume {id}`")),
            "{reason}"
        );
        assert!(
            reason.contains(&format!(
                "`zodchi flow design-brief --resume {id} --rerun {step_arg}`"
            )),
            "{reason}"
        );

        let status = fixture.flow(&["status", id], 0);
        assert_eq!(status["infra"], reason);
        let turns = fixture.jsonl("codex/fake-turns.jsonl");
        let events = fixture.events(id);
        let stop = events.last().unwrap();
        assert_eq!(stop["step"], step);
        assert_eq!(stop["what"], reason);
        assert!(!stop.to_string().contains(RAW_REPLY));
        fixture.answer(step, replacement);
        assert_eq!(fixture.flow(&resume, 2)["infra"], reason);
        assert_eq!(fixture.jsonl("codex/fake-turns.jsonl"), turns);
        assert_eq!(fixture.final_receipt(&key), original_receipt);

        stopped = fixture.flow(&["design-brief", "--resume", id, "--rerun", step], 2);
        let after = fixture.events(id);
        assert!(after.starts_with(&events));
        let new_key = gateway::base_key(id, step, 2);
        assert!(after
            .iter()
            .any(|event| event["kind"] == "intent" && event["key"] == new_key));
        assert!(after.iter().any(|event| event["kind"] == "done"
            && event["step"] == step
            && event["attempt"] == 2));
        assert_eq!(fixture.final_receipt(&key), original_receipt);
    }

    assert_eq!(stopped["stoppedAt"], "invalid answer at review");
    assert!(stopped["infra"].as_str().unwrap().contains("findings"));
    fixture.answer("review", json!({
        "verdict": "blocked", "summary": "A source check is missing.", "notVerified": [],
        "findings": [{"id": "F1", "severity": "important", "location": "limit.mjs:1", "problem": "A source check is missing."}],
    }));
    let blocked = fixture.flow(&["design-brief", "--resume", id, "--rerun", "review"], 2);
    assert_eq!(blocked["review"]["verdict"], "blocked");
    assert_eq!(blocked["facts"], 1);
    assert!(!fixture.root.join("brief.md").exists());
    let steps: Vec<_> = fixture
        .jsonl("codex/fake-turns.jsonl")
        .into_iter()
        .map(|turn| turn["step"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        steps,
        ["plan", "facts 1", "facts 1", "draft", "draft", "review", "review"]
    );
}
