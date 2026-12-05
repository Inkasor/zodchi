use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{self, File},
    path::PathBuf,
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use zodchi_flow_engine::{
    checks::{self, CheckSlot, CheckWorkspace},
    journal::Journal,
};

const STEP: &str = "verify";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    deadline: Instant,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-shared-admission").unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        Arc::new(Self {
            root,
            home,
            deadline: Instant::now() + Duration::from_secs(60),
        })
    }

    fn acquire(self: &Arc<Self>, id: &'static str, count: &'static str) -> (CheckSlot, Journal) {
        let fixture = Arc::clone(self);
        let (send, recv) = mpsc::channel();
        let _worker = thread::spawn(move || {
            let mut journal =
                Journal::create(&fixture.home, id, &json!({ "repo": fixture.root.join(id) }))
                    .unwrap();
            let dirs = [fixture.root.join(id)];
            let slug = format!("{id}-0123456789ab");
            let result = CheckSlot::acquire_in_for(
                &fixture.home,
                &mut journal,
                STEP,
                1,
                &dirs,
                false,
                Some(OsStr::new(count)),
                CheckWorkspace::Shared(Some(&slug)),
            );
            let _ = send.send(result.map(|slot| (slot, journal)));
        });
        recv.recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .expect("Shared acquisition did not finish while the other holders were live")
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn unrelated_shared_overrides_can_hold_their_own_second_slots() {
    let f = Fixture::new();
    let (_one, first) = f.acquire("one", "2");
    let (two, second) = f.acquire("two", "2");
    let (three, third) = f.acquire("three", "2");

    let home_locks = f.home.join("locks");
    assert!(first
        .last("check slot acquired", STEP, 1)
        .unwrap()
        .get("slot")
        .is_none());
    assert_eq!(
        fs::read(f.root.join("one/check-slot.json")).unwrap(),
        fs::read(home_locks.join("check-slot.json")).unwrap()
    );
    assert!(!home_locks.join("check-slot-2.lock").exists());
    assert!(!home_locks.join("check-slot-2.json").exists());

    let home = std::path::absolute(&f.home).unwrap();
    for (id, slot, journal) in [("two", &two, &second), ("three", &three, &third)] {
        assert_eq!(
            journal.last("check slot acquired", STEP, 1).unwrap()["slot"],
            2
        );
        assert!(!journal
            .events()
            .iter()
            .any(|event| event["kind"] == "waiting for the check slot"));
        let bytes = fs::read(f.root.join(id).join("check-slot-2.json")).unwrap();
        let owner: Value = serde_json::from_slice(&bytes).unwrap();
        let slug = format!("{id}-0123456789ab");
        assert_eq!(owner["runId"], id);
        assert!(owner.get("workspaceSlot").is_none());
        assert_eq!(
            slot.workspace_dirs().unwrap(),
            (
                home.join("flow-checks").join(&slug),
                home.join("flow-cache").join(&slug),
            )
        );
    }
}

#[test]
fn count_one_shared_ignores_the_unselected_home_repository_gate() {
    let f = Fixture::new();
    let home_locks = f.home.join("locks");
    fs::create_dir(&home_locks).unwrap();
    let gate = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(home_locks.join("check-slot-repository.lock"))
        .unwrap();
    gate.try_lock().unwrap();

    let (_slot, journal) = f.acquire("one", "1");
    assert!(journal
        .last("check slot acquired", STEP, 1)
        .unwrap()
        .get("slot")
        .is_none());
    assert!(!journal
        .events()
        .iter()
        .any(|event| event["kind"] == "waiting for the check slot"));
    assert_eq!(
        fs::read(f.root.join("one/check-slot.json")).unwrap(),
        fs::read(home_locks.join("check-slot.json")).unwrap()
    );
    drop(gate);
}
