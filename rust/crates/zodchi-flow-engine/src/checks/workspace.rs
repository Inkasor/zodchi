use super::*;

pub(super) fn repo_slug(top: &str) -> Result<String> {
    let top = claims::norm(top)?;
    let claims_dir = claims::claims_dir(&top);
    let name = claims_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    // The claims spelling is readable. A digest distinguishes paths whose punctuation folds to the same name.
    let digest = sha256_hex(claims::fold(&top, &top));
    Ok(format!(
        "{}-{}",
        &name[name.len().saturating_sub(16)..],
        &digest[..12]
    ))
}

impl ProjectPaths {
    pub fn new(home: &Path, git: &Git) -> Result<Self> {
        let top = git.run(&["rev-parse", "--show-toplevel"])?;
        let top = top.trim_end_matches(['\r', '\n']);
        let slug = repo_slug(top)?;
        let home = std::path::absolute(home)?;
        Ok(Self {
            cache: home.join("flow-cache").join(&slug),
            parent: home.join(CHECKS_DIR).join(slug),
            repository: Some(std::path::absolute(top)?),
        })
    }

    /// Records the repository beside its check checkout, so cleanup can find caches of deleted repositories. Only a
    /// real checkout writes it (a dry run writes nothing), at most once a day, and a failure never stops the checks.
    pub(super) fn record_repository(&self) {
        let Some(repository) = &self.repository else {
            return;
        };
        let record = self.parent.join("repository.json");
        let current = repository.to_string_lossy();
        let fresh = read_stored(&record).is_some_and(|value| {
            value["path"].as_str() == Some(current.as_ref())
                && value["lastUsed"]
                    .as_str()
                    .and_then(parse_iso_ms)
                    .is_some_and(|at| now_ms() - at < 86_400_000)
        });
        if !fresh {
            let _ = write_json_atomic(
                &record,
                &json!({ "path": current.as_ref(), "lastUsed": iso() }),
            );
        }
    }

    pub fn private_places(&self) -> [(String, &'static str); 2] {
        [
            (self.parent.display().to_string(), "<check-workspace>"),
            (self.cache.display().to_string(), "<cache>"),
        ]
    }

    pub fn check_root(&self) -> &Path {
        self.parent.parent().expect("flow-checks folder")
    }

    pub fn create_env_cache(&self, env: &BTreeMap<String, String>) -> Result<()> {
        if env
            .values()
            .any(|value| value.contains(self.cache.to_string_lossy().as_ref()))
        {
            fs::create_dir_all(&self.cache)?;
        }
        Ok(())
    }
}

pub(super) fn ordinary_directory(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        } // Reparse point.
    }
    meta.is_dir()
}

/// An existing directory path, or a vacant path with ordinary directory ancestors.
pub(super) fn directory_path(root: &Path, path: &Path, vacant: bool) -> Result<bool> {
    let mut current = root.to_path_buf();
    for part in path
        .strip_prefix(root)
        .expect("path under root")
        .components()
    {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if ordinary_directory(&meta) => {}
            Ok(_) => return Ok(false),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vacant),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(!vacant)
}

pub(crate) fn clear_export(path: &Path) -> Result<()> {
    match remove_entry(path) {
        Ok(()) => Ok(()),
        Err(error)
            if error.kind() == ErrorKind::NotFound
                && fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound) =>
        {
            Ok(())
        }
        Err(error) => fail(format!(
            "Cannot clear the previous check export {}: {error}",
            path.display()
        )),
    }
}

pub(super) fn remove_entry(path: &Path) -> std::io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if ordinary_directory(&meta) {
        let result = fs::remove_dir_all(path);
        #[cfg(windows)]
        if result
            .as_ref()
            .is_err_and(|e| e.kind() == ErrorKind::PermissionDenied)
        {
            // Git's loose objects are read-only on Windows, as some generated files can be.
            remove_read_only_files(path)?;
            return fs::remove_dir_all(path);
        }
        return result;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x10 != 0 {
            // Directory link or junction.
            return fs::remove_dir(path);
        }
        if meta.file_attributes() & 0x400 == 0 && meta.permissions().readonly() {
            return remove_read_only_file(path);
        }
    }
    fs::remove_file(path)
}

#[cfg(windows)]
pub(super) fn remove_read_only_files(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    if ordinary_directory(&meta) {
        for entry in fs::read_dir(path)? {
            remove_read_only_files(&entry?.path())?;
        }
    } else if meta.file_attributes() & 0x400 == 0 && meta.permissions().readonly() {
        remove_read_only_file(path)?;
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn remove_read_only_file(path: &Path) -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn SetFileInformationByHandle(
            file: *mut c_void,
            class: i32,
            info: *mut u32,
            size: u32,
        ) -> i32;
    }
    const DELETE: u32 = 0x0001_0000;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_DISPOSITION_INFO_EX: i32 = 21;
    const FILE_DISPOSITION_DELETE: u32 = 0x01;
    const FILE_DISPOSITION_POSIX_SEMANTICS: u32 = 0x02;
    const FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE: u32 = 0x10;
    // Delete this directory entry without changing the attributes of any other hardlinks to the file.
    let file = OpenOptions::new()
        .access_mode(DELETE | FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut flags = FILE_DISPOSITION_DELETE
        | FILE_DISPOSITION_POSIX_SEMANTICS
        | FILE_DISPOSITION_IGNORE_READONLY_ATTRIBUTE;
    if unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FILE_DISPOSITION_INFO_EX,
            &mut flags,
            std::mem::size_of::<u32>() as u32,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn temp_dir(run: &str, tag: &str) -> Result<PathBuf> {
    let root = std::env::temp_dir();
    // macOS supplies TMPDIR below /var, an alias for /private/var. Use its
    // physical path so Git's attribute checks can still reject links inside it.
    #[cfg(unix)]
    let root = root.canonicalize()?;
    let dir = root.join(format!(
        "zodchi-flow-{run}-{}-{:08x}",
        tag.replace([' ', '.'], "-"),
        rand::random::<u32>()
    ));
    fs::create_dir(&dir)?;
    Ok(dir)
}

pub fn remove(dir: &Path) {
    for _ in 0..5 {
        if fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        pause(200);
    }
}
