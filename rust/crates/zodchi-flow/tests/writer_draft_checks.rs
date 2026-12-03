//! A draft check supplies evidence to a continuation, not a fix or review.

use serde_json::{json, Value};
use std::{fs, path::Path};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

const CHECK: &str = "IFS= read -r state < code.txt; \
    if [ \"$state\" = green ]; then exit 0; fi; \
    printf 'fixture saw an unfinished draft\\n'; exit 7";
const WRITE_PROBE: &str = "draft checks after write continue 1 attempt 1";
const GREEN_PROBE: &str = "draft checks after write continue 2 attempt 1";
const FIX_PROBE: &str = "draft checks after fix 1.1 continue 1 attempt 1";

fn seed_policy(repo: &Path, blocked: &[&str]) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join(".gitattributes"), "code.txt text eol=lf\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::create_dir(repo.join(".zodchi")).unwrap();
    let policy = json!({
        "writerBlockedTools": blocked,
        "levels": {
            "version": 1,
            "package": [CHECK],
            "integration": {
                "areas": [{
                    "paths": ["code.txt"],
                    "cargo": ["fixture"],
                    "e2e": [],
                    "commands": ["exit 0"]
                }],
                "fallback": {"cargo": ["fixture"], "e2e": [], "commands": ["exit 0"]}
            },
            "release": {"run": "ci"}
        }
    });
    fs::write(repo.join(".zodchi").join("verify.json"), policy.to_string()).unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn seed_blocked(repo: &Path) {
    seed_policy(repo, &["cargo", "rustc"]);
}

fn seed_other_tools(repo: &Path) {
    seed_policy(repo, &["node"]);
}

fn scenario(blocked: bool) -> Scenario {
    let template = if blocked {
        Template::prepared("draft-checks-rust-blocked", seed_blocked)
    } else {
        Template::prepared("draft-checks-other-tools", seed_other_tools)
    };
    let f = Scenario::copy_from(template, "Make code.txt contain green.\n");
    f.review(1, true);
    f
}

fn args(f: &Scenario, continuations: u32) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    json!({
        "label": "writer-draft-checks",
        "repo": f.repo(),
        "brief": f.brief(),
        "files": ["code.txt"],
        "mode": "agent",
        "isolated": true,
        "rounds": 1,
        "fixes": 2,
        "continuations": continuations,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    })
}

fn start_after_starting_checks(f: &Scenario, continuations: u32, code: i32) -> Value {
    let initial = f
        .start("code-package", args(f, continuations))
        .expect_code(2)
        .json();
    assert!(initial["question"]
        .as_str()
        .unwrap()
        .contains("Starting checks failed"));
    let id = initial["runId"].as_str().unwrap();
    f.reply(id, "proceed").expect_code(0);
    f.resume(id).expect_code(code).json()
}

fn more(f: &Scenario, step: &str, text: &str) {
    f.answer(
        step,
        json!({
            "status": "more", "summary": "There is still work to do.",
            "flowWrites": {"code.txt": text},
            "criteria": [], "questions": [], "changedFiles": [], "checks": []
        }),
    );
}

fn check_exits(events: &[Value], step: &str) -> Vec<i64> {
    events
        .iter()
        .filter(|row| {
            row["kind"] == "check ended" && row["step"] == step && row["result"]["command"] == CHECK
        })
        .map(|row| row["result"]["exitCode"].as_i64().unwrap())
        .collect()
}

fn prompt<'a>(turns: &'a [Value], step: &str) -> &'a str {
    turns.iter().find(|turn| turn["step"] == step).unwrap()["prompt"]
        .as_str()
        .unwrap()
}

#[test]
fn draft_checks_respect_the_grant_and_replay_before_the_next_turn() {
    let f = scenario(true);
    more(&f, "write", "first\n");
    more(&f, "write continue 1", "red\n");
    more(&f, "write continue 2", "green\n");
    f.writer("write continue 3", "green\n");
    let source_head = f.git(&["rev-parse", "HEAD"]);

    let out = start_after_starting_checks(&f, 1, 2);
    let id = out["runId"].as_str().unwrap();
    assert_eq!(
        f.status(id).expect_code(0).json()["reason"],
        "writer continuation limit"
    );
    assert!(!f.events(id).iter().any(|row| row["kind"] == "writer draft"));
    assert_eq!(f.turns().len(), 2);

    f.reply(id, "continue 2").expect_code(0);
    let cut = format!("writer draft checked after {WRITE_PROBE}");
    f.resume_with_cut(id, &cut).expect_code(75);
    let events = f.events(id);
    assert_eq!(check_exits(&events, WRITE_PROBE), [7]);
    assert_eq!(f.turns().len(), 2);
    assert!(!events.iter().any(|row| {
        row["step"] == "apply write" || row["step"] == "fix 1.1" || row["step"] == "review 1"
    }));
    assert_eq!(f.git(&["rev-parse", "HEAD"]), source_head);
    assert_eq!(
        fs::read_to_string(f.repo().join("code.txt")).unwrap(),
        "base\n"
    );

    let finished = f.resume(id).expect_code(0).json();
    assert_eq!(finished["approved"], true);
    let turns = f.turns();
    let steps: Vec<_> = turns
        .iter()
        .map(|turn| turn["step"].as_str().unwrap())
        .collect();
    assert_eq!(
        steps,
        [
            "write",
            "write continue 1",
            "write continue 2",
            "write continue 3",
            "review 1"
        ]
    );
    let red = prompt(&turns, "write continue 2");
    assert!(red.contains("Draft checks failed."), "{red}");
    assert!(red.contains("fixture saw an unfinished draft"), "{red}");
    assert!(!red.contains("check-failure.json"), "{red}");
    assert!(!red.contains(CHECK), "{red}");
    let green = prompt(&turns, "write continue 3");
    assert!(green.contains("Draft checks passed."), "{green}");
    assert!(
        !green.contains("fixture saw an unfinished draft"),
        "{green}"
    );

    let events = f.events(id);
    assert_eq!(check_exits(&events, WRITE_PROBE), [7]);
    assert_eq!(check_exits(&events, GREEN_PROBE), [0]);
    assert_eq!(check_exits(&events, "checks 1"), [0]);
    let pins: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "writer draft")
        .collect();
    assert_eq!(pins.len(), 2);
    assert_eq!(pins[0]["step"], WRITE_PROBE);
    assert_eq!(pins[0]["writerStep"], "write");
    assert_eq!(pins[1]["step"], GREEN_PROBE);
    assert_ne!(pins[0]["tree"], pins[1]["tree"]);
}

#[test]
fn a_draft_probe_in_a_fix_leaves_both_ordinary_fixes_available() {
    let f = scenario(true);
    more(&f, "write", "first\n");
    more(&f, "write continue 1", "red\n");
    f.writer("write continue 2", "red\n");
    more(&f, "fix 1.1", "first fix\n");
    more(&f, "fix 1.1 continue 1", "red fix\n");
    f.writer("fix 1.1 continue 2", "red fix\n");
    f.writer("fix 1.2", "green\n");

    let out = start_after_starting_checks(&f, 2, 0);
    assert_eq!(out["approved"], true);
    let events = f.events(out["runId"].as_str().unwrap());
    for step in [WRITE_PROBE, "checks 1", FIX_PROBE, "checks 1.1"] {
        assert_eq!(check_exits(&events, step), [7], "{step}");
    }
    assert_eq!(check_exits(&events, "checks 1.2"), [0]);
    let turns = f.turns();
    let fix = prompt(&turns, "fix 1.1 continue 2");
    assert!(fix.contains("Draft checks failed."), "{fix}");
    let steps: Vec<_> = turns
        .iter()
        .map(|turn| turn["step"].as_str().unwrap())
        .collect();
    assert_eq!(
        steps,
        [
            "write",
            "write continue 1",
            "write continue 2",
            "fix 1.1",
            "fix 1.1 continue 1",
            "fix 1.1 continue 2",
            "fix 1.2",
            "review 1"
        ]
    );
}

#[test]
fn first_turn_done_and_other_tool_blocks_do_not_probe() {
    for blocked in [true, false] {
        let f = scenario(blocked);
        if blocked {
            f.writer("write", "green\n");
        } else {
            more(&f, "write", "first\n");
            more(&f, "write continue 1", "second\n");
            f.writer("write continue 2", "green\n");
        }
        let out = start_after_starting_checks(&f, 2, 0);
        let events = f.events(out["runId"].as_str().unwrap());
        assert!(!events.iter().any(|row| row["kind"] == "writer draft"));
        assert!(!events.iter().any(|row| {
            row["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("draft checks after "))
        }));
        assert_eq!(check_exits(&events, "checks 1"), [0]);
        assert_eq!(f.turns().len(), if blocked { 2 } else { 4 });
    }
}
