use super::{usable_slug, CheckWorkspace};
use crate::checks::slots::{ordinary_file, slot_names};
use crate::checks::workspace::{
    directory_path, ensure_ordinary_dirs, BoundProjectPaths, BoundStorage,
};
use crate::checks::*;
use std::path::Component;
use std::time::{SystemTime, UNIX_EPOCH};

enum StoredUsage {
    Missing,
    Valid { last_used_ms: u64, warm: bool },
    Damaged,
    Blocked(GatewayError),
}

fn usage_path(home: &Path, lane: usize, slug: &str) -> PathBuf {
    home.join("flow-checks-usage")
        .join(lane.to_string())
        .join(format!("{slug}.json"))
}

fn read_usage(home: &Path, path: &Path) -> StoredUsage {
    let parent = path.parent().expect("usage parent");
    match directory_path(home, parent, true) {
        Ok(true) => return StoredUsage::Missing,
        Err(error) => return StoredUsage::Blocked(error),
        Ok(false) => {}
    }
    match directory_path(home, parent, false) {
        Ok(true) => {}
        Ok(false) => return StoredUsage::Blocked(GatewayError("Unsafe usage directory.".into())),
        Err(error) => return StoredUsage::Blocked(error),
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if ordinary_file(&meta) => {}
        Ok(_) => return StoredUsage::Blocked(GatewayError("Unsafe usage record.".into())),
        Err(error) if error.kind() == ErrorKind::NotFound => return StoredUsage::Missing,
        Err(error) => return StoredUsage::Blocked(error.into()),
    }
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) => return StoredUsage::Blocked(error.into()),
    };
    let mut bytes = Vec::new();
    if let Err(error) = file.take(1025).read_to_end(&mut bytes) {
        return StoredUsage::Blocked(error.into());
    }
    if bytes.len() > 1024 {
        return StoredUsage::Damaged;
    }
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return StoredUsage::Damaged;
    };
    match (value["lastUsedMs"].as_u64(), value["warm"].as_bool()) {
        (Some(last_used_ms), Some(warm)) if last_used_ms > 0 => {
            StoredUsage::Valid { last_used_ms, warm }
        }
        _ => StoredUsage::Damaged,
    }
}

pub(in crate::checks) fn preferred_lanes(
    home: &Path,
    workspace: CheckWorkspace<'_>,
    lanes: u8,
) -> Vec<usize> {
    let mut candidates: Vec<_> = (1..=8)
        .filter(|number| lanes & (1 << (number - 1)) != 0)
        .collect();
    let CheckWorkspace::PerSlot(slug) = workspace else {
        return candidates;
    };
    if candidates.len() < 2 || !usable_slug(slug) {
        return candidates;
    }
    let mut ranked: Vec<_> = candidates
        .iter()
        .map(|&number| {
            let warm = matches!(
                read_usage(home, &usage_path(home, number, slug)),
                StoredUsage::Valid { warm: true, .. }
            );
            (!warm, number)
        })
        .collect();
    ranked.sort_unstable();
    candidates = ranked.into_iter().map(|(_, number)| number).collect();
    candidates
}

fn observed_output(home: &Path, cache: &Path, file: &Path) -> bool {
    if !file.is_absolute() {
        return false;
    }
    let Ok(relative) = file.strip_prefix(cache) else {
        return false;
    };
    if relative.as_os_str().is_empty()
        || !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return false;
    }
    let Some(parent) = file.parent() else {
        return false;
    };
    if !parent.starts_with(home) || !matches!(directory_path(home, parent, false), Ok(true)) {
        return false;
    }
    fs::symlink_metadata(file).is_ok_and(|meta| ordinary_file(&meta) && meta.len() > 0)
        && readable(file)
}

#[cfg(unix)]
fn readable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(path.as_ptr(), libc::R_OK) == 0 }
}

#[cfg(windows)]
fn readable(path: &Path) -> bool {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    #[repr(C)]
    struct GenericMapping {
        read: u32,
        write: u32,
        execute: u32,
        all: u32,
    }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetNamedSecurityInfoW(
            name: *const u16,
            object_type: u32,
            information: u32,
            owner: *mut *mut c_void,
            group: *mut *mut c_void,
            dacl: *mut *mut c_void,
            sacl: *mut *mut c_void,
            descriptor: *mut *mut c_void,
        ) -> u32;
        fn OpenThreadToken(
            thread: *mut c_void,
            access: u32,
            open_as_self: i32,
            token: *mut *mut c_void,
        ) -> i32;
        fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
        fn DuplicateToken(token: *mut c_void, level: u32, duplicate: *mut *mut c_void) -> i32;
        fn AccessCheck(
            descriptor: *mut c_void,
            token: *mut c_void,
            desired: u32,
            mapping: *const GenericMapping,
            privileges: *mut c_void,
            privilege_length: *mut u32,
            granted: *mut u32,
            status: *mut i32,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn GetCurrentProcess() -> *mut c_void;
        fn GetLastError() -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn LocalFree(memory: *mut c_void) -> *mut c_void;
    }

    let name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    if name[..name.len() - 1].contains(&0) {
        return false;
    }
    unsafe {
        let mut descriptor = null_mut();
        if GetNamedSecurityInfoW(
            name.as_ptr(),
            1,
            7,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        ) != 0
        {
            return false;
        }
        let mut token = null_mut();
        let mut duplicate = null_mut();
        let opened = OpenThreadToken(GetCurrentThread(), 0x000a, 1, &mut token) != 0
            || (GetLastError() == 1008
                && OpenProcessToken(GetCurrentProcess(), 0x000a, &mut token) != 0);
        let mut allowed = false;
        if opened && DuplicateToken(token, 2, &mut duplicate) != 0 {
            let mapping = GenericMapping {
                read: 0x0012_0089,
                write: 0x0012_0116,
                execute: 0x0012_00a0,
                all: 0x001f_01ff,
            };
            let mut privileges = [0_u64; 128];
            let mut length = std::mem::size_of_val(&privileges) as u32;
            let mut granted = 0;
            let mut status = 0;
            allowed = AccessCheck(
                descriptor,
                duplicate,
                1,
                &mapping,
                privileges.as_mut_ptr().cast(),
                &mut length,
                &mut granted,
                &mut status,
            ) != 0
                && status != 0;
        }
        if !duplicate.is_null() {
            CloseHandle(duplicate);
        }
        if !token.is_null() {
            CloseHandle(token);
        }
        LocalFree(descriptor);
        allowed
    }
}

#[cfg(not(any(unix, windows)))]
fn readable(_path: &Path) -> bool {
    false
}

impl CheckSlot {
    #[doc(hidden)]
    pub fn record_settled_use(
        &self,
        bound: &BoundProjectPaths<'_>,
        populated_policy_file: Option<&Path>,
    ) -> Result<()> {
        if self.files.is_empty() || !self.owner["child"].is_null() {
            return fail("The check slot is released or has an unsettled child.");
        }
        let private = match &bound.storage {
            BoundStorage::Nested(path) => Some(path.as_path()),
            _ => None,
        };
        let rebound = bound.original.bind_slot(self, private)?;
        if rebound.parent != bound.parent || rebound.cache != bound.cache {
            return fail("The check workspace binding has changed.");
        }
        if private.is_some() {
            return Ok(());
        }
        let lane = self.owner["workspaceSlot"]
            .as_u64()
            .filter(|number| (2..=8).contains(number))
            .unwrap_or(1) as usize;
        let home = bound
            .original
            .check_root()
            .parent()
            .expect("workspace home");
        let locks = match fs::canonicalize(home.join("locks")) {
            Ok(path) => path,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let receipt = locks.join(slot_names(lane).1);
        if !self.files.iter().any(|files| files.receipt == receipt) {
            return Ok(());
        }
        let slug = bound
            .original
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|slug| usable_slug(slug))
            .ok_or_else(|| GatewayError("Invalid repository slug.".into()))?;
        let path = usage_path(home, lane, slug);
        let parent = path.parent().expect("usage parent");
        ensure_ordinary_dirs(home, parent)?;
        let (previous, warm) = match read_usage(home, &path) {
            StoredUsage::Valid { last_used_ms, warm } => (last_used_ms, warm),
            StoredUsage::Missing | StoredUsage::Damaged => (0, false),
            StoredUsage::Blocked(error) => return Err(error),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| GatewayError(error.to_string()))?;
        let now =
            u64::try_from(now.as_millis()).map_err(|error| GatewayError(error.to_string()))?;
        if now == 0 {
            return fail("The system clock has no usable timestamp.");
        }
        let warm = warm
            || populated_policy_file.is_some_and(|file| observed_output(home, bound.cache(), file));
        write_json_atomic(
            &path,
            &json!({ "lastUsedMs": now.max(previous), "warm": warm }),
        )
    }
}

impl ProjectPaths {
    #[doc(hidden)]
    pub fn read_lane_usage(&self, lane: usize) -> Result<Option<(u64, bool)>> {
        if !(1..=8).contains(&lane) {
            return fail("Invalid workspace lane.");
        }
        let slug = self
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|slug| usable_slug(slug))
            .ok_or_else(|| GatewayError("Invalid repository slug.".into()))?;
        let home = self.check_root().parent().expect("workspace home");
        match read_usage(home, &usage_path(home, lane, slug)) {
            StoredUsage::Missing => Ok(None),
            StoredUsage::Valid { last_used_ms, warm } => Ok(Some((last_used_ms, warm))),
            StoredUsage::Damaged => fail("Damaged usage record."),
            StoredUsage::Blocked(error) => Err(error),
        }
    }
}
