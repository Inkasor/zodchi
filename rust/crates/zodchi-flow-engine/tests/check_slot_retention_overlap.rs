use serde_json::json;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zodchi_flow_engine::checks::{self, CheckSlot};

const SLUG: &str = "alpha-0123456789ab";
const NOW: u64 = 2_000_000_000;
const WEEK_MS: u64 = 7 * 24 * 3_600 * 1_000;
const CHILD_MARKER: &str = ".check-slot-relative-overlap-fixture";

fn now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(NOW)
}

struct Fixture {
    root: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "check-slot-retention-overlap").unwrap();
        let home = root.join("home");
        fs::create_dir(&home).unwrap();
        Self { root, home }
    }

    fn workspace(&self, lane: usize, slug: &str) -> PathBuf {
        self.home
            .join("flow-checks-slots")
            .join(lane.to_string())
            .join(slug)
            .join("workspace")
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

fn join(base: &Path, parts: &[&str]) -> PathBuf {
    let mut path = base.to_path_buf();
    path.extend(parts.iter().copied());
    path
}

fn entries_under(root: &Path) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            let path = entry.path();
            if kind.is_dir() && !kind.is_symlink() {
                pending.push(path.clone());
            }
            entries.push(path);
        }
    }
    entries.sort();
    entries
}

fn link_dir(label: &str, target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    let result = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let result = std::os::windows::fs::symlink_dir(target, link);

    match result {
        Ok(()) => true,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::PermissionDenied | ErrorKind::Unsupported
            ) || (cfg!(windows) && error.raw_os_error() == Some(1314)) =>
        {
            eprintln!("skipping {label}: directory symlinks unavailable: {error}");
            false
        }
        Err(error) => panic!("{label}: cannot create fixture link: {error}"),
    }
}

#[derive(Clone, Copy)]
enum Setup {
    Empty,
    ExistingRoot,
    RegularFile,
    AliasIntoManaged,
    ManagedLoop,
    CaseInsensitiveHome,
}

impl Setup {
    fn prepare(self, label: &str, f: &Fixture) -> bool {
        let cache = f.home.join("flow-cache-slots");
        match self {
            Self::Empty => true,
            Self::ExistingRoot => {
                fs::create_dir(&cache).unwrap();
                true
            }
            Self::RegularFile => {
                put(&f.root.join("not-a-directory"), b"keep");
                true
            }
            Self::AliasIntoManaged => {
                fs::create_dir(&cache).unwrap();
                link_dir(label, &cache, &f.root.join("alias"))
            }
            Self::ManagedLoop => link_dir(label, &cache, &cache),
            Self::CaseInsensitiveHome => match fs::symlink_metadata(f.root.join("HOME")) {
                Ok(_) => true,
                Err(error) if error.kind() == ErrorKind::NotFound => {
                    eprintln!("skipping {label}: fixture volume is case-sensitive");
                    false
                }
                Err(error) => panic!("{label}: cannot check the fixture volume: {error}"),
            },
        }
    }
}

#[derive(Clone, Copy)]
enum Verdict {
    Accept,
    ScanIssues,
    Overlap,
    Invalid,
}

type Selections = &'static [&'static [&'static str]];
type Row = (&'static str, Selections, Setup, Verdict);

const ROWS: &[Row] = &[
    ("home", &[&["home"]], Setup::Empty, Verdict::Accept),
    ("ancestor", &[&[]], Setup::Empty, Verdict::Accept),
    (
        "home lock directory",
        &[&["home", "locks"]],
        Setup::Empty,
        Verdict::Accept,
    ),
    (
        "root-name prefix only",
        &[&["home", "flow-cache-slots-other", "2"]],
        Setup::Empty,
        Verdict::Accept,
    ),
    (
        "missing workspace root itself",
        &[&["home", "flow-checks-slots"]],
        Setup::Empty,
        Verdict::Overlap,
    ),
    (
        "existing cache root itself",
        &[&["home", "flow-cache-slots"]],
        Setup::ExistingRoot,
        Verdict::Overlap,
    ),
    (
        "below a missing usage root",
        &[&["home", "flow-checks-usage", "8", "selected"]],
        Setup::Empty,
        Verdict::Overlap,
    ),
    (
        "case variant of a missing cache root",
        &[&["home", "FLOW-CACHE-SLOTS", "2"]],
        Setup::Empty,
        Verdict::Overlap,
    ),
    (
        "case variants of existing home and missing root",
        &[&["HOME", "FLOW-CACHE-SLOTS", "2"]],
        Setup::CaseInsensitiveHome,
        Verdict::Overlap,
    ),
    (
        "earlier safe selection must not be created",
        &[&["selected", "missing"], &["home", "flow-cache-slots", "2"]],
        Setup::Empty,
        Verdict::Overlap,
    ),
    (
        "earlier safe selection before a non-directory",
        &[&["selected", "missing"], &["not-a-directory"]],
        Setup::RegularFile,
        Verdict::Invalid,
    ),
    (
        "missing suffix through an alias into managed storage",
        &[&["alias", "2", "selected"]],
        Setup::AliasIntoManaged,
        Verdict::Overlap,
    ),
    (
        "unrelated managed-root loop",
        &[&["selected", "missing"]],
        Setup::ManagedLoop,
        Verdict::ScanIssues,
    ),
    (
        "selection through a managed-root loop",
        &[&["home", "flow-cache-slots", "2"]],
        Setup::ManagedLoop,
        Verdict::Invalid,
    ),
    #[cfg(unix)]
    (
        "ambiguous non-ASCII name directly under home",
        &[&["home", "sélected"]],
        Setup::Empty,
        Verdict::Invalid,
    ),
];

fn check_row(
    root: &Path,
    home: &Path,
    base: &Path,
    label: &str,
    dirs: Selections,
    verdict: Verdict,
) {
    let selected: Vec<_> = dirs.iter().map(|parts| join(base, parts)).collect();
    let before = entries_under(root);
    let result = CheckSlot::retain_extra_lanes_in(home, &selected, u64::MAX, now());
    match verdict {
        Verdict::Accept | Verdict::ScanIssues => {
            let issues = result.expect(label).expect("fixture must not be busy");
            assert_eq!(
                issues.is_empty(),
                matches!(verdict, Verdict::Accept),
                "{label}: {issues:?}"
            );
            for dir in selected.iter().chain(std::iter::once(&home.join("locks"))) {
                assert!(dir.join("check-slot.lock").is_file(), "{label}: {dir:?}");
                assert!(
                    dir.join("check-slot-admission.lock").is_file(),
                    "{label}: {dir:?}"
                );
            }
        }
        Verdict::Overlap | Verdict::Invalid => {
            let error = result.expect_err(label).to_string();
            if matches!(verdict, Verdict::Overlap) {
                assert!(
                    error.contains("inside managed retention root"),
                    "{label}: {error}"
                );
            }
            assert_eq!(entries_under(root), before, "{label}: changed the fixture");
        }
    }
}

#[test]
fn selected_directories_follow_the_overlap_table() {
    for &(label, dirs, setup, verdict) in ROWS {
        let f = Fixture::new();
        if setup.prepare(label, &f) {
            check_row(&f.root, &f.home, &f.root, label, dirs, verdict);
        }
    }
}

#[test]
fn selecting_home_still_retires_an_idle_lane() {
    let f = Fixture::new();
    let old = f.workspace(8, SLUG).join("keep");
    put(&old, b"retire");
    f.set_use(8, SLUG, NOW * 1_000 - WEEK_MS);

    check_row(
        &f.root,
        &f.home,
        &f.root,
        "home with an expired lane",
        &[&["home"]],
        Verdict::Accept,
    );
    assert!(!old.exists());
    assert!(!f.hint(8, SLUG).exists());
}

#[test]
fn relative_nonexistent_selections_use_the_startup_directory() {
    let f = Fixture::new();
    put(&f.root.join(CHILD_MARKER), b"run relative fixtures");
    let output = Command::new(std::env::current_exe().unwrap())
        .current_dir(&f.root)
        .args([
            "--ignored",
            "--exact",
            "check_slot_retention_overlap::relative_overlap_child",
            "--nocapture",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "relative fixture failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(f.root.join("selected").join("check-slot.lock").is_file());
}

#[test]
#[ignore = "run by relative_nonexistent_selections_use_the_startup_directory"]
fn relative_overlap_child() {
    let root = std::env::current_dir().unwrap();
    if !root.join(CHILD_MARKER).is_file() {
        eprintln!("skipping relative_overlap_child: not started in its private fixture");
        return;
    }
    let home = root.join("home");
    const INSIDE: Selections = &[&["home", "flow-cache-slots", "2"]];
    const OUTSIDE: Selections = &[&["selected"]];
    for (label, dirs, verdict) in [
        (
            "relative missing selection inside managed storage",
            INSIDE,
            Verdict::Overlap,
        ),
        (
            "relative missing selection outside managed storage",
            OUTSIDE,
            Verdict::Accept,
        ),
    ] {
        check_row(&root, &home, Path::new(""), label, dirs, verdict);
    }
}
