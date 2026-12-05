use super::*;
use crate::checks::checkout::{is_check_stage, is_repo_check_stage, stage_marker};
use crate::checks::slots::{ordinary_file, with_idle_slot_in_mode, DamagedReceipt};
use crate::checks::workspace::cargo::{inspect_artifact_tree, CargoTarget};
use crate::checks::workspace::{clear_export, directory_path, ordinary_directory};
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

const LANE_ROOTS: [&str; 3] = ["flow-checks-slots", "flow-cache-slots", "flow-checks-usage"];

impl CheckSlot {
    #[doc(hidden)]
    pub fn retain_extra_lanes_in(
        home: &Path,
        selected_slot_dirs: &[PathBuf],
        cache_limit_bytes: u64,
        now: SystemTime,
    ) -> Result<Option<Vec<String>>> {
        Self::retain_extra_lanes_with(
            home,
            selected_slot_dirs,
            cache_limit_bytes,
            now,
            DamagedReceipt::Report,
            &mut |_, _, _| {},
        )
    }

    pub(in crate::checks) fn retain_extra_lanes_with(
        home: &Path,
        selected_slot_dirs: &[PathBuf],
        cache_limit_bytes: u64,
        now: SystemTime,
        damaged: DamagedReceipt,
        report: &mut dyn FnMut(&Path, u64, u64),
    ) -> Result<Option<Vec<String>>> {
        if selected_slot_dirs.is_empty() {
            return fail("At least one check slot directory is required.");
        }
        let home = fs::canonicalize(home)?;
        if !ordinary_directory(&fs::symlink_metadata(&home)?) {
            return fail(format!("Unsafe home directory: {}", home.display()));
        }
        let now_ms = now
            .duration_since(UNIX_EPOCH)
            .map_err(|error| GatewayError(error.to_string()))?
            .as_millis();
        let managed = LANE_ROOTS.map(|name| home.join(name));
        let mut dirs = Vec::new();
        for dir in selected_slot_dirs {
            let selected = resolve_selection(dir)
                .map_err(|error| GatewayError(format!("{}: {error}", dir.display())))?;
            if let Some(root) = managed_root(&home, &selected)
                .map_err(|error| GatewayError(format!("{}: {error}", dir.display())))?
            {
                return fail(format!(
                    "Check slot directory {} is inside managed retention root {}",
                    selected.display(),
                    home.join(root).display()
                ));
            }
            dirs.push(selected);
        }
        dirs.push(home.join("locks"));
        with_idle_slot_in_mode(&home, &dirs, Some(damaged), || {
            let mut issues = Vec::new();
            for lane in 2..=8 {
                let roots = managed.each_ref().map(|root| root.join(lane.to_string()));
                let listings = roots
                    .iter()
                    .map(|root| list_dir(&home, root))
                    .collect::<Result<Vec<_>>>();
                let listings = match listings {
                    Ok(listings) => listings,
                    Err(error) => {
                        issues.push(error.to_string());
                        continue;
                    }
                };
                let mut slugs = BTreeSet::new();
                for (index, listing) in listings.iter().enumerate() {
                    for path in listing {
                        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                            continue;
                        };
                        let slug = if index == 2 {
                            let Some(slug) = name.strip_suffix(".json") else {
                                continue;
                            };
                            slug
                        } else {
                            name
                        };
                        if usable_slug(slug) {
                            slugs.insert(slug.to_string());
                        }
                    }
                }
                for slug in slugs {
                    match retain_pair(&home, lane, &slug, cache_limit_bytes, now, now_ms) {
                        Ok(Some((path, before, after))) => report(&path, before, after),
                        Ok(None) => {}
                        Err(error) => {
                            issues.push(format!("{}: {error}", roots[0].join(&slug).display()));
                        }
                    }
                }
            }
            Ok(issues)
        })
    }
}

fn resolve_selection(path: &Path) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::path::Component;

        let mut ancestor = path;
        while let Err(error) = fs::symlink_metadata(ancestor) {
            if error.kind() != ErrorKind::NotFound {
                break;
            }
            let Some(Component::Normal(name)) = ancestor.components().next_back() else {
                break;
            };
            let chars: Vec<_> = name.encode_wide().collect();
            if chars.contains(&(b':' as u16)) || matches!(chars.last(), Some(46 | 32)) {
                return fail(format!("Ambiguous selection: {}", path.display()));
            }
            let Some(parent) = ancestor.parent() else {
                break;
            };
            ancestor = parent;
        }
        let mut components = path.components();
        while let Some(component) = components.next_back() {
            if component == Component::ParentDir {
                let prefix = components.as_path();
                let prefix = if prefix.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    prefix
                };
                let resolved = fs::canonicalize(prefix)?;
                if !ordinary_directory(&fs::symlink_metadata(&resolved)?) {
                    return fail(format!("Ambiguous selection: {}", path.display()));
                }
            }
        }
    }
    let absolute = std::path::absolute(path)?;
    // Rebuild from components to remove trailing separators without cancelling parents.
    #[cfg(not(windows))]
    let absolute: PathBuf = absolute.components().collect();
    let mut ancestor = absolute.as_path();
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let mut resolved = fs::canonicalize(ancestor)?;
                if !ordinary_directory(&fs::symlink_metadata(&resolved)?) {
                    return fail(format!("Unsafe directory: {}", resolved.display()));
                }
                for component in missing.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let component = ancestor.components().next_back().ok_or(error)?;
                let std::path::Component::Normal(name) = component else {
                    return fail(format!("Ambiguous selection: {}", path.display()));
                };
                if !Path::new(name).components().eq([component]) {
                    return fail(format!("Ambiguous selection: {}", path.display()));
                }
                #[cfg(windows)]
                {
                    use std::os::windows::ffi::OsStrExt;
                    let chars: Vec<_> = name.encode_wide().collect();
                    if chars.contains(&(b':' as u16)) || matches!(chars.last(), Some(46 | 32)) {
                        return fail(format!("Ambiguous selection: {}", path.display()));
                    }
                }
                missing.push(name);
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| GatewayError(format!("Cannot resolve {}", path.display())))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn managed_root(home: &Path, selected: &Path) -> Result<Option<&'static str>> {
    let depth = home.components().count();
    let Some(candidate) = selected
        .ancestors()
        .find(|path| path.components().count() == depth + 1)
    else {
        return Ok(None);
    };
    let Some(prefix) = candidate.parent() else {
        return Ok(None);
    };
    if !same_home_prefix(home, prefix)? {
        return Ok(None);
    }
    let Some(name) = candidate.file_name() else {
        return Ok(None);
    };
    #[cfg(unix)]
    {
        let bytes = name.as_encoded_bytes();
        if !bytes.is_ascii() {
            return fail(format!(
                "Ambiguous name under home: {}",
                candidate.display()
            ));
        }
        Ok(LANE_ROOTS
            .into_iter()
            .find(|root| bytes.eq_ignore_ascii_case(root.as_bytes())))
    }
    #[cfg(windows)]
    {
        for root in LANE_ROOTS {
            if same_windows_name(name, std::ffi::OsStr::new(root))? {
                return Ok(Some(root));
            }
        }
        Ok(None)
    }
}

#[cfg(unix)]
fn same_home_prefix(home: &Path, prefix: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;

    if home == prefix {
        return Ok(true);
    }
    let home_meta = fs::symlink_metadata(home)?;
    let prefix_meta = match fs::symlink_metadata(prefix) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    Ok(ordinary_directory(&home_meta)
        && ordinary_directory(&prefix_meta)
        && home_meta.dev() == prefix_meta.dev()
        && home_meta.ino() == prefix_meta.ino())
}

#[cfg(windows)]
fn same_home_prefix(home: &Path, prefix: &Path) -> Result<bool> {
    let mut left = home.components();
    let mut right = prefix.components();
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) if same_windows_name(a.as_os_str(), b.as_os_str())? => {}
            (None, None) => return Ok(true),
            _ => return Ok(false),
        }
    }
}

#[cfg(windows)]
fn same_windows_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> Result<bool> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "CompareStringOrdinal"]
        fn compare(a: *const u16, na: i32, b: *const u16, nb: i32, ignore_case: i32) -> i32;
    }

    if a == b {
        return Ok(true);
    }
    let a: Vec<_> = a.encode_wide().chain([0]).collect();
    let b: Vec<_> = b.encode_wide().chain([0]).collect();
    let result = unsafe { compare(a.as_ptr(), -1, b.as_ptr(), -1, 1) };
    if result == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(result == 2)
}

fn list_dir(home: &Path, path: &Path) -> Result<Vec<PathBuf>> {
    let check = |vacant| {
        directory_path(home, path, vacant)
            .map_err(|error| GatewayError(format!("{}: {error}", path.display())))
    };
    if check(true)? {
        return Ok(Vec::new());
    }
    if !check(false)? {
        return fail(format!("Unsafe directory: {}", path.display()));
    }
    fs::read_dir(path)
        .and_then(|entries| {
            entries
                .map(|entry| entry.map(|entry| entry.path()))
                .collect()
        })
        .map_err(|error| GatewayError(format!("{}: {error}", path.display())))
}

fn preflight(path: &Path) -> Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    };
    if !ordinary_directory(&meta) {
        return fail(format!("Unsafe directory: {}", path.display()));
    }
    let mut pending = vec![path.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            let meta = fs::symlink_metadata(&path)?;
            if ordinary_directory(&meta) {
                pending.push(path);
            }
        }
    }
    Ok(())
}

fn retain_pair(
    home: &Path,
    lane: usize,
    slug: &str,
    limit: u64,
    now: SystemTime,
    now_ms: u128,
) -> Result<Option<(PathBuf, u64, u64)>> {
    let (workspace, cache) = workspace_dirs_for(home, slug, lane);
    let namespace = workspace
        .parent()
        .expect("workspace namespace")
        .to_path_buf();
    let parked = workspace.with_extension("cache");
    let hint = home
        .join("flow-checks-usage")
        .join(lane.to_string())
        .join(format!("{slug}.json"));
    let siblings = list_dir(home, &namespace)?;
    let children = list_dir(home, &workspace)?;
    list_dir(home, &parked)?;
    list_dir(home, &cache)?;
    for child in children {
        if is_repo_check_stage(&child)? {
            return Ok(None);
        }
    }
    for sibling in siblings {
        let Some(name) = sibling.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some(name) = name.strip_prefix("workspace.stage-") {
            let child = workspace.join(name);
            if is_check_stage(&child) && stage_marker(&child) == sibling {
                return Ok(None);
            }
        }
    }
    let paths = ProjectPaths {
        parent: home.join(CHECKS_DIR).join(slug),
        cache: home.join("flow-cache").join(slug),
        repository: None,
    };
    let usage = paths.read_lane_usage(lane)?;
    let target = CargoTarget::new(&cache);
    if !target.settled_for_cleanup(home)? {
        if inspect_artifact_tree(target.path(), |_| Ok(()))?.is_none() {
            return fail("The managed Cargo target is unsafe.");
        }
        return Ok(None);
    }
    let swept = target
        .sweep(home, limit)?
        .map(|(before, after)| (target.path().to_path_buf(), before, after));
    if usage.is_some_and(|(last, _)| {
        now_ms
            .checked_sub(u128::from(last))
            .is_some_and(|age| age >= 604_800_000)
    }) {
        for path in [&cache, &parked, &namespace] {
            preflight(path)?;
        }
        match fs::symlink_metadata(&hint) {
            Ok(meta) if ordinary_file(&meta) => {}
            Ok(_) => return fail(format!("Unsafe usage record: {}", hint.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        for path in [&cache, &parked, &namespace, &hint] {
            clear_export(path)?;
        }
        return Ok(swept);
    }
    let checkout = workspace.join("checkout");
    let writer = cache.join("writer");
    list_dir(home, &checkout)?;
    list_dir(home, &writer)?;
    let scans = [
        crate::cleanup::scan_build_cache(&checkout)?,
        crate::cleanup::scan_build_cache(&writer)?,
    ];
    for scan in scans {
        let mut removed = 0;
        if scan.before > limit {
            scan.remove_at(now, Duration::from_secs(24 * 3_600), &mut removed)?;
            if scan.before.saturating_sub(removed) > limit {
                scan.remove_at(now, Duration::from_secs(6 * 3_600), &mut removed)?;
            }
        }
    }
    Ok(swept)
}
