use super::*;
use crate::checks::slot_workspaces::usable_slug;
use crate::checks::workspace::ensure_ordinary_dirs;

pub(super) struct Queue {
    dir: PathBuf,
    selected_namespace: bool,
}

pub(super) struct Ticket {
    number: u64,
    lock: File,
}

pub(super) struct Need {
    lanes: u8,
    per_slot: bool,
    repo: Option<String>,
    waiter: Option<(PathBuf, String)>,
}

impl Need {
    pub(super) fn new(workspace: CheckWorkspace<'_>, lanes: u8) -> Self {
        Self {
            lanes,
            per_slot: matches!(workspace, CheckWorkspace::PerSlot(_)),
            repo: workspace.repo().map(str::to_string),
            waiter: None,
        }
    }

    pub(super) fn allows(&self, number: usize) -> bool {
        (1..=8).contains(&number) && self.lanes & (1 << (number - 1)) != 0
    }

    pub(super) fn workspace(&self) -> CheckWorkspace<'_> {
        if self.per_slot {
            CheckWorkspace::PerSlot(self.repo.as_deref().expect("validated repository"))
        } else {
            CheckWorkspace::Shared(self.repo.as_deref())
        }
    }

    fn read(path: &Path, selected_namespace: bool) -> Result<Self> {
        require_ordinary(path)?;
        let value: Value = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| GatewayError("Invalid check slot queue need.".into()))?;
        let lanes = value["lanes"]
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .filter(|n| *n != 0)
            .ok_or_else(|| GatewayError("Invalid check slot queue lanes.".into()))?;
        let per_slot = value["perSlot"]
            .as_bool()
            .ok_or_else(|| GatewayError("Invalid check slot queue mode.".into()))?;
        let repo = match value.get("repoSlug") {
            Some(Value::Null) => None,
            Some(Value::String(repo)) => Some(repo.clone()),
            _ => return fail("Invalid check slot queue repository."),
        };
        if per_slot && !repo.as_deref().is_some_and(usable_slug) {
            return fail("Invalid check slot queue repository.");
        }
        let waiter = if selected_namespace
            && (value.get("waiterHome").is_some() || value.get("waiterRunId").is_some())
        {
            let home = value["waiterHome"]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid check slot queue waiter.".into()))?;
            let run_id = value["waiterRunId"]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid check slot queue waiter.".into()))?;
            Some(Self::validated_waiter(Path::new(home), run_id)?)
        } else {
            None
        };
        Ok(Self {
            lanes,
            per_slot,
            repo,
            waiter,
        })
    }

    fn value(&self) -> Value {
        let mut value =
            json!({ "lanes": self.lanes, "perSlot": self.per_slot, "repoSlug": self.repo });
        if let Some((home, run_id)) = &self.waiter {
            value["waiterHome"] = json!(home.to_str());
            value["waiterRunId"] = json!(run_id);
        }
        value
    }
}

impl Queue {
    pub(super) fn for_dirs(dirs: &[PathBuf], legacy_dir: Option<&Path>) -> Option<Self> {
        let mut sorted: Vec<_> = dirs.iter().map(PathBuf::as_path).collect();
        sorted.sort_unstable();
        sorted.dedup();
        let anchor = *sorted.first()?;
        let extra = legacy_dir.filter(|legacy| !sorted.contains(legacy));
        Some(Self {
            dir: anchor.join(format!(
                "check-slot-queue-v1-{}",
                domain_key(&sorted, extra)
            )),
            selected_namespace: false,
        })
    }

    pub(super) fn older(&self, ticket: &mut Option<Ticket>, need: &Need) -> Result<Vec<Need>> {
        let anchor = self.dir.parent().expect("queue has an anchor");
        ensure_ordinary_dirs(anchor, &self.dir)?;
        let entries = self.entries()?;
        let last = self.last_ticket()?;
        if entries.iter().any(|(number, _)| Some(*number) > last) {
            return fail("Invalid check slot queue counter.");
        }
        if let Some(current) = ticket.as_ref() {
            if !entries.iter().any(|(number, _)| *number == current.number) {
                return fail("The check slot queue marker disappeared.");
            }
        } else {
            let number = last
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| GatewayError("Check slot queue counter overflow.".into()))?;
            write_json_atomic(&self.dir.join("last-ticket.json"), &json!(number))?;
            *ticket = Some(self.register(number, need)?);
        }
        let current = ticket.as_ref().expect("ticket registered").number;
        let mut older = Vec::new();
        for (number, path) in entries {
            if number == current {
                continue;
            }
            require_ordinary(&path)?;
            let file = OpenOptions::new().read(true).write(true).open(&path)?;
            match file.try_lock() {
                Ok(()) => {
                    #[cfg(unix)]
                    file.unlock()?;
                    drop(file);
                    self.remove_unlocked(&path)?;
                }
                Err(TryLockError::WouldBlock) => {
                    if number < current {
                        older.push(Need::read(
                            &path.with_extension("json"),
                            self.selected_namespace,
                        )?);
                    }
                }
                Err(TryLockError::Error(error)) => return Err(error.into()),
            }
        }
        Ok(older)
    }

    pub(super) fn retire(&self, ticket: Ticket) {
        let path = self.dir.join(format!("ticket-{:020}.lock", ticket.number));
        drop(ticket);
        let _ = self.remove_unlocked(&path);
    }

    fn entries(&self) -> Result<Vec<(u64, PathBuf)>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some(number) = name
                .strip_prefix("ticket-")
                .and_then(|name| name.strip_suffix(".lock"))
                .and_then(|number| number.parse::<u64>().ok())
                .filter(|number| *number > 0 && name == format!("ticket-{number:020}.lock"))
            else {
                continue;
            };
            let path = entry.path();
            require_ordinary(&path)?;
            entries.push((number, path));
        }
        entries.sort_unstable_by_key(|(number, _)| *number);
        Ok(entries)
    }

    fn last_ticket(&self) -> Result<Option<u64>> {
        let path = self.dir.join("last-ticket.json");
        match fs::symlink_metadata(&path) {
            Ok(meta) if ordinary_file(&meta) => {}
            Ok(_) => return fail("Nonordinary check slot queue counter."),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let number: u64 = serde_json::from_slice(&fs::read(path)?)
            .map_err(|_| GatewayError("Invalid check slot queue counter.".into()))?;
        if number == 0 {
            return fail("Invalid check slot queue counter.");
        }
        Ok(Some(number))
    }

    fn register(&self, number: u64, need: &Need) -> Result<Ticket> {
        let path = self.dir.join(format!("ticket-{number:020}.lock"));
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return fail("Cannot lock check slot queue marker."),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let ticket = Ticket { number, lock };
        let sidecar = path.with_extension("json");
        match fs::symlink_metadata(&sidecar) {
            Ok(meta) if ordinary_file(&meta) => {}
            Ok(_) => return fail("Nonordinary check slot queue need."),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        write_json_atomic(&sidecar, &need.value())?;
        Ok(ticket)
    }

    fn remove_unlocked(&self, path: &Path) -> Result<()> {
        for path in [path.with_extension("json"), path.to_path_buf()] {
            match fs::symlink_metadata(&path) {
                Ok(meta) if ordinary_file(&meta) => {}
                Ok(_) => return fail("Nonordinary check slot queue file."),
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            }
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(())
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = self.lock.unlock();
        #[cfg(not(unix))]
        let _ = &self.lock;
    }
}

fn require_ordinary(path: &Path) -> Result<()> {
    if !ordinary_file(&fs::symlink_metadata(path)?) {
        return fail("Nonordinary check slot queue file.");
    }
    Ok(())
}

fn domain_key(sorted_dirs: &[&Path], extra_legacy: Option<&Path>) -> String {
    fn encode(path: &Path, output: &mut String) {
        use std::fmt::Write as _;
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            for byte in path.as_os_str().as_bytes() {
                write!(output, "{byte:02x}").expect("writing to a string");
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            for unit in path.as_os_str().encode_wide() {
                write!(output, "{unit:04x}").expect("writing to a string");
            }
        }
    }
    let mut input = String::new();
    for dir in sorted_dirs {
        encode(dir, &mut input);
        input.push('\n');
    }
    input.push_str("legacy=");
    if let Some(legacy) = extra_legacy {
        encode(legacy, &mut input);
    }
    input.push('\n');
    sha256_hex(input)
}

impl Queue {
    pub(super) fn for_selection(dirs: &[PathBuf]) -> Option<Self> {
        let mut sorted: Vec<_> = dirs.iter().map(PathBuf::as_path).collect();
        sorted.sort_unstable();
        sorted.dedup();
        let anchor = *sorted.first()?;
        Some(Self {
            dir: anchor.join(format!(
                "check-slot-queue-v1-selection-{}",
                domain_key(&sorted, None)
            )),
            selected_namespace: true,
        })
    }
}

impl Need {
    fn validated_waiter(home: &Path, run_id: &str) -> Result<(PathBuf, String)> {
        let mut components = Path::new(run_id).components();
        if !home.is_absolute()
            || home.to_str().is_none()
            || !matches!(components.next(), Some(std::path::Component::Normal(value)) if value == std::ffi::OsStr::new(run_id))
            || components.next().is_some()
            || fs::canonicalize(home).ok().as_deref() != Some(home)
        {
            return fail("Invalid check slot queue waiter.");
        }
        Ok((home.to_path_buf(), run_id.to_owned()))
    }

    pub(super) fn with_waiter(mut self, home: &Path, run_id: &str) -> Result<Self> {
        self.waiter = Some(Self::validated_waiter(home, run_id)?);
        Ok(self)
    }

    pub(super) fn waiter(&self) -> Option<(&Path, &str)> {
        self.waiter
            .as_ref()
            .map(|(home, run_id)| (home.as_path(), run_id.as_str()))
    }
}
