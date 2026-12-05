//! Owner decisions at the review round limit: decision tables and process boundaries.
use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_flow_code_package::{choice_form, review_round_action, ReviewAction};

use crate::harness;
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
        Template::prepared("round-limit-owner", seed),
        "Fix the named file.\n",
    )
}

fn agent_args(f: &Scenario, isolated: bool, wave: bool) -> Value {
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    json!({"label":"round-limit", "repo":f.repo(), "brief":f.brief(),
        "files":["code.txt"], "mode":"agent", "isolated":isolated, "wave":wave, "rounds":1, "continuations":0,
        "checks":["git --version"], "verify":[], "models":{
            "writer":{"candidates":[model("fake-writer")]}, "hardWriter":{"candidates":[model("fake-expert")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}})
}

fn start(f: &Scenario, isolated: bool, approved: bool, wave: bool) -> Value {
    let args = agent_args(f, isolated, wave);
    f.writer("write", "first\n");
    f.review(1, approved);
    f.start("code-package", args)
        .expect_code(if approved { 0 } else { 2 })
        .json()
}

#[test]
fn expert_round_is_journaled_and_approves_once() {
    let f = scenario();
    let waiting = start(&f, true, false, false);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review round limit");
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["reason"], "review round limit");
    for text in ["F1", "history", "hardWriter", "fake-expert"] {
        assert!(
            status["question"].as_str().unwrap().contains(text),
            "{status}"
        );
    }
    let form = status["answerForm"]["template"].as_str().unwrap();
    assert!(
        form.contains("model: <provider model effort>")
            && form.contains("direction: <one sentence>")
    );
    let handoff = f
        .invoke(&["flow", "status", id, "--handoff", "--text"])
        .expect_code(0)
        .stdout;
    assert!(
        handoff.contains("model: <provider model effort>")
            && handoff.contains("direction: <one sentence>")
    );
    let before = f.events(id);
    let refused = f
        .reply(id, "expert\nmodel: codex fake-reviewer medium")
        .expect_code(1);
    let error = format!("{}{}", refused.stdout, refused.stderr);
    assert!(
        error.contains("same model as the reviewer")
            && error.contains("model: <provider model effort>")
    );
    assert_eq!(f.events(id), before);
    f.writer("expert round", "fixed\n");
    f.review(2, true);
    f.reply(
        id,
        "expert\nmodel: codex chosen-expert high\ndirection: Check the boundary.",
    )
    .expect_code(0)
    .json();
    f.resume_with_cut(id, "submit expert round").expect_code(75);
    let result = f.resume(id).expect_code(0).json();
    assert_eq!(result["approved"], true);
    assert_eq!(result["expertRound"]["model"]["model"], "chosen-expert");
    assert_eq!(result["rounds"][1]["checks"]["ok"], true);
    let events = f.events(id);
    assert_eq!(
        events
            .iter()
            .filter(|e| e["kind"] == "rerun" && e["answerType"] == "review round limit")
            .count(),
        1
    );
    let intent = events
        .iter()
        .find(|e| e["kind"] == "intent" && e["step"] == "expert round")
        .unwrap();
    assert_eq!(intent["model"], "chosen-expert");
    let request: Value = serde_json::from_slice(
        &fs::read(
            f.root()
                .join("zodchi/flows")
                .join(id)
                .join(intent["request"].as_str().unwrap()),
        )
        .unwrap(),
    )
    .unwrap();
    assert!(request["resume"].is_null());
    let turns = f.turns();
    assert!(turns.iter().any(|t| t["step"] == "review 2"));
    let prompt = turns.iter().find(|t| t["step"] == "expert round").unwrap()["prompt"]
        .as_str()
        .unwrap();
    for text in [
        "F1",
        "history",
        "Check the boundary.",
        "change.diff",
        "first",
    ] {
        assert!(prompt.contains(text), "{prompt}");
    }
    f.resume(id).expect_code(0).json();
    assert_eq!(f.turns(), turns);
    // The budget of Git process starts for this whole scenario, per system. Lower it with every
    // reduction; never raise it. (Linux 248: B keeps interrupted-apply blobs reachable, +3 starts;
    // batching the blob writes is 1.0.12 debt. Windows and macOS start more; finding why macOS
    // needs about 100 more is 1.1.0 debt.)
    let budget = if cfg!(target_os = "macos") {
        349
    } else if cfg!(windows) {
        250
    } else {
        248
    };
    let starts = f.git_starts();
    assert!(
        starts <= budget,
        "the engine started Git {starts} times; the budget is {budget}; most frequent: {}",
        f.git_start_summary()
    );
}

#[test]
fn round_limit_reply_contract() {
    for (used, isolated, offered, refused) in [
        (false, true, vec!["expert", "accept"], vec!["close"]),
        (false, false, vec!["expert"], vec!["accept", "close"]),
        (true, true, vec!["accept"], vec!["expert", "close"]),
        (true, false, vec![], vec!["expert", "accept", "close"]),
    ] {
        let run = json!({"inputs":{"args":{"isolated":isolated}}});
        let waiting = json!({"reason":"review round limit", "expertUsed":used});
        let form = choice_form("run", &run, &waiting).unwrap();
        let names: Vec<_> = form
            .choices
            .iter()
            .map(|choice| choice.name.as_str())
            .collect();
        assert_eq!(names, offered);
        for word in offered {
            let parsed = form.parse(word.as_bytes(), 1024, 1024).unwrap();
            assert_eq!(parsed.choice, word);
        }
        for word in refused {
            assert!(
                form.parse(word.as_bytes(), 1024, 1024).is_err(),
                "{used}/{isolated}/{word}"
            );
        }
    }
}

#[test]
fn review_round_contract() {
    use ReviewAction::{Accept, Approve, CloseFindings, Expert, Stop, Wait};
    let expert = json!({"kind":"rerun", "answerType":"review round limit", "round":2,
        "ownerAnswer":"expert", "expertModel":{"model":"chosen-expert"}});
    let accept = json!({"kind":"rerun", "answerType":"review round limit", "round":2, "ownerAnswer":"accept"});
    let after_expert = json!({"kind":"rerun", "answerType":"review round limit", "round":3, "ownerAnswer":"accept"});
    let unrelated =
        json!({"kind":"rerun", "answerType":"review gaps", "round":2, "ownerAnswer":"accept"});
    let changes = "changes_requested";
    let first_wait = Wait { expert_used: false };
    let cases = [
        (
            "before limit",
            1,
            changes,
            changes,
            vec![],
            changes,
            CloseFindings,
        ),
        (
            "ordinary approval",
            2,
            "approved",
            "approved",
            vec![],
            "approved",
            Approve,
        ),
        (
            "ordinary deferred",
            2,
            changes,
            "approved",
            vec![],
            "approved",
            Approve,
        ),
        (
            "ordinary blocked",
            2,
            "blocked",
            "blocked",
            vec![],
            "blocked",
            Stop("review verdict blocked"),
        ),
        (
            "no findings named",
            2,
            changes,
            "blocked",
            vec![],
            "blocked",
            Stop("review verdict changes_requested without findings"),
        ),
        (
            "at limit",
            2,
            changes,
            changes,
            vec![unrelated],
            changes,
            first_wait,
        ),
        (
            "isolated accept",
            2,
            changes,
            changes,
            vec![accept],
            changes,
            Accept,
        ),
        (
            "expert receipt",
            2,
            changes,
            changes,
            vec![expert.clone()],
            changes,
            Expert {
                role: "hardWriter",
                answer: &expert,
            },
        ),
        (
            "expert approved",
            3,
            "approved",
            "approved",
            vec![expert.clone()],
            "approved",
            Approve,
        ),
        (
            "failed expert",
            3,
            changes,
            changes,
            vec![expert.clone()],
            changes,
            Wait { expert_used: true },
        ),
        (
            "expert deferred",
            3,
            changes,
            "approved",
            vec![],
            changes,
            Wait { expert_used: true },
        ),
        (
            "blocked with finding",
            3,
            "blocked",
            "blocked",
            vec![],
            "blocked",
            Wait { expert_used: true },
        ),
        (
            "expert gap waived",
            3,
            "blocked",
            "approved",
            vec![],
            "blocked",
            Wait { expert_used: true },
        ),
        (
            "accept after expert",
            3,
            changes,
            changes,
            vec![expert.clone(), after_expert],
            changes,
            Accept,
        ),
    ];
    for (name, round, raw, assessed, events, verdict, action) in cases {
        assert_eq!(
            review_round_action(round, 2, raw, assessed, &events),
            (verdict, action),
            "{name}"
        );
    }
}

fn blocked_review(f: &Scenario, round: u32, findings: Value) {
    f.answer(
        &format!("review {round}"),
        json!({"verdict":"blocked", "summary":"Cannot judge the boundary",
        "findings":findings, "notVerified":["Missing boundary evidence"], "gaps":[]}),
    );
}

fn check_blocked_wait(f: &Scenario, id: &str, waiting: &Value, options: Value) {
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review round limit");
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["reason"], "review round limit");
    assert_eq!(status["answerForm"]["options"], options);
    let question = status["question"].as_str().unwrap();
    for text in [
        "expert round was used",
        "blocked",
        "Cannot judge the boundary",
        "Missing boundary evidence",
        "close",
    ] {
        assert!(question.contains(text), "{question}");
    }
    let turns = f.turns();
    f.resume(id).expect_code(2).json();
    assert_eq!(f.turns(), turns);
    let before = f.events(id);
    let refused = f.reply(id, "expert").expect_code(1);
    let diagnostic = format!("{}{}", refused.stdout, refused.stderr);
    assert!(
        diagnostic.contains("Reply needs a valid answer."),
        "{diagnostic}"
    );
    assert_eq!(f.events(id), before);
}

#[test]
fn wave_expert_patch_review_outcomes() {
    wave_expert_patch(true);
    wave_expert_patch(false);
}

fn wave_expert_patch(reviewer_approves: bool) {
    let f = scenario();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"round-expert-mode", "repo":f.repo(), "brief":f.brief(),
        "files":["code.txt"], "mode":"expert", "wave":true, "isolated":true, "rounds":1, "checks":[], "verify":[],
        "models":{"expertWriter":{"candidates":[model("fake-writer")]},
            "hardWriter":{"candidates":[model("fake-expert")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    f.patch("write", "base\n", "first\n");
    f.review(1, false);
    let waiting = f.start("code-package", args).expect_code(2).json();
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    assert_eq!(waiting["stoppedAt"], "review round limit");
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["reason"], "review round limit");
    assert!(status["question"].as_str().unwrap().contains("fake-expert"));
    f.patch("expert round", "first\n", "fixed\n");
    if reviewer_approves {
        f.review(2, true);
    } else {
        blocked_review(&f, 2, json!([]));
    }
    f.reply(id, "expert\ndirection: Check the boundary.")
        .expect_code(0)
        .json();
    let (result, turns) = if reviewer_approves {
        let result = f.resume(id).expect_code(0).json();
        assert_eq!(result["rounds"][1]["review"]["verdict"], "approved");
        assert!(result.get("ownerDecision").is_none());
        (result, f.turns())
    } else {
        let gap = f.resume(id).expect_code(2).json();
        assert_eq!(gap["status"], "waiting");
        assert_eq!(gap["stoppedAt"], "review gaps");
        f.reply(id, "g2-0: accept").expect_code(0).json();
        let turns = f.turns();
        let waiting = f.resume(id).expect_code(2).json();
        check_blocked_wait(&f, id, &waiting, json!(["accept"]));
        f.reply(id, "accept").expect_code(0).json();
        let result = f.resume(id).expect_code(0).json();
        assert_eq!(result["ownerDecision"], "accept");
        assert!(!result["acceptedFindings"].as_array().unwrap().is_empty());
        (result, turns)
    };
    assert_eq!(result["approved"], true);
    assert_eq!(result["expertRound"]["model"]["model"], "fake-expert");
    let prompt = turns
        .iter()
        .find(|turn| turn["step"] == "expert round")
        .unwrap()["prompt"]
        .as_str()
        .unwrap();
    for text in ["F1", "history", "Check the boundary.", "change.diff"] {
        assert!(prompt.contains(text), "{prompt}");
    }
    assert_eq!(f.turns(), turns);
}

#[test]
fn ordinary_reviews_and_direct_package_refusals() {
    let findings = json!([{"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}]);
    {
        let f = scenario();
        let approved = start(&f, false, true, false);
        assert_eq!(approved["approved"], true);
        assert!(approved.get("expertRound").is_none());
    }
    {
        let f = scenario();
        f.writer("write", "first\n");
        blocked_review(&f, 1, findings.clone());
        let blocked = f
            .start("code-package", agent_args(&f, false, false))
            .expect_code(2)
            .json();
        assert_eq!(blocked["stoppedAt"], "review verdict blocked");
        assert_ne!(blocked["status"], "waiting");
    }
    {
        let f = scenario();
        let waiting = start(&f, true, false, false);
        assert_eq!(waiting["stoppedAt"], "review round limit");
        let id = waiting["runId"].as_str().unwrap();
        f.reply(id, "accept").expect_code(0).json();
        let accepted = f.resume(id).expect_code(0).json();
        assert_eq!(accepted["approved"], true);
        assert_eq!(accepted["ownerDecision"], "accept");
        assert!(!accepted["acceptedFindings"].as_array().unwrap().is_empty());
        assert!(accepted.get("expertRound").is_none());
    }

    let f = scenario();
    let file = f.root().join("refused-args.json");
    let mut args = json!({"label":"refused-preview", "repo":f.repo(),
        "brief":f.root().join("missing-brief.md"), "files":["code.txt"], "mode":"agent"});
    fs::write(&file, args.to_string()).unwrap();
    for extra in [Some("--dry-run"), None] {
        let mut command = vec!["flow", "code-package", "--args", file.to_str().unwrap()];
        command.extend(extra);
        let refused = f.invoke(&command).expect_code(2).json();
        assert_eq!(refused["mode"], "agent");
        assert!(refused["refused"]
            .as_str()
            .unwrap()
            .contains("Cannot read the brief"));
    }
    args["mode"] = json!("unknown");
    fs::write(&file, args.to_string()).unwrap();
    let refused = f
        .invoke(&[
            "flow",
            "code-package",
            "--args",
            file.to_str().unwrap(),
            "--dry-run",
        ])
        .expect_code(2)
        .json();
    assert!(refused.get("mode").is_none());
    assert!(refused["refused"].as_str().unwrap().contains("args.mode"));

    let run = start(&f, false, false, false);
    let id = run["runId"].as_str().unwrap();
    let before = f.events(id);
    f.reply(id, "accept").expect_code(1);
    assert_eq!(f.events(id), before);
    f.writer("expert round", "still uncertain\n");
    blocked_review(&f, 2, findings);
    f.reply(id, "expert").expect_code(0).json();
    let waiting = f.resume(id).expect_code(2).json();
    let turns = f.turns();
    check_blocked_wait(&f, id, &waiting, json!([]));
    let closed = f
        .invoke(&["flow", "close", id, "--reason", "Owner stopped"])
        .expect_code(0)
        .json();
    assert_eq!(
        closed["stoppedAt"],
        "stop rule: 1 review rounds without approval"
    );
    assert_eq!(f.turns(), turns);
}
