use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    path::{Path, PathBuf},
};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};
use zodchi_flow::journal::owner_delivery::{Host, Owner};

#[derive(Clone)]
pub(crate) struct LiveBinding {
    pub home: PathBuf,
    pub owner: Owner,
    pub dir: PathBuf,
    host: Option<HostProcess>,
}

#[derive(Clone)]
struct HostProcess {
    pid: u32,
    process_start: String,
    started_at: Value,
    cwd: PathBuf,
}

pub(super) fn provision_original(home: &Path, conversation: &str) -> Result<LiveBinding> {
    let owner = Owner::new(Host::ClaudeCode, conversation)?;
    let dir = home.join("claude-channel").join(sha256_hex(conversation));
    fs::create_dir_all(&dir)?;
    Ok(LiveBinding {
        home: home.into(),
        owner,
        dir,
        host: None,
    })
}

impl LiveBinding {
    pub(super) fn from_host(home: &Path) -> Result<Self> {
        let conversation = std::env::var("CLAUDE_CODE_SESSION_ID")
            .map_err(|_| GatewayError("Claude conversation unavailable.".into()))?;
        let mut binding = provision_original(home, &conversation)?;
        let pid = parent_pid().ok_or_else(|| GatewayError("Claude parent unavailable.".into()))?;
        let process_start = zodchi_core::process::process_start(pid)
            .ok_or_else(|| GatewayError("Claude process unavailable.".into()))?;
        let cwd = std::env::current_dir()?;
        let started_at = agent_row(pid, &conversation, &cwd)
            .ok_or_else(|| GatewayError("Claude conversation unavailable.".into()))?;
        binding.host = Some(HostProcess {
            pid,
            process_start,
            started_at,
            cwd,
        });
        Ok(binding)
    }

    pub(super) fn validate(&self) -> Result<()> {
        if let Some(host) = &self.host {
            if parent_pid() != Some(host.pid)
                || zodchi_core::process::process_start(host.pid).as_deref()
                    != Some(&host.process_start)
                || agent_row(host.pid, self.owner.conversation_id(), &host.cwd).as_ref()
                    != Some(&host.started_at)
            {
                return fail("Claude conversation is unavailable or changed.");
            }
        } else if !cfg!(test) {
            return fail("Claude conversation is not authenticated.");
        }
        Ok(())
    }

    pub(super) fn lease(&self) -> Result<File> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("connection.lock"))?;
        file.try_lock()
            .map_err(|_| GatewayError("Claude conversation already connected.".into()))?;
        Ok(file)
    }
}

fn agent_row(pid: u32, conversation: &str, cwd: &Path) -> Option<Value> {
    let output = zodchi_core::process::command_without_window("claude")
        .args(["agents", "--json", "--cwd"])
        .arg(cwd)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let rows: Value = serde_json::from_slice(&output.stdout).ok()?;
    let matches: Vec<_> = rows
        .as_array()?
        .iter()
        .filter(|row| {
            row["pid"].as_u64() == Some(u64::from(pid))
                && row["sessionId"].as_str() == Some(conversation)
                && row.get("startedAt").is_some_and(|v| !v.is_null())
        })
        .collect();
    (matches.len() == 1).then(|| matches[0]["startedAt"].clone())
}

#[cfg(unix)]
fn parent_pid() -> Option<u32> {
    unsafe extern "C" {
        fn getppid() -> i32;
    }
    u32::try_from(unsafe { getppid() })
        .ok()
        .filter(|pid| *pid > 0)
}

#[cfg(windows)]
fn parent_pid() -> Option<u32> {
    #[repr(C)]
    struct BasicInfo {
        reserved: *mut core::ffi::c_void,
        peb: *mut core::ffi::c_void,
        reserved2: [*mut core::ffi::c_void; 2],
        pid: usize,
        parent: usize,
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQueryInformationProcess(
            handle: *mut core::ffi::c_void,
            class: u32,
            info: *mut BasicInfo,
            len: u32,
            returned: *mut u32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
    }
    let mut info: BasicInfo = unsafe { std::mem::zeroed() };
    let status = unsafe {
        NtQueryInformationProcess(
            GetCurrentProcess(),
            0,
            &mut info,
            std::mem::size_of::<BasicInfo>() as u32,
            std::ptr::null_mut(),
        )
    };
    (status == 0)
        .then(|| u32::try_from(info.parent).ok())
        .flatten()
        .filter(|pid| *pid > 0)
}

#[cfg(not(any(unix, windows)))]
fn parent_pid() -> Option<u32> {
    None
}
