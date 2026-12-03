use super::persistent::CheckoutOp;
use super::{read_stored, write_json_atomic, CHECK_WORKSPACE};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zodchi_core::util::{fail, Result};

use crate::checks::{self, CheckBatch, CheckOutcome, CheckSlot, CommandEnvironment, ProjectPaths};
use crate::git::Git;
use crate::journal::Journal;

const STEP: &str = "verify";
const FIRST: &str = "0123456789abcdef0123456789abcdef";
const SECOND: &str = "fedcba9876543210fedcba9876543210";

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    paths: ProjectPaths,
    dirs: [PathBuf; 1],
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("integration", "persistent-checkout").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let home = root.join("home");
        let repo = root.join("repo");
        fs::create_dir(&home).unwrap();
        fs::create_dir(&repo).unwrap();
        let paths = ProjectPaths::from_top(&home, repo.to_str().unwrap()).unwrap();
        let dirs = [root.join("selected")];
        Self {
            root,
            home,
            repo,
            paths,
            dirs,
        }
    }

    fn journal(&self, id: &str) -> Journal {
        Journal::create(&self.home, id, &serde_json::json!({})).unwrap()
    }

    fn slot(&self) -> CheckSlot {
        let mut journal = self.journal("holder");
        CheckSlot::acquire_production_in_for(
            &self.home,
            &mut journal,
            STEP,
            1,
            &self.dirs,
            false,
            None,
            &self.paths,
            Some(1),
            false,
        )
        .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn init(path: &Path, files: &[(&Path, &str)]) -> Result<String> {
    let git = Git::new(path);
    git.run(&["init", "--quiet", "--template="])?;
    for (name, text) in files {
        let file = path.join(name);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, text)?;
    }
    git.run(&["add", "-f", "--", "."])?;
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
    ])?;
    git.rev("HEAD^{tree}")
}

fn pin(stage: &Path, id: &str, files: &[(&Path, &str)]) -> Result<()> {
    let tree = init(stage, files)?;
    write_json_atomic(
        &stage.join(CHECK_WORKSPACE),
        &serde_json::json!({ "id": id, "tree": tree }),
    )
}

fn age(path: &Path) -> SystemTime {
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_000_000_000))
        .unwrap();
    modified(path)
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

#[test]
fn identical_tree_runs_new_commands_and_keeps_source_mtime() {
    let f = Fixture::new();
    let files = [(Path::new("input"), "pinned")];
    let tree = init(&f.repo, &files).unwrap();
    let commands = [String::from(
        "test ! -e generated || exit 21\nprintf 'fresh' > generated",
    )];
    let mut published = None;
    for id in ["first", "second"] {
        let mut journal = f.journal(id);
        let logs = f.root.join(id).join("logs");
        let (outcome, places) = CheckBatch {
            step: STEP,
            round: 1,
            attempt: 1,
            tree: &tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs(2),
            environment: CommandEnvironment {
                repo: None,
                extra: None,
            },
            checks: ("checks", &commands),
            verify: ("args.verify", &[]),
        }
        .run_admitted_in(
            &f.home,
            &mut journal,
            &f.paths,
            &[],
            None,
            (&[], &[]),
            &[],
            (&f.dirs, false, None, false),
            |stage| {
                assert_eq!(checks::live_slot_owners_in(&f.dirs)?[0]["runId"], id);
                assert_eq!(init(stage, &files)?, tree);
                Ok(())
            },
        )
        .unwrap();

        let CheckOutcome::Finished { checkout, evidence } = outcome else {
            panic!("expected completed checks");
        };
        assert_eq!(places.unwrap()[0].join("checkout"), checkout);
        assert_eq!(evidence.len(), 1);
        assert!(checks::passed(&evidence), "{evidence:?}");
        assert_eq!(fs::read(checkout.join("generated")).unwrap(), b"fresh");
        assert_eq!(Git::new(&checkout).rev("HEAD^{tree}").unwrap(), tree);
        assert!(logs.join("checks-1.log").is_file());
        assert_eq!(journal.all("check started", STEP, 1).len(), 1);
        assert_eq!(journal.all("check ended", STEP, 1).len(), 1);
        assert!(!journal
            .events()
            .iter()
            .any(|row| row["kind"] == "waiting for the check slot"));
        assert!(checks::live_slot_owners_in(&f.dirs).unwrap().is_empty());

        let intent = journal.last("intent", STEP, 1).unwrap();
        let marker = read_stored(&checkout.join(CHECK_WORKSPACE)).unwrap();
        assert_eq!(marker["tree"], tree);
        assert_eq!(marker["id"], intent["workspaceId"]);
        let input = checkout.join("input");
        if let Some((old_checkout, timestamp, old_marker)) = &published {
            assert_eq!(&checkout, old_checkout);
            assert_eq!(modified(&input), *timestamp);
            assert_ne!(&marker, old_marker);
        } else {
            published = Some((checkout, age(&input), marker));
        }
    }
}

#[test]
fn one_source_change_installs_one_leaf_with_bounded_work() {
    const ROWS: usize = 32;

    let f = Fixture::new();
    let slot = f.slot();
    let bound = f.paths.bind_slot(&slot, None).unwrap();
    let names: Vec<_> = (0..ROWS)
        .map(|number| PathBuf::from("src").join(format!("input-{number}")))
        .collect();
    let mut files: Vec<_> = names
        .iter()
        .map(|name| (name.as_path(), "original"))
        .collect();
    let checkout = bound
        .checkout_persistent(|stage| pin(stage, FIRST, &files))
        .unwrap();
    let old: Vec<_> = names
        .iter()
        .map(|name| age(&checkout.join(name)))
        .collect();
    files[0].1 = "modified";

    let budgets = BTreeMap::from([
        (CheckoutOp::ListTree, 1),
        (CheckoutOp::TreeRow, 3 * ROWS + 6),
        (CheckoutOp::ReadDir, 16),
        (CheckoutOp::StageEntry, 2 * ROWS + 6),
        (CheckoutOp::OldEntry, 2 * ROWS + 6),
        (CheckoutOp::Lookup, 8 * ROWS + 32),
        (CheckoutOp::CompareSource, ROWS),
        (CheckoutOp::ReadSourceChunk, 8 * ROWS),
        (CheckoutOp::InstallSource, 1),
    ]);
    let mut counts = BTreeMap::new();
    let published = bound
        .checkout_persistent_with(
            |stage| pin(stage, SECOND, &files),
            |op| {
                let actual = counts.entry(op).or_insert(0usize);
                *actual += 1;
                let budget = budgets[&op];
                assert!(
                    *actual <= budget,
                    "operation {op:?}, rows {ROWS}, actual {}, budget {budget}",
                    *actual
                );
                Ok(())
            },
        )
        .unwrap();

    assert_eq!(published, checkout);
    assert_eq!(counts[&CheckoutOp::ListTree], 1);
    assert_eq!(counts[&CheckoutOp::InstallSource], 1);
    assert_eq!(fs::read(checkout.join(&names[0])).unwrap(), b"modified");
    assert_ne!(modified(&checkout.join(&names[0])), old[0]);
    for (name, timestamp) in names.iter().zip(&old).skip(1) {
        assert_eq!(modified(&checkout.join(name)), *timestamp, "{name:?}");
    }
}

#[test]
fn drops_stale_paths_and_does_not_inherit_untracked_or_linked_files() {
    let f = Fixture::new();
    let slot = f.slot();
    let bound = f.paths.bind_slot(&slot, None).unwrap();
    let old = [
        (Path::new("before"), "renamed bytes"),
        (Path::new("obsolete"), "removed bytes"),
        (Path::new("linked"), "unchanged bytes"),
    ];
    let checkout = bound
        .checkout_persistent(|stage| pin(stage, FIRST, &old))
        .unwrap();

    let after = checkout.join("after");
    fs::write(&after, b"renamed bytes").unwrap();
    let untracked_time = age(&after);
    let outside = f.root.join("outside");
    fs::write(&outside, b"unchanged bytes").unwrap();
    let linked = checkout.join("linked");
    fs::remove_file(&linked).unwrap();
    fs::hard_link(&outside, &linked).unwrap();
    let linked_time = age(&outside);

    let added = PathBuf::from("nested").join("source");
    let outside_dir = f.root.join("outside-dir");
    fs::create_dir(&outside_dir).unwrap();
    let sentinel = outside_dir.join("sentinel");
    fs::write(&sentinel, b"outside").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_dir, checkout.join("nested")).unwrap();
    #[cfg(windows)]
    fs::write(checkout.join("nested"), b"old obstruction").unwrap();
    fs::write(checkout.join("generated"), b"not an input").unwrap();

    let next = [
        (Path::new("after"), "renamed bytes"),
        (Path::new("linked"), "unchanged bytes"),
        (added.as_path(), "new contents"),
    ];
    assert_eq!(
        bound
            .checkout_persistent(|stage| pin(stage, SECOND, &next))
            .unwrap(),
        checkout
    );
    assert!(!checkout.join("before").exists());
    assert!(!checkout.join("obsolete").exists());
    assert!(!checkout.join("generated").exists());
    assert_ne!(modified(&after), untracked_time);
    assert_ne!(modified(&linked), linked_time);
    assert_eq!(fs::read(checkout.join(added)).unwrap(), b"new contents");
    fs::write(linked, b"local change").unwrap();
    assert_eq!(fs::read(outside).unwrap(), b"unchanged bytes");
    assert_eq!(fs::read(sentinel).unwrap(), b"outside");
    assert!(!outside_dir.join("source").exists());
}

#[cfg(unix)]
#[test]
fn a_mode_change_replaces_the_leaf_even_when_its_bytes_match() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new();
    let slot = f.slot();
    let bound = f.paths.bind_slot(&slot, None).unwrap();
    let files = [(Path::new("input"), "same bytes")];
    let checkout = bound
        .checkout_persistent(|stage| pin(stage, FIRST, &files))
        .unwrap();
    let input = checkout.join("input");
    let old_tree = Git::new(&checkout).rev("HEAD^{tree}").unwrap();
    let timestamp = age(&input);
    bound
        .checkout_persistent(|stage| {
            let tree = init(stage, &files)?;
            let source = stage.join("input");
            fs::set_permissions(&source, fs::Permissions::from_mode(0o755))?;
            let git = Git::new(stage);
            git.run(&["update-index", "--chmod=+x", "--", "input"])?;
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
                "mode",
            ])?;
            let new_tree = git.rev("HEAD^{tree}")?;
            assert_ne!(new_tree, tree);
            write_json_atomic(
                &stage.join(CHECK_WORKSPACE),
                &serde_json::json!({ "id": SECOND, "tree": new_tree }),
            )
        })
        .unwrap();

    assert_ne!(modified(&input), timestamp);
    assert_eq!(fs::metadata(input).unwrap().permissions().mode() & 0o111, 0o111);
    assert_ne!(Git::new(&checkout).rev("HEAD^{tree}").unwrap(), old_tree);
}

#[test]
fn export_failure_preserves_the_old_workspace_but_a_partial_publish_cannot_resume() {
    let f = Fixture::new();
    let slot = f.slot();
    let bound = f.paths.bind_slot(&slot, None).unwrap();
    let first = [(Path::new("input"), "first")];
    let second = [(Path::new("input"), "second")];
    let checkout = bound
        .checkout_persistent(|stage| pin(stage, FIRST, &first))
        .unwrap();
    let tree = Git::new(&checkout).rev("HEAD^{tree}").unwrap();
    let input = checkout.join("input");
    let timestamp = age(&input);

    let mut abandoned = PathBuf::new();
    let error = bound
        .checkout_persistent(|stage| {
            abandoned = stage.to_path_buf();
            fs::write(stage.join("partial"), b"partial export")?;
            fail("fixture exporter interrupted")
        })
        .unwrap_err();
    assert_eq!(error.to_string(), "fixture exporter interrupted");
    assert!(bound.resume_checkout(FIRST, &tree).unwrap());
    assert_eq!(modified(&input), timestamp);

    let error = bound
        .checkout_persistent(|stage| {
            pin(stage, SECOND, &second)?;
            fs::write(stage.join("untracked"), b"not in the staged tree")?;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "The staged check export does not match its pinned tracked paths."
    );
    assert!(bound.resume_checkout(FIRST, &tree).unwrap());

    let error = bound
        .checkout_persistent_with(
            |stage| {
                assert_ne!(stage, abandoned.as_path());
                pin(stage, SECOND, &second)
            },
            |op| {
                if op == CheckoutOp::InstallSource {
                    fail("fixture publication interrupted")
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
    assert_eq!(error.to_string(), "fixture publication interrupted");
    assert!(!bound.resume_checkout(FIRST, &tree).unwrap());
    assert!(!checkout.join(CHECK_WORKSPACE).exists());

    let recovered = bound
        .checkout_persistent(|stage| pin(stage, SECOND, &second))
        .unwrap();
    assert_eq!(recovered, checkout);
    assert_eq!(fs::read(input).unwrap(), b"second");
    let new_tree = Git::new(&checkout).rev("HEAD^{tree}").unwrap();
    assert!(bound.resume_checkout(SECOND, &new_tree).unwrap());
    assert!(!abandoned.exists());
}
