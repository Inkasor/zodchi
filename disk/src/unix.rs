use super::{Access, Entry, Kind, Name, Sort, Stamp};
use std::ffi::{c_char, c_int, c_void, CStr, CString, OsStr, OsString};
use std::fs::{File, OpenOptions, Permissions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::ptr;

#[cfg(not(all(
    any(target_os = "linux", target_os = "macos"),
    any(target_arch = "x86_64", target_arch = "aarch64")
)))]
compile_error!("Unsupported Unix ABI");

pub(super) const VERIFY_MOVE: bool = true;

#[cfg(target_os = "linux")]
mod abi {
    pub const CLOEXEC: i32 = 0x80000;
    pub const NONBLOCK: i32 = 0x800;
    pub const CREATE: i32 = 0x40;
    pub const EXCL: i32 = 0x80;
    pub const INSPECT: i32 = 0x200000;
    pub const REMOVEDIR: i32 = 0x200;
    pub const LOOP: i32 = 40;
    pub const NOTEMPTY: i32 = 39;
    pub const NOTSUP: i32 = 95;
    pub const NOSYS: i32 = 38;
    #[cfg(target_arch = "x86_64")]
    pub const DIRECTORY: i32 = 0x10000;
    #[cfg(target_arch = "x86_64")]
    pub const NOFOLLOW: i32 = 0x20000;
    #[cfg(target_arch = "aarch64")]
    pub const DIRECTORY: i32 = 0x4000;
    #[cfg(target_arch = "aarch64")]
    pub const NOFOLLOW: i32 = 0x8000;

    #[repr(C)]
    pub struct Dirent {
        pub ino: u64,
        pub offset: i64,
        pub length: u16,
        pub kind: u8,
        pub name: [u8; 256],
    }
}

#[cfg(target_os = "macos")]
mod abi {
    pub const CLOEXEC: i32 = 0x1000000;
    pub const NONBLOCK: i32 = 0x4;
    pub const CREATE: i32 = 0x200;
    pub const EXCL: i32 = 0x800;
    pub const INSPECT: i32 = 0x200000;
    pub const REMOVEDIR: i32 = 0x80;
    pub const LOOP: i32 = 62;
    pub const NOTEMPTY: i32 = 66;
    pub const NOTSUP: i32 = 45;
    pub const NOSYS: i32 = 78;
    pub const DIRECTORY: i32 = 0x100000;
    pub const NOFOLLOW: i32 = 0x100;

    #[repr(C)]
    pub struct Dirent {
        pub ino: u64,
        pub offset: u64,
        pub length: u16,
        pub name_len: u16,
        pub kind: u8,
        pub name: [u8; 1024],
    }
}

use abi::*;

unsafe extern "C" {
    fn openat(dir: c_int, name: *const c_char, flags: c_int, ...) -> c_int;
    fn mkdirat(dir: c_int, name: *const c_char, mode: u32) -> c_int;
    fn unlinkat(dir: c_int, name: *const c_char, flags: c_int) -> c_int;
    fn readlinkat(dir: c_int, name: *const c_char, buf: *mut c_char, size: usize) -> isize;
    fn renameat(a: c_int, from: *const c_char, b: c_int, to: *const c_char) -> c_int;
    #[cfg(target_os = "linux")]
    fn renameat2(a: c_int, from: *const c_char, b: c_int, to: *const c_char, flags: u32) -> c_int;
    #[cfg(target_os = "macos")]
    fn renameatx_np(
        a: c_int,
        from: *const c_char,
        b: c_int,
        to: *const c_char,
        flags: u32,
    ) -> c_int;
    // On Intel macOS both ends of the directory stream must use the 64-bit inode ABI.
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "fdopendir$INODE64"
    )]
    fn fdopendir(fd: c_int) -> *mut c_void;
    #[cfg_attr(
        all(target_os = "macos", target_arch = "x86_64"),
        link_name = "readdir$INODE64"
    )]
    fn readdir(dir: *mut c_void) -> *mut Dirent;
    fn closedir(dir: *mut c_void) -> c_int;
    #[cfg_attr(target_os = "linux", link_name = "__errno_location")]
    #[cfg_attr(target_os = "macos", link_name = "__error")]
    fn errno_location() -> *mut c_int;
}

pub(super) fn separator(b: u8) -> bool {
    b == b'/'
}

pub(super) fn valid(_: &OsStr) -> bool {
    true
}

pub(super) fn display_path(path: PathBuf) -> PathBuf {
    path
}

pub(super) fn retry_denied(_: &io::Error) -> bool {
    false
}

pub(super) fn classify(e: &io::Error) -> Kind {
    match e.raw_os_error() {
        Some(2) => Kind::Missing,
        Some(17) => Kind::Exists,
        Some(LOOP) => Kind::Link,
        Some(1 | 13 | 30) => Kind::Denied,
        Some(6 | 19 | 20 | 21) => Kind::Special,
        Some(16 | 26) => Kind::Busy,
        Some(NOTEMPTY) => Kind::NotEmpty,
        Some(18 | NOSYS | NOTSUP) => Kind::Unsupported,
        #[cfg(target_os = "macos")]
        Some(102) => Kind::Special,
        _ => Kind::Io,
    }
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn status(n: c_int) -> io::Result<()> {
    if n == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(super) fn root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY | NOFOLLOW | CLOEXEC | NONBLOCK)
        .open(path)
}

fn at(dir: &File, name: &CStr, flags: i32) -> io::Result<File> {
    // On macOS the two flags exclude each other: one opens the link itself, one refuses it.
    let flags = if cfg!(target_os = "macos") && flags == INSPECT {
        flags
    } else {
        flags | NOFOLLOW
    };
    let fd = dir.as_raw_fd();
    // SAFETY: The directory and terminated name live through the variadic call.
    let result = unsafe { openat(fd, name.as_ptr(), flags | CLOEXEC | NONBLOCK, 0o600_u32) };
    if result >= 0 {
        // SAFETY: A successful openat transfers a fresh descriptor.
        return Ok(unsafe { File::from_raw_fd(result) });
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(20) {
        let mut byte = 0;
        // SAFETY: One writable byte suffices to distinguish a link.
        if unsafe { readlinkat(fd, name.as_ptr(), &mut byte, 1) } >= 0 {
            return Err(io::Error::from_raw_os_error(LOOP));
        }
    }
    Err(e)
}

/// No single call walks a chain without passing links on every supported system.
pub(super) fn descend(_: &File, _: &Path) -> Option<File> {
    None
}

pub(super) fn reach(_: &File, _: &Path, _: Access) -> Option<io::Result<File>> {
    None
}

pub(super) fn open(dir: &File, name: &OsStr, access: Access) -> io::Result<File> {
    let name = c_name(name)?;
    let flags = match access {
        Access::Folder => DIRECTORY,
        Access::Read | Access::Pin => 0,
        Access::Stage => 2 | CREATE | EXCL,
        Access::Lock => 2 | CREATE,
    };
    match at(dir, &name, flags) {
        #[cfg(target_os = "macos")]
        Err(e) if e.raw_os_error() == Some(NOTSUP) => Err(io::Error::from_raw_os_error(6)),
        result => result,
    }
}

fn nanos(seconds: i64, fraction: i64) -> i128 {
    i128::from(seconds)
        .saturating_mul(1_000_000_000)
        .saturating_add(i128::from(fraction))
}

pub(super) fn kind(file: &File) -> io::Result<Sort> {
    describe(file).map(|(sort, _)| sort)
}

pub(super) fn describe(file: &File) -> io::Result<(Sort, Stamp)> {
    let m = file.metadata()?;
    let sort = if m.is_symlink() {
        Sort::Link
    } else if m.is_dir() {
        Sort::Folder
    } else if m.is_file() {
        Sort::File
    } else {
        Sort::Other
    };
    let stamp = Stamp {
        volume: m.dev(),
        file: u128::from(m.ino()),
        links: m.nlink(),
        size: m.size(),
        modified: nanos(m.mtime(), m.mtime_nsec()),
        changed: nanos(m.ctime(), m.ctime_nsec()),
        created: 0,
        mode: m.mode() & 0o7777,
        uid: m.uid(),
        gid: m.gid(),
    };
    Ok((sort, stamp))
}

pub(super) fn stat(dir: &File, name: &OsStr) -> io::Result<(Sort, Stamp)> {
    let c = c_name(name)?;
    match at(dir, &c, INSPECT) {
        Ok(file) => describe(&file),
        #[cfg(target_os = "macos")]
        Err(e) if matches!(e.raw_os_error(), Some(6 | NOTSUP | 102)) => {
            let mut inode = None;
            scan(dir, &mut |entry, kind, ino| {
                if entry == name && kind == 12 {
                    inode = Some(ino);
                    false
                } else {
                    true
                }
            })?;
            let file = inode.ok_or(e)?;
            Ok((
                Sort::Other,
                Stamp {
                    volume: dir.metadata()?.dev(),
                    file: file.into(),
                    links: 1,
                    size: 0,
                    modified: 0,
                    changed: 0,
                    created: 0,
                    mode: 0,
                    uid: 0,
                    gid: 0,
                },
            ))
        }
        Err(e) => Err(e),
    }
}

struct Stream(*mut c_void);

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: The stream owns its descriptor and is closed exactly once.
        unsafe {
            closedir(self.0);
        }
    }
}

fn scan(dir: &File, visit: &mut dyn FnMut(OsString, u8, u64) -> bool) -> io::Result<bool> {
    // A duplicate descriptor would share the enumeration cursor.
    let fd = at(dir, c".", DIRECTORY)?.into_raw_fd();
    // SAFETY: fd is an owned, readable directory descriptor.
    let raw = unsafe { fdopendir(fd) };
    if raw.is_null() {
        let e = io::Error::last_os_error();
        // SAFETY: Failed fdopendir leaves ownership with the caller.
        drop(unsafe { File::from_raw_fd(fd) });
        return Err(e);
    }
    let stream = Stream(raw);
    loop {
        // SAFETY: errno is thread-local and the stream stays live during readdir.
        let (entry, code) = unsafe {
            let errno = errno_location();
            *errno = 0;
            let entry = readdir(stream.0);
            (entry, *errno)
        };
        if entry.is_null() {
            return if code == 0 {
                Ok(true)
            } else {
                Err(io::Error::from_raw_os_error(code))
            };
        }
        // SAFETY: Only the fixed header and the terminated name of this record are read.
        let (name, kind, ino) = unsafe {
            let start = ptr::addr_of!((*entry).name).cast::<c_char>();
            let bytes = CStr::from_ptr(start).to_bytes();
            (
                OsString::from_vec(bytes.to_vec()),
                (*entry).kind,
                (*entry).ino,
            )
        };
        if name != "." && name != ".." && !visit(name, kind, ino) {
            return Ok(false);
        }
    }
}

pub(super) fn list(dir: &File, visit: &mut dyn FnMut(Entry) -> bool) -> io::Result<bool> {
    let mut failure = None;
    let complete = scan(dir, &mut |name, kind, _| {
        let sort = match kind {
            4 => Sort::Folder,
            8 => Sort::File,
            10 => Sort::Link,
            0 => match stat(dir, &name) {
                Ok((sort, _)) => sort,
                Err(e) => {
                    failure = Some(e);
                    return false;
                }
            },
            _ => Sort::Other,
        };
        visit(Entry { name, sort })
    })?;
    match failure {
        Some(e) => Err(e),
        None => Ok(complete),
    }
}

pub(super) fn read_at(file: &File, out: &mut [u8], offset: u64) -> io::Result<usize> {
    file.read_at(out, offset)
}

pub(super) fn mode(file: &File, mode: u32) -> io::Result<()> {
    file.set_permissions(Permissions::from_mode(mode & 0o7777))
}

pub(super) fn touch(file: &File) -> io::Result<()> {
    file.set_modified(std::time::SystemTime::now())
}

pub(super) fn mkdir(dir: &File, name: &OsStr) -> io::Result<()> {
    let name = c_name(name)?;
    // SAFETY: The descriptor and terminated component remain valid.
    status(unsafe { mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o777) })
}

pub(super) fn rename(_: &File, from: &Name<'_>, to: &Name<'_>, replace: bool) -> io::Result<()> {
    let a = from.dir.as_raw_fd();
    let b = to.dir.as_raw_fd();
    let old = c_name(from.leaf)?;
    let new = c_name(to.leaf)?;
    let x = old.as_ptr();
    let y = new.as_ptr();
    // SAFETY: Both components and their owning directories outlive the call.
    let result = unsafe {
        if replace {
            renameat(a, x, b, y)
        } else {
            #[cfg(target_os = "linux")]
            {
                renameat2(a, x, b, y, 1)
            }
            #[cfg(target_os = "macos")]
            {
                renameatx_np(a, x, b, y, 4)
            }
        }
    };
    match status(result) {
        Err(e) if !replace && e.raw_os_error() == Some(22) => {
            Err(io::Error::from_raw_os_error(NOTSUP))
        }
        result => result,
    }
}

pub(super) fn remove(dir: &File, name: &OsStr, _: &File, folder: bool) -> io::Result<()> {
    let name = c_name(name)?;
    let flags = if folder { REMOVEDIR } else { 0 };
    // SAFETY: unlinkat receives a single terminated component.
    status(unsafe { unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) })
}

pub(super) fn cleanup(dir: &File, name: &OsStr, file: &File) -> io::Result<()> {
    let held = describe(file)?.1;
    let current = stat(dir, name)?.1;
    if held.same(&current) {
        remove(dir, name, file, false)
    } else {
        Err(io::Error::other("Stage name changed before cleanup"))
    }
}

pub(super) fn sync(dir: &File) -> io::Result<()> {
    dir.sync_all()
}
