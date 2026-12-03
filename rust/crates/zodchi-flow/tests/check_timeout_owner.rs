use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[path = "support/harness.rs"]
mod harness;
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

fn start(f: &Scenario, prior_review: bool) -> Value {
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
            "files": ["code.txt"], "mode": "agent", "isolated": true, "wave": false,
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
    let done = events
        .iter()
        .position(|row| row["step"] == step && row["kind"] == "done")
        .unwrap();
    events.truncate(done);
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

fn refuse(f: &Scenario, id: &str, text: &str, why: &str) {
    let events = f.events(id);
    let out = f.reply(id, text).expect_code(1);
    assert!(
        out.stdout.contains(why) || out.stderr.contains(why),
        "{}\n{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(f.events(id), events);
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

    let waiting = f.resume(id).expect_code(2).json();
    assert_eq!(waiting["status"], "waiting");
    assert_ne!(waiting["approved"], true);
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["reason"], "check timeout");
    assert_eq!(status["answerForm"]["options"], json!(["retry"]));
    assert_eq!(
        status["answerForm"]["commandArgs"],
        json!(["zodchi", "flow", "reply", id, "--file", "<answer.txt>"])
    );
    let resume = format!("zodchi flow code-package --resume {id} --detach");
    assert_eq!(status["answerForm"]["resumeCommand"], resume);
    assert!(status["findings"].as_array().is_some_and(|findings| {
        findings.iter().any(|finding| {
            finding["firstRound"] == 1
                && finding["history"]
                    .as_array()
                    .and_then(|history| history.last())
                    .is_some_and(|entry| entry["state"] != "closed")
        })
    }));

    let events = f.events(id);
    let original = result_at(&events, step, 1).clone();
    assert_eq!(original["evidence"].as_array().unwrap().len(), 3);
    assert_eq!(original["integration"]["status"], "not_run");
    let reference = waiting["candidate"]["ref"].as_str().unwrap();
    assert_eq!(
        f.git(&["rev-parse", &format!("{reference}^{{tree}}")]),
        original["tree"].as_str().unwrap()
    );
    f.resume(id).expect_code(2);
    assert_eq!(f.events(id), events);
    assert_eq!(f.turns(), turns);
    refuse(&f, id, "fix 1", "Reply needs retry in the answer file.");

    let answer = f.reply(id, "retry").expect_code(0).json();
    assert_eq!(answer["status"], "ready");
    assert_eq!(answer["resumeCommand"], resume);
    refuse(
        &f,
        id,
        "retry",
        "This check timeout already has a retry answer.",
    );

    f.resume_with_cut(id, &format!("{step} {FAST} #1"))
        .expect_code(75);
    check_starts(&f.events(id), step, &[(1, 1), (1, 2), (1, 3), (2, 2)]);
    assert_eq!(f.turns(), turns);

    let finished = f.resume(id).expect_code(0).json();
    assert_eq!(finished["approved"], true);
    let events = f.events(id);
    check_starts(&events, step, &[(1, 1), (1, 2), (1, 3), (2, 2), (2, 4)]);
    assert_eq!(result_at(&events, step, 1), &original);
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
    assert_eq!(f.resume(id).expect_code(2).json()["status"], "waiting");
    f.reply(id, "retry").expect_code(0);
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
