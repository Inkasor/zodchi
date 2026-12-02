use serde_json::{json, Value};
use std::{
    fs::{self, File, FileTimes},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zodchi_flow_engine::{
    checks::{self, CheckSlot, ProjectPaths},
    journal::Journal,
};

const SLUG: &str = "alpha-0123456789ab";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    temp: PathBuf,
    dirs: [PathBuf; 1],
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "check-slot-maintenance").unwrap();
        let home = root.join("home");
        let temp = root.join("temp");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&temp).unwrap();
        Self {
            dirs: [root.join("selected")],
            root,
            home,
            temp,
        }
    }

    fn acquire(&self, nested: bool) -> (CheckSlot, Journal, ProjectPaths) {
        let repo = self.root.join("repo");
        fs::create_dir(&repo).unwrap();
        let paths = ProjectPaths::from_top(&self.home, repo.to_str().unwrap()).unwrap();
        let mut journal = Journal::create(&self.home, "release", &json!({})).unwrap();
        let slot = CheckSlot::acquire_in(
            &self.home,
            &mut journal,
            "verify",
            1,
            &self.dirs,
            nested,
            None,
        )
        .unwrap();
        (slot, journal, paths)
    }

    fn hint(&self) -> PathBuf {
        self.home
            .join("flow-checks-usage")
            .join("8")
            .join(format!("{SLUG}.json"))
    }

    fn expired_workspace(&self) -> PathBuf {
        let keep = self
            .home
            .join("flow-checks-slots")
            .join("8")
            .join(SLUG)
            .join("workspace")
            .join("keep");
        put(&keep, b"workspace");
        let last_used = SystemTime::now() - Duration::from_secs(8 * 24 * 3_600);
        let last_used_ms =
            u64::try_from(last_used.duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap();
        let usage = json!({ "lastUsedMs": last_used_ms, "warm": true });
        put(&self.hint(), &serde_json::to_vec(&usage).unwrap());
        keep
    }

    fn zero_budget(&self) {
        put(&self.home.join("flow.json"), br#"{"cacheLimitGb":0}"#);
    }

    fn cleanup(&self, apply: bool, nested: bool, per_slot_enabled: bool) -> (bool, Value) {
        CheckSlot::cleanup_maintenance_in(
            &self.home,
            &self.temp,
            apply,
            &self.dirs,
            nested,
            per_slot_enabled,
        )
    }

    fn assert_no_maintenance_locks(&self) {
        for dir in [&self.dirs[0], &self.home.join("locks")] {
            assert!(!dir.join("check-slot-admission.lock").exists());
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn put(path: &Path, bytes: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, bytes).unwrap();
}

fn old_artifact(root: &Path) -> PathBuf {
    let path = root.join("target").join("debug").join("deps").join("old");
    put(&path, b"data");
    let old = SystemTime::now() - Duration::from_secs(30 * 3_600);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_accessed(old).set_modified(old))
        .unwrap();
    path
}

#[test]
fn release_unlocks_before_extra_retention_and_still_sweeps_the_legacy_cache() {
    let f = Fixture::new();
    let (mut slot, mut journal, paths) = f.acquire(false);
    let expired = f.expired_workspace();
    let artifact = old_artifact(&paths.cache.join("writer"));
    f.zero_budget();

    slot.release_and_sweep_in(&mut journal, &paths, &f.dirs, false, true);

    assert!(!f.dirs[0].join("check-slot.json").exists());
    assert!(!f.home.join("locks").join("check-slot.json").exists());
    assert!(!expired.exists());
    assert!(!f.hint().exists());
    assert!(!artifact.exists());
    assert_eq!(journal.events().len(), 2);
    assert_eq!(journal.events()[1]["action"], "build-cache sweep");
}

#[test]
fn release_skips_extra_retention_when_disabled_or_nested() {
    for (nested, enabled) in [(false, false), (true, true)] {
        let f = Fixture::new();
        let (mut slot, mut journal, paths) = f.acquire(nested);
        let expired = f.expired_workspace();

        slot.release_and_sweep_in(&mut journal, &paths, &f.dirs, nested, enabled);

        assert!(expired.is_file());
        assert!(f.hint().is_file());
        assert!(!f
            .home
            .join("locks")
            .join("check-slot-admission.lock")
            .exists());
    }
}

#[test]
fn release_does_not_journal_an_extra_retention_failure() {
    let f = Fixture::new();
    let (mut slot, mut journal, paths) = f.acquire(false);
    let expired = f.expired_workspace();
    let damaged = f.dirs[0].join("check-slot-8.json");
    put(&damaged, b"damaged receipt");

    slot.release_and_sweep_in(&mut journal, &paths, &f.dirs, false, true);

    assert!(expired.is_file());
    assert_eq!(fs::read(&damaged).unwrap(), b"damaged receipt");
    assert_eq!(journal.events().len(), 1);
}

#[test]
fn cleanup_applies_extra_retention_even_without_legacy_plan_items() {
    let f = Fixture::new();
    let expired = f.expired_workspace();
    let writer = f
        .home
        .join("flow-cache-slots")
        .join("2")
        .join(SLUG)
        .join("writer");
    let artifact = old_artifact(&writer);
    f.zero_budget();

    let (success, dry_run) = f.cleanup(false, false, true);

    assert!(success);
    assert_eq!(dry_run["apply"], false);
    assert_eq!(dry_run["items"], json!([]));
    assert!(dry_run.get("extraLaneRetentionIssues").is_none());
    assert!(expired.is_file());
    assert!(artifact.is_file());
    f.assert_no_maintenance_locks();

    let (success, applied) = f.cleanup(true, false, true);

    assert!(success);
    assert_eq!(applied["apply"], true);
    assert_eq!(applied["items"], json!([]));
    assert_eq!(applied["bytesFreed"], 0);
    assert_eq!(applied["errors"], json!([]));
    assert!(applied.get("extraLaneRetentionIssues").is_none());
    assert!(!expired.exists());
    assert!(!f.hint().exists());
    assert!(!artifact.exists());
}

#[test]
fn cleanup_skips_extra_retention_when_disabled_nested_or_empty() {
    for (nested, enabled) in [(false, false), (true, true)] {
        let f = Fixture::new();
        let expired = f.expired_workspace();

        let (success, report) = f.cleanup(true, nested, enabled);

        assert!(success);
        assert!(report.get("extraLaneRetentionIssues").is_none());
        assert!(expired.is_file());
        f.assert_no_maintenance_locks();
    }

    let f = Fixture::new();
    let (success, report) = f.cleanup(true, false, true);

    assert!(success);
    assert!(report.get("extraLaneRetentionIssues").is_none());
    f.assert_no_maintenance_locks();
}

#[test]
fn cleanup_skips_busy_extra_retention_without_reporting_an_error() {
    let f = Fixture::new();
    let expired = f.expired_workspace();
    fs::create_dir(&f.dirs[0]).unwrap();
    let lock = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(f.dirs[0].join("check-slot-8.lock"))
        .unwrap();
    lock.try_lock().unwrap();

    let (success, report) = f.cleanup(true, false, true);

    assert!(success);
    assert_eq!(report["errors"], json!([]));
    assert!(report.get("extraLaneRetentionIssues").is_none());
    assert!(expired.is_file());
    drop(lock);
}

#[test]
fn cleanup_reports_extra_issues_without_affecting_successful_legacy_removal() {
    let f = Fixture::new();
    let expired = f.expired_workspace();
    put(&f.hint(), br#"{"lastUsedMs":"invalid","warm":true}"#);
    let legacy = f.home.join("flow-cache").join(SLUG);
    let record = f
        .home
        .join("flow-checks")
        .join(SLUG)
        .join("repository.json");
    let repository = json!({ "path": f.root.join("missing-repo") });
    put(&legacy.join("keep"), b"legacy");
    put(&record, &serde_json::to_vec(&repository).unwrap());

    let (success, report) = f.cleanup(true, false, true);

    assert!(success);
    assert_eq!(report["errors"], json!([]));
    let issues = report["extraLaneRetentionIssues"].as_array().unwrap();
    assert!(!issues.is_empty());
    assert!(issues.iter().all(Value::is_string));
    assert!(report["bytesFreed"].as_u64().unwrap() > 0);
    assert!(!legacy.exists());
    assert!(!record.exists());
    assert!(expired.is_file());
    assert!(f.hint().is_file());
}
