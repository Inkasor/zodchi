use super::*;
use crate::checks::workspace::cargo::{inspect_artifact_tree, CargoTarget};
use crate::checks::workspace::CheckoutRound;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Component;
use std::time::{Duration, Instant, SystemTime};

const INVENTORY: &str = "inventory.json";
const LEGACY_INVENTORY: &str = ".git/zodchi-check-inventory.json";
const INVALID: &str = "The staged check export does not match its pinned tracked paths.";
const CACHE_RECEIPT: &str = ".git/zodchi-check-cache.json";

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::checks) enum CheckoutOp {
    ListTree,
    TreeRow,
    ReadDir,
    StageEntry,
    OldEntry,
    Lookup,
    CompareSource,
    ReadSourceChunk,
    InstallSource,
}

type Observer<'a> = dyn FnMut(CheckoutOp) -> Result<()> + 'a;

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
        .into_bytes()
}

fn decode_path(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    let path = {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
    };
    #[cfg(not(unix))]
    let path = PathBuf::from(std::str::from_utf8(bytes).ok()?);
    if bytes.is_empty()
        || bytes.contains(&0)
        || bytes.split(|byte| *byte == b'/').any(|part| {
            part.is_empty() || part == b"." || part == b".." || part.eq_ignore_ascii_case(b".git")
        })
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return None;
    }
    #[cfg(windows)]
    if bytes.contains(&b'\\') || bytes.contains(&b':') {
        return None;
    }
    Some(path)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() & 1 != 0 || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).ok())
        .collect()
}

fn ordinary_leaf(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| super::super::slots::ordinary_file(&meta))
}

#[cfg(unix)]
fn single_link(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    file.metadata().is_ok_and(|meta| meta.nlink() == 1)
}

#[cfg(windows)]
fn single_link(file: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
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
    let mut info = std::mem::MaybeUninit::<Information>::uninit();
    // The handle remains open for the duration of the query.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return false;
    }
    let info = unsafe { info.assume_init() };
    info.attributes & 0x400 == 0 && info.links == 1
}

#[cfg(not(any(unix, windows)))]
fn single_link(_file: &File) -> bool {
    false
}

fn open_old(path: &Path) -> Option<File> {
    if !ordinary_leaf(path) {
        return None;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000);
    }
    let file = options.open(path).ok()?;
    single_link(&file).then_some(file)
}

fn set_source_time(path: &Path, at: SystemTime) -> bool {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.read(true).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.access_mode(0x100).custom_flags(0x0020_0000);
    }
    #[cfg(not(any(unix, windows)))]
    options.read(true);
    options.open(path).is_ok_and(|file| {
        single_link(&file)
            && file
                .set_times(std::fs::FileTimes::new().set_modified(at))
                .is_ok()
    })
}

fn same_permissions(left: &Metadata, right: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        left.permissions().mode() & 0o7777 == right.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        left.permissions().readonly() == right.permissions().readonly()
    }
}

fn same_source(old: &Path, stage: &Path, observe: &mut Observer<'_>) -> Result<bool> {
    let Some(mut old_file) = open_old(old) else {
        return Ok(false);
    };
    let mut new_file = File::open(stage)?;
    if !same_permissions(&old_file.metadata()?, &new_file.metadata()?) {
        return Ok(false);
    }
    observe(CheckoutOp::CompareSource)?;
    let mut left = [0u8; 8192];
    let mut right = [0u8; 8192];
    loop {
        observe(CheckoutOp::ReadSourceChunk)?;
        let a = old_file.read(&mut left)?;
        observe(CheckoutOp::ReadSourceChunk)?;
        let b = new_file.read(&mut right)?;
        if a != b || left[..a] != right[..b] {
            return Ok(false);
        }
        if a == 0 {
            return Ok(true);
        }
    }
}

fn same_link(old: &Path, stage: &Path, observe: &mut Observer<'_>) -> Result<bool> {
    let old_meta = match fs::symlink_metadata(old) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let stage_meta = fs::symlink_metadata(stage)?;
    if old_meta.file_type().is_symlink() && stage_meta.file_type().is_symlink() {
        return Ok(fs::read_link(old)? == fs::read_link(stage)?);
    }
    if cfg!(windows)
        && super::super::slots::ordinary_file(&old_meta)
        && super::super::slots::ordinary_file(&stage_meta)
    {
        return same_source(old, stage, observe);
    }
    Ok(false)
}

fn empty_gitlink(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
        Ok(meta) if ordinary_directory(&meta) => Ok(fs::read_dir(path)?.next().is_none()),
        Ok(_) => Ok(false),
    }
}

fn scan_stage(
    root: &Path,
    relative: &Path,
    rows: &BTreeMap<PathBuf, String>,
    seen: &mut BTreeSet<PathBuf>,
    seen_required: &mut usize,
    observe: &mut Observer<'_>,
) -> Result<()> {
    observe(CheckoutOp::ReadDir)?;
    for entry in fs::read_dir(root.join(relative))? {
        observe(CheckoutOp::StageEntry)?;
        let entry = entry?;
        let path = relative.join(entry.file_name());
        if relative.as_os_str().is_empty() && entry.file_name() == ".git" {
            if !ordinary_directory(&fs::symlink_metadata(entry.path())?) {
                return fail(INVALID);
            }
            continue;
        }
        observe(CheckoutOp::Lookup)?;
        let Some(mode) = rows.get(&path) else {
            return fail(INVALID);
        };
        let meta = fs::symlink_metadata(entry.path())?;
        let directory = ordinary_directory(&meta);
        let valid = match mode.as_str() {
            "040000" => directory,
            "160000" => directory,
            "120000" => {
                meta.file_type().is_symlink()
                    || (cfg!(windows) && super::super::slots::ordinary_file(&meta))
            }
            "100644" | "100755" => super::super::slots::ordinary_file(&meta),
            _ => false,
        };
        if !valid {
            return fail(INVALID);
        }
        if mode == "160000" {
            observe(CheckoutOp::Lookup)?;
            seen.insert(path.clone());
        }
        if mode != "160000" {
            *seen_required += 1;
        }
        if directory {
            if mode == "160000" {
                observe(CheckoutOp::ReadDir)?;
                if fs::read_dir(entry.path())?.next().is_some() {
                    return fail(INVALID);
                }
            } else {
                scan_stage(root, &path, rows, seen, seen_required, observe)?;
            }
        }
    }
    Ok(())
}

fn previous_inventory(
    inventory: Option<&Value>,
    observe: &mut Observer<'_>,
) -> Result<BTreeMap<PathBuf, String>> {
    let empty = BTreeMap::new();
    let Some(inventory) = inventory else {
        return Ok(empty);
    };
    let Some(entries) = inventory["entries"].as_array() else {
        return Ok(empty);
    };
    let mut result = BTreeMap::new();
    for row in entries {
        observe(CheckoutOp::TreeRow)?;
        let Some(path) = row[0]
            .as_str()
            .and_then(unhex)
            .and_then(|bytes| decode_path(&bytes))
        else {
            return Ok(empty);
        };
        let Some(mode) = row[1]
            .as_str()
            .filter(|mode| matches!(*mode, "040000" | "160000" | "120000" | "100644" | "100755"))
        else {
            return Ok(empty);
        };
        observe(CheckoutOp::Lookup)?;
        if result.insert(path, mode.to_string()).is_some() {
            return Ok(empty);
        }
    }
    for path in result.keys() {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            observe(CheckoutOp::Lookup)?;
            if result.get(parent).map(String::as_str) != Some("040000") {
                return Ok(empty);
            }
        }
    }
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn prune(
    checkout: &Path,
    stage: &Path,
    relative: &Path,
    rows: &BTreeMap<PathBuf, String>,
    previous: &BTreeMap<PathBuf, String>,
    retained: &BTreeSet<PathBuf>,
    retained_parents: &BTreeSet<PathBuf>,
    found: &mut (BTreeSet<PathBuf>, BTreeSet<PathBuf>),
    observe: &mut Observer<'_>,
) -> Result<()> {
    observe(CheckoutOp::ReadDir)?;
    for entry in fs::read_dir(checkout.join(relative))? {
        observe(CheckoutOp::OldEntry)?;
        let entry = entry?;
        let path = relative.join(entry.file_name());
        if relative.as_os_str().is_empty() && entry.file_name() == ".git" {
            continue;
        }
        if retained.contains(&path) {
            continue;
        }
        observe(CheckoutOp::Lookup)?;
        let mode = rows.get(&path);
        let meta = fs::symlink_metadata(entry.path())?;
        if (mode.is_some_and(|mode| mode == "040000") || retained_parents.contains(&path))
            && ordinary_directory(&meta)
        {
            observe(CheckoutOp::Lookup)?;
            found.1.insert(path.clone());
            prune(
                checkout,
                stage,
                &path,
                rows,
                previous,
                retained,
                retained_parents,
                found,
                observe,
            )?;
            continue;
        }
        let mut keep = false;
        if mode.is_some_and(|mode| mode == "100644" || mode == "100755")
            && super::super::slots::ordinary_file(&meta)
        {
            observe(CheckoutOp::Lookup)?;
            if previous.get(&path) == mode {
                keep = same_source(&entry.path(), &stage.join(&path), observe)?;
            }
        }
        if mode.is_some_and(|mode| mode == "120000") && previous.get(&path) == mode {
            keep = same_link(&entry.path(), &stage.join(&path), observe)?;
        }
        if mode.is_some_and(|mode| mode == "160000") && previous.get(&path) == mode {
            keep = empty_gitlink(&entry.path())? && empty_gitlink(&stage.join(&path))?;
            if keep {
                found.1.insert(path.clone());
                continue;
            }
        }
        if keep {
            observe(CheckoutOp::Lookup)?;
            found.0.insert(path);
        } else {
            clear_export(&entry.path())?;
        }
    }
    Ok(())
}

impl BoundProjectPaths<'_> {
    pub(in crate::checks) fn checkout_persistent(
        &self,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        self.checkout_persistent_with(export, |_| Ok(()))
    }

    pub(in crate::checks) fn checkout_persistent_with(
        &self,
        export: impl FnOnce(&Path) -> Result<()>,
        observe: impl FnMut(CheckoutOp) -> Result<()>,
    ) -> Result<PathBuf> {
        self.reconcile_persistent(&[], None, CheckoutRound::New, export, observe)
    }

    pub(in crate::checks) fn checkout_persistent_admitted(
        &self,
        cache: &[String],
        cargo: Option<&CargoTarget>,
        round: CheckoutRound,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        if cache.is_empty() && cargo.is_none() && round == CheckoutRound::New {
            return self.checkout_persistent(export);
        }
        self.reconcile_persistent(cache, cargo, round, export, |_| Ok(()))
    }

    fn reconcile_persistent(
        &self,
        cache: &[String],
        cargo: Option<&CargoTarget>,
        round: CheckoutRound,
        export: impl FnOnce(&Path) -> Result<()>,
        mut observe: impl FnMut(CheckoutOp) -> Result<()>,
    ) -> Result<PathBuf> {
        let base = self.storage_base()?;
        ensure_ordinary_dirs(base, self.parent.parent().expect("workspace parent"))?;
        if !directory_path(base, &self.parent, false)? {
            clear_export(&self.parent)?;
            ensure_ordinary_dirs(base, &self.parent)?;
        }
        let record = self.parent.join("repository.json");
        match fs::symlink_metadata(&record) {
            Ok(_) if open_old(&record).is_none() => clear_export(&record)?,
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.original.record_repository_at(&self.parent);
        observe(CheckoutOp::ReadDir)?;
        let stage = StagedExport::new(&self.parent)?;
        let staging = &stage.0;
        export(staging)?;
        crate::boundary::cut("check export staging");
        let marker_path = staging.join(CHECK_WORKSPACE);
        if !fs::symlink_metadata(staging.join(".git")).is_ok_and(|meta| ordinary_directory(&meta))
            || open_old(&marker_path).is_none()
        {
            return fail(INVALID);
        }
        let marker = read_stored(&marker_path).ok_or_else(|| GatewayError(INVALID.into()))?;
        if marker["id"].as_str().is_none_or(str::is_empty) {
            return fail(INVALID);
        }
        let tree = marker["tree"]
            .as_str()
            .ok_or_else(|| GatewayError(INVALID.into()))?;
        let git = Git::new(staging);
        // Tests-first exports pin their overlay in the index while HEAD stays at the parent.
        let staged_tree = if round == CheckoutRound::Preparation {
            git.run(&["write-tree"])
        } else {
            git.rev_once("HEAD^{tree}")
        };
        if staged_tree.as_deref().ok().map(str::trim_end) != Some(tree) {
            return fail("The verification checkout does not match the pinned candidate tree.");
        }
        observe(CheckoutOp::ListTree)?;
        let output = git.output(
            &["ls-tree", "-r", "-t", "-z", "--full-tree", tree],
            &[],
            None,
        )?;
        if !output.status.success() || (!output.stdout.is_empty() && !output.stdout.ends_with(&[0]))
        {
            return fail(INVALID);
        }
        let mut rows = BTreeMap::new();
        let mut identities = BTreeMap::new();
        for row in output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|row| !row.is_empty())
        {
            observe(CheckoutOp::TreeRow)?;
            let Some(tab) = row.iter().position(|byte| *byte == b'\t') else {
                return fail(INVALID);
            };
            let Some(path) = decode_path(&row[tab + 1..]) else {
                return fail(INVALID);
            };
            let Some(mode) = std::str::from_utf8(&row[..tab])
                .ok()
                .and_then(|head| head.split_whitespace().next())
            else {
                return fail(INVALID);
            };
            let Some(identity) = std::str::from_utf8(&row[..tab])
                .ok()
                .and_then(|head| head.split_whitespace().nth(2))
            else {
                return fail(INVALID);
            };
            if !matches!(mode, "040000" | "160000" | "120000" | "100644" | "100755") {
                return fail(INVALID);
            }
            observe(CheckoutOp::Lookup)?;
            identities.insert(path.clone(), identity.to_string());
            if rows.insert(path, mode.to_string()).is_some() {
                return fail(INVALID);
            }
        }
        let mut seen = BTreeSet::new();
        let mut seen_required = 0;
        scan_stage(
            staging,
            Path::new(""),
            &rows,
            &mut seen,
            &mut seen_required,
            &mut observe,
        )?;
        if seen_required != rows.values().filter(|mode| *mode != "160000").count() {
            return fail(INVALID);
        }
        let entries: Vec<_> = rows
            .iter()
            .map(|(path, mode)| json!([hex(&path_bytes(path)), mode]))
            .collect();
        let checkout = self.parent.join("checkout");
        let checkout_ordinary = directory_path(base, &checkout, false)?;
        let old_git = checkout_ordinary && directory_path(base, &checkout.join(".git"), false)?;
        let old_marker = if old_git && open_old(&checkout.join(CHECK_WORKSPACE)).is_some() {
            read_stored(&checkout.join(CHECK_WORKSPACE))
        } else {
            None
        };
        // Keep the inventory outside the checkout. Preparation compares every Git file
        // in its staged input with the files visible to the command.
        let inventory_path = self.parent.join(INVENTORY);
        let old_inventory = old_marker.as_ref().and_then(|old| {
            let current = open_old(&inventory_path)
                .and_then(|_| read_stored(&inventory_path))
                .filter(|inventory| inventory["workspace"] == *old);
            current
                .or_else(|| {
                    let legacy = checkout.join(LEGACY_INVENTORY);
                    open_old(&legacy).and_then(|_| read_stored(&legacy))
                })
                .filter(|inventory| inventory["tree"] == old["tree"] && inventory["version"] == 1)
        });
        let previous = previous_inventory(old_inventory.as_ref(), &mut observe)?;
        let authoritative = old_inventory.as_ref().is_some_and(|inventory| {
            inventory["entries"]
                .as_array()
                .is_some_and(|entries| entries.len() == previous.len())
        });
        let receipt_path = checkout.join(CACHE_RECEIPT);
        let old_receipt = if old_git && open_old(&receipt_path).is_some() {
            read_stored(&receipt_path)
        } else {
            None
        };
        let continuing = round == CheckoutRound::AfterFormatter
            && old_marker
                .as_ref()
                .is_some_and(|old| old["id"] == marker["id"]);
        let checkout_entries = old_receipt
            .as_ref()
            .filter(|receipt| {
                receipt["version"] == 1
                    && Some(&receipt["workspace"]) == old_marker.as_ref()
                    && (receipt["settled"] == true || (continuing && receipt["settled"] == false))
            })
            .and_then(|receipt| receipt["entries"].as_array());
        // Managed rounds keep both the cache entries and settlement in the target
        // owner. Earlier versions stored the entries in the checkout receipt.
        let managed_receipt = match old_marker.as_ref() {
            Some(old) if authoritative && (cargo.is_some() || !cache.is_empty()) => {
                CargoTarget::new(self.cache()).reusable(base, old, continuing)?
            }
            _ => None,
        };
        let cache_entries = managed_receipt
            .as_ref()
            .and_then(|(_, entries)| entries.as_array())
            .or(checkout_entries);
        let fence = managed_receipt
            .as_ref()
            .filter(|_| cargo.is_some() && cache_entries.is_some())
            .map(|(fence, _)| *fence);
        let old_identities = if fence.is_some() {
            old_marker
                .as_ref()
                .and_then(|old| old["tree"].as_str())
                .and_then(|tree| {
                    let output = Git::new(&checkout)
                        .output(
                            &["ls-tree", "-r", "-t", "-z", "--full-tree", tree],
                            &[],
                            None,
                        )
                        .ok()?;
                    if !output.status.success()
                        || (!output.stdout.is_empty() && !output.stdout.ends_with(&[0]))
                    {
                        return None;
                    }
                    let mut result = BTreeMap::new();
                    for row in output
                        .stdout
                        .split(|byte| *byte == 0)
                        .filter(|row| !row.is_empty())
                    {
                        let tab = row.iter().position(|byte| *byte == b'\t')?;
                        let path = decode_path(&row[tab + 1..])?;
                        let identity = std::str::from_utf8(&row[..tab])
                            .ok()?
                            .split_whitespace()
                            .nth(2)?;
                        if result.insert(path, identity.to_string()).is_some() {
                            return None;
                        }
                    }
                    Some(result)
                })
        } else {
            None
        };
        let mut tracked = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for (path, mode) in &rows {
            let spelling = path.to_string_lossy().replace('\\', "/");
            let folded = spelling.to_lowercase();
            if tracked.insert(folded.clone(), (spelling, mode)).is_some() {
                ambiguous.insert(folded);
            }
        }
        let mut eligible = BTreeSet::new();
        let mut policy_names = BTreeMap::new();
        let mut ambiguous_policy = BTreeSet::new();
        for entry in cache {
            let bytes = entry.as_bytes();
            let Some(path) = decode_path(bytes) else {
                return fail("The declared check cache path is invalid.");
            };
            if !directory_path(staging, &staging.join(&path), true)?
                || !super::ignored_cache(&git, entry)?
            {
                continue;
            }
            let spelling = path.to_string_lossy().replace('\\', "/");
            let folded = spelling.to_lowercase();
            if let Some(previous) = policy_names.insert(folded.clone(), path.clone()) {
                if previous != path {
                    ambiguous_policy.insert(folded.clone());
                }
            }
            let descendant = format!("{folded}/");
            let mut overlap = tracked.contains_key(&folded)
                || tracked
                    .range(descendant.clone()..)
                    .next()
                    .is_some_and(|(key, _)| key.starts_with(&descendant));
            for ancestor in path
                .ancestors()
                .skip(1)
                .filter(|part| !part.as_os_str().is_empty())
            {
                let name = ancestor.to_string_lossy().replace('\\', "/");
                let folded_name = name.to_lowercase();
                if let Some((actual, mode)) = tracked.get(&folded_name) {
                    if ambiguous.contains(&folded_name)
                        || actual != &name
                        || mode.as_str() != "040000"
                    {
                        overlap = true;
                    }
                }
            }
            if !overlap {
                eligible.insert(path);
            }
        }
        eligible.retain(|path| {
            !ambiguous_policy.contains(&path.to_string_lossy().replace('\\', "/").to_lowercase())
        });
        let eligible_snapshot = eligible.clone();
        eligible.retain(|path| {
            !path
                .ancestors()
                .skip(1)
                .any(|part| eligible_snapshot.contains(part))
        });
        let mut retained = BTreeSet::new();
        let same_tree = authoritative
            && old_marker
                .as_ref()
                .is_some_and(|old| old["tree"] == marker["tree"]);
        let reuse_cache = if continuing {
            // The formatter produced these outputs in this round, on the way to the rebound tree.
            authoritative
        } else if same_tree && cache_entries.is_some() && !eligible.is_empty() {
            let mut unchanged = previous == rows;
            let mut directory_entries = BTreeMap::new();
            for (path, mode) in &rows {
                if !unchanged {
                    break;
                }
                let parent = path.parent().unwrap_or(Path::new(""));
                if !directory_entries.contains_key(parent) {
                    let entries = match fs::read_dir(checkout.join(parent)) {
                        Ok(entries) => entries,
                        Err(_) => {
                            unchanged = false;
                            break;
                        }
                    };
                    let names = entries
                        .map(|entry| entry.map(|entry| entry.file_name()))
                        .collect::<std::io::Result<BTreeSet<_>>>();
                    let Ok(names) = names else {
                        unchanged = false;
                        break;
                    };
                    directory_entries.insert(parent.to_path_buf(), names);
                }
                let exact = path
                    .file_name()
                    .is_some_and(|name| directory_entries[parent].contains(name));
                let old = checkout.join(path);
                unchanged = match mode.as_str() {
                    "160000" if !seen.contains(path) => {
                        !exact
                            && fs::symlink_metadata(&old)
                                .is_err_and(|error| error.kind() == ErrorKind::NotFound)
                    }
                    _ if !exact => false,
                    "040000" => {
                        fs::symlink_metadata(&old).is_ok_and(|meta| ordinary_directory(&meta))
                    }
                    "100644" | "100755" => same_source(&old, &staging.join(path), &mut observe)?,
                    "120000" => same_link(&old, &staging.join(path), &mut observe)?,
                    "160000" => empty_gitlink(&old)?,
                    _ => false,
                };
            }
            unchanged
        } else {
            false
        };
        if let Some(entries) = cache_entries.filter(|_| reuse_cache) {
            for entry in entries.iter().filter_map(Value::as_str) {
                let path = PathBuf::from(entry);
                if eligible.contains(&path)
                    && directory_path(&checkout, &checkout.join(&path), false)?
                    && inspect_artifact_tree(&checkout.join(&path), |_| Ok(()))?.is_some()
                {
                    retained.insert(path);
                }
            }
        }
        let receipt_entries: Vec<_> = eligible.iter().filter_map(|path| path.to_str()).collect();
        let receipt_entries = json!(receipt_entries);
        if cargo.is_some() || round == CheckoutRound::Preparation {
            fs::write(staging.join(CACHE_RECEIPT), b"[]")?;
        } else {
            write_json_atomic(
                &staging.join(CACHE_RECEIPT),
                &json!({"version": 1, "workspace": marker, "entries": receipt_entries, "settled": false}),
            )?;
        }
        let mut retained_parents = BTreeSet::new();
        for path in &retained {
            let mut parent = path.parent();
            while let Some(part) = parent.filter(|part| !part.as_os_str().is_empty()) {
                retained_parents.insert(part.to_path_buf());
                parent = part.parent();
            }
        }
        let mut warm =
            fence.is_some_and(|fence| SystemTime::now() > fence) && old_identities.is_some();
        let freshness_deadline = Instant::now() + Duration::from_secs(2);
        if !checkout_ordinary {
            clear_export(&checkout)?;
            ensure_ordinary_dirs(base, &checkout)?;
        }
        let dot_git = checkout.join(".git");
        if fs::symlink_metadata(&dot_git).is_ok_and(|meta| ordinary_directory(&meta)) {
            clear_export(&checkout.join(CHECK_WORKSPACE))?;
        } else {
            clear_export(&dot_git)?;
        }
        let mut found = (BTreeSet::new(), BTreeSet::new());
        prune(
            &checkout,
            staging,
            Path::new(""),
            &rows,
            &previous,
            &retained,
            &retained_parents,
            &mut found,
            &mut observe,
        )?;
        for (path, mode) in &rows {
            if mode == "040000" || mode == "160000" {
                if mode == "160000"
                    && old_identities
                        .as_ref()
                        .is_none_or(|old| old.get(path) != identities.get(path))
                {
                    warm = false;
                }
                if mode == "040000" || {
                    observe(CheckoutOp::Lookup)?;
                    seen.contains(path)
                } {
                    let destination = checkout.join(path);
                    observe(CheckoutOp::Lookup)?;
                    if !found.1.contains(path) && fs::symlink_metadata(&destination).is_ok() {
                        return fail(INVALID);
                    }
                    ensure_ordinary_dirs(base, &checkout.join(path))?;
                }
                continue;
            }
            observe(CheckoutOp::Lookup)?;
            let installed = !found.0.contains(path);
            if installed {
                ensure_ordinary_dirs(base, checkout.join(path).parent().expect("source parent"))?;
                match fs::symlink_metadata(checkout.join(path)) {
                    Ok(_) => return fail(INVALID),
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                observe(CheckoutOp::InstallSource)?;
                move_cache(&staging.join(path), &checkout.join(path))?;
            }
            let pinned_changed = old_identities
                .as_ref()
                .is_none_or(|old| old.get(path) != identities.get(path));
            if let Some(fence) = fence.filter(|_| installed || pinned_changed) {
                let destination = checkout.join(path);
                if mode != "100644" && mode != "100755" {
                    warm = false;
                } else if let Some(file) = open_old(&destination) {
                    while warm {
                        let Some(modified) = file.metadata().and_then(|meta| meta.modified()).ok()
                        else {
                            warm = false;
                            break;
                        };
                        if modified > fence {
                            break;
                        }
                        let current = SystemTime::now();
                        if current <= fence || !set_source_time(&destination, current) {
                            warm = false;
                            break;
                        }
                        if Instant::now() >= freshness_deadline {
                            warm = file
                                .metadata()
                                .and_then(|meta| meta.modified())
                                .is_ok_and(|modified| modified > fence);
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                } else {
                    warm = false;
                }
            }
        }
        observe(CheckoutOp::ReadDir)?;
        for entry in fs::read_dir(&self.parent)? {
            let path = entry?.path();
            if path != *staging && path != checkout && path != record {
                clear_export(&path)?;
            }
        }
        clear_export(&dot_git)?;
        move_cache(&staging.join(".git"), &dot_git)?;
        clear_repo_check_stage(staging)?;
        clear_export(&self.parent.with_extension("cache"))?;
        write_json_atomic(
            &inventory_path,
            &json!({"version": 1, "workspace": marker, "tree": tree, "entries": entries}),
        )?;
        if let Some(target) = cargo {
            let same_receipt = continuing
                && warm
                && old_marker.as_ref() == Some(&marker)
                && managed_receipt
                    .as_ref()
                    .is_some_and(|(_, entries)| entries == &receipt_entries);
            if !same_receipt {
                target.activate(base, &marker, &receipt_entries, fence.filter(|_| warm))?;
            }
        }
        Ok(checkout)
    }

    pub(in crate::checks) fn settle_round(
        &self,
        workspace: &Value,
        cargo: Option<&CargoTarget>,
    ) -> Result<()> {
        // For older managed receipts this also settles their checkout-side cache list.
        // Current managed rounds have only the target owner to settle.
        self.set_persistent_cache_settled(workspace, true)?;
        if let Some(target) = cargo {
            target.settle(self.storage_base()?, workspace)?;
        }
        Ok(())
    }

    pub(in crate::checks) fn activate_persistent_cache(&self, workspace: &Value) -> Result<()> {
        self.set_persistent_cache_settled(workspace, false)
    }

    fn set_persistent_cache_settled(&self, workspace: &Value, settled: bool) -> Result<()> {
        let checkout = self.parent.join("checkout");
        if !directory_path(self.storage_base()?, &checkout.join(".git"), false)?
            || open_old(&checkout.join(CHECK_WORKSPACE)).is_none()
            || read_stored(&checkout.join(CHECK_WORKSPACE)).as_ref() != Some(workspace)
        {
            return fail("The check workspace receipt is unsafe or was replaced.");
        }
        let receipt_path = checkout.join(CACHE_RECEIPT);
        match fs::symlink_metadata(&receipt_path) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
            Ok(_) if open_old(&receipt_path).is_none() => {
                return fail("The check cache receipt is unsafe.");
            }
            Ok(_) => {}
        }
        let Some(mut receipt) = read_stored(&receipt_path) else {
            return fail("The check cache receipt is invalid.");
        };
        if receipt.is_array() {
            return Ok(());
        }
        if receipt["version"] != 1
            || receipt["workspace"] != *workspace
            || !receipt["entries"].is_array()
            || !receipt["settled"].is_boolean()
        {
            return fail("The check cache receipt is invalid or was replaced.");
        }
        receipt["settled"] = json!(settled);
        write_json_atomic(&receipt_path, &receipt)
    }
}
