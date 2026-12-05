use super::*;
use std::time::SystemTime;

impl CheckSlot {
    pub(in crate::checks) fn release_and_sweep(
        &mut self,
        journal: &mut Journal,
        paths: &ProjectPaths,
    ) {
        self.release_and_sweep_selected(journal, paths, None);
    }

    pub(in crate::checks) fn release_and_sweep_selected(
        &mut self,
        journal: &mut Journal,
        paths: &ProjectPaths,
        selection: Option<(&[PathBuf], bool)>,
    ) {
        self.release_and_sweep_with(journal, paths, selection, true, |home, limit, report| {
            match selection {
                Some((dirs, nested)) => Self::maintain_extra_lanes_in_with(
                    home,
                    dirs,
                    nested,
                    true,
                    || limit,
                    DamagedReceipt::Report,
                    report,
                ),
                None => Self::maintain_extra_lanes_for_process_with(home, || limit, report),
            }
        });
    }

    #[doc(hidden)]
    pub fn release_and_sweep_in(
        &mut self,
        journal: &mut Journal,
        paths: &ProjectPaths,
        selected_slot_dirs: &[PathBuf],
        nested: bool,
        per_slot_enabled: bool,
    ) {
        self.release_and_sweep_with(
            journal,
            paths,
            Some((selected_slot_dirs, nested)),
            false,
            |home, limit, report| {
                Self::maintain_extra_lanes_in_with(
                    home,
                    selected_slot_dirs,
                    nested,
                    per_slot_enabled,
                    || limit,
                    DamagedReceipt::SkipMaintenance,
                    report,
                )
            },
        );
    }

    fn release_and_sweep_with(
        &mut self,
        journal: &mut Journal,
        paths: &ProjectPaths,
        selection: Option<(&[PathBuf], bool)>,
        fail_closed: bool,
        retain: impl FnOnce(&Path, u64, &mut dyn FnMut(&Path, u64, u64)) -> Vec<String>,
    ) {
        if !self.owner["child"].is_null() {
            return;
        }
        let had_handles = !self.files.is_empty();
        let settled = self.remove_descendant_dir();
        if settled {
            for files in &self.files {
                let _ = fs::remove_file(&files.receipt);
            }
        }
        #[cfg(unix)]
        for files in &self.files {
            let _ = files.lock.unlock();
        }
        self.files.clear();
        let Some(home) = self.owner["home"].as_str().map(PathBuf::from) else {
            return;
        };
        let limit = Self::cache_limit_bytes(&home);
        let work = || {
            let target = super::super::workspace::cargo::CargoTarget::new(&paths.cache);
            match target.sweep(&home, limit) {
                Ok(Some((before, after))) => {
                    let _ = journal.append(json!({ "kind": "cleanup", "action": "build-cache sweep", "path": target.path(), "bytesBefore": before, "bytesAfter": after }));
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = journal.append(json!({ "kind": "cleanup", "action": "build-cache sweep", "path": target.path(), "error": error.to_string() }));
                }
            }
            for root in [paths.parent.join("checkout"), paths.cache.join("writer")] {
                let mut before = None;
                let mut removed = 0u64;
                let maintenance = (|| -> Result<()> {
                    let scan = crate::cleanup::scan_build_cache(&root)?;
                    before = Some(scan.before);
                    if scan.before > limit {
                        scan.remove(Duration::from_secs(24 * 3600), &mut removed)?;
                        if scan.before.saturating_sub(removed) > limit {
                            scan.remove(Duration::from_secs(6 * 3600), &mut removed)?;
                        }
                    }
                    Ok(())
                })();
                if before.is_none()
                    || before.is_some_and(|bytes| bytes > limit)
                    || maintenance.is_err()
                {
                    let error = maintenance.err().map(|e| e.to_string());
                    if let Err(e) = journal.append(json!({ "kind": "cleanup", "action": "build-cache sweep", "path": root,
                        "bytesBefore": before, "bytesAfter": before.map(|n| n.saturating_sub(removed)), "error": error })) {
                        eprintln!("Cannot journal build-cache maintenance: {e}");
                    }
                }
            }
            Ok(())
        };
        let result = match selection {
            None => with_idle_slot(&home, work),
            Some((_, true)) => Ok(None),
            Some((dirs, false)) => {
                let strict = fail_closed.then_some(DamagedReceipt::Report);
                with_idle_slot_in_mode(&home, dirs, strict, work)
            }
        };
        match result {
            Ok(Some(())) => {}
            Ok(None) => {
                let _ = journal.append(json!({ "kind": "cleanup", "action": "build-cache sweep skipped", "reason": "check slot busy" }));
            }
            Err(error) => {
                let _ = journal.append(json!({ "kind": "cleanup", "action": "build-cache sweep failed", "error": error.to_string() }));
            }
        }
        if had_handles && settled {
            let mut report = |path: &Path, before: u64, after: u64| {
                let _ = journal.append(
                    json!({ "kind": "cleanup", "action": "build-cache sweep", "path": path,
                    "bytesBefore": before, "bytesAfter": after }),
                );
            };
            let issues = retain(&home, limit, &mut report);
            for error in issues {
                let _ = journal.append(
                    json!({ "kind": "cleanup", "action": "build-cache sweep", "error": error }),
                );
            }
        }
    }

    pub(crate) fn cache_limit_bytes(home: &Path) -> u64 {
        let limit = read_stored(&home.join("flow.json"))
            .and_then(|v| v["cacheLimitGb"].as_f64())
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(8.0);
        (limit * 1024.0 * 1024.0 * 1024.0) as u64
    }

    pub(crate) fn maintain_extra_lanes_for_process(
        home: &Path,
        cache_limit_bytes: impl FnOnce() -> u64,
    ) -> Vec<String> {
        Self::maintain_extra_lanes_for_process_with(home, cache_limit_bytes, &mut |_, _, _| {})
    }

    fn maintain_extra_lanes_for_process_with(
        home: &Path,
        cache_limit_bytes: impl FnOnce() -> u64,
        report: &mut dyn FnMut(&Path, u64, u64),
    ) -> Vec<String> {
        if !domain::PRODUCTION_PER_SLOT {
            return Vec::new();
        }
        let nested = std::env::var_os(NESTED_CHECK_SLOT).as_deref()
            == Some(std::ffi::OsStr::new("1"))
            && slot_directory(CHECK_SLOT_DIR).is_some();
        Self::maintain_extra_lanes(
            home,
            nested,
            true,
            || {
                let opened = open_check_slot()?;
                let dirs = opened
                    .iter()
                    .filter_map(|f| f.receipt.parent().map(Path::to_path_buf))
                    .collect();
                drop(opened);
                Ok(dirs)
            },
            cache_limit_bytes,
            DamagedReceipt::Report,
            report,
        )
    }

    pub(crate) fn maintain_extra_lanes_in(
        home: &Path,
        selected_slot_dirs: &[PathBuf],
        nested: bool,
        per_slot_enabled: bool,
        cache_limit_bytes: impl FnOnce() -> u64,
    ) -> Vec<String> {
        Self::maintain_extra_lanes_in_with(
            home,
            selected_slot_dirs,
            nested,
            per_slot_enabled,
            cache_limit_bytes,
            DamagedReceipt::Report,
            &mut |_, _, _| {},
        )
    }

    fn maintain_extra_lanes_in_with(
        home: &Path,
        selected_slot_dirs: &[PathBuf],
        nested: bool,
        per_slot_enabled: bool,
        cache_limit_bytes: impl FnOnce() -> u64,
        damaged: DamagedReceipt,
        report: &mut dyn FnMut(&Path, u64, u64),
    ) -> Vec<String> {
        Self::maintain_extra_lanes(
            home,
            nested,
            per_slot_enabled,
            || Ok(selected_slot_dirs.to_vec()),
            cache_limit_bytes,
            damaged,
            report,
        )
    }

    fn maintain_extra_lanes(
        home: &Path,
        nested: bool,
        per_slot_enabled: bool,
        select: impl FnOnce() -> Result<Vec<PathBuf>>,
        cache_limit_bytes: impl FnOnce() -> u64,
        damaged: DamagedReceipt,
        report: &mut dyn FnMut(&Path, u64, u64),
    ) -> Vec<String> {
        if !per_slot_enabled || nested {
            return Vec::new();
        }
        let mut present = false;
        for root in ["flow-checks-slots", "flow-cache-slots", "flow-checks-usage"] {
            let path = home.join(root);
            match fs::symlink_metadata(&path) {
                Ok(_) => {
                    present = true;
                    break;
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return vec![format!("{}: {error}", path.display())],
            }
        }
        if !present {
            return Vec::new();
        }
        let selected = match select() {
            Ok(selected) => selected,
            Err(error) => return vec![error.to_string()],
        };
        match Self::retain_extra_lanes_with(
            home,
            &selected,
            cache_limit_bytes(),
            SystemTime::now(),
            damaged,
            report,
        ) {
            Ok(Some(issues)) => issues,
            Ok(None) => Vec::new(),
            Err(error) => vec![format!("{}: {error}", home.display())],
        }
    }
}
