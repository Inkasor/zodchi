//! Owner decisions at the review round limit with a local fake model.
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
        Template::prepared("round-limit-owner", seed),
        "Fix the named file.\n",
    )
}

fn start(f: &Scenario, isolated: bool, approved: bool, wave: bool) -> Value {
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"round-limit", "repo":f.repo(), "brief":f.brief(),
        "files":["code.txt"], "mode":"agent", "isolated":isolated, "wave":wave, "rounds":1, "continuations":0,
        "checks":["git --version"], "verify":[], "models":{
            "writer":{"candidates":[model("fake-writer")]}, "hardWriter":{"candidates":[model("fake-expert")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}});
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
    // The budget of Git process starts for this whole scenario. Lower it with every reduction; never raise it.
    let starts = f.git_starts();
    assert!(
        starts <= 270,
        "the engine started Git {starts} times; the budget is 270"
    );
}

#[test]
fn expert_mode_uses_the_expert_model_for_its_patch_step() {
    let f = scenario();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"round-expert-mode", "repo":f.repo(), "brief":f.brief(),
        "files":["code.txt"], "mode":"expert", "isolated":true, "rounds":1, "checks":[], "verify":[],
        "models":{"expertWriter":{"candidates":[model("fake-writer")]},
            "hardWriter":{"candidates":[model("fake-expert")]}, "reviewer":{"candidates":[model("fake-reviewer")]}}});
    f.patch("write", "base\n", "first\n");
    f.review(1, false);
    let waiting = f.start("code-package", args).expect_code(2).json();
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["stoppedAt"], "review round limit");
    f.patch("expert round", "first\n", "fixed\n");
    f.review(2, true);
    f.reply(id, "expert\ndirection: Check the boundary.")
        .expect_code(0)
        .json();
    let result = f.resume(id).expect_code(0).json();
    assert_eq!(result["approved"], true);
    assert_eq!(result["expertRound"]["model"]["model"], "fake-expert");
    let turns = f.turns();
    let prompt = turns
        .iter()
        .find(|turn| turn["step"] == "expert round")
        .unwrap()["prompt"]
        .as_str()
        .unwrap();
    for text in ["F1", "history", "Check the boundary.", "change.diff"] {
        assert!(prompt.contains(text), "{prompt}");
    }
}

#[test]
fn failed_expert_round_waits_again_then_owner_can_accept() {
    let f = scenario();
    let run = start(&f, true, false, false);
    let id = run["runId"].as_str().unwrap();
    f.writer("expert round", "still incorrect\n");
    f.review(2, false);
    f.reply(id, "expert").expect_code(0).json();
    let waiting = f.resume(id).expect_code(2).json();
    assert_eq!(waiting["status"], "waiting");
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["reason"], "review round limit");
    assert_eq!(status["answerForm"]["options"], json!(["accept"]));
    assert!(status["question"]
        .as_str()
        .unwrap()
        .contains("expert round was used"));
    let turns = f.turns();
    f.resume(id).expect_code(2).json();
    assert_eq!(f.turns(), turns);
    f.reply(id, "expert").expect_code(1);
    f.reply(id, "accept").expect_code(0).json();
    let result = f.resume(id).expect_code(0).json();
    assert_eq!(result["approved"], true);
    assert_eq!(result["ownerDecision"], "accept");
    assert!(!result["acceptedFindings"].as_array().unwrap().is_empty());
    assert_eq!(f.turns(), turns);
}

#[test]
fn blocked_expert_review_returns_to_owner_with_verification_details() {
    for with_finding in [false, true] {
        let f = scenario();
        let run = start(&f, true, false, false);
        let id = run["runId"].as_str().unwrap();
        f.writer("expert round", "still uncertain\n");
        let findings = if with_finding {
            vec![
                json!({"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}),
            ]
        } else {
            vec![]
        };
        f.answer("review 2", json!({"verdict":"blocked", "summary":"Cannot judge the boundary", "findings":findings, "notVerified":["Missing boundary evidence"], "gaps":[]}));
        f.reply(id, "expert").expect_code(0).json();
        let mut waiting = f.resume(id).expect_code(2).json();
        if !with_finding {
            assert_eq!(waiting["status"], "waiting");
            f.reply(id, "g2-0: accept").expect_code(0).json();
            waiting = f.resume(id).expect_code(2).json();
        }
        assert_eq!(waiting["status"], "waiting");
        assert_eq!(waiting["stoppedAt"], "review round limit");
        let status = f.status(id).expect_code(0).json();
        assert_eq!(status["reason"], "review round limit");
        assert_eq!(status["answerForm"]["options"], json!(["accept"]));
        let question = status["question"].as_str().unwrap();
        for text in [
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
        f.reply(id, "expert").expect_code(1);
        if with_finding {
            let closed = f
                .invoke(&["flow", "close", id, "--reason", "Owner stopped"])
                .expect_code(0)
                .json();
            assert_eq!(
                closed["stoppedAt"],
                "stop rule: 1 review rounds without approval"
            );
        } else {
            f.reply(id, "accept").expect_code(0).json();
            let result = f.resume(id).expect_code(0).json();
            assert_eq!(result["approved"], true);
            assert_eq!(result["ownerDecision"], "accept");
        }
        assert_eq!(f.turns(), turns);
    }
}

#[test]
fn ordinary_blocked_review_still_stops() {
    let f = scenario();
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let args = json!({"label":"ordinary-blocked", "repo":f.repo(), "brief":f.brief(),
        "files":["code.txt"], "mode":"agent", "isolated":true, "rounds":1, "checks":[], "verify":[],
        "models":{"writer":{"candidates":[model("fake-writer")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}}});
    f.writer("write", "first\n");
    f.answer("review 1", json!({"verdict":"blocked", "summary":"Cannot judge", "findings":[{"id":"F1", "severity":"important", "location":"code.txt:1", "problem":"Incorrect text", "consequence":"Wrong result", "fix":"Correct it", "blocker":null}], "notVerified":["Missing evidence"], "gaps":[]}));
    let result = f.start("code-package", args).expect_code(2).json();
    assert_eq!(result["stoppedAt"], "review verdict blocked");
    assert_ne!(result["status"], "waiting");
}

#[test]
fn refused_preview_reports_only_a_parsed_mode() {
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
}

#[test]
fn acceptance_is_isolated_and_ordinary_approval_is_unchanged() {
    let f = scenario();
    let waiting = start(&f, true, false, false);
    let id = waiting["runId"].as_str().unwrap();
    f.reply(id, "accept").expect_code(0).json();
    let result = f.resume(id).expect_code(0).json();
    assert_eq!(result["ownerDecision"], "accept");
    assert_eq!(result["approved"], true);
    assert!(!result["acceptedFindings"].as_array().unwrap().is_empty());
    let normal = scenario();
    let result = start(&normal, true, true, false);
    assert_eq!(result["approved"], true);
    assert!(result.get("expertRound").is_none());
    let direct = scenario();
    let waiting = start(&direct, false, false, false);
    let id = waiting["runId"].as_str().unwrap();
    direct.reply(id, "accept").expect_code(1);
    let closed = direct
        .invoke(&["flow", "close", id, "--reason", "Owner stopped"])
        .expect_code(0)
        .json();
    assert_eq!(
        closed["stoppedAt"],
        "stop rule: 1 review rounds without approval"
    );
}

#[test]
fn wave_package_also_waits_at_the_round_limit() {
    let f = scenario();
    let waiting = start(&f, true, false, true);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["reason"], "review round limit");
    assert!(status["question"].as_str().unwrap().contains("fake-expert"));
}
