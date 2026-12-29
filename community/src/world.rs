//! The real world of one run: the junior model, the files of the project and its checks.

use crate::ask::Refusal;
use crate::defaults::Baseline;
use crate::edits::Changed;
use crate::host::{self, Dirs, Isolation};
use crate::run::{Outcome, Reply, World};
use serde_json::{json, Value};
use std::collections::{hash_map::RandomState, HashSet};
use std::hash::BuildHasher;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use zodchi_disk::{Fault, Kind, Lock, Pin, Root};
use zodchi_patch::{Digest, RelPath};
use zodchi_profile::Profile;

/// The junior model: the text of a request in, its reply or the reason of a failure out.
pub type Model<'a> = Box<dyn FnMut(&str) -> Result<Reply, String> + 'a>;

pub struct Real<'a> {
    root: &'a Root,
    profile: &'a Profile,
    isolation: &'a Isolation,
    folders: Dirs<'a>,
    cancel: &'a AtomicBool,
    model: Model<'a>,
    before: Option<&'a Baseline>,
    /// Keep even an uncertain swap until we know the original is back.
    written: Vec<Changed>,
    residual: Vec<Changed>,
    /// Dropping the pin closes the file but never removes the backup.
    journal: Option<Pin>,
}

impl<'a> Real<'a> {
    pub fn new(
        root: &'a Root,
        profile: &'a Profile,
        isolation: &'a Isolation,
        folders: Dirs<'a>,
        cancel: &'a AtomicBool,
        model: Model<'a>,
    ) -> Self {
        Self {
            root,
            profile,
            isolation,
            folders,
            cancel,
            model,
            before: None,
            written: Vec::new(),
            residual: Vec::new(),
            journal: None,
        }
    }

    pub(crate) fn with_baseline(mut self, before: &'a Baseline) -> Self {
        self.before = Some(before);
        self
    }

    fn finish(&mut self) -> Result<(), String> {
        if let Some(pin) = self.journal.take() {
            forget(self.folders.locks, pin)?;
        }
        self.written.clear();
        Ok(())
    }
}

impl World for Real<'_> {
    fn ask(&mut self, text: &str) -> Result<Reply, String> {
        (self.model)(text)
    }

    /// Every file must still hold the text that was read before the first one is written.
    fn write(&mut self, files: &[Changed]) -> Result<(), String> {
        let mut pins = Vec::with_capacity(files.len());
        for file in files {
            pins.push((file, pinned(self.root, &file.path, &file.old)?));
        }
        if self.journal.is_some() {
            return Err("the previous edit still needs its undo record".to_owned());
        }
        let journal = self
            .journal
            .insert(note(self.root, self.folders.locks, files)?);
        for (file, pin) in pins {
            verified(self.folders.locks, journal)?;
            // A fault can follow the rename. Never infer that nothing happened from a
            // failed read; restore will distinguish old, new and unknown contents.
            self.written.push(file.clone());
            swap(self.root, pin, &file.new)?;
        }
        Ok(())
    }

    fn accept(&mut self) -> Result<(), String> {
        for file in &self.written {
            pinned(self.root, &file.path, &file.new)?;
        }
        self.finish()
    }

    /// A failed restore keeps both the journal and the uncertain files for a retry.
    fn restore(&mut self, _: &[Changed]) -> Result<(), String> {
        let mut reasons = Vec::new();
        let root = self.root;
        self.written.retain(|file| {
            if let Err(reason) = put_back(root, &file.path, &file.old, &file.new) {
                reasons.push(reason);
                return true;
            }
            false
        });
        if reasons.is_empty() {
            self.finish()
        } else {
            Err(format!(
                "Not restored: {}; undo record kept",
                reasons.join("; ")
            ))
        }
    }

    /// Reporting only verified edits must not discard the others from rollback.
    fn residual(&mut self) -> &[Changed] {
        self.residual = self
            .written
            .iter()
            .filter(|file| pinned(self.root, &file.path, &file.new).is_ok())
            .cloned()
            .collect();
        &self.residual
    }

    fn check(&mut self, ran: &mut Vec<String>) -> Outcome {
        let (profile, root, isolation) = (self.profile, self.root, self.isolation);
        let (folders, cancel) = (self.folders, self.cancel);
        let before = self.before;
        for file in &self.written {
            if let Err(reason) = pinned(self.root, &file.path, &file.new) {
                return Outcome::Unstarted(reason);
            }
        }
        let accepted = self.written.clone();
        let edit = host::Edit {
            files: &accepted,
            world: self,
        };
        host::compared(
            profile,
            root.path(),
            isolation,
            folders,
            cancel,
            (ran, before),
            Some(edit),
        )
    }

    fn cancelled(&mut self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

/// How old an edit of a stopped run may be to be put back, in seconds: later the user may have
/// looked at it and kept it.
const FRESH: u64 = 3_600;
const NOTE: u64 = 1 << 28;

/// An open handle may still accept writes after its directory was moved.
/// The next run must be able to find the backup at the same location.
fn available(folder: &Root) -> Result<(), String> {
    let identity = |root: &Root| {
        root.stat(Path::new(""))
            .map(|(_, stamp)| (stamp.volume, stamp.file))
    };
    let same = zodchi_disk::open(folder.path())
        .and_then(|current| Ok(identity(&current)? == identity(folder)?));
    match same {
        Ok(true) => Ok(()),
        Ok(false) => Err("the undo folder has been replaced".to_owned()),
        Err(fault) => Err(format!("cannot verify the undo folder: {fault}")),
    }
}

fn verified(folder: &Root, journal: &Pin) -> Result<(), String> {
    available(folder)?;
    unchanged(folder, journal).map_err(|reason| format!("cannot verify the undo record: {reason}"))
}

/// Publish one complete record before the first swap. Never replace another record,
/// even when it is unreadable or a previous run stopped before its first swap.
fn note(project: &Root, folder: &Root, files: &[Changed]) -> Result<Pin, String> {
    external(project, folder.path()).map_err(|error| error.reason)?;
    let name = named(project, "undo").map_err(|error| error.to_string())?;
    let entry = |file: &Changed| json!({"path": file.path, "old": file.old, "new": file.new});
    let files: Vec<Value> = files.iter().map(entry).collect();
    let record = json!({"at": now(), "files": files});
    if entries(&record).is_none() {
        return Err("cannot create a recoverable undo record".to_owned());
    }
    let text = record.to_string();
    if text.len() as u64 > NOTE {
        return Err("the undo record exceeds the recovery size limit".to_owned());
    }
    let unique = RandomState::new().hash_one(&name);
    let temp = format!(".zodchi-undo-{unique:016x}");
    let save = || -> Result<Pin, Fault> {
        let staged = folder.temporary(Path::new(&temp), text.as_bytes(), 0o600)?;
        let pin = staged.move_new(Path::new(&name))?;
        folder.sync(Path::new(""))?;
        Ok(pin)
    };
    available(folder)?;
    save().map_err(|fault| format!("cannot save undo record {name}: {fault}"))
}

/// Delete only our own unmodified record, after acceptance or complete rollback.
fn forget(folder: &Root, pin: Pin) -> Result<(), String> {
    unchanged(folder, &pin)?;
    folder
        .remove(pin)
        .map_err(|fault| format!("cannot remove undo record: {fault}"))
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.map_or(0, |since| since.as_secs())
}

/// Validate the whole record before touching the first file. Missing text is
/// never equivalent to an empty file, and a path must have just one original.
fn entries(record: &Value) -> Option<Vec<(&str, &str, &str)>> {
    zodchi_json::Node::root(record)
        .fields("at files", "")
        .ok()?;
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for file in record.get("files")?.as_array()? {
        zodchi_json::Node::root(file)
            .fields("path old new", "")
            .ok()?;
        let field = |key: &str| file.get(key)?.as_str();
        let path = field("path")?;
        let relative = RelPath::parse(path).ok()?;
        if !seen.insert(relative.key().to_owned()) {
            return None;
        }
        entries.push((path, field("old")?, field("new")?));
    }
    (!entries.is_empty()).then_some(entries)
}

fn blocked(reason: &str) -> Refusal {
    Refusal::new(
        "recovery",
        reason,
        "stop and inspect the undo record and the named files before retrying",
    )
}

/// Resolve the existing prefix without creating any missing directories.
pub(crate) fn destination(path: &Path) -> Result<std::path::PathBuf, Refusal> {
    let mut suffix = Vec::new();
    for parent in path.ancestors() {
        match zodchi_disk::resolve(parent) {
            Ok(mut resolved) => {
                resolved.extend(suffix.into_iter().rev());
                return Ok(resolved);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if let Some(name) = parent.file_name() {
                    suffix.push(name);
                    continue;
                }
                break;
            }
            Err(error) => return Err(blocked(&format!("cannot resolve undo folder: {error}"))),
        }
    }
    Err(blocked("cannot resolve the undo folder"))
}

pub(crate) fn external(project: &Root, path: &Path) -> Result<(), Refusal> {
    let project =
        zodchi_disk::resolve(project.path()).map_err(|error| blocked(&error.to_string()))?;
    if destination(path)?.starts_with(project) {
        return Err(blocked("the undo folder must be outside the project"));
    }
    Ok(())
}

pub(crate) fn pending(project: &Root, folder: &Root) -> Result<bool, Refusal> {
    let name = named(project, "undo").map_err(|error| blocked(&error.to_string()))?;
    match folder.stat(Path::new(&name)) {
        Ok(_) => Ok(true),
        Err(fault) if fault.kind == Kind::Missing => Ok(false),
        Err(fault) => Err(blocked(&fault.to_string())),
    }
}

/// Keep partial successes visible to the caller even if another file is in conflict.
pub fn recover(project: &Root, folder: &Root, back: &mut Vec<String>) -> Result<(), Refusal> {
    external(project, folder.path())?;
    let _guard = lock(project, folder)?;
    let name = named(project, "undo").map_err(|error| blocked(&error.to_string()))?;
    let record = folder.path().join(&name);
    let kept = |why: &str| blocked(&format!("undo record {} kept: {why}", record.display()));
    let mut pin = match folder.pin(Path::new(&name)) {
        Ok(pin) => pin,
        Err(fault) if fault.kind == Kind::Missing => return Ok(()),
        Err(fault) => return Err(kept(&fault.to_string())),
    };
    let mut bytes = Vec::new();
    pin.read(NOTE, &mut bytes)
        .map_err(|fault| kept(&fault.to_string()))?;
    let invalid = || kept("invalid undo record");
    let text = std::str::from_utf8(&bytes).map_err(|_| invalid())?;
    let note = zodchi_json::parse(text, NOTE as usize).map_err(|_| invalid())?;
    let at = note.get("at").and_then(Value::as_u64).ok_or_else(invalid)?;
    let entries = entries(&note).ok_or_else(invalid)?;
    if !now().checked_sub(at).is_some_and(|age| age <= FRESH) {
        let names: Vec<_> = entries.iter().map(|entry| entry.0).collect();
        let mut refusal = kept(&format!(
            "expired or future timestamp; files: {}",
            names.join(", ")
        ));
        refusal.next = "Stop. Ask the user to back up the record and the project files, compare them privately and decide which versions to keep. Only the user should move the record aside after resolving every file.".to_owned();
        return Err(refusal);
    }
    let mut errors = Vec::new();
    for (path, old, new) in entries {
        if let Err(reason) = verified(folder, &pin) {
            errors.push(reason);
            return Err(blocked(&errors.join("; ")));
        }
        match put_back(project, path, old, new) {
            Ok(true) => back.push(path.to_owned()),
            Ok(false) => {}
            Err(reason) => errors.push(reason),
        }
    }
    if !errors.is_empty() {
        return Err(kept(&errors.join("; ")));
    }
    forget(folder, pin).map_err(|reason| kept(&reason))
}

/// A kill can leave a file not yet swapped or already restored. Both are safe.
fn put_back(root: &Root, path: &str, old: &str, new: &str) -> Result<bool, String> {
    match pinned(root, path, new) {
        Ok(pin) => swap(root, pin, old).map(|()| true),
        Err(_) if pinned(root, path, old).is_ok() => Ok(false),
        Err(reason) => Err(reason),
    }
}

/// Pins a file of the project, without following a link, and proves its exact bytes.
fn pinned(root: &Root, path: &str, expected: &str) -> Result<Pin, String> {
    let relative = RelPath::parse(path).map_err(|error| format!("{path}: {}", error.reason))?;
    let mut pin = root
        .pin(Path::new(relative.as_str()))
        .map_err(|fault| format!("{path}: {fault}"))?;
    let size = expected.len() as u64;
    let same_size = pin.stamp().size == size;
    let mut bytes = Vec::new();
    if same_size {
        pin.read(size, &mut bytes)
            .map_err(|fault| format!("{path}: {fault}"))?;
    }
    if !same_size || bytes != expected.as_bytes() {
        return Err(format!("{path}: the file was changed by somebody else"));
    }
    Ok(pin)
}

/// The name can still refer to the same file after an in-place edit.
fn unchanged(root: &Root, pin: &Pin) -> Result<(), String> {
    let (_, stamp) = root.stat(pin.path()).map_err(|fault| fault.to_string())?;
    if stamp != *pin.stamp() {
        return Err(format!(
            "{}: the file changed since it was read",
            pin.path().display()
        ));
    }
    Ok(())
}

/// Replaces a pinned file through a temporary file of the same folder, keeping the mode.
fn swap(root: &Root, pin: Pin, text: &str) -> Result<(), String> {
    let unique = RandomState::new().hash_one(pin.path());
    let beside = pin
        .path()
        .with_file_name(format!(".zodchi-write-{unique:016x}"));
    let temporary = root
        .temporary(&beside, text.as_bytes(), pin.stamp().mode)
        .map_err(|fault| format!("{}: {fault}", pin.path().display()))?;
    unchanged(root, &pin)?;
    let placed = temporary.replace(pin).map_err(|fault| fault.to_string())?;
    root.sync(placed.path().parent().unwrap_or(Path::new("")))
        .map_err(|fault| format!("{}: {fault}", placed.path().display()))?;
    unchanged(root, &placed)
}

/// Opens a folder and makes what is missing of it; a denial stays `Kind::Denied`.
pub fn open_folder(path: &Path) -> Result<Root, Fault> {
    let opened = zodchi_disk::open(path);
    let missing = matches!(&opened, Err(fault) if fault.kind == Kind::Missing);
    let (true, Some(parent), Some(name)) = (missing, path.parent(), path.file_name()) else {
        return opened;
    };
    match open_folder(parent)?.make_folder(Path::new(name)) {
        // Somebody else may have made it in the meantime.
        Err(fault) if fault.kind != Kind::Exists => Err(fault),
        _ => zodchi_disk::open(path),
    }
}

/// The name of a file outside the project that belongs to it alone.
pub(crate) fn named(project: &Root, ending: &str) -> std::io::Result<String> {
    let resolved = zodchi_disk::resolve(project.path())?;
    let digest = Digest::of(resolved.as_os_str().as_encoded_bytes());
    Ok(format!("{digest}.{ending}"))
}

/// Holds the project for one run in `folder`; dropping the guard releases it.
pub fn lock(project: &Root, folder: &Root) -> Result<Lock, Refusal> {
    available(folder).map_err(|reason| blocked(&reason))?;
    let place = project.path().display().to_string();
    let name = named(project, "lock")
        .map_err(|error| Refusal::new(&place, &error.to_string(), "check the project folder"))?;
    folder
        .lock(Path::new(&name))
        .map_err(|fault| match fault.kind {
            Kind::Busy => Refusal::new(
                &place,
                "another run holds this project",
                "wait until it ends, then try again",
            ),
            _ => Refusal::new(&fault.place, &fault.reason, &fault.next),
        })
}
