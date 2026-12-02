use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    harness::git(repo, &["add", ".gitignore", "code.txt"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn fixture() -> Scenario {
    Scenario::copy_from(
        Template::prepared("round-limit-project-level", seed),
        "Fix the named file.\n",
    )
}

fn start(f: &Scenario, level: Option<&str>) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let args = json!({
        "label": "round-limit",
        "repo": f.repo(),
        "brief": f.brief(),
        "files": ["code.txt"],
        "mode": "agent",
        "isolated": true,
        "rounds": 1,
        "continuations": 0,
        "checks": ["git --version"],
        "verify": [],
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "hardWriter": {"candidates": [model("fake-expert")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    });
    f.writer("write", "first\n");
    f.review(1, false);
    let file = f.root().join("args.json");
    fs::write(&file, args.to_string()).unwrap();
    let mut command = vec!["flow", "code-package", "--args", file.to_str().unwrap()];
    if let Some(level) = level {
        command.extend(["--level", level]);
    }
    f.invoke(&command).expect_code(2).json()
}

fn check_wait(f: &Scenario, waiting: &Value, suffix: &str) {
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review round limit");
    let id = waiting["runId"].as_str().unwrap();
    let events = f.events(id);
    let mut waits = events
        .iter()
        .filter(|row| row["kind"] == "waiting" && row["reason"] == "review round limit");
    let row = waits.next().unwrap();
    assert!(waits.next().is_none());
    assert_eq!(row["expertUsed"], false);
    assert_eq!(
        row["modelNote"],
        "Proposed expert: hardWriter codex fake-expert medium."
    );
    let expected = format!(
        "After 1 review rounds, open important findings and history: {}. {} \
         Choose expert, accept or the close command.{suffix}",
        row["findings"],
        row["modelNote"].as_str().unwrap(),
    );
    assert_eq!(row["question"], expected);
    assert_eq!(waiting["question"], expected);
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["question"], expected);
    assert_eq!(status["answerForm"]["options"], json!(["expert", "accept"]));
}

#[test]
fn pinned_question_is_saved_and_replayed_without_a_new_turn() {
    let f = fixture();
    let waiting = start(&f, Some("working"));
    let id = waiting["runId"].as_str().unwrap();
    let suffix = " The project level for this review is working.";
    check_wait(&f, &waiting, suffix);
    let turns = f.turns();
    let steps = ["write", "review 1"];
    for (index, turn) in turns.iter().enumerate() {
        let actual = index + 1;
        let budget = steps.len();
        assert!(
            actual <= budget,
            "operation: model turns; rows: {budget}; actual: {actual}; budget: {budget}"
        );
        assert_eq!(turn["step"], steps[index]);
    }
    assert_eq!(turns.len(), steps.len());

    let repeated = f.resume(id).expect_code(2).json();
    check_wait(&f, &repeated, suffix);
    assert_eq!(repeated["question"], waiting["question"]);
    assert_eq!(f.turns(), turns);
}

#[test]
fn unpinned_question_keeps_its_exact_text() {
    let f = fixture();
    let waiting = start(&f, None);
    check_wait(&f, &waiting, "");
}
