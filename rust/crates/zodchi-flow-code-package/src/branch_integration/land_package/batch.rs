//! Ordered, atomic landing of approved packages.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

const USAGE: &str = "Usage: zodchi flow land-package --batch <run-id> <run-id> [<run-id> ...] --onto <branch-ref> --expect <full-oid> [--owner-accepted]";
const SOURCE: &str = "land-package batch: source run could not be opened";
const MANIFEST: &str = "land-package batch: unsupported source manifest";
const PROVENANCE: &str = "land-package batch: missing provenance";
const TARGET: &str = "land-package batch: target changed";
const UNSAFE: &str = "land-package batch: unsafe target worktree";
const DRIFT: &str = "land-package batch: policy drift";
const CHECKS: &str = "land-package batch: checks not green";
const UNRESOLVED: &str = "land-package batch: publication unresolved";
const CONFLICT: &str = "land-package batch: staging conflict";
const INTERRUPTED: &str = concat!(
    "land-package batch: an earlier batch was interrupted while updating the target worktree. ",
    "Restore the worktree to the expected commit and run the command again."
);

struct BatchRequest<'a> {
    ids: &'a [String],
    branch: &'a str,
    expect: &'a str,
    owner_accepted: bool,
}

struct Prepared {
    commit: String,
    tree: String,
    entries: Vec<Value>,
    check_repo: PathBuf,
    plan: LandingPlan,
}

pub(super) fn execute(args: &[String]) -> Result<Exit> {
    let request = match parse(args) {
        Ok(request) => request,
        Err(error) => {
            return Ok(Exit {
                code: 2,
                result: json!({"status": "blocked", "reason": error.0}),
            });
        }
    };
    let mut progress: Vec<_> = request
        .ids
        .iter()
        .map(|id| json!({"runId": id, "status": "pending"}))
        .collect();
    let result = landing_context(request.branch, request.expect, USAGE)
        .and_then(|(git, home)| run(&git, &home, &request, &mut progress));
    Ok(match result {
        Ok(value) => Exit {
            code: if value["status"] == "blocked" { 2 } else { 0 },
            result: value,
        },
        Err(error) => Exit {
            code: 2,
            result: json!({"status": "blocked", "reason": error.0, "runIds": request.ids, "progress": progress}),
        },
    })
}

fn parse(args: &[String]) -> Result<BatchRequest<'_>> {
    let (args, owner_accepted) = if args.last().is_some_and(|arg| arg == "--owner-accepted") {
        (&args[..args.len() - 1], true)
    } else {
        (args, false)
    };
    if !(6..=68).contains(&args.len()) {
        return fail(USAGE);
    }
    let split = args.len() - 4;
    let (ids, tail) = args.split_at(split);
    let [onto, branch, expect_flag, expect] = tail else {
        return fail(USAGE);
    };
    if onto != "--onto"
        || expect_flag != "--expect"
        || !valid_run_ids(ids.iter().map(String::as_str))
        || !valid_target_syntax(branch, expect)
    {
        return fail(USAGE);
    }
    Ok(BatchRequest {
        ids,
        branch,
        expect,
        owner_accepted,
    })
}

fn valid_run_ids<'a>(mut ids: impl ExactSizeIterator<Item = &'a str>) -> bool {
    let mut distinct = BTreeSet::new();
    (2..=64).contains(&ids.len()) && ids.all(|id| journal::is_run_id(id) && distinct.insert(id))
}

fn valid_common_dir(value: &str) -> bool {
    let path = Path::new(value);
    path.is_absolute()
        && !value.contains('\0')
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
}

fn has_batch_artifacts(journal: &Journal) -> Result<bool> {
    for artifact in ["logs", "landing"] {
        if journal
            .file(artifact)
            .try_exists()
            .map_err(|_| GatewayError(UNRESOLVED.into()))?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn combined_plan(
    git: &Git,
    paths: &ProjectPaths,
    first: &Source,
    expect: &str,
    prefix_trees: &[String],
    final_tree: &str,
) -> Result<LandingPlan> {
    let mut plan = LandingPlan::load(git, paths, first, expect, final_tree).map_err(|error| {
        if error.0 == "land-package: target policy requires levels" {
            GatewayError("land-package batch: target policy requires levels".into())
        } else {
            GatewayError(DRIFT.into())
        }
    })?;
    let original = object(git, &format!("{expect}^{{tree}}"))?;
    let mut previous = original;
    let mut selections = Vec::new();
    let mut changed = Vec::<String>::new();
    let mut commands = Vec::<String>::new();
    for tree in prefix_trees
        .iter()
        .chain(std::iter::once(&final_tree.to_owned()))
    {
        if *tree == previous {
            continue;
        }
        let selection = plan
            .policy
            .select(git, tree)
            .map_err(|_| GatewayError(DRIFT.into()))?;
        for path in selection["changedPaths"]
            .as_array()
            .ok_or_else(|| GatewayError(DRIFT.into()))?
        {
            let path = path.as_str().ok_or_else(|| GatewayError(DRIFT.into()))?;
            if !changed.iter().any(|item| item == path) {
                changed.push(path.to_owned());
            }
        }
        for command in plan
            .policy
            .replay(tree, &selection)
            .map_err(|_| GatewayError(DRIFT.into()))?
        {
            if !commands.contains(&command) {
                commands.push(command);
            }
        }
        selections.push(json!({"tree": tree, "selection": selection}));
        previous = tree.clone();
    }
    // The final selection is always represented, even when the final prefix is unchanged.
    let final_selection = plan
        .policy
        .select(git, final_tree)
        .map_err(|_| GatewayError(DRIFT.into()))?;
    if selections.is_empty() {
        for command in plan
            .policy
            .replay(final_tree, &final_selection)
            .map_err(|_| GatewayError(DRIFT.into()))?
        {
            if !commands.contains(&command) {
                commands.push(command);
            }
        }
    }
    let changed_refs: Vec<_> = changed.iter().map(String::as_str).collect();
    let (full, land) = plan
        .policy
        .landing_timed_checks(&changed_refs)
        .map_err(|_| GatewayError(DRIFT.into()))?;
    let mut timed = BTreeMap::new();
    let mut unique_full = Vec::new();
    let mut unique_land = Vec::new();
    for (is_full, check) in full
        .into_iter()
        .map(|check| (true, check))
        .chain(land.into_iter().map(|check| (false, check)))
    {
        let identity = (check.cmd.clone(), check.timeout_sec);
        if let Some(existing) = timed.get(&check.id) {
            if existing != &identity {
                return fail(DRIFT);
            }
            continue;
        }
        timed.insert(check.id.clone(), identity);
        if is_full {
            unique_full.push(check);
        } else {
            unique_land.push(check);
        }
    }
    plan.selection =
        json!({"prefixes": selections, "final": final_selection, "changedPaths": changed});
    for command in &plan.registration_commands {
        if !commands.contains(command) {
            commands.push(command.clone());
        }
    }
    plan.commands = commands;
    plan.full = unique_full;
    plan.land = unique_land;
    Ok(plan)
}

fn legacy_batch_wrapper(
    git: &Git,
    commit: &str,
    tree: &str,
    parent: &str,
    ids: &[String],
) -> Result<bool> {
    let trailers = ids
        .iter()
        .map(|id| format!("Zodchi-Run: {id}\n"))
        .collect::<String>();
    let body = format!("tree {tree}\nparent {parent}\nauthor Zodchi <flow@localhost> 0 +0000\ncommitter Zodchi <flow@localhost> 0 +0000\n\nLand approved packages\n\n{trailers}");
    let expected = git.run_env(
        &["hash-object", "-t", "commit", "--stdin"],
        &[],
        Some(body.as_bytes()),
    )?;
    Ok(expected.trim() == commit)
}

fn prepare(
    git: &Git,
    home: &Path,
    request: &BatchRequest<'_>,
    sources: &BTreeMap<&str, Journal>,
    scratch: &Path,
    progress: &mut [Value],
    existing: (Option<&str>, bool),
) -> Result<Prepared> {
    let translate = |error: GatewayError| {
        GatewayError(match error.0.as_str() {
            super::SOURCE => SOURCE.into(),
            super::MANIFEST => MANIFEST.into(),
            super::PROVENANCE => PROVENANCE.into(),
            super::DRIFT => DRIFT.into(),
            "land-package: target policy requires levels" => {
                "land-package batch: target policy requires levels".into()
            }
            _ if error.0.starts_with("land-package: source")
                || error.0.starts_with("land-package: owner accepted") =>
            {
                error.0.replacen("land-package:", "land-package batch:", 1)
            }
            _ => UNRESOLVED.into(),
        })
    };
    if !git
        .run(&["for-each-ref", "--format=%(refname)", "refs/replace/"])?
        .is_empty()
    {
        return fail(DRIFT);
    }
    let mut loaded = Vec::new();
    let mut repo = None;
    let target_tree = object(git, &format!("{}^{{tree}}", request.expect))
        .map_err(|_| GatewayError(TARGET.into()))?;
    let mut baseline = None;
    for (index, id) in request.ids.iter().enumerate() {
        let single = Request {
            id,
            branch: request.branch,
            expect: request.expect,
            owner_accepted: request.owner_accepted,
        };
        let result = (|| {
            let (_, manifest) = Journal::open(home, id).map_err(|_| GatewayError(SOURCE.into()))?;
            let source_journal = sources
                .get(id.as_str())
                .ok_or_else(|| GatewayError(SOURCE.into()))?;
            let (source, candidate) =
                load_source(home, git, &single, source_journal, &manifest).map_err(translate)?;
            if repo
                .as_ref()
                .is_some_and(|path: &String| path != &source.args.repo)
            {
                return fail(DRIFT);
            }
            let paths = ProjectPaths::new(home, &Git::new(Path::new(&source.args.repo)))?;
            let pin = LandingPlan::load(git, &paths, &source, request.expect, &target_tree)
                .map_err(translate)?
                .pin();
            if baseline.as_ref().is_some_and(|old| old != &pin) {
                return fail(DRIFT);
            }
            repo = Some(source.args.repo.clone());
            baseline = Some(pin);
            Ok((source, candidate))
        })();
        match result {
            Ok(value) => loaded.push(value),
            Err(error) => {
                progress[index]["status"] = json!("blocked");
                return Err(error);
            }
        }
    }
    std::fs::create_dir_all(scratch)?;
    let mut current = request.expect.to_owned();
    let mut trees = Vec::new();
    let mut entries = Vec::new();
    for (index, (source, candidate)) in loaded.iter().enumerate() {
        let staged = (|| {
            let red_parent = if ancestor(git, &candidate.base, &current)? {
                None
            } else {
                parents(git, &candidate.base)?.into_iter().next()
            };
            let staged = stage(
                git,
                &candidate.base,
                &candidate.commit,
                &candidate.tree,
                &current,
                scratch,
            )?;
            Ok((red_parent, staged))
        })();
        let (red_parent, staged) = match staged {
            Ok(value) => value,
            Err(error) => {
                progress[index]["status"] = json!("blocked");
                return Err(translate(error));
            }
        };
        let Some((commit, tree)) = staged else {
            progress[index]["status"] = json!("blocked");
            return fail(CONFLICT);
        };
        entries.push(json!({"runId": request.ids[index], "sourceBase": candidate.base, "sourceCommit": candidate.commit,
            "sourceTree": candidate.tree, "sourceRef": source.result["candidate"]["ref"], "redParent": red_parent,
            "commit": commit, "tree": tree}));
        progress[index]["status"] = json!("staged");
        current = commit;
        trees.push(tree);
    }
    let tree = trees
        .last()
        .cloned()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let check_repo = PathBuf::from(repo.ok_or_else(|| GatewayError(UNRESOLVED.into()))?);
    let paths = ProjectPaths::new(home, &Git::new(&check_repo))?;
    let plan = combined_plan(git, &paths, &loaded[0].0, request.expect, &trees, &tree)?;
    let message = loaded
        .iter()
        .zip(request.ids.iter())
        .map(|((source, _), id)| landing_message(source, id).trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n\n");
    let message = format!("{message}\n");
    let commit = match existing.0 {
        Some(commit) => commit.to_owned(),
        None => wrapper_with_message(git, &tree, request.expect, &message)?,
    };
    if object(git, &format!("{commit}^{{tree}}"))? != tree
        || parents(git, &commit)?.as_slice() != [request.expect]
        || (commit_message(git, &commit)? != message
            && !(existing.1
                && legacy_batch_wrapper(git, &commit, &tree, request.expect, request.ids)?))
    {
        return fail(UNRESOLVED);
    }
    Ok(Prepared {
        commit,
        tree,
        entries,
        check_repo,
        plan,
    })
}

fn run(
    git: &Git,
    home: &Path,
    request: &BatchRequest<'_>,
    progress: &mut [Value],
) -> Result<Value> {
    let load_journal = |journal: &mut Journal| -> Result<()> {
        let bytes = std::fs::read(journal.file("events.jsonl"))
            .map_err(|_| GatewayError(UNRESOLVED.into()))?;
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            return fail(UNRESOLVED);
        }
        journal
            .load_for_shutdown()
            .map_err(|_| GatewayError(UNRESOLVED.into()))
    };
    let common = super::super::common_dir(git)?;
    let queue = super::super::Queue::new(home, &common, request.branch)?;
    let _queue_lock = queue.lock()?;
    let batch_home = queue.dir.join("package-batches").join(request.expect);
    let identity = json!({"gitCommonDir": common, "branch": request.branch, "expect": request.expect, "runIds": request.ids});
    let exists = journal::flows_dir(&batch_home)
        .join("batch")
        .try_exists()
        .map_err(|_| GatewayError(UNRESOLVED.into()))?;
    let mut batch_ref = format!("refs/zodchi/land-package/{:032x}", rand::random::<u128>());
    let mut batch = if exists {
        let (journal, manifest) =
            Journal::open(&batch_home, "batch").map_err(|_| GatewayError(UNRESOLVED.into()))?;
        if manifest["version"] != 1 || manifest["workflow"] != "package-landing-batch" {
            return fail(UNRESOLVED);
        }
        batch_ref = retention_ref(&manifest)
            .map_err(|_| GatewayError(UNRESOLVED.into()))?
            .to_owned();
        let stored_identity = &manifest["identity"];
        let branch = stored_identity["branch"].as_str().unwrap_or_default();
        let expect = stored_identity["expect"].as_str().unwrap_or_default();
        // landing_context checked the request's OID width against the repository format.
        if stored_identity.as_object().is_none_or(|row| row.len() != 4)
            || stored_identity["gitCommonDir"]
                .as_str()
                .is_none_or(|path| !valid_common_dir(path))
            || !valid_target_syntax(branch, expect)
            || expect.len() != request.expect.len()
            || !valid_ref_format(git, branch)
            || stored_identity["runIds"].as_array().is_none_or(|ids| {
                !valid_run_ids(ids.iter().map(|id| id.as_str().unwrap_or_default()))
            })
        {
            return fail(UNRESOLVED);
        }
        if manifest["identity"] != identity {
            return fail("land-package batch: scope mismatch");
        }
        Some(journal)
    } else {
        None
    };
    let _batch_lock = if let Some(journal) = batch.as_ref() {
        Some(
            journal
                .lock()
                .map_err(|_| GatewayError(UNRESOLVED.into()))?,
        )
    } else {
        None
    };
    if let Some(journal) = batch.as_mut() {
        load_journal(journal)?;
    }
    let mut ids: Vec<_> = request.ids.iter().map(String::as_str).collect();
    ids.sort_unstable();
    let mut sources = BTreeMap::new();
    let mut source_locks = Vec::new();
    for id in ids {
        let opened = (|| {
            let (mut journal, _) =
                Journal::open(home, id).map_err(|_| GatewayError(SOURCE.into()))?;
            let lock = journal.lock().map_err(|_| GatewayError(SOURCE.into()))?;
            load_journal(&mut journal)?;
            if let Some(result) = journal.read_value("result.json") {
                if result["approved"] == true && result["verdict"] == "approved" {
                    require_owner_acceptance(&result, request.owner_accepted).map_err(|error| {
                        GatewayError(error.0.replacen("land-package:", "land-package batch:", 1))
                    })?;
                }
            }
            Ok((journal, lock))
        })();
        let (journal, lock) = match opened {
            Ok(opened) => opened,
            Err(error) => {
                if let Some(index) = request.ids.iter().position(|item| item == id) {
                    progress[index]["status"] = json!("blocked");
                }
                return Err(error);
            }
        };
        source_locks.push(lock);
        sources.insert(id, journal);
    }
    // Keep alternate-index paths short enough for Git on Windows. The batch
    // journal path includes both a full digest and object ID.
    let scratch = home
        .join("landing-scratch")
        .join(&sha256_hex(identity.to_string())[..16]);
    let prior = batch
        .as_ref()
        .and_then(|journal| journal.events().first())
        .cloned();
    if prior.is_none() {
        if let Some(journal) = batch.as_ref() {
            if !git
                .run(&["for-each-ref", "--format=%(refname)", &batch_ref])
                .map_err(|_| GatewayError(UNRESOLVED.into()))?
                .is_empty()
                || has_batch_artifacts(journal)?
            {
                return fail(UNRESOLVED);
            }
        }
    }
    let mut _new_lock = None;
    let initial = if prior.is_none() {
        if super::super::direct_commit(git, request.branch)
            .ok()
            .flatten()
            .as_deref()
            != Some(request.expect)
        {
            return fail(TARGET);
        }
        let placement = publish::inspect(git, request.branch, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        publish::fresh_clean(&placement, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        let prepared = prepare(
            git,
            home,
            request,
            &sources,
            &scratch,
            progress,
            (None, false),
        )?;
        let row = json!({"kind": "package landing staged", "identity": identity, "entries": prepared.entries, "progress": progress,
            "commit": prepared.commit, "tree": prepared.tree, "plan": prepared.plan.pin(), "messageVersion": 1,
            "placement": placement_value(&placement), "checkRepo": prepared.check_repo,
            "retentionRef": batch_ref,
            "step": format!("land-package-check-{:032x}", rand::random::<u128>()), "attempt": 1});
        if batch.is_none() {
            batch = Some(Journal::create(
                &batch_home,
                "batch",
                &json!({"version": 1, "workflow": "package-landing-batch", "identity": identity, "retentionRef": batch_ref}),
            )?);
        }
        let journal = batch
            .as_mut()
            .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
        if !exists {
            _new_lock = Some(journal.lock()?);
        }
        journal.append(row)?;
        cut("package batch landing staged");
        Some(prepared)
    } else {
        None
    };
    let journal = batch
        .as_mut()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let rows = journal.events();
    let staged = rows
        .first()
        .cloned()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let staged_progress: Vec<_> = request
        .ids
        .iter()
        .map(|id| json!({"runId": id, "status": "staged"}))
        .collect();
    if staged["kind"] != "package landing staged"
        || staged["identity"] != identity
        || staged["attempt"] != 1
        || staged["seq"] != 1
        || staged["progress"] != json!(staged_progress)
        || staged["entries"]
            .as_array()
            .is_none_or(|entries| entries.len() != request.ids.len())
        || !staged["plan"].is_object()
        || !staged["checkRepo"]
            .as_str()
            .is_some_and(|repo| Path::new(repo).is_absolute())
    {
        return fail(UNRESOLVED);
    }
    let commit = staged["commit"]
        .as_str()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let tree = staged["tree"]
        .as_str()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let step = staged["step"]
        .as_str()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    if !super::super::runner::oid(commit)
        || commit.len() != request.expect.len()
        || !super::super::runner::oid(tree)
        || tree.len() != request.expect.len()
        || !step
            .strip_prefix("land-package-check-")
            .is_some_and(|suffix| {
                suffix.len() == 32
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
        || staged["retentionRef"] != batch_ref
        || retention_ref(&staged).is_err()
        || placement_from(&staged["placement"]).is_err()
        || object(git, &format!("{commit}^{{tree}}"))
            .map_err(|_| GatewayError(UNRESOLVED.into()))?
            != tree
        || parents(git, commit)
            .map_err(|_| GatewayError(UNRESOLVED.into()))?
            .as_slice()
            != [request.expect]
    {
        return fail(UNRESOLVED);
    }
    if journal.attempt(step) != 1 {
        return fail(CHECKS);
    }
    // Accept only the single ordered control chain. Check rows must lie between
    // the check intent and green, and are validated against the receipt below.
    let mut phase = 0;
    let mut green = None;
    let mut intent = None;
    let mut published = None;
    let mut slot_acquired = false;
    let mut check_workspace = false;
    for (index, row) in rows.iter().enumerate().skip(1) {
        if row["seq"].as_u64() != Some((index + 1) as u64) {
            return fail(if (1..3).contains(&phase) {
                CHECKS
            } else {
                UNRESOLVED
            });
        }
        match row["kind"].as_str() {
            Some("package landing retained") if phase == 0 => {
                if row["reference"] != batch_ref || row["commit"] != commit {
                    return fail(UNRESOLVED);
                }
                phase = 1;
            }
            Some("package landing checks intent") if phase == 1 => {
                phase = 2;
                if row["attempt"] != 1 {
                    return fail(CHECKS);
                }
                if row["step"] != step || row["stagedDigest"] != staged_digest(&staged) {
                    return fail(UNRESOLVED);
                }
            }
            Some("waiting for the check slot") if phase == 2 && !slot_acquired => {
                if row["checkStep"] != step || row["attempt"] != 1 {
                    return fail(CHECKS);
                }
            }
            Some("check slot skipped") if phase == 2 && !slot_acquired => {
                if row["step"] != step || row["attempt"] != 1 {
                    return fail(CHECKS);
                }
            }
            Some("check slot acquired") if phase == 2 && !slot_acquired => {
                if row["step"] != step || row["attempt"] != 1 {
                    return fail(CHECKS);
                }
                slot_acquired = true;
            }
            Some("intent") if phase == 2 && slot_acquired && !check_workspace => {
                if row["step"] != step
                    || row["attempt"] != 1
                    || row["tree"] != tree
                    || row["effect"] != "run checks"
                    || row["digest"] != sha256_hex(tree)
                    || row["workspaceId"].as_str().is_none_or(str::is_empty)
                {
                    return fail(CHECKS);
                }
                check_workspace = true;
            }
            Some("check started" | "check ended") if phase == 2 => {
                if !check_workspace || row["step"] != step || row["attempt"] != 1 {
                    return fail(CHECKS);
                }
            }
            Some("accounting") if phase == 2 && check_workspace => {
                if row["step"] != step || row["attempt"] != 1 {
                    return fail(CHECKS);
                }
            }
            Some("cleanup") if phase == 2 && check_workspace => {
                if !matches!(
                    row["action"].as_str(),
                    Some(
                        "build-cache sweep"
                            | "build-cache sweep skipped"
                            | "build-cache sweep failed"
                            | "check temp leftovers"
                    )
                ) {
                    return fail(UNRESOLVED);
                }
            }
            Some("package landing green") if phase == 2 => {
                if !slot_acquired || !check_workspace {
                    return fail(CHECKS);
                }
                phase = 3;
                green = Some(row.clone());
            }
            Some("package landing publish intent") if phase == 3 => {
                phase = 4;
                intent = Some(row.clone());
            }
            Some("package landing published") if phase == 4 => {
                phase = 5;
                published = Some(row.clone());
            }
            Some("check started" | "check ended" | "package landing green") => return fail(CHECKS),
            Some("package landing publish intent" | "package landing published") if phase == 2 => {
                return fail(CHECKS);
            }
            _ => return fail(UNRESOLVED),
        }
    }
    if phase >= 2 {
        let receipt = green
            .as_ref()
            .map(|row| &row["receipt"])
            .ok_or_else(|| GatewayError(CHECKS.into()))?;
        if green
            .as_ref()
            .is_none_or(|row| row["step"] != step || row["attempt"] != 1)
            || !receipt_matches_pin(&staged["plan"], tree, receipt)
            || !receipt_recorded(journal, step, tree, receipt)
        {
            return fail(CHECKS);
        }
    } else if has_batch_artifacts(journal)? {
        return fail(CHECKS);
    }
    let live = super::super::direct_commit(git, request.branch)
        .map_err(|_| GatewayError(TARGET.into()))?;
    if published.is_some() && live.as_deref() != Some(commit) {
        return fail(TARGET);
    }
    if live.as_deref() != Some(request.expect)
        && !(intent.is_some() && live.as_deref() == Some(commit))
    {
        return fail(TARGET);
    }
    let prepared = match initial {
        Some(prepared) => prepared,
        None => prepare(
            git,
            home,
            request,
            &sources,
            &scratch,
            progress,
            (Some(commit), staged["messageVersion"].is_null()),
        )?,
    };
    if prepared.commit != commit
        || prepared.tree != tree
        || staged["entries"] != json!(prepared.entries)
        || staged["checkRepo"] != json!(prepared.check_repo)
        || staged["plan"] != prepared.plan.pin()
    {
        return fail(DRIFT);
    }
    if phase == 0 {
        retain(git, journal, &staged, commit).map_err(|_| GatewayError(UNRESOLVED.into()))?;
    } else {
        verify_retention(git, &staged, commit).map_err(|_| GatewayError(UNRESOLVED.into()))?;
    }
    let receipt = if let Some(green) = green {
        let receipt = green["receipt"].clone();
        if !receipt_matches(&prepared.plan, tree, &receipt) {
            return fail(CHECKS);
        }
        receipt
    } else {
        if super::super::direct_commit(git, request.branch)
            .ok()
            .flatten()
            .as_deref()
            != Some(request.expect)
        {
            return fail(TARGET);
        }
        let placement = publish::inspect(git, request.branch, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        if placement_value(&placement) != staged["placement"] {
            return fail(UNSAFE);
        }
        publish::fresh_clean_for(&placement, request.expect, commit)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        journal.append(json!({"kind": "package landing checks intent", "step": step, "attempt": 1, "stagedDigest": staged_digest(&staged)}))?;
        let paths = ProjectPaths::new(home, &Git::new(&prepared.check_repo))?;
        let evidence = prepared
            .plan
            .run(
                &Git::new(&prepared.check_repo),
                home,
                journal,
                &paths,
                step,
                tree,
            )
            .map_err(|_| GatewayError(CHECKS.into()))?;
        let receipt = json!({"ok": true, "tree": tree, "evidence": evidence});
        if !receipt_matches(&prepared.plan, tree, &receipt)
            || !receipt_recorded(journal, step, tree, &receipt)
        {
            return fail(CHECKS);
        }
        journal.append(json!({"kind": "package landing green", "step": step, "attempt": 1, "receipt": receipt}))?;
        cut("package batch landing green");
        receipt
    };
    let intent = if let Some(intent) = intent {
        if intent["identity"] != identity
            || intent["commit"] != commit
            || intent["tree"] != tree
            || intent["step"] != step
            || intent["placement"] != staged["placement"]
            || intent["stagedDigest"] != staged_digest(&staged)
            || intent["greenDigest"] != sha256_hex(receipt.to_string())
            || intent["action"].as_str().is_none_or(str::is_empty)
        {
            return fail(UNRESOLVED);
        }
        intent
    } else {
        let rebuilt = prepare(
            git,
            home,
            request,
            &sources,
            &scratch,
            progress,
            (Some(commit), staged["messageVersion"].is_null()),
        )?;
        if rebuilt.commit != commit
            || rebuilt.tree != tree
            || json!(rebuilt.entries) != staged["entries"]
            || rebuilt.plan.pin() != staged["plan"]
            || json!(rebuilt.check_repo) != staged["checkRepo"]
        {
            return fail(DRIFT);
        }
        verify_retention(git, &staged, commit).map_err(|_| GatewayError(UNRESOLVED.into()))?;
        if super::super::direct_commit(git, request.branch)
            .ok()
            .flatten()
            .as_deref()
            != Some(request.expect)
        {
            return fail(TARGET);
        }
        let placement = publish::inspect(git, request.branch, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        if placement_value(&placement) != staged["placement"] {
            return fail(UNSAFE);
        }
        publish::fresh_clean_for(&placement, request.expect, commit)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        let row = json!({"kind": "package landing publish intent", "identity": identity, "commit": commit, "tree": tree,
            "step": step, "placement": staged["placement"], "stagedDigest": staged_digest(&staged),
            "greenDigest": sha256_hex(receipt.to_string()), "action": format!("zodchi: land package batch {:032x}", rand::random::<u128>())});
        journal.append(row.clone())?;
        cut("package batch landing publish intent");
        row
    };
    if let Some(published) = published {
        let mut landed = progress.to_vec();
        for row in &mut landed {
            row["status"] = json!("landed");
        }
        let expected = json!({"status": "landed", "message": "land-package batch: published", "runIds": request.ids,
            "branch": request.branch, "base": request.expect, "commit": commit, "tree": tree, "progress": landed});
        if published["result"] != expected {
            return fail(UNRESOLVED);
        }
        return Ok(expected);
    }
    finish(git, journal, request, &staged, &intent, progress)
}

fn finish(
    git: &Git,
    journal: &mut Journal,
    request: &BatchRequest<'_>,
    staged: &Value,
    intent: &Value,
    progress: &mut [Value],
) -> Result<Value> {
    let commit = staged["commit"]
        .as_str()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let tree = staged["tree"]
        .as_str()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let placement =
        placement_from(&intent["placement"]).map_err(|_| GatewayError(UNRESOLVED.into()))?;
    let action = intent["action"]
        .as_str()
        .filter(|action| !action.is_empty())
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let hooks = journal.file("landing/hooks");
    let publication = publish::Publication {
        branch: request.branch,
        expect: request.expect,
        commit,
        action,
        placement: &placement,
        hooks: &hooks,
    };
    let state =
        publish::reconcile(git, &publication).map_err(|_| GatewayError(UNRESOLVED.into()))?;
    let state = if state == publish::PublicationState::RetrySameIntent {
        publish::publish(git, &publication).map_err(|_| GatewayError(UNRESOLVED.into()))?
    } else {
        state
    };
    match state {
        publish::PublicationState::AtStaged => {
            cut("package batch landing effect");
            for row in progress.iter_mut() {
                row["status"] = json!("landed");
            }
            let result = json!({"status": "landed", "message": "land-package batch: published", "runIds": request.ids,
                "branch": request.branch, "base": request.expect, "commit": commit, "tree": tree, "progress": progress});
            journal.append(json!({"kind": "package landing published", "result": result}))?;
            Ok(result)
        }
        publish::PublicationState::DirtyWorktree { paths, remaining } => {
            Ok(json!({"status": "blocked", "reason": INTERRUPTED,
            "runIds": request.ids, "progress": progress, "detail": {"paths": paths, "remaining": remaining}}))
        }
        _ => fail(UNRESOLVED),
    }
}

pub(super) fn object(git: &Git, expression: &str) -> Result<String> {
    Ok(git
        .run(&[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
            expression,
        ])?
        .trim()
        .to_owned())
}

pub(super) fn policy_entry(git: &Git, tree: &str) -> Result<Option<(String, String, String)>> {
    let output = git.run(&["--no-replace-objects", "ls-tree", "-z", tree, "--", POLICY])?;
    if output.is_empty() {
        return Ok(None);
    }
    let entry = output
        .strip_suffix('\0')
        .ok_or_else(|| GatewayError(DRIFT.into()))?;
    let (meta, path) = entry
        .split_once('\t')
        .ok_or_else(|| GatewayError(DRIFT.into()))?;
    let fields: Vec<_> = meta.split(' ').collect();
    if path != POLICY
        || fields.len() != 3
        || fields[1] != "blob"
        || !matches!(fields[0], "100644" | "100755")
        || !super::super::runner::oid(fields[2])
    {
        return fail(DRIFT);
    }
    Ok(Some((
        fields[0].to_owned(),
        fields[1].to_owned(),
        fields[2].to_owned(),
    )))
}

pub(super) fn parents(git: &Git, commit: &str) -> Result<Vec<String>> {
    let line = git.run(&[
        "--no-replace-objects",
        "rev-list",
        "--parents",
        "-n",
        "1",
        commit,
    ])?;
    let mut fields = line.split_whitespace();
    if fields.next() != Some(commit) {
        return fail("Invalid commit provenance.");
    }
    Ok(fields.map(str::to_owned).collect())
}

pub(super) fn ancestor(git: &Git, base: &str, tip: &str) -> Result<bool> {
    git.test(&[
        "--no-replace-objects",
        "merge-base",
        "--is-ancestor",
        base,
        tip,
    ])
}

pub(super) fn wrapper(git: &Git, tree: &str, parent: &str) -> Result<String> {
    let body = format!("tree {tree}\nparent {parent}\nauthor Zodchi <flow@localhost> 0 +0000\ncommitter Zodchi <flow@localhost> 0 +0000\n\nPackage landing staging\n");
    Ok(git
        .run_env(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            &[],
            Some(body.as_bytes()),
        )?
        .trim()
        .to_owned())
}

pub(super) fn wrapper_with_message(
    git: &Git,
    tree: &str,
    parent: &str,
    message: &str,
) -> Result<String> {
    let name = git
        .run(&["config", "--get", "user.name"])
        .unwrap_or_default();
    let email = git
        .run(&["config", "--get", "user.email"])
        .unwrap_or_default();
    let name = if name.trim().is_empty() {
        "Zodchi"
    } else {
        name.trim()
    };
    let email = if email.trim().is_empty() {
        "flow@localhost"
    } else {
        email.trim()
    };
    let name_config = format!("user.name={name}");
    let email_config = format!("user.email={email}");
    let ident = git.run(&[
        "-c",
        &name_config,
        "-c",
        &email_config,
        "var",
        "GIT_COMMITTER_IDENT",
    ])?;
    let date = ident
        .trim()
        .rsplit_once("> ")
        .map(|(_, date)| date)
        .ok_or_else(|| GatewayError("Cannot obtain Git commit date.".into()))?;
    let ident = format!("{name} <{email}> {date}");
    let body =
        format!("tree {tree}\nparent {parent}\nauthor {ident}\ncommitter {ident}\n\n{message}");
    Ok(git
        .run_env(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            &[],
            Some(body.as_bytes()),
        )?
        .trim()
        .to_owned())
}

pub(super) fn landing_message(source: &Source, id: &str) -> String {
    let summary = source.result["write"]["summary"]
        .as_str()
        .unwrap_or("")
        .trim();
    let summary: String = summary.chars().take(4000).collect();
    format!("{} (run {id})\n\n{}\n", source.args.label, summary.trim())
}

pub(super) fn commit_message(git: &Git, commit: &str) -> Result<String> {
    let raw = git.run(&["cat-file", "commit", commit])?;
    Ok(raw
        .split_once("\n\n")
        .map_or("", |(_, message)| message)
        .to_owned())
}

pub(super) fn merge(git: &Git, base: &str, ours: &str, theirs: &str) -> Result<Option<String>> {
    let base_arg = format!("--merge-base={base}");
    let output = git.output(
        &[
            "--no-replace-objects",
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &base_arg,
            ours,
            theirs,
        ],
        &[],
        None,
    )?;
    match output.status.code() {
        Some(1) => Ok(None),
        Some(0) => {
            let tree = std::str::from_utf8(&output.stdout).unwrap_or("").trim();
            if !super::super::runner::oid(tree) || object(git, &format!("{tree}^{{tree}}"))? != tree
            {
                return fail("Invalid merged tree.");
            }
            Ok(Some(tree.to_owned()))
        }
        _ => fail("Cannot merge staged trees."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::branch_integration::{common_dir, Queue};
    use std::fs;

    const BRANCH: &str = "refs/heads/target";

    #[test]
    fn legacy_batch_wrapper_requires_original_headers_and_message() {
        let replay = Replay::new();
        let tree = object(&replay.git, &format!("{}^{{tree}}", replay.expect)).unwrap();
        let trailers = replay
            .ids
            .iter()
            .map(|id| format!("Zodchi-Run: {id}\n"))
            .collect::<String>();
        let body = format!("tree {tree}\nparent {}\nauthor Zodchi <flow@localhost> 0 +0000\ncommitter Zodchi <flow@localhost> 0 +0000\n\nLand approved packages\n\n{trailers}", replay.expect);
        let commit = replay
            .git
            .run_env(
                &["hash-object", "-t", "commit", "-w", "--stdin"],
                &[],
                Some(body.as_bytes()),
            )
            .unwrap();
        assert!(legacy_batch_wrapper(
            &replay.git,
            commit.trim(),
            &tree,
            &replay.expect,
            &replay.ids
        )
        .unwrap());
        let mut reversed = replay.ids.clone();
        reversed.reverse();
        assert!(!legacy_batch_wrapper(
            &replay.git,
            commit.trim(),
            &tree,
            &replay.expect,
            &reversed
        )
        .unwrap());
    }

    struct Replay {
        git: Git,
        ids: [String; 2],
        expect: String,
        batch_home: PathBuf,
        manifest: Value,
        journal: Journal,
    }

    impl Replay {
        fn new() -> Self {
            let git = Git::new(&checks::temp_dir("batch", "replay").unwrap());
            git.run(&["init", "--quiet", "--initial-branch=main"])
                .unwrap();
            let tree = git.run(&["write-tree"]).unwrap();
            let expect = git
                .run(&[
                    "-c",
                    "user.name=Flow",
                    "-c",
                    "user.email=flow@localhost",
                    "-c",
                    "commit.gpgsign=false",
                    "commit-tree",
                    tree.trim(),
                    "-m",
                    "base",
                ])
                .unwrap()
                .trim()
                .to_owned();
            git.run(&["update-ref", BRANCH, &expect]).unwrap();
            let ids = ["first".to_owned(), "second".to_owned()];
            let common = common_dir(&git).unwrap();
            let home = git.root.join("home");
            let batch_home = Queue::new(&home, &common, BRANCH)
                .unwrap()
                .dir
                .join("package-batches")
                .join(&expect);
            let manifest = json!({
                "version": 1, "workflow": "package-landing-batch",
                "identity": {"gitCommonDir": common, "branch": BRANCH, "expect": expect, "runIds": ids},
                "retentionRef": format!("refs/zodchi/land-package/{:032x}", 1),
            });
            let journal = Journal::create(&batch_home, "batch", &manifest).unwrap();
            Self {
                git,
                ids,
                expect,
                batch_home,
                manifest,
                journal,
            }
        }

        fn assert_refusal(&self, reason: &str) {
            let request = BatchRequest {
                ids: &self.ids,
                branch: BRANCH,
                expect: &self.expect,
                owner_accepted: false,
            };
            let mut progress = self
                .ids
                .each_ref()
                .map(|id| json!({"runId": id, "status": "pending"}));
            let manifest = self.journal.file("run.json");
            let events = self.journal.file("events.jsonl");
            let before_manifest = fs::read(&manifest).unwrap();
            let before_events = fs::read(&events).unwrap();
            let refs = || self.git.run(&["for-each-ref"]).unwrap();
            let before_refs = refs();
            let error = run(
                &self.git,
                &self.git.root.join("home"),
                &request,
                &mut progress,
            )
            .unwrap_err();
            assert_eq!(error.0, reason);
            assert_eq!(fs::read(manifest).unwrap(), before_manifest);
            assert_eq!(fs::read(events).unwrap(), before_events);
            assert_eq!(refs(), before_refs);
            assert!(!self.batch_home.join("scratch").try_exists().unwrap());
        }
    }

    impl Drop for Replay {
        fn drop(&mut self) {
            checks::remove(&self.git.root);
        }
    }

    #[test]
    fn validates_empty_manifest_before_recovery() {
        let replay = Replay::new();
        let wrong_width = if replay.expect.len() == 40 { 64 } else { 40 };
        for (field, value, reason) in [
            ("/identity/gitCommonDir", json!("relative"), UNRESOLVED),
            (
                "/identity/runIds",
                json!([replay.ids[0], replay.ids[0]]),
                UNRESOLVED,
            ),
            (
                "/identity/branch",
                json!(["refs/heads/release", "old"].join("..")),
                UNRESOLVED,
            ),
            (
                "/identity/expect",
                json!("a".repeat(wrong_width)),
                UNRESOLVED,
            ),
            (
                "/retentionRef",
                json!(["refs/zodchi/land-package", "bad"].join("/")),
                UNRESOLVED,
            ),
            (
                "/identity/branch",
                json!("refs/heads/other"),
                "land-package batch: scope mismatch",
            ),
        ] {
            let mut manifest = replay.manifest.clone();
            *manifest.pointer_mut(field).unwrap() = value;
            replay
                .journal
                .write_text("run.json", &manifest.to_string())
                .unwrap();
            replay.assert_refusal(reason);
        }
    }

    #[test]
    fn surviving_logs_block_replay_at_both_tips_before_any_effect() {
        let mut replay = Replay::new();
        for id in &replay.ids {
            Journal::create(&replay.git.root.join("home"), id, &json!({})).unwrap();
        }
        let tree = object(&replay.git, &format!("{}^{{tree}}", replay.expect)).unwrap();
        let commit = wrapper(&replay.git, &tree, &replay.expect).unwrap();
        let staged = replay
            .ids
            .each_ref()
            .map(|id| json!({"runId": id, "status": "staged"}));
        replay.journal.append(json!({
            "kind": "package landing staged", "identity": replay.manifest["identity"],
            "attempt": 1, "progress": staged, "entries": replay.ids.each_ref().map(|id| json!({"runId": id})),
            "step": format!("land-package-check-{:032x}", 1), "plan": {},
            "commit": commit, "tree": tree, "checkRepo": replay.git.root,
            "retentionRef": replay.manifest["retentionRef"], "placement": {"kind": "unchecked"},
        })).unwrap();
        let reference = retention_ref(&replay.manifest).unwrap();
        replay.git.run(&["update-ref", reference, &commit]).unwrap();
        replay
            .journal
            .write_text("logs/check.log", "finished")
            .unwrap();
        replay.assert_refusal(CHECKS);

        replay.journal.append(json!({"kind": "package landing retained", "reference": reference, "commit": commit})).unwrap();
        replay
            .git
            .run(&["update-ref", BRANCH, &commit, &replay.expect])
            .unwrap();
        replay.assert_refusal(CHECKS);
    }

    mod landing_policy_tests;
}
