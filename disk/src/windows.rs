use super::{Access, Entry, Kind, Name, Sort, Stamp};
use std::ffi::{c_void, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr;

#[cfg(not(target_arch = "x86_64"))]
compile_error!("Unsupported Windows ABI");

pub(super) const VERIFY_MOVE: bool = false;

const ATTR: u32 = 0x80;
const WRITE_ATTR: u32 = 0x100;
const DELETE: u32 = 0x10000;
const SYNCHRONIZE: u32 = 0x100000;
const READ: u32 = 0x80000000;
const WRITE: u32 = 0x40000000;
const REPARSE: u32 = 0x400;
const DIRECTORY: u32 = 0x10;
const OPEN_POINT: u32 = 0x200000;
const BACKUP: u32 = 0x2000000;
const ALL: u32 = 7;
/// Refuse a path that passes a link.
const NO_LINKS: u32 = 0x1000;
const DELETE_PENDING: i32 = 0xC000_0056_u32 as i32;

#[repr(C)]
struct Unicode {
    length: u16,
    maximum: u16,
    buffer: *const u16,
}

#[repr(C)]
struct Object {
    length: u32,
    root: RawHandle,
    name: *const Unicode,
    attributes: u32,
    security: *mut c_void,
    quality: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
struct Status {
    status: usize,
    information: usize,
}

#[repr(C)]
#[derive(Default)]
struct Basic {
    created: i64,
    accessed: i64,
    written: i64,
    changed: i64,
    attributes: u32,
}

#[repr(C)]
#[derive(Default)]
struct Standard {
    allocation: i64,
    size: i64,
    links: u32,
    pending: u8,
    directory: u8,
}

#[repr(C)]
#[derive(Default)]
struct Id {
    volume: u64,
    file: [u8; 16],
}

#[repr(C)]
#[derive(Default)]
struct Tag {
    attributes: u32,
    tag: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        handle: *mut RawHandle,
        access: u32,
        object: *const Object,
        status: *mut Status,
        allocation: *const i64,
        attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        ea_length: u32,
    ) -> i32;
    fn NtSetInformationFile(
        file: RawHandle,
        status: *mut Status,
        data: *const c_void,
        length: u32,
        class: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFileInformationByHandleEx(
        file: RawHandle,
        class: u32,
        data: *mut c_void,
        length: u32,
    ) -> i32;
    fn SetFileInformationByHandle(
        file: RawHandle,
        class: u32,
        data: *const c_void,
        length: u32,
    ) -> i32;
    fn FlushFileBuffers(file: RawHandle) -> i32;
}

pub(super) fn separator(b: u8) -> bool {
    matches!(b, b'/' | b'\\')
}

pub(super) fn valid(name: &OsStr) -> bool {
    let text = name.to_string_lossy();
    if text.ends_with(['.', ' '])
        || text
            .chars()
            .any(|c| c.is_control() || "<>:\"|?*".contains(c))
    {
        return false;
    }
    let Some(base) = text.split('.').next() else {
        return false;
    };
    let base = base.trim_end_matches(' ').to_ascii_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !["COM", "LPT"].iter().any(|prefix| {
        base.strip_prefix(prefix)
            .is_some_and(|suffix| suffix.len() == 1 && suffix.bytes().all(|b| b.is_ascii_digit()))
    })
}

pub(super) fn display_path(path: PathBuf) -> PathBuf {
    let wide: Vec<_> = path.as_os_str().encode_wide().collect();
    if let [92, 92, 63, 92, drive, 58, 92, ..] = wide.as_slice() {
        if wide.len() < 264 && u8::try_from(*drive).is_ok_and(|b| b.is_ascii_alphabetic()) {
            if let Some(rest) = wide.get(4..) {
                return OsString::from_wide(rest).into();
            }
        }
    }
    path
}

pub(super) fn classify(e: &io::Error) -> Kind {
    match e.raw_os_error() {
        Some(2 | 3 | 15 | 53 | 67) => Kind::Missing,
        Some(80 | 183) => Kind::Exists,
        Some(5 | 19 | 1314) => Kind::Denied,
        Some(32 | 33 | 303 | 1224) => Kind::Busy,
        Some(145) => Kind::NotEmpty,
        Some(267) => Kind::Special,
        Some(1 | 17 | 50 | 120) => Kind::Unsupported,
        Some(123 | 206) => Kind::Path,
        _ => Kind::Io,
    }
}

pub(super) fn retry_denied(e: &io::Error) -> bool {
    e.raw_os_error() == Some(5)
}

fn nt(status: i32) -> io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // The system table turns this into a plain denial.
    if status == DELETE_PENDING {
        return Err(io::Error::from_raw_os_error(303));
    }
    // SAFETY: Conversion accepts every NTSTATUS value.
    let code = unsafe { RtlNtStatusToDosError(status) };
    Err(io::Error::from_raw_os_error(code as i32))
}

fn success(value: i32) -> io::Result<()> {
    if value == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub(super) fn root(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(ATTR | SYNCHRONIZE)
        .share_mode(ALL)
        .custom_flags(BACKUP | OPEN_POINT)
        .open(path)
}

fn relative(
    dir: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
) -> io::Result<File> {
    create(dir, name, access, share, disposition, options, 0x40)
}

fn create(
    dir: &File,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
    attributes: u32,
) -> io::Result<File> {
    let wide: Vec<_> = name.encode_wide().collect();
    let length = u16::try_from(wide.len().saturating_mul(2))
        .map_err(|_| io::Error::from_raw_os_error(206))?;
    let unicode = Unicode {
        length,
        maximum: length,
        buffer: wide.as_ptr(),
    };
    let object = Object {
        length: size_of::<Object>() as u32,
        root: dir.as_raw_handle(),
        name: &unicode,
        attributes,
        security: ptr::null_mut(),
        quality: ptr::null_mut(),
    };
    let mut handle = ptr::null_mut();
    let mut status = Status::default();
    // SAFETY: All pointers remain live; synchronous I/O retains no stack references.
    nt(unsafe {
        NtCreateFile(
            &mut handle,
            access | ATTR | SYNCHRONIZE,
            &object,
            &mut status,
            ptr::null(),
            0,
            share,
            disposition,
            options | OPEN_POINT | 0x20,
            ptr::null(),
            0,
        )
    })?;
    // SAFETY: Successful NtCreateFile transferred a non-inheritable handle.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// The whole chain of folders in one call that refuses to pass any link.
/// Any refusal sends the caller to the walk by single names, which explains it.
pub(super) fn descend(dir: &File, names: &Path) -> Option<File> {
    const FOLDER: u32 = 1;
    let end = create(dir, &chain(names)?, 0, ALL, 1, FOLDER, 0x40 | NO_LINKS).ok()?;
    // The flag guards the way only: the last name itself may still be a link.
    matches!(kind(&end), Ok(Sort::Folder)).then_some(end)
}

/// The same for a file at the end of the chain. A link there is opened itself,
/// as by a single name. Only a missing last name is an answer, not a doubt.
pub(super) fn reach(dir: &File, names: &Path, access: Access) -> Option<io::Result<File>> {
    let (rights, share) = match access {
        Access::Folder => (0, ALL),
        Access::Read => (READ, ALL),
        Access::Pin => (READ | DELETE, 1),
        Access::Stage | Access::Lock => return None,
    };
    let mut result = create(dir, &chain(names)?, rights, share, 1, 0, 0x40 | NO_LINKS);
    let mut above = names;
    // A folder on the way is missing, or is no folder: its nearest name tells.
    while matches!(&result, Err(e) if e.raw_os_error() == Some(3)) {
        above = above.parent()?;
        let folder = create(dir, &chain(above)?, 0, ALL, 1, 0, 0x40 | NO_LINKS);
        result = Err(folder.err()?);
    }
    match result {
        Err(e) if e.raw_os_error() != Some(2) => None,
        found => Some(found),
    }
}

fn chain(names: &Path) -> Option<OsString> {
    let mut chain = OsString::new();
    for name in names {
        if !chain.is_empty() {
            chain.push("\\");
        }
        chain.push(name);
    }
    (!chain.is_empty()).then_some(chain)
}

// An empty relative name opens the same object again; ReOpenFile refuses folders.
fn reopen(file: &File, access: u32) -> io::Result<File> {
    relative(file, OsStr::new(""), access, ALL, 1, 0)
}

pub(super) fn open(dir: &File, name: &OsStr, access: Access) -> io::Result<File> {
    let result = match access {
        Access::Folder => relative(dir, name, 0, ALL, 1, 0),
        Access::Read => relative(dir, name, READ, ALL, 1, 0),
        Access::Pin => relative(dir, name, READ | DELETE, 1, 1, 0),
        Access::Stage => relative(dir, name, READ | WRITE | DELETE, 1, 2, 0x40),
        // Nobody may delete the file of a held lock and lock a new one.
        Access::Lock => relative(dir, name, READ | WRITE, 3, 3, 0),
    };
    match result {
        Err(e) if access != Access::Stage && e.raw_os_error() == Some(5) => {
            let probe = relative(dir, name, 0, ALL, 1, 0)?;
            let (sort, _) = describe(&probe)?;
            if sort == Sort::Link || (sort != Sort::File && access != Access::Folder) {
                Ok(probe)
            } else {
                Err(e)
            }
        }
        result => result,
    }
}

fn query<T: Default>(file: &File, class: u32) -> io::Result<T> {
    let mut value = T::default();
    // SAFETY: Private callers pair each class with its exact C output structure.
    success(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            class,
            ptr::from_mut(&mut value).cast(),
            size_of::<T>() as u32,
        )
    })?;
    Ok(value)
}

fn sort(attributes: u32, tag: u32) -> Sort {
    if attributes & REPARSE != 0 {
        if tag & 0x20000000 != 0 {
            Sort::Link
        } else {
            Sort::Other
        }
    } else if attributes & DIRECTORY != 0 {
        Sort::Folder
    } else if attributes & 0x40 != 0 {
        Sort::Other
    } else {
        Sort::File
    }
}

fn nanos(time: i64) -> i128 {
    i128::from(time)
        .saturating_sub(116_444_736_000_000_000)
        .saturating_mul(100)
}

fn tagged(file: &File, basic: &Basic) -> io::Result<Sort> {
    let tag = if basic.attributes & REPARSE != 0 {
        query::<Tag>(file, 9)?.tag
    } else {
        0
    };
    Ok(sort(basic.attributes, tag))
}

pub(super) fn kind(file: &File) -> io::Result<Sort> {
    tagged(file, &query(file, 0)?)
}

pub(super) fn describe(file: &File) -> io::Result<(Sort, Stamp)> {
    let basic: Basic = query(file, 0)?;
    let standard: Standard = query(file, 1)?;
    let id: Id = query(file, 18)?;
    let stamp = Stamp {
        volume: id.volume,
        file: u128::from_le_bytes(id.file),
        links: standard.links.into(),
        size: u64::try_from(standard.size).map_err(|_| io::Error::other("Negative file size"))?,
        modified: nanos(basic.written),
        changed: nanos(basic.changed),
        created: nanos(basic.created),
        mode: if basic.attributes & 1 == 0 {
            0o644
        } else {
            0o444
        },
        uid: 0,
        gid: 0,
    };
    Ok((tagged(file, &basic)?, stamp))
}

pub(super) fn stat(dir: &File, name: &OsStr) -> io::Result<(Sort, Stamp)> {
    describe(&relative(dir, name, 0, ALL, 1, 0)?)
}

#[repr(C, align(8))]
struct Buffer([u8; 65_536]);

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Malformed directory record")
}

fn word(record: &[u8], offset: usize) -> io::Result<u32> {
    let bytes = record
        .get(offset..offset.saturating_add(4))
        .ok_or_else(invalid)?;
    Ok(u32::from_le_bytes(bytes.try_into().map_err(|_| invalid())?))
}

pub(super) fn list(dir: &File, visit: &mut dyn FnMut(Entry) -> bool) -> io::Result<bool> {
    let cursor = reopen(dir, 1 | ATTR | SYNCHRONIZE)?;
    let mut buffer = Buffer([0; 65_536]);
    let mut class = 15;
    loop {
        buffer.0.fill(0);
        // SAFETY: The aligned buffer is writable for the declared byte count.
        let result = unsafe {
            GetFileInformationByHandleEx(
                cursor.as_raw_handle(),
                class,
                buffer.0.as_mut_ptr().cast(),
                size_of::<Buffer>() as u32,
            )
        };
        if result == 0 {
            let e = io::Error::last_os_error();
            return if e.raw_os_error() == Some(18) {
                Ok(true)
            } else {
                Err(e)
            };
        }
        class = 14;
        let mut record = buffer.0.as_slice();
        loop {
            let next = word(record, 0)? as usize;
            let attributes = word(record, 56)?;
            let len = word(record, 60)? as usize;
            let end = 68_usize.saturating_add(len);
            if len == 0 || len & 1 != 0 || (next != 0 && (next < end || next & 7 != 0)) {
                return Err(invalid());
            }
            let bytes = record.get(68..end).ok_or_else(invalid)?;
            let wide: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            let name = OsString::from_wide(&wide);
            if name != "." && name != ".." {
                let kind = if attributes & REPARSE != 0 {
                    stat(dir, &name)?.0
                } else {
                    sort(attributes, 0)
                };
                if !visit(Entry { name, sort: kind }) {
                    return Ok(false);
                }
            }
            if next == 0 {
                break;
            }
            record = record.get(next..).ok_or_else(invalid)?;
        }
    }
}

pub(super) fn read_at(file: &File, out: &mut [u8], offset: u64) -> io::Result<usize> {
    file.seek_read(out, offset)
}

pub(super) fn mode(file: &File, mode: u32) -> io::Result<()> {
    let basic = Basic {
        attributes: if mode & 0o222 == 0 { 1 } else { ATTR },
        ..Basic::default()
    };
    // SAFETY: FileBasicInfo reads the fixed-size Basic value synchronously.
    success(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            0,
            ptr::from_ref(&basic).cast(),
            size_of::<Basic>() as u32,
        )
    })
}

pub(super) fn touch(file: &File) -> io::Result<()> {
    reopen(file, WRITE_ATTR)?.set_modified(std::time::SystemTime::now())
}

pub(super) fn mkdir(dir: &File, name: &OsStr) -> io::Result<()> {
    relative(dir, name, 0, ALL, 2, 1).map(drop)
}

fn set(file: &File, class: u32, data: &[u8]) -> io::Result<()> {
    let mut status = Status::default();
    // SAFETY: Callers provide a live buffer matching the information class.
    nt(unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut status,
            data.as_ptr().cast(),
            data.len() as u32,
            class,
        )
    })
}

fn unsupported(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(1 | 50 | 87 | 120))
}

pub(super) fn rename(file: &File, from: &Name<'_>, to: &Name<'_>, replace: bool) -> io::Result<()> {
    let mut buffer = Buffer([0; 65_536]);
    let wide: Vec<_> = to.leaf.encode_wide().collect();
    let size = wide.len().saturating_mul(2);
    // The kernel wants at least the padded header, however short the name is.
    let end = 20_usize.saturating_add(size).max(24);
    let data = buffer
        .0
        .get_mut(..end)
        .ok_or_else(|| io::Error::from_raw_os_error(206))?;
    let root = to.dir.as_raw_handle() as usize;
    // Replace, POSIX semantics, ignore read-only: readers of the old file do not stop it.
    let flags = if replace { 0x43_u32 } else { 0 };
    data.get_mut(..4)
        .ok_or_else(invalid)?
        .copy_from_slice(&flags.to_le_bytes());
    data.get_mut(8..16)
        .ok_or_else(invalid)?
        .copy_from_slice(&root.to_le_bytes());
    data.get_mut(16..20)
        .ok_or_else(invalid)?
        .copy_from_slice(&(size as u32).to_le_bytes());
    for (slot, unit) in data
        .get_mut(20..)
        .ok_or_else(invalid)?
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(wide)
    {
        *slot = unit.to_le_bytes();
    }
    // Some Windows brokers reject a second handle in FILE_RENAME_INFORMATION.
    // A bare name with no root means a sibling of the pinned source. Never
    // reinterpret a cross-directory move or a permission denial this way.
    let first = set(file, 65, data);
    let attempt = match first {
        Err(e)
            if e.raw_os_error() == Some(6) && describe(from.dir)?.1.same(&describe(to.dir)?.1) =>
        {
            data.get_mut(8..16).ok_or_else(invalid)?.fill(0);
            set(file, 65, data)
        }
        result => result,
    };
    // Both classes provide atomic no-replace when the first field is zero.
    match attempt {
        Err(e) if unsupported(&e) => {
            // The older class has a plain boolean there.
            if let Some(first) = data.first_mut() {
                *first = u8::from(replace);
            }
            match set(file, 10, data) {
                Err(e) if unsupported(&e) => Err(io::Error::from_raw_os_error(50)),
                result => result,
            }
        }
        result => result,
    }
}

fn disposition(file: &File) -> io::Result<()> {
    let mut buffer = Buffer([0; 65_536]);
    let flags = buffer.0.get_mut(..4).ok_or_else(invalid)?;
    flags.copy_from_slice(&0x13_u32.to_le_bytes());
    match set(file, 64, flags) {
        Err(e) if unsupported(&e) => set(file, 13, &[1]),
        result => result,
    }
}

pub(super) fn remove(_: &File, _: &OsStr, file: &File, folder: bool) -> io::Result<()> {
    if folder {
        let handle = reopen(file, DELETE | ATTR | SYNCHRONIZE)?;
        disposition(&handle)
    } else {
        disposition(file)
    }
}

pub(super) fn cleanup(_: &File, _: &OsStr, file: &File) -> io::Result<()> {
    disposition(file)
}

pub(super) fn sync(dir: &File) -> io::Result<()> {
    let writable = reopen(dir, WRITE | WRITE_ATTR | SYNCHRONIZE)?;
    // SAFETY: The writable directory handle stays live through the flush.
    success(unsafe { FlushFileBuffers(writable.as_raw_handle()) })
}
