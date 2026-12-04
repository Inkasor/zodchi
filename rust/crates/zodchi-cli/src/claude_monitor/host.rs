use serde_json::Value;
use std::{
    io::Read,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ProcessIdentity {
    pid: u32,
    parent: u32,
    start: u64,
    epoch: u64,
}

pub(crate) struct HostBinding {
    session: String,
    cwd: PathBuf,
    ancestry: Vec<ProcessIdentity>,
    pinned: Option<ProcessIdentity>,
    program: PathBuf,
    #[cfg(test)]
    fixture: Option<std::sync::Arc<std::sync::Mutex<Vec<Value>>>>,
}

impl HostBinding {
    pub(crate) fn capture() -> Option<Self> {
        let session = std::env::var("CLAUDE_CODE_SESSION_ID").ok()?;
        if session.is_empty() {
            return None;
        }
        let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
        let ancestry = ancestors()?;
        if ancestry.is_empty() {
            return None;
        }
        let mut programs = ancestry
            .iter()
            .filter_map(|identity| executable(identity.pid))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        if cfg!(windows) {
                            name.eq_ignore_ascii_case("claude.exe")
                        } else {
                            name == "claude"
                        }
                    })
            });
        let program = programs.next()?;
        if programs.any(|path| path != program) {
            return None;
        }
        let pinned = *ancestry
            .iter()
            .find(|identity| executable(identity.pid).as_ref() == Some(&program))?;
        Some(Self {
            session,
            cwd,
            ancestry,
            pinned: Some(pinned),
            program,
            #[cfg(test)]
            fixture: None,
        })
    }

    pub(crate) fn session(&self) -> &str {
        &self.session
    }

    pub(super) fn alive(&self) -> bool {
        ancestors().is_some_and(|current| current == self.ancestry)
    }

    pub(crate) fn authorize(&mut self) -> bool {
        #[cfg(test)]
        if let Some(fixture) = self.fixture.clone() {
            let records = fixture.lock().unwrap();
            let current = self.ancestry.clone();
            let program = self.program.clone();
            return self.authorize_records(&records, &current, |_| Some(program.clone()));
        }
        let Some(current) = ancestors() else {
            return false;
        };
        if current != self.ancestry {
            return false;
        }
        let Some(data) = agent_list(&self.program, &self.cwd) else {
            return false;
        };
        let Some(records) = data
            .as_array()
            .or_else(|| data.get("agents").and_then(Value::as_array))
        else {
            return false;
        };
        if !self.alive() {
            return false;
        }
        self.authorize_records(records, &current, executable) && self.alive()
    }

    fn authorize_records(
        &mut self,
        records: &[Value],
        current: &[ProcessIdentity],
        executable_for: impl Fn(u32) -> Option<PathBuf>,
    ) -> bool {
        let Some((found, session)) = self.match_records(records, current, &executable_for) else {
            return false;
        };
        if executable_for(found.pid).as_ref() != Some(&self.program) {
            return false;
        }
        self.pinned = Some(found);
        self.session = session;
        true
    }

    #[cfg(test)]
    pub(crate) fn fixture(
        cwd: PathBuf,
        records: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
    ) -> Self {
        let pinned = ProcessIdentity {
            pid: 11,
            parent: 0,
            start: 50,
            epoch: 100,
        };
        Self {
            session: "conversation-a".into(),
            program: cwd.join("claude"),
            cwd,
            ancestry: vec![pinned],
            pinned: Some(pinned),
            fixture: Some(records),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_fixture_session(&mut self, session: &str) {
        self.session = session.to_owned();
    }

    fn match_records(
        &self,
        records: &[Value],
        current: &[ProcessIdentity],
        executable_for: impl Fn(u32) -> Option<PathBuf>,
    ) -> Option<(ProcessIdentity, String)> {
        let mut matches = Vec::new();
        for record in records {
            let Some(pid) = record
                .get("pid")
                .or_else(|| record.get("processId"))
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
            else {
                continue;
            };
            let Some(identity) = current.iter().find(|item| item.pid == pid) else {
                continue;
            };
            if self.pinned != Some(*identity) || executable_for(pid).as_ref() != Some(&self.program)
            {
                continue;
            }
            let Some(session) = record
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let Some(path) = record
                .get("cwd")
                .and_then(Value::as_str)
                .and_then(|p| std::fs::canonicalize(p).ok())
            else {
                continue;
            };
            if path != self.cwd {
                continue;
            }
            let Some(start) = record.get("startedAt").and_then(parse_time) else {
                continue;
            };
            if identity.epoch.abs_diff(start) > 2 {
                continue;
            }
            matches.push((*identity, session.to_owned()));
        }
        if matches.len() != 1 {
            return None;
        }
        matches.pop()
    }

    pub(crate) fn cwd(&self) -> &std::path::Path {
        &self.cwd
    }
}

fn agent_list(program: &std::path::Path, cwd: &std::path::Path) -> Option<Value> {
    let mut child = Command::new(program)
        .arg("agents")
        .arg("--json")
        .arg("--cwd")
        .arg(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let output = child.stdout.take()?;
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = output.take(1_048_577).read_to_end(&mut bytes);
        let _ = sender.send(result.ok().map(|_| bytes));
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    if !status.is_some_and(|status| status.success()) {
        return None;
    }
    let bytes = receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()??;
    if bytes.len() > 1_048_576 {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

fn parse_time(value: &Value) -> Option<u64> {
    if let Some(n) = value.as_u64() {
        return Some(if n > 100_000_000_000 { n / 1000 } else { n });
    }
    let s = value.as_str()?;
    let b = s.as_bytes();
    if b.len() < 20
        || b.get(4) != Some(&b'-')
        || b.get(7) != Some(&b'-')
        || b.get(10) != Some(&b'T')
        || b.get(13) != Some(&b':')
        || b.get(16) != Some(&b':')
        || !s.ends_with('Z')
    {
        return None;
    }
    let number = |a, z| s.get(a..z)?.parse::<i64>().ok();
    let y = number(0, 4)?;
    let m = number(5, 7)?;
    let d = number(8, 10)?;
    let h = number(11, 13)?;
    let minute = number(14, 16)?;
    let sec = number(17, 19)?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || h > 23 || minute > 59 || sec > 59 {
        return None;
    }
    let year = y - i64::from(m <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + (153 * mp + 2) / 5 + d - 1 - 719468;
    u64::try_from(days * 86400 + h * 3600 + minute * 60 + sec).ok()
}

#[cfg(target_os = "linux")]
fn ancestors() -> Option<Vec<ProcessIdentity>> {
    unsafe extern "C" {
        fn sysconf(name: i32) -> i64;
    }
    let ticks = u64::try_from(unsafe { sysconf(2) })
        .ok()
        .filter(|n| *n > 0)?;
    let boot = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.parse::<u64>().ok())?;
    let mut pid = std::process::id();
    let mut result = Vec::new();
    for _ in 0..64 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let fields: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
        let parent = fields.get(1)?.parse().ok()?;
        let start: u64 = fields.get(19)?.parse().ok()?;
        if result.iter().any(|p: &ProcessIdentity| p.pid == pid) {
            return None;
        }
        if pid != std::process::id() {
            result.push(ProcessIdentity {
                pid,
                parent,
                start,
                epoch: boot + start / ticks,
            });
        }
        if pid != std::process::id() && is_claude(pid) {
            result.last_mut()?.parent = 0;
            return Some(result);
        }
        if parent == 0 {
            return Some(result);
        }
        pid = parent;
    }
    None
}

#[cfg(not(any(target_os = "linux", windows)))]
fn ancestors() -> Option<Vec<ProcessIdentity>> {
    None
}

#[cfg(target_os = "linux")]
fn executable(pid: u32) -> Option<PathBuf> {
    std::fs::canonicalize(format!("/proc/{pid}/exe")).ok()
}

#[cfg(not(any(target_os = "linux", windows)))]
fn executable(_: u32) -> Option<PathBuf> {
    None
}

#[cfg(windows)]
fn executable(pid: u32) -> Option<PathBuf> {
    use std::{
        ffi::{c_void, OsString},
        os::windows::ffi::OsStringExt,
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            buffer: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    unsafe {
        let process = OpenProcess(0x1000, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut buffer = vec![0u16; 32768];
        let mut size = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut size);
        CloseHandle(process);
        if ok == 0 {
            return None;
        }
        std::fs::canonicalize(OsString::from_wide(&buffer[..size as usize])).ok()
    }
}

#[cfg(windows)]
fn ancestors() -> Option<Vec<ProcessIdentity>> {
    use std::{
        ffi::c_void,
        mem::{size_of, zeroed},
    };
    type Handle = *mut c_void;
    #[repr(C)]
    struct Entry {
        size: u32,
        usage: u32,
        pid: u32,
        heap: usize,
        module: u32,
        threads: u32,
        parent: u32,
        priority: i32,
        flags: u32,
        exe: [u16; 260],
    }
    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
        fn Process32FirstW(snapshot: Handle, entry: *mut Entry) -> i32;
        fn Process32NextW(snapshot: Handle, entry: *mut Entry) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn GetProcessTimes(
            process: Handle,
            created: *mut FileTime,
            exited: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(2, 0);
        if snapshot as isize == -1 {
            return None;
        }
        let mut entry: Entry = zeroed();
        entry.size = size_of::<Entry>() as u32;
        let mut parents = std::collections::HashMap::new();
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            if parents.insert(entry.pid, entry.parent).is_some() {
                CloseHandle(snapshot);
                return None;
            }
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
        let mut pid = std::process::id();
        let mut result = Vec::new();
        let mut child_start = None;
        for _ in 0..64 {
            let parent = *parents.get(&pid)?;
            {
                let process = OpenProcess(0x1000, 0, pid);
                if process.is_null() {
                    return None;
                }
                let (mut created, mut exited, mut kernel, mut user) = (
                    FileTime::default(),
                    FileTime::default(),
                    FileTime::default(),
                    FileTime::default(),
                );
                let success =
                    GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user);
                CloseHandle(process);
                if success == 0 {
                    return None;
                }
                let start = (u64::from(created.high) << 32) | u64::from(created.low);
                let epoch = (start / 10_000_000).checked_sub(11_644_473_600)?;
                if result.iter().any(|p: &ProcessIdentity| p.pid == pid) {
                    return None;
                }
                if child_start.is_some_and(|child| start > child) {
                    return None;
                }
                child_start = Some(start);
                if pid != std::process::id() {
                    result.push(ProcessIdentity {
                        pid,
                        parent,
                        start,
                        epoch,
                    });
                }
            }
            if pid != std::process::id() && is_claude(pid) {
                result.last_mut()?.parent = 0;
                return Some(result);
            }
            // PID 4 is the Windows system process and is not a user host.
            if parent == 0 || parent == 4 {
                return Some(result);
            }
            if !parents.contains_key(&parent) {
                return None;
            }
            pid = parent;
        }
        None
    }
}

fn is_claude(pid: u32) -> bool {
    executable(pid)
        .and_then(|path| {
            path.file_name().map(|name| {
                if cfg!(windows) {
                    name.to_string_lossy().eq_ignore_ascii_case("claude.exe")
                } else {
                    name == "claude"
                }
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resumed_session_belongs_only_to_pinned_process() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().canonicalize().unwrap();
        let pinned = ProcessIdentity {
            pid: 11,
            parent: 0,
            start: 50,
            epoch: 100,
        };
        let other = ProcessIdentity {
            pid: 12,
            parent: 0,
            start: 51,
            epoch: 100,
        };
        let program = cwd.join("claude");
        let host = HostBinding {
            session: "conversation-env".into(),
            cwd: cwd.clone(),
            ancestry: vec![pinned, other],
            pinned: Some(pinned),
            program: program.clone(),
            fixture: None,
        };
        let record =
            |pid| json!({"pid": pid, "sessionId": "conversation-b", "cwd": cwd, "startedAt": 100});
        let resolve = |_| Some(program.clone());
        let found = host
            .match_records(&[record(11)], &host.ancestry, resolve)
            .unwrap();
        assert_eq!(found, (pinned, "conversation-b".to_owned()));
        assert!(host
            .match_records(&[record(12)], &host.ancestry, resolve)
            .is_none());
        assert!(host
            .match_records(&[record(11), record(11)], &host.ancestry, resolve)
            .is_none());
    }
}
