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

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("review-repair-gate", seed),
        "Fix the named file.\n",
    )
}

fn args(f: &Scenario, review_repair: Value) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "low"});
    json!({
        "label": "repair-gate", "repo": f.repo(), "brief": f.brief(),
        "files": ["code.txt"], "mode": "agent", "isolated": true, "wave": true,
        "rounds": 1, "continuations": 0, "checks": [], "verify": [],
        "reviewRepair": review_repair,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]},
            "repairConfirmer": {"candidates": []}
        }
    })
}

fn assert_parser_refusal(value: Value, message: &str) {
    let f = scenario();
    let mut raw = args(&f, value);
    raw["brief"] = json!(f.root().join("missing-brief.md"));
    let out = f.start("code-package", raw).expect_code(2).json();
    assert_eq!(out["refused"].as_str(), Some(message), "{out}");
    assert!(!f.root().join("codex/fake-turns.jsonl").exists());
}

#[test]
fn opt_in_is_recognized_but_refused_before_launch() {
    assert_parser_refusal(
        json!(true),
        "args.reviewRepair is not available in this build; omit it or set it to false",
    );
}

// Null is "not given", as for every other optional argument: the option stays off and the
// parser goes on to the next refusal (here the missing brief), without a model turn.
#[test]
fn null_is_treated_as_not_given() {
    let f = scenario();
    let mut raw = args(&f, Value::Null);
    raw["brief"] = json!(f.root().join("missing-brief.md"));
    let out = f.start("code-package", raw).expect_code(2).json();
    let refused = out["refused"].as_str().unwrap_or_default();
    assert!(
        !refused.is_empty() && !refused.contains("reviewRepair"),
        "{out}"
    );
    assert!(!f.root().join("codex/fake-turns.jsonl").exists());
}

#[test]
fn a_string_is_not_a_boolean() {
    assert_parser_refusal(json!("false"), "args.reviewRepair is true or false");
}

#[test]
fn explicit_off_runs_the_legacy_review_without_a_confirmer() {
    let f = scenario();
    f.writer("write", "fixed\n");
    f.review(1, true);
    let result = f
        .start("code-package", args(&f, json!(false)))
        .expect_code(0)
        .json();
    assert_eq!(result["approved"], true);
    let turns = f.turns();
    assert!(turns.iter().any(|turn| turn["step"] == "review 1"));
    assert!(!turns.iter().any(|turn| turn["step"]
        .as_str()
        .is_some_and(|step| step.starts_with("rr "))));
}
