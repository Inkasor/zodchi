pub(super) mod cargo;
use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckoutRound {
    New,
    Preparation,
    AfterFormatter,
}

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
        git.run(&["rev-parse", "--show-toplevel"])?;
        let common = git.run(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        let common = Path::new(common.trim_end_matches(['\r', '\n']));
        if !common.is_absolute() {
            return fail("Git did not report an absolute common directory.");
        }
        let common = fs::canonicalize(common)?;
        if !fs::metadata(&common)?.is_dir() {
            return fail("Git common directory is not a directory.");
        }
        let primary = common
            .file_name()
            .is_some_and(|name| name == ".git")
            .then(|| {
                let parent = common.parent()?;
                let spelling = Git::new(parent)
                    .run(&["rev-parse", "--show-toplevel"])
                    .ok()?;
                let spelling = spelling.trim_end_matches(['\r', '\n']);
                let root = Path::new(spelling);
                (root.is_absolute() && fs::canonicalize(root).ok().as_deref() == Some(parent))
                    .then(|| spelling.to_owned())
            })
            .flatten();
        let slug = if let Some(primary) = primary {
            repo_slug(&primary)?
        } else {
            let spelling = common.to_string_lossy();
            let readable = repo_slug(&spelling)?;
            let digest = sha256_hex(format!("git-common-directory:{spelling}"));
            format!(
                "{}-{}",
                readable.rsplit_once('-').expect("slug").0,
                &digest[..12]
            )
        };
        let home = std::path::absolute(home)?;
        let (parent, cache) = super::slot_workspaces::workspace_dirs_for(&home, &slug, 1);
        Ok(Self {
            cache,
            parent,
            repository: Some(common),
        })
    }

    #[doc(hidden)]
    pub fn from_top(home: &Path, top: &str) -> Result<Self> {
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
        self.record_repository_at(&self.parent);
    }

    pub(super) fn record_repository_at(&self, parent: &Path) {
        let Some(repository) = &self.repository else {
            return;
        };
        let record = parent.join("repository.json");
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

    #[doc(hidden)]
    pub fn bind_slot(
        &self,
        slot: &CheckSlot,
        nested_storage: Option<&Path>,
    ) -> Result<BoundProjectPaths<'_>> {
        if slot.files.is_empty() || slot.workspace_home.join(CHECKS_DIR) != self.check_root() {
            return fail("The check slot does not belong to this workspace home.");
        }
        slot.set_repository(self)?;
        let slug = self
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .expect("repository slug");
        if let Some(private) = nested_storage {
            let valid_name = private
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(".nested-slot-"))
                .is_some_and(|suffix| {
                    suffix.len() == 32 && suffix.bytes().all(|b| b.is_ascii_hexdigit())
                });
            let home = self.check_root().parent().expect("workspace home");
            if private.parent() != Some(self.check_root())
                || !valid_name
                || !directory_path(home, private, false)?
                || slot.files.len() != 1
                || Some(fs::canonicalize(private)?.as_path()) != slot.files[0].receipt.parent()
            {
                return fail("The nested storage does not match the held check slot.");
            }
            return Ok(BoundProjectPaths {
                original: self,
                parent: private.join("workspaces").join(slug).join("workspace"),
                cache: private.join("cache").join(slug),
                storage: BoundStorage::Nested(private.to_path_buf()),
            });
        }
        let (parent, cache) = match slot.workspace_dirs() {
            Some(pair) => pair,
            None if slot.wildcard_slot_one && slot.owner["repoSlug"].is_null() => {
                (self.parent.clone(), self.cache.clone())
            }
            None => return fail("The check slot has no workspace paths."),
        };
        let storage = if parent == self.parent && cache == self.cache {
            BoundStorage::Legacy
        } else {
            BoundStorage::Lane
        };
        Ok(BoundProjectPaths {
            original: self,
            parent,
            cache,
            storage,
        })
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

#[doc(hidden)]
pub struct BoundProjectPaths<'a> {
    pub(super) original: &'a ProjectPaths,
    pub(super) parent: PathBuf,
    pub(super) cache: PathBuf,
    pub(super) storage: BoundStorage,
}

pub(super) enum BoundStorage {
    Legacy,
    Lane,
    Nested(PathBuf),
}

impl BoundProjectPaths<'_> {
    #[doc(hidden)]
    pub fn bind_check_environment(
        &self,
        plan: &crate::verify::Plan,
    ) -> Result<BTreeMap<String, String>> {
        plan.bind_check_environment(self.cache(), matches!(self.storage, BoundStorage::Legacy))
    }

    #[doc(hidden)]
    pub fn bind_setup_environment(
        &self,
        plan: &crate::verify::Plan,
    ) -> Result<BTreeMap<String, String>> {
        plan.bind_setup_environment(self.cache(), matches!(self.storage, BoundStorage::Legacy))
    }

    #[doc(hidden)]
    pub fn private_places(&self) -> [(String, &'static str); 2] {
        [
            (
                self.checkout_parent().display().to_string(),
                "<check-workspace>",
            ),
            (self.cache().display().to_string(), "<cache>"),
        ]
    }

    pub fn checkout_parent(&self) -> &Path {
        &self.parent
    }

    pub fn cache(&self) -> &Path {
        &self.cache
    }

    pub fn check_root(&self) -> &Path {
        self.original.check_root()
    }

    pub fn create_env_cache(&self, env: &BTreeMap<String, String>) -> Result<()> {
        if matches!(self.storage, BoundStorage::Legacy) {
            return self.original.create_env_cache(env);
        }
        if env
            .values()
            .any(|value| value.contains(self.cache.to_string_lossy().as_ref()))
        {
            ensure_ordinary_dirs(self.storage_base()?, &self.cache)?;
        }
        Ok(())
    }

    pub(super) fn storage_base(&self) -> Result<&Path> {
        let home = self.original.check_root().parent().expect("workspace home");
        match &self.storage {
            BoundStorage::Legacy | BoundStorage::Lane => Ok(home),
            BoundStorage::Nested(private) => {
                if !directory_path(home, private, false)? {
                    return fail("The nested storage directory is no longer ordinary.");
                }
                Ok(private)
            }
        }
    }
}

pub(super) fn ensure_ordinary_dirs(base: &Path, target: &Path) -> Result<()> {
    let relative = target
        .strip_prefix(base)
        .map_err(|_| GatewayError("Storage path is outside its base.".into()))?;
    let mut current = base.to_path_buf();
    for part in relative.components() {
        if !matches!(part, std::path::Component::Normal(_)) {
            return fail("Invalid storage path component.");
        }
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if ordinary_directory(&meta) => continue,
            Ok(_) => return fail("Storage path contains a non-directory or link."),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                if !ordinary_directory(&fs::symlink_metadata(&current)?) {
                    return fail("Storage path contains a non-directory or link.");
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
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

#[cfg(test)]
mod cargo_tests;
