use super::*;

pub(super) fn profile_packages() -> Result<PathBuf> {
    Ok(std::path::absolute(
        user_home().join(".zodchi").join(PACKAGES),
    )?)
}

impl PackageRoot {
    pub(super) fn for_home(home: &Path, profile_packages: Option<&Path>) -> Result<Vec<Self>> {
        let local = home.join(PACKAGES);
        // Windows paths can also name the same directory with a different case or a short name.
        let local_is_profile = if let Some(profile) = profile_packages {
            local == profile
                || (checked(&local)?.is_some()
                    && checked(profile)?.is_some()
                    && fs::canonicalize(&local)? == fs::canonicalize(profile)?)
        } else {
            false
        };
        let mut roots = vec![Self {
            path: local,
            scope: if local_is_profile {
                ArchiveScope::Shared { allow_legacy: true }
            } else {
                ArchiveScope::Local
            },
        }];
        // The claim writer uses the default profile even when ZODCHI_HOME overrides the journals.
        if let Some(profile) = profile_packages.filter(|_| !local_is_profile) {
            roots.push(Self {
                path: profile.to_owned(),
                scope: ArchiveScope::Shared {
                    allow_legacy: false,
                },
            });
        }
        Ok(roots)
    }
}

pub(super) fn home_key(home: &Path) -> Result<String> {
    let home = std::path::absolute(home)?;
    checked(&home)?;
    Ok(sha256_hex(
        fs::canonicalize(home)?.as_os_str().as_encoded_bytes(),
    ))
}

pub(super) fn package_home_markers(packages: &Path, id: &str) -> PathBuf {
    packages
        .with_file_name("package-journal-homes")
        .join(id_key(id))
}

pub(super) fn record_package_home(home: &Path, packages: &Path, id: &str) -> Result<()> {
    if !journal::is_run_id(id) {
        return fail(format!("Not a run id: {id}"));
    }
    let marker = package_home_markers(packages, id).join(home_key(home)?);
    checked(&marker)?;
    fs::create_dir_all(marker)?;
    Ok(())
}

/// Keep ownership evidence in the profile even if a journal disappears. Legacy claim writers can
/// keep reading and writing their original JSON format. Missing evidence leaves the claim in place.
pub fn note_package_home(home: &Path, id: &str) {
    if let Err(error) = profile_packages().and_then(|root| record_package_home(home, &root, id)) {
        eprintln!("Could not record the package journal home for {id}: {error}");
    }
}

pub(super) fn package_ids(value: &Value) -> impl Iterator<Item = &str> {
    [&value["run"], &value["runId"]]
        .into_iter()
        .filter_map(Value::as_str)
        .filter(|id| !id.is_empty())
}

pub(super) fn package_decision(
    home: &Path,
    root: &PackageRoot,
    value: &Value,
    kind: Kind,
) -> Result<Option<Decision>> {
    let mut has_id = false;
    for id in package_ids(value) {
        has_id = true;
        if !journal::is_run_id(id)
            || checked(&journal::flows_dir(home).join(id))?.is_some()
            || retired_journal_exists(home, id)?
        {
            return Ok(None);
        }
    }
    Ok(if has_id {
        if let ArchiveScope::Shared { .. } = root.scope {
            let owner = home_key(home)?;
            for id in package_ids(value) {
                let markers = entries(&package_home_markers(&root.path, id))?;
                let [marker] = markers.as_slice() else {
                    return Ok(Some(Decision::Keep(AMBIGUOUS_HOME)));
                };
                if name(marker) != Some(owner.as_str())
                    || !checked(marker)?.is_some_and(|m| m.is_dir())
                {
                    return Ok(Some(Decision::Keep(AMBIGUOUS_HOME)));
                }
            }
        }
        Some(Decision::Remove("run journal is missing"))
    } else if kind == Kind::Claim
        && !matches!(
            root.scope,
            ArchiveScope::Shared {
                allow_legacy: false
            }
        )
        && value["status"].is_string()
        && (value["label"].is_string() || value["files"].is_array())
    {
        Some(Decision::Remove("legacy claim has no run id"))
    } else {
        None
    })
}

impl Packages {
    pub(super) fn scan(
        home: &Path,
        profile_packages: Option<&Path>,
        journals: bool,
        claims: bool,
    ) -> Self {
        let mut packages = Self::default();
        if journals || claims {
            match PackageRoot::for_home(home, profile_packages) {
                Ok(roots) => {
                    for root in roots {
                        packages.read(home, &root, journals, claims);
                    }
                }
                Err(error) => packages.errors.push(error.0),
            }
        }
        packages
    }

    pub(super) fn read(&mut self, home: &Path, root: &PackageRoot, references: bool, claims: bool) {
        let mut dirs = vec![root.path.clone()];
        while let Some(dir) = dirs.pop() {
            let files = match entries(&dir) {
                Ok(entries) => entries,
                Err(error) => {
                    self.errors.push(error.0);
                    continue;
                }
            };
            for path in files {
                let Some(file) = name(&path) else { continue };
                if matches!(file, ".lock" | "lock") || (file == ".removed" && !references) {
                    continue;
                }
                match fs::symlink_metadata(&path) {
                    Ok(meta) if linked(&meta) => {
                        self.errors.push(format!(
                            "Package reference crosses a link: {}",
                            path.display()
                        ));
                        continue;
                    }
                    Ok(meta) if meta.is_dir() => {
                        dirs.push(path);
                        continue;
                    }
                    Ok(meta) if meta.is_file() => {}
                    Ok(_) => continue,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(e) => {
                        self.errors
                            .push(format!("Cannot inspect {}: {e}", path.display()));
                        continue;
                    }
                }
                let Ok(relative) = path.strip_prefix(&root.path) else {
                    continue;
                };
                let parts: Vec<_> = relative.iter().collect();
                let kind = match parts.as_slice() {
                    [repo, _] if *repo != ".removed" && file.ends_with(".json") => {
                        Some(Kind::Claim)
                    }
                    [_, applications, _]
                        if *applications == "applications" && file == "pending.json" =>
                    {
                        Some(Kind::Pending)
                    }
                    _ => None,
                };
                let json_record = file.ends_with(".json") || file.contains(".bak-");
                if !(references && json_record || claims && kind.is_some()) {
                    continue;
                }
                match read_json(&path) {
                    Ok(Some(value)) => {
                        self.references.extend(package_ids(&value).map(id_key));
                        if let Some(kind) = kind.filter(|_| claims) {
                            match package_decision(home, root, &value, kind) {
                                Ok(Some(decision)) => self.claim_items.push((path, kind, decision)),
                                Ok(None) => {}
                                Err(e) => self.errors.push(e.0),
                            }
                        }
                    }
                    Ok(None) => {}
                    Err(e) => self.errors.push(e.0),
                }
            }
        }
    }
}

impl ClaimLock {
    pub(super) fn acquire(repo: &Path) -> Result<Self> {
        Self::wait(repo, Duration::ZERO)
    }

    pub fn wait(repo: &Path, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now() + timeout;
        loop {
            match Self::try_acquire(repo)? {
                ClaimLockAttempt::Acquired(lock) => return Ok(lock),
                ClaimLockAttempt::Busy(message) => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return fail(message);
                    }
                    thread::sleep(remaining.min(Duration::from_millis(100)));
                }
            }
        }
    }

    pub(super) fn try_acquire(repo: &Path) -> Result<ClaimLockAttempt> {
        // Keep .lock empty so ordinary claim writers can still reclaim it after their ten-minute lease.
        // The adjacent receipt serializes archival and ties the recorded pid to this instance of .lock.
        let owner = open_lock(&repo.join(".cleanup-claim-owner"))?;
        match owner.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Ok(ClaimLockAttempt::Busy(
                    "the claim lock is busy (archive receipt is locked)".into(),
                ))
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        Self::acquire_directory(repo, ClaimReceiptLease { file: owner })
    }

    pub(super) fn acquire_directory(
        repo: &Path,
        mut owner: ClaimReceiptLease,
    ) -> Result<ClaimLockAttempt> {
        let dir = repo.join(".lock");
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let Some(meta) = checked(&dir)?.filter(|meta| meta.is_dir()) else {
                    return fail("the claim lock changed during recovery");
                };
                let identity = claim_lock_identity(&meta);
                let mut receipt = Vec::new();
                owner.file.read_to_end(&mut receipt)?;
                let receipt = serde_json::from_slice::<Value>(&receipt).unwrap_or(Value::Null);
                if receipt["directory"] == identity && journal::owner_pid(&receipt).is_some() {
                    if let Some(pid) = journal::live_pid(&receipt) {
                        return Ok(ClaimLockAttempt::Busy(format!(
                            "the claim lock is held by pid {pid}"
                        )));
                    }
                } else if !meta
                    .modified()?
                    .elapsed()
                    .is_ok_and(|age| age.as_secs() > 600)
                {
                    return Ok(ClaimLockAttempt::Busy(
                        "the claim lock is busy (existing directory has an active lease)".into(),
                    ));
                }
                if !checked(&dir)?
                    .is_some_and(|meta| meta.is_dir() && claim_lock_identity(&meta) == identity)
                {
                    return fail("the claim lock changed during recovery");
                }
                fs::remove_dir(&dir)?;
                fs::create_dir(&dir)?;
            }
            Err(error) => return Err(error.into()),
        }
        let directory_id = claim_lock_identity(&fs::symlink_metadata(&dir)?);
        let mut lock = Self {
            dir,
            directory_id,
            owner,
        };
        let pid = std::process::id();
        let receipt = json!({ "pid": pid, "start": zodchi_core::process::process_start(pid),
            "directory": lock.directory_id });
        lock.owner.file.set_len(0)?;
        lock.owner.file.rewind()?;
        lock.owner.file.write_all(receipt.to_string().as_bytes())?;
        lock.owner.file.sync_all()?;
        Ok(ClaimLockAttempt::Acquired(lock))
    }
}

pub(super) fn claim_lock_identity(meta: &Metadata) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        format!("{}:{}", meta.creation_time(), meta.last_write_time())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // macOS can change a fresh folder's ctime (an added extended attribute), so its birth time names the folder
        // there. Older ctime receipts are intentionally unrecognised and use the ten-minute recovery rule. Without a
        // birth time (Linux, or a file system that has none) the ctime form stays.
        #[cfg(any(
            target_os = "macos",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        if let Ok(created) = meta.created() {
            let since = created
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            return format!(
                "{}:{}:born:{}:{}",
                meta.dev(),
                meta.ino(),
                since.as_secs(),
                since.subsec_nanos()
            );
        }
        format!(
            "{}:{}:{}:{}",
            meta.dev(),
            meta.ino(),
            meta.ctime(),
            meta.ctime_nsec()
        )
    }
}

pub(super) fn archive_package(
    home: &Path,
    profile_packages: Option<&Path>,
    path: &Path,
    kind: Kind,
) -> Result<PathBuf> {
    let dir = path.parent().expect("package file in its repository");
    let repo = if kind == Kind::Pending {
        dir.parent().expect("applications in its repository")
    } else {
        dir
    };
    let packages = repo.parent().expect("repository under packages");
    let root = PackageRoot::for_home(home, profile_packages)?
        .into_iter()
        .find(|root| root.path == packages)
        .ok_or_else(|| GatewayError("Package record is outside the cleanup roots.".into()))?;
    require_file(path)?;
    let (_claim, _pending) = if kind == Kind::Pending {
        let lock = dir.join("lock");
        checked(&lock.join("owner.json"))?;
        (None, Some(Journal::lock_directory(lock)?))
    } else {
        (Some(ClaimLock::acquire(dir)?), None)
    };
    let value =
        read_json(path)?.ok_or_else(|| GatewayError("Package record no longer exists.".into()))?;
    if !matches!(
        package_decision(home, &root, &value, kind)?,
        Some(Decision::Remove(_))
    ) {
        return fail("Package record is no longer stale for this Zodchi home.");
    }
    let date = iso();
    let archive = packages.join(".removed").join(&date[..10]);
    checked(&archive)?;
    fs::create_dir_all(&archive)?;
    let batch = archive.join(journal::new_run_id());
    fs::create_dir(&batch)?;
    let destination = batch.join(
        path.strip_prefix(packages)
            .expect("archive within packages"),
    );
    fs::create_dir_all(destination.parent().expect("archive parent"))?;
    fs::rename(path, &destination)?;
    Ok(destination)
}
