use super::{launch_if_inactive, record_worker_entry, report_launch, worker_startup};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{journal::Journal, Exit};
use zodchi_core::job::FLOW_WINDOWS_DETACH_REFUSED;
use zodchi_core::process::process_start;
use zodchi_core::util::GatewayError;

const ID: &str = "fixture-package";
const REFUSED: &str = "Windows denied the detached Flow worker launch (error 5); the caller's job object may forbid breakaway. No worker was submitted by this attempt.";
const RECOVER: &str = "With the same Zodchi home, open a terminal independently of this shell and run `zodchi flow code-package --resume fixture-package --detach`. If Windows still refuses, run `zodchi flow code-package --resume fixture-package` in the foreground and leave that terminal open. Do not start a new run or add --rerun.";
const INSPECT: &str = "Run `zodchi flow status fixture-package --handoff` and reconcile any recorded effects before resuming. Do not start a new run or add --rerun.";

struct Fixture {
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let home = std::env::temp_dir().join(format!(
            "zodchi-detached-startup-{}-{now}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&home).unwrap();
        let dir = home.join("flows").join(ID);
        fs::create_dir_all(&dir).unwrap();
        let run = json!({
            "runId": ID,
            "workflow": "code-package",
            "repo": home.join("repo"),
            "inputs": {"args": {"isolated": true}}
        });
        fs::write(dir.join("run.json"), run.to_string()).unwrap();
        fs::write(dir.join("events.jsonl"), "").unwrap();
        Self { home }
    }

    fn open(&self) -> Journal {
        Journal::open(&self.home, ID).unwrap().0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.home);
    }
}

fn files(journal: &Journal) -> Vec<(PathBuf, Vec<u8>)> {
    let run = journal.file("run.json");
    let mut files: Vec<_> = fs::read_dir(run.parent().unwrap())
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (
                PathBuf::from(entry.file_name()),
                fs::read(entry.path()).unwrap(),
            )
        })
        .collect();
    files.sort();
    files
}

#[test]
fn refusal_leaves_the_created_journal_and_retry_submits_its_original_id() {
    let fixture = Fixture::new();
    let journal = fixture.open();
    let before = files(&journal);

    let refused = report_launch(&journal, ID, None, |seen, id, rerun| {
        assert_eq!(seen.file("run.json"), journal.file("run.json"));
        assert_eq!(id, ID);
        assert_eq!(rerun, None);
        Err(GatewayError(FLOW_WINDOWS_DETACH_REFUSED.into()))
    })
    .unwrap();

    assert_eq!(refused.code, 2);
    assert_eq!(refused.result["runId"], ID);
    assert_eq!(refused.result["status"], "detach_refused");
    assert_eq!(refused.result["workerStartup"], "created");
    assert_eq!(
        refused.result["journal"],
        json!(fixture.home.join("flows").join(ID))
    );
    assert_eq!(refused.result["error"], REFUSED);
    assert_eq!(refused.result["next"], RECOVER);
    assert!(refused.result.get("pid").is_none());
    assert_eq!(files(&journal), before);

    let reopened = fixture.open();
    let mut launches = 0;
    let submitted = launch_if_inactive(&reopened, ID, None, true, |same, id, rerun| {
        launches += 1;
        assert!(
            launches <= 1,
            "operation=launch rows=0 actual={launches} budget=1"
        );
        assert_eq!(id, ID);
        assert_eq!(rerun, None);
        assert_eq!(same.file("run.json"), journal.file("run.json"));
        report_launch(same, id, rerun, |_, id, _| {
            Ok(Exit {
                code: 0,
                result: json!({"runId": id, "status": "submitted", "pid": 42}),
            })
        })
    })
    .unwrap()
    .unwrap();

    assert_eq!(launches, 1);
    assert_eq!(submitted.code, 0);
    assert_eq!(
        submitted.result,
        json!({"runId": ID, "status": "submitted", "pid": 42})
    );
    assert_eq!(files(&reopened), before);
}

#[test]
fn refusal_after_an_unresolved_intent_offers_inspection_not_replay() {
    let fixture = Fixture::new();
    let journal = fixture.open();
    let intent = json!({
        "kind": "intent",
        "seq": 1,
        "at": "2026-12-03T00:00:00.000Z",
        "step": "review 1",
        "attempt": 1,
        "effect": "expert job",
        "executor": "local-gateway",
        "key": "flow-fixture-package-review-a1"
    });
    fs::write(journal.file("events.jsonl"), format!("{intent}\n")).unwrap();
    let before = files(&journal);

    let refused = report_launch(&journal, ID, None, |_, _, _| {
        Err(GatewayError(FLOW_WINDOWS_DETACH_REFUSED.into()))
    })
    .unwrap();

    assert_eq!(refused.code, 2);
    assert_eq!(refused.result["runId"], ID);
    assert_eq!(refused.result["status"], "detach_refused");
    assert_eq!(refused.result["error"], REFUSED);
    assert_eq!(refused.result["next"], INSPECT);
    assert!(refused.result.get("workerStartup").is_none());
    assert!(refused.result.get("pid").is_none());
    assert_eq!(files(&journal), before);
}

#[test]
fn ordinary_launch_errors_and_saved_results_are_not_recovery_requests() {
    let fixture = Fixture::new();
    let journal = fixture.open();
    let before = files(&journal);
    let failed = report_launch(&journal, ID, None, |_, _, _| {
        Err(GatewayError("Fixture launch I/O failure.".into()))
    });
    assert_eq!(failed.err().unwrap().0, "Fixture launch I/O failure.");
    assert_eq!(files(&journal), before);

    let result = json!({"verdict": "closed", "unknownOutcome": "review 1"});
    fs::write(journal.file("result.json"), result.to_string()).unwrap();
    let before = files(&journal);
    let detached = launch_if_inactive(&journal, ID, None, true, |_, _, _| {
        panic!("operation=launch rows=1 actual=1 budget=0");
    })
    .unwrap();

    assert!(detached.is_none());
    assert_eq!(files(&journal), before);
}

#[test]
fn only_the_submitted_workers_live_identity_confirms_entry() {
    let fixture = Fixture::new();
    let journal = fixture.open();
    let pid = std::process::id();
    let start = process_start(pid).expect("fixture process has a start identity");
    assert_eq!(worker_startup(&journal), None);

    fs::write(journal.file("worker.json"), json!({"pid": pid}).to_string()).unwrap();
    assert_eq!(worker_startup(&journal), Some("submitted"));

    record_worker_entry(&journal, pid + 1, &start).unwrap();
    assert_eq!(worker_startup(&journal), Some("submitted"));

    record_worker_entry(&journal, pid, "different start identity").unwrap();
    assert_eq!(worker_startup(&journal), Some("submitted"));

    record_worker_entry(&journal, pid, &start).unwrap();
    let before = files(&journal);
    assert_eq!(worker_startup(&journal), Some("running"));
    assert_eq!(files(&journal), before);

    fs::write(journal.file("worker.json"), Value::Null.to_string()).unwrap();
    assert_eq!(worker_startup(&journal), None);
}
