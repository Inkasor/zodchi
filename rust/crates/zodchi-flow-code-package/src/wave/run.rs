//! Projection of package journals for the wave reconciler.
//!
//! A stopped or ambiguous package must not be treated as an interruption that
//! can safely be resumed. The caller decides how to journal an escalation.
//!
//! W3: approved nodes are integrated one at a time onto the wave's private ref
//! (`integrate.rs`), dependents start from the integration tip through an
//! explicit `args.base`, a red integration starts a charged rework attempt, and
//! a complete wave runs a full verification and an independent branch-review of
//! the tip before it is finished. `land` fast-forwards the target to that tip.

mod execution;
mod projection;

pub use self::execution::{prepare_resume, reconcile_locked};
use self::{
    execution::amendment_event,
    projection::{project_wave, report, status_report},
};
use super::{
    journal,
    state::{NodeState, Outcome, WORK_BUDGET},
};
use serde_json::{json, Value};
use std::path::Path;
use zodchi_core::config::Config;
use zodchi_core::util::{GatewayError, Result};
use zodchi_flow_engine::{
    boundary::Exit,
    git::Git,
    journal::{self as engine_journal, Journal},
};

/// The facade's effects. Package start and resume are detached and never wait
/// for a package; `review` runs a branch-review in this process.
#[derive(Clone, Copy)]
pub struct Hooks {
    pub start_package: fn(&Value) -> Result<Exit>,
    pub resume_package: fn(&str) -> Result<Exit>,
    pub review: fn(&Value) -> Result<Exit>,
}

/// Validate and pin a wave before starting its reconciler. The facade supplies
/// the same worker launcher it uses for detached package runs.
pub fn start(
    path: &str,
    detach: bool,
    launch: zodchi_flow_engine::boundary::Launch,
    hooks: Hooks,
) -> Result<Exit> {
    let path = Path::new(path);
    let plan = super::plan::load(path).map_err(GatewayError)?;
    let frozen = super::journal::freeze(path, &plan)?;
    let home = Config::new(None)?.home;
    let id = engine_journal::new_run_id();
    let journal = super::journal::create(&home, &id, frozen)?;
    if detach {
        launch(&journal, &id)
    } else {
        reconcile_locked(&id, hooks)
    }
}

/// One integration generation: the first is based on the frozen base; a
/// resume after the target moved starts another on a new ref from the new
/// target, and re-integrates every node there before the final gates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Generation {
    pub number: u64,
    pub base: String,
    pub reference: String,
}

pub(crate) fn integration_ref(wave: &str, number: u64) -> String {
    if number == 1 {
        format!("refs/zodchi/integration/{wave}")
    } else {
        format!("refs/zodchi/integration/{wave}-g{number}")
    }
}

pub(crate) fn generation(wave: &str, frozen: &Value, events: &[Value]) -> Result<Generation> {
    let mut current = Generation {
        number: 1,
        reference: integration_ref(wave, 1),
        base: frozen["baseCommit"]
            .as_str()
            .ok_or_else(|| GatewayError("Invalid frozen base commit".into()))?
            .to_owned(),
    };
    for event in events
        .iter()
        .filter(|event| event["kind"] == "wave-retarget" || event["kind"] == "wave-amend")
    {
        let base = event["base"].as_str().filter(|base| !base.is_empty());
        if event["generation"].as_u64() != Some(current.number + 1) || base.is_none() {
            return Err(GatewayError("Invalid wave retarget record".into()));
        }
        current = Generation {
            number: current.number + 1,
            base: base.unwrap().to_owned(),
            reference: integration_ref(wave, current.number + 1),
        };
    }
    Ok(current)
}

fn in_generation(event: &Value, kind: &str, generation: u64) -> bool {
    event["kind"] == kind && event["generation"] == generation
}

// Skipped amendments carry the prior checked tip and its landing record.
fn final_reference(wave: &str, events: &[Value], generation: u64) -> String {
    let mut number = generation;
    while number > 1
        && events
            .iter()
            .any(|e| in_generation(e, "wave-amend", number))
        && !events
            .iter()
            .any(|e| in_generation(e, "wave-integrate-done", number) && e["outcome"] == "green")
    {
        number -= 1;
    }
    integration_ref(wave, number)
}

#[test]
fn skipped_amendments_carry_the_last_green_reference() {
    let mut events = vec![
        json!({"kind":"wave-amend", "generation":2}),
        json!({"kind":"wave-integrate-done", "generation":2, "outcome":"red"}),
    ];
    assert_eq!(final_reference("w", &events, 2), integration_ref("w", 1));
    events.push(json!({"kind":"wave-amend", "generation":3}));
    assert_eq!(final_reference("w", &events, 3), integration_ref("w", 1));
    events.push(json!({"kind":"wave-integrate-done", "generation":3, "outcome":"green"}));
    assert_eq!(final_reference("w", &events, 3), integration_ref("w", 3));
}

fn final_events<'a>(events: &'a [Value], generation: u64, tip: &str) -> &'a [Value] {
    let start = events
        .iter()
        .rposition(|e| in_generation(e, "wave-final-retry", generation) && e["tip"] == tip)
        .map_or(0, |index| index + 1);
    &events[start..]
}

const FINAL_REVIEW_LIMIT: usize = 3;

// Only settled, explicitly non-approving verdicts count, including old journals.
fn review_rounds(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|e| {
            e["kind"] == "wave-review-done"
                && matches!(e["verdict"].as_str(), Some("changes_requested" | "blocked"))
        })
        .map(|e| {
            json!({"generation": e["generation"], "tip": e["tip"],
            "runId": e["runId"], "verdict": e["verdict"]})
        })
        .collect()
}

// At the limit, only the recorded expert amendment gets one further review.
fn final_review_allowed(events: &[Value], generation: u64) -> bool {
    if review_rounds(events).len() < FINAL_REVIEW_LIMIT {
        return true;
    }
    let exceptional_generation = events
        .iter()
        .find(|e| e["kind"] == "wave-amend" && e["expert"] == true)
        .is_some_and(|e| in_generation(e, "wave-amend", generation));
    exceptional_generation
        && !events.iter().any(|e| {
            in_generation(e, "wave-review-done", generation)
                || in_generation(e, "wave-final-retry", generation)
        })
}

// Called only after the current tip's verification passed and no review intent exists.
fn review_allowed_or_stop(
    journal: &mut Journal,
    generation: u64,
    tip: &str,
    already_stopped: bool,
) -> Result<bool> {
    if final_review_allowed(journal.events(), generation) {
        return Ok(true);
    }
    if !already_stopped {
        journal.append(json!({"kind":"wave-final-limit", "generation":generation, "tip":tip}))?;
    }
    Ok(false)
}

fn missing_retarget_review(events: &[Value], generation: u64, tip: &str) -> bool {
    events
        .iter()
        .any(|e| in_generation(e, "wave-retarget", generation))
        && !final_events(events, generation, tip)
            .iter()
            .any(|e| in_generation(e, "wave-review-intent", generation) && e["tip"] == tip)
}

fn review_findings(home: &Path, review: &Value) -> Option<Vec<Value>> {
    let id = review["runId"].as_str()?;
    let (journal, _) = Journal::open(home, id).ok()?;
    let result = journal.read_value("result.json")?;
    let findings = result["blocking"].as_array()?;
    // The contract uses `problem` as the finding's headline.
    if findings
        .iter()
        .any(|f| f["problem"].as_str().is_none() && f["title"].as_str().is_none())
    {
        return None;
    }
    Some(findings.clone())
}

fn final_commands(wave: &str) -> String {
    format!("zodchi flow wave retry {wave} --final; zodchi flow wave amend {wave} --args <file.json>; zodchi flow wave amend {wave} --args <file.json> --expert; zodchi flow wave accept {wave} --reason <text>; zodchi flow wave status {wave}")
}

fn final_decision_refusal(events: &[Value], wave: &str, expert: bool) -> Option<String> {
    let count = review_rounds(events).len();
    let used = events
        .iter()
        .any(|e| e["kind"] == "wave-amend" && e["expert"] == true);
    let reason = if expert && count < FINAL_REVIEW_LIMIT {
        Some("The expert amendment is only available after three final reviews did not approve.")
    } else if expert && used {
        Some("The expert amendment has already been used; no further amendment is allowed.")
    } else if !expert && count >= FINAL_REVIEW_LIMIT {
        Some("The three final review rule stops ordinary final retries and amendments.")
    } else {
        None
    };
    reason.map(|reason| format!("{reason} {}", final_commands(wave)))
}

fn accept_refusal(
    facts: &FinalFacts,
    complete: bool,
    missing_retarget_review: bool,
) -> Option<&'static str> {
    if !complete
        || !facts
            .verify
            .as_ref()
            .is_some_and(|v| v["verdict"] == "passed")
        || !(facts.review.as_ref().is_some_and(|r| {
            matches!(r["verdict"].as_str(), Some("changes_requested" | "blocked"))
        }) || (missing_retarget_review
            && facts.limit_stop
            && facts.review.is_none()
            && facts.review_unknown.is_none()))
    {
        Some("Only a settled non-approving review, or a retarget stopped at the review limit, with passing final verification can be accepted.")
    } else {
        None
    }
}

#[cfg(test)]
#[test]
fn final_retry_scopes_all_old_effects_to_the_previous_attempt() {
    let events = vec![
        json!({"kind":"wave-verify-done", "generation":1, "tip":"a", "verdict":"passed"}),
        json!({"kind":"wave-review-intent", "generation":1, "tip":"a"}),
        json!({"kind":"wave-final-retry", "generation":1, "tip":"a"}),
        json!({"kind":"wave-verify-intent", "generation":1, "tip":"a"}),
        json!({"kind":"wave-final-retry", "generation":2, "tip":"b"}),
    ];
    let current = final_events(&events, 1, "a");
    assert_eq!(current.len(), 2);
    assert_eq!(current[0]["kind"], "wave-verify-intent");
    assert_eq!(final_events(&events, 2, "b").len(), 0);
    assert_eq!(final_events(&events, 1, "other").len(), events.len());
}

/// The final verification and review of one integration tip.
#[derive(Clone, Debug, Default)]
pub(crate) struct FinalFacts {
    pub verify: Option<Value>,
    pub review: Option<Value>,
    pub review_unknown: Option<Value>,
    pub limit_stop: bool,
}

fn final_view(done: &Value) -> Value {
    json!({"runId": done["runId"], "verdict": done["verdict"], "approved": done.get("approved"), "cause": done["cause"]})
}

/// A finished wave: the stored result, written after its last finished event and
/// after any later retarget.
pub(crate) fn finished_result(journal: &Journal, events: &[Value]) -> Option<Value> {
    let result = journal.read_value("result.json")?;
    engine_journal::finished_event(events, Some(&result))?;
    let finished = events.iter().rposition(|e| e["kind"] == "finished")?;
    let retarget = events.iter().rposition(|e| e["kind"] == "wave-retarget");
    (retarget.is_none_or(|r| r < finished)).then_some(result)
}

fn landed(events: &[Value], result: &Value) -> bool {
    events.iter().any(|e| {
        e["kind"] == "wave-landed"
            && e["generation"] == result["generation"]
            && e["commit"] == result["tip"]
    })
}

/// Observe without taking the run lock or changing the journal.
pub fn status(id: &str) -> Result<Exit> {
    let home = Config::new(None)?.home;
    let (journal, run) = Journal::open(&home, id)?;
    if run["workflow"] != "wave" {
        return Err(GatewayError(format!("{id} is not a wave")));
    }
    let active = journal.active();
    let events = journal.snapshot()?;
    let finished = finished_result(&journal, &events);
    let frozen = super::journal::with_fixes(&run["inputs"], &events)?;
    let plan = super::journal::restore(&frozen)?;
    let projection = project_wave(&home, id, &frozen, &plan, &events)?;
    let mut result = status_report(id, &plan, &projection, active);
    if let Some(accepted) = finished
        .as_ref()
        .filter(|r| r["verdict"] == "accepted by the owner")
    {
        result["verdict"] = accepted["verdict"].clone();
        result["ownerAcceptance"] = accepted["ownerAcceptance"].clone();
        result["escalations"] = json!([]);
    }
    result["runId"] = json!(id);
    result["landed"] = json!(finished
        .as_ref()
        .is_some_and(|result| landed(&events, result)));
    let escalated = events.last().is_some_and(|e| e["kind"] == "wave-escalated");
    result["reconciler"] = json!(if finished.is_some() {
        "finished"
    } else if active {
        "live"
    } else if escalated {
        "escalated"
    } else {
        "dead"
    });
    Ok(Exit { result, code: 0 })
}

/// A replaceable observer: no lock and no journal writes.
pub fn wait(id: &str, timeout_min: Option<f64>) -> Result<Exit> {
    let timeout = timeout_min.unwrap_or(60.0);
    if !timeout.is_finite() || timeout < 0.0 || timeout > (u64::MAX / 120) as f64 {
        return Err(GatewayError("Invalid wave wait timeout".into()));
    }
    let started = std::time::Instant::now();
    let limit = std::time::Duration::from_secs_f64(timeout * 60.0);
    loop {
        let mut observed = status(id)?;
        if observed.result["escalations"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
            || observed.result["reconciler"] == "escalated"
        {
            observed.code = 2;
            return Ok(observed);
        }
        if observed.result["reconciler"] == "finished" {
            return Ok(observed);
        }
        let Some(remaining) = limit.checked_sub(started.elapsed()) else {
            observed.code = 3;
            return Ok(observed);
        };
        std::thread::sleep(remaining.min(std::time::Duration::from_secs(2)));
    }
}

/// Take the wave lock for an owner decision. A live reconciler keeps the lock:
/// the owner decides after it stopped as escalated.
fn owner_journal(
    home: &Path,
    id: &str,
) -> Result<(Journal, Value, zodchi_flow_engine::journal::RunLock)> {
    let (mut journal, run) = Journal::open(home, id)?;
    if run["workflow"] != "wave" {
        return Err(GatewayError(format!("{id} is not a wave")));
    }
    let lock = journal.lock().map_err(|error| {
        GatewayError(format!(
            "{} Wait until the wave reconciler stops (zodchi flow wave wait {id}).",
            error.0
        ))
    })?;
    journal.load()?;
    finish_owner_acceptance(&mut journal)?;
    Ok((journal, run, lock))
}

fn refused(id: &str, reason: String) -> Exit {
    Exit {
        code: 2,
        result: json!({"runId": id, "status": "refused", "reason": reason}),
    }
}

/// `wave retry <wave> <node> --reason`: a new attempt of a failed node after the
/// owner checked it. It charges the node's work budget and never resets it.
pub fn retry(id: &str, node: &str, reason: &str) -> Result<Exit> {
    decide(id, node, reason, true)
}

/// Explicitly retry a settled final failure on the same tip.
pub fn retry_final(id: &str) -> Result<Exit> {
    let home = Config::new(None)?.home;
    let (mut journal, run, _lock) = owner_journal(&home, id)?;
    if finished_result(&journal, journal.events()).is_some() {
        return Ok(refused(id, "The wave has finished.".into()));
    }
    if let Some(reason) = final_decision_refusal(journal.events(), id, false) {
        return Ok(refused(id, reason));
    }
    let frozen = super::journal::with_fixes(&run["inputs"], journal.events())?;
    let plan = super::journal::restore(&frozen)?;
    let p = project_wave(&home, id, &frozen, &plan, journal.events())?;
    let failed = p
        .final_facts
        .verify
        .as_ref()
        .is_some_and(|v| v["verdict"] != "passed")
        || p.final_facts
            .review
            .as_ref()
            .is_some_and(|r| r["approved"] != true);
    if !p.state.complete()
        || !failed
        || (p.final_facts.review_unknown.is_some() && p.final_facts.review.is_none())
    {
        return Ok(refused(
            id,
            "Only a settled final failure can be retried; inspect any unknown review first.".into(),
        ));
    }
    journal.append(
        json!({"kind": "wave-final-retry", "generation": p.generation.number, "tip": p.tip}),
    )?;
    Ok(Exit {
        code: 0,
        result: json!({"runId": id, "status": "final retry recorded", "next": format!("zodchi flow wave resume {id} --detach")}),
    })
}

fn validate_fix_allowances(
    fix: &Value,
    repo: &str,
    base: &str,
    scrubber: &zodchi_flow_engine::input_common::Scrubber,
) -> Result<()> {
    if let Some(value) = fix["args"].get("allowInputLines") {
        let parsed = super::plan::parse_args(&fix["args"]).map_err(GatewayError)?;
        crate::code_package::pin_input_allowances(
            &Git::new(Path::new(repo)),
            base,
            &parsed.repo_norm,
            value,
            scrubber,
        )?;
    }
    Ok(())
}

/// Add frozen fix inputs after a settled final-stage failure.
pub fn amend(id: &str, args_path: &str) -> Result<Exit> {
    amend_with_mode(id, args_path, false)
}

pub fn amend_expert(id: &str, args_path: &str) -> Result<Exit> {
    amend_with_mode(id, args_path, true)
}

fn amend_with_mode(id: &str, args_path: &str, expert: bool) -> Result<Exit> {
    let config = Config::new(None)?;
    let home = &config.home;
    let (mut journal, run, _lock) = owner_journal(home, id)?;
    if finished_result(&journal, journal.events()).is_some() {
        return Ok(refused(id, "The wave has finished.".into()));
    }
    if let Some(reason) = final_decision_refusal(journal.events(), id, expert) {
        return Ok(refused(id, reason));
    }
    let frozen = super::journal::with_fixes(&run["inputs"], journal.events())?;
    let plan = super::journal::restore(&frozen)?;
    let p = project_wave(home, id, &frozen, &plan, journal.events())?;
    let failed = p
        .final_facts
        .verify
        .as_ref()
        .is_some_and(|v| v["verdict"] != "passed")
        || p.final_facts
            .review
            .as_ref()
            .is_some_and(|r| r["approved"] != true);
    if !p.state.complete()
        || !(failed || (expert && p.final_facts.limit_stop))
        || (p.final_facts.review_unknown.is_some() && p.final_facts.review.is_none())
    {
        return Ok(refused(
            id,
            "Only a settled final failure can be amended; inspect any unknown review first.".into(),
        ));
    }
    let fix = super::journal::freeze_fix(Path::new(args_path), &plan.repo, expert)?;
    let scrubber = zodchi_flow_engine::input_common::Scrubber::new(&config)?;
    validate_fix_allowances(&fix, &plan.repo, &p.tip, &scrubber)?;
    let places = zodchi_flow_engine::input_common::places(&config, &[json!({"root": plan.repo})]);
    let mut number = 1;
    let node = loop {
        let candidate = format!("amend-{number}");
        if !plan
            .packages
            .iter()
            .any(|n| n.id.eq_ignore_ascii_case(&candidate))
        {
            break candidate;
        }
        number += 1;
    };
    let after: Vec<_> = plan
        .packages
        .iter()
        .filter(|n| p.integrated.contains_key(&n.id))
        .map(|n| n.id.clone())
        .collect();
    let generation = p.generation.number + 1;
    let integrated: serde_json::Map<String, Value> = p
        .integrated
        .iter()
        .map(|(node, (run, commit))| (node.clone(), json!({"runId":run, "commit":commit})))
        .collect();
    journal.append(amendment_event(
        json!({"kind":"wave-amend", "node":node, "after":after, "tip":p.tip,
        "base":p.tip, "generation":generation, "integrated":integrated, "expert":expert}),
        fix,
        &scrubber,
        &places,
    ))?;
    Ok(Exit {
        code: 0,
        result: json!({"runId":id, "status":"amend recorded", "node":node, "next":format!("zodchi flow wave resume {id} --detach")}),
    })
}

// The decision is durable before the result is written, so resume can complete
// an acceptance interrupted between those writes without another owner choice.
fn finish_owner_acceptance(journal: &mut Journal) -> Result<()> {
    let events = journal.events();
    let Some(index) = events
        .iter()
        .rposition(|e| e["kind"] == "wave-owner-accepted")
    else {
        return Ok(());
    };
    if events[index + 1..]
        .iter()
        .any(|e| e["kind"] == "finished" || e["kind"] == "wave-retarget")
    {
        return Ok(());
    }
    let result = events[index]["result"].clone();
    journal.write_value("result.json", &result)?;
    journal.append(json!({"kind":"finished", "verdict":"accepted by the owner",
        "generation":result["generation"], "tip":result["tip"]}))?;
    Ok(())
}

/// Record an owner's acceptance of a verified tip with an unapproved review.
pub fn accept(id: &str, reason: &str) -> Result<Exit> {
    if reason.trim().is_empty() {
        return Err(GatewayError("--reason needs a text.".into()));
    }
    let home = Config::new(None)?.home;
    let (mut journal, run, _lock) = owner_journal(&home, id)?;
    finish_owner_acceptance(&mut journal)?;
    if finished_result(&journal, journal.events()).is_some() {
        return Ok(refused(id, "The wave has finished.".into()));
    }
    let frozen = super::journal::with_fixes(&run["inputs"], journal.events())?;
    let plan = super::journal::restore(&frozen)?;
    let p = project_wave(&home, id, &frozen, &plan, journal.events())?;
    let missing_review = missing_retarget_review(journal.events(), p.generation.number, &p.tip);
    if let Some(why) = accept_refusal(&p.final_facts, p.state.complete(), missing_review) {
        return Ok(refused(id, why.into()));
    }
    let review = p.final_facts.review.as_ref();
    // Preserve the uncertainty instead of silently recording an empty list.
    let findings = review
        .and_then(|review| review_findings(&home, review))
        .map_or(json!("unreadable"), |items| json!(items));
    let review_run_id = review.map_or(Value::Null, |review| review["runId"].clone());
    let reference = final_reference(id, journal.events(), p.generation.number);
    if crate::integrate::recorded_tip(&home, Path::new(&plan.repo), &reference)?.as_deref()
        != Some(p.tip.as_str())
    {
        return Ok(refused(
            id,
            format!("{reference} is not at its recorded tip {}.", p.tip),
        ));
    }
    let target_base = journal
        .events()
        .iter()
        .rev()
        .find(|e| e["kind"] == "wave-retarget")
        .map(|e| e["base"].clone())
        .unwrap_or_else(|| frozen["baseCommit"].clone());
    let mut result = report(id, &plan, &p);
    result["escalations"] = json!([]);
    result["runId"] = json!(id);
    result["verdict"] = json!("accepted by the owner");
    result["ownerAcceptance"] =
        json!({"reason":reason, "reviewRunId":review_run_id, "openFindings":findings});
    result["tip"] = json!(p.tip);
    result["base"] = json!(p.generation.base);
    result["targetBase"] = target_base;
    result["reference"] = json!(reference);
    result["generation"] = json!(p.generation.number);
    result["targetBranch"] = frozen["targetBranch"].clone();
    result["next"] = json!(format!("zodchi flow wave land {id}"));
    journal.append(json!({"kind":"wave-owner-accepted", "generation":p.generation.number,
        "tip":p.tip, "reason":reason, "reviewRunId":review_run_id, "openFindings":findings, "result":result}))?;
    finish_owner_acceptance(&mut journal)?;
    Ok(Exit { code: 0, result })
}

/// `wave skip <wave> <node> --reason`: abandon a node; its dependents become blocked.
pub fn skip(id: &str, node: &str, reason: &str) -> Result<Exit> {
    decide(id, node, reason, false)
}

fn decide(id: &str, node: &str, reason: &str, retry: bool) -> Result<Exit> {
    if reason.trim().is_empty() {
        return Err(GatewayError("--reason needs a text.".into()));
    }
    let home = Config::new(None)?.home;
    let (mut journal, run, _lock) = owner_journal(&home, id)?;
    if finished_result(&journal, journal.events()).is_some() {
        return Ok(refused(id, "The wave has finished.".into()));
    }
    let frozen = super::journal::with_fixes(&run["inputs"], journal.events())?;
    let plan = super::journal::restore(&frozen)?;
    if !plan.packages.iter().any(|n| n.id == node) {
        return Ok(refused(id, format!("The wave has no node {node}.")));
    }
    let projection = project_wave(&home, id, &frozen, &plan, journal.events())?;
    let state = &projection.state.nodes[node];
    let facts = &projection.facts[node];
    let open = facts
        .attempts
        .iter()
        .any(|a| matches!(a.outcome, Outcome::Running | Outcome::Waiting(_)));
    if retry {
        if *state != NodeState::Failed {
            return Ok(refused(
                id,
                format!(
                    "Only a failed node can be retried; {node} is {}.",
                    report(id, &plan, &projection)["nodes"]
                        .as_array()
                        .and_then(|n| n.iter().find(|n| n["id"] == node))
                        .and_then(|n| n["state"].as_str())
                        .unwrap_or("?")
                ),
            ));
        }
        if facts.work_used >= WORK_BUDGET {
            return Ok(refused(id, format!("The work budget of {node} is exhausted ({} of {WORK_BUDGET} charged attempts). Skip the node instead.", facts.work_used)));
        }
        journal.append(json!({"kind": "wave-retry", "node": node, "attempt": facts.attempts.len(), "reason": reason}))?;
    } else {
        if matches!(
            state,
            NodeState::Integrated | NodeState::Integrating | NodeState::Skipped
        ) || open
        {
            let why = if open {
                "it has an open package; close it first with zodchi flow close <run-id> --reason <text>".to_owned()
            } else {
                format!("it is {state:?}").to_lowercase()
            };
            return Ok(refused(id, format!("{node} cannot be skipped: {why}.")));
        }
        journal.append(json!({"kind": "wave-skip", "node": node, "reason": reason}))?;
    }
    let projection = project_wave(&home, id, &frozen, &plan, journal.events())?;
    let mut result = report(id, &plan, &projection);
    result["runId"] = json!(id);
    result["status"] = json!(if retry {
        "retry recorded"
    } else {
        "skip recorded"
    });
    result["next"] = json!(format!("zodchi flow wave resume {id} --detach"));
    Ok(Exit { code: 0, result })
}

/// `wave land <wave>`: fast-forward the target branch to the finally reviewed
/// tip. Refuses when the target moved; `wave resume` then integrates onto the
/// new target first.
pub fn land(id: &str) -> Result<Exit> {
    let home = Config::new(None)?.home;
    let (mut journal, run, _lock) = owner_journal(&home, id)?;
    let Some(result) = finished_result(&journal, journal.events()) else {
        return Ok(refused(
            id,
            format!("The wave has not finished. See zodchi flow wave status {id}."),
        ));
    };
    let frozen = &run["inputs"];
    let (Some(tip), Some(base), Some(reference)) = (
        result["tip"].as_str(),
        result["targetBase"]
            .as_str()
            .or_else(|| result["base"].as_str()),
        result["reference"].as_str(),
    ) else {
        return Ok(refused(
            id,
            "The wave result names no integration tip.".into(),
        ));
    };
    let landed_result = |journal: &Journal| {
        let mut landed = json!({"runId": id, "status": "landed", "branch": frozen["targetBranch"], "commit": tip,
        "reference": reference, "journal": journal.dir});
        if result["verdict"] == "accepted by the owner" {
            landed["verdict"] = result["verdict"].clone();
            landed["ownerAcceptance"] = result["ownerAcceptance"].clone();
        }
        landed
    };
    if landed(journal.events(), &result) {
        return Ok(Exit {
            code: 0,
            result: landed_result(&journal),
        });
    }
    if tip == base {
        return Ok(refused(
            id,
            "The wave integrated no change; there is nothing to land.".into(),
        ));
    }
    let repo = Path::new(
        frozen["repo"]
            .as_str()
            .ok_or_else(|| GatewayError("Invalid frozen repository".into()))?,
    );
    let branch = frozen["targetBranch"]
        .as_str()
        .ok_or_else(|| GatewayError("Invalid frozen target branch".into()))?;
    let git = Git::new(repo);
    // The engine names the checked-out branch by its full ref.
    if git.branch()?.as_deref() != Some(format!("refs/heads/{branch}").as_str()) {
        return Ok(refused(
            id,
            format!("Check out {branch}, the wave's target branch, to land it."),
        ));
    }
    let head = git.rev(&format!("refs/heads/{branch}"))?;
    if head != tip {
        if head != base {
            return Ok(refused(id, format!("The target branch {branch} moved from {base} to {head}. Run zodchi flow wave resume {id} --detach to integrate onto the new target, then land again.")));
        }
        journal.append(
            json!({"kind": "wave-land-intent", "generation": result["generation"], "commit": tip}),
        )?;
        if let Err(error) = crate::integrate::land_run(&home, repo, reference, base, tip) {
            return Ok(refused(id, error.0));
        }
    }
    journal.append(json!({"kind": "wave-landed", "generation": result["generation"], "commit": tip, "branch": branch}))?;
    Ok(Exit {
        code: 0,
        result: landed_result(&journal),
    })
}

#[cfg(test)]
mod tests {
    use super::super::{
        plan::{Node, Plan},
        state::{self, Attempt, NodeFacts},
    };
    use super::{
        execution::{
            amendment_reason, decisions_section, dispatch_resumes, integration_section, next_delay,
            plan_tick, recover_launches, review_args, rework_note, Tick, REVIEW_ANSWER_CHARS,
            REVIEW_DECISIONS_CHARS, REVIEW_TRUNCATED,
        },
        projection::{
            apply_resume_budget, pending_resume, project_package, resume_marker,
            resume_not_dispatched, PackageFact, Projection,
        },
    };
    use super::*;
    use std::collections::HashMap;
    use zodchi_flow_engine::journal;

    #[test]
    fn startup_and_amendment_validate_allowances_before_launch() {
        fn launch(_: &Journal, _: &str) -> Result<Exit> {
            panic!("unexpected launch")
        }
        fn start_package(_: &Value) -> Result<Exit> {
            panic!("unexpected package")
        }
        fn resume_package(_: &str) -> Result<Exit> {
            panic!("unexpected resume")
        }
        let hooks = Hooks {
            start_package,
            resume_package,
            review: start_package,
        };
        let (dir, path, line) = super::super::plan::tests::input_fixture();
        let refusal = start(path.to_str().unwrap(), true, launch, hooks)
            .err()
            .unwrap()
            .0;
        assert!(refusal.contains("package one:") && refusal.contains("claimed.txt:2 (credential)"));
        assert!(!refusal.contains(&line));
        assert!(super::super::validate_wave(path.to_str().unwrap()).is_err());

        super::super::plan::tests::set_allowance(&dir, json!(["claimed.txt:2"]));
        assert!(super::super::validate_wave(path.to_str().unwrap()).is_ok());
        let repo = dir.to_str().unwrap();
        let git = Git::new(&dir);
        let base = git.rev("HEAD^{commit}").unwrap();
        let config = Config::new(Some(&dir)).unwrap();
        let scrubber = zodchi_flow_engine::input_common::Scrubber::new(&config).unwrap();
        let fix = super::super::journal::freeze_fix(&dir.join("args.json"), repo, false).unwrap();
        assert!(validate_fix_allowances(&fix, repo, &base, &scrubber).is_ok());
        let mut malformed = fix.clone();
        malformed["args"]["allowInputLines"] = json!(["claimed.txt:1", false]);
        let error = validate_fix_allowances(&malformed, repo, &base, &scrubber)
            .unwrap_err()
            .0;
        assert!(error.contains("entry 1 names a line the input gate would pass."));
        assert!(error.contains("entry 2 must name a repository file"));
        assert!(error.contains("claimed.txt:2 (credential)"));
        assert!(!error.contains(&line));
        drop(git);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn green_integration(commit: &str, tree: &str) -> Value {
        json!({"kind":"wave-integrate-done", "outcome":"green", "commit":commit,
            "tree":tree, "receipt":{"ok":true,"tree":tree}, "at":"2026-11-30T12:00:00Z",
            "checks":[{"command":"check one", "exitCode":0, "log":"PRIVATE LOG"},
                      {"command":"check two", "exitCode":0}]})
    }

    #[test]
    fn final_integration_section_uses_only_the_last_green_tip_receipt() {
        let events = vec![
            green_integration("tip", "tree-a"),
            green_integration("other", "tree-b"),
            green_integration("tip", "tree-c"),
            json!({"kind":"wave-integrate-done", "outcome":"red", "commit":"tip", "tree":"bad"}),
        ];
        let section = integration_section(&events, "tip");
        assert!(section.contains("exactly tree tree-c"));
        assert!(section.contains("2026-11-30T12:00:00Z"));
        assert!(section.contains("\"check one\" (exit code 0)"));
        assert!(section.contains("\"check two\" (exit code 0)"));
        assert!(
            !section.contains("tree-a")
                && !section.contains("tree-b")
                && !section.contains("PRIVATE LOG")
        );
        assert!(integration_section(&events, "missing").contains("No green integration receipt"));
        let old = json!({"kind":"wave-integrate-done", "outcome":"green", "commit":"old",
            "tree":"old-tree", "receipt":{"ok":true,"tree":"old-tree"}});
        assert!(integration_section(&[old], "old").contains("command results were not recorded"));
    }

    #[test]
    fn final_decisions_include_answers_scope_and_wave_reasons() {
        assert!(decisions_section(&[], &[("empty".into(), vec![])]).is_empty());
        let packages = vec![
            (
                "a".into(),
                vec![
                    json!({"kind":"waiting", "step":"write", "question":"Which\noption?"}),
                    json!({"kind":"rerun", "step":"write", "ownerAnswer":"[scrubbed]",
                "scopeApproval":{"files":["combined.rs"]}}),
                    json!({"kind":"scope allowed", "files":["extra.rs"]}),
                    json!({"kind":"waiting", "step":"fix", "question":"Direction?"}),
                    json!({"kind":"writer grant", "step":"fix", "ownerAnswer":"continue", "writerDirection":"Use the approved approach"}),
                ],
            ),
            ("empty".into(), vec![]),
        ];
        let wave = vec![
            json!({"kind":"wave-retry", "node":"a", "reason":"transient failure"}),
            json!({"kind":"wave-skip", "node":"b", "reason":"not needed"}),
            json!({"kind":"wave-amend", "node":"amend-1"}),
        ];
        let section = decisions_section(&wave, &packages);
        for expected in [
            "### Package a",
            "Question: Which option?",
            "Answer: [scrubbed]",
            "Approved extra file: extra.rs",
            "Approved extra file: combined.rs",
            "Use the approved approach",
            "Retry a: transient failure",
            "Skip b: not needed",
            "Amendment amend-1: reason not recorded",
            "note, not a finding",
        ] {
            assert!(section.contains(expected), "missing {expected}: {section}");
        }
        assert!(!section.contains("### Package empty"));
    }

    #[test]
    fn amendment_records_screened_goal_paragraph_and_old_events_keep_placeholder() {
        let home = std::env::temp_dir().join(format!(
            "wave-amend-reason-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = Config {
            root: None,
            jobs_dir: None,
            home: home.clone(),
            roles_dir: home.clone(),
            codex_bin: Default::default(),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: false,
        };
        let scrubber = zodchi_flow_engine::input_common::Scrubber::new(&config).unwrap();
        let mut journal =
            Journal::create(&home, "amend-reason", &json!({"workflow":"wave"})).unwrap();
        let secret = ["sk-", "abcdefghijklmnop1234567890"].concat();
        let brief = format!("# Fix\n\n## Goal\n\nRepair the gate.\napi_key = \"{secret}\"\n\nSecond paragraph.\n\n## Done\nOther text.");
        let event = amendment_event(
            json!({"kind":"wave-amend", "node":"amend-1"}),
            json!({"brief":brief}),
            &scrubber,
            &[],
        );
        journal.append(event).unwrap();
        journal
            .append(json!({"kind":"wave-amend", "node":"old"}))
            .unwrap();
        let reason = journal.events()[0]["reason"].as_str().unwrap();
        assert!(reason.contains("Repair the gate."));
        assert!(!reason.contains(&secret));
        assert!(!reason.contains("Second paragraph"));
        let section = decisions_section(journal.events(), &[]);
        assert!(section.contains("Amendment amend-1: Repair the gate."));
        assert!(section.contains("Amendment old: reason not recorded"));
        assert!(!section.contains(&secret));
        let long = format!("## Goal\n\n{}", "x".repeat(REVIEW_ANSWER_CHARS + 50));
        let reason = amendment_reason(&long, &scrubber, &[]).unwrap();
        assert_eq!(reason.chars().count(), REVIEW_ANSWER_CHARS);
        assert!(reason.ends_with(REVIEW_TRUNCATED));
        assert!(amendment_reason("# Brief\n\nNo goal section", &scrubber, &[]).is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn final_decisions_cut_each_answer_and_the_whole_section_on_character_boundaries() {
        let long = "я".repeat(REVIEW_ANSWER_CHARS + 200);
        let events = vec![json!({"kind":"rerun", "step":"write", "ownerAnswer":long})];
        let section = decisions_section(&[], &[("a".into(), events.clone())]);
        assert!(section.contains(REVIEW_TRUNCATED));
        assert!(!section.contains(&"я".repeat(REVIEW_ANSWER_CHARS)));
        let many: Vec<_> = (0..30).map(|i| (format!("p{i}"), events.clone())).collect();
        let section = decisions_section(&[], &many);
        assert_eq!(section.chars().count(), REVIEW_DECISIONS_CHARS);
        assert!(section.ends_with(REVIEW_TRUNCATED));
    }

    #[test]
    fn review_args_writes_integration_and_current_package_decisions() {
        let home = std::env::temp_dir().join(format!(
            "wave-review-args-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let repo = home.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let id = "20261128-181615-000031";
        let brief = "Package brief";
        let mut package = Journal::create(
            &home,
            id,
            &json!({"runId":id, "workflow":"code-package", "repo":repo,
            "pair":{"expertWriter":{"provider":"codex", "model":"writer"}},
            "inputs":{"briefSha256":zodchi_core::util::sha256_hex(brief),
                "args":{"label":"package", "brief":"brief.md", "files":["code.rs"]}}}),
        )
        .unwrap();
        package.write_text("brief.md", brief).unwrap();
        package
            .append(json!({"kind":"waiting", "step":"write", "question":"Which option?"}))
            .unwrap();
        package
            .append(json!({"kind":"rerun", "step":"write", "ownerAnswer":"approved"}))
            .unwrap();
        package
            .append(json!({"kind":"scope allowed", "files":["extra.rs"]}))
            .unwrap();
        package
            .append(json!({"kind":"finished", "verdict":"approved"}))
            .unwrap();
        package
            .write_value("result.json", &json!({"runId":id, "verdict":"approved"}))
            .unwrap();
        let mut wave = Journal::create(&home, "wave-review", &json!({"workflow":"wave"})).unwrap();
        wave.append(green_integration("tip", "tree")).unwrap();
        let mut plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        plan.repo = repo.display().to_string();
        let mut projection = projection(&plan, HashMap::new());
        projection.tip = "tip".into();
        projection
            .integrated
            .insert("a".into(), (id.into(), "tip".into()));
        let frozen = json!({"baseCommit":"base", "packages":[{"id":"a", "brief":brief}]});
        let args = review_args(
            &home,
            &wave,
            &frozen,
            &plan,
            &projection,
            "final",
            Some("verify-id"),
        )
        .unwrap();
        let written = std::fs::read_to_string(args["brief"].as_str().unwrap()).unwrap();
        assert!(
            written.contains("## Integration check")
                && written.contains("\"check one\" (exit code 0)")
        );
        assert!(
            written.contains("## Decisions recorded during the wave")
                && written.contains("Answer: approved")
        );
        assert!(written.contains("Approved extra file: extra.rs"));
        assert_eq!(args["base"], "base");
        assert_eq!(args["head"], "tip");
        assert_eq!(args["author"], json!(["codex/writer"]));
        assert_eq!(args["verificationRun"], "verify-id");
        std::fs::remove_dir_all(home).unwrap();
    }

    fn failed_review(generation: u64, tip: &str, run: &str, verdict: &str) -> Value {
        json!({"kind":"wave-review-done", "generation":generation, "tip":tip,
            "runId":run, "approved":false, "verdict":verdict})
    }

    #[test]
    fn final_rounds_count_settled_reviews_across_retries_and_generations() {
        let mut events = vec![json!({"kind":"wave-review-unknown", "generation":1, "tip":"a"})];
        assert!(review_rounds(&events).is_empty());
        events.push(failed_review(1, "a", "r1", "changes_requested"));
        assert_eq!(review_rounds(&events).len(), 1);
        events.push(json!({"kind":"wave-final-retry", "generation":1, "tip":"a"}));
        events.push(failed_review(1, "a", "r2", "blocked"));
        events.push(json!({"kind":"wave-amend", "generation":2}));
        events.push(failed_review(2, "b", "r3", "changes_requested"));
        events.push(json!({"kind":"wave-review-done", "generation":2, "tip":"b", "verdict":null}));
        let rounds = review_rounds(&events);
        assert_eq!(rounds.len(), 3);
        assert_eq!(rounds[1]["runId"], "r2");
        assert_eq!(rounds[2]["generation"], 2);
        assert_eq!(rounds[2]["verdict"], "changes_requested");
    }

    #[test]
    fn limit_refuses_ordinary_decisions_and_allows_one_expert() {
        let mut events = vec![
            failed_review(1, "a", "r1", "blocked"),
            failed_review(1, "a", "r2", "blocked"),
        ];
        assert!(final_decision_refusal(&events, "w", false).is_none());
        assert!(final_decision_refusal(&events, "w", true).is_some());
        events.push(failed_review(2, "b", "r3", "changes_requested"));
        let reason = final_decision_refusal(&events, "w", false).unwrap();
        for command in [
            "wave status w",
            "wave amend w --args <file.json> --expert",
            "wave accept w --reason <text>",
        ] {
            assert!(reason.contains(command));
        }
        assert!(final_decision_refusal(&events, "w", true).is_none());
        events.push(json!({"kind":"wave-amend", "generation":3, "expert":true}));
        assert!(final_decision_refusal(&events, "w", true).is_some());
        events.push(failed_review(3, "c", "r4", "blocked"));
        assert!(final_decision_refusal(&events, "w", false).is_some());
        assert!(final_decision_refusal(&events, "w", true).is_some());
    }

    #[test]
    fn retarget_after_finished_wave_stops_at_the_limit() {
        for verdict in ["approved", "accepted by the owner"] {
            let mut events = vec![
                failed_review(1, "a", "r1", "blocked"),
                failed_review(1, "a", "r2", "changes_requested"),
                failed_review(2, "b", "r3", "blocked"),
                json!({"kind":"wave-amend", "generation":3, "expert":true}),
                json!({"kind":"wave-review-done", "generation":3, "tip":"c",
                    "runId":"expert-review", "approved":verdict == "approved",
                    "verdict":if verdict == "approved" { "approved" } else { "blocked" }}),
                json!({"kind":"finished", "generation":3, "tip":"c", "verdict":verdict}),
                json!({"kind":"wave-retarget", "generation":4, "base":"moved", "previousTip":"c"}),
                json!({"kind":"wave-verify-done", "generation":4, "tip":"d", "verdict":"passed"}),
            ];
            assert!(!final_review_allowed(&events, 4));
            events.push(json!({"kind":"wave-final-limit", "generation":4, "tip":"d"}));
            assert!(!final_review_allowed(&events, 4));
            assert!(final_decision_refusal(&events, "w", false).is_some());
            assert!(final_decision_refusal(&events, "w", true).is_some());
            let facts = FinalFacts {
                verify: Some(json!({"verdict":"passed"})),
                limit_stop: true,
                ..Default::default()
            };
            assert!(accept_refusal(&facts, true, true).is_none());
            assert!(accept_refusal(&facts, true, false).is_some());
            assert!(!events
                .iter()
                .any(|e| in_generation(e, "wave-review-intent", 4)));
        }
    }

    #[test]
    fn retarget_review_gate_journals_a_stop_after_passing_verification() {
        let home = std::env::temp_dir().join(format!(
            "wave-retarget-limit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for used in [false, true] {
            let mut journal = Journal::create(
                &home,
                if used { "used" } else { "unused" },
                &json!({"workflow":"wave"}),
            )
            .unwrap();
            for i in 1..=3 {
                journal
                    .append(failed_review(1, "old", &format!("r{i}"), "blocked"))
                    .unwrap();
            }
            if used {
                journal
                    .append(
                        json!({"kind":"wave-amend", "generation":2, "base":"old", "expert":true}),
                    )
                    .unwrap();
                journal.append(json!({"kind":"wave-review-done", "generation":2, "tip":"old2", "verdict":"approved"})).unwrap();
            }
            let generation = if used { 3 } else { 2 };
            journal
                .append(json!({"kind":"wave-retarget", "generation":generation, "base":"moved"}))
                .unwrap();
            journal.append(json!({"kind":"wave-integrate-done", "generation":generation, "node":"a", "runId":"r", "commit":"new",
                "outcome":"green", "tree":"tree", "receipt":{"ok":true, "tree":"tree"}})).unwrap();
            journal.append(json!({"kind":"wave-verify-done", "generation":generation, "tip":"new", "verdict":"passed"})).unwrap();
            assert!(!review_allowed_or_stop(&mut journal, generation, "new", false).unwrap());
            assert!(!review_allowed_or_stop(&mut journal, generation, "new", true).unwrap());
            assert_eq!(
                journal
                    .events()
                    .iter()
                    .filter(|e| e["kind"] == "wave-final-limit")
                    .count(),
                1
            );
            assert!(!journal
                .events()
                .iter()
                .any(|e| e["kind"] == "wave-review-intent"));
            let plan = plan_of(vec![], vec![], 1);
            let p = project_wave(&home, "wave", &frozen(), &plan, journal.events()).unwrap();
            assert_eq!(p.tip, "new");
            assert_eq!(p.final_facts.verify.as_ref().unwrap()["verdict"], "passed");
            assert!(p.final_facts.limit_stop && p.final_facts.review.is_none());
            assert!(accept_refusal(
                &p.final_facts,
                p.state.complete(),
                missing_retarget_review(journal.events(), generation, "new")
            )
            .is_none());
            let output = report("wave", &plan, &p);
            assert!(output["escalations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["kind"] == "review-limit"));
            journal
                .append(json!({"kind":"wave-review-intent", "generation":generation, "tip":"new"}))
                .unwrap();
            assert!(accept_refusal(
                &p.final_facts,
                true,
                missing_retarget_review(journal.events(), generation, "new")
            )
            .is_some());
        }
        let mut journal = Journal::create(&home, "below", &json!({"workflow":"wave"})).unwrap();
        journal
            .append(failed_review(1, "old", "r1", "blocked"))
            .unwrap();
        journal
            .append(failed_review(1, "old", "r2", "blocked"))
            .unwrap();
        journal
            .append(json!({"kind":"wave-retarget", "generation":2, "base":"moved"}))
            .unwrap();
        journal
            .append(
                json!({"kind":"wave-verify-done", "generation":2, "tip":"new", "verdict":"passed"}),
            )
            .unwrap();
        assert!(review_allowed_or_stop(&mut journal, 2, "new", false).unwrap());
        assert!(!journal
            .events()
            .iter()
            .any(|e| e["kind"] == "wave-final-limit"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn limit_exceptions_do_not_authorize_extra_or_unknown_reviews() {
        let mut events = vec![
            failed_review(1, "a", "r1", "blocked"),
            failed_review(1, "a", "r2", "blocked"),
            failed_review(1, "a", "r3", "blocked"),
            json!({"kind":"wave-amend", "generation":2, "expert":true}),
        ];
        assert!(final_review_allowed(&events, 2));
        assert!(!final_review_allowed(&events, 3));
        events.push(json!({"kind":"wave-review-done", "generation":2, "tip":"b", "verdict":null}));
        assert!(!final_review_allowed(&events, 2));
        events.push(json!({"kind":"wave-retarget", "generation":3}));
        assert!(!final_review_allowed(&events, 3));
        events.push(json!({"kind":"wave-final-retry", "generation":3, "tip":"c"}));
        assert!(!final_review_allowed(&events, 3));
    }

    #[test]
    fn owner_acceptance_requires_a_settled_review_and_passing_verification() {
        let mut facts = FinalFacts::default();
        assert!(accept_refusal(&facts, true, false).is_some());
        facts.verify = Some(json!({"verdict":"failed"}));
        facts.review = Some(failed_review(1, "a", "r", "blocked"));
        assert!(accept_refusal(&facts, true, false).is_some());
        facts.verify = Some(json!({"verdict":"passed"}));
        assert!(accept_refusal(&facts, false, false).is_some());
        assert!(accept_refusal(&facts, true, false).is_none());
        facts.review = Some(json!({"verdict":null, "approved":false}));
        assert!(accept_refusal(&facts, true, true).is_some());
        facts.review = None;
        facts.limit_stop = true;
        facts.review_unknown = Some(json!({"cause":"unknown"}));
        assert!(accept_refusal(&facts, true, true).is_some());
    }

    #[test]
    fn limit_report_lists_readable_findings_and_marks_missing_results() {
        let home = std::env::temp_dir().join(format!(
            "wave-rounds-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let id = "20261130-123456-abcdef";
        let review = Journal::create(&home, id, &json!({"workflow":"branch-review"})).unwrap();
        review
            .write_value(
                "result.json",
                &json!({"blocking":[{"severity":"important", "problem":"Broken gate"}]}),
            )
            .unwrap();
        let readable = failed_review(1, "a", id, "blocked");
        assert_eq!(
            review_findings(&home, &readable).unwrap()[0]["problem"],
            "Broken gate"
        );
        assert!(review_findings(&home, &failed_review(2, "b", "missing", "blocked")).is_none());
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        let mut facts = HashMap::new();
        facts.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![approved("r")],
                integrated: true,
                ..Default::default()
            },
        );
        let mut p = projection(&plan, facts);
        p.final_facts.verify = Some(json!({"verdict":"passed"}));
        p.final_facts.review = Some(readable.clone());
        let old_report = report("w", &plan, &p);
        assert!(old_report["final"].get("roundCount").is_none());
        p.rounds = review_rounds(&[
            readable.clone(),
            failed_review(1, "a", "missing", "blocked"),
            failed_review(2, "b", "missing", "changes_requested"),
        ]);
        for round in &mut p.rounds {
            round["findings"] =
                review_findings(&home, round).map_or(json!("unreadable"), |items| json!(items));
        }
        let output = report("w", &plan, &p);
        assert_eq!(output["final"]["roundCount"], 3);
        assert_eq!(output["final"]["roundLimit"], 3);
        let limit = output["escalations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "review-limit")
            .unwrap();
        assert!(limit["cause"].as_str().unwrap().contains("Broken gate"));
        assert!(limit["cause"].as_str().unwrap().contains("unreadable"));
        assert!(limit["reply"]
            .as_str()
            .unwrap()
            .contains("wave accept w --reason"));
        assert!(limit["reply"].as_str().unwrap().contains("--expert"));
        p.expert_used = true;
        p.final_facts.review = None;
        p.final_facts.limit_stop = true;
        let stopped = report("w", &plan, &p);
        let limit = stopped["escalations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["kind"] == "review-limit")
            .unwrap();
        assert!(limit["cause"]
            .as_str()
            .unwrap()
            .contains("review limit is reached for this wave"));
        assert!(limit["reply"]
            .as_str()
            .unwrap()
            .contains("wave accept w --reason"));
        assert!(!limit["reply"].as_str().unwrap().contains("--expert"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn acceptance_is_recovered_as_a_finished_landing_result() {
        let home = std::env::temp_dir().join(format!(
            "wave-accept-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut journal =
            Journal::create(&home, "accept-test", &json!({"workflow":"wave"})).unwrap();
        let result = json!({"verdict":"accepted by the owner", "generation":1, "tip":"abc",
            "targetBase":"base", "reference":"refs/zodchi/integration/accept-test",
            "ownerAcceptance":{"reason":"known", "openFindings":[{"problem":"issue"}]}});
        journal
            .append(json!({"kind":"wave-owner-accepted", "result":result}))
            .unwrap();
        finish_owner_acceptance(&mut journal).unwrap();
        finish_owner_acceptance(&mut journal).unwrap();
        let finished = finished_result(&journal, journal.events()).unwrap();
        assert_eq!(finished["verdict"], "accepted by the owner");
        assert_eq!(
            finished["ownerAcceptance"]["openFindings"][0]["problem"],
            "issue"
        );
        assert_eq!(finished["reference"], "refs/zodchi/integration/accept-test");
        assert!(!landed(journal.events(), &finished));
        std::fs::remove_dir_all(home).unwrap();
    }

    fn node(id: &str, after: Vec<String>) -> Node {
        Node {
            id: id.into(),
            args: Default::default(),
            after,
            files: vec![],
            isolated_args: json!({}),
        }
    }
    fn plan_of(nodes: Vec<Node>, layers: Vec<Vec<&str>>, max_parallel: usize) -> Plan {
        Plan {
            label: "wave".into(),
            repo: "repo".into(),
            max_parallel,
            check: vec![],
            derived: vec![],
            layers: layers
                .into_iter()
                .map(|l| l.into_iter().map(String::from).collect())
                .collect(),
            packages: nodes,
        }
    }
    fn frozen() -> Value {
        json!({"baseCommit": "base"})
    }
    fn projection(plan: &Plan, facts: HashMap<String, NodeFacts>) -> Projection {
        let state = state::derive(plan, &facts);
        Projection {
            facts,
            details: HashMap::new(),
            integration_started: HashMap::new(),
            state,
            tip: "base".into(),
            integrated: HashMap::new(),
            generation: Generation {
                number: 1,
                base: "base".into(),
                reference: integration_ref("wave-id", 1),
            },
            final_facts: FinalFacts::default(),
            rounds: vec![],
            expert_used: false,
        }
    }
    fn detail(outcome: Outcome, approved_at: Option<&str>) -> PackageFact {
        PackageFact {
            outcome,
            interrupted: false,
            answered_seq: None,
            cause: None,
            question: None,
            reply: None,
            approved_at: approved_at.map(String::from),
        }
    }
    fn approved(id: &str) -> Attempt {
        Attempt {
            run_id: id.into(),
            outcome: Outcome::Approved,
        }
    }

    #[test]
    fn resume_intent_requires_absent_dispatch_marker_to_continue() {
        let home = std::env::temp_dir().join(format!(
            "wave-resume-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000020";
        let id = "20261128-181615-000021";
        let package = Journal::create(&home, id, &json!({"workflow": "code-package"})).unwrap();
        let intent = json!({"kind": "wave-resume-intent", "wave": wave, "node": "a",
            "runId": id, "seq": 7, "dispatchMarker": true});
        assert!(resume_not_dispatched(&home, id, wave, &intent));
        assert!(pending_resume(std::slice::from_ref(&intent), wave, "a", id).is_some());
        assert!(!resume_not_dispatched(&home, id, wave, &json!({"seq": 7})));
        package
            .write_value(&resume_marker(wave, 7), &json!({"seq": 7}))
            .unwrap();
        assert!(!resume_not_dispatched(&home, id, wave, &intent));
        let result = json!({"kind": "wave-resume-result", "wave": wave, "node": "a", "runId": id, "code": 0});
        assert!(pending_resume(&[intent, result], wave, "a", id).is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn answered_continuation_is_dispatched_before_integration_without_budget_charge() {
        fn unused(_: &Value) -> Result<Exit> {
            panic!("unexpected hook")
        }
        fn resume(_: &str) -> Result<Exit> {
            Ok(Exit {
                code: 0,
                result: json!({"status":"submitted"}),
            })
        }
        let hooks = Hooks {
            start_package: unused,
            resume_package: resume,
            review: unused,
        };
        let home = std::env::temp_dir().join(format!(
            "wave-answer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000040";
        let id = "20261128-181615-000041";
        let other = "20261128-181615-000042";
        let mut package = Journal::create(&home, id, &json!({"workflow":"code-package"})).unwrap();
        package
            .append(json!({"kind":"waiting", "question":"Continue?"}))
            .unwrap();
        package
            .append(json!({"kind":"rerun", "ownerAnswer":"yes"}))
            .unwrap();
        let answer_seq = package.events().last().unwrap()["seq"].as_u64().unwrap();
        let mut approved_package =
            Journal::create(&home, other, &json!({"workflow":"code-package"})).unwrap();
        approved_package
            .write_value("result.json", &json!({"verdict":"approved"}))
            .unwrap();
        approved_package
            .append(json!({"kind":"finished", "verdict":"approved"}))
            .unwrap();
        let mut wave_journal = Journal::create(&home, wave, &json!({"workflow":"wave"})).unwrap();
        for (node, run) in [("a", id), ("b", other)] {
            wave_journal
                .append(json!({"kind":"wave-launch-intent", "wave":wave, "node":node, "attempt":1}))
                .unwrap();
            wave_journal.append(json!({"kind":"wave-launch-run", "wave":wave, "node":node, "attempt":1, "runId":run})).unwrap();
        }
        // An exhausted infrastructure budget cannot block an answered continuation.
        for _ in 0..2 {
            wave_journal
                .append(json!({"kind":"wave-resume-intent", "wave":wave, "node":"a", "runId":id}))
                .unwrap();
            wave_journal.append(json!({"kind":"wave-resume-result", "wave":wave, "node":"a", "runId":id, "code":0})).unwrap();
        }
        let plan = plan_of(
            vec![node("a", vec![]), node("b", vec![])],
            vec![vec!["a", "b"]],
            2,
        );
        let project =
            |events: &[Value]| project_wave(&home, wave, &frozen(), &plan, events).unwrap();
        let lock = package.lock().unwrap();
        let live = project(wave_journal.events());
        assert!(plan_tick(&plan, &live).resume.is_empty());
        assert_eq!(live.details["a"].answered_seq, None);
        drop(lock);
        let ready = project(wave_journal.events());
        let tick = plan_tick(&plan, &ready);
        assert_eq!(tick.resume, vec![("a".into(), id.into())]);
        assert_eq!(tick.integrate.as_deref(), Some("b"));
        assert_eq!(ready.details["a"].answered_seq, Some(answer_seq));
        let output = status_report(wave, &plan, &ready, false);
        assert_eq!(output["escalations"][0]["kind"], "answered");
        assert_eq!(
            output["escalations"][0]["reply"],
            format!("zodchi flow wave resume {wave} --detach")
        );
        assert!(status_report(wave, &plan, &ready, true)["escalations"]
            .as_array()
            .unwrap()
            .is_empty());
        dispatch_resumes(&home, wave, &mut wave_journal, &ready, &tick, hooks).unwrap();
        let intent = wave_journal
            .events()
            .iter()
            .rev()
            .find(|e| e["kind"] == "wave-resume-intent")
            .unwrap();
        assert_eq!(intent["reason"], "answered");
        assert_eq!(intent["answerSeq"], answer_seq);
        assert!(package
            .file(&resume_marker(wave, intent["seq"].as_u64().unwrap()))
            .exists());
        let lost_again = project(wave_journal.events());
        assert_eq!(lost_again.facts["a"].infrastructure_used, 2);
        assert_eq!(lost_again.facts["a"].work_used, 0);
        assert_eq!(
            lost_again.details["a"].cause.as_deref(),
            Some("infrastructure resume budget exhausted")
        );
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn answered_pending_marker_is_not_dispatched_twice() {
        let home = std::env::temp_dir().join(format!(
            "wave-answer-marker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000050";
        let id = "20261128-181615-000051";
        let mut package = Journal::create(&home, id, &json!({"workflow":"code-package"})).unwrap();
        package.append(json!({"kind":"scope allowed"})).unwrap();
        let answer_seq = package.events().last().unwrap()["seq"].as_u64().unwrap();
        let mut journal = Journal::create(&home, wave, &json!({"workflow":"wave"})).unwrap();
        journal
            .append(json!({"kind":"wave-launch-intent", "wave":wave, "node":"a", "attempt":1}))
            .unwrap();
        journal
            .append(
                json!({"kind":"wave-launch-run", "wave":wave, "node":"a", "attempt":1, "runId":id}),
            )
            .unwrap();
        journal
            .append(
                json!({"kind":"wave-resume-intent", "wave":wave, "node":"a", "runId":id,
            "reason":"answered", "answerSeq":answer_seq, "dispatchMarker":true}),
            )
            .unwrap();
        let seq = journal.events().last().unwrap()["seq"].as_u64().unwrap();
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        let before = project_wave(&home, wave, &frozen(), &plan, journal.events()).unwrap();
        assert_eq!(plan_tick(&plan, &before).resume.len(), 1);
        assert_eq!(before.facts["a"].infrastructure_used, 0);
        package
            .write_value(&resume_marker(wave, seq), &json!({"seq":seq}))
            .unwrap();
        let after = project_wave(&home, wave, &frozen(), &plan, journal.events()).unwrap();
        assert!(plan_tick(&plan, &after).resume.is_empty());
        assert_eq!(after.details["a"].outcome, Outcome::Unknown);
        assert_eq!(after.facts["a"].infrastructure_used, 0);
        journal
            .append(
                json!({"kind":"wave-resume-result", "wave":wave, "node":"a", "runId":id, "code":0}),
            )
            .unwrap();
        let lost = project_wave(&home, wave, &frozen(), &plan, journal.events()).unwrap();
        assert!(lost.details["a"].interrupted);
        assert_eq!(lost.details["a"].answered_seq, None);
        assert_eq!(plan_tick(&plan, &lost).resume.len(), 1);
        journal
            .append(json!({"kind":"wave-resume-intent", "wave":wave, "node":"a", "runId":id}))
            .unwrap();
        journal
            .append(
                json!({"kind":"wave-resume-result", "wave":wave, "node":"a", "runId":id, "code":0}),
            )
            .unwrap();
        let lost_again = project_wave(&home, wave, &frozen(), &plan, journal.events()).unwrap();
        assert!(lost_again.details["a"].interrupted);
        assert_eq!(lost_again.facts["a"].infrastructure_used, 1);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn answer_supersedes_an_undispatched_interruption_intent_without_charging_it() {
        fn unused(_: &Value) -> Result<Exit> {
            panic!("unexpected hook")
        }
        fn resume(_: &str) -> Result<Exit> {
            Ok(Exit {
                code: 0,
                result: json!({}),
            })
        }
        let hooks = Hooks {
            start_package: unused,
            resume_package: resume,
            review: unused,
        };
        let home = std::env::temp_dir().join(format!(
            "wave-answer-supersede-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000070";
        let id = "20261128-181615-000071";
        let mut package = Journal::create(&home, id, &json!({"workflow":"code-package"})).unwrap();
        package.append(json!({"kind":"writer grant"})).unwrap();
        let mut journal = Journal::create(&home, wave, &json!({"workflow":"wave"})).unwrap();
        journal
            .append(json!({"kind":"wave-launch-intent", "wave":wave, "node":"a", "attempt":1}))
            .unwrap();
        journal
            .append(
                json!({"kind":"wave-launch-run", "wave":wave, "node":"a", "attempt":1, "runId":id}),
            )
            .unwrap();
        journal.append(json!({"kind":"wave-resume-intent", "wave":wave, "node":"a", "runId":id, "dispatchMarker":true})).unwrap();
        let old_seq = journal.events().last().unwrap()["seq"].as_u64().unwrap();
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        let p = project_wave(&home, wave, &frozen(), &plan, journal.events()).unwrap();
        assert_eq!(p.facts["a"].infrastructure_used, 0);
        let tick = plan_tick(&plan, &p);
        dispatch_resumes(&home, wave, &mut journal, &p, &tick, hooks).unwrap();
        let new_intent = journal
            .events()
            .iter()
            .rev()
            .find(|e| e["kind"] == "wave-resume-intent")
            .unwrap();
        assert_eq!(new_intent["supersedes"], old_seq);
        assert_eq!(new_intent["reason"], "answered");
        let after = project_wave(&home, wave, &frozen(), &plan, journal.events()).unwrap();
        assert_eq!(after.facts["a"].infrastructure_used, 0);
        assert!(after.details["a"].interrupted);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn all_engine_ready_events_project_as_answered_only_without_a_worker() {
        for event in [
            json!({"kind":"scope allowed"}),
            json!({"kind":"protected dropped"}),
            json!({"kind":"budget extended"}),
            json!({"kind":"writer grant"}),
            json!({"kind":"provider wait extended"}),
            json!({"kind":"rerun", "ownerAnswer":"yes"}),
        ] {
            let mut event = event;
            event["seq"] = json!(3);
            let idle = project_package("run", std::slice::from_ref(&event), None, false, None);
            assert_eq!(idle.answered_seq, Some(3));
            assert_eq!(idle.outcome, Outcome::Running);
            let live = project_package("run", &[event], None, true, None);
            assert_eq!(live.answered_seq, None);
        }
        let waiting = project_package(
            "run",
            &[json!({"kind":"waiting", "seq":3})],
            None,
            false,
            None,
        );
        assert!(matches!(waiting.outcome, Outcome::Waiting(_)));
        assert_eq!(waiting.answered_seq, None);
    }

    #[test]
    fn open_integration_status_uses_intent_time_and_frozen_command_limit() {
        let home = std::env::temp_dir().join(format!(
            "wave-integration-status-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000060";
        let id = "20261128-181615-000061";
        let mut package = Journal::create(&home, id, &json!({"workflow":"code-package"})).unwrap();
        package
            .write_value("result.json", &json!({"verdict":"approved"}))
            .unwrap();
        package
            .append(json!({"kind":"finished", "verdict":"approved"}))
            .unwrap();
        let mut plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        plan.packages[0].isolated_args = json!({"checkTimeoutMin":2.5});
        let events = vec![
            json!({"kind":"wave-launch-intent", "wave":wave, "node":"a", "attempt":1}),
            json!({"kind":"wave-launch-run", "wave":wave, "node":"a", "attempt":1, "runId":id}),
            json!({"kind":"wave-integrate-intent", "generation":1, "node":"a", "attempt":1,
                "at":"2026-11-30T12:34:56.000Z"}),
        ];
        let p = project_wave(&home, wave, &frozen(), &plan, &events).unwrap();
        let output = report(wave, &plan, &p);
        assert_eq!(output["nodes"][0]["state"], "integrating");
        assert_eq!(
            output["nodes"][0]["integrationStartedAt"],
            "2026-11-30T12:34:56.000Z"
        );
        assert_eq!(output["nodes"][0]["checkTimeoutMin"], 2.5);
        plan.packages[0].isolated_args = json!({});
        assert_eq!(report(wave, &plan, &p)["nodes"][0]["checkTimeoutMin"], 60.0);
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn tick_respects_slots_and_integrates_before_dependents() {
        let plan = plan_of(
            vec![
                node("a", vec![]),
                node("b", vec![]),
                node("c", vec!["a".into(), "b".into()]),
            ],
            vec![vec!["a", "b"], vec!["c"]],
            2,
        );
        let mut facts = HashMap::new();
        facts.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: String::new(),
                    outcome: Outcome::Running,
                }],
                ..Default::default()
            },
        );
        facts.insert("b".into(), NodeFacts::default());
        facts.insert("c".into(), NodeFacts::default());
        let p = projection(&plan, facts);
        let tick = plan_tick(&plan, &p);
        assert_eq!(tick.recover, vec![("a".into(), 1)]);
        assert_eq!(tick.launch, vec![("b".into(), 1)]);
        assert_eq!(tick.integrate, None);

        // Both roots approved: one integration per tick, the earlier approval first; the dependent waits.
        let mut facts = p.facts;
        for id in ["a", "b"] {
            facts.get_mut(id).unwrap().attempts = vec![approved(id)];
        }
        let mut p = projection(&plan, facts);
        p.details.insert(
            "a".into(),
            detail(Outcome::Approved, Some("2026-11-28T10:00:02Z")),
        );
        p.details.insert(
            "b".into(),
            detail(Outcome::Approved, Some("2026-11-28T10:00:01Z")),
        );
        let tick = plan_tick(&plan, &p);
        assert_eq!(
            (tick.integrate.as_deref(), tick.launch.len()),
            (Some("b"), 0)
        );
        assert!(!p.state.complete() && !p.state.quiescent());

        // An interrupted integration is settled before any other candidate.
        let mut facts = p.facts.clone();
        facts.get_mut("a").unwrap().integrating = true;
        let mut q = projection(&plan, facts);
        q.details = std::mem::take(&mut p.details);
        assert_eq!(plan_tick(&plan, &q).integrate.as_deref(), Some("a"));

        // With both integrated, the dependent launches as attempt 1.
        let mut facts = q.facts.clone();
        for id in ["a", "b"] {
            facts.get_mut(id).unwrap().integrated = true;
        }
        let tick = plan_tick(&plan, &projection(&plan, facts));
        assert_eq!((tick.launch, tick.integrate), (vec![("c".into(), 1)], None));
    }

    #[test]
    fn an_approved_dependent_waits_for_its_dependency_to_integrate() {
        let plan = plan_of(
            vec![node("a", vec![]), node("b", vec!["a".into()])],
            vec![vec!["a"], vec!["b"]],
            2,
        );
        let mut facts = HashMap::new();
        facts.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![approved("a1"), approved("a2")],
                rework: true,
                work_used: 1,
                ..Default::default()
            },
        );
        facts.insert(
            "b".into(),
            NodeFacts {
                attempts: vec![approved("b1")],
                ..Default::default()
            },
        );
        let tick = plan_tick(&plan, &projection(&plan, facts));
        assert_eq!(
            tick.integrate, None,
            "b's dependency is not integrated in this generation"
        );
        assert_eq!(
            tick.launch,
            vec![("a".into(), 3)],
            "a's rework is the next attempt"
        );
    }

    #[test]
    fn reconciler_backoff_is_capped_at_ten_seconds() {
        let mut delay = 2;
        let mut seen = vec![delay];
        for _ in 0..4 {
            delay = next_delay(delay, false);
            seen.push(delay);
        }
        assert_eq!(seen, [2, 4, 8, 10, 10]);
        assert_eq!(next_delay(10, true), 2);
    }

    #[test]
    fn resume_budget_only_escalates_a_further_interruption() {
        let mut facts = NodeFacts {
            infrastructure_used: 2,
            attempts: vec![Attempt {
                run_id: "run".into(),
                outcome: Outcome::Running,
            }],
            ..Default::default()
        };
        let mut detail = detail(Outcome::Running, None);
        apply_resume_budget(&mut facts, &mut detail);
        assert_eq!(facts.attempts[0].outcome, Outcome::Running);
        detail.interrupted = true;
        apply_resume_budget(&mut facts, &mut detail);
        assert_eq!(facts.attempts[0].outcome, Outcome::Unknown);
        assert!(!detail.interrupted);
        assert_eq!(
            detail.cause.as_deref(),
            Some("infrastructure resume budget exhausted")
        );
    }

    fn intent(node: &str, attempt: u32) -> Value {
        json!({"kind":"wave-launch-intent", "wave":"wave-id", "node":node, "attempt":attempt, "label":format!("key-{node}-{attempt}")})
    }

    #[test]
    fn unresolved_launch_occupies_a_slot_and_invalid_history_is_refused() {
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 2);
        let projected = project_wave(
            Path::new("unused"),
            "wave-id",
            &frozen(),
            &plan,
            &[intent("a", 1)],
        )
        .unwrap();
        assert_eq!(projected.state.nodes["a"], NodeState::Running);
        assert!(projected.state.frontier.is_empty());
        assert!(projected.details["a"].cause.is_some());
        assert!(project_wave(
            Path::new("unused"),
            "wave-id",
            &frozen(),
            &plan,
            &[intent("a", 1), intent("a", 1)]
        )
        .is_err());
    }

    #[test]
    fn failed_launch_is_escalated_without_another_attempt() {
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 2);
        let events = vec![
            intent("a", 1),
            json!({"kind":"wave-launch-unknown", "wave":"wave-id", "node":"a", "attempt":1, "cause":"launch failed"}),
        ];
        let projection =
            project_wave(Path::new("unused"), "wave-id", &frozen(), &plan, &events).unwrap();
        assert_eq!(projection.state.nodes["a"], NodeState::Failed);
        assert!(plan_tick(&plan, &projection).launch.is_empty());
        assert_eq!(
            report("wave-id", &plan, &projection)["escalations"][0]["cause"],
            "launch failed"
        );
        assert_eq!(plan_tick(&plan, &projection).recover, vec![("a".into(), 1)]);
        assert!(
            projection.state.quiescent(),
            "an unknown launch waits for the owner"
        );
    }

    #[test]
    fn unknown_unlinked_launch_reserves_slot_while_escalated() {
        let plan = plan_of(
            vec![node("a", vec![]), node("b", vec![])],
            vec![vec!["a", "b"]],
            1,
        );
        let mut facts = HashMap::new();
        facts.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: String::new(),
                    outcome: Outcome::Unknown,
                }],
                ..Default::default()
            },
        );
        facts.insert("b".into(), NodeFacts::default());
        let projection = projection(&plan, facts);
        let tick = plan_tick(&plan, &projection);
        assert!(tick.launch.is_empty());
        assert_eq!(tick.recover, vec![("a".into(), 1)]);
        assert_eq!(
            report("wave-id", &plan, &projection)["escalations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn unknown_launch_suggests_node_level_owner_commands() {
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        let events = vec![
            json!({"kind":"wave-launch-intent", "wave":"wave-id", "node":"a", "attempt":1, "label":"recorded-label"}),
            json!({"kind":"wave-launch-unknown", "wave":"wave-id", "node":"a", "attempt":1, "cause":"not found"}),
        ];
        let projection =
            project_wave(Path::new("unused"), "wave-id", &frozen(), &plan, &events).unwrap();
        let result = report("wave-id", &plan, &projection);
        let escalation = &result["escalations"][0];
        assert_eq!(escalation["kind"], "unknown");
        assert!(escalation["question"]
            .as_str()
            .unwrap()
            .contains("(wave-id, a, 1)"));
        assert!(escalation["question"]
            .as_str()
            .unwrap()
            .contains("recorded-label"));
        assert_eq!(escalation["reply"], "zodchi flow wave retry wave-id a --reason <text> or zodchi flow wave skip wave-id a --reason <text>");
        assert!(plan_tick(&plan, &projection).launch.is_empty());
        // The owner's retry makes a second attempt launchable and charges the budget.
        let mut retried = events.clone();
        retried.push(json!({"kind":"wave-retry", "node":"a", "attempt":1, "reason":"checked: never started"}));
        let projection =
            project_wave(Path::new("unused"), "wave-id", &frozen(), &plan, &retried).unwrap();
        assert_eq!(projection.state.nodes["a"], NodeState::Rework);
        assert_eq!(plan_tick(&plan, &projection).launch, vec![("a".into(), 2)]);
        assert!(rework_note(&retried, "a", 1)
            .unwrap()
            .contains("checked: never started"));
        retried.push(intent("a", 2));
        let projection =
            project_wave(Path::new("unused"), "wave-id", &frozen(), &plan, &retried).unwrap();
        assert_eq!(
            (
                projection.state.nodes["a"].clone(),
                projection.facts["a"].work_used
            ),
            (NodeState::Running, 1)
        );
        assert!(
            plan_tick(&plan, &projection)
                .recover
                .contains(&("a".into(), 2)),
            "only the last attempt is probed"
        );
    }

    #[test]
    fn approved_package_waits_for_worker_to_release_run_lock() {
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        let home = std::env::temp_dir().join(format!(
            "wave-approval-handoff-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "wave-id";
        let id = "20261128-181615-000031";
        let mut package = Journal::create(&home, id, &json!({"workflow": "code-package"})).unwrap();
        let lock = package.lock().unwrap();
        package
            .write_value("result.json", &json!({"verdict": "approved"}))
            .unwrap();
        package
            .append(json!({"kind": "finished", "verdict": "approved"}))
            .unwrap();
        let approved_at = package.events().last().unwrap()["at"].as_str().unwrap();
        let events = [
            intent("a", 1),
            json!({"kind":"wave-launch-run", "wave":wave, "node":"a", "attempt":1, "runId":id}),
        ];
        let project = || project_wave(&home, wave, &frozen(), &plan, &events).unwrap();

        let pending = project();
        assert_eq!(pending.state.nodes["a"], NodeState::Running);
        assert!(!pending.state.quiescent());
        assert!(plan_tick(&plan, &pending).idle());

        drop(lock);
        let ready = project();
        assert_eq!(ready.state.nodes["a"], NodeState::Approved);
        assert_eq!(plan_tick(&plan, &ready).integrate.as_deref(), Some("a"));
        assert_eq!(ready.details["a"].approved_at.as_deref(), Some(approved_at));
        for projection in [&pending, &ready] {
            let facts = &projection.facts["a"];
            assert_eq!(facts.attempts.len(), 1);
            assert_eq!(facts.attempts[0].run_id, id);
            assert_eq!((facts.work_used, facts.infrastructure_used), (0, 0));
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn integration_records_drive_integrated_rework_failed_and_budget() {
        let plan = plan_of(
            vec![node("a", vec![]), node("b", vec!["a".into()])],
            vec![vec!["a"], vec!["b"]],
            2,
        );
        let home = std::env::temp_dir().join(format!(
            "wave-integration-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let runs = [
            "20261128-181615-000031",
            "20261128-181615-000032",
            "20261128-181615-000033",
        ];
        for id in runs {
            let journal = Journal::create(&home, id, &json!({"workflow": "code-package"})).unwrap();
            let mut journal = journal;
            journal
                .append(json!({"kind": "finished", "verdict": "approved"}))
                .unwrap();
            journal
                .write_value(
                    "result.json",
                    &json!({"verdict": "approved", "approved": true}),
                )
                .unwrap();
        }
        let link = |attempt: u32| json!({"kind":"wave-launch-run", "wave":"wave-id", "node":"a", "attempt":attempt, "runId":runs[attempt as usize - 1]});
        let done = |attempt: u32, outcome: &str| {
            json!({"kind":"wave-integrate-done", "generation":1, "node":"a", "attempt":attempt,
            "runId":runs[attempt as usize - 1], "outcome":outcome, "commit":"c1", "tree":"t1", "receipt":{"ok":true,"tree":"t1"},
            "checks":[{"command":"node test.mjs","exitCode":1,"output":"clamp is wrong"}], "reason":"overlap"})
        };
        let project =
            |events: &[Value]| project_wave(&home, "wave-id", &frozen(), &plan, events).unwrap();
        let mut events = vec![
            intent("a", 1),
            link(1),
            json!({"kind":"wave-integrate-intent", "generation":1, "node":"a", "attempt":1}),
        ];
        assert_eq!(project(&events).state.nodes["a"], NodeState::Integrating);
        events.push(done(1, "red"));
        let p = project(&events);
        assert_eq!(
            (
                p.state.nodes["a"].clone(),
                p.state.nodes["b"].clone(),
                p.tip.as_str()
            ),
            (NodeState::Rework, NodeState::Pending, "base"),
            "a red integration leaves the tip and asks for a rework"
        );
        let note = rework_note(&events, "a", 1).unwrap();
        assert!(
            note.contains("node test.mjs") && note.contains("clamp is wrong"),
            "the rework brief carries the failing output"
        );
        events.extend([intent("a", 2), link(2), done(2, "blocked")]);
        let p = project(&events);
        assert_eq!(p.state.nodes["a"], NodeState::Failed);
        assert!(report("wave-id", &plan, &p)["escalations"][0]["cause"]
            .as_str()
            .unwrap()
            .contains("integration blocked: overlap"));
        events.extend([
            json!({"kind":"wave-retry", "node":"a", "attempt":2, "reason":"r"}),
            intent("a", 3),
            link(3),
            done(3, "red"),
        ]);
        let p = project(&events);
        assert_eq!(
            (p.state.nodes["a"].clone(), p.facts["a"].work_used),
            (NodeState::Broken, WORK_BUDGET),
            "no budget is left for another rework"
        );
        assert_eq!(p.state.nodes["b"], NodeState::BlockedBy("a".into()));
        // A green record without a receipt on its exact tree is refused outright.
        let mut forged = done(3, "green");
        forged["receipt"]["tree"] = json!("other");
        let mut bad = events.clone();
        bad.pop();
        bad.push(forged);
        assert!(project_wave(&home, "wave-id", &frozen(), &plan, &bad).is_err());
        let mut good = events.clone();
        good.pop();
        good.push(done(3, "green"));
        let p = project(&good);
        assert_eq!(
            (
                p.state.nodes["a"].clone(),
                p.state.nodes["b"].clone(),
                p.tip.as_str()
            ),
            (NodeState::Integrated, NodeState::Ready, "c1")
        );
        assert_eq!(p.integrated["a"], (runs[2].to_owned(), "c1".to_owned()));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn generations_follow_retarget_records() {
        let events = vec![json!({"kind":"wave-retarget", "generation":2, "base":"moved"})];
        let g = generation("wave-id", &frozen(), &events).unwrap();
        assert_eq!(
            g,
            Generation {
                number: 2,
                base: "moved".into(),
                reference: "refs/zodchi/integration/wave-id-g2".into()
            }
        );
        assert_eq!(
            generation("wave-id", &frozen(), &[]).unwrap().reference,
            "refs/zodchi/integration/wave-id"
        );
        assert!(generation(
            "wave-id",
            &frozen(),
            &[json!({"kind":"wave-retarget", "generation":3, "base":"x"})]
        )
        .is_err());
        // Integration records of an earlier generation do not count in a later one.
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        let old = json!({"kind":"wave-integrate-done", "generation":1, "node":"a", "attempt":1, "runId":"r", "outcome":"green",
            "commit":"c1", "tree":"t1", "receipt":{"ok":true,"tree":"t1"}});
        let p = project_wave(
            Path::new("unused"),
            "wave-id",
            &frozen(),
            &plan,
            &[old.clone(), events[0].clone()],
        )
        .unwrap();
        assert_eq!((p.tip.as_str(), p.integrated.len()), ("moved", 0));
        let amend = json!({"kind":"wave-amend", "generation":2, "base":"c1", "integrated":{"a":{"runId":"r", "commit":"c1"}}});
        let p = project_wave(
            Path::new("unused"),
            "wave-id",
            &frozen(),
            &plan,
            &[old.clone(), amend],
        )
        .unwrap();
        assert_eq!(
            (
                p.generation.number,
                p.tip.as_str(),
                p.state.nodes["a"].clone()
            ),
            (2, "c1", NodeState::Integrated)
        );
        let p = project_wave(Path::new("unused"), "wave-id", &frozen(), &plan, &[old]).unwrap();
        assert_eq!(p.tip, "c1");
    }

    #[test]
    fn missing_linked_package_escalates_without_stopping_independent_work() {
        let plan = plan_of(
            vec![node("a", vec![]), node("b", vec![])],
            vec![vec!["a", "b"]],
            2,
        );
        let events = vec![
            intent("a", 1),
            json!({"kind":"wave-launch-run", "wave":"wave-id", "node":"a", "attempt":1, "runId":"20261128-181615-000021"}),
        ];
        let projection =
            project_wave(Path::new("unused"), "wave-id", &frozen(), &plan, &events).unwrap();
        assert_eq!(projection.state.nodes["a"], NodeState::Failed);
        assert_eq!(plan_tick(&plan, &projection).launch, vec![("b".into(), 1)]);
        assert!(
            report("wave-id", &plan, &projection)["escalations"][0]["cause"]
                .as_str()
                .unwrap()
                .contains("cannot observe package")
        );
    }

    #[test]
    fn missing_launch_is_escalated_and_late_run_is_linked() {
        let home = std::env::temp_dir().join(format!(
            "wave-recovery-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000020";
        let id = "20261128-181615-000021";
        let mut journal = Journal::create(&home, wave, &json!({"workflow":"wave"})).unwrap();
        let (label, _) =
            super::super::journal::launch_intent(&mut journal, wave, "a", 1, "base", &json!({}))
                .unwrap();
        let tick = Tick {
            recover: vec![("a".into(), 1)],
            resume: vec![],
            launch: vec![],
            integrate: None,
        };
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        assert_eq!(
            journal
                .events()
                .iter()
                .filter(|e| e["kind"] == "wave-launch-unknown")
                .count(),
            1
        );
        Journal::create(
            &home,
            id,
            &json!({"workflow":"code-package", "inputs":{"args":{"label":label}}}),
        )
        .unwrap();
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        assert!(journal
            .events()
            .iter()
            .any(|e| e["kind"] == "wave-launch-run" && e["runId"] == id));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn unreadable_launch_lookup_escalates_without_stopping_reconciliation() {
        let home = std::env::temp_dir().join(format!(
            "wave-lookup-error-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let wave = "20261128-181615-000020";
        let mut journal = Journal::create(&home, wave, &json!({"workflow":"wave"})).unwrap();
        super::super::journal::launch_intent(&mut journal, wave, "a", 1, "base", &json!({}))
            .unwrap();
        std::fs::create_dir_all(journal::flows_dir(&home).join("20261128-181615-000021")).unwrap();
        let tick = Tick {
            recover: vec![("a".into(), 1)],
            resume: vec![],
            launch: vec![],
            integrate: None,
        };
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        let event = journal
            .events()
            .iter()
            .find(|event| event["kind"] == "wave-launch-unknown")
            .unwrap();
        assert!(event["cause"]
            .as_str()
            .unwrap()
            .contains("cannot reconcile launch"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn package_projection_does_not_resume_unknown_effects() {
        let safe = project_package("run", &[], None, false, None);
        assert!(safe.interrupted);
        let events =
            vec![json!({"kind":"intent", "step":"write", "attempt":1, "effect":"gateway job"})];
        let unknown = project_package("run", &events, None, false, None);
        assert!(!unknown.interrupted);
        assert_eq!(unknown.outcome, Outcome::Unknown);
        let stopped = project_package(
            "run",
            &[json!({"kind":"stop", "stoppedAt":"infrastructure at write"})],
            None,
            false,
            None,
        );
        assert!(!stopped.interrupted);
        assert_eq!(stopped.outcome, Outcome::Unknown);
        // A worker that never started says why only in its receipt.
        let receipt =
            json!({"status":"stopped", "stoppedAt":"start worker", "infra":"breakaway refused"});
        let unstarted = project_package("run", &[], None, false, Some(&receipt));
        assert_eq!(unstarted.outcome, Outcome::Unknown);
        assert_eq!(
            unstarted.cause.as_deref(),
            Some("package stopped at start worker: breakaway refused")
        );
    }

    #[test]
    fn package_projection_keeps_owner_question_and_scope_reply() {
        let events = vec![json!({"kind":"waiting", "step":"review", "question":"Continue?"})];
        let fact = project_package("run", &events, None, false, None);
        assert_eq!(fact.outcome, Outcome::Waiting("review".into()));
        assert_eq!(fact.question.as_deref(), Some("Continue?"));
        assert_eq!(
            fact.reply.as_deref(),
            Some("zodchi flow reply run --file <text>")
        );
        let events = vec![
            json!({"kind":"waiting", "step":"apply write", "question":"Allow?", "scope":["smoke.mjs"]}),
        ];
        let fact = project_package("run", &events, None, false, None);
        assert_eq!(fact.outcome, Outcome::Waiting("scope".into()));
        assert_eq!(
            fact.reply.as_deref(),
            Some("zodchi flow reply run --allow-files <file.json>")
        );
        let finished =
            vec![json!({"kind":"finished", "verdict":"approved", "at":"2026-11-28T10:00:00Z"})];
        let fact = project_package(
            "run",
            &finished,
            Some(&json!({"verdict":"approved"})),
            false,
            None,
        );
        assert_eq!(
            (fact.outcome, fact.approved_at.as_deref()),
            (Outcome::Approved, Some("2026-11-28T10:00:00Z"))
        );
    }

    #[test]
    fn report_escalates_root_once_and_keeps_blocked_descendant() {
        let plan = plan_of(
            vec![node("a", vec![]), node("b", vec!["a".into()])],
            vec![vec!["a"], vec!["b"]],
            2,
        );
        let mut facts = HashMap::new();
        facts.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "run".into(),
                    outcome: Outcome::Failed,
                }],
                ..Default::default()
            },
        );
        facts.insert("b".into(), NodeFacts::default());
        let result = report("wave-id", &plan, &projection(&plan, facts));
        assert_eq!(result["escalations"].as_array().unwrap().len(), 1);
        assert_eq!(result["escalations"][0]["reply"], "zodchi flow wave retry wave-id a --reason <text> or zodchi flow wave skip wave-id a --reason <text>");
        assert_eq!(result["nodes"][1]["state"], "blocked-by");
        assert_eq!(result["nodes"][1]["cause"], "a");
    }

    #[test]
    fn report_preserves_waiting_kind_and_reply() {
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 2);
        let mut facts = HashMap::new();
        facts.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![Attempt {
                    run_id: "run".into(),
                    outcome: Outcome::Waiting("scope".into()),
                }],
                ..Default::default()
            },
        );
        let mut p = projection(&plan, facts);
        p.details.insert(
            "a".into(),
            PackageFact {
                outcome: Outcome::Waiting("scope".into()),
                interrupted: false,
                answered_seq: None,
                cause: None,
                question: Some("Allow?".into()),
                reply: Some("zodchi flow reply run --allow-files <file.json>".into()),
                approved_at: None,
            },
        );
        let result = report("wave-id", &plan, &p);
        assert_eq!(result["escalations"][0]["kind"], "scope");
        assert_eq!(result["escalations"][0]["question"], "Allow?");
        assert_eq!(
            result["escalations"][0]["reply"],
            "zodchi flow reply run --allow-files <file.json>"
        );
    }

    #[test]
    fn report_escalates_a_failed_final_verification() {
        let plan = plan_of(vec![node("a", vec![])], vec![vec!["a"]], 1);
        let mut facts = HashMap::new();
        facts.insert(
            "a".into(),
            NodeFacts {
                attempts: vec![approved("r")],
                integrated: true,
                ..Default::default()
            },
        );
        let mut p = projection(&plan, facts);
        p.final_facts.verify = Some(json!({"runId": "v", "verdict": "failed", "cause": null}));
        let result = report("wave-id", &plan, &p);
        assert_eq!(result["escalations"].as_array().unwrap().len(), 1);
        assert_eq!(
            (
                result["escalations"][0]["kind"].as_str(),
                result["escalations"][0]["runId"].as_str()
            ),
            (Some("verify"), Some("v"))
        );
        p.final_facts.verify = Some(json!({"runId": "v", "verdict": "passed"}));
        p.final_facts.review =
            Some(json!({"runId": "r", "approved": false, "verdict": "changes_requested"}));
        assert_eq!(
            report("wave-id", &plan, &p)["escalations"][0]["kind"],
            "review"
        );
        p.final_facts.review = Some(json!({"runId": "r", "approved": true, "verdict": "approved"}));
        assert!(report("wave-id", &plan, &p)["escalations"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
