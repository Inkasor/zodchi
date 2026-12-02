use super::*;

pub(super) fn tracked_paths(root: &Path) -> Result<BTreeSet<PathBuf>> {
    if checked(&root.join(".git"))?.is_none() {
        return Ok(BTreeSet::new());
    }
    // The engine's Git clears inherited repository variables and opens no console window.
    let output = crate::git::Git::new(root).output(&["ls-files", "-z", "--cached"], &[], None)?;
    if !output.status.success() {
        return fail(format!(
            "Cannot list tracked files in {}: {}",
            root.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    // Git emits UTF-8 paths on Windows; reject undecodable names instead of risking deletion.
    let mut paths = BTreeSet::new();
    for part in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
    {
        let path = std::str::from_utf8(part)
            .map_err(|_| GatewayError("Non-UTF-8 tracked path in cache".into()))?;
        paths.insert(root.join(path));
    }
    Ok(paths)
}

pub(super) fn artifact_dir(relative: &Path) -> bool {
    let parts: Vec<_> = relative.components().collect();
    let offset = if parts.first().is_some_and(|p| p.as_os_str() == "rust") {
        1
    } else {
        0
    };
    parts.len() >= offset + 3
        && parts[offset].as_os_str() == "target"
        && ["build", "deps", "incremental", ".fingerprint"]
            .iter()
            .any(|name| parts[offset + 2].as_os_str() == *name)
}

/// The later of the last write and the last access.
pub(super) fn last_use(meta: &Metadata) -> Option<SystemTime> {
    Some(meta.modified().ok()?.max(meta.accessed().ok()?))
}

pub(crate) fn scan_build_cache(root: &Path) -> Result<CacheScan> {
    let mut scan = CacheScan {
        before: 0,
        files: Vec::new(),
        dirs: Vec::new(),
    };
    if !checked(root)?.is_some_and(|meta| meta.is_dir()) {
        return Ok(scan);
    }
    let tracked = tracked_paths(root)?;
    let mut dirs = vec![root.to_owned()];
    while let Some(dir) = dirs.pop() {
        let mut children = Vec::new();
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            children.push(path.clone());
            let meta = fs::symlink_metadata(&path)?;
            if linked(&meta) {
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|e| GatewayError(e.to_string()))?;
            if meta.is_dir() {
                if tracked.contains(&path) {
                    continue;
                }
                dirs.push(path);
            } else if meta.is_file() {
                scan.before = scan.before.saturating_add(meta.len());
                if artifact_dir(relative)
                    && relative.components().count()
                        > if relative.starts_with("rust") { 4 } else { 3 }
                    && !tracked.contains(&path)
                {
                    if let Some(time) = last_use(&meta) {
                        scan.files.push((path, meta.len(), time));
                    }
                }
            }
        }
        let relative = dir
            .strip_prefix(root)
            .map_err(|e| GatewayError(e.to_string()))?;
        if artifact_dir(relative)
            && relative.components().count() > if relative.starts_with("rust") { 4 } else { 3 }
        {
            // A folder a running build has just created or changed is as fresh as a file it writes. Listing a folder
            // refreshes its access time, so only its last change counts.
            if let Ok(time) = fs::symlink_metadata(&dir).and_then(|meta| meta.modified()) {
                scan.dirs.push((dir, children, time));
            }
        }
    }
    Ok(scan)
}

impl CacheScan {
    pub(super) fn eligible(&self, age: Duration) -> Result<(u64, bool)> {
        let cutoff = SystemTime::now()
            .checked_sub(age)
            .ok_or_else(|| GatewayError("Invalid cache retention interval".into()))?;
        let files: Vec<_> = self
            .files
            .iter()
            .filter(|(_, _, time)| *time < cutoff)
            .collect();
        let mut removable: BTreeSet<PathBuf> =
            files.iter().map(|(path, _, _)| path.clone()).collect();
        let mut dirs: Vec<_> = self
            .dirs
            .iter()
            .filter(|(_, _, time)| *time < cutoff)
            .collect();
        dirs.sort_by_key(|(path, _, _)| std::cmp::Reverse(path.components().count()));
        let mut empty_dir = false;
        for (path, children, _) in dirs {
            if children.iter().all(|child| removable.contains(child)) {
                removable.insert(path.clone());
                empty_dir = true;
            }
        }
        Ok((
            files
                .iter()
                .fold(0u64, |n, (_, size, _)| n.saturating_add(*size)),
            !files.is_empty() || empty_dir,
        ))
    }

    pub(crate) fn remove(&self, age: Duration, removed: &mut u64) -> Result<()> {
        self.remove_at(SystemTime::now(), age, removed)
    }

    pub(crate) fn remove_at(
        &self,
        now: SystemTime,
        age: Duration,
        removed: &mut u64,
    ) -> Result<()> {
        let cutoff = now
            .checked_sub(age)
            .ok_or_else(|| GatewayError("Invalid cache retention interval".into()))?;
        for (path, _, time) in &self.files {
            if *time >= cutoff {
                continue;
            }
            // Recheck metadata immediately before unlinking; never follow a replacement link.
            let meta = match fs::symlink_metadata(path) {
                Ok(meta) => meta,
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if linked(&meta) || !meta.is_file() || !last_use(&meta).is_some_and(|t| t < cutoff) {
                continue;
            }
            checked(path)?;
            fs::remove_file(path)?;
            *removed = removed.saturating_add(meta.len());
        }
        // Removing entries refreshes a folder's own time, so the folder is judged by its time before the sweep.
        let mut dirs: Vec<_> = self
            .dirs
            .iter()
            .filter(|(_, _, time)| *time < cutoff)
            .collect();
        dirs.sort_by_key(|(path, _, _)| std::cmp::Reverse(path.components().count()));
        for (dir, _, _) in dirs {
            if checked(dir)?.is_none() {
                continue;
            }
            match fs::remove_dir(dir) {
                Ok(()) => {}
                Err(e)
                    if matches!(e.kind(), ErrorKind::DirectoryNotEmpty | ErrorKind::NotFound) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

pub(crate) fn sweep_build_cache(root: &Path, age: Duration, apply: bool) -> Result<u64> {
    let scan = scan_build_cache(root)?;
    if !apply {
        return Ok(scan.eligible(age)?.0);
    }
    let mut removed = 0;
    scan.remove(age, &mut removed)?;
    Ok(removed)
}

pub(super) fn build_on_path(path: &Path) -> Option<String> {
    let root = path.parent()?.parent()?;
    let commit = root.file_name()?.to_str()?;
    (is_source_commit(commit) && root.parent()?.file_name()? == BUILDS).then(|| commit.to_owned())
}

impl Builds {
    pub(super) fn load(home: &Path, runs: &Runs) -> Result<Self> {
        let mut paths: Vec<_> = entries(&home.join(BUILDS))?
            .into_iter()
            .filter(|path| name(path).is_some_and(is_source_commit))
            .collect();
        paths.sort();
        let selection = read_json(&home.join("dev-current.json")).and_then(|value| {
            value
                .map(|value| {
                    value["sourceCommit"]
                        .as_str()
                        .filter(|id| is_source_commit(id))
                        .map(String::from)
                        .ok_or_else(|| {
                            GatewayError("dev-current.json has no valid sourceCommit.".into())
                        })
                })
                .transpose()
        });
        let (current, selection_error) = match selection {
            Ok(current) => (current, None),
            Err(e) => (None, Some(e.0)),
        };
        let mut previous = None;
        let mut newest = None;
        for path in &paths {
            if name(path) == current.as_deref() {
                continue;
            }
            if let Some(modified) = checked(path)
                .ok()
                .flatten()
                .filter(Metadata::is_dir)
                .and_then(|meta| meta.modified().ok())
            {
                if newest.is_none_or(|time| time <= modified) {
                    newest = Some(modified);
                    previous = name(path).map(String::from);
                }
            }
        }
        let mut live = BTreeSet::new();
        live.extend(
            std::env::current_exe()
                .ok()
                .as_deref()
                .and_then(build_on_path),
        );
        let mut pinned = BTreeSet::new();
        let mut unknown_worker = !runs.errors.is_empty();
        for run in runs.by_id.values().filter_map(|(_, run)| run.as_ref()) {
            pinned.extend(run.pin.iter().cloned());
            live.extend(run.workers.builds.iter().cloned());
            unknown_worker |= run.workers.unknown_build;
        }
        Ok(Self {
            paths,
            current,
            previous,
            live,
            pinned,
            unknown_worker,
            selection_error,
        })
    }

    pub(super) fn decision(&self, commit: &str) -> Decision {
        use Decision::{Keep, Remove};
        if self.current.as_deref() == Some(commit) {
            Keep("selected DEV build")
        } else if self.previous.as_deref() == Some(commit) {
            Keep("newest previous DEV build")
        } else if self.live.contains(commit) {
            Keep("DEV build is in use")
        } else if self.pinned.contains(commit) {
            // Installed launchers route resume, status and apply to the exact journaled build.
            Keep("DEV build is pinned by a retained run journal")
        } else if self.unknown_worker || self.selection_error.is_some() {
            Keep("could not verify DEV selection or worker executables")
        } else {
            Remove("unused older DEV build")
        }
    }
}

pub(super) fn collect_build_caches(home: &Path, options: &Options, report: &mut Report) {
    let age = Duration::from_secs(u64::from(options.retention_hours) * 3600);
    for (base, leaf) in [(checks::CHECKS_DIR, "checkout"), ("flow-cache", "writer")] {
        for parent in report.scanned(entries(&home.join(base))) {
            let parent_meta =
                report.scanned(fs::symlink_metadata(&parent).map_err(Into::into).map(Some));
            if !parent_meta.is_some_and(|meta| !linked(&meta) && meta.is_dir()) {
                continue;
            }
            // Whole-cache cleanup already accounts for these bytes.
            if report
                .items
                .iter()
                .any(|item| item.kind == Kind::CheckCache && item.path == parent)
            {
                continue;
            }
            let root = parent.join(leaf);
            let candidate = report.scanned(
                scan_build_cache(&root)
                    .and_then(|scan| scan.eligible(age))
                    .map(Some),
            );
            if let Some((bytes, true)) = candidate {
                report.items.push(Item {
                    path: root,
                    kind: Kind::BuildCache,
                    run: None,
                    bytes,
                    reason: "inactive build artifacts",
                    removed: false,
                    moved_to: None,
                });
            }
        }
    }
}

pub(super) fn remove_build(home: &Path, path: &Path) -> Result<()> {
    let lock = open_lock(&home.join("release-install.lock"))?;
    lock.lock()?;
    let runs = Runs::load(home, true)?;
    let builds = Builds::load(home, &runs)?;
    if let Decision::Keep(reason) = builds.decision(name(path).expect("commit")) {
        return fail(reason);
    }
    remove_tree(path)
}
