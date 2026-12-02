//! A round-bound scope approval is explicit in an ordinary continuation.

use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(repo.join("extra.txt"), "unchanged\n").unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

#[test]
fn owner_scope_is_explicit_in_the_new_continuation_only() {
    let f = Scenario::copy_from(
        Template::prepared("owner-scope-prompt", seed),
        "You may change code.txt only.\n",
    );
    f.answer(
        "write",
        json!({
            "status": "more", "summary": "Work remains", "questions": [],
            "flowWrites": {"code.txt": "draft\n"}, "criteria": [],
            "changedFiles": [], "checks": []
        }),
    );
    f.writer("write continue 1", "final\n");
    f.review(1, true);
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let waiting = f
        .start(
            "code-package",
            json!({
                "label": "owner-scope-prompt", "repo": f.repo(), "brief": f.brief(),
                "files": ["code.txt"], "mode": "agent", "continuations": 0,
                "checks": [], "verify": [],
                "models": {
                    "writer": {"candidates": [model("fake-writer")]},
                    "reviewer": {"candidates": [model("fake-reviewer")]}
                }
            }),
        )
        .expect_code(2)
        .json();
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(
        f.status(id).expect_code(0).json()["reason"],
        "writer continuation limit"
    );
    let answer = f.root().join("continue.txt");
    let paths = f.root().join("scope.json");
    fs::write(&answer, "continue 1\n").unwrap();
    fs::write(&paths, json!(["extra.txt"]).to_string()).unwrap();
    f.invoke(&[
        "flow",
        "reply",
        id,
        "--file",
        answer.to_str().unwrap(),
        "--allow-files",
        paths.to_str().unwrap(),
    ])
    .expect_code(0);

    f.resume_with_cut(id, "submit write continue 1")
        .expect_code(75);
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);
    let turns = f.turns();
    let heading = "Owner-approved additional writable paths for this round:";
    let block = format!(
        "{heading}\n- extra.txt\n\
         This approval supersedes earlier writable-path restrictions for the listed paths only."
    );
    let delivered: Vec<&Value> = turns
        .iter()
        .filter(|row| row["prompt"].as_str().unwrap_or("").contains(heading))
        .collect();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0]["step"], "write continue 1");
    let prompt = delivered[0]["prompt"].as_str().unwrap();
    assert_eq!(prompt.matches(&block).count(), 1, "{prompt}");

    let rows = f.events(id);
    f.resume(id).expect_code(0);
    assert_eq!(f.turns(), turns);
    assert_eq!(f.events(id), rows);
}
