//! Operator commands use the recorded recovery and owner-wait state.

use serde_json::json;
use std::{path::Path, process::Command};
use zodchi_flow::{
    checks,
    journal::{new_run_id, Journal},
    terminal_cli,
};
use zodchi_flow_code_package::status_fixtures::{StatusFixture, ID};

const CHILD: &str = "ZODCHI_OPERATOR_RECOVERY_CHILD";

#[test]
fn operator_command_child() {
    let Ok(mode) = std::env::var(CHILD) else {
        return;
    };
    let id = std::env::var("ZODCHI_OPERATOR_RECOVERY_ID").unwrap();
    let args = if mode == "attention" {
        vec!["attention", "--operator"]
    } else {
        vec!["status", id.as_str(), "--operator"]
    };
    let (_, text) = terminal_cli(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).unwrap();
    println!("{}", text.unwrap());
}

fn command(home: &Path, id: &str, mode: &str) -> String {
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "operator_recovery::operator_command_child",
            "--nocapture",
        ])
        .env(CHILD, mode)
        .env("ZODCHI_OPERATOR_RECOVERY_ID", id)
        .env("ZODCHI_HOME", home)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn preflight_stop_offers_resume_on_both_operator_commands() {
    let home = checks::temp_dir("test", "operator-recovery").unwrap();
    let id = new_run_id();
    let mut journal = Journal::create(
        &home,
        &id,
        &json!({
            "workflow": "code-package", "version": "1", "inputs": {"args": {"label": "fixture"}}
        }),
    )
    .unwrap();
    journal
        .append(json!({"kind": "stop", "step": "verify full", "attempt": 1,
            "stoppedAt": "infrastructure at verify full",
            "what": "Verification environment is missing required tools: fixture-tool."
        }))
        .unwrap();
    for mode in ["status", "attention"] {
        let text = command(&home, &id, mode);
        assert!(
            text.contains("retryable_infrastructure (preflight)"),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "Next: zodchi flow code-package --resume {id} --detach"
            )),
            "{text}"
        );
    }
    journal
        .append(json!({"kind": "intent", "step": "write", "attempt": 1, "effect": "gateway job"}))
        .unwrap();
    journal
        .append(json!({"kind": "stop", "step": "verify full", "attempt": 1,
            "stoppedAt": "infrastructure at verify full",
            "what": "Verification environment is missing required tools: fixture-tool."
        }))
        .unwrap();
    for mode in ["status", "attention"] {
        let text = command(&home, &id, mode);
        assert!(text.contains("Reason: unknown_paid_effect"), "{text}");
        assert!(!text.contains("--resume"), "{text}");
    }
    checks::remove(&home);
}

#[test]
fn scope_wait_and_rejected_answers_keep_owner_guidance() {
    let mut fixture = StatusFixture::scope();
    for mode in ["status", "attention"] {
        let text = command(&fixture.home, ID, mode);
        assert!(text.contains("Last evidence: owner wait at "), "{text}");
        assert!(
            text.contains(&format!(
                "Next: zodchi flow reply {ID} --allow-files scope.json"
            )),
            "{text}"
        );
        assert!(!text.contains("--resume"), "{text}");
    }
    let mut rejected = fixture.receipt.clone();
    rejected["files"] = json!(["legacy.txt"]);
    fixture.journal.append(rejected).unwrap();
    for mode in ["status", "attention"] {
        let text = command(&fixture.home, ID, mode);
        assert!(text.contains("Last evidence: owner wait at "), "{text}");
        assert!(
            text.contains(&format!(
                "Next: zodchi flow reply {ID} --allow-files scope.json"
            )),
            "{text}"
        );
    }
}
