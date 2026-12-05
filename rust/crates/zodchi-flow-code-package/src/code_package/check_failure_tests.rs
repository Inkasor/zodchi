use super::{build_packet, PacketInput};
use serde_json::{json, Value};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

const TREE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DIGEST: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct Fixture {
    root: PathBuf,
    logs: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("p1b-packet-{}-{id}", std::process::id()));
            match fs::create_dir(&root) {
                Ok(()) => {
                    let fixture = Self {
                        logs: root.join("logs"),
                        root,
                    };
                    fs::create_dir_all(fixture.logs.join("checks-2")).unwrap();
                    return fixture;
                }
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => panic!("create fixture journal: {error}"),
            }
        }
    }

    fn log(&self, number: usize, contents: &str) -> PathBuf {
        let path = self
            .logs
            .join("checks-2")
            .join(format!("check-{number}.log"));
        fs::write(&path, contents).unwrap();
        path
    }

    fn packet(&self, evidence: Vec<Value>, planned_checks: usize) -> (String, Value) {
        let result = json!({ "ok": false, "tree": TREE, "evidence": evidence });
        let places = [(self.root.display().to_string(), "<journal>")];
        let direction = format!(
            "Stay in scope.\nAPI_TOKEN=owner_fixture_value\n{}",
            self.root.display()
        );
        let text = build_packet(
            PacketInput {
                result: &result,
                logs_root: &self.logs,
                places: &places,
                round: 2,
                privacy_cycle: 1,
                fix_number: 3,
                plan_digest: DIGEST,
                planned_checks,
                direction: Some(&direction),
            },
            str::to_owned,
        )
        .unwrap();
        let packet = serde_json::from_str(&text).unwrap();
        (text, packet)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn failure(path: &Path) -> Value {
    json!({
        "source": "project.levels.preReview",
        "checkId": "flow.round-limit",
        "command": "do-not-forward-this-command",
        "exitCode": 101,
        "ms": 37,
        "log": path.display().to_string(),
        "note": "",
        "safeExcerpt": "test fixture::do_not_promote_excerpt ... FAILED"
    })
}

#[test]
fn binds_failure_to_tree_and_screens_before_extracting() {
    let fixture = Fixture::new();
    let path = fixture.log(
        1,
        "test flow::rejects_extra_round ... FAILED\n\
         test auth_token::fixture_value ... FAILED\n\
         API_TOKEN=raw_fixture_value\n  --> src/lib.rs:9:2\n",
    );
    let (text, packet) = fixture.packet(
        vec![
            json!({ "source": "project.levels.package", "exitCode": 0 }),
            failure(&path),
        ],
        4,
    );

    assert_eq!(packet["schemaVersion"], 1);
    assert_eq!(packet["candidateTree"], TREE);
    assert_eq!(packet["round"], 2);
    assert_eq!(packet["privacyCycle"], 1);
    assert_eq!(packet["fixNumber"], 3);
    assert_eq!(packet["planDigest"], DIGEST);
    assert_eq!(packet["skippedCheckCount"], 2);
    assert_eq!(packet["omittedFailureCount"], 0);
    assert_eq!(packet["omittedDiagnosticCount"], 0);
    assert_eq!(packet["failures"].as_array().unwrap().len(), 1);
    let row = &packet["failures"][0];
    assert_eq!(row["checkId"], "flow.round-limit");
    assert_eq!(row["source"], "project.levels.preReview");
    assert_eq!(row["exitCode"], 101);
    assert_eq!(row["runnerStatus"], "command_exit");
    assert_eq!(row["elapsedMs"], 37);
    for field in ["class", "reason", "replayStatus", "baselineStatus"] {
        assert_eq!(row[field], "not evaluated", "{field}");
    }
    assert_eq!(
        row["diagnostics"],
        json!([
            { "test": "flow::rejects_extra_round" },
            { "path": "src/lib.rs", "line": 9, "column": 2 }
        ])
    );
    assert!(text.contains("Stay in scope."));
    assert!(text.contains("<journal>"));
    for forbidden in [
        "auth_token",
        "fixture_value",
        "do-not-forward-this-command",
        "do_not_promote_excerpt",
    ] {
        assert!(!text.contains(forbidden), "leaked {forbidden}");
    }
    assert!(!packet["ownerDirection"]
        .as_str()
        .unwrap()
        .contains(fixture.root.to_str().unwrap()));
}

#[test]
fn limits_rows_and_serialized_diagnostics() {
    let fixture = Fixture::new();
    let mut evidence = Vec::new();
    for number in 1..=8 {
        let log: String = (0..60)
            .map(|index| format!("test flow::case_{index}_{} ... FAILED\n", "x".repeat(96)))
            .collect();
        let path = fixture.log(number, &log);
        let mut row = failure(&path);
        row["checkId"] = json!(format!("flow.check-{number}"));
        evidence.push(row);
    }
    let (text, packet) = fixture.packet(evidence, 8);
    assert!(text.len() <= 24 * 1024);
    assert_eq!(packet["omittedFailureCount"], 2);
    assert!(packet["omittedDiagnosticCount"].as_u64().unwrap() > 0);
    let rows = packet["failures"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    for (index, row) in rows.iter().enumerate() {
        assert_eq!(row["checkId"], json!(format!("flow.check-{}", index + 1)));
        assert!(!row["diagnostics"].as_array().unwrap().is_empty());
        assert!(row["diagnostics"].to_string().len() <= 3 * 1024);
    }
}

#[test]
fn reports_runner_status_without_opening_an_outside_log() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.log");
    fs::write(&outside, "test flow::outside_marker ... FAILED\n").unwrap();
    let traversal = fixture
        .logs
        .join("checks-2")
        .join("..")
        .join("..")
        .join("outside.log");
    let mut timeout = failure(&outside);
    timeout["exitCode"] = Value::Null;
    timeout["note"] = json!("stopped at its time limit of 2 s");
    let (text, packet) = fixture.packet(vec![timeout, failure(&traversal)], 2);
    assert_eq!(packet["failures"][0]["exitCode"], Value::Null);
    assert_eq!(packet["failures"][0]["runnerStatus"], "timeout");
    assert_eq!(packet["failures"][0]["diagnostics"], json!([]));
    assert_eq!(packet["failures"][1]["diagnostics"], json!([]));
    assert_eq!(packet["unavailableLogCount"], 2);
    assert!(!text.contains("outside_marker"));
    assert!(!text.contains("outside.log"));
}

#[cfg(unix)]
#[test]
fn rejects_linked_logs() {
    let fixture = Fixture::new();
    let outside = fixture.root.join("outside.log");
    fs::write(&outside, "test flow::linked_marker ... FAILED\n").unwrap();
    let batch = fixture.logs.join("checks-2");
    let symbolic = batch.join("symbolic.log");
    let hard = batch.join("hard.log");
    std::os::unix::fs::symlink(&outside, &symbolic).unwrap();
    fs::hard_link(&outside, &hard).unwrap();

    let (text, packet) = fixture.packet(vec![failure(&symbolic), failure(&hard)], 2);
    assert_eq!(packet["unavailableLogCount"], 2);
    assert!(!text.contains("linked_marker"));
}

#[test]
fn keeps_complete_early_evidence_from_a_bounded_read() {
    let fixture = Fixture::new();
    let log = format!(
        "test flow::early_case ... FAILED\n{}\ntest flow::late_case ... FAILED\n",
        "x".repeat(130 * 1024)
    );
    let path = fixture.log(1, &log);
    let (text, packet) = fixture.packet(vec![failure(&path)], 1);
    assert_eq!(packet["clippedLogCount"], 1);
    assert_eq!(
        packet["failures"][0]["diagnostics"],
        json!([{ "test": "flow::early_case" }])
    );
    assert!(!text.contains("late_case"));
}
