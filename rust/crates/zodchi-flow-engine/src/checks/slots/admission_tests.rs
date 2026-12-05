use super::{canonical_slot_dirs, gate, queue, CheckSlot, CheckWorkspace, Journal};
use serde_json::{json, Value};
use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    fs,
    path::PathBuf,
    sync::{
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use zodchi_core::util::Result;

const STEP: &str = "verify";
const SLUG: &str = "alpha-0123456789ab";
const BETA: &str = "beta-0123456789ab";
const GAMMA: &str = "gamma-0123456789ab";
const WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(10);
const OLDER_ROWS: usize = 12;
const PROBE_BUDGET: usize = 32;

type Retry = Box<dyn FnOnce() + Send>;
type Acquisition = Result<(CheckSlot, Journal)>;

thread_local! {
    static RETRY: RefCell<Option<Retry>> = const { RefCell::new(None) };
    static PROBES: Cell<Option<usize>> = const { Cell::new(None) };
}

pub(super) fn at_retry() {
    let retry = RETRY.with(|retry| retry.borrow_mut().take());
    if let Some(retry) = retry {
        retry();
    }
}

pub(super) fn note_lane_open() {
    PROBES.with(|probes| {
        if let Some(previous) = probes.get() {
            let actual = previous + 1;
            assert!(
                actual <= PROBE_BUDGET,
                "operation=lane lock open, older rows={OLDER_ROWS}, actual={actual}, budget={PROBE_BUDGET}"
            );
            probes.set(Some(actual));
        }
    });
}

#[derive(Clone, Copy)]
struct Request {
    count: &'static str,
    workspace: CheckWorkspace<'static>,
    lane: Option<usize>,
    detailed: bool,
}

impl Request {
    fn shared(count: &'static str, repo: Option<&'static str>) -> Self {
        Self {
            count,
            workspace: CheckWorkspace::Shared(repo),
            lane: None,
            detailed: true,
        }
    }

    fn isolated(count: &'static str, lane: usize) -> Self {
        Self {
            count,
            workspace: CheckWorkspace::PerSlot(SLUG),
            lane: Some(lane),
            detailed: true,
        }
    }
}

struct Fixture {
    root: PathBuf,
    homes: [PathBuf; 2],
    dirs: Vec<PathBuf>,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = crate::checks::temp_dir("integration", "scheduled-check-slots").unwrap();
        let homes = [root.join("home-a"), root.join("home-b")];
        for home in &homes {
            fs::create_dir(home).unwrap();
        }
        let dirs = canonical_slot_dirs(&[root.join("slot-dir")]).unwrap();
        Arc::new(Self { root, homes, dirs })
    }

    fn start(self: &Arc<Self>, home: usize, id: &str, request: Request) -> Pending {
        self.launch(home, id, request, None, false)
    }

    fn parked(self: &Arc<Self>, home: usize, id: &str, request: Request) -> (Pending, Sender<()>) {
        let (resume, paused) = mpsc::channel();
        let hook = Box::new(move || {
            paused.recv_timeout(WAIT).unwrap();
        });
        (self.launch(home, id, request, Some(hook), false), resume)
    }

    fn launch(
        self: &Arc<Self>,
        home: usize,
        id: &str,
        request: Request,
        hook: Option<Retry>,
        measure: bool,
    ) -> Pending {
        let mut journal = Journal::create(&self.homes[home], id, &json!({})).unwrap();
        let (observer, _) = Journal::open(&self.homes[home], id).unwrap();
        let (send, result) = mpsc::channel();
        let fixture = Arc::clone(self);
        thread::spawn(move || {
            RETRY.with(|retry| *retry.borrow_mut() = hook);
            PROBES.with(|probes| probes.set(measure.then_some(0)));
            let acquired = CheckSlot::acquire_scheduled_in_for(
                &fixture.homes[home],
                &mut journal,
                STEP,
                1,
                (&fixture.dirs, false, Some(OsStr::new(request.count))),
                request.workspace,
                request.lane,
                request.detailed,
            );
            let _ = send.send(acquired.map(|slot| (slot, journal)));
        });
        Pending { observer, result }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        crate::checks::remove(&self.root);
    }
}

struct Pending {
    observer: Journal,
    result: Receiver<Acquisition>,
}

impl Pending {
    fn wait_row(&self) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Some(row) = self
                .observer
                .snapshot()
                .unwrap()
                .into_iter()
                .find(|row| row["kind"] == "waiting for the check slot")
            {
                assert!(matches!(self.result.try_recv(), Err(TryRecvError::Empty)));
                return row;
            }
            match self.result.try_recv() {
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => panic!("check-slot worker failed"),
                Ok(_) => panic!("acquired instead of waiting"),
            }
            assert!(Instant::now() < deadline, "no durable wait row");
            thread::sleep(POLL);
        }
    }

    fn acquired(self, lane: usize) -> (CheckSlot, Journal) {
        let (slot, journal) = self
            .result
            .recv_timeout(WAIT)
            .expect("check-slot worker did not return")
            .unwrap();
        let row = journal.last("check slot acquired", STEP, 1).unwrap();
        if lane == 1 {
            assert!(row.get("slot").is_none());
        } else {
            assert_eq!(row["slot"], json!(lane));
        }
        (slot, journal)
    }
}

fn assert_wait(row: &Value, holder: &str, reason: &str, held: usize, count: usize) {
    assert_eq!(row["holder"], holder);
    assert_eq!(row["step"], format!("{STEP} (held by {holder})"));
    assert_eq!(row["checkStep"], STEP);
    assert_eq!(row["attempt"], 1);
    assert_eq!(row["reason"], reason);
    assert_eq!(row["lanesHeld"], json!(held));
    assert_eq!(row["laneCount"], json!(count));
}

#[test]
fn an_isolated_lane_and_lane_one_for_the_same_repository_run_in_both_orders() {
    for isolated_first in [false, true] {
        let fixture = Fixture::new();
        let one = Request::shared("1", Some(SLUG));
        let eight = Request::isolated("8", 2);
        let (first, first_lane, second, second_lane) = if isolated_first {
            (eight, 2, one, 1)
        } else {
            (one, 1, eight, 2)
        };
        let (first_slot, first_journal) = fixture.start(0, "first", first).acquired(first_lane);
        let (second_slot, second_journal) =
            fixture.start(0, "second", second).acquired(second_lane);
        assert_eq!(first_journal.events().len(), 1);
        assert_eq!(second_journal.events().len(), 1);
        let (one_slot, isolated_slot) = if isolated_first {
            (&second_slot, &first_slot)
        } else {
            (&first_slot, &second_slot)
        };
        let home = std::path::absolute(&fixture.homes[0]).unwrap();
        assert_eq!(
            one_slot.workspace_dirs().unwrap(),
            (
                home.join("flow-checks").join(SLUG),
                home.join("flow-cache").join(SLUG)
            )
        );
        assert_eq!(
            isolated_slot.workspace_dirs().unwrap(),
            (
                home.join("flow-checks-slots")
                    .join("2")
                    .join(SLUG)
                    .join("workspace"),
                home.join("flow-cache-slots").join("2").join(SLUG)
            )
        );
    }
}

#[test]
fn a_shared_alias_does_not_reserve_a_lane_for_an_ineligible_ticket() {
    let fixture = Fixture::new();
    let (seed, _) = fixture
        .start(0, "seed", Request::shared("1", Some(BETA)))
        .acquired(1);
    let (holder, _) = fixture
        .start(0, "shared-two", Request::shared("2", Some(SLUG)))
        .acquired(2);
    drop(seed);

    let older = fixture.start(0, "alias", Request::shared("1", Some(SLUG)));
    assert_wait(
        &older.wait_row(),
        "shared-two",
        "same repository on a shared workspace",
        0,
        1,
    );
    let (other, journal) = fixture
        .start(0, "unrelated", Request::shared("1", Some(GAMMA)))
        .acquired(1);
    assert_eq!(journal.events().len(), 1);
    drop(other);
    drop(holder);
    let (_older, _) = older.acquired(1);
}

#[test]
fn one_older_ticket_reserves_one_lane_across_homes() {
    let fixture = Fixture::new();
    let (one, _) = fixture
        .start(0, "one", Request::shared("1", Some(BETA)))
        .acquired(1);
    let (two, _) = fixture
        .start(0, "two", Request::shared("2", Some(GAMMA)))
        .acquired(2);
    let (older, resume) = fixture.parked(1, "older", Request::shared("2", Some(SLUG)));
    assert_wait(&older.wait_row(), "one", "all lanes busy", 2, 2);
    drop(one);
    drop(two);

    let lane_one = fixture.start(0, "lane-one", Request::shared("1", Some(GAMMA)));
    let queued = lane_one.wait_row();
    assert_wait(&queued, "older", "older waiter first", 0, 1);
    assert_eq!(
        queued["holderHome"],
        fixture.homes[1]
            .canonicalize()
            .unwrap()
            .display()
            .to_string()
    );
    let (lane_two, journal) = fixture
        .start(0, "lane-two", Request::isolated("8", 2))
        .acquired(2);
    assert_eq!(journal.events().len(), 1);

    resume.send(()).unwrap();
    let (older, _) = older.acquired(1);
    drop(older);
    let (_lane_one, _) = lane_one.acquired(1);
    drop(lane_two);
}

#[test]
fn an_older_waiters_own_busy_legacy_mirror_does_not_reserve_lane_one() {
    let fixture = Fixture::new();
    let mut journal = Journal::create(&fixture.homes[1], "old-build", &json!({})).unwrap();
    let legacy = CheckSlot::acquire_in_for(
        &fixture.homes[1],
        &mut journal,
        STEP,
        1,
        &[fixture.root.join("other-selector")],
        false,
        Some(OsStr::new("1")),
        CheckWorkspace::Shared(Some(BETA)),
    )
    .unwrap();
    let (seed, _) = fixture
        .start(0, "seed", Request::shared("1", Some(SLUG)))
        .acquired(1);
    let (older, resume) = fixture.parked(1, "older", Request::shared("1", Some(GAMMA)));
    assert_wait(&older.wait_row(), "seed", "all lanes busy", 1, 1);
    drop(seed);

    let (younger, journal) = fixture
        .start(0, "younger", Request::shared("1", Some(SLUG)))
        .acquired(1);
    assert_eq!(journal.events().len(), 1);
    drop(younger);
    drop(legacy);

    resume.send(()).unwrap();
    let (_older, _) = older.acquired(1);
}

#[test]
fn unknown_workspace_stays_a_wildcard_in_both_directions() {
    let fixture = Fixture::new();
    let (isolated, _) = fixture
        .start(0, "isolated", Request::isolated("8", 2))
        .acquired(2);
    let unknown = fixture.start(0, "unknown", Request::shared("8", None));
    assert_wait(
        &unknown.wait_row(),
        "isolated",
        "check workspace ownership unknown",
        0,
        1,
    );
    drop(isolated);
    let (unknown, _) = unknown.acquired(1);

    let known = fixture.start(0, "known", Request::isolated("8", 2));
    assert_wait(
        &known.wait_row(),
        "unknown",
        "check workspace ownership unknown",
        0,
        1,
    );
    drop(unknown);
    let (_known, _) = known.acquired(2);
}

#[test]
fn compatibility_wait_keeps_the_old_row_shape() {
    let fixture = Fixture::new();
    let (holder, _) = fixture
        .start(0, "holder", Request::shared("1", Some(BETA)))
        .acquired(1);
    let waiter = fixture.start(
        0,
        "waiter",
        Request {
            detailed: false,
            ..Request::shared("1", Some(GAMMA))
        },
    );
    let mut row = waiter.wait_row();
    let fields = row.as_object_mut().unwrap();
    assert!(fields.remove("at").is_some());
    assert!(fields.remove("seq").is_some());
    assert_eq!(
        row,
        json!({
            "kind": "waiting for the check slot",
            "step": "verify (held by holder)",
            "checkStep": STEP,
            "attempt": 1,
            "holder": "holder",
            "holderHome": std::path::absolute(&fixture.homes[0]).unwrap().display().to_string()
        })
    );
    drop(holder);
    let (_slot, journal) = waiter.acquired(1);
    assert_eq!(journal.events().len(), 2);
}

#[test]
fn one_admission_pass_does_not_open_lane_locks_per_older_ticket() {
    let fixture = Fixture::new();
    let mut holders = Vec::new();
    for (index, slug) in [
        "a-0123456789ab",
        "b-0123456789ab",
        "c-0123456789ab",
        "d-0123456789ab",
        "e-0123456789ab",
        "f-0123456789ab",
        "g-0123456789ab",
        "h-0123456789ab",
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("held-{index}");
        let (slot, _) = fixture
            .start(0, &id, Request::shared("8", Some(slug)))
            .acquired(index + 1);
        holders.push(slot);
    }
    drop(holders.remove(0));

    let admission = gate(&fixture.dirs[0], "check-slot-admission.lock").unwrap();
    admission.try_lock_shared().unwrap();
    let repository = gate(&fixture.dirs[0], "check-slot-repository.lock").unwrap();
    repository.try_lock().unwrap();
    let queue = queue::Queue::for_selection(&fixture.dirs).unwrap();
    let home = fixture.homes[0].canonicalize().unwrap();
    let mut tickets = Vec::new();
    for index in 0..OLDER_ROWS {
        let id = format!("queued-{index}");
        let need = queue::Need::new(CheckWorkspace::Shared(Some(SLUG)), u8::MAX)
            .with_waiter(&home, &id)
            .unwrap();
        let mut ticket = None;
        assert_eq!(queue.older(&mut ticket, &need).unwrap().len(), index);
        tickets.push(ticket.unwrap());
    }
    drop(repository);
    drop(admission);

    let (resume, paused) = mpsc::channel();
    let hook = Box::new(move || {
        PROBES.with(|probes| {
            assert!(probes.take().unwrap() > 0, "lane opens were not counted");
        });
        paused.recv_timeout(WAIT).unwrap();
    });
    let last = fixture.launch(
        0,
        "last",
        Request::shared("8", Some(GAMMA)),
        Some(hook),
        true,
    );
    assert_wait(&last.wait_row(), "queued-0", "older waiter first", 7, 8);
    drop(tickets);
    resume.send(()).unwrap();
    let (_last, _) = last.acquired(1);
}
