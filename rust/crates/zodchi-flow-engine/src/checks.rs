//! The checks of a round, run by the engine itself: each command with bash, in order and each to its end, in an
//! exported copy of the candidate tree, with an environment cut down to
//! what programs need to start (no tokens, keys or credentials from the caller's environment). The real exit code
//! and the log of each command are recorded.
//!
//! Known limit of this version: nothing isolates the network or the file system; a command can still reach the
//! network and read what the user can read. Recorded in docs/flow.md.

mod accounting;
#[cfg(test)]
mod accounting_tests;
mod batch;
pub use self::batch::{TimedCheck, TimeoutRetry, PRE_REVIEW_SOURCE};
mod checkout;
mod evidence;
mod output;
mod runner;
mod slot_workspaces;
mod slots;
mod workspace;

#[cfg(test)]
use self::checkout::*;
pub(crate) use self::checkout::{clear_repo_check_stage, is_check_stage, is_repo_check_stage};
pub use self::evidence::{command_failure, command_timed_out, name, passed, result};
pub(crate) use self::output::credential_url;
use self::output::*;
pub use self::output::{credential_line, review_output, sanitize, screen_paths, tail};
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub use self::runner::browser_variable_cases;
pub(crate) use self::runner::keep_environment;
use self::runner::*;
pub use self::runner::{
    end_group, find_bash, git_version_supported, preflight, preflight_tools, reap_unended,
    record_process, run_commands, run_list, run_setup, valid_browser_variable,
};
pub use self::slot_workspaces::CheckWorkspace;
#[cfg(test)]
use self::slots::*;
pub(crate) use self::slots::{live_slot_owners, with_idle_slot};
#[doc(hidden)]
pub use self::slots::{live_slot_owners_in, with_idle_slot_in};
pub(crate) use self::workspace::clear_export;
use self::workspace::*;
pub use self::workspace::{remove, temp_dir};

use crate::{
    claims,
    git::Git,
    journal::{self, Journal},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, Metadata, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use zodchi_core::process::{command_without_window, process_start, stop_process};
use zodchi_core::util::{
    fail, iso, now_ms, parse_iso_ms, pause, read_stored, sha256_hex, write_json_atomic,
    GatewayError, Result,
};

/// What a check command may see of the caller's environment: where programs and the user's tool chains are, the
/// temporary folder and the locale. Nothing else passes.
pub const KEEP: [&str; 30] = [
    "PATH",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "HOME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
    "OS",
    "USER",
    "USERNAME",
    "LOGNAME",
    "CARGO_HOME",
    "RUSTUP_HOME",
];

pub const DEFAULT_BROWSER_VARIABLE: &str = "ZODCHI_ACCEPTANCE_CHROMIUM";

const CHECK_SLOT_DIR: &str = "ZODCHI_CHECK_SLOT_DIR";
const NESTED_CHECK_SLOT: &str = "ZODCHI_CHECK_SLOT_NESTED";

struct SlotFiles {
    lock: File,
    receipt: PathBuf,
}

enum SlotReceipt {
    Missing,
    Damaged,
    Owner(Value),
}

/// The kernel lock is the authority. The adjacent receipt can be read while a Windows file lock is held.
/// It names the holder and, until a command is settled, the child to stop before any other run can use the slot.
pub struct CheckSlot {
    files: Vec<SlotFiles>,
    owner: Value,
    damaged_receipt: bool,
    descendant_dir: Option<PathBuf>,
    wildcard_slot_one: bool,
    workspace_home: PathBuf,
}

pub struct ProjectPaths {
    pub cache: PathBuf,
    parent: PathBuf,
    /// The repository's top level, recorded beside its check checkout when one is prepared.
    repository: Option<PathBuf>,
}

pub(crate) const CHECKS_DIR: &str = "flow-checks";

const CHECK_WORKSPACE: &str = ".git/zodchi-check-workspace.json";
const ERROR_SHARING_VIOLATION: i32 = 32;

struct StagedExport(PathBuf);

impl Drop for StagedExport {
    fn drop(&mut self) {
        let _ = clear_repo_check_stage(&self.0);
    }
}

/// What the journal is told about a check command: it started (its pid), or its process tree has ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Started,
    Ended,
}

/// The gate every check command passes: bash waits for the engine's word on stdin and only then runs the command
/// (`$1`) in its own place (the same pid). The engine gives the word after the pid and start time are in the journal;
/// when the engine is gone first, stdin closes and the gate exits 125 without running anything.
const GATE: &str = "IFS= read -r go || exit 125; [ \"$go\" = go ] || exit 125; set -- \"$BASH\" \"$@\"; for assignment in \"${@:3}\"; do export \"$assignment\" || exit 125; done; exec \"$1\" -c \"$2\" </dev/null";

#[derive(Default)]
pub struct CommandEnvironment<'a> {
    pub repo: Option<&'a Path>,
    pub extra: Option<&'a BTreeMap<String, String>>,
}

#[derive(Default)]
struct CommandExit {
    pid: Option<u32>,
    code: Option<i32>,
    ms: u64,
    note: String,
    excerpt: Option<String>,
}

pub const STOPPED_EXCERPT_LIMIT: usize = 1024;

type ProcessObserver<'a> = dyn FnMut(Phase, u32, Option<&str>) -> Result<()> + 'a;

#[cfg(windows)]
mod windows_job {
    use std::ffi::{c_void, OsStr};
    use std::fs::File;
    use std::io::{self, PipeWriter};
    use std::mem::{size_of, size_of_val};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::ExitStatusExt;
    use std::process::{Command, ExitStatus};
    use std::ptr::{null, null_mut};

    use super::{pause, Duration, Instant};

    type Handle = *mut c_void;
    const EXTENDED_LIMITS: i32 = 9;
    const BASIC_ACCOUNTING: i32 = 1;
    const KILL_ON_CLOSE: u32 = 0x2000;
    const JOB_QUERY_AND_TERMINATE: u32 = 0x0004 | 0x0008;
    const JOB_LIST: usize = 0x0002_000d;
    const HANDLE_LIST: usize = 0x0002_0002;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const STARTF_USESTDHANDLES: u32 = 0x100;
    const DUPLICATE_SAME_ACCESS: u32 = 2;

    #[repr(C)]
    #[derive(Default)]
    struct BasicLimits {
        process_time: i64,
        job_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority: u32,
        scheduling: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        process_memory: usize,
        job_memory: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Accounting {
        times: [i64; 4],
        page_faults: u32,
        total_processes: u32,
        active_processes: u32,
        terminated_processes: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct AccountingAndIo {
        basic: Accounting,
        io: [u64; 6],
    }

    #[repr(C)]
    struct Startup {
        size: u32,
        reserved: *mut u16,
        desktop: *mut u16,
        title: *mut u16,
        geometry: [u32; 7],
        flags: u32,
        show: u16,
        reserved2_size: u16,
        reserved2: *mut u8,
        stdin: Handle,
        stdout: Handle,
        stderr: Handle,
    }

    #[repr(C)]
    struct StartupEx {
        startup: Startup,
        attributes: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInfo {
        process: Handle,
        thread: Handle,
        pid: u32,
        tid: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attributes: *mut c_void, name: *const u16) -> Handle;
        fn OpenJobObjectW(access: u32, inherit: i32, name: *const u16) -> Handle;
        fn SetInformationJobObject(job: Handle, class: i32, info: *const c_void, size: u32) -> i32;
        fn QueryInformationJobObject(
            job: Handle,
            class: i32,
            info: *mut c_void,
            size: u32,
            returned: *mut u32,
        ) -> i32;
        fn TerminateJobObject(job: Handle, code: u32) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn DuplicateHandle(
            source: Handle,
            handle: Handle,
            target: Handle,
            new: *mut Handle,
            access: u32,
            inherit: i32,
            options: u32,
        ) -> i32;
        fn InitializeProcThreadAttributeList(
            list: *mut c_void,
            count: u32,
            flags: u32,
            size: *mut usize,
        ) -> i32;
        fn UpdateProcThreadAttribute(
            list: *mut c_void,
            flags: u32,
            attribute: usize,
            value: *mut c_void,
            size: usize,
            previous: *mut c_void,
            returned: *mut usize,
        ) -> i32;
        fn DeleteProcThreadAttributeList(list: *mut c_void);
        fn CreateProcessW(
            app: *const u16,
            command: *mut u16,
            process_security: *const c_void,
            thread_security: *const c_void,
            inherit: i32,
            flags: u32,
            env: *const c_void,
            cwd: *const u16,
            startup: *mut Startup,
            info: *mut ProcessInfo,
        ) -> i32;
        fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
        fn GetExitCodeProcess(handle: Handle, code: *mut u32) -> i32;
    }

    struct Attributes(*mut c_void);

    impl Drop for Attributes {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) }
        }
    }

    pub(super) struct Child {
        id: u32,
        process: OwnedHandle,
    }

    impl Child {
        pub fn id(&self) -> u32 {
            self.id
        }

        pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            match unsafe { WaitForSingleObject(self.process.as_raw_handle(), 0) } {
                0 => {
                    let mut code = 0;
                    if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &mut code) } == 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(Some(ExitStatus::from_raw(code)))
                }
                258 => Ok(None), // WAIT_TIMEOUT
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    pub(super) struct Job {
        handle: OwnedHandle,
        name: String,
    }

    impl Job {
        pub(super) fn set_cpu_hard_cap(&self, rate: u32) -> io::Result<()> {
            #[repr(C)]
            struct CpuRate {
                flags: u32,
                rate: u32,
            }
            let info = CpuRate {
                flags: 0x1 | 0x4,
                rate,
            };
            if unsafe {
                SetInformationJobObject(
                    self.handle.as_raw_handle(),
                    15,
                    (&info as *const CpuRate).cast(),
                    size_of_val(&info) as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }

        pub fn new() -> io::Result<Self> {
            let name = format!("Global\\zodchi-check-{:032x}", rand::random::<u128>());
            let wide = wide(OsStr::new(&name))?;
            let handle = unsafe { CreateJobObjectW(null_mut(), wide.as_ptr()) };
            let error = io::Error::last_os_error();
            if handle.is_null() {
                return Err(error);
            }
            // Null security attributes make this handle non-inheritable.
            let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
            if error.raw_os_error() == Some(183) {
                // ERROR_ALREADY_EXISTS
                return Err(error);
            }
            let mut limits = ExtendedLimits::default();
            limits.basic.flags = KILL_ON_CLOSE;
            if unsafe {
                SetInformationJobObject(
                    handle.as_raw_handle(),
                    EXTENDED_LIMITS,
                    (&limits as *const ExtendedLimits).cast(),
                    size_of_val(&limits) as u32,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle, name })
        }

        pub fn name(&self) -> &str {
            &self.name
        }

        pub fn spawn(&self, command: &Command, log: &File) -> io::Result<(Child, PipeWriter)> {
            let (reader, writer) = io::pipe()?;
            let input = inheritable(&reader)?;
            let output = inheritable(log)?;
            let directory = command
                .get_current_dir()
                .map(|path| wide(path.as_os_str()))
                .transpose()?;
            let mut argv = Vec::new();
            for arg in std::iter::once(command.get_program()).chain(command.get_args()) {
                if !argv.is_empty() {
                    argv.push(b' ' as u16);
                }
                quote_arg(arg, &mut argv)?;
            }
            argv.push(0);
            let env = environment(command)?;

            let mut size = 0;
            unsafe {
                InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
            }
            let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list = storage.as_mut_ptr().cast();
            if size == 0 || unsafe { InitializeProcThreadAttributeList(list, 2, 0, &mut size) } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let mut handles = [input.as_raw_handle(), output.as_raw_handle()];
            let mut jobs = [self.handle.as_raw_handle()];
            let _attributes = Attributes(list);
            for (attribute, values) in [
                (HANDLE_LIST, handles.as_mut_slice()),
                (JOB_LIST, jobs.as_mut_slice()),
            ] {
                if unsafe {
                    UpdateProcThreadAttribute(
                        list,
                        0,
                        attribute,
                        values.as_mut_ptr().cast(),
                        size_of_val(values),
                        null_mut(),
                        null_mut(),
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            let mut startup: StartupEx = unsafe { std::mem::zeroed() };
            startup.startup.size = size_of::<StartupEx>() as u32;
            startup.startup.flags = STARTF_USESTDHANDLES;
            startup.startup.stdin = input.as_raw_handle();
            startup.startup.stdout = output.as_raw_handle();
            startup.startup.stderr = output.as_raw_handle();
            startup.attributes = list;
            let mut info: ProcessInfo = unsafe { std::mem::zeroed() };
            let flags =
                CREATE_NO_WINDOW | EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT;
            let cwd = directory.as_ref().map_or(null(), |wide| wide.as_ptr());
            // Bash may itself be a launcher. The OS assigns the job before any code in it can run.
            if unsafe {
                CreateProcessW(
                    null(),
                    argv.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    flags,
                    env.as_ptr().cast(),
                    cwd,
                    &mut startup.startup,
                    &mut info,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
            let _thread = unsafe { OwnedHandle::from_raw_handle(info.thread) };
            let process = unsafe { OwnedHandle::from_raw_handle(info.process) };
            Ok((
                Child {
                    id: info.pid,
                    process,
                },
                writer,
            ))
        }

        pub fn settle(&self) -> io::Result<()> {
            settle(&self.handle)?;
            collect_accounting(&self.handle);
            Ok(())
        }
    }

    fn collect_accounting(handle: &OwnedHandle) {
        let mut info = AccountingAndIo::default();
        let ok = unsafe {
            QueryInformationJobObject(
                handle.as_raw_handle(),
                8,
                (&mut info as *mut AccountingAndIo).cast(),
                size_of_val(&info) as u32,
                null_mut(),
            )
        };
        if ok == 0 {
            super::accounting::set_unavailable(format!(
                "job accounting query failed: {}",
                io::Error::last_os_error()
            ));
        } else {
            super::accounting::set_measurement(
                (info.basic.times[0]
                    .saturating_add(info.basic.times[1])
                    .max(0) as u64)
                    / 10_000,
                info.io[4],
                info.io[1],
                info.io[3],
            );
        }
    }

    fn inheritable(handle: &impl AsRawHandle) -> io::Result<OwnedHandle> {
        let me = unsafe { GetCurrentProcess() };
        let mut copy = null_mut();
        if unsafe {
            DuplicateHandle(
                me,
                handle.as_raw_handle(),
                me,
                &mut copy,
                0,
                1,
                DUPLICATE_SAME_ACCESS,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { OwnedHandle::from_raw_handle(copy) })
    }

    fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
        let mut wide: Vec<_> = value.encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "an argument contains a NUL",
            ));
        }
        wide.push(0);
        Ok(wide)
    }

    // Keep Rust's familiar Windows CRT quoting for a Bash program, one argument at a time.
    fn quote_arg(arg: &OsStr, argv: &mut Vec<u16>) -> io::Result<()> {
        const QUOTE: u16 = b'"' as u16;
        const BACKSLASH: u16 = b'\\' as u16;
        argv.push(QUOTE);
        let mut slashes = 0;
        for unit in arg.encode_wide() {
            match unit {
                0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "an argument contains a NUL",
                    ))
                }
                BACKSLASH => {
                    slashes += 1;
                    continue;
                }
                QUOTE => slashes = slashes * 2 + 1,
                _ => {}
            }
            argv.extend(std::iter::repeat_n(BACKSLASH, slashes));
            argv.push(unit);
            slashes = 0;
        }
        argv.extend(std::iter::repeat_n(BACKSLASH, slashes * 2));
        argv.push(QUOTE);
        Ok(())
    }

    fn environment(command: &Command) -> io::Result<Vec<u16>> {
        let mut block = Vec::new();
        for (key, value) in command
            .get_envs()
            .filter_map(|(key, value)| Some((key, value?)))
        {
            let mut pair = key.to_os_string();
            pair.push("=");
            pair.push(value);
            block.extend(wide(&pair)?);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        Ok(block)
    }

    pub(super) fn settle_named(name: &str) -> io::Result<()> {
        let wide = wide(OsStr::new(name))?;
        let handle = unsafe { OpenJobObjectW(JOB_QUERY_AND_TERMINATE, 0, wide.as_ptr()) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            // Closing the last handle terminates the associated processes and destroys the job.
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            };
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        settle(&handle)?;
        collect_accounting(&handle);
        Ok(())
    }

    fn active_processes(job: Handle) -> io::Result<u32> {
        let mut info = Accounting::default();
        if unsafe {
            QueryInformationJobObject(
                job,
                BASIC_ACCOUNTING,
                (&mut info as *mut Accounting).cast(),
                size_of::<Accounting>() as u32,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(info.active_processes)
    }

    fn settle(job: &OwnedHandle) -> io::Result<()> {
        let handle = job.as_raw_handle();
        if active_processes(handle)? == 0 {
            return Ok(());
        }
        if unsafe { TerminateJobObject(handle, 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        while active_processes(handle)? != 0 {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the job still has active processes",
                ));
            }
            pause(25);
        }
        Ok(())
    }
}

pub struct CheckBatch<'a> {
    pub step: &'a str,
    pub round: u32,
    pub attempt: u32,
    pub tree: &'a str,
    pub head: Option<&'a str>,
    pub logs: &'a Path,
    pub limit: Duration,
    pub environment: CommandEnvironment<'a>,
    pub checks: (&'a str, &'a [String]),
    pub verify: (&'a str, &'a [String]),
}

pub enum CheckOutcome {
    Finished {
        checkout: PathBuf,
        evidence: Vec<Value>,
    },
    Unknown(String),
}

#[derive(Default)]
pub(crate) struct AdditionalChecks<'a> {
    pub setup: &'a [String],
    pub full: &'a [String],
}

type CommandGroup<'a> = (&'a str, &'a [String], bool);

pub const WITHHELD_LINE: &str = "[source line withheld]";
pub const LEGACY_WITHHELD_LINE: &str = "[a line that may hold a credential is left out]";

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            Self(temp_dir("test", "check-slot").unwrap())
        }

        fn journal(&self, id: &str) -> Journal {
            Journal::create(&self.0, id, &json!({})).unwrap()
        }

        fn acquire(&self, journal: &mut Journal, step: &str) -> CheckSlot {
            let files = open_slot_in(&self.0.join("locks")).unwrap();
            CheckSlot::acquire_open(&self.0, journal, step, 1, vec![files]).unwrap()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = clear_export(&self.0);
        }
    }

    #[test]
    fn check_commands_receive_a_private_slot_unique_to_the_holder() {
        let fixture = Fixture::new();
        let root = fixture.0.join(CHECKS_DIR);
        let mut seen = Vec::new();
        for id in ["first", "second"] {
            let mut journal = fixture.journal(id);
            let mut slot = fixture.acquire(&mut journal, "verify");
            let dir = slot.descendant_dir(&root).unwrap().to_path_buf();
            assert!(dir.starts_with(&root));
            assert!(dir.is_dir());
            let log = fixture.0.join(format!("{id}.log"));
            let exit = run_one(
                &find_bash(),
                "printf '%s\\n%s\\n' \"$ZODCHI_CHECK_SLOT_DIR\" \"$ZODCHI_CHECK_SLOT_NESTED\"",
                &fixture.0,
                &log,
                Duration::from_secs(15),
                &CommandEnvironment::default(),
                Some(&dir),
                |_, _| Ok(()),
            )
            .unwrap()
            .0;
            assert_eq!(exit.code, Some(0), "{}", exit.note);
            let output = fs::read_to_string(log).unwrap();
            let mut lines = output.lines();
            assert_eq!(Path::new(lines.next().unwrap()), dir);
            assert_eq!(lines.next(), Some("1"));
            drop(slot);
            assert!(!dir.exists());
            seen.push(dir);
        }
        assert_ne!(seen[0], seen[1]);
    }

    #[test]
    fn abandoned_descendant_slot_is_reclaimed_after_the_child_is_settled() {
        let fixture = Fixture::new();
        let mut first = fixture.journal("first");
        let mut slot = fixture.acquire(&mut first, "verify");
        let dir = slot
            .descendant_dir(&fixture.0.join(CHECKS_DIR))
            .unwrap()
            .to_path_buf();
        drop(open_slot_in(&dir).unwrap());
        // Model a holder lost after its child was settled but before directory cleanup.
        let previous = slot.owner.clone();
        slot.descendant_dir = None;
        drop(slot);
        write_json_atomic(&fixture.0.join("locks/check-slot.json"), &previous).unwrap();
        assert!(dir.exists());

        let mut next = fixture.journal("next");
        let mut slot = fixture.acquire(&mut next, "verify");
        assert!(!dir.exists());
        let fresh = slot.descendant_dir(&fixture.0.join(CHECKS_DIR)).unwrap();
        assert_ne!(fresh, dir.as_path());
    }

    #[test]
    fn recovery_keeps_an_abandoned_directory_while_its_nested_slot_is_busy() {
        let fixture = Fixture::new();
        let mut first = fixture.journal("first");
        let mut slot = fixture.acquire(&mut first, "verify");
        let dir = slot
            .descendant_dir(&fixture.0.join(CHECKS_DIR))
            .unwrap()
            .to_path_buf();
        let nested = open_slot_in(&dir).unwrap();
        nested.lock.try_lock().unwrap();
        let previous = slot.owner.clone();
        slot.descendant_dir = None;
        drop(slot);
        write_json_atomic(&fixture.0.join("locks/check-slot.json"), &previous).unwrap();

        let mut next = fixture.journal("next");
        let files = open_slot_in(&fixture.0.join("locks")).unwrap();
        let error = CheckSlot::acquire_open(&fixture.0, &mut next, "verify", 1, vec![files])
            .err()
            .unwrap();
        assert!(error.0.contains("still in use"), "{error}");
        assert!(dir.exists());
        assert_eq!(
            read_stored(&fixture.0.join("locks/check-slot.json")).unwrap()["runId"],
            "first"
        );
        drop(nested);

        let _slot = fixture.acquire(&mut next, "verify");
        assert!(!dir.exists());
    }

    // Model two holders lost after publishing their descendants, without leaving a process running.
    fn abandoned_two_generations(fixture: &Fixture) -> (PathBuf, PathBuf) {
        let root = fixture.0.join(CHECKS_DIR);
        let mut first = fixture.journal("first");
        let mut outer = fixture.acquire(&mut first, "verify");
        let first_dir = outer.descendant_dir(&root).unwrap().to_path_buf();

        let mut middle_journal = fixture.journal("middle");
        let files = open_slot_in(&first_dir).unwrap();
        let mut middle = CheckSlot::acquire_open_mode(
            &fixture.0,
            &mut middle_journal,
            "verify",
            1,
            vec![files],
            true,
            None,
        )
        .unwrap();
        let second_dir = middle.descendant_dir(&root).unwrap().to_path_buf();
        let leaf = open_slot_in(&second_dir).unwrap();
        write_json_atomic(
            &leaf.receipt,
            &json!({ "runId": "leaf", "home": fixture.0, "child": null }),
        )
        .unwrap();
        drop(leaf);

        let middle_owner = middle.owner.clone();
        middle.descendant_dir = None;
        drop(middle);
        write_json_atomic(&first_dir.join("check-slot.json"), &middle_owner).unwrap();

        let outer_owner = outer.owner.clone();
        outer.descendant_dir = None;
        drop(outer);
        write_json_atomic(&fixture.0.join("locks/check-slot.json"), &outer_owner).unwrap();
        (first_dir, second_dir)
    }

    #[test]
    fn recovery_reclaims_all_abandoned_descendant_generations() {
        let fixture = Fixture::new();
        let (first_dir, second_dir) = abandoned_two_generations(&fixture);
        let mut next = fixture.journal("next");
        let slot = fixture.acquire(&mut next, "verify");
        drop(slot);

        assert!(!first_dir.exists());
        assert!(!second_dir.exists());
        assert!(!fixture.0.join("locks/check-slot.json").exists());
    }

    #[test]
    fn descendant_recovery_command() {
        let Some(ready) = std::env::var_os("ZODCHI_TEST_DESCENDANT_READY") else {
            return;
        };
        fs::write(ready, "ready").unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }

    #[test]
    fn recovery_settles_the_nested_receipts_command() {
        struct ChildGuard {
            stop: std::sync::mpsc::Sender<()>,
            waiter: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.stop.send(());
                if let Some(waiter) = self.waiter.take() {
                    let _ = waiter.join();
                }
            }
        }

        let fixture = Fixture::new();
        let (first_dir, second_dir) = abandoned_two_generations(&fixture);
        let ready_path = fixture.0.join("child-ready");
        let mut command = command_without_window(std::env::current_exe().unwrap());
        command
            .args(["--exact", "checks::tests::descendant_recovery_command"])
            .env("ZODCHI_TEST_DESCENDANT_READY", &ready_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let (stop, stopping) = std::sync::mpsc::channel();
        let (finished, exit) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    let _ = finished.send(true);
                    break;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = finished.send(false);
                    break;
                }
            }
            if stopping.recv_timeout(Duration::from_millis(25)).is_ok() {
                let _ = child.kill();
                let _ = child.wait();
                let _ = finished.send(false);
                break;
            }
        });
        let guard = ChildGuard {
            stop,
            waiter: Some(waiter),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready_path.exists() && Instant::now() < deadline {
            pause(25);
        }
        let ready = ready_path.exists();
        let start = ready.then(|| process_start(pid)).flatten();
        let mut next = fixture.journal("next");
        let recovery = start.as_ref().map(|start| {
            let receipt = first_dir.join("check-slot.json");
            let mut previous = read_stored(&receipt).unwrap();
            previous["child"] = json!({ "pid": pid, "start": start, "step": "verify" });
            write_json_atomic(&receipt, &previous).unwrap();
            let files = open_slot_in(&fixture.0.join("locks")).unwrap();
            CheckSlot::acquire_open(&fixture.0, &mut next, "verify", 1, vec![files])
        });
        let settled = exit.recv_timeout(Duration::from_secs(2)).unwrap_or(false);
        drop(guard);
        let slot = recovery.and_then(|result| result.ok());
        let recovered = slot.is_some();
        drop(slot);

        assert!(ready, "the nested command did not start");
        assert!(
            start.is_some(),
            "the nested command could not be identified"
        );
        assert!(settled, "the nested command was not settled by recovery");
        assert!(recovered, "recovery did not acquire the outer slot");
        assert!(!first_dir.exists());
        assert!(!second_dir.exists());
    }

    #[test]
    fn recovery_settles_outer_child_before_unlocking_or_removing_descendants() {
        struct ChildGuard {
            stop: std::sync::mpsc::Sender<()>,
            waiter: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.stop.send(());
                if let Some(waiter) = self.waiter.take() {
                    let _ = waiter.join();
                }
            }
        }

        let fixture = Fixture::new();
        let (first_dir, second_dir) = abandoned_two_generations(&fixture);
        let ready_path = fixture.0.join("outer-child-ready");
        let mut command = command_without_window(std::env::current_exe().unwrap());
        command
            .args(["--exact", "checks::tests::descendant_recovery_command"])
            .env("ZODCHI_TEST_DESCENDANT_READY", &ready_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let (stop, stopping) = std::sync::mpsc::channel();
        let (finished, exit) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    let _ = finished.send(true);
                    break;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = finished.send(false);
                    break;
                }
            }
            if stopping.recv_timeout(Duration::from_millis(25)).is_ok() {
                let _ = child.kill();
                let _ = child.wait();
                let _ = finished.send(false);
                break;
            }
        });
        let guard = ChildGuard {
            stop,
            waiter: Some(waiter),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready_path.exists() && Instant::now() < deadline {
            pause(25);
        }
        let ready = ready_path.exists();
        let start = ready.then(|| process_start(pid)).flatten();
        let mut observed = Vec::new();
        let recovery = start.as_ref().map(|start| -> Result<()> {
            let files = open_slot_in(&fixture.0.join("locks"))?;
            files
                .lock
                .try_lock()
                .map_err(|error| GatewayError(format!("{error:?}")))?;
            let mut previous = read_stored(&files.receipt)
                .ok_or_else(|| GatewayError("missing outer receipt".into()))?;
            previous["child"] = json!({ "pid": pid, "start": start, "step": "verify" });
            write_json_atomic(&files.receipt, &previous)?;
            let recover = vec![(files, previous)];
            let mut held = Vec::new();
            collect_descendant_dirs(&recover[0].1, &mut held)?;
            reclaim_descendant_dirs(&recover, held, "verify", |child, step| {
                let paths = [&first_dir, &second_dir];
                let directories_exist = paths.iter().all(|path| path.is_dir());
                let locks_held = paths.iter().all(|path| {
                    OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(path.join("check-slot.lock"))
                        .ok()
                        .is_some_and(|lock| {
                            matches!(lock.try_lock(), Err(TryLockError::WouldBlock))
                        })
                });
                observed.push((directories_exist, locks_held));
                settle_process(child, step).map(|_| ())
            })
        });
        let settled = exit.recv_timeout(Duration::from_secs(2)).unwrap_or(false);
        drop(guard);
        pause(100);
        let removed = !first_dir.exists() && !second_dir.exists();

        assert!(ready, "the outer command did not start");
        assert!(start.is_some(), "the outer command could not be identified");
        assert!(
            recovery.is_some_and(|result| result.is_ok()),
            "recovery failed"
        );
        assert!(settled, "the outer command was not settled by recovery");
        assert_eq!(observed, vec![(true, true)]);
        assert!(removed, "a descendant directory remained or was recreated");
    }

    #[test]
    fn recovery_preserves_both_generations_when_the_deeper_slot_is_busy() {
        let fixture = Fixture::new();
        let (first_dir, second_dir) = abandoned_two_generations(&fixture);
        let busy = open_slot_in(&second_dir).unwrap();
        busy.lock.try_lock().unwrap();
        let mut next = fixture.journal("next");
        let files = open_slot_in(&fixture.0.join("locks")).unwrap();
        let error = CheckSlot::acquire_open(&fixture.0, &mut next, "verify", 1, vec![files])
            .err()
            .unwrap();

        assert!(error.0.contains("still in use"), "{error}");
        assert!(first_dir.join("check-slot.json").is_file());
        assert!(second_dir.join("check-slot.json").is_file());
        assert!(fixture.0.join("locks/check-slot.json").is_file());
        drop(busy);
        let slot = fixture.acquire(&mut next, "verify");
        drop(slot);
        assert!(!first_dir.exists());
        assert!(!second_dir.exists());
    }

    #[test]
    fn busy_deeper_slot_preserves_live_ancestor_child_and_receipts() {
        struct ChildGuard {
            stop: std::sync::mpsc::Sender<()>,
            waiter: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                let _ = self.stop.send(());
                if let Some(waiter) = self.waiter.take() {
                    let _ = waiter.join();
                }
            }
        }

        let fixture = Fixture::new();
        let (first_dir, second_dir) = abandoned_two_generations(&fixture);
        let busy = open_slot_in(&second_dir).unwrap();
        busy.lock.try_lock().unwrap();
        let ready_path = fixture.0.join("busy-child-ready");
        let mut command = command_without_window(std::env::current_exe().unwrap());
        command
            .args(["--exact", "checks::tests::descendant_recovery_command"])
            .env("ZODCHI_TEST_DESCENDANT_READY", &ready_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        let mut child = command.spawn().unwrap();
        let pid = child.id();
        let (stop, stopping) = std::sync::mpsc::channel();
        let (finished, exit) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn(move || loop {
            match child.try_wait() {
                Ok(Some(_)) => {
                    let _ = finished.send(true);
                    break;
                }
                Ok(None) => {}
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = finished.send(false);
                    break;
                }
            }
            if stopping.recv_timeout(Duration::from_millis(25)).is_ok() {
                let _ = child.kill();
                let _ = child.wait();
                let _ = finished.send(false);
                break;
            }
        });
        let guard = ChildGuard {
            stop,
            waiter: Some(waiter),
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        while !ready_path.exists() && Instant::now() < deadline {
            pause(25);
        }
        let ready = ready_path.exists();
        let start = ready.then(|| process_start(pid)).flatten();
        let outer_receipt = fixture.0.join("locks/check-slot.json");
        let first_receipt = first_dir.join("check-slot.json");
        let second_receipt = second_dir.join("check-slot.json");
        let mut next = fixture.journal("next");
        let observed = start.as_ref().map(|start| {
            for receipt in [&outer_receipt, &first_receipt] {
                let mut previous = read_stored(receipt).unwrap();
                previous["child"] = json!({ "pid": pid, "start": start, "step": "verify" });
                write_json_atomic(receipt, &previous).unwrap();
            }
            let before: Vec<_> = [&outer_receipt, &first_receipt, &second_receipt]
                .iter()
                .map(|path| fs::read(path).unwrap())
                .collect();
            let files = open_slot_in(&fixture.0.join("locks")).unwrap();
            let error = CheckSlot::acquire_open(&fixture.0, &mut next, "verify", 1, vec![files])
                .err()
                .map(|error| error.to_string());
            let after: Vec<_> = [&outer_receipt, &first_receipt, &second_receipt]
                .iter()
                .map(|path| fs::read(path).ok())
                .collect();
            (
                before,
                after,
                error,
                first_dir.is_dir(),
                second_dir.is_dir(),
            )
        });
        let still_running = matches!(
            exit.recv_timeout(Duration::from_millis(300)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        drop(guard);
        drop(busy);

        assert!(ready, "the nested command did not start");
        assert!(
            start.is_some(),
            "the nested command could not be identified"
        );
        assert!(still_running, "recovery ended the nested command");
        let (before, after, error, first_exists, second_exists) = observed.unwrap();
        assert!(error.is_some_and(|error| error.contains("still in use")));
        assert_eq!(after, before.into_iter().map(Some).collect::<Vec<_>>());
        assert!(first_exists && second_exists);
    }

    #[test]
    fn recovery_stops_at_a_descendant_cycle() {
        let fixture = Fixture::new();
        let (first_dir, second_dir) = abandoned_two_generations(&fixture);
        let receipt = second_dir.join("check-slot.json");
        let mut previous = read_stored(&receipt).unwrap();
        previous["descendantSlot"] = json!(first_dir.file_name().unwrap().to_str().unwrap());
        write_json_atomic(&receipt, &previous).unwrap();

        let mut next = fixture.journal("next");
        let slot = fixture.acquire(&mut next, "verify");
        drop(slot);
        assert!(!first_dir.exists());
        assert!(!second_dir.exists());
    }

    #[test]
    fn recovery_skips_invalid_missing_and_damaged_descendant_references() {
        for case in ["outside", "missing", "invalid", "damaged", "damaged-child"] {
            let fixture = Fixture::new();
            let (first_dir, second_dir) = abandoned_two_generations(&fixture);
            let outside_home = fixture.0.join("outside");
            let name = format!(".nested-slot-{:032x}", 19);
            let outside = outside_home.join(CHECKS_DIR).join(&name);
            fs::create_dir_all(&outside).unwrap();
            let marker = outside.join("marker");
            fs::write(&marker, "keep").unwrap();
            let receipt = first_dir.join("check-slot.json");
            if case == "damaged" {
                fs::write(&receipt, b"{").unwrap();
            } else {
                let mut previous = read_stored(&receipt).unwrap();
                match case {
                    "outside" => {
                        previous["home"] = json!(outside_home);
                        previous["descendantSlot"] = json!(name);
                    }
                    "missing" => previous["descendantSlot"] = json!(name),
                    "invalid" => previous["descendantSlot"] = json!("../outside"),
                    "damaged-child" => previous["child"] = json!({}),
                    _ => unreachable!(),
                }
                write_json_atomic(&receipt, &previous).unwrap();
            }
            let mut next = fixture.journal("next");
            let slot = fixture.acquire(&mut next, "verify");
            drop(slot);
            assert!(!first_dir.exists(), "{case}");
            assert!(second_dir.is_dir(), "{case}");
            assert!(marker.is_file(), "{case}");
            assert!(!fixture.0.join("locks/check-slot.json").exists(), "{case}");
        }
    }

    // This is also invoked in a separate test process so its environment can be set without racing other tests.
    #[test]
    fn nested_check_slot_process() {
        let Some(role) = std::env::var_os("ZODCHI_TEST_NESTED_ROLE") else {
            return;
        };
        let role = role.to_str().unwrap();
        let root = PathBuf::from(std::env::var_os("ZODCHI_TEST_NESTED_ROOT").unwrap());
        let home = root.join("home");
        let mut journal = Journal::create(&home, role, &json!({})).unwrap();
        let mut slot = CheckSlot::acquire(&home, &mut journal, "verify", 1).unwrap();
        if role == "unrelated" {
            assert!(journal
                .events()
                .iter()
                .any(|event| event["kind"] == "waiting for the check slot"));
            return;
        }
        assert!(!journal
            .events()
            .iter()
            .any(|event| event["kind"] == "waiting for the check slot"));
        if role.starts_with("outer") {
            assert_eq!(std::env::var_os(NESTED_CHECK_SLOT), None);
            if role == "outer-override" {
                let chosen = fs::canonicalize(root.join("chosen-slot")).unwrap();
                assert_eq!(slot.files[0].receipt.parent(), Some(chosen.as_path()));
            } else {
                assert!(std::env::var_os(CHECK_SLOT_DIR).is_none());
                assert!(slot.files[0]
                    .receipt
                    .starts_with(fs::canonicalize(&root).unwrap()));
            }
        } else {
            assert_eq!(
                std::env::var_os(NESTED_CHECK_SLOT).as_deref(),
                Some(std::ffi::OsStr::new("1"))
            );
            let chosen = PathBuf::from(std::env::var_os(CHECK_SLOT_DIR).unwrap());
            assert_eq!(
                slot.files[0].receipt.parent(),
                Some(fs::canonicalize(&chosen).unwrap().as_path())
            );
            assert!(matches!(
                open_slot_in(&chosen).unwrap().lock.try_lock(),
                Err(TryLockError::WouldBlock)
            ));
            if role == "leaf" {
                let outer = PathBuf::from(std::env::var_os("ZODCHI_TEST_OUTER_DIR").unwrap());
                assert_ne!(chosen, outer);
                return;
            }
        }
        let child_role = if role.starts_with("outer") {
            "middle"
        } else {
            "leaf"
        };
        let dir = slot
            .descendant_dir(&home.join(CHECKS_DIR))
            .unwrap()
            .to_path_buf();
        if role == "middle" {
            assert_ne!(
                dir,
                PathBuf::from(std::env::var_os(CHECK_SLOT_DIR).unwrap())
            );
        }
        let outer = if role.starts_with("outer") {
            dir.clone()
        } else {
            PathBuf::from(std::env::var_os("ZODCHI_TEST_OUTER_DIR").unwrap())
        };
        let mut extra = BTreeMap::new();
        extra.insert("ZODCHI_TEST_NESTED_ROLE".into(), child_role.into());
        extra.insert(
            "ZODCHI_TEST_NESTED_ROOT".into(),
            root.to_string_lossy().into_owned(),
        );
        extra.insert(
            "ZODCHI_TEST_OUTER_DIR".into(),
            outer.to_string_lossy().into_owned(),
        );
        extra.insert(
            "ZODCHI_TEST_HELPER".into(),
            std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        );
        let log = root.join(format!("{role}-{child_role}.log"));
        let exit = run_one(
            &find_bash(),
            "\"$ZODCHI_TEST_HELPER\" --exact checks::tests::nested_check_slot_process --nocapture",
            &root,
            &log,
            Duration::from_secs(15),
            &CommandEnvironment {
                repo: None,
                extra: Some(&extra),
            },
            Some(&dir),
            |_, _| Ok(()),
        )
        .unwrap()
        .0;
        assert_eq!(
            exit.code,
            Some(0),
            "{}\n{}",
            exit.note,
            fs::read_to_string(log).unwrap()
        );
    }

    #[test]
    fn nested_commands_acquire_two_generations_under_default_and_overridden_slots() {
        for role in ["outer-default", "outer-override"] {
            let fixture = Fixture::new();
            let tmp = fixture.0.join("tmp");
            fs::create_dir(&tmp).unwrap();
            let mut extra = BTreeMap::new();
            extra.insert("ZODCHI_TEST_NESTED_ROLE".into(), role.into());
            extra.insert(
                "ZODCHI_TEST_NESTED_ROOT".into(),
                fixture.0.to_string_lossy().into_owned(),
            );
            extra.insert(
                "ZODCHI_TEST_HELPER".into(),
                std::env::current_exe()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
            );
            extra.insert(
                "ZODCHI_TEST_CHECK_SLOT_TMP".into(),
                tmp.to_string_lossy().into_owned(),
            );
            extra.insert(
                "LOCALAPPDATA".into(),
                fixture.0.join("local").to_string_lossy().into_owned(),
            );
            extra.insert(
                "PROGRAMDATA".into(),
                fixture.0.join("machine").to_string_lossy().into_owned(),
            );
            if role == "outer-override" {
                extra.insert(
                    CHECK_SLOT_DIR.into(),
                    fixture.0.join("chosen-slot").to_string_lossy().into_owned(),
                );
            }
            let log = fixture.0.join("outer.log");
            let exit = run_one(
                &find_bash(),
                "\"$ZODCHI_TEST_HELPER\" --exact checks::tests::nested_check_slot_process --nocapture",
                &fixture.0,
                &log,
                Duration::from_secs(50),
                &CommandEnvironment {
                    repo: None,
                    extra: Some(&extra),
                },
                None,
                |_, _| Ok(()),
            )
            .unwrap()
            .0;
            assert_eq!(
                exit.code,
                Some(0),
                "{}\n{}",
                exit.note,
                fs::read_to_string(log).unwrap()
            );
        }
    }

    #[test]
    fn an_unmarked_run_still_waits_for_an_unrelated_holder() {
        let fixture = Fixture::new();
        let home = fixture.0.join("home");
        let shared = fixture.0.join("shared");
        let mut journal = Journal::create(&home, "holder", &json!({})).unwrap();
        let slot = CheckSlot::acquire_open(
            &home,
            &mut journal,
            "verify",
            1,
            vec![open_slot_in(&shared).unwrap()],
        )
        .unwrap();
        let mut command = command_without_window(std::env::current_exe().unwrap());
        keep_environment(&mut command);
        command
            .args([
                "--exact",
                "checks::tests::nested_check_slot_process",
                "--nocapture",
            ])
            .env(CHECK_SLOT_DIR, &shared)
            .env("ZODCHI_TEST_NESTED_ROOT", &fixture.0)
            .env("ZODCHI_TEST_NESTED_ROLE", "unrelated")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let waited = loop {
            if Journal::open(&home, "unrelated")
                .ok()
                .is_some_and(|(journal, _)| {
                    journal.snapshot().is_ok_and(|events| {
                        events
                            .iter()
                            .any(|event| event["kind"] == "waiting for the check slot")
                    })
                })
            {
                break true;
            }
            if !matches!(child.try_wait(), Ok(None)) || Instant::now() >= deadline {
                break false;
            }
            pause(25);
        };
        drop(slot);
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if waited && Instant::now() < deadline => pause(25),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        assert!(waited, "the unmarked run did not record its wait");
        assert!(status.is_some_and(|status| status.success()));
    }

    #[test]
    fn all_check_batch_groups_receive_the_same_descendant_slot() {
        let fixture = Fixture::new();
        let repo = fixture.0.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        fs::write(repo.join("input"), "fixture").unwrap();
        git.run(&["add", "-A"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ])
        .unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let paths = ProjectPaths::new(&fixture.0, &git).unwrap();
        let mut journal = fixture.journal("batch");
        let mut slot = fixture.acquire(&mut journal, "verify");
        let logs = journal.file("logs");
        let commands = ["printf '%s' \"$ZODCHI_CHECK_SLOT_DIR\"".to_string()];
        let batch = CheckBatch {
            step: "verify",
            round: 1,
            attempt: 1,
            tree: &tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs(15),
            environment: CommandEnvironment::default(),
            checks: ("checks", &commands),
            verify: ("verify", &commands),
        };
        let outcome = batch
            .run_prepared(
                &mut slot,
                &mut journal,
                &paths,
                &[],
                AdditionalChecks {
                    setup: &commands,
                    full: &commands,
                },
                |staging| git.checkout_for_checks(&tree, staging),
            )
            .unwrap();
        let CheckOutcome::Finished { evidence, .. } = outcome else {
            panic!("check batch did not finish");
        };
        assert_eq!(evidence.len(), 4);
        let mut dirs = Vec::new();
        for item in evidence {
            assert_eq!(item["exitCode"], 0);
            dirs.push(PathBuf::from(
                fs::read_to_string(item["log"].as_str().unwrap()).unwrap(),
            ));
        }
        assert!(dirs[0].starts_with(paths.check_root()));
        assert!(dirs.iter().all(|dir| dir == &dirs[0]));
        assert!(!dirs[0].exists());
    }

    #[test]
    fn slot_releases_after_success_failure_timeout_and_spawn_error() {
        let fixture = Fixture::new();
        let mut journal = fixture.journal("run");
        let missing = fixture.0.join("missing");
        let logs = fixture.0.join("logs");
        let cases = [
            (
                "success",
                "exit 0",
                &fixture.0,
                Duration::from_secs(15),
                Some(0),
                "",
            ),
            (
                "failure",
                "exit 7",
                &fixture.0,
                Duration::from_secs(15),
                Some(7),
                "",
            ),
            (
                "timeout",
                "sleep 15",
                &fixture.0,
                Duration::from_millis(300),
                None,
                "time limit",
            ),
            (
                "error",
                "exit 0",
                &missing,
                Duration::from_secs(15),
                None,
                "bash could not start",
            ),
        ];
        for (step, cmd, cwd, limit, exit, note) in cases {
            {
                let mut slot = fixture.acquire(&mut journal, step);
                let mut record = |phase, pid, job: Option<&str>| {
                    slot.record(&mut journal, step, 1, phase, pid, job)
                };
                let (evidence, recorded) = run_commands(
                    &[cmd.into()],
                    step,
                    cwd,
                    &logs,
                    limit,
                    &CommandEnvironment::default(),
                    false,
                    &mut record,
                );
                assert!(recorded);
                assert_eq!(evidence[0]["exitCode"], json!(exit), "{evidence:?}");
                assert!(
                    evidence[0]["note"].as_str().unwrap().contains(note),
                    "{evidence:?}"
                );
            }
            let lock = OpenOptions::new()
                .read(true)
                .write(true)
                .open(fixture.0.join("locks/check-slot.lock"))
                .unwrap();
            assert!(lock.try_lock().is_ok(), "{step} did not release the slot");
        }
    }

    #[test]
    fn a_waiting_run_contends_with_the_legacy_home_slot() {
        let fixture = Fixture::new();
        let home = fixture.0.join("home");
        let legacy_dir = home.join("locks");
        let SlotFiles {
            lock: old_lock,
            receipt: old_receipt,
        } = open_slot_in(&legacy_dir).unwrap();
        old_lock.try_lock().unwrap();
        let pid = std::process::id();
        write_json_atomic(
            &old_receipt,
            &json!({ "runId": "pinned-run", "pid": pid, "start": process_start(pid) }),
        )
        .unwrap();
        let mut next = Journal::create(&home, "next", &json!({})).unwrap();
        let (observer, _) = Journal::open(&home, "next").unwrap();
        let files = open_slot_in(&fixture.0.join("shared")).unwrap();
        let shared_receipt = files.receipt.clone();
        let waiter = std::thread::spawn({
            let home = home.clone();
            move || {
                let slot =
                    CheckSlot::acquire_open(&home, &mut next, "verify", 1, vec![files]).unwrap();
                (slot, next)
            }
        });
        let until = Instant::now() + Duration::from_secs(10);
        let waiting = loop {
            if let Some(event) = observer.snapshot().unwrap().into_iter().next() {
                break Some(event);
            }
            if Instant::now() > until {
                break None;
            }
            pause(25);
        };
        let shared_holder = read_stored(&shared_receipt);
        drop(old_lock);
        let (slot, next) = waiter.join().unwrap();
        let waiting = waiting.unwrap();
        assert_eq!(waiting["kind"], "waiting for the check slot");
        assert_eq!(waiting["holder"], "pinned-run");
        assert_eq!(
            waiting["holderHome"],
            std::path::absolute(&home).unwrap().display().to_string()
        );
        assert_eq!(shared_holder.unwrap()["runId"], "next");
        assert_eq!(next.events()[1]["kind"], "check slot acquired");
        assert_eq!(read_stored(&old_receipt).unwrap()["runId"], "next");
        let legacy = open_slot_in(&legacy_dir).unwrap().lock;
        assert!(matches!(legacy.try_lock(), Err(TryLockError::WouldBlock)));
        drop(slot);
        assert!(legacy.try_lock().is_ok());
        assert!(!old_receipt.exists());
    }

    #[test]
    fn an_unsettled_legacy_child_blocks_checks_until_it_is_safe_to_proceed() {
        let fixture = Fixture::new();
        let old_receipt = open_slot_in(&fixture.0.join("locks")).unwrap().receipt;
        // Recovery must never stop the calling process. Use it to model a child we cannot safely settle.
        let pid = std::process::id();
        let previous = json!({ "runId": "pinned-run",
            "child": { "step": "legacy verify", "pid": pid, "start": process_start(pid) } });
        write_json_atomic(&old_receipt, &previous).unwrap();
        let shared_dir = fixture.0.join("shared");
        let mut next = fixture.journal("next");
        let error = CheckSlot::acquire_open(
            &fixture.0,
            &mut next,
            "verify",
            1,
            vec![open_slot_in(&shared_dir).unwrap()],
        )
        .err()
        .unwrap();
        assert!(error.0.contains("legacy verify"), "{error}");
        assert_eq!(read_stored(&old_receipt), Some(previous));
        assert!(!shared_dir.join("check-slot.json").exists());
        assert!(next.events().is_empty());
    }

    #[test]
    fn a_stale_owner_and_reused_pid_do_not_hold_the_slot() {
        let fixture = Fixture::new();
        let locks = fixture.0.join("locks");
        fs::create_dir(&locks).unwrap();
        File::create(locks.join("check-slot.lock")).unwrap();
        let owner =
            json!({ "runId": "stale", "pid": std::process::id(), "start": "previous process" });
        assert!(!is_current_holder(&owner));
        write_json_atomic(&locks.join("check-slot.json"), &owner).unwrap();
        let mut next = fixture.journal("next");
        let _slot = fixture.acquire(&mut next, "checks 1");
        assert_eq!(next.events()[0]["kind"], "check slot acquired");
        assert_eq!(
            read_stored(&locks.join("check-slot.json")).unwrap()["runId"],
            "next"
        );
    }

    #[test]
    fn damaged_receipts_are_replaced_and_reported_in_check_results() {
        for damaged in [
            vec![0; 256],
            Vec::new(),
            b"{invalid json".to_vec(),
            br#"{"unexpected":"shape"}"#.to_vec(),
        ] {
            let fixture = Fixture::new();
            let repo = fixture.0.join("repo");
            fs::create_dir(&repo).unwrap();
            let git = Git::new(&repo);
            git.run(&["init", "--quiet", "--template="]).unwrap();
            fs::write(repo.join("input"), "fixture").unwrap();
            git.run(&["add", "-A"]).unwrap();
            git.run(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ])
            .unwrap();
            let tree = git.rev("HEAD^{tree}").unwrap();
            let paths = ProjectPaths::new(&fixture.0, &git).unwrap();
            let mut journal = fixture.journal("run");
            let files = open_slot_in(&fixture.0.join("locks")).unwrap();
            fs::write(&files.receipt, &damaged).unwrap();
            let receipt = files.receipt.clone();
            let mut slot =
                CheckSlot::acquire_open(&fixture.0, &mut journal, "checks 1", 1, vec![files])
                    .unwrap();
            assert_eq!(read_stored(&receipt).unwrap()["runId"], "run");
            assert_eq!(fs::read_dir(receipt.parent().unwrap()).unwrap().count(), 2);

            let logs = journal.file("logs");
            let commands = ["printf check-ran".to_string()];
            let batch = CheckBatch {
                step: "checks 1",
                round: 1,
                attempt: 1,
                tree: &tree,
                head: None,
                logs: &logs,
                limit: Duration::from_secs(15),
                environment: CommandEnvironment::default(),
                checks: ("checks", &commands),
                verify: ("args.verify", &[]),
            };
            let outcome = batch
                .run(&mut slot, &mut journal, &paths, &[], |staging| {
                    git.checkout_for_checks(&tree, staging)
                })
                .unwrap();
            let CheckOutcome::Finished { evidence, .. } = outcome else {
                panic!("check did not finish");
            };
            assert_eq!(evidence[0]["exitCode"], 0);
            assert!(fs::read_to_string(evidence[0]["log"].as_str().unwrap())
                .unwrap()
                .contains("check-ran"));
            assert_eq!(
                evidence[0]["note"]
                    .as_str()
                    .unwrap()
                    .lines()
                    .filter(|line| *line == "a damaged check slot receipt was replaced")
                    .count(),
                1
            );
            assert_eq!(fs::read_dir(receipt.parent().unwrap()).unwrap().count(), 1);
        }
    }

    #[test]
    fn a_waiter_reports_an_unknown_holder_for_a_damaged_receipt() {
        let fixture = Fixture::new();
        let files = open_slot_in(&fixture.0.join("locks")).unwrap();
        files.lock.try_lock().unwrap();
        fs::write(&files.receipt, b"damaged secret contents").unwrap();
        let mut journal = fixture.journal("waiter");
        let (observer, _) = Journal::open(&fixture.0, "waiter").unwrap();
        let waiter_files = open_slot_in(&fixture.0.join("locks")).unwrap();
        let home = fixture.0.clone();
        let waiter = std::thread::spawn(move || {
            let slot =
                CheckSlot::acquire_open(&home, &mut journal, "verify", 1, vec![waiter_files])
                    .unwrap();
            (slot, journal)
        });
        let until = Instant::now() + Duration::from_secs(10);
        let waiting = loop {
            if let Some(event) = observer.snapshot().unwrap().into_iter().next() {
                break Some(event);
            }
            if Instant::now() > until {
                break None;
            }
            pause(25);
        };
        let still_locked = matches!(
            open_slot_in(&fixture.0.join("locks"))
                .unwrap()
                .lock
                .try_lock(),
            Err(TryLockError::WouldBlock)
        );
        drop(files);
        let (slot, journal) = waiter.join().unwrap();
        let waiting = waiting.expect("no waiting event while the lock was held");
        assert!(still_locked);
        assert_eq!(waiting["kind"], "waiting for the check slot");
        assert!(waiting["holder"].is_null());
        assert!(!format!("{waiting} {:?}", journal.events()).contains("damaged secret contents"));
        assert_eq!(journal.events()[1]["kind"], "check slot acquired");
        assert!(slot.damaged_receipt);
    }

    #[test]
    fn a_partial_check_attempt_stops_if_a_command_is_unconfirmed_or_its_checkout_is_gone() {
        let fixture = Fixture::new();
        let mut journal = fixture.journal("run");
        let paths = ProjectPaths {
            cache: fixture.0.join("flow-cache/repo"),
            parent: fixture.0.join("flow-checks/repo"),
            repository: None,
        };
        let logs = journal.file("logs");
        let cheap = ["check".into()];
        let verify = ["verify".into()];
        let step = "checks 1";
        let mut slot = fixture.acquire(&mut journal, step);
        let batch = CheckBatch {
            step,
            attempt: 1,
            round: 1,
            tree: "tree",
            head: None,
            logs: &logs,
            limit: Duration::from_secs(15),
            environment: CommandEnvironment::default(),
            checks: ("checks", &cheap),
            verify: ("args.verify", &verify),
        };
        journal.append(json!({ "kind": "intent", "step": step, "attempt": 1, "tree": "tree", "workspaceId": "old-checkout" })).unwrap();
        journal.append(json!({ "kind": "check started", "step": step, "attempt": 1, "tree": "tree", "commandIndex": 1, "pid": 42 })).unwrap();
        let recovered = batch
            .run(&mut slot, &mut journal, &paths, &[], |_| {
                panic!("a check with unknown outcome cannot run again")
            })
            .unwrap();
        assert!(
            matches!(recovered, CheckOutcome::Unknown(why) if why.contains("no matching result"))
        );

        journal.append(json!({ "kind": "check ended", "step": step, "attempt": 1, "tree": "tree", "commandIndex": 1, "pid": 42,
            "result": { "command": cheap[0], "source": "checks", "exitCode": 0, "log": command_log(&logs, "checks", 1) } })).unwrap();
        let recovered = batch
            .run(&mut slot, &mut journal, &paths, &[], |_| {
                panic!("pending commands need the original export")
            })
            .unwrap();
        assert!(
            matches!(recovered, CheckOutcome::Unknown(why) if why.contains("checkout of the completed commands was replaced"))
        );
    }

    #[test]
    fn completed_check_receipts_survive_replacement_of_the_checkout() {
        let fixture = Fixture::new();
        let mut journal = fixture.journal("run");
        let paths = ProjectPaths {
            cache: fixture.0.join("flow-cache/repo"),
            parent: fixture.0.join("flow-checks/repo"),
            repository: None,
        };
        let logs = journal.file("logs");
        let cheap = ["cheap".into()];
        let verify = ["verify".into()];
        let step = "checks 1";
        let mut slot = fixture.acquire(&mut journal, step);
        let batch = CheckBatch {
            step,
            attempt: 1,
            round: 1,
            tree: "tree",
            head: None,
            logs: &logs,
            limit: Duration::from_secs(15),
            environment: CommandEnvironment::default(),
            checks: ("checks", &cheap),
            verify: ("args.verify", &verify),
        };
        journal.append(json!({ "kind": "intent", "step": step, "attempt": 1, "tree": "tree", "workspaceId": "old-checkout" })).unwrap();
        let mut expected = Vec::new();
        for (index, (command, source, code)) in
            [(&cheap[0], "checks", 0), (&verify[0], "args.verify", 7)]
                .into_iter()
                .enumerate()
        {
            let result = CommandExit {
                code: Some(code),
                ..CommandExit::default()
            }
            .evidence(command, source, &command_log(&logs, source, 1));
            let mut event = json!({ "kind": "check started", "step": step, "attempt": 1,
                "tree": "tree", "commandIndex": index + 1, "pid": index + 42 });
            journal.append(event.clone()).unwrap();
            event["kind"] = json!("check ended");
            event["result"] = result.clone();
            journal.append(event).unwrap();
            expected.push(result);
        }
        let recovered = batch
            .run(&mut slot, &mut journal, &paths, &[], |_| {
                panic!("all commands already have receipts")
            })
            .unwrap();
        assert!(
            matches!(recovered, CheckOutcome::Finished { evidence, .. } if evidence == expected)
        );
    }

    #[cfg(windows)]
    fn job_fixture(root: &Path, role: &str) -> Command {
        let mut command = command_without_window(std::env::current_exe().unwrap());
        keep_environment(&mut command);
        command
            .args(["--exact", "checks::tests::check_job_fixture"])
            .env("ZODCHI_TEST_CHECK_JOB", role)
            .env("ZODCHI_TEST_CHECK_JOB_ROOT", root)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    #[cfg(windows)]
    fn wait_for_file(path: &Path) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.is_file() {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {}",
                path.display()
            );
            pause(25);
        }
    }

    #[cfg(windows)]
    #[test]
    fn check_job_fixture() {
        let Ok(role) = std::env::var("ZODCHI_TEST_CHECK_JOB") else {
            return;
        };
        let root = PathBuf::from(std::env::var_os("ZODCHI_TEST_CHECK_JOB_ROOT").unwrap());
        let ready = root.join("ready");
        if role == "leader" {
            let mut input = [0];
            std::io::stdin().read_exact(&mut input).unwrap();
            assert_eq!(input, *b"g");
            // The outer test settles the job after the leader exits.
            let _worker_handle: std::os::windows::io::OwnedHandle = job_fixture(&root, "worker")
                .stdin(Stdio::null())
                .spawn()
                .unwrap()
                .into();
            wait_for_file(&ready);
        } else {
            write_json_atomic(&ready, &json!(std::process::id())).unwrap();
            wait_for_file(&root.join("release"));
            fs::write(root.join("late-write"), "the check did not end").unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_job_settles_a_worker_that_outlives_the_leader() {
        let fixture = Fixture::new();
        let job = windows_job::Job::new().unwrap();
        let log = File::create(fixture.0.join("job.log")).unwrap();
        let (mut leader, mut gate) = job.spawn(&job_fixture(&fixture.0, "leader"), &log).unwrap();
        gate.write_all(b"g").unwrap();
        drop(gate);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = leader.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline, "the check leader did not exit");
            pause(25);
        }
        drop(leader);
        let worker = read_stored(&fixture.0.join("ready"))
            .unwrap()
            .as_u64()
            .unwrap() as u32;
        assert!(zodchi_core::process::alive(worker));
        windows_job::settle_named(job.name()).unwrap();
        fs::write(fixture.0.join("release"), "").unwrap();
        assert!(!zodchi_core::process::alive(worker));
        assert!(!fixture.0.join("late-write").exists());
    }

    #[cfg(windows)]
    #[test]
    fn recovery_records_named_job_accounting_after_settlement() {
        let fixture = Fixture::new();
        let mut journal = fixture.journal("recovery");
        let job = windows_job::Job::new().unwrap();
        let log = File::create(fixture.0.join("job.log")).unwrap();
        let (mut leader, mut gate) = job.spawn(&job_fixture(&fixture.0, "leader"), &log).unwrap();
        journal
            .append(json!({"kind":"check started", "step":"checks", "attempt":1,
            "commandIndex":1, "pid":leader.id(), "job":job.name()}))
            .unwrap();
        gate.write_all(b"g").unwrap();
        drop(gate);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = leader.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(Instant::now() < deadline);
            pause(25);
        }
        reap_unended(&mut journal).unwrap();
        let events = journal.events();
        let ended = events
            .iter()
            .position(|event| event["kind"] == "check ended")
            .unwrap();
        let measured = &events[ended + 1];
        assert_eq!(measured["kind"], "accounting");
        assert_eq!(measured["action"], "command");
        assert_eq!(measured["commandIndex"], 1);
        assert!(measured["cpuMs"].as_u64().is_some());
        assert!(measured["writeBytes"].as_u64().is_some());
    }

    #[test]
    fn stable_checkout_replaces_the_old_tree_and_restores_only_ignored_cache_folders() {
        let fixture = Fixture::new();
        let repo = fixture.0.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        let commit = || {
            git.run(&["add", "-A"]).unwrap();
            git.run(&[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ])
            .unwrap();
            git.rev("HEAD^{tree}").unwrap()
        };
        fs::write(
            repo.join(".gitignore"),
            "rust/target/\ntracked-cache/\nformer-cache/\nignored-extra/\n",
        )
        .unwrap();
        fs::write(repo.join("tracked.txt"), "baseline").unwrap();
        fs::write(repo.join("removed.txt"), "old revision").unwrap();
        let first = commit();
        let paths = ProjectPaths::new(&fixture.0, &git).unwrap();
        let cache = ["rust/target", "tracked-cache", "former-cache", "unignored"].map(String::from);
        let old = paths
            .checkout(&cache, |staging| git.checkout_for_checks(&first, staging))
            .unwrap();
        for path in [
            "rust/target",
            "tracked-cache",
            "former-cache",
            "unignored",
            "ignored-extra",
        ] {
            fs::create_dir_all(old.join(path)).unwrap();
            fs::write(old.join(path).join("leftover"), "previous check").unwrap();
        }
        fs::write(old.join("tracked.txt"), "dirty tracked file").unwrap();
        fs::write(old.join("untracked.txt"), "untracked file").unwrap();
        fs::write(old.with_file_name("sibling-fixture"), "left in the parent").unwrap();

        fs::remove_file(repo.join("removed.txt")).unwrap();
        fs::write(repo.join("tracked.txt"), "candidate").unwrap();
        fs::write(
            repo.join(".gitignore"),
            "rust/target/\ntracked-cache/\nignored-extra/\n",
        )
        .unwrap();
        fs::create_dir(repo.join("tracked-cache")).unwrap();
        fs::write(repo.join("tracked-cache/input"), "committed input").unwrap();
        git.run(&["add", "-f", "--", "tracked-cache/input"])
            .unwrap();
        let second = commit();
        let checkout = paths
            .checkout(&cache, |staging| git.checkout_for_checks(&second, staging))
            .unwrap();
        assert_eq!(checkout, old);
        assert_eq!(Git::new(&checkout).rev("HEAD^{tree}").unwrap(), second);
        assert_eq!(
            fs::read_to_string(checkout.join("tracked.txt")).unwrap(),
            "candidate"
        );
        assert_eq!(
            fs::read_to_string(checkout.join("tracked-cache/input")).unwrap(),
            "committed input"
        );
        assert_eq!(
            fs::read_to_string(checkout.join("rust/target/leftover")).unwrap(),
            "previous check"
        );
        for path in [
            "removed.txt",
            "untracked.txt",
            "tracked-cache/leftover",
            "former-cache",
            "unignored",
            "ignored-extra",
        ] {
            assert!(
                !checkout.join(path).exists(),
                "the new checkout still has {path}"
            );
        }
        assert!(!checkout.with_file_name("sibling-fixture").exists());
        assert!(Git::new(&checkout).dirty().unwrap().is_empty());

        // Model a cut after the cache was parked but before the next export was published.
        let parked = paths.parent.with_extension("cache");
        move_cache(&checkout.join("rust/target"), &parked.join("rust/target")).unwrap();
        fs::remove_file(repo.join("tracked-cache/input")).unwrap();
        let third = commit();
        let checkout = paths
            .checkout(&cache, |staging| git.checkout_for_checks(&third, staging))
            .unwrap();
        assert!(
            !checkout.join("tracked-cache").exists(),
            "a previously tracked folder became a cache"
        );
        assert!(checkout.join("rust/target/leftover").exists());
        assert!(!parked.exists());
    }

    #[test]
    fn staging_reclaims_abandoned_exports_for_its_repository_before_exporting() {
        let fixture = Fixture::new();
        let mut journal = fixture.journal("run");
        let _slot = fixture.acquire(&mut journal, "verify");
        let paths = ProjectPaths {
            cache: fixture.0.join("flow-cache/repo"),
            parent: fixture.0.join("flow-checks/repo"),
            repository: None,
        };
        let abandoned = paths.parent.join(".p-deadbeef");
        let another_repo = paths.check_root().join("another-repo/.p-deadbeef");
        for stage in [&abandoned, &another_repo] {
            fs::create_dir_all(stage).unwrap();
            fs::write(stage.join("partial-export"), "staged files").unwrap();
        }
        let mut fresh = None;
        let result = paths.checkout(&[], |staging| {
            assert_eq!(staging.parent(), Some(paths.parent.as_path()));
            assert!(staging.is_dir());
            assert!(!abandoned.exists());
            assert!(another_repo.exists());
            fresh = Some(staging.to_path_buf());
            fail("test export error")
        });
        assert_eq!(result.unwrap_err().0, "test export error");
        assert!(!fresh.unwrap().exists());
    }

    #[cfg(windows)]
    #[test]
    fn check_checkout_publication_retries_a_windows_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;

        let fixture = Fixture::new();
        let mut journal = fixture.journal("run");
        let _slot = fixture.acquire(&mut journal, "verify");
        let repo = fixture.0.join("flow-checks/repo");
        fs::create_dir_all(&repo).unwrap();
        let stage = StagedExport::new(&repo).unwrap();
        let marker = stage_marker(&stage.0);
        let checkout = repo.join("checkout");
        fs::write(stage.0.join("input.txt"), "staged").unwrap();
        // Open the directory without FILE_SHARE_DELETE to block the rename.
        let mut handle = Some(
            OpenOptions::new()
                .read(true)
                .share_mode(0x3) // FILE_SHARE_READ | FILE_SHARE_WRITE
                .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                .open(&stage.0)
                .unwrap(),
        );

        let mut delays = Vec::new();
        let error = stage
            .rename_checkout(&checkout, |delay| delays.push(delay))
            .unwrap_err();
        assert_eq!(error.raw_os_error(), Some(ERROR_SHARING_VIOLATION));
        assert_eq!(delays, [50, 100, 150, 200, 250, 250]);
        assert!(marker.is_file() && !checkout.exists());

        let error = stage
            .rename_checkout(&checkout, |_| {
                fs::create_dir(&checkout).unwrap();
            })
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert!(checkout.is_dir() && !checkout.join("input.txt").exists());
        assert_eq!(
            fs::read_to_string(stage.0.join("input.txt")).unwrap(),
            "staged"
        );
        fs::remove_dir(&checkout).unwrap();

        let error = stage
            .rename_checkout(&checkout, |_| {
                fs::remove_file(&marker).unwrap();
            })
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert!(stage.0.is_dir() && !checkout.exists());
        File::create_new(&marker).unwrap();

        stage
            .rename_checkout(&checkout, |delay| {
                assert_eq!(delay, 50);
                drop(handle.take().expect("only the first rename should fail"));
            })
            .unwrap();
        assert!(handle.is_none() && !stage.0.exists());
        assert_eq!(
            fs::read_to_string(checkout.join("input.txt")).unwrap(),
            "staged"
        );
        drop(stage);
        assert!(!marker.exists());
        assert!(checkout.is_dir());
    }

    #[test]
    fn staging_distinguishes_a_registered_export_from_published_checkout_fixtures() {
        let fixture = Fixture::new();
        let repo = fixture.0.join("flow-checks/repo");
        fs::create_dir_all(repo.join("checkout/.git")).unwrap();
        let sibling = repo.join(".p-deadbeef");
        fs::create_dir(&sibling).unwrap();
        let interrupted = StagedExport::new(&repo).unwrap();
        let abandoned = interrupted.0.clone();
        std::mem::forget(interrupted);
        let fresh = StagedExport::new(&repo).unwrap();
        assert!(!abandoned.exists() && !stage_marker(&abandoned).exists());
        assert!(sibling.exists() && fresh.0.exists());
    }
}
