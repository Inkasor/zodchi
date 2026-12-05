use super::*;

pub(super) fn zodchi_home() -> Result<PathBuf> {
    // Use Config's home convention without loading account configuration for disk maintenance.
    let home = std::env::var_os("ZODCHI_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".zodchi"));
    Ok(std::path::absolute(home)?)
}

/// The home and the system temp folder are roots the owner chose; links inside them are still refused.
/// On macOS the temp folder sits under the /var link, so its own links are resolved first.
pub(super) fn trusted_root(path: PathBuf) -> PathBuf {
    #[cfg(unix)]
    if let Ok(real) = fs::canonicalize(&path) {
        return real;
    }
    path
}

pub(super) fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

/// Check the ancestors before looking at the leaf. symlink_metadata alone only checks the leaf.
pub(crate) fn checked(path: &Path) -> Result<Option<Metadata>> {
    let mut current = PathBuf::new();
    let mut leaf = None;
    for part in path.components() {
        if part == Component::ParentDir {
            return fail(format!(
                "Cleanup path contains a parent component: {}",
                path.display()
            ));
        }
        current.push(part);
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) if linked(&meta) => {
                return fail(format!(
                    "Cleanup path crosses a link or reparse point: {}",
                    current.display()
                ));
            }
            Ok(meta) => leaf = Some(meta),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return fail(format!("Cannot inspect {}: {error}", current.display())),
        }
    }
    Ok(leaf)
}

pub(crate) fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if checked(path)?.is_none() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<_> = fs::read_dir(path)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<_>>()?;
    paths.sort_unstable();
    Ok(paths)
}

pub(super) fn read_json(path: &Path) -> Result<Option<Value>> {
    match checked(path)? {
        None => Ok(None),
        Some(meta) if meta.is_file() => {
            let text = fs::read_to_string(path)?;
            serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map(Some)
                .map_err(|e| GatewayError(format!("Cannot parse {}: {e}", path.display())))
        }
        Some(_) => fail(format!("Expected a regular file: {}", path.display())),
    }
}

pub(super) fn size(path: &Path, meta: Metadata, excluded: Option<&Path>) -> io::Result<u64> {
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut bytes = 0u64;
    let mut dirs = vec![path.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if excluded.is_some_and(|path| path == entry.path().as_path()) {
                continue;
            }
            let meta = entry.metadata()?;
            if linked(&meta) {
                continue;
            }
            if meta.is_dir() {
                dirs.push(entry.path());
            } else {
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    Ok(bytes)
}

pub(super) fn open_lock(path: &Path) -> Result<File> {
    checked(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    if linked(&file.metadata()?) {
        return fail(format!("Cleanup lock crosses a link: {}", path.display()));
    }
    Ok(file)
}

pub(crate) fn lock_sources(home: &Path, shared: bool) -> Result<File> {
    let lock = open_lock(&journal::flows_dir(home).join(".sources.lock"))?;
    if shared {
        lock.lock_shared()?;
    } else {
        lock.lock()?;
    }
    Ok(lock)
}

/// A cancellation may need to signal the run lock's owner. Serialize those commands
/// separately, so one closer can never mistake another closer for the worker.
pub fn lock_shutdown(journal: &Journal) -> Result<Option<File>> {
    let lock = open_lock(&journal.file(".shutdown.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(super) fn require_file(path: &Path) -> Result<()> {
    if checked(path)?.is_some_and(|meta| meta.is_file()) {
        Ok(())
    } else {
        fail(format!("Expected a regular file: {}", path.display()))
    }
}

pub(super) fn name(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

pub(super) fn ordinary_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir() && !linked(&meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn remove_tree(path: &Path) -> Result<()> {
    match checked(path)? {
        Some(meta) if meta.is_dir() => Ok(fs::remove_dir_all(path)?), // std unlinks nested symlinks and junctions.
        Some(_) => fail(format!("Expected a cleanup directory: {}", path.display())),
        None => fail(format!(
            "Cleanup directory no longer exists: {}",
            path.display()
        )),
    }
}
