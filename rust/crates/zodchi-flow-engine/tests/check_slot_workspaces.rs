use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{self, File},
    path::PathBuf,
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use zodchi_core::util::Result;
use zodchi_flow_engine::{
    checks::{self, CheckSlot, CheckWorkspace},
    journal::Journal,
};

const STEP: &str = "verify";
const SLUG: &str = "alpha-0123456789ab";
const OTHER: &str = "beta-0123456789ab";
const LIMIT: Duration = Duration::from_secs(10);

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    dirs: [PathBuf; 2],
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-workspaces").unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        let dirs = [root.join("slot-dir"), root.join("alternate-slot-dir")];
        Arc::new(Self { root, home, dirs })
    }

    fn start(
        self: &Arc<Self>,
        id: &str,
        dir: usize,
        count: &'static str,
        workspace: CheckWorkspace<'static>,
    ) -> Pending {
        let mut journal =
            Journal::create(&self.home, id, &json!({ "repo": self.root.join(id) })).unwrap();
        let (observer, _) = Journal::open(&self.home, id).unwrap();
        let (send, recv) = mpsc::channel();
        let fixture = Arc::clone(self);
        let _worker = thread::spawn(move || {
            let result = CheckSlot::acquire_in_for(
                &fixture.home,
                &mut journal,
                STEP,
                1,
                &fixture.dirs[dir..=dir],
                false,
                Some(OsStr::new(count)),
                workspace,
            );
            let _ = send.send(result.map(|slot| (slot, journal)));
        });
        Pending { observer, recv }
    }

    fn receipt(&self, number: usize) -> PathBuf {
        let name = if number == 1 {
            "check-slot.json".to_owned()
        } else {
            format!("check-slot-{number}.json")
        };
        self.dirs[0].join(name)
    }

    fn home_receipt(&self, number: usize) -> PathBuf {
        self.home
            .join("locks")
            .join(self.receipt(number).file_name().unwrap())
    }

    fn maintenance_dirs(&self, dir: usize) -> [PathBuf; 2] {
        [self.dirs[dir].clone(), self.home.join("locks")]
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

struct Pending {
    observer: Journal,
    recv: Receiver<Result<(CheckSlot, Journal)>>,
}

impl Pending {
    fn waiting(&self) -> Value {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(event) = self
                .observer
                .snapshot()
                .unwrap()
                .into_iter()
                .find(|event| event["kind"] == "waiting for the check slot")
            {
                assert!(matches!(self.recv.try_recv(), Err(TryRecvError::Empty)));
                return event;
            }
            assert!(Instant::now() < deadline, "no durable wait event");
            assert!(
                matches!(
                    self.recv.recv_timeout(Duration::from_millis(25)),
                    Err(RecvTimeoutError::Timeout)
                ),
                "acquisition returned before recording its wait"
            );
        }
    }

    fn result(self) -> Result<(CheckSlot, Journal)> {
        self.recv
            .recv_timeout(LIMIT)
            .expect("check-slot acquisition did not complete in time")
    }

    fn acquired(self, number: usize) -> CheckSlot {
        let (guard, journal) = self.result().unwrap();
        let event = journal.last("check slot acquired", STEP, 1).unwrap();
        if number == 1 {
            assert!(event.get("slot").is_none());
        } else {
            assert_eq!(event["slot"], json!(number));
        }
        guard
    }
}

fn read_owner(path: PathBuf) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

#[test]
fn one_workspace_can_fill_three_lanes_and_reuse_slot_one() {
    let f = Fixture::new();
    let workspace = CheckWorkspace::PerSlot(SLUG);
    let one = f.start("one", 0, "3", workspace).acquired(1);
    let two = f.start("two", 0, "3", workspace).acquired(2);
    let three = f.start("three", 0, "3", workspace).acquired(3);

    let home = std::path::absolute(&f.home).unwrap();
    assert_eq!(
        one.workspace_dirs().unwrap(),
        (
            home.join("flow-checks").join(SLUG),
            home.join("flow-cache").join(SLUG)
        )
    );
    for (number, guard) in [(2, &two), (3, &three)] {
        let lane = number.to_string();
        assert_eq!(
            guard.workspace_dirs().unwrap(),
            (
                home.join("flow-checks-slots")
                    .join(&lane)
                    .join(SLUG)
                    .join("workspace"),
                home.join("flow-cache-slots").join(&lane).join(SLUG),
            )
        );
        let owner = read_owner(f.receipt(number));
        assert_eq!(owner["repoSlug"], SLUG);
        assert_eq!(owner["workspaceSlot"], json!(number));
        assert_eq!(read_owner(f.home_receipt(number)), owner);
    }
    assert!(read_owner(f.receipt(1)).get("workspaceSlot").is_none());
    assert_eq!(
        fs::read(f.receipt(1)).unwrap(),
        fs::read(f.home_receipt(1)).unwrap()
    );
    assert!(!home.join("flow-checks-slots").exists());
    assert!(!home.join("flow-cache-slots").exists());

    let fourth = f.start("fourth", 0, "3", workspace);
    let wait = fourth.waiting();
    let holder = wait["holder"].as_str().unwrap();
    assert!(matches!(holder, "one" | "two" | "three"));
    assert_eq!(wait["step"], format!("{STEP} (held by {holder})"));
    assert_eq!(wait["checkStep"], STEP);
    drop(one);
    let _fourth = fourth.acquired(1);
    assert_eq!(read_owner(f.receipt(2))["runId"], "two");
    assert_eq!(read_owner(f.receipt(3))["runId"], "three");
}

#[test]
fn an_unmarked_numbered_holder_still_uses_the_legacy_workspace() {
    let f = Fixture::new();
    let one = f
        .start("one", 0, "2", CheckWorkspace::Shared(Some(OTHER)))
        .acquired(1);
    let old = f
        .start("old", 0, "2", CheckWorkspace::Shared(Some(SLUG)))
        .acquired(2);
    assert!(read_owner(f.receipt(2)).get("workspaceSlot").is_none());
    assert_eq!(
        old.workspace_dirs().unwrap().0,
        std::path::absolute(&f.home)
            .unwrap()
            .join("flow-checks")
            .join(SLUG)
    );
    drop(one);

    let _new = f
        .start("new", 0, "3", CheckWorkspace::PerSlot(SLUG))
        .acquired(3);
    assert!(!f.receipt(1).exists());
    assert_eq!(read_owner(f.receipt(2))["runId"], "old");
}

#[test]
fn directory_overrides_share_the_home_lane_and_maintenance_sees_it() {
    let f = Fixture::new();
    let workspace = CheckWorkspace::PerSlot(SLUG);
    let one = f.start("one", 0, "2", workspace).acquired(1);
    let two = f.start("two", 0, "2", workspace).acquired(2);
    let alternate = f.start("alternate", 1, "2", workspace);
    assert!(matches!(
        alternate.waiting()["holder"].as_str(),
        Some("one" | "two")
    ));
    assert!(!f.dirs[1].join("check-slot-2.json").exists());

    drop(two);
    let alternate = alternate.acquired(2);
    drop(one);
    let dirs = f.maintenance_dirs(0);
    let owners = checks::live_slot_owners_in(&dirs).unwrap();
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0]["runId"], "alternate");
    assert_eq!(owners[0]["workspaceSlot"], 2);
    assert_eq!(
        checks::with_idle_slot_in(&f.home, &dirs, || -> Result<()> {
            panic!("maintenance ran while the home lane was locked")
        })
        .unwrap(),
        None
    );
    drop(alternate);
    assert_eq!(
        checks::with_idle_slot_in(&f.home, &dirs, || Ok(())).unwrap(),
        Some(())
    );
}

#[test]
fn numbered_recovery_preserves_a_busy_descendant_then_reclaims_it() {
    let f = Fixture::new();
    let workspace = CheckWorkspace::PerSlot(SLUG);
    let first = f.start("first", 0, "2", workspace).acquired(1);
    let previous = f.start("previous", 0, "2", workspace).acquired(2);
    let mut owner = read_owner(f.receipt(2));
    drop(previous);
    drop(first);

    let name = format!(".nested-slot-{:032x}", 17);
    let descendant = f.home.join("flow-checks").join(&name);
    fs::create_dir_all(&descendant).unwrap();
    let nested_lock = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(descendant.join("check-slot.lock"))
        .unwrap();
    nested_lock.try_lock().unwrap();
    owner["descendantSlot"] = json!(name);
    let bytes = serde_json::to_vec(&owner).unwrap();
    fs::write(f.receipt(2), &bytes).unwrap();
    fs::write(f.home_receipt(2), &bytes).unwrap();
    assert_eq!(
        checks::with_idle_slot_in(&f.home, &f.maintenance_dirs(0), || Ok(())).unwrap(),
        None
    );

    let _first = f.start("first-again", 0, "2", workspace).acquired(1);
    let error = f
        .start("blocked", 0, "2", workspace)
        .result()
        .err()
        .expect("a busy descendant did not block recovery");
    assert!(error.to_string().contains("still in use"), "{error}");
    assert!(descendant.is_dir());
    assert_eq!(fs::read(f.receipt(2)).unwrap(), bytes);
    assert_eq!(fs::read(f.home_receipt(2)).unwrap(), bytes);

    drop(nested_lock);
    let _next = f.start("next", 0, "2", workspace).acquired(2);
    assert!(!descendant.exists());
    assert_eq!(read_owner(f.receipt(2))["runId"], "next");
    assert_eq!(read_owner(f.home_receipt(2))["runId"], "next");
}
