//! Manual integration on private refs and control of local branch queues.

use crate::branch_integration;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use zodchi_core::util::{fail, Result};
use zodchi_flow_engine::{
    checks::{self, CheckBatch, CheckOutcome, CommandEnvironment, ProjectPaths},
    git::Git,
    journal::{is_run_id, Journal},
    package_source::Source,
    verify,
};

/// Parsed integration request. Keep repeated checks in their original order.
pub(crate) enum Request<'a> {
    Status {
        reference: &'a str,
    },
    Integrate {
        id: &'a str,
        reference: &'a str,
        from: Option<&'a str>,
        checks: Vec<String>,
    },
    Enqueue {
        id: &'a str,
        target: &'a str,
    },
    QueueStatus {
        target: &'a str,
    },
    Drain {
        target: &'a str,
    },
    Withdraw {
        id: &'a str,
        target: &'a str,
        reason: &'a str,
    },
    ResolveHead {
        id: &'a str,
        target: &'a str,
        replacement: Option<&'a str>,
        reason: &'a str,
    },
}

pub(crate) struct LandRequest<'a> {
    pub(crate) reference: &'a str,
    pub(crate) expect: Option<&'a str>,
    /// The exact tip a caller reviewed; landing refuses any other tip.
    pub(crate) tip: Option<&'a str>,
    queue_target: Option<&'a str>,
}

pub(crate) fn parse_land(args: &[String]) -> Result<LandRequest<'_>> {
    match args {
        [reference] if !reference.starts_with('-') => Ok(LandRequest { reference, expect: None, tip: None, queue_target: None }),
        [reference, flag, expect] if !reference.starts_with('-') && flag == "--expect" && !expect.is_empty() => {
            Ok(LandRequest { reference, expect: Some(expect), tip: None, queue_target: None })
        }
        [reference, onto, target, flag, tip]
            if reference.starts_with(branch_integration::PRIVATE_PREFIX) && onto == "--onto"
                && target.starts_with("refs/heads/") && flag == "--tip" && !tip.is_empty() =>
        {
            Ok(LandRequest { reference, expect: None, tip: Some(tip), queue_target: Some(target) })
        }
        _ => fail("Expected land <ref> [--expect <commit>] or land <queue-ref> --onto refs/heads/<branch> --tip <commit>."),
    }
}

pub(crate) fn parse(args: &[String]) -> Result<Request<'_>> {
    match args.first().map(String::as_str) {
        Some("--enqueue") => return match args {
            [_, id, flag, target] if flag == "--onto" && !id.is_empty() && !id.starts_with('-') && !target.is_empty() => {
                Ok(Request::Enqueue { id, target })
            }
            _ => fail("Expected integrate --enqueue <run-id> --onto refs/heads/<branch>."),
        },
        Some("--queue-status") => return match args {
            [_, target] if !target.is_empty() => Ok(Request::QueueStatus { target }),
            _ => fail("Expected integrate --queue-status refs/heads/<branch>."),
        },
        Some("--drain") => return match args {
            [_, target] if !target.is_empty() => Ok(Request::Drain { target }),
            _ => fail("Expected integrate --drain refs/heads/<branch>."),
        },
        Some("--skip") => return match args {
            [_, id, onto, target, flag, reason]
                if onto == "--onto" && flag == "--reason" && is_run_id(id) && !target.is_empty() =>
            {
                Ok(Request::ResolveHead { id, target, replacement: None, reason })
            }
            _ => fail("Expected integrate --skip <run-id> --onto refs/heads/<branch> --reason <text>."),
        },
        Some("--withdraw") => return match args {
            [_, id, onto, target, flag, reason]
                if onto == "--onto" && flag == "--reason" && is_run_id(id) && !target.is_empty() =>
            {
                Ok(Request::Withdraw { id, target, reason })
            }
            _ => fail("Expected integrate --withdraw <run-id> --onto refs/heads/<branch> --reason <text>."),
        },
        Some("--replace") => return match args {
            [_, id, with, replacement, onto, target, flag, reason]
                if with == "--with" && onto == "--onto" && flag == "--reason"
                    && is_run_id(id) && is_run_id(replacement) && !target.is_empty() =>
            {
                Ok(Request::ResolveHead { id, target, replacement: Some(replacement), reason })
            }
            _ => fail("Expected integrate --replace <run-id> --with <approved-run-id> --onto refs/heads/<branch> --reason <text>."),
        },
        _ => {}
    }
    if let [flag, reference] = args {
        if flag == "--status" {
            return Ok(Request::Status { reference });
        }
    }
    let Some(id) = args.first().filter(|id| !id.starts_with('-')) else {
        return fail("Expected an integration command. See zodchi flow integrate --help.");
    };
    let mut reference = None;
    let mut from = None;
    let mut checks = Vec::new();
    let mut i = 1;
    while i < args.len() {
        let Some(value) = args.get(i + 1).filter(|v| !v.is_empty()) else {
            return fail(format!("Missing value for {}.", args[i]));
        };
        match args[i].as_str() {
            "--onto" if reference.is_none() => reference = Some(value.as_str()),
            "--from" if from.is_none() => from = Some(value.as_str()),
            "--check" => checks.push(value.clone()),
            _ => return fail(format!("Unexpected integration option {}.", args[i])),
        }
        i += 2;
    }
    let Some(reference) = reference else {
        return fail("Integration requires --onto <ref>.");
    };
    Ok(Request::Integrate {
        id,
        reference,
        from,
        checks,
    })
}

/// Never accept a branch, tag, or malformed name in a ref-mutating operation.
pub(crate) fn validate_ref(git: &Git, reference: &str) -> Result<()> {
    if !reference.starts_with("refs/zodchi/integration/")
        || reference == "refs/zodchi/integration/"
        || git.run(&["check-ref-format", reference]).is_err()
    {
        return fail("The integration ref must be a valid ref under refs/zodchi/integration/.");
    }
    Ok(())
}

/// Run only the integration check group against the exact overlaid tree. The
/// caller journals the returned receipt before attempting the ref update.
fn check_plan(
    home: &Path,
    git: &Git,
    source: &Source,
    tree: &str,
    overrides: &[String],
) -> Result<()> {
    let paths = ProjectPaths::new(home, git)?;
    let mut args = source.args.clone();
    args.checks = overrides.to_vec();
    args.verify.clear();
    let plan = verify::Plan::load(git, tree, &args, &paths)?;
    if plan.checks.is_empty() {
        return fail("No integration checks are configured.");
    }
    Ok(())
}

pub(crate) fn check_tree(
    home: &Path,
    git: &Git,
    source: &Source,
    journal: &mut Journal,
    step: &str,
    tree: &str,
    overrides: &[String],
) -> Result<Value> {
    let paths = ProjectPaths::new(home, git)?;
    let mut args = source.args.clone();
    args.checks = overrides.to_vec();
    args.verify.clear();
    let plan = verify::Plan::load(git, tree, &args, &paths)?;
    if plan.checks.is_empty() {
        return fail("No integration checks are configured.");
    }
    let attempt = journal.attempt(step);
    let checks = TreeChecks {
        paths: &paths,
        plan: &plan,
        commands: (plan.check_source, &plan.checks),
        limit: Duration::from_secs_f64(args.check_timeout_min * 60.0),
    };
    match checks.run(home, git, journal, step, tree, attempt)? {
        CheckOutcome::Finished { checkout, evidence } => Ok(json!({
            "ok": checks::passed(&evidence), "tree": tree,
            "checkout": checkout, "evidence": evidence,
        })),
        CheckOutcome::Unknown(why) => fail(format!("Integration check outcome is unknown: {why}")),
    }
}

pub(crate) struct TreeChecks<'a> {
    pub paths: &'a ProjectPaths,
    pub plan: &'a verify::Plan,
    pub commands: (&'a str, &'a [String]),
    pub limit: Duration,
}

enum TreeCheckAdmission<'a> {
    Production(&'a Path),
    #[cfg(test)]
    Explicit {
        home: &'a Path,
        selection: (
            &'a [std::path::PathBuf],
            bool,
            Option<&'a std::ffi::OsStr>,
            bool,
        ),
    },
}

impl TreeChecks<'_> {
    pub(crate) fn run(
        &self,
        home: &Path,
        git: &Git,
        journal: &mut Journal,
        step: &str,
        tree: &str,
        attempt: u32,
    ) -> Result<CheckOutcome> {
        self.run_with(
            TreeCheckAdmission::Production(home),
            git,
            journal,
            step,
            tree,
            attempt,
        )
    }

    fn run_with(
        &self,
        admission: TreeCheckAdmission<'_>,
        git: &Git,
        journal: &mut Journal,
        step: &str,
        tree: &str,
        attempt: u32,
    ) -> Result<CheckOutcome> {
        let logs = journal.file(&format!("logs/{step}"));
        let batch = CheckBatch {
            step,
            round: 1,
            attempt,
            tree,
            head: None,
            logs: &logs,
            limit: self.limit,
            environment: CommandEnvironment {
                repo: Some(&git.root),
                extra: Some(&self.plan.project().env),
            },
            checks: self.commands,
            verify: ("integration.verify", &[]),
        };
        let (outcome, _) = match admission {
            TreeCheckAdmission::Production(home) => batch.run_admitted(
                home,
                journal,
                self.paths,
                &self.plan.project().cache,
                Some(self.plan),
                (&[], &[]),
                &[],
                |staging: &Path| git.checkout_for_checks(tree, staging),
            ),
            #[cfg(test)]
            TreeCheckAdmission::Explicit { home, selection } => batch.run_admitted_in(
                home,
                journal,
                self.paths,
                &self.plan.project().cache,
                Some(self.plan),
                (&[], &[]),
                &[],
                selection,
                |staging: &Path| git.checkout_for_checks(tree, staging),
            ),
        }?;
        Ok(outcome)
    }
}

fn project() -> Result<Git> {
    let cwd = std::env::current_dir()?;
    let git = Git::new(&cwd);
    let root = git.run(&["rev-parse", "--show-toplevel"])?;
    Ok(Git::new(Path::new(root.trim())))
}

fn state_dir(home: &Path, git: &Git, reference: &str) -> Result<std::path::PathBuf> {
    let root = std::fs::canonicalize(&git.root)?;
    let key = zodchi_core::util::sha256_hex(format!("{}\n{}", root.display(), reference));
    let dir = home.join("integrations").join(key);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn save(dir: &Path, state: &Value) -> Result<()> {
    zodchi_core::util::write_json_atomic(&dir.join("state.json"), state)
}

pub(crate) fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key].as_str().ok_or_else(|| {
        zodchi_core::util::GatewayError(format!("Integration record missing {key}."))
    })
}

/// Run manual integration or access a durable branch queue.
///
/// `integrate --enqueue <run-id> --onto refs/heads/<branch>` records an approval.
/// `integrate --queue-status refs/heads/<branch>` lists queued approvals in order.
/// `integrate --drain refs/heads/<branch>` checks the next queued approval.
/// `integrate --withdraw <run-id> --onto refs/heads/<branch> --reason <text>` removes an admission.
pub fn integrate(args: &[String]) -> Result<zodchi_flow_engine::boundary::Exit> {
    let is_status = args
        .first()
        .is_some_and(|arg| matches!(arg.as_str(), "--status" | "--queue-status"));
    let result = integrate_inner(args);
    Ok(match result {
        Ok(value) => zodchi_flow_engine::boundary::Exit {
            code: if !is_status
                && matches!(
                    value
                        .get("candidateOutcome")
                        .unwrap_or(&value["status"])
                        .as_str(),
                    Some("red" | "blocked")
                ) {
                2
            } else {
                0
            },
            result: value,
        },
        Err(error) => zodchi_flow_engine::boundary::Exit {
            code: 2,
            result: json!({"status":"blocked", "reason":error.0}),
        },
    })
}

fn integrate_inner(args: &[String]) -> Result<Value> {
    let request = parse(args)?;
    let git = project()?;
    let home = zodchi_core::config::Config::new(None)?.home;
    integrate_request(&git, &home, request)
}

/// Integrate one approved wave candidate onto the wave's private ref. The first
/// call creates the ref from the wave's base; later calls must find that same
/// base recorded, so a foreign record for the ref is refused.
pub(crate) fn integrate_run(
    home: &Path,
    repo: &Path,
    id: &str,
    reference: &str,
    base: &str,
    checks: &[String],
) -> Result<Value> {
    let git = Git::new(repo);
    validate_ref(&git, reference)?;
    let recorded =
        zodchi_core::util::read_stored(&state_dir(home, &git, reference)?.join("state.json"));
    let from = match &recorded {
        None => Some(base),
        Some(state) if state["base"] == base => None,
        Some(_) => return fail(format!("{reference} records a different base than {base}.")),
    };
    integrate_request(
        &git,
        home,
        Request::Integrate {
            id,
            reference,
            from,
            checks: checks.to_vec(),
        },
    )
}

/// The current tip of a recorded integration ref, or none before its first integration.
pub(crate) fn recorded_tip(home: &Path, repo: &Path, reference: &str) -> Result<Option<String>> {
    let git = Git::new(repo);
    validate_ref(&git, reference)?;
    if zodchi_core::util::read_stored(&state_dir(home, &git, reference)?.join("state.json"))
        .is_none()
    {
        return Ok(None);
    }
    git.rev(reference).map(Some)
}

// Only discard an unpublished half-step. If the ref moved, retain the intent
// as evidence and fail closed for an owner to inspect.
fn discard_pending(git: &Git, dir: &Path, reference: &str, state: &mut Value) -> Result<()> {
    let checked = state["integrated"]
        .as_array()
        .and_then(|items| items.last())
        .and_then(|item| item["commit"].as_str())
        .unwrap_or(field(state, "base")?);
    if git.rev(reference)? != checked {
        return fail("Integration ref moved; the pending record was retained.");
    }
    state["pending"] = Value::Null;
    save(dir, state)
}

pub(crate) fn integrate_request(git: &Git, home: &Path, request: Request<'_>) -> Result<Value> {
    use crate::candidate::{approved_candidate, moved_application, Application};
    use zodchi_core::util::read_stored;
    use zodchi_flow_engine::boundary::cut;
    let reference = match &request {
        Request::Status { reference } | Request::Integrate { reference, .. } => *reference,
        Request::Enqueue { id, target } => {
            return branch_integration::enqueue(git, home, id, target)
        }
        Request::QueueStatus { target } => return branch_integration::status(git, home, target),
        Request::Drain { target } => return branch_integration::drain(git, home, target),
        Request::Withdraw { id, target, reason } => {
            return branch_integration::withdraw(git, home, target, id, reason);
        }
        Request::ResolveHead {
            id,
            target,
            replacement,
            reason,
        } => {
            return branch_integration::resolve_head(git, home, target, id, *replacement, reason);
        }
    };
    let (git, home) = (Git::new(&git.root), home.to_path_buf());
    validate_ref(&git, reference)?;
    let dir = state_dir(&home, &git, reference)?;
    let _lock = Journal::lock_directory(dir.join("lock"))?;
    let mut state = read_stored(&dir.join("state.json")).unwrap_or(Value::Null);
    if let Request::Status { .. } = request {
        if state.is_null() {
            return fail("No integration record exists for this ref.");
        }
        let tip = git.rev(reference)?;
        let checked_tip = state["integrated"]
            .as_array()
            .and_then(|items| items.last())
            .and_then(|item| item["commit"].as_str())
            .unwrap_or(field(&state, "base")?)
            .to_owned();
        state["tip"] = json!(tip);
        let pending = &state["pending"];
        let checked_pending = pending["receipt"]["ok"] == true
            && pending["commit"].as_str() == Some(tip.as_str())
            && pending["tree"].is_string()
            && pending["receipt"]["tree"] == pending["tree"]
            && git.rev(&format!("{tip}^{{tree}}")).ok().as_deref() == pending["tree"].as_str()
            && pending["parent"].as_str().is_some_and(|parent| {
                parent == tip || git.rev(&format!("{tip}^")).ok().as_deref() == Some(parent)
            });
        if checked_pending {
            state["checkedTip"] = json!(tip);
            state["status"] = json!("pending");
            state["reason"] = json!("Checked integration ref is awaiting finalization.");
        } else if tip != checked_tip {
            state["checkedTip"] = json!(checked_tip);
            state["status"] = json!("drift");
            state["reason"] = json!("Integration ref differs from its last checked tip.");
        } else {
            state["checkedTip"] = json!(checked_tip);
        }
        return Ok(state);
    }
    let Request::Integrate {
        id, from, checks, ..
    } = request
    else {
        unreachable!()
    };
    let (mut journal, run) = Journal::open(&home, id)?;
    let _run_lock = journal.lock()?;
    journal.load()?;
    let repo = std::fs::canonicalize(Path::new(field(&run, "repo")?))?;
    if repo != std::fs::canonicalize(&git.root)? {
        return fail("Candidate belongs to a different repository.");
    }
    let mut source = Source::load(&home, &git.root, id)?;
    source.args.allow_owner_check_changes(journal.events());
    let candidate = approved_candidate(&source, &git, id)?;
    if state.is_null() {
        if git.rev(reference).is_ok() {
            return fail("Integration ref exists without a Zodchi integration record.");
        }
        let base = git.rev(&format!("{}^{{commit}}", from.unwrap_or("HEAD")))?;
        state = json!({"reference":reference, "base":base, "integrated":[], "lastRed":null, "pending":null, "initializing":true, "creatorRunId":id});
        save(&dir, &state)?;
    } else if let Some(from) = from {
        let creator = state["creatorRunId"]
            .as_str()
            .or_else(|| {
                state["integrated"]
                    .as_array()
                    .and_then(|items| items.first())
                    .and_then(|item| item["runId"].as_str())
            })
            .or_else(|| state["pending"]["runId"].as_str());
        if creator != Some(id) || git.rev(&format!("{from}^{{commit}}"))? != field(&state, "base")?
        {
            return fail(
                "--from is only valid for the original integration and its recorded base.",
            );
        }
    }
    if state["initializing"] == true {
        let base = field(&state, "base")?;
        match git.rev(reference) {
            Ok(tip) if tip == base => {}
            Ok(_) => return fail("Integration ref changed during initialization."),
            Err(_) => {
                git.run(&["update-ref", reference, base, ""])?;
            }
        }
        state["initializing"] = json!(false);
        save(&dir, &state)?;
    }
    if let Some(record) = state["integrated"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["runId"] == id))
        .cloned()
    {
        let tip = git.rev(reference)?;
        let expected = state["integrated"]
            .as_array()
            .and_then(|items| items.last())
            .and_then(|item| item["commit"].as_str())
            .unwrap_or(field(&state, "base")?);
        if tip != expected {
            return fail("Integration ref moved outside the recorded queue.");
        }
        state["tip"] = json!(tip);
        state["candidateOutcome"] = json!("green");
        state["result"] = record;
        return Ok(state);
    }
    if !state["pending"].is_null() && state["pending"]["runId"] != id {
        return fail("Another integration was interrupted; resume it first.");
    }
    if state["pending"].is_null() {
        let tip = git.rev(reference)?;
        let expected = state["integrated"]
            .as_array()
            .and_then(|a| a.last())
            .and_then(|v| v["commit"].as_str())
            .unwrap_or(field(&state, "base")?);
        if tip != expected {
            return fail("Integration ref moved outside the recorded queue.");
        }
        let Application {
            parent,
            commit,
            tree,
        } = if tip == candidate.base {
            Application {
                parent: tip,
                commit: candidate.commit.clone(),
                tree: candidate.tree.clone(),
            }
        } else {
            moved_application(
                &git,
                &source.args.repo_norm,
                &candidate.base,
                &tip,
                &candidate.commit,
                &candidate.tree,
                &candidate.paths,
                &journal.file("tmp"),
            )?
        };
        check_plan(&home, &git, &source, &tree, &checks)?;
        state["pending"] = json!({"runId":id, "parent":parent, "commit":commit, "tree":tree, "checks":checks, "step":format!("integration-check-{:016x}", rand::random::<u64>()), "receipt":null});
        save(&dir, &state)?;
        journal.append(json!({"kind":"integration intent", "step":"integrate candidate", "reference":reference, "plan":state["pending"]}))?;
    } else if state["pending"]["checks"] != json!(checks) {
        return fail("Resume the integration with the same check overrides.");
    }
    if state["pending"]["receipt"].is_null() {
        let (tree, step) = match (
            state["pending"]["tree"].as_str(),
            state["pending"]["step"].as_str(),
        ) {
            (Some(tree), Some(step)) => (tree.to_owned(), step.to_owned()),
            _ => {
                discard_pending(&git, &dir, reference, &mut state)?;
                return fail("Invalid pending integration check.");
            }
        };
        let receipt = match check_tree(&home, &git, &source, &mut journal, &step, &tree, &checks) {
            Ok(receipt) => receipt,
            Err(error) => {
                discard_pending(&git, &dir, reference, &mut state)?;
                return Err(error);
            }
        };
        state["pending"]["receipt"] = receipt.clone();
        save(&dir, &state)?;
        journal.append(json!({"kind":"integration check done", "step":"integration check", "reference":reference, "receipt":receipt}))?;
        cut("integration check");
    }
    let pending = state["pending"].clone();
    if pending["receipt"]["ok"] != true {
        let checked = state["integrated"]
            .as_array()
            .and_then(|items| items.last())
            .and_then(|item| item["commit"].as_str())
            .unwrap_or(field(&state, "base")?);
        if git.rev(reference)? != checked {
            return fail("Integration ref moved; the pending record was retained.");
        }
        state["lastRed"] = pending;
        state["pending"] = Value::Null;
        state["status"] = json!("red");
        state["reason"] = json!("Integration checks failed; the ref was not moved.");
        save(&dir, &state)?;
        journal.append(json!({"kind":"integration red", "step":"integrate candidate", "reference":reference, "attempt":state["lastRed"]}))?;
        return Ok(state);
    }
    let (parent, commit, tree) = match (
        pending["parent"].as_str(),
        pending["commit"].as_str(),
        pending["tree"].as_str(),
    ) {
        (Some(parent), Some(commit), Some(tree)) => (parent, commit, tree),
        _ => {
            discard_pending(&git, &dir, reference, &mut state)?;
            return fail("Invalid pending integration intent.");
        }
    };
    // A persisted intent is not enough to publish: bind the green receipt to
    // the actual commit and its parent before either moving or accepting a ref.
    let checked = state["integrated"]
        .as_array()
        .and_then(|items| items.last())
        .and_then(|item| item["commit"].as_str())
        .unwrap_or(field(&state, "base")?);
    if parent != checked
        || pending["receipt"]["tree"].as_str() != Some(tree)
        || git.rev(&format!("{commit}^{{tree}}")).ok().as_deref() != Some(tree)
        || (commit != parent && git.rev(&format!("{commit}^")).ok().as_deref() != Some(parent))
    {
        discard_pending(&git, &dir, reference, &mut state)?;
        return fail("Pending integration does not match its checked tree and parent.");
    }
    let tip = git.rev(reference)?;
    if tip == parent && tip != commit {
        git.run(&[
            "update-ref",
            "-m",
            "zodchi: integrate candidate",
            reference,
            commit,
            parent,
        ])?;
    } else if tip != commit {
        return fail("Integration ref moved before the checked commit could be published.");
    }
    cut("integration ref");
    state["integrated"]
        .as_array_mut()
        .ok_or_else(|| zodchi_core::util::GatewayError("Invalid integration history.".into()))?
        .push(pending.clone());
    state["pending"] = Value::Null;
    state["status"] = json!("green");
    state["reason"] = Value::Null;
    state["tip"] = json!(commit);
    save(&dir, &state)?;
    journal.append(json!({"kind":"integration done", "step":"integrate candidate", "reference":reference, "result":pending}))?;
    Ok(state)
}

/// Fast-forward the checked-out branch to a recorded green integration tip.
pub fn land(args: &[String]) -> Result<zodchi_flow_engine::boundary::Exit> {
    Ok(match land_inner(args) {
        Ok(value) => zodchi_flow_engine::boundary::Exit {
            code: 0,
            result: value,
        },
        Err(error) => zodchi_flow_engine::boundary::Exit {
            code: 2,
            result: json!({"status":"blocked", "reason":error.0}),
        },
    })
}

fn land_inner(args: &[String]) -> Result<Value> {
    let request = parse_land(args)?;
    let git = project()?;
    let home = zodchi_core::config::Config::new(None)?.home;
    land_request(&git, &home, request)
}

/// Land a finished wave: the same fast-forward as `flow land`, in the wave's repository.
pub(crate) fn land_run(
    home: &Path,
    repo: &Path,
    reference: &str,
    expect: &str,
    tip: &str,
) -> Result<Value> {
    land_request(
        &Git::new(repo),
        home,
        LandRequest {
            reference,
            expect: Some(expect),
            tip: Some(tip),
            queue_target: None,
        },
    )
}

pub(crate) fn land_request(git: &Git, home: &Path, request: LandRequest<'_>) -> Result<Value> {
    if let (Some(target), Some(tip)) = (request.queue_target, request.tip) {
        return branch_integration::land(git, home, target, request.reference, tip);
    }
    validate_ref(git, request.reference)?;
    let dir = state_dir(home, git, request.reference)?;
    let _lock = Journal::lock_directory(dir.join("lock"))?;
    let mut state = zodchi_core::util::read_stored(&dir.join("state.json")).ok_or_else(|| {
        zodchi_core::util::GatewayError("No integration record exists for this ref.".into())
    })?;
    if state["status"] != "green" || !state["pending"].is_null() {
        return fail("The last integration is not green or an integration is pending.");
    }
    let tip = git.rev(request.reference)?;
    let integrated = state["integrated"].as_array().ok_or_else(|| {
        zodchi_core::util::GatewayError("No green integration is recorded.".into())
    })?;
    let recorded = integrated
        .last()
        .and_then(|v| v["commit"].as_str())
        .ok_or_else(|| {
            zodchi_core::util::GatewayError("No green integration is recorded.".into())
        })?;
    if tip != recorded {
        return fail("Integration ref differs from its checked tip.");
    }
    if request.tip.is_some_and(|reviewed| reviewed != tip) {
        return fail("Integration ref differs from the reviewed tip.");
    }
    let branch = git.branch()?.ok_or_else(|| {
        zodchi_core::util::GatewayError("Landing requires a checked-out branch.".into())
    })?;
    let head = git.rev(&branch)?;
    if let Some(expect) = request.expect {
        if git.rev(&format!("{expect}^{{commit}}"))? != head {
            return fail("The branch does not match --expect.");
        }
    }
    if git
        .run(&["merge-base", "--is-ancestor", &head, &tip])
        .is_err()
    {
        return fail("The branch tip is not an ancestor of the integration tip.");
    }
    if !git.dirty()?.is_empty() {
        return fail("Landing requires a clean checkout.");
    }
    git.run(&["merge", "--ff-only", "--no-edit", &tip])?;
    // Keep the landed tip when the queue grows. It identifies the landed prefix of `integrated`.
    let count = integrated.len();
    state["landed"] = json!({"branch": branch, "commit": tip, "count": count});
    save(&dir, &state)?;
    Ok(json!({"status":"landed", "branch":branch, "commit":tip, "reference":request.reference}))
}

#[cfg(test)]
mod tests {
    use super::{parse, parse_land, Request};

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn integration_options_keep_check_order_and_reject_duplicates() {
        let input = args(&[
            "run",
            "--onto",
            "refs/zodchi/integration/a",
            "--check",
            "one",
            "--check",
            "two",
            "--from",
            "base",
        ]);
        let Request::Integrate {
            id,
            reference,
            from,
            checks,
        } = parse(&input).unwrap()
        else {
            panic!("wrong request")
        };
        assert_eq!(
            (id, reference, from),
            ("run", "refs/zodchi/integration/a", Some("base"))
        );
        assert_eq!(checks, ["one", "two"]);
        assert!(parse(&args(&["run", "--onto", "a", "--onto", "b"])).is_err());
        assert!(parse(&args(&["run", "--check"])).is_err());
    }

    #[test]
    fn land_accepts_only_a_ref_and_optional_expectation() {
        let input = args(&["refs/zodchi/integration/a", "--expect", "abc"]);
        let request = parse_land(&input).unwrap();
        assert_eq!(
            (request.reference, request.expect),
            ("refs/zodchi/integration/a", Some("abc"))
        );
        assert!(parse_land(&args(&["--expect", "abc"])).is_err());
        assert!(parse_land(&args(&["ref", "--expect", ""])).is_err());
    }
}

#[cfg(test)]
#[path = "integrate/admitted_tests.rs"]
mod admitted_tests;
