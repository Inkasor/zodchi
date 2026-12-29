use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::MutexGuard;
use std::time::{Duration, Instant};

#[cfg(windows)]
pub use windows::ordinal_equal;

pub mod memory;
#[cfg(unix)]
#[allow(unsafe_code)]
mod unix;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(unix)]
use unix as os;
#[cfg(windows)]
use windows as os;

pub type Result<T> = std::result::Result<T, Fault>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Missing,
    Exists,
    Link,
    Names,
    Special,
    Busy,
    Denied,
    Changed,
    Limit,
    Path,
    NotEmpty,
    Unsupported,
    Io,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub kind: Kind,
    pub place: String,
    pub reason: String,
    pub next: String,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}. {}", self.place, self.reason, self.next)
    }
}

impl std::error::Error for Fault {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    pub volume: u64,
    pub file: u128,
    pub links: u64,
    pub size: u64,
    pub modified: i128,
    pub changed: i128,
    pub created: i128,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

impl Stamp {
    fn same(&self, other: &Self) -> bool {
        (self.volume, self.file) == (other.volume, other.file)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    File,
    Folder,
    Link,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: OsString,
    pub sort: Sort,
}

#[derive(Debug)]
enum Handle {
    Disk(File),
    Memory(memory::Handle),
}

impl Handle {
    fn guard(&self) -> Option<MutexGuard<'_, ()>> {
        match self {
            Self::Disk(_) => None,
            Self::Memory(file) => Some(file.guard()),
        }
    }

    fn duplicate(&self, p: &Path) -> Result<Self> {
        match self {
            Self::Disk(file) => file.try_clone().map(Self::Disk).map_err(|e| error(p, e)),
            Self::Memory(file) => Ok(Self::Memory(file.clone())),
        }
    }

    fn child(&self, p: &Path, leaf: &OsStr, access: Access) -> Result<Self> {
        match self {
            Self::Disk(dir) => retry(p, false, || os::open(dir, leaf, access)).map(Self::Disk),
            Self::Memory(dir) => dir.open(p, leaf, access).map(Self::Memory),
        }
    }

    fn kind(&self, p: &Path) -> Result<Sort> {
        match self {
            Self::Disk(file) => os::kind(file).map_err(|e| error(p, e)),
            Self::Memory(file) => Ok(file.describe().0),
        }
    }

    fn list(&self, p: &Path, visit: &mut dyn FnMut(Entry) -> bool) -> Result<bool> {
        match self {
            Self::Disk(dir) => os::list(dir, visit).map_err(|e| error(p, e)),
            Self::Memory(dir) => dir.list(p, visit),
        }
    }

    fn try_lock(&self) -> std::result::Result<(), TryLockError> {
        match self {
            Self::Disk(file) => file.try_lock(),
            Self::Memory(file) => file.try_lock(),
        }
    }

    fn unlock(&self) {
        match self {
            Self::Disk(file) => file.unlock().unwrap_or(()),
            Self::Memory(file) => file.unlock(),
        }
    }
}

#[derive(Debug)]
pub struct Root {
    path: PathBuf,
    dir: Handle,
    held: Option<(PathBuf, Handle)>,
    lasting: bool,
}

#[derive(Debug)]
pub struct Pin {
    path: PathBuf,
    file: Handle,
    stamp: Stamp,
}

/// An open file read by ranges. Others may still rename or remove it.
#[derive(Debug)]
pub struct Source {
    path: PathBuf,
    file: Handle,
    stamp: Stamp,
}

#[derive(Debug)]
pub struct Lock {
    file: Handle,
}

/// A staged file that owns its temporary name. Dropped or cleaned up, it
/// removes only that name, and only while the pin still matches; it never
/// follows links and never sweeps. Promoting it by `move_new` or `replace`
/// hands over the pin and never removes the destination, even on failure.
#[must_use]
pub struct Temporary<'a> {
    root: &'a Root,
    path: PathBuf,
    pin: Option<Pin>,
}

impl Temporary<'_> {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn cleanup(mut self) -> Result<()> {
        match self.pin.take() {
            Some(pin) => self.root.remove(pin),
            None => Ok(()),
        }
    }

    pub fn move_new(mut self, to: &Path) -> Result<Pin> {
        let Some(mut pin) = self.pin.take() else {
            return Err(fault(
                &self.path,
                Kind::Changed,
                "Temporary file is already released",
            ));
        };
        match self.root.move_new(&mut pin, to) {
            Ok(()) => Ok(pin),
            Err(error) => {
                self.abandon(pin);
                Err(error)
            }
        }
    }

    pub fn replace(mut self, over: Pin) -> Result<Pin> {
        let Some(mut pin) = self.pin.take() else {
            return Err(fault(
                &self.path,
                Kind::Changed,
                "Temporary file is already released",
            ));
        };
        match self.root.replace(&mut pin, over) {
            Ok(()) => Ok(pin),
            Err(error) => {
                self.abandon(pin);
                Err(error)
            }
        }
    }

    fn abandon(&self, pin: Pin) {
        if pin.path() == self.path.as_path() {
            let _ = self.root.remove(pin);
        }
    }
}

impl Drop for Temporary<'_> {
    fn drop(&mut self) {
        if let Some(pin) = self.pin.take() {
            let _ = self.root.remove(pin);
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // A child being started may still share the descriptor.
        self.file.unlock();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Folder,
    Read,
    Pin,
    Stage,
    Lock,
}

fn fault(p: &Path, kind: Kind, reason: impl fmt::Display) -> Fault {
    let next = match kind {
        Kind::Missing => "Check the name and its parent folders.",
        Kind::Exists => "Choose a free name.",
        Kind::Link => "Use a real file or folder instead of a link.",
        Kind::Names => "Use a file with exactly one hard name.",
        Kind::Special => "Check that the object has the required type.",
        Kind::Busy => "Close the other user of the file and retry.",
        Kind::Denied => "Check permissions and access restrictions.",
        Kind::Changed => "Inspect both versions and start from a fresh snapshot.",
        Kind::Limit => "Check the input against the configured limit.",
        Kind::Path => "Use ordinary relative names without dot components.",
        Kind::NotEmpty => "Inspect the remaining entries before removing the folder.",
        Kind::Unsupported => "Use a volume supporting the required atomic operation.",
        Kind::Io => "Check the device and the reported I/O error.",
    };
    Fault {
        kind,
        place: p.to_string_lossy().into_owned(),
        reason: reason.to_string(),
        next: next.into(),
    }
}

fn error(p: &Path, e: io::Error) -> Fault {
    fault(p, os::classify(&e), e)
}

fn retry<T>(p: &Path, changing: bool, mut action: impl FnMut() -> io::Result<T>) -> Result<T> {
    let start = Instant::now();
    let budget = Duration::from_millis(400);
    loop {
        match action() {
            Ok(value) => return Ok(value),
            Err(e) => {
                let kind = os::classify(&e);
                let transient = kind == Kind::Busy || (changing && os::retry_denied(&e));
                let left = budget.saturating_sub(start.elapsed());
                if !transient || left.is_zero() {
                    return Err(fault(p, kind, e));
                }
                std::thread::sleep(left.min(Duration::from_millis(10)));
            }
        }
    }
}

fn validate(p: &Path, root: bool) -> Result<()> {
    let raw = p.as_os_str().as_encoded_bytes();
    if raw.is_empty() && root {
        return Ok(());
    }
    // Components alone would silently normalize internal dots and separators.
    let invalid = raw
        .split(|b| os::separator(*b))
        .any(|part| part.is_empty() || part == b"." || part == b".." || part.contains(&0));
    if invalid
        || p.components().any(|part| match part {
            Component::Normal(name) => !os::valid(name),
            _ => true,
        })
    {
        return Err(fault(p, Kind::Path, "Invalid relative path"));
    }
    Ok(())
}

fn require(p: &Path, sort: Sort, wanted: Sort) -> Result<()> {
    if sort == wanted {
        Ok(())
    } else if sort == Sort::Link {
        Err(fault(p, Kind::Link, "A link cannot be followed"))
    } else {
        Err(fault(p, Kind::Special, "Unexpected filesystem object"))
    }
}

fn single(p: &Path, stamp: Stamp) -> Result<Stamp> {
    if stamp.links == 1 {
        Ok(stamp)
    } else {
        Err(fault(p, Kind::Names, "File has multiple or missing names"))
    }
}

fn describe(p: &Path, file: &Handle) -> Result<(Sort, Stamp)> {
    match file {
        Handle::Disk(file) => os::describe(file).map_err(|e| error(p, e)),
        Handle::Memory(file) => Ok(file.describe()),
    }
}

fn read_file(p: &Path, file: &mut Handle, limit: u64, out: &mut dyn Write) -> Result<Stamp> {
    let guard = file.guard();
    let (sort, before) = describe(p, file)?;
    require(p, sort, Sort::File)?;
    if before.size > limit {
        return Err(fault(p, Kind::Limit, "File exceeds the byte limit"));
    }
    let snapshot = match &*file {
        Handle::Disk(_) => None,
        Handle::Memory(file) => Some(file.bytes()),
    };
    // A writer may call back into the same volume.
    drop(guard);
    let mut cursor;
    let input: &mut dyn Read = match file {
        Handle::Disk(file) => {
            file.rewind().map_err(|e| error(p, e))?;
            file
        }
        Handle::Memory(_) => {
            cursor = io::Cursor::new(snapshot.unwrap_or_default());
            &mut cursor
        }
    };
    let mut source = input.take(before.size);
    let mut buffer = [0_u8; 32_768];
    let mut total = 0_u64;
    loop {
        let count = match source.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(error(p, e)),
        };
        let bytes = buffer
            .get(..count)
            .ok_or_else(|| fault(p, Kind::Io, "Invalid read length"))?;
        out.write_all(bytes).map_err(|e| fault(p, Kind::Io, e))?;
        total = total.saturating_add(count as u64);
    }
    let _guard = file.guard();
    let (_, after) = describe(p, file)?;
    if before != after || total != before.size {
        return Err(fault(p, Kind::Changed, "File changed while being read"));
    }
    Ok(after)
}

/// Canonical path with links resolved, as std::fs::canonicalize; inside a memory volume its own path.
pub fn resolve(path: &Path) -> io::Result<PathBuf> {
    match memory::lookup(path) {
        Some(found) => found.map(|(path, _)| path).map_err(memory::io_error),
        None => fs::canonicalize(path),
    }
}

/// The object at a path, not following a link at its end.
pub fn sort(path: &Path) -> io::Result<Sort> {
    if let Some(found) = memory::lookup(path) {
        return found
            .map(|(_, file)| file.describe().0)
            .map_err(memory::io_error);
    }
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_symlink() {
        Ok(Sort::Link)
    } else if metadata.is_dir() {
        Ok(Sort::Folder)
    } else if metadata.is_file() {
        Ok(Sort::File)
    } else {
        Ok(Sort::Other)
    }
}

pub fn open(path: &Path) -> Result<Root> {
    enter(path, true)
}

/// A root for files that need not survive a power cut: nothing is flushed,
/// every other guarantee stays.
pub fn open_fleeting(path: &Path) -> Result<Root> {
    enter(path, false)
}

fn enter(path: &Path, lasting: bool) -> Result<Root> {
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(fault(path, Kind::Path, "Root contains a NUL byte"));
    }
    let (real, dir) = match memory::lookup(path) {
        Some(found) => {
            let (real, dir) = found?;
            (real, Handle::Memory(dir))
        }
        None => {
            let real = retry(path, false, || fs::canonicalize(path))?;
            let dir = retry(path, false, || os::root(&real))?;
            (real, Handle::Disk(dir))
        }
    };
    require(path, describe(path, &dir)?.0, Sort::Folder)?;
    Ok(Root {
        path: os::display_path(real),
        dir,
        held: None,
        lasting,
    })
}

// Native backends borrow the directory without duplicating its descriptor.
struct Name<'a, D = &'a File> {
    dir: D,
    leaf: &'a OsStr,
}

type Place<'a> = Name<'a, Handle>;

impl Place<'_> {
    fn stat(&self, p: &Path) -> Result<(Sort, Stamp)> {
        match &self.dir {
            Handle::Disk(dir) => retry(p, false, || os::stat(dir, self.leaf)),
            Handle::Memory(dir) => dir.stat(p, self.leaf),
        }
    }

    fn native(&self, p: &Path) -> Result<Name<'_>> {
        match &self.dir {
            Handle::Disk(dir) => Ok(Name {
                dir,
                leaf: self.leaf,
            }),
            Handle::Memory(_) => Err(fault(p, Kind::Changed, "File belongs to another volume")),
        }
    }

    fn remove(&self, p: &Path, file: &Handle, folder: bool) -> Result<()> {
        match (&self.dir, file) {
            (Handle::Disk(dir), Handle::Disk(file)) => {
                retry(p, true, || os::remove(dir, self.leaf, file, folder))
            }
            (Handle::Memory(dir), Handle::Memory(_)) => dir.remove(p, self.leaf, folder),
            _ => Err(fault(p, Kind::Changed, "File belongs to another volume")),
        }
    }
}

fn same(p: &Path, name: &Place<'_>, expected: Stamp) -> Result<()> {
    let (sort, actual) = name.stat(p)?;
    if sort != Sort::File || !actual.same(&expected) {
        return Err(fault(
            p,
            Kind::Changed,
            "Name no longer identifies the pinned file",
        ));
    }
    single(p, actual).map(drop)
}

fn rename(
    p: &Path,
    file: &Handle,
    from: &Place<'_>,
    dest: &Place<'_>,
    replace: bool,
) -> Result<()> {
    match file {
        Handle::Disk(file) => {
            let from = from.native(p)?;
            let dest = dest.native(p)?;
            retry(p, true, || os::rename(file, &from, &dest, replace))
        }
        Handle::Memory(_) => match (&from.dir, &dest.dir) {
            (Handle::Memory(a), Handle::Memory(b)) => a.rename(p, from.leaf, b, dest.leaf, replace),
            _ => Err(fault(p, Kind::Changed, "File belongs to another volume")),
        },
    }
}

impl Root {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The same root with one folder kept open, so that reading many of its
    /// files does not open its parents again. Paths stay relative to the root.
    pub fn hold(&self, p: &Path) -> Result<Self> {
        let _guard = self.dir.guard();
        let folder = self.folder(p)?;
        Ok(Self {
            path: self.path.clone(),
            dir: self.dir.duplicate(p)?,
            held: Some((p.into(), folder)),
            lasting: self.lasting,
        })
    }

    /// The closest folder already open and the way from it.
    fn near<'a>(&'a self, parts: &'a Path) -> (&'a Path, &'a Handle) {
        self.held
            .as_ref()
            .and_then(|(at, dir)| {
                let rest = match dir {
                    Handle::Disk(_) => parts.strip_prefix(at).ok()?,
                    Handle::Memory(_) => memory::strip(parts, at)?,
                };
                Some((rest, dir))
            })
            .unwrap_or((parts, &self.dir))
    }

    /// A file by its whole path in one call, None where that call cannot tell.
    fn direct(&self, p: &Path, access: Access) -> Result<Option<Handle>> {
        validate(p, false)?;
        let (rest, start) = self.near(p);
        match start {
            Handle::Disk(dir) => os::reach(dir, rest, access)
                .transpose()
                .map(|file| file.map(Handle::Disk))
                .map_err(|e| error(p, e)),
            Handle::Memory(dir) => dir.walk(p, rest).map(Handle::Memory).map(Some),
        }
    }

    fn file(&self, p: &Path, access: Access) -> Result<Handle> {
        if let Some(file) = self.direct(p, access)? {
            return Ok(file);
        }
        let name = self.name(p)?;
        name.dir.child(p, name.leaf, access)
    }

    fn walk(&self, p: &Path, parts: &Path) -> Result<Handle> {
        let (rest, start) = self.near(parts);
        match start {
            Handle::Disk(file) => {
                if let Some(dir) = os::descend(file, rest) {
                    return Ok(Handle::Disk(dir));
                }
            }
            Handle::Memory(dir) => {
                let folder = dir.walk(p, rest)?;
                require(p, folder.describe().0, Sort::Folder)?;
                return Ok(Handle::Memory(folder));
            }
        }
        let mut dir = start.duplicate(p)?;
        for name in rest.iter() {
            let next = dir.child(p, name, Access::Folder)?;
            require(p, next.kind(p)?, Sort::Folder)?;
            dir = next;
        }
        Ok(dir)
    }

    fn name<'a>(&self, p: &'a Path) -> Result<Place<'a>> {
        validate(p, false)?;
        let leaf = p
            .file_name()
            .ok_or_else(|| fault(p, Kind::Path, "Missing final name"))?;
        let parent = p
            .parent()
            .ok_or_else(|| fault(p, Kind::Path, "Missing parent path"))?;
        Ok(Name {
            dir: self.walk(p, parent)?,
            leaf,
        })
    }

    fn folder(&self, p: &Path) -> Result<Handle> {
        validate(p, true)?;
        self.walk(p, p)
    }

    /// A name in the folder of another one, which is then not opened again.
    fn beside<'a>(&self, p: &'a Path, other: &Path, known: &Place<'_>) -> Result<Place<'a>> {
        if p.parent() != other.parent() {
            return self.name(p);
        }
        validate(p, false)?;
        let leaf = p
            .file_name()
            .ok_or_else(|| fault(p, Kind::Path, "Missing final name"))?;
        let dir = known.dir.duplicate(p)?;
        Ok(Name { dir, leaf })
    }

    fn checked<'a>(&self, p: &'a Path, expected: Stamp) -> Result<Place<'a>> {
        let name = self.name(p)?;
        same(p, &name, expected)?;
        Ok(name)
    }

    pub fn stat(&self, p: &Path) -> Result<(Sort, Stamp)> {
        let _guard = self.dir.guard();
        if p.as_os_str().is_empty() {
            return describe(p, &self.dir);
        }
        if let Some(file) = self.direct(p, Access::Folder)? {
            return describe(p, &file);
        }
        self.name(p)?.stat(p)
    }

    pub fn read(&self, p: &Path, limit: u64, out: &mut dyn Write) -> Result<Stamp> {
        let mut file = {
            let _guard = self.dir.guard();
            self.file(p, Access::Read)?
        };
        read_file(p, &mut file, limit, out)
    }

    pub fn source(&self, p: &Path) -> Result<Source> {
        let _guard = self.dir.guard();
        let file = self.file(p, Access::Read)?;
        let (sort, stamp) = describe(p, &file)?;
        require(p, sort, Sort::File)?;
        Ok(Source {
            path: p.into(),
            file,
            stamp,
        })
    }

    pub fn list(&self, p: &Path, limit: usize) -> Result<Vec<Entry>> {
        self.listing(p, limit, true)
    }
    pub fn sample(&self, p: &Path, limit: usize) -> Result<Vec<Entry>> {
        self.listing(p, limit, false)
    }
    fn listing(&self, p: &Path, limit: usize, strict: bool) -> Result<Vec<Entry>> {
        let _guard = self.dir.guard();
        let dir = self.folder(p)?;
        let mut entries = Vec::new();
        let complete = dir.list(p, &mut |entry| {
            if entries.len() >= limit {
                return false;
            }
            entries.push(entry);
            true
        })?;
        if !complete && strict {
            return Err(fault(p, Kind::Limit, "Folder exceeds the entry limit"));
        }
        entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }

    pub fn pin(&self, p: &Path) -> Result<Pin> {
        let _guard = self.dir.guard();
        let file = self.file(p, Access::Pin)?;
        let (sort, stamp) = describe(p, &file)?;
        require(p, sort, Sort::File)?;
        Ok(Pin {
            file,
            stamp: single(p, stamp)?,
            path: p.into(),
        })
    }

    pub fn stage(&self, p: &Path, bytes: &[u8], mode: u32) -> Result<Pin> {
        self.stage_inner(p, bytes, mode, None)
    }

    /// Stage a file whose name is removed again unless it is promoted.
    pub fn temporary(&self, p: &Path, bytes: &[u8], mode: u32) -> Result<Temporary<'_>> {
        let pin = self.stage(p, bytes, mode)?;
        Ok(Temporary {
            root: self,
            path: p.to_path_buf(),
            pin: Some(pin),
        })
    }

    /// Stage a new disk file with the given modification time.
    /// In-memory volumes do not support this operation.
    pub fn stage_modified(
        &self,
        p: &Path,
        bytes: &[u8],
        mode: u32,
        modified: std::time::SystemTime,
    ) -> Result<Pin> {
        self.stage_inner(p, bytes, mode, Some(modified))
    }

    fn stage_inner(
        &self,
        p: &Path,
        bytes: &[u8],
        mode: u32,
        modified: Option<std::time::SystemTime>,
    ) -> Result<Pin> {
        let _guard = self.dir.guard();
        let name = self.name(p)?;
        if modified.is_some() && matches!(&name.dir, Handle::Memory(_)) {
            return Err(fault(
                p,
                Kind::Unsupported,
                "Staging with a modification time requires a disk file",
            ));
        }
        let mut file = name.dir.child(p, name.leaf, Access::Stage)?;
        let mut write = || -> Result<Stamp> {
            match &mut file {
                Handle::Disk(file) => {
                    file.write_all(bytes).map_err(|e| error(p, e))?;
                    os::mode(file, mode).map_err(|e| error(p, e))?;
                    if let Some(modified) = modified {
                        file.set_modified(modified).map_err(|e| error(p, e))?;
                    }
                    if self.lasting {
                        file.sync_all().map_err(|e| error(p, e))?;
                    }
                }
                Handle::Memory(file) => file.write(bytes, Some(mode)),
            }
            single(p, describe(p, &file)?.1)
        };
        let stamp = match write() {
            Ok(stamp) => stamp,
            Err(mut failure) => {
                if let (Handle::Disk(dir), Handle::Disk(file)) = (&name.dir, &file) {
                    if let Err(e) = os::cleanup(dir, name.leaf, file) {
                        failure.reason.push_str(&format!("; cleanup failed: {e}"));
                    }
                }
                return Err(failure);
            }
        };
        Ok(Pin {
            path: p.into(),
            file,
            stamp,
        })
    }

    pub fn move_new(&self, pin: &mut Pin, to: &Path) -> Result<()> {
        let _guard = self.dir.guard();
        let dest = self.name(to)?;
        let from = self.beside(&pin.path, to, &dest)?;
        same(&pin.path, &from, pin.stamp)?;
        rename(to, &pin.file, &from, &dest, false)?;
        if os::VERIFY_MOVE {
            if let Handle::Disk(file) = &pin.file {
                let dest = dest.native(to)?;
                let from = from.native(to)?;
                let actual = os::stat(dest.dir, dest.leaf);
                match actual {
                    Ok((Sort::File, stamp)) if stamp.same(&pin.stamp) => {}
                    Ok(_) => {
                        let mut reason = "A different file was moved".to_owned();
                        if let Err(e) = os::rename(file, &dest, &from, false) {
                            reason.push_str(&format!(
                                "; could not restore {} to {}: {e}",
                                to.display(),
                                pin.path.display()
                            ));
                        }
                        return Err(fault(to, Kind::Changed, reason));
                    }
                    Err(e) => {
                        return Err(fault(
                            to,
                            Kind::Changed,
                            format!("Cannot verify move from {}: {e}", pin.path.display()),
                        ));
                    }
                }
            }
        }
        pin.path = to.into();
        pin.stamp = describe(to, &pin.file)?.1;
        Ok(())
    }

    /// Dates the file as changed now: build tools compare times and would keep a stale result.
    pub fn touch(&self, pin: &mut Pin) -> Result<()> {
        let _guard = self.dir.guard();
        match &pin.file {
            Handle::Disk(file) => os::touch(file).map_err(|e| error(&pin.path, e))?,
            Handle::Memory(file) => file.refresh(),
        }
        pin.stamp = describe(&pin.path, &pin.file)?.1;
        Ok(())
    }

    /// Only for files whose writers all honor the same exclusive lock.
    pub fn replace(&self, staged: &mut Pin, over: Pin) -> Result<()> {
        let _guard = self.dir.guard();
        let Pin { path, stamp, file } = over;
        let from = self.checked(&staged.path, staged.stamp)?;
        // Read the descriptor from the pinned destination, never by reopening its path.
        #[cfg(windows)]
        if let (Handle::Disk(old), Handle::Disk(new)) = (&file, &staged.file) {
            let target = os::security(old).map_err(|e| error(&path, e))?;
            os::apply_security(new, &target).map_err(|e| error(&path, e))?;
        }
        // Windows cannot replace a destination held against deletion.
        drop(file);
        let dest = self.beside(&path, &staged.path, &from)?;
        same(&path, &dest, stamp)?;
        if staged.stamp.same(&stamp) {
            return Err(fault(
                &path,
                Kind::Exists,
                "Source and destination coincide",
            ));
        }
        rename(&path, &staged.file, &from, &dest, true)?;
        staged.path = path;
        staged.stamp = describe(&staged.path, &staged.file)?.1;
        Ok(())
    }

    pub fn remove(&self, pin: Pin) -> Result<()> {
        let _guard = self.dir.guard();
        let name = self.checked(&pin.path, pin.stamp)?;
        name.remove(&pin.path, &pin.file, false)
    }

    pub fn make_folder(&self, p: &Path) -> Result<()> {
        let _guard = self.dir.guard();
        let name = self.name(p)?;
        match &name.dir {
            Handle::Disk(dir) => retry(p, false, || os::mkdir(dir, name.leaf)),
            Handle::Memory(dir) => dir.mkdir(p, name.leaf).map(drop),
        }
    }

    pub fn remove_folder(&self, p: &Path) -> Result<()> {
        let _guard = self.dir.guard();
        let name = self.name(p)?;
        let dir = name.dir.child(p, name.leaf, Access::Folder)?;
        require(p, describe(p, &dir)?.0, Sort::Folder)?;
        name.remove(p, &dir, true)
    }

    pub fn sync(&self, p: &Path) -> Result<()> {
        let _guard = self.dir.guard();
        let dir = self.folder(p)?;
        if self.lasting {
            if let Handle::Disk(dir) = &dir {
                retry(p, false, || os::sync(dir))?;
            }
        }
        Ok(())
    }

    pub fn lock(&self, p: &Path) -> Result<Lock> {
        let _guard = self.dir.guard();
        let mut last = fault(p, Kind::Changed, "Lock name keeps changing");
        for _ in 0..8 {
            let name = self.name(p)?;
            let opened = match &name.dir {
                Handle::Disk(dir) => os::open(dir, name.leaf, Access::Lock)
                    .map(Handle::Disk)
                    .map_err(|e| error(p, e)),
                Handle::Memory(dir) => dir.open(p, name.leaf, Access::Lock).map(Handle::Memory),
            };
            let file = match opened {
                Ok(file) => file,
                // A lost parent is told apart by the walk of the next round.
                Err(e) if e.kind == Kind::Missing => {
                    last = e;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let (sort, stamp) = describe(p, &file)?;
            require(p, sort, Sort::File)?;
            single(p, stamp)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => {
                    return Err(fault(p, Kind::Busy, "Exclusive lock is already held"));
                }
                Err(TryLockError::Error(e)) => return Err(error(p, e)),
            }
            // Walks again: the folder itself may have been swapped.
            match self.checked(p, stamp) {
                Ok(_) => return Ok(Lock { file }),
                Err(e) if matches!(e.kind, Kind::Missing | Kind::Changed) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }
}

impl Source {
    pub fn stamp(&self) -> &Stamp {
        &self.stamp
    }

    /// Gives exactly `len` bytes of the file as it was when opened.
    pub fn read_at(&self, offset: u64, len: u64, out: &mut dyn Write) -> Result<()> {
        let p = &self.path;
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.stamp.size)
        {
            return Err(fault(p, Kind::Limit, "Range is outside the file"));
        }
        let snapshot = match &self.file {
            Handle::Disk(_) => None,
            Handle::Memory(file) => {
                let _guard = file.guard();
                Some(file.bytes())
            }
        };
        let mut buffer = [0_u8; 32_768];
        let (mut at, mut left) = (offset, len);
        while left > 0 {
            let want = usize::try_from(left).unwrap_or(usize::MAX);
            let part = buffer.get_mut(..want.min(32_768)).unwrap_or_default();
            let read = match &self.file {
                Handle::Disk(file) => os::read_at(file, part, at),
                Handle::Memory(_) => {
                    let start = usize::try_from(at).unwrap_or(usize::MAX);
                    snapshot
                        .as_deref()
                        .and_then(|bytes| bytes.get(start..))
                        .unwrap_or_default()
                        .read(part)
                }
            };
            let count = match read {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(error(p, e)),
            };
            let bytes = part
                .get(..count)
                .ok_or_else(|| fault(p, Kind::Io, "Invalid read length"))?;
            out.write_all(bytes).map_err(|e| fault(p, Kind::Io, e))?;
            at = at.saturating_add(count as u64);
            left = left.saturating_sub(count as u64);
        }
        let _guard = self.file.guard();
        if left > 0 || describe(p, &self.file)?.1 != self.stamp {
            return Err(fault(p, Kind::Changed, "File changed while being read"));
        }
        Ok(())
    }
}

impl Pin {
    pub fn stamp(&self) -> &Stamp {
        &self.stamp
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&mut self, limit: u64, out: &mut dyn Write) -> Result<Stamp> {
        read_file(&self.path, &mut self.file, limit, out)
    }
}
