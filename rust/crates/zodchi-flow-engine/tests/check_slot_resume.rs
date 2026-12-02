use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{ChildStdin, Command, Stdio},
    sync::{mpsc, Arc, Mutex},
    thread,
    time::Duration,
};
use zodchi_core::{process::process_start, util::Result};
use zodchi_flow_engine::{
    checks::{self, CheckBatch, CheckOutcome, CheckSlot, CommandEnvironment, ProjectPaths},
    git::Git,
    journal::Journal,
    verify::Plan,
};

const STEP: &str = "verify";
const ID: &str = "0123456789abcdef0123456789abcdef";
const OTHER_ID: &str = "fedcba9876543210fedcba9876543210";
const MARKER: &str = ".git/zodchi-check-workspace.json";
const USAGE_NOTE: &str = "check-workspace-usage-note.json";
const OBSERVE: &str = r#"test -f input || exit 21
printf '%s\n' "$S2B6_CACHE" "{cache}" > observed"#;

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    dirs: [PathBuf; 1],
    paths: ProjectPaths,
    tree: String,
    extra: BTreeMap<String, String>,
}

fn init(path: &Path, contents: &str) -> String {
    let git = Git::new(path);
    git.run(&["init", "--quiet", "--template="]).unwrap();
    fs::write(path.join("input"), contents).unwrap();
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

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "check-slot-resume").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        let tree = init(&repo, "pinned");
        let paths = ProjectPaths::from_top(&home, repo.to_str().unwrap()).unwrap();
        let extra = BTreeMap::from([("S2B6_CACHE".into(), cache_value(&paths.cache, "supplied"))]);
        Self {
            dirs: [root.join("selected")],
            root,
            home,
            paths,
            tree,
            extra,
        }
    }

    fn journal(&self, id: &str) -> Journal {
        Journal::create(&self.home, id, &json!({})).unwrap()
    }

    fn storage(&self, dedicated: bool) -> [PathBuf; 2] {
        let slug = self.paths.cache.file_name().unwrap();
        if dedicated {
            [
                self.home
                    .join("flow-checks-slots")
                    .join("2")
                    .join(slug)
                    .join("workspace"),
                self.home.join("flow-cache-slots").join("2").join(slug),
            ]
        } else {
            [self.paths.check_root().join(slug), self.paths.cache.clone()]
        }
    }

    fn intent(&self, journal: &mut Journal, lane: Option<Value>, id: &str) {
        let mut event = json!({
            "kind": "intent", "step": STEP, "round": 1, "attempt": 1,
            "effect": "run checks", "tree": self.tree, "workspaceId": id,
        });
        if let Some(lane) = lane {
            event["workspaceSlot"] = lane;
        }
        journal.append(event).unwrap();
    }

    fn first_receipt(&self, journal: &mut Journal, command: &str) {
        journal
            .append(json!({
                "kind": "check started", "step": STEP, "attempt": 1,
                "tree": self.tree, "commandIndex": 1, "pid": 42,
            }))
            .unwrap();
        journal
            .append(json!({
                "kind": "check ended", "step": STEP, "attempt": 1,
                "tree": self.tree, "commandIndex": 1, "pid": 42,
                "result": {
                    "command": command, "source": "checks", "exitCode": 0,
                    "log": self.root.join("logs").join("checks-1.log").display().to_string(),
                    "ms": 0, "note": "",
                },
            }))
            .unwrap();
    }

    fn saved_checkout(&self, id: &str, contents: &str) {
        let checkout = self.storage(true)[0].join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        init(&checkout, contents);
        fs::write(
            checkout.join(MARKER),
            json!({ "id": id, "tree": self.tree }).to_string(),
        )
        .unwrap();
    }

    fn run(
        &self,
        journal: &mut Journal,
        commands: &[String],
        setting: &str,
        per_slot: bool,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        let plan = Plan::from_pin(
            &json!({
                "checks": commands, "checkSource": "checks",
                "verify": [], "verifySource": "args.verify",
                "fullLocal": [], "fullInCi": false,
                "env": { "S2B6_CACHE": cache_value(&self.paths.cache, "target") },
                "checkEnvTemplate": { "S2B6_CACHE": "{cache}/target" },
            }),
            None,
        )
        .unwrap();
        CheckBatch {
            step: STEP,
            round: 1,
            attempt: 1,
            tree: &self.tree,
            head: None,
            logs: &self.root.join("logs"),
            limit: Duration::from_secs(2),
            environment: CommandEnvironment {
                repo: None,
                extra: Some(&self.extra),
            },
            checks: ("checks", commands),
            verify: ("args.verify", &[]),
        }
        .run_admitted_in(
            &self.home,
            journal,
            &self.paths,
            &[],
            Some(&plan),
            (&[], &[]),
            &[],
            (&self.dirs, false, Some(OsStr::new(setting)), per_slot),
            export,
        )
    }

    fn assert_observed(&self, dedicated: bool) {
        let [workspace, cache] = self.storage(dedicated);
        let suffix = if dedicated { "target" } else { "supplied" };
        assert_eq!(
            fs::read_to_string(workspace.join("checkout/observed")).unwrap(),
            format!("{}\n{{cache}}\n", cache_value(&cache, suffix))
        );
        assert!(cache.is_dir());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

struct OpenCheck {
    pid: u32,
    stdin: Option<ChildStdin>,
    waiter: Option<thread::JoinHandle<()>>,
}

impl OpenCheck {
    fn start(f: &Fixture, journal: &mut Journal, step: &str) -> Self {
        let mut command = Command::new(checks::find_bash());
        command
            .args(["-c", "IFS= read -r line"])
            .current_dir(&f.root)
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
        // Keep the pipe open while the waiter owns and reaps the child.
        // Closing it also releases the reader if setup or the test panics.
        let stdin = child.stdin.take().unwrap();
        let shared_child = Arc::new(Mutex::new(Some(child)));
        let waiter_child = Arc::clone(&shared_child);
        let waiter = match thread::Builder::new().spawn(move || {
            let mut child = waiter_child.lock().unwrap().take().unwrap();
            let _ = child.wait();
        }) {
            Ok(waiter) => waiter,
            Err(error) => {
                drop(stdin);
                let mut child = shared_child.lock().unwrap().take().unwrap();
                let _ = child.wait();
                panic!("failed to start check waiter: {error}");
            }
        };
        let child = Self {
            pid,
            stdin: Some(stdin),
            waiter: Some(waiter),
        };
        let start = process_start(pid).unwrap();
        journal
            .append(json!({
                "kind": "check started", "step": step, "attempt": 1,
                "tree": f.tree, "commandIndex": 1, "pid": pid, "start": start,
            }))
            .unwrap();
        child
    }
}

impl Drop for OpenCheck {
    fn drop(&mut self) {
        drop(self.stdin.take());
        if let Some(waiter) = self.waiter.take() {
            let _ = waiter.join();
        }
    }
}

fn cache_value(cache: &Path, suffix: &str) -> String {
    format!("{}/{suffix}", cache.display())
}

fn finished(
    result: (CheckOutcome, Option<[PathBuf; 2]>),
    expected: [PathBuf; 2],
    command_count: usize,
) {
    let (CheckOutcome::Finished { checkout, evidence }, places) = result else {
        panic!("expected finished evidence");
    };
    assert_eq!(checkout, expected[0].join("checkout"));
    assert_eq!(places, Some(expected));
    assert_eq!(evidence.len(), command_count);
    assert!(checks::passed(&evidence), "{evidence:?}");
}

fn assert_reaped_after_admission(journal: &Journal, step: &str, pid: u32) {
    let acquired = journal.last("check slot acquired", STEP, 1).unwrap();
    let reaped = journal.last("check ended", step, 1).unwrap();
    assert_eq!(reaped["pid"], pid);
    assert!(reaped["reaped"].is_string());
    assert!(reaped.get("result").is_none());
    assert!(acquired["seq"].as_u64().unwrap() < reaped["seq"].as_u64().unwrap());
}

#[test]
fn complete_shared_replay_still_admits_reaps_the_run_and_releases() {
    let f = Fixture::new();
    let mut journal = f.journal("complete");
    f.intent(&mut journal, None, ID);
    f.first_receipt(&mut journal, OBSERVE);
    let commands = [String::from(OBSERVE)];

    assert!(f
        .run(&mut journal, &commands, "invalid", false, |_| {
            panic!("complete evidence must not export")
        })
        .is_err());
    assert!(journal.last("check slot acquired", STEP, 1).is_none());

    let open = OpenCheck::start(&f, &mut journal, "earlier check");
    let result = f
        .run(&mut journal, &commands, "1", false, |_| {
            panic!("complete evidence must not export")
        })
        .unwrap();
    finished(result, f.storage(false), 1);
    assert_reaped_after_admission(&journal, "earlier check", open.pid);
    assert!(!f.storage(false)[0].join("checkout").exists());
    assert!(!f.root.join("logs").exists());
    assert!(!f.dirs[0].join("check-slot.json").exists());
    assert_eq!(f.paths.read_lane_usage(1).unwrap(), None);
}

#[test]
fn reaping_an_unmatched_start_does_not_make_it_command_evidence() {
    let f = Fixture::new();
    let mut journal = f.journal("unmatched");
    f.intent(&mut journal, None, ID);
    let open = OpenCheck::start(&f, &mut journal, STEP);
    let commands = [String::from(OBSERVE)];

    let (outcome, places) = f
        .run(&mut journal, &commands, "1", false, |_| {
            panic!("an unmatched start must not export")
        })
        .unwrap();
    assert_reaped_after_admission(&journal, STEP, open.pid);
    assert!(matches!(outcome, CheckOutcome::Unknown(_)));
    assert!(places.is_none());
    assert!(!f.root.join("logs").exists());
    assert!(!f.dirs[0].join("check-slot.json").exists());
}

#[test]
fn intent_without_completed_commands_reexports_under_the_admitted_lock() {
    for dedicated in [false, true] {
        let f = Fixture::new();
        let mut journal = f.journal("reexport");
        let id = if dedicated { ID } else { "old-id" };
        f.intent(&mut journal, dedicated.then(|| json!(2)), id);
        let commands = [String::from(OBSERVE)];
        let result = f
            .run(&mut journal, &commands, "2", dedicated, |stage| {
                let owners = checks::live_slot_owners_in(&f.dirs).unwrap();
                assert_eq!(owners.len(), 1);
                assert_eq!(owners[0]["runId"], "reexport");
                assert_eq!(init(stage, "pinned"), f.tree);
                Ok(())
            })
            .unwrap();

        let [workspace, cache] = f.storage(dedicated);
        let marker: Value =
            serde_json::from_slice(&fs::read(workspace.join("checkout").join(MARKER)).unwrap())
                .unwrap();
        assert_eq!(marker, json!({ "id": id, "tree": f.tree }));
        finished(result, [workspace, cache], 1);
        f.assert_observed(dedicated);
        assert_eq!(journal.all("intent", STEP, 1).len(), 1);
    }
}

#[test]
fn pending_commands_resume_the_exact_workspace_and_bind_its_environment() {
    let f = Fixture::new();
    let mut journal = f.journal("resume");
    f.intent(&mut journal, Some(json!(2)), ID);
    f.first_receipt(&mut journal, "exit 91");
    f.saved_checkout(ID, "pinned");

    let commands = [String::from("exit 91"), String::from(OBSERVE)];
    let result = f
        .run(&mut journal, &commands, "2", true, |_| {
            panic!("resuming a prefix must not export")
        })
        .unwrap();
    finished(result, f.storage(true), 2);
    f.assert_observed(true);
    assert_eq!(
        journal.last("check slot acquired", STEP, 1).unwrap()["slot"],
        2
    );
    assert!(!f.root.join("logs/checks-1.log").exists());
    assert!(!f.paths.cache.exists());
    let (last_used, warm) = f.paths.read_lane_usage(2).unwrap().unwrap();
    assert!(last_used > 0);
    assert!(!warm);
    assert_eq!(f.paths.read_lane_usage(1).unwrap(), None);
}

#[test]
fn pending_work_is_unknown_for_an_unavailable_lane_or_a_replaced_checkout() {
    for (id, contents, setting) in [
        (ID, "pinned", "1"),
        (OTHER_ID, "pinned", "2"),
        (ID, "changed", "2"),
    ] {
        let f = Fixture::new();
        let mut journal = f.journal("blocked");
        f.intent(&mut journal, Some(json!(2)), ID);
        f.first_receipt(&mut journal, "exit 91");
        f.saved_checkout(id, contents);

        let commands = [String::from("exit 91"), String::from(OBSERVE)];
        let (outcome, places) = f
            .run(&mut journal, &commands, setting, true, |_| {
                panic!("a blocked prefix must not export")
            })
            .unwrap();
        assert!(matches!(outcome, CheckOutcome::Unknown(_)));
        assert!(places.is_none());
        assert!(!f.storage(true)[0].join("checkout/observed").exists());
        assert_eq!(f.paths.read_lane_usage(2).unwrap(), None);
    }
}

#[test]
fn recorded_paths_do_not_admit_or_probe_and_reject_unusable_metadata() {
    let f = Fixture::new();
    let mut journal = f.journal("paths");
    let recorded = |journal: &Journal| f.paths.recorded_check_paths(journal, STEP, 1, &f.tree);
    assert_eq!(recorded(&journal).unwrap(), f.storage(false));
    f.intent(&mut journal, Some(json!(2)), ID);
    assert_eq!(recorded(&journal).unwrap(), f.storage(true));
    assert!(f.paths.recorded_check_paths(&journal, STEP, 1, "").is_err());

    f.intent(&mut journal, Some(Value::Null), ID);
    assert!(recorded(&journal).is_err());
    assert!(!f.dirs[0].exists());
    assert!(!f.storage(true)[0].exists());

    let commands = [String::from(OBSERVE)];
    let (outcome, places) = f
        .run(&mut journal, &commands, "2", true, |_| {
            panic!("invalid intent must not export")
        })
        .unwrap();
    assert!(journal.last("check slot acquired", STEP, 1).is_some());
    assert!(matches!(outcome, CheckOutcome::Unknown(_)));
    assert!(places.is_none());
}

#[test]
fn usage_failure_is_auxiliary_to_a_passing_shared_run() {
    let f = Fixture::new();
    let mut journal = f.journal("usage-error");
    fs::write(f.home.join("flow-checks-usage"), b"not a directory").unwrap();
    let commands = [String::from(OBSERVE)];
    let result = f
        .run(&mut journal, &commands, "1", false, |stage| {
            assert_eq!(init(stage, "pinned"), f.tree);
            Ok(())
        })
        .unwrap();
    finished(result, f.storage(false), 1);
    let note = journal.read_value(USAGE_NOTE).unwrap();
    assert_eq!(note["workspaceLane"], 1);
    assert!(note["error"].is_string());
    assert!(journal.events().iter().all(|event| {
        matches!(
            event["kind"].as_str(),
            Some("check slot acquired" | "intent" | "check started" | "check ended" | "cleanup")
        )
    }));
    assert_eq!(
        journal.last("check ended", STEP, 1).unwrap()["result"]["note"],
        ""
    );
}

#[test]
fn machine_slot_two_is_a_workspace_lane_only_in_per_slot_mode() {
    let (send, recv) = mpsc::channel();
    let _worker = thread::spawn(move || {
        for per_slot in [false, true] {
            let f = Fixture::new();
            let other_repo = f.root.join("other");
            fs::create_dir(&other_repo).unwrap();
            let other = ProjectPaths::from_top(&f.home, other_repo.to_str().unwrap()).unwrap();
            let mut holder = f.journal("holder");
            let _slot = CheckSlot::acquire_production_in_for(
                &f.home,
                &mut holder,
                STEP,
                1,
                &f.dirs,
                false,
                Some(OsStr::new("2")),
                &other,
                Some(1),
                per_slot,
            )
            .unwrap();

            let mut journal = f.journal("fresh");
            let commands = [String::from(OBSERVE)];
            let result = f
                .run(&mut journal, &commands, "2", per_slot, |stage| {
                    assert_eq!(init(stage, "pinned"), f.tree);
                    Ok(())
                })
                .unwrap();
            finished(result, f.storage(per_slot), 1);
            f.assert_observed(per_slot);
            assert_eq!(
                journal.last("check slot acquired", STEP, 1).unwrap()["slot"],
                2
            );
            let intent = journal.last("intent", STEP, 1).unwrap();
            if per_slot {
                assert_eq!(intent["workspaceSlot"], 2);
                assert!(!f.paths.cache.exists());
            } else {
                assert!(intent.get("workspaceSlot").is_none());
                assert!(!f.home.join("flow-checks-slots").exists());
                assert!(!f.home.join("locks/check-slot-2.lock").exists());
                assert_eq!(f.paths.read_lane_usage(1).unwrap(), None);
            }
        }
        send.send(()).unwrap();
    });
    recv.recv_timeout(Duration::from_secs(60))
        .expect("numbered batch fixture did not finish");
}
