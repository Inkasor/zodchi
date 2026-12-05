use std::{
    fs::{self, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

struct ScratchOwner {
    root: PathBuf,
    names: Vec<String>,
    identity: Metadata,
}

impl ScratchOwner {
    fn allocate(parent: &Path, names: &[String]) -> io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let parent = crate::harness::real_path(parent)?;
        for _ in 0..1024 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = parent.join(format!("zodchi-native-owner-{}-{id}", std::process::id()));
            #[cfg(unix)]
            let mut builder = fs::DirBuilder::new();
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&root) {
                Ok(()) => {
                    let identity = fs::symlink_metadata(&root)?;
                    return Ok(Self {
                        root,
                        names: names.to_vec(),
                        identity,
                    });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("native scratch allocation exhausted"))
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn finish(self, completed: &[i64]) -> io::Result<()> {
        let invalid = || io::Error::other("invalid native scratch completion");
        let mut outcomes = vec![None; self.names.len()];
        for &outcome in completed {
            let index = if outcome < 0 { -(outcome + 1) } else { outcome };
            let slot = usize::try_from(index)
                .ok()
                .and_then(|index| outcomes.get_mut(index))
                .ok_or_else(invalid)?;
            if slot.replace(outcome >= 0).is_some() {
                return Err(invalid());
            }
        }
        if outcomes.iter().all(|outcome| *outcome == Some(true)) {
            return self.remove_owned(&self.root);
        }
        let mut errors = Vec::new();
        let mut can_mark_owner = true;
        for (name, outcome) in self.names.iter().zip(outcomes) {
            if let Err(error) = self.check_root() {
                errors.push(error.to_string());
                can_mark_owner = false;
                break;
            }
            let target = self.root.join(name);
            let result = match outcome {
                Some(true) => self.remove_owned(&target),
                Some(false) => crate::harness::mark_failed_world(&target),
                None => fs::create_dir_all(&target),
            };
            if let Err(error) = result {
                errors.push(format!("{name}: {error}"));
                if outcome.is_none() {
                    can_mark_owner = false;
                }
            }
        }
        if can_mark_owner {
            let result = self
                .check_root()
                .and_then(|()| fs::write(self.root.join(".zodchi-owner"), b"native scratch\n"));
            if let Err(error) = result {
                errors.push(error.to_string());
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(io::Error::other(errors.join("\n")))
        }
    }

    fn check_root(&self) -> io::Result<()> {
        let changed = || io::Error::other("native scratch root changed");
        let current = fs::symlink_metadata(&self.root)?;
        if !current.is_dir() || current.file_type().is_symlink() {
            return Err(changed());
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if current.file_attributes() & 0x400 != 0 {
                return Err(changed());
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if current.dev() != self.identity.dev() || current.ino() != self.identity.ino() {
                return Err(changed());
            }
        }
        #[cfg(not(unix))]
        let _ = &self.identity;
        Ok(())
    }

    fn remove_owned(&self, target: &Path) -> io::Result<()> {
        for attempt in 0..=5 {
            match self.check_root() {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            }
            match crate::harness::remove_with_retry(target) {
                Err(error)
                    if cfg!(windows)
                        && attempt < 5
                        && matches!(error.raw_os_error(), Some(5 | 32 | 33 | 145)) =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                result => return result,
            }
        }
        unreachable!()
    }
}

pub(crate) fn serve(
    parent: &Path,
    names: &[String],
    input: &mut dyn io::Read,
    output: &mut dyn io::Write,
) -> io::Result<()> {
    let owner = ScratchOwner::allocate(parent, names)?;
    serde_json::to_writer(&mut *output, owner.root())?;
    output.write_all(b"\n")?;
    output.flush()?;
    let mut request = Vec::new();
    input.take(16 * 1024 + 1).read_to_end(&mut request)?;
    if request.is_empty() {
        return Ok(());
    }
    let invalid = || io::Error::other("invalid native scratch completion");
    if request.len() > 16 * 1024
        || request.last() != Some(&b'\n')
        || request[..request.len() - 1].contains(&b'\n')
    {
        return Err(invalid());
    }
    let completed: Vec<i64> =
        serde_json::from_slice(&request[..request.len() - 1]).map_err(|_| invalid())?;
    owner.finish(&completed)
}

#[test]
fn cleanup_error_still_finishes_later_outcomes() -> io::Result<()> {
    let names = ["busy", "failed", "passed"].map(String::from);
    let owner = ScratchOwner::allocate(&std::env::temp_dir(), &names)?;
    let root = owner.root().to_owned();
    for name in &names {
        fs::create_dir(root.join(name))?;
    }
    // A directory occupying the record path makes the first removal fail on every platform.
    fs::create_dir(root.join(".zodchi-delete-busy"))?;
    let error = owner.finish(&[0, -2, 2]).unwrap_err();
    assert!(error.to_string().contains("busy"));
    assert!(root.join("busy").is_dir());
    assert!(root.join("failed").join(".zodchi-e2e-failed").is_file());
    assert!(!root.join("passed").exists());
    fs::remove_dir_all(root)
}

#[cfg(test)]
mod tests;
