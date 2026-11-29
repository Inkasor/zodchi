use std::{
    env,
    ffi::{c_void, OsStr},
    io,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    },
    path::Path,
    ptr::{null, null_mut},
};

const TOKEN_ASSIGN_PRIMARY: u32 = 0x0001;
const TOKEN_DUPLICATE: u32 = 0x0002;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
const TOKEN_ELEVATION: u32 = 20;
const TOKEN_INTEGRITY_LEVEL: u32 = 25;
const SAFER_SCOPEID_USER: u32 = 2;
const SAFER_LEVELID_NORMALUSER: u32 = 0x20000;
const SAFER_LEVEL_OPEN: u32 = 1;
const WIN_MEDIUM_LABEL_SID: u32 = 67;
const SE_GROUP_INTEGRITY: u32 = 0x20;
const CREATE_SUSPENDED: u32 = 0x0004;
const EXTENDED_STARTUPINFO_PRESENT: u32 = 0x0008_0000;
const PROC_THREAD_ATTRIBUTE_HANDLE_LIST: usize = 0x0002_0002;
const STARTF_USESTDHANDLES: u32 = 0x0100;
const DUPLICATE_SAME_ACCESS: u32 = 2;
const STD_INPUT_HANDLE: u32 = -10i32 as u32;
const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
const STD_ERROR_HANDLE: u32 = -12i32 as u32;
const WAIT_OBJECT_0: u32 = 0;
const INFINITE: u32 = u32::MAX;

#[repr(C)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: u32,
}

#[repr(C)]
struct IntegrityLabel {
    label: SidAndAttributes,
    sid_storage: [u32; 17], // SECURITY_MAX_SID_SIZE (68 bytes), DWORD aligned
}

#[repr(C)]
struct StartupInfo {
    size: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    columns: u32,
    rows: u32,
    fill: u32,
    flags: u32,
    show: u16,
    reserved_size: u16,
    reserved_bytes: *mut u8,
    stdin: RawHandle,
    stdout: RawHandle,
    stderr: RawHandle,
}

#[repr(C)]
struct StartupInfoEx {
    startup: StartupInfo,
    attributes: *mut c_void,
}

#[repr(C)]
struct ProcessInfo {
    process: RawHandle,
    thread: RawHandle,
    process_id: u32,
    thread_id: u32,
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: RawHandle, access: u32, token: *mut RawHandle) -> i32;
    fn GetTokenInformation(
        token: RawHandle,
        class: u32,
        data: *mut c_void,
        len: u32,
        returned: *mut u32,
    ) -> i32;
    fn SaferCreateLevel(
        scope: u32,
        level: u32,
        flags: u32,
        handle: *mut RawHandle,
        reserved: *mut c_void,
    ) -> i32;
    fn SaferCloseLevel(level: RawHandle) -> i32;
    fn SaferComputeTokenFromLevel(
        level: RawHandle,
        input: RawHandle,
        output: *mut RawHandle,
        flags: u32,
        reserved: *mut c_void,
    ) -> i32;
    fn CreateWellKnownSid(kind: u32, domain: *mut c_void, sid: *mut c_void, size: *mut u32) -> i32;
    fn SetTokenInformation(token: RawHandle, class: u32, data: *mut c_void, len: u32) -> i32;
    fn CreateProcessAsUserW(
        token: RawHandle,
        application: *const u16,
        command_line: *mut u16,
        process_attributes: *const c_void,
        thread_attributes: *const c_void,
        inherit_handles: i32,
        flags: u32,
        environment: *mut c_void,
        cwd: *const u16,
        startup: *mut StartupInfo,
        info: *mut ProcessInfo,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> RawHandle;
    fn GetStdHandle(kind: u32) -> RawHandle;
    fn DuplicateHandle(
        source_process: RawHandle,
        source: RawHandle,
        target_process: RawHandle,
        target: *mut RawHandle,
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
        key: usize,
        value: *mut c_void,
        size: usize,
        previous: *mut c_void,
        returned: *mut usize,
    ) -> i32;
    fn DeleteProcThreadAttributeList(list: *mut c_void);
    fn IsProcessInJob(process: RawHandle, job: RawHandle, in_job: *mut i32) -> i32;
    fn ResumeThread(thread: RawHandle) -> u32;
    fn WaitForSingleObject(handle: RawHandle, millis: u32) -> u32;
    fn GetExitCodeProcess(process: RawHandle, exit_code: *mut u32) -> i32;
    fn TerminateProcess(process: RawHandle, exit_code: u32) -> i32;
}

pub(super) fn current_process_elevated() -> io::Result<bool> {
    is_elevated(unsafe { GetCurrentProcess() })
}

pub(in crate::scenarios) fn relaunch_if_elevated(
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    scenario: &str,
) -> io::Result<()> {
    let current = unsafe { GetCurrentProcess() };
    if !current_process_elevated().map_err(|error| {
        io::Error::other(format!(
            "{scenario}: cannot determine Windows harness elevation: {error}"
        ))
    })? {
        return Ok(());
    }
    let exit_code = run_unprivileged(current, bin, out, scratch, scenario).map_err(|error| {
        io::Error::other(format!("{scenario}: unprivileged Windows harness: {error}"))
    })?;
    // Only the child runs the scenario and writes its receipt. All native handles
    // have been closed before this forwards the child's exit status.
    std::process::exit(exit_code as i32);
}

fn process_token(process: RawHandle, access: u32) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    win32(
        unsafe { OpenProcessToken(process, access, &mut token) },
        "OpenProcessToken",
    )?;
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

fn is_elevated(process: RawHandle) -> io::Result<bool> {
    let token = process_token(process, TOKEN_QUERY)?;
    let mut elevated = 0u32;
    let mut returned = 0;
    let len = size_of::<u32>() as u32;
    win32(
        unsafe {
            GetTokenInformation(
                token.as_raw_handle(),
                TOKEN_ELEVATION,
                (&mut elevated as *mut u32).cast(),
                len,
                &mut returned,
            )
        },
        "GetTokenInformation(TokenElevation)",
    )?;
    if returned != len {
        return Err(io::Error::other("unexpected TokenElevation response size"));
    }
    Ok(elevated != 0)
}

struct SaferLevel(RawHandle);

impl Drop for SaferLevel {
    fn drop(&mut self) {
        unsafe { SaferCloseLevel(self.0) };
    }
}

fn restricted_token(current: RawHandle) -> io::Result<OwnedHandle> {
    let input = process_token(
        current,
        TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
    )?;
    let mut level = null_mut();
    win32(
        unsafe {
            SaferCreateLevel(
                SAFER_SCOPEID_USER,
                SAFER_LEVELID_NORMALUSER,
                SAFER_LEVEL_OPEN,
                &mut level,
                null_mut(),
            )
        },
        "SaferCreateLevel(NormalUser)",
    )?;
    let level = SaferLevel(level);
    let mut output = null_mut();
    win32(
        unsafe {
            SaferComputeTokenFromLevel(level.0, input.as_raw_handle(), &mut output, 0, null_mut())
        },
        "SaferComputeTokenFromLevel",
    )?;
    let token = unsafe { OwnedHandle::from_raw_handle(output) };

    // NormalUser filters administrator rights. Set medium integrity explicitly
    // since filtering can leave the parent's high integrity label in place.
    let mut label: IntegrityLabel = unsafe { std::mem::zeroed() };
    let label_ptr = &raw mut label;
    let sid = unsafe { (&raw mut (*label_ptr).sid_storage).cast() };
    let mut size = size_of::<[u32; 17]>() as u32;
    win32(
        unsafe { CreateWellKnownSid(WIN_MEDIUM_LABEL_SID, null_mut(), sid, &mut size) },
        "CreateWellKnownSid(WinMediumLabelSid)",
    )?;
    unsafe {
        (*label_ptr).label = SidAndAttributes {
            sid,
            attributes: SE_GROUP_INTEGRITY,
        };
    }
    win32(
        unsafe {
            SetTokenInformation(
                token.as_raw_handle(),
                TOKEN_INTEGRITY_LEVEL,
                label_ptr.cast(),
                size_of::<SidAndAttributes>() as u32 + size,
            )
        },
        "SetTokenInformation(TokenIntegrityLevel)",
    )?;
    Ok(token)
}

fn run_unprivileged(
    current: RawHandle,
    bin: &Path,
    out: &Path,
    scratch: Option<&Path>,
    scenario: &str,
) -> io::Result<u32> {
    let token = restricted_token(current)?;
    let exe = env::current_exe()?;
    let mut application: Vec<_> = exe.as_os_str().encode_wide().collect();
    application.push(0);
    let mut args = vec![
        exe.as_os_str(),
        OsStr::new("--bin-dir"),
        bin.as_os_str(),
        OsStr::new("--out"),
        out.as_os_str(),
    ];
    if let Some(scratch) = scratch {
        args.extend([OsStr::new("--scratch-root"), scratch.as_os_str()]);
    }
    args.push(OsStr::new(scenario));
    let mut command_line = Vec::new();
    for arg in args {
        if !command_line.is_empty() {
            command_line.push(b' ' as u16);
        }
        quote_arg(arg, &mut command_line)?;
    }
    command_line.push(0);

    let stdin = duplicate_stdio(current, STD_INPUT_HANDLE)?;
    let stdout = duplicate_stdio(current, STD_OUTPUT_HANDLE)?;
    let stderr = duplicate_stdio(current, STD_ERROR_HANDLE)?;
    let handles = [&stdin, &stdout, &stderr]
        .into_iter()
        .filter_map(Option::as_ref)
        .map(AsRawHandle::as_raw_handle)
        .collect();
    let attributes = HandleList::new(handles)?;
    let mut startup: StartupInfoEx = unsafe { std::mem::zeroed() };
    startup.startup.size = size_of::<StartupInfo>() as u32;
    let inherit_handles = !attributes.list.is_null();
    let mut flags = CREATE_SUSPENDED;
    if inherit_handles {
        flags |= EXTENDED_STARTUPINFO_PRESENT;
        startup.attributes = attributes.list;
        startup.startup.size = size_of::<StartupInfoEx>() as u32;
        startup.startup.flags = STARTF_USESTDHANDLES;
        let raw = |handle: &Option<OwnedHandle>| {
            handle
                .as_ref()
                .map_or(null_mut(), AsRawHandle::as_raw_handle)
        };
        startup.startup.stdin = raw(&stdin);
        startup.startup.stdout = raw(&stdout);
        startup.startup.stderr = raw(&stderr);
    }

    let mut info: ProcessInfo = unsafe { std::mem::zeroed() };
    let in_job = is_in_job(current)?;
    // Inherit the caller's environment and directory. The normal child launch
    // also inherits the host job, with no breakaway flag.
    win32(
        unsafe {
            CreateProcessAsUserW(
                token.as_raw_handle(),
                application.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                inherit_handles as i32,
                flags,
                null_mut(),
                null(),
                (&raw mut startup).cast(),
                &mut info,
            )
        },
        "CreateProcessAsUserW",
    )?;
    let process = unsafe { OwnedHandle::from_raw_handle(info.process) };
    let thread = unsafe { OwnedHandle::from_raw_handle(info.thread) };
    drop(attributes);
    drop((stdin, stdout, stderr, token));

    let result = run_child(&process, &thread, in_job);
    if let Err(error) = &result {
        if let Err(cleanup) = stop_child(process.as_raw_handle()) {
            return Err(io::Error::other(format!(
                "{error}. Child cleanup failed: {cleanup}"
            )));
        }
    }
    result
}

fn run_child(process: &OwnedHandle, thread: &OwnedHandle, parent_in_job: bool) -> io::Result<u32> {
    let process = process.as_raw_handle();
    if is_elevated(process)? {
        return Err(io::Error::other("child process token is still elevated"));
    }
    if parent_in_job && !is_in_job(process)? {
        return Err(io::Error::other(
            "child process did not inherit the host job",
        ));
    }
    match unsafe { ResumeThread(thread.as_raw_handle()) } {
        1 => {}
        u32::MAX => return Err(os_error("ResumeThread")),
        count => {
            return Err(io::Error::other(format!(
                "unexpected child suspend count ({count})"
            )))
        }
    }
    wait_for_exit(process)?;
    let mut exit_code = 0;
    win32(
        unsafe { GetExitCodeProcess(process, &mut exit_code) },
        "GetExitCodeProcess",
    )?;
    Ok(exit_code)
}

fn is_in_job(process: RawHandle) -> io::Result<bool> {
    let mut in_job = 0;
    win32(
        unsafe { IsProcessInJob(process, null_mut(), &mut in_job) },
        "IsProcessInJob",
    )?;
    Ok(in_job != 0)
}

fn wait_for_exit(process: RawHandle) -> io::Result<()> {
    if unsafe { WaitForSingleObject(process, INFINITE) } != WAIT_OBJECT_0 {
        return Err(os_error("WaitForSingleObject"));
    }
    Ok(())
}

fn stop_child(process: RawHandle) -> io::Result<()> {
    if unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 {
        return Ok(());
    }
    if unsafe { TerminateProcess(process, 1) } == 0 {
        let error = os_error("TerminateProcess");
        // The child may have exited on its own between the wait and termination.
        if unsafe { WaitForSingleObject(process, 0) } != WAIT_OBJECT_0 {
            return Err(error);
        }
    }
    wait_for_exit(process)
}

fn duplicate_stdio(current: RawHandle, kind: u32) -> io::Result<Option<OwnedHandle>> {
    let original = unsafe { GetStdHandle(kind) };
    if original.is_null() {
        return Ok(None);
    }
    if original as isize == -1 {
        return Err(os_error("GetStdHandle"));
    }
    let mut duplicate = null_mut();
    win32(
        unsafe {
            DuplicateHandle(
                current,
                original,
                current,
                &mut duplicate,
                0,
                1,
                DUPLICATE_SAME_ACCESS,
            )
        },
        "DuplicateHandle(stdio)",
    )?;
    Ok(Some(unsafe { OwnedHandle::from_raw_handle(duplicate) }))
}

struct HandleList {
    list: *mut c_void,
    _storage: Vec<usize>,
    handles: Vec<RawHandle>,
}

impl HandleList {
    fn new(handles: Vec<RawHandle>) -> io::Result<Self> {
        if handles.is_empty() {
            return Ok(Self {
                list: null_mut(),
                _storage: Vec::new(),
                handles,
            });
        }
        let mut size = 0;
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size) };
        if size == 0 {
            return Err(os_error("InitializeProcThreadAttributeList(size)"));
        }
        let mut storage = vec![0usize; size.div_ceil(size_of::<usize>())];
        let list = storage.as_mut_ptr().cast();
        win32(
            unsafe { InitializeProcThreadAttributeList(list, 1, 0, &mut size) },
            "InitializeProcThreadAttributeList",
        )?;
        // Win32 borrows the handle array until the attribute list is deleted.
        let mut attributes = Self {
            list,
            _storage: storage,
            handles,
        };
        win32(
            unsafe {
                UpdateProcThreadAttribute(
                    list,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                    attributes.handles.as_mut_ptr().cast(),
                    size_of_val(attributes.handles.as_slice()),
                    null_mut(),
                    null_mut(),
                )
            },
            "UpdateProcThreadAttribute(handle list)",
        )?;
        Ok(attributes)
    }
}

impl Drop for HandleList {
    fn drop(&mut self) {
        if !self.list.is_null() {
            unsafe { DeleteProcThreadAttributeList(self.list) };
        }
    }
}

// The harness uses Rust's Windows argv parser. Escape quotes and backslashes
// before a quote using the same rules as std::process::Command.
fn quote_arg(arg: &OsStr, line: &mut Vec<u16>) -> io::Result<()> {
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;
    line.push(QUOTE);
    let mut slashes = 0;
    for unit in arg.encode_wide() {
        match unit {
            0 => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "NUL in harness argument",
                ))
            }
            BACKSLASH => {
                slashes += 1;
                continue;
            }
            QUOTE => slashes = slashes * 2 + 1,
            _ => {}
        }
        line.extend(std::iter::repeat_n(BACKSLASH, slashes));
        line.push(unit);
        slashes = 0;
    }
    line.extend(std::iter::repeat_n(BACKSLASH, slashes * 2));
    line.push(QUOTE);
    Ok(())
}

fn win32(success: i32, operation: &str) -> io::Result<()> {
    if success == 0 {
        return Err(os_error(operation));
    }
    Ok(())
}

fn os_error(operation: &str) -> io::Error {
    io::Error::other(format!("{operation}: {}", io::Error::last_os_error()))
}
