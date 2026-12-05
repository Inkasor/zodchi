use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{self, File},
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
const WAITING: &str = "waiting for the check slot";
const ACQUIRED: &str = "check slot acquired";
const POLL: Duration = Duration::from_millis(10);

enum Request {
    Shared(&'static str),
    PerSlot(&'static str, Option<usize>),
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    deadline: Instant,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-fifo").unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        Arc::new(Self {
            root,
            home,
            deadline: Instant::now() + Duration::from_secs(60),
        })
    }

    fn start(
        self: &Arc<Self>,
        id: &str,
        repo: &str,
        dirs: &[PathBuf],
        request: Request,
    ) -> Pending {
        let repo = self.root.join(repo);
        fs::create_dir_all(&repo).unwrap();
        let paths = ProjectPaths::from_top(&self.home, repo.to_str().unwrap()).unwrap();
        let mut journal = Journal::create(&self.home, id, &json!({ "repo": repo })).unwrap();
        let (observer, _) = Journal::open(&self.home, id).unwrap();
        let dirs = dirs.to_vec();
        let fixture = Arc::clone(self);
        let (send, recv) = mpsc::channel();
        let _worker = thread::spawn(move || {
            let result = match request {
                Request::Shared(count) => CheckSlot::acquire_in(
                    &fixture.home,
                    &mut journal,
                    STEP,
                    1,
                    &dirs,
                    false,
                    Some(OsStr::new(count)),
                ),
                Request::PerSlot(count, lane) => CheckSlot::acquire_production_in_for(
                    &fixture.home,
                    &mut journal,
                    STEP,
                    1,
                    &dirs,
                    false,
                    Some(OsStr::new(count)),
                    &paths,
                    lane,
                    true,
                ),
            };
            let _ = send.send(result.map(|slot| (slot, journal)));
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
    recv: mpsc::Receiver<Result<(CheckSlot, Journal)>>,
    deadline: Instant,
}

impl Pending {
    fn assert_pending(&self) {
        assert!(matches!(
            self.recv.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    fn waiting(&self) -> Value {
        loop {
            self.assert_pending();
            if let Some(event) = self
                .observer
                .snapshot()
                .unwrap()
                .into_iter()
                .find(|event| event["kind"] == WAITING)
            {
                return event;
            }
            assert!(Instant::now() < self.deadline, "no durable wait event");
            thread::sleep(POLL);
        }
    }

    fn acquired(self, number: usize) -> CheckSlot {
        let (slot, journal) = self
            .recv
            .recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            .expect("check-slot admission did not finish before the deadline")
            .unwrap();
        let event = journal.last(ACQUIRED, STEP, 1).unwrap();
        if number == 1 {
            assert!(event.get("slot").is_none());
        } else {
            assert_eq!(event["slot"], json!(number));
        }
        assert!(
            journal
                .events()
                .iter()
                .filter(|e| e["kind"] == WAITING)
                .count()
                <= 1
        );
        slot
    }
}

fn queue_dir(anchor: &Path) -> PathBuf {
    let mut queues = fs::read_dir(anchor)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("check-slot-queue-v1-"))
        });
    let queue = queues.next().expect("missing numbered queue");
    assert!(queue.is_dir());
    assert!(queues.next().is_none());
    queue
}

fn last_ticket(queue: &Path) -> u64 {
    let bytes = fs::read(queue.join("last-ticket.json")).unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn ticket_path(queue: &Path, number: u64) -> PathBuf {
    queue.join(format!("ticket-{number:020}.lock"))
}

fn new_locked_file(path: &Path) -> File {
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    file.try_lock().unwrap();
    file
}

// Reuse a retired number only in the fixture, with nobody polling yet. This models
// an older enrolled waiter that is not scheduled to run, without a thread race.
fn parked_ticket(queue: &Path, number: u64, need: Value) -> File {
    let path = ticket_path(queue, number);
    let lock = new_locked_file(&path);
    fs::write(
        path.with_extension("json"),
        serde_json::to_vec(&need).unwrap(),
    )
    .unwrap();
    lock
}

fn assert_wait(event: &Value, holder: Option<&str>) {
    assert_eq!(event["kind"], WAITING);
    assert_eq!(event["checkStep"], STEP);
    assert_eq!(event["attempt"], 1);
    let display = holder.map_or_else(|| STEP.to_string(), |id| format!("{STEP} (held by {id})"));
    assert_eq!(event["step"], json!(display));
    assert_eq!(event.get("holder"), Some(&json!(holder)));
    if holder.is_none() {
        assert_eq!(event.get("holderHome"), Some(&Value::Null));
    }
    for key in event.as_object().unwrap().keys() {
        let key = key.to_ascii_lowercase();
        assert!(!key.contains("ticket"));
        assert!(!key.contains("position"));
        assert!(!key.contains("queue"));
    }
}

#[test]
fn busy_exact_lane_does_not_hold_back_a_disjoint_lane() {
    let f = Fixture::new();
    let a = f.root.join("a-selected");
    let b = f.root.join("b-selected");
    let dirs = [a.clone(), b.clone()];
    let exact_two = || Request::PerSlot("3", Some(2));
    let holder = f.start("holder", "repo", &dirs, exact_two()).acquired(2);
    let queue = queue_dir(&a);

    let head = f.start("head", "repo", &[b, a.join(".")], exact_two());
    let wait = head.waiting();
    assert_wait(&wait, Some("holder"));
    let home = std::path::absolute(&f.home).unwrap();
    assert_eq!(wait["holderHome"], json!(home.display().to_string()));
    assert!(ticket_path(&queue, 2).is_file());

    let tail = f.start("tail", "repo", &dirs, Request::PerSlot("3", Some(3)));
    let _tail = tail.acquired(3);
    head.assert_pending();
    drop(holder);

    let _head = head.acquired(2);
}

#[test]
fn younger_uses_an_unclaimed_lane_but_yields_the_older_waiters_free_lane() {
    let f = Fixture::new();
    let dir = f.root.join("a-selected");
    let dirs = std::slice::from_ref(&dir);
    let _three = f
        .start("three", "repo", dirs, Request::PerSlot("3", Some(3)))
        .acquired(3);
    let queue = queue_dir(&dir);
    assert_eq!(last_ticket(&queue), 1);

    let path = ticket_path(&queue, 1);
    let need = json!({ "lanes": 2, "perSlot": true, "repoSlug": "older-0123456789ab" });
    let live = parked_ticket(&queue, 1, need);
    let _one = f
        .start("one", "repo", dirs, Request::PerSlot("3", None))
        .acquired(1);

    let waiter = f.start("two", "repo", dirs, Request::PerSlot("3", Some(2)));
    assert_wait(&waiter.waiting(), None);
    assert!(path.is_file());
    assert!(ticket_path(&queue, 3).is_file());
    assert!(!dir.join("check-slot-2.json").exists());

    drop(live);
    drop(waiter.acquired(2));
    assert!(!path.exists());
    assert!(!path.with_extension("json").exists());
    assert!(!ticket_path(&queue, 3).exists());
    assert_eq!(last_ticket(&queue), 3);

    let _later = f
        .start("later", "repo", dirs, Request::PerSlot("3", Some(2)))
        .acquired(2);
    assert_eq!(last_ticket(&queue), 4);
    assert!(!ticket_path(&queue, 4).exists());
}

#[test]
fn shared_waiter_reserves_a_lane_only_after_its_repository_conflict_clears() {
    let f = Fixture::new();
    let dir = f.root.join("a-selected");
    let dirs = std::slice::from_ref(&dir);
    let alpha = f
        .start("alpha", "repo-a", dirs, Request::Shared("2"))
        .acquired(1);
    let queue = queue_dir(&dir);
    let receipt = fs::read(dir.join("check-slot.json")).unwrap();
    let owner: Value = serde_json::from_slice(&receipt).unwrap();
    let need = json!({ "lanes": 3, "perSlot": false, "repoSlug": owner["repoSlug"] });
    let live = parked_ticket(&queue, 1, need);

    let _beta = f
        .start("beta", "repo-b", dirs, Request::Shared("2"))
        .acquired(2);
    assert!(ticket_path(&queue, 1).is_file());
    drop(alpha);

    let later = f.start("later-alpha", "repo-a", dirs, Request::Shared("2"));
    assert_wait(&later.waiting(), None);
    assert!(ticket_path(&queue, 3).is_file());
    assert!(!dir.join("check-slot.json").exists());

    drop(live);
    let _next = later.acquired(1);
    assert!(!ticket_path(&queue, 1).exists());
    assert_eq!(last_ticket(&queue), 3);
}

#[test]
fn overlapping_gate_sets_do_not_share_tickets_even_at_count_one() {
    let f = Fixture::new();
    let anchor = f.root.join("a-selected");
    let first = [anchor.clone(), f.root.join("b-selected")];
    let second = [anchor.clone(), f.root.join("c-selected")];
    let exact_one = || Request::PerSlot("1", Some(1));
    drop(f.start("seed", "repo", &first, exact_one()).acquired(1));
    let queue = queue_dir(&anchor);

    let need = json!({ "lanes": 1, "perSlot": true, "repoSlug": "older-0123456789ab" });
    let _live = parked_ticket(&queue, 1, need);
    let _other = f.start("other", "repo", &second, exact_one()).acquired(1);
    assert!(ticket_path(&queue, 1).is_file());
    assert_eq!(last_ticket(&queue), 1);
}

#[test]
fn a_blocked_lane_does_not_name_an_unverified_holder() {
    let f = Fixture::new();
    let dir = f.root.join("a-selected");
    fs::create_dir(&dir).unwrap();
    let busy = new_locked_file(&dir.join("check-slot-2.lock"));
    let receipt = json!({
        "runId": "unverified",
        "pid": std::process::id(),
        "start": "not-a-process-start",
        "child": null,
    });
    fs::write(
        dir.join("check-slot-2.json"),
        serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();

    let waiter = f.start("waiter", "repo", &[dir], Request::PerSlot("3", Some(2)));
    assert_wait(&waiter.waiting(), None);
    drop(busy);

    let _slot = waiter.acquired(2);
}
