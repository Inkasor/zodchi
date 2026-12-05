use serde_json::json;
use std::{
    ffi::OsStr,
    fs::{self, File},
    path::PathBuf,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use zodchi_flow_engine::{
    checks::{self, CheckSlot, Phase, ProjectPaths},
    journal::Journal,
};

const STEP: &str = "verify";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    selected: PathBuf,
    deadline: Instant,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-preference").unwrap();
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

    fn acquire(
        self: &Arc<Self>,
        id: &str,
        repo: &str,
        exact: Option<usize>,
        per_slot: bool,
        expected: usize,
    ) -> (CheckSlot, Journal) {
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
                1,
                std::slice::from_ref(&fixture.selected),
                false,
                Some(OsStr::new("3")),
                &paths,
                exact,
                per_slot,
            );
            let _ = send.send((result, journal));
        });
        let (result, journal) = recv
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .expect("check-slot admission did not finish before the deadline");
        let slot = result.unwrap();
        let event = journal.last("check slot acquired", STEP, 1).unwrap();
        if expected == 1 {
            assert!(event.get("slot").is_none());
        } else {
            assert_eq!(event["slot"], json!(expected));
        }
        (slot, journal)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn warm(slot: &CheckSlot, paths: &ProjectPaths) {
    let bound = paths.bind_slot(slot, None).unwrap();
    fs::create_dir_all(bound.cache()).unwrap();
    let output = bound.cache().join("policy-output");
    fs::write(&output, b"populated").unwrap();
    slot.record_settled_use(&bound, Some(&output)).unwrap();
}

#[test]
fn settled_usage_is_independent_of_the_export_and_requires_own_cache_evidence() {
    let f = Fixture::new();
    let paths = f.paths("alpha");
    let (mut slot, mut journal) = f.acquire("seed", "alpha", Some(2), true, 2);
    let bound = paths.bind_slot(&slot, None).unwrap();
    assert!(!bound.cache().exists());
    assert!(!bound.checkout_parent().exists());
    assert_eq!(paths.read_lane_usage(2).unwrap(), None);

    fs::create_dir_all(bound.checkout_parent()).unwrap();
    fs::create_dir_all(bound.cache()).unwrap();
    let pid = std::process::id();
    slot.record(&mut journal, STEP, 1, Phase::Started, pid, None)
        .unwrap();
    assert!(slot.record_settled_use(&bound, None).is_err());
    assert_eq!(paths.read_lane_usage(2).unwrap(), None);
    slot.record(&mut journal, STEP, 1, Phase::Ended, pid, None)
        .unwrap();

    slot.record_settled_use(&bound, None).unwrap();
    let (last_used, is_warm) = paths.read_lane_usage(2).unwrap().unwrap();
    assert!(last_used > 0);
    assert!(!is_warm);

    fs::create_dir_all(&paths.cache).unwrap();
    let foreign = paths.cache.join("policy-output");
    fs::write(&foreign, b"foreign").unwrap();
    slot.record_settled_use(&bound, Some(&foreign)).unwrap();
    assert!(!paths.read_lane_usage(2).unwrap().unwrap().1);
    let empty = bound.cache().join("empty");
    File::create(&empty).unwrap();
    slot.record_settled_use(&bound, Some(&empty)).unwrap();
    assert!(!paths.read_lane_usage(2).unwrap().unwrap().1);

    warm(&slot, &paths);
    fs::remove_dir_all(bound.checkout_parent()).unwrap();
    slot.record_settled_use(&bound, None).unwrap();
    drop(slot);

    let (updated, is_warm) = paths.read_lane_usage(2).unwrap().unwrap();
    assert!(updated >= last_used);
    assert!(is_warm);
    assert_eq!(paths.read_lane_usage(1).unwrap(), None);
    assert_eq!(fs::read(foreign).unwrap(), b"foreign");
    drop(f.acquire("prefer-two", "alpha", None, true, 2));
    assert!(!f.home.join("flow-cache-slots/3").exists());
}

#[test]
fn ranking_is_repository_local_and_preserves_exact_and_shared_selection() {
    let f = Fixture::new();
    let paths = f.paths("alpha");
    let (three, _) = f.acquire("warm-three", "alpha", Some(3), true, 3);
    warm(&three, &paths);
    drop(three);

    drop(f.acquire("other-repo", "beta", None, true, 1));
    let (busy, _) = f.acquire("take-warm", "alpha", None, true, 3);
    drop(f.acquire("take-cold", "alpha", None, true, 1));
    drop(busy);

    let (two, _) = f.acquire("exact-two", "alpha", Some(2), true, 2);
    warm(&two, &paths);
    drop(two);
    drop(f.acquire("warm-tie", "alpha", None, true, 2));
    drop(f.acquire("shared", "alpha", Some(1), false, 1));

    let (one, _) = f.acquire("warm-one", "alpha", Some(1), true, 1);
    warm(&one, &paths);
    drop(one);
    assert!(paths.read_lane_usage(1).unwrap().unwrap().1);
    drop(f.acquire("legacy-warm-tie", "alpha", None, true, 1));
}

#[test]
fn damaged_usage_is_cold_until_a_settled_write_replaces_it() {
    let f = Fixture::new();
    let paths = f.paths("alpha");
    let (slot, _) = f.acquire("seed", "alpha", Some(2), true, 2);
    warm(&slot, &paths);
    drop(slot);

    let slug = paths.cache.file_name().unwrap().to_str().unwrap();
    let marker = f
        .home
        .join("flow-checks-usage/2")
        .join(format!("{slug}.json"));
    let damaged = br#"{"lastUsedMs":"bad","warm":true}"#;
    fs::write(&marker, damaged).unwrap();
    assert!(paths.read_lane_usage(2).is_err());
    drop(f.acquire("ignore-damage", "alpha", None, true, 1));
    assert_eq!(fs::read(&marker).unwrap(), damaged);

    let (slot, _) = f.acquire("repair", "alpha", Some(2), true, 2);
    let bound = paths.bind_slot(&slot, None).unwrap();
    slot.record_settled_use(&bound, None).unwrap();
    let (last_used, is_warm) = paths.read_lane_usage(2).unwrap().unwrap();
    assert!(last_used > 0);
    assert!(!is_warm);
}

#[test]
fn an_older_eligible_ticket_reserves_the_warm_lane() {
    let f = Fixture::new();
    let paths = f.paths("alpha");
    let (two, _) = f.acquire("seed", "alpha", Some(2), true, 2);
    warm(&two, &paths);
    drop(two);

    // As in check_slot_fifo, reconstitute retired ticket 1 before starting a
    // poller. The live lock makes the older waiter deterministic.
    let queue = fs::read_dir(&f.selected)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("check-slot-queue-v1-"))
        })
        .unwrap();
    let path = queue.join("ticket-00000000000000000001.lock");
    let live = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .unwrap();
    live.try_lock().unwrap();
    let need = json!({ "lanes": 2, "perSlot": true, "repoSlug": "older-0123456789ab" });
    let bytes = serde_json::to_vec(&need).unwrap();
    fs::write(path.with_extension("json"), bytes).unwrap();

    drop(f.acquire("younger", "alpha", None, true, 1));
    assert!(!f.selected.join("check-slot-2.json").exists());
    drop(live);
    drop(f.acquire("after-older", "alpha", None, true, 2));
}
