use crate::{start_error, End, Fault, Kind};
use std::ffi::{c_int, c_long, c_void};
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

const EMPTY: i32 = 0;
const RESERVED: i32 = -1;
const SLOTS: usize = 1024;
const ORDER: Ordering = Ordering::SeqCst;

static GROUPS: [AtomicI32; SLOTS] = [const { AtomicI32::new(EMPTY) }; SLOTS];
static READERS: AtomicUsize = AtomicUsize::new(0);

const P_PID: c_int = 1;
const WEXITED: c_int = 4;

#[cfg(target_os = "linux")]
const WNOWAIT: c_int = 0x0100_0000;
#[cfg(target_os = "macos")]
const WNOWAIT: c_int = 0x20;

const SIGKILL: c_int = 9;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
const SIG_ERR: usize = usize::MAX;
const EPERM: i32 = 1;
const ESRCH: i32 = 3;
const ECHILD: i32 = 10;

unsafe extern "C" {
    fn kill(pid: c_int, signal: c_int) -> c_int;
    fn raise(signal: c_int) -> c_int;
    fn signal(number: c_int, handler: usize) -> usize;
    fn waitid(kind: c_int, id: u32, info: *mut c_void, options: c_int) -> c_int;
    fn wait4(pid: c_int, status: *mut c_int, options: c_int, usage: *mut c_void) -> c_int;
}

fn kill_group(pid: i32) -> c_int {
    // SAFETY: Only positive, published group leaders reach this function.
    unsafe { kill(pid.saturating_neg(), SIGKILL) }
}

extern "C" fn handle(number: c_int) {
    // A reader never waits for a thread it may have interrupted.
    READERS.fetch_add(1, ORDER);
    for slot in &GROUPS {
        let pid = slot.load(ORDER);
        if pid > 0 {
            kill_group(pid);
        }
    }
    READERS.fetch_sub(1, ORDER);
    // SAFETY: These signal-safe calls restore and repeat the delivered signal.
    unsafe {
        signal(number, SIG_DFL);
        raise(number);
    }
}

pub(super) fn local_text(_: &[u8]) -> Option<String> {
    None
}

pub(super) fn install_handlers() -> Result<(), Fault> {
    for number in [1, 2, 15] {
        // SAFETY: The C handler has static lifetime and the required ABI.
        let previous = unsafe { signal(number, handle as *const () as usize) };
        if previous == SIG_IGN {
            // Started under nohup: what was ignored stays ignored.
            // SAFETY: Restores the disposition just read.
            unsafe {
                signal(number, SIG_IGN);
            }
        } else if previous == SIG_ERR {
            return Err(Fault {
                kind: Kind::Io,
                place: Path::new("signal handlers").to_owned(),
                reason: "A termination signal handler could not be installed.",
                next: "Check signal handling permissions before starting programs.",
            });
        }
    }
    Ok(())
}

pub(super) struct Group {
    slot: &'static AtomicI32,
}

impl Group {
    fn reserve() -> Result<Self, Kind> {
        GROUPS
            .iter()
            .find(|slot| slot.compare_exchange(EMPTY, RESERVED, ORDER, ORDER).is_ok())
            .map(|slot| Self { slot })
            .ok_or(Kind::Capacity)
    }

    fn withdraw(&self) {
        self.slot.store(RESERVED, ORDER);
        // No reader that saw this pid may survive its final wait.
        while READERS.load(ORDER) != 0 {
            std::hint::spin_loop();
        }
    }

    pub(super) fn stop(&mut self, child: &mut Child) -> io::Result<()> {
        let pid = self.slot.load(ORDER);
        let result = if pid > 0 && kill_group(pid) != 0 {
            let error = io::Error::last_os_error();
            match error.raw_os_error() {
                Some(ESRCH) => Ok(()),
                // macOS answers so for a group whose only member has already exited.
                Some(EPERM) => {
                    let _ = child.kill();
                    Ok(())
                }
                _ => {
                    let _ = child.kill();
                    Err(error)
                }
            }
        } else {
            Ok(())
        };
        self.withdraw();
        result
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.slot.store(EMPTY, ORDER);
    }
}

pub(super) fn spawn(command: &mut Command) -> Result<(Child, Group), Kind> {
    let group = Group::reserve()?;
    command.process_group(0);
    let mut child = command.spawn().map_err(start_error)?;
    let pid = match i32::try_from(child.id()) {
        Ok(pid) if pid > 0 => pid,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Kind::Start);
        }
    };
    group.slot.store(pid, ORDER);
    Ok((child, group))
}

#[repr(C, align(16))]
struct SignalInfo([u8; 256]);

pub(super) struct Observer {
    pid: u32,
    slot: &'static AtomicI32,
}

pub(super) fn observer(child: &Child) -> io::Result<Observer> {
    let pid = child.id();
    let signed = i32::try_from(pid).map_err(io::Error::other)?;
    let slot = GROUPS
        .iter()
        .find(|slot| slot.load(ORDER) == signed)
        .ok_or_else(|| io::Error::other("Process group ownership was lost."))?;
    Ok(Observer { pid, slot })
}

impl Observer {
    pub(super) fn wait(self) -> io::Result<()> {
        let mut info = SignalInfo([0; 256]);
        loop {
            // SAFETY: The aligned buffer exceeds siginfo_t on both targets.
            // WNOWAIT pins the leader until the group has been stopped.
            let result = unsafe {
                waitid(
                    P_PID,
                    self.pid,
                    std::ptr::from_mut(&mut info).cast(),
                    WEXITED | WNOWAIT,
                )
            };
            if result == 0 {
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                if error.raw_os_error() == Some(ECHILD) {
                    // An external reaper may have released the numeric pid.
                    self.slot.store(RESERVED, ORDER);
                }
                return Err(error);
            }
        }
    }
}

pub(super) fn end(status: ExitStatus) -> io::Result<End> {
    status
        .code()
        .map(End::Code)
        .or_else(|| status.signal().map(End::Signal))
        .ok_or_else(|| io::Error::other("Missing process exit status."))
}

// ru_maxrss is at index 4: two timeval structures take two c_long each on Linux and macOS.
#[repr(C)]
struct Rusage([c_long; 18]);

#[cfg(target_os = "linux")]
#[allow(clippy::useless_conversion)] // c_long is i64 on 64-bit targets only
fn resident(usage: &Rusage) -> Option<crate::Memory> {
    crate::maxrss_bytes(i64::from(usage.0[4]), true).map(|bytes| crate::Memory {
        kind: crate::MemoryKind::PeakResident,
        scope: crate::Scope::Leader,
        bytes,
    })
}

#[cfg(target_os = "macos")]
#[allow(clippy::useless_conversion)] // c_long is i64 on 64-bit targets only
fn resident(usage: &Rusage) -> Option<crate::Memory> {
    crate::maxrss_bytes(i64::from(usage.0[4]), false).map(|bytes| crate::Memory {
        kind: crate::MemoryKind::PeakResident,
        scope: crate::Scope::Leader,
        bytes,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn resident(_usage: &Rusage) -> Option<crate::Memory> {
    None
}

/// Reaps the leader and reads its own peak resident size. The zombie is pinned by
/// WNOWAIT and the group is already stopped, so the figure belongs to the leader
/// and the descendants it waited for. Child writes are never attributed on Unix.
pub(super) fn reap(
    child: &mut Child,
    _group: &mut Group,
) -> io::Result<(ExitStatus, crate::Measurement)> {
    let pid = i32::try_from(child.id()).map_err(io::Error::other)?;
    let mut raw: c_int = 0;
    let mut usage = Rusage([0; 18]);
    loop {
        // SAFETY: The status is a live c_int and the usage buffer is a live,
        // aligned structure at least as large as rusage on both targets; the
        // call only writes into them.
        let result = unsafe { wait4(pid, &mut raw, 0, std::ptr::from_mut(&mut usage).cast()) };
        if result == pid {
            break;
        }
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        return Err(io::Error::other("Unexpected wait result."));
    }
    let measured = crate::Measurement {
        memory: resident(&usage),
        written: None,
    };
    Ok((ExitStatus::from_raw(raw), measured))
}

pub(super) fn closed_pipe(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::BrokenPipe
}

#[cfg(target_os = "linux")]
pub(super) fn available_memory() -> Option<u64> {
    use std::io::Read as _;

    let file = std::fs::File::open("/proc/meminfo").ok()?;
    let mut text = String::new();
    file.take(65_536).read_to_string(&mut text).ok()?;
    crate::meminfo_available(&text)
}

#[cfg(target_os = "macos")]
#[repr(C, align(8))]
struct VmStatistics64([u32; 38]);

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn host_page_size(host: u32, size: *mut usize) -> i32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    fn mach_port_deallocate(task: u32, name: u32) -> i32;
    static mach_task_self_: u32;
}

#[cfg(target_os = "macos")]
pub(super) fn available_memory() -> Option<u64> {
    const HOST_VM_INFO64: i32 = 4;
    let mut page: usize = 0;
    let mut stats = VmStatistics64([0; 38]);
    let mut count: u32 = 38;
    // SAFETY: The call takes no arguments and returns a send right owned by us.
    let host = unsafe { mach_host_self() };
    // SAFETY: The pointer leads to a live, aligned local usize.
    let first = unsafe { host_page_size(host, &mut page) };
    let second = if first == 0 {
        // SAFETY: The pointer leads to a live, aligned local buffer of 38 words
        // and count matches its size.
        unsafe {
            host_statistics64(
                host,
                HOST_VM_INFO64,
                stats.0.as_mut_ptr().cast(),
                &mut count,
            )
        }
    } else {
        first
    };
    // SAFETY: The task port is the process constant; the host port is ours
    // and is released exactly once here.
    unsafe {
        mach_port_deallocate(mach_task_self_, host);
    }
    if second != 0 {
        return None;
    }
    let pages = u64::from(stats.0[0]).checked_add(u64::from(stats.0[2]))?;
    crate::pages_bytes(pages, u64::try_from(page).ok()?)
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sysctlbyname(
        name: *const std::ffi::c_char,
        old: *mut c_void,
        old_len: *mut usize,
        new: *mut c_void,
        new_len: usize,
    ) -> c_int;
}

#[cfg(target_os = "macos")]
pub(super) fn memory_pressure() -> Option<crate::MemoryPressure> {
    let mut raw: c_int = 0;
    let mut size = std::mem::size_of::<c_int>();
    // SAFETY: The name is NUL-terminated, the pointers lead to live, aligned
    // locals and the length matches the buffer. The new value is null with
    // length 0, so nothing is written to the system.
    let status = unsafe {
        sysctlbyname(
            c"kern.memorystatus_vm_pressure_level".as_ptr(),
            std::ptr::from_mut(&mut raw).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    crate::memory_pressure_reading(status, size, raw)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn available_memory() -> Option<u64> {
    None
}

#[cfg(target_os = "linux")]
pub(super) fn written(measure: crate::WriteMeasure) -> Option<u64> {
    use std::io::Read as _;

    let file = std::fs::File::open("/proc/self/io").ok()?;
    let mut text = String::new();
    file.take(4096).read_to_string(&mut text).ok()?;
    crate::proc_io_written(&text, measure)
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
#[repr(C)]
struct RusageInfoV2 {
    uuid: [u8; 16],
    user_time: u64,
    system_time: u64,
    pkg_idle_wkups: u64,
    interrupt_wkups: u64,
    pageins: u64,
    wired_size: u64,
    resident_size: u64,
    phys_footprint: u64,
    proc_start_abstime: u64,
    proc_exit_abstime: u64,
    child_user_time: u64,
    child_system_time: u64,
    child_pkg_idle_wkups: u64,
    child_interrupt_wkups: u64,
    child_pageins: u64,
    child_elapsed_abstime: u64,
    diskio_bytesread: u64,
    diskio_byteswritten: u64,
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
}

#[cfg(target_os = "macos")]
pub(super) fn written(measure: crate::WriteMeasure) -> Option<u64> {
    const RUSAGE_INFO_V2: c_int = 2;
    if measure == crate::WriteMeasure::Logical {
        return None;
    }
    let pid = i32::try_from(std::process::id()).ok()?;
    let mut info = RusageInfoV2 {
        uuid: [0; 16],
        user_time: 0,
        system_time: 0,
        pkg_idle_wkups: 0,
        interrupt_wkups: 0,
        pageins: 0,
        wired_size: 0,
        resident_size: 0,
        phys_footprint: 0,
        proc_start_abstime: 0,
        proc_exit_abstime: 0,
        child_user_time: 0,
        child_system_time: 0,
        child_pkg_idle_wkups: 0,
        child_interrupt_wkups: 0,
        child_pageins: 0,
        child_elapsed_abstime: 0,
        diskio_bytesread: 0,
        diskio_byteswritten: 0,
    };
    // SAFETY: The buffer is live, aligned and matches the size of rusage_info_v2
    // for flavor 2; the call only writes into it.
    let result =
        unsafe { proc_pid_rusage(pid, RUSAGE_INFO_V2, std::ptr::from_mut(&mut info).cast()) };
    if result != 0 {
        return None;
    }
    Some(info.diskio_byteswritten)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn written(_measure: crate::WriteMeasure) -> Option<u64> {
    None
}
