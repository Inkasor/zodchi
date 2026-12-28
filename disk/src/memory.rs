use super::{fault, os, require, validate, Access, Entry, Fault, Kind, Result, Sort, Stamp};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::TryLockError;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

struct Mounts {
    active: AtomicBool,
    table: RwLock<Table>,
}

struct Table {
    next: u64,
    roots: Vec<Mounted>,
}

struct Mounted {
    at: PathBuf,
    root: Handle,
}

static MOUNTS: Mounts = Mounts {
    active: AtomicBool::new(false),
    table: RwLock::new(Table {
        next: 1_u64 << 63,
        roots: Vec::new(),
    }),
};

#[derive(Debug)]
pub struct Volume {
    id: u64,
}

impl Drop for Volume {
    fn drop(&mut self) {
        let mut table = MOUNTS.table.write().unwrap_or_else(PoisonError::into_inner);
        let removed = table
            .roots
            .iter()
            .position(|mounted| mounted.root.shared.id == self.id)
            .map(|index| table.roots.swap_remove(index));
        MOUNTS
            .active
            .store(!table.roots.is_empty(), Ordering::Release);
        drop(table);
        drop(removed);
    }
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn key(name: &OsStr) -> OsString {
    if cfg!(any(windows, target_os = "macos")) {
        name.to_string_lossy().to_lowercase().into()
    } else {
        name.to_owned()
    }
}

pub(super) fn strip<'a>(path: &'a Path, prefix: &Path) -> Option<&'a Path> {
    if !cfg!(any(windows, target_os = "macos")) {
        return path.strip_prefix(prefix).ok();
    }
    let mut parts = path.components();
    for wanted in prefix.components() {
        let actual = parts.next()?;
        let a = actual.as_os_str();
        let b = wanted.as_os_str();
        if a == b {
            continue;
        }
        let different = if a.as_encoded_bytes().is_ascii() && b.as_encoded_bytes().is_ascii() {
            !a.as_encoded_bytes()
                .eq_ignore_ascii_case(b.as_encoded_bytes())
        } else {
            key(a) != key(b)
        };
        if different {
            return None;
        }
    }
    Some(parts.as_path())
}

fn normalized(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(part.as_os_str()),
        }
    }
    result
}

fn invalid(path: &Path) -> Fault {
    fault(path, Kind::Path, "Invalid absolute path")
}

fn missing(path: &Path) -> Fault {
    fault(path, Kind::Missing, io::ErrorKind::NotFound)
}

fn exists(path: &Path) -> Fault {
    fault(path, Kind::Exists, io::ErrorKind::AlreadyExists)
}

pub(super) fn io_error(error: Fault) -> io::Error {
    let kind = match error.kind {
        Kind::Missing => io::ErrorKind::NotFound,
        Kind::Exists => io::ErrorKind::AlreadyExists,
        Kind::Special => io::ErrorKind::NotADirectory,
        Kind::NotEmpty => io::ErrorKind::DirectoryNotEmpty,
        Kind::Path => io::ErrorKind::InvalidInput,
        Kind::Busy => io::ErrorKind::WouldBlock,
        Kind::Denied => io::ErrorKind::PermissionDenied,
        Kind::Unsupported => io::ErrorKind::Unsupported,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

fn valid_mount(at: &Path) -> bool {
    let raw = at.as_os_str().as_encoded_bytes();
    at.is_absolute()
        && !raw.contains(&0)
        && !raw
            .split(|byte| os::separator(*byte))
            .any(|part| part == b"." || part == b"..")
        && at.components().all(|part| match part {
            Component::Normal(name) => os::valid(name),
            Component::Prefix(_) | Component::RootDir => true,
            _ => false,
        })
}

// Most volumes are siblings. Compare their last components before walking both paths.
fn overlap(a: &Path, b: &Path) -> bool {
    if let (Some(left), Some(right)) = (a.file_name(), b.file_name()) {
        let left = left.as_encoded_bytes();
        let right = right.as_encoded_bytes();
        if left.is_ascii()
            && right.is_ascii()
            && !left.eq_ignore_ascii_case(right)
            && a.parent().map(Path::as_os_str) == b.parent().map(Path::as_os_str)
        {
            return false;
        }
    }
    strip(a, b).is_some() || strip(b, a).is_some()
}
/// Mounts an empty folder until the returned volume is dropped.
pub fn mount(at: &Path) -> io::Result<Volume> {
    if !valid_mount(at) {
        return Err(io_error(invalid(at)));
    }
    let at = normalized(at);
    let mut table = MOUNTS.table.write().unwrap_or_else(PoisonError::into_inner);
    if table.roots.iter().any(|item| overlap(&at, &item.at)) {
        return Err(io_error(exists(&at)));
    }
    let id = table.next;
    table.next = id
        .checked_add(1)
        .ok_or_else(|| io::Error::other("Volume numbers exhausted"))?;
    let shared = Arc::new(Shared {
        id,
        gate: Mutex::new(()),
        clock: Mutex::new(Clock { time: 0, next: 1 }),
    });
    let root = Handle::new(shared, Sort::Folder, 0o755);
    table.roots.push(Mounted { at, root });
    MOUNTS.active.store(true, Ordering::Release);
    Ok(Volume { id })
}

struct Location {
    base: PathBuf,
    relative: PathBuf,
    root: Handle,
}

fn locate(path: &Path) -> Option<Location> {
    if !MOUNTS.active.load(Ordering::Acquire) || !path.is_absolute() {
        return None;
    }
    let path = normalized(path);
    let table = MOUNTS.table.read().unwrap_or_else(PoisonError::into_inner);
    let locate_in = |mounted: &Mounted| {
        let relative = strip(&path, &mounted.at)?;
        Some(Location {
            base: mounted.at.clone(),
            relative: relative.into(),
            root: mounted.root.clone(),
        })
    };
    // Normalized paths normally use the spelling of their mount. Check those first.
    let raw = path.as_os_str().as_encoded_bytes();
    table
        .roots
        .iter()
        .filter(|m| raw.starts_with(m.at.as_os_str().as_encoded_bytes()))
        .find_map(locate_in)
        .or_else(|| table.roots.iter().find_map(locate_in))
}

/// Whether the path is within a mounted volume, even if its name is absent.
pub fn holds(path: &Path) -> bool {
    locate(path).is_some()
}

fn location(path: &Path) -> io::Result<Location> {
    locate(path).ok_or_else(|| io_error(missing(path)))
}

impl Location {
    fn validate(&self, path: &Path, root: bool) -> Result<()> {
        validate(&self.relative, root).map_err(|e| fault(path, e.kind, e.reason))
    }

    fn parent<'a>(&'a self, path: &Path) -> Result<(Handle, &'a OsStr)> {
        self.validate(path, false)?;
        let leaf = self.relative.file_name().ok_or_else(|| invalid(path))?;
        let parent = self.relative.parent().ok_or_else(|| invalid(path))?;
        let dir = self.root.walk(path, parent)?;
        require(path, dir.describe().0, Sort::Folder)?;
        Ok((dir, leaf))
    }

    fn lookup(&self, path: &Path) -> Result<(PathBuf, Handle)> {
        self.validate(path, true)?;
        let mut real = self.base.clone();
        let mut file = self.root.clone();
        for name in self.relative.iter() {
            let child = file.find(path, name)?;
            real.push(&child.name);
            file = file.with_node(child.node);
        }
        Ok((real, file))
    }
}

pub(super) fn lookup(path: &Path) -> Option<Result<(PathBuf, Handle)>> {
    let at = locate(path)?;
    let _guard = at.root.guard();
    Some(at.lookup(path))
}

struct Shared {
    id: u64,
    // The gate spans checks and mutations, not calls to an output writer.
    gate: Mutex<()>,
    clock: Mutex<Clock>,
}

struct Clock {
    time: i128,
    next: u128,
}

impl Clock {
    fn tick(&mut self) -> i128 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        self.time = self
            .time
            .saturating_add(1)
            .max(i128::try_from(now).unwrap_or(i128::MAX));
        self.time
    }
}

impl Shared {
    fn tick(&self) -> i128 {
        locked(&self.clock).tick()
    }

    fn stamp(&self, mode: u32) -> Stamp {
        let mut clock = locked(&self.clock);
        let file = clock.next;
        clock.next = file.saturating_add(1);
        let now = clock.tick();
        Stamp {
            volume: self.id,
            file,
            links: 1,
            size: 0,
            modified: now,
            changed: now,
            created: now,
            mode: permissions(mode),
            uid: 0,
            gid: 0,
        }
    }
}

fn permissions(mode: u32) -> u32 {
    if cfg!(windows) {
        if mode & 0o222 == 0 {
            0o444
        } else {
            0o644
        }
    } else {
        mode & 0o7777
    }
}

type Node = Arc<Mutex<Data>>;

#[derive(Clone)]
struct Child {
    name: OsString,
    node: Node,
}

struct Data {
    sort: Sort,
    stamp: Stamp,
    bytes: Arc<[u8]>,
    children: BTreeMap<OsString, Child>,
    busy: bool,
}

impl Data {
    fn touch(&mut self, now: i128) {
        self.stamp.modified = now;
        self.stamp.changed = now;
    }
}

#[derive(Clone)]
pub(super) struct Handle {
    shared: Arc<Shared>,
    node: Node,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let data = locked(&self.node);
        f.debug_struct("Memory")
            .field("sort", &data.sort)
            .field("stamp", &data.stamp)
            .finish()
    }
}

impl Handle {
    fn new(shared: Arc<Shared>, sort: Sort, mode: u32) -> Self {
        let stamp = shared.stamp(mode);
        Self {
            shared,
            node: Arc::new(Mutex::new(Data {
                sort,
                stamp,
                bytes: Arc::default(),
                children: BTreeMap::new(),
                busy: false,
            })),
        }
    }

    fn with_node(&self, node: Node) -> Self {
        Self {
            shared: self.shared.clone(),
            node,
        }
    }

    pub(super) fn guard(&self) -> MutexGuard<'_, ()> {
        locked(&self.shared.gate)
    }

    pub(super) fn describe(&self) -> (Sort, Stamp) {
        let data = locked(&self.node);
        (data.sort, data.stamp)
    }

    pub(super) fn bytes(&self) -> Arc<[u8]> {
        locked(&self.node).bytes.clone()
    }

    fn find(&self, path: &Path, name: &OsStr) -> Result<Child> {
        let data = locked(&self.node);
        require(path, data.sort, Sort::Folder)?;
        data.children
            .get(&key(name))
            .cloned()
            .ok_or_else(|| missing(path))
    }

    pub(super) fn walk(&self, path: &Path, parts: &Path) -> Result<Self> {
        let mut current = self.clone();
        for name in parts.iter() {
            let child = current.find(path, name)?;
            current = current.with_node(child.node);
        }
        Ok(current)
    }

    pub(super) fn stat(&self, path: &Path, name: &OsStr) -> Result<(Sort, Stamp)> {
        let child = self.find(path, name)?;
        Ok(self.with_node(child.node).describe())
    }

    fn create(&self, path: &Path, name: &OsStr, sort: Sort, mode: u32) -> Result<Self> {
        let mut parent = locked(&self.node);
        let index = key(name);
        if parent.children.contains_key(&index) {
            return Err(exists(path));
        }
        let file = Self::new(self.shared.clone(), sort, mode);
        parent.children.insert(
            index,
            Child {
                name: name.to_owned(),
                node: file.node.clone(),
            },
        );
        parent.touch(self.shared.tick());
        Ok(file)
    }

    pub(super) fn mkdir(&self, path: &Path, name: &OsStr) -> Result<Self> {
        self.create(path, name, Sort::Folder, 0o755)
    }

    pub(super) fn open(&self, path: &Path, name: &OsStr, access: Access) -> Result<Self> {
        if access == Access::Stage {
            return self.create(path, name, Sort::File, 0o600);
        }
        match self.find(path, name) {
            Ok(child) => Ok(self.with_node(child.node)),
            Err(e) if e.kind == Kind::Missing && access == Access::Lock => {
                self.create(path, name, Sort::File, 0o600)
            }
            Err(e) => Err(e),
        }
    }

    pub(super) fn write(&self, bytes: &[u8], mode: Option<u32>) {
        let mut data = locked(&self.node);
        data.bytes = Arc::from(bytes);
        data.stamp.size = bytes.len() as u64;
        if let Some(mode) = mode {
            data.stamp.mode = permissions(mode);
        }
        data.touch(self.shared.tick());
    }

    pub(super) fn refresh(&self) {
        locked(&self.node).touch(self.shared.tick());
    }

    pub(super) fn list(&self, path: &Path, visit: &mut dyn FnMut(Entry) -> bool) -> Result<bool> {
        let data = locked(&self.node);
        require(path, data.sort, Sort::Folder)?;
        Ok(data.children.values().all(|child| {
            visit(Entry {
                name: child.name.clone(),
                sort: locked(&child.node).sort,
            })
        }))
    }

    pub(super) fn try_lock(&self) -> std::result::Result<(), TryLockError> {
        let mut data = locked(&self.node);
        if data.busy {
            return Err(TryLockError::WouldBlock);
        }
        data.busy = true;
        Ok(())
    }

    pub(super) fn unlock(&self) {
        let _guard = self.guard();
        locked(&self.node).busy = false;
    }

    fn detach(&self, name: &OsStr) -> Option<Child> {
        let mut parent = locked(&self.node);
        let child = parent.children.remove(&key(name))?;
        parent.touch(self.shared.tick());
        Some(child)
    }

    fn unlink(&self, node: Node) {
        // Drain descendants iteratively so deep trees do not exhaust the stack.
        let mut pending = vec![node];
        while let Some(node) = pending.pop() {
            let mut data = locked(&node);
            if !data.children.is_empty() {
                let children = std::mem::take(&mut data.children);
                pending.extend(children.into_values().map(|child| child.node));
                data.touch(self.shared.tick());
            }
            data.stamp.links = 0;
            data.stamp.changed = self.shared.tick();
        }
    }

    pub(super) fn remove(&self, path: &Path, name: &OsStr, folder: bool) -> Result<()> {
        if folder {
            let child = self.find(path, name)?;
            if !locked(&child.node).children.is_empty() {
                return Err(fault(
                    path,
                    Kind::NotEmpty,
                    io::ErrorKind::DirectoryNotEmpty,
                ));
            }
        }
        let child = self.detach(name).ok_or_else(|| missing(path))?;
        self.unlink(child.node);
        Ok(())
    }

    fn contains(&self, target: &Node) -> bool {
        let mut pending = vec![self.node.clone()];
        while let Some(node) = pending.pop() {
            if Arc::ptr_eq(&node, target) {
                return true;
            }
            let data = locked(&node);
            pending.extend(data.children.values().map(|child| child.node.clone()));
        }
        false
    }

    pub(super) fn rename(
        &self,
        path: &Path,
        old: &OsStr,
        dest: &Self,
        new: &OsStr,
        replace: bool,
    ) -> Result<()> {
        let source = self.find(path, old)?;
        let source_sort = locked(&source.node).sort;
        let index = key(new);
        let target = locked(&dest.node).children.get(&index).cloned();
        if let Some(target) = &target {
            let coincides = Arc::ptr_eq(&source.node, &target.node);
            if coincides && target.name == new {
                return if replace { Ok(()) } else { Err(exists(path)) };
            }
            if !coincides {
                if !replace {
                    return Err(exists(path));
                }
                let data = locked(&target.node);
                require(path, data.sort, source_sort)?;
                if !data.children.is_empty() {
                    return Err(fault(
                        path,
                        Kind::NotEmpty,
                        io::ErrorKind::DirectoryNotEmpty,
                    ));
                }
            }
        }
        if source_sort == Sort::Folder && self.with_node(source.node.clone()).contains(&dest.node) {
            return Err(invalid(path));
        }

        // All refusal paths precede the first tree mutation.
        let mut child = self.detach(old).ok_or_else(|| missing(path))?;
        child.name = new.to_owned();
        locked(&child.node).stamp.changed = self.shared.tick();
        let displaced = {
            let mut parent = locked(&dest.node);
            let previous = parent.children.insert(index, child);
            parent.touch(self.shared.tick());
            previous
        };
        if let Some(previous) = displaced {
            self.unlink(previous.node);
        }
        Ok(())
    }
}

/// Creates a file or changes its contents without changing its identity.
pub fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let at = location(path)?;
    let _guard = at.root.guard();
    if at.relative.as_os_str().is_empty() {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    let (dir, name) = at.parent(path).map_err(io_error)?;
    let file = match dir.find(path, name) {
        Ok(child) => dir.with_node(child.node),
        Err(e) if e.kind == Kind::Missing => dir
            .create(path, name, Sort::File, 0o644)
            .map_err(io_error)?,
        Err(e) => return Err(io_error(e)),
    };
    if file.describe().0 != Sort::File {
        return Err(io::ErrorKind::IsADirectory.into());
    }
    file.write(bytes, None);
    Ok(())
}

/// Creates all missing folders on the path.
pub fn folders(path: &Path) -> io::Result<()> {
    let at = location(path)?;
    let _guard = at.root.guard();
    at.validate(path, true).map_err(io_error)?;
    let mut dir = at.root.clone();
    for name in at.relative.iter() {
        dir = match dir.find(path, name) {
            Ok(child) => {
                let next = dir.with_node(child.node);
                require(path, next.describe().0, Sort::Folder).map_err(io_error)?;
                next
            }
            Err(e) if e.kind == Kind::Missing => dir.mkdir(path, name).map_err(io_error)?,
            Err(e) => return Err(io_error(e)),
        };
    }
    Ok(())
}

/// Removes a file or a folder and all its descendants.
pub fn erase(path: &Path) -> io::Result<()> {
    let at = location(path)?;
    let _guard = at.root.guard();
    let (dir, name) = at.parent(path).map_err(io_error)?;
    dir.remove(path, name, false).map_err(io_error)
}

/// Renames an object within one volume, replacing an existing file.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    let source = location(from)?;
    let target = location(to)?;
    if !Arc::ptr_eq(&source.root.shared, &target.root.shared) {
        return Err(io::ErrorKind::CrossesDevices.into());
    }
    let _guard = source.root.guard();
    let (a, old) = source.parent(from).map_err(io_error)?;
    let (b, new) = target.parent(to).map_err(io_error)?;
    a.rename(to, old, &b, new, true).map_err(io_error)
}
