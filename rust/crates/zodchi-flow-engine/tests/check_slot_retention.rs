use serde_json::json;
use std::{
    fs::{self, File, FileTimes},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zodchi_flow_engine::checks::{self, CheckSlot, ProjectPaths};

const SLUG: &str = "alpha-0123456789ab";
const OTHER: &str = "beta-0123456789ab";
const HOUR: u64 = 3_600;
const NOW: u64 = 2_000_000_000;
const WEEK_MS: u64 = 7 * 24 * HOUR * 1_000;
const NOW_MS: u64 = NOW * 1_000;

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW)
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    selected: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "check-slot-retention").unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        Self {
            selected: root.join("selected"),
            root,
            home,
        }
    }

    fn workspace(&self, lane: usize, slug: &str) -> PathBuf {
        self.home
            .join("flow-checks-slots")
            .join(lane.to_string())
            .join(slug)
            .join("workspace")
    }

    fn cache(&self, lane: usize, slug: &str) -> PathBuf {
        self.home
            .join("flow-cache-slots")
            .join(lane.to_string())
            .join(slug)
    }

    fn hint(&self, lane: usize, slug: &str) -> PathBuf {
        self.home
            .join("flow-checks-usage")
            .join(lane.to_string())
            .join(format!("{slug}.json"))
    }

    fn set_use(&self, lane: usize, slug: &str, last_used_ms: u64) {
        let bytes =
            serde_json::to_vec(&json!({ "lastUsedMs": last_used_ms, "warm": true })).unwrap();
        put(&self.hint(lane, slug), &bytes);
    }

    fn retain(&self, limit: u64) -> Option<Vec<String>> {
        CheckSlot::retain_extra_lanes_in(
            &self.home,
            std::slice::from_ref(&self.selected),
            limit,
            now(),
        )
        .unwrap()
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

fn hold(path: &Path) -> File {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    file.try_lock().unwrap();
    file
}

fn artifact(root: &Path, name: &str, hours: u64) -> PathBuf {
    let path = root.join("target/debug/deps").join(name);
    put(&path, b"data");
    let at = now() - Duration::from_secs(hours * HOUR);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_accessed(at).set_modified(at))
        .unwrap();
    path
}

#[test]
fn retirement_uses_settled_usage_and_finds_parked_and_unpaired_data() {
    let f = Fixture::new();
    let repo = f.root.join("repo");
    fs::create_dir(&repo).unwrap();
    let paths = ProjectPaths::from_top(&f.home, repo.to_str().unwrap()).unwrap();
    let slug = paths.cache.file_name().unwrap().to_str().unwrap();

    let workspace = f.workspace(8, slug);
    let cache = f.cache(8, slug);
    let parked = workspace.with_extension("cache");
    for dir in [&workspace, &cache, &parked] {
        put(&dir.join("keep"), b"lane eight");
    }
    f.set_use(8, slug, NOW_MS - WEEK_MS);
    assert_eq!(
        paths.read_lane_usage(8).unwrap(),
        Some((NOW_MS - WEEK_MS, true))
    );

    let parked_only = f.workspace(7, OTHER).with_extension("cache");
    let cache_only = f.cache(6, OTHER);
    for dir in [&parked_only, &cache_only] {
        put(&dir.join("keep"), b"remnant");
    }
    for lane in [5, 6, 7] {
        f.set_use(lane, OTHER, NOW_MS - WEEK_MS);
    }

    let legacy = paths.check_root().join(slug).join("keep");
    let out_of_range = f.workspace(9, slug).join("keep");
    let invalid_slug = f.workspace(8, "not-a-slug").join("keep");
    let unrelated = f.home.join("unrelated").join("keep");
    for path in [&legacy, &out_of_range, &invalid_slug, &unrelated] {
        put(path, b"untouched");
    }
    put(&paths.cache.join("keep"), b"legacy cache");
    f.set_use(1, slug, NOW_MS - WEEK_MS);

    assert!(f.retain(u64::MAX).unwrap().is_empty());
    for path in [workspace, cache, parked, parked_only, cache_only] {
        assert!(!path.exists(), "retained {}", path.display());
    }
    assert_eq!(paths.read_lane_usage(8).unwrap(), None);
    for lane in [5, 6, 7] {
        assert!(!f.hint(lane, OTHER).exists());
    }
    for path in [legacy, out_of_range, invalid_slug, unrelated] {
        assert_eq!(fs::read(path).unwrap(), b"untouched");
    }
    assert!(paths.cache.join("keep").is_file());
    assert!(f.hint(1, slug).is_file());
}

#[test]
fn uncertain_or_recent_usage_does_not_retire_a_pair() {
    let f = Fixture::new();
    let young = f.workspace(2, SLUG).join("keep");
    let future = f.workspace(3, SLUG).join("keep");
    let unknown = f.workspace(4, SLUG).join("keep");
    let damaged = artifact(&f.workspace(5, SLUG).join("checkout"), "old", 30);
    for path in [&young, &future, &unknown] {
        put(path, b"keep");
    }
    f.set_use(2, SLUG, NOW_MS - WEEK_MS + 1);
    f.set_use(3, SLUG, NOW_MS + 1);
    let bad_record = br#"{"lastUsedMs":"bad","warm":true}"#;
    put(&f.hint(5, SLUG), bad_record);
    for lane in 2..=5 {
        put(&f.cache(lane, SLUG).join("keep"), b"keep");
    }

    assert!(!f.retain(0).unwrap().is_empty());
    for path in [young, future, unknown, damaged] {
        assert!(path.is_file(), "removed {}", path.display());
    }
    for lane in 2..=5 {
        assert!(f.cache(lane, SLUG).join("keep").is_file());
    }
    assert!(!f.hint(4, SLUG).exists());
    assert_eq!(fs::read(f.hint(5, SLUG)).unwrap(), bad_record);
}

#[test]
fn stage_and_unreadable_pair_are_left_alone() {
    let f = Fixture::new();
    let stage = f.workspace(2, SLUG).join(".p-1234abcd").join("keep");
    let marker = f
        .workspace(3, SLUG)
        .with_file_name("workspace.stage-.p-1234abcd");
    let unsafe_cache = f.cache(4, SLUG);
    let unsafe_workspace = f.workspace(4, SLUG).join("keep");
    let published_fixture = f.workspace(5, SLUG).join(".p-1234abcd").join("keep");
    for path in [&stage, &marker, &unsafe_cache, &unsafe_workspace] {
        put(path, b"keep");
    }
    put(&published_fixture, b"a fixture, not a stage");
    fs::create_dir_all(f.workspace(5, SLUG).join("checkout/.git")).unwrap();
    for lane in [2, 3, 5] {
        put(&f.cache(lane, SLUG).join("keep"), b"cache");
    }
    for lane in 2..=5 {
        f.set_use(lane, SLUG, NOW_MS - WEEK_MS);
    }
    let staged_artifact = artifact(&f.workspace(2, SLUG).join("checkout"), "old", 30);

    assert!(!f.retain(0).unwrap().is_empty());
    for path in [
        stage,
        marker,
        unsafe_cache,
        unsafe_workspace,
        staged_artifact,
    ] {
        assert!(path.is_file(), "removed {}", path.display());
    }
    for lane in 2..=4 {
        assert!(f.hint(lane, SLUG).is_file());
    }
    assert!(f.cache(2, SLUG).join("keep").is_file());
    assert!(f.cache(3, SLUG).join("keep").is_file());
    assert!(!published_fixture.exists());
    assert!(!f.cache(5, SLUG).exists());
    assert!(!f.hint(5, SLUG).exists());
}

#[test]
fn each_build_cache_uses_its_own_budget_and_the_injected_cutoffs() {
    let f = Fixture::new();
    let checkout = f.workspace(8, SLUG).join("checkout");
    let writer = f.cache(8, SLUG).join("writer");
    let checkout_old = artifact(&checkout, "old", 30);
    let checkout_middle = artifact(&checkout, "middle", 12);
    let writer_old = artifact(&writer, "old", 30);
    let writer_middle = artifact(&writer, "middle", 12);
    let writer_at_cutoff = artifact(&writer, "at-cutoff", 6);

    assert!(f.retain(4).unwrap().is_empty());
    assert!(!checkout_old.exists());
    assert!(checkout_middle.is_file());
    assert!(!writer_old.exists());
    assert!(!writer_middle.exists());
    assert!(writer_at_cutoff.is_file());
}

#[test]
fn either_lock_directory_and_a_pending_descendant_veto_the_pass() {
    let f = Fixture::new();
    let old = f.workspace(8, SLUG).join("keep");
    put(&old, b"keep");
    f.set_use(8, SLUG, NOW_MS - WEEK_MS);

    let home_lock = hold(&f.home.join("locks/check-slot-8.lock"));
    assert_eq!(f.retain(0), None);
    assert!(old.is_file());
    drop(home_lock);

    let selected_lock = hold(&f.selected.join("check-slot-8.lock"));
    assert_eq!(f.retain(0), None);
    assert!(old.is_file());
    drop(selected_lock);

    let receipt = f.home.join("locks/check-slot-7.json");
    let owner = br#"{"runId":"prior","child":null,"descendantSlot":".nested-slot-00000000000000000000000000000001"}"#;
    put(&receipt, owner);
    assert_eq!(f.retain(0), None);
    assert!(old.is_file());
    assert_eq!(fs::read(&receipt).unwrap(), owner);
    fs::remove_file(receipt).unwrap();

    assert!(f.retain(0).unwrap().is_empty());
    assert!(!old.exists());
}

#[cfg(unix)]
#[test]
fn a_linked_cache_cannot_redirect_retirement() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let outside = f.root.join("outside");
    put(&outside.join("keep"), b"outside");
    let cache = f.cache(8, SLUG);
    fs::create_dir_all(cache.parent().unwrap()).unwrap();
    symlink(&outside, &cache).unwrap();
    let workspace = f.workspace(8, SLUG).join("keep");
    put(&workspace, b"workspace");
    f.set_use(8, SLUG, NOW_MS - WEEK_MS);

    assert!(!f.retain(0).unwrap().is_empty());
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"outside");
    assert!(fs::symlink_metadata(cache).unwrap().is_symlink());
    assert!(workspace.is_file());
    assert!(f.hint(8, SLUG).is_file());
}
