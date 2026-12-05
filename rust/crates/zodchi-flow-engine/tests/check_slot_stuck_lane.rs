use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{self, File},
    path::PathBuf,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use zodchi_core::util::{GatewayError, Result};
use zodchi_flow_engine::{
    checks::{self, CheckSlot, ProjectPaths},
    journal::Journal,
};

const STEP: &str = "verify";
const ATTEMPT: u32 = 1;
const SKIPPED: &str = "check slot skipped";
const ACQUIRED: &str = "check slot acquired";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    selected: PathBuf,
    deadline: Instant,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-stuck-lane").unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        Arc::new(Self {
            selected: root.join("a-selected"),
            root,
            home,
            deadline: Instant::now() + Duration::from_secs(60),
        })
    }

    fn paths(&self, repo: &str) -> ProjectPaths {
        let repo = self.root.join("repos").join(repo);
        fs::create_dir_all(&repo).unwrap();
        ProjectPaths::from_top(&self.home, repo.to_str().unwrap()).unwrap()
    }

    fn attempt(
        self: &Arc<Self>,
        id: &str,
        repo: &str,
        exact: Option<usize>,
        per_slot: bool,
        count: Option<&'static str>,
    ) -> (Result<CheckSlot>, Journal) {
        let paths = self.paths(repo);
        let repo = self.root.join("repos").join(repo);
        let mut journal = Journal::create(&self.home, id, &json!({ "repo": repo })).unwrap();
        let fixture = Arc::clone(self);
        let (send, recv) = mpsc::channel();
        let _worker = thread::spawn(move || {
            let result = CheckSlot::acquire_production_in_for(
                &fixture.home,
                &mut journal,
                STEP,
                ATTEMPT,
                std::slice::from_ref(&fixture.selected),
                false,
                count.map(OsStr::new),
                &paths,
                exact,
                per_slot,
            );
            let _ = send.send((result, journal));
        });
        recv.recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .expect("check-slot admission did not finish before the deadline")
    }

    fn receipt_paths(&self, lane: usize) -> [PathBuf; 2] {
        let name = if lane == 1 {
            String::from("check-slot.json")
        } else {
            format!("check-slot-{lane}.json")
        };
        [
            self.selected.join(&name),
            self.home.join("locks").join(name),
        ]
    }

    fn abandon(&self, lane: usize, guard: CheckSlot) -> StuckLane {
        let receipts = self.receipt_paths(lane);
        let mut owner: Value = serde_json::from_slice(&fs::read(&receipts[0]).unwrap()).unwrap();
        drop(guard);

        let name = format!(".nested-slot-{lane:032x}");
        let descendant = self.home.join("flow-checks").join(&name);
        fs::create_dir_all(&descendant).unwrap();
        let lock = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(descendant.join("check-slot.lock"))
            .unwrap();
        lock.try_lock().unwrap();
        owner["descendantSlot"] = json!(name);
        let bytes = serde_json::to_vec(&owner).unwrap();
        for path in &receipts {
            fs::write(path, &bytes).unwrap();
        }
        StuckLane {
            receipts,
            descendant,
            bytes,
            lock,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

struct StuckLane {
    receipts: [PathBuf; 2],
    descendant: PathBuf,
    bytes: Vec<u8>,
    lock: File,
}

impl StuckLane {
    fn assert_preserved(&self) {
        assert!(self.descendant.is_dir());
        for path in &self.receipts {
            assert_eq!(fs::read(path).unwrap(), self.bytes);
        }
    }

    fn error_text(&self) -> String {
        let root = self.descendant.parent().unwrap().canonicalize().unwrap();
        let path = root.join(self.descendant.file_name().unwrap());
        format!(
            "The descendant check slot is still in use: {}",
            path.display()
        )
    }
}

fn warm(slot: &CheckSlot, paths: &ProjectPaths) {
    let bound = paths.bind_slot(slot, None).unwrap();
    fs::create_dir_all(bound.cache()).unwrap();
    let output = bound.cache().join("policy-output");
    fs::write(&output, b"populated").unwrap();
    slot.record_settled_use(&bound, Some(&output)).unwrap();
}

fn assert_skips(journal: &Journal, lanes: &[usize]) {
    let actual: Vec<_> = journal
        .snapshot()
        .unwrap()
        .into_iter()
        .filter(|event| event["kind"] == SKIPPED)
        .map(|mut event| {
            let fields = event.as_object_mut().unwrap();
            assert!(fields.remove("at").is_some());
            assert!(fields.remove("seq").is_some());
            event
        })
        .collect();
    let expected: Vec<_> = lanes
        .iter()
        .map(|lane| {
            json!({
                "kind": SKIPPED,
                "step": STEP,
                "attempt": ATTEMPT,
                "slot": lane,
                "reason": "descendant in use",
            })
        })
        .collect();
    assert_eq!(actual, expected);
}

fn assert_no_check(journal: &Journal) {
    assert!(!journal
        .snapshot()
        .unwrap()
        .iter()
        .any(|event| event["kind"] == ACQUIRED || event["kind"] == "check started"));
}

fn skip_lane_one(warm_one: bool, per_slot: bool) {
    let f = Fixture::new();
    let paths = f.paths("alpha");
    let (seed, _) = f.attempt("seed", "alpha", None, per_slot, Some("2"));
    let seed = seed.unwrap();
    if warm_one {
        warm(&seed, &paths);
        assert!(paths.read_lane_usage(1).unwrap().unwrap().1);
    } else {
        assert_eq!(paths.read_lane_usage(1).unwrap(), None);
    }
    let stuck = f.abandon(1, seed);

    // Shared numbered locks do not give the same repository a second workspace.
    let repo = if per_slot { "alpha" } else { "beta" };
    let (result, journal) = f.attempt("fallback", repo, None, per_slot, Some("2"));
    let fallback = result.unwrap();
    let acquired = journal.last(ACQUIRED, STEP, ATTEMPT).unwrap();
    assert_eq!(acquired["slot"], 2);
    assert_skips(&journal, &[1]);
    assert!(
        journal.last(SKIPPED, STEP, ATTEMPT).unwrap()["seq"]
            .as_u64()
            .unwrap()
            < acquired["seq"].as_u64().unwrap()
    );
    stuck.assert_preserved();

    drop(stuck.lock);
    let exact = per_slot.then_some(1);
    let (result, journal) = f.attempt("recover", "alpha", exact, per_slot, Some("2"));
    let recovered = result.unwrap();
    assert!(journal
        .last(ACQUIRED, STEP, ATTEMPT)
        .unwrap()
        .get("slot")
        .is_none());
    assert!(!stuck.descendant.exists());
    for path in &stuck.receipts {
        let owner: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(owner["runId"], "recover");
    }
    drop(recovered);
    drop(fallback);
}

#[test]
fn skips_a_warm_stuck_lane() {
    skip_lane_one(true, true);
}

#[test]
fn skips_a_stuck_lane_when_neither_lane_is_warm() {
    skip_lane_one(false, true);
}

#[test]
fn shared_can_skip_to_an_independent_repository_workspace() {
    skip_lane_one(false, false);
}

#[test]
fn shared_cannot_skip_into_the_same_repository_workspace() {
    let f = Fixture::new();
    let (seed, _) = f.attempt("seed", "alpha", None, false, Some("2"));
    let stuck = f.abandon(1, seed.unwrap());

    let (result, journal) = f.attempt("same-repo", "alpha", None, false, Some("2"));
    let error = result.err().expect("admitted an aliased Shared workspace");
    assert_eq!(error.to_string(), stuck.error_text());
    assert_skips(&journal, &[1]);
    assert_no_check(&journal);
    stuck.assert_preserved();
}

#[test]
fn all_stuck_returns_the_first_recovery_error_without_admitting() {
    let f = Fixture::new();
    let (one, _) = f.attempt("seed-one", "alpha", Some(1), true, Some("2"));
    let (two, _) = f.attempt("seed-two", "alpha", Some(2), true, Some("2"));
    let one = f.abandon(1, one.unwrap());
    let two = f.abandon(2, two.unwrap());

    let (result, journal) = f.attempt("blocked", "alpha", None, true, Some("2"));
    let error = result.err().expect("admitted a stuck lane");
    assert_eq!(error.to_string(), one.error_text());
    assert_skips(&journal, &[1, 2]);
    assert_no_check(&journal);
    one.assert_preserved();
    two.assert_preserved();
}

#[test]
fn another_recovery_error_is_fatal_and_does_not_try_lane_two() {
    let f = Fixture::new();
    let (seed, _) = f.attempt("seed", "alpha", Some(1), true, Some("2"));
    let receipts = f.receipt_paths(1);
    let mut owner: Value = serde_json::from_slice(&fs::read(&receipts[0]).unwrap()).unwrap();
    drop(seed.unwrap());

    // An absolute recorded home containing NUL fails canonicalization rather
    // than looking like a missing descendant directory.
    let invalid_home = f.home.join("invalid\0component");
    let io_error = fs::canonicalize(invalid_home.join("flow-checks")).unwrap_err();
    assert_eq!(io_error.kind(), std::io::ErrorKind::InvalidInput);
    let expected = GatewayError::from(io_error);
    owner["home"] = json!(invalid_home);
    owner["descendantSlot"] = json!(format!(".nested-slot-{:032x}", 1));
    let bytes = serde_json::to_vec(&owner).unwrap();
    for path in &receipts {
        fs::write(path, &bytes).unwrap();
    }

    let lane_two = f.selected.join("check-slot-2.lock");
    assert!(!lane_two.exists());
    let (result, journal) = f.attempt("fatal", "alpha", None, true, Some("2"));
    let error = result.err().expect("a fatal recovery error was skipped");
    assert_eq!(error.to_string(), expected.to_string());
    assert!(!lane_two.exists());
    assert_skips(&journal, &[]);
    assert_no_check(&journal);
    for path in &receipts {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

#[test]
fn default_one_slot_keeps_the_old_recovery_failure() {
    let f = Fixture::new();
    let (seed, _) = f.attempt("seed", "alpha", None, false, None);
    let stuck = f.abandon(1, seed.unwrap());

    let (result, journal) = f.attempt("blocked", "alpha", None, false, None);
    let error = result.err().expect("admitted the only stuck slot");
    assert_eq!(error.to_string(), stuck.error_text());
    assert_skips(&journal, &[]);
    assert_no_check(&journal);
    stuck.assert_preserved();
}
