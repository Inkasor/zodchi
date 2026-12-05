mod retention;
mod usage;

pub(super) use usage::preferred_lanes;

use super::slots::{
    canonical_slot_dirs, conflicts, existing_slot_in, inspect_descendants, is_current_holder,
    read_slot_receipt, reclaim_descendant_dirs, DescendantInspectionError, HeldSlotFiles,
    NumberedSlotScan, StuckLane,
};
use super::*;

#[doc(hidden)]
#[derive(Clone, Copy)]
pub enum CheckWorkspace<'a> {
    Shared(Option<&'a str>),
    PerSlot(&'a str),
}

impl<'a> From<Option<&'a str>> for CheckWorkspace<'a> {
    fn from(repo: Option<&'a str>) -> Self {
        Self::Shared(repo)
    }
}

impl<'a> CheckWorkspace<'a> {
    pub(super) fn repo(self) -> Option<&'a str> {
        match self {
            Self::Shared(repo) => repo,
            Self::PerSlot(repo) => Some(repo),
        }
    }

    pub(super) fn conflicts(self, owner: &Value, candidate: usize, other: usize) -> bool {
        match self {
            Self::Shared(repo) => conflicts(owner, repo),
            Self::PerSlot(repo) => match owner["repoSlug"].as_str() {
                None => true,
                Some(_) if candidate > 1 => false,
                Some(known) => {
                    known == repo
                        && !(other >= 2 && owner["workspaceSlot"].as_u64() == Some(other as u64))
                }
            },
        }
    }
}

pub(super) fn usable_slug(slug: &str) -> bool {
    let Some((prefix, suffix)) = slug.rsplit_once('-') else {
        return false;
    };
    !prefix.is_empty()
        && suffix.len() == 12
        && suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && !slug.contains(['/', '\\', ':', '\0'])
        && matches!(
            Path::new(slug).components().next(),
            Some(std::path::Component::Normal(_))
        )
        && Path::new(slug).components().count() == 1
}

pub(super) fn workspace_slot_dirs(
    home: &Path,
    dirs: &[PathBuf],
    workspace: CheckWorkspace<'_>,
) -> Result<Vec<PathBuf>> {
    let mut selected = dirs.to_vec();
    if matches!(workspace, CheckWorkspace::PerSlot(_)) {
        selected.push(std::path::absolute(home)?.join("locks"));
    }
    canonical_slot_dirs(&selected)
}

pub(super) fn candidate_slot_dirs<'a>(
    dirs: &'a [PathBuf],
    legacy_dir: Option<&'a Path>,
    number: usize,
) -> impl Iterator<Item = &'a Path> + 'a {
    dirs.iter().map(PathBuf::as_path).chain(
        legacy_dir
            .filter(move |legacy| number == 1 && !dirs.iter().any(|dir| dir.as_path() == *legacy)),
    )
}

pub(super) fn workspace_dirs_for(home: &Path, slug: &str, lane: usize) -> (PathBuf, PathBuf) {
    if lane == 1 {
        (
            home.join("flow-checks").join(slug),
            home.join("flow-cache").join(slug),
        )
    } else {
        let lane = lane.to_string();
        (
            home.join("flow-checks-slots")
                .join(&lane)
                .join(slug)
                .join("workspace"),
            home.join("flow-cache-slots").join(lane).join(slug),
        )
    }
}

impl CheckSlot {
    pub(super) fn workspace_lane(&self) -> usize {
        self.owner["workspaceSlot"]
            .as_u64()
            .filter(|n| (2..=8).contains(n))
            .map_or(1, |n| n as usize)
    }

    #[doc(hidden)]
    pub fn workspace_dirs(&self) -> Option<(PathBuf, PathBuf)> {
        let slug = self.owner["repoSlug"]
            .as_str()
            .filter(|slug| usable_slug(slug))?;
        Some(workspace_dirs_for(
            &self.workspace_home,
            slug,
            self.workspace_lane(),
        ))
    }
}

// The repository gate serializes this scan with other admissions. All probes are nonblocking.
pub(super) fn scan_other_slots(
    dirs: &[PathBuf],
    home: &Path,
    legacy_dir: Option<&Path>,
    number: usize,
    workspace: CheckWorkspace<'_>,
    step: &str,
) -> Result<Option<Option<Value>>> {
    match scan_other_slots_mode(dirs, home, legacy_dir, number, workspace, step, true, 0)? {
        NumberedSlotScan::Clear => Ok(None),
        NumberedSlotScan::Conflict(holder) => Ok(Some(holder)),
        NumberedSlotScan::Stuck(_) if matches!(workspace, CheckWorkspace::PerSlot(_)) => {
            Ok(Some(None))
        }
        NumberedSlotScan::Stuck(stuck) => {
            Err(DescendantInspectionError::Busy(stuck.busy_dir).into_gateway_error())
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn scan_numbered_other_slots(
    dirs: &[PathBuf],
    home: &Path,
    legacy_dir: Option<&Path>,
    number: usize,
    workspace: CheckWorkspace<'_>,
    step: &str,
    skipped_mask: u8,
) -> Result<NumberedSlotScan> {
    scan_other_slots_mode(
        dirs,
        home,
        legacy_dir,
        number,
        workspace,
        step,
        true,
        skipped_mask,
    )
}

pub(super) fn aliases_stuck_workspace(
    _home: &Path,
    number: usize,
    workspace: CheckWorkspace<'_>,
    stuck: &StuckLane,
) -> bool {
    stuck
        .owners
        .iter()
        .any(|owner| !owner.is_null() && workspace.conflicts(owner, number, stuck.number))
}

pub(super) fn probe_workspace_conflict(
    dirs: &[PathBuf],
    home: &Path,
    legacy_dir: Option<&Path>,
    number: usize,
    workspace: CheckWorkspace<'_>,
    step: &str,
) -> Result<NumberedSlotScan> {
    scan_other_slots_mode(dirs, home, legacy_dir, number, workspace, step, false, 0)
}

pub(super) fn probe_slot_conflict(
    dirs: &[PathBuf],
    home: &Path,
    legacy_dir: Option<&Path>,
    number: usize,
    workspace: CheckWorkspace<'_>,
    step: &str,
) -> Result<bool> {
    Ok(!matches!(
        scan_other_slots_mode(dirs, home, legacy_dir, number, workspace, step, false, 0)?,
        NumberedSlotScan::Clear
    ))
}

#[allow(clippy::too_many_arguments)]
fn scan_other_slots_mode(
    dirs: &[PathBuf],
    home: &Path,
    legacy_dir: Option<&Path>,
    number: usize,
    workspace: CheckWorkspace<'_>,
    step: &str,
    recover: bool,
    skipped_mask: u8,
) -> Result<NumberedSlotScan> {
    let mut unknown = false;
    for other in 1..=8 {
        if other == number {
            continue;
        }
        let mut held = Vec::new();
        let mut busy = false;
        let mut blocker = None;
        let mut recover_needed = false;
        for dir in candidate_slot_dirs(dirs, legacy_dir, other) {
            let Some(files) = existing_slot_in(dir, other)? else {
                continue;
            };
            match files.lock.try_lock() {
                Ok(()) => {
                    let files = HeldSlotFiles::new(files);
                    #[cfg(all(test, unix))]
                    if !recover {
                        super::slots::lock_lifetime_tests::retain_at(
                            super::slots::lock_lifetime_tests::Cut::OtherSlotProbe,
                            &files.files().lock,
                        );
                    }
                    if let SlotReceipt::Owner(owner) = read_slot_receipt(&files.files().receipt) {
                        if workspace.conflicts(&owner, number, other)
                            && (!owner["child"].is_null() || !owner["descendantSlot"].is_null())
                        {
                            recover_needed = true;
                        }
                    }
                    held.push(files);
                }
                Err(TryLockError::WouldBlock) => {
                    busy = true;
                    match read_slot_receipt(&files.receipt) {
                        SlotReceipt::Owner(owner)
                            if is_current_holder(&owner)
                                && !workspace.conflicts(&owner, number, other) => {}
                        SlotReceipt::Owner(mut owner) if is_current_holder(&owner) => {
                            if other == 1 && Some(dir) == legacy_dir && owner["home"].is_null() {
                                owner["home"] = json!(home.display().to_string());
                            }
                            blocker = Some(owner);
                        }
                        _ => unknown = true,
                    }
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        if let Some(owner) = blocker {
            return Ok(NumberedSlotScan::Conflict(Some(owner)));
        }
        if recover_needed {
            if busy {
                unknown = true;
                continue;
            }
            if !recover || skipped_mask & (1 << (other - 1)) != 0 {
                continue;
            }
            let owners = held
                .iter()
                .filter_map(|files| match read_slot_receipt(&files.files().receipt) {
                    SlotReceipt::Owner(owner) => Some(owner),
                    _ => None,
                })
                .collect();
            let recover: Vec<_> = held
                .into_iter()
                .map(|files| {
                    let owner = match read_slot_receipt(&files.files().receipt) {
                        SlotReceipt::Owner(owner)
                            if workspace.conflicts(&owner, number, other)
                                && (!owner["child"].is_null()
                                    || !owner["descendantSlot"].is_null()) =>
                        {
                            owner
                        }
                        _ => Value::Null,
                    };
                    (files, owner)
                })
                .collect();
            let mut descendants = Vec::new();
            for (_, owner) in &recover {
                if let Err(error) = inspect_descendants(owner, &mut descendants) {
                    return match error {
                        DescendantInspectionError::Busy(busy_dir) => {
                            Ok(NumberedSlotScan::Stuck(StuckLane {
                                number: other,
                                busy_dir,
                                owners,
                            }))
                        }
                        DescendantInspectionError::Fatal(error) => Err(error),
                    };
                }
            }
            reclaim_descendant_dirs(&recover, descendants, step, |child, step| {
                settle_process(child, step).map(|_| ())
            })?;
            for (files, owner) in recover {
                if !owner.is_null() {
                    fs::remove_file(&files.files().receipt)?;
                }
            }
        }
    }
    Ok(if unknown {
        NumberedSlotScan::Conflict(None)
    } else {
        NumberedSlotScan::Clear
    })
}
