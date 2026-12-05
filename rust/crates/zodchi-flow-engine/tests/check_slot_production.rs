use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};
use zodchi_core::util::Result;
use zodchi_flow_engine::{
    checks::{self, CheckBatch, CheckOutcome, CheckSlot, CommandEnvironment, ProjectPaths},
    git::Git,
    journal::Journal,
    verify::Plan,
};

const STEP: &str = "verify";
const ACQUIRED: &str = "check slot acquired";
const WAITING: &str = "waiting for the check slot";
const LIMIT: Duration = Duration::from_secs(60);
const HOLD: &str = r#"printf '%s\n' "$S2B13_CACHE" > observed.tmp
mv observed.tmp observed
while test ! -f release; do sleep 0.05; done"#;

type BatchResult = Result<(CheckOutcome, Option<[PathBuf; 2]>)>;

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    dirs: [PathBuf; 1],
    paths: ProjectPaths,
    tree: String,
}

impl Fixture {
    fn new() -> Arc<Self> {
        let root = checks::temp_dir("integration", "check-slot-production").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        let tree = init(&repo);
        let paths = ProjectPaths::from_top(&home, repo.to_str().unwrap()).unwrap();
        Arc::new(Self {
            dirs: [root.join("selected")],
            root,
            home,
            paths,
            tree,
        })
    }

    fn journal(&self, id: &str) -> Journal {
        Journal::create(&self.home, id, &json!({})).unwrap()
    }

    fn storage(&self, lane: usize) -> [PathBuf; 2] {
        let slug = self.paths.cache.file_name().unwrap();
        if lane == 1 {
            return [self.paths.check_root().join(slug), self.paths.cache.clone()];
        }
        let lane = lane.to_string();
        [
            self.home
                .join("flow-checks-slots")
                .join(&lane)
                .join(slug)
                .join("workspace"),
            self.home.join("flow-cache-slots").join(lane).join(slug),
        ]
    }

    fn start(
        self: &Arc<Self>,
        id: &str,
        setting: Option<&'static str>,
        lane: Option<usize>,
        execute: bool,
    ) -> Pending {
        let mut journal = self.journal(id);
        if let Some(lane) = lane {
            journal
                .append(json!({
                    "kind": "intent", "step": STEP, "attempt": 1,
                    "tree": self.tree, "workspaceSlot": lane,
                }))
                .unwrap();
        }
        let (observer, _) = Journal::open(&self.home, id).unwrap();
        let f = Arc::clone(self);
        let (send, recv) = mpsc::channel();
        let _worker = thread::spawn(move || {
            let commands = if execute {
                vec![String::from(HOLD)]
            } else {
                Vec::new()
            };
            let cache = f.paths.cache.display().to_string();
            let plan = Plan::from_pin(
                &json!({
                    "checks": commands, "checkSource": "checks",
                    "verify": [], "verifySource": "args.verify",
                    "fullLocal": [], "fullInCi": false,
                    "env": { "S2B13_CACHE": cache },
                    "checkEnvTemplate": { "S2B13_CACHE": "{cache}" },
                }),
                None,
            )
            .unwrap();
            let extra = BTreeMap::from([(String::from("S2B13_CACHE"), cache)]);
            let result = CheckBatch {
                step: STEP,
                round: 1,
                attempt: 1,
                tree: &f.tree,
                head: None,
                logs: &journal.dir.join("logs"),
                limit: LIMIT,
                environment: CommandEnvironment {
                    repo: None,
                    extra: Some(&extra),
                },
                checks: ("checks", &commands),
                verify: ("args.verify", &[]),
            };
            let logs = journal.dir.join("logs");
            let result = CheckBatch {
                logs: &logs,
                ..result
            }
            .run_admitted_production_in(
                &f.home,
                &mut journal,
                &f.paths,
                &[],
                Some(&plan),
                (&[], &[]),
                &[],
                (&f.dirs, false, setting.map(OsStr::new)),
                |stage| {
                    assert!(execute, "an empty batch must not export");
                    assert_eq!(init(stage), f.tree);
                    Ok(())
                },
            );
            let _ = send.send((result, journal));
        });
        Pending { observer, recv }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

struct Pending {
    observer: Journal,
    recv: mpsc::Receiver<(BatchResult, Journal)>,
}

impl Pending {
    fn waiting(&self, deadline: Instant) -> Value {
        loop {
            let wait = self
                .observer
                .snapshot()
                .unwrap()
                .into_iter()
                .find(|row| row["kind"] == WAITING);
            assert!(matches!(
                self.recv.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            if let Some(wait) = wait {
                return wait;
            }
            tick(deadline);
        }
    }

    fn finished(self, deadline: Instant, count: usize) -> ([PathBuf; 2], Journal) {
        let (result, journal) = self
            .recv
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("batch did not finish");
        let (CheckOutcome::Finished { checkout, evidence }, Some(places)) = result.unwrap() else {
            panic!("expected finished evidence and admitted paths");
        };
        assert_eq!(checkout, places[0].join("checkout"));
        assert_eq!(evidence.len(), count);
        assert!(checks::passed(&evidence), "{evidence:?}");
        (places, journal)
    }
}

fn init(path: &Path) -> String {
    let git = Git::new(path);
    git.run(&["init", "--quiet", "--template="]).unwrap();
    fs::write(path.join("input"), "pinned").unwrap();
    git.run(&["add", "-f", "--", "input"]).unwrap();
    git.run(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "-c",
        "commit.gpgSign=false",
        "commit",
        "--quiet",
        "-m",
        "fixture",
    ])
    .unwrap();
    git.rev("HEAD^{tree}").unwrap()
}

fn tick(deadline: Instant) {
    assert!(Instant::now() < deadline, "no check-slot progress");
    thread::sleep(Duration::from_millis(20));
}

fn wait_for_commands(storage: &[[PathBuf; 2]], deadline: Instant) {
    while !storage
        .iter()
        .all(|[parent, _]| parent.join("checkout").join("observed").is_file())
    {
        tick(deadline);
    }
}

fn release_commands(storage: &[[PathBuf; 2]]) {
    for [parent, _] in storage {
        fs::write(parent.join("checkout").join("release"), b"").unwrap();
    }
}

#[test]
fn production_serializes_same_repository_commands_on_shared_paths() {
    let f = Fixture::new();
    let deadline = Instant::now() + LIMIT;
    let storage = [f.storage(1)];
    let first = f.start("first", Some("3"), None, true);
    wait_for_commands(&storage, deadline);
    assert_eq!(
        fs::read_to_string(storage[0][0].join("checkout").join("observed")).unwrap(),
        format!("{}\n", storage[0][1].display())
    );
    let second = f.start("second", Some("3"), None, true);
    second.waiting(deadline);
    assert_eq!(checks::live_slot_owners_in(&f.dirs).unwrap().len(), 1);
    release_commands(&storage);
    let (first_paths, _) = first.finished(deadline, 1);
    while !second
        .observer
        .snapshot()
        .unwrap()
        .iter()
        .any(|row| row["kind"] == "check started")
    {
        tick(deadline);
    }
    wait_for_commands(&storage, deadline);
    assert_eq!(
        fs::read_to_string(storage[0][0].join("checkout").join("observed")).unwrap(),
        format!("{}\n", storage[0][1].display())
    );
    release_commands(&storage);
    let (second_paths, _) = second.finished(deadline, 1);
    assert_eq!(first_paths, second_paths);
}

#[test]
fn production_unset_and_explicit_one_keep_legacy_admission() {
    let deadline = Instant::now() + LIMIT;
    for setting in [None, Some("1")] {
        let f = Fixture::new();
        let storage = [f.storage(1)];
        let job = f.start("single", setting, None, true);
        wait_for_commands(&storage, deadline);
        assert_eq!(
            fs::read_to_string(storage[0][0].join("checkout").join("observed")).unwrap(),
            format!("{}\n", storage[0][1].display())
        );

        let owners = checks::live_slot_owners_in(&f.dirs).unwrap();
        assert_eq!(owners.len(), 1);
        assert!(owners[0].get("slotDomain").is_none());
        assert!(!f.dirs[0].join("check-slot-repository.lock").exists());
        assert!(!f.dirs[0].join("check-slot-admission.lock").exists());
        assert!(f.home.join("locks").join("check-slot.json").is_file());

        release_commands(&storage);
        let (places, journal) = job.finished(deadline, 1);
        assert_eq!(places, storage[0]);
        assert!(journal
            .last("intent", STEP, 1)
            .unwrap()
            .get("workspaceSlot")
            .is_none());
    }
}

#[test]
fn production_wait_names_only_a_verified_holder() {
    let deadline = Instant::now() + LIMIT;
    for verified in [true, false] {
        let f = Fixture::new();
        let mut journal = f.journal("holder");
        let holder = CheckSlot::acquire_production_in_for(
            &f.home,
            &mut journal,
            STEP,
            1,
            &f.dirs,
            false,
            Some(OsStr::new("3")),
            &f.paths,
            Some(2),
            true,
        )
        .unwrap();
        if !verified {
            for dir in [f.dirs[0].clone(), f.home.join("locks")] {
                let receipt = dir.join("check-slot-2.json");
                let mut owner: Value =
                    serde_json::from_slice(&fs::read(&receipt).unwrap()).unwrap();
                assert!(owner.as_object_mut().unwrap().remove("pid").is_some());
                fs::write(receipt, serde_json::to_vec(&owner).unwrap()).unwrap();
            }
        }

        let job = f.start("waiter", Some("3"), Some(2), false);
        let wait = job.waiting(deadline);
        assert_eq!(wait["kind"], WAITING);
        assert_eq!(wait["checkStep"], STEP);
        assert_eq!(wait["attempt"], 1);
        if verified {
            assert_eq!(wait["step"], "verify (held by holder)");
            assert_eq!(wait["holder"], "holder");
            assert_eq!(
                wait["holderHome"],
                std::path::absolute(&f.home).unwrap().display().to_string()
            );
        } else {
            assert_eq!(wait["step"], STEP);
            assert!(wait["holder"].is_null());
            assert!(wait["holderHome"].is_null());
        }

        drop(holder);
        let (places, journal) = job.finished(deadline, 0);
        assert_eq!(places, f.storage(2));
        assert_eq!(journal.last(ACQUIRED, STEP, 1).unwrap()["slot"], 2);
    }
}
