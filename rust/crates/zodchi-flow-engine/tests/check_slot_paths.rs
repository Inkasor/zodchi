use serde_json::json;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};
use zodchi_core::util::Result;
use zodchi_flow_engine::{
    checks::{self, CheckSlot, CheckWorkspace, ProjectPaths},
    journal::Journal,
};

const OTHER: &str = "other-0123456789ab";
const PRIVATE: &str = ".nested-slot-00000000000000000000000000000011";
const OTHER_PRIVATE: &str = ".nested-slot-00000000000000000000000000000012";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    locks: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "check-slot-paths").unwrap();
        let home = root.join("home");
        let repo = root.join("repo");
        let locks = root.join("locks");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        Self {
            root,
            home,
            repo,
            locks,
        }
    }

    fn paths(&self) -> ProjectPaths {
        ProjectPaths::from_top(&self.home, self.repo.to_str().unwrap()).unwrap()
    }

    fn acquire(
        &self,
        id: &str,
        dir: &Path,
        nested: bool,
        count: &str,
        workspace: CheckWorkspace<'_>,
    ) -> CheckSlot {
        let mut journal = Journal::create(&self.home, id, &json!({ "repo": &self.repo })).unwrap();
        CheckSlot::acquire_in_for(
            &self.home,
            &mut journal,
            "verify",
            1,
            &[dir.to_path_buf()],
            nested,
            Some(OsStr::new(count)),
            workspace,
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn write_export(staging: &Path) -> Result<()> {
    fs::create_dir(staging.join(".git"))?;
    fs::write(staging.join("payload"), b"export")?;
    Ok(())
}

fn cache_env(cache: &Path) -> BTreeMap<String, String> {
    BTreeMap::from([("FIXTURE_CACHE".into(), cache.display().to_string())])
}

#[test]
fn extra_lane_publishes_checkout_and_creates_cache_without_touching_legacy() {
    let f = Fixture::new();
    let paths = f.paths();
    let slug = paths.cache.file_name().unwrap().to_str().unwrap();
    let workspace = CheckWorkspace::PerSlot(slug);
    let _first = f.acquire("first", &f.locks, false, "2", workspace);
    let second = f.acquire("second", &f.locks, false, "2", workspace);
    let legacy_checkout = paths.check_root().join(slug).join("checkout");
    fs::create_dir_all(&legacy_checkout).unwrap();
    fs::write(legacy_checkout.join("keep"), b"legacy").unwrap();

    let bound = paths.bind_slot(&second, None).unwrap();
    let (parent, cache) = second.workspace_dirs().unwrap();
    assert_eq!(bound.checkout_parent(), parent.as_path());
    assert_eq!(bound.cache(), cache.as_path());
    assert_eq!(bound.check_root(), paths.check_root());
    assert!(!parent.exists());
    assert!(!cache.exists());

    let checkout = bound.checkout(&[], write_export).unwrap();
    assert_eq!(checkout, parent.join("checkout"));
    assert_eq!(fs::read(checkout.join("payload")).unwrap(), b"export");
    assert!(!cache.exists());
    bound.create_env_cache(&cache_env(&paths.cache)).unwrap();
    assert!(!cache.exists());
    assert!(!paths.cache.exists());
    bound.create_env_cache(&cache_env(&cache)).unwrap();
    assert!(cache.is_dir());
    assert!(!paths.cache.exists());
    assert_eq!(fs::read(legacy_checkout.join("keep")).unwrap(), b"legacy");
}

#[test]
fn numbered_shared_and_wildcard_admission_keep_legacy_paths() {
    let f = Fixture::new();
    let paths = f.paths();
    let slug = paths.cache.file_name().unwrap().to_str().unwrap();
    let first = f.acquire(
        "other",
        &f.locks,
        false,
        "2",
        CheckWorkspace::Shared(Some(OTHER)),
    );
    let second = f.acquire(
        "shared",
        &f.locks,
        false,
        "2",
        CheckWorkspace::Shared(Some(slug)),
    );
    assert!(f.locks.join("check-slot-2.json").is_file());
    assert!(paths.bind_slot(&first, None).is_err());
    let wrong_home =
        ProjectPaths::from_top(&f.root.join("other-home"), f.repo.to_str().unwrap()).unwrap();
    assert!(wrong_home.bind_slot(&second, None).is_err());

    let legacy_parent = paths.check_root().join(slug);
    let shared = paths.bind_slot(&second, None).unwrap();
    assert_eq!(shared.checkout_parent(), legacy_parent.as_path());
    assert_eq!(shared.cache(), paths.cache.as_path());
    assert_eq!(shared.check_root(), paths.check_root());
    drop(second);
    drop(first);

    let wildcard = f.acquire(
        "wildcard",
        &f.locks,
        false,
        "1",
        CheckWorkspace::Shared(None),
    );
    assert!(wildcard.workspace_dirs().is_none());
    let bound = paths.bind_slot(&wildcard, None).unwrap();
    assert_eq!(bound.checkout_parent(), legacy_parent.as_path());
    assert_eq!(bound.cache(), paths.cache.as_path());
}

#[test]
fn nested_storage_is_private_only_when_explicitly_requested() {
    let f = Fixture::new();
    let paths = f.paths();
    let slug = paths.cache.file_name().unwrap().to_str().unwrap();
    let workspace = CheckWorkspace::Shared(Some(slug));
    let private = paths.check_root().join(PRIVATE);
    let other = paths.check_root().join(OTHER_PRIVATE);
    fs::create_dir_all(&private).unwrap();
    fs::create_dir(&other).unwrap();
    let slot = f.acquire("nested", &private, true, "1", workspace);

    let default = paths.bind_slot(&slot, None).unwrap();
    let legacy_parent = paths.check_root().join(slug);
    assert_eq!(default.checkout_parent(), legacy_parent.as_path());
    assert_eq!(default.cache(), paths.cache.as_path());
    assert!(paths.bind_slot(&slot, Some(&other)).is_err());

    let invalid = paths.check_root().join(".nested-slot-invalid");
    let invalid_slot = f.acquire("invalid", &invalid, true, "1", workspace);
    assert!(paths.bind_slot(&invalid_slot, Some(&invalid)).is_err());

    let bound = paths.bind_slot(&slot, Some(&private)).unwrap();
    let parent = private.join("workspaces").join(slug).join("workspace");
    let cache = private.join("cache").join(slug);
    assert_eq!(bound.checkout_parent(), parent.as_path());
    assert_eq!(bound.cache(), cache.as_path());
    assert_eq!(bound.check_root(), paths.check_root());
    assert!(!parent.exists());
    assert!(!cache.exists());

    let checkout = bound.checkout(&[], write_export).unwrap();
    assert_eq!(checkout, parent.join("checkout"));
    bound.create_env_cache(&cache_env(&cache)).unwrap();
    assert!(cache.is_dir());
    assert!(private.join("check-slot.json").is_file());
    assert!(!legacy_parent.exists());
    assert!(!paths.cache.exists());
}

#[cfg(unix)]
#[test]
fn isolated_storage_refuses_linked_ancestors_before_writing() {
    use std::os::unix::fs::symlink;

    let f = Fixture::new();
    let paths = f.paths();
    let slug = paths.cache.file_name().unwrap().to_str().unwrap();
    let workspace = CheckWorkspace::PerSlot(slug);
    let _first = f.acquire("first", &f.locks, false, "2", workspace);
    let second = f.acquire("second", &f.locks, false, "2", workspace);
    let bound = paths.bind_slot(&second, None).unwrap();

    let outside = f.root.join("outside");
    let displaced = outside.join(slug).join("workspace");
    fs::create_dir_all(&displaced).unwrap();
    fs::write(displaced.join("keep"), b"outside").unwrap();
    let lanes = f.home.join("flow-checks-slots");
    fs::create_dir(&lanes).unwrap();
    symlink(&outside, lanes.join("2")).unwrap();
    symlink(&outside, f.home.join("flow-cache-slots")).unwrap();

    assert!(bound
        .checkout(&[], |_| panic!("export ran through a linked ancestor"))
        .is_err());
    assert!(bound.create_env_cache(&cache_env(bound.cache())).is_err());
    assert_eq!(fs::read(displaced.join("keep")).unwrap(), b"outside");
    assert!(!outside.join("2").exists());
}
