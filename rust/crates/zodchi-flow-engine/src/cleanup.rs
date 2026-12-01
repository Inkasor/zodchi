//! Reclaim run-owned scratch and retire records only after checking their on-disk references.

mod builds;
mod check_scratch;
mod maintenance;
mod package_records;
mod paths;
mod post_run;
mod run_cleanup;

use self::builds::*;
pub(crate) use self::builds::{scan_build_cache, sweep_build_cache};
use self::check_scratch::*;
pub use self::maintenance::cli;
#[cfg(test)]
use self::maintenance::*;
pub use self::package_records::note_package_home;
use self::package_records::*;
pub use self::paths::lock_shutdown;
use self::paths::*;
pub(crate) use self::paths::{checked, entries, lock_sources};
pub use self::post_run::after_run;
#[cfg(test)]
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
mod tests {
    use super::*;

    const OLD: &str = "2000-01-01T00:00:00.000Z";

    struct Fixture {
        root: PathBuf,
        home: PathBuf,
        temp: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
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

        fn file(&self, path: &str, bytes: &[u8]) -> PathBuf {
            let path = self.home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        fn json(&self, path: &str, value: Value) -> PathBuf {
            self.file(path, value.to_string().as_bytes())
        }

        fn run(&self, id: &str, record: Value, event: Value) {
            self.json(&format!("flows/{id}/run.json"), record);
            self.file(
                &format!("flows/{id}/events.jsonl"),
                format!("{event}\n").as_bytes(),
            );
        }

        fn expired(&self, id: &str) {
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

        fn report(&self, options: Options) -> Report {
            self.report_with_slot(options, || Ok(Vec::new()))
        }

        fn report_with_slot(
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

    fn planned(report: &Report, path: &Path) -> bool {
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
    fn create_junction(path: &Path, target: &Path) -> io::Result<()> {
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

    #[test]
    fn only_finished_runs_lose_writer_and_check_scratch() {
        let f = Fixture::new();
        f.expired("finished");
        f.run(
            "waiting",
            json!({}),
            json!({"kind":"waiting", "reason":"outside claim"}),
        );
        f.expired("open-claim");
        f.json(
            "flows/open-claim/result.json",
            json!({"claimLeftOpen":"claim.json"}),
        );
        for id in ["finished", "waiting", "open-claim"] {
            f.file(
                &format!("flow-writers/{id}/writer/dependency"),
                b"dependency",
            );
            f.file(&format!("flows/{id}/tmp/scratch"), b"scratch");
            let temp = f.temp.join(format!("zodchi-flow-{id}-verify-0123abcd"));
            fs::create_dir(&temp).unwrap();
            fs::write(temp.join("output"), b"temporary").unwrap();
        }
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 26);
        assert_eq!(report.items.len(), 3);
        assert!(report
            .items
            .iter()
            .all(|item| item.removed && item.run.as_deref() == Some("finished")));
        assert!(f.home.join("flow-writers/waiting").is_dir());
        assert!(f.home.join("flow-writers/open-claim").is_dir());
        assert!(f.home.join("flows/waiting/tmp").is_dir());
        assert!(f.temp.join("zodchi-flow-waiting-verify-0123abcd").is_dir());
        assert!(f.home.join("flows/finished/events.jsonl").is_file());
    }

    #[test]
    fn a_finished_event_without_a_result_keeps_scratch_and_journal() {
        let f = Fixture::new();
        let id = "unfinished-result";
        f.run(
            id,
            json!({}),
            json!({"kind":"finished", "verdict":"blocked", "at":OLD}),
        );
        let writer = f.file("flow-writers/unfinished-result/writer/payload", b"writer");
        let candidate = f.file("flow-candidates/unfinished-result/payload", b"candidate");
        let scratch = f.file("flows/unfinished-result/tmp/payload", b"scratch");

        clean_finished(&f.home, &f.temp, id).unwrap();
        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        for path in [
            writer,
            candidate,
            scratch,
            f.home.join("flows/unfinished-result/run.json"),
        ] {
            assert!(path.is_file(), "{}", path.display());
        }
    }

    #[test]
    fn cleanup_keeps_local_gateway_evidence_until_the_attempt_is_observed() {
        let f = Fixture::new();
        let id = "pending-answer";
        f.expired(id);
        let (mut journal, _) = Journal::open(&f.home, id).unwrap();
        journal.load().unwrap();
        let key = "flow-pending-answer-write";
        journal
            .append(json!({
                "kind": "intent", "step": "write", "attempt": 1, "key": key,
                "effect": "gateway job", "executor": "local-gateway",
            }))
            .unwrap();
        let writer = f.file("flow-writers/pending-answer/writer/payload", b"writer");
        let cleanup = || Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        clean_finished(&f.home, &f.temp, id).unwrap();
        let report = f.report(cleanup());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(writer.is_file() && journal.dir.is_dir());

        journal
            .append(json!({
                "kind": "done", "step": "write", "attempt": 1, "key": key, "result": {},
            }))
            .unwrap();
        let report = f.report(cleanup());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(!writer.exists() && !journal.dir.exists());
    }

    #[test]
    fn automatic_cleanup_records_failures_and_preserves_the_finished_state() {
        let f = Fixture::new();
        f.expired("finished");
        f.json(
            "flows/finished/worker.json",
            json!({"pid":std::process::id()}),
        );
        let writer = f.file("flow-writers/finished", b"not a workspace directory");
        f.file("flows/finished/tmp/scratch", b"scratch");
        clean_finished(&f.home, &f.temp, "finished").unwrap();
        assert!(writer.is_file());
        assert!(!f.home.join("flows/finished/tmp").exists());
        let (journal, _) = Journal::open(&f.home, "finished").unwrap();
        let events = journal.snapshot().unwrap();
        assert_eq!(
            journal::last_state_event(&events).unwrap()["kind"],
            "finished"
        );
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], 7);
        assert_eq!(cleanup["errors"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn automatic_cleanup_records_an_unreadable_worker_receipt_and_keeps_scratch() {
        let f = Fixture::new();
        f.expired("finished");
        let marker = f.file("flow-writers/finished/writer/payload", b"payload");
        f.file("flows/finished/worker.json", b"broken receipt");
        clean_finished(&f.home, &f.temp, "finished").unwrap();
        assert!(marker.is_file());
        let (journal, _) = Journal::open(&f.home, "finished").unwrap();
        let events = journal.snapshot().unwrap();
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], 0);
        assert!(cleanup["errors"][0]
            .as_str()
            .unwrap()
            .contains("worker.json"));
    }

    #[test]
    fn candidates_require_application_or_expiry_and_no_unfinished_successor() {
        let f = Fixture::new();
        for id in ["applied", "expired", "source", "approved", "recent"] {
            f.expired(id);
            f.file(&format!("flow-candidates/{id}/candidate"), b"checkout");
        }
        f.json("flows/approved/result.json", json!({"approved":true}));
        f.run(
            "recent",
            json!({}),
            json!({"kind":"finished", "verdict":"changes_requested", "at":iso()}),
        );
        f.run(
            "successor",
            json!({"inputs":{"args":{"sourceRun":"source"}}}),
            json!({"kind":"waiting"}),
        );
        let (mut journal, _) = Journal::open(&f.home, "applied").unwrap();
        journal.load().unwrap();
        journal
            .append(json!({"kind":"application finished", "result":{"status":"applied"}}))
            .unwrap();
        let report = f.report(Options::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for (id, remove) in [
            ("applied", true),
            ("expired", true),
            ("source", false),
            ("approved", false),
            ("recent", false),
        ] {
            assert_eq!(
                planned(&report, &journal::candidate_workspace(&f.home, id)),
                remove,
                "{id}"
            );
        }
    }

    #[test]
    fn journals_need_explicit_retention_and_are_protected_by_each_reference() {
        let f = Fixture::new();
        for id in ["claimed", "pending", "source", "child", "unreferenced"] {
            f.expired(id);
        }
        f.run(
            "successor",
            json!({"sourceRun":"source"}),
            json!({"kind":"child intent", "runId":"child"}),
        );
        f.json(
            "packages/checkout/done.json",
            json!({"run":"claimed", "status":"done"}),
        );
        f.json(
            "packages/checkout/applications/pending.json",
            json!({"runId":"pending"}),
        );
        f.run(
            "approved",
            json!({"isolated":true}),
            json!({"kind":"finished", "verdict":"approved", "at":OLD}),
        );
        f.json("flows/approved/result.json", json!({"approved":true}));
        assert!(f.report(Options::default()).items.is_empty());
        let report = f.report(Options {
            journals: true,
            apply: true,
            retention_days: 1,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].path, f.home.join("flows/unreferenced"));
        assert!(report.items[0].removed);
        for id in ["claimed", "pending", "source", "child", "approved"] {
            assert!(f.home.join("flows").join(id).is_dir(), "{id}");
        }
    }

    #[test]
    fn cleanup_finishes_journal_retirement_after_the_rename() {
        let f = Fixture::new();
        f.expired("expired");
        let (journal, _) = Journal::open(&f.home, "expired").unwrap();
        let mut lock = journal.lock().unwrap();
        let retired = retire_journal(&f.home, "expired", &mut lock).unwrap();
        drop(lock);
        assert!(!journal.dir.exists());
        assert!(retired.join("journal/run.json").exists());

        let options = || Options {
            apply: true,
            ..Options::default()
        };
        for (path, value) in [
            ("packages/repo/claim.json", json!({"run":"expired"})),
            (
                "packages/repo/applications/pending.json",
                json!({"runId":"expired"}),
            ),
        ] {
            let reference = f.json(path, value);
            let report = f.report(Options {
                claims: true,
                ..options()
            });
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            assert!(report.items.is_empty());
            assert_eq!(report.kept.len(), 1);
            assert_eq!(report.kept[0].path, retired);
            assert!(retired.is_dir() && reference.is_file());
            fs::remove_file(reference).unwrap();
        }

        let preview = f.report(Options::default());
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 1);
        assert_eq!(preview.items[0].kind.name(), "retired-journal");
        let bytes = preview.items[0].bytes;
        assert!(bytes > 0);
        assert!(retired.is_dir());
        let applied = f.report(options());
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert_eq!(applied.freed, bytes);
        assert!(applied.items[0].removed);
        assert!(!retired.exists());
    }

    #[test]
    fn cleanup_preserves_legacy_retirement_with_a_shared_pending_receipt() {
        let custom = Fixture::new();
        let profile = Fixture::new();
        let packages = profile.home.join("packages");
        let record = custom.json(
            "flows/.cleanup-legacy/journal/run.json",
            json!({"runId":"old"}),
        );
        let pending = profile.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"old"}),
        );
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect = || {
            super::collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };
        let protected = collect();
        assert!(protected.errors.is_empty(), "{:?}", protected.errors);
        assert!(protected.items.is_empty() && record.is_file() && pending.is_file());
        assert_eq!(protected.kept[0].kind.name(), "retired-journal");

        fs::remove_file(pending).unwrap();
        let reclaimed = collect();
        assert!(reclaimed.errors.is_empty(), "{:?}", reclaimed.errors);
        assert!(reclaimed.items[0].removed && !record.exists());
    }

    #[test]
    fn cleanup_preserves_an_unidentified_legacy_retirement_and_its_possible_reference() {
        let custom = Fixture::new();
        let profile = Fixture::new();
        let packages = profile.home.join("packages");
        let remaining = custom.file(
            "flows/.cleanup-partial/journal/events.jsonl",
            b"remaining journal evidence\n",
        );
        let interrupted_before_move = custom.home.join("flows/.cleanup-empty");
        fs::create_dir(&interrupted_before_move).unwrap();
        let pending = profile.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"old"}),
        );
        record_package_home(&custom.home, &packages, "old").unwrap();
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect = || {
            super::collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };
        let protected = collect();
        assert!(protected.errors.is_empty(), "{:?}", protected.errors);
        assert!(remaining.is_file() && pending.is_file());
        assert!(protected
            .kept
            .iter()
            .any(|item| item.kind == Kind::RetiredJournal));
        assert_eq!(protected.items.len(), 1);
        assert_eq!(protected.items[0].path, interrupted_before_move);
        assert!(protected.items[0].removed);

        fs::remove_file(pending).unwrap();
        let reclaimed = collect();
        assert!(reclaimed.errors.is_empty(), "{:?}", reclaimed.errors);
        assert_eq!(reclaimed.items.len(), 1);
        assert_eq!(
            reclaimed.freed,
            b"remaining journal evidence\n".len() as u64
        );
        assert!(reclaimed.items[0].removed && !remaining.exists());
    }

    #[test]
    fn check_cache_keeps_busy_and_existing_repositories() {
        let f = Fixture::new();
        let missing = f.root.join("missing-repository");
        let live = f.root.join("live-repository");
        fs::create_dir(&live).unwrap();
        for (slug, repo) in [("busy", &missing), ("gone", &missing), ("live", &live)] {
            f.json(
                &format!("flow-checks/{slug}/repository.json"),
                json!({"path": repo}),
            );
            f.file(&format!("flow-cache/{slug}/payload"), b"cache");
        }
        let report = f.report_with_slot(
            Options {
                apply: true,
                ..Options::default()
            },
            || Ok(vec![json!({"repoSlug":"busy"})]),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for slug in ["busy", "live"] {
            assert!(f.home.join("flow-checks").join(slug).exists());
            assert!(f.home.join("flow-cache").join(slug).exists());
        }
        assert!(!f.home.join("flow-checks/gone").exists());
        assert!(!f.home.join("flow-cache/gone").exists());
    }

    #[test]
    fn cleanup_removes_abandoned_check_stages_while_preserving_a_live_repository() {
        let f = Fixture::new();
        let live = f.file("flow-checks/live/.p-0123abcd/input", b"live stage");
        let abandoned = f.file("flow-checks/other/.p-deadbeef/input", b"old stage");
        let legacy = f.file("flow-checks/.p-0123abcd/input", b"old layout");
        let checkout = f.file("flow-checks/other/checkout/record", b"published checkout");
        let parked = f.file("flow-checks/other.cache/.p-0123abcd/input", b"parked cache");
        let options = || Options {
            apply: true,
            ..Options::default()
        };
        let report = f.report_with_slot(options(), || {
            Ok(vec![
                json!({"repoSlug":"unrelated"}),
                json!({"repoSlug":"live"}),
            ])
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].kind.name(), "check-stage");
        assert_eq!(report.freed, 9);
        assert!(!abandoned.exists());
        assert!(live.exists() && legacy.exists());

        let pid = std::process::id();
        let start = zodchi_core::process::process_start(pid);
        let old_receipt = f.json("locks/check-slot.json", json!({"pid":pid, "start":start}));
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 10);
        assert!(!live.exists() && legacy.exists());

        fs::remove_file(old_receipt).unwrap();
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 10);
        assert!(!legacy.exists());
        assert!(checkout.exists() && parked.exists());
    }

    #[test]
    fn cleanup_rechecks_the_check_slot_before_removing_a_stage() {
        let f = Fixture::new();
        let stage = f.file("flow-checks/repo/.p-deadbeef/input", b"candidate tree");
        let scanned = std::cell::Cell::new(false);
        let options = Options {
            apply: true,
            ..Options::default()
        };
        let report = f.report_with_slot(options, || {
            Ok(if scanned.replace(true) {
                vec![json!({"repoSlug":"repo"})]
            } else {
                Vec::new()
            })
        });
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("the repository holds the check slot")));
        assert!(!report.items[0].removed && stage.exists());
        assert_eq!(report.freed, 0);
    }

    #[test]
    fn claim_archival_takes_over_a_dead_owner_and_keeps_a_live_one() {
        let f = Fixture::new();
        let claim = f.json(
            "packages/repo/claim.json",
            json!({"run":"missing","status":"open"}),
        );
        let repo = claim.parent().unwrap();
        let pid = std::process::id();
        let start = zodchi_core::process::process_start(pid).unwrap();
        let mut guard = ClaimLock::acquire(repo).unwrap();
        guard.owner.file.rewind().unwrap();
        let written: Value = serde_json::from_reader(&guard.owner.file).unwrap();
        assert_eq!(written["pid"], pid);
        assert_eq!(written["start"], start);
        drop(guard);

        let lock = repo.join(".lock");
        fs::create_dir(&lock).unwrap();
        let identity = claim_lock_identity(&fs::symlink_metadata(&lock).unwrap());
        let receipt = |start: &str| json!({"pid":pid, "start":start, "directory":identity});
        f.json("packages/repo/.cleanup-claim-owner", receipt(&start));
        let options = || Options {
            claims: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options());
        assert!(report
            .errors
            .iter()
            .any(|e| e.contains(&format!("held by pid {pid}"))));
        assert!(claim.is_file() && lock.is_dir());

        #[cfg(unix)]
        {
            // Model a fork holding a duplicate descriptor during the live-owner refusal.
            let file = open_lock(&repo.join(".cleanup-claim-owner")).unwrap();
            file.try_lock().unwrap();
            let inherited = file.try_clone().unwrap();
            let attempt = ClaimLock::acquire_directory(repo, ClaimReceiptLease { file }).unwrap();
            assert!(matches!(attempt, ClaimLockAttempt::Busy(_)));
            let next = open_lock(&repo.join(".cleanup-claim-owner")).unwrap();
            next.try_lock().unwrap();
            next.unlock().unwrap();
            drop(inherited);
        }

        // The old process is gone even though its pid now identifies this test.
        f.json(
            "packages/repo/.cleanup-claim-owner",
            receipt("previous start"),
        );
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let moved = report.items[0].moved_to.as_ref().unwrap();
        assert!(moved.is_file());
        assert!(!claim.exists() && !lock.exists());
    }

    #[test]
    fn a_scratch_scan_failure_only_defers_the_affected_journal() {
        let f = Fixture::new();
        f.expired("blocked-scratch");
        f.expired("unaffected");
        let broken = f.file("flow-candidates/blocked-scratch", b"expected a directory");
        let journal = f.home.join("flows/blocked-scratch");
        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options);
        assert!(report.errors.iter().any(|e| e.contains("blocked-scratch")));
        assert!(report
            .kept
            .iter()
            .any(|item| item.path == journal && item.reason == SCRATCH_INCOMPLETE));
        assert!(journal.is_dir());
        assert!(!f.home.join("flows/unaffected").exists());

        fs::remove_file(broken).unwrap();
        let checkout = f.file("flow-candidates/blocked-scratch/payload", b"checkout");
        let retry = f.report(Options {
            journals: true,
            apply: true,
            ..Options::default()
        });
        assert!(retry.errors.is_empty(), "{:?}", retry.errors);
        assert!(!checkout.exists() && !journal.exists());
    }

    #[test]
    fn a_failed_scratch_removal_keeps_its_journal_until_cleanup_can_retry() {
        let f = Fixture::new();
        f.expired("blocked-scratch");
        f.expired("unaffected");
        let payload = f.file("flow-writers/blocked-scratch/payload", b"writer");
        let writer = payload.parent().unwrap();
        let journal = f.home.join("flows/blocked-scratch");
        let options = Options {
            journals: true,
            ..Options::default()
        };
        let mut report = f.report(options);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(planned(&report, writer) && planned(&report, &journal));

        #[cfg(windows)]
        let busy = {
            use std::os::windows::fs::OpenOptionsExt;
            // Allow metadata reads, but prevent deletion while this handle is open.
            OpenOptions::new()
                .read(true)
                .share_mode(0x3)
                .open(&payload)
                .unwrap()
        };
        #[cfg(not(windows))]
        let saved = {
            // Make the removal fail after the scan, independent of permissions or test user.
            let saved = f.root.join("saved-writer");
            fs::rename(writer, &saved).unwrap();
            fs::write(writer, b"expected a directory").unwrap();
            saved
        };

        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        apply(
            &f.home,
            None,
            &options,
            now_ms() - 14 * DAY_MS,
            &mut report,
            &|| Ok(Vec::new()),
        );
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.errors.iter().any(|e| e.contains(SCRATCH_INCOMPLETE)));
        assert!(writer.exists() && journal.is_dir());
        assert!(!f.home.join("flows/unaffected").exists());

        #[cfg(windows)]
        drop(busy);
        #[cfg(not(windows))]
        {
            fs::remove_file(writer).unwrap();
            fs::rename(saved, writer).unwrap();
        }
        let retry = f.report(options);
        assert!(retry.errors.is_empty(), "{:?}", retry.errors);
        assert!(retry
            .items
            .iter()
            .any(|item| item.path == writer && item.removed));
        assert!(!writer.exists() && !journal.exists());
    }

    #[test]
    fn worker_receipt_and_run_lock_prevent_apply_even_after_finished() {
        let f = Fixture::new();
        let pid = std::process::id();
        for (id, receipt) in [("worker", "worker.json"), ("lock-owner", "lock/owner.json")] {
            f.expired(id);
            f.json(&format!("flows/{id}/{receipt}"), json!({"pid":pid}));
            f.file(
                &format!("flow-writers/{id}/writer/dependency"),
                b"dependency",
            );
            f.file(&format!("flow-candidates/{id}/candidate"), b"checkout");
        }
        let report = f.report(Options {
            journals: true,
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        assert_eq!(
            report
                .kept
                .iter()
                .filter(|item| item.reason == LIVE)
                .count(),
            6
        );
    }

    #[test]
    fn old_dev_builds_are_pruned_around_the_selection_and_live_executable() {
        let f = Fixture::new();
        let commits: Vec<_> = ["a", "b", "c", "d", "e"].map(|c| c.repeat(40)).into();
        let paths: Vec<_> = commits
            .iter()
            .map(|commit| f.file(&format!("dev-builds/{commit}/bin/zodchi"), b"build"))
            .collect();
        f.json("dev-current.json", json!({"sourceCommit":commits[3]}));
        f.run(
            "pinned",
            json!({"buildCommit":commits[1]}),
            json!({"kind":"finished"}),
        );
        f.json("flows/pinned/result.json", json!({"approved":false}));
        f.run("running", json!({}), json!({"kind":"submitted"}));
        f.json(
            "flows/running/worker.json",
            json!({"pid":std::process::id(), "executable":paths[2].display().to_string()}),
        );
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(!paths[0].exists());
        assert!(paths[1..].iter().all(|path| path.is_file()));
    }

    #[test]
    fn stale_claims_and_pending_are_archived_without_changing_live_claims() {
        let f = Fixture::new();
        f.run("waiting", json!({}), json!({"kind":"waiting"}));
        let live = f.json(
            "packages/repo/live.json",
            json!({"run":"waiting", "status":"open"}),
        );
        let missing = f.json(
            "packages/repo/stale.json",
            json!({"run":"gone", "status":"open"}),
        );
        let legacy = f.json(
            "packages/repo/legacy.json",
            json!({"label":"legacy", "files":[], "status":"open"}),
        );
        let backup = f.file("packages/repo/legacy.json.bak-old", b"original");
        let pending = f.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"gone"}),
        );
        let report = f.report(Options {
            apply: true,
            claims: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 3);
        assert_eq!(report.freed, 0);
        for path in [missing, legacy, pending] {
            assert!(!path.exists());
            let item = report.items.iter().find(|item| item.path == path).unwrap();
            let archive = item.moved_to.as_ref().unwrap();
            assert!(
                item.removed
                    && archive.starts_with(f.home.join("packages/.removed"))
                    && archive.is_file()
            );
        }
        assert!(live.is_file() && backup.is_file());
    }

    #[test]
    fn shared_package_records_require_evidence_of_their_journal_home() {
        let f = Fixture::new();
        let packages = f.home.join(PACKAGES);
        let other_home = f.root.join("custom-home");
        fs::create_dir(&other_home).unwrap();
        record_package_home(&f.home, &packages, "known-missing").unwrap();
        record_package_home(&other_home, &packages, "other-home").unwrap();
        record_package_home(&f.home, &packages, "conflicting").unwrap();
        record_package_home(&other_home, &packages, "conflicting").unwrap();

        let owned_claim = f.json("packages/owned/claim.json", json!({"run":"known-missing"}));
        let owned_pending = f.json(
            "packages/owned/applications/pending.json",
            json!({"runId":"known-missing"}),
        );
        let ambiguous_claim = f.json("packages/older/claim.json", json!({"run":"older-id"}));
        let ambiguous_pending = f.json(
            "packages/older/applications/pending.json",
            json!({"runId":"older-id"}),
        );
        let foreign = f.json("packages/other/claim.json", json!({"run":"other-home"}));
        let conflicting = f.json(
            "packages/conflicting/claim.json",
            json!({"run":"conflicting"}),
        );
        let legacy = f.json(
            "packages/older/no-id.json",
            json!({"status":"open", "label":"legacy"}),
        );
        let report = collect(
            &f.home,
            &f.temp,
            Some(&packages),
            &Options {
                apply: true,
                claims: true,
                ..Options::default()
            },
            || Ok(Vec::new()),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for removed in [owned_claim, owned_pending, legacy] {
            assert!(!removed.exists());
            let moved = report
                .items
                .iter()
                .find(|item| item.path == removed)
                .unwrap();
            assert!(moved.removed && moved.moved_to.as_ref().unwrap().is_file());
        }
        for kept in [ambiguous_claim, ambiguous_pending, foreign, conflicting] {
            assert!(kept.is_file());
            assert!(report
                .kept
                .iter()
                .any(|item| item.path == kept && item.reason == AMBIGUOUS_HOME));
        }
    }

    #[test]
    fn custom_home_archives_only_its_confirmed_shared_records() {
        let profile = Fixture::new();
        let custom = Fixture::new();
        let packages = profile.home.join(PACKAGES);
        custom.expired("custom-run");
        record_package_home(&custom.home, &packages, "custom-run").unwrap();
        record_package_home(&profile.home, &packages, "foreign-run").unwrap();
        record_package_home(&profile.home, &packages, "conflicting-run").unwrap();
        record_package_home(&custom.home, &packages, "conflicting-run").unwrap();

        let claim = profile.json("packages/owned/claim.json", json!({"run":"custom-run"}));
        let pending = profile.json(
            "packages/owned/applications/pending.json",
            json!({"runId":"custom-run"}),
        );
        let foreign = profile.json(
            "packages/foreign/applications/pending.json",
            json!({"runId":"foreign-run"}),
        );
        let unconfirmed = profile.json(
            "packages/older/applications/pending.json",
            json!({"runId":"older-run"}),
        );
        let conflicting = profile.json(
            "packages/conflicting/claim.json",
            json!({"run":"conflicting-run"}),
        );
        let legacy = profile.json(
            "packages/older/claim.json",
            json!({"status":"open", "label":"legacy"}),
        );
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect_shared = || {
            collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };

        let report = collect_shared();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        assert!(claim.is_file() && pending.is_file());

        let journal = custom.home.join("flows/custom-run");
        fs::rename(&journal, custom.root.join("retired-journal")).unwrap();

        let contents = [&claim, &pending].map(|path| fs::read(path).unwrap());
        let report = collect_shared();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 0);
        assert_eq!(report.items.len(), 2);
        for (path, contents) in [claim, pending].into_iter().zip(contents) {
            assert!(!path.exists());
            let item = report.items.iter().find(|item| item.path == path).unwrap();
            let archive = item.moved_to.as_ref().unwrap();
            assert!(item.removed && archive.starts_with(packages.join(".removed")));
            assert_eq!(fs::read(archive).unwrap(), contents);
        }
        for kept in [foreign, unconfirmed, conflicting] {
            assert!(kept.is_file());
            assert!(report
                .kept
                .iter()
                .any(|item| item.path == kept && item.reason == AMBIGUOUS_HOME));
        }
        assert!(legacy.is_file());
    }

    #[test]
    fn an_external_directory_link_is_not_followed_for_size_or_removal() {
        let f = Fixture::new();
        f.expired("finished");
        let marker = f.file("flow-writers/finished/writer/payload", b"payload");
        let dir = marker.parent().unwrap();
        let outside = f.temp.join("external");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"outside the Zodchi home").unwrap();
        let link = dir.join("junction");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        create_junction(&link, &outside).expect("junction fixture unavailable");
        assert_eq!(
            fs::read(link.join("keep")).unwrap(),
            b"outside the Zodchi home"
        );
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 7);
        assert!(!dir.exists());
        assert_eq!(
            fs::read(outside.join("keep")).unwrap(),
            b"outside the Zodchi home"
        );
    }
}
