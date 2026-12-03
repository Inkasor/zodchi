use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::SystemTime,
};

use serde_json::{json, Value};
use zodchi_core::util::{fail, read_stored, write_json_atomic, Result};

use super::{clear_export, directory_path, ensure_ordinary_dirs, ordinary_directory};
use crate::checks::slots::ordinary_file;

pub(in crate::checks) const MANAGED_CARGO_POLICY: &str = "managed-v1";
const OWNER: &str = "zodchi-cargo-owner.json";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::checks) enum CargoTreeOp {
    ReadDir,
    Entry,
    FileIdentity,
    LinkGroup,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Identity(u64, u64);

#[cfg(unix)]
fn identity(path: &Path, directory: bool) -> Option<(Identity, u64, std::fs::Metadata)> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | if directory { libc::O_DIRECTORY } else { 0 });
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if (directory && !ordinary_directory(&meta)) || (!directory && !ordinary_file(&meta)) {
        return None;
    }
    Some((Identity(meta.dev(), meta.ino()), meta.nlink(), meta))
}

#[cfg(windows)]
fn identity(path: &Path, directory: bool) -> Option<(Identity, u64, std::fs::Metadata)> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    #[repr(C)]
    struct Information {
        attributes: u32,
        creation: [u32; 2],
        access: [u32; 2],
        write: [u32; 2],
        volume: u32,
        size_high: u32,
        size_low: u32,
        links: u32,
        index_high: u32,
        index_low: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut Information)
            -> i32;
    }
    let file = OpenOptions::new()
        .access_mode(0x80)
        .custom_flags(0x0020_0000 | if directory { 0x0200_0000 } else { 0 })
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    let mut info = std::mem::MaybeUninit::<Information>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return None;
    }
    let info = unsafe { info.assume_init() };
    if info.attributes & 0x400 != 0
        || (directory && !ordinary_directory(&meta))
        || (!directory && !ordinary_file(&meta))
    {
        return None;
    }
    Some((
        Identity(
            u64::from(info.volume),
            (u64::from(info.index_high) << 32) | u64::from(info.index_low),
        ),
        u64::from(info.links),
        meta,
    ))
}

#[cfg(not(any(unix, windows)))]
fn identity(_path: &Path, _directory: bool) -> Option<(Identity, u64, std::fs::Metadata)> {
    None
}

fn walk(
    root: &Path,
    mut before: impl FnMut(CargoTreeOp) -> Result<()>,
) -> Result<Option<(u64, SystemTime)>> {
    match fs::symlink_metadata(root) {
        Ok(meta) if ordinary_directory(&meta) => {}
        Ok(_) => return Ok(None),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let mut dirs = vec![root.to_path_buf()];
    let mut groups: BTreeMap<Identity, (u64, u64)> = BTreeMap::new();
    let mut size = 0u64;
    let mut newest = SystemTime::UNIX_EPOCH;
    while let Some(dir) = dirs.pop() {
        before(CargoTreeOp::ReadDir)?;
        for entry in fs::read_dir(dir)? {
            before(CargoTreeOp::Entry)?;
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if ordinary_directory(&meta) {
                dirs.push(path);
            } else if ordinary_file(&meta) {
                before(CargoTreeOp::FileIdentity)?;
                let Some((id, links, opened)) = identity(&path, false) else {
                    return Ok(None);
                };
                if links == 0 || opened.len() != meta.len() {
                    return Ok(None);
                }
                let group = groups.entry(id).or_insert((links, 0));
                if group.0 != links {
                    return Ok(None);
                }
                group.1 += 1;
                size = size.saturating_add(opened.len());
                newest = newest.max(opened.modified()?);
            } else {
                return Ok(None);
            }
        }
    }
    for (links, names) in groups.values() {
        before(CargoTreeOp::LinkGroup)?;
        if links != names {
            return Ok(None);
        }
    }
    Ok(Some((size, newest)))
}

pub(in crate::checks) fn inspect_artifact_tree(
    root: &Path,
    before: impl FnMut(CargoTreeOp) -> Result<()>,
) -> Result<Option<u64>> {
    Ok(walk(root, before)?.map(|(size, _)| size))
}

pub(in crate::checks) struct CargoTarget {
    root: PathBuf,
}

impl CargoTarget {
    pub(in crate::checks) fn new(cache: &Path) -> Self {
        Self {
            root: cache.join("check").join("target"),
        }
    }

    pub(in crate::checks) fn path(&self) -> &Path {
        &self.root
    }

    fn owner(&self, base: &Path) -> Result<Option<Value>> {
        if !directory_path(base, &self.root, false)? {
            return Ok(None);
        }
        let Some((id, _, _)) = identity(&self.root, true) else {
            return Ok(None);
        };
        let marker = self.root.join(OWNER);
        let Some((_, links, _)) = identity(&marker, false) else {
            return Ok(None);
        };
        if links != 1 {
            return Ok(None);
        }
        let Some(value) = read_stored(&marker) else {
            return Ok(None);
        };
        if value["version"] != 1
            || value["root"] != json!([id.0, id.1])
            || value["workspace"]["id"].as_str().is_none_or(str::is_empty)
            || value["workspace"]["tree"]
                .as_str()
                .is_none_or(str::is_empty)
            || (!value["settledAt"].is_null()
                && serde_json::from_value::<SystemTime>(value["settledAt"].clone()).is_err())
            || !value
                .as_object()
                .is_some_and(|object| object.contains_key("settledAt"))
        {
            return Ok(None);
        }
        Ok(Some(value))
    }

    fn write_owner(
        &self,
        workspace: &Value,
        settled: Option<SystemTime>,
        prior: Option<SystemTime>,
    ) -> Result<()> {
        let Some((id, _, _)) = identity(&self.root, true) else {
            return fail("The managed Cargo target is unsafe.");
        };
        write_json_atomic(
            &self.root.join(OWNER),
            &json!({ "version": 1, "root": [id.0, id.1], "workspace": { "id": workspace["id"], "tree": workspace["tree"] }, "settledAt": settled, "priorFence": prior }),
        )
    }

    pub(in crate::checks) fn warm_fence(
        &self,
        base: &Path,
        previous_workspace: &Value,
    ) -> Result<Option<SystemTime>> {
        let Some(owner) = self.owner(base)? else {
            return Ok(None);
        };
        if owner["workspace"] != *previous_workspace
            || inspect_artifact_tree(&self.root, |_| Ok(()))?.is_none()
        {
            return Ok(None);
        }
        Ok(serde_json::from_value(owner["settledAt"].clone()).ok())
    }

    pub(in crate::checks) fn usable_for_prefix(
        &self,
        base: &Path,
        workspace: &Value,
    ) -> Result<bool> {
        Ok(self
            .owner(base)?
            .is_some_and(|owner| owner["workspace"] == *workspace)
            && inspect_artifact_tree(&self.root, |_| Ok(()))?.is_some())
    }

    pub(in crate::checks) fn activate(
        &self,
        base: &Path,
        workspace: &Value,
        reuse: bool,
    ) -> Result<()> {
        let parent = self.root.parent().expect("target parent");
        ensure_ordinary_dirs(base, parent)?;
        let prior = if reuse {
            let Some(owner) = self.owner(base)? else {
                return fail("The managed Cargo target is unsafe.");
            };
            if inspect_artifact_tree(&self.root, |_| Ok(()))?.is_none() {
                return fail("The managed Cargo target is unsafe.");
            }
            serde_json::from_value::<SystemTime>(owner["settledAt"].clone())
                .ok()
                .or_else(|| serde_json::from_value(owner["priorFence"].clone()).ok())
        } else {
            clear_export(&self.root)?;
            ensure_ordinary_dirs(base, &self.root)?;
            None
        };
        self.write_owner(workspace, None, prior)
    }

    pub(in crate::checks) fn settle(
        &self,
        base: &Path,
        workspace: &Value,
        fence: SystemTime,
    ) -> Result<()> {
        let Some(owner) = self.owner(base)? else {
            return fail("The managed Cargo target is unsafe.");
        };
        if owner["workspace"] != *workspace || !owner["settledAt"].is_null() {
            return fail("The managed Cargo target is unsafe.");
        }
        let Some((_, newest)) = walk(&self.root, |_| Ok(()))? else {
            return fail("The managed Cargo target is unsafe.");
        };
        let prior = serde_json::from_value::<SystemTime>(owner["priorFence"].clone())
            .ok()
            .unwrap_or(SystemTime::UNIX_EPOCH);
        self.write_owner(workspace, Some(fence.max(newest).max(prior)), None)
    }

    pub(in crate::checks) fn sweep(&self, base: &Path, limit: u64) -> Result<Option<(u64, u64)>> {
        if directory_path(base, &self.root, true)? {
            return Ok(None);
        }
        let Some(owner) = self.owner(base)? else {
            return fail("The managed Cargo target is unsafe.");
        };
        if owner["settledAt"].is_null() {
            return Ok(None);
        }
        let Some(before) = inspect_artifact_tree(&self.root, |_| Ok(()))? else {
            return fail("The managed Cargo target is unsafe.");
        };
        if before <= limit {
            return Ok(None);
        }
        let scan = crate::cleanup::scan_build_cache(self.root.parent().expect("target parent"))?;
        let mut removed = 0;
        scan.remove(std::time::Duration::from_secs(24 * 3600), &mut removed)?;
        if before.saturating_sub(removed) > limit {
            scan.remove(std::time::Duration::from_secs(6 * 3600), &mut removed)?;
        }
        let Some(after) = inspect_artifact_tree(&self.root, |_| Ok(()))? else {
            return fail("The managed Cargo target is unsafe.");
        };
        if after > limit {
            clear_export(&self.root)?;
            return Ok(Some((before, 0)));
        }
        Ok(Some((before, after)))
    }

    pub(in crate::checks) fn settled_for_cleanup(&self, base: &Path) -> Result<bool> {
        if directory_path(base, &self.root, true)? {
            return Ok(true);
        }
        let Some(owner) = self.owner(base)? else {
            return fail("The managed Cargo target is unsafe.");
        };
        if owner["settledAt"].is_null() {
            return Ok(false);
        }
        if inspect_artifact_tree(&self.root, |_| Ok(()))?.is_none() {
            return fail("The managed Cargo target is unsafe.");
        }
        Ok(true)
    }
}
