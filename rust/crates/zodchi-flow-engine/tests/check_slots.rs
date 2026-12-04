use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs::{self, File, TryLockError},
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};
use zodchi_core::util::Result;
use zodchi_flow_engine::{
    checks::{self, CheckSlot, Phase},
    journal::Journal,
};

const STEP: &str = "verify";
const LIMIT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(25);
const ORPHAN_HELPER: &str = "ZODCHI_TEST_NUMBERED_SLOT_ORPHAN_HELPER";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    dirs: [PathBuf; 1],
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slots").unwrap();
        let home = root.join("home");
        let dir = root.join("slot-dir");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&dir).unwrap();
        Arc::new(Self {
            root,
            home,
            dirs: [dir],
        })
    }

    fn start(self: &Arc<Self>, id: &str, repo: Option<&str>, setting: Option<&str>) -> Pending {
        let run = match repo {
            Some(name) => {
                let path = self.root.join("repos").join(name);
                fs::create_dir_all(&path).unwrap();
                json!({ "repo": path.to_str().unwrap() })
            }
            None => json!({}),
        };
        let mut journal = Journal::create(&self.home, id, &run).unwrap();
        let (observer, _) = Journal::open(&self.home, id).unwrap();
        let (send, recv) = mpsc::channel();
        let fixture = Arc::clone(self);
        let setting = setting.map(str::to_owned);
        let _worker = thread::spawn(move || {
            let result = CheckSlot::acquire_in(
                &fixture.home,
                &mut journal,
                STEP,
                1,
                &fixture.dirs,
                false,
                setting.as_deref().map(OsStr::new),
            );
            let _ = send.send(result.map(|slot| (slot, journal)));
        });
        Pending { observer, recv }
    }

    fn slot_path(&self, number: u64, extension: &str) -> PathBuf {
        let stem = if number == 1 {
            "check-slot".to_owned()
        } else {
            format!("check-slot-{number}")
        };
        self.dirs[0].join(format!("{stem}.{extension}"))
    }

    fn receipt(&self, number: u64) -> Value {
        serde_json::from_slice(&fs::read(self.slot_path(number, "json")).unwrap()).unwrap()
    }

    fn legacy_lock(&self) -> File {
        File::options()
            .read(true)
            .write(true)
            .open(self.home.join("locks/check-slot.lock"))
            .unwrap()
    }

    fn idle(&self) -> Option<()> {
        checks::with_idle_slot_in(&self.home, &self.dirs, || Ok(())).unwrap()
    }

    fn owner_ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = checks::live_slot_owners_in(&self.dirs)
            .unwrap()
            .into_iter()
            .map(|owner| owner["runId"].as_str().unwrap().to_owned())
            .collect();
        ids.sort();
        ids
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
                self.assert_pending();
                return event;
            }
            assert!(
                Instant::now() < deadline,
                "no durable check-slot wait event"
            );
            assert!(
                matches!(self.recv.recv_timeout(POLL), Err(RecvTimeoutError::Timeout)),
                "acquisition returned before recording its wait"
            );
        }
    }

    fn assert_pending(&self) {
        assert!(
            matches!(self.recv.try_recv(), Err(TryRecvError::Empty)),
            "acquisition returned while it should still be blocked"
        );
    }

    fn result(self) -> Result<(CheckSlot, Journal)> {
        self.recv
            .recv_timeout(LIMIT)
            .expect("check-slot acquisition did not complete in time")
    }

    fn acquired(self, number: u64) -> (CheckSlot, Journal) {
        let (slot, journal) = self.result().unwrap();
        let mut fields = journal
            .last("check slot acquired", STEP, 1)
            .unwrap()
            .clone();
        let fields = fields.as_object_mut().unwrap();
        assert!(fields.remove("at").is_some());
        assert!(fields.remove("seq").is_some());
        let mut expected = json!({"kind": "check slot acquired", "step": STEP, "attempt": 1});
        if number > 1 {
            expected["slot"] = json!(number);
        }
        assert_eq!(&*fields, expected.as_object().unwrap());
        (slot, journal)
    }
}

#[test]
fn unset_and_explicit_one_keep_the_old_files_and_wait_event() {
    let fixture = Fixture::new();
    let (holder, journal) = fixture.start("holder", Some("alpha"), None).acquired(1);
    assert_eq!(journal.events().len(), 1);
    assert_eq!(fixture.receipt(1)["runId"], "holder");
    assert!(fixture.receipt(1)["repoSlug"].is_string());
    assert_eq!(fs::read_dir(&fixture.dirs[0]).unwrap().count(), 2);
    assert_eq!(fs::read_dir(fixture.home.join("locks")).unwrap().count(), 2);
    assert_eq!(
        fs::read(fixture.slot_path(1, "json")).unwrap(),
        fs::read(fixture.home.join("locks/check-slot.json")).unwrap()
    );
    let legacy = fixture.legacy_lock();
    assert!(matches!(legacy.try_lock(), Err(TryLockError::WouldBlock)));
    drop(legacy);

    let waiter = fixture.start("waiter", Some("beta"), Some("1"));
    let mut wait = waiter.waiting();
    let fields = wait.as_object_mut().unwrap();
    assert!(fields.remove("at").is_some());
    assert!(fields.remove("seq").is_some());
    assert_eq!(
        wait,
        json!({
            "kind": "waiting for the check slot", "step": "verify (held by holder)",
            "checkStep": STEP, "attempt": 1, "holder": "holder",
            "holderHome": std::path::absolute(&fixture.home).unwrap().display().to_string()
        })
    );
    drop(holder);
    let (next, journal) = waiter.acquired(1);
    assert_eq!(journal.events().len(), 2);
    assert_eq!(fixture.receipt(1)["runId"], "waiter");
    drop(next);
    assert!(!fixture.slot_path(1, "json").exists());
    assert!(!fixture.home.join("locks/check-slot.json").exists());
    assert_eq!(fs::read_dir(&fixture.dirs[0]).unwrap().count(), 1);
    assert_eq!(fs::read_dir(fixture.home.join("locks")).unwrap().count(), 1);
}

#[test]
fn two_repositories_can_run_and_a_third_can_take_either_released_slot() {
    for release in [1, 2] {
        let fixture = Fixture::new();
        let (first, _) = fixture.start("first", Some("alpha"), Some("2")).acquired(1);
        let (second, journal) = fixture.start("second", Some("beta"), Some("2")).acquired(2);
        assert_eq!(journal.events().len(), 1);
        let alpha = fixture.receipt(1);
        let beta = fixture.receipt(2);
        assert!(alpha["repoSlug"].is_string() && beta["repoSlug"].is_string());
        assert_ne!(alpha["repoSlug"], beta["repoSlug"]);
        assert_eq!(
            fixture.owner_ids(),
            vec!["first".to_owned(), "second".to_owned()]
        );

        let third = fixture.start("third", Some("gamma"), Some("2"));
        let wait = third.waiting();
        assert!(matches!(wait["holder"].as_str(), Some("first" | "second")));
        let retained = if release == 1 {
            drop(first);
            second
        } else {
            drop(second);
            first
        };
        let (third, journal) = third.acquired(release);
        assert_eq!(journal.events().len(), 2);
        assert_eq!(fixture.receipt(release)["runId"], "third");
        assert_eq!(
            fixture.receipt(3 - release)["runId"],
            if release == 1 { "second" } else { "first" }
        );
        drop(third);
        drop(retained);
        assert!(fixture.owner_ids().is_empty());
    }
}

#[test]
fn same_repository_waits_even_when_another_repository_can_take_the_free_slot() {
    let fixture = Fixture::new();
    let (first, _) = fixture.start("first", Some("alpha"), Some("2")).acquired(1);
    let waiter = fixture.start("same-repo", Some("alpha"), Some("2"));
    let wait = waiter.waiting();
    assert_eq!(wait["holder"], "first");
    assert_eq!(wait["step"], "verify (held by first)");
    assert_eq!(wait["checkStep"], STEP);
    assert_eq!(wait["attempt"], 1);

    let (other, journal) = fixture.start("other", Some("beta"), Some("2")).acquired(2);
    assert_eq!(journal.events().len(), 1);
    waiter.assert_pending();

    let slug = fixture.receipt(1)["repoSlug"].clone();
    drop(first);
    let (_next, journal) = waiter.acquired(1);
    assert_eq!(journal.events().len(), 2);
    assert_eq!(fixture.receipt(1)["repoSlug"], slug);
    assert_eq!(fixture.receipt(2)["runId"], "other");
    drop(other);
}

#[test]
fn slot_one_only_waits_for_its_repository_in_slot_two() {
    let fixture = Fixture::new();
    let (first, _) = fixture.start("first", Some("beta"), Some("1")).acquired(1);
    let (holder, _) = fixture
        .start("holder-two", Some("alpha"), Some("2"))
        .acquired(2);
    drop(first);

    let waiter = fixture.start("same-repo", Some("alpha"), Some("1"));
    let wait = waiter.waiting();
    assert_eq!(wait["holder"], "holder-two");
    assert_eq!(wait["step"], "verify (held by holder-two)");

    let (other, _) = fixture.start("other", Some("gamma"), Some("1")).acquired(1);
    waiter.assert_pending();
    drop(other);
    drop(holder);
    let (_next, journal) = waiter.acquired(1);
    assert_eq!(journal.events().len(), 2);
    assert_eq!(fixture.receipt(1)["runId"], "same-repo");
}

#[test]
fn missing_repository_conflicts_in_both_directions_and_uses_only_slot_one() {
    let fixture = Fixture::new();
    let (first, _) = fixture.start("first", Some("alpha"), Some("1")).acquired(1);
    let (second, _) = fixture.start("second", Some("beta"), Some("2")).acquired(2);
    drop(first);

    let unknown = fixture.start("unknown", None, Some("8"));
    assert_eq!(unknown.waiting()["holder"], "second");
    drop(second);
    let (unknown, journal) = unknown.acquired(1);
    assert_eq!(journal.events().len(), 2);
    assert!(fixture.receipt(1)["repoSlug"].is_null());

    let known = fixture.start("known", Some("gamma"), Some("2"));
    assert_eq!(known.waiting()["holder"], "unknown");
    drop(unknown);
    let (_known, journal) = known.acquired(1);
    assert_eq!(journal.events().len(), 2);
}

#[test]
fn mixed_counts_work_in_both_arrival_orders() {
    let fixture = Fixture::new();
    let (one, _) = fixture
        .start("one-first", Some("alpha"), Some("1"))
        .acquired(1);
    let (two, _) = fixture
        .start("two-second", Some("beta"), Some("2"))
        .acquired(2);
    drop(one);

    let (two_on_one, _) = fixture
        .start("two-on-one", Some("gamma"), Some("2"))
        .acquired(1);
    let one_waiting = fixture.start("one-waiting", Some("delta"), Some("1"));
    assert_eq!(one_waiting.waiting()["holder"], "two-on-one");
    drop(two);
    let (replacement, _) = fixture
        .start("two-replacement", Some("epsilon"), Some("2"))
        .acquired(2);
    one_waiting.assert_pending();
    drop(two_on_one);
    let (_one, _) = one_waiting.acquired(1);
    assert_eq!(fixture.receipt(2)["runId"], "two-replacement");
    drop(replacement);
}

#[test]
fn a_legacy_only_holder_of_another_repository_blocks_one_but_not_two() {
    let fixture = Fixture::new();
    let (seed, _) = fixture
        .start("legacy", Some("alpha"), Some("1"))
        .acquired(1);
    let old_owner = fs::read(fixture.slot_path(1, "json")).unwrap();
    drop(seed);

    let legacy_receipt = fixture.home.join("locks/check-slot.json");
    let legacy = fixture.legacy_lock();
    legacy.try_lock().unwrap();
    fs::write(&legacy_receipt, &old_owner).unwrap();

    let (two, journal) = fixture.start("two", Some("beta"), Some("2")).acquired(2);
    assert_eq!(journal.events().len(), 1);
    assert!(!fixture.slot_path(1, "json").exists());
    assert_eq!(fs::read(&legacy_receipt).unwrap(), old_owner);

    fs::remove_file(legacy_receipt).unwrap();
    drop(legacy);
    let (one, _) = fixture.start("one", Some("alpha"), Some("1")).acquired(1);
    let legacy = fixture.legacy_lock();
    assert!(matches!(legacy.try_lock(), Err(TryLockError::WouldBlock)));
    drop(one);
    legacy
        .try_lock()
        .expect("slot two must not hold the legacy lock");
    assert_eq!(fixture.receipt(2)["runId"], "two");
    drop(two);
}

#[test]
fn maintenance_and_owner_reporting_see_slot_eight_without_a_slot_count() {
    let fixture = Fixture::new();
    let mut holders = Vec::new();
    for number in 1..=8 {
        let id = format!("run-{number}");
        let (slot, _) = fixture.start(&id, Some(&id), Some("8")).acquired(number);
        holders.push(slot);
    }
    let eighth = holders.pop().unwrap();
    drop(holders);

    let (one, _) = fixture
        .start("one-only", Some("other"), Some("1"))
        .acquired(1);
    drop(one);
    assert_eq!(fixture.owner_ids(), vec!["run-8".to_owned()]);
    assert_eq!(
        checks::with_idle_slot_in(&fixture.home, &fixture.dirs, || -> Result<()> {
            panic!("maintenance ran while slot eight was held")
        })
        .unwrap(),
        None
    );
    drop(eighth);
    assert_eq!(fixture.idle(), Some(()));
}

#[test]
fn first_numbered_lock_cannot_appear_during_maintenance() {
    let fixture = Fixture::new();
    let (entered, running) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (finished, completion) = mpsc::channel();
    let maintenance = Arc::clone(&fixture);
    let _worker = thread::spawn(move || {
        let result = checks::with_idle_slot_in(&maintenance.home, &maintenance.dirs, || {
            entered.send(()).unwrap();
            released.recv_timeout(LIMIT * 2).unwrap();
            Ok(())
        });
        let _ = finished.send(result);
    });
    running
        .recv_timeout(LIMIT)
        .expect("maintenance did not start");
    assert!(!fixture.slot_path(2, "lock").exists());

    let waiter = fixture.start("first-opt-in", Some("alpha"), Some("2"));
    assert!(waiter.waiting()["holder"].is_null());
    assert!(!fixture.slot_path(2, "lock").exists());
    release.send(()).unwrap();
    assert_eq!(completion.recv_timeout(LIMIT).unwrap().unwrap(), Some(()));
    let (_slot, _) = waiter.acquired(1);
}

#[test]
fn invalid_counts_fail_without_publishing_or_creating_locks() {
    let fixture = Fixture::new();
    for (index, value) in ["", "0", "9", "-1", "+2", " 2", "2.5", "many"]
        .into_iter()
        .enumerate()
    {
        let error = fixture
            .start(&format!("invalid-{index}"), Some("alpha"), Some(value))
            .result()
            .err()
            .expect("invalid count was accepted")
            .to_string();
        assert!(error.contains("ZODCHI_CHECK_SLOTS"), "{value:?}: {error}");
        assert!(error.contains("1..=8"), "{value:?}: {error}");
    }
    assert_eq!(fs::read_dir(&fixture.dirs[0]).unwrap().count(), 0);
    assert!(!fixture.home.join("locks").exists());
}

#[test]
fn check_slot_orphan_process_fixture() {
    if std::env::var_os(ORPHAN_HELPER).is_some() {
        let _ = std::io::stdin().read_exact(&mut [0_u8]);
    }
}

struct OrphanChild {
    pid: u32,
    stop: Sender<()>,
    exited: Receiver<bool>,
}

impl OrphanChild {
    fn spawn(fixture: &Fixture) -> Self {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", "check_slots::check_slot_orphan_process_fixture"])
            .env(ORPHAN_HELPER, "1")
            .current_dir(&fixture.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let (stop, stopping) = mpsc::channel();
        let (finished, exited) = mpsc::channel();
        let _reaper = thread::spawn(move || {
            loop {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        let _ = finished.send(!status.success());
                        return;
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
                if !matches!(stopping.recv_timeout(POLL), Err(RecvTimeoutError::Timeout)) {
                    break;
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            let _ = finished.send(false);
        });
        Self { pid, stop, exited }
    }

    fn assert_stopped(&self) {
        assert!(
            self.exited.recv_timeout(LIMIT).unwrap(),
            "the recorded child was not stopped by recovery"
        );
    }
}

impl Drop for OrphanChild {
    fn drop(&mut self) {
        let _ = self.stop.send(());
    }
}

#[test]
fn the_next_holder_of_slot_two_settles_its_orphan() {
    let fixture = Fixture::new();
    let (first, _) = fixture.start("first", Some("alpha"), Some("1")).acquired(1);
    let (mut previous, mut journal) = fixture
        .start("previous", Some("beta"), Some("2"))
        .acquired(2);
    let child = OrphanChild::spawn(&fixture);
    previous
        .record(&mut journal, STEP, 1, Phase::Started, child.pid, None)
        .unwrap();
    drop(previous);
    assert_eq!(fixture.receipt(2)["runId"], "previous");
    assert_eq!(fixture.receipt(2)["child"]["pid"], json!(child.pid));
    assert_eq!(fixture.owner_ids(), vec!["first".to_owned()]);

    drop(first);
    assert_eq!(fixture.idle(), None, "maintenance ignored the orphan");
    let (_first, _) = fixture
        .start("first-again", Some("alpha"), Some("1"))
        .acquired(1);
    let (_next, _) = fixture.start("next", Some("gamma"), Some("2")).acquired(2);
    child.assert_stopped();
    assert_eq!(fixture.receipt(2)["runId"], "next");
    assert!(fixture.receipt(2)["child"].is_null());
}

#[test]
fn a_slot_one_only_run_settles_its_repositorys_orphan_in_slot_two() {
    let fixture = Fixture::new();
    let (first, _) = fixture.start("first", Some("alpha"), Some("1")).acquired(1);
    let (mut previous, mut journal) = fixture
        .start("previous", Some("beta"), Some("2"))
        .acquired(2);
    let child = OrphanChild::spawn(&fixture);
    previous
        .record(&mut journal, STEP, 1, Phase::Started, child.pid, None)
        .unwrap();
    drop(previous);
    drop(first);

    let (_next, journal) = fixture.start("next", Some("beta"), Some("1")).acquired(1);
    child.assert_stopped();
    assert_eq!(journal.events().len(), 1);
    assert_eq!(fixture.receipt(1)["runId"], "next");
    assert!(!fixture.slot_path(2, "json").exists());
}

fn start_with_workspace(
    fixture: &Arc<Fixture>,
    id: &str,
    repo: &str,
    workspace: Option<String>,
) -> Pending {
    let path = fixture.root.join("repos").join(repo);
    fs::create_dir_all(&path).unwrap();
    let mut journal = Journal::create(
        &fixture.home,
        id,
        &json!({ "repo": path.to_str().unwrap() }),
    )
    .unwrap();
    let (observer, _) = Journal::open(&fixture.home, id).unwrap();
    let (send, recv) = mpsc::channel();
    let fixture = Arc::clone(fixture);
    thread::spawn(move || {
        let result = CheckSlot::acquire_in_for(
            &fixture.home,
            &mut journal,
            STEP,
            1,
            &fixture.dirs,
            false,
            Some(OsStr::new("2")),
            workspace.as_deref(),
        );
        let _ = send.send(result.map(|slot| (slot, journal)));
    });
    Pending { observer, recv }
}

#[test]
fn workspace_identity_controls_repository_exclusion() {
    let fixture = Fixture::new();
    let (probe, _) = fixture.start("probe", Some("beta"), Some("2")).acquired(1);
    let beta = fixture.receipt(1)["repoSlug"].as_str().unwrap().to_owned();
    drop(probe);
    let (holder, _) =
        start_with_workspace(&fixture, "holder-workspace", "alpha", Some(beta.clone())).acquired(1);
    assert_eq!(fixture.receipt(1)["repoSlug"], beta);
    let waiter = fixture.start("beta-waiter", Some("beta"), Some("2"));
    assert_eq!(waiter.waiting()["holder"], "holder-workspace");
    let (other, _) = fixture
        .start("alpha-other", Some("alpha"), Some("2"))
        .acquired(2);
    drop(holder);
    let (_next, _) = waiter.acquired(1);
    drop(other);
}

#[test]
fn explicit_unknown_workspace_is_a_wildcard_like_an_unknown_run() {
    let fixture = Fixture::new();
    let (holder, _) =
        start_with_workspace(&fixture, "unknown-workspace", "alpha", None).acquired(1);
    assert!(fixture.receipt(1)["repoSlug"].is_null());
    let waiter = fixture.start("known-waiter", Some("beta"), Some("2"));
    assert_eq!(waiter.waiting()["holder"], "unknown-workspace");
    drop(holder);
    let (known, _) = waiter.acquired(1);
    let legacy_unknown = fixture.start("unknown-run", None, Some("2"));
    assert_eq!(legacy_unknown.waiting()["holder"], "known-waiter");
    drop(known);
    let (_unknown, _) = legacy_unknown.acquired(1);
    assert!(fixture.receipt(1)["repoSlug"].is_null());
}
