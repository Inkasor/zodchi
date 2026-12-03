use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Component;

const INVENTORY: &str = ".git/zodchi-check-inventory.json";
const INVALID: &str = "The staged check export does not match its pinned tracked paths.";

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
        fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut Information) -> i32;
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
    checkout: &Path,
    observe: &mut Observer<'_>,
) -> Result<BTreeMap<PathBuf, String>> {
    let empty = BTreeMap::new();
    let dot_git = checkout.join(".git");
    if !fs::symlink_metadata(&dot_git).is_ok_and(|meta| ordinary_directory(&meta))
        || open_old(&checkout.join(CHECK_WORKSPACE)).is_none()
        || open_old(&checkout.join(INVENTORY)).is_none()
    {
        return Ok(empty);
    }
    let Some(marker) = read_stored(&checkout.join(CHECK_WORKSPACE)) else {
        return Ok(empty);
    };
    let Some(inventory) = read_stored(&checkout.join(INVENTORY)) else {
        return Ok(empty);
    };
    if inventory["version"] != 1
        || inventory["tree"] != marker["tree"]
        || !marker["tree"].is_string()
    {
        return Ok(empty);
    }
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
        let Some(mode) = row[1].as_str().filter(|mode| {
            matches!(
                *mode,
                "040000" | "160000" | "120000" | "100644" | "100755"
            )
        }) else {
            return Ok(empty);
        };
        observe(CheckoutOp::Lookup)?;
        if result.insert(path, mode.to_string()).is_some() {
            return Ok(empty);
        }
    }
    for path in result.keys() {
        if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            observe(CheckoutOp::Lookup)?;
            if result.get(parent).map(String::as_str) != Some("040000") {
                return Ok(empty);
            }
        }
    }
    Ok(result)
}

fn prune(
    checkout: &Path,
    stage: &Path,
    relative: &Path,
    rows: &BTreeMap<PathBuf, String>,
    previous: &BTreeMap<PathBuf, String>,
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
        observe(CheckoutOp::Lookup)?;
        let mode = rows.get(&path);
        let meta = fs::symlink_metadata(entry.path())?;
        if mode.is_some_and(|mode| mode == "040000") && ordinary_directory(&meta) {
            observe(CheckoutOp::Lookup)?;
            found.1.insert(path.clone());
            prune(checkout, stage, &path, rows, previous, found, observe)?;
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
            || !ordinary_leaf(&marker_path)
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
        if git.rev_once("HEAD^{tree}").ok().as_deref() != Some(tree) {
            return fail("The verification checkout does not match the pinned candidate tree.");
        }
        observe(CheckoutOp::ListTree)?;
        let output = git.output(
            &["ls-tree", "-r", "-t", "-z", "--full-tree", "HEAD"],
            &[],
            None,
        )?;
        if !output.status.success() || (!output.stdout.is_empty() && !output.stdout.ends_with(&[0]))
        {
            return fail(INVALID);
        }
        let mut rows = BTreeMap::new();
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
            if !matches!(
                mode,
                "040000" | "160000" | "120000" | "100644" | "100755"
            ) {
                return fail(INVALID);
            }
            observe(CheckoutOp::Lookup)?;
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
        write_json_atomic(
            &staging.join(INVENTORY),
            &json!({"version": 1, "tree": tree, "entries": entries}),
        )?;
        let checkout = self.parent.join("checkout");
        let checkout_ordinary = directory_path(base, &checkout, false)?;
        let previous = if checkout_ordinary {
            previous_inventory(&checkout, &mut observe)?
        } else {
            BTreeMap::new()
        };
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
            &mut found,
            &mut observe,
        )?;
        for (path, mode) in &rows {
            if mode == "040000" || mode == "160000" {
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
            if found.0.contains(path) {
                continue;
            }
            ensure_ordinary_dirs(base, checkout.join(path).parent().expect("source parent"))?;
            match fs::symlink_metadata(checkout.join(path)) {
                Ok(_) => return fail(INVALID),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            observe(CheckoutOp::InstallSource)?;
            move_cache(&staging.join(path), &checkout.join(path))?;
        }
        observe(CheckoutOp::ReadDir)?;
        for entry in fs::read_dir(&self.parent)? {
            let path = entry?.path();
            if path != *staging && path != checkout && path != record {
                clear_export(&path)?;
            }
        }
        clear_export(&self.parent.with_extension("cache"))?;
        clear_export(&dot_git)?;
        move_cache(&staging.join(".git"), &dot_git)?;
        clear_repo_check_stage(staging)?;
        Ok(checkout)
    }
}
