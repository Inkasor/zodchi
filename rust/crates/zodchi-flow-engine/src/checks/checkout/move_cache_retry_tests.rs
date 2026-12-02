use super::move_cache_with;
use std::{
    fs::{self, File},
    io::ErrorKind,
    path::PathBuf,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let temp = fs::canonicalize(std::env::temp_dir()).unwrap();
        loop {
            let root = temp.join(format!("zodchi-cache-move-{:016x}", rand::random::<u64>()));
            match fs::create_dir(&root) {
                Ok(()) => return Self(root),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("Cannot create fixture: {error}"),
            }
        }
    }

    // A cache directory with one file in it, and the place it should be parked at.
    fn cache(&self) -> (PathBuf, PathBuf) {
        let from = self.0.join("checkout").join("target");
        fs::create_dir_all(&from).unwrap();
        fs::write(from.join("held.bin"), b"artifact").unwrap();
        (from, self.0.join("parked").join("target"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_cache_held_for_a_moment_is_moved_once_the_holder_lets_go() {
    let fixture = Fixture::new();
    let (from, to) = fixture.cache();
    // On Windows a directory cannot be renamed while a file inside it is open: this is what a
    // test program that is still exiting does to the check cache of the next run in the queue.
    let mut holder = Some(File::open(from.join("held.bin")).unwrap());
    let mut waits = Vec::new();

    move_cache_with(&from, &to, |ms| {
        waits.push(ms);
        holder.take();
    })
    .unwrap();

    assert!(!from.exists());
    assert_eq!(fs::read(to.join("held.bin")).unwrap(), b"artifact");
    if cfg!(windows) {
        assert_eq!(waits.len(), 1, "one wait, then the move: {waits:?}");
    } else {
        assert!(waits.is_empty(), "no wait where the move succeeds at once");
    }
}

#[cfg(windows)]
#[test]
fn a_cache_held_to_the_end_reports_the_old_error_after_bounded_waits() {
    let fixture = Fixture::new();
    let (from, to) = fixture.cache();
    let _holder = File::open(from.join("held.bin")).unwrap();
    let mut waits = Vec::new();

    let error = move_cache_with(&from, &to, |ms| waits.push(ms))
        .unwrap_err()
        .to_string();

    assert!(error.starts_with("Cannot move the check cache "), "{error}");
    assert!(from.join("held.bin").is_file());
    assert!(!to.exists());
    let total: u64 = waits.iter().sum();
    assert!(
        (10_000..=30_000).contains(&total),
        "waits must add up to between 10 and 30 seconds: {waits:?}"
    );
    assert!(waits.len() <= 24, "{waits:?}");
    assert!(
        waits.iter().all(|ms| (50..=2_000).contains(ms)),
        "{waits:?}"
    );
}

#[test]
fn a_missing_cache_fails_at_once_with_the_old_text() {
    let fixture = Fixture::new();
    let from = fixture.0.join("checkout").join("target");
    let to = fixture.0.join("parked").join("target");
    let mut waits = Vec::new();

    let error = move_cache_with(&from, &to, |ms| waits.push(ms))
        .unwrap_err()
        .to_string();

    assert!(error.starts_with("Cannot move the check cache "), "{error}");
    assert!(
        waits.is_empty(),
        "a missing source is not retried: {waits:?}"
    );
}
