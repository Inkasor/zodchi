use super::*;

impl ProjectPaths {
    pub(super) fn resume_checkout(&self, workspace_id: &str, tree: &str) -> Result<bool> {
        let checkout = self.parent.join("checkout");
        let dot_git = checkout.join(".git");
        if !directory_path(self.check_root(), &dot_git, false)? {
            return Ok(false);
        }
        Ok(checkout_matches(&checkout, workspace_id, tree))
    }

    /// Stage the exact tree first. Carry over only real directories that are still ignored by that tree and
    /// do not intersect its tracked paths. Discard the old checkout and any sibling fixtures before publishing.
    /// The slot must be held until the caller is finished with the published checkout.
    pub fn checkout(
        &self,
        cache: &[String],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        let root = self.check_root();
        fs::create_dir_all(root)?;
        if !directory_path(root, &self.parent, false)? {
            clear_export(&self.parent)?;
            fs::create_dir(&self.parent)?;
        }
        self.record_repository();
        self.checkout_at(root, &self.parent, cache, export)
    }

    fn checkout_at(
        &self,
        root: &Path,
        parent: &Path,
        cache: &[String],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        // Git writes into a unique stage. If the engine dies during the export, an old Git process cannot write
        // into the next holder's checkout. Keep the path short for Git object paths on Windows.
        let stage = StagedExport::new(parent)?;
        let staging = stage.0.as_path();
        export(staging)?;
        crate::boundary::cut("check export staging");
        let checkout = parent.join("checkout");
        let cache_receipt = ".git/zodchi-check-cache.json";
        let has_previous = directory_path(root, &checkout.join(".git"), false)?;
        let previous = has_previous
            .then(|| read_stored(&checkout.join(cache_receipt)))
            .flatten()
            .unwrap_or(Value::Null);
        let snapshot = Git::new(staging);
        let mut eligible = Vec::new();
        for entry in cache {
            if directory_path(staging, &staging.join(entry), true)?
                && ignored_cache(&snapshot, entry)?
            {
                eligible.push(entry);
            }
        }
        eligible.sort();
        fs::write(staging.join(cache_receipt), json!(eligible).to_string())?;
        // Invalidate the old workspace before moving any of its generated files.
        if has_previous {
            match fs::remove_file(checkout.join(CHECK_WORKSPACE)) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        // Park caches at a fixed path until the new checkout is in place. If the engine is cut between these
        // moves, the next step can still restore them without involving the interrupted export.
        let parked = parent.with_extension("cache");
        for entry in &eligible {
            let from = checkout.join(entry);
            if previous
                .as_array()
                .is_some_and(|paths| paths.iter().any(|path| path == entry.as_str()))
                && directory_path(&checkout, &from, false)?
            {
                let to = parked.join(entry);
                if directory_path(root, &to, true)? {
                    move_cache(&from, &to)?;
                }
            }
        }
        for entry in fs::read_dir(parent)? {
            let path = entry?.path();
            if path != staging && path != parent.join("repository.json") {
                clear_export(&path)?;
            }
        }
        stage.rename_checkout(&checkout, pause).map_err(|e| {
            GatewayError(format!(
                "Cannot publish the check checkout {}: {e}",
                checkout.display()
            ))
        })?;
        remove_stage_marker(staging)?;
        for entry in eligible {
            let from = parked.join(entry);
            if directory_path(root, &from, false)? {
                move_cache(&from, &checkout.join(entry))?;
            }
        }
        clear_export(&parked)?;
        Ok(checkout)
    }
}

fn checkout_matches(checkout: &Path, workspace_id: &str, tree: &str) -> bool {
    read_stored(&checkout.join(CHECK_WORKSPACE)).as_ref()
        == Some(&json!({ "id": workspace_id, "tree": tree }))
        && Git::new(checkout)
            .rev_once("HEAD^{tree}")
            .is_ok_and(|head| head == tree)
}

impl BoundProjectPaths<'_> {
    pub(super) fn resume_checkout(&self, workspace_id: &str, tree: &str) -> Result<bool> {
        if matches!(self.storage, BoundStorage::Legacy) {
            return self.original.resume_checkout(workspace_id, tree);
        }
        let checkout = self.parent.join("checkout");
        if !directory_path(self.storage_base()?, &checkout.join(".git"), false)? {
            return Ok(false);
        }
        match fs::symlink_metadata(checkout.join(CHECK_WORKSPACE)) {
            Ok(meta) if super::slots::ordinary_file(&meta) => {}
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        }
        Ok(checkout_matches(&checkout, workspace_id, tree))
    }

    pub fn checkout(
        &self,
        cache: &[String],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        if matches!(self.storage, BoundStorage::Legacy) {
            return self.original.checkout(cache, export);
        }
        let root = self.storage_base()?;
        ensure_ordinary_dirs(root, self.parent.parent().expect("workspace parent"))?;
        if !directory_path(root, &self.parent, false)? {
            clear_export(&self.parent)?;
            fs::create_dir(&self.parent)?;
        }
        self.original.record_repository_at(&self.parent);
        self.original.checkout_at(root, &self.parent, cache, export)
    }
}

pub(crate) fn is_check_stage(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix(".p-"))
        .is_some_and(|nonce| {
            nonce.len() == 8
                && nonce
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

pub(super) fn stage_marker(path: &Path) -> PathBuf {
    let repo = path.parent().expect("stage parent");
    let mut name = repo.file_name().expect("repository slug").to_os_string();
    name.push(".stage-");
    name.push(path.file_name().expect("stage name"));
    repo.with_file_name(name)
}

pub(crate) fn is_repo_check_stage(path: &Path) -> Result<bool> {
    if !is_check_stage(path) {
        return Ok(false);
    }
    match fs::symlink_metadata(stage_marker(path)) {
        Ok(meta) if meta.is_file() => return Ok(true),
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Old exports have no marker. A published checkout can have sibling fixtures with the same spelling.
    let repo = path.parent().expect("stage parent");
    Ok(!directory_path(repo, &repo.join("checkout/.git"), false)?)
}

pub(super) fn remove_stage_marker(path: &Path) -> io::Result<()> {
    match fs::remove_file(stage_marker(path)) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub(crate) fn clear_repo_check_stage(path: &Path) -> Result<()> {
    clear_export(path)?;
    Ok(remove_stage_marker(path)?)
}

impl StagedExport {
    pub(super) fn new(root: &Path) -> Result<Self> {
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if is_repo_check_stage(&path)? && directory_path(root, &path, false)? {
                clear_repo_check_stage(&path)?;
            }
        }
        loop {
            let path = root.join(format!(".p-{:08x}", rand::random::<u32>()));
            match fs::symlink_metadata(&path) {
                Ok(_) => continue,
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            let marker = stage_marker(&path);
            match File::create_new(&marker) {
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
            if let Err(error) = fs::create_dir(&path) {
                let _ = fs::remove_file(&marker);
                return Err(error.into());
            }
            return Ok(Self(path));
        }
    }

    pub(super) fn rename_checkout(
        &self,
        checkout: &Path,
        mut wait: impl FnMut(u64),
    ) -> io::Result<()> {
        let parent = self.0.parent().expect("stage parent");
        let marker = stage_marker(&self.0);
        let mut delays = [50, 100, 150, 200, 250, 250].into_iter();
        loop {
            // The slot is held. Require this stage's marker and check for any new destination entry.
            if !ordinary_directory(&fs::symlink_metadata(parent)?)
                || !ordinary_directory(&fs::symlink_metadata(&self.0)?)
                || !fs::symlink_metadata(&marker)?.is_file()
            {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "the check stage is no longer owned",
                ));
            }
            match fs::symlink_metadata(checkout) {
                Ok(_) => {
                    return Err(io::Error::new(
                        ErrorKind::AlreadyExists,
                        "destination already exists",
                    ))
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            match fs::rename(&self.0, checkout) {
                Err(error)
                    if cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) =>
                {
                    let Some(delay) = delays.next() else {
                        return Err(error);
                    };
                    wait(delay);
                }
                result => return result,
            }
        }
    }
}

pub(super) fn move_cache(from: &Path, to: &Path) -> Result<()> {
    move_cache_with(from, to, |ms| {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    })
}

pub(super) fn move_cache_with(from: &Path, to: &Path, mut wait: impl FnMut(u64)) -> Result<()> {
    const ERROR_ACCESS_DENIED: i32 = 5;
    fs::create_dir_all(to.parent().expect("cache parent"))?;
    let mut delays = [
        100, 200, 400, 800, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500, 1500,
        1500, 1500, 1500,
    ]
    .into_iter();
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                if cfg!(windows)
                    && matches!(
                        error.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    )
                {
                    if let Some(delay) = delays.next() {
                        wait(delay);
                        continue;
                    }
                }
                return Err(GatewayError(format!(
                    "Cannot move the check cache {} to {}: {error}",
                    from.display(),
                    to.display()
                )));
            }
        }
    }
}

pub(super) fn ignored_cache(snapshot: &Git, entry: &str) -> Result<bool> {
    let out = snapshot.output(
        &[
            "-c",
            "core.excludesFile=",
            "check-ignore",
            "--no-index",
            "-q",
            "--",
            &format!("{entry}/"),
        ],
        &[("GIT_LITERAL_PATHSPECS", "0".into())],
        None,
    )?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => fail(format!(
            "Git could not check whether {entry:?} is ignored: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

#[cfg(test)]
#[path = "checkout/move_cache_retry_tests.rs"]
mod move_cache_retry_tests;

#[path = "checkout/persistent.rs"]
mod persistent;
#[cfg(test)]
#[path = "checkout/persistent_tests.rs"]
mod persistent_tests;
#[cfg(test)]
#[path = "short_lived_callers_tests.rs"]
mod short_lived_callers_tests;
