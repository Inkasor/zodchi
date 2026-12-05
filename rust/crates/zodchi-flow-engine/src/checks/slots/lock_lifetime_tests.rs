use super::{
    canonical_slot_dirs, gate, open_numbered_slot, queue, write_json_atomic, CheckSlot,
    CheckWorkspace, Journal, SlotFiles,
};
use crate::checks;
use serde_json::{json, Value};
use std::{
    cell::RefCell, ffi::OsStr, fs, fs::File, path::PathBuf, sync::mpsc, thread, time::Duration,
};

const STEP: &str = "verify";
const ATTEMPT: u32 = 1;

type Retry = Box<dyn FnOnce(bool, bool)>;

thread_local! {
    static RETRY: RefCell<Option<Retry>> = const { RefCell::new(None) };
    #[cfg(unix)]
    static RETENTION: RefCell<Option<Retention>> = const { RefCell::new(None) };
}

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::checks) enum Cut {
    PartialCandidate,
    OtherSlotProbe,
}

#[cfg(unix)]
struct Retention {
    cut: Cut,
    fired: bool,
    duplicate: Option<File>,
}

#[cfg(unix)]
pub(in crate::checks) fn retain_at(cut: Cut, lock: &File) {
    RETENTION.with(|retention| {
        if let Some(state) = retention.borrow_mut().as_mut() {
            if state.cut == cut && !state.fired {
                state.duplicate = Some(lock.try_clone().unwrap());
                state.fired = true;
            }
        }
    });
}

pub(super) fn before_retry(blocked: bool, yielded: bool) {
    #[cfg(unix)]
    RETENTION.with(|retention| {
        if let Some(state) = retention.borrow_mut().as_mut() {
            drop(state.duplicate.take());
        }
    });

    if let Some(retry) = RETRY.with(|retry| retry.borrow_mut().take()) {
        retry(blocked, yielded);
    }
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    dirs: Vec<PathBuf>,
    legacy: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "slot-lock-lifetime").unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        let dirs = canonical_slot_dirs(&[root.join("slot-dir")]).unwrap();
        let legacy = canonical_slot_dirs(&[home.join("locks")])
            .unwrap()
            .pop()
            .unwrap();
        Self {
            root,
            home,
            dirs,
            legacy,
        }
    }

    fn journal(&self, id: &str) -> Journal {
        Journal::create(&self.home, id, &json!({})).unwrap()
    }

    fn acquire(&self, journal: &mut Journal, repo: &str, count: &str) -> CheckSlot {
        CheckSlot::acquire_in_for(
            &self.home,
            journal,
            STEP,
            ATTEMPT,
            &self.dirs,
            false,
            Some(OsStr::new(count)),
            CheckWorkspace::Shared(Some(repo)),
        )
        .unwrap()
    }

    fn legacy_holder(&self) -> SlotFiles {
        let mut journal = self.journal("legacy");
        let seed = self.acquire(&mut journal, "alpha", "1");
        let path = self.dirs[0].join("check-slot.json");
        let owner: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        drop(seed);

        let files = open_numbered_slot(&self.legacy, 1).unwrap();
        files.lock.try_lock().unwrap();
        write_json_atomic(&files.receipt, &owner).unwrap();
        files
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn bounded(run: impl FnOnce() + Send + 'static) {
    let (send, recv) = mpsc::channel();
    let worker = thread::spawn(move || {
        run();
        let _ = send.send(());
    });
    match recv.recv_timeout(Duration::from_secs(5)) {
        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => worker.join().unwrap(),
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("check-slot experiment did not complete"),
    }
}

fn release(lock: File) {
    #[cfg(unix)]
    lock.unlock().unwrap();
    drop(lock);
}

fn rows(journal: &Journal) -> Vec<Value> {
    journal
        .snapshot()
        .unwrap()
        .into_iter()
        .map(|mut row| {
            let fields = row.as_object_mut().unwrap();
            assert!(fields.remove("at").is_some());
            assert!(fields.remove("seq").is_some());
            row
        })
        .collect()
}

fn wait_row() -> Value {
    json!({
        "kind": "waiting for the check slot",
        "step": STEP,
        "checkStep": STEP,
        "attempt": ATTEMPT,
        "holder": null,
        "holderHome": null
    })
}

fn acquired_row() -> Value {
    json!({"kind": "check slot acquired", "step": STEP, "attempt": ATTEMPT, "slot": 2})
}

fn wait_then_acquire(fixture: &Fixture, reason: (bool, bool), release: impl FnOnce() + 'static) {
    let mut journal = fixture.journal("next");
    let (observer, _) = Journal::open(&fixture.home, "next").unwrap();
    RETRY.with(|retry| {
        assert!(retry.borrow().is_none());
        *retry.borrow_mut() = Some(Box::new(move |blocked, yielded| {
            assert_eq!((blocked, yielded), reason);
            assert_eq!(rows(&observer), vec![wait_row()]);
            release();
        }));
    });

    let _slot = fixture.acquire(&mut journal, "beta", "2");
    assert_eq!(rows(&journal), vec![wait_row(), acquired_row()]);
    RETRY.with(|retry| assert!(retry.borrow().is_none()));
}

#[cfg(unix)]
fn assert_no_wait_with_duplicate(cut: Cut) {
    bounded(move || {
        let fixture = Fixture::new();
        let legacy = fixture.legacy_holder();
        RETENTION.with(|retention| {
            *retention.borrow_mut() = Some(Retention {
                cut,
                fired: false,
                duplicate: None,
            });
        });

        let mut journal = fixture.journal("next");
        let _slot = fixture.acquire(&mut journal, "beta", "2");
        assert_eq!(rows(&journal), vec![acquired_row()]);
        let duplicate = RETENTION.with(|retention| {
            let state = retention.borrow_mut().take().unwrap();
            assert!(state.fired, "the intended lock was not duplicated");
            state
                .duplicate
                .expect("the duplicate closed before admission")
        });
        let probe = open_numbered_slot(&fixture.dirs[0], 1).unwrap();
        probe.lock.try_lock().unwrap();
        release(probe.lock);
        drop(duplicate);
        release(legacy.lock);
    });
}

#[cfg(unix)]
#[test]
fn partial_candidate_releases_its_lock_even_with_a_duplicate() {
    assert_no_wait_with_duplicate(Cut::PartialCandidate);
}

#[cfg(unix)]
#[test]
fn preliminary_scan_releases_its_lock_even_with_a_duplicate() {
    assert_no_wait_with_duplicate(Cut::OtherSlotProbe);
}

#[test]
fn an_eligible_older_ticket_still_causes_a_durable_anonymous_wait() {
    bounded(|| {
        let fixture = Fixture::new();
        let legacy = fixture.legacy_holder();
        let admission = gate(&fixture.dirs[0], "check-slot-admission.lock").unwrap();
        admission.try_lock_shared().unwrap();
        let repository = gate(&fixture.dirs[0], "check-slot-repository.lock").unwrap();
        repository.try_lock().unwrap();

        let queue = queue::Queue::for_dirs(&fixture.dirs, Some(&fixture.legacy)).unwrap();
        let need = queue::Need::new(CheckWorkspace::Shared(Some("gamma")), 0b10);
        let mut older = None;
        assert!(queue.older(&mut older, &need).unwrap().is_empty());
        let older = older.unwrap();
        release(repository);
        release(admission);

        wait_then_acquire(&fixture, (false, true), move || drop(older));
        release(legacy.lock);
    });
}

#[test]
fn a_busy_lock_without_a_receipt_still_causes_a_durable_anonymous_wait() {
    bounded(|| {
        let fixture = Fixture::new();
        let legacy = fixture.legacy_holder();
        let busy = open_numbered_slot(&fixture.dirs[0], 1).unwrap();
        assert!(!busy.receipt.exists());
        busy.lock.try_lock().unwrap();

        wait_then_acquire(&fixture, (false, false), move || release(busy.lock));
        release(legacy.lock);
    });
}

#[test]
fn an_exclusive_admission_gate_still_causes_a_durable_anonymous_wait() {
    bounded(|| {
        let fixture = Fixture::new();
        let legacy = fixture.legacy_holder();
        let admission = gate(&fixture.dirs[0], "check-slot-admission.lock").unwrap();
        admission.try_lock().unwrap();

        wait_then_acquire(&fixture, (true, false), move || release(admission));
        release(legacy.lock);
    });
}
