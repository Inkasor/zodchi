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

    fn finish(self, completed: &[usize]) -> io::Result<()> {
        let mut seen = vec![false; self.names.len()];
        for &index in completed {
            if index >= seen.len() || seen[index] {
                return Err(io::Error::other("invalid native scratch completion"));
            }
            seen[index] = true;
        }
        if completed.is_empty() {
            return Ok(());
        }
        if completed.len() == self.names.len() {
            return self.remove_owned(&self.root);
        }
        for &index in completed {
            self.remove_owned(&self.root.join(&self.names[index]))?;
        }
        Ok(())
    }

    fn check_root(&self) -> io::Result<()> {
        let changed = || io::Error::other("native scratch root changed");
        let current = fs::symlink_metadata(&self.root).map_err(|_| changed())?;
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
        #[cfg(not(windows))]
        {
            self.check_root()?;
            fs::remove_dir_all(target)
        }
        #[cfg(windows)]
        {
            for attempt in 0..=5 {
                self.check_root()?;
                match fs::remove_dir_all(target) {
                    Ok(()) => return Ok(()),
                    Err(e) => {
                        if attempt < 5 && matches!(e.raw_os_error(), Some(5 | 32 | 33 | 145)) {
                            std::thread::sleep(std::time::Duration::from_millis(100));
                            continue;
                        }
                        return Err(e);
                    }
                }
            }
            unreachable!()
        }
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
    let completed: Vec<usize> =
        serde_json::from_slice(&request[..request.len() - 1]).map_err(|_| invalid())?;
    owner.finish(&completed)
}

#[cfg(test)]
mod tests;
