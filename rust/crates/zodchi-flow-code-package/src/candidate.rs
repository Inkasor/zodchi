//! A private checkout for a package and an explicit, recoverable application of its reviewed commit.

use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};
use zodchi_core::{
    config::Config,
    util::{fail, read_stored, sha256_hex, write_json_atomic, GatewayError, Result},
};
use zodchi_flow_engine::{
    agent,
    boundary::{cut, Exit},
    checks, claims, cleanup,
    git::Git,
    journal::{candidate_applied, Journal},
    package_source::Source,
    patch::{self, Plan},
};

pub const BRANCH: &str = "refs/heads/flow-candidate";

/// Pin the state of the retained writer export, including the bytes of dirty
/// files and its Git baseline. A resume must inspect the same proposal.
pub(crate) fn writer_state(root: &Path, claimed: &[String]) -> Result<(Vec<String>, String)> {
    let git = Git::new(root);
    Git::with_preview(|| {
        let paths = git.dirty()?;
        let snapshot = agent::workspace_snapshot(root, claimed)?;
        let head = git.rev("HEAD")?;
        let modes = git.run(&["diff", "HEAD", "--summary", "--no-renames"])?;
        let digest = sha256_hex(
            json!({
                "head": head, "paths": paths, "snapshot": snapshot, "summary": modes,
            })
            .to_string(),
        );
        Ok((paths, digest))
    })
}

/// Read the same open claims used by admission. Display the run only if the
/// claim supplies one. The claim extension still checks again under its lock.
pub(crate) fn foreign_claims(
    dir: &Path,
    label: &str,
    id: &str,
    keys: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut conflicts = Vec::new();
    let mut owners = Vec::new();
    if keys.is_empty() {
        return (conflicts, owners);
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return (conflicts, owners);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(claim) = read_stored(&path) else {
            continue;
        };
        if claim["status"] != "open" || claim["run"] == id || claim["label"] == label {
            continue;
        }
        let owner = claim["run"].as_str().filter(|run| !run.is_empty());
        let name = claim["label"].as_str().unwrap_or("Unnamed package");
        for key in keys.iter().filter(|key| {
            claim["files"]
                .as_array()
                .is_some_and(|files| files.iter().any(|file| file.as_str() == Some(key.as_str())))
        }) {
            if let Some(run) = owner {
                owners.push(run.to_owned());
                conflicts.push(format!("{name} (run {run}): {key}"));
            } else {
                conflicts.push(format!("{name}: {key}"));
            }
        }
    }
    conflicts.sort_unstable();
    owners.sort_unstable();
    owners.dedup();
    (conflicts, owners)
}

fn snapshot_config(output: &str) -> BTreeMap<&str, &str> {
    let mut values = BTreeMap::new();
    for entry in output.split('\0').filter(|entry| !entry.is_empty()) {
        let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
        values.insert(key, value.trim());
    }
    values
}

#[cfg(test)]
mod snapshot_config_tests {
    use super::snapshot_config;

    #[test]
    fn last_value_wins_and_empty_values_remain_present() {
        let values = snapshot_config(
            "user.name\n first \0core.eol\0user.name\n last\nline \0core.autocrlf\nfalse\0",
        );
        assert_eq!(values.get("user.name"), Some(&"last\nline"));
        assert_eq!(values.get("core.eol"), Some(&""));
        assert_eq!(values.get("core.autocrlf"), Some(&"false"));
        assert_eq!(values.get("user.email"), None);
    }
}

pub(crate) fn latest(project: &Git, id: &str) -> Result<Option<Value>> {
    let prefix = format!("refs/zodchi/candidates/{id}/");
    let refs = project.run(&["for-each-ref", "--format=%(refname)", &prefix])?;
    let Some((round, reference)) = refs
        .lines()
        .filter_map(|reference| {
            Some((
                reference.strip_prefix(&prefix)?.parse::<u32>().ok()?,
                reference,
            ))
        })
        .max_by_key(|(round, _)| *round)
    else {
        return Ok(None);
    };
    let commit = project.rev(reference)?;
    let tree = project.rev(&format!("{commit}^{{tree}}"))?;
    Ok(Some(
        json!({ "commit": commit, "tree": tree, "ref": reference, "round": round }),
    ))
}

pub fn prepare(project: &Git, stage: &Git, base: &str) -> Result<()> {
    if stage.root.exists() {
        let top = stage.run(&["rev-parse", "--show-toplevel"])?;
        if fs::canonicalize(top.trim())? != fs::canonicalize(&stage.root)? {
            return fail("The saved private checkout is not its own Git root.");
        }
        return Ok(());
    }
    let tmp = stage
        .root
        .with_extension(format!("prepare-{:08x}", rand::random::<u32>()));
    fs::create_dir_all(tmp.parent().expect("private checkout parent"))?;
    fs::create_dir(&tmp)?;
    let create = || -> Result<()> {
        let snapshot = project.init_snapshot(&tmp)?;
        project.prepare_snapshot_attributes(&snapshot, base)?;
        let config = project
            .run(&["config", "--null", "--get-regexp", r"^user\.(name|email)$"])
            .unwrap_or_default();
        let config = snapshot_config(&config);
        for (key, fallback) in [("user.name", "Zodchi"), ("user.email", "flow@localhost")] {
            let value = config.get(key).copied().unwrap_or_default();
            snapshot.run(&[
                "config",
                key,
                if value.trim().is_empty() {
                    fallback
                } else {
                    value.trim()
                },
            ])?;
        }
        snapshot.run(&["config", "commit.gpgsign", "false"])?;
        snapshot.run(&["symbolic-ref", "HEAD", BRANCH])?;
        snapshot.run_env(
            &[
                "reset",
                "--hard",
                "--quiet",
                "--no-recurse-submodules",
                base,
            ],
            &[("GIT_ATTR_NOSYSTEM", "1".into())],
            None,
        )?;
        project.finish_snapshot_attributes(&snapshot)?;
        fs::rename(&tmp, &stage.root)?;
        Ok(())
    };
    let result = create();
    if result.is_err() {
        checks::remove(&tmp);
    }
    result
}

/// Hold the exact, cumulative commit reviewed by Sol under a private ref in the target repository.
pub fn pin(
    project: &Git,
    stage: &Git,
    id: &str,
    round: u32,
    base: &str,
    tree: &str,
    label: &str,
) -> Result<Value> {
    let reference = format!("refs/zodchi/candidates/{id}/{round}");
    let commit = match project.rev(&reference) {
        Ok(existing) => existing,
        Err(_) => {
            let commit = if project.rev(&format!("{base}^{{tree}}"))? == tree {
                base.to_string()
            } else {
                stage
                    .run(&["commit-tree", tree, "-p", base, "-m", label])?
                    .trim()
                    .to_string()
            };
            stage.run(&["update-ref", &reference, &commit])?;
            project.run(&[
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-recurse-submodules",
                "--",
                stage
                    .root
                    .to_str()
                    .ok_or_else(|| GatewayError("Invalid private checkout path.".into()))?,
                &format!("{reference}:{reference}"),
            ])?;
            commit
        }
    };
    if project.rev(&reference)? != commit
        || project.rev(&format!("{commit}^{{tree}}"))? != tree
        || (commit != base && project.rev(&format!("{commit}^1"))? != base)
    {
        return fail(format!(
            "Candidate ref {reference} does not identify the checked tree and base."
        ));
    }
    Ok(json!({ "commit": commit, "tree": tree, "ref": reference, "round": round }))
}

pub fn apply(id: &str) -> Result<Exit> {
    match apply_approved(id) {
        Ok(result) => Ok(Exit { code: 0, result }),
        Err(error) => Ok(Exit {
            code: 2,
            result: json!({ "runId": id, "status": "blocked", "reason": error.0 }),
        }),
    }
}

// Only accept the batch when every answer matches. Otherwise replay the original
// lookups in order, including their short-circuiting and error messages.
pub(crate) fn retained_candidate_matches(
    git: &Git,
    reference: &str,
    commit: &str,
    tree: &str,
    base: &str,
) -> Result<bool> {
    let plain_ref = reference
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b"/._-".contains(&c));
    let full_oid = matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    if plain_ref && full_oid {
        let tree_rev = format!("{commit}^{{tree}}");
        let parent_rev = format!("{commit}^1");
        let mut args = vec![
            "rev-parse",
            "--revs-only",
            "--end-of-options",
            reference,
            tree_rev.as_str(),
        ];
        let mut expected = vec![commit, tree];
        if commit != base {
            args.push(&parent_rev);
            expected.push(base);
        }
        if git
            .run(&args)
            .is_ok_and(|output| output.lines().eq(expected.iter().copied()))
        {
            return Ok(true);
        }
    }
    Ok(git.rev(reference)? == commit
        && git.rev(&format!("{commit}^{{tree}}"))? == tree
        && (commit == base || git.rev(&format!("{commit}^1"))? == base))
}

/// Resolve the reviewed candidate and repeat the same range and retained-ref checks
/// before any operation uses it.
pub(crate) struct ApprovedCandidate {
    pub(crate) base: String,
    pub(crate) commit: String,
    pub(crate) tree: String,
    pub(crate) paths: Vec<String>,
}

pub(crate) fn approved_candidate(
    source: &Source,
    git: &Git,
    id: &str,
) -> Result<ApprovedCandidate> {
    if !source.args.isolated || source.result["approved"] != true {
        return fail("Only an approved isolated package can be applied.");
    }
    let base = source.base()?;
    let candidate = &source.result["candidate"];
    let commit = text(candidate, "commit")?;
    let tree = text(candidate, "tree")?;
    let reference = text(candidate, "ref")?;
    let paths: Vec<_> = git
        .changes(base, commit)?
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    source.check_range(git, commit, &paths)?;
    if !reference.starts_with(&format!("refs/zodchi/candidates/{id}/"))
        || !retained_candidate_matches(git, reference, commit, tree, base)?
    {
        return fail("The retained candidate differs from the approved commit, tree or base.");
    }
    Ok(ApprovedCandidate {
        base: base.into(),
        commit: commit.into(),
        tree: tree.into(),
        paths,
    })
}

fn apply_approved(id: &str) -> Result<Value> {
    let home = Config::new(None)?.home;
    let (mut journal, run) = Journal::open(&home, id)?;
    let _run_lock = journal.lock()?;
    journal.load()?;
    if let Some(result) = candidate_applied(journal.events()) {
        return Ok(result);
    }
    let repo = Path::new(text(&run, "repo")?);
    let mut source = Source::load(&home, repo, id)?;
    if !source.args.isolated || source.result["approved"] != true {
        return fail("Only an approved isolated package can be applied.");
    }
    source.args.allow_owner_check_changes(journal.events());
    let branch = text(&run, "branch")?;
    let git = Git::new(repo);
    let approved = approved_candidate(&source, &git, id)?;
    let base = approved.base.as_str();
    let commit = approved.commit.as_str();
    let tree = approved.tree.as_str();
    let paths = approved.paths;
    let claims_dir = claims::claims_dir(&source.args.repo_norm);
    let applications = claims_dir.join("applications");
    fs::create_dir_all(&applications)?;
    let _checkout_lock = Journal::lock_directory(applications.join("lock"))?;
    let pending = applications.join("pending.json");
    if let Some(other) = read_stored(&pending)
        .and_then(|p| p["runId"].as_str().map(String::from))
        .filter(|s| s != id)
    {
        let (other_journal, _) = Journal::open(&home, &other)?;
        if candidate_applied(&other_journal.snapshot()?).is_none() {
            return fail(format!("Application of run {other} was interrupted. Resolve it before applying another candidate."));
        }
    }
    let tip = branch_tip(&git, branch)?;
    let intent = journal
        .events()
        .iter()
        .find(|e| e["kind"] == "application intent")
        .cloned();
    let target = if let Some(intent) = &intent {
        // An older application intent always uses the original candidate on its base.
        Application {
            parent: intent["parent"].as_str().unwrap_or(base).to_owned(),
            commit: intent["commit"].as_str().unwrap_or(commit).to_owned(),
            tree: intent["tree"].as_str().unwrap_or(tree).to_owned(),
        }
    } else if tip == base || tip == commit {
        Application {
            parent: base.to_owned(),
            commit: commit.to_owned(),
            tree: tree.to_owned(),
        }
    } else {
        moved_application(
            &git,
            &source.args.repo_norm,
            base,
            &tip,
            commit,
            tree,
            &paths,
            &journal.file("tmp"),
        )?
    };
    let Application {
        parent,
        commit: landed,
        tree: landed_tree,
    } = target;
    if tip != parent && tip != landed {
        return fail(format!(
            "The target branch moved from {parent} to {tip} during an interrupted application. The planned commit is {landed}."
        ));
    }
    if tip == parent && landed != parent {
        let keys: Vec<_> = source.files.iter().map(|p| p.to_lowercase()).collect();
        let plan = if let Some(intent) = &intent {
            if !claims::holds(&claims_dir, &source.args.label, id, &keys) {
                return fail("The interrupted application no longer holds its file claim.");
            }
            journal
                .read_value("plans/application.json")
                .and_then(|v| Plan::from_json(&v))
                .filter(|p| {
                    sha256_hex(p.to_json().to_string()) == intent["digest"].as_str().unwrap_or("")
                })
                .ok_or_else(|| {
                    GatewayError("The interrupted application has no intact plan.".into())
                })?
        } else {
            let scratch = checks::temp_dir(id, "application")?;
            let plan =
                plan_application(&git, &parent, &landed, &paths, &scratch).and_then(|plan| {
                    preflight_application(&git, &parent, &landed_tree, &paths, &plan, &scratch)?;
                    Ok(plan)
                });
            checks::remove(&scratch);
            let plan = plan?;
            let conflicts = claims::open(
                &claims_dir,
                &source.args.label,
                id,
                &keys,
                &source.args.brief,
                &parent,
            )?;
            if !conflicts.is_empty() {
                return fail(format!(
                    "Application claim conflict: {}",
                    conflicts.join("; ")
                ));
            }
            // A package from an older release may be creating its first shared receipt now.
            cleanup::note_package_home(&home, id);
            journal.write_value("plans/application.json", &plan.to_json())?;
            write_json_atomic(&pending, &json!({ "runId": id }))?;
            journal.append(json!({
                "kind": "application intent", "step": "apply candidate", "digest": sha256_hex(plan.to_json().to_string()),
                "parent": parent, "commit": landed, "tree": landed_tree,
            }))?;
            plan
        };
        index_transition(&git, &parent, &landed, &paths, intent.is_some())?;
        if branch_tip(&git, branch)? != parent {
            return fail("The target branch moved before candidate files were written.");
        }
        match patch::reconcile(&git, &plan)? {
            "applied" => {},
            "partial" => patch::apply_recoverable(&git, &plan)?,
            _ => return fail("A path of the application differs from both the original and approved states. Inspect the saved plan before resuming."),
        }
        cut("candidate files");
        let verified = git.candidate_tree(&parent, &paths, &plan.exec, &journal.file("tmp"))?;
        if verified != landed_tree {
            return fail("The applied files do not reproduce the approved tree. The branch was not advanced.");
        }
        if branch_tip(&git, branch)? != parent {
            return fail("The target branch moved before updating the index.");
        }
        let to_reset = index_transition(&git, &parent, &landed, &paths, intent.is_some())?;
        git.reset_index_paths(&landed, &to_reset)?;
        cut("candidate index");
        if branch_tip(&git, branch)? != parent {
            return fail("The target branch moved before publishing the approved commit.");
        }
        git.run(&[
            "update-ref",
            "-m",
            "zodchi: apply approved candidate",
            branch,
            &landed,
            &parent,
        ])?;
        cut("candidate branch");
    }
    if journal
        .events()
        .iter()
        .any(|e| e["kind"] == "application intent")
        && !claims::close(&claims_dir, &source.args.label, id, "done")?
    {
        return fail("The commit landed, but the application claim could not be closed.");
    }
    let mut result = json!({ "runId": id, "status": "applied", "branch": branch, "commit": landed, "tree": landed_tree });
    if landed != commit {
        result["candidateCommit"] = json!(commit);
    }
    journal.append(
        json!({ "kind": "application finished", "step": "apply candidate", "result": result }),
    )?;
    Ok(result)
}

pub(crate) struct Application {
    pub(crate) parent: String,
    pub(crate) commit: String,
    pub(crate) tree: String,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn moved_application(
    git: &Git,
    repo: &str,
    base: &str,
    tip: &str,
    commit: &str,
    tree: &str,
    paths: &[String],
    scratch: &Path,
) -> Result<Application> {
    let folded = |path: &str| claims::fold(repo, path);
    let changed: Vec<_> = git
        .changes(base, tip)?
        .into_iter()
        .map(|(_, path)| folded(&path))
        .collect();
    let within = |path: &str, prefix: &str| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
    };
    let overlapping: Vec<_> = paths
        .iter()
        .filter(|path| {
            let path = folded(path);
            changed
                .iter()
                .any(|other| *other == path || within(&path, other) || within(other, &path))
        })
        .cloned()
        .collect();
    if !overlapping.is_empty() {
        return fail(format!(
            "The target branch moved from {base} to {tip}. Overlapping files: {}.",
            overlapping.join(", ")
        ));
    }
    let (commit, tree) = if paths.is_empty() {
        (tip.to_owned(), git.rev(&format!("{tip}^{{tree}}"))?)
    } else {
        let combined = git.overlay_tree(tip, commit, paths, scratch)?;
        let rewritten = git.copy_commit(commit, base, tree, tip, &combined)?;
        (rewritten, combined)
    };
    Ok(Application {
        parent: tip.to_owned(),
        commit,
        tree,
    })
}

fn text<'a>(record: &'a Value, field: &str) -> Result<&'a str> {
    record[field]
        .as_str()
        .ok_or_else(|| GatewayError(format!("The candidate record is missing {field}.")))
}

fn branch_tip(git: &Git, branch: &str) -> Result<String> {
    if git.branch()?.as_deref() != Some(branch) {
        return fail(format!(
            "Check out {branch} before applying this candidate."
        ));
    }
    git.rev(branch)
}

fn index_transition(
    git: &Git,
    base: &str,
    commit: &str,
    paths: &[String],
    recovering: bool,
) -> Result<Vec<String>> {
    let from_base = git.staged_paths(base, paths)?;
    let from_candidate = git.staged_paths(commit, paths)?;
    let conflicts: Vec<_> = from_base
        .iter()
        .filter(|p| from_candidate.contains(p) || !recovering)
        .collect();
    if !conflicts.is_empty() {
        return fail(format!("Staged work in application paths: {conflicts:?}"));
    }
    Ok(from_candidate)
}

fn plan_application(
    git: &Git,
    base: &str,
    commit: &str,
    paths: &[String],
    scratch: &Path,
) -> Result<Plan> {
    let dirty = Git::with_preview(|| git.dirty())?;
    let mut present = vec![];
    for path in paths {
        if patch::claimed_as(&dirty, path).is_some() || !patch::no_links(&git.root, path) {
            return fail(format!("Application would overwrite local work at {path}."));
        }
        for revision in [base, commit] {
            if let Some((mode, kind, _)) = git.entry_at(revision, path)? {
                if kind != "blob" || !matches!(mode.as_str(), "100644" | "100755") {
                    return fail(format!("Application requires a regular file at {path}."));
                }
                if revision == commit {
                    present.push(path.clone());
                }
            }
        }
        if !git.exists_at(base, path)? && fs::symlink_metadata(git.root.join(path)).is_ok() {
            return fail(format!("An untracked path already exists at {path}."));
        }
    }
    let export = scratch.join("files");
    git.export_paths(commit, &export, scratch, Some(&present))?;
    let mut plan = Plan {
        writes: BTreeMap::new(),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
        exec: vec![],
        modes: BTreeMap::new(),
    };
    for path in paths {
        let bytes = present
            .contains(path)
            .then(|| fs::read(export.join(path)))
            .transpose()?;
        let executable = git
            .entry_at(commit, path)?
            .is_some_and(|(mode, _, _)| mode == "100755");
        if executable {
            plan.exec.push(path.clone());
        }
        #[cfg(unix)]
        if bytes.is_some() {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(git.root.join(path))
                .map(|m| m.permissions().mode() & 0o7777)
                .unwrap_or(if executable { 0o755 } else { 0o644 });
            plan.modes.insert(
                path.clone(),
                if executable {
                    mode | 0o100
                } else {
                    mode & !0o111
                },
            );
        }
        plan.before.insert(path.clone(), git.blob_of_file(path)?);
        plan.after.insert(
            path.clone(),
            bytes.as_ref().map(|b| git.blob_of(b)).transpose()?,
        );
        plan.writes.insert(path.clone(), bytes);
    }
    if let Some(path) = Git::with_preview(|| git.dirty())?
        .iter()
        .find(|p| patch::claimed_as(paths, p).is_some())
    {
        return fail(format!("Application would overwrite local work at {path}."));
    }
    Ok(plan)
}

// Run the same clean conversions as the live checkout against the planned bytes,
// using a private worktree and index before recording an intent or writing files.
fn preflight_application(
    git: &Git,
    parent: &str,
    expected: &str,
    paths: &[String],
    plan: &Plan,
    scratch: &Path,
) -> Result<()> {
    git.validate_attributes_sources()?;
    let worktree = scratch.join("preflight");
    fs::create_dir_all(&worktree)?;
    let git_dir = git.run_env(&["rev-parse", "--absolute-git-dir"], &[], None)?;
    let index = scratch.join("preflight-index");
    let env = [
        ("GIT_DIR", std::ffi::OsString::from(git_dir.trim())),
        ("GIT_WORK_TREE", worktree.clone().into_os_string()),
        ("GIT_INDEX_FILE", index.into_os_string()),
    ];
    let trial = Git::new(&worktree);
    trial.run_env(&["read-tree", parent], &env, None)?;
    // Git reads attributes from the worktree first, then the index. Copy only
    // ancestor attribute files, preserving absent files as index fallbacks.
    for path in paths {
        let mut dir = Path::new(path).parent();
        while let Some(ancestor) = dir {
            // Do not traverse a linked directory while looking for attributes.
            let mut component = git.root.clone();
            for part in ancestor.components() {
                component.push(part);
                match fs::symlink_metadata(&component) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return fail(format!(
                            "Cannot preflight attributes through linked directory {}.",
                            component.display()
                        ))
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    Err(e) => return Err(e.into()),
                }
            }
            let attr = ancestor.join(".gitattributes");
            let source = git.root.join(&attr);
            match fs::symlink_metadata(&source) {
                Ok(meta) if meta.is_file() => {
                    let dest = worktree.join(&attr);
                    fs::create_dir_all(dest.parent().unwrap())?;
                    fs::copy(source, dest)?;
                }
                Ok(meta) if meta.file_type().is_symlink() => {}
                Ok(_) => {
                    return fail(format!(
                        "Cannot preflight non-regular attributes file {}.",
                        source.display()
                    ))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            dir = ancestor.parent();
        }
    }
    for (path, bytes) in &plan.writes {
        let dest = worktree.join(path);
        if let Some(bytes) = bytes {
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(dest, bytes)?;
        } else if dest.exists() {
            fs::remove_file(dest)?;
        }
    }
    let mut add = vec!["add", "-A", "-f", "--"];
    for path in paths {
        if worktree.join(path).exists() || git.exists_at(parent, path)? {
            add.push(path);
        }
    }
    if add.len() > 4 {
        // Match the effective live configuration, including user-global rules.
        // Anchor relative paths to the live worktree unless the plan replaces
        // that source, in which case Git must see its planned trial contents.
        let out = git.output(
            &[
                "config",
                "--includes",
                "--path",
                "--get",
                "core.attributesFile",
            ],
            &[],
            None,
        )?;
        match out.status.code() {
            Some(0) => {
                let value = String::from_utf8_lossy(&out.stdout)
                    .trim_end_matches(['\r', '\n'])
                    .to_owned();
                let root = git.run(&["rev-parse", "--show-toplevel"])?;
                let root = Path::new(root.trim());
                let path = Path::new(&value);
                let raw = if path.is_absolute() {
                    path.to_path_buf()
                } else {
                    root.join(path)
                };
                let live = if path.is_absolute() {
                    raw.clone()
                } else {
                    let mut normalized = std::path::PathBuf::new();
                    for part in raw.components() {
                        match part {
                            std::path::Component::ParentDir => {
                                normalized.pop();
                            }
                            std::path::Component::CurDir => {}
                            _ => normalized.push(part.as_os_str()),
                        }
                    }
                    normalized
                };
                Git::validate_attributes_path(&raw)?;
                Git::validate_attributes_path(&live)?;
                let ignore_case =
                    git.output(&["config", "--bool", "--get", "core.ignorecase"], &[], None)?;
                let ignore_case = cfg!(windows)
                    || (ignore_case.status.success()
                        && String::from_utf8_lossy(&ignore_case.stdout).trim() == "true");
                let source = plan
                    .writes
                    .keys()
                    .find(|p| {
                        let planned = root.join(p);
                        planned == live
                            || (ignore_case
                                && planned.to_string_lossy().replace('\\', "/").to_lowercase()
                                    == live.to_string_lossy().replace('\\', "/").to_lowercase())
                            || (path.is_absolute()
                                && resolved_destination(&live)
                                    .zip(resolved_destination(&planned))
                                    .is_some_and(|(a, b)| {
                                        a == b
                                            || (ignore_case
                                                && a.to_string_lossy()
                                                    .replace('\\', "/")
                                                    .to_lowercase()
                                                    == b.to_string_lossy()
                                                        .replace('\\', "/")
                                                        .to_lowercase())
                                    }))
                    })
                    .map(|p| worktree.join(p))
                    .unwrap_or(live);
                let attributes = format!("core.attributesFile={}", source.display());
                let mut configured = vec!["-c", attributes.as_str()];
                configured.extend(add);
                trial.run_env(&configured, &env, None)?;
            }
            Some(1) => {
                let mut configured = vec!["-c", "core.attributesFile=/dev/null"];
                configured.extend(add);
                trial.run_env(&configured, &env, None)?;
            }
            _ => {
                return fail(format!(
                    "cannot read effective Git configuration core.attributesFile: {}",
                    String::from_utf8_lossy(&out.stderr)
                ))
            }
        }
    }
    let mut chmod = vec!["update-index", "--chmod=+x", "--"];
    chmod.extend(plan.exec.iter().map(String::as_str));
    if chmod.len() > 3 {
        trial.run_env(&chmod, &env, None)?;
    }
    if trial.run_env(&["write-tree"], &env, None)?.trim() != expected {
        return fail("The planned files cannot reproduce the approved tree under the live checkout's Git conversion rules. No application intent was recorded and no files were written.");
    }
    Ok(())
}

// Resolve the existing ancestor before appending missing normal components.
// This preserves the filesystem's handling of `..` and links, while allowing
// a planned write to create both its parent directories and its leaf.
// On Unix an absolute `core.attributesFile` path through a missing directory
// followed by `..` cannot be matched to its trial copy. This limit is accepted
// because it requires the same patch to create the directory and write the attributes file.
fn resolved_destination(path: &Path) -> Option<std::path::PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Some(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Some(resolved_destination(path.parent()?)?.join(path.file_name()?))
        }
        Err(_) => None,
    }
}

#[cfg(test)]
mod application_preflight_tests {
    use super::*;

    #[test]
    fn preflight_ignores_default_user_attributes() {
        const CHILD: &str = "ZODCHI_PREFLIGHT_DEFAULT_ATTRIBUTES_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("preflight-default-{:08x}", rand::random::<u32>()));
            fs::create_dir_all(root.join("xdg/git")).unwrap();
            fs::write(root.join("xdg/git/attributes"), "*.txt text\n").unwrap();
            fs::write(root.join("global"), "").unwrap();
            for backend in ["program", "gix", "both"] {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "candidate::application_preflight_tests::preflight_ignores_default_user_attributes"])
                    .env(CHILD, root.join(backend)).env("XDG_CONFIG_HOME", root.join("xdg"))
                    .env("GIT_CONFIG_GLOBAL", root.join("global")).env("GIT_CONFIG_NOSYSTEM", "1")
                    .env("ZODCHI_GIT_BACKEND", backend).status().unwrap();
                assert!(status.success(), "backend {backend}");
            }
            let _ = fs::remove_dir_all(root);
            return;
        }
        let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        fs::write(repo.join("new.txt"), b"one\r\ntwo\r\n").unwrap();
        assert!(git
            .run(&["check-attr", "text", "--", "new.txt"])
            .unwrap()
            .contains("text: set"));
        let expected = git
            .candidate_tree(parent.trim(), &["new.txt".into()], &[], &root)
            .unwrap();
        fs::remove_file(repo.join("new.txt")).unwrap();
        let paths = vec!["new.txt".to_owned()];
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert(paths[0].clone(), Some(b"one\r\ntwo\r\n".to_vec()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        preflight_application(&git, parent.trim(), &expected, &paths, &plan, &scratch).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn preflight_rejects_global_linked_attributes() {
        const CHILD: &str = "ZODCHI_GLOBAL_LINK_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("global-link-{:08x}", rand::random::<u32>()));
            fs::create_dir_all(&root).unwrap();
            let global = root.join("global");
            fs::write(&global, "[core]\n attributesFile = linked/attrs\n").unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "candidate::application_preflight_tests::preflight_rejects_global_linked_attributes"])
                .env(CHILD, &root).env("GIT_CONFIG_GLOBAL", &global).env("GIT_CONFIG_NOSYSTEM", "1").status().unwrap();
            let _ = fs::remove_dir_all(root);
            assert!(status.success());
            return;
        }
        let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let repo = root.join("repo");
        let outside = root.join("outside");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("attrs"), "*.txt text\n").unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("linked")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        let paths = vec!["new.txt".to_owned()];
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert(paths[0].clone(), Some(b"content\n".to_vec()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let error =
            preflight_application(&git, parent.trim(), parent.trim(), &paths, &plan, &scratch)
                .unwrap_err();
        assert!(error.to_string().contains("through link"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn preflight_rejects_linked_ancestor() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("preflight-link-{:08x}", rand::random::<u32>()));
        let repo = root.join("repo");
        let outside = root.join("outside");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join(".gitattributes"), "*.txt text eol=lf\n").unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("linked")).unwrap();
        let paths = vec!["linked/new.txt".to_owned()];
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert(paths[0].clone(), Some(b"content\n".to_vec()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let error =
            preflight_application(&git, parent.trim(), parent.trim(), &paths, &plan, &scratch)
                .unwrap_err();
        assert!(error.to_string().contains("linked directory"), "{error}");
        assert!(!outside.join("new.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn repository_attributes_match_live_conversion_in_preflight() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!(
                "preflight-attributes-{:08x}",
                rand::random::<u32>()
            ));
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        fs::write(repo.join("attrs"), "*.txt text eol=lf\n").unwrap();
        git.run(&[
            "config",
            "--local",
            "core.attributesFile",
            if cfg!(windows) { "Attrs" } else { "attrs" },
        ])
        .unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        let paths = vec!["new.txt".to_owned()];
        let bytes = b"one\r\ntwo\r\n".to_vec();
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes.insert(paths[0].clone(), Some(bytes.clone()));
        for label in ["relative", "info"] {
            if label == "info" {
                fs::write(repo.join(".git/info/attributes"), "*.txt -text\n").unwrap();
            }
            fs::write(repo.join("new.txt"), &bytes).unwrap();
            git.run(&["add", "-f", "new.txt"]).unwrap();
            let expected = git.run(&["write-tree"]).unwrap();
            fs::remove_file(repo.join("new.txt")).unwrap();
            let scratch = root.join(label);
            fs::create_dir_all(&scratch).unwrap();
            preflight_application(
                &git,
                parent.trim(),
                expected.trim(),
                &paths,
                &plan,
                &scratch,
            )
            .unwrap();
        }
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn preflight_normalizes_unchanged_attributes_path() {
        const CHILD: &str = "ZODCHI_PREFLIGHT_NORMALIZED_ATTRIBUTES_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!(
                    "preflight-normalized-{:08x}",
                    rand::random::<u32>()
                ));
            fs::create_dir_all(&root).unwrap();
            for backend in ["program", "gix", "both"] {
                let status = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "candidate::application_preflight_tests::preflight_normalizes_unchanged_attributes_path"])
                    .env(CHILD, root.join(backend)).env("ZODCHI_GIT_BACKEND", backend)
                    .env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", root.join("empty-global"))
                    .status().unwrap();
                assert!(status.success(), "backend {backend}");
            }
            let _ = fs::remove_dir_all(root);
            return;
        }
        let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        git.run(&["config", "--local", "core.attributesFile", "rules/../attrs"])
            .unwrap();
        fs::write(repo.join("attrs"), "*.txt text\n").unwrap();
        assert!(!repo.join("rules").exists());
        let parent = git.run(&["write-tree"]).unwrap();
        let paths = vec!["new.txt".to_owned()];
        let bytes = b"one\r\ntwo\r\n".to_vec();
        fs::write(repo.join("new.txt"), &bytes).unwrap();
        let expected = git
            .candidate_tree(parent.trim(), &paths, &[], &root.join("candidate"))
            .unwrap();
        assert_eq!(
            git.run(&["show", &format!("{expected}:new.txt")]).unwrap(),
            "one\ntwo\n"
        );
        fs::remove_file(repo.join("new.txt")).unwrap();
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes.insert(paths[0].clone(), Some(bytes));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        preflight_application(&git, parent.trim(), &expected, &paths, &plan, &scratch).unwrap();
        assert!(!repo.join("new.txt").exists());
    }

    #[test]
    fn preflight_preserves_absolute_attributes_path() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("preflight-absolute-{:08x}", rand::random::<u32>()));
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        let top = git.run(&["rev-parse", "--show-toplevel"]).unwrap();
        let configured = format!("{}/missing/../attrs", top.trim());
        git.run(&["config", "--local", "core.attributesFile", &configured])
            .unwrap();
        fs::write(repo.join("attrs"), "*.txt text\n").unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        let paths = vec!["new.txt".to_owned()];
        let bytes = b"one\r\ntwo\r\n".to_vec();
        fs::write(repo.join("new.txt"), &bytes).unwrap();
        let expected = git
            .candidate_tree(parent.trim(), &paths, &[], &root.join("candidate"))
            .unwrap();
        fs::remove_file(repo.join("new.txt")).unwrap();
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes.insert(paths[0].clone(), Some(bytes));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        preflight_application(&git, parent.trim(), &expected, &paths, &plan, &scratch).unwrap();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn planned_new_absolute_attributes_source_controls_preflight() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!(
                "preflight-new-absolute-{:08x}",
                rand::random::<u32>()
            ));
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("rules")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        let top = git.run(&["rev-parse", "--show-toplevel"]).unwrap();
        let configured = format!("{}/rules/../attrs", top.trim());
        git.run(&["config", "--local", "core.attributesFile", &configured])
            .unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        fs::write(repo.join("attrs"), "*.txt text\n").unwrap();
        fs::write(repo.join("new.txt"), b"one\r\ntwo\r\n").unwrap();
        git.run(&[
            "-c",
            "core.attributesFile=/dev/null",
            "add",
            "attrs",
            "new.txt",
        ])
        .unwrap();
        let expected = git.run(&["write-tree"]).unwrap();
        fs::remove_file(repo.join("attrs")).unwrap();
        fs::remove_file(repo.join("new.txt")).unwrap();
        let paths = vec!["attrs".to_owned(), "new.txt".to_owned()];
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert("attrs".into(), Some(b"*.txt text\n".to_vec()));
        plan.writes
            .insert("new.txt".into(), Some(b"one\r\ntwo\r\n".to_vec()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let error = preflight_application(
            &git,
            parent.trim(),
            expected.trim(),
            &paths,
            &plan,
            &scratch,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot reproduce the approved tree"),
            "{error}"
        );
        assert!(!repo.join("attrs").exists());
        assert!(!repo.join("new.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn planned_absolute_attributes_source_with_new_parent_controls_preflight() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!(
                "preflight-new-parent-{:08x}",
                rand::random::<u32>()
            ));
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("rules")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        let top = git.run(&["rev-parse", "--show-toplevel"]).unwrap();
        let configured = format!("{}/rules/../newdir/attrs", top.trim());
        git.run(&["config", "--local", "core.attributesFile", &configured])
            .unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        fs::create_dir_all(repo.join("newdir")).unwrap();
        fs::write(repo.join("newdir/attrs"), "*.txt text\n").unwrap();
        fs::write(repo.join("new.txt"), b"one\r\ntwo\r\n").unwrap();
        git.run(&[
            "-c",
            "core.attributesFile=/dev/null",
            "add",
            "newdir/attrs",
            "new.txt",
        ])
        .unwrap();
        let expected = git.run(&["write-tree"]).unwrap();
        fs::remove_file(repo.join("newdir/attrs")).unwrap();
        fs::remove_dir(repo.join("newdir")).unwrap();
        fs::remove_file(repo.join("new.txt")).unwrap();
        let paths = vec!["newdir/attrs".to_owned(), "new.txt".to_owned()];
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert("newdir/attrs".into(), Some(b"*.txt text\n".to_vec()));
        plan.writes
            .insert("new.txt".into(), Some(b"one\r\ntwo\r\n".to_vec()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let error = preflight_application(
            &git,
            parent.trim(),
            expected.trim(),
            &paths,
            &plan,
            &scratch,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot reproduce the approved tree"),
            "{error}"
        );
        assert!(!repo.join("newdir").exists());
        assert!(!repo.join("new.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn planned_attributes_source_controls_preflight() {
        let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("preflight-planned-{:08x}", rand::random::<u32>()));
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        let configured = if cfg!(windows) {
            repo.to_string_lossy().to_uppercase() + "/Attrs"
        } else {
            "attrs".into()
        };
        git.run(&["config", "--local", "core.attributesFile", &configured])
            .unwrap();
        fs::write(repo.join("attrs"), "*.txt -text\n").unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        fs::write(repo.join("attrs"), "*.txt text\n").unwrap();
        fs::write(repo.join("new.txt"), b"one\r\ntwo\r\n").unwrap();
        git.run(&[
            "-c",
            "core.attributesFile=/dev/null",
            "add",
            "attrs",
            "new.txt",
        ])
        .unwrap();
        let expected = git.run(&["write-tree"]).unwrap();
        fs::write(repo.join("attrs"), "*.txt -text\n").unwrap();
        fs::remove_file(repo.join("new.txt")).unwrap();
        let paths = vec!["attrs".to_owned(), "new.txt".to_owned()];
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert("attrs".into(), Some(b"*.txt text\n".to_vec()));
        plan.writes
            .insert("new.txt".into(), Some(b"one\r\ntwo\r\n".to_vec()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        assert!(preflight_application(
            &git,
            parent.trim(),
            expected.trim(),
            &paths,
            &plan,
            &scratch
        )
        .is_err());
        assert!(!repo.join("new.txt").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn global_attributes_reject_before_application() {
        const CHILD: &str = "ZODCHI_APPLICATION_ATTRIBUTES_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.agent-tmp")
                .join(format!("preflight-global-{:08x}", rand::random::<u32>()));
            fs::create_dir_all(&root).unwrap();
            let attrs = root.join("global-attributes");
            fs::write(&attrs, "*.txt text\n").unwrap();
            let global = root.join("global");
            fs::write(
                &global,
                format!(
                    "[core]\n attributesFile = {}\n",
                    attrs.display().to_string().replace('\\', "/")
                ),
            )
            .unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "candidate::application_preflight_tests::global_attributes_reject_before_application", "--nocapture"])
                .env(CHILD, &root).env("GIT_CONFIG_GLOBAL", &global).env("GIT_CONFIG_NOSYSTEM", "1").status().unwrap();
            let _ = fs::remove_dir_all(root);
            assert!(status.success());
            return;
        }
        let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        fs::write(repo.join("new.txt"), b"one\r\ntwo\r\n").unwrap();
        git.run(&[
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "core.autocrlf=false",
            "add",
            "new.txt",
        ])
        .unwrap();
        let expected = git.run(&["write-tree"]).unwrap();
        fs::remove_file(repo.join("new.txt")).unwrap();
        let paths = vec!["new.txt".to_owned()];
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert(paths[0].clone(), Some(b"one\r\ntwo\r\n".to_vec()));
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        assert!(preflight_application(
            &git,
            parent.trim(),
            expected.trim(),
            &paths,
            &plan,
            &scratch
        )
        .is_err());
        assert!(!repo.join("new.txt").exists());
    }

    #[test]
    fn global_autocrlf_rejects_new_crlf_before_application() {
        const CHILD: &str = "ZODCHI_APPLICATION_EOL_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let root = std::env::temp_dir()
                .join(format!("zodchi-apply-eol-{:08x}", rand::random::<u32>()));
            fs::create_dir_all(&root).unwrap();
            let global = root.join("global");
            fs::write(&global, "[core]\n autocrlf = true\n").unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "candidate::application_preflight_tests::global_autocrlf_rejects_new_crlf_before_application", "--nocapture"])
                .env(CHILD, &root).env("GIT_CONFIG_GLOBAL", &global).env("GIT_CONFIG_NOSYSTEM", "1")
                .status().unwrap();
            let _ = fs::remove_dir_all(root);
            assert!(status.success());
            return;
        }
        let root = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q"]).unwrap();
        let parent = git.run(&["write-tree"]).unwrap();
        fs::write(repo.join("new.txt"), b"one\r\ntwo\r\n").unwrap();
        git.run(&["-c", "core.autocrlf=false", "add", "new.txt"])
            .unwrap();
        let expected = git.run(&["write-tree"]).unwrap();
        fs::remove_file(repo.join("new.txt")).unwrap();
        let paths = vec!["new.txt".to_owned()];
        let scratch = root.join("scratch");
        fs::create_dir_all(&scratch).unwrap();
        let mut plan = Plan {
            writes: BTreeMap::new(),
            before: BTreeMap::new(),
            after: BTreeMap::new(),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        plan.writes
            .insert(paths[0].clone(), Some(b"one\r\ntwo\r\n".to_vec()));
        let error = preflight_application(
            &git,
            parent.trim(),
            expected.trim(),
            &paths,
            &plan,
            &scratch,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("cannot reproduce the approved tree"),
            "{error}"
        );
        assert!(!repo.join("new.txt").exists());
    }
}
