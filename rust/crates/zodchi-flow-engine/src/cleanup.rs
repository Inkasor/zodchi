//! Reclaim run-owned scratch and retire records only after checking their on-disk references.

use crate::{
    boundary::Exit,
    checks,
    journal::{self, Journal},
    writer_guard,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata, OpenOptions, TryLockError},
    io::{self, ErrorKind, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime},
};
use zodchi_core::{
    config::{is_source_commit, user_home},
    job::has_unobserved_flow_responses,
    util::{fail, iso, now_ms, parse_iso_ms, sha256_hex, GatewayError, Result},
};

const WRITERS: &str = "flow-writers";
const BUILDS: &str = "dev-builds";
const PACKAGES: &str = "packages";
const LARGE: u64 = 100_000_000;
const DAY_MS: i128 = 86_400_000;
const USAGE: &str =
    "Usage: zodchi flow cleanup [--apply] [--journals] [--retention-days <n>] [--retention-hours <n>] [--claims]";

struct Options {
    apply: bool,
    journals: bool,
    claims: bool,
    retention_days: u16,
    retention_hours: u16,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            apply: false,
            journals: false,
            claims: false,
            retention_days: 14,
            retention_hours: 24,
        }
    }
}

impl Options {
    fn parse(args: &[String]) -> Result<Self> {
        let mut options = Self::default();
        let mut days_set = false;
        let mut hours_set = false;
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--apply" if !options.apply => options.apply = true,
                "--journals" if !options.journals => options.journals = true,
                "--claims" if !options.claims => options.claims = true,
                "--retention-days" if !days_set => {
                    options.retention_days = args
                        .next()
                        .and_then(|n| n.parse().ok())
                        .filter(|n| (1..=365).contains(n))
                        .ok_or_else(|| {
                            GatewayError("--retention-days needs an integer from 1 to 365.".into())
                        })?;
                    days_set = true;
                }
                "--retention-hours" if !hours_set => {
                    options.retention_hours = args
                        .next()
                        .and_then(|n| n.parse().ok())
                        .filter(|n| (1..=8760).contains(n))
                        .ok_or_else(|| {
                            GatewayError(
                                "--retention-hours needs an integer from 1 to 8760.".into(),
                            )
                        })?;
                    hours_set = true;
                }
                _ => return fail(format!("Unexpected argument {arg:?}.\n{USAGE}")),
            }
        }
        Ok(options)
    }
}

fn zodchi_home() -> Result<PathBuf> {
    // Use Config's home convention without loading account configuration for disk maintenance.
    let home = std::env::var_os("ZODCHI_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".zodchi"));
    Ok(std::path::absolute(home)?)
}

fn profile_packages() -> Result<PathBuf> {
    Ok(std::path::absolute(
        user_home().join(".zodchi").join(PACKAGES),
    )?)
}

pub fn cli(args: &[String]) -> Result<Exit> {
    if matches!(args, [flag] if flag == "--help" || flag == "-h") {
        return Ok(Exit {
            code: 0,
            result: json!({ "usage": USAGE }),
        });
    }
    let options = Options::parse(args)?;
    let home = trusted_root(zodchi_home()?);
    let profile_packages = profile_packages()?;
    let report = collect(
        &home,
        &trusted_root(std::env::temp_dir()),
        Some(&profile_packages),
        &options,
        checks::live_slot_owners,
    );
    Ok(Exit {
        code: if report.errors.is_empty() { 0 } else { 2 },
        result: report.json(options.apply),
    })
}

/// The home and the system temp folder are roots the owner chose; links inside them are still refused.
/// On macOS the temp folder sits under the /var link, so its own links are resolved first.
fn trusted_root(path: PathBuf) -> PathBuf {
    #[cfg(unix)]
    if let Ok(real) = fs::canonicalize(&path) {
        return real;
    }
    path
}

fn linked(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

/// Check the ancestors before looking at the leaf. symlink_metadata alone only checks the leaf.
pub(crate) fn checked(path: &Path) -> Result<Option<Metadata>> {
    let mut current = PathBuf::new();
    let mut leaf = None;
    for part in path.components() {
        if part == Component::ParentDir {
            return fail(format!(
                "Cleanup path contains a parent component: {}",
                path.display()
            ));
        }
        current.push(part);
        if !matches!(part, Component::Normal(_)) {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) if linked(&meta) => {
                return fail(format!(
                    "Cleanup path crosses a link or reparse point: {}",
                    current.display()
                ));
            }
            Ok(meta) => leaf = Some(meta),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return fail(format!("Cannot inspect {}: {error}", current.display())),
        }
    }
    Ok(leaf)
}

pub(crate) fn entries(path: &Path) -> Result<Vec<PathBuf>> {
    if checked(path)?.is_none() {
        return Ok(Vec::new());
    }
    let mut paths: Vec<_> = fs::read_dir(path)?
        .map(|entry| entry.map(|e| e.path()))
        .collect::<io::Result<_>>()?;
    paths.sort_unstable();
    Ok(paths)
}

/// A single metadata walk records size and candidates for both retention thresholds.
pub(crate) struct CacheScan {
    pub before: u64,
    files: Vec<(PathBuf, u64, SystemTime)>,
    /// Output folders with their entries and their last change before the sweep.
    dirs: Vec<(PathBuf, Vec<PathBuf>, SystemTime)>,
}

fn tracked_paths(root: &Path) -> Result<BTreeSet<PathBuf>> {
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

fn artifact_dir(relative: &Path) -> bool {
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
fn last_use(meta: &Metadata) -> Option<SystemTime> {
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
    fn eligible(&self, age: Duration) -> Result<(u64, bool)> {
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
        let cutoff = SystemTime::now()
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

fn read_json(path: &Path) -> Result<Option<Value>> {
    match checked(path)? {
        None => Ok(None),
        Some(meta) if meta.is_file() => {
            let text = fs::read_to_string(path)?;
            serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map(Some)
                .map_err(|e| GatewayError(format!("Cannot parse {}: {e}", path.display())))
        }
        Some(_) => fail(format!("Expected a regular file: {}", path.display())),
    }
}

fn size(path: &Path, meta: Metadata, excluded: Option<&Path>) -> io::Result<u64> {
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut bytes = 0u64;
    let mut dirs = vec![path.to_owned()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if excluded.is_some_and(|path| path == entry.path().as_path()) {
                continue;
            }
            let meta = entry.metadata()?;
            if linked(&meta) {
                continue;
            }
            if meta.is_dir() {
                dirs.push(entry.path());
            } else {
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    Ok(bytes)
}

fn open_lock(path: &Path) -> Result<File> {
    checked(path)?;
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path)?;
    if linked(&file.metadata()?) {
        return fail(format!("Cleanup lock crosses a link: {}", path.display()));
    }
    Ok(file)
}

pub(crate) fn lock_sources(home: &Path, shared: bool) -> Result<File> {
    let lock = open_lock(&journal::flows_dir(home).join(".sources.lock"))?;
    if shared {
        lock.lock_shared()?;
    } else {
        lock.lock()?;
    }
    Ok(lock)
}

/// A cancellation may need to signal the run lock's owner. Serialize those commands
/// separately, so one closer can never mistake another closer for the worker.
pub fn lock_shutdown(journal: &Journal) -> Result<Option<File>> {
    let lock = open_lock(&journal.file(".shutdown.lock"))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Writer,
    Candidate,
    CheckTemp,
    CheckStage,
    CheckCache,
    BuildCache,
    JournalTemp,
    WriterGuard,
    Journal,
    RetiredJournal,
    DevBuild,
    Claim,
    Pending,
}

impl Kind {
    fn is_external_scratch(self) -> bool {
        matches!(self, Self::Writer | Self::Candidate | Self::CheckTemp)
    }

    fn blocks_retirement_on_failure(self) -> bool {
        self.is_external_scratch() || self == Self::WriterGuard
    }

    fn name(self) -> &'static str {
        match self {
            Self::Writer => "writer-workspace",
            Self::Candidate => "candidate-workspace",
            Self::CheckTemp => "check-temp",
            Self::CheckStage => "check-stage",
            Self::CheckCache => "check-cache",
            Self::BuildCache => "build-cache",
            Self::JournalTemp => "journal-temp",
            Self::WriterGuard => "writer-guard-bin",
            Self::Journal => "journal",
            Self::RetiredJournal => "retired-journal",
            Self::DevBuild => "dev-build",
            Self::Claim => "claim",
            Self::Pending => "pending-application",
        }
    }
}

struct Item {
    path: PathBuf,
    kind: Kind,
    run: Option<String>,
    bytes: u64,
    reason: &'static str,
    removed: bool,
    moved_to: Option<PathBuf>,
}

impl Item {
    fn measure(
        path: PathBuf,
        kind: Kind,
        run: Option<&str>,
        reason: &'static str,
        excluded: Option<&Path>,
    ) -> Result<Option<Self>> {
        let Some(meta) = checked(&path)? else {
            return Ok(None);
        };
        let expected = match kind {
            Kind::Claim | Kind::Pending if !meta.is_file() => Some("regular file"),
            Kind::Claim | Kind::Pending => None,
            _ if !meta.is_dir() => Some("directory"),
            _ => None,
        };
        if let Some(expected) = expected {
            return fail(format!("Expected a {expected}: {}", path.display()));
        }
        let bytes = size(&path, meta, excluded)
            .map_err(|e| GatewayError(format!("Cannot measure {}: {e}", path.display())))?;
        Ok(Some(Self {
            path,
            kind,
            run: run.map(String::from),
            bytes,
            reason,
            removed: false,
            moved_to: None,
        }))
    }

    fn json(&self) -> Value {
        let mut value = json!({
            "path": self.path.display().to_string(), "kind": self.kind.name(),
            "sizeBytes": self.bytes, "reason": self.reason, "removed": self.removed,
        });
        if let Some(destination) = &self.moved_to {
            value["movedTo"] = json!(destination.display().to_string());
        }
        value
    }
}

#[derive(Default)]
struct Report {
    items: Vec<Item>,
    kept: Vec<Item>,
    errors: Vec<String>,
    freed: u64,
    incomplete_scratch: BTreeSet<String>,
    external_scan_failed: bool,
}

impl Report {
    fn scanned<T: Default>(&mut self, result: Result<T>) -> T {
        result.unwrap_or_else(|error| {
            self.errors.push(error.0);
            T::default()
        })
    }

    fn scanned_external<T: Default>(&mut self, result: Result<T>) -> T {
        // A failed directory listing can hide scratch for any run.
        self.external_scan_failed |= result.is_err();
        self.scanned(result)
    }

    fn record(&mut self, path: PathBuf, kind: Kind, run: Option<&str>, decision: Decision) {
        let (reason, remove) = match decision {
            Decision::Remove(reason) => (reason, true),
            Decision::Keep(reason) => (reason, false),
        };
        // A separately planned guard is removed before its enclosing journal.
        let excluded = self
            .items
            .last()
            .filter(|item| {
                remove
                    && kind == Kind::Journal
                    && item.kind == Kind::WriterGuard
                    && item.run.as_deref() == run
            })
            .map(|item| item.path.as_path());
        let item = match Item::measure(path, kind, run, reason, excluded) {
            Ok(Some(item)) => item,
            Ok(None) => return,
            Err(error) => {
                if remove && kind.is_external_scratch() {
                    self.incomplete_scratch
                        .insert(id_key(run.expect("run-owned scratch")));
                }
                self.errors.push(error.0);
                return;
            }
        };
        if remove {
            self.items.push(item);
        } else if kind == Kind::RetiredJournal
            || item.bytes > LARGE
            || matches!(reason, LIVE | SCRATCH_INCOMPLETE | AMBIGUOUS_HOME)
        {
            self.kept.push(item);
        }
    }

    fn record_writer_guard(&mut self, dir: &Path, id: &str, run: &Run, decision: Decision) {
        let Decision::Remove(reason) = decision else {
            return;
        };
        let path = dir.join(writer_guard::BIN);
        match writer_guard::Scratch::scan(&path, run.writer_blocked_tools.as_ref()) {
            Ok(Some(scratch)) => self.items.push(Item {
                path,
                kind: Kind::WriterGuard,
                run: Some(id.to_owned()),
                bytes: scratch.bytes,
                reason,
                removed: false,
                moved_to: None,
            }),
            Ok(None) => {}
            Err(error) => {
                self.incomplete_scratch.insert(id_key(id));
                self.errors.push(error.0);
            }
        }
    }

    fn record_removal(&mut self, index: usize, result: Result<()>, guard_bytes_freed: Option<u64>) {
        let item = &mut self.items[index];
        item.removed = result.is_ok();
        if let Some(bytes) = guard_bytes_freed {
            item.bytes = bytes;
            self.freed = self.freed.saturating_add(bytes);
        } else if item.removed && item.moved_to.is_none() {
            self.freed = self.freed.saturating_add(item.bytes);
        }
        if let Err(error) = result {
            if item.kind.blocks_retirement_on_failure() {
                self.incomplete_scratch
                    .insert(id_key(item.run.as_deref().expect("run-owned scratch")));
            }
            self.errors
                .push(format!("{}: {}", item.path.display(), error.0));
        }
    }

    fn json(&self, apply: bool) -> Value {
        json!({
            "apply": apply,
            "items": self.items.iter().map(Item::json).collect::<Vec<_>>(),
            "kept": self.kept.iter().map(Item::json).collect::<Vec<_>>(),
            "totalBytes": self.items.iter().map(|item| item.bytes).fold(0u64, u64::saturating_add),
            "bytesFreed": self.freed,
            "errors": self.errors,
        })
    }
}

#[derive(Clone, Copy)]
enum Decision {
    Keep(&'static str),
    Remove(&'static str),
}

const LIVE: &str = "run has a live worker or lock owner";
const SCRATCH_INCOMPLETE: &str = "some run scratch could not be checked or removed";
const AMBIGUOUS_HOME: &str = "owning journal home is unconfirmed for this package record";

#[derive(Default)]
struct Workers {
    active: bool,
    builds: BTreeSet<String>,
    unknown_build: bool,
}

fn build_on_path(path: &Path) -> Option<String> {
    let root = path.parent()?.parent()?;
    let commit = root.file_name()?.to_str()?;
    (is_source_commit(commit) && root.parent()?.file_name()? == BUILDS).then(|| commit.to_owned())
}

#[cfg(target_os = "linux")]
fn process_executable(pid: u32) -> Option<PathBuf> {
    fs::read_link(Path::new("/proc").join(pid.to_string()).join("exe")).ok()
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn process_executable(pid: u32) -> Option<PathBuf> {
    let output = std::process::Command::new("ps")
        .args(["-o", "comm=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| PathBuf::from(String::from_utf8_lossy(&output.stdout).trim()))
}

#[cfg(windows)]
fn process_executable(pid: u32) -> Option<PathBuf> {
    use std::{
        ffi::{c_void, OsString},
        os::windows::ffi::OsStringExt,
    };
    type Handle = *mut c_void;
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn QueryFullProcessImageNameW(
            handle: Handle,
            flags: u32,
            path: *mut u16,
            len: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }
    let handle = unsafe { OpenProcess(0x1000, 0, pid) }; // PROCESS_QUERY_LIMITED_INFORMATION
    if handle.is_null() {
        return None;
    }
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let success =
        unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len) } != 0;
    unsafe { CloseHandle(handle) };
    success.then(|| PathBuf::from(OsString::from_wide(&path[..len as usize])))
}

fn workers(dir: &Path, ignore_pid: Option<u32>, inspect_build: bool) -> Result<Workers> {
    let mut workers = Workers::default();
    let lock = checked(&dir.join("lock"))?;
    let mut pids = BTreeSet::new();
    for name in ["lock/owner.json", "worker.json"] {
        if let Some(owner) = read_json(&dir.join(name))? {
            if journal::owner_pid(&owner).is_none() {
                // An unrecognizable receipt cannot establish that its worker is gone.
                workers.active = true;
                workers.unknown_build = true;
            }
            let Some(pid) = journal::live_pid(&owner) else {
                continue;
            };
            if ignore_pid == Some(pid) {
                continue;
            }
            workers.active = true;
            if inspect_build && pids.insert(pid) {
                let executable = owner["executable"]
                    .as_str()
                    .or_else(|| owner["exe"].as_str())
                    .map(PathBuf::from)
                    .or_else(|| process_executable(pid));
                match executable.filter(|path| path.is_absolute()) {
                    Some(path) => workers.builds.extend(build_on_path(&path)),
                    None => workers.unknown_build = true,
                }
            }
        } else if name == "lock/owner.json"
            && lock.as_ref().is_some_and(|m| {
                m.modified()
                    .ok()
                    .and_then(|t| t.elapsed().ok())
                    .is_none_or(|age| age.as_secs() < 60)
            })
        {
            workers.active = true;
            workers.unknown_build = true;
        }
    }
    Ok(workers)
}

struct Run {
    finished: bool,
    unobserved_gateway: bool,
    finished_at: Option<i128>,
    approved: Option<bool>,
    applied: bool,
    awaiting_application: bool,
    workers: Workers,
    pin: Option<String>,
    sources: BTreeSet<String>,
    dependencies: BTreeSet<String>,
    writer_blocked_tools: Option<Value>,
}

fn run_state(
    journal: &Journal,
    run: &Value,
    ignore_pid: Option<u32>,
    inspect_build: bool,
) -> Result<Run> {
    let event_path = journal.file("events.jsonl");
    require_file(&event_path)?;
    let events = journal.snapshot()?;
    let result = read_json(&journal.file("result.json"))?;
    let end = journal::finished_event(&events, result.as_ref());
    let result = result.as_ref().unwrap_or(&Value::Null);
    let verdict = end.and_then(|event| event["verdict"].as_str());
    let approved = if result["approved"] == true
        || result["verdict"] == "approved"
        || verdict == Some("approved")
    {
        Some(true)
    } else {
        result["approved"]
            .as_bool()
            .or_else(|| verdict.map(|_| false))
    };
    let applied = journal::candidate_applied(&events).is_some_and(|r| r["status"] == "applied");
    let awaiting_application = !applied
        && (result["application"]["status"] == "pending"
            || (approved == Some(true)
                && (run["isolated"] == true || run["inputs"]["args"]["isolated"] == true)));
    let mut dependencies = BTreeSet::new();
    for key in ["previousReview", "verificationRun"] {
        dependencies.extend(
            run[key]
                .as_str()
                .filter(|id| journal::is_run_id(id))
                .map(id_key),
        );
    }
    for event in &events {
        let dependency = match event["kind"].as_str() {
            Some("child intent") => event["runId"].as_str(),
            Some("ops-repair") => event["child"].as_str(),
            _ => None,
        };
        dependencies.extend(dependency.filter(|id| journal::is_run_id(id)).map(id_key));
    }
    Ok(Run {
        finished: end.is_some(),
        unobserved_gateway: has_unobserved_flow_responses(&events),
        finished_at: end.and_then(|event| parse_iso_ms(event["at"].as_str()?)),
        approved,
        applied,
        awaiting_application,
        workers: workers(&journal.dir, ignore_pid, inspect_build)?,
        pin: run["buildCommit"].as_str().map(String::from),
        sources: journal::source_ids(run).map(id_key).collect(),
        dependencies,
        writer_blocked_tools: run["verificationPlan"].get("writerBlockedTools").cloned(),
    })
}

fn require_file(path: &Path) -> Result<()> {
    if checked(path)?.is_some_and(|meta| meta.is_file()) {
        Ok(())
    } else {
        fail(format!("Expected a regular file: {}", path.display()))
    }
}

fn open_run(home: &Path, id: &str) -> Result<(Journal, Value)> {
    require_file(&journal::flows_dir(home).join(id).join("run.json"))?;
    Journal::open(home, id)
}

fn id_key(id: &str) -> String {
    if cfg!(windows) {
        id.trim_end_matches('.').to_ascii_lowercase()
    } else {
        id.to_owned()
    }
}

#[derive(Default)]
struct Runs {
    by_id: BTreeMap<String, (String, Option<Run>)>,
    retired: Vec<PathBuf>,
    sources: BTreeSet<String>,
    dependencies: BTreeSet<String>,
    errors: Vec<String>,
}

impl Runs {
    fn load(home: &Path, inspect_build: bool) -> Result<Self> {
        let mut runs = Self::default();
        for entry in entries(&journal::flows_dir(home))? {
            if is_retired_journal(&entry) {
                match ordinary_dir(&entry) {
                    Ok(true) => runs.retired.push(entry),
                    Ok(false) => {}
                    Err(error) => runs
                        .errors
                        .push(format!("Cannot inspect {}: {error}", entry.display())),
                }
                continue;
            }
            let Some(id) = name(&entry).filter(|id| journal::is_run_id(id)) else {
                continue;
            };
            if fs::symlink_metadata(&entry).is_ok_and(|m| !linked(&m) && !m.is_dir()) {
                continue;
            }
            let run = match open_run(home, id)
                .and_then(|(journal, run)| run_state(&journal, &run, None, inspect_build))
            {
                Ok(run) => {
                    if !run.finished || run.workers.active {
                        runs.sources.extend(run.sources.iter().cloned());
                        runs.dependencies.extend(run.dependencies.iter().cloned());
                    }
                    Some(run)
                }
                Err(e) => {
                    runs.errors.push(e.0);
                    None
                }
            };
            runs.by_id.insert(id_key(id), (id.to_owned(), run));
        }
        Ok(runs)
    }

    fn get(&self, id: &str) -> Option<&Run> {
        self.by_id.get(&id_key(id))?.1.as_ref()
    }
}

fn name(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

fn run_decision(
    kind: Kind,
    id: &str,
    run: Option<&Run>,
    runs: &Runs,
    packages: &Packages,
    cutoff: i128,
    journals: bool,
) -> Decision {
    use Decision::{Keep, Remove};
    let Some(run) = run else {
        return Keep("run journal unavailable");
    };
    if run.workers.active {
        return Keep(LIVE);
    }
    if run.unobserved_gateway {
        return Keep("local gateway outcome has not been recorded");
    }
    if !run.finished {
        return Keep("run has not finished");
    }
    if matches!(
        kind,
        Kind::Writer | Kind::JournalTemp | Kind::CheckTemp | Kind::WriterGuard
    ) {
        return Remove("run finished");
    }
    if kind == Kind::Journal && !journals {
        return Keep("journal removal requires --journals");
    }
    let id = id_key(id);
    if runs.sources.contains(&id) {
        return Keep("sourceRun of an unfinished run");
    }
    if !runs.errors.is_empty() {
        return Keep("some run references could not be checked");
    }
    let expired = run.finished_at.is_some_and(|at| at < cutoff);
    if kind == Kind::Candidate {
        return if run.applied {
            Remove("candidate applied")
        } else if run.approved != Some(false) {
            Keep("candidate approval is pending application or could not be checked")
        } else if expired {
            Remove("unapproved candidate past retention")
        } else {
            Keep("unapproved candidate within retention")
        };
    }
    if packages.references.contains(&id) {
        Keep("referenced by a file under packages")
    } else if !packages.errors.is_empty() {
        Keep("some package references could not be checked")
    } else if runs.dependencies.contains(&id) {
        Keep("journal is needed by an unfinished workflow")
    } else if run.awaiting_application {
        Keep("approved candidate is awaiting application")
    } else if expired {
        Remove("unreferenced finished journal past retention")
    } else {
        Keep("journal within retention or finish time unavailable")
    }
}

fn check_temps(temp: &Path, owns_run: impl Fn(&str) -> bool) -> Result<Vec<(String, PathBuf)>> {
    let temp = std::path::absolute(temp)?;
    // macOS exposes its system temp directory through the system alias /var.
    // Translate just that alias so entries() still checks each component of the temp root.
    #[cfg(target_os = "macos")]
    let temp = match temp.strip_prefix("/var") {
        Ok(suffix)
            if fs::read_link("/var").is_ok_and(|target| {
                target == Path::new("private/var") || target == Path::new("/private/var")
            }) =>
        {
            Path::new("/private/var").join(suffix)
        }
        _ => temp,
    };
    Ok(entries(&temp)?
        .into_iter()
        .filter_map(|path| {
            let (head, nonce) = name(&path)?
                .strip_prefix("zodchi-flow-")?
                .rsplit_once('-')?;
            if nonce.len() != 8 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            // The tag can have hyphens, as can the id. Prefer the longest known run prefix.
            let id = head
                .rmatch_indices('-')
                .filter(|(i, _)| i + 1 < head.len())
                .map(|(i, _)| &head[..i])
                .find(|id| owns_run(id))?
                .to_owned();
            Some((id, path))
        })
        .collect())
}

fn check_stages(root: &Path) -> Result<Vec<PathBuf>> {
    let mut stages = Vec::new();
    for repo in entries(root)? {
        // Parked cache directories can survive a cut too, and may be needed by the next export.
        if name(&repo).is_none_or(|name| name.ends_with(".cache")) || !ordinary_dir(&repo)? {
            continue;
        }
        if checks::is_check_stage(&repo) {
            // Older versions staged directly under flow-checks without a repository slug.
            stages.push(repo);
            continue;
        }
        stages.extend(repo_check_stages(&repo)?);
    }
    Ok(stages)
}

fn repo_check_stages(repo: &Path) -> Result<Vec<PathBuf>> {
    let mut stages = Vec::new();
    for path in entries(repo)? {
        if checks::is_repo_check_stage(&path)? && ordinary_dir(&path)? {
            stages.push(path);
        }
    }
    Ok(stages)
}

fn ordinary_dir(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir() && !linked(&meta)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn check_stage_busy(root: &Path, stage: &Path, owners: &[Value]) -> Result<bool> {
    let repo = stage.parent().expect("stage parent");
    let matches_repo = |owner: &Value| {
        repo == root
            || owner["repoSlug"]
                .as_str()
                .is_none_or(|slug| name(repo) == Some(slug))
    };
    if owners.iter().any(matches_repo) {
        return Ok(true);
    }
    let locks = root
        .parent()
        .expect("check root within its home")
        .join("locks");
    let Some(legacy_owner) = read_json(&locks.join("check-slot.json"))?
        .filter(|owner| journal::live_pid(owner).is_some())
    else {
        return Ok(false);
    };
    if repo == root || legacy_owner["repoSlug"].is_string() {
        return Ok(matches_repo(&legacy_owner));
    }
    // Older receipts may only identify the process. Confirm it still holds the home-local lock.
    let lock_path = locks.join("check-slot.lock");
    if checked(&lock_path)?.is_none() {
        return Ok(false);
    }
    let lock = open_lock(&lock_path)?;
    match lock.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

fn collect_check_stages(
    home: &Path,
    report: &mut Report,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) {
    let root = home.join(checks::CHECKS_DIR);
    let stages = report.scanned(check_stages(&root));
    if stages.is_empty() {
        return;
    }
    // A writer records its repository before creating a fresh stage. Inspect the holder after listing paths.
    let Some(owners) = report.scanned(slot_owners().map(Some)) else {
        return;
    };
    for stage in stages {
        if report
            .items
            .iter()
            .any(|item| item.kind == Kind::CheckCache && stage.starts_with(&item.path))
        {
            continue;
        }
        if let Some(false) = report.scanned(check_stage_busy(&root, &stage, &owners).map(Some)) {
            report.record(
                stage,
                Kind::CheckStage,
                None,
                Decision::Remove("unpublished check export"),
            );
        }
    }
}

fn cache_decision(home: &Path, slug: &str, owners: &[Value]) -> Result<Decision> {
    let root = home.join(checks::CHECKS_DIR);
    let check = root.join(slug);
    let cache = home.join("flow-cache").join(slug);
    // Reuse the stage's repository matching and legacy slot checks.
    if check_stage_busy(&root, &check.join(".p-cache"), owners)? {
        return Ok(Decision::Keep("the repository holds the check slot"));
    }
    match read_json(&check.join("repository.json"))? {
        Some(record) => {
            let Some(path) = record["path"]
                .as_str()
                .map(Path::new)
                .filter(|path| path.is_absolute())
            else {
                return Ok(Decision::Keep("invalid repository record"));
            };
            if path.try_exists()? {
                Ok(Decision::Keep("repository still exists"))
            } else {
                Ok(Decision::Remove("repository no longer exists"))
            }
        }
        None => {
            for path in [&check, &cache] {
                if let Some(meta) = checked(path)? {
                    if !meta.is_dir()
                        || meta
                            .modified()?
                            .elapsed()
                            .map_or(true, |age| age.as_secs() < 30 * 86_400)
                    {
                        return Ok(Decision::Keep("cache was recently modified"));
                    }
                }
            }
            Ok(Decision::Remove("unrecorded cache unused for 30 days"))
        }
    }
}

fn collect_check_caches(
    home: &Path,
    report: &mut Report,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) {
    let root = home.join(checks::CHECKS_DIR);
    let cache_root = home.join("flow-cache");
    let mut slugs = BTreeSet::new();
    for path in report
        .scanned(entries(&root))
        .into_iter()
        .chain(report.scanned(entries(&cache_root)))
    {
        if !report.scanned(ordinary_dir(&path).map_err(Into::into)) {
            continue;
        }
        if let Some(slug) =
            name(&path).filter(|slug| !slug.starts_with('.') && !slug.ends_with(".cache"))
        {
            slugs.insert(slug.to_owned());
        }
    }
    let candidates: Vec<_> = slugs
        .into_iter()
        .filter(|slug| {
            matches!(
                report.scanned(cache_decision(home, slug, &[]).map(Some)),
                Some(Decision::Remove(_))
            )
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let Some(owners) = report.scanned(slot_owners().map(Some)) else {
        return;
    };
    for slug in candidates {
        let Some(decision) = report.scanned(cache_decision(home, &slug, &owners).map(Some)) else {
            continue;
        };
        // Remove the writer cache first, retaining the repository record for the second recheck.
        let writer = cache_root.join(&slug);
        let errors_before_writer = report.errors.len();
        if report.scanned(ordinary_dir(&writer).map_err(Into::into)) {
            report.record(writer, Kind::CheckCache, None, decision);
        }
        if matches!(decision, Decision::Remove(_)) && report.errors.len() != errors_before_writer {
            continue;
        }
        let check = root.join(&slug);
        if report.scanned(ordinary_dir(&check).map_err(Into::into)) {
            report.record(check, Kind::CheckCache, None, decision);
        }
    }
}

#[derive(Default)]
struct Packages {
    references: BTreeSet<String>,
    claim_items: Vec<(PathBuf, Kind, Decision)>,
    errors: Vec<String>,
}

enum ArchiveScope {
    Local,
    Shared { allow_legacy: bool },
}

struct PackageRoot {
    path: PathBuf,
    scope: ArchiveScope,
}

impl PackageRoot {
    fn for_home(home: &Path, profile_packages: Option<&Path>) -> Result<Vec<Self>> {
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

fn home_key(home: &Path) -> Result<String> {
    let home = std::path::absolute(home)?;
    checked(&home)?;
    Ok(sha256_hex(
        fs::canonicalize(home)?.as_os_str().as_encoded_bytes(),
    ))
}

fn package_home_markers(packages: &Path, id: &str) -> PathBuf {
    packages
        .with_file_name("package-journal-homes")
        .join(id_key(id))
}

fn record_package_home(home: &Path, packages: &Path, id: &str) -> Result<()> {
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

fn package_ids(value: &Value) -> impl Iterator<Item = &str> {
    [&value["run"], &value["runId"]]
        .into_iter()
        .filter_map(Value::as_str)
        .filter(|id| !id.is_empty())
}

fn package_decision(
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
    fn scan(home: &Path, profile_packages: Option<&Path>, journals: bool, claims: bool) -> Self {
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

    fn read(&mut self, home: &Path, root: &PackageRoot, references: bool, claims: bool) {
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

struct Builds {
    paths: Vec<PathBuf>,
    current: Option<String>,
    previous: Option<String>,
    live: BTreeSet<String>,
    pinned: BTreeSet<String>,
    unknown_worker: bool,
    selection_error: Option<String>,
}

impl Builds {
    fn load(home: &Path, runs: &Runs) -> Result<Self> {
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

    fn decision(&self, commit: &str) -> Decision {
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

fn is_retired_journal(path: &Path) -> bool {
    name(path).is_some_and(|name| name.starts_with(".cleanup-"))
}

enum RetiredJournal {
    Identified(String),
    Unidentified,
    Empty,
}

fn retired_journal(path: &Path) -> Result<RetiredJournal> {
    // New retirement directories retain the original journal ID even after partial deletion.
    if let Some((_, id)) = name(path).and_then(|name| name.split_once("--")) {
        if journal::is_run_id(id) {
            return Ok(RetiredJournal::Identified(id_key(id)));
        }
    }
    for file in ["journal/run.json", "journal/result.json"] {
        let Some(record) = read_json(&path.join(file))? else {
            continue;
        };
        if let Some(id) = record["runId"].as_str().filter(|id| journal::is_run_id(id)) {
            return Ok(RetiredJournal::Identified(id_key(id)));
        }
    }
    // An interrupted legacy retirement can lose its identity before the rest of its files are deleted.
    Ok(if entries(path)?.is_empty() {
        RetiredJournal::Empty
    } else {
        RetiredJournal::Unidentified
    })
}

fn retired_journal_exists(home: &Path, id: &str) -> Result<bool> {
    let id = id_key(id);
    for path in entries(&journal::flows_dir(home))? {
        if is_retired_journal(&path) && ordinary_dir(&path)? {
            match retired_journal(&path)? {
                RetiredJournal::Identified(retired_id) if retired_id == id => return Ok(true),
                RetiredJournal::Unidentified => return Ok(true),
                _ => {}
            }
        }
    }
    Ok(false)
}

fn retired_decision(path: &Path, packages: &Packages) -> Result<Decision> {
    match retired_journal(path)? {
        RetiredJournal::Identified(id) if packages.references.contains(&id) => {
            return Ok(Decision::Keep(
                "retired journal is referenced by a package record",
            ));
        }
        RetiredJournal::Unidentified => {
            let flows = path.parent().expect("retirement within flows");
            for id in packages
                .references
                .iter()
                .filter(|id| journal::is_run_id(id))
            {
                if !checked(&flows.join(id).join("run.json"))?.is_some_and(|meta| meta.is_file()) {
                    return Ok(Decision::Keep(
                        "retired journal may belong to an unresolved package record",
                    ));
                }
            }
        }
        _ => {}
    }
    if !packages.errors.is_empty() {
        return Ok(Decision::Keep(
            "some package references could not be checked",
        ));
    }
    Ok(Decision::Remove("journal already retired by cleanup"))
}

fn collect(
    home: &Path,
    temp: &Path,
    profile_packages: Option<&Path>,
    options: &Options,
    slot_owners: impl Fn() -> Result<Vec<Value>>,
) -> Report {
    let runs = Runs::load(home, true).unwrap_or_else(|error| Runs {
        errors: vec![error.0],
        ..Runs::default()
    });
    let packages = Packages::scan(
        home,
        profile_packages,
        options.journals || !runs.retired.is_empty(),
        options.claims,
    );
    let cutoff = now_ms() - i128::from(options.retention_days) * DAY_MS;
    let mut report = Report::default();
    let decide = |kind, id: &str| {
        run_decision(
            kind,
            id,
            runs.get(id),
            &runs,
            &packages,
            cutoff,
            options.journals,
        )
    };
    for (root, kind) in [
        (WRITERS, Kind::Writer),
        (journal::CANDIDATE_WORKSPACES, Kind::Candidate),
    ] {
        for path in report.scanned_external(entries(&home.join(root))) {
            if let Some(id) = name(&path)
                .filter(|id| journal::is_run_id(id))
                .map(String::from)
            {
                report.record(path, kind, Some(&id), decide(kind, &id));
            }
        }
    }
    for (id, path) in
        report.scanned_external(check_temps(temp, |id| runs.by_id.contains_key(&id_key(id))))
    {
        report.record(
            path,
            Kind::CheckTemp,
            Some(&id),
            decide(Kind::CheckTemp, &id),
        );
    }
    collect_check_caches(home, &mut report, &slot_owners);
    collect_check_stages(home, &mut report, &slot_owners);
    collect_build_caches(home, options, &mut report);
    for path in &runs.retired {
        if let Some(decision) = report.scanned(retired_decision(path, &packages).map(Some)) {
            report.record(path.clone(), Kind::RetiredJournal, None, decision);
        }
    }
    for (id, run) in runs.by_id.values() {
        let path = journal::flows_dir(home).join(id);
        if let Some(run) = run {
            report.record_writer_guard(&path, id, run, decide(Kind::WriterGuard, id));
        }
        let mut decision = decide(Kind::Journal, id);
        if matches!(decision, Decision::Remove(_))
            && (report.external_scan_failed || report.incomplete_scratch.contains(&id_key(id)))
        {
            decision = Decision::Keep(SCRATCH_INCOMPLETE);
        }
        // The journal size already includes tmp when the whole journal is removable.
        if matches!(decision, Decision::Keep(_)) {
            report.record(
                path.join("tmp"),
                Kind::JournalTemp,
                Some(id),
                decide(Kind::JournalTemp, id),
            );
        }
        report.record(path, Kind::Journal, Some(id), decision);
    }
    if let Some(builds) = report.scanned(Builds::load(home, &runs).map(Some)) {
        for path in &builds.paths {
            report.record(
                path.clone(),
                Kind::DevBuild,
                None,
                builds.decision(name(path).expect("commit")),
            );
        }
        report.errors.extend(builds.selection_error);
    }
    for (path, kind, decision) in &packages.claim_items {
        report.record(path.clone(), *kind, None, *decision);
    }
    report.errors.extend(runs.errors);
    report.errors.extend(packages.errors);
    if options.apply {
        apply(
            home,
            profile_packages,
            options,
            cutoff,
            &mut report,
            &slot_owners,
        );
    }
    report
}

fn collect_build_caches(home: &Path, options: &Options, report: &mut Report) {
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

fn remove_tree(path: &Path) -> Result<()> {
    match checked(path)? {
        Some(meta) if meta.is_dir() => Ok(fs::remove_dir_all(path)?), // std unlinks nested symlinks and junctions.
        Some(_) => fail(format!("Expected a cleanup directory: {}", path.display())),
        None => fail(format!(
            "Cleanup directory no longer exists: {}",
            path.display()
        )),
    }
}

fn apply(
    home: &Path,
    profile_packages: Option<&Path>,
    options: &Options,
    cutoff: i128,
    report: &mut Report,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) {
    // The plan lists external workspaces, check temps and writer stand-ins before their journals.
    let mut failed_writer_caches = BTreeSet::new();
    for index in 0..report.items.len() {
        let item = &mut report.items[index];
        let mut guard_bytes_freed = None;
        let result = match item.kind {
            Kind::BuildCache => {
                let age = Duration::from_secs(u64::from(options.retention_hours) * 3600);
                match checks::with_idle_slot(home, || sweep_build_cache(&item.path, age, true)) {
                    Ok(Some(bytes)) => {
                        item.bytes = bytes;
                        Ok(())
                    }
                    Ok(None) => fail("the check slot is busy or has an unsettled child"),
                    Err(error) => Err(error),
                }
            }
            Kind::DevBuild => remove_build(home, &item.path),
            Kind::CheckStage => remove_check_stage(home, &item.path, slot_owners),
            Kind::CheckCache
                if item.path.parent() == Some(home.join(checks::CHECKS_DIR).as_path())
                    && name(&item.path).is_some_and(|slug| failed_writer_caches.contains(slug)) =>
            {
                fail("writer cache removal failed; preserving repository record")
            }
            Kind::CheckCache => remove_check_cache(home, &item.path, slot_owners),
            Kind::RetiredJournal => remove_retired_journal(home, profile_packages, &item.path),
            Kind::Claim | Kind::Pending => {
                archive_package(home, profile_packages, &item.path, item.kind)
                    .map(|path| item.moved_to = Some(path))
            }
            Kind::Journal
                if report
                    .incomplete_scratch
                    .contains(&id_key(item.run.as_deref().expect("journal run"))) =>
            {
                fail(SCRATCH_INCOMPLETE)
            }
            _ => remove_run_item(
                home,
                profile_packages,
                item,
                cutoff,
                options.journals,
                &mut guard_bytes_freed,
            ),
        };
        if result.is_err()
            && item.kind == Kind::CheckCache
            && item.path.parent() == Some(home.join("flow-cache").as_path())
        {
            if let Some(slug) = name(&item.path) {
                failed_writer_caches.insert(slug.to_owned());
            }
        }
        report.record_removal(index, result, guard_bytes_freed);
    }
}

fn remove_check_cache(
    home: &Path,
    path: &Path,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) -> Result<()> {
    let check_root = home.join(checks::CHECKS_DIR);
    let cache_root = home.join("flow-cache");
    if path.parent() != Some(check_root.as_path()) && path.parent() != Some(cache_root.as_path()) {
        return fail("cache is outside the check and writer cache roots");
    }
    let Some(slug) = name(path).filter(|slug| !slug.starts_with('.') && !slug.ends_with(".cache"))
    else {
        return fail("invalid cache slug");
    };
    if !matches!(
        cache_decision(home, slug, &slot_owners()?)?,
        Decision::Remove(_)
    ) {
        return fail("cache is no longer eligible for cleanup");
    }
    if !ordinary_dir(path)? {
        return fail("cache is no longer an ordinary directory");
    }
    if path.parent() == Some(check_root.as_path()) {
        for stage in repo_check_stages(path)? {
            remove_check_stage(home, &stage, slot_owners)?;
        }
    }
    checks::clear_export(path)
}

fn remove_check_stage(
    home: &Path,
    path: &Path,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) -> Result<()> {
    // The next export uses a fresh name, even if it starts while cleanup is deleting the abandoned one.
    let root = home.join(checks::CHECKS_DIR);
    if check_stage_busy(&root, path, &slot_owners()?)? {
        return fail("the repository holds the check slot");
    }
    if !checked(path)?.is_some_and(|meta| meta.is_dir()) {
        return fail("the check stage is no longer a directory");
    }
    if path.parent() == Some(root.as_path()) {
        return checks::clear_export(path);
    }
    if !checks::is_repo_check_stage(path)? {
        return fail("the directory may be a fixture of the published check checkout");
    }
    checks::clear_repo_check_stage(path)
}

fn remove_retired_journal(home: &Path, profile_packages: Option<&Path>, path: &Path) -> Result<()> {
    let _sources_lock = lock_sources(home, false)?;
    let packages = Packages::scan(home, profile_packages, true, false);
    match retired_decision(path, &packages)? {
        Decision::Keep(reason) => fail(reason),
        Decision::Remove(_) => remove_tree(path),
    }
}

fn remove_run_item(
    home: &Path,
    profile_packages: Option<&Path>,
    item: &Item,
    cutoff: i128,
    journals: bool,
    guard_bytes_freed: &mut Option<u64>,
) -> Result<()> {
    let id = item.run.as_deref().expect("run-owned item");
    let (mut journal, record) = open_run(home, id)?;
    if workers(&journal.dir, None, false)?.active {
        return fail(LIVE);
    }
    let sources_lock = if matches!(item.kind, Kind::Candidate | Kind::Journal) {
        Some(lock_sources(home, false)?)
    } else {
        None
    };
    let mut lock = journal.lock()?;
    let run = run_state(&journal, &record, Some(std::process::id()), false)?;
    let runs = if sources_lock.is_some() {
        Runs::load(home, false)?
    } else {
        Runs::default()
    };
    let packages = if item.kind == Kind::Journal {
        Packages::scan(home, profile_packages, true, false)
    } else {
        Packages::default()
    };
    if let Decision::Keep(reason) = run_decision(
        item.kind,
        id,
        Some(&run),
        &runs,
        &packages,
        cutoff,
        journals,
    ) {
        return fail(reason);
    }
    if run.finished && matches!(item.kind, Kind::Writer | Kind::Journal) {
        journal.load_for_shutdown()?;
        crate::gateway::finish_writer_threads(&mut journal);
    }
    if item.kind == Kind::WriterGuard {
        return remove_writer_guard(item, &journal, &run, guard_bytes_freed);
    }
    if item.kind != Kind::Journal {
        return remove_tree(&item.path);
    }
    if checked(&journal.file(writer_guard::BIN))?.is_some() {
        return fail(SCRATCH_INCOMPLETE);
    }
    let retired = retire_journal(home, id, &mut lock)?;
    crate::boundary::cut("journal retired");
    drop(lock);
    remove_tree(&retired)
        .map_err(|e| GatewayError(format!("Retired journal at {}: {}", retired.display(), e.0)))
}

fn remove_writer_guard(
    item: &Item,
    journal: &Journal,
    run: &Run,
    guard_bytes_freed: &mut Option<u64>,
) -> Result<()> {
    let path = journal.file(writer_guard::BIN);
    if item.path != path {
        return fail("writer stand-ins are outside the run's guard directory");
    }
    let Some(scratch) = writer_guard::Scratch::scan(&path, run.writer_blocked_tools.as_ref())?
    else {
        return fail("writer stand-in directory no longer exists");
    };
    scratch.remove(guard_bytes_freed.insert(0))
}

fn retire_journal(home: &Path, id: &str, lock: &mut journal::RunLock) -> Result<PathBuf> {
    let retired =
        journal::flows_dir(home).join(format!(".cleanup-{}--{id}", journal::new_run_id()));
    fs::create_dir(&retired)?;
    let destination = retired.join("journal");
    if let Err(error) = lock.move_journal(&destination) {
        let _ = fs::remove_dir(&retired);
        return Err(error);
    }
    Ok(retired)
}

fn remove_build(home: &Path, path: &Path) -> Result<()> {
    let lock = open_lock(&home.join("release-install.lock"))?;
    lock.lock()?;
    let runs = Runs::load(home, true)?;
    let builds = Builds::load(home, &runs)?;
    if let Decision::Keep(reason) = builds.decision(name(path).expect("commit")) {
        return fail(reason);
    }
    remove_tree(path)
}

pub struct ClaimLock {
    dir: PathBuf,
    directory_id: String,
    owner: ClaimReceiptLease,
}

struct ClaimReceiptLease {
    file: File,
}

#[cfg(unix)]
impl Drop for ClaimReceiptLease {
    fn drop(&mut self) {
        // A concurrently forked child can still hold a duplicate descriptor.
        // Release the receipt even when the directory is busy and no ClaimLock was created.
        let _ = self.file.unlock();
    }
}

impl ClaimLock {
    fn acquire(repo: &Path) -> Result<Self> {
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

    fn try_acquire(repo: &Path) -> Result<ClaimLockAttempt> {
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

    fn acquire_directory(repo: &Path, mut owner: ClaimReceiptLease) -> Result<ClaimLockAttempt> {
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

enum ClaimLockAttempt {
    Acquired(ClaimLock),
    Busy(String),
}

fn claim_lock_identity(meta: &Metadata) -> String {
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

impl Drop for ClaimLock {
    fn drop(&mut self) {
        // A legacy writer may have replaced the directory after the lease elapsed.
        if fs::symlink_metadata(&self.dir)
            .is_ok_and(|meta| claim_lock_identity(&meta) == self.directory_id)
            && fs::remove_dir(&self.dir).is_ok()
        {
            let _ = self.owner.file.set_len(0);
        }
    }
}

fn archive_package(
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

/// The workflow call has released its lock and any processes it used. Cleanup has its own receipt.
pub fn after_run(exit: Exit) -> Exit {
    if exit.result["status"] != "submitted" && exit.result.get("claimLeftOpen").is_none() {
        if let Some(id) = exit.result["runId"].as_str() {
            clean_after_run(id);
        }
    }
    exit
}

/// This is best effort and must never replace the workflow's result or exit code.
fn clean_after_run(id: &str) {
    let result = zodchi_home().and_then(|home| clean_finished(&home, &std::env::temp_dir(), id));
    if let Err(error) = result {
        eprintln!("Flow cleanup for {id}: {error}");
    }
}

fn clean_finished(home: &Path, temp: &Path, id: &str) -> Result<()> {
    // Some workflows refuse before creating a journal.
    if !journal::is_run_id(id)
        || checked(&journal::flows_dir(home).join(id).join("run.json"))?.is_none()
    {
        return Ok(());
    }
    let (mut journal, record) = open_run(home, id)?;
    require_file(&journal.file("events.jsonl"))?;
    if !journal
        .snapshot()?
        .iter()
        .any(|event| event["kind"] == "finished")
    {
        return Ok(());
    }
    if read_json(&journal.file("lock/owner.json"))?
        .is_some_and(|owner| journal::owner_pid(&owner).is_none())
    {
        return fail("The run lock has an unreadable owner.");
    }
    let _lock = journal.lock()?;
    journal.load()?;
    let mut report = Report::default();
    // A detached worker owns its worker receipt until it exits. Its workflow has already returned.
    let me = Some(std::process::id());
    if let Some(run) = report.scanned(run_state(&journal, &record, me, false).map(Some)) {
        if !run.finished || run.workers.active || run.unobserved_gateway {
            return Ok(());
        }
        crate::gateway::finish_writer_threads(&mut journal);
        clean_scratch(home, temp, id, &journal, &run, &mut report);
    }
    if !report.items.is_empty() || !report.errors.is_empty() {
        let mut event = report.json(true);
        event["kind"] = json!("cleanup");
        journal.append(event)?;
    }
    Ok(())
}

fn clean_scratch(
    home: &Path,
    temp: &Path,
    id: &str,
    journal: &Journal,
    run: &Run,
    report: &mut Report,
) {
    let decision = Decision::Remove("run finished");
    report.record(
        home.join(WRITERS).join(id),
        Kind::Writer,
        Some(id),
        decision,
    );
    report.record(journal.file("tmp"), Kind::JournalTemp, Some(id), decision);
    report.record_writer_guard(&journal.dir, id, run, decision);
    match entries(&journal::flows_dir(home)).and_then(|dirs| {
        let ids: BTreeSet<_> = dirs
            .iter()
            .filter_map(|path| name(path))
            .map(id_key)
            .collect();
        check_temps(temp, |id| ids.contains(&id_key(id)))
    }) {
        Ok(temps) => {
            for (owner, path) in temps {
                if id_key(&owner) == id_key(id) {
                    report.record(path, Kind::CheckTemp, Some(id), decision);
                }
            }
        }
        Err(e) => report.errors.push(e.0),
    }
    for index in 0..report.items.len() {
        let item = &report.items[index];
        let mut guard_bytes_freed = None;
        let result = if item.kind == Kind::WriterGuard {
            remove_writer_guard(item, journal, run, &mut guard_bytes_freed)
        } else {
            remove_tree(&item.path)
        };
        report.record_removal(index, result, guard_bytes_freed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OLD: &str = "2000-01-01T00:00:00.000Z";

    struct Fixture {
        root: PathBuf,
        home: PathBuf,
        temp: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("cleanup-{}", journal::new_run_id()));
            let home = root.join("home");
            let temp = root.join("temp");
            fs::create_dir_all(&home).unwrap();
            fs::create_dir(&temp).unwrap();
            Self {
                root: root.canonicalize().unwrap(),
                home: home.canonicalize().unwrap(),
                temp: temp.canonicalize().unwrap(),
            }
        }

        fn file(&self, path: &str, bytes: &[u8]) -> PathBuf {
            let path = self.home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, bytes).unwrap();
            path
        }

        fn json(&self, path: &str, value: Value) -> PathBuf {
            self.file(path, value.to_string().as_bytes())
        }

        fn run(&self, id: &str, record: Value, event: Value) {
            self.json(&format!("flows/{id}/run.json"), record);
            self.file(
                &format!("flows/{id}/events.jsonl"),
                format!("{event}\n").as_bytes(),
            );
        }

        fn expired(&self, id: &str) {
            self.run(
                id,
                json!({}),
                json!({"kind":"finished", "verdict":"changes_requested", "at":OLD}),
            );
            self.json(
                &format!("flows/{id}/result.json"),
                json!({"approved":false, "verdict":"changes_requested"}),
            );
        }

        fn report(&self, options: Options) -> Report {
            self.report_with_slot(options, || Ok(Vec::new()))
        }

        fn report_with_slot(
            &self,
            options: Options,
            slot_owners: impl Fn() -> Result<Vec<Value>>,
        ) -> Report {
            collect(&self.home, &self.temp, None, &options, slot_owners)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn planned(report: &Report, path: &Path) -> bool {
        report.items.iter().any(|item| item.path == path)
    }

    const GUARD_TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const STAND_IN: &[u8] = b"stand-in";

    fn guard_fixture(f: &Fixture, id: &str, finished: bool) -> (PathBuf, PathBuf) {
        f.json(
            &format!("flows/{id}/run.json"),
            json!({
                "verificationPlan": {"writerBlockedTools": ["cargo", "rustc", "git"]},
            }),
        );
        let intent = json!({
            "kind": "intent", "step": "write", "round": 1, "attempt": 1,
            "writerBuildGuard": {"mode": "native", "token": GUARD_TOKEN, "sinceMs": 0},
        });
        let end = if finished {
            f.json(
                &format!("flows/{id}/result.json"),
                json!({"approved": false}),
            );
            json!({"kind": "finished", "verdict": "changes_requested", "at": OLD})
        } else {
            json!({"kind": "waiting", "reason": "outside claim"})
        };
        f.file(
            &format!("flows/{id}/events.jsonl"),
            format!("{intent}\n{end}\n").as_bytes(),
        );
        let suffix = std::env::consts::EXE_SUFFIX;
        let source = f.file(
            &format!("flows/{id}/{}/.stand-in{suffix}", writer_guard::BIN),
            STAND_IN,
        );
        let base = source.parent().unwrap();
        let token_dir = base.join(GUARD_TOKEN);
        fs::create_dir(&token_dir).unwrap();
        for alias in ["cargo", "rustc"] {
            fs::hard_link(&source, token_dir.join(format!("{alias}{suffix}"))).unwrap();
        }
        fs::copy(&source, token_dir.join(format!("git{suffix}"))).unwrap();
        let receipt = f.json(
            &format!("flows/{id}/writer-guard-inboxes/{GUARD_TOKEN}/{GUARD_TOKEN}.json"),
            json!({"tool": "cargo", "invokedAtMs": 1}),
        );
        (base.to_owned(), receipt)
    }

    #[test]
    fn finished_run_cleanup_reclaims_stand_ins_and_keeps_evidence() {
        let f = Fixture::new();
        let (automatic, automatic_receipt) = guard_fixture(&f, "automatic", true);
        let (manual, manual_receipt) = guard_fixture(&f, "manual", true);
        let bytes = 2 * STAND_IN.len() as u64;

        clean_finished(&f.home, &f.temp, "automatic").unwrap();
        assert!(!automatic.exists() && automatic_receipt.is_file());
        let (journal, _) = Journal::open(&f.home, "automatic").unwrap();
        let events = journal.snapshot().unwrap();
        assert!(events
            .iter()
            .any(|event| event["kind"] == writer_guard::DENIAL));
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], bytes);
        assert_eq!(cleanup["items"][0]["kind"], "writer-guard-bin");
        assert_eq!(cleanup["items"][0]["removed"], true);

        let preview = f.report(Options::default());
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 1);
        assert!(planned(&preview, &manual));
        assert_eq!(preview.items[0].bytes, bytes);
        assert_eq!(preview.freed, 0);
        assert!(manual.is_dir());
        let applied = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert_eq!(applied.freed, bytes);
        assert!(applied.items[0].removed);
        assert!(!manual.exists() && manual_receipt.is_file());
        assert!(f.home.join("flows/manual/result.json").is_file());
        assert!(f.report(Options::default()).items.is_empty());
    }

    #[test]
    fn finished_runs_reclaim_guard_files_left_before_the_first_intent() {
        let f = Fixture::new();
        let partial = b"partial copy";
        for id in ["interrupted-copy", "interrupted-aliases"] {
            f.expired(id);
            f.json(
                &format!("flows/{id}/run.json"),
                json!({"verificationPlan": {"writerBlockedTools": ["cargo", "rustc"]}}),
            );
            f.file(
                &format!("flows/{id}/{}/.{GUARD_TOKEN}.tmp", writer_guard::BIN),
                partial,
            );
        }

        clean_finished(&f.home, &f.temp, "interrupted-copy").unwrap();
        let (journal, _) = Journal::open(&f.home, "interrupted-copy").unwrap();
        assert!(!journal.file(writer_guard::BIN).exists());
        let events = journal.snapshot().unwrap();
        assert_eq!(events.last().unwrap()["bytesFreed"], partial.len() as u64);

        let id = "interrupted-aliases";
        let suffix = std::env::consts::EXE_SUFFIX;
        let source = f.file(
            &format!("flows/{id}/{}/.stand-in{suffix}", writer_guard::BIN),
            STAND_IN,
        );
        let base = source.parent().unwrap();
        let token = base.join("11111111111111111111111111111111");
        fs::create_dir(&token).unwrap();
        fs::hard_link(&source, token.join(format!("cargo{suffix}"))).unwrap();

        let bytes = (partial.len() + STAND_IN.len()) as u64;
        let preview = f.report(Options::default());
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 1);
        assert!(planned(&preview, base));
        assert_eq!(preview.items[0].bytes, bytes);

        let applied = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert!(applied
            .items
            .iter()
            .any(|item| { item.path == base && item.removed && item.bytes == bytes }));
        assert!(!base.parent().unwrap().exists());
    }

    #[test]
    fn guard_cleanup_rejects_unexpected_aliases_in_unjournaled_token_directories() {
        let f = Fixture::new();
        let id = "unknown-alias";
        f.expired(id);
        f.json(
            &format!("flows/{id}/run.json"),
            json!({"verificationPlan": {"writerBlockedTools": ["cargo"]}}),
        );
        let suffix = std::env::consts::EXE_SUFFIX;
        let alias = f.file(
            &format!(
                "flows/{id}/{}/{GUARD_TOKEN}/custom{suffix}",
                writer_guard::BIN
            ),
            b"unrelated file",
        );

        let report = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(report
            .errors
            .iter()
            .any(|error| { error.contains("Unexpected writer stand-in alias") }));
        assert_eq!(report.freed, 0);
        assert!(alias.is_file() && f.home.join(format!("flows/{id}/result.json")).is_file());
    }

    #[test]
    fn apply_keeps_the_guard_estimate_if_the_run_becomes_live() {
        let f = Fixture::new();
        let id = "new-worker";
        let (base, _) = guard_fixture(&f, id, true);
        let mut report = f.report(Options::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        let bytes = report.items[0].bytes;
        assert!(bytes > 0);

        f.json(
            &format!("flows/{id}/worker.json"),
            json!({"pid": std::process::id()}),
        );
        let options = Options {
            apply: true,
            ..Options::default()
        };
        apply(&f.home, None, &options, 0, &mut report, &|| Ok(Vec::new()));
        assert!(report.errors.iter().any(|error| error.contains(LIVE)));
        let json = report.json(true);
        assert_eq!(json["items"][0]["removed"], false);
        assert_eq!(json["items"][0]["sizeBytes"], bytes);
        assert_eq!(json["totalBytes"], bytes);
        assert_eq!(json["bytesFreed"], 0);
        assert!(base.is_dir());
    }

    #[test]
    fn waiting_live_and_open_claim_runs_keep_writer_stand_ins() {
        let f = Fixture::new();
        let (waiting, _) = guard_fixture(&f, "waiting", false);
        let (live, _) = guard_fixture(&f, "live", true);
        let (locked, _) = guard_fixture(&f, "locked", true);
        let (open, _) = guard_fixture(&f, "open-claim", true);
        f.json("flows/live/worker.json", json!({"pid": std::process::id()}));
        f.json(
            "flows/locked/lock/owner.json",
            json!({"pid": std::process::id()}),
        );
        f.json(
            "flows/open-claim/result.json",
            json!({"claimLeftOpen": "claim.json"}),
        );
        for id in ["waiting", "open-claim"] {
            clean_finished(&f.home, &f.temp, id).unwrap();
        }
        let report = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        for path in [waiting, live, locked, open] {
            assert!(path.join(GUARD_TOKEN).is_dir());
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn linked_guard_paths_block_removal_and_allow_retry_after_restoring_ownership() {
        for link_base in [true, false] {
            let f = Fixture::new();
            let (base, receipt) = guard_fixture(&f, "linked", true);
            let link = if link_base {
                base.clone()
            } else {
                base.join(GUARD_TOKEN)
            };
            let outside = f.root.join("outside");
            fs::rename(&link, &outside).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            #[cfg(windows)]
            create_junction(&link, &outside).expect("junction fixture unavailable");

            let failed = f.report(Options {
                apply: true,
                journals: true,
                ..Options::default()
            });
            assert!(failed
                .errors
                .iter()
                .any(|error| error.contains("link or reparse point")));
            assert!(failed.items.is_empty());
            assert_eq!(failed.freed, 0);
            assert!(receipt.is_file() && fs::read_dir(&outside).unwrap().count() > 0);

            #[cfg(unix)]
            fs::remove_file(&link).unwrap();
            #[cfg(windows)]
            fs::remove_dir(&link).unwrap();
            fs::rename(&outside, &link).unwrap();
            let retried = f.report(Options {
                apply: true,
                ..Options::default()
            });
            assert!(retried.errors.is_empty(), "{:?}", retried.errors);
            assert_eq!(retried.freed, 2 * STAND_IN.len() as u64);
            assert!(!base.exists() && receipt.is_file());
        }
    }

    #[test]
    fn journal_retirement_counts_guard_files_once_and_ignores_external_hard_link_bytes() {
        let f = Fixture::new();
        let (base, receipt) = guard_fixture(&f, "old", true);
        let suffix = std::env::consts::EXE_SUFFIX;
        // The first alias has already been removed. An external link still names the source.
        fs::remove_file(base.join(GUARD_TOKEN).join(format!("cargo{suffix}"))).unwrap();
        let outside = f.root.join("outside-stand-in");
        fs::hard_link(base.join(format!(".stand-in{suffix}")), &outside).unwrap();
        let journal = base.parent().unwrap();
        let journal_bytes = [
            journal.join("run.json"),
            journal.join("result.json"),
            journal.join("events.jsonl"),
            receipt,
        ]
        .iter()
        .map(|path| fs::metadata(path).unwrap().len())
        .sum::<u64>();
        let bytes = journal_bytes + STAND_IN.len() as u64;

        let preview = f.report(Options {
            journals: true,
            ..Options::default()
        });
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 2);
        assert_eq!(preview.items[0].bytes, STAND_IN.len() as u64);
        assert_eq!(preview.json(false)["totalBytes"], bytes);
        let applied = f.report(Options {
            apply: true,
            journals: true,
            ..Options::default()
        });
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert_eq!(applied.freed, bytes);
        assert!(!journal.exists());
        assert_eq!(fs::read(outside).unwrap().as_slice(), STAND_IN);
    }

    #[test]
    fn build_sweep_only_removes_inactive_artifacts() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let old = f.file("flow-cache/repo/writer/target/debug/deps/old", b"old");
        let recent_access = f.file(
            "flow-cache/repo/writer/target/debug/build/recent",
            b"recent",
        );
        let fresh = f.file(
            "flow-cache/repo/writer/target/debug/incremental/fresh",
            b"fresh",
        );
        let source = f.file("flow-cache/repo/writer/src/lib.rs", b"source");
        let receipt = f.file("flow-cache/repo/writer/.git/receipt", b"receipt");
        let outside_output = f.file("flow-cache/repo/writer/target/debug/other/old", b"other");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&old, &recent_access, &source, &receipt, &outside_output] {
            let times = fs::FileTimes::new().set_modified(past).set_accessed(past);
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(times)
                .unwrap();
        }
        File::options()
            .write(true)
            .open(&recent_access)
            .unwrap()
            .set_times(fs::FileTimes::new().set_accessed(SystemTime::now()))
            .unwrap();
        assert!(std::process::Command::new("git")
            .arg("init")
            .arg(&root)
            .output()
            .unwrap()
            .status
            .success());
        let age = Duration::from_secs(24 * 3600);
        assert_eq!(sweep_build_cache(&root, age, false).unwrap(), 3);
        assert!(old.exists());
        assert_eq!(sweep_build_cache(&root, age, true).unwrap(), 3);
        assert!(!old.exists());
        for path in [&recent_access, &fresh, &source, &receipt, &outside_output] {
            assert!(path.exists(), "{}", path.display());
        }
    }

    #[test]
    fn build_sweep_preserves_tracked_artifacts() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let tracked = f.file(
            "flow-cache/repo/writer/target/debug/build/tracked",
            b"tracked",
        );
        let generated = f.file(
            "flow-cache/repo/writer/target/debug/build/generated",
            b"generated",
        );
        assert!(std::process::Command::new("git")
            .arg("init")
            .arg(&root)
            .output()
            .unwrap()
            .status
            .success());
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(["add", "-f", "target/debug/build/tracked"])
            .output()
            .unwrap()
            .status
            .success());
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&tracked, &generated] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
                .unwrap();
        }
        let age = Duration::from_secs(24 * 3600);
        assert_eq!(sweep_build_cache(&root, age, false).unwrap(), 9);
        assert_eq!(sweep_build_cache(&root, age, true).unwrap(), 9);
        assert!(tracked.exists());
        assert!(!generated.exists());
    }

    #[test]
    fn build_sweep_preserves_initialized_submodule() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let generated = f.file(
            "flow-cache/repo/writer/target/debug/build/generated",
            b"generated",
        );
        let source = f.file("submodule-source/checked-in", b"keep");
        let source_root = source.parent().unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(source_root, &["init"]);
        git(source_root, &["add", "checked-in"]);
        git(
            source_root,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@localhost",
                "commit",
                "-m",
                "fixture",
            ],
        );
        git(&root, &["init"]);
        // Git rejects a verbatim \\?\ path as a submodule URL; give it the plain drive spelling.
        let url = source_root
            .to_str()
            .unwrap()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/");
        git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-f",
                &url,
                "target/debug/build/module",
            ],
        );
        let module = root.join("target/debug/build/module");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&generated, &module.join("checked-in"), &module.join(".git")] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
                .unwrap();
        }
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            9
        );
        assert!(!generated.exists());
        assert!(module.join("checked-in").exists());
        assert!(module.join(".git").exists());
    }

    #[test]
    fn build_sweep_ignores_file_at_output_directory_path() {
        let f = Fixture::new();
        let file = f.file("flow-cache/repo/writer/target/debug/build", b"keep");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let root = f.home.join("flow-cache/repo/writer");
        assert_eq!(
            scan_build_cache(&root)
                .unwrap()
                .eligible(Duration::from_secs(24 * 3600))
                .unwrap(),
            (0, false)
        );
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            0
        );
        assert!(file.exists());
    }

    #[test]
    fn build_cache_listing_skips_directories_with_only_fresh_files() {
        let f = Fixture::new();
        f.file(
            "flow-cache/repo/writer/target/debug/build/nested/fresh",
            b"fresh",
        );
        let root = f.home.join("flow-cache/repo/writer");
        assert!(!planned(&f.report(Options::default()), &root));
        fs::create_dir_all(root.join("target/debug/build/empty/deeper")).unwrap();
        // A folder made just now can belong to a running build.
        assert!(!planned(&f.report(Options::default()), &root));
        for dir in [
            "target/debug/build/empty/deeper",
            "target/debug/build/empty",
        ] {
            age_dir(&root.join(dir));
        }
        assert!(planned(&f.report(Options::default()), &root));
    }

    fn age_dir(dir: &Path) {
        let mut options = File::options();
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.access_mode(0x100).custom_flags(0x0200_0000); // FILE_WRITE_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS
        }
        #[cfg(not(windows))]
        options.read(true);
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        options
            .open(dir)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
    }

    #[test]
    fn build_cache_listing_includes_zero_byte_candidates() {
        let f = Fixture::new();
        let file = f.file("flow-cache/repo/writer/target/debug/deps/empty", b"");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let report = f.report(Options::default());
        assert!(planned(&report, &f.home.join("flow-cache/repo/writer")));
    }

    #[test]
    fn build_cache_listing_skips_stage_marker_files() {
        let f = Fixture::new();
        f.file("flow-checks/stage-marker", b"marker");
        let report = f.report(Options::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }

    #[test]
    fn build_sweep_handles_both_targets_and_removes_empty_subdirectories() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let first = f.file(
            "flow-cache/repo/writer/target/release/.fingerprint/crate/old",
            b"one",
        );
        let second = f.file(
            "flow-cache/repo/writer/rust/target/debug/build/crate/out/old",
            b"two",
        );
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        for path in [&first, &second] {
            File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
                .unwrap();
        }
        let fresh = root.join("rust/target/debug/build/fresh/out");
        fs::create_dir_all(&fresh).unwrap();
        for dir in [
            first.parent().unwrap(),
            second.parent().unwrap(),
            second.parent().unwrap().parent().unwrap(),
        ] {
            age_dir(dir);
        }
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            6
        );
        assert!(fresh.is_dir(), "a fresh empty folder stays");
        assert!(!first.parent().unwrap().exists());
        assert!(!second.parent().unwrap().exists());
        assert!(root.join("target/release/.fingerprint").is_dir());
        assert!(root.join("rust/target/debug/build").is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn build_sweep_does_not_follow_links() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let outside = f.file("outside/old", b"protected");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&outside)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let deps = root.join("target/debug/deps");
        fs::create_dir_all(&deps).unwrap();
        symlink(outside.parent().unwrap(), deps.join("link")).unwrap();
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            0
        );
        assert!(outside.exists());
    }

    #[cfg(windows)]
    #[test]
    fn build_sweep_does_not_follow_junctions() {
        let f = Fixture::new();
        let root = f.home.join("flow-cache/repo/writer");
        let outside = f.file("outside/old", b"protected");
        let past = SystemTime::now() - Duration::from_secs(48 * 3600);
        File::options()
            .write(true)
            .open(&outside)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(past).set_accessed(past))
            .unwrap();
        let deps = root.join("target/debug/deps");
        fs::create_dir_all(&deps).unwrap();
        create_junction(&deps.join("link"), outside.parent().unwrap())
            .expect("junction fixture unavailable");
        assert_eq!(
            sweep_build_cache(&root, Duration::from_secs(24 * 3600), true).unwrap(),
            0
        );
        assert!(outside.exists());
    }

    #[cfg(windows)]
    fn create_junction(path: &Path, target: &Path) -> io::Result<()> {
        use std::{
            ffi::c_void,
            os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
        };

        #[link(name = "kernel32")]
        extern "system" {
            fn DeviceIoControl(
                handle: *mut c_void,
                code: u32,
                input: *const c_void,
                input_size: u32,
                output: *mut c_void,
                output_size: u32,
                bytes_returned: *mut u32,
                overlapped: *mut c_void,
            ) -> i32;
        }

        // Use a real junction without a child process that could inherit concurrent tests' pipes.
        // The fixture supplies a canonical path on a local drive. Junctions store its NT name and
        // a display name in the same UTF-16 buffer, with byte offsets and lengths.
        let target = target.to_str().expect("Unicode fixture path");
        let display = target
            .strip_prefix(r"\\?\")
            .expect("canonical fixture path");
        let substitute: Vec<_> = format!(r"\??\{display}").encode_utf16().collect();
        let display: Vec<_> = display.encode_utf16().collect();
        let substitute_bytes = u16::try_from(substitute.len() * 2).expect("short fixture path");
        let display_bytes = u16::try_from(display.len() * 2).expect("short fixture path");
        let display_offset = substitute_bytes + 2;
        let data_bytes = 8 + display_offset + display_bytes + 2;
        let mut buffer = Vec::new();
        buffer.extend_from_slice(&0xA000_0003u32.to_le_bytes()); // IO_REPARSE_TAG_MOUNT_POINT
        for field in [
            data_bytes,
            0,
            0,
            substitute_bytes,
            display_offset,
            display_bytes,
        ] {
            buffer.extend_from_slice(&field.to_le_bytes());
        }
        for unit in substitute.into_iter().chain([0]).chain(display).chain([0]) {
            buffer.extend_from_slice(&unit.to_le_bytes());
        }

        fs::create_dir(path)?;
        let dir = OpenOptions::new()
            .write(true)
            .custom_flags(0x0220_0000) // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
            .open(path)?;
        let mut bytes_returned = 0;
        let ok = unsafe {
            DeviceIoControl(
                dir.as_raw_handle(),
                0x0009_00A4, // FSCTL_SET_REPARSE_POINT
                buffer.as_ptr().cast(),
                buffer.len() as u32,
                std::ptr::null_mut(),
                0,
                &mut bytes_returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    #[test]
    fn only_finished_runs_lose_writer_and_check_scratch() {
        let f = Fixture::new();
        f.expired("finished");
        f.run(
            "waiting",
            json!({}),
            json!({"kind":"waiting", "reason":"outside claim"}),
        );
        f.expired("open-claim");
        f.json(
            "flows/open-claim/result.json",
            json!({"claimLeftOpen":"claim.json"}),
        );
        for id in ["finished", "waiting", "open-claim"] {
            f.file(
                &format!("flow-writers/{id}/writer/dependency"),
                b"dependency",
            );
            f.file(&format!("flows/{id}/tmp/scratch"), b"scratch");
            let temp = f.temp.join(format!("zodchi-flow-{id}-verify-0123abcd"));
            fs::create_dir(&temp).unwrap();
            fs::write(temp.join("output"), b"temporary").unwrap();
        }
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 26);
        assert_eq!(report.items.len(), 3);
        assert!(report
            .items
            .iter()
            .all(|item| item.removed && item.run.as_deref() == Some("finished")));
        assert!(f.home.join("flow-writers/waiting").is_dir());
        assert!(f.home.join("flow-writers/open-claim").is_dir());
        assert!(f.home.join("flows/waiting/tmp").is_dir());
        assert!(f.temp.join("zodchi-flow-waiting-verify-0123abcd").is_dir());
        assert!(f.home.join("flows/finished/events.jsonl").is_file());
    }

    #[test]
    fn a_finished_event_without_a_result_keeps_scratch_and_journal() {
        let f = Fixture::new();
        let id = "unfinished-result";
        f.run(
            id,
            json!({}),
            json!({"kind":"finished", "verdict":"blocked", "at":OLD}),
        );
        let writer = f.file("flow-writers/unfinished-result/writer/payload", b"writer");
        let candidate = f.file("flow-candidates/unfinished-result/payload", b"candidate");
        let scratch = f.file("flows/unfinished-result/tmp/payload", b"scratch");

        clean_finished(&f.home, &f.temp, id).unwrap();
        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        for path in [
            writer,
            candidate,
            scratch,
            f.home.join("flows/unfinished-result/run.json"),
        ] {
            assert!(path.is_file(), "{}", path.display());
        }
    }

    #[test]
    fn cleanup_keeps_local_gateway_evidence_until_the_attempt_is_observed() {
        let f = Fixture::new();
        let id = "pending-answer";
        f.expired(id);
        let (mut journal, _) = Journal::open(&f.home, id).unwrap();
        journal.load().unwrap();
        let key = "flow-pending-answer-write";
        journal
            .append(json!({
                "kind": "intent", "step": "write", "attempt": 1, "key": key,
                "effect": "gateway job", "executor": "local-gateway",
            }))
            .unwrap();
        let writer = f.file("flow-writers/pending-answer/writer/payload", b"writer");
        let cleanup = || Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        clean_finished(&f.home, &f.temp, id).unwrap();
        let report = f.report(cleanup());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(writer.is_file() && journal.dir.is_dir());

        journal
            .append(json!({
                "kind": "done", "step": "write", "attempt": 1, "key": key, "result": {},
            }))
            .unwrap();
        let report = f.report(cleanup());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(!writer.exists() && !journal.dir.exists());
    }

    #[test]
    fn automatic_cleanup_records_failures_and_preserves_the_finished_state() {
        let f = Fixture::new();
        f.expired("finished");
        f.json(
            "flows/finished/worker.json",
            json!({"pid":std::process::id()}),
        );
        let writer = f.file("flow-writers/finished", b"not a workspace directory");
        f.file("flows/finished/tmp/scratch", b"scratch");
        clean_finished(&f.home, &f.temp, "finished").unwrap();
        assert!(writer.is_file());
        assert!(!f.home.join("flows/finished/tmp").exists());
        let (journal, _) = Journal::open(&f.home, "finished").unwrap();
        let events = journal.snapshot().unwrap();
        assert_eq!(
            journal::last_state_event(&events).unwrap()["kind"],
            "finished"
        );
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], 7);
        assert_eq!(cleanup["errors"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn automatic_cleanup_records_an_unreadable_worker_receipt_and_keeps_scratch() {
        let f = Fixture::new();
        f.expired("finished");
        let marker = f.file("flow-writers/finished/writer/payload", b"payload");
        f.file("flows/finished/worker.json", b"broken receipt");
        clean_finished(&f.home, &f.temp, "finished").unwrap();
        assert!(marker.is_file());
        let (journal, _) = Journal::open(&f.home, "finished").unwrap();
        let events = journal.snapshot().unwrap();
        let cleanup = events.last().unwrap();
        assert_eq!(cleanup["kind"], "cleanup");
        assert_eq!(cleanup["bytesFreed"], 0);
        assert!(cleanup["errors"][0]
            .as_str()
            .unwrap()
            .contains("worker.json"));
    }

    #[test]
    fn candidates_require_application_or_expiry_and_no_unfinished_successor() {
        let f = Fixture::new();
        for id in ["applied", "expired", "source", "approved", "recent"] {
            f.expired(id);
            f.file(&format!("flow-candidates/{id}/candidate"), b"checkout");
        }
        f.json("flows/approved/result.json", json!({"approved":true}));
        f.run(
            "recent",
            json!({}),
            json!({"kind":"finished", "verdict":"changes_requested", "at":iso()}),
        );
        f.run(
            "successor",
            json!({"inputs":{"args":{"sourceRun":"source"}}}),
            json!({"kind":"waiting"}),
        );
        let (mut journal, _) = Journal::open(&f.home, "applied").unwrap();
        journal.load().unwrap();
        journal
            .append(json!({"kind":"application finished", "result":{"status":"applied"}}))
            .unwrap();
        let report = f.report(Options::default());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for (id, remove) in [
            ("applied", true),
            ("expired", true),
            ("source", false),
            ("approved", false),
            ("recent", false),
        ] {
            assert_eq!(
                planned(&report, &journal::candidate_workspace(&f.home, id)),
                remove,
                "{id}"
            );
        }
    }

    #[test]
    fn journals_need_explicit_retention_and_are_protected_by_each_reference() {
        let f = Fixture::new();
        for id in ["claimed", "pending", "source", "child", "unreferenced"] {
            f.expired(id);
        }
        f.run(
            "successor",
            json!({"sourceRun":"source"}),
            json!({"kind":"child intent", "runId":"child"}),
        );
        f.json(
            "packages/checkout/done.json",
            json!({"run":"claimed", "status":"done"}),
        );
        f.json(
            "packages/checkout/applications/pending.json",
            json!({"runId":"pending"}),
        );
        f.run(
            "approved",
            json!({"isolated":true}),
            json!({"kind":"finished", "verdict":"approved", "at":OLD}),
        );
        f.json("flows/approved/result.json", json!({"approved":true}));
        assert!(f.report(Options::default()).items.is_empty());
        let report = f.report(Options {
            journals: true,
            apply: true,
            retention_days: 1,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].path, f.home.join("flows/unreferenced"));
        assert!(report.items[0].removed);
        for id in ["claimed", "pending", "source", "child", "approved"] {
            assert!(f.home.join("flows").join(id).is_dir(), "{id}");
        }
    }

    #[test]
    fn cleanup_finishes_journal_retirement_after_the_rename() {
        let f = Fixture::new();
        f.expired("expired");
        let (journal, _) = Journal::open(&f.home, "expired").unwrap();
        let mut lock = journal.lock().unwrap();
        let retired = retire_journal(&f.home, "expired", &mut lock).unwrap();
        drop(lock);
        assert!(!journal.dir.exists());
        assert!(retired.join("journal/run.json").exists());

        let options = || Options {
            apply: true,
            ..Options::default()
        };
        for (path, value) in [
            ("packages/repo/claim.json", json!({"run":"expired"})),
            (
                "packages/repo/applications/pending.json",
                json!({"runId":"expired"}),
            ),
        ] {
            let reference = f.json(path, value);
            let report = f.report(Options {
                claims: true,
                ..options()
            });
            assert!(report.errors.is_empty(), "{:?}", report.errors);
            assert!(report.items.is_empty());
            assert_eq!(report.kept.len(), 1);
            assert_eq!(report.kept[0].path, retired);
            assert!(retired.is_dir() && reference.is_file());
            fs::remove_file(reference).unwrap();
        }

        let preview = f.report(Options::default());
        assert!(preview.errors.is_empty(), "{:?}", preview.errors);
        assert_eq!(preview.items.len(), 1);
        assert_eq!(preview.items[0].kind.name(), "retired-journal");
        let bytes = preview.items[0].bytes;
        assert!(bytes > 0);
        assert!(retired.is_dir());
        let applied = f.report(options());
        assert!(applied.errors.is_empty(), "{:?}", applied.errors);
        assert_eq!(applied.freed, bytes);
        assert!(applied.items[0].removed);
        assert!(!retired.exists());
    }

    #[test]
    fn cleanup_preserves_legacy_retirement_with_a_shared_pending_receipt() {
        let custom = Fixture::new();
        let profile = Fixture::new();
        let packages = profile.home.join("packages");
        let record = custom.json(
            "flows/.cleanup-legacy/journal/run.json",
            json!({"runId":"old"}),
        );
        let pending = profile.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"old"}),
        );
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect = || {
            super::collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };
        let protected = collect();
        assert!(protected.errors.is_empty(), "{:?}", protected.errors);
        assert!(protected.items.is_empty() && record.is_file() && pending.is_file());
        assert_eq!(protected.kept[0].kind.name(), "retired-journal");

        fs::remove_file(pending).unwrap();
        let reclaimed = collect();
        assert!(reclaimed.errors.is_empty(), "{:?}", reclaimed.errors);
        assert!(reclaimed.items[0].removed && !record.exists());
    }

    #[test]
    fn cleanup_preserves_an_unidentified_legacy_retirement_and_its_possible_reference() {
        let custom = Fixture::new();
        let profile = Fixture::new();
        let packages = profile.home.join("packages");
        let remaining = custom.file(
            "flows/.cleanup-partial/journal/events.jsonl",
            b"remaining journal evidence\n",
        );
        let interrupted_before_move = custom.home.join("flows/.cleanup-empty");
        fs::create_dir(&interrupted_before_move).unwrap();
        let pending = profile.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"old"}),
        );
        record_package_home(&custom.home, &packages, "old").unwrap();
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect = || {
            super::collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };
        let protected = collect();
        assert!(protected.errors.is_empty(), "{:?}", protected.errors);
        assert!(remaining.is_file() && pending.is_file());
        assert!(protected
            .kept
            .iter()
            .any(|item| item.kind == Kind::RetiredJournal));
        assert_eq!(protected.items.len(), 1);
        assert_eq!(protected.items[0].path, interrupted_before_move);
        assert!(protected.items[0].removed);

        fs::remove_file(pending).unwrap();
        let reclaimed = collect();
        assert!(reclaimed.errors.is_empty(), "{:?}", reclaimed.errors);
        assert_eq!(reclaimed.items.len(), 1);
        assert_eq!(
            reclaimed.freed,
            b"remaining journal evidence\n".len() as u64
        );
        assert!(reclaimed.items[0].removed && !remaining.exists());
    }

    #[test]
    fn check_cache_keeps_busy_and_existing_repositories() {
        let f = Fixture::new();
        let missing = f.root.join("missing-repository");
        let live = f.root.join("live-repository");
        fs::create_dir(&live).unwrap();
        for (slug, repo) in [("busy", &missing), ("gone", &missing), ("live", &live)] {
            f.json(
                &format!("flow-checks/{slug}/repository.json"),
                json!({"path": repo}),
            );
            f.file(&format!("flow-cache/{slug}/payload"), b"cache");
        }
        let report = f.report_with_slot(
            Options {
                apply: true,
                ..Options::default()
            },
            || Ok(vec![json!({"repoSlug":"busy"})]),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for slug in ["busy", "live"] {
            assert!(f.home.join("flow-checks").join(slug).exists());
            assert!(f.home.join("flow-cache").join(slug).exists());
        }
        assert!(!f.home.join("flow-checks/gone").exists());
        assert!(!f.home.join("flow-cache/gone").exists());
    }

    #[test]
    fn cleanup_removes_abandoned_check_stages_while_preserving_a_live_repository() {
        let f = Fixture::new();
        let live = f.file("flow-checks/live/.p-0123abcd/input", b"live stage");
        let abandoned = f.file("flow-checks/other/.p-deadbeef/input", b"old stage");
        let legacy = f.file("flow-checks/.p-0123abcd/input", b"old layout");
        let checkout = f.file("flow-checks/other/checkout/record", b"published checkout");
        let parked = f.file("flow-checks/other.cache/.p-0123abcd/input", b"parked cache");
        let options = || Options {
            apply: true,
            ..Options::default()
        };
        let report = f.report_with_slot(options(), || {
            Ok(vec![
                json!({"repoSlug":"unrelated"}),
                json!({"repoSlug":"live"}),
            ])
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].kind.name(), "check-stage");
        assert_eq!(report.freed, 9);
        assert!(!abandoned.exists());
        assert!(live.exists() && legacy.exists());

        let pid = std::process::id();
        let start = zodchi_core::process::process_start(pid);
        let old_receipt = f.json("locks/check-slot.json", json!({"pid":pid, "start":start}));
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 10);
        assert!(!live.exists() && legacy.exists());

        fs::remove_file(old_receipt).unwrap();
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 10);
        assert!(!legacy.exists());
        assert!(checkout.exists() && parked.exists());
    }

    #[test]
    fn cleanup_rechecks_the_check_slot_before_removing_a_stage() {
        let f = Fixture::new();
        let stage = f.file("flow-checks/repo/.p-deadbeef/input", b"candidate tree");
        let scanned = std::cell::Cell::new(false);
        let options = Options {
            apply: true,
            ..Options::default()
        };
        let report = f.report_with_slot(options, || {
            Ok(if scanned.replace(true) {
                vec![json!({"repoSlug":"repo"})]
            } else {
                Vec::new()
            })
        });
        assert!(report
            .errors
            .iter()
            .any(|error| error.contains("the repository holds the check slot")));
        assert!(!report.items[0].removed && stage.exists());
        assert_eq!(report.freed, 0);
    }

    #[test]
    fn claim_archival_takes_over_a_dead_owner_and_keeps_a_live_one() {
        let f = Fixture::new();
        let claim = f.json(
            "packages/repo/claim.json",
            json!({"run":"missing","status":"open"}),
        );
        let repo = claim.parent().unwrap();
        let pid = std::process::id();
        let start = zodchi_core::process::process_start(pid).unwrap();
        let mut guard = ClaimLock::acquire(repo).unwrap();
        guard.owner.file.rewind().unwrap();
        let written: Value = serde_json::from_reader(&guard.owner.file).unwrap();
        assert_eq!(written["pid"], pid);
        assert_eq!(written["start"], start);
        drop(guard);

        let lock = repo.join(".lock");
        fs::create_dir(&lock).unwrap();
        let identity = claim_lock_identity(&fs::symlink_metadata(&lock).unwrap());
        let receipt = |start: &str| json!({"pid":pid, "start":start, "directory":identity});
        f.json("packages/repo/.cleanup-claim-owner", receipt(&start));
        let options = || Options {
            claims: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options());
        assert!(report
            .errors
            .iter()
            .any(|e| e.contains(&format!("held by pid {pid}"))));
        assert!(claim.is_file() && lock.is_dir());

        #[cfg(unix)]
        {
            // Model a fork holding a duplicate descriptor during the live-owner refusal.
            let file = open_lock(&repo.join(".cleanup-claim-owner")).unwrap();
            file.try_lock().unwrap();
            let inherited = file.try_clone().unwrap();
            let attempt = ClaimLock::acquire_directory(repo, ClaimReceiptLease { file }).unwrap();
            assert!(matches!(attempt, ClaimLockAttempt::Busy(_)));
            let next = open_lock(&repo.join(".cleanup-claim-owner")).unwrap();
            next.try_lock().unwrap();
            next.unlock().unwrap();
            drop(inherited);
        }

        // The old process is gone even though its pid now identifies this test.
        f.json(
            "packages/repo/.cleanup-claim-owner",
            receipt("previous start"),
        );
        let report = f.report(options());
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        let moved = report.items[0].moved_to.as_ref().unwrap();
        assert!(moved.is_file());
        assert!(!claim.exists() && !lock.exists());
    }

    #[test]
    fn a_scratch_scan_failure_only_defers_the_affected_journal() {
        let f = Fixture::new();
        f.expired("blocked-scratch");
        f.expired("unaffected");
        let broken = f.file("flow-candidates/blocked-scratch", b"expected a directory");
        let journal = f.home.join("flows/blocked-scratch");
        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        let report = f.report(options);
        assert!(report.errors.iter().any(|e| e.contains("blocked-scratch")));
        assert!(report
            .kept
            .iter()
            .any(|item| item.path == journal && item.reason == SCRATCH_INCOMPLETE));
        assert!(journal.is_dir());
        assert!(!f.home.join("flows/unaffected").exists());

        fs::remove_file(broken).unwrap();
        let checkout = f.file("flow-candidates/blocked-scratch/payload", b"checkout");
        let retry = f.report(Options {
            journals: true,
            apply: true,
            ..Options::default()
        });
        assert!(retry.errors.is_empty(), "{:?}", retry.errors);
        assert!(!checkout.exists() && !journal.exists());
    }

    #[test]
    fn a_failed_scratch_removal_keeps_its_journal_until_cleanup_can_retry() {
        let f = Fixture::new();
        f.expired("blocked-scratch");
        f.expired("unaffected");
        let payload = f.file("flow-writers/blocked-scratch/payload", b"writer");
        let writer = payload.parent().unwrap();
        let journal = f.home.join("flows/blocked-scratch");
        let options = Options {
            journals: true,
            ..Options::default()
        };
        let mut report = f.report(options);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(planned(&report, writer) && planned(&report, &journal));

        #[cfg(windows)]
        let busy = {
            use std::os::windows::fs::OpenOptionsExt;
            // Allow metadata reads, but prevent deletion while this handle is open.
            OpenOptions::new()
                .read(true)
                .share_mode(0x3)
                .open(&payload)
                .unwrap()
        };
        #[cfg(not(windows))]
        let saved = {
            // Make the removal fail after the scan, independent of permissions or test user.
            let saved = f.root.join("saved-writer");
            fs::rename(writer, &saved).unwrap();
            fs::write(writer, b"expected a directory").unwrap();
            saved
        };

        let options = Options {
            journals: true,
            apply: true,
            ..Options::default()
        };
        apply(
            &f.home,
            None,
            &options,
            now_ms() - 14 * DAY_MS,
            &mut report,
            &|| Ok(Vec::new()),
        );
        assert_eq!(report.errors.len(), 2, "{:?}", report.errors);
        assert!(report.errors.iter().any(|e| e.contains(SCRATCH_INCOMPLETE)));
        assert!(writer.exists() && journal.is_dir());
        assert!(!f.home.join("flows/unaffected").exists());

        #[cfg(windows)]
        drop(busy);
        #[cfg(not(windows))]
        {
            fs::remove_file(writer).unwrap();
            fs::rename(saved, writer).unwrap();
        }
        let retry = f.report(options);
        assert!(retry.errors.is_empty(), "{:?}", retry.errors);
        assert!(retry
            .items
            .iter()
            .any(|item| item.path == writer && item.removed));
        assert!(!writer.exists() && !journal.exists());
    }

    #[test]
    fn worker_receipt_and_run_lock_prevent_apply_even_after_finished() {
        let f = Fixture::new();
        let pid = std::process::id();
        for (id, receipt) in [("worker", "worker.json"), ("lock-owner", "lock/owner.json")] {
            f.expired(id);
            f.json(&format!("flows/{id}/{receipt}"), json!({"pid":pid}));
            f.file(
                &format!("flow-writers/{id}/writer/dependency"),
                b"dependency",
            );
            f.file(&format!("flow-candidates/{id}/candidate"), b"checkout");
        }
        let report = f.report(Options {
            journals: true,
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        assert_eq!(
            report
                .kept
                .iter()
                .filter(|item| item.reason == LIVE)
                .count(),
            6
        );
    }

    #[test]
    fn old_dev_builds_are_pruned_around_the_selection_and_live_executable() {
        let f = Fixture::new();
        let commits: Vec<_> = ["a", "b", "c", "d", "e"].map(|c| c.repeat(40)).into();
        let paths: Vec<_> = commits
            .iter()
            .map(|commit| f.file(&format!("dev-builds/{commit}/bin/zodchi"), b"build"))
            .collect();
        f.json("dev-current.json", json!({"sourceCommit":commits[3]}));
        f.run(
            "pinned",
            json!({"buildCommit":commits[1]}),
            json!({"kind":"finished"}),
        );
        f.json("flows/pinned/result.json", json!({"approved":false}));
        f.run("running", json!({}), json!({"kind":"submitted"}));
        f.json(
            "flows/running/worker.json",
            json!({"pid":std::process::id(), "executable":paths[2].display().to_string()}),
        );
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(!paths[0].exists());
        assert!(paths[1..].iter().all(|path| path.is_file()));
    }

    #[test]
    fn stale_claims_and_pending_are_archived_without_changing_live_claims() {
        let f = Fixture::new();
        f.run("waiting", json!({}), json!({"kind":"waiting"}));
        let live = f.json(
            "packages/repo/live.json",
            json!({"run":"waiting", "status":"open"}),
        );
        let missing = f.json(
            "packages/repo/stale.json",
            json!({"run":"gone", "status":"open"}),
        );
        let legacy = f.json(
            "packages/repo/legacy.json",
            json!({"label":"legacy", "files":[], "status":"open"}),
        );
        let backup = f.file("packages/repo/legacy.json.bak-old", b"original");
        let pending = f.json(
            "packages/repo/applications/pending.json",
            json!({"runId":"gone"}),
        );
        let report = f.report(Options {
            apply: true,
            claims: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.items.len(), 3);
        assert_eq!(report.freed, 0);
        for path in [missing, legacy, pending] {
            assert!(!path.exists());
            let item = report.items.iter().find(|item| item.path == path).unwrap();
            let archive = item.moved_to.as_ref().unwrap();
            assert!(
                item.removed
                    && archive.starts_with(f.home.join("packages/.removed"))
                    && archive.is_file()
            );
        }
        assert!(live.is_file() && backup.is_file());
    }

    #[test]
    fn shared_package_records_require_evidence_of_their_journal_home() {
        let f = Fixture::new();
        let packages = f.home.join(PACKAGES);
        let other_home = f.root.join("custom-home");
        fs::create_dir(&other_home).unwrap();
        record_package_home(&f.home, &packages, "known-missing").unwrap();
        record_package_home(&other_home, &packages, "other-home").unwrap();
        record_package_home(&f.home, &packages, "conflicting").unwrap();
        record_package_home(&other_home, &packages, "conflicting").unwrap();

        let owned_claim = f.json("packages/owned/claim.json", json!({"run":"known-missing"}));
        let owned_pending = f.json(
            "packages/owned/applications/pending.json",
            json!({"runId":"known-missing"}),
        );
        let ambiguous_claim = f.json("packages/older/claim.json", json!({"run":"older-id"}));
        let ambiguous_pending = f.json(
            "packages/older/applications/pending.json",
            json!({"runId":"older-id"}),
        );
        let foreign = f.json("packages/other/claim.json", json!({"run":"other-home"}));
        let conflicting = f.json(
            "packages/conflicting/claim.json",
            json!({"run":"conflicting"}),
        );
        let legacy = f.json(
            "packages/older/no-id.json",
            json!({"status":"open", "label":"legacy"}),
        );
        let report = collect(
            &f.home,
            &f.temp,
            Some(&packages),
            &Options {
                apply: true,
                claims: true,
                ..Options::default()
            },
            || Ok(Vec::new()),
        );
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        for removed in [owned_claim, owned_pending, legacy] {
            assert!(!removed.exists());
            let moved = report
                .items
                .iter()
                .find(|item| item.path == removed)
                .unwrap();
            assert!(moved.removed && moved.moved_to.as_ref().unwrap().is_file());
        }
        for kept in [ambiguous_claim, ambiguous_pending, foreign, conflicting] {
            assert!(kept.is_file());
            assert!(report
                .kept
                .iter()
                .any(|item| item.path == kept && item.reason == AMBIGUOUS_HOME));
        }
    }

    #[test]
    fn custom_home_archives_only_its_confirmed_shared_records() {
        let profile = Fixture::new();
        let custom = Fixture::new();
        let packages = profile.home.join(PACKAGES);
        custom.expired("custom-run");
        record_package_home(&custom.home, &packages, "custom-run").unwrap();
        record_package_home(&profile.home, &packages, "foreign-run").unwrap();
        record_package_home(&profile.home, &packages, "conflicting-run").unwrap();
        record_package_home(&custom.home, &packages, "conflicting-run").unwrap();

        let claim = profile.json("packages/owned/claim.json", json!({"run":"custom-run"}));
        let pending = profile.json(
            "packages/owned/applications/pending.json",
            json!({"runId":"custom-run"}),
        );
        let foreign = profile.json(
            "packages/foreign/applications/pending.json",
            json!({"runId":"foreign-run"}),
        );
        let unconfirmed = profile.json(
            "packages/older/applications/pending.json",
            json!({"runId":"older-run"}),
        );
        let conflicting = profile.json(
            "packages/conflicting/claim.json",
            json!({"run":"conflicting-run"}),
        );
        let legacy = profile.json(
            "packages/older/claim.json",
            json!({"status":"open", "label":"legacy"}),
        );
        let options = Options {
            apply: true,
            claims: true,
            ..Options::default()
        };
        let collect_shared = || {
            collect(
                &custom.home,
                &custom.temp,
                Some(&packages),
                &options,
                || Ok(Vec::new()),
            )
        };

        let report = collect_shared();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert!(report.items.is_empty());
        assert!(claim.is_file() && pending.is_file());

        let journal = custom.home.join("flows/custom-run");
        fs::rename(&journal, custom.root.join("retired-journal")).unwrap();

        let contents = [&claim, &pending].map(|path| fs::read(path).unwrap());
        let report = collect_shared();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 0);
        assert_eq!(report.items.len(), 2);
        for (path, contents) in [claim, pending].into_iter().zip(contents) {
            assert!(!path.exists());
            let item = report.items.iter().find(|item| item.path == path).unwrap();
            let archive = item.moved_to.as_ref().unwrap();
            assert!(item.removed && archive.starts_with(packages.join(".removed")));
            assert_eq!(fs::read(archive).unwrap(), contents);
        }
        for kept in [foreign, unconfirmed, conflicting] {
            assert!(kept.is_file());
            assert!(report
                .kept
                .iter()
                .any(|item| item.path == kept && item.reason == AMBIGUOUS_HOME));
        }
        assert!(legacy.is_file());
    }

    #[test]
    fn an_external_directory_link_is_not_followed_for_size_or_removal() {
        let f = Fixture::new();
        f.expired("finished");
        let marker = f.file("flow-writers/finished/writer/payload", b"payload");
        let dir = marker.parent().unwrap();
        let outside = f.temp.join("external");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), b"outside the Zodchi home").unwrap();
        let link = dir.join("junction");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        create_junction(&link, &outside).expect("junction fixture unavailable");
        assert_eq!(
            fs::read(link.join("keep")).unwrap(),
            b"outside the Zodchi home"
        );
        let report = f.report(Options {
            apply: true,
            ..Options::default()
        });
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(report.freed, 7);
        assert!(!dir.exists());
        assert_eq!(
            fs::read(outside.join("keep")).unwrap(),
            b"outside the Zodchi home"
        );
    }
}
