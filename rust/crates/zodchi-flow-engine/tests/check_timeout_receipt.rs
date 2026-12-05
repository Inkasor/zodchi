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

#[test]
fn failure_excerpts_keep_diagnostics_from_large_logs_and_handle_bad_bytes() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = env::temp_dir().join(format!("zodchi-excerpt-{}-{unique}", std::process::id()));
    let batch = root.join("batch");
    fs::create_dir_all(&batch).unwrap();
    let log = batch.join("check.log");
    let mut data = Vec::new();
    for i in 0..10 {
        data.extend_from_slice(format!("context {i}\n").as_bytes());
    }
    data.extend_from_slice(b"src/main.rs:12: error: first failure\n");
    for _ in 0..90000 {
        data.extend_from_slice(b"ordinary output filling the log to several megabytes of text\n");
    }
    data.extend_from_slice(b"test result: FAILED\n");
    fs::write(&log, &data).unwrap();
    let excerpt =
        checks::CheckBatch::failure_excerpt(&root, &log, 64 * 1024, true, str::to_owned).unwrap();
    assert!(excerpt.len() <= 64 * 1024);
    assert!(excerpt.contains("context 0"));
    assert!(excerpt.contains("src/main.rs:12: error: first failure"));
    assert!(excerpt.contains("test result: FAILED"));
    assert!(excerpt.contains("excerpt complete: false"));
    assert!(excerpt.contains("sha256:"));
    let plain = (0..20).map(|i| format!("line {i}\n")).collect::<String>();
    fs::write(&log, plain).unwrap();
    let excerpt =
        checks::CheckBatch::failure_excerpt(&root, &log, 64 * 1024, false, str::to_owned).unwrap();
    assert!(!excerpt.contains("line 9\n"));
    assert!(excerpt.contains("line 10\n") && excerpt.contains("line 19\n"));
    fs::write(&log, b"error: visible\npartial invalid \xff").unwrap();
    let excerpt =
        checks::CheckBatch::failure_excerpt(&root, &log, 64 * 1024, true, str::to_owned).unwrap();
    assert!(excerpt.contains("error: visible") && excerpt.contains("invalid log line withheld"));
    // An interior malformed delimiter must not expose its following lines.
    let opening = ["-----BEGIN ", "PRIVATE", " KEY-----"].concat();
    let payload = ["fixture", "BodyLine"].concat();
    let mut malformed = opening.into_bytes();
    malformed.extend_from_slice(b"\xff\n");
    malformed.extend_from_slice(payload.as_bytes());
    malformed.push(b'\n');
    fs::write(&log, malformed).unwrap();
    let excerpt =
        checks::CheckBatch::failure_excerpt(&root, &log, 64 * 1024, true, str::to_owned).unwrap();
    assert!(!excerpt.contains(&payload));
    assert!(excerpt.contains("invalid log withheld"));
    let noisy = format!(
        "nearby diagnostic\nerror: failure\n{}",
        "long ordinary output\n".repeat(5000)
    );
    fs::write(&log, noisy).unwrap();
    let excerpt =
        checks::CheckBatch::failure_excerpt(&root, &log, 1024, true, str::to_owned).unwrap();
    assert!(excerpt.contains("nearby diagnostic"));
    checks::remove(&root);
}
