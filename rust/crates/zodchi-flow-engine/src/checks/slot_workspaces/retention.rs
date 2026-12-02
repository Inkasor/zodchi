use super::*;
use crate::checks::checkout::{is_check_stage, is_repo_check_stage, stage_marker};
use crate::checks::slots::ordinary_file;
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
        if selected_slot_dirs.is_empty() {
            return fail("At least one check slot directory is required.");
        }
        let home = fs::canonicalize(home)?;
        let now_ms = now
            .duration_since(UNIX_EPOCH)
            .map_err(|error| GatewayError(error.to_string()))?
            .as_millis();
        let managed = LANE_ROOTS.map(|name| home.join(name));
        let mut dirs = Vec::new();
        for dir in selected_slot_dirs {
            let selected = resolve_selection(dir)?;
            if let Some(root) = managed.iter().find(|root| paths_overlap(&selected, root)) {
                return fail(format!(
                    "Check slot directory {} overlaps {}",
                    selected.display(),
                    root.display()
                ));
            }
            dirs.push(selected);
        }
        dirs.push(home.join("locks"));
        super::super::with_idle_slot_in(&home, &dirs, || {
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
                    if let Err(error) =
                        retain_pair(&home, lane, &slug, cache_limit_bytes, now, now_ms)
                    {
                        issues.push(format!("{}: {error}", roots[0].join(&slug).display()));
                    }
                }
            }
            Ok(issues)
        })
    }
}

fn resolve_selection(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut ancestor = absolute.as_path();
    let mut missing = Vec::new();
    loop {
        match fs::symlink_metadata(ancestor) {
            Ok(_) => {
                let mut resolved = fs::canonicalize(ancestor)?;
                for component in missing.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let name = ancestor.file_name().ok_or(error)?;
                missing.push(name);
                ancestor = ancestor
                    .parent()
                    .ok_or_else(|| GatewayError(format!("Cannot resolve {}", path.display())))?;
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    // If all components of the shorter path match, it contains the longer one.
    left.components().zip(right.components()).all(|(a, b)| {
        #[cfg(windows)]
        {
            same_windows_name(a.as_os_str(), b.as_os_str())
        }
        #[cfg(not(windows))]
        {
            a == b
        }
    })
}

#[cfg(windows)]
fn same_windows_name(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        #[link_name = "CompareStringOrdinal"]
        fn compare(a: *const u16, na: i32, b: *const u16, nb: i32, ignore_case: i32) -> i32;
    }

    if a == b {
        return true;
    }
    let a: Vec<_> = a.encode_wide().chain([0]).collect();
    let b: Vec<_> = b.encode_wide().chain([0]).collect();
    // Both buffers are NUL-terminated. CSTR_EQUAL is 2.
    unsafe { compare(a.as_ptr(), -1, b.as_ptr(), -1, 1) == 2 }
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
) -> Result<()> {
    let namespace = home
        .join("flow-checks-slots")
        .join(lane.to_string())
        .join(slug);
    let workspace = namespace.join("workspace");
    let parked = workspace.with_extension("cache");
    let cache = home
        .join("flow-cache-slots")
        .join(lane.to_string())
        .join(slug);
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
            return Ok(());
        }
    }
    for sibling in siblings {
        let Some(name) = sibling.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if let Some(name) = name.strip_prefix("workspace.stage-") {
            let child = workspace.join(name);
            if is_check_stage(&child) && stage_marker(&child) == sibling {
                return Ok(());
            }
        }
    }
    let paths = ProjectPaths {
        parent: home.join(CHECKS_DIR).join(slug),
        cache: home.join("flow-cache").join(slug),
        repository: None,
    };
    let usage = paths.read_lane_usage(lane)?;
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
        return Ok(());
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
    Ok(())
}
