use serde_json::json;
use std::{
    env, fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zodchi_flow_engine::checks;

#[test]
fn the_runner_marks_its_deadline_but_not_shell_exits_or_old_notes() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = env::temp_dir().join(format!("zodchi-timeout-{}-{unique}", std::process::id()));
    fs::create_dir(&root).unwrap();

    let mut observed = 0;
    let (timeout, recorded) = checks::run_list(
        &["while :; do :; done".into()],
        "fixture",
        &root,
        &root.join("timeout"),
        Duration::from_millis(250),
        &mut |_, _| {
            observed += 1;
            true
        },
    );
    assert!(recorded);
    assert_eq!(observed, 2);
    assert_eq!(timeout.len(), 1);
    assert_eq!(timeout[0]["exitCode"], json!(null));
    assert_eq!(timeout[0]["runnerOutcome"], "timeout");
    assert!(checks::command_timed_out(&timeout[0]));
    assert!(!checks::passed(&timeout));

    let (exits, recorded) = checks::run_list(
        &[
            "printf '%s\\n' 'stopped at its time limit of 600 s'; exit 124".into(),
            "zodchi_fixture_command_that_does_not_exist".into(),
        ],
        "fixture",
        &root,
        &root.join("exits"),
        Duration::from_secs(2),
        &mut |_, _| true,
    );
    assert!(recorded);
    assert_eq!(exits.len(), 2);
    assert_eq!(exits[0]["exitCode"], 124);
    assert_eq!(exits[1]["exitCode"], 127);
    assert!(exits.iter().all(|row| !checks::command_timed_out(row)));

    for row in [
        json!({"exitCode": null, "note": "stopped at its time limit of 600 s", "ms": 600088}),
        json!({"exitCode": null, "note": "waiting for it failed: fixture"}),
        json!({"exitCode": 124, "runnerOutcome": "timeout"}),
        json!({"runnerOutcome": "timeout"}),
        json!({"reaped": "absent"}),
    ] {
        assert!(!checks::command_timed_out(&row), "{row}");
    }
    checks::remove(&root);
}
