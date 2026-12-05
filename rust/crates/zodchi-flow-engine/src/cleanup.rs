//! Reclaim run-owned scratch and retire records only after checking their on-disk references.

mod builds;
mod check_scratch;
pub mod log_compaction;
mod maintenance;
mod package_records;
mod paths;
mod post_run;
mod run_cleanup;

use self::builds::*;
pub(crate) use self::builds::{scan_build_cache, sweep_build_cache};
use self::check_scratch::*;
pub fn cli(args: &[String]) -> Result<Exit> {
    let pins = if args.iter().any(|arg| arg == "--apply") {
        retained_plan_pins()
    } else {
        Vec::new()
    };
    let exit = maintenance::cli(args)?;
    release_retired_plan_pins(pins);
    if args.iter().any(|arg| arg == "--apply") {
        if let Ok(home) = zodchi_home() {
            if let Ok(dirs) = fs::read_dir(journal::flows_dir(&home)) {
                for entry in dirs.flatten() {
                    if let Some(id) = entry.file_name().to_str() {
                        if let Err(error) = log_compaction::compact_finished(id) {
                            eprintln!("Log compaction for {id}: {error}");
                        }
                    }
                }
            }
        }
    }
    Ok(exit)
}
// Capture pin locations before the journal retention sweep removes their plans.
fn retained_plan_pins() -> Vec<(PathBuf, String, PathBuf, String)> {
    let Ok(home) = zodchi_home() else {
        return Vec::new();
    };
    let Ok(dirs) = fs::read_dir(journal::flows_dir(&home)) else {
        return Vec::new();
    };
    let mut pins = Vec::new();
    for entry in dirs.flatten() {
        let path = entry.path();
        let (id, plans) = if is_retired_journal(&path) {
            match retired_journal(&path) {
                Ok(RetiredJournal::Identified(id)) => (id, path.join("journal/plans")),
                _ => continue,
            }
        } else {
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !journal::is_run_id(&id) {
                continue;
            }
            let Ok((journal, _)) = open_run(&home, &id) else {
                continue;
            };
            (id, journal.file("plans"))
        };
        if !checked(&plans)
            .ok()
            .flatten()
            .is_some_and(|meta| meta.is_dir() && !linked(&meta))
        {
            continue;
        }
        let Ok(files) = fs::read_dir(plans) else {
            continue;
        };
        for file in files.flatten() {
            let Ok(meta) = fs::symlink_metadata(file.path()) else {
                continue;
            };
            if linked(&meta) || !meta.is_file() {
                continue;
            }
            let Ok(bytes) = fs::read(file.path()) else {
                continue;
            };
            let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            let (Some(repository), Some(reference)) = (
                value["objectRepository"].as_str(),
                value["objectRef"].as_str(),
            ) else {
                continue;
            };
            if !reference.starts_with(&format!("refs/zodchi/plans/{id}/")) {
                continue;
            }
            pins.push((
                home.clone(),
                id.clone(),
                PathBuf::from(repository),
                reference.to_owned(),
            ));
        }
    }
    pins
}

fn release_retired_plan_pins(pins: Vec<(PathBuf, String, PathBuf, String)>) {
    for (home, id, repository, reference) in pins {
        if journal::flows_dir(&home).join(&id).exists()
            || retired_journal_exists(&home, &id).unwrap_or(true)
        {
            continue;
        }
        if let Ok(repo) = gix::open(&repository) {
            if let Ok(Some(pin)) = repo.try_find_reference(reference.as_str()) {
                if let Err(error) = pin.delete() {
                    eprintln!("Could not release retained plan for {id}: {error}");
                }
            }
        }
    }
}

#[cfg(test)]
use self::maintenance::*;
pub use self::package_records::note_package_home;
use self::package_records::*;
pub use self::paths::lock_shutdown;
use self::paths::*;
pub(crate) use self::paths::{checked, entries, lock_sources};
pub use self::post_run::after_run;
#[cfg(test)]
use self::post_run::*;
use self::run_cleanup::*;

use crate::{
    boundary::Exit,
    checks,
    journal::{self, Journal},
    writer_guard,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata, OpenOptions, TryLockError},
    io::{self, ErrorKind, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};
use zodchi_core::{
    config::{is_source_commit, user_home},
    job::has_unobserved_flow_responses,
    util::{fail, iso, now_ms, parse_iso_ms, sha256_hex, GatewayError, Result},
};

const WRITERS: &str = "flow-writers";
const BUILDS: &str = "dev-builds";
const PACKAGES: &str = "packages";
const LARGE: u64 = 100_000_000;
const DAY_MS: i128 = 86_400_000;
const USAGE: &str =
    "Usage: zodchi flow cleanup [--apply] [--journals] [--retention-days <n>] [--retention-hours <n>] [--claims]";

struct Options {
    apply: bool,
    journals: bool,
    claims: bool,
    retention_days: u16,
    retention_hours: u16,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            apply: false,
            journals: false,
            claims: false,
            retention_days: 14,
            retention_hours: 24,
        }
    }
}

/// A single metadata walk records size and candidates for both retention thresholds.
pub(crate) struct CacheScan {
    pub before: u64,
    files: Vec<(PathBuf, u64, SystemTime)>,
    /// Output folders with their entries and their last change before the sweep.
    dirs: Vec<(PathBuf, Vec<PathBuf>, SystemTime)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Writer,
    Candidate,
    CheckTemp,
    CheckStage,
    CheckCache,
    BuildCache,
    JournalTemp,
    WriterGuard,
    Journal,
    RetiredJournal,
    DevBuild,
    Claim,
    Pending,
}

struct Item {
    path: PathBuf,
    kind: Kind,
    run: Option<String>,
    bytes: u64,
    reason: &'static str,
    removed: bool,
    moved_to: Option<PathBuf>,
}

#[derive(Default)]
struct Report {
    items: Vec<Item>,
    kept: Vec<Item>,
    errors: Vec<String>,
    freed: u64,
    incomplete_scratch: BTreeSet<String>,
    external_scan_failed: bool,
}

#[derive(Clone, Copy)]
enum Decision {
    Keep(&'static str),
    Remove(&'static str),
}

const LIVE: &str = "run has a live worker or lock owner";
const SCRATCH_INCOMPLETE: &str = "some run scratch could not be checked or removed";
const AMBIGUOUS_HOME: &str = "owning journal home is unconfirmed for this package record";

#[derive(Default)]
struct Workers {
    active: bool,
    builds: BTreeSet<String>,
    unknown_build: bool,
}

struct Run {
    finished: bool,
    unobserved_gateway: bool,
    finished_at: Option<i128>,
    approved: Option<bool>,
    applied: bool,
    awaiting_application: bool,
    workers: Workers,
    pin: Option<String>,
    sources: BTreeSet<String>,
    dependencies: BTreeSet<String>,
    writer_blocked_tools: Option<Value>,
}

#[derive(Default)]
struct Runs {
    by_id: BTreeMap<String, (String, Option<Run>)>,
    retired: Vec<PathBuf>,
    sources: BTreeSet<String>,
    dependencies: BTreeSet<String>,
    errors: Vec<String>,
}

#[derive(Default)]
struct Packages {
    references: BTreeSet<String>,
    claim_items: Vec<(PathBuf, Kind, Decision)>,
    errors: Vec<String>,
}

enum ArchiveScope {
    Local,
    Shared { allow_legacy: bool },
}

struct PackageRoot {
    path: PathBuf,
    scope: ArchiveScope,
}

struct Builds {
    paths: Vec<PathBuf>,
    current: Option<String>,
    previous: Option<String>,
    live: BTreeSet<String>,
    pinned: BTreeSet<String>,
    unknown_worker: bool,
    selection_error: Option<String>,
}

enum RetiredJournal {
    Identified(String),
    Unidentified,
    Empty,
}

pub struct ClaimLock {
    dir: PathBuf,
    directory_id: String,
    owner: ClaimReceiptLease,
}

struct ClaimReceiptLease {
    file: File,
}

#[cfg(unix)]
impl Drop for ClaimReceiptLease {
    fn drop(&mut self) {
        // A concurrently forked child can still hold a duplicate descriptor.
        // Release the receipt even when the directory is busy and no ClaimLock was created.
        let _ = self.file.unlock();
    }
}

enum ClaimLockAttempt {
    Acquired(ClaimLock),
    Busy(String),
}

impl Drop for ClaimLock {
    fn drop(&mut self) {
        // A legacy writer may have replaced the directory after the lease elapsed.
        if fs::symlink_metadata(&self.dir)
            .is_ok_and(|meta| claim_lock_identity(&meta) == self.directory_id)
            && fs::remove_dir(&self.dir).is_ok()
        {
            let _ = self.owner.file.set_len(0);
        }
    }
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    pub(super) const OLD: &str = "2000-01-01T00:00:00.000Z";

    pub(super) struct Fixture {
        pub(super) root: PathBuf,
        pub(super) home: PathBuf,
        pub(super) temp: PathBuf,
    }

    impl Fixture {
        pub(super) fn new() -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("cleanup-{}", journal::new_run_id()));
            let home = root.join("home");
            let temp = root.join("temp");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir(&temp).unwrap();
            Self {
                root: root.canonicalize().unwrap(),
                home: home.canonicalize().unwrap(),
                temp: temp.canonicalize().unwrap(),
            }
        }

        pub(super) fn file(&self, path: &str, bytes: &[u8]) -> PathBuf {
            let path = self.home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        pub(super) fn json(&self, path: &str, value: Value) -> PathBuf {
            self.file(path, value.to_string().as_bytes())
        }

        pub(super) fn run(&self, id: &str, record: Value, event: Value) {
            self.json(&format!("flows/{id}/run.json"), record);
            self.file(
                &format!("flows/{id}/events.jsonl"),
                format!("{event}\n").as_bytes(),
            );
        }

        pub(super) fn expired(&self, id: &str) {
            self.run(
                id,
                json!({}),
                json!({"kind":"finished", "verdict":"changes_requested", "at":OLD}),
            );
            self.json(
                &format!("flows/{id}/result.json"),
                json!({"approved":false, "verdict":"changes_requested"}),
            );
        }

        pub(super) fn report(&self, options: Options) -> Report {
            self.report_with_slot(options, || Ok(Vec::new()))
        }

        pub(super) fn report_with_slot(
            &self,
            options: Options,
            slot_owners: impl Fn() -> Result<Vec<Value>>,
        ) -> Report {
            collect(&self.home, &self.temp, None, &options, slot_owners)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    pub(super) fn planned(report: &Report, path: &Path) -> bool {
        report.items.iter().any(|item| item.path == path)
    }

    const GUARD_TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const STAND_IN: &[u8] = b"stand-in";

    fn guard_fixture(f: &Fixture, id: &str, finished: bool) -> (PathBuf, PathBuf) {
        f.json(
            &format!("flows/{id}/run.json"),
            json!({
                "verificationPlan": {"writerBlockedTools": ["cargo", "rustc", "git"]},
            }),
        );
        let intent = json!({
            "kind": "intent", "step": "write", "round": 1, "attempt": 1,
            "writerBuildGuard": {"mode": "native", "token": GUARD_TOKEN, "sinceMs": 0},
        });
        let end = if finished {
            f.json(
                &format!("flows/{id}/result.json"),
                json!({"approved": false}),
            );
            json!({"kind": "finished", "verdict": "changes_requested", "at": OLD})
        } else {
            json!({"kind": "waiting", "reason": "outside claim"})
        };
        f.file(
            &format!("flows/{id}/events.jsonl"),
            format!("{intent}\n{end}\n").as_bytes(),
        );
        let suffix = std::env::consts::EXE_SUFFIX;
        let source = f.file(
            &format!("flows/{id}/{}/.stand-in{suffix}", writer_guard::BIN),
            STAND_IN,
        );
        let base = source.parent().unwrap();
        let token_dir = base.join(GUARD_TOKEN);
        fs::create_dir(&token_dir).unwrap();
        for alias in ["cargo", "rustc"] {
            fs::hard_link(&source, token_dir.join(format!("{alias}{suffix}"))).unwrap();
        }
        fs::copy(&source, token_dir.join(format!("git{suffix}"))).unwrap();
        let receipt = f.json(
            &format!("flows/{id}/writer-guard-inboxes/{GUARD_TOKEN}/{GUARD_TOKEN}.json"),
            json!({"tool": "cargo", "invokedAtMs": 1}),
        );
        (base.to_owned(), receipt)
    }

    #[test]
    fn finished_run_cleanup_reclaims_stand_ins_and_keeps_evidence() {
        let f = Fixture::new();
        let (automatic, automatic_receipt) = guard_fixture(&f, "automatic", true);
        let (manual, manual_receipt) = guard_fixture(&f, "manual", true);
        let bytes = 2 * STAND_IN.len() as u64;

        clean_finished(&f.home, &f.temp, "automatic").unwrap();
        assert!(!automatic.exists() && automatic_receipt.is_file());
        let (journal, _) = Journal::open(&f.home, "automatic").unwrap();
        let events = journal.snapshot().unwrap();
        assert!(events
            .iter()
            .any(|event| event["kind"] == writer_guard::DENIAL));
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], bytes);
        assert_eq!(cleanup["items"][0]["kind"], "writer-guard-bin");
        assert_eq!(cleanup["items"][0]["removed"], true);

        let preview = f.report(Options::default());
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 1);
        assert!(planned(&preview, &manual));
        assert_eq!(preview.items[0].bytes, bytes);
        assert_eq!(preview.freed, 0);
        assert!(manual.is_dir());
        let applied = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert_eq!(applied.freed, bytes);
        assert!(applied.items[0].removed);
        assert!(!manual.exists() && manual_receipt.is_file());
        assert!(f.home.join("flows/manual/result.json").is_file());
        assert!(f.report(Options::default()).items.is_empty());
    }

    #[test]
    fn finished_runs_reclaim_guard_files_left_before_the_first_intent() {
        let f = Fixture::new();
        let partial = b"partial copy";
        for id in ["interrupted-copy", "interrupted-aliases"] {
            f.expired(id);
            f.json(
                &format!("flows/{id}/run.json"),
                json!({"verificationPlan": {"writerBlockedTools": ["cargo", "rustc"]}}),
            );
            f.file(
                &format!("flows/{id}/{}/.{GUARD_TOKEN}.tmp", writer_guard::BIN),
                partial,
            );
        }

        clean_finished(&f.home, &f.temp, "interrupted-copy").unwrap();
        let (journal, _) = Journal::open(&f.home, "interrupted-copy").unwrap();
        assert!(!journal.file(writer_guard::BIN).exists());
        let events = journal.snapshot().unwrap();
        assert_eq!(events.last().unwrap()["bytesFreed"], partial.len() as u64);

        let id = "interrupted-aliases";
        let suffix = std::env::consts::EXE_SUFFIX;
        let source = f.file(
            &format!("flows/{id}/{}/.stand-in{suffix}", writer_guard::BIN),
            STAND_IN,
        );
        let base = source.parent().unwrap();
        let token = base.join("11111111111111111111111111111111");
        fs::create_dir(&token).unwrap();
        fs::hard_link(&source, token.join(format!("cargo{suffix}"))).unwrap();

        let bytes = (partial.len() + STAND_IN.len()) as u64;
        let preview = f.report(Options::default());
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 1);
        assert!(planned(&preview, base));
        assert_eq!(preview.items[0].bytes, bytes);

        let applied = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert!(applied
            .items
            .iter()
            .any(|item| { item.path == base && item.removed && item.bytes == bytes }));
        assert!(!base.parent().unwrap().exists());
    }

    #[test]
    fn guard_cleanup_rejects_unexpected_aliases_in_unjournaled_token_directories() {
        let f = Fixture::new();
        let id = "unknown-alias";
        f.expired(id);
        f.json(
            &format!("flows/{id}/run.json"),
            json!({"verificationPlan": {"writerBlockedTools": ["cargo"]}}),
        );
        let suffix = std::env::consts::EXE_SUFFIX;
        let alias = f.file(
            &format!(
                "flows/{id}/{}/{GUARD_TOKEN}/custom{suffix}",
                writer_guard::BIN
            ),
            b"unrelated file",
        );

        let report = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(report
            .errors
            .iter()
            .any(|error| { error.contains("Unexpected writer stand-in alias") }));
        assert_eq!(report.freed, 0);
        assert!(alias.is_file() && f.home.join(format!("flows/{id}/result.json")).is_file());
    }

    #[test]
    fn apply_keeps_the_guard_estimate_if_the_run_becomes_live() {
        let f = Fixture::new();
        let id = "new-worker";
        let (base, _) = guard_fixture(&f, id, true);
        let mut report = f.report(Options::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        let bytes = report.items[0].bytes;
        assert!(bytes > 0);

        f.json(
            &format!("flows/{id}/worker.json"),
            json!({"pid": std::process::id()}),
        );
        let options = Options {
            apply: true,
            ..Options::default()
        };
        apply(&f.home, None, &options, 0, &mut report, &|| Ok(Vec::new()));
        assert!(report.errors.iter().any(|error| error.contains(LIVE)));
        let json = report.json(true);
        assert_eq!(json["items"][0]["removed"], false);
        assert_eq!(json["items"][0]["sizeBytes"], bytes);
        assert_eq!(json["totalBytes"], bytes);
        assert_eq!(json["bytesFreed"], 0);
        assert!(base.is_dir());
    }

    #[test]
    fn waiting_live_and_open_claim_runs_keep_writer_stand_ins() {
        let f = Fixture::new();
        let (waiting, _) = guard_fixture(&f, "waiting", false);
        let (live, _) = guard_fixture(&f, "live", true);
        let (locked, _) = guard_fixture(&f, "locked", true);
        let (open, _) = guard_fixture(&f, "open-claim", true);
        f.json("flows/live/worker.json", json!({"pid": std::process::id()}));
        f.json(
            "flows/locked/lock/owner.json",
            json!({"pid": std::process::id()}),
        );
        f.json(
            "flows/open-claim/result.json",
            json!({"claimLeftOpen": "claim.json"}),
        );
        for id in ["waiting", "open-claim"] {
            clean_finished(&f.home, &f.temp, id).unwrap();
        }
        let report = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        for path in [waiting, live, locked, open] {
            assert!(path.join(GUARD_TOKEN).is_dir());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn linked_guard_paths_block_removal_and_allow_retry_after_restoring_ownership() {
        for link_base in [true, false] {
            let f = Fixture::new();
            let (base, receipt) = guard_fixture(&f, "linked", true);
            let link = if link_base {
                base.clone()
            } else {
                base.join(GUARD_TOKEN)
            };
            let outside = f.root.join("outside");
            fs::rename(&link, &outside).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            #[cfg(windows)]
            create_junction(&link, &outside).expect("junction fixture unavailable");

            let failed = f.report(Options {
                apply: true,
                journals: true,
                ..Options::default()
            });
            assert!(failed
                .errors
                .iter()
                .any(|error| error.contains("link or reparse point")));
            assert!(failed.items.is_empty());
            assert_eq!(failed.freed, 0);
            assert!(receipt.is_file() && fs::read_dir(&outside).unwrap().count() > 0);

            #[cfg(unix)]
            fs::remove_file(&link).unwrap();
            #[cfg(windows)]
            fs::remove_dir(&link).unwrap();
            fs::rename(&outside, &link).unwrap();
            let retried = f.report(Options {
                apply: true,
                ..Options::default()
            });
            assert!(retried.errors.is_empty(), "{:?}", retried.errors);
            assert_eq!(retried.freed, 2 * STAND_IN.len() as u64);
            assert!(!base.exists() && receipt.is_file());
        }
    }

    #[test]
    fn journal_retirement_counts_guard_files_once_and_ignores_external_hard_link_bytes() {
        let f = Fixture::new();
        let (base, receipt) = guard_fixture(&f, "old", true);
        let suffix = std::env::consts::EXE_SUFFIX;
        // The first alias has already been removed. An external link still names the source.
        fs::remove_file(base.join(GUARD_TOKEN).join(format!("cargo{suffix}"))).unwrap();
        let outside = f.root.join("outside-stand-in");
        fs::hard_link(base.join(format!(".stand-in{suffix}")), &outside).unwrap();
        let journal = base.parent().unwrap();
        let journal_bytes = [
            journal.join("run.json"),
            journal.join("result.json"),
            journal.join("events.jsonl"),
            receipt,
        ]
        .iter()
        .map(|path| fs::metadata(path).unwrap().len())
        .sum::<u64>();
        let bytes = journal_bytes + STAND_IN.len() as u64;

        let preview = f.report(Options {
            journals: true,
            ..Options::default()
        });
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 2);
        assert_eq!(preview.items[0].bytes, STAND_IN.len() as u64);
        assert_eq!(preview.json(false)["totalBytes"], bytes);
        let applied = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert_eq!(applied.freed, bytes);
        assert!(!journal.exists());
        assert_eq!(fs::read(outside).unwrap().as_slice(), STAND_IN);
    }

    #[test]
    fn build_sweep_only_removes_inactive_artifacts() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let old = f.file("flow-cache/repo/writer/target/debug/deps/old", b"old");
        let recent_access = f.file(
            "flow-cache/repo/writer/target/debug/build/recent",
            b"recent",
        );
        let fresh = f.file(
            "flow-cache/repo/writer/target/debug/incremental/fresh",
            b"fresh",
        );
        let source = f.file("flow-cache/repo/writer/src/lib.rs", b"source");
        let receipt = f.file("flow-cache/repo/writer/.git/receipt", b"receipt");
        let outside_output = f.file("flow-cache/repo/writer/target/debug/other/old", b"other");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&old, &recent_access, &source, &receipt, &outside_output] {
            let times = fs::FileTimes::new().set_modified(past).set_accessed(past);
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(times)
                .unwrap();
        }
        File::options()
            .write(true)
            .open(&recent_access)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(SystemTime::now()))
            .unwrap();
        assert!(std::process::Command::new("git")
            .arg("init")
            .arg(&root)
            .output()
            .unwrap()
            .status
            .success());
        let age = Duration::from_secs(24 * 3600);
        assert_eq!(sweep_build_cache(&root, age, false).unwrap(), 3);
        assert!(old.exists());
        assert_eq!(sweep_build_cache(&root, age, true).unwrap(), 3);
        assert!(!old.exists());
        for path in [&recent_access, &fresh, &source, &receipt, &outside_output] {
            assert!(path.exists(), "{}", path.display());
        }
    }

    #[test]
    fn build_sweep_preserves_tracked_artifacts() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let tracked = f.file(
            "flow-cache/repo/writer/target/debug/build/tracked",
            b"tracked",
        );
        let generated = f.file(
            "flow-cache/repo/writer/target/debug/build/generated",
            b"generated",
        );
        assert!(std::process::Command::new("git")
            .arg("init")
            .arg(&root)
            .output()
            .unwrap()
            .status
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["add", "-f", "target/debug/build/tracked"])
            .output()
            .unwrap()
            .status
            .success());
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&tracked, &generated] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
                .unwrap();
        }
        let age = Duration::from_secs(24 * 3600);
        assert_eq!(sweep_build_cache(&root, age, false).unwrap(), 9);
        assert_eq!(sweep_build_cache(&root, age, true).unwrap(), 9);
        assert!(tracked.exists());
        assert!(!generated.exists());
    }

    #[test]
    fn build_sweep_preserves_initialized_submodule() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let generated = f.file(
            "flow-cache/repo/writer/target/debug/build/generated",
            b"generated",
        );
        let source = f.file("submodule-source/checked-in", b"keep");
        let source_root = source.parent().unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(source_root, &["init"]);
        git(source_root, &["add", "checked-in"]);
        git(
            source_root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit",
                "-m",
                "fixture",
            ],
        );
        git(&root, &["init"]);
        // Git rejects a verbatim \\?\ path as a submodule URL; give it the plain drive spelling.
        let url = source_root
            .to_str()
            .unwrap()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/");
        git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-f",
                &url,
                "target/debug/build/module",
            ],
        );
        let module = root.join("target/debug/build/module");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&generated, &module.join("checked-in"), &module.join(".git")] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
                .unwrap();
        }
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            9
        );
        assert!(!generated.exists());
        assert!(module.join("checked-in").exists());
        assert!(module.join(".git").exists());
    }

    #[test]
    fn build_sweep_ignores_file_at_output_directory_path() {
        let f = Fixture::new();
        let file = f.file("flow-cache/repo/writer/target/debug/build", b"keep");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let root = f.home.join("flow-cache/repo/writer");
        assert_eq!(
            scan_build_cache(&root)
                .unwrap()
                .eligible(Duration::from_secs(24 * 3600))
                .unwrap(),
            (0, false)
        );
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            0
        );
        assert!(file.exists());
    }

    #[test]
    fn build_cache_listing_skips_directories_with_only_fresh_files() {
        let f = Fixture::new();
        f.file(
            "flow-cache/repo/writer/target/debug/build/nested/fresh",
            b"fresh",
        );
        let root = f.home.join("flow-cache/repo/writer");
        assert!(!planned(&f.report(Options::default()), &root));
        fs::create_dir_all(root.join("target/debug/build/empty/deeper")).unwrap();
        // A folder made just now can belong to a running build.
        assert!(!planned(&f.report(Options::default()), &root));
        for dir in [
            "target/debug/build/empty/deeper",
            "target/debug/build/empty",
        ] {
            age_dir(&root.join(dir));
        }
        assert!(planned(&f.report(Options::default()), &root));
    }

    fn age_dir(dir: &Path) {
        let mut options = File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(0x100).custom_flags(0x0200_0000); // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS
        }
        #[cfg(not(windows))]
        options.read(true);
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        options
            .open(dir)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
    }

    #[test]
    fn build_cache_listing_includes_zero_byte_candidates() {
        let f = Fixture::new();
        let file = f.file("flow-cache/repo/writer/target/debug/deps/empty", b"");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let report = f.report(Options::default());
        assert!(planned(&report, &f.home.join("flow-cache/repo/writer")));
    }

    #[test]
    fn build_cache_listing_skips_stage_marker_files() {
        let f = Fixture::new();
        f.file("flow-checks/stage-marker", b"marker");
        let report = f.report(Options::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn build_sweep_handles_both_targets_and_removes_empty_subdirectories() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let first = f.file(
            "flow-cache/repo/writer/target/release/.fingerprint/crate/old",
            b"one",
        );
        let second = f.file(
            "flow-cache/repo/writer/rust/target/debug/build/crate/out/old",
            b"two",
        );
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&first, &second] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
                .unwrap();
        }
        let fresh = root.join("rust/target/debug/build/fresh/out");
        fs::create_dir_all(&fresh).unwrap();
        for dir in [
            first.parent().unwrap(),
            second.parent().unwrap(),
            second.parent().unwrap().parent().unwrap(),
        ] {
            age_dir(dir);
        }
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            6
        );
        assert!(fresh.is_dir(), "a fresh empty folder stays");
        assert!(!first.parent().unwrap().exists());
        assert!(!second.parent().unwrap().exists());
        assert!(root.join("target/release/.fingerprint").is_dir());
        assert!(root.join("rust/target/debug/build").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn build_sweep_does_not_follow_links() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let outside = f.file("outside/old", b"protected");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&outside)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let deps = root.join("target/debug/deps");
        fs::create_dir_all(&deps).unwrap();
        symlink(outside.parent().unwrap(), deps.join("link")).unwrap();
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            0
        );
        assert!(outside.exists());
    }

    #[cfg(windows)]
    #[test]
    fn build_sweep_does_not_follow_junctions() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let outside = f.file("outside/old", b"protected");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&outside)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let deps = root.join("target/debug/deps");
        fs::create_dir_all(&deps).unwrap();
        create_junction(&deps.join("link"), outside.parent().unwrap())
            .expect("junction fixture unavailable");
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            0
        );
        assert!(outside.exists());
    }

    #[cfg(windows)]
    pub(super) fn create_junction(path: &Path, target: &Path) -> io::Result<()> {
        use std::{
            ffi::c_void,
            os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        };

        #[link(name = "kernel32")]
        extern "system" {
            fn DeviceIoControl(
                handle: *mut c_void,
                code: u32,
                input: *const c_void,
                input_size: u32,
                output: *mut c_void,
                output_size: u32,
                bytes_returned: *mut u32,
                overlapped: *mut c_void,
            ) -> i32;
        }

        // Use a real junction without a child process that could inherit concurrent tests' pipes.
        // The fixture supplies a canonical path on a local drive. Junctions store its NT name and
        // a display name in the same UTF-16 buffer, with byte offsets and lengths.
        let target = target.to_str().expect("Unicode fixture path");
        let display = target
            .strip_prefix(r"\\?\")
            .expect("canonical fixture path");
        let substitute: Vec<_> = format!(r"\??\{display}").encode_utf16().collect();
        let display: Vec<_> = display.encode_utf16().collect();
        let substitute_bytes = u16::try_from(substitute.len() * 2).expect("short fixture path");
        let display_bytes = u16::try_from(display.len() * 2).expect("short fixture path");
        let display_offset = substitute_bytes + 2;
        let data_bytes = 8 + display_offset + display_bytes + 2;
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&0xA000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
        for field in [
            data_bytes,
            0,
            0,
            substitute_bytes,
            display_offset,
            display_bytes,
        ] {
            buffer.extend_from_slice(&field.to_le_bytes());
        }
        for unit in substitute.into_iter().chain([0]).chain(display).chain([0]) {
            buffer.extend_from_slice(&unit.to_le_bytes());
        }

        fs::create_dir(path)?;
        let dir = OpenOptions::new()
            .write(true)
            .custom_flags(0x0220_0000) // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
            .open(path)?;
        let mut bytes_returned = 0;
        let ok = unsafe {
            DeviceIoControl(
                dir.as_raw_handle(),
                0x0009_00A4, // FSCTL_SET_REPARSE_POINT
                buffer.as_ptr().cast(),
                buffer.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
