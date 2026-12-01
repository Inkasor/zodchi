//! Check-fix owner decisions: a pure contract and journaled workflow scenarios.

use serde_json::{json, Value};
use std::{fs, path::Path};
use zodchi_flow_code_package::{check_fix_decision, CheckFixAction, CheckFixReply};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

fn private_key_boundary(which: &str) -> String {
    ["-----", which, " PRIVATE ", "KEY-----"].concat()
}

fn seed(repo: &Path) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(
        repo.join("check.cjs"),
        format!(
            "const text = require('fs').readFileSync('code.txt', 'utf8').trim();\n\
             console.log('PRIVATE LOG MARKER');\n\
             console.log({});\n\
             console.log('fixture material, not a key');\n\
             console.log({});\n\
             console.log('Check saw: ' + text);\n\
             process.exit(text === 'green' ? 0 : 1);\n",
            json!(private_key_boundary("BEGIN")),
            json!(private_key_boundary("END")),
        ),
    )
    .unwrap();
    harness::git(repo, &["add", ".gitignore", "code.txt", "check.cjs"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn scenario() -> Scenario {
    Scenario::copy_from(
        Template::prepared("fix-limit-owner", seed),
        "Make the check pass without editing it.\n",
    )
}

fn start(f: &Scenario, fixes: Option<u32>, wave: bool, budget: bool) -> Value {
    let model = |name| json!({"provider":"codex", "model":name, "effort":"medium"});
    let mut args = json!({
        "label":"fix-limit", "repo":f.repo(), "brief":f.brief(),
        "files":["code.txt"], "mode":"agent", "isolated":true, "wave":wave,
        "rounds":2, "continuations":0, "checks":["node check.cjs", "node check.cjs"],
        "verify":[], "models":{
            "writer":{"candidates":[model("fake-writer")]},
            "hardWriter":{"candidates":[model("fake-expert")]},
            "reviewer":{"candidates":[model("fake-reviewer")]}
        }
    });
    if let Some(fixes) = fixes {
        args["fixes"] = json!(fixes);
    }
    if budget {
        args["budget"] = json!({"calls":10});
    }
    f.writer("write", "red\n");
    f.start("code-package", args).expect_code(2).json()
}

fn ordinary_failures(f: &Scenario) {
    for (step, text, summary) in [
        ("fix 1.1", "red one\n", "Tried the first guard."),
        ("fix 1.2", "red two\n", "Moved the guard."),
        ("fix 1.3", "red three\n", "Changed the guard condition."),
    ] {
        f.answer(
            step,
            json!({
                "status":"done", "flowWrites":{"code.txt":text}, "summary":summary,
                "criteria":[], "questions":[], "changedFiles":[], "checks":[]
            }),
        );
    }
}

fn check_wait(f: &Scenario, id: &str, options: Value) -> Value {
    let status = f.status(id).expect_code(0).json();
    assert_eq!(status["status"], "waiting");
    assert_eq!(status["reason"], "check fix limit");
    assert_eq!(status["answerForm"]["options"], options);
    assert_eq!(
        status["answerForm"]["closeCommand"],
        json!(["zodchi", "flow", "close", id, "--reason", "<text>"])
    );
    status
}

fn refuse(f: &Scenario, id: &str, reply: &str, expected: &str) {
    let before = f.events(id);
    let out = f.reply(id, reply).expect_code(1);
    let diagnostic = format!("{}{}", out.stdout, out.stderr);
    assert!(diagnostic.contains(expected), "{reply:?}: {diagnostic}");
    assert_eq!(f.events(id), before);
}

fn grants(events: &[Value], round: u32) -> Vec<&Value> {
    events
        .iter()
        .filter(|e| {
            e["kind"] == "writer grant" && e["grantType"] == "check fixes" && e["round"] == round
        })
        .collect()
}

#[test]
fn capped_grant_replays_then_expert_gets_history_and_reaches_review() {
    let f = scenario();
    ordinary_failures(&f);
    f.patch("expert fix 1", "red three\n", "green\n");
    f.review(1, false);
    f.writer("close 1", "later red\n");
    f.writer("fix 2.1", "later red one\n");
    f.writer("fix 2.2", "green\n");
    f.review(2, true);

    let waiting = start(&f, None, false, false);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    let status = check_wait(&f, id, json!(["fix"]));
    let question = status["question"].as_str().unwrap();
    for part in [
        "1 fix:",
        "checks #1 exit 1",
        "checks #2 exit 1",
        "fix 1 to fix 2",
    ] {
        assert!(question.contains(part), "{question}");
    }
    assert!(!question.contains("fix 5"));
    assert!(!question.contains("PRIVATE LOG MARKER"));
    assert!(!question.contains(f.root().to_string_lossy().as_ref()));
    let form = status["answerForm"]["template"].as_str().unwrap();
    assert!(form.contains("fix <1..2>") && form.contains("direction: <one sentence>"));
    let handoff = f
        .invoke(&["flow", "status", id, "--handoff", "--text"])
        .expect_code(0)
        .stdout;
    assert!(handoff.contains("fix <1..2>") && handoff.contains("direction: <one sentence>"));
    for bad in ["fix 0", "fix 3", "fix 6", "fix x"] {
        refuse(&f, id, bad, "fix <1..2>");
    }

    f.reply(id, "fix 2\ndirection: Inspect the boundary.")
        .expect_code(0);
    assert_eq!(f.status(id).expect_code(0).json()["status"], "ready");
    f.resume_with_cut(id, "submit fix 1.2").expect_code(75);
    assert_eq!(f.resume(id).expect_code(2).json()["status"], "waiting");
    let status = check_wait(&f, id, json!(["expert"]));
    let question = status["question"].as_str().unwrap();
    for part in [
        "3 fixes",
        "Proposed expert: hardWriter codex fake-expert medium",
    ] {
        assert!(question.contains(part), "{question}");
    }
    assert!(!question.contains("Reply fix"));
    let form = status["answerForm"]["template"].as_str().unwrap();
    assert!(!form.contains("fix <"));
    assert!(form.contains("model: <provider model effort>"));
    assert!(form.contains("direction: <one sentence>"));
    refuse(
        &f,
        id,
        "fix 1",
        "The three writer fixes for this check episode have been used.",
    );
    refuse(
        &f,
        id,
        "expert\nmodel: codex fake-reviewer medium",
        "same model as the reviewer",
    );

    let events = f.events(id);
    let grants_round_one = grants(&events, 1);
    assert_eq!(grants_round_one.len(), 1);
    assert_eq!(grants_round_one[0]["turns"], 2);
    assert_eq!(grants_round_one[0]["fixesUsed"], 1);
    let turns = f.turns();
    let fix = turns.iter().find(|turn| turn["step"] == "fix 1.2").unwrap();
    let prompt = fix["prompt"].as_str().unwrap();
    assert!(prompt.contains("Inspect the boundary.") && prompt.contains("checks #1"));
    f.resume(id).expect_code(2);
    assert_eq!(f.turns(), turns);
    assert_eq!(grants(&f.events(id), 1).len(), 1);

    f.reply(id, "expert\ndirection: Start from the required behavior.")
        .expect_code(0);
    f.resume_with_cut(id, "submit expert fix 1").expect_code(75);
    let later = f.resume(id).expect_code(2).json();
    assert_eq!(later["status"], "waiting");
    assert_eq!(later["rounds"][0]["checks"]["ok"], true);
    assert_eq!(later["rounds"][0]["review"]["verdict"], "changes_requested");
    let events = f.events(id);
    let mut answers = events.iter().filter(|e| {
        e["kind"] == "rerun" && e["answerType"] == "check fix limit" && e["ownerAnswer"] == "expert"
    });
    let answer = answers.next().unwrap();
    assert!(answers.next().is_none());
    assert_eq!(answer["expertModel"]["model"], "fake-expert");
    assert_eq!(
        answer["expertDirection"],
        "Start from the required behavior."
    );
    assert!(answer["questionSeq"].is_u64());
    let mut intents = events
        .iter()
        .filter(|e| e["kind"] == "intent" && e["step"] == "expert fix 1");
    let intent = intents.next().unwrap();
    assert!(intents.next().is_none());
    assert_eq!(intent["model"], "fake-expert");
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
    assert!(request["role"].to_string().contains("\"fake-expert\""));
    assert!(request["resume"].is_null());
    let prompt = request["prompt"].as_str().unwrap();
    for part in [
        "different approach",
        "Start from the required behavior.",
        "checks #1 exit 1",
        "checks #2 exit 1",
        "node check.cjs",
        "Check saw: red\n",
    ] {
        assert!(prompt.contains(part), "missing {part:?} in {prompt}");
    }
    let mut remaining = prompt;
    for (step, summary, tail) in [
        ("fix 1.1", "Tried the first guard.", "Check saw: red one"),
        ("fix 1.2", "Moved the guard.", "Check saw: red two"),
        (
            "fix 1.3",
            "Changed the guard condition.",
            "Check saw: red three",
        ),
    ] {
        let (_, after_step) = remaining.split_once(step).unwrap();
        let (_, after_summary) = after_step.split_once(summary).unwrap();
        let (_, after_tail) = after_summary.split_once(tail).unwrap();
        remaining = after_tail;
    }
    for boundary in ["BEGIN", "END"] {
        assert!(!prompt.contains(&private_key_boundary(boundary)));
    }
    assert!(!prompt.contains("fixture material, not a key"));
    assert!(!prompt.contains(f.root().to_string_lossy().as_ref()));

    // Green ended the first episode. A grant in the next round can still
    // succeed early, and its unused turn must not run.
    check_wait(&f, id, json!(["fix"]));
    f.reply(id, "fix 2\ndirection: Make the check pass.")
        .expect_code(0);
    let approved = f.resume(id).expect_code(0).json();
    assert_eq!(approved["approved"], true);
    assert_eq!(approved["rounds"][1]["checks"]["ok"], true);
    let turns = f.turns();
    for step in ["expert fix 1", "review 1", "fix 2.2", "review 2"] {
        assert_eq!(
            turns.iter().filter(|turn| turn["step"] == step).count(),
            1,
            "{step}"
        );
    }
    for step in ["fix 1.4", "fix 2.3"] {
        assert!(!turns.iter().any(|turn| turn["step"] == step), "{step}");
    }
    let events = f.events(id);
    assert_eq!(f.resume(id).expect_code(0).json()["approved"], true);
    assert_eq!(f.turns(), turns);
    assert_eq!(f.events(id), events);
}

#[test]
fn failed_expert_leaves_only_close_and_retains_its_checked_candidate() {
    let f = scenario();
    ordinary_failures(&f);
    f.patch("expert fix 1", "red three\n", "red after expert\n");
    let waiting = start(&f, Some(0), false, false);
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(waiting["status"], "waiting");
    assert!(waiting["question"].as_str().unwrap().contains("0 fixes"));
    assert!(!f.turns().iter().any(|t| t["step"] == "fix 1.1"));
    check_wait(&f, id, json!(["fix"]));
    f.reply(id, "fix 1").expect_code(0);
    f.resume(id).expect_code(2);
    check_wait(&f, id, json!(["fix"]));
    f.reply(id, "fix 2").expect_code(0);
    f.resume(id).expect_code(2);
    check_wait(&f, id, json!(["expert"]));
    assert_eq!(grants(&f.events(id), 1).len(), 2);

    f.reply(id, "expert").expect_code(0);
    let terminal = f.resume(id).expect_code(2).json();
    assert_eq!(terminal["status"], "waiting");
    let status = check_wait(&f, id, json!([]));
    for text in [&status["question"], &status["answerForm"]["template"]] {
        assert!(text
            .as_str()
            .unwrap()
            .contains("Close or redefine the package"));
    }
    for reply in ["fix 1", "expert"] {
        refuse(
            &f,
            id,
            reply,
            "The expert fix was used; close or redefine the package.",
        );
    }
    let turns = f.turns();
    assert_eq!(
        turns.iter().filter(|t| t["step"] == "expert fix 1").count(),
        1
    );
    assert!(!turns
        .iter()
        .any(|t| t["step"] == "fix 1.4" || t["step"] == "review 1"));
    f.resume(id).expect_code(2);
    assert_eq!(f.turns(), turns);

    let candidate = &terminal["candidate"];
    let reference = candidate["ref"].as_str().unwrap();
    let tree = candidate["tree"].as_str().unwrap();
    f.invoke(&["flow", "close", id, "--reason", "Owner stopped the run"])
        .expect_code(0);
    assert_eq!(f.status(id).expect_code(0).json()["status"], "closed");
    let events = f.events(id);
    let closed = events.iter().find(|e| e["kind"] == "closed").unwrap();
    assert_eq!(closed["result"]["candidate"]["ref"], reference);
    assert_eq!(closed["result"]["candidate"]["tree"], tree);
    assert_eq!(
        f.git(&["show", &format!("{reference}:code.txt")]),
        "red after expert"
    );
}

#[test]
fn wave_still_stops_and_preserves_the_failed_tree() {
    let f = scenario();
    let stopped = start(&f, Some(0), true, false);
    assert_ne!(stopped["status"], "waiting");
    assert_eq!(stopped["stoppedAt"], "checks (checks exit 1)");
    let tree = stopped["rounds"][0]["checks"]["tree"].as_str().unwrap();
    let next = stopped["next"].as_str().unwrap();
    assert!(next.contains(tree) && next.contains(f.repo().to_string_lossy().as_ref()));
    f.git(&["cat-file", "-e", tree]);
    assert!(!f.turns().iter().any(|t| t["step"] == "fix 1.1"));
}

#[test]
fn pinned_budget_no_progress_still_stops_and_clamp_is_logged_once() {
    let f = scenario();
    f.writer("fix 1.1", "red\n");
    let stopped = start(&f, Some(5), false, true);
    assert_ne!(stopped["status"], "waiting");
    assert!(stopped["stoppedAt"]
        .as_str()
        .unwrap()
        .contains("same failure on unchanged candidate"));
    let turns = f.turns();
    assert!(turns.iter().any(|t| t["step"] == "fix 1.1"));
    assert!(!turns.iter().any(|t| t["step"] == "fix 1.2"));
    let id = stopped["runId"].as_str().unwrap();
    f.resume(id).expect_code(2);
    assert_eq!(f.turns(), turns);
    let events = f.events(id);
    let mut clamps = events
        .iter()
        .filter(|e| e["kind"] == "check fix limit clamped");
    let clamp = clamps.next().unwrap();
    assert!(clamps.next().is_none());
    assert_eq!(clamp["configuredFixes"], 5);
    assert_eq!(clamp["effectiveFixes"], 3);
}

#[test]
fn check_fix_schedule_and_reply_contract() {
    use CheckFixAction::{RunWriter, Stop, WaitForClose, WaitForExpert, WaitForFix};

    let f3 = WaitForFix { max: 3 };
    let f2 = WaitForFix { max: 2 };
    let f1 = WaitForFix { max: 1 };
    // Columns are failed writer fixes 0 through 4. The last column is legacy
    // history, not a turn any new run is allowed to start.
    let expected = [
        [f3, f2, f1, WaitForExpert, WaitForExpert],
        [RunWriter, f2, f1, WaitForExpert, WaitForExpert],
        [RunWriter, RunWriter, f1, WaitForExpert, WaitForExpert],
        [
            RunWriter,
            RunWriter,
            RunWriter,
            WaitForExpert,
            WaitForExpert,
        ],
        [
            RunWriter,
            RunWriter,
            RunWriter,
            WaitForExpert,
            WaitForExpert,
        ],
        [
            RunWriter,
            RunWriter,
            RunWriter,
            WaitForExpert,
            WaitForExpert,
        ],
    ];
    for (configured, row) in expected.into_iter().enumerate() {
        for (used, ordinary) in row.into_iter().enumerate() {
            for wave in [false, true] {
                for expert_used in [false, true] {
                    let action = match (wave, expert_used, ordinary) {
                        (true, false, RunWriter) => RunWriter,
                        (true, _, _) => Stop,
                        (false, true, _) => WaitForClose,
                        (false, false, action) => action,
                    };
                    let (used, configured) = (used as u32, configured as u32);
                    assert_eq!(
                        check_fix_decision(used, configured, 0, wave, expert_used, None),
                        (action, None)
                    );
                    for text in [
                        "fix 0",
                        "fix 1",
                        "fix 2",
                        "fix 3",
                        "fix 4",
                        "fix 6",
                        "fix x",
                        "expert",
                        " expert \n",
                        "close",
                        "",
                    ] {
                        let (offered, reply) =
                            check_fix_decision(used, configured, 0, wave, expert_used, Some(text));
                        assert_eq!(offered, action);
                        let reply = reply.unwrap();
                        let expected = match (action, text) {
                            (WaitForFix { .. }, "fix 1") => Some(1),
                            (WaitForFix { max }, "fix 2") if max >= 2 => Some(2),
                            (WaitForFix { max }, "fix 3") if max >= 3 => Some(3),
                            _ => None,
                        };
                        if let Some(turns) = expected {
                            assert_eq!(
                                reply,
                                Ok(CheckFixReply::Grant {
                                    turns,
                                    direction: None
                                })
                            );
                        } else if action == WaitForExpert && text.trim() == "expert" {
                            assert_eq!(
                                reply,
                                Ok(CheckFixReply::Expert {
                                    model: None,
                                    direction: None
                                })
                            );
                        } else {
                            let reason = match action {
                                Stop => "Wave packages stop without an owner fix question.".to_owned(),
                                RunWriter => "The writer still has authorized fixes.".to_owned(),
                                WaitForClose => "The expert fix was used; close or redefine the package.".to_owned(),
                                WaitForExpert if text.starts_with("fix ") => {
                                    "The three writer fixes for this check episode have been used.".to_owned()
                                }
                                WaitForExpert => "Use expert".to_owned(),
                                WaitForFix { .. } if text.trim() == "expert" => {
                                    "The expert fix is available only after three writer fixes have failed.".to_owned()
                                }
                                WaitForFix { max } => format!("fix <1..{max}>"),
                            };
                            let error = reply.unwrap_err();
                            assert!(
                                error.contains(&reason),
                                "{used}/{configured}/{wave}/{expert_used}/{text:?}: {error}"
                            );
                        }
                    }
                }
            }
        }
    }

    for (used, configured, granted, action) in [
        (1, 1, 1, RunWriter),
        (2, 1, 1, f1),
        (2, 1, 2, RunWriter),
        (3, 1, 2, WaitForExpert),
        (3, 1, 5, WaitForExpert),
        (3, 5, 5, WaitForExpert),
        (4, 5, 5, WaitForExpert),
    ] {
        assert_eq!(
            check_fix_decision(used, configured, granted, false, false, None),
            (action, None)
        );
    }
    assert_eq!(
        check_fix_decision(
            1,
            1,
            0,
            false,
            false,
            Some("fix 2\ndirection: Inspect the boundary.")
        ),
        (
            f2,
            Some(Ok(CheckFixReply::Grant {
                turns: 2,
                direction: Some("Inspect the boundary.".into()),
            }))
        )
    );
    assert_eq!(
        check_fix_decision(
            3,
            1,
            2,
            false,
            false,
            Some("expert\nmodel: codex chosen-expert high\ndirection: Change the approach.")
        ),
        (
            WaitForExpert,
            Some(Ok(CheckFixReply::Expert {
                model: Some("codex chosen-expert high".into()),
                direction: Some("Change the approach.".into()),
            }))
        )
    );
}
