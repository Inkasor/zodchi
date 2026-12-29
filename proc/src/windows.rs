use crate::{start_error, End, Fault, Kind};
use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, ExitStatus};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const EXTENDED_LIMITS: i32 = 9;
const KILL_ON_JOB_CLOSE: u32 = 0x2000;
const INFINITE: u32 = u32::MAX;
const WAIT_OBJECT_0: u32 = 0;

#[repr(C)]
#[derive(Default)]
struct BasicLimits {
    process_time: i64,
    job_time: i64,
    flags: u32,
    minimum_working_set: usize,
    maximum_working_set: usize,
    active_processes: u32,
    affinity: usize,
    priority: u32,
    scheduling: u32,
}

#[repr(C)]
#[derive(Default)]
struct IoCounters {
    reads: u64,
    writes: u64,
    other: u64,
    read_bytes: u64,
    written_bytes: u64,
    other_bytes: u64,
}

#[repr(C)]
#[derive(Default)]
struct ExtendedLimits {
    basic: BasicLimits,
    io: IoCounters,
    process_memory: usize,
    job_memory: usize,
    peak_process_memory: usize,
    peak_job_memory: usize,
}

const BASIC_AND_IO_ACCOUNTING: i32 = 8;

#[allow(dead_code)]
#[repr(C)]
#[derive(Default)]
struct BasicAccounting {
    total_user: i64,
    total_kernel: i64,
    period_user: i64,
    period_kernel: i64,
    page_faults: u32,
    total_processes: u32,
    active_processes: u32,
    terminated_processes: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Default)]
struct AccountingIo {
    basic: BasicAccounting,
    io: IoCounters,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
    fn SetInformationJobObject(
        job: RawHandle,
        class: i32,
        information: *const c_void,
        length: u32,
    ) -> i32;
    fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
    fn WaitForSingleObject(handle: RawHandle, milliseconds: u32) -> u32;
    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    fn GetACP() -> u32;
    fn GetOEMCP() -> u32;
    fn MultiByteToWideChar(
        page: u32,
        flags: u32,
        bytes: *const u8,
        length: i32,
        wide: *mut u16,
        room: i32,
    ) -> i32;
    fn GetCurrentProcess() -> RawHandle;
    fn GetProcessIoCounters(process: RawHandle, counters: *mut IoCounters) -> i32;
    fn QueryInformationJobObject(
        job: RawHandle,
        class: i32,
        information: *mut c_void,
        length: u32,
        returned: *mut u32,
    ) -> i32;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: RawHandle) -> i32;
}

pub(super) struct Group {
    job: Option<OwnedHandle>,
    measured: crate::Measurement,
}

fn query<T: Default>(job: RawHandle, class: i32) -> Option<T> {
    let mut value = T::default();
    let length = u32::try_from(size_of::<T>()).ok()?;
    let mut returned = 0u32;
    // SAFETY: The job handle is still owned by us, the class matches the live
    // buffer of the correct size, and the call only writes into it.
    let result = unsafe {
        QueryInformationJobObject(
            job,
            class,
            std::ptr::from_mut(&mut value).cast(),
            length,
            &mut returned,
        )
    };
    (result != 0).then_some(value)
}

fn measure(job: RawHandle) -> crate::Measurement {
    let memory = query::<ExtendedLimits>(job, EXTENDED_LIMITS).and_then(|limits| {
        u64::try_from(limits.peak_job_memory)
            .ok()
            .map(|bytes| crate::Memory {
                kind: crate::MemoryKind::PeakCommit,
                scope: crate::Scope::Job,
                bytes,
            })
    });
    let written =
        query::<AccountingIo>(job, BASIC_AND_IO_ACCOUNTING).map(|accounting| crate::Written {
            measure: crate::WriteMeasure::Logical,
            scope: crate::Scope::Job,
            bytes: accounting.io.written_bytes,
        });
    crate::Measurement { memory, written }
}

impl Group {
    fn create() -> Result<Self, Kind> {
        // SAFETY: Null attributes create a non-inheritable, unnamed job.
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if raw.is_null() {
            return Err(Kind::Start);
        }
        // SAFETY: The successful creation transfers one owned handle.
        let job = unsafe { OwnedHandle::from_raw_handle(raw) };
        let limits = ExtendedLimits {
            basic: BasicLimits {
                flags: KILL_ON_JOB_CLOSE,
                ..BasicLimits::default()
            },
            ..ExtendedLimits::default()
        };
        let length = u32::try_from(size_of::<ExtendedLimits>()).map_err(|_| Kind::Start)?;
        // SAFETY: The class matches the live, correctly sized C structure.
        let configured = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                EXTENDED_LIMITS,
                std::ptr::from_ref(&limits).cast(),
                length,
            )
        };
        if configured == 0 {
            return Err(Kind::Start);
        }
        Ok(Self {
            job: Some(job),
            measured: crate::Measurement::default(),
        })
    }

    fn resume(&self, child: &Child) -> Result<(), Kind> {
        let job = self.job.as_ref().ok_or(Kind::Start)?;
        let process = child.as_raw_handle();
        // SAFETY: Both handles remain owned throughout the assignment.
        if unsafe { AssignProcessToJobObject(job.as_raw_handle(), process) } == 0 {
            return Err(Kind::Start);
        }
        // SAFETY: The process was created suspended and now belongs to the job.
        if unsafe { NtResumeProcess(process) } < 0 {
            return Err(Kind::Start);
        }
        Ok(())
    }

    pub(super) fn stop(&mut self, _child: &mut Child) -> io::Result<()> {
        if let Some(job) = self.job.as_ref() {
            self.measured = measure(job.as_raw_handle());
        }
        // No worker owns a duplicate of the job handle.
        drop(self.job.take());
        Ok(())
    }
}

pub(super) fn reap(
    child: &mut Child,
    group: &mut Group,
) -> io::Result<(ExitStatus, crate::Measurement)> {
    let status = child.wait()?;
    Ok((status, group.measured))
}

pub(super) fn spawn(command: &mut Command) -> Result<(Child, Group), Kind> {
    let group = Group::create()?;
    command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
    let mut child = command.spawn().map_err(start_error)?;
    if let Err(kind) = group.resume(&child) {
        let _ = child.kill();
        drop(group);
        let _ = child.wait();
        return Err(kind);
    }
    Ok((child, group))
}

pub(super) struct Observer(OwnedHandle);

pub(super) fn observer(child: &Child) -> io::Result<Observer> {
    use std::os::windows::io::AsHandle;

    child.as_handle().try_clone_to_owned().map(Observer)
}

impl Observer {
    pub(super) fn wait(self) -> io::Result<()> {
        // SAFETY: This owned process handle stays valid throughout the wait.
        let result = unsafe { WaitForSingleObject(self.0.as_raw_handle(), INFINITE) };
        if result == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

pub(super) fn end(status: ExitStatus) -> io::Result<End> {
    status
        .code()
        .map(End::Code)
        .ok_or_else(|| io::Error::other("Missing process exit code."))
}

pub(super) fn closed_pipe(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe
        || matches!(error.raw_os_error(), Some(109 | 232 | 233))
}

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

pub(super) fn available_memory() -> Option<u64> {
    let mut status = MemoryStatusEx {
        length: u32::try_from(size_of::<MemoryStatusEx>()).ok()?,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: The buffer is a live, correctly sized MEMORYSTATUSEX with dwLength set.
    let result = unsafe { GlobalMemoryStatusEx(&mut status) };
    if result == 0 {
        None
    } else {
        Some(status.avail_phys)
    }
}

pub(super) fn written(measure: crate::WriteMeasure) -> Option<u64> {
    if measure == crate::WriteMeasure::Storage {
        return None;
    }
    // SAFETY: The call takes no arguments and returns a pseudo handle that needs no closing.
    let process = unsafe { GetCurrentProcess() };
    let mut counters = IoCounters::default();
    // SAFETY: The pseudo handle is valid and the buffer is a live IO_COUNTERS-compatible structure.
    let result = unsafe { GetProcessIoCounters(process, &mut counters) };
    if result == 0 {
        None
    } else {
        Some(counters.written_bytes)
    }
}

pub(super) fn local_text(bytes: &[u8]) -> Option<String> {
    // SAFETY: Both calls take no arguments and only read settings of the system.
    let pages = unsafe { [GetACP(), GetOEMCP()] };
    text_in(bytes, pages)
}

/// Programs write either page into a pipe and never tell which: Python the ANSI one, `cmd` the
/// OEM one. Text read in the wrong page has fewer small letters, more capitals and signs.
pub(super) fn text_in(bytes: &[u8], pages: [u32; 2]) -> Option<String> {
    let [ansi, oem] = pages.map(|page| decoded(bytes, page));
    let score = |text: &String| {
        let letters = text.chars().filter(|sign| !sign.is_ascii());
        letters.fold(0_usize, |sum, sign| {
            let worth = match (sign.is_lowercase(), sign.is_alphabetic()) {
                (true, _) => 2,
                (false, true) => 1,
                (false, false) => 0,
            };
            sum.saturating_add(worth)
        })
    };
    match (ansi, oem) {
        (Some(ansi), Some(oem)) if score(&oem) > score(&ansi) => Some(oem),
        (ansi, oem) => ansi.or(oem),
    }
}

fn decoded(bytes: &[u8], page: u32) -> Option<String> {
    let length = i32::try_from(bytes.len()).ok().filter(|size| *size > 0)?;
    let source = bytes.as_ptr();
    // SAFETY: The source is live for its whole length; without room the call only counts.
    let room = unsafe { MultiByteToWideChar(page, 0, source, length, std::ptr::null_mut(), 0) };
    let mut wide = vec![0_u16; usize::try_from(room).ok().filter(|size| *size > 0)?];
    // SAFETY: The source is live for its whole length and the buffer has exactly `room` units.
    let written = unsafe { MultiByteToWideChar(page, 0, source, length, wide.as_mut_ptr(), room) };
    (written == room).then(|| String::from_utf16_lossy(&wide))
}

pub(super) fn install_handlers() -> Result<(), Fault> {
    Ok(())
}
