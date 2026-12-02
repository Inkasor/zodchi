use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use zodchi_core::util::Result;
use zodchi_flow_engine::{
    checks::{self, CheckSlot, ProjectPaths},
    journal::Journal,
};

const STEP: &str = "verify";
const ACQUIRED: &str = "check slot acquired";
const WAITING: &str = "waiting for the check slot";
const MISMATCH: &str = "check slot directory selection differs for this home";
const UNAVAILABLE: &str = "is unavailable for check admission";

#[derive(Clone, Copy)]
struct Request {
    count: &'static str,
    lane: Option<usize>,
    nested: bool,
    per_slot: bool,
}

impl Request {
    fn new(count: &'static str, lane: Option<usize>) -> Self {
        Self {
            count,
            lane,
            nested: false,
            per_slot: true,
        }
    }
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    selected: PathBuf,
    alternate: PathBuf,
    deadline: Instant,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-domain").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        Arc::new(Self {
            selected: root.join("selected"),
            alternate: root.join("alternate"),
            root,
            home,
            repo,
            deadline: Instant::now() + Duration::from_secs(60),
        })
    }

    fn paths(&self) -> ProjectPaths {
        ProjectPaths::from_top(&self.home, self.repo.to_str().unwrap()).unwrap()
    }

    fn start(self: &Arc<Self>, id: &str, dir: &Path, request: Request) -> Pending {
        self.start_for(id, &self.repo, dir, request)
    }

    fn start_for(self: &Arc<Self>, id: &str, repo: &Path, dir: &Path, request: Request) -> Pending {
        let paths = ProjectPaths::from_top(&self.home, repo.to_str().unwrap()).unwrap();
        let mut journal = Journal::create(&self.home, id, &json!({ "repo": repo })).unwrap();
        let (observer, _) = Journal::open(&self.home, id).unwrap();
        let dirs = [dir.to_path_buf()];
        let fixture = Arc::clone(self);
        let (send, recv) = mpsc::channel();
        let _worker = thread::spawn(move || {
            let result = CheckSlot::acquire_production_in_for(
                &fixture.home,
                &mut journal,
                STEP,
                1,
                &dirs,
                request.nested,
                Some(OsStr::new(request.count)),
                &paths,
                request.lane,
                request.per_slot,
            );
            let _ = send.send((result, journal));
        });
        Pending {
            observer,
            recv,
            deadline: self.deadline,
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

struct Pending {
    observer: Journal,
    recv: mpsc::Receiver<(Result<CheckSlot>, Journal)>,
    deadline: Instant,
}

impl Pending {
    fn result(self) -> (Result<CheckSlot>, Journal) {
        self.recv
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .expect("check-slot admission did not finish before the deadline")
    }

    fn acquired(self, machine_slot: usize) -> CheckSlot {
        let (result, journal) = self.result();
        let guard = result.unwrap();
        let event = journal.last(ACQUIRED, STEP, 1).unwrap();
        if machine_slot == 1 {
            assert!(event.get("slot").is_none());
        } else {
            assert_eq!(event["slot"], json!(machine_slot));
        }
        guard
    }

    fn rejected(self, message: &str) {
        let (result, journal) = self.result();
        let Err(error) = result else {
            panic!("check-slot admission unexpectedly succeeded");
        };
        assert!(error.to_string().contains(message), "{error}");
        assert!(journal.last(ACQUIRED, STEP, 1).is_none());
        assert!(journal.last(WAITING, STEP, 1).is_none());
    }

    fn waiting(&self) -> Value {
        loop {
            let event = self
                .observer
                .snapshot()
                .unwrap()
                .into_iter()
                .find(|event| event["kind"] == WAITING);
            assert!(matches!(
                self.recv.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            if let Some(event) = event {
                return event;
            }
            assert!(Instant::now() < self.deadline, "no durable wait event");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn exact_lane_can_skip_free_lower_lanes_and_unrestricted_uses_them() {
    let f = Fixture::new();
    let three = f
        .start("three", &f.selected, Request::new("3", Some(3)))
        .acquired(3);
    let paths = f.paths();
    let slug = paths.cache.file_name().unwrap();
    let home = std::path::absolute(&f.home).unwrap();
    assert_eq!(
        three.workspace_dirs().unwrap(),
        (
            home.join("flow-checks-slots/3")
                .join(slug)
                .join("workspace"),
            home.join("flow-cache-slots/3").join(slug),
        )
    );
    assert_eq!(
        fs::read(f.selected.join("check-slot-3.json")).unwrap(),
        fs::read(f.home.join("locks/check-slot-3.json")).unwrap()
    );

    let one = f
        .start("one", &f.selected.join("."), Request::new("3", None))
        .acquired(1);
    let _two = f
        .start("two", &f.selected, Request::new("3", None))
        .acquired(2);
    assert_eq!(
        one.workspace_dirs().unwrap(),
        (paths.check_root().join(slug), paths.cache.clone())
    );
}

#[test]
fn unavailable_exact_lanes_do_not_open_admission() {
    let f = Fixture::new();
    for (id, request) in [
        ("zero", Request::new("8", Some(0))),
        ("nine", Request::new("8", Some(9))),
        ("above-count", Request::new("2", Some(3))),
        ("count-one", Request::new("1", Some(2))),
        (
            "nested",
            Request {
                nested: true,
                ..Request::new("3", Some(2))
            },
        ),
        (
            "shared",
            Request {
                per_slot: false,
                ..Request::new("3", Some(2))
            },
        ),
    ] {
        f.start(id, &f.selected, request).rejected(UNAVAILABLE);
        assert!(!f.selected.exists());
    }
}

#[test]
fn busy_exact_lane_waits_without_taking_a_free_lane() {
    let f = Fixture::new();
    let exact = Request::new("2", Some(2));
    let holder = f.start("holder", &f.selected, exact).acquired(2);
    let waiter = f.start("waiter", &f.selected, exact);
    let wait = waiter.waiting();
    assert_eq!(wait["holder"], "holder");
    assert_eq!(wait["step"], "verify (held by holder)");
    assert_eq!(wait["checkStep"], STEP);
    assert!(!f.selected.join("check-slot.json").exists());

    drop(holder);
    let _next = waiter.acquired(2);
}

#[test]
fn live_home_mirror_refuses_an_observed_mismatch_even_at_count_one() {
    let f = Fixture::new();
    let holder = f
        .start("holder", &f.selected, Request::new("3", Some(3)))
        .acquired(3);
    let mirror = f.home.join("locks/check-slot-3.json");
    let receipt = fs::read(&mirror).unwrap();
    let one = Request::new("1", Some(1));

    f.start("mismatch", &f.alternate, one).rejected(MISMATCH);
    assert_eq!(fs::read(&mirror).unwrap(), receipt);
    assert_eq!(
        fs::read(f.selected.join("check-slot-3.json")).unwrap(),
        receipt
    );
    assert!(!f.alternate.join("check-slot.json").exists());

    drop(holder);
    fs::write(&mirror, &receipt).unwrap();
    let _next = f.start("after-release", &f.alternate, one).acquired(1);
}

#[test]
fn a_live_receipt_for_another_home_is_not_a_mismatch() {
    let f = Fixture::new();
    let other = Fixture::new();
    let _holder = f
        .start("holder", &f.selected, Request::new("2", Some(2)))
        .acquired(2);
    let _next = other
        .start("other-home", &f.selected, Request::new("2", Some(1)))
        .acquired(1);
}

#[test]
fn shared_exact_legacy_can_use_machine_slot_two_and_nested_stays_private() {
    let f = Fixture::new();
    let shared = Request {
        per_slot: false,
        ..Request::new("2", Some(1))
    };
    let other_repo = f.root.join("other-repo");
    fs::create_dir(&other_repo).unwrap();
    let _one = f
        .start_for("other-repo", &other_repo, &f.selected, shared)
        .acquired(1);
    let two = f.start("shared", &f.selected, shared).acquired(2);
    let paths = f.paths();
    let slug = paths.cache.file_name().unwrap();
    let legacy = (paths.check_root().join(slug), paths.cache.clone());
    assert_eq!(two.workspace_dirs().unwrap(), legacy);
    assert!(!f.home.join("locks/check-slot-2.lock").exists());

    let nested = Request {
        nested: true,
        ..Request::new("2", Some(1))
    };
    let child = f.start("child", &f.alternate, nested).acquired(1);
    assert_eq!(child.workspace_dirs().unwrap(), legacy);
}
