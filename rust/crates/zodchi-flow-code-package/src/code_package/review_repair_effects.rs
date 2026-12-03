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
    fn postimage_tree(
        &mut self,
        _git: &Git,
        _input: &RrInput<'_>,
        _plan: &patch::Plan,
    ) -> Result<Option<String>> {
        Ok(None)
    }
}

pub(super) fn full_id(git: &Git, id: &str, kind: &str) -> Result<()> {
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
pub(super) fn tree_entry(
    git: &Git,
    tree: &str,
    path: &str,
) -> Result<Option<(String, String, String)>> {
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
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.file_type().is_symlink()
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

pub(super) fn check_boundary(
    git: &Git,
    input: &RrInput<'_>,
    plan: &patch::Plan,
) -> Result<(bool, bool)> {
    if git.rev("HEAD")? != input.parent {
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
                Some(id)
            }
            _ => return fail("unsafe claimed tree path"),
        };
        #[cfg(unix)]
        let (before_mode, after_mode) = match live.as_ref().and_then(|(_, bits)| *bits) {
            Some(bits) => {
                let pinned_exec =
                    tree_entry(git, input.tree, path)?.is_some_and(|entry| entry.0 == "100755");
                let pre = (bits & 0o100 != 0) == pinned_exec
                    && plan
                        .modes
                        .get(path)
                        .is_none_or(|mode| bits == (*mode & 0o7777));
                let post = if let Some(mode) = plan.modes.get(path) {
                    let mode = mode & 0o7777;
                    let expected = if plan.exec.contains(path) {
                        if mode & 0o100 == 0 {
                            mode | 0o111
                        } else {
                            mode
                        }
                    } else if mode & 0o100 != 0 {
                        mode & !0o111
                    } else {
                        mode
                    };
                    bits == expected
                } else {
                    (bits & 0o100 != 0) == plan.exec.contains(path)
                };
                (pre, post)
            }
            None => (true, true),
        };
        #[cfg(not(unix))]
        let (before_mode, after_mode) = (true, true);
        if let Some(expected_after) = plan.after.get(path) {
            before &= actual == pinned && before_mode;
            after &= &actual == expected_after && after_mode;
        } else if actual != pinned || !before_mode {
            return fail("claimed worktree path changed");
        }
    }
    Ok((before, after))
}

pub(super) fn replace_files(git: &Git, plan: &patch::Plan) -> Result<()> {
    use std::io::Write;
    for (path, bytes) in &plan.writes {
        if unchanged_effect(plan, path) {
            continue;
        }
        let destination = git.root.join(path);
        let Some(bytes) = bytes.as_ref() else {
            if destination.exists() {
                fs::remove_file(&destination)?;
            }
            continue;
        };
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
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = plan
                    .modes
                    .get(path)
                    .copied()
                    .unwrap_or(file.metadata()?.permissions().mode());
                let mode = if plan.exec.contains(path) {
                    if mode & 0o100 == 0 {
                        mode | 0o111
                    } else {
                        mode
                    }
                } else if mode & 0o100 != 0 {
                    mode & !0o111
                } else {
                    mode
                };
                file.set_permissions(fs::Permissions::from_mode(mode))?;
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

pub(super) fn sync_postimages(git: &Git, plan: &patch::Plan) -> Result<()> {
    for path in plan.writes.keys() {
        if unchanged_effect(plan, path) {
            continue;
        }
        let destination = git.root.join(path);
        if plan.after.get(path).is_some_and(Option::is_some) {
            #[cfg(windows)]
            fs::OpenOptions::new()
                .write(true)
                .open(&destination)?
                .sync_all()?;
            #[cfg(not(windows))]
            fs::File::open(&destination)?.sync_all()?;
        }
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

fn unchanged_effect(plan: &patch::Plan, path: &str) -> bool {
    plan.before.get(path) == plan.after.get(path) && {
        #[cfg(unix)]
        {
            plan.modes
                .get(path)
                .is_none_or(|mode| (mode & 0o100 != 0) == plan.exec.iter().any(|item| item == path))
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
}

fn validate_postimage_tree(
    git: &Git,
    input: &RrInput<'_>,
    plan: &patch::Plan,
    tree: &str,
) -> Result<()> {
    full_id(git, tree, "tree")?;
    let mut changed = BTreeSet::new();
    for (path, after) in &plan.after {
        let expected = after
            .as_ref()
            .ok_or_else(|| GatewayError("repair deletion is unsupported".into()))?;
        let mode = if plan.exec.contains(path) {
            "100755"
        } else {
            "100644"
        };
        if tree_entry(git, tree, path)?
            != Some((mode.to_string(), "blob".to_string(), expected.clone()))
        {
            return fail("repair postimage tree differs from the plan");
        }
        if plan.before.get(path) != Some(after) {
            changed.insert(path.clone());
        }
    }
    let actual: BTreeSet<_> = git
        .changes(input.tree, tree)?
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    if actual != changed {
        return fail("repair postimage tree contains unexpected changes");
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
    let mut receipt = json!({ "paths": plan.after.keys().collect::<Vec<_>>(), "exec": plan.exec,
        "claimAdded": [], "source": source, "tree": input.tree, "intentDigest": intent["digest"] });
    if let Some(done) = saved.done {
        let mut legacy = done.clone();
        let postimage = legacy
            .as_object_mut()
            .and_then(|fields| fields.remove("postimageTree"));
        if legacy != receipt {
            return fail("repair receipt differs from intent");
        }
        if let Some(tree) = postimage {
            let tree = tree
                .as_str()
                .ok_or_else(|| GatewayError("invalid repair postimage tree".into()))?;
            validate_postimage_tree(git, input, &plan, tree)?;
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
    if let Some(tree) = log.postimage_tree(git, input, &plan)? {
        validate_postimage_tree(git, input, &plan, &tree)?;
        receipt["postimageTree"] = json!(tree);
    }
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
pub(super) fn protected_before_exceptions(args: &Args, path: &str) -> bool {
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

pub(super) fn rr_record_reviewer_intent(
    journal: &mut Journal,
    step: &str,
    round: u32,
    attempt: u32,
    intent: Value,
) -> Result<()> {
    let mut data = intent["data"].clone();
    let plan = data["plan"].clone();
    data["plan"] = Value::Null;
    let file = format!("plans/{}.json", gateway::slug(step));
    journal.write_value(&file, &plan)?;
    journal.append(json!({
        "kind": "intent", "step": step, "round": round, "attempt": attempt,
        "effect": "apply patch", "digest": sha256_hex(plan.to_string()),
        "plan": file, "paths": plan["after"].as_object().map(|m| m.keys().collect::<Vec<_>>()),
        "claimAdded": [], "rrData": data, "rrDigest": intent["digest"],
    }))
}

pub(super) fn rr_read_reviewer_intent(
    journal: &Journal,
    step: &str,
    event: &Value,
) -> Result<Value> {
    if event["effect"] != "apply patch" {
        return fail("unexpected repair effect");
    }
    let name = event["plan"]
        .as_str()
        .ok_or_else(|| GatewayError("missing plan name".into()))?;
    if name != format!("plans/{}.json", gateway::slug(step)) {
        return fail("unexpected plan name");
    }
    let raw = journal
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
    Ok(json!({ "digest": event["rrDigest"], "data": data }))
}

impl RrApplyLog for RunLog<'_> {
    fn postimage_tree(
        &mut self,
        git: &Git,
        input: &RrInput<'_>,
        plan: &patch::Plan,
    ) -> Result<Option<String>> {
        let paths: Vec<String> = plan.writes.keys().cloned().collect();
        let scratch = self.run.journal.file("tmp");
        super::review_repair_checks::rr_candidate_tree(
            git,
            input.parent,
            input.tree,
            &paths,
            &plan.exec,
            &scratch,
        )
        .map(Some)
    }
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
            Some(rr_read_reviewer_intent(
                &self.run.journal,
                &self.step,
                event,
            )?)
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
        let attempt = self.run.attempt(&self.step);
        rr_record_reviewer_intent(
            &mut self.run.journal,
            &self.step,
            self.round,
            attempt,
            intent,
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
        if let Some(tree) = receipt.get("postimageTree").and_then(Value::as_str) {
            let validated = super::review_repair_episode::rr_reviewer_applied(
                &self.git,
                &self.journal,
                n,
                input,
                tree,
            );
            if let Err(error) = validated {
                self.keep_claim = true;
                self.out
                    .insert("stoppedAt".into(), json!(format!("recovery at {step}")));
                self.out.insert("infra".into(), json!(error.0));
                return Err(Halt);
            }
        }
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
