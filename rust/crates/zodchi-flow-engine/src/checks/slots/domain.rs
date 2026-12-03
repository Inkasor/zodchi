use super::*;
use std::ffi::OsStr;

pub(super) const PRODUCTION_PER_SLOT: bool = true;

fn production_uses_per_slot(count: usize, nested: bool) -> bool {
    PRODUCTION_PER_SLOT && !nested && count > 1
}

fn validate_lane(count: usize, effective_per_slot: bool, lane: Option<usize>) -> Result<()> {
    let max = if effective_per_slot { count } else { 1 };
    if let Some(number) = lane.filter(|number| *number == 0 || *number > max) {
        return fail(format!(
            "Workspace lane {number} is unavailable for check admission."
        ));
    }
    Ok(())
}

pub(super) struct NumberedDomain {
    lane: Option<usize>,
    identity: Option<(String, Vec<String>)>,
}

impl NumberedDomain {
    fn new(home: &Path, selected_dirs: &[PathBuf], lane: Option<usize>) -> Result<Self> {
        let home = fs::canonicalize(home)?;
        let identity = home.to_str().and_then(|home| {
            selected_dirs
                .iter()
                .map(|dir| dir.to_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
                .map(|dirs| (home.to_string(), dirs))
        });
        Ok(Self { lane, identity })
    }

    pub(super) fn allows(&self, number: usize) -> bool {
        self.lane.is_none_or(|lane| lane == number)
    }

    pub(super) fn stamp_owner(&self, owner: &mut Value) {
        if let Some((home, dirs)) = &self.identity {
            owner["slotDomain"] = json!({ "home": home, "directories": dirs });
        }
    }

    pub(super) fn reject_mismatch(&self, dirs: &[PathBuf]) -> Result<()> {
        let Some((home, selected)) = &self.identity else {
            return Ok(());
        };
        for number in 1..=8 {
            for dir in dirs {
                let Some(files) = existing_slot_in(dir, number)? else {
                    continue;
                };
                match files.lock.try_lock() {
                    Ok(()) => {}
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                    Err(TryLockError::WouldBlock) => {
                        let SlotReceipt::Owner(owner) = read_slot_receipt(&files.receipt) else {
                            continue;
                        };
                        if !is_current_holder(&owner) {
                            continue;
                        }
                        let stamp = &owner["slotDomain"];
                        let Some(other_home) = stamp["home"].as_str() else {
                            continue;
                        };
                        let Some(other) = stamp["directories"].as_array() else {
                            continue;
                        };
                        let Some(other) =
                            other.iter().map(Value::as_str).collect::<Option<Vec<_>>>()
                        else {
                            continue;
                        };
                        if !Path::new(other_home).is_absolute()
                            || other.is_empty()
                            || other.iter().any(|path| !Path::new(path).is_absolute())
                        {
                            continue;
                        }
                        let missing = selected.iter().any(|path| !other.contains(&path.as_str()));
                        let extra = other
                            .iter()
                            .any(|path| !selected.iter().any(|item| item.as_str() == *path));
                        if other_home == home && (missing || extra) {
                            return fail(
                                "The check slot directory selection differs for this home.",
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl CheckSlot {
    pub fn acquire_production_for(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        paths: &ProjectPaths,
        workspace_lane: Option<usize>,
    ) -> Result<Self> {
        let setting = std::env::var_os("ZODCHI_CHECK_SLOTS");
        let nested = std::env::var_os(NESTED_CHECK_SLOT).as_deref() == Some(OsStr::new("1"))
            && slot_directory(CHECK_SLOT_DIR).is_some();
        let count = slot_count(setting.as_deref())?;
        validate_lane(
            count,
            production_uses_per_slot(count, nested),
            workspace_lane,
        )?;
        let opened = open_check_slot()?;
        let dirs: Vec<_> = opened
            .iter()
            .filter_map(|f| f.receipt.parent().map(Path::to_path_buf))
            .collect();
        drop(opened);
        Self::acquire_production_selected_for(
            home,
            journal,
            step,
            attempt,
            &dirs,
            nested,
            setting.as_deref(),
            paths,
            workspace_lane,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::checks) fn acquire_production_selected_for(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        slot_dirs: &[PathBuf],
        nested: bool,
        setting: Option<&OsStr>,
        paths: &ProjectPaths,
        workspace_lane: Option<usize>,
    ) -> Result<Self> {
        Self::acquire_production_in_for(
            home,
            journal,
            step,
            attempt,
            slot_dirs,
            nested,
            setting,
            paths,
            workspace_lane,
            production_uses_per_slot(slot_count(setting)?, nested),
        )
    }

    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_production_in_for(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        slot_dirs: &[PathBuf],
        nested: bool,
        setting: Option<&OsStr>,
        paths: &ProjectPaths,
        workspace_lane: Option<usize>,
        per_slot: bool,
    ) -> Result<Self> {
        let count = slot_count(setting)?;
        let effective = per_slot && !nested;
        validate_lane(count, effective, workspace_lane)?;
        let slug = paths
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .expect("repository slug");
        if !effective {
            return Self::acquire_in_for(
                home,
                journal,
                step,
                attempt,
                slot_dirs,
                nested,
                setting,
                CheckWorkspace::Shared(Some(slug)),
            );
        }
        if !usable_slug(slug) {
            return fail("The check workspace slug is invalid.");
        }
        let selected = canonical_slot_dirs(slot_dirs)?;
        if selected.is_empty() {
            return fail("The check slot directory selection is empty.");
        }
        let workspace = CheckWorkspace::PerSlot(slug);
        let dirs = workspace_slot_dirs(home, &selected, workspace)?;
        let domain = NumberedDomain::new(home, &selected, workspace_lane)?;
        Self::acquire_numbered_with_domain(
            home,
            journal,
            step,
            attempt,
            &dirs,
            nested,
            count,
            workspace,
            Some(&domain),
        )
    }
}

impl CheckSlot {
    #[allow(clippy::too_many_arguments, dead_code)]
    pub(super) fn acquire_scheduled_in_for(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        selection: (&[PathBuf], bool, Option<&OsStr>),
        workspace: CheckWorkspace<'_>,
        workspace_lane: Option<usize>,
        detailed_waits: bool,
    ) -> Result<Self> {
        let _ = (
            home,
            journal,
            step,
            attempt,
            selection,
            workspace,
            workspace_lane,
            detailed_waits,
        );
        #[cfg(test)]
        super::admission_tests::at_retry();
        todo!()
    }
}
