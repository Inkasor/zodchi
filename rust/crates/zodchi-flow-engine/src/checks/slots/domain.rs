use super::*;
use std::collections::{BTreeMap, BTreeSet};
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

struct Observation {
    dir: PathBuf,
    number: usize,
    busy: bool,
    owner: Option<Value>,
    damaged: bool,
    guard: Option<HeldSlotFiles>,
    busy_file: Option<SlotFiles>,
    descendant: Option<PathBuf>,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct WorkspaceId {
    home: PathBuf,
    repo: String,
    lane: usize,
}

fn requested_id(home: &Path, workspace: CheckWorkspace<'_>, number: usize) -> Option<WorkspaceId> {
    let repo = workspace.repo().filter(|repo| usable_slug(repo))?;
    let lane = if number > 1 && matches!(workspace, CheckWorkspace::PerSlot(_)) {
        number
    } else {
        1
    };
    Some(WorkspaceId {
        home: home.to_path_buf(),
        repo: repo.to_owned(),
        lane,
    })
}

fn owner_id(owner: &Value, number: usize) -> Option<WorkspaceId> {
    let home = Path::new(owner["home"].as_str()?);
    if !home.is_absolute() {
        return None;
    }
    let home = fs::canonicalize(home).ok()?;
    let repo = owner["repoSlug"]
        .as_str()
        .filter(|repo| usable_slug(repo))?
        .to_owned();
    let lane = if owner["workspaceSlot"].is_null() {
        1
    } else {
        let lane = usize::try_from(owner["workspaceSlot"].as_u64()?).ok()?;
        if lane < 2 || lane != number {
            return None;
        }
        lane
    };
    Some(WorkspaceId { home, repo, lane })
}

fn mirrors<'a>(
    selected: &'a [PathBuf],
    home_locks: Option<&'a Path>,
    workspace: CheckWorkspace<'_>,
    number: usize,
) -> Vec<&'a Path> {
    let local =
        home_locks.filter(|_| number == 1 || matches!(workspace, CheckWorkspace::PerSlot(_)));
    candidate_slot_dirs(selected, local, number)
        .chain(
            local
                .filter(|_| number > 1 && !selected.iter().any(|dir| Some(dir.as_path()) == local)),
        )
        .collect()
}

struct Reservation {
    number: usize,
    workspace: Option<WorkspaceId>,
    holder: Option<(String, String)>,
}

#[derive(Clone, Copy)]
struct Issue {
    reason: &'static str,
    observation: Option<usize>,
}

#[allow(clippy::too_many_arguments)]
fn candidate_issue(
    selected: &[PathBuf],
    local: Option<&Path>,
    workspace: CheckWorkspace<'_>,
    number: usize,
    identity: &Option<WorkspaceId>,
    physical: &BTreeMap<(PathBuf, usize), usize>,
    observations: &[Observation],
    aliases: &BTreeMap<WorkspaceId, [Option<usize>; 8]>,
    unknown: &[Option<usize>; 8],
    any_owner: &[Option<usize>; 8],
) -> Option<Issue> {
    let dirs = mirrors(selected, local, workspace, number);
    let mut held: Option<usize> = None;
    for dir in &dirs {
        if let Some(&index) = physical.get(&(dir.to_path_buf(), number)) {
            let observation = &observations[index];
            if observation.busy
                && (held.is_none()
                    || (observations[held.expect("held index")].owner.is_none()
                        && observation.owner.is_some()))
            {
                held = Some(index);
            }
        }
    }
    if let Some(index) = held {
        return Some(Issue {
            reason: "all lanes busy",
            observation: Some(index),
        });
    }
    let mut descendant = None;
    for dir in dirs {
        if let Some(&index) = physical.get(&(dir.to_path_buf(), number)) {
            let observation = &observations[index];
            if observation.descendant.is_some() {
                descendant.get_or_insert(index);
            }
        }
    }
    let other = |items: &[Option<usize>; 8]| {
        items
            .iter()
            .enumerate()
            .find_map(|(lane, index)| (lane + 1 != number).then_some(*index).flatten())
    };
    if let Some(index) = other(if identity.is_none() {
        any_owner
    } else {
        unknown
    }) {
        return Some(Issue {
            reason: "check workspace ownership unknown",
            observation: Some(index),
        });
    }
    let matching = identity.as_ref().and_then(|id| aliases.get(id));
    for index in matching.into_iter().flat_map(|items| {
        items
            .iter()
            .enumerate()
            .filter_map(|(lane, index)| (lane + 1 != number).then_some(*index).flatten())
    }) {
        let observation = &observations[index];
        if observation.descendant.is_some() {
            descendant.get_or_insert(index);
            continue;
        }
        if observation.busy {
            return Some(Issue {
                reason: "same repository on a shared workspace",
                observation: Some(index),
            });
        }
        let other_lane = observation.number;
        let busy_mirror = selected.iter().any(|dir| {
            physical
                .get(&(dir.clone(), other_lane))
                .is_some_and(|&index| observations[index].busy)
        }) || observation
            .owner
            .as_ref()
            .and_then(|owner| owner["home"].as_str())
            .and_then(|home| fs::canonicalize(Path::new(home).join("locks")).ok())
            .and_then(|dir| physical.get(&(dir, other_lane)))
            .is_some_and(|&index| observations[index].busy);
        if busy_mirror {
            return Some(Issue {
                reason: "check workspace ownership unknown",
                observation: Some(index),
            });
        }
    }
    descendant.map(|index| Issue {
        reason: "descendant in use",
        observation: Some(index),
    })
}

fn reserved_by<'a>(
    reservations: &'a [Reservation],
    number: usize,
    workspace: &Option<WorkspaceId>,
) -> Option<&'a Reservation> {
    reservations.iter().find(|reserved| {
        reserved.number == number
            || workspace.is_none()
            || reserved.workspace.is_none()
            || reserved.workspace == *workspace
    })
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
        if effective && !usable_slug(slug) {
            return fail("The check workspace slug is invalid.");
        }
        let workspace = if effective {
            CheckWorkspace::PerSlot(slug)
        } else {
            CheckWorkspace::Shared(Some(slug))
        };
        if !effective {
            return Self::acquire_in_for(
                home, journal, step, attempt, slot_dirs, nested, setting, workspace,
            );
        }
        let detailed = journal
            .read_value("run.json")
            .is_some_and(|run| matches!(journal::read_project_level(&run), Ok(Some(_))));
        Self::acquire_scheduled_in_for(
            home,
            journal,
            step,
            attempt,
            (slot_dirs, nested, setting),
            workspace,
            workspace_lane,
            detailed,
        )
    }
}

impl CheckSlot {
    #[allow(clippy::too_many_arguments)]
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
        let (slot_dirs, nested, setting) = selection;
        let count = slot_count(setting)?;
        let workspace = match workspace {
            CheckWorkspace::PerSlot(slug) if nested || count == 1 => {
                CheckWorkspace::Shared(Some(slug))
            }
            CheckWorkspace::PerSlot(slug) if !usable_slug(slug) => {
                return fail("The check workspace slug is invalid.")
            }
            other => other,
        };
        validate_lane(
            count,
            matches!(workspace, CheckWorkspace::PerSlot(_)),
            workspace_lane,
        )?;
        if slot_dirs.is_empty() {
            return fail("The check slot directory selection is empty.");
        }
        let home = std::path::absolute(home)?;
        let canonical_home = fs::canonicalize(&home)?;
        let mut selected = canonical_slot_dirs(slot_dirs)?;
        selected.sort();
        selected.dedup();
        let local = if nested {
            None
        } else {
            Some(canonical_slot_dirs(&[home.join("locks")])?.remove(0))
        };
        // A shared workspace lane identifies the legacy workspace, not a
        // restriction on the physical machine slot.
        let physical_lane = if matches!(workspace, CheckWorkspace::PerSlot(_)) {
            workspace_lane
        } else {
            None
        };
        let domain = NumberedDomain::new(&home, &selected, physical_lane)?;
        let mut gate_dirs = if !nested && matches!(workspace, CheckWorkspace::PerSlot(_)) {
            workspace_slot_dirs(&home, &selected, workspace)?
        } else {
            selected.clone()
        };
        if let Some(dir) = &local {
            gate_dirs.push(dir.clone());
        }
        gate_dirs.sort();
        gate_dirs.dedup();
        let max = if workspace.repo().is_none() { 1 } else { count };
        let lanes = (1..=max)
            .filter(|number| domain.allows(*number))
            .fold(0u8, |mask, number| mask | (1 << (number - 1)));
        let lane_count = lanes.count_ones() as usize;
        let run_id = journal
            .dir
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned);
        let shortcut = nested
            || (count > 1
                && matches!(workspace, CheckWorkspace::Shared(_))
                && workspace_lane.is_some());
        let need = queue::Need::new(workspace, lanes);
        let (queue, need) = if shortcut {
            (None, need)
        } else {
            let need = match run_id.as_deref() {
                Some(run_id) => queue::Need::new(workspace, lanes)
                    .with_waiter(&canonical_home, run_id)
                    .unwrap_or(need),
                None => need,
            };
            (queue::Queue::for_selection(&selected), need)
        };
        let mut ticket = None;
        let mut last_wait: Option<SlotWaitSample> = None;
        let mut skipped = BTreeSet::new();
        loop {
            let mut admission = Vec::new();
            let mut repository = Vec::new();
            let mut maintenance = false;
            let mut gate_busy = false;
            for dir in &gate_dirs {
                let lock = gate(dir, "check-slot-admission.lock")?;
                match lock.try_lock_shared() {
                    Ok(()) => admission.push(lock),
                    Err(TryLockError::WouldBlock) => {
                        maintenance = true;
                        break;
                    }
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                }
            }
            if !maintenance {
                for dir in &gate_dirs {
                    let lock = gate(dir, "check-slot-repository.lock")?;
                    match lock.try_lock() {
                        Ok(()) => repository.push(lock),
                        Err(TryLockError::WouldBlock) => {
                            gate_busy = true;
                            break;
                        }
                        Err(TryLockError::Error(error)) => return Err(error.into()),
                    }
                }
            }
            if maintenance || gate_busy {
                drop(repository);
                drop(admission);
                if maintenance {
                    let sample = SlotWaitSample {
                        holder: None,
                        holder_home: None,
                        reason: "check slot maintenance",
                        lanes_held: None,
                        lane_count,
                    };
                    if detailed_waits && last_wait.as_ref() != Some(&sample) {
                        record_detailed_slot_wait(journal, step, attempt, &sample)?;
                        last_wait = Some(sample);
                    } else if !detailed_waits && last_wait.is_none() {
                        record_slot_wait(journal, step, attempt, None)?;
                        last_wait = Some(sample);
                    }
                    #[cfg(test)]
                    super::admission_tests::at_retry();
                }
                pause(100);
                continue;
            }
            domain.reject_mismatch(&gate_dirs)?;
            let older = if let Some(queue) = &queue {
                queue.older(&mut ticket, &need)?
            } else {
                Vec::new()
            };
            let mut homes = BTreeMap::new();
            homes.insert(canonical_home.clone(), local.clone());
            for old in &older {
                let Some((old_home, _)) = old.waiter() else {
                    continue;
                };
                if !homes.contains_key(old_home) {
                    let locks = if nested {
                        None
                    } else {
                        match fs::canonicalize(old_home.join("locks")) {
                            Ok(path) => Some(path),
                            Err(error) if error.kind() == ErrorKind::NotFound => None,
                            Err(error) => return Err(error.into()),
                        }
                    };
                    homes.insert(old_home.to_path_buf(), locks);
                }
            }
            let mut dirs = selected.clone();
            dirs.extend(homes.values().flatten().cloned());
            dirs.sort();
            dirs.dedup();
            let mut observations: Vec<Observation> = Vec::new();
            let mut physical = BTreeMap::new();
            let mut aliases: BTreeMap<WorkspaceId, [Option<usize>; 8]> = BTreeMap::new();
            let mut unknown = [None; 8];
            let mut any_owner = [None; 8];
            let mut descendants: BTreeMap<(String, String), Option<PathBuf>> = BTreeMap::new();
            for number in 1..=8 {
                for dir in &dirs {
                    let Some(files) = existing_slot_in(dir, number)? else {
                        continue;
                    };
                    let (busy, guard, busy_file) = match files.lock.try_lock() {
                        Ok(()) => (false, Some(HeldSlotFiles::new(files)), None),
                        Err(TryLockError::WouldBlock) => (true, None, Some(files)),
                        Err(TryLockError::Error(error)) => return Err(error.into()),
                    };
                    let receipt = dir.join(slot_names(number).1);
                    let (mut owner, damaged) = match read_slot_receipt(&receipt) {
                        SlotReceipt::Owner(value) => (Some(value), false),
                        SlotReceipt::Damaged => (None, true),
                        SlotReceipt::Missing => (None, false),
                    };
                    if let Some(value) = owner.as_mut() {
                        if number == 1 && value["home"].is_null() {
                            if let Some((owner_home, _)) =
                                homes.iter().find(|(_, locks)| locks.as_ref() == Some(dir))
                            {
                                value["home"] = json!(owner_home.display().to_string());
                            }
                        }
                        if busy && !is_current_holder(value) {
                            owner = None;
                        }
                    }
                    let pending = owner.as_ref().is_some_and(|value| {
                        !value["child"].is_null() || !value["descendantSlot"].is_null()
                    });
                    let mut descendant = None;
                    if !busy && pending {
                        let value = owner.as_ref().expect("pending owner");
                        let key = (
                            value["home"].as_str().unwrap_or_default().to_owned(),
                            value["descendantSlot"]
                                .as_str()
                                .unwrap_or_default()
                                .to_owned(),
                        );
                        if let Some(cached) = descendants.get(&key) {
                            descendant = cached.clone();
                        } else {
                            let mut held = Vec::new();
                            match inspect_descendants(value, &mut held) {
                                Ok(()) => {}
                                Err(DescendantInspectionError::Busy(path)) => {
                                    descendant = Some(path)
                                }
                                Err(DescendantInspectionError::Fatal(error)) => return Err(error),
                            }
                            drop(held);
                            descendants.insert(key, descendant.clone());
                        }
                    }
                    let index = observations.len();
                    if busy || pending {
                        any_owner[number - 1].get_or_insert(index);
                        if let Some(id) = owner.as_ref().and_then(|value| owner_id(value, number)) {
                            let entry = &mut aliases.entry(id).or_insert([None; 8])[number - 1];
                            if entry.is_none()
                                || (busy && entry.is_some_and(|old| !observations[old].busy))
                            {
                                *entry = Some(index);
                            }
                        } else {
                            unknown[number - 1].get_or_insert(index);
                        }
                    }
                    physical.insert((dir.clone(), number), index);
                    observations.push(Observation {
                        dir: dir.clone(),
                        number,
                        busy,
                        owner,
                        damaged,
                        guard,
                        busy_file,
                        descendant,
                    });
                }
            }
            let mut reservations = Vec::new();
            for old in &older {
                let old_home = old
                    .waiter()
                    .map_or(canonical_home.as_path(), |(home, _)| home);
                let old_local = homes.get(old_home).and_then(Option::as_deref);
                for number in 1..=8 {
                    if !old.allows(number) {
                        continue;
                    }
                    let identity = requested_id(old_home, old.workspace(), number);
                    if candidate_issue(
                        &selected,
                        old_local,
                        old.workspace(),
                        number,
                        &identity,
                        &physical,
                        &observations,
                        &aliases,
                        &unknown,
                        &any_owner,
                    )
                    .is_none()
                        && reserved_by(&reservations, number, &identity).is_none()
                    {
                        reservations.push(Reservation {
                            number,
                            workspace: identity,
                            holder: old
                                .waiter()
                                .map(|(home, id)| (id.to_owned(), home.display().to_string())),
                        });
                        break;
                    }
                }
            }
            let candidates = preferred_lanes(&home, workspace, lanes);
            let mut chosen = None;
            let mut issues = Vec::new();
            let mut held_count = 0;
            let mut descendant_paths = Vec::new();
            for &number in &candidates {
                let identity = requested_id(&canonical_home, workspace, number);
                let issue = candidate_issue(
                    &selected,
                    local.as_deref(),
                    workspace,
                    number,
                    &identity,
                    &physical,
                    &observations,
                    &aliases,
                    &unknown,
                    &any_owner,
                );
                if issue.is_some_and(|issue| issue.reason == "all lanes busy") {
                    held_count += 1;
                }
                if let Some(issue) = issue {
                    if issue.reason == "descendant in use" {
                        if let Some(path) = issue
                            .observation
                            .and_then(|index| observations[index].descendant.clone())
                        {
                            descendant_paths.push((number, path));
                        }
                    }
                    issues.push((number, issue, None));
                    continue;
                }
                if let Some(reservation) = reserved_by(&reservations, number, &identity) {
                    issues.push((
                        number,
                        Issue {
                            reason: "older waiter first",
                            observation: None,
                        },
                        reservation.holder.clone(),
                    ));
                    continue;
                }
                chosen = Some((number, identity));
                break;
            }
            let mut moving = false;
            for observation in &mut observations {
                if let Some(files) = observation.busy_file.take() {
                    match files.lock.try_lock() {
                        Ok(()) => {
                            drop(HeldSlotFiles::new(files));
                            moving = true;
                        }
                        Err(TryLockError::WouldBlock) => {}
                        Err(TryLockError::Error(error)) => return Err(error.into()),
                    }
                }
            }
            if moving {
                drop(observations);
                drop(repository);
                drop(admission);
                continue;
            }
            if let Some((number, identity)) = chosen {
                let candidate_dirs = mirrors(&selected, local.as_deref(), workspace, number);
                let mut candidate_paths = BTreeSet::new();
                let mut changed = false;
                for dir in candidate_dirs {
                    candidate_paths.insert((dir.to_path_buf(), number));
                    if let std::collections::btree_map::Entry::Vacant(entry) =
                        physical.entry((dir.to_path_buf(), number))
                    {
                        let files = open_numbered_slot(dir, number)?;
                        match files.lock.try_lock() {
                            Ok(()) => {
                                let index = observations.len();
                                entry.insert(index);
                                observations.push(Observation {
                                    dir: dir.to_path_buf(),
                                    number,
                                    busy: false,
                                    owner: None,
                                    damaged: false,
                                    guard: Some(HeldSlotFiles::new(files)),
                                    busy_file: None,
                                    descendant: None,
                                });
                            }
                            Err(TryLockError::WouldBlock) => {
                                changed = true;
                                break;
                            }
                            Err(TryLockError::Error(error)) => return Err(error.into()),
                        }
                    }
                }
                if changed {
                    drop(observations);
                    drop(repository);
                    drop(admission);
                    pause(100);
                    continue;
                }
                let mut recover = Vec::new();
                let mut chosen_receipts = BTreeSet::new();
                let mut damaged = false;
                for observation in &mut observations {
                    let is_candidate =
                        candidate_paths.contains(&(observation.dir.clone(), observation.number));
                    let aliases_candidate = observation.number != number
                        && identity.is_some()
                        && observation
                            .owner
                            .as_ref()
                            .and_then(|owner| owner_id(owner, observation.number))
                            == identity
                        && observation.owner.as_ref().is_some_and(|owner| {
                            !owner["child"].is_null() || !owner["descendantSlot"].is_null()
                        });
                    if !is_candidate && !aliases_candidate {
                        continue;
                    }
                    let Some(files) = observation.guard.take() else {
                        changed = true;
                        break;
                    };
                    let previous = match read_slot_receipt(&files.files().receipt) {
                        SlotReceipt::Owner(owner) => owner,
                        SlotReceipt::Damaged => {
                            if is_candidate {
                                damaged = true;
                            }
                            Value::Null
                        }
                        SlotReceipt::Missing => Value::Null,
                    };
                    if is_candidate {
                        damaged |= observation.damaged;
                        chosen_receipts.insert(files.files().receipt.clone());
                    }
                    recover.push((files, previous));
                }
                if changed {
                    drop(recover);
                    drop(observations);
                    drop(repository);
                    drop(admission);
                    pause(100);
                    continue;
                }
                let mut descendants = Vec::new();
                let mut blocked_descendant = None;
                for (_, previous) in &recover {
                    match inspect_descendants(previous, &mut descendants) {
                        Ok(()) => {}
                        Err(DescendantInspectionError::Busy(path)) => {
                            blocked_descendant = Some(path);
                            break;
                        }
                        Err(DescendantInspectionError::Fatal(error)) => return Err(error),
                    }
                }
                if let Some(path) = blocked_descendant {
                    drop(descendants);
                    drop(recover);
                    drop(observations);
                    drop(repository);
                    drop(admission);
                    if skipped.insert(number) {
                        record_slot_skip(journal, step, attempt, number)?;
                    }
                    if lane_count == 1 {
                        return Err(descendant_busy_error(&path));
                    }
                    pause(100);
                    continue;
                }
                reclaim_descendant_dirs(&recover, descendants, step, |child, step| {
                    settle_process(child, step).map(|_| ())
                })?;
                let pid = std::process::id();
                let mut owner = json!({ "runId": &run_id, "home": home.display().to_string(), "repoSlug": workspace.repo(), "step": step, "pid": pid, "start": process_start(pid), "child": null });
                domain.stamp_owner(&mut owner);
                if number > 1 && matches!(workspace, CheckWorkspace::PerSlot(_)) {
                    owner["workspaceSlot"] = json!(number);
                }
                let mut slot = Self {
                    files: Vec::new(),
                    owner,
                    damaged_receipt: damaged,
                    descendant_dir: None,
                    wildcard_slot_one: workspace.repo().is_none(),
                    workspace_home: home.clone(),
                };
                for (files, previous) in recover {
                    if chosen_receipts.contains(&files.files().receipt) {
                        slot.publish_held_acquired(files)?;
                    } else if !previous.is_null() {
                        match fs::remove_file(&files.files().receipt) {
                            Ok(()) => {}
                            Err(error) if error.kind() == ErrorKind::NotFound => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                }
                if let (Some(queue), Some(ticket)) = (&queue, ticket.take()) {
                    queue.retire(ticket);
                }
                drop(observations);
                drop(repository);
                drop(admission);
                for (skipped_number, _) in descendant_paths {
                    if skipped.insert(skipped_number) {
                        record_slot_skip(journal, step, attempt, skipped_number)?;
                    }
                }
                let mut event =
                    json!({ "kind": "check slot acquired", "step": step, "attempt": attempt });
                if number > 1 {
                    event["slot"] = json!(number);
                }
                journal.append(event)?;
                return Ok(slot);
            }
            let all_busy = held_count == lane_count;
            let selected_issue = if all_busy {
                issues
                    .iter()
                    .find(|(_, issue, _)| {
                        issue.reason == "all lanes busy"
                            && issue
                                .observation
                                .is_some_and(|index| observations[index].owner.is_some())
                    })
                    .or_else(|| {
                        issues
                            .iter()
                            .find(|(_, issue, _)| issue.reason == "all lanes busy")
                    })
            } else {
                [
                    "older waiter first",
                    "same repository on a shared workspace",
                    "check workspace ownership unknown",
                    "descendant in use",
                    "all lanes busy",
                ]
                .iter()
                .find_map(|reason| issues.iter().find(|(_, issue, _)| issue.reason == *reason))
            };
            let (reason, holder, holder_home) =
                if let Some((_, issue, reservation)) = selected_issue {
                    let value = issue
                        .observation
                        .and_then(|index| observations[index].owner.as_ref());
                    let holder = reservation.as_ref().map(|pair| pair.0.clone()).or_else(|| {
                        value.and_then(|value| value["runId"].as_str().map(str::to_owned))
                    });
                    let holder_home =
                        reservation.as_ref().map(|pair| pair.1.clone()).or_else(|| {
                            value.and_then(|value| value["home"].as_str().map(str::to_owned))
                        });
                    (issue.reason, holder, holder_home)
                } else {
                    ("all lanes busy", None, None)
                };
            let mut sample = SlotWaitSample {
                holder,
                holder_home,
                reason,
                lanes_held: Some(held_count),
                lane_count,
            };
            if let Some(previous) = &last_wait {
                if sample.holder.is_none()
                    && previous.reason == sample.reason
                    && previous.lanes_held == sample.lanes_held
                    && previous.lane_count == sample.lane_count
                {
                    sample.holder.clone_from(&previous.holder);
                    sample.holder_home.clone_from(&previous.holder_home);
                }
            }
            drop(observations);
            drop(repository);
            drop(admission);
            for (number, _) in &descendant_paths {
                if skipped.insert(*number) {
                    record_slot_skip(journal, step, attempt, *number)?;
                }
            }
            if descendant_paths.len() == lane_count {
                return Err(descendant_busy_error(&descendant_paths[0].1));
            }
            if detailed_waits {
                if last_wait.as_ref() != Some(&sample) {
                    record_detailed_slot_wait(journal, step, attempt, &sample)?;
                    last_wait = Some(sample);
                }
            } else if last_wait.is_none() {
                let owner = sample
                    .holder
                    .as_ref()
                    .map(|holder| json!({ "runId": holder, "home": sample.holder_home }));
                record_slot_wait(journal, step, attempt, owner.as_ref())?;
                last_wait = Some(sample);
            }
            #[cfg(test)]
            super::admission_tests::at_retry();
            pause(100);
        }
    }
}
