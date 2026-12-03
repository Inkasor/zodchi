use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

const LINE: &str = "cargo test --offline --test a --test b selected";
const INTEGRATION: &str = "printf 'integration reached\\n'";
const SOURCE: &str = "project.levels.package";
const NOTE: &str = "Cargo test ran zero tests.";

fn seed(repo: &Path, b_name: &str) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\ntarget/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"zero-test-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::create_dir(repo.join("src")).unwrap();
    fs::write(repo.join("src").join("lib.rs"), "").unwrap();
    fs::create_dir(repo.join("tests")).unwrap();
    fs::write(
        repo.join("tests").join("a.rs"),
        "#[test]\nfn spare_a() { panic!(\"must not be selected\"); }\n",
    )
    .unwrap();
    fs::write(
        repo.join("tests").join("b.rs"),
        format!(
            "#[test]\nfn {b_name}() {{\n\
                assert_eq!(std::fs::read_to_string(\"code.txt\").unwrap().trim(), \"candidate\");\n\
            }}\n"
        ),
    )
    .unwrap();
    fs::create_dir(repo.join(".zodchi")).unwrap();
    fs::write(
        repo.join(".zodchi").join("verify.json"),
        json!({
            "levels": {
                "version": 1,
                "package": [LINE],
                "integration": {
                    "areas": [],
                    "fallback": {"cargo": ["zero-test-fixture"], "e2e": [], "commands": [INTEGRATION]}
                },
                "release": {"run": "ci"}
            }
        })
        .to_string(),
    )
    .unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn seed_zero(repo: &Path) {
    seed(repo, "spare_b");
}

fn seed_mixed(repo: &Path) {
    seed(repo, "selected");
}

fn scenario(tag: &str, seed: fn(&Path)) -> Scenario {
    Scenario::copy_from(Template::prepared(tag, seed), "Update code.txt.\n")
}

fn args(f: &Scenario) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "rust-test-check-gate", "repo": f.repo(), "brief": f.brief(),
        "files": ["code.txt"], "mode": "agent", "isolated": true,
        "rounds": 1, "fixes": 0, "continuations": 0,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn rows<'a>(events: &'a [Value], step: &str, kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["step"] == step && event["kind"] == kind)
        .collect()
}

fn only<'a>(events: &'a [Value], step: &str, kind: &str) -> &'a Value {
    let rows = rows(events, step, kind);
    assert_eq!(rows.len(), 1, "{step}: {kind}: {rows:?}");
    rows[0]
}

fn assert_zero(row: &Value) {
    assert_eq!(row["command"], LINE);
    assert_eq!(row["source"], SOURCE);
    assert_eq!(row["exitCode"], 1);
    assert_eq!(row["processExitCode"], 0);
    assert_eq!(row["note"].as_str().unwrap().lines().next(), Some(NOTE));
    assert_eq!(
        row["rustTests"],
        json!({"status": "zero", "suites": 2, "executed": 0, "ignored": 0, "filteredOut": 2})
    );
}

#[test]
fn ordinary_package_cannot_approve_zero_selected_tests_even_after_replay() {
    let f = scenario("rust-test-gate-zero", seed_zero);
    f.writer("write", "candidate\n");
    f.writer("fix 1.1", "different candidate\n");
    f.review(1, true);

    let initial = f.start("code-package", args(&f)).expect_code(2).json();
    let waiting = if initial["question"]
        .as_str()
        .is_some_and(|question| question.contains("Starting checks failed"))
    {
        let id = initial["runId"].as_str().unwrap();
        f.reply(id, "proceed").expect_code(0);
        f.resume(id).expect_code(2).json()
    } else {
        initial
    };
    assert_eq!(waiting["status"], "waiting");
    assert_ne!(waiting["approved"], true);
    assert!(waiting["question"].as_str().unwrap().contains(NOTE));
    assert_eq!(f.turns().len(), 1);

    let id = waiting["runId"].as_str().unwrap();
    let events = f.events(id);
    let done = &only(&events, "checks 1", "done")["result"];
    assert_eq!(done["ok"], false);
    assert_eq!(done["integration"]["status"], "not_run");
    assert_eq!(done["evidence"].as_array().unwrap().len(), 1);
    assert_zero(&done["evidence"][0]);
    let log = fs::read_to_string(done["evidence"][0]["log"].as_str().unwrap()).unwrap();
    assert_eq!(
        log.lines()
            .filter(|line| *line == "running 0 tests")
            .count(),
        2
    );

    f.reply(id, "fix 1").expect_code(0);
    f.resume_with_cut(id, "checks 1.1 project.levels.package #1")
        .expect_code(75);
    let cut = f.events(id);
    let receipt = &only(&cut, "checks 1.1", "check ended")["result"];
    assert_zero(receipt);
    assert!(rows(&cut, "checks 1.1", "done").is_empty());
    let log = Path::new(receipt["log"].as_str().unwrap());
    assert!(log.starts_with(f.root()));
    fs::remove_file(log).unwrap();

    let replayed = f.resume(id).expect_code(2).json();
    assert_eq!(replayed["status"], "waiting");
    assert_ne!(replayed["approved"], true);
    assert!(replayed["question"].as_str().unwrap().contains(NOTE));
    let events = f.events(id);
    only(&events, "checks 1.1", "check started");
    assert_eq!(
        &only(&events, "checks 1.1", "check ended")["result"],
        receipt
    );
    let done = &only(&events, "checks 1.1", "done")["result"];
    assert_eq!(done["ok"], false);
    assert_eq!(done["integration"]["status"], "not_run");
    assert_eq!(done["evidence"].as_array().unwrap().len(), 1);
    assert_zero(&done["evidence"][0]);
    assert_eq!(done["evidence"][0]["log"], receipt["log"]);

    let turns = f.turns();
    let steps: Vec<_> = turns
        .iter()
        .map(|turn| turn["step"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["write", "fix 1.1"]);
    let prompt = turns[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains(NOTE));
    assert!(prompt.contains("running 0 tests"));
}

#[test]
fn ordinary_package_approves_one_executed_test_with_an_empty_target() {
    let f = scenario("rust-test-gate-mixed", seed_mixed);
    f.writer("write", "candidate\n");
    f.review(1, true);

    let initial = f.start("code-package", args(&f)).expect_code(2).json();
    assert!(initial["question"]
        .as_str()
        .unwrap()
        .contains("Starting checks failed"));
    let id = initial["runId"].as_str().unwrap();
    f.reply(id, "proceed").expect_code(0);
    let approved = f.resume(id).expect_code(0).json();
    assert_eq!(approved["approved"], true);
    let events = f.events(approved["runId"].as_str().unwrap());
    let done = &only(&events, "checks 1", "done")["result"];
    assert_eq!(done["ok"], true);
    assert_eq!(done["integration"]["status"], "passed");
    let evidence = done["evidence"].as_array().unwrap();
    assert_eq!(evidence.len(), 2);
    assert_eq!(evidence[0]["command"], LINE);
    assert_eq!(evidence[0]["exitCode"], 0);
    assert!(evidence[0].get("processExitCode").is_none());
    assert!(evidence[0].get("rustTests").is_none());
    assert_eq!(evidence[1]["command"], INTEGRATION);
    let log = fs::read_to_string(evidence[0]["log"].as_str().unwrap()).unwrap();
    assert!(log.lines().any(|line| line == "running 0 tests"));
    assert!(log.lines().any(|line| line == "running 1 test"));
}
