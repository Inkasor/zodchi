use serde_json::{json, Value};
use std::{fs, io::Cursor, path::Path};
use zodchi_flow_engine::verify::levels::{
    pre_review::{named_loop_pin_needed, named_loop_receipt, select_named_loop},
    Policy,
};

#[path = "support/harness.rs"]
mod harness;
use harness::{Scenario, Template};

const SOURCE: &str = "project.levels.namedChecks";
const PACKAGE: &str = "printf 'package\\n'";
const FAST: &str = "printf 'pre-review\\n'";
const INTEGRATION: &str =
    "if grep -q '^early$' code.txt; then exit 17; fi; printf 'integration\\n'";
const STEP: &str = "checks 1";

fn levels(mapped_path: &str) -> Value {
    json!({
        "version": 1,
        "package": [PACKAGE],
        "preReview": {
            "always": [{"id": "fixture.fast", "cmd": FAST, "timeoutSec": 30}]
        },
        "integration": {
            "areas": [],
            "fallback": {"cargo": [], "e2e": ["fixture"], "commands": [INTEGRATION]}
        },
        "release": {"run": "ci"},
        "namedChecks": {
            "templates": {"fixture": "node check.cjs {target}"},
            "checks": {
                "fixture.mapped": {
                    "template": "fixture", "target": "mapped", "timeoutSec": 30, "uses": ["loop"]
                },
                "fixture.move": {
                    "template": "fixture", "target": "move", "timeoutSec": 40, "uses": ["loop"]
                },
                "fixture.explicit": {
                    "template": "fixture", "target": "explicit", "timeoutSec": 50, "uses": ["loop"]
                },
                "fixture.unrelated": {
                    "template": "fixture", "target": "unrelated", "timeoutSec": 60, "uses": ["loop"]
                }
            }
        },
        "pathChecks": [
            {"paths": [mapped_path], "loop": ["fixture.mapped"]},
            {"paths": ["old/"], "loop": ["fixture.move", "fixture.mapped"]},
            {"paths": ["other.txt"], "loop": ["fixture.unrelated"]}
        ]
    })
}

fn seed_with_map(repo: &Path, mapped_path: &str) {
    harness::git(repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join(".gitignore"), ".agent-tmp/\n").unwrap();
    fs::write(repo.join(".gitattributes"), "code.txt text eol=lf\n").unwrap();
    fs::write(repo.join("code.txt"), "base\n").unwrap();
    fs::write(
        repo.join("check.cjs"),
        "const target = process.argv[2];\n\
         const state = require('fs').readFileSync('code.txt', 'utf8').trim();\n\
         console.log(target + ' saw ' + state);\n\
         if (target === 'unrelated') process.exit(92);\n\
         if (target === 'mapped' && state === 'red') process.exit(7);\n",
    )
    .unwrap();
    fs::create_dir(repo.join(".zodchi")).unwrap();
    fs::write(
        repo.join(".zodchi").join("verify.json"),
        json!({"levels": levels(mapped_path)}).to_string(),
    )
    .unwrap();
    harness::git(repo, &["add", "-A"]);
    harness::git(repo, &["commit", "-qm", "Fixture"]);
}

fn seed(repo: &Path) {
    seed_with_map(repo, "code.txt");
}

fn seed_unmapped(repo: &Path) {
    seed_with_map(repo, "unwritten.txt");
}

fn scenario(tag: &str, seed: fn(&Path)) -> Scenario {
    Scenario::copy_from(
        Template::prepared(tag, seed),
        "Make code.txt pass the committed checks.\n",
    )
}

fn args(f: &Scenario, wave: bool, explicit: bool) -> Value {
    let model = |name| json!({"provider": "codex", "model": name, "effort": "medium"});
    let mut value = json!({
        "label": "named-loop", "repo": f.repo(), "brief": f.brief(),
        "files": ["code.txt"], "mode": "agent", "isolated": true, "wave": wave,
        "rounds": 1, "fixes": 0, "continuations": 0,
        "models": {
            "writer": {"candidates": [model("fake-writer")]},
            "reviewer": {"candidates": [model("fake-reviewer")]}
        }
    });
    if explicit {
        value["verifyNames"] = json!(["fixture.mapped", "fixture.explicit"]);
    }
    value
}

fn rows<'a>(events: &'a [Value], step: &str, kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["step"] == step && event["kind"] == kind)
        .collect()
}

fn commands(result: &Value) -> Vec<&str> {
    result["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["command"].as_str().unwrap())
        .collect()
}

#[test]
fn named_loop_pins_selection_before_effects_and_rejects_missing_or_changed_pins() {
    let tree = "a".repeat(40);
    let blob = "b".repeat(40);
    let policy = Policy::parse("base", "seed", blob.clone(), &levels("code.txt"))
        .unwrap()
        .0;
    let integration = json!({"tree": tree, "changedPaths": ["old/code.txt", "code.txt"]});
    let selection = select_named_loop(&policy, STEP, 1, &integration)
        .unwrap()
        .unwrap();
    assert_eq!(selection.event["tree"], tree);
    assert_eq!(selection.event["policyBlob"], blob);
    assert_eq!(
        selection.event["checkIds"],
        json!(["fixture.mapped", "fixture.move"])
    );

    let expected = Some(&selection.event);
    assert!(named_loop_pin_needed(&[], STEP, expected, true).unwrap());
    assert_eq!(
        named_loop_pin_needed(&[], STEP, expected, false)
            .unwrap_err()
            .0,
        "The saved named loop plan is missing."
    );

    let mut saved = selection.event.clone();
    saved["seq"] = json!(3);
    let intent = json!({"kind": "intent", "step": STEP, "effect": "run checks", "seq": 4});
    assert!(!named_loop_pin_needed(&[saved.clone(), intent], STEP, expected, true).unwrap());

    let early = json!({
        "kind": "check started", "step": "checks 1 named loop", "seq": 2
    });
    let mut changed = saved.clone();
    changed["checkIds"] = json!(["fixture.move", "fixture.mapped"]);
    for bad in [
        vec![saved.clone(), saved.clone()],
        vec![early, saved],
        vec![changed],
    ] {
        assert_eq!(
            named_loop_pin_needed(&bad, STEP, expected, true)
                .unwrap_err()
                .0,
            "The saved named loop plan is inconsistent."
        );
    }

    let unrelated = json!({"tree": tree, "changedPaths": ["code.txt.bak", "oldish/file"]});
    assert!(select_named_loop(&policy, STEP, 1, &unrelated)
        .unwrap()
        .is_none());
    assert!(!named_loop_pin_needed(&[], STEP, None, true).unwrap());
}

#[test]
fn named_loop_cargo_receipts_refuse_zero_even_after_a_passing_suite() {
    let raw = json!({
        "source": "project.levels.preReview", "command": "cargo test --test fixture",
        "checkId": "fixture.cargo", "timeoutSec": 40, "exitCode": 0, "note": ""
    });
    let green = "running 1 test\r\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\r\n";
    let zero = "running 0 tests\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 2 filtered out\n";
    let ignored = "running 1 test\ntest result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n";

    let passed = named_loop_receipt(&raw, || Ok(Cursor::new(green.as_bytes()))).unwrap();
    assert_eq!(passed["source"], SOURCE);
    assert_eq!(passed["exitCode"], 0);
    assert!(passed.get("processExitCode").is_none());

    for output in [
        zero.to_string(),
        format!("{green}{zero}"),
        ignored.to_string(),
    ] {
        let failed = named_loop_receipt(&raw, || Ok(Cursor::new(output.as_bytes()))).unwrap();
        assert_eq!(failed["checkId"], "fixture.cargo");
        assert_eq!(failed["timeoutSec"], 40);
        assert_eq!(failed["exitCode"], 1);
        assert_eq!(failed["processExitCode"], 0);
        assert_eq!(
            failed["note"],
            "Named Cargo check ran zero passing tests in a suite."
        );
    }

    let incomplete = format!("{green}running 1 test\n");
    for output in ["Finished build\n", incomplete.as_str()] {
        let failed = named_loop_receipt(&raw, || Ok(Cursor::new(output.as_bytes()))).unwrap();
        assert_eq!(failed["exitCode"], 1);
        assert_eq!(failed["processExitCode"], 0);
        assert_eq!(
            failed["note"],
            "Named Cargo check has no complete libtest evidence."
        );
    }

    let mut nonzero = raw.clone();
    nonzero["exitCode"] = json!(101);
    let mut other = raw;
    other["command"] = json!("node check.cjs fixture");
    for (input, code) in [(&nonzero, 101), (&other, 0)] {
        let receipt =
            named_loop_receipt::<Cursor<&[u8]>>(input, || panic!("the log must not be opened"))
                .unwrap();
        assert_eq!(receipt["source"], SOURCE);
        assert_eq!(receipt["exitCode"], code);
        assert!(receipt.get("processExitCode").is_none());
    }
}

#[test]
fn named_loop_failed_check_reaches_fix_and_cut_receipts_replay_once() {
    let f = scenario("named-loop-active", seed);
    f.writer("write", "red\n");
    f.writer("fix 1.1", "green\n");
    f.review(1, true);

    let waiting = f
        .start("code-package", args(&f, false, true))
        .expect_code(2)
        .json();
    assert_eq!(waiting["status"], "waiting");
    assert!(waiting["question"]
        .as_str()
        .unwrap()
        .contains("fixture.mapped exit 7"));
    let id = waiting["runId"].as_str().unwrap();
    assert_eq!(f.turns().len(), 1);

    f.reply(id, "fix 1").expect_code(0);
    f.resume_with_cut(id, "named loop plan checks 1.1")
        .expect_code(75);
    f.resume_with_cut(id, "named loop receipt checks 1.1 named loop")
        .expect_code(75);
    let approved = f.resume(id).expect_code(0).json();
    assert_eq!(approved["approved"], true);

    let events = f.events(id);
    let turns = f.turns();
    let steps: Vec<_> = turns
        .iter()
        .map(|turn| turn["step"].as_str().unwrap())
        .collect();
    assert_eq!(steps, ["write", "fix 1.1", "review 1"]);
    let prompt = turns[1]["prompt"].as_str().unwrap();
    assert!(prompt.contains("fixture.mapped") && prompt.contains("mapped saw red"));

    let blob = f.git(&["rev-parse", "HEAD:.zodchi/verify.json"]);
    for (step, status, code) in [(STEP, "failed", 7), ("checks 1.1", "passed", 0)] {
        let child = format!("{step} named loop");
        let plans = rows(&events, step, "named loop plan");
        assert_eq!(plans.len(), 1);
        let plan = plans[0];
        assert_eq!(plan["phase"], "loop");
        assert_eq!(plan["round"], 1);
        assert_eq!(plan["policyBlob"], blob);
        assert_eq!(
            plan["checkIds"],
            json!(["fixture.mapped", "fixture.explicit"])
        );
        let intents = rows(&events, step, "intent");
        assert_eq!(intents.len(), 1);
        assert!(plan["seq"].as_u64().unwrap() < intents[0]["seq"].as_u64().unwrap());
        let legacy = rows(&events, step, "check ended");
        let starts = rows(&events, &child, "check started");
        let ends = rows(&events, &child, "check ended");
        assert_eq!((legacy.len(), starts.len(), ends.len()), (3, 2, 2));
        assert!(legacy[2]["seq"].as_u64().unwrap() < starts[0]["seq"].as_u64().unwrap());
        assert_eq!(ends[0]["result"]["checkId"], "fixture.mapped");
        assert_eq!(ends[0]["result"]["timeoutSec"], 30);
        assert_eq!(ends[1]["result"]["checkId"], "fixture.explicit");
        assert_eq!(ends[1]["result"]["timeoutSec"], 50);
        assert!(ends.iter().all(|end| end["tree"] == plan["tree"]));
        assert_eq!(rows(&events, &child, "named loop receipt").len(), 1);

        let done = rows(&events, step, "done");
        assert_eq!(done.len(), 1);
        let result = &done[0]["result"];
        assert_eq!(result["tree"], plan["tree"]);
        assert_eq!(result["integration"]["status"], "passed");
        assert_eq!(result["namedLoop"]["status"], status);
        assert_eq!(result["namedLoop"]["plannedChecks"], 5);
        assert_eq!(
            commands(result),
            [
                PACKAGE,
                FAST,
                INTEGRATION,
                "node check.cjs mapped",
                "node check.cjs explicit"
            ]
        );
        assert_eq!(result["evidence"][3]["source"], SOURCE);
        assert_eq!(result["evidence"][3]["exitCode"], code);
        assert_eq!(result["evidence"][4]["source"], SOURCE);
        assert_eq!(result["evidence"][4]["exitCode"], 0);
    }
    assert_ne!(
        rows(&events, STEP, "done")[0]["result"]["tree"],
        rows(&events, "checks 1.1", "done")[0]["result"]["tree"]
    );
    f.resume(id).expect_code(0);
    assert_eq!(f.events(id), events);
    assert_eq!(f.turns(), turns);
}

#[test]
fn named_loop_still_runs_in_wave_when_integration_is_deferred() {
    let f = scenario("named-loop-active", seed);
    f.writer("write", "red\n");
    let out = f
        .start("code-package", args(&f, true, false))
        .expect_code(2)
        .json();
    assert_ne!(out["status"], "waiting");
    let events = f.events(out["runId"].as_str().unwrap());
    let result = &rows(&events, STEP, "done")[0]["result"];
    assert_eq!(result["integration"]["status"], "deferred");
    assert_eq!(result["namedLoop"]["status"], "failed");
    assert_eq!(result["namedLoop"]["plannedChecks"], 3);
    assert_eq!(commands(result), [PACKAGE, FAST, "node check.cjs mapped"]);
    assert_eq!(f.turns().len(), 1);
}

#[test]
fn named_loop_starts_nothing_after_a_failed_gate_or_an_empty_selection() {
    for (tag, build, text, explicit, code) in [
        ("named-loop-active", seed as fn(&Path), "early\n", true, 2),
        ("named-loop-unmapped", seed_unmapped, "green\n", false, 0),
    ] {
        let f = scenario(tag, build);
        f.writer("write", text);
        f.review(1, true);
        let out = f
            .start("code-package", args(&f, false, explicit))
            .expect_code(code)
            .json();
        let events = f.events(out["runId"].as_str().unwrap());
        assert!(events
            .iter()
            .all(|event| event["step"] != "checks 1 named loop"));
        let result = &rows(&events, STEP, "done")[0]["result"];
        assert_eq!(commands(result), [PACKAGE, FAST, INTEGRATION]);
        let pins = rows(&events, STEP, "named loop plan");
        if explicit {
            assert_eq!(pins.len(), 1);
            assert_eq!(result["integration"]["status"], "failed");
            assert_eq!(result["namedLoop"]["status"], "not_run");
            assert_eq!(result["namedLoop"]["plannedChecks"], 5);
            assert_eq!(f.turns().len(), 1);
        } else {
            assert!(pins.is_empty());
            assert!(result.get("namedLoop").is_none());
            assert_eq!(out["approved"], true);
        }
    }
}
