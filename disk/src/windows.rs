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
const WRITE_DAC: u32 = 0x40000;
const WRITE_OWNER: u32 = 0x80000;
const PRIVATE: u32 = 0x1f01ff;
const PROTECTED: u16 = 0x1000;
const STAGE: u32 = READ | WRITE | DELETE | WRITE_DAC | WRITE_OWNER;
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
    fn LocalFree(memory: *mut c_void) -> *mut c_void;
    fn CompareStringOrdinal(a: *const u16, na: i32, b: *const u16, nb: i32, ignore: i32) -> i32;
}

/// Compare Windows names ordinally, ignoring case without linguistic normalization.
pub fn ordinal_equal(a: impl AsRef<OsStr>, b: impl AsRef<OsStr>) -> io::Result<bool> {
    let a: Vec<_> = a.as_ref().encode_wide().collect();
    let b: Vec<_> = b.as_ref().encode_wide().collect();
    let na = i32::try_from(a.len()).map_err(|_| io::Error::from_raw_os_error(206))?;
    let nb = i32::try_from(b.len()).map_err(|_| io::Error::from_raw_os_error(206))?;
    // SAFETY: Both UTF-16 buffers remain live for their explicit unit counts.
    match unsafe { CompareStringOrdinal(a.as_ptr(), na, b.as_ptr(), nb, 1) } {
        2 => Ok(true),
        1 | 3 => Ok(false),
        _ => Err(io::Error::last_os_error()),
    }
}

type Pointer = *mut c_void;
type Parts = (Pointer, Pointer, Pointer, bool);

#[repr(C)]
struct Descriptor {
    revision: u8,
    reserved: u8,
    control: u16,
    owner: Pointer,
    group: Pointer,
    sacl: Pointer,
    dacl: Pointer,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn GetTokenInformation(
        token: RawHandle,
        class: u32,
        data: Pointer,
        size: u32,
        used: *mut u32,
    ) -> i32;
    fn GetLengthSid(sid: Pointer) -> u32;
    fn EqualSid(left: Pointer, right: Pointer) -> i32;
    fn InitializeAcl(acl: Pointer, size: u32, revision: u32) -> i32;
    fn AddAccessAllowedAce(acl: Pointer, revision: u32, mask: u32, sid: Pointer) -> i32;
    fn GetSecurityInfo(
        file: RawHandle,
        kind: u32,
        info: u32,
        owner: *mut Pointer,
        group: *mut Pointer,
        dacl: *mut Pointer,
        sacl: *mut Pointer,
        sd: *mut Pointer,
    ) -> u32;
    fn SetSecurityInfo(
        file: RawHandle,
        kind: u32,
        info: u32,
        owner: Pointer,
        group: Pointer,
        dacl: Pointer,
        sacl: Pointer,
    ) -> u32;
    fn GetSecurityDescriptorControl(sd: Pointer, control: *mut u16, revision: *mut u32) -> i32;
    fn GetAclInformation(acl: Pointer, data: Pointer, size: u32, class: u32) -> i32;
}

fn unverifiable() -> io::Error {
    io::Error::from_raw_os_error(50)
}

fn security_result(code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(
            i32::try_from(code).map_err(|_| unverifiable())?,
        ))
    }
}

// Keep the token SID and ACL at stable addresses until creation and verification finish.
struct Private {
    token: [usize; 16],
    acl: [u32; 24],
}

impl Private {
    fn descriptor(&mut self, mask: u32) -> io::Result<Descriptor> {
        let mut used = 0;
        let size = u32::try_from(size_of::<[usize; 16]>()).map_err(|_| unverifiable())?;
        let token = self.token.as_mut_ptr();
        let acl = self.acl.as_mut_ptr().cast();
        // SAFETY: -6 denotes the effective token. TokenUser writes a SID pointer
        // followed by its attributes and SID storage into the aligned buffer.
        unsafe {
            success(GetTokenInformation(
                (-6_isize) as RawHandle,
                1,
                token.cast(),
                size,
                &mut used,
            ))?;
            let owner = token.cast::<Pointer>().read();
            let length = GetLengthSid(owner)
                .checked_add(16)
                .ok_or_else(unverifiable)?;
            if usize::try_from(length).map_err(|_| unverifiable())? > size_of::<[u32; 24]>() {
                return Err(unverifiable());
            }
            success(InitializeAcl(acl, length, 2))?;
            success(AddAccessAllowedAce(acl, 2, mask, owner))?;
            Ok(Descriptor {
                revision: 1,
                reserved: 0,
                control: PROTECTED | 4,
                owner,
                group: ptr::null_mut(),
                sacl: ptr::null_mut(),
                dacl: acl,
            })
        }
    }
}

pub(super) struct Security {
    allocation: Pointer,
    parts: Parts,
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: GetSecurityInfo transfers one LocalFree allocation including all parts.
        unsafe { LocalFree(self.allocation) };
    }
}

pub(super) fn security(file: &File) -> io::Result<Security> {
    let mut result = Security {
        allocation: ptr::null_mut(),
        parts: (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), false),
    };
    let (owner, group, acl, protected) = &mut result.parts;
    let mut control = 0;
    // SAFETY: All outputs are live and the descriptor owns the returned pointers.
    unsafe {
        security_result(GetSecurityInfo(
            file.as_raw_handle(),
            1,
            7,
            owner,
            group,
            acl,
            ptr::null_mut(),
            &mut result.allocation,
        ))?;
        if result.allocation.is_null() || owner.is_null() || group.is_null() || acl.is_null() {
            return Err(unverifiable());
        }
        success(GetSecurityDescriptorControl(
            result.allocation,
            &mut control,
            &mut 0,
        ))?;
    }
    if control & 4 == 0 {
        return Err(unverifiable());
    }
    *protected = control & PROTECTED != 0;
    Ok(result)
}

fn same_acl(left: Pointer, right: Pointer) -> io::Result<bool> {
    fn entries(acl: Pointer) -> io::Result<Vec<u8>> {
        let mut info = [0_u32; 3];
        let size = u32::try_from(size_of::<[u32; 3]>()).map_err(|_| unverifiable())?;
        // SAFETY: Both callers supply live system ACLs; AclSizeInformation gives
        // the used prefix, excluding unused capacity after the last ACE.
        unsafe {
            success(GetAclInformation(acl, info.as_mut_ptr().cast(), size, 2))?;
            let [_, used, _] = info;
            let len = usize::try_from(used)
                .map_err(|_| unverifiable())?
                .checked_sub(8)
                .ok_or_else(unverifiable)?;
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(len).map_err(|_| unverifiable())?;
            bytes.extend_from_slice(std::slice::from_raw_parts(acl.cast::<u8>().add(8), len));
            Ok(bytes)
        }
    }
    Ok(entries(left)? == entries(right)?)
}

fn verify_private(file: &File, expected: &Descriptor) -> io::Result<()> {
    let actual = security(file)?;
    let (owner, _, acl, protected) = actual.parts;
    // SAFETY: The captured descriptor and token storage still own both SIDs.
    if protected && unsafe { EqualSid(owner, expected.owner) } != 0 && same_acl(acl, expected.dacl)?
    {
        Ok(())
    } else {
        Err(unverifiable())
    }
}

pub(super) fn apply_security(file: &File, target: &Security) -> io::Result<()> {
    let (owner, group, acl, protected) = target.parts;
    let before = security(file)?;
    let mut flags = 4 | if protected { 0x80000000 } else { 0x20000000 };
    // SAFETY: The snapshots own all SID and ACL pointers throughout these calls.
    unsafe {
        if EqualSid(owner, before.parts.0) == 0 {
            flags |= 1;
        }
        if EqualSid(group, before.parts.1) == 0 {
            flags |= 2;
        }
        security_result(SetSecurityInfo(
            file.as_raw_handle(),
            1,
            flags,
            owner,
            group,
            acl,
            ptr::null_mut(),
        ))?;
    }
    let after = security(file)?;
    let (user, primary, dacl, protection) = after.parts;
    // SAFETY: Both security snapshots remain live during comparison.
    let changed = unsafe { EqualSid(user, owner) == 0 || EqualSid(primary, group) == 0 };
    if protection != protected || changed || !same_acl(dacl, acl)? {
        return Err(unverifiable());
    }
    Ok(())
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
    let wide: Vec<_> = name.encode_wide().collect();
    let length = u16::try_from(wide.len().saturating_mul(2))
        .map_err(|_| io::Error::from_raw_os_error(206))?;
    let unicode = Unicode {
        length,
        maximum: length,
        buffer: wide.as_ptr(),
    };
    let mut private = Private {
        token: [0; 16],
        acl: [0; 24],
    };
    let mut descriptor = (access == STAGE)
        .then(|| private.descriptor(PRIVATE))
        .transpose()?;
    let object = Object {
        length: size_of::<Object>() as u32,
        root: dir.as_raw_handle(),
        name: &unicode,
        attributes: 0x40,
        security: descriptor
            .as_mut()
            .map_or(ptr::null_mut(), |sd| ptr::from_mut(sd).cast()),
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
    let file = unsafe { File::from_raw_handle(handle) };
    // FILE_CREATED is the only outcome that proves this is a new object.
    // Empty names reopen a held handle, not a child of that handle.
    if !name.is_empty() && status.information != 2 {
        verify(dir, name, &file).map_err(io::Error::other)?;
    }
    if let Some(sd) = descriptor {
        if let Err(error) = verify_private(&file, &sd) {
            self::disposition(&file)?;
            return Err(error);
        }
    }
    Ok(file)
}

// Walk one component at a time, including parents of a missing leaf.
pub(super) fn descend(_: &File, _: &Path) -> Option<File> {
    None
}

pub(super) fn reach(_: &File, _: &Path, _: Access) -> Option<io::Result<File>> {
    None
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
        Access::Stage => relative(dir, name, STAGE, 1, 2, 0x40),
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

#[derive(Default)]
struct Proof(Option<[u8; 16]>);

impl Proof {
    fn record(&mut self, equal: io::Result<bool>, id: [u8; 16]) -> io::Result<()> {
        if equal? && self.0.replace(id).is_some() {
            return Err(io::Error::other("Ambiguous Windows long name"));
        }
        Ok(())
    }

    fn finish(self, expected: [u8; 16]) -> io::Result<()> {
        if self.0 != Some(expected) {
            return Err(io::Error::other(
                "Cannot verify Windows long name and file ID",
            ));
        }
        Ok(())
    }
}

fn verify(dir: &File, requested: &OsStr, file: &File) -> io::Result<()> {
    let expected = query::<Id>(file, 18)?.file;
    let mut proof = Proof::default();
    records(dir, |name, _, id| {
        proof.record(ordinal_equal(requested, name), id)?;
        Ok(true)
    })?;
    proof.finish(expected)
}

pub(super) fn list(dir: &File, visit: &mut dyn FnMut(Entry) -> bool) -> io::Result<bool> {
    records(dir, |name, attributes, _| {
        let kind = if attributes & REPARSE != 0 {
            stat(dir, &name)?.0
        } else {
            sort(attributes, 0)
        };
        Ok(visit(Entry { name, sort: kind }))
    })
}

fn records(
    dir: &File,
    mut visit: impl FnMut(OsString, u32, [u8; 16]) -> io::Result<bool>,
) -> io::Result<bool> {
    let cursor = reopen(dir, 1 | ATTR | SYNCHRONIZE)?;
    let mut buffer = Buffer([0; 65_536]);
    let mut class = 20;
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
        class = 19;
        let mut record = buffer.0.as_slice();
        loop {
            let next = word(record, 0)? as usize;
            let attributes = word(record, 56)?;
            let len = word(record, 60)? as usize;
            let end = 88_usize.saturating_add(len);
            if len == 0 || len & 1 != 0 || (next != 0 && (next < end || next & 7 != 0)) {
                return Err(invalid());
            }
            let id = record.get(72..88).ok_or_else(invalid)?;
            let bytes = record.get(88..end).ok_or_else(invalid)?;
            let wide: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            if wide.contains(&0) {
                return Err(invalid());
            }
            let name = OsString::from_wide(&wide);
            if name != "."
                && name != ".."
                && !visit(name, attributes, id.try_into().map_err(|_| invalid())?)?
            {
                return Ok(false);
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

#[cfg(test)]
mod security_tests {
    #[test]
    fn inherited_replacement() -> io::Result<()> {
        let folder = std::env::temp_dir().join(format!("zodchi-inherit-{}", std::process::id()));
        std::fs::create_dir(&folder)?;
        let root = crate::open_fleeting(&folder).map_err(io::Error::other)?;
        let path = Path::new("module.bsl");
        let original = folder.join(path);
        std::fs::write(&original, b"before")?;
        let previous = security(&File::open(&original)?)?;
        let old = root.pin(path).map_err(io::Error::other)?;
        let stage = root
            .temporary(Path::new("stage"), b"after", 0o600)
            .map_err(io::Error::other)?;
        drop(stage.replace(old).map_err(io::Error::other)?);
        let current = security(&File::open(&original)?)?;
        assert_eq!(current.parts.3, previous.parts.3);
        assert!(same_acl(current.parts.2, previous.parts.2)?);
        drop(root);
        std::fs::remove_file(original)?;
        std::fs::remove_dir(folder)
    }
    #[test]
    fn protected_replacement_and_rollback() -> io::Result<()> {
        let folder = std::env::temp_dir().join(format!("zodchi-acl-{}", std::process::id()));
        std::fs::create_dir(&folder)?;
        let root = crate::open_fleeting(&folder).map_err(io::Error::other)?;
        let path = Path::new("module.bsl");
        let original = root
            .stage(path, b"before", 0o600)
            .map_err(io::Error::other)?;
        let crate::Handle::Disk(file) = &original.file else {
            return Err(unverifiable());
        };
        let mut private = Private {
            token: [0; 16],
            acl: [0; 24],
        };
        let expected = private.descriptor(PRIVATE & !WRITE_OWNER)?;
        // SAFETY: The file and ACL are live and owned by this test.
        security_result(unsafe {
            SetSecurityInfo(
                file.as_raw_handle(),
                1,
                0x80000004,
                ptr::null_mut(),
                ptr::null_mut(),
                expected.dacl,
                ptr::null_mut(),
            )
        })?;
        drop(original);
        for bytes in [b"after".as_slice(), b"before".as_slice()] {
            let old = root.pin(path).map_err(io::Error::other)?;
            let stage = root
                .temporary(Path::new("stage"), bytes, 0o600)
                .map_err(io::Error::other)?;
            let new = stage.replace(old).map_err(io::Error::other)?;
            let crate::Handle::Disk(file) = &new.file else {
                return Err(unverifiable());
            };
            verify_private(file, &expected)?;
            drop(new);
            assert_eq!(std::fs::read(folder.join(path))?, bytes);
        }
        drop(root);
        std::fs::remove_file(folder.join(path))?;
        std::fs::remove_dir(folder)
    }
    use super::*;

    fn disposable(label: &str) -> io::Result<File> {
        let dir = root(&std::env::temp_dir())?;
        let name = format!("zodchi-{}-{label}.tmp", std::process::id());
        let file = open(&dir, OsStr::new(&name), Access::Stage)?;
        disposition(&file)?;
        Ok(file)
    }

    #[test]
    fn stage_is_private_at_creation() -> io::Result<()> {
        let file = disposable("private")?;
        let mut private = Private {
            token: [0; 16],
            acl: [0; 24],
        };
        verify_private(&file, &private.descriptor(PRIVATE)?)
    }

    #[test]
    fn protected_dacl_round_trip() -> io::Result<()> {
        let target = disposable("target")?;
        let stage = disposable("stage")?;
        let mut private = Private {
            token: [0; 16],
            acl: [0; 24],
        };
        let expected = private.descriptor(PRIVATE & !WRITE_OWNER)?;
        // SAFETY: The test owns the file and the ACL storage for this synchronous call.
        security_result(unsafe {
            SetSecurityInfo(
                target.as_raw_handle(),
                1,
                0x80000004,
                ptr::null_mut(),
                ptr::null_mut(),
                expected.dacl,
                ptr::null_mut(),
            )
        })?;
        verify_private(&target, &expected)?;
        let saved = security(&target)?;
        assert!(!same_acl(saved.parts.2, security(&stage)?.parts.2)?);
        apply_security(&stage, &saved)?;
        verify_private(&stage, &expected)
    }
}

pub(super) fn sync(dir: &File) -> io::Result<()> {
    let writable = reopen(dir, WRITE | WRITE_ATTR | SYNCHRONIZE)?;
    // SAFETY: The writable directory handle stays live through the flush.
    success(unsafe { FlushFileBuffers(writable.as_raw_handle()) })
}

#[cfg(test)]
mod tests {
    use super::{ordinal_equal, Proof};
    use std::io;

    #[test]
    fn ordinal_names() -> io::Result<()> {
        assert!(ordinal_equal("Rules.JSON", "rules.json")?);
        assert!(ordinal_equal("Проверка", "ПРОВЕРКА")?);
        assert!(!ordinal_equal("rules.json", "rules.txt")?);
        Ok(())
    }

    #[test]
    fn long_name_proof() -> io::Result<()> {
        let id = [1; 16];
        let mut found = Proof::default();
        found.record(ordinal_equal("Long Name.txt", "LONG NAME.TXT"), id)?;
        found.record(Ok(false), [2; 16])?;
        found.finish(id)?;

        let mut alias = Proof::default();
        alias.record(ordinal_equal("LONGNA~1.TXT", "Long Name.txt"), id)?;
        assert!(alias.finish(id).is_err());
        assert!(Proof::default().finish(id).is_err());

        let mut duplicate = Proof::default();
        duplicate.record(Ok(true), id)?;
        assert!(duplicate.record(Ok(true), id).is_err());

        let mut wrong = Proof::default();
        wrong.record(Ok(true), [2; 16])?;
        assert!(wrong.finish(id).is_err());

        let mut failed = Proof::default();
        failed.record(Ok(true), id)?;
        assert!(failed
            .record(Err(io::Error::other("comparison")), id)
            .is_err());
        Ok(())
    }
}
