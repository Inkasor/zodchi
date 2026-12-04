use super::cargo::{inspect_artifact_tree, CargoTarget, CargoTreeOp};
use super::{clear_export, temp_dir, ProjectPaths};
use crate::{
    checks::{live_slot_owners_in, CheckBatch, CheckOutcome, CommandEnvironment},
    git::Git,
    journal::Journal,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant, SystemTime},
};
use zodchi_core::util::{fail, read_stored, write_json_atomic, Result};

const STEP: &str = "verify";
const CARGO: &str = "printf '%s\\n' \"$CARGO_TARGET_DIR\" && cd rust && \
                     cargo check --offline --workspace --message-format=json";
const PRINT_TARGET: &str = "printf '%s\\n' \"$CARGO_TARGET_DIR\"";
const MAKE_PAYLOAD: &str =
    "printf '%s\\n' \"$CARGO_TARGET_DIR\" && printf payload > \"$CARGO_TARGET_DIR/payload\"";
const HOLD: &str = "printf '%s\\n' \"$CARGO_TARGET_DIR\" && \
                    : > \"$LOG_DIR/ready\" && \
                    while [[ ! -f \"$LOG_DIR/release\" ]]; do sleep 0.05; done";

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    dirs: [PathBuf; 1],
}

impl Fixture {
    fn new() -> Self {
        let root = temp_dir("test", "persistent-check-cargo").unwrap();
        let repo = root.join("repo");
        let home = root.join("home");
        let dirs = [root.join("slot")];
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        let fixture = Self {
            root,
            repo,
            home,
            dirs,
        };
        fixture
            .git()
            .run(&["init", "--quiet", "--template="])
            .unwrap();
        fs::write(fixture.repo.join(".gitignore"), "rust/target/\n").unwrap();
        fs::write(fixture.repo.join("input"), "original\n").unwrap();
        fixture.commit();
        fixture
    }

    fn git(&self) -> Git {
        Git::new(&self.repo)
    }

    fn commit(&self) {
        let git = self.git();
        git.run(&["add", "-A"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ])
        .unwrap();
    }

    fn journal(&self, id: &str) -> Journal {
        Journal::create(&self.home, id, &json!({ "repo": self.repo })).unwrap()
    }

    fn install_workspace(&self) {
        let rust = self.repo.join("rust");
        let app = rust.join("app");
        let dep = rust.join("dep");
        for member in [&app, &dep] {
            fs::create_dir_all(member.join("src")).unwrap();
        }
        fs::write(
            rust.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"app\", \"dep\"]\n",
        )
        .unwrap();
        fs::write(
            app.join("Cargo.toml"),
            "[package]\nname = \"fixture-app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             [dependencies]\nfixture-dep = { path = \"../dep\" }\n",
        )
        .unwrap();
        fs::write(
            dep.join("Cargo.toml"),
            "[package]\nname = \"fixture-dep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(
            app_source(&self.repo),
            "pub fn value() -> u32 { fixture_dep::value() }\n",
        )
        .unwrap();
        fs::write(dep_source(&self.repo), "pub fn value() -> u32 { 1 }\n").unwrap();
        self.commit();
    }

    fn assert_idle(&self) {
        assert!(live_slot_owners_in(&self.dirs).unwrap().is_empty());
        for dir in [&self.dirs[0], &self.home.join("locks")] {
            for name in ["check-slot.json", "check-slot-2.json"] {
                assert!(!dir.join(name).exists(), "{name} in {}", dir.display());
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = clear_export(&self.root);
    }
}

#[derive(Default)]
struct Request<'a> {
    checks: &'a [&'a str],
    verify: &'a [&'a str],
    extra: Option<&'a BTreeMap<String, String>>,
    slots: Option<&'a OsStr>,
}

fn run(
    fixture: &Fixture,
    git: &Git,
    journal: &mut Journal,
    request: Request<'_>,
) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
    run_with_export(fixture, git, journal, request, |git, tree, staging| {
        git.checkout_for_checks(tree, staging)
    })
}

fn run_with_export(
    fixture: &Fixture,
    git: &Git,
    journal: &mut Journal,
    request: Request<'_>,
    export: impl FnOnce(&Git, &str, &Path) -> Result<()>,
) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
    let tree = git.rev("HEAD^{tree}").unwrap();
    let paths = ProjectPaths::new(&fixture.home, git).unwrap();
    let logs = journal.file("logs");
    let checks: Vec<String> = request.checks.iter().map(|cmd| (*cmd).into()).collect();
    let verify: Vec<String> = request.verify.iter().map(|cmd| (*cmd).into()).collect();
    let batch = CheckBatch {
        step: STEP,
        round: 1,
        attempt: 1,
        tree: &tree,
        head: None,
        logs: &logs,
        limit: Duration::from_secs(8),
        environment: CommandEnvironment {
            repo: None,
            extra: request.extra,
        },
        checks: ("checks", &checks),
        verify: ("verify", &verify),
    };
    batch.run_admitted_production_in(
        &fixture.home,
        journal,
        &paths,
        &["rust/target".into()],
        None,
        (&[], &[]),
        &[],
        (&fixture.dirs, false, request.slots),
        |staging| export(git, &tree, staging),
    )
}

struct Completed {
    checkout: PathBuf,
    target: PathBuf,
    evidence: Vec<Value>,
}

fn finished(result: Result<(CheckOutcome, Option<[PathBuf; 2]>)>) -> Completed {
    let (outcome, places) = result.unwrap();
    let CheckOutcome::Finished { checkout, evidence } = outcome else {
        panic!("check did not finish");
    };
    let [parent, cache] = places.unwrap();
    assert_eq!(checkout, parent.join("checkout"));
    for item in &evidence {
        let log = fs::read_to_string(item["log"].as_str().unwrap()).unwrap();
        assert_eq!(item["exitCode"], 0, "{item}\n{log}");
    }
    Completed {
        checkout,
        target: cache.join("check").join("target"),
        evidence,
    }
}

fn log(completed: &Completed, index: usize) -> String {
    fs::read_to_string(completed.evidence[index]["log"].as_str().unwrap()).unwrap()
}

fn assert_target(completed: &Completed, index: usize) {
    assert_eq!(
        Path::new(log(completed, index).lines().next().unwrap()),
        completed.target
    );
}

fn events(journal: &Journal, kind: &str) -> Vec<Value> {
    journal
        .events()
        .iter()
        .filter(|event| event["kind"] == kind)
        .cloned()
        .collect()
}

fn assert_commands(journal: &Journal, completed: &Completed, count: usize) {
    let starts = events(journal, "check started");
    let ends = events(journal, "check ended");
    assert_eq!(starts.len(), count);
    assert_eq!(ends.len(), count);
    let intent = journal.last("intent", STEP, 1).unwrap();
    for (i, (start, end)) in starts.iter().zip(&ends).enumerate() {
        assert_eq!(start["commandIndex"], i + 1);
        assert_eq!(end["commandIndex"], i + 1);
        assert!(start["pid"].as_u64().is_some_and(|pid| pid > 0));
        assert_eq!(start["pid"], end["pid"]);
        assert_eq!(start["tree"], intent["tree"]);
        assert_eq!(end["tree"], intent["tree"]);
        assert!(intent["seq"].as_u64().unwrap() < start["seq"].as_u64().unwrap());
        assert!(start["seq"].as_u64().unwrap() < end["seq"].as_u64().unwrap());
        assert_eq!(end["result"]["log"], completed.evidence[i]["log"]);
    }
}

fn assert_unknown(result: Result<(CheckOutcome, Option<[PathBuf; 2]>)>, reason: &str) {
    let (outcome, places) = result.unwrap();
    assert!(matches!(outcome, CheckOutcome::Unknown(why) if why == reason));
    assert!(places.is_none());
}

fn app_source(root: &Path) -> PathBuf {
    root.join("rust").join("app").join("src").join("lib.rs")
}

fn dep_source(root: &Path) -> PathBuf {
    root.join("rust").join("dep").join("src").join("lib.rs")
}

fn mtime(path: PathBuf) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

fn artifacts(completed: &Completed) -> BTreeMap<String, bool> {
    let mut artifacts = BTreeMap::new();
    for line in log(completed, 0).lines().skip(1) {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if message["reason"] != "compiler-artifact" {
            continue;
        }
        let name = message["target"]["name"].as_str().unwrap();
        let fresh = message["fresh"].as_bool().unwrap();
        let filenames = message["filenames"].as_array().unwrap();
        assert!(!filenames.is_empty());
        for filename in filenames {
            let path = Path::new(filename.as_str().unwrap());
            assert!(path.starts_with(&completed.target), "{}", path.display());
            assert!(path.is_file(), "{}", path.display());
        }
        assert!(artifacts.insert(name.into(), fresh).is_none());
    }
    assert_eq!(artifacts.len(), 2, "{artifacts:?}");
    artifacts
}

fn cargo_run(fixture: &Fixture, git: &Git, id: &str) -> (Completed, Value) {
    let mut journal = fixture.journal(id);
    let extra = BTreeMap::from([("CARGO_BUILD_JOBS".into(), "4".into())]);
    let completed = finished(run(
        fixture,
        git,
        &mut journal,
        Request {
            checks: &[CARGO],
            extra: Some(&extra),
            slots: Some(OsStr::new("2")),
            ..Request::default()
        },
    ));
    assert_target(&completed, 0);
    assert_commands(&journal, &completed, 1);
    let intent = journal.last("intent", STEP, 1).unwrap();
    assert_eq!(intent["cargoTargetPolicy"], "managed-v1");
    (completed, intent.clone())
}

#[test]
fn ordinary_cacheful_commands_reuse_dev_artifacts_across_linked_worktrees() {
    let fixture = Fixture::new();
    fixture.install_workspace();
    let git = fixture.git();
    let top = git.run(&["rev-parse", "--show-toplevel"]).unwrap();
    let old = ProjectPaths::from_top(&fixture.home, top.trim_end_matches(['\r', '\n'])).unwrap();
    let primary = ProjectPaths::new(&fixture.home, &git).unwrap();
    assert_eq!(primary.cache, old.cache);

    let linked = fixture.root.join("linked");
    git.run(&[
        "worktree",
        "add",
        "--quiet",
        "--detach",
        linked.to_str().unwrap(),
        "HEAD",
    ])
    .unwrap();
    let linked_git = Git::new(&linked);
    let linked_paths = ProjectPaths::new(&fixture.home, &linked_git).unwrap();
    assert_eq!(linked_paths.cache, primary.cache);

    let clone = fixture.root.join("clone");
    git.run(&[
        "clone",
        "--quiet",
        "--no-local",
        ".",
        clone.to_str().unwrap(),
    ])
    .unwrap();
    let clone_git = Git::new(&clone);
    let clone_paths = ProjectPaths::new(&fixture.home, &clone_git).unwrap();
    assert_ne!(clone_paths.cache, primary.cache);

    let (cold, cold_intent) = cargo_run(&fixture, &git, "cold");
    assert!(!artifacts(&cold)["fixture_app"]);
    assert!(!artifacts(&cold)["fixture_dep"]);
    let app_before = mtime(app_source(&cold.checkout));
    let dep_before = mtime(dep_source(&cold.checkout));

    let (warm, warm_intent) = cargo_run(&fixture, &linked_git, "warm");
    assert_eq!(warm.target, cold.target);
    assert_eq!(warm.checkout, cold.checkout);
    assert_eq!(mtime(app_source(&warm.checkout)), app_before);
    assert_eq!(mtime(dep_source(&warm.checkout)), dep_before);
    assert!(artifacts(&warm).values().all(|&fresh| fresh));

    fs::write(
        app_source(&fixture.repo),
        "pub fn value() -> u32 { fixture_dep::value() + 1 }\n",
    )
    .unwrap();
    fixture.commit();
    let (changed, changed_intent) = cargo_run(&fixture, &git, "changed");
    assert_eq!(changed.target, warm.target);
    assert_eq!(changed.checkout, warm.checkout);
    assert_eq!(mtime(dep_source(&changed.checkout)), dep_before);
    let changed_artifacts = artifacts(&changed);
    assert!(!changed_artifacts["fixture_app"]);
    assert!(changed_artifacts["fixture_dep"]);
    assert_eq!(
        Git::new(&changed.checkout).rev("HEAD^{tree}").unwrap(),
        git.rev("HEAD^{tree}").unwrap()
    );

    let (separate, separate_intent) = cargo_run(&fixture, &clone_git, "separate");
    assert_ne!(separate.checkout, warm.checkout);
    assert_ne!(separate.target, warm.target);
    assert!(artifacts(&separate).values().all(|&fresh| !fresh));

    let receipts = [
        (&cold, cold_intent),
        (&warm, warm_intent),
        (&changed, changed_intent),
        (&separate, separate_intent),
    ];
    for (index, (completed, intent)) in receipts.iter().enumerate() {
        assert!(intent["workspaceId"]
            .as_str()
            .is_some_and(|id| !id.is_empty()));
        for (previous, old_intent) in &receipts[..index] {
            assert_ne!(intent["workspaceId"], old_intent["workspaceId"]);
            assert_ne!(completed.evidence[0]["log"], previous.evidence[0]["log"]);
        }
    }
    fixture.assert_idle();
}

#[test]
fn exact_prefix_uses_the_recorded_target_or_starts_nothing() {
    let fixture = Fixture::new();
    let git = fixture.git();
    let mut journal = fixture.journal("prefix");
    let first = finished(run(
        &fixture,
        &git,
        &mut journal,
        Request {
            checks: &[MAKE_PAYLOAD],
            ..Request::default()
        },
    ));
    assert_target(&first, 0);
    let first_intent = journal.last("intent", STEP, 1).unwrap().clone();
    let both = || Request {
        checks: &[MAKE_PAYLOAD],
        verify: &["test -f \"$CARGO_TARGET_DIR/payload\" && printf '%s\\n' \"$CARGO_TARGET_DIR\""],
        ..Request::default()
    };
    let held_aside = first.target.with_file_name("held-aside");
    fs::rename(&first.target, &held_aside).unwrap();
    fs::create_dir(&first.target).unwrap();
    let marker = "zodchi-cargo-owner.json";
    fs::copy(held_aside.join(marker), first.target.join(marker)).unwrap();
    assert_unknown(
        run_with_export(&fixture, &git, &mut journal, both(), |_, _, _| {
            panic!("a prefix must not export")
        }),
        "the managed Cargo target of the completed commands was replaced or is unsafe",
    );
    assert_eq!(events(&journal, "check started").len(), 1);

    clear_export(&first.target).unwrap();
    fs::rename(held_aside, &first.target).unwrap();
    let resumed = finished(run_with_export(
        &fixture,
        &git,
        &mut journal,
        both(),
        |_, _, _| panic!("a prefix must not export"),
    ));
    assert_eq!(resumed.evidence[0], first.evidence[0]);
    assert_target(&resumed, 1);
    assert_commands(&journal, &resumed, 2);
    assert_eq!(journal.last("intent", STEP, 1).unwrap(), &first_intent);

    clear_export(&first.target).unwrap();
    clear_export(&first.checkout).unwrap();
    let replayed = finished(run_with_export(
        &fixture,
        &git,
        &mut journal,
        both(),
        |_, _, _| panic!("complete evidence must not export"),
    ));
    assert_eq!(replayed.evidence, resumed.evidence);
    assert_commands(&journal, &replayed, 2);
    assert!(!first.target.exists());
    fixture.assert_idle();
}

#[test]
fn explicit_target_wins_and_a_declared_in_tree_cache_stays_in_place() {
    let fixture = Fixture::new();
    let git = fixture.git();
    let external = fixture.root.join("external");
    fs::create_dir(&external).unwrap();
    let key = if cfg!(windows) {
        "cargo_target_dir"
    } else {
        "CARGO_TARGET_DIR"
    };
    let extra = BTreeMap::from([(key.into(), external.display().to_string())]);
    let cmd = format!(
        "printf '%s\\n' \"${key}\" && mkdir -p rust/target && \
         printf 'old\\n' > rust/target/sentinel && printf 'outside\\n' > \"${key}/sentinel\""
    );
    let mut first = fixture.journal("explicit-first");
    let initial = finished(run(
        &fixture,
        &git,
        &mut first,
        Request {
            checks: &[&cmd],
            extra: Some(&extra),
            ..Request::default()
        },
    ));
    assert_eq!(Path::new(log(&initial, 0).trim()), external);
    assert!(!initial.target.exists());
    assert!(first
        .last("intent", STEP, 1)
        .unwrap()
        .get("cargoTargetPolicy")
        .is_none());

    let in_tree = initial.checkout.join("rust").join("target");
    let sentinel = in_tree.join("sentinel");
    let before = mtime(sentinel.clone());
    #[cfg(windows)]
    let held = {
        use std::os::windows::fs::OpenOptionsExt;

        fs::OpenOptions::new()
            .read(true)
            .share_mode(0x3)
            .open(&sentinel)
            .unwrap()
    };
    let mut second = fixture.journal("explicit-second");
    let reused = finished(run(
        &fixture,
        &git,
        &mut second,
        Request {
            checks: &["cat rust/target/sentinel"],
            extra: Some(&extra),
            ..Request::default()
        },
    ));
    #[cfg(windows)]
    drop(held);
    assert_eq!(reused.checkout, initial.checkout);
    assert_eq!(log(&reused, 0).trim(), "old");
    assert_eq!(mtime(sentinel), before);

    fs::create_dir_all(fixture.repo.join("rust").join("target")).unwrap();
    fs::write(
        fixture.repo.join("rust").join("target").join("tracked"),
        "source",
    )
    .unwrap();
    git.run(&["add", "--force", "--", "rust/target/tracked"])
        .unwrap();
    fixture.commit();
    let mut third = fixture.journal("explicit-third");
    let changed = finished(run(
        &fixture,
        &git,
        &mut third,
        Request {
            checks: &["cat rust/target/tracked && test ! -e rust/target/sentinel"],
            extra: Some(&extra),
            ..Request::default()
        },
    ));
    assert_eq!(changed.checkout, initial.checkout);
    assert_eq!(log(&changed, 0).trim(), "source");
    assert_eq!(
        fs::read_to_string(external.join("sentinel")).unwrap(),
        "outside\n"
    );
    assert!(!changed.target.exists());
}

#[test]
fn a_failed_stage_does_not_run_or_replace_the_published_workspace() {
    let fixture = Fixture::new();
    let git = fixture.git();
    let mut first = fixture.journal("published");
    let published = finished(run(
        &fixture,
        &git,
        &mut first,
        Request {
            checks: &[MAKE_PAYLOAD],
            ..Request::default()
        },
    ));
    let marker = published
        .checkout
        .join(".git")
        .join("zodchi-check-workspace.json");
    let marker_before = fs::read(&marker).unwrap();
    let owner = published.target.join("zodchi-cargo-owner.json");
    let owner_before = fs::read(&owner).unwrap();

    let mut next = fixture.journal("failed-stage");
    let result = run_with_export(
        &fixture,
        &git,
        &mut next,
        Request {
            checks: &[PRINT_TARGET],
            ..Request::default()
        },
        |git, tree, staging| {
            git.checkout_for_checks(tree, staging)?;
            fail("fixture interrupted export")
        },
    );
    assert_eq!(
        result.err().unwrap().to_string(),
        "fixture interrupted export"
    );
    assert!(events(&next, "check started").is_empty());
    assert_eq!(fs::read(marker).unwrap(), marker_before);
    assert_eq!(fs::read(owner).unwrap(), owner_before);
    fixture.assert_idle();
}

#[cfg(windows)]
#[test]
fn a_held_old_source_leaf_blocks_publication_without_redirecting_the_check() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new();
    let git = fixture.git();
    let mut first = fixture.journal("before-held");
    let published = finished(run(
        &fixture,
        &git,
        &mut first,
        Request {
            checks: &[PRINT_TARGET],
            ..Request::default()
        },
    ));
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0x3)
        .open(published.checkout.join("input"))
        .unwrap();
    fs::write(fixture.repo.join("input"), "replacement\n").unwrap();
    fixture.commit();
    let mut next = fixture.journal("held-source");
    let request = || Request {
        checks: &[PRINT_TARGET],
        ..Request::default()
    };
    let result = run(&fixture, &git, &mut next, request());
    assert!(result
        .err()
        .unwrap()
        .to_string()
        .starts_with("Cannot clear the previous check export "));
    assert!(events(&next, "check started").is_empty());
    assert!(!published
        .checkout
        .join(".git")
        .join("zodchi-check-workspace.json")
        .exists());
    drop(held);

    let repaired = finished(run(&fixture, &git, &mut next, request()));
    assert_eq!(repaired.checkout, published.checkout);
    assert_eq!(repaired.target, published.target);
    assert_target(&repaired, 0);
    assert_commands(&next, &repaired, 1);
    fixture.assert_idle();
}

#[test]
fn unowned_unsafe_active_and_future_fenced_targets_go_cold_in_place() {
    let fixture = Fixture::new();
    let git = fixture.git();
    let paths = ProjectPaths::new(&fixture.home, &git).unwrap();
    let target = paths.cache.join("check").join("target");
    let payload = target.join("payload");
    let owner = target.join("zodchi-cargo-owner.json");
    let outside = fixture.root.join("outside");
    fs::write(&outside, "keep").unwrap();
    fs::create_dir_all(&target).unwrap();
    fs::hard_link(&outside, target.join("unowned")).unwrap();
    for (id, discarded) in [
        ("unowned", "unowned"),
        ("unsafe", "escape"),
        ("active", "payload"),
        ("future", "payload"),
        ("future-artifact", "payload"),
    ] {
        match id {
            "unsafe" => fs::hard_link(&outside, target.join("escape")).unwrap(),
            "active" => {
                let mut record = read_stored(&owner).unwrap();
                record["settledAt"] = Value::Null;
                write_json_atomic(&owner, &record).unwrap();
            }
            "future" => {
                let mut record = read_stored(&owner).unwrap();
                record["settledAt"] = json!(SystemTime::now() + Duration::from_secs(3600));
                write_json_atomic(&owner, &record).unwrap();
                fs::write(fixture.repo.join("input"), "new after clock rollback\n").unwrap();
                fixture.commit();
            }
            "future-artifact" => {
                fs::File::options()
                    .write(true)
                    .open(&payload)
                    .unwrap()
                    .set_modified(SystemTime::now() + Duration::from_secs(3600))
                    .unwrap();
                fs::write(fixture.repo.join("input"), "changed after settlement\n").unwrap();
                fixture.commit();
            }
            _ => {}
        }
        let mut journal = fixture.journal(id);
        let cmd = format!(
            "test ! -e \"$CARGO_TARGET_DIR/{discarded}\" && \
             printf '%s\\n' \"$CARGO_TARGET_DIR\" && printf payload > \"$CARGO_TARGET_DIR/payload\""
        );
        let completed = finished(run(
            &fixture,
            &git,
            &mut journal,
            Request {
                checks: &[&cmd],
                ..Request::default()
            },
        ));
        assert_eq!(completed.target, target);
        assert_target(&completed, 0);
        assert!(payload.is_file());
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
    }
    fixture.assert_idle();
}

fn wait_for(mut ready: impl FnMut() -> bool, what: &str) {
    let backstop = Instant::now() + Duration::from_secs(7);
    while !ready() {
        assert!(Instant::now() < backstop, "never observed {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

struct Release(PathBuf);

impl Drop for Release {
    fn drop(&mut self) {
        let _ = fs::write(&self.0, "");
    }
}

fn overlap(slots: Option<&'static OsStr>) {
    let fixture = Arc::new(Fixture::new());
    write_json_atomic(
        &fixture.home.join("flow.json"),
        &json!({ "cacheLimitGb": 0 }),
    )
    .unwrap();
    let mut first = fixture.journal("holder");
    let mut second = fixture.journal("second");
    let (observer, _) = Journal::open(&fixture.home, "second").unwrap();
    let logs = first.file("logs");
    let release = Release(logs.join("release"));
    let holder = {
        let fixture = Arc::clone(&fixture);
        thread::spawn(move || {
            finished(run(
                &fixture,
                &fixture.git(),
                &mut first,
                Request {
                    checks: &[HOLD],
                    slots,
                    ..Request::default()
                },
            ))
        })
    };
    wait_for(|| logs.join("ready").is_file(), "the first command's gate");
    let contender = {
        let fixture = Arc::clone(&fixture);
        thread::spawn(move || {
            finished(run(
                &fixture,
                &fixture.git(),
                &mut second,
                Request {
                    checks: &[MAKE_PAYLOAD],
                    slots,
                    ..Request::default()
                },
            ))
        })
    };
    {
        wait_for(
            || {
                observer.snapshot().unwrap().iter().any(|event| {
                    event["kind"] == "waiting for the check slot" && event["holder"] == "holder"
                })
            },
            "the second run's durable wait",
        );
        assert!(observer
            .snapshot()
            .unwrap()
            .iter()
            .all(|event| event["kind"] != "check started"));
        drop(release);
        let first = holder.join().unwrap();
        let second = contender.join().unwrap();
        assert_target(&first, 0);
        assert_target(&second, 0);
        assert_eq!(first.checkout, second.checkout);
        assert_eq!(first.target, second.target);
        assert!(!second.target.exists());
    }
    fixture.assert_idle();
}

#[test]
fn default_admission_waits_and_sweeps_only_after_settlement() {
    overlap(None);
}

#[test]
fn opted_in_lanes_wait_for_the_shared_workspace() {
    overlap(Some(OsStr::new("2")));
}

#[test]
fn artifact_validation_is_bounded_per_operation_and_allows_internal_hard_links() {
    let fixture = Fixture::new();
    let root = fixture.root.join("artifacts");
    let sub = root.join("sub");
    fs::create_dir_all(&sub).unwrap();
    const ROWS: usize = 128;
    for i in 0..ROWS {
        fs::write(sub.join(i.to_string()), "data").unwrap();
    }
    fs::hard_link(sub.join("0"), root.join("internal")).unwrap();

    let mut seen = BTreeMap::new();
    let safe = inspect_artifact_tree(&root, |operation| {
        let budget = match operation {
            CargoTreeOp::ReadDir => 2,
            CargoTreeOp::Entry => ROWS + 2,
            CargoTreeOp::FileIdentity => ROWS + 1,
            CargoTreeOp::LinkGroup => ROWS,
        };
        let count = seen.entry(operation).or_insert(0);
        *count += 1;
        if *count > budget {
            return fail(format!(
                "{operation:?}: rows {ROWS}, actual {count}, budget {budget}"
            ));
        }
        Ok(())
    })
    .unwrap();
    assert!(safe.is_some());
    assert_eq!(seen[&CargoTreeOp::ReadDir], 2);
    assert_eq!(seen[&CargoTreeOp::Entry], ROWS + 2);
    assert_eq!(seen[&CargoTreeOp::FileIdentity], ROWS + 1);

    let outside = fixture.root.join("external-link");
    fs::hard_link(sub.join("0"), &outside).unwrap();
    assert_eq!(inspect_artifact_tree(&root, |_| Ok(())).unwrap(), None);
    assert_eq!(fs::read_to_string(outside).unwrap(), "data");
}

fn handoff_plan(cache: &[&str]) -> crate::verify::Plan {
    crate::verify::Plan::from_pin(
        &json!({
            "checks": [], "checkSource": "checks", "verify": [],
            "verifySource": "args.verify", "fullLocal": [], "fullInCi": false,
            "checkEnvTemplate": {}, "cache": cache,
        }),
        None,
    )
    .unwrap()
}

#[test]
fn successful_preparation_preserves_warm_cargo_artifacts() {
    let fixture = Fixture::new();
    fixture.install_workspace();
    let git = fixture.git();
    let (first, _) = cargo_run(&fixture, &git, "before-preparation");
    let source_time = mtime(dep_source(&first.checkout));
    let tree = git.rev("HEAD^{tree}").unwrap();
    let parent = git.rev("HEAD^").unwrap();
    let paths = ProjectPaths::new(&fixture.home, &git).unwrap();
    let mut journal = fixture.journal("preparation");
    let logs = journal.file("logs");
    let commands = vec![String::from(":")];
    let batch = CheckBatch {
        step: "preparation",
        round: 1,
        attempt: 1,
        tree: &tree,
        head: None,
        logs: &logs,
        limit: Duration::from_secs(8),
        environment: CommandEnvironment {
            repo: None,
            extra: None,
        },
        checks: ("checks", &commands),
        verify: ("verify", &[]),
    };
    batch
        .run_preparation_admitted(
            &mut journal,
            (&fixture.home, &paths, &handoff_plan(&[])),
            |stage| {
                git.checkout_for_checks(&tree, stage)?;
                Git::new(stage).run(&["update-ref", "HEAD", &parent])?;
                Ok(())
            },
            |checkout, evidence| {
                assert_eq!(evidence[0]["exitCode"], 0);
                assert_eq!(Git::new(checkout).rev("HEAD")?, parent);
                assert_eq!(
                    fs::read(checkout.join(".git").join("zodchi-check-cache.json"))?,
                    b"[]"
                );
                assert!(!checkout
                    .join(".git")
                    .join("zodchi-check-inventory.json")
                    .exists());
                Ok(json!({}))
            },
        )
        .unwrap();
    let (after, _) = cargo_run(&fixture, &git, "after-preparation");
    assert_eq!(first.target, after.target);
    assert_eq!(source_time, mtime(dep_source(&after.checkout)));
    assert!(artifacts(&after).values().all(|fresh| *fresh));
}

#[test]
fn preparation_build_from_edited_source_is_rebuilt_for_the_pinned_tree() {
    use std::cell::Cell;

    fn app_freshness_stamp(target: &CargoTarget) -> Result<PathBuf> {
        // Cargo's intermediate directory layout varies by version and target triple.
        let mut dirs = vec![target.path().to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let kind = entry.file_type()?;
                if kind.is_dir() {
                    dirs.push(entry.path());
                } else if kind.is_file() && entry.file_name() == "dep-lib-fixture_app" {
                    return Ok(entry.path());
                }
            }
        }
        fail(format!(
            "Missing fixture_app source freshness stamp under {}",
            target.path().display()
        ))
    }

    let fixture = Fixture::new();
    fixture.install_workspace();
    let git = fixture.git();
    let tree = git.rev("HEAD^{tree}").unwrap();
    let paths = ProjectPaths::new(&fixture.home, &git).unwrap();
    let stamp = Cell::new(None);
    let export = |stage: &Path| {
        git.checkout_for_checks(&tree, stage)?;
        if let Some(time) = stamp.get() {
            fs::File::options()
                .write(true)
                .open(app_source(stage))?
                .set_modified(time)?;
        }
        Ok(())
    };
    let mut preparation = fixture.journal("build-edited");
    let logs = preparation.file("logs");
    let commands = [format!(
        "printf 'pub fn value() -> u32 {{ 9 }}\\n' > rust/app/src/lib.rs && {CARGO}"
    )];
    let batch = CheckBatch {
        step: "preparation",
        round: 1,
        attempt: 1,
        tree: &tree,
        head: None,
        logs: &logs,
        limit: Duration::from_secs(8),
        environment: CommandEnvironment {
            repo: None,
            extra: None,
        },
        checks: ("checks", &commands),
        verify: ("verify", &[]),
    };
    batch
        .run_preparation_admitted(
            &mut preparation,
            (&fixture.home, &paths, &handoff_plan(&[])),
            export,
            |checkout, evidence| {
                assert_eq!(evidence[0]["exitCode"], 0);
                assert_eq!(
                    fs::read_to_string(app_source(checkout))?,
                    "pub fn value() -> u32 { 9 }\n"
                );
                // Stage the restored file at the same clock tick as Cargo's build.
                let output = fs::read_to_string(evidence[0]["log"].as_str().unwrap())?;
                output
                    .lines()
                    .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                    .find(|value| {
                        value["reason"] == "compiler-artifact"
                            && value["target"]["name"] == "fixture_app"
                    })
                    .expect("application artifact");
                let dep_info = app_freshness_stamp(&CargoTarget::new(&paths.cache))?;
                fs::File::options()
                    .write(true)
                    .open(&dep_info)?
                    .set_modified(SystemTime::now())?;
                stamp.set(Some(mtime(dep_info)));
                Ok(json!({}))
            },
        )
        .unwrap();

    let mut next = fixture.journal("restore-pinned");
    let restored = finished(run_with_export(
        &fixture,
        &git,
        &mut next,
        Request {
            checks: &[CARGO],
            ..Request::default()
        },
        |_, _, stage| export(stage),
    ));
    assert_eq!(
        fs::read(app_source(&restored.checkout)).unwrap(),
        fs::read(app_source(&fixture.repo)).unwrap()
    );
    assert!(!artifacts(&restored)["fixture_app"]);
    let (unchanged, _) = cargo_run(&fixture, &git, "reuse-pinned");
    assert!(artifacts(&unchanged).values().all(|fresh| *fresh));
}

#[test]
fn formatter_handoff_preserves_warm_artifacts_across_rounds() {
    let fixture = Fixture::new();
    fixture.install_workspace();
    let git = fixture.git();
    let (first, _) = cargo_run(&fixture, &git, "before-formatter");
    let tree = git.rev("HEAD^{tree}").unwrap();
    let paths = ProjectPaths::new(&fixture.home, &git).unwrap();
    let plan = handoff_plan(&[]);
    for id in ["formatter-one", "formatter-two"] {
        let mut journal = fixture.journal(id);
        let logs = journal.file("logs");
        let batch = CheckBatch {
            step: STEP,
            round: 1,
            attempt: 1,
            tree: &tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs(60),
            environment: CommandEnvironment {
                repo: None,
                extra: None,
            },
            checks: ("checks", &[]),
            verify: ("verify", &[]),
        };
        let mut lane = batch
            .hold_candidate_lane(&fixture.home, &mut journal, &paths, &plan)
            .unwrap()
            .unwrap();
        batch
            .export_for_candidate_formatter(&mut lane, &plan, |stage| {
                git.checkout_for_checks(&tree, stage)
            })
            .unwrap();
        let owner = first.target.join("zodchi-cargo-owner.json");
        let active = read_stored(&owner).unwrap();
        assert!(active["settledAt"].is_null());
        let formatter = crate::checks::TimedCheck {
            id: "format".into(),
            cmd: PRINT_TARGET.into(),
            timeout_sec: 8,
        };
        let formatted = batch
            .run_candidate_formatter(&mut lane, &mut journal, &plan, "formatter", &formatter)
            .unwrap();
        assert_eq!(formatted["exitCode"], 0);
        let output = fs::read_to_string(formatted["log"].as_str().unwrap()).unwrap();
        assert_eq!(Path::new(output.trim()), first.target);
        let check = crate::checks::TimedCheck {
            id: "cargo".into(),
            cmd: CARGO.into(),
            timeout_sec: 60,
        };
        let result = batch.run_on_candidate_lane(
            lane,
            &mut journal,
            &paths,
            &plan,
            &[check],
            |_| Ok(()),
            |stage| git.checkout_for_checks(&tree, stage),
        );
        let completed = finished(result);
        let settled = read_stored(&owner).unwrap();
        assert_eq!(settled["workspace"]["id"], active["workspace"]["id"]);
        assert_eq!(
            settled["workspace"]["id"],
            journal.last("intent", STEP, 1).unwrap()["workspaceId"]
        );
        assert!(!settled["settledAt"].is_null());
        assert_eq!(first.target, completed.target);
        assert!(artifacts(&completed).values().all(|fresh| *fresh));
    }
}

#[test]
fn formatter_cache_reaches_the_check_on_the_rebound_tree() {
    let fixture = Fixture::new();
    let git = fixture.git();
    let input_tree = git.rev("HEAD^{tree}").unwrap();
    let paths = ProjectPaths::new(&fixture.home, &git).unwrap();
    let plan = handoff_plan(&["rust/target"]);
    let mut journal = fixture.journal("formatter-cache");
    let logs = journal.file("logs");
    let commands = [String::from("cat rust/target/formatter-output")];
    let batch = CheckBatch {
        step: STEP,
        round: 1,
        attempt: 1,
        tree: &input_tree,
        head: None,
        logs: &logs,
        limit: Duration::from_secs(8),
        environment: CommandEnvironment {
            repo: None,
            extra: None,
        },
        checks: ("checks", &commands),
        verify: ("verify", &[]),
    };
    let mut lane = batch
        .hold_candidate_lane(&fixture.home, &mut journal, &paths, &plan)
        .unwrap()
        .unwrap();
    let checkout = batch
        .export_for_candidate_formatter(&mut lane, &plan, |stage| {
            git.checkout_for_checks(&input_tree, stage)
        })
        .unwrap();
    let formatter = crate::checks::TimedCheck {
        id: "format".into(),
        cmd: "mkdir -p rust/target && printf formatted > input && \
              cat input > rust/target/formatter-output"
            .into(),
        timeout_sec: 8,
    };
    let formatted = batch
        .run_candidate_formatter(&mut lane, &mut journal, &plan, "formatter", &formatter)
        .unwrap();
    assert_eq!(formatted["exitCode"], 0);

    fs::copy(checkout.join("input"), fixture.repo.join("input")).unwrap();
    fixture.commit();
    let head = git.rev("HEAD").unwrap();
    let output_tree = git.rev("HEAD^{tree}").unwrap();
    assert_ne!(input_tree, output_tree);
    let checks = CheckBatch {
        tree: &output_tree,
        ..batch
    };
    let completed = finished(checks.run_on_candidate_lane(
        lane,
        &mut journal,
        &paths,
        &plan,
        &[],
        |checkout| {
            Git::new(checkout).run(&["reset", "--mixed", &head])?;
            Ok(())
        },
        |stage| git.checkout_for_checks(&output_tree, stage),
    ));
    assert_eq!(log(&completed, 0), "formatted");

    fs::write(fixture.repo.join("input"), "next round").unwrap();
    fixture.commit();
    let mut next = fixture.journal("after-formatter-cache");
    finished(run(
        &fixture,
        &git,
        &mut next,
        Request {
            checks: &["test ! -e rust/target/formatter-output"],
            ..Request::default()
        },
    ));
}

#[test]
fn passing_formatter_and_failing_check_leave_the_round_unsettled() {
    let fixture = Fixture::new();
    let git = fixture.git();
    let tree = git.rev("HEAD^{tree}").unwrap();
    let paths = ProjectPaths::new(&fixture.home, &git).unwrap();
    let plan = handoff_plan(&[]);
    let mut journal = fixture.journal("failed-round");
    let logs = journal.file("logs");
    let commands = [String::from(
        "test -f \"$CARGO_TARGET_DIR/payload\" && exit 19",
    )];
    let batch = CheckBatch {
        step: STEP,
        round: 1,
        attempt: 1,
        tree: &tree,
        head: None,
        logs: &logs,
        limit: Duration::from_secs(8),
        environment: CommandEnvironment {
            repo: None,
            extra: None,
        },
        checks: ("checks", &commands),
        verify: ("verify", &[]),
    };
    let mut lane = batch
        .hold_candidate_lane(&fixture.home, &mut journal, &paths, &plan)
        .unwrap()
        .unwrap();
    batch
        .export_for_candidate_formatter(&mut lane, &plan, |stage| {
            git.checkout_for_checks(&tree, stage)
        })
        .unwrap();
    let formatter = crate::checks::TimedCheck {
        id: "format".into(),
        cmd: MAKE_PAYLOAD.into(),
        timeout_sec: 8,
    };
    let formatted = batch
        .run_candidate_formatter(&mut lane, &mut journal, &plan, "format", &formatter)
        .unwrap();
    assert_eq!(formatted["exitCode"], 0);
    let owner = paths
        .cache
        .join("check")
        .join("target")
        .join("zodchi-cargo-owner.json");
    let active = read_stored(&owner).unwrap();
    assert!(active["settledAt"].is_null());
    let (result, _) = batch
        .run_on_candidate_lane(
            lane,
            &mut journal,
            &paths,
            &plan,
            &[],
            |_| Ok(()),
            |stage| git.checkout_for_checks(&tree, stage),
        )
        .unwrap();
    let CheckOutcome::Finished { evidence, .. } = result else {
        panic!("missing check result")
    };
    assert_eq!(evidence[0]["exitCode"], 19);
    assert_eq!(read_stored(&owner).unwrap(), active);

    let mut next = fixture.journal("after-failed-round");
    finished(run(
        &fixture,
        &git,
        &mut next,
        Request {
            checks: &["test ! -e \"$CARGO_TARGET_DIR/payload\""],
            ..Request::default()
        },
    ));
}
