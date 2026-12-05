use super::{command_verdict, preparation_results, CommandVerdict};
use serde_json::{json, Value};

const RED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const STUBBED: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn binding(id: &str, role: &str, command: &str) -> Value {
    json!({"id": id, "role": role, "command": command, "timeoutSec": 30})
}

fn phase(id: &str, role: &str, tree: &str, command: &str, code: i64) -> Value {
    json!({
        "id": id, "role": role, "inputTree": tree,
        "result": {"command": command, "exitCode": code, "note": ""}
    })
}

#[test]
fn preparation_only_credits_exact_command_and_tree_and_keeps_expected_red_nonzero() {
    let bindings = [
        binding("format", "format", "format fixture"),
        binding("compile", "compile", "compile fixture"),
        binding("static", "static", "node check.cjs"),
        binding("red", "expectedRed", "test fixture"),
    ];
    let phases = [
        phase("format", "format", STUBBED, "format fixture", 0),
        phase("compile", "compile", STUBBED, "compile fixture", 0),
        phase("static", "static", RED, "node check.cjs", 0),
        phase("red", "expectedRed", RED, "test fixture", 101),
    ];
    let results = preparation_results(RED, &bindings, &phases).unwrap();
    assert_eq!(results.len(), 2);
    assert!(!results.contains_key("node  check.cjs"));
    assert!(!results.contains_key("format fixture"));
    assert!(!results.contains_key("compile fixture"));
    let (index, evidence) = results["node check.cjs"];
    assert_eq!(index, 3);
    assert_eq!(command_verdict(evidence), CommandVerdict::Passed);
    let (index, evidence) = results["test fixture"];
    assert_eq!(index, 4);
    assert_eq!(command_verdict(evidence), CommandVerdict::Failed(101));
}

#[test]
fn preparation_refuses_mismatched_or_contradictory_evidence() {
    let bindings = [
        binding("static", "static", "test fixture"),
        binding("red", "expectedRed", "test fixture"),
    ];
    let green = phase("static", "static", RED, "test fixture", 0);
    for invalid in [
        phase("static", "compile", RED, "test fixture", 0),
        phase("static", "static", RED, "different command", 0),
        phase("unknown", "static", RED, "test fixture", 0),
        phase("red", "expectedRed", RED, "test fixture", 101),
    ] {
        assert_eq!(
            preparation_results(RED, &bindings, &[green.clone(), invalid])
                .unwrap_err()
                .0,
            "Starting check evidence is missing or inconsistent."
        );
    }
}

#[test]
fn infrastructure_is_not_a_commits_failure() {
    for evidence in [
        json!({"exitCode": null, "note": "stopped at its time limit of 1 s"}),
        json!({"exitCode": null, "note": ""}),
        json!({"exitCode": null, "note": "the log could not be created"}),
        json!({"exitCode": 17, "note": "unrecognised infrastructure note"}),
        json!({"note": ""}),
    ] {
        assert_eq!(command_verdict(&evidence), CommandVerdict::Infrastructure);
    }
    assert_eq!(
        command_verdict(&json!({"exitCode": 124, "note": ""})),
        CommandVerdict::Failed(124)
    );
    assert_eq!(
        command_verdict(&json!({
            "exitCode": 0, "note": "a damaged check slot receipt was replaced"
        })),
        CommandVerdict::Passed
    );
}
