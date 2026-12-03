use super::*;

fn post_expert_authorized(events: &[Value]) -> bool {
    events
        .iter()
        .any(|event| event["kind"] == "rerun" && event["answerType"] == "post-expert")
}

fn guard_post_expert(events: &[Value]) -> Result<()> {
    if post_expert_authorized(events) {
        return fail("Resume the authorized post-expert preservation before closing this run.");
    }
    Ok(())
}

pub(crate) fn stop_run(id: &str, reason: &str, cancel: bool) -> Result<Exit> {
    if reason.trim().is_empty() || reason.chars().count() > 500 {
        return fail("--reason must contain between 1 and 500 characters of text.");
    }
    let cfg = Config::new(None)?;
    let (mut journal, run) = Journal::open(&cfg.home, id)?;
    let events = journal.snapshot()?;
    guard_post_expert(&events)?;
    if journal.finished(&events) {
        return fail(format!("run {id} has finished"));
    }
    let live_error =
        |pid| format!("Run {id} is live (pid {pid}). Use zodchi flow cancel {id} --reason <text>.");
    if !cancel {
        if let Some((pid, _)) = journal.live_owner(None) {
            return fail(live_error(pid));
        }
    }
    let claim = registry::shutdown_claim(&run, id)?;
    let places = [
        (cfg.home.to_string_lossy().into_owned(), "<zodchi-home>"),
        (run["repo"].as_str().unwrap_or("").to_owned(), "<repo>"),
    ];
    let reason = input::scrub(&cfg, reason.trim(), &places)?;
    let Some(_shutdown) = cleanup::lock_shutdown(&journal)? else {
        return fail(format!("Another command is closing run {id}."));
    };

    let deadline = Instant::now() + Duration::from_secs(60);
    let lock = loop {
        if let Some((pid, owner)) = journal.live_owner(None) {
            if !cancel {
                return fail(live_error(pid));
            }
            if Instant::now() >= deadline {
                return fail(format!(
                    "Run {id} is still live (pid {pid}) after waiting 60 seconds."
                ));
            }
            cancel_worker(
                &journal,
                claim.as_ref(),
                id,
                (pid, &owner),
                &reason,
                deadline,
            )?;
        }
        match journal.lock() {
            Ok(lock) if journal.live_owner(Some(std::process::id())).is_none() => break lock,
            Ok(_) => {} // A detached worker appeared before we took the lock.
            Err(error) => match journal.live_owner(None) {
                Some((pid, _)) if !cancel => return fail(live_error(pid)),
                Some(_) if Instant::now() < deadline => {}
                _ => return Err(error),
            },
        }
    };
    journal.load_for_shutdown()?;
    guard_post_expert(journal.events())?;
    let stored = journal.read_value("result.json");
    if journal::finished_event(journal.events(), stored.as_ref()).is_some() {
        return fail(format!("run {id} has finished"));
    }
    let request = match shutdown_request(&journal)? {
        Some(request) => request,
        None => {
            let request = json!({ "kind": "close requested", "at": iso(), "reason": reason, "cancel": cancel });
            journal.write_value(SHUTDOWN_REQUEST, &request)?;
            request
        }
    };
    let result = finish_shutdown(
        &mut journal,
        &run,
        id,
        claim.as_ref(),
        &request,
        stored.as_ref(),
    )?;
    drop(lock);
    Ok(cleanup::after_run(Exit { code: 0, result }))
}

pub(super) fn cancel_worker(
    journal: &Journal,
    claim: Option<&ShutdownClaim<'_>>,
    id: &str,
    (pid, owner): (u32, &Value),
    reason: &str,
    deadline: Instant,
) -> Result<()> {
    let start = owner["start"]
        .as_str()
        .filter(|start| !start.trim().is_empty())
        .ok_or_else(|| {
            GatewayError(format!(
                "Cannot verify the start time of run {id}'s worker (pid {pid})."
            ))
        })?;
    let events = journal.snapshot()?;
    guard_post_expert(&events)?;
    if journal.finished(&events) {
        return fail(format!("run {id} has finished"));
    }
    // A live worker owns events.jsonl. Record the event separately before signalling
    // and merge it into the event stream once the run lock has been recovered.
    if shutdown_request(journal)?.is_none() {
        journal.write_value(
            SHUTDOWN_REQUEST,
            &json!({
                "kind": "cancel requested", "at": iso(), "pid": pid, "reason": reason,
                "step": journal::last_state_event(&events).and_then(|event| event["step"].as_str()),
            }),
        )?;
        boundary::cut("flow cancel request");
    }

    let _claim_lock = if let Some(claim) = claim {
        std::fs::create_dir_all(&claim.dir)?;
        // A killed worker cannot release the legacy repository-wide claim lock. Wait
        // for claim writes to finish and hold the lock while signalling the worker.
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(Duration::from_secs(10));
        Some(cleanup::ClaimLock::wait(&claim.dir, wait)?)
    } else {
        None
    };
    let events = journal.snapshot()?;
    guard_post_expert(&events)?;
    if journal.finished(&events) {
        return fail(format!("run {id} has finished"));
    }
    if journal::live_pid(owner).is_none() {
        return Ok(());
    }
    let signal = stop_process(i64::from(pid), Some(start));
    while journal::live_pid(owner).is_some() {
        if signal == "unknown" {
            return fail(format!("Could not signal run {id}'s worker (pid {pid})."));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return fail(format!(
                "Run {id} is still live (pid {pid}) after waiting 60 seconds."
            ));
        }
        thread::sleep(remaining.min(Duration::from_millis(100)));
    }
    Ok(())
}

pub(super) fn shutdown_request(journal: &Journal) -> Result<Option<Value>> {
    if !journal.file(SHUTDOWN_REQUEST).try_exists()? {
        return Ok(None);
    }
    let request = journal
        .read_value(SHUTDOWN_REQUEST)
        .filter(|request| {
            matches!(
                request["kind"].as_str(),
                Some("cancel requested" | "close requested")
            ) && request["reason"].is_string()
                && request["at"].is_string()
        })
        .ok_or_else(|| GatewayError("The run's shutdown request is unreadable.".into()))?;
    Ok(Some(request))
}

pub(super) fn finish_shutdown(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    claim: Option<&ShutdownClaim<'_>>,
    request: &Value,
    stored: Option<&Value>,
) -> Result<Value> {
    guard_post_expert(journal.events())?;
    if request["kind"] == "cancel requested"
        && !journal
            .events()
            .iter()
            .any(|event| event["kind"] == "cancel requested")
    {
        let mut event = request.clone();
        event["requestedAt"] = request["at"].clone();
        journal.append(event)?;
    }
    let result = if let Some(closed) = journal
        .events()
        .iter()
        .rfind(|event| event["kind"] == "closed")
    {
        closed["result"].clone()
    } else {
        let worker = journal.read_value("worker-result.json");
        let prior = stored.or(worker.as_ref()).unwrap_or(&Value::Null);
        let shutdown = registry::for_run(run).and_then(|entry| entry.shutdown.as_ref());
        let step = journal
            .last_event()
            .and_then(|event| event["step"].as_str())
            .or_else(|| prior["stoppedAt"].as_str())
            .or_else(|| {
                journal
                    .events()
                    .iter()
                    .rev()
                    .find_map(|event| event["step"].as_str())
            })
            .unwrap_or("start");
        let findings = stored
            .and_then(|result| result.get("openFindings").cloned())
            .or_else(|| {
                shutdown
                    .and_then(|hooks| (hooks.findings)(journal.events()))
                    .map(|findings| json!(findings))
            })
            .or_else(|| prior.get("openFindings").cloned())
            .unwrap_or_else(|| json!([]));
        let mut result = json!({
            "runId": id, "workflow": run["workflow"], "version": run["version"],
            "status": "closed", "verdict": "closed", "approved": false,
            "stoppedAt": step, "reason": request["reason"],
            "openFindings": findings,
        });
        let files = shutdown.and_then(|hooks| (hooks.unknown_files)(journal, run));
        if let Some((step, paths)) = files {
            result["unknownOutcome"] = json!(step);
            result["unknownOutcomeFiles"] = paths;
        } else if let Some(step) = journal::unknown_model_step(journal.events()) {
            result["unknownOutcome"] = json!(step);
        }
        for key in ["candidate", "claimAdded"] {
            if let Some(value) = prior.get(key) {
                result[key] = value.clone();
            }
        }
        if let Some(hooks) =
            shutdown.filter(|_| stored.is_none_or(|result| result["candidate"].is_null()))
        {
            if let Some(candidate) = (hooks.candidate)(run, id) {
                result["candidate"] = candidate;
            }
        }
        // A cut worker can leave independently contained checks. Settle the recorded
        // processes before cleanup can remove their checkouts.
        checks::reap_unended(journal)?;
        let event = json!({ "kind": "closed", "step": result["stoppedAt"], "reason": request["reason"], "result": result });
        journal.append(event)?;
        result
    };
    if let Some(claim) = claim {
        if request["kind"] == "cancel requested" && claim.dir.join(".lock").try_exists()? {
            // Recover a cancel cut while it held the signalling lock before closing under the normal claim lock.
            drop(cleanup::ClaimLock::wait(
                &claim.dir,
                Duration::from_secs(120),
            )?);
        }
        claim.close(id)?;
    }
    boundary::cut("flow close claim");
    journal.write_value("result.json", &result)?;
    journal
        .append(json!({ "kind": "finished", "step": result["stoppedAt"], "verdict": "closed" }))?;
    zodchi_flow_engine::gateway::finish_writer_threads(journal);
    Ok(result)
}

pub(super) fn saved_shutdown(
    id: &str,
    result: Option<Value>,
    rerun: Option<&str>,
    code: u8,
) -> Result<Option<Exit>> {
    let Some(result) = result.filter(|result| result["verdict"] == "closed") else {
        return Ok(None);
    };
    if rerun.is_some() {
        return fail(format!("run {id} has finished"));
    }
    Ok(Some(Exit { code, result }))
}

pub(super) fn resume_shutdown(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    rerun: Option<&str>,
) -> Result<Option<Exit>> {
    resume_shutdown_with_claim(
        journal,
        run,
        id,
        rerun,
        |_, id| {
            let claim = registry::shutdown_claim(run, id)?;
            let path = claim.as_ref().map(|claim| claim.path());
            Ok((claim, path))
        },
        |claim| claim.1.as_deref(),
        |journal, claim, request, stored| {
            finish_shutdown(journal, run, id, claim.0.as_ref(), request, stored)
        },
    )
}

fn resume_shutdown_with_claim<C>(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    rerun: Option<&str>,
    pin_claim: impl FnOnce(&Value, &str) -> Result<C>,
    claim_path: impl FnOnce(&C) -> Option<&std::path::Path>,
    finish_legacy: impl FnOnce(&mut Journal, &C, &Value, Option<&Value>) -> Result<Value>,
) -> Result<Option<Exit>> {
    let Some(request) = shutdown_request(journal)? else {
        return Ok(None);
    };
    let code = if request["kind"] == "close requested" && request["cancel"] != true {
        0
    } else {
        2
    };
    let events = journal.snapshot()?;
    if post_expert_authorized(&events) {
        return Ok(None);
    }
    let stored = journal.read_value("result.json");
    if journal::finished_event(&events, stored.as_ref()).is_some() {
        return saved_shutdown(id, stored, rerun, code);
    }
    if journal.live_owner(Some(std::process::id())).is_some() {
        return status(id).map(Some);
    }
    let Some(_shutdown) = cleanup::lock_shutdown(journal)? else {
        return status(id).map(Some);
    };
    let lock = journal.lock()?;
    if journal.live_owner(Some(std::process::id())).is_some() {
        drop(lock);
        return status(id).map(Some);
    }
    journal.load_for_shutdown()?;
    if post_expert_authorized(journal.events()) {
        return Ok(None);
    }
    let stored = journal.read_value("result.json");
    if journal::finished_event(journal.events(), stored.as_ref()).is_some() {
        return saved_shutdown(id, stored, rerun, code);
    }
    let claim = pin_claim(run, id)?;
    let path = claim_path(&claim);
    let mut state = (journal, Some(lock));
    super::execution::dispatch_shutdown_locked(
        &mut state,
        |state| {
            let lock = state.1.take().expect("run lock");
            match finish_repair_shutdown_locked(state.0, lock, |journal| {
                ShutdownClaim::resume_repair_shutdown(
                    journal,
                    run,
                    id,
                    path,
                    &request,
                    stored.as_ref(),
                )
            })? {
                RepairShutdown::Handled(exit) => Ok(Some(exit)),
                RepairShutdown::Legacy(lock) => {
                    state.1 = Some(lock);
                    Ok(None)
                }
            }
        },
        |state| {
            let result = finish_legacy(state.0, &claim, &request, stored.as_ref())?;
            drop(state.1.take());
            Ok(Some(cleanup::after_run(Exit { code, result })))
        },
    )
}

#[allow(dead_code, reason = "repair shutdown is not wired in this package")]
pub(super) enum RepairShutdown {
    Legacy(journal::RunLock),
    Handled(Exit),
}

#[allow(dead_code, reason = "repair shutdown is not wired in this package")]
pub(super) fn finish_repair_shutdown_locked(
    journal: &mut Journal,
    lock: journal::RunLock,
    finish: impl FnOnce(&mut Journal) -> Result<Option<Exit>>,
) -> Result<RepairShutdown> {
    match finish(journal)? {
        None => Ok(RepairShutdown::Legacy(lock)),
        Some(exit) => {
            drop(lock);
            if exit.result["status"] == "closed" && exit.result.get("claimLeftOpen").is_none() {
                Ok(RepairShutdown::Handled(cleanup::after_run(exit)))
            } else {
                Ok(RepairShutdown::Handled(exit))
            }
        }
    }
}

#[cfg(test)]
#[path = "shutdown_rr_resume_tests.rs"]
mod shutdown_rr_resume_tests;
