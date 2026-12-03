use super::protected_apply_proofs;
use serde_json::{json, Value};

fn wait(step: &str, attempt: u64, reason: &str, path: &str) -> Value {
    json!({
        "kind": "waiting", "step": step, "attempt": attempt, "round": 1,
        "reason": reason, "scope": [path]
    })
}

fn approval(step: &str, attempt: u64, path: &str) -> Value {
    json!({
        "kind": "scope allowed", "step": step, "attempt": attempt, "round": 1,
        "files": [path], "allowCheckChanges": [path], "awaitingReply": false
    })
}

fn apply(step: &str, attempt: u64, path: &str, done: bool) -> Value {
    if done {
        json!({
            "kind": "done", "step": step, "attempt": attempt, "round": 1,
            "result": {"paths": [path]}
        })
    } else {
        json!({
            "kind": "intent", "step": step, "attempt": attempt, "round": 1,
            "effect": "apply patch", "paths": [path], "plan": "plan", "digest": "digest"
        })
    }
}

#[test]
fn only_a_matching_protected_decision_and_completed_apply_yield_a_proof() {
    let mut events = vec![
        wait("apply write", 1, "protected change", "guard.txt"),
        approval("apply write", 1, "guard.txt"),
        apply("apply write", 1, "guard.txt", false),
        apply("apply write", 1, "guard.txt", true),
        wait("apply regular", 1, "scope", "scope.txt"),
        approval("apply regular", 1, "scope.txt"),
        apply("apply regular", 1, "scope.txt", false),
        apply("apply regular", 1, "scope.txt", true),
        wait("apply wrong", 1, "protected change", "wrong.txt"),
        approval("apply wrong", 2, "wrong.txt"),
        apply("apply wrong", 2, "wrong.txt", false),
        apply("apply wrong", 2, "wrong.txt", true),
        wait("apply pending", 1, "protected change", "pending.txt"),
        approval("apply pending", 1, "pending.txt"),
        apply("apply pending", 1, "pending.txt", false),
        wait("apply dropped", 1, "protected change", "dropped.txt"),
        json!({
            "kind": "protected dropped", "step": "apply dropped", "round": 1,
            "paths": ["dropped.txt"]
        }),
        apply("apply dropped", 1, "dropped.txt", false),
        apply("apply dropped", 1, "dropped.txt", true),
        wait("apply prose", 1, "protected change", "prose.txt"),
        json!({
            "kind": "done", "step": "write",
            "result": {"summary": "The owner approved prose.txt"}
        }),
        apply("apply prose", 1, "prose.txt", false),
        apply("apply prose", 1, "prose.txt", true),
    ];
    events.extend((0..256).map(|n| json!({"kind": "check started", "seq": n})));

    let rows = events.len();
    let budget = rows;
    let mut actual = 0;
    let proofs = protected_apply_proofs(events.iter().inspect(|_| {
        actual += 1;
        assert!(
            actual <= budget,
            "approval row visits: rows {rows}, actual {actual}, budget {budget}"
        );
    }));
    assert_eq!(actual, rows);
    assert_eq!(proofs.len(), 1);
    assert_eq!(proofs[0].path, "guard.txt");
    assert!(std::ptr::eq(proofs[0].intent, &events[2]));
}
