use super::*;

#[path = "execution/worker_startup.rs"]
mod worker_startup_support;
pub(super) use worker_startup_support::worker_startup;
use worker_startup_support::{launch_if_inactive, record_worker_entry, report_launch};

#[derive(Debug, PartialEq, Eq)]
enum ResumeDispatch {
    Status,
    Detached,
    Foreground,
}

fn choose_resume_dispatch(
    detach: bool,
    rerun: Option<&str>,
    mut active: impl FnMut() -> bool,
    has_saved_result: impl FnOnce() -> bool,
) -> ResumeDispatch {
    if active() && rerun.is_none() {
        ResumeDispatch::Status
    } else if detach && !has_saved_result() && !active() {
        ResumeDispatch::Detached
    } else {
        ResumeDispatch::Foreground
    }
}

pub(super) fn dispatch_shutdown_locked<S>(
    state: &mut S,
    repair: impl FnOnce(&mut S) -> Result<Option<Exit>>,
    legacy: impl FnOnce(&mut S) -> Result<Option<Exit>>,
) -> Result<Option<Exit>> {
    match repair(state)? {
        Some(exit) => Ok(Some(exit)),
        None => legacy(state),
    }
}

fn after_shutdown(
    shutdown: Result<Option<Exit>>,
    next: impl FnOnce() -> Result<Exit>,
) -> Result<Exit> {
    match shutdown? {
        Some(exit) => Ok(exit),
        None => next(),
    }
}

pub(crate) fn launch_start(journal: &Journal, id: &str) -> Result<Exit> {
    let pinned = crate::codex_origin::pin_launch(&Config::new(None)?.home, id)?;
    let mut exit = launch(journal, id, None)?;
    if pinned && exit.code == 0 {
        exit.result["notifications"] = json!("origin-pinned");
    }
    Ok(exit)
}

/// Start a wave's reconciler as a detached worker. It is never a paid worker: packages start their own.
pub(crate) fn launch_wave(journal: &Journal, id: &str) -> Result<Exit> {
    boundary::launch(
        journal,
        id,
        None,
        |_| false,
        zodchi_flow_code_package::wave::status,
    )
}

/// Resume a wave's reconciler in the background unless it has nothing to do (finished, and its target did not
/// move) or is still live.
pub(crate) fn resume_wave(id: &str) -> Result<Exit> {
    let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    if run["workflow"] != "wave" {
        return fail(format!("{id} is not a wave"));
    }
    if !zodchi_flow_code_package::wave::prepare_resume(id)? {
        return zodchi_flow_code_package::wave::status(id);
    }
    launch_wave(&journal, id)
}

/// The wave's final review: a branch-review in the reconciler's process.
pub(super) fn wave_review(args: &Value) -> Result<Exit> {
    zodchi_flow_branch_review::start(args, None, crate::registry::require_workflow)
}

/// The wave's package resume: detached, so the reconciler never waits for a package.
pub(crate) fn resume_wave_package(id: &str) -> Result<Exit> {
    resume(crate::code_package::WORKFLOW, id, None, None, true)
}

pub(super) fn wave_worker(journal: &Journal, id: &str) -> Result<Exit> {
    let exit = zodchi_flow_code_package::wave::reconcile_locked(id, WAVE_HOOKS).unwrap_or_else(|error| Exit {
        result: json!({ "runId": id, "status": "stopped", "stoppedAt": "worker", "infra": error.0 }), code: 2,
    });
    journal.write_value("worker-result.json", &exit.result)?;
    Ok(exit)
}

pub(super) fn launch(journal: &Journal, id: &str, rerun: Option<&str>) -> Result<Exit> {
    report_launch(journal, id, rerun, |journal, id, rerun| {
        boundary::launch(
            journal,
            id,
            rerun,
            |run| registry::for_run(run).is_some_and(|entry| entry.allows_paid_worker),
            status,
        )
    })
}

pub fn extend_budget(id: &str, options: &[String]) -> Result<Exit> {
    let (pairs, remainder) = options.as_chunks::<2>();
    if pairs.is_empty() || !remainder.is_empty() {
        return fail(crate::USAGE);
    }
    let mut calls = None;
    let mut minutes = None;
    for [option, value] in pairs {
        let destination = match option.as_str() {
            "--add-calls" => &mut calls,
            "--add-minutes" => &mut minutes,
            _ => return fail(crate::USAGE),
        };
        let amount = value
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                GatewayError("Budget additions must be positive whole numbers.".into())
            })?;
        if destination.replace(amount).is_some() {
            return fail(crate::USAGE);
        }
    }
    budget::extend(id, calls, minutes, |run| {
        registry::for_run(run).is_some_and(|entry| entry.allows_budget_extension)
    })
}

pub(super) fn refused_rerun(
    journal: &Journal,
    id: &str,
    rerun: Option<&str>,
) -> Result<Option<Exit>> {
    if rerun.is_none() || safety_block(&journal.snapshot()?).is_none() {
        return Ok(None);
    }
    let mut exit = handoff(id)?;
    exit.code = 2;
    exit.result["reason"] = json!("The provider blocked this frozen request for safety. Its recorded receipts are available for inspection.");
    Ok(Some(exit))
}

pub fn resume(
    workflow: &str,
    id: &str,
    given: Option<&Value>,
    rerun: Option<&str>,
    detach: bool,
) -> Result<Exit> {
    resume_with_approval(workflow, id, given, None, rerun, detach)
}

pub fn resume_with_approval(
    workflow: &str,
    id: &str,
    given: Option<&Value>,
    approval: Option<&Value>,
    rerun: Option<&str>,
    detach: bool,
) -> Result<Exit> {
    let (mut journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    let bound = run["workflow"] == "code-package" && run["ownerDelivery"]["host"] == "codex";
    if run["workflow"] != workflow {
        return zodchi_core::util::fail(format!("Run {id} belongs to {}.", run["workflow"]));
    }
    if let Some(given) = given {
        if workflow == crate::release_sequence::NAME
            && given
                .as_object()
                .is_some_and(|fields| fields.len() == 1 && fields.contains_key("linuxReceipt"))
        {
            if detach || approval.is_some() {
                return fail("Attach the Linux receipt without --detach or --resume-approval.");
            }
            return crate::release_sequence::resume(id, Some(given), rerun);
        }
        if !args_match(&run["inputs"], given) {
            return zodchi_core::util::fail(format!(
                "The args differ from those run {id} started with."
            ));
        }
    }
    let delivery_only =
        bound && detach && rerun.is_none() && journal.finished(&journal.snapshot()?);
    let shutdown = if delivery_only {
        Ok(None)
    } else {
        resume_shutdown(&mut journal, &run, id, rerun)
    };
    after_shutdown(shutdown, || {
        if approval.is_some()
            || (!delivery_only
                && zodchi_flow_engine::external_wait::checkpoint(&journal.snapshot()?)
                    .is_some_and(|wait| wait["stopReason"] == "timed_out"))
        {
            let still_expired = {
                let _lock = journal.lock()?;
                journal.load()?;
                if let Some(approval) = approval {
                    zodchi_flow_engine::external_wait::approve_extension(
                        &mut journal,
                        &run,
                        id,
                        approval,
                        now_ms(),
                    )?;
                }
                zodchi_flow_engine::external_wait::checkpoint(journal.events())
                    .is_some_and(|wait| wait["stopReason"] == "timed_out")
            };
            if still_expired {
                return status(id);
            }
        }
        if delivery_only {
            return launch(&journal, id, None);
        }
        if let Some(exit) = refused_rerun(&journal, id, rerun)? {
            return Ok(exit);
        }
        let saved = if bound {
            rerun.is_none() && journal.finished(&journal.snapshot()?)
        } else {
            journal.file("result.json").is_file()
        };
        match choose_resume_dispatch(detach, rerun, || journal.active(), || saved) {
            ResumeDispatch::Status => status(id),
            ResumeDispatch::Detached => {
                match launch_if_inactive(&journal, id, rerun, detach, launch)? {
                    Some(exit) => Ok(exit),
                    None if journal.active() => status(id),
                    None => registry::resume(workflow, id, given, rerun).map(cleanup::after_run),
                }
            }
            ResumeDispatch::Foreground if bound && detach => status(id),
            ResumeDispatch::Foreground => {
                registry::resume(workflow, id, given, rerun).map(cleanup::after_run)
            }
        }
    })
}

pub fn worker(id: &str, rerun: Option<&str>) -> Result<Exit> {
    zodchi_core::job::mark_flow_worker();
    let home = Config::new(None)?.home;
    let (mut journal, run) = Journal::open(&home, id)?;
    if run["workflow"] == "code-package" {
        let pid = std::process::id();
        if let Some(start) = zodchi_core::process::process_start(pid) {
            let _ = record_worker_entry(&journal, pid, &start);
        }
    }
    if run["workflow"] == "code-package"
        && run["ownerDelivery"]["host"] == "codex"
        && rerun.is_none()
        && journal.finished(&journal.snapshot()?)
    {
        let sweep =
            || crate::codex_origin::tick(&home, id, zodchi_core::process::run, |_, _, _| None);
        if let Err(error) = sweep() {
            if error.0 != "Could not acquire the owner delivery lock." {
                return Err(error);
            }
            // The previous worker may have died before publishing the lock owner.
            thread::sleep(zodchi_flow_engine::journal::OWNERLESS_LOCK_GRACE);
            let _ = sweep()?;
        }
        return status(id);
    }
    let _delivery = crate::codex_origin::delivery_loop(&home, id)?;
    if run["workflow"] == "wave" && rerun.is_none() {
        return wave_worker(&journal, id);
    }
    let shutdown = resume_shutdown(&mut journal, &run, id, rerun);
    after_shutdown(shutdown, || {
        if let Some(exit) = refused_rerun(&journal, id, rerun)? {
            return Ok(exit);
        }
        let exit = match registry::resume(run["workflow"].as_str().unwrap_or(""), id, None, rerun) {
            Ok(exit) => cleanup::after_run(exit),
            Err(error) => {
                let infra = registry::for_run(&run)
                    .and_then(|entry| entry.worker_error)
                    .map(str::to_owned)
                    .unwrap_or(error.0);
                Exit {
                    result: json!({ "runId": id, "status": "stopped", "stoppedAt": "worker", "infra": infra }),
                    code: 2,
                }
            }
        };
        journal.write_value("worker-result.json", &exit.result)?;
        Ok(exit)
    })
}

#[cfg(test)]
#[path = "detached_startup_tests.rs"]
mod detached_startup_tests;
#[cfg(test)]
#[path = "execution_rr_resume_dispatch_tests.rs"]
mod execution_rr_resume_dispatch_tests;
