use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::harness;
use harness::{Scenario, Template};

const PREFIX: &str = "printf '%s\\n' prefix > retry-prefix";
const FLAKY: &str =
    "if grep -q '^second$' code.txt && test ! -f retry-ready; then : > retry-ready; exit 19; fi";
const SIBLING: &str = "test -f retry-prefix";
const INTEGRATION: &str =
    "test -f retry-prefix && { ! grep -q '^second$' code.txt || test -f retry-ready; }";
const FAST: &str = "project.levels.preReview";

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(
        repo.join(".gitignore"),
        ".agent-tmp/\nretry-prefix\nretry-ready\n",
    )
    .unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    let policy = repo.join(".zodchi");
    fs::create_dir(&policy).unwrap();
    fs::write(
        policy.join("verify.json"),
        json!({
            "levels": {
                "version": 1,
                "package": [PREFIX],
                "preReview": {
                    "always": [
                        {"id": "fixture.flaky", "cmd": FLAKY, "timeoutSec": 30},
                        {"id": "fixture.sibling", "cmd": SIBLING, "timeoutSec": 40}
                    ]
                },
                "integration": {
                    "areas": [],
                    "fallback": {
                        "cargo": [], "e2e": ["fixture"], "commands": [INTEGRATION]
                    }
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

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("check-timeout-owner", seed),
        "Change code.txt and preserve the checks.\n",
    )
}

fn seed_named(repo: &Path) {
    seed(repo);
    fs::write(
        repo.join("named.sh"),
        "if [ \"$1\" = flaky ] && [ ! -f named-ready ]; then : > named-ready; exit 19; fi\n",
    )
    .unwrap();
    fs::write(
        repo.join(".gitignore"),
        ".agent-tmp/\nretry-prefix\nretry-ready\nnamed-ready\n",
    )
    .unwrap();
    let path = repo.join(".zodchi").join("verify.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    policy["levels"]
        .as_object_mut()
        .unwrap()
        .remove("preReview");
    policy["levels"]["integration"]["fallback"]["commands"] = json!([SIBLING]);
    policy["levels"]["namedChecks"] = json!({
        "templates": {"fixture": "sh named.sh {target}"},
        "checks": {
            "fixture.flaky": {"template": "fixture", "target": "flaky", "timeoutSec": 30, "uses": ["loop"]},
            "fixture.sibling": {"template": "fixture", "target": "sibling", "timeoutSec": 30, "uses": ["loop"]}
        }
    });
    policy["levels"]["pathChecks"] =
        json!([{"paths": ["code.txt"], "loop": ["fixture.flaky", "fixture.sibling"]}]);
    fs::write(path, policy.to_string()).unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Named fixture"]);
}

fn seed_named_only(repo: &Path) {
    seed_named(repo);
    let path = repo.join(".zodchi").join("verify.json");
    let mut policy: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    policy["levels"]["package"] = json!(["git --version"]);
    policy["levels"]["integration"]["fallback"]["commands"] = json!(["git --version"]);
    fs::write(path, policy.to_string()).unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Named-only fixture"]);
}

#[test]
fn named_only_timeout_offers_retry_and_preserves_settled_receipts() {
    let f = Scenario::copy_from(
        Template::prepared("named-only-timeout-owner", seed_named_only),
        "Change code.txt.\n",
    );
    let initial = start(&f, false);
    let id = initial["runId"]
        .as_str()
        .unwrap_or_else(|| panic!("named-only start did not create a run: {initial}"));
    let child = "checks 1 named loop";
    let mut events = f.events(id);
    let receipt = events
        .iter()
        .position(|row| row["kind"] == "named loop receipt" && row["step"] == child)
        .unwrap_or_else(|| {
            panic!(
                "named-only checks did not record the child receipt: {initial}; events: {events:?}"
            )
        });
    assert_eq!(events[receipt]["evidence"].as_array().unwrap().len(), 2);
    assert!(!events.iter().any(|row| {
        row["step"] == "checks 1" && row["kind"] == "check ended" && row["result"]["source"] == FAST
    }));
    events.truncate(receipt);
    let end = events
        .iter_mut()
        .find(|row| {
            row["step"] == child
                && row["kind"] == "check ended"
                && row["result"]["checkId"] == "fixture.flaky"
        })
        .unwrap();
    assert_eq!(end["result"]["exitCode"], 19);
    end["result"]["exitCode"] = Value::Null;
    end["result"]["runnerOutcome"] = json!("timeout");
    end["result"]["note"] = json!("stopped at its time limit of 30 s");
    end["result"]["ms"] = json!(30088);
    write_rows(&f, id, &events);
    f.resume(id);
    let original = result_at(&f.events(id), "checks 1", 1).clone();
    let events = f.events(id);
    let retried = result_at(&events, "checks 1", 2);
    let previous = original["evidence"].as_array().unwrap();
    let current = retried["evidence"].as_array().unwrap();
    assert_eq!(previous.len(), 4);
    assert_eq!(current.len(), 4);
    assert_eq!(current[0], previous[0]);
    assert_eq!(current[1], previous[1]);
    let named =
        |rows: &[Value], id: &str| rows.iter().position(|row| row["checkId"] == id).unwrap();
    let sibling = named(previous, "fixture.sibling");
    assert_eq!(
        current[named(current, "fixture.sibling")],
        previous[sibling]
    );
    assert_eq!(current[named(current, "fixture.flaky")]["exitCode"], 0);
    check_starts(&events, child, &[(1, 1), (1, 2), (2, 1)]);
}

#[test]
fn named_loop_timeout_retries_only_the_unsettled_command() {
    let f = Scenario::copy_from(
        Template::prepared("named-timeout-owner", seed_named),
        "Change code.txt.\n",
    );
    let initial = start(&f, false);
    let id = initial["runId"].as_str().unwrap();
    let step = "checks 1";
    let child = "checks 1 named loop";
    let mut events = f.events(id);
    let receipt = events
        .iter()
        .position(|row| row["kind"] == "named loop receipt" && row["step"] == child)
        .unwrap();
    events.truncate(receipt);
    let end = events
        .iter_mut()
        .find(|row| {
            row["step"] == child
                && row["kind"] == "check ended"
                && row["result"]["checkId"] == "fixture.flaky"
        })
        .unwrap();
    assert_eq!(end["result"]["exitCode"], 19);
    end["result"]["exitCode"] = Value::Null;
    end["result"]["runnerOutcome"] = json!("timeout");
    end["result"]["note"] = json!("stopped at its time limit of 30 s");
    end["result"]["ms"] = json!(30088);
    write_rows(&f, id, &events);
    f.resume(id);
    let original = result_at(&f.events(id), step, 1).clone();
    let events = f.events(id);
    let retried = result_at(&events, step, 2);
    let previous = original["evidence"].as_array().unwrap();
    let current = retried["evidence"].as_array().unwrap();
    let sibling = previous
        .iter()
        .find(|row| row["checkId"] == "fixture.sibling")
        .unwrap();
    assert!(current.contains(sibling));
    assert_eq!(
        current
            .iter()
            .find(|row| row["checkId"] == "fixture.flaky")
            .unwrap()["exitCode"],
        0
    );
    check_starts(&events, child, &[(1, 1), (1, 2), (2, 1)]);
}

fn start(f: &Scenario, prior_review: bool) -> Value {
    start_variant(f, prior_review, false, true)
}

fn start_variant(f: &Scenario, prior_review: bool, wave: bool, isolated: bool) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let rounds = if prior_review { 2 } else { 1 };
    if prior_review {
        f.writer("write", "first\n");
        f.review(1, false);
        f.writer("close 1", "second\n");
        f.review(2, true);
    } else {
        f.writer("write", "second\n");
    }
    f.start(
        "code-package",
        json!({
            "label": "check-timeout", "repo": f.repo(), "brief": f.brief(),
            "files": ["code.txt"], "mode": "agent", "isolated": isolated, "wave": wave,
            "rounds": rounds, "fixes": 0, "continuations": 0,
            "models": {
                "writer": {"candidates": [model("fake-writer")]},
                "reviewer": {"candidates": [model("fake-reviewer")]}
            }
        }),
    )
    .expect_code(2)
    .json()
}

#[test]
fn wave_timeout_offers_retry() {
    timeout_variant(true, true);
}

#[test]
fn projectless_timeout_offers_retry() {
    timeout_variant(false, false);
}

fn timeout_variant(wave: bool, isolated: bool) {
    let f = scenario();
    f.writer("write", "second\n");
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let args = json!({
        "label": "check-timeout", "repo": f.repo(), "brief": f.brief(),
        "files": ["code.txt"], "mode": "agent", "isolated": isolated, "wave": wave,
        "rounds": 1, "fixes": 0, "continuations": 0,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    });
    let file = f.root().join("args.json");
    fs::write(&file, args.to_string()).unwrap();
    let output: harness::Out = f
        .cli()
        .args(["flow", "code-package", "--args", file.to_str().unwrap()])
        .env("ZODCHI_FLOW_CUT", format!("checks 1 {FAST} #2"))
        .output()
        .unwrap()
        .into();
    output.expect_code(75);
    let mut runs = fs::read_dir(f.root().join("zodchi").join("flows")).unwrap();
    let id = runs
        .next()
        .unwrap()
        .unwrap()
        .file_name()
        .into_string()
        .unwrap();
    assert!(runs.next().is_none());
    let step = "checks 1";
    check_starts(&f.events(&id), step, &[(1, 1), (1, 2), (1, 3)]);
    substitute_timeout(&f, &id, step);
    f.resume(&id);
    let original = result_at(&f.events(&id), step, 1).clone();
    assert_eq!(
        original["integration"]["status"],
        if wave { "deferred" } else { "not_run" }
    );
    let events = f.events(&id);
    let retried = result_at(&events, step, 2);
    if wave {
        check_starts(&events, step, &[(1, 1), (1, 2), (1, 3), (2, 2)]);
    } else {
        check_starts(&events, step, &[(1, 1), (1, 2), (1, 3), (2, 2), (2, 4)]);
    }
    assert_eq!(retried["tree"], original["tree"]);
    assert_eq!(retried["evidence"][0], original["evidence"][0]);
    assert_eq!(retried["evidence"][2], original["evidence"][2]);
    assert_eq!(retried["evidence"][1]["exitCode"], 0);
}

fn journal_file(f: &Scenario, id: &str) -> PathBuf {
    f.root()
        .join("zodchi")
        .join("flows")
        .join(id)
        .join("events.jsonl")
}

fn write_rows(f: &Scenario, id: &str, rows: &[Value]) {
    let mut text = String::new();
    for row in rows {
        text.push_str(&row.to_string());
        text.push('\n');
    }
    fs::write(journal_file(f, id), text).unwrap();
}

// Use the real admitted workspace and start/end pair. Substitute a settled
// timeout in the end row, then replay from before the batch's done record.
fn substitute_timeout(f: &Scenario, id: &str, step: &str) {
    let mut events = f.events(id);
    if let Some(done) = events
        .iter()
        .position(|row| row["step"] == step && row["kind"] == "done")
    {
        events.truncate(done);
    }
    let end = events
        .iter_mut()
        .find(|row| {
            row["step"] == step
                && row["kind"] == "check ended"
                && row["result"]["checkId"] == "fixture.flaky"
        })
        .unwrap();
    let row = &mut end["result"];
    assert_eq!(row["exitCode"], 19);
    row["exitCode"] = Value::Null;
    row["runnerOutcome"] = json!("timeout");
    row["note"] = json!("stopped at its time limit of 30 s");
    row["ms"] = json!(30088);
    write_rows(f, id, &events);
}

fn result_at<'a>(events: &'a [Value], step: &str, attempt: u32) -> &'a Value {
    &events
        .iter()
        .find(|row| row["step"] == step && row["attempt"] == attempt && row["kind"] == "done")
        .unwrap()["result"]
}

fn check_starts(events: &[Value], step: &str, expected: &[(u32, u32)]) {
    let mut actual = 0;
    for row in events
        .iter()
        .filter(|row| row["step"] == step && row["kind"] == "check started")
    {
        actual += 1;
        assert!(
            actual <= expected.len(),
            "operation=check start rows=4 actual={actual} budget={}",
            expected.len()
        );
        let (attempt, index) = expected[actual - 1];
        assert_eq!(row["attempt"], attempt);
        assert_eq!(row["commandIndex"], index);
    }
    assert_eq!(actual, expected.len());
}

#[test]
fn retry_preserves_the_candidate_and_receipts_then_reaches_the_next_review_once() {
    let f = scenario();
    let initial = start(&f, true);
    assert_eq!(initial["status"], "waiting");
    let id = initial["runId"].as_str().unwrap();
    let step = "checks 2";
    let turns = f.turns();
    assert_eq!(turns.len(), 3);
    assert_eq!(turns[1]["step"], "review 1");
    assert_eq!(turns[2]["step"], "close 1");
    substitute_timeout(&f, id, step);

    f.resume_with_cut(id, &format!("{step} {FAST} #1"))
        .expect_code(75);
    let original = result_at(&f.events(id), step, 1).clone();
    assert_eq!(original["evidence"].as_array().unwrap().len(), 3);
    assert_eq!(original["integration"]["status"], "not_run");
    check_starts(&f.events(id), step, &[(1, 1), (1, 2), (1, 3), (2, 2)]);
    assert_eq!(f.turns(), turns);

    let finished = f.resume(id).expect_code(0).json();
    assert_eq!(finished["approved"], true);
    let events = f.events(id);
    check_starts(&events, step, &[(1, 1), (1, 2), (1, 3), (2, 2), (2, 4)]);
    assert_eq!(result_at(&events, step, 1), &original);
    let authorization = events
        .iter()
        .find(|row| row["kind"] == "rerun" && row["answerType"] == "check timeout")
        .unwrap();
    assert_eq!(authorization["actor"], "program");
    assert!(authorization["ownerAnswer"].is_null());
    let retried = result_at(&events, step, 2);
    assert_eq!(retried["tree"], original["tree"]);
    assert_eq!(retried["checkout"], original["checkout"]);
    assert_eq!(
        retried["integration"]["plan"],
        original["integration"]["plan"]
    );
    assert_eq!(retried["integration"]["status"], "passed");
    assert_eq!(retried["evidence"].as_array().unwrap().len(), 4);
    assert_eq!(retried["evidence"][0], original["evidence"][0]);
    assert_eq!(retried["evidence"][2], original["evidence"][2]);
    assert_eq!(retried["evidence"][1]["checkId"], "fixture.flaky");
    assert_eq!(retried["evidence"][1]["command"], FLAKY);
    assert_eq!(retried["evidence"][1]["timeoutSec"], 30);
    assert_eq!(retried["evidence"][1]["exitCode"], 0);
    assert_ne!(
        retried["evidence"][1]["log"],
        original["evidence"][1]["log"]
    );
    assert_eq!(retried["evidence"][3]["command"], INTEGRATION);
    assert_eq!(finished["rounds"][1]["checks"], *retried);
    assert_eq!(
        events
            .iter()
            .filter(|row| row["kind"] == "rerun" && row["answerType"] == "check timeout")
            .count(),
        1
    );

    let final_turns = f.turns();
    assert_eq!(final_turns.len(), turns.len() + 1);
    assert_eq!(&final_turns[..turns.len()], &turns);
    assert_eq!(final_turns.last().unwrap()["step"], "review 2");
    assert!(final_turns.last().unwrap()["prompt"]
        .as_str()
        .unwrap()
        .contains("program automatically authorized a retry of timed-out checks"));
    f.resume(id).expect_code(0);
    assert_eq!(f.turns(), final_turns);
    assert_eq!(f.events(id), events);
}

#[test]
fn a_reaped_only_retry_is_unknown_and_never_starts_remaining_work() {
    let f = scenario();
    let initial = start(&f, false);
    let id = initial["runId"].as_str().unwrap();
    let step = "checks 1";
    let turns = f.turns();
    substitute_timeout(&f, id, step);
    f.resume_with_cut(id, &format!("{step} {FAST} #1"))
        .expect_code(75);

    let mut events = f.events(id);
    let end = events
        .iter_mut()
        .find(|row| row["kind"] == "check ended" && row["step"] == step && row["attempt"] == 2)
        .unwrap();
    let fields = end.as_object_mut().unwrap();
    fields.remove("result");
    fields.remove("tree");
    fields.remove("commandIndex");
    fields.insert("reaped".into(), json!("absent"));
    write_rows(&f, id, &events);

    let stopped = f.resume(id).expect_code(2).json();
    assert_eq!(stopped["stoppedAt"], "unknown outcome at checks 1");
    assert_ne!(stopped["approved"], true);
    assert_eq!(f.turns(), turns);
    check_starts(&f.events(id), step, &[(1, 1), (1, 2), (1, 3), (2, 2)]);
}

#[test]
fn mixed_failure_is_reported_before_timeout_retry() {
    let f = scenario();
    let initial = start(&f, false);
    let id = initial["runId"].as_str().unwrap();
    let step = "checks 1";
    substitute_timeout(&f, id, step);
    let mut events = f.events(id);
    let sibling = events
        .iter_mut()
        .find(|row| {
            row["step"] == step
                && row["kind"] == "check ended"
                && row["result"]["checkId"] == "fixture.sibling"
        })
        .unwrap();
    sibling["result"]["exitCode"] = json!(23);
    write_rows(&f, id, &events);

    let stopped = f.resume(id).expect_code(2).json();
    assert_ne!(stopped["approved"], true);
    let origin = result_at(&f.events(id), step, 1).clone();
    let events = f.events(id);
    check_starts(&events, step, &[(1, 1), (1, 2), (1, 3), (2, 2)]);
    let retried = result_at(&events, step, 2);
    assert_eq!(retried["evidence"][2], origin["evidence"][2]);
    assert_eq!(retried["evidence"][1]["exitCode"], 0);
    assert_eq!(retried["evidence"][2]["exitCode"], 23);
}

#[test]
fn a_second_timeout_uses_the_ordinary_failure_path() {
    let f = scenario();
    let initial = start(&f, false);
    let id = initial["runId"].as_str().unwrap();
    let step = "checks 1";
    substitute_timeout(&f, id, step);
    f.resume_with_cut(id, &format!("{step} {FAST} #1"))
        .expect_code(75);
    let mut events = f.events(id);
    let end = events
        .iter_mut()
        .find(|row| row["kind"] == "check ended" && row["step"] == step && row["attempt"] == 2)
        .unwrap();
    end["result"]["exitCode"] = Value::Null;
    end["result"]["runnerOutcome"] = json!("timeout");
    end["result"]["note"] = json!("stopped at its time limit of 30 s");
    end["result"]["ms"] = json!(30088);
    write_rows(&f, id, &events);
    let stopped = f.resume(id).expect_code(2).json();
    assert_ne!(stopped["reason"], "check timeout");
    assert_ne!(stopped["approved"], true);
    let events = f.events(id);
    assert_eq!(
        events
            .iter()
            .filter(|row| {
                row["kind"] == "rerun" && row["actor"] == "program" && row["step"] == step
            })
            .count(),
        1
    );
    check_starts(&events, step, &[(1, 1), (1, 2), (1, 3), (2, 2)]);
    assert_eq!(
        result_at(&events, step, 2)["evidence"][1]["runnerOutcome"],
        "timeout"
    );
}

#[test]
fn newly_reached_integration_timeout_gets_its_own_retry() {
    let f = scenario();
    let initial = start(&f, true);
    let id = initial["runId"].as_str().unwrap();
    let step = "checks 2";
    substitute_timeout(&f, id, step);
    f.resume_with_cut(id, &format!("{step} project.levels.integration.verify #1"))
        .expect_code(75);

    let mut events = f.events(id);
    let end = events
        .iter_mut()
        .find(|row| {
            row["kind"] == "check ended"
                && row["step"] == step
                && row["attempt"] == 2
                && row["result"]["command"] == INTEGRATION
        })
        .unwrap();
    end["result"]["exitCode"] = Value::Null;
    end["result"]["runnerOutcome"] = json!("timeout");
    end["result"]["note"] = json!("stopped at its time limit");
    write_rows(&f, id, &events);

    let finished = f.resume(id).expect_code(0).json();
    assert_eq!(finished["approved"], true);
    let events = f.events(id);
    check_starts(
        &events,
        step,
        &[(1, 1), (1, 2), (1, 3), (2, 2), (2, 4), (3, 4)],
    );
    let first = result_at(&events, step, 1);
    let second = result_at(&events, step, 2);
    let third = result_at(&events, step, 3);
    assert_eq!(first["tree"], third["tree"]);
    assert_eq!(first["checkout"], third["checkout"]);
    assert_eq!(second["evidence"][0], third["evidence"][0]);
    assert_eq!(second["evidence"][1], third["evidence"][1]);
    assert_eq!(second["evidence"][2], third["evidence"][2]);
    assert_eq!(second["evidence"][3]["runnerOutcome"], "timeout");
    assert_eq!(third["evidence"][3]["exitCode"], 0);
    assert_eq!(
        events
            .iter()
            .filter(|row| {
                row["kind"] == "rerun" && row["actor"] == "program" && row["step"] == step
            })
            .count(),
        2
    );
}

#[test]
fn a_failed_automatic_retry_uses_the_ordinary_failure_path() {
    let f = scenario();
    let initial = start(&f, false);
    let id = initial["runId"].as_str().unwrap();
    let step = "checks 1";
    substitute_timeout(&f, id, step);
    f.resume_with_cut(id, &format!("{step} {FAST} #1"))
        .expect_code(75);
    let mut events = f.events(id);
    let end = events
        .iter_mut()
        .find(|row| row["kind"] == "check ended" && row["step"] == step && row["attempt"] == 2)
        .unwrap();
    end["result"]["exitCode"] = json!(23);
    write_rows(&f, id, &events);
    let stopped = f.resume(id).expect_code(2).json();
    assert_ne!(stopped["approved"], true);
    assert_ne!(stopped["reason"], "check timeout");
    let events = f.events(id);
    assert_eq!(result_at(&events, step, 2)["evidence"][1]["exitCode"], 23);
    check_starts(&events, step, &[(1, 1), (1, 2), (1, 3), (2, 2)]);
}
