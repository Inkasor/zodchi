use super::*;

pub(super) fn check_temps(
    temp: &Path,
    owns_run: impl Fn(&str) -> bool,
) -> Result<Vec<(String, PathBuf)>> {
    let temp = std::path::absolute(temp)?;
    // macOS exposes its system temp directory through the system alias /var.
    // Translate just that alias so entries() still checks each component of the temp root.
    #[cfg(target_os = "macos")]
    let temp = match temp.strip_prefix("/var") {
        Ok(suffix)
            if fs::read_link("/var").is_ok_and(|target| {
                target == Path::new("private/var") || target == Path::new("/private/var")
            }) =>
        {
            Path::new("/private/var").join(suffix)
        }
        _ => temp,
    };
    Ok(entries(&temp)?
        .into_iter()
        .filter_map(|path| {
            let (head, nonce) = name(&path)?
                .strip_prefix("zodchi-flow-")?
                .rsplit_once('-')?;
            if nonce.len() != 8 || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            // The tag can have hyphens, as can the id. Prefer the longest known run prefix.
            let id = head
                .rmatch_indices('-')
                .filter(|(i, _)| i + 1 < head.len())
                .map(|(i, _)| &head[..i])
                .find(|id| owns_run(id))?
                .to_owned();
            Some((id, path))
        })
        .collect())
}

pub(super) fn check_stages(root: &Path) -> Result<Vec<PathBuf>> {
    let mut stages = Vec::new();
    for repo in entries(root)? {
        // Parked cache directories can survive a cut too, and may be needed by the next export.
        if name(&repo).is_none_or(|name| name.ends_with(".cache")) || !ordinary_dir(&repo)? {
            continue;
        }
        if checks::is_check_stage(&repo) {
            // Older versions staged directly under flow-checks without a repository slug.
            stages.push(repo);
            continue;
        }
        stages.extend(repo_check_stages(&repo)?);
    }
    Ok(stages)
}

pub(super) fn repo_check_stages(repo: &Path) -> Result<Vec<PathBuf>> {
    let mut stages = Vec::new();
    for path in entries(repo)? {
        if checks::is_repo_check_stage(&path)? && ordinary_dir(&path)? {
            stages.push(path);
        }
    }
    Ok(stages)
}

pub(super) fn check_stage_busy(root: &Path, stage: &Path, owners: &[Value]) -> Result<bool> {
    let repo = stage.parent().expect("stage parent");
    let matches_repo = |owner: &Value| {
        repo == root
            || owner["repoSlug"]
                .as_str()
                .is_none_or(|slug| name(repo) == Some(slug))
    };
    if owners.iter().any(matches_repo) {
        return Ok(true);
    }
    let locks = root
        .parent()
        .expect("check root within its home")
        .join("locks");
    let Some(legacy_owner) = read_json(&locks.join("check-slot.json"))?
        .filter(|owner| journal::live_pid(owner).is_some())
    else {
        return Ok(false);
    };
    if repo == root || legacy_owner["repoSlug"].is_string() {
        return Ok(matches_repo(&legacy_owner));
    }
    // Older receipts may only identify the process. Confirm it still holds the home-local lock.
    let lock_path = locks.join("check-slot.lock");
    if checked(&lock_path)?.is_none() {
        return Ok(false);
    }
    let lock = open_lock(&lock_path)?;
    match lock.try_lock() {
        Ok(()) => Ok(false),
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

pub(super) fn collect_check_stages(
    home: &Path,
    report: &mut Report,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) {
    let root = home.join(checks::CHECKS_DIR);
    let stages = report.scanned(check_stages(&root));
    if stages.is_empty() {
        return;
    }
    // A writer records its repository before creating a fresh stage. Inspect the holder after listing paths.
    let Some(owners) = report.scanned(slot_owners().map(Some)) else {
        return;
    };
    for stage in stages {
        if report
            .items
            .iter()
            .any(|item| item.kind == Kind::CheckCache && stage.starts_with(&item.path))
        {
            continue;
        }
        if let Some(false) = report.scanned(check_stage_busy(&root, &stage, &owners).map(Some)) {
            report.record(
                stage,
                Kind::CheckStage,
                None,
                Decision::Remove("unpublished check export"),
            );
        }
    }
}

pub(super) fn cache_decision(home: &Path, slug: &str, owners: &[Value]) -> Result<Decision> {
    let root = home.join(checks::CHECKS_DIR);
    let check = root.join(slug);
    let cache = home.join("flow-cache").join(slug);
    // Reuse the stage's repository matching and legacy slot checks.
    if check_stage_busy(&root, &check.join(".p-cache"), owners)? {
        return Ok(Decision::Keep("the repository holds the check slot"));
    }
    match read_json(&check.join("repository.json"))? {
        Some(record) => {
            let Some(path) = record["path"]
                .as_str()
                .map(Path::new)
                .filter(|path| path.is_absolute())
            else {
                return Ok(Decision::Keep("invalid repository record"));
            };
            if path.try_exists()? {
                Ok(Decision::Keep("repository still exists"))
            } else {
                Ok(Decision::Remove("repository no longer exists"))
            }
        }
        None => {
            for path in [&check, &cache] {
                if let Some(meta) = checked(path)? {
                    if !meta.is_dir()
                        || meta
                            .modified()?
                            .elapsed()
                            .map_or(true, |age| age.as_secs() < 30 * 86_400)
                    {
                        return Ok(Decision::Keep("cache was recently modified"));
                    }
                }
            }
            Ok(Decision::Remove("unrecorded cache unused for 30 days"))
        }
    }
}

pub(super) fn collect_check_caches(
    home: &Path,
    report: &mut Report,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) {
    let root = home.join(checks::CHECKS_DIR);
    let cache_root = home.join("flow-cache");
    let mut slugs = BTreeSet::new();
    for path in report
        .scanned(entries(&root))
        .into_iter()
        .chain(report.scanned(entries(&cache_root)))
    {
        if !report.scanned(ordinary_dir(&path).map_err(Into::into)) {
            continue;
        }
        if let Some(slug) =
            name(&path).filter(|slug| !slug.starts_with('.') && !slug.ends_with(".cache"))
        {
            slugs.insert(slug.to_owned());
        }
    }
    let candidates: Vec<_> = slugs
        .into_iter()
        .filter(|slug| {
            matches!(
                report.scanned(cache_decision(home, slug, &[]).map(Some)),
                Some(Decision::Remove(_))
            )
        })
        .collect();
    if candidates.is_empty() {
        return;
    }
    let Some(owners) = report.scanned(slot_owners().map(Some)) else {
        return;
    };
    for slug in candidates {
        let Some(decision) = report.scanned(cache_decision(home, &slug, &owners).map(Some)) else {
            continue;
        };
        // Remove the writer cache first, retaining the repository record for the second recheck.
        let writer = cache_root.join(&slug);
        let errors_before_writer = report.errors.len();
        if report.scanned(ordinary_dir(&writer).map_err(Into::into)) {
            report.record(writer, Kind::CheckCache, None, decision);
        }
        if matches!(decision, Decision::Remove(_)) && report.errors.len() != errors_before_writer {
            continue;
        }
        let check = root.join(&slug);
        if report.scanned(ordinary_dir(&check).map_err(Into::into)) {
            report.record(check, Kind::CheckCache, None, decision);
        }
    }
}

pub(super) fn remove_check_cache(
    home: &Path,
    path: &Path,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) -> Result<()> {
    let check_root = home.join(checks::CHECKS_DIR);
    let cache_root = home.join("flow-cache");
    if path.parent() != Some(check_root.as_path()) && path.parent() != Some(cache_root.as_path()) {
        return fail("cache is outside the check and writer cache roots");
    }
    let Some(slug) = name(path).filter(|slug| !slug.starts_with('.') && !slug.ends_with(".cache"))
    else {
        return fail("invalid cache slug");
    };
    if !matches!(
        cache_decision(home, slug, &slot_owners()?)?,
        Decision::Remove(_)
    ) {
        return fail("cache is no longer eligible for cleanup");
    }
    if !ordinary_dir(path)? {
        return fail("cache is no longer an ordinary directory");
    }
    if path.parent() == Some(check_root.as_path()) {
        for stage in repo_check_stages(path)? {
            remove_check_stage(home, &stage, slot_owners)?;
        }
    }
    checks::clear_export(path)
}

pub(super) fn remove_check_stage(
    home: &Path,
    path: &Path,
    slot_owners: &impl Fn() -> Result<Vec<Value>>,
) -> Result<()> {
    // The next export uses a fresh name, even if it starts while cleanup is deleting the abandoned one.
    let root = home.join(checks::CHECKS_DIR);
    if check_stage_busy(&root, path, &slot_owners()?)? {
        return fail("the repository holds the check slot");
    }
    if !checked(path)?.is_some_and(|meta| meta.is_dir()) {
        return fail("the check stage is no longer a directory");
    }
    if path.parent() == Some(root.as_path()) {
        return checks::clear_export(path);
    }
    if !checks::is_repo_check_stage(path)? {
        return fail("the directory may be a fixture of the published check checkout");
    }
    checks::clear_repo_check_stage(path)
}
