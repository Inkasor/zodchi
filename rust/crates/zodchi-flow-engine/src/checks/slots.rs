mod domain;
#[cfg(test)]
pub(super) mod lock_lifetime_tests;
mod queue;

use super::slot_workspaces::{
    aliases_stuck_workspace, candidate_slot_dirs, preferred_lanes, probe_slot_conflict,
    probe_workspace_conflict, scan_numbered_other_slots, scan_other_slots, usable_slug,
    workspace_slot_dirs,
};
use super::*;
use std::time::SystemTime;

pub(super) struct StuckLane {
    pub(super) number: usize,
    pub(super) busy_dir: PathBuf,
    pub(super) owners: Vec<Value>,
}

pub(super) enum NumberedSlotScan {
    Clear,
    Conflict(Option<Value>),
    Stuck(StuckLane),
}

type HeldDescendants = Vec<(PathBuf, Option<File>, Option<Value>)>;

pub(super) struct HeldSlotFiles {
    files: Option<SlotFiles>,
}

impl HeldSlotFiles {
    pub(super) fn new(files: SlotFiles) -> Self {
        Self { files: Some(files) }
    }

    pub(super) fn files(&self) -> &SlotFiles {
        self.files.as_ref().expect("held slot files")
    }

    fn into_files(mut self) -> SlotFiles {
        self.files.take().expect("held slot files")
    }
}

impl Drop for HeldSlotFiles {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(files) = &self.files {
            let _ = files.lock.unlock();
        }
    }
}

pub(super) enum DescendantInspectionError {
    Busy(PathBuf),
    Fatal(GatewayError),
}

impl DescendantInspectionError {
    pub(super) fn into_gateway_error(self) -> GatewayError {
        match self {
            Self::Busy(path) => descendant_busy_error(&path),
            Self::Fatal(error) => error,
        }
    }
}

impl From<io::Error> for DescendantInspectionError {
    fn from(error: io::Error) -> Self {
        Self::Fatal(error.into())
    }
}

impl From<GatewayError> for DescendantInspectionError {
    fn from(error: GatewayError) -> Self {
        Self::Fatal(error)
    }
}

fn descendant_busy_error(path: &Path) -> GatewayError {
    GatewayError(format!(
        "The descendant check slot is still in use: {}",
        path.display()
    ))
}

impl Drop for CheckSlot {
    fn drop(&mut self) {
        // Keep an unsettled child's identity for the next holder, even on a journal or process error.
        if self.remove_descendant_dir() {
            for files in &self.files {
                let _ = fs::remove_file(&files.receipt);
            }
        }
        // On macOS, a concurrent fork can keep the flock held through an inherited descriptor.
        #[cfg(unix)]
        for files in &self.files {
            let _ = files.lock.unlock();
        }
    }
}

pub(super) fn slot_directory(variable: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

pub(super) fn open_slot_in(dir: &Path) -> io::Result<SlotFiles> {
    fs::create_dir_all(dir)?;
    let dir = fs::canonicalize(dir)?;
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("check-slot.lock"))?;
    Ok(SlotFiles {
        lock,
        receipt: dir.join("check-slot.json"),
    })
}

pub(super) fn slot_names(number: usize) -> (String, String) {
    let stem = if number == 1 {
        "check-slot".to_string()
    } else {
        format!("check-slot-{number}")
    };
    (format!("{stem}.lock"), format!("{stem}.json"))
}

pub(super) fn existing_slot_in(dir: &Path, number: usize) -> io::Result<Option<SlotFiles>> {
    let (lock, receipt) = slot_names(number);
    match OpenOptions::new()
        .read(true)
        .write(true)
        .open(dir.join(lock))
    {
        Ok(lock) => Ok(Some(SlotFiles {
            lock,
            receipt: dir.join(receipt),
        })),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn canonical_slot_dirs(dirs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut result = Vec::new();
    for dir in dirs {
        fs::create_dir_all(dir)?;
        let dir = fs::canonicalize(dir)?;
        if !result.contains(&dir) {
            result.push(dir);
        }
    }
    Ok(result)
}

pub(super) fn slot_count(setting: Option<&std::ffi::OsStr>) -> Result<usize> {
    let Some(setting) = setting else {
        return Ok(1);
    };
    let count = setting
        .to_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| (1..=8).contains(n));
    count.ok_or_else(|| GatewayError("ZODCHI_CHECK_SLOTS must be an integer in 1..=8.".into()))
}

pub(super) fn open_numbered_slot(dir: &Path, number: usize) -> io::Result<SlotFiles> {
    let (lock, receipt) = slot_names(number);
    Ok(SlotFiles {
        lock: OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(lock))?,
        receipt: dir.join(receipt),
    })
}

pub(super) fn gate(dir: &Path, name: &str) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(name))
}

pub(super) fn conflicts(owner: &Value, repo: Option<&str>) -> bool {
    match (owner["repoSlug"].as_str(), repo) {
        (Some(left), Some(right)) => left == right,
        _ => true,
    }
}

pub(super) fn open_check_slot() -> Result<Vec<SlotFiles>> {
    if let Some(dir) = slot_directory(CHECK_SLOT_DIR) {
        return Ok(vec![open_slot_in(&std::path::absolute(dir)?)?]);
    }
    open_default_check_slot()
}

#[cfg(windows)]
pub(super) fn open_default_check_slot() -> Result<Vec<SlotFiles>> {
    use std::os::windows::fs::OpenOptionsExt;

    // Always take the per-user lock first, including when this account may write to ProgramData.
    let local = slot_directory("LOCALAPPDATA").ok_or_else(|| {
        GatewayError("The per-user check slot requires LOCALAPPDATA to be set.".into())
    })?;
    let mut files = vec![open_slot_in(&local.join("zodchi/locks"))?];
    if let Some(dir) = slot_directory("ProgramData").map(|path| path.join("zodchi/locks")) {
        let shared = (|| {
            fs::create_dir_all(&dir)?;
            // The lock file can be writable even when its directory cannot publish a receipt.
            let probe = dir.join(format!(".probe-{:016x}", rand::random::<u64>()));
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .custom_flags(0x0400_0000) // FILE_FLAG_DELETE_ON_CLOSE
                .open(probe)?;
            open_slot_in(&dir)
        })();
        match shared {
            Ok(shared) if shared.receipt != files[0].receipt => files.push(shared),
            Ok(_) => {}
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::PermissionDenied | ErrorKind::ReadOnlyFilesystem
                ) => {}
            Err(error) => {
                return fail(format!(
                    "Cannot open the check slot in {}: {error}",
                    dir.display()
                ))
            }
        }
    }
    Ok(files)
}

#[cfg(unix)]
pub(super) fn open_default_check_slot() -> Result<Vec<SlotFiles>> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};

    let uid = unsafe { libc::geteuid() };
    // Desktop sessions and scheduled jobs of the same user must share both the lock and its receipt.
    // E2E fixtures can redirect /tmp while exercising this selector inside a check that already holds the slot.
    let tmp = slot_directory("ZODCHI_TEST_CHECK_SLOT_TMP").unwrap_or_else(|| PathBuf::from("/tmp"));
    let dir = tmp.join(format!("zodchi-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return fail(format!(
            "The check slot requires a private directory owned by the current user: {}",
            dir.display()
        ));
    }
    Ok(vec![open_slot_in(&dir)?])
}

pub(super) fn read_slot_receipt(path: &Path) -> SlotReceipt {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Value>(&bytes) {
            Ok(value)
                if value.is_object()
                    && value["runId"].is_string()
                    && (value["child"].is_null() || value["child"].is_object()) =>
            {
                SlotReceipt::Owner(value)
            }
            _ => SlotReceipt::Damaged,
        },
        Err(error) if error.kind() == ErrorKind::NotFound => SlotReceipt::Missing,
        Err(_) => SlotReceipt::Damaged,
    }
}

pub(crate) fn live_slot_owners() -> Result<Vec<Value>> {
    let files = open_check_slot()?;
    let dirs: Vec<_> = files
        .iter()
        .filter_map(|f| f.receipt.parent().map(Path::to_path_buf))
        .collect();
    live_slot_owners_in(&dirs)
}

#[doc(hidden)]
pub fn live_slot_owners_in(slot_dirs: &[PathBuf]) -> Result<Vec<Value>> {
    let dirs = canonical_slot_dirs(slot_dirs)?;
    let mut owners: Vec<Value> = Vec::new();
    for number in 1..=8 {
        for dir in &dirs {
            let Some(files) = existing_slot_in(dir, number)? else {
                continue;
            };
            match files.lock.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    if let SlotReceipt::Owner(owner) = read_slot_receipt(&files.receipt) {
                        if is_current_holder(&owner)
                            && !owners
                                .iter()
                                .any(|v| v["runId"] == owner["runId"] && v["home"] == owner["home"])
                        {
                            owners.push(owner);
                        }
                    }
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
    }
    Ok(owners)
}

/// Run maintenance only while every check lock is held and no orphaned child is pending.
pub(crate) fn with_idle_slot<T>(
    home: &Path,
    work: impl FnOnce() -> Result<T>,
) -> Result<Option<T>> {
    if std::env::var_os(NESTED_CHECK_SLOT).as_deref() == Some(std::ffi::OsStr::new("1"))
        && slot_directory(CHECK_SLOT_DIR).is_some()
    {
        return Ok(None);
    }
    let opened = open_check_slot()?;
    let dirs: Vec<_> = opened
        .iter()
        .filter_map(|f| f.receipt.parent().map(Path::to_path_buf))
        .collect();
    drop(opened);
    with_idle_slot_in_mode(home, &dirs, false, work)
}

#[doc(hidden)]
pub fn with_idle_slot_in<T>(
    home: &Path,
    slot_dirs: &[PathBuf],
    work: impl FnOnce() -> Result<T>,
) -> Result<Option<T>> {
    with_idle_slot_in_mode(home, slot_dirs, true, work)
}

impl CheckSlot {
    pub(crate) fn with_legacy_idle_slot_in<T>(
        home: &Path,
        slot_dirs: &[PathBuf],
        work: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        with_idle_slot_in_mode(home, slot_dirs, false, work)
    }
}

fn idle_leaf(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if ordinary_file(&meta) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Ok(_) => fail(format!("Unsafe lock or receipt: {}", path.display())),
        Err(error) => Err(error.into()),
    }
}

fn idle_receipt(path: &Path) -> Result<bool> {
    idle_leaf(path)?;
    match read_slot_receipt(path) {
        SlotReceipt::Missing => Ok(true),
        SlotReceipt::Owner(owner) => {
            Ok(owner["child"].is_null() && owner["descendantSlot"].is_null())
        }
        SlotReceipt::Damaged => fail(format!("Damaged receipt: {}", path.display())),
    }
}

fn with_idle_slot_in_mode<T>(
    home: &Path,
    slot_dirs: &[PathBuf],
    fail_closed: bool,
    work: impl FnOnce() -> Result<T>,
) -> Result<Option<T>> {
    if fail_closed {
        let locks = home.join("locks");
        if !directory_path(home, &locks, true)? && !directory_path(home, &locks, false)? {
            return fail(format!("Unsafe lock directory: {}", locks.display()));
        }
    }
    let dirs = canonical_slot_dirs(slot_dirs)?;
    let mut admission = Vec::new();
    for dir in &dirs {
        if fail_closed {
            idle_leaf(&dir.join("check-slot-admission.lock"))?;
            idle_leaf(&dir.join(slot_names(1).0))?;
        }
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join("check-slot-admission.lock"))?;
        match lock.try_lock() {
            Ok(()) => admission.push(lock),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    let mut files = dirs
        .iter()
        .map(|dir| open_slot_in(dir))
        .collect::<io::Result<Vec<_>>>()?;
    if fail_closed {
        idle_leaf(&home.join("locks").join(slot_names(1).0))?;
    }
    let legacy = open_slot_in(&home.join("locks"))?;
    if !files.iter().any(|file| file.receipt == legacy.receipt) {
        files.push(legacy);
    }
    for number in 2..=8 {
        for dir in &dirs {
            if fail_closed {
                idle_leaf(&dir.join(slot_names(number).0))?;
            }
            if let Some(file) = existing_slot_in(dir, number)? {
                files.push(file);
            } else if fail_closed && !idle_receipt(&dir.join(slot_names(number).1))? {
                return Ok(None);
            }
        }
    }
    for file in &files {
        match file.lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let settled = if fail_closed {
            idle_receipt(&file.receipt)?
        } else {
            !matches!(read_slot_receipt(&file.receipt), SlotReceipt::Owner(owner) if !owner["child"].is_null() || !owner["descendantSlot"].is_null())
        };
        if !settled {
            return Ok(None);
        }
    }
    let result = work().map(Some);
    drop(files);
    drop(admission);
    result
}

impl CheckSlot {
    pub fn acquire(home: &Path, journal: &mut Journal, step: &str, attempt: u32) -> Result<Self> {
        let repo = journal
            .read_value("run.json")
            .and_then(|run| repo_slug(run["repo"].as_str()?).ok());
        Self::acquire_selected(home, journal, step, attempt, repo.as_deref())
    }

    pub fn acquire_for(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        paths: &ProjectPaths,
    ) -> Result<Self> {
        let repo = paths
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .expect("repository slug");
        Self::acquire_selected(home, journal, step, attempt, Some(repo))
    }

    pub(super) fn acquire_selected(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        repo: Option<&str>,
    ) -> Result<Self> {
        let setting = std::env::var_os("ZODCHI_CHECK_SLOTS");
        slot_count(setting.as_deref())?;
        let nested = std::env::var_os(NESTED_CHECK_SLOT).as_deref()
            == Some(std::ffi::OsStr::new("1"))
            && slot_directory(CHECK_SLOT_DIR).is_some();
        let opened = open_check_slot()?;
        let dirs: Vec<_> = opened
            .iter()
            .filter_map(|f| f.receipt.parent().map(Path::to_path_buf))
            .collect();
        drop(opened);
        Self::acquire_in_for(
            home,
            journal,
            step,
            attempt,
            &dirs,
            nested,
            setting.as_deref(),
            repo,
        )
    }

    #[doc(hidden)]
    pub fn acquire_in(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        slot_dirs: &[PathBuf],
        nested: bool,
        setting: Option<&std::ffi::OsStr>,
    ) -> Result<Self> {
        let repo = journal
            .read_value("run.json")
            .and_then(|run| repo_slug(run["repo"].as_str()?).ok());
        Self::acquire_in_for(
            home,
            journal,
            step,
            attempt,
            slot_dirs,
            nested,
            setting,
            repo.as_deref(),
        )
    }

    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_in_for<'a>(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        slot_dirs: &[PathBuf],
        nested: bool,
        setting: Option<&std::ffi::OsStr>,
        workspace: impl Into<CheckWorkspace<'a>>,
    ) -> Result<Self> {
        let count = slot_count(setting)?;
        let mut workspace = workspace.into();
        if let CheckWorkspace::PerSlot(slug) = workspace {
            if nested || count == 1 {
                workspace = CheckWorkspace::Shared(Some(slug));
            } else if !usable_slug(slug) {
                return fail("The check workspace slug is invalid.");
            }
        }
        let repo = workspace.repo();
        if count > 1 && repo.is_some() {
            let dirs = workspace_slot_dirs(home, slot_dirs, workspace)?;
            return Self::acquire_numbered(
                home, journal, step, attempt, &dirs, nested, count, workspace,
            );
        }
        let opened = canonical_slot_dirs(slot_dirs)?
            .iter()
            .map(|dir| open_slot_in(dir))
            .collect::<io::Result<Vec<_>>>()?;
        Self::acquire_open_mode(home, journal, step, attempt, opened, nested, repo)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn acquire_numbered(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        dirs: &[PathBuf],
        nested: bool,
        count: usize,
        workspace: CheckWorkspace<'_>,
    ) -> Result<Self> {
        Self::acquire_numbered_with_domain(
            home, journal, step, attempt, dirs, nested, count, workspace, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn acquire_numbered_with_domain(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        dirs: &[PathBuf],
        nested: bool,
        count: usize,
        workspace: CheckWorkspace<'_>,
        domain: Option<&domain::NumberedDomain>,
    ) -> Result<Self> {
        let home = std::path::absolute(home)?;
        let legacy_dirs = if nested {
            Vec::new()
        } else {
            canonical_slot_dirs(&[home.join("locks")])?
        };
        let legacy_dir = legacy_dirs.first().map(PathBuf::as_path);
        let queue = if nested {
            None
        } else {
            queue::Queue::for_dirs(dirs, legacy_dir)
        };
        let lanes = (1..=count)
            .filter(|number| domain.is_none_or(|domain| domain.allows(*number)))
            .fold(0u8, |mask, number| mask | (1 << (number - 1)));
        let need = queue::Need::new(workspace, lanes);
        let mut ticket = None;
        let pid = std::process::id();
        let owner = json!({ "runId": journal.dir.file_name().and_then(|n| n.to_str()),
            "home": home.display().to_string(), "repoSlug": workspace.repo(), "step": step,
            "pid": pid, "start": process_start(pid), "child": null });
        let mut waiting = false;
        let mut stuck_lanes: Vec<StuckLane> = Vec::new();
        loop {
            let mut admission = Vec::new();
            let mut gates = Vec::new();
            let mut blocked = false;
            for dir in dirs {
                let lock = gate(dir, "check-slot-admission.lock")?;
                match lock.try_lock_shared() {
                    Ok(()) => admission.push(lock),
                    Err(TryLockError::WouldBlock) => {
                        blocked = true;
                        break;
                    }
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                }
            }
            if !blocked {
                for dir in dirs {
                    let lock = gate(dir, "check-slot-repository.lock")?;
                    match lock.try_lock() {
                        Ok(()) => gates.push(lock),
                        Err(TryLockError::WouldBlock) => {
                            blocked = true;
                            break;
                        }
                        Err(TryLockError::Error(error)) => return Err(error.into()),
                    }
                }
            }
            let mut observed = None;
            let mut yielded = false;
            if !blocked {
                if let Some(domain) = domain {
                    domain.reject_mismatch(dirs)?;
                }
                let older = if let Some(queue) = &queue {
                    queue.older(&mut ticket, &need)?
                } else {
                    Vec::new()
                };
                let candidates = preferred_lanes(&home, workspace, lanes);
                'lanes: for &number in &candidates {
                    if stuck_lanes.iter().any(|stuck| {
                        stuck.number == number
                            || aliases_stuck_workspace(&home, number, workspace, stuck)
                    }) {
                        continue;
                    }
                    let mut candidate = Vec::new();
                    let mut complete = true;
                    for dir in candidate_slot_dirs(dirs, legacy_dir, number) {
                        let files = open_numbered_slot(dir, number)?;
                        match files.lock.try_lock() {
                            Ok(()) => candidate.push(HeldSlotFiles::new(files)),
                            Err(TryLockError::WouldBlock) => {
                                if let SlotReceipt::Owner(mut owner) =
                                    read_slot_receipt(&files.receipt)
                                {
                                    if number == 1
                                        && Some(dir) == legacy_dir
                                        && owner["home"].is_null()
                                    {
                                        owner["home"] = json!(home.display().to_string());
                                    }
                                    if is_current_holder(&owner)
                                        && (observed.is_none()
                                            || workspace.conflicts(&owner, number, number))
                                    {
                                        observed = Some(owner);
                                    }
                                }
                                complete = false;
                                break;
                            }
                            Err(TryLockError::Error(error)) => return Err(error.into()),
                        }
                    }
                    if !complete || candidate.is_empty() {
                        #[cfg(all(test, unix))]
                        if let Some(files) = candidate.first() {
                            lock_lifetime_tests::retain_at(
                                lock_lifetime_tests::Cut::PartialCandidate,
                                &files.files().lock,
                            );
                        }
                        continue;
                    }
                    let preliminary = if count == 1 {
                        scan_other_slots(dirs, &home, legacy_dir, number, workspace, step)?
                    } else {
                        match probe_workspace_conflict(
                            dirs, &home, legacy_dir, number, workspace, step,
                        )? {
                            NumberedSlotScan::Clear => None,
                            NumberedSlotScan::Conflict(holder) => Some(holder),
                            NumberedSlotScan::Stuck(_) => unreachable!(),
                        }
                    };
                    if let Some(holder) = preliminary {
                        if holder.is_some() {
                            observed = holder;
                        }
                        if matches!(workspace, CheckWorkspace::PerSlot(_)) {
                            continue;
                        }
                        break;
                    }
                    let mut reserved = false;
                    for older_need in &older {
                        if older_need.allows(number)
                            && !probe_slot_conflict(
                                dirs,
                                &home,
                                legacy_dir,
                                number,
                                older_need.workspace(),
                                step,
                            )?
                        {
                            reserved = true;
                            break;
                        }
                    }
                    if reserved {
                        yielded = true;
                        continue;
                    }
                    let conflict = loop {
                        if count == 1 {
                            break None;
                        }
                        let mask = stuck_lanes
                            .iter()
                            .fold(0u8, |mask, stuck| mask | (1 << (stuck.number - 1)));
                        match scan_numbered_other_slots(
                            dirs, &home, legacy_dir, number, workspace, step, mask,
                        )? {
                            NumberedSlotScan::Clear => break None,
                            NumberedSlotScan::Conflict(holder) => break Some(holder),
                            NumberedSlotScan::Stuck(stuck) => {
                                record_slot_skip(journal, step, attempt, stuck.number)?;
                                let aliases =
                                    aliases_stuck_workspace(&home, number, workspace, &stuck);
                                stuck_lanes.push(stuck);
                                if aliases {
                                    continue 'lanes;
                                }
                            }
                        }
                    };
                    if let Some(holder) = conflict {
                        if holder.is_some() {
                            observed = holder;
                        }
                        if matches!(workspace, CheckWorkspace::PerSlot(_)) {
                            continue;
                        }
                        break;
                    }
                    let mut owner = owner.clone();
                    if let Some(domain) = domain {
                        domain.stamp_owner(&mut owner);
                    }
                    if number > 1 && matches!(workspace, CheckWorkspace::PerSlot(_)) {
                        owner["workspaceSlot"] = json!(number);
                    }
                    let mut slot = Self {
                        files: Vec::new(),
                        owner,
                        damaged_receipt: false,
                        descendant_dir: None,
                        wildcard_slot_one: false,
                        workspace_home: home.clone(),
                    };
                    let mut recover = Vec::new();
                    for files in candidate {
                        let previous = match read_slot_receipt(&files.files().receipt) {
                            SlotReceipt::Owner(value) => value,
                            SlotReceipt::Damaged => {
                                slot.damaged_receipt = true;
                                Value::Null
                            }
                            SlotReceipt::Missing => Value::Null,
                        };
                        recover.push((files, previous));
                    }
                    let mut descendants = Vec::new();
                    let inspection = recover.iter().find_map(|(_, previous)| {
                        inspect_descendants(previous, &mut descendants).err()
                    });
                    if let Some(error) = inspection {
                        match error {
                            DescendantInspectionError::Busy(busy_dir) if count > 1 => {
                                let owners =
                                    recover.iter().map(|(_, owner)| owner.clone()).collect();
                                drop(descendants);
                                drop(recover);
                                record_slot_skip(journal, step, attempt, number)?;
                                stuck_lanes.push(StuckLane {
                                    number,
                                    busy_dir,
                                    owners,
                                });
                                continue 'lanes;
                            }
                            error => return Err(error.into_gateway_error()),
                        }
                    }
                    reclaim_descendant_dirs(&recover, descendants, step, |child, step| {
                        settle_process(child, step).map(|_| ())
                    })?;
                    for (files, _) in recover {
                        slot.publish_held_acquired(files)?;
                    }
                    if let (Some(queue), Some(ticket)) = (&queue, ticket.take()) {
                        queue.retire(ticket);
                    }
                    drop(gates);
                    let mut event =
                        json!({ "kind": "check slot acquired", "step": step, "attempt": attempt });
                    if number > 1 {
                        event["slot"] = json!(number);
                    }
                    journal.append(event)?;
                    return Ok(slot);
                }
                if !stuck_lanes.is_empty()
                    && candidates.iter().all(|&number| {
                        stuck_lanes.iter().any(|stuck| {
                            stuck.number == number
                                || aliases_stuck_workspace(&home, number, workspace, stuck)
                        })
                    })
                {
                    return Err(descendant_busy_error(&stuck_lanes[0].busy_dir));
                }
            }
            drop(gates);
            drop(admission);
            if !waiting {
                let holder = if blocked || yielded {
                    None
                } else {
                    observed.as_ref()
                };
                record_slot_wait(journal, step, attempt, holder)?;
                waiting = true;
            }
            #[cfg(test)]
            lock_lifetime_tests::before_retry(blocked, yielded);
            pause(100);
        }
    }

    #[cfg(test)]
    pub(super) fn acquire_open(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        opened: Vec<SlotFiles>,
    ) -> Result<Self> {
        let repo = journal
            .read_value("run.json")
            .and_then(|run| repo_slug(run["repo"].as_str()?).ok());
        Self::acquire_open_mode(home, journal, step, attempt, opened, false, repo.as_deref())
    }

    pub(super) fn acquire_open_mode(
        home: &Path,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        opened: Vec<SlotFiles>,
        nested: bool,
        repo: Option<&str>,
    ) -> Result<Self> {
        let home = std::path::absolute(home)?;
        let dirs: Vec<PathBuf> = opened
            .iter()
            .filter_map(|files| files.receipt.parent().map(Path::to_path_buf))
            .collect();
        let mut first = Some(opened);
        let mut contended = false;
        let mut waiting = false;
        let mut damaged_receipt = false;
        loop {
            let opened = match first.take() {
                Some(files) => files,
                None => dirs
                    .iter()
                    .map(|dir| open_slot_in(dir))
                    .collect::<io::Result<Vec<_>>>()?,
            };
            // A descendant shares its ancestor's home, but must not wait for that ancestor's legacy lock.
            let legacy = if nested {
                None
            } else {
                let legacy = open_slot_in(&home.join("locks"))?;
                (!opened.iter().any(|files| files.receipt == legacy.receipt)).then_some(legacy)
            };
            let locks = opened
                .into_iter()
                .map(|files| (files, None))
                .chain(legacy.map(|files| (files, Some(home.as_path()))));
            let mut take = |lock: &File,
                            receipt: &Path,
                            legacy_home: Option<&Path>,
                            journal: &mut Journal|
             -> Result<()> {
                loop {
                    match lock.try_lock() {
                        Ok(()) => return Ok(()),
                        Err(TryLockError::Error(error)) => return Err(error.into()),
                        Err(TryLockError::WouldBlock) => {
                            contended = true;
                            if !waiting {
                                match read_slot_receipt(receipt) {
                                    SlotReceipt::Owner(mut owner) if is_current_holder(&owner) => {
                                        if let Some(home) =
                                            legacy_home.filter(|_| owner["home"].is_null())
                                        {
                                            owner["home"] = json!(home.display().to_string());
                                        }
                                        record_slot_wait(journal, step, attempt, Some(&owner))?;
                                        waiting = true;
                                    }
                                    SlotReceipt::Damaged => {
                                        record_slot_wait(journal, step, attempt, None)?;
                                        waiting = true;
                                    }
                                    SlotReceipt::Owner(_) | SlotReceipt::Missing => {}
                                }
                            }
                            pause(100);
                        }
                    }
                }
            };
            let pid = std::process::id();
            let owner = json!({ "runId": journal.dir.file_name().and_then(|n| n.to_str()),
            "home": home.display().to_string(), "repoSlug": repo, "step": step,
            "pid": pid, "start": process_start(pid), "child": null });
            let mut slot = Self {
                files: Vec::new(),
                owner,
                damaged_receipt,
                descendant_dir: None,
                wildcard_slot_one: repo.is_none(),
                workspace_home: home.clone(),
            };
            let mut recover = Vec::new();
            // The home-local lock comes last. Name this run while it waits, keeping any unsettled child recoverable.
            for (files, legacy_home) in locks {
                take(&files.lock, &files.receipt, legacy_home, journal)?;
                let previous = match read_slot_receipt(&files.receipt) {
                    SlotReceipt::Owner(owner) => owner,
                    SlotReceipt::Missing => Value::Null,
                    SlotReceipt::Damaged => {
                        slot.damaged_receipt = true;
                        Value::Null
                    }
                };
                if previous["child"].is_null() && previous["descendantSlot"].is_null() {
                    slot.publish_acquired(files)?;
                } else {
                    recover.push((files, previous));
                }
            }
            // Inspect every descendant before settling any process, including the outer child.
            let mut descendants = Vec::new();
            for (_, previous) in &recover {
                collect_descendant_dirs(previous, &mut descendants)?;
            }
            reclaim_descendant_dirs(&recover, descendants, step, |child, step| {
                settle_process(child, step).map(|_| ())
            })?;
            for (files, _) in recover {
                slot.publish_acquired(files)?;
            }
            let mut gates = Vec::new();
            let mut gate_busy = false;
            for dir in &dirs {
                let lock = match OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(dir.join("check-slot-repository.lock"))
                {
                    Ok(lock) => lock,
                    Err(error) if error.kind() == ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                match lock.try_lock() {
                    Ok(()) => gates.push(lock),
                    Err(TryLockError::WouldBlock) => {
                        gate_busy = true;
                        break;
                    }
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                }
            }
            let conflict = if !gate_busy && !gates.is_empty() {
                scan_other_slots(
                    &dirs,
                    &home,
                    None,
                    1,
                    CheckWorkspace::Shared(slot.owner["repoSlug"].as_str()),
                    step,
                )?
            } else {
                None
            };
            if gate_busy || conflict.is_some() {
                damaged_receipt = slot.damaged_receipt;
                drop(gates);
                drop(slot);
                if !waiting {
                    record_slot_wait(
                        journal,
                        step,
                        attempt,
                        conflict.as_ref().and_then(Option::as_ref),
                    )?;
                    waiting = true;
                }
                pause(100);
                continue;
            }
            drop(gates);
            // A previous holder can finish before its receipt is observed.
            if contended && !waiting {
                record_slot_wait(journal, step, attempt, None)?;
            }
            journal.append(
                json!({ "kind": "check slot acquired", "step": step, "attempt": attempt }),
            )?;
            return Ok(slot);
        }
    }

    pub fn record(
        &mut self,
        journal: &mut Journal,
        step: &str,
        attempt: u32,
        phase: Phase,
        pid: u32,
        job: Option<&str>,
    ) -> Result<()> {
        let event = json!({ "step": step, "attempt": attempt, "pid": pid });
        match phase {
            Phase::Started => self.record_start(journal, event, pid, job),
            Phase::Ended => self.record_end(journal, event),
        }
    }

    pub(super) fn set_repository(&self, paths: &ProjectPaths) -> Result<()> {
        let repo = paths
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .expect("repository slug");
        if match self.owner["repoSlug"].as_str() {
            Some(known) => known != repo,
            None => !self.wildcard_slot_one,
        } {
            return fail("The check workspace does not match the admitted repository.");
        }
        Ok(())
    }

    pub(super) fn descendant_dir(&mut self, root: &Path) -> Result<&Path> {
        if self.descendant_dir.is_none() {
            fs::create_dir_all(root)?;
            loop {
                let name = format!(".nested-slot-{:032x}", rand::random::<u128>());
                let path = root.join(&name);
                if path.try_exists()? {
                    continue;
                }
                // Record the name before creation, so a cut at any later point is recoverable.
                self.owner["descendantSlot"] = json!(name);
                self.publish_owner()?;
                match fs::create_dir(&path) {
                    Ok(()) => {
                        self.descendant_dir = Some(path);
                        break;
                    }
                    Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                        self.owner["descendantSlot"] = Value::Null;
                        self.publish_owner()?;
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        Ok(self.descendant_dir.as_deref().expect("descendant slot"))
    }

    pub(super) fn remove_descendant_dir(&mut self) -> bool {
        if self.owner["child"].is_null() {
            if let Some(path) = &self.descendant_dir {
                if clear_export(path).is_err() {
                    return false;
                }
                self.descendant_dir = None;
            }
            true
        } else {
            false
        }
    }

    pub(super) fn record_start(
        &mut self,
        journal: &mut Journal,
        mut event: Value,
        pid: u32,
        job: Option<&str>,
    ) -> Result<()> {
        let start = process_start(pid).ok_or_else(|| {
            GatewayError(format!(
                "Cannot identify check process {pid} before opening its gate."
            ))
        })?;
        event["kind"] = json!("check started");
        event["pid"] = json!(pid);
        event["start"] = json!(start);
        event["job"] = json!(job);
        // The gate is still closed. Publish the identity before telling the child to run.
        self.owner["child"] =
            json!({ "pid": pid, "start": start, "step": event["step"], "job": job });
        self.publish_owner()?;
        journal.append(event)
    }

    pub(super) fn record_end(&mut self, journal: &mut Journal, mut event: Value) -> Result<()> {
        event["kind"] = json!("check ended");
        journal.append(event)?;
        self.clear_child()
    }

    pub(super) fn clear_child(&mut self) -> Result<()> {
        if !self.owner["child"].is_null() {
            self.owner["child"] = Value::Null;
            self.publish_owner()?;
        }
        Ok(())
    }

    pub(super) fn publish_owner(&self) -> Result<()> {
        for files in self.files.iter().rev() {
            write_json_atomic(&files.receipt, &self.owner)?;
        }
        Ok(())
    }

    pub(super) fn annotate_damage(&self, evidence: &mut [Value]) {
        const DIAGNOSTIC: &str = "a damaged check slot receipt was replaced";
        if self.damaged_receipt {
            if let Some(first) = evidence.first_mut() {
                let note = first["note"].as_str().unwrap_or_default();
                if !note.lines().any(|line| line == DIAGNOSTIC) {
                    let separator = if note.is_empty() { "" } else { "\n" };
                    first["note"] = json!(format!("{note}{separator}{DIAGNOSTIC}"));
                }
            }
        }
    }

    pub(super) fn publish_acquired(&mut self, files: SlotFiles) -> Result<()> {
        self.publish_held_acquired(HeldSlotFiles::new(files))
    }

    fn publish_held_acquired(&mut self, files: HeldSlotFiles) -> Result<()> {
        // Drop only removes receipts this guard published.
        write_json_atomic(&files.files().receipt, &self.owner)?;
        self.files.push(files.into_files());
        Ok(())
    }

    pub(super) fn release_and_sweep(&mut self, journal: &mut Journal, paths: &ProjectPaths) {
        self.release_and_sweep_selected(journal, paths, None);
    }

    pub(super) fn release_and_sweep_selected(
        &mut self,
        journal: &mut Journal,
        paths: &ProjectPaths,
        selection: Option<(&[PathBuf], bool)>,
    ) {
        self.release_and_sweep_with(journal, paths, selection, true, |home, limit| {
            Self::maintain_extra_lanes_for_process(home, || limit)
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
            |home, limit| {
                Self::maintain_extra_lanes_in(
                    home,
                    selected_slot_dirs,
                    nested,
                    per_slot_enabled,
                    || limit,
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
        retain: impl FnOnce(&Path, u64) -> Vec<String>,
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
            Some((dirs, false)) => with_idle_slot_in_mode(&home, dirs, fail_closed, work),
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
            let _ = retain(&home, limit);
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
        )
    }

    pub(crate) fn maintain_extra_lanes_in(
        home: &Path,
        selected_slot_dirs: &[PathBuf],
        nested: bool,
        per_slot_enabled: bool,
        cache_limit_bytes: impl FnOnce() -> u64,
    ) -> Vec<String> {
        Self::maintain_extra_lanes(
            home,
            nested,
            per_slot_enabled,
            || Ok(selected_slot_dirs.to_vec()),
            cache_limit_bytes,
        )
    }

    fn maintain_extra_lanes(
        home: &Path,
        nested: bool,
        per_slot_enabled: bool,
        select: impl FnOnce() -> Result<Vec<PathBuf>>,
        cache_limit_bytes: impl FnOnce() -> u64,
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
        match Self::retain_extra_lanes_in(home, &selected, cache_limit_bytes(), SystemTime::now()) {
            Ok(Some(issues)) => issues,
            Ok(None) => Vec::new(),
            Err(error) => vec![format!("{}: {error}", home.display())],
        }
    }
}

// With exclusive admission held, a receipt can survive interrupted cleanup of its lock.
fn inspect_descendant_slot(
    dir: &Path,
    number: usize,
) -> std::result::Result<(Option<File>, SlotReceipt), DescendantInspectionError> {
    let (lock_name, receipt_name) = slot_names(number);
    let lock = match fs::symlink_metadata(dir.join(lock_name)) {
        Ok(meta) if ordinary_file(&meta) => existing_slot_in(dir, number)?.map(|files| files.lock),
        Ok(_) => return Ok((None, SlotReceipt::Damaged)),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Some(file) = &lock {
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(DescendantInspectionError::Busy(dir.to_path_buf()));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
    }
    let receipt_path = dir.join(receipt_name);
    let receipt = match fs::symlink_metadata(&receipt_path) {
        Ok(meta) if ordinary_file(&meta) => read_slot_receipt(&receipt_path),
        _ => SlotReceipt::Damaged,
    };
    Ok((lock, receipt))
}

// Every generation is a sibling under the original holder's check root.
// Keep the locks and receipts until all reachable chains have been inspected.
pub(super) fn collect_descendant_dirs(owner: &Value, held: &mut HeldDescendants) -> Result<()> {
    inspect_descendants(owner, held).map_err(DescendantInspectionError::into_gateway_error)
}

pub(super) fn inspect_descendants(
    owner: &Value,
    held: &mut HeldDescendants,
) -> std::result::Result<(), DescendantInspectionError> {
    if owner["descendantSlot"].is_null() {
        return Ok(());
    }
    let Some(home) = owner["home"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
    else {
        return Ok(());
    };
    let root = match fs::canonicalize(home.join(CHECKS_DIR)) {
        Ok(root) => root,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    fn visit(
        owner: &Value,
        home: &Path,
        root: &Path,
        depth: usize,
        held: &mut HeldDescendants,
    ) -> std::result::Result<(), DescendantInspectionError> {
        if depth >= 256 || owner["home"].as_str().map(Path::new) != Some(home) {
            return Ok(());
        }
        let name = owner["descendantSlot"].as_str().unwrap_or("");
        if !name.strip_prefix(".nested-slot-").is_some_and(|nonce| {
            nonce.len() == 32 && nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
        }) {
            return Ok(());
        }
        let path = root.join(name);
        if held.iter().any(|(visited, _, _)| *visited == path) {
            return Ok(());
        }
        match fs::symlink_metadata(&path) {
            Ok(meta) if ordinary_directory(&meta) => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        }
        let admission_path = path.join("check-slot-admission.lock");
        match fs::symlink_metadata(&admission_path) {
            Ok(meta) if !ordinary_file(&meta) => return Ok(()),
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let admission = gate(&path, "check-slot-admission.lock")?;
        match admission.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(DescendantInspectionError::Busy(path));
            }
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        held.push((path.clone(), Some(admission), None));
        let mut next = Vec::new();
        for number in 1..=8 {
            let (lock, receipt) = inspect_descendant_slot(&path, number)?;
            let mut child = None;
            if let SlotReceipt::Owner(value) = receipt {
                let recorded = &value["child"];
                if recorded.is_null()
                    || (recorded["pid"]
                        .as_u64()
                        .is_some_and(|pid| pid > 0 && pid <= u32::MAX as u64)
                        && recorded["start"]
                            .as_str()
                            .is_some_and(|start| !start.is_empty()))
                {
                    if !recorded.is_null() {
                        child = Some(recorded.clone());
                    }
                    next.push(value);
                }
            }
            if lock.is_some() || child.is_some() {
                held.push((path.clone(), lock, child));
            }
        }
        for value in next {
            visit(&value, home, root, depth + 1, held)?;
        }
        Ok(())
    }
    visit(owner, home, &root, 0, held)
}

pub(super) fn reclaim_descendant_dirs<T>(
    recover: &[(T, Value)],
    mut held: HeldDescendants,
    step: &str,
    mut settle: impl FnMut(&Value, &str) -> Result<()>,
) -> Result<()> {
    // Settle every child before releasing any descendant lock or removing a directory.
    // A prior engine may have mirrored one child to several outer receipts.
    let mut settled_children = Vec::new();
    for (_, previous) in recover {
        let child = &previous["child"];
        if !child.is_null() && !settled_children.contains(child) {
            settle(child, child["step"].as_str().unwrap_or(step))?;
            settled_children.push(child.clone());
        }
    }
    for (_, _, child) in &held {
        if let Some(child) = child {
            if !settled_children.contains(child) {
                settle(child, child["step"].as_str().unwrap_or("?"))?;
                settled_children.push(child.clone());
            }
        }
    }
    // Windows cannot remove an open lock file. Keep all ancestor locks until their descendants are gone.
    while let Some((path, lock, _)) = held.pop() {
        drop(lock);
        if !held.iter().any(|(remaining, _, _)| *remaining == path) {
            clear_export(&path)?;
        }
    }
    Ok(())
}

fn record_slot_skip(journal: &mut Journal, step: &str, attempt: u32, number: usize) -> Result<()> {
    journal.append(
        json!({ "kind": "check slot skipped", "step": step, "attempt": attempt,
        "slot": number, "reason": "descendant in use" }),
    )
}

pub(super) fn record_slot_wait(
    journal: &mut Journal,
    step: &str,
    attempt: u32,
    owner: Option<&Value>,
) -> Result<()> {
    // Status displays kind and step. Keep the actual step separately.
    let holder = owner.and_then(|owner| owner["runId"].as_str());
    let holder_home = owner.and_then(|owner| owner["home"].as_str());
    let display = holder.map_or_else(
        || step.to_string(),
        |holder| format!("{step} (held by {holder})"),
    );
    journal.append(
        json!({ "kind": "waiting for the check slot", "step": display,
        "checkStep": step, "attempt": attempt, "holder": holder, "holderHome": holder_home }),
    )
}

pub(super) fn is_current_holder(owner: &Value) -> bool {
    journal::live_pid(owner).is_some()
}

pub(super) fn ordinary_file(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    meta.is_file()
}
