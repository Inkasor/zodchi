use super::{ProjectPaths, CHECK_WORKSPACE};
use crate::{agent, git::Git};
use serde_json::json;
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use zodchi_core::util::Result;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let root = temp.join(format!("zodchi-git3-{:016x}", rand::random::<u64>()));
            match fs::create_dir(&root) {
                Ok(()) => return Self(root),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("Cannot create fixture: {error}"),
            }
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn init(path: &Path) -> Result<Git> {
    fs::create_dir_all(path)?;
    let git = Git::new(path);
    git.run(&["init", "-q", "--template=", "-b", "fixture"])?;
    git.run(&["config", "--local", "core.autocrlf", "false"])?;
    git.run(&["config", "--local", "core.attributesFile", "/dev/null"])?;
    Ok(git)
}

fn commit(git: &Git, files: &[&str]) -> Result<()> {
    let mut add = vec!["add", "-f", "--"];
    add.extend_from_slice(files);
    git.run(&add)?;
    git.run(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=.git/fixture-hooks",
        "commit",
        "-q",
        "--no-verify",
        "-m",
        "Fixture",
    ])?;
    Ok(())
}

fn head_tree(git: &Git) -> String {
    git.run(&["rev-parse", "--verify", "HEAD^{tree}"])
        .unwrap()
        .trim()
        .into()
}

#[test]
fn resume_checkout_rejects_head_with_a_different_tree() {
    let fixture = Fixture::new();
    let home = fixture.0.join("home");
    fs::create_dir(&home).unwrap();
    let source = init(&fixture.0.join("source")).unwrap();
    fs::write(source.root.join("tree.txt"), b"pinned\n").unwrap();
    commit(&source, &["tree.txt"]).unwrap();

    let paths = ProjectPaths::new(&home, &source).unwrap();
    let checkout = paths
        .checkout(&[], |stage| {
            let git = init(stage)?;
            fs::write(stage.join("tree.txt"), b"pinned\n")?;
            commit(&git, &["tree.txt"])
        })
        .unwrap();
    let git = Git::new(&checkout);
    let pinned = head_tree(&source);
    assert_eq!(head_tree(&git), pinned);

    let id = "fixture-workspace";
    fs::write(
        checkout.join(CHECK_WORKSPACE),
        json!({ "id": id, "tree": &pinned }).to_string(),
    )
    .unwrap();
    assert!(paths.resume_checkout(id, &pinned).unwrap());

    fs::write(checkout.join("tree.txt"), b"different tree\n").unwrap();
    commit(&git, &["tree.txt"]).unwrap();
    assert_ne!(head_tree(&git), pinned);
    assert!(!paths.resume_checkout(id, &pinned).unwrap());
}

#[test]
fn writer_fingerprint_changes_when_only_dirty_unclaimed_bytes_change() {
    let fixture = Fixture::new();
    let git = init(&fixture.0.join("writer")).unwrap();
    fs::write(git.root.join("claimed.txt"), b"claimed baseline\n").unwrap();
    let other = git.root.join("other.txt");
    fs::write(&other, b"base\n").unwrap();
    commit(&git, &["claimed.txt", "other.txt"]).unwrap();

    let claimed = [String::from("claimed.txt")];
    fs::write(&other, b"local edit one\n").unwrap();
    let (before_paths, before_digest) = agent::writer_state(&git.root, &claimed).unwrap();
    assert_eq!(before_paths, ["other.txt"]);
    let (unclaimed_paths, unclaimed_digest) = agent::writer_state(&git.root, &[]).unwrap();
    assert_eq!(unclaimed_paths, before_paths);
    assert_ne!(
        unclaimed_digest, before_digest,
        "include clean claimed paths"
    );

    fs::write(&other, b"local edit two\n").unwrap();
    let (after_paths, after_digest) = agent::writer_state(&git.root, &claimed).unwrap();
    assert_eq!(after_paths, before_paths);
    assert_ne!(after_digest, before_digest, "include dirty unclaimed bytes");
}
