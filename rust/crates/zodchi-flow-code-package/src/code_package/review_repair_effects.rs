use super::review_repair_plan::{PathFact, RepairPlan};
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;

pub(super) const RR_APPLY: &str = "rr apply";

pub(super) fn rr_apply_step(n: u32) -> String {
    format!("{RR_APPLY} {n}")
}

pub(super) struct RrInput<'a> {
    pub(super) parent: &'a str,
    pub(super) tree: &'a str,
    pub(super) repo_norm: &'a str,
    pub(super) claimed: &'a BTreeMap<String, bool>,
    pub(super) source_step: &'a str,
    pub(super) source_seq: u64,
}

pub(super) struct RrApplySaved {
    pub(super) intent: Option<Value>,
    pub(super) done: Option<Value>,
}

pub(super) trait RrApplyLog {
    fn load(&self) -> Result<RrApplySaved>;
    fn owns(&mut self) -> Result<()>;
    fn save_intent(&mut self, intent: Value) -> Result<()>;
    fn save_done(&mut self, done: Value) -> Result<()>;
}

fn full_id(git: &Git, id: &str, kind: &str) -> Result<()> {
    if !matches!(id.len(), 40 | 64)
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return fail("expected a full object ID");
    }
    if git.rev(id)? != id {
        return fail("expected a canonical full object ID");
    }
    if git.run(&["cat-file", "-t", id])?.trim() != kind {
        return fail("unexpected object type");
    }
    Ok(())
}

// List each tree without a pathspec, then compare names literally.
fn tree_entry(git: &Git, tree: &str, path: &str) -> Result<Option<(String, String, String)>> {
    let mut current = tree.to_string();
    let parts: Vec<_> = path.split('/').collect();
    for (index, component) in parts.iter().enumerate() {
        let output = git.output(&["ls-tree", "-z", &current], &[], None)?;
        if !output.status.success() {
            return fail("cannot read tree entries");
        }
        if !output.stdout.is_empty() && output.stdout.last() != Some(&0) {
            return fail("incomplete tree listing");
        }
        let mut found = None;
        for entry in output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            let tab = entry
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or_else(|| GatewayError("invalid tree entry".into()))?;
            if &entry[tab + 1..] == component.as_bytes() {
                let meta = std::str::from_utf8(&entry[..tab])
                    .map_err(|_| GatewayError("invalid tree entry metadata".into()))?;
                let fields: Vec<_> = meta.split(' ').collect();
                if fields.len() != 3 || found.is_some() {
                    return fail("ambiguous tree entry");
                }
                found = Some((
                    fields[0].to_string(),
                    fields[1].to_string(),
                    fields[2].to_string(),
                ));
            }
        }
        let Some(entry) = found else {
            return Ok(None);
        };
        if index + 1 < parts.len() && entry.0 != "120000" && entry.1 != "tree" {
            return Ok(Some((entry.0, "ancestor".into(), entry.2)));
        }
        if index + 1 == parts.len() || entry.0 == "120000" {
            return Ok(Some(entry));
        }
        current = entry.2;
    }
    fail("empty tree path")
}

pub(super) fn rr_path_facts(
    git: &Git,
    tree: &str,
    claimed: &BTreeMap<String, bool>,
) -> Result<BTreeMap<String, PathFact>> {
    full_id(git, tree, "tree")?;
    let mut facts = BTreeMap::new();
    for path in claimed.keys() {
        if !patch::plain(path) || claims::norm(path).ok().as_deref() != Some(path) {
            return fail("invalid claimed path");
        }
        let entry = tree_entry(git, tree, path)?;
        let fact = match entry {
            None => PathFact::Absent,
            Some((mode, _, _)) if mode == "120000" => PathFact::LinkOrReparse,
            Some((mode, kind, blob))
                if kind == "blob" && (mode == "100644" || mode == "100755") =>
            {
                let output = git.output(&["cat-file", "blob", &blob], &[], None)?;
                if !output.status.success() {
                    return fail("cannot read tree blob");
                }
                let bytes = output.stdout;
                PathFact::Regular {
                    blob,
                    is_text: !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok(),
                }
            }
            Some(_) => PathFact::NotRegular,
        };
        facts.insert(path.clone(), fact);
    }
    Ok(facts)
}

pub(super) fn rr_plan_digest(plan: &RepairPlan) -> String {
    let writes: Vec<_> = plan
        .writes
        .iter()
        .map(|write| {
            json!({
                "path": write.path, "before": write.before, "content": write.content, "mustFixIds": write.must_fix_ids,
            })
        })
        .collect();
    sha256_hex(json!({ "summary": plan.summary, "writes": writes }).to_string())
}

#[cfg(unix)]
fn file_identity(path: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(windows)]
fn file_identity(path: &Path) -> Result<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        #[link_name = "GetFileInformationByHandle"]
        fn get_file_information_by_handle(handle: *mut std::ffi::c_void, info: *mut u32) -> i32;
    }

    let file = fs::OpenOptions::new()
        .read(true)
        .access_mode(0)
        .custom_flags(0x02000000 | 0x00200000)
        .open(path)?;
    let mut info = [0_u32; 13];
    // SAFETY: the handle is open and the array has the layout and size of the output structure.
    if unsafe { get_file_information_by_handle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok((
        u64::from(info[7]),
        (u64::from(info[11]) << 32) | u64::from(info[12]),
    ))
}

#[cfg(not(any(unix, windows)))]
fn file_identity(_path: &Path) -> Result<(u64, u64)> {
    fail("cannot inspect file identity on this platform")
}

fn directory_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if safe_metadata(&meta) && meta.is_dir() => Ok(true),
        Ok(_) => fail("unsafe directory component"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err.into()),
    }
}

// Observe an existing entry through another spelling without changing the directory.
fn observed_case_sensitive(directory: &Path) -> Result<Option<bool>> {
    let entries = fs::read_dir(directory)?.collect::<std::io::Result<Vec<_>>>()?;
    for entry in &entries {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some((index, letter)) = name.char_indices().find(|(_, c)| c.is_ascii_alphabetic())
        else {
            continue;
        };
        let mut alternate = name.to_string();
        alternate.replace_range(
            index..index + 1,
            &if letter.is_ascii_lowercase() {
                letter.to_ascii_uppercase()
            } else {
                letter.to_ascii_lowercase()
            }
            .to_string(),
        );
        let original = entry.path();
        let Ok(meta) = fs::symlink_metadata(&original) else {
            continue;
        };
        if !safe_metadata(&meta) {
            continue;
        }
        let alternate_path = directory.join(&alternate);
        match fs::symlink_metadata(&alternate_path) {
            Ok(meta) if safe_metadata(&meta) => {
                if let (Ok(first), Ok(second)) =
                    (file_identity(&original), file_identity(&alternate_path))
                {
                    let separate_entry = entries
                        .iter()
                        .any(|entry| entry.file_name() == std::ffi::OsStr::new(&alternate));
                    return Ok(Some(first != second || separate_entry));
                }
            }
            Ok(_) => continue,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Some(true)),
            Err(_) => continue,
        }
    }
    Ok(None)
}

fn ancestor_case_sensitive(root: &Path, ancestor: &Path) -> Result<bool> {
    let mut directory = ancestor;
    loop {
        if let Some(sensitive) = observed_case_sensitive(directory)? {
            return Ok(sensitive);
        }
        if directory == root {
            return fail("cannot observe directory case behavior");
        }
        directory = directory
            .parent()
            .ok_or_else(|| GatewayError("missing worktree ancestor".into()))?;
    }
}

fn distinct_directories(root: &Path, left: &str, right: &str) -> Result<bool> {
    let mut left_path = root.to_path_buf();
    let mut right_path = root.to_path_buf();
    let mut ancestor = root.to_path_buf();
    if !directory_exists(root)? {
        return fail("missing worktree root");
    }
    for (left_part, right_part) in left.split('/').zip(right.split('/')) {
        left_path.push(left_part);
        right_path.push(right_part);
        let left_exists = directory_exists(&left_path)?;
        let right_exists = directory_exists(&right_path)?;
        if left_part != right_part {
            match (left_exists, right_exists) {
                (true, true) => {
                    if file_identity(&left_path)? != file_identity(&right_path)? {
                        return Ok(true);
                    }
                }
                (true, false) | (false, true) => return Ok(true),
                (false, false) => return ancestor_case_sensitive(root, &ancestor),
            }
        }
        if left_exists && right_exists {
            ancestor = left_path.clone();
        }
    }
    Ok(false)
}

fn validate_directories(git: &Git, plan: &RepairPlan) -> Result<()> {
    let mut directories: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for write in &plan.writes {
        let path = &write.path;
        for (index, _) in path.match_indices('/') {
            let prefix = &path[..index];
            let spellings = directories.entry(prefix.to_lowercase()).or_default();
            if !spellings.contains(&prefix) {
                spellings.push(prefix);
            }
        }
    }
    for write in &plan.writes {
        for (index, _) in write.path.match_indices('/') {
            let prefix = &write.path[..index];
            if let Some(spellings) = directories.get(&prefix.to_lowercase()) {
                for other in spellings {
                    if *other != prefix && !distinct_directories(&git.root, prefix, other)? {
                        return fail("ambiguous claimed directory spelling");
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_proposal(
    input: &RrInput<'_>,
    plan: &RepairPlan,
    facts: &BTreeMap<String, PathFact>,
) -> Result<()> {
    if plan.writes.is_empty() {
        return fail("empty repair");
    }
    let mut identities = BTreeSet::new();
    for path in input.claimed.keys() {
        if !identities.insert(claims::fold(input.repo_norm, path)) {
            return fail("ambiguous claim");
        }
    }
    let mut writes = Vec::new();
    for write in &plan.writes {
        if !patch::plain(&write.path)
            || claims::norm(&write.path).ok().as_deref() != Some(&write.path)
            || input.claimed.get(&write.path) != Some(&false)
            || write.content.contains(&0)
            || std::str::from_utf8(&write.content).is_err()
        {
            return fail("invalid repair write");
        }
        let identity = claims::fold(input.repo_norm, &write.path);
        if input.claimed.keys().any(|path| {
            let other = claims::fold(input.repo_norm, path);
            other != identity
                && (other
                    .strip_prefix(identity.as_str())
                    .is_some_and(|s| s.starts_with('/'))
                    || identity
                        .strip_prefix(other.as_str())
                        .is_some_and(|s| s.starts_with('/')))
        }) {
            return fail("repair write overlaps a claimed path");
        }
        if writes.iter().any(|other: &String| {
            other == &identity
                || other
                    .strip_prefix(identity.as_str())
                    .is_some_and(|s| s.starts_with('/'))
                || identity
                    .strip_prefix(other.as_str())
                    .is_some_and(|s| s.starts_with('/'))
        }) {
            return fail("overlapping repair writes");
        }
        writes.push(identity);
        match (&facts[&write.path], &write.before) {
            (PathFact::Absent, None) => (),
            (
                PathFact::Regular {
                    blob,
                    is_text: true,
                },
                Some(before),
            ) if blob == before => (),
            _ => return fail("repair preimage differs from tree"),
        }
    }
    Ok(())
}

fn live_file(root: &Path, path: &str) -> Result<Option<(Vec<u8>, Option<u32>)>> {
    let mut at = root.to_path_buf();
    let root_meta = fs::symlink_metadata(&at)?;
    if !safe_metadata(&root_meta) || !root_meta.is_dir() {
        return fail("unsafe worktree root");
    }
    let parts: Vec<_> = path.split('/').collect();
    for (index, part) in parts.iter().enumerate() {
        let mut exact = false;
        for entry in fs::read_dir(&at)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == std::ffi::OsStr::new(part) {
                exact = true;
            }
        }
        if !exact {
            match fs::symlink_metadata(at.join(part)) {
                Ok(_) => return fail("aliased worktree spelling"),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(err) => return Err(err.into()),
            }
        }
        at.push(part);
        let meta = fs::symlink_metadata(&at)?;
        if !safe_metadata(&meta) {
            return fail("link or reparse point in worktree");
        }
        if index + 1 < parts.len() {
            if !meta.is_dir() {
                return fail("non-directory path component");
            }
        } else {
            if !meta.is_file() {
                return fail("non-regular worktree path");
            }
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                Some(meta.permissions().mode() & 0o7777)
            };
            #[cfg(not(unix))]
            let mode = None;
            return Ok(Some((fs::read(at)?, mode)));
        }
    }
    fail("empty worktree path")
}

fn safe_metadata(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    true
}

fn expected_plan(git: &Git, input: &RrInput<'_>, proposal: &RepairPlan) -> Result<patch::Plan> {
    let mut plan = patch::Plan {
        writes: BTreeMap::new(),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
        exec: Vec::new(),
        modes: BTreeMap::new(),
    };
    for write in &proposal.writes {
        plan.writes
            .insert(write.path.clone(), Some(write.content.clone()));
        plan.before.insert(write.path.clone(), write.before.clone());
        plan.after
            .insert(write.path.clone(), Some(git.blob_of(&write.content)?));
        if write.before.is_some() {
            let entry = tree_entry(git, input.tree, &write.path)?
                .ok_or_else(|| GatewayError("missing tree entry".into()))?;
            if entry.0 == "100755" {
                plan.exec.push(write.path.clone());
            }
            if let Some((_, Some(mode))) = live_file(&git.root, &write.path)? {
                plan.modes.insert(write.path.clone(), mode);
            }
        }
    }
    plan.exec.sort();
    Ok(plan)
}

fn check_boundary(git: &Git, input: &RrInput<'_>, plan: &patch::Plan) -> Result<(bool, bool)> {
    if git.rev("HEAD")? != input.parent
        || git.rev(&format!("{}^{{tree}}", input.parent))? != input.tree
    {
        return fail("worktree parent or tree changed");
    }
    let paths: Vec<_> = input.claimed.keys().cloned().collect();
    let literal_paths: Vec<_> = paths
        .iter()
        .map(|path| format!(":(literal){path}"))
        .collect();
    if !git.staged_paths(input.parent, &literal_paths)?.is_empty() {
        return fail("claimed index changed");
    }
    let mut before = true;
    let mut after = true;
    for path in &paths {
        let entry = tree_entry(git, input.tree, path)?;
        let live = live_file(&git.root, path)?;
        let actual = live
            .as_ref()
            .map(|(bytes, _)| git.blob_of(bytes))
            .transpose()?;
        let pinned = match entry {
            None => None,
            Some((mode, kind, id)) if kind == "blob" && (mode == "100644" || mode == "100755") => {
                #[cfg(unix)]
                if live
                    .as_ref()
                    .and_then(|(_, bits)| *bits)
                    .is_some_and(|bits| (bits & 0o100 != 0) != (mode == "100755"))
                {
                    return fail("executable mode changed");
                }
                Some(id)
            }
            _ => return fail("unsafe claimed tree path"),
        };
        #[cfg(unix)]
        if plan.writes.contains_key(path)
            && live
                .as_ref()
                .and_then(|(_, bits)| *bits)
                .is_some_and(|bits| {
                    (bits & 0o100 != 0) != plan.exec.contains(path)
                        || (plan.before.get(path) == Some(&None) && bits & 0o111 != 0)
                })
        {
            return fail("repair executable mode changed");
        }
        if let Some(want) = plan.modes.get(path) {
            if live
                .as_ref()
                .and_then(|(_, mode)| *mode)
                .is_some_and(|mode| mode != *want)
            {
                return fail("file mode changed");
            }
        }
        if let Some(expected_after) = plan.after.get(path) {
            before &= actual == pinned;
            after &= &actual == expected_after;
        } else if actual != pinned {
            return fail("claimed worktree path changed");
        }
    }
    Ok((before, after))
}

fn replace_files(git: &Git, plan: &patch::Plan) -> Result<()> {
    use std::io::Write;
    for (path, bytes) in &plan.writes {
        if plan.before.get(path) == plan.after.get(path) {
            continue;
        }
        let bytes = bytes
            .as_ref()
            .ok_or_else(|| GatewayError("repair deletion is unsupported".into()))?;
        let destination = git.root.join(path);
        let parent = destination
            .parent()
            .ok_or_else(|| GatewayError("missing parent".into()))?;
        fs::create_dir_all(parent)?;
        let mut created = None;
        for index in 0..1000 {
            let tmp = parent.join(format!(".zodchi-rr-{}-{index}.tmp", std::process::id()));
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp)
            {
                Ok(file) => {
                    created = Some((tmp, file));
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(err) => return Err(err.into()),
            }
        }
        let (tmp, mut file) =
            created.ok_or_else(|| GatewayError("cannot reserve temporary file".into()))?;
        let result = (|| -> Result<()> {
            file.write_all(bytes)?;
            #[cfg(unix)]
            if let Some(mode) = plan.modes.get(path) {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(*mode))?;
            }
            file.sync_all()?;
            drop(file);
            fs::rename(&tmp, &destination)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result?;
    }
    Ok(())
}

fn sync_postimages(git: &Git, plan: &patch::Plan) -> Result<()> {
    for path in plan.writes.keys() {
        if plan.before.get(path) == plan.after.get(path) {
            continue;
        }
        let destination = git.root.join(path);
        #[cfg(windows)]
        fs::OpenOptions::new()
            .write(true)
            .open(&destination)?
            .sync_all()?;
        #[cfg(not(windows))]
        fs::File::open(&destination)?.sync_all()?;
        #[cfg(unix)]
        {
            let mut directory = destination.parent();
            while let Some(path) = directory {
                fs::File::open(path)?.sync_all()?;
                if path == git.root {
                    break;
                }
                directory = path.parent();
            }
        }
    }
    Ok(())
}

pub(super) fn rr_apply_effect(
    git: &Git,
    n: u32,
    input: &RrInput<'_>,
    proposal: &RepairPlan,
    log: &mut impl RrApplyLog,
) -> Result<Value> {
    if n == 0 {
        return fail("invalid repair round");
    }
    if claims::norm(input.repo_norm).ok().as_deref() != Some(input.repo_norm) {
        return fail("invalid repository identity");
    }
    full_id(git, input.parent, "commit")?;
    full_id(git, input.tree, "tree")?;
    if git.rev(&format!("{}^{{tree}}", input.parent))? != input.tree {
        return fail("repair tree differs from parent");
    }
    let facts = rr_path_facts(git, input.tree, input.claimed)?;
    validate_proposal(input, proposal, &facts)?;
    let source = json!({ "step": input.source_step, "seq": input.source_seq, "planDigest": rr_plan_digest(proposal) });
    let saved = log.load()?;
    if saved.done.is_none() {
        validate_directories(git, proposal)?;
    }
    if saved.done.is_some() && saved.intent.is_none() {
        return fail("repair receipt has no intent");
    }
    let (intent, plan) = if let Some(intent) = saved.intent {
        let data = &intent["data"];
        if intent["digest"] != sha256_hex(data.to_string())
            || data["round"] != n
            || data["parent"] != input.parent
            || data["tree"] != input.tree
            || data["repoNorm"] != input.repo_norm
            || data["claimed"] != json!(input.claimed)
            || data["source"] != source
        {
            return fail("repair intent binding differs");
        }
        if *data
            != json!({ "round": n, "parent": input.parent, "tree": input.tree,
                "repoNorm": input.repo_norm, "claimed": input.claimed, "source": source,
                "plan": data["plan"] })
        {
            return fail("unexpected repair intent fields");
        }
        let plan = patch::Plan::from_json(&data["plan"])
            .ok_or_else(|| GatewayError("missing repair plan".into()))?;
        if plan.to_json() != data["plan"] {
            return fail("invalid repair plan serialization");
        }
        let keys: BTreeSet<_> = proposal
            .writes
            .iter()
            .map(|write| write.path.clone())
            .collect();
        if plan.writes.keys().cloned().collect::<BTreeSet<_>>() != keys
            || plan.before.keys().cloned().collect::<BTreeSet<_>>() != keys
            || plan.after.keys().cloned().collect::<BTreeSet<_>>() != keys
            || plan.modes.keys().any(|path| !keys.contains(path))
        {
            return fail("repair plan paths differ");
        }
        let mut exec = Vec::new();
        for write in &proposal.writes {
            if plan.writes[&write.path].as_ref() != Some(&write.content)
                || plan.before[&write.path] != write.before
                || plan.after[&write.path] != Some(git.blob_of(&write.content)?)
            {
                return fail("repair plan content differs");
            }
            if write.before.is_some() {
                #[cfg(unix)]
                if !plan.modes.contains_key(&write.path) {
                    return fail("missing saved file mode");
                }
                let entry = tree_entry(git, input.tree, &write.path)?
                    .ok_or_else(|| GatewayError("missing tree entry".into()))?;
                if plan
                    .modes
                    .get(&write.path)
                    .is_some_and(|bits| (bits & 0o100 != 0) != (entry.0 == "100755"))
                {
                    return fail("saved mode differs from tree");
                }
                if entry.0 == "100755" {
                    exec.push(write.path.clone());
                }
            } else if plan.modes.contains_key(&write.path) {
                return fail("created path has saved mode");
            }
        }
        exec.sort();
        if exec != plan.exec {
            return fail("repair executable modes differ");
        }
        (intent, plan)
    } else {
        log.owns()?;
        let plan = expected_plan(git, input, proposal)?;
        let (before, _) = check_boundary(git, input, &plan)?;
        if !before {
            return fail("repair is not at its preimage");
        }
        let data = json!({ "round": n, "parent": input.parent, "tree": input.tree,
            "repoNorm": input.repo_norm, "claimed": input.claimed, "source": source, "plan": plan.to_json() });
        let intent = json!({ "digest": sha256_hex(data.to_string()), "data": data });
        log.save_intent(intent.clone())?;
        (intent, plan)
    };
    let receipt = json!({ "paths": plan.after.keys().collect::<Vec<_>>(), "exec": plan.exec,
        "claimAdded": [], "source": source, "tree": input.tree, "intentDigest": intent["digest"] });
    if let Some(done) = saved.done {
        if done != receipt {
            return fail("repair receipt differs from intent");
        }
        return Ok(done);
    }
    log.owns()?;
    let (before, after) = check_boundary(git, input, &plan)?;
    if !after {
        if !before {
            return fail("repair state is mixed or changed");
        }
        replace_files(git, &plan)?;
        if !check_boundary(git, input, &plan)?.1 {
            return fail("repair postimage differs");
        }
    }
    sync_postimages(git, &plan)?;
    log.save_done(receipt.clone())?;
    Ok(receipt)
}

struct RunLog<'a> {
    run: &'a mut Run,
    step: String,
    round: u32,
    repo_norm: String,
    claimed: BTreeSet<String>,
    writes: Vec<String>,
}

// The ordinary policy accepts owner exceptions; reviewer repairs must not.
fn protected_before_exceptions(args: &Args, path: &str) -> bool {
    let lower = path.to_lowercase();
    let segments: Vec<_> = lower.split('/').collect();
    is_protected(args, path)
        || segments[..segments.len() - 1]
            .iter()
            .any(|part| ["test", "tests", "e2e"].contains(part))
        || lower == "review.md"
        || engine::args::is_project_configuration(&lower)
        || lower.starts_with(".agents/skills/verify/")
        || lower.starts_with("skills/verify/")
        || lower.starts_with(".claude/skills/verify/")
        || args
            .protect
            .iter()
            .any(|p| lower == *p || lower.starts_with(&format!("{p}/")))
}

impl RrApplyLog for RunLog<'_> {
    fn load(&self) -> Result<RrApplySaved> {
        let events = self.run.journal.events();
        let intents: Vec<_> = events
            .iter()
            .filter(|event| event["kind"] == "intent" && event["step"] == self.step)
            .collect();
        let dones: Vec<_> = events
            .iter()
            .filter(|event| event["kind"] == "done" && event["step"] == self.step)
            .collect();
        if intents.len() > 1 || dones.len() > 1 {
            return fail("ambiguous repair journal");
        }
        let intent = if let Some(event) = intents.first() {
            if event["effect"] != "apply patch" {
                return fail("unexpected repair effect");
            }
            let name = event["plan"]
                .as_str()
                .ok_or_else(|| GatewayError("missing plan name".into()))?;
            if name != format!("plans/{}.json", gateway::slug(&self.step)) {
                return fail("unexpected plan name");
            }
            let raw = self
                .run
                .journal
                .read_value(name)
                .ok_or_else(|| GatewayError("missing repair artifact".into()))?;
            if event["digest"] != sha256_hex(raw.to_string()) {
                return fail("repair artifact digest differs");
            }
            let plan = patch::Plan::from_json(&raw)
                .ok_or_else(|| GatewayError("invalid repair artifact".into()))?;
            if plan.to_json() != raw
                || event["paths"] != json!(plan.after.keys().collect::<Vec<_>>())
                || event["claimAdded"] != json!([])
            {
                return fail("repair artifact metadata differs");
            }
            let mut data = event["rrData"].clone();
            if !data
                .as_object()
                .is_some_and(|object| object.contains_key("plan"))
                || !data["plan"].is_null()
            {
                return fail("missing repair binding");
            }
            data["plan"] = raw;
            if event["rrDigest"] != sha256_hex(data.to_string()) {
                return fail("repair binding digest differs");
            }
            if !data["source"]["seq"]
                .as_u64()
                .zip(event["seq"].as_u64())
                .is_some_and(|(source, effect)| source < effect)
            {
                return fail("repair source follows its intent");
            }
            Some(json!({ "digest": event["rrDigest"], "data": data }))
        } else {
            None
        };
        if let (Some(intent_event), Some(done_event)) = (intents.first(), dones.first()) {
            if intent_event["attempt"] != done_event["attempt"]
                || !intent_event["seq"]
                    .as_u64()
                    .zip(done_event["seq"].as_u64())
                    .is_some_and(|(before, after)| before < after)
            {
                return fail("repair journal attempt or order differs");
            }
        } else if intents
            .first()
            .is_some_and(|event| event["attempt"] != self.run.attempt(&self.step))
        {
            return fail("repair intent belongs to another attempt");
        }
        Ok(RrApplySaved {
            intent,
            done: dones.first().map(|event| event["result"].clone()),
        })
    }

    fn owns(&mut self) -> Result<()> {
        self.run
            .owns(&self.step)
            .map_err(|_| GatewayError("repair ownership could not be verified".into()))?;
        let current: BTreeSet<_> = self.run.claimed.iter().cloned().collect();
        if current != self.claimed
            || self.run.claimed.len() != self.claimed.len()
            || self.run.args.repo_norm != self.repo_norm
            || self
                .writes
                .iter()
                .any(|path| protected_before_exceptions(&self.run.args, path))
        {
            return fail("repair scope or protection changed");
        }
        Ok(())
    }

    fn save_intent(&mut self, intent: Value) -> Result<()> {
        let mut data = intent["data"].clone();
        let plan = data["plan"].clone();
        data["plan"] = Value::Null;
        let file = format!("plans/{}.json", gateway::slug(&self.step));
        self.run.journal.write_value(&file, &plan)?;
        self.run.record_intent(
            &self.step,
            self.round,
            "apply patch",
            &sha256_hex(plan.to_string()),
            json!({
                "plan": file, "paths": plan["after"].as_object().map(|m| m.keys().collect::<Vec<_>>()),
                "claimAdded": [], "rrData": data, "rrDigest": intent["digest"],
            }),
        )?;
        cut(&format!("intent {}", self.step));
        Ok(())
    }

    fn save_done(&mut self, done: Value) -> Result<()> {
        cut(&self.step);
        self.run.record_done(&self.step, self.round, done)
    }
}

fn source_matches(event: &Value, n: u32, step: &str, seq: u64, digest: &str) -> bool {
    event["kind"] == "done"
        && event["step"] == step
        && event["seq"] == seq
        && event["round"] == n
        && event["result"]["planDigest"] == digest
}

impl Run {
    pub(super) fn rr_apply(
        &mut self,
        n: u32,
        input: &RrInput<'_>,
        plan: &RepairPlan,
    ) -> Step<Value> {
        let step = rr_apply_step(n);
        self.step = step.clone();
        let digest = rr_plan_digest(plan);
        let source_valid =
            self.journal.events().iter().any(|event| {
                source_matches(event, n, input.source_step, input.source_seq, &digest)
            });
        let has_done = self
            .journal
            .events()
            .iter()
            .any(|event| event["kind"] == "done" && event["step"] == step);
        let current: BTreeSet<_> = self.claimed.iter().cloned().collect();
        let expected: BTreeSet<_> = input.claimed.keys().cloned().collect();
        let valid = source_valid
            && (has_done
                || (current == expected
                    && self.args.repo_norm == input.repo_norm
                    && plan
                        .writes
                        .iter()
                        .all(|write| !protected_before_exceptions(&self.args, &write.path))));
        if !valid {
            self.keep_claim = true;
            self.out
                .insert("stoppedAt".into(), json!(format!("recovery at {step}")));
            self.out.insert(
                "infra".into(),
                json!("repair source or current scope could not be verified"),
            );
            self.out.insert(
                "next".into(),
                json!("Inspect the saved repair evidence and resume with the claim open."),
            );
            return Err(Halt);
        }
        let git = Git::new(&self.git.root);
        let result = rr_apply_effect(
            &git,
            n,
            input,
            plan,
            &mut RunLog {
                run: self,
                step: step.clone(),
                round: n,
                repo_norm: input.repo_norm.to_string(),
                claimed: expected,
                writes: plan.writes.iter().map(|write| write.path.clone()).collect(),
            },
        );
        let receipt = match result {
            Ok(receipt) => receipt,
            Err(err) => {
                self.keep_claim = true;
                self.out
                    .insert("stoppedAt".into(), json!(format!("recovery at {step}")));
                self.out.insert("infra".into(), json!(err.0));
                self.out.insert(
                    "next".into(),
                    json!("Inspect the saved repair evidence and resume with the claim open."),
                );
                return Err(Halt);
            }
        };
        self.replay_apply(&step, &receipt)?;
        self.set_changed();
        Ok(receipt)
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn source_must_belong_to_the_requested_round() {
        let event = json!({
            "kind": "done", "step": "decision", "seq": 17, "round": 2,
            "result": { "planDigest": "same-plan" }
        });
        assert!(source_matches(&event, 2, "decision", 17, "same-plan"));
        assert!(!source_matches(&event, 3, "decision", 17, "same-plan"));
    }
}
