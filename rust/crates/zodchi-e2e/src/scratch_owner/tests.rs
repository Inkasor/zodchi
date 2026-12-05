use super::{serve, ScratchOwner};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

struct Temp(PathBuf);

impl Temp {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "zodchi-scratch-owner-test-{}-{id}",
                std::process::id()
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn names() -> Vec<String> {
    vec!["cli-status".into(), "cli-submit-pipe".into()]
}

fn fixture(root: &Path, name: &str) -> io::Result<PathBuf> {
    let world = root.join(name).join("world");
    fs::create_dir_all(&world)?;
    let journal = world.join("events.jsonl");
    fs::write(&journal, b"{\"kind\":\"started\"}\n")?;
    Ok(journal)
}

#[cfg(unix)]
fn directory_link(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn directory_link(target: &Path, link: &Path) -> io::Result<()> {
    let output = std::process::Command::new("node")
        .args([
            "-e",
            "require('node:fs').symlinkSync(process.argv[1], process.argv[2], 'junction')",
            "--",
        ])
        .arg(target)
        .arg(link)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(())
}

#[test]
fn mixed_result_removes_only_the_completed_scenario() -> io::Result<()> {
    let temp = Temp::new()?;
    let names = names();
    let owner = ScratchOwner::allocate(&temp.0, &names)?;
    let other = ScratchOwner::allocate(&temp.0, &names)?;
    assert_ne!(owner.root(), other.root());

    let passed = fixture(owner.root(), &names[0])?;
    let failed = fixture(owner.root(), &names[1])?;
    let other_job = fixture(other.root(), &names[0])?;
    let bin = owner.root().join("bin");
    fs::create_dir(&bin)?;
    fs::write(bin.join("candidate"), b"private copy")?;

    owner.finish(&[0])?;

    assert!(!passed.parent().unwrap().parent().unwrap().exists());
    assert_eq!(fs::read(failed)?, b"{\"kind\":\"started\"}\n");
    assert_eq!(fs::read(other_job)?, b"{\"kind\":\"started\"}\n");
    assert_eq!(fs::read(bin.join("candidate"))?, b"private copy");
    Ok(())
}

#[test]
fn all_completed_removes_the_root_without_following_a_directory_link() -> io::Result<()> {
    let temp = Temp::new()?;
    let names = names();
    let outside = fixture(&temp.0, "other-job")?;
    let owner = ScratchOwner::allocate(&temp.0, &names)?;
    let root = owner.root().to_path_buf();
    let journal = fixture(&root, &names[0])?;
    fixture(&root, &names[1])?;
    directory_link(
        outside.parent().unwrap(),
        &journal.parent().unwrap().join("outside"),
    )?;

    owner.finish(&[1, 0])?;

    assert!(!root.exists());
    assert_eq!(fs::read(outside)?, b"{\"kind\":\"started\"}\n");
    Ok(())
}

#[test]
fn invalid_completion_is_rejected_before_removing_any_scenario() -> io::Result<()> {
    let temp = Temp::new()?;
    let names = names();
    for indices in [[0, 0], [0, 2]] {
        let owner = ScratchOwner::allocate(&temp.0, &names)?;
        let journal = fixture(owner.root(), &names[0])?;
        let error = owner.finish(&indices).unwrap_err();
        assert_eq!(error.to_string(), "invalid native scratch completion");
        assert_eq!(fs::read(journal)?, b"{\"kind\":\"started\"}\n");
    }
    Ok(())
}

#[test]
fn a_root_replaced_by_a_directory_link_is_refused() -> io::Result<()> {
    let temp = Temp::new()?;
    let outside = fixture(&temp.0, "other-job")?;
    let names = names();
    let owner = ScratchOwner::allocate(&temp.0, &names)?;
    let root = owner.root().to_path_buf();
    fs::remove_dir(&root)?;
    directory_link(outside.parent().unwrap(), &root)?;

    let error = owner.finish(&[0, 1]).unwrap_err();

    assert_eq!(error.to_string(), "native scratch root changed");
    assert!(fs::symlink_metadata(root).is_ok());
    assert_eq!(fs::read(outside)?, b"{\"kind\":\"started\"}\n");
    Ok(())
}

#[test]
fn eof_and_truncated_completion_keep_the_announced_root() -> io::Result<()> {
    let temp = Temp::new()?;
    let names = names();
    for (mut input, expected) in [
        (&b""[..], None),
        (&b"[0,1"[..], Some("invalid native scratch completion")),
    ] {
        let mut output = Vec::new();
        let result = serve(&temp.0, &names, &mut input, &mut output);
        match expected {
            None => result?,
            Some(text) => assert_eq!(result.unwrap_err().to_string(), text),
        }
        let root: PathBuf = serde_json::from_slice(&output)?;
        assert!(root.is_dir());
        assert_eq!(
            root.parent(),
            Some(crate::harness::real_path(&temp.0)?.as_path())
        );
    }
    Ok(())
}
