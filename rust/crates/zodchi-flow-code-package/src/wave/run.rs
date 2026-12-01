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

use super::{
    plan::{Node, Plan},
    state::{self, Attempt, NodeFacts, NodeState, Outcome, WaveState, WORK_BUDGET},
};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};
use zodchi_core::config::Config;
use zodchi_core::util::{GatewayError, Result};
use zodchi_flow_engine::boundary::{cut, Exit};
use zodchi_flow_engine::{
    claims,
    git::Git,
    journal::{self, Journal},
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
    let id = journal::new_run_id();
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

/// A projection is rebuilt from journal records on every tick. An intent with
/// no run link occupies a slot until recovery resolves it; it is never ready
/// for another launch merely because its package journal was not found.
pub(crate) struct Projection {
    pub facts: HashMap<String, NodeFacts>,
    pub details: HashMap<String, PackageFact>,
    /// Open integration intents, keyed by node.
    pub integration_started: HashMap<String, Value>,
    pub state: WaveState,
    pub generation: Generation,
    /// The last green integration of this generation, or its base.
    pub tip: String,
    /// Per integrated node: the run and commit of its green integration.
    pub integrated: HashMap<String, (String, String)>,
    pub final_facts: FinalFacts,
    pub rounds: Vec<Value>,
    pub expert_used: bool,
}

/// Decide which effects a tick may perform from one projection. Waiting nodes
/// do not occupy a worker slot, while an unlinked launch intent does.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Tick {
    pub recover: Vec<(String, u32)>,
    pub resume: Vec<(String, String)>,
    pub launch: Vec<(String, u32)>,
    pub integrate: Option<String>,
}

impl Tick {
    fn idle(&self) -> bool {
        self.resume.is_empty() && self.launch.is_empty() && self.integrate.is_none()
    }
}

pub(crate) fn plan_tick(plan: &Plan, projection: &Projection) -> Tick {
    let mut recover = Vec::new();
    let mut resume = Vec::new();
    let mut occupied = 0usize;
    for node in &plan.packages {
        // An ambiguous launch remains probeable even after it has become an
        // escalation. A late journal may settle it, but never launch again.
        if let Some(attempt) = projection.facts[&node.id].attempts.last() {
            // After an owner retry the superseded attempt is settled by the owner.
            if attempt.run_id.is_empty()
                && attempt.outcome == Outcome::Unknown
                && !projection.facts[&node.id].rework
            {
                recover.push((
                    node.id.clone(),
                    projection.facts[&node.id].attempts.len() as u32,
                ));
                // The worker may still appear on a later lookup. Keep its slot
                // reserved while reporting the unknown outcome as an escalation.
                occupied += 1;
            }
        }
        if projection.state.nodes[&node.id] != NodeState::Running {
            continue;
        }
        occupied += 1;
        let facts = &projection.facts[&node.id];
        if let Some(attempt) = facts.attempts.last() {
            if attempt.run_id.is_empty() {
                recover.push((node.id.clone(), facts.attempts.len() as u32));
            } else if projection
                .details
                .get(&node.id)
                .is_some_and(|detail| detail.interrupted || detail.answered_seq.is_some())
            {
                resume.push((node.id.clone(), attempt.run_id.clone()));
            }
        }
    }
    let launch = plan
        .packages
        .iter()
        .filter(|node| {
            matches!(
                projection.state.nodes[&node.id],
                NodeState::Ready | NodeState::Rework
            )
        })
        .take(plan.max_parallel.saturating_sub(occupied))
        .map(|node| {
            (
                node.id.clone(),
                projection.facts[&node.id].attempts.len() as u32 + 1,
            )
        })
        .collect();
    // One integration at a time, in an order consistent with the graph: an
    // interrupted integration first, then approved nodes whose dependencies are
    // integrated, in approval order.
    let integrating = plan
        .packages
        .iter()
        .find(|node| projection.state.nodes[&node.id] == NodeState::Integrating);
    let integrate = integrating
        .or_else(|| {
            let mut approved: Vec<_> = plan
                .packages
                .iter()
                .enumerate()
                .filter(|(_, node)| {
                    projection.state.nodes[&node.id] == NodeState::Approved
                        && node
                            .after
                            .iter()
                            .all(|dep| projection.state.nodes[dep] == NodeState::Integrated)
                })
                .collect();
            approved.sort_by_key(|(index, node)| {
                (
                    projection
                        .details
                        .get(&node.id)
                        .and_then(|d| d.approved_at.clone()),
                    *index,
                )
            });
            approved.first().map(|(_, node)| *node)
        })
        .map(|node| node.id.clone());
    Tick {
        recover,
        resume,
        launch,
        integrate,
    }
}

/// Resolve only already-recorded intents. A missing match is deliberately
/// left unresolved; it is never permission to start another package.
/// The caller holds the wave lock and must re-project after this returns.
pub(crate) fn recover_launches(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    tick: &Tick,
) -> Result<()> {
    for (node, attempt) in &tick.recover {
        let cause = match super::journal::reconcile_launch(home, journal, wave, node, *attempt) {
            Ok(Some(_)) => continue,
            Ok(None) => "launch intent has no matching package run; outcome is unknown".to_owned(),
            Err(error) => format!("cannot reconcile launch: {}", error.0),
        };
        if !journal.events().iter().any(|event| {
            event["kind"] == "wave-launch-unknown"
                && event["wave"] == wave
                && event["node"] == *node
                && event["attempt"] == *attempt
        }) {
            journal.append(json!({"kind": "wave-launch-unknown", "wave": wave,
                "node": node, "attempt": attempt,
                "cause": cause}))?;
        }
    }
    Ok(())
}

/// Execute the reconciler with the wave lock held by the caller. A cut after an
/// intent is deliberately recoverable only by looking up the recorded label.
/// The reconciler stops with result `escalated` once no node can change without
/// the owner; `wave resume` continues after the owner acted.
pub(crate) fn reconcile(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    frozen: &Value,
    plan: &Plan,
    hooks: Hooks,
) -> Result<Exit> {
    let mut delay = 2u64;
    loop {
        let projection = project_wave(home, wave, frozen, plan, journal.events())?;
        if projection.state.complete() {
            return match final_stage(home, wave, journal, frozen, plan, &projection, hooks)? {
                Some(exit) => Ok(exit),
                None => escalate(home, wave, journal, frozen, plan),
            };
        }
        let tick = plan_tick(plan, &projection);
        recover_launches(home, wave, journal, &tick)?;
        // Recovery can change both the available slots and the graph's
        // failure propagation. Schedule only from a fresh snapshot.
        let projection = project_wave(home, wave, frozen, plan, journal.events())?;
        let tick = plan_tick(plan, &projection);
        if tick.idle() && projection.state.quiescent() {
            return escalate(home, wave, journal, frozen, plan);
        }
        let mut changed = !tick.idle();
        dispatch_resumes(home, wave, journal, &projection, &tick, hooks)?;
        if let Some(node) = &tick.integrate {
            integrate_node(home, wave, journal, plan, &projection, node)?;
            // The tip moved or a rework is due: schedule launches from a fresh projection.
            delay = 2;
            continue;
        }
        for (node, attempt) in &tick.launch {
            if !launch_node(
                home,
                wave,
                journal,
                frozen,
                plan,
                &projection,
                node,
                *attempt,
                hooks,
            )? {
                changed = false;
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(delay));
        delay = next_delay(delay, changed);
    }
}

// Dispatch every projected continuation before starting a potentially long integration.
fn dispatch_resumes(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    projection: &Projection,
    tick: &Tick,
    hooks: Hooks,
) -> Result<()> {
    for (node, id) in &tick.resume {
        let answer = projection.details[node].answered_seq;
        if answer.is_some() && package_fact(home, id)?.answered_seq != answer {
            // The package acquired a worker or advanced since the tick.
            continue;
        }
        let pending = pending_resume(journal.events(), wave, node, id);
        // An undispatched interruption intent may precede a new owner
        // answer. Supersede it explicitly so this continuation stays free.
        let supersedes = pending
            .filter(|intent| answer.is_some() && intent["reason"] != "answered")
            .and_then(|intent| intent["seq"].as_u64());
        let seq = if let Some(intent) = pending.filter(|_| supersedes.is_none()) {
            intent["seq"]
                .as_u64()
                .ok_or_else(|| GatewayError("Invalid resume intent sequence".into()))?
        } else {
            let mut intent = json!({"kind": "wave-resume-intent", "wave": wave, "node": node,
                "runId": id, "dispatchMarker": true});
            if let Some(seq) = answer {
                intent["reason"] = json!("answered");
                intent["answerSeq"] = json!(seq);
            }
            if let Some(seq) = supersedes {
                intent["supersedes"] = json!(seq);
            }
            journal.append(intent)?;
            journal
                .events()
                .last()
                .and_then(|event| event["seq"].as_u64())
                .ok_or_else(|| GatewayError("Missing resume intent sequence".into()))?
        };
        cut("wave resume intent");
        let (package, _) = Journal::open(home, id)?;
        package.write_value(
            &resume_marker(wave, seq),
            &json!({"wave": wave, "node": node, "seq": seq}),
        )?;
        cut("wave resume dispatch marker");
        match (hooks.resume_package)(id) {
            Ok(exit) => journal.append(
                json!({"kind": "wave-resume-result", "wave": wave, "node": node,
                "runId": id, "code": exit.code, "result": exit.result}),
            )?,
            Err(error) => journal.append(
                json!({"kind": "wave-resume-result", "wave": wave, "node": node,
                "runId": id, "code": 2, "error": error.0}),
            )?,
        };
    }
    Ok(())
}

/// Reconciler backoff: 2, 4, 8, then at most 10 seconds; any change restarts it.
pub(crate) fn next_delay(delay: u64, changed: bool) -> u64 {
    if changed {
        2
    } else {
        (delay * 2).min(10)
    }
}

fn escalate(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    frozen: &Value,
    plan: &Plan,
) -> Result<Exit> {
    let projection = project_wave(home, wave, frozen, plan, journal.events())?;
    let mut result = report(wave, plan, &projection);
    journal.append(json!({"kind": "wave-escalated", "escalations": result["escalations"]}))?;
    result["runId"] = json!(wave);
    result["result"] = json!("escalated");
    result["next"] = if let Some(limit) = result["escalations"]
        .as_array()
        .and_then(|items| items.iter().find(|e| e["kind"] == "review-limit"))
    {
        limit["reply"].clone()
    } else {
        json!(format!("No node can change without the owner. Act on the escalations, then run zodchi flow wave resume {wave} --detach."))
    };
    Ok(Exit { code: 2, result })
}

/// The dependencies a launch builds on: each dependency's integrated run and commit.
fn dependency_record(node: &Node, projection: &Projection) -> Value {
    node.after
        .iter()
        .map(|dep| {
            let (run, commit) = projection.integrated.get(dep).cloned().unwrap_or_default();
            (dep.clone(), json!({"runId": run, "commit": commit}))
        })
        .collect::<serde_json::Map<_, _>>()
        .into()
}

/// The ref is moved only by the integration step. Refuse to build on a tip that
/// differs from the recorded one or lacks a dependency.
fn verified_tip(home: &Path, plan: &Plan, node: &Node, projection: &Projection) -> Result<String> {
    let repo = Path::new(&plan.repo);
    let recorded = crate::integrate::recorded_tip(home, repo, &projection.generation.reference)?;
    let tip = &projection.tip;
    if recorded
        .as_deref()
        .unwrap_or(projection.generation.base.as_str())
        != tip
    {
        return Err(GatewayError(format!(
            "{} is not at its recorded tip {tip}",
            projection.generation.reference
        )));
    }
    let git = Git::new(repo);
    for dep in &node.after {
        let (_, commit) = projection.integrated.get(dep).ok_or_else(|| {
            GatewayError(format!("Dependency {dep} of {} is not integrated", node.id))
        })?;
        if git
            .run(&["merge-base", "--is-ancestor", commit, tip])
            .is_err()
        {
            return Err(GatewayError(format!(
                "The integration tip {tip} lacks dependency {dep} ({commit})"
            )));
        }
    }
    Ok(tip.clone())
}

/// What a rework attempt's writer needs to know: the failing integration check
/// output, a dependency that changed, or the owner's retry reason.
fn rework_note(events: &[Value], node: &str, previous: u32) -> Option<String> {
    let retry = events
        .iter()
        .rev()
        .find(|e| e["kind"] == "wave-retry" && e["node"] == node && e["attempt"] == previous);
    if let Some(retry) = retry {
        return Some(format!("## Retry by the owner (attempt {})\n\nAttempt {previous} of this package did not finish. Start again from the current integration tip. The owner's reason: {}\n",
            previous + 1, retry["reason"].as_str().unwrap_or("")));
    }
    let done = events.iter().rev().find(|e| {
        e["kind"] == "wave-integrate-done" && e["node"] == node && e["attempt"] == previous
    })?;
    let mut note = format!("## Rework after a red integration (attempt {})\n\nThe approved candidate of attempt {previous} did not integrate onto the wave's integration tip. Its changes are not in the tip: make the change again on the current tip so that the integration check passes.\n",
        previous + 1);
    if done["outcome"] == "stale" {
        note.push_str(&format!(
            "\n{}\n",
            done["reason"].as_str().unwrap_or("A dependency changed.")
        ));
    }
    for check in done["checks"].as_array().into_iter().flatten() {
        note.push_str(&format!(
            "\nIntegration check failed: `{}` exited with {}.\n\n```text\n{}\n```\n",
            check["command"].as_str().unwrap_or(""),
            check["exitCode"],
            check["output"].as_str().unwrap_or("").trim_end()
        ));
    }
    Some(note)
}

/// Launch one attempt. Returns false when the launch could not be confirmed.
#[allow(clippy::too_many_arguments)]
fn launch_node(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    frozen: &Value,
    plan: &Plan,
    projection: &Projection,
    node_id: &str,
    attempt: u32,
    hooks: Hooks,
) -> Result<bool> {
    let node = plan
        .packages
        .iter()
        .find(|node| node.id == node_id)
        .ok_or_else(|| GatewayError(format!("Unknown node {node_id}")))?;
    let base = verified_tip(home, plan, node, projection)?;
    let deps = dependency_record(node, projection);
    let note = if attempt > 1 {
        rework_note(journal.events(), node_id, attempt - 1)
    } else {
        None
    };
    let (label, fresh) =
        super::journal::launch_intent(journal, wave, node_id, attempt, &base, &deps)?;
    if !fresh {
        return Ok(true);
    }
    cut("wave launch intent");
    let exit = super::journal::launch_args(
        journal,
        frozen,
        node_id,
        &label,
        &base,
        attempt,
        note.as_deref(),
    )
    .and_then(|args| (hooks.start_package)(&args));
    cut("wave launch run");
    if let Some(id) = exit
        .as_ref()
        .ok()
        .and_then(|exit| exit.result["runId"].as_str())
        .filter(|id| journal::is_run_id(id))
    {
        journal.append(
            json!({"kind": "wave-launch-run", "wave": wave, "node": node_id,
            "attempt": attempt, "runId": id}),
        )?;
        return Ok(true);
    }
    // Probe once before escalating: the launcher may have created a package
    // even when its response was lost.
    let lookup = super::journal::reconcile_launch(home, journal, wave, node_id, attempt);
    if !matches!(&lookup, Ok(Some(_))) {
        let mut cause = match exit {
            Ok(exit) => format!(
                "package launch returned no run id (exit {}){}",
                exit.code,
                exit.result["refused"]
                    .as_str()
                    .map(|why| format!(": {why}"))
                    .unwrap_or_default()
            ),
            Err(error) => format!("package launch failed: {}", error.0),
        };
        if let Err(error) = lookup {
            cause.push_str(&format!("; launch lookup failed: {}", error.0));
        }
        journal.append(json!({"kind": "wave-launch-unknown", "wave": wave,
            "node": node_id, "attempt": attempt, "cause": cause}))?;
    }
    Ok(false)
}

/// Integrate the last attempt of one approved node, journaled as an intent and a
/// result. `integrate.rs` resumes its own pending state, so repeating the call
/// after a cut settles the same candidate; it never moves the ref twice.
fn integrate_node(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    plan: &Plan,
    projection: &Projection,
    node_id: &str,
) -> Result<()> {
    let node = plan
        .packages
        .iter()
        .find(|node| node.id == node_id)
        .ok_or_else(|| GatewayError(format!("Unknown node {node_id}")))?;
    let facts = &projection.facts[node_id];
    let attempt = facts.attempts.len() as u32;
    let run = facts
        .attempts
        .last()
        .map(|a| a.run_id.clone())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| GatewayError(format!("Node {node_id} has no package run to integrate")))?;
    let g = &projection.generation;
    let base = |kind: &str| {
        json!({"kind": kind, "wave": wave, "generation": g.number, "node": node_id,
        "attempt": attempt, "runId": run, "reference": g.reference})
    };
    // A dependent built on a dependency that was since replaced must be redone.
    let intent = journal
        .events()
        .iter()
        .find(|e| {
            e["kind"] == "wave-launch-intent" && e["node"] == node_id && e["attempt"] == attempt
        })
        .cloned()
        .unwrap_or_default();
    for dep in &node.after {
        let current = projection.integrated.get(dep).map(|(run, _)| run.as_str());
        if intent["deps"][dep]["runId"].as_str() != current {
            let mut done = base("wave-integrate-done");
            done["outcome"] = json!("stale");
            done["reason"] = json!(format!(
                "Dependency {dep} was integrated from another attempt since this attempt started."
            ));
            journal.append(done)?;
            return Ok(());
        }
    }
    if !journal.events().iter().any(|e| {
        in_generation(e, "wave-integrate-intent", g.number)
            && e["node"] == node_id
            && e["attempt"] == attempt
    }) {
        let mut event = base("wave-integrate-intent");
        event["tip"] = json!(projection.tip);
        journal.append(event)?;
    }
    cut("wave integrate intent");
    let repo = Path::new(&plan.repo);
    let mut done = base("wave-integrate-done");
    match crate::integrate::integrate_run(home, repo, &run, &g.reference, &g.base, &plan.check) {
        Ok(state) => {
            let record = if state["candidateOutcome"] == "green" {
                Some(state["result"].clone())
            } else if state["status"] == "green" {
                state["integrated"]
                    .as_array()
                    .and_then(|items| items.last())
                    .cloned()
            } else {
                None
            };
            if let Some(record) = record.filter(|record| record["runId"] == run.as_str()) {
                let tip = Git::new(repo).rev(&g.reference)?;
                // Integrated means a green receipt on exactly the committed tree, now at the tip.
                if record["receipt"]["ok"] == true
                    && record["receipt"]["tree"] == record["tree"]
                    && record["commit"].as_str() == Some(tip.as_str())
                    && record["tree"].is_string()
                {
                    done["outcome"] = json!("green");
                    done["commit"] = record["commit"].clone();
                    done["tree"] = record["tree"].clone();
                    done["receipt"] = json!({"ok": true, "tree": record["receipt"]["tree"]});
                    // Persist only command results, never the check logs or checkout path.
                    if let Some(evidence) = record["receipt"]["evidence"].as_array() {
                        done["checks"] = json!(evidence.iter().map(|item|
                            json!({"command": item["command"], "exitCode": item["exitCode"]})
                        ).collect::<Vec<_>>());
                    }
                } else {
                    done["outcome"] = json!("blocked");
                    done["reason"] = json!("The integration record has no green receipt on its exact tree at the ref tip.");
                }
            } else if state["status"] == "red" && state["lastRed"]["runId"] == run.as_str() {
                done["outcome"] = json!("red");
                done["tree"] = state["lastRed"]["tree"].clone();
                done["checks"] = json!(state["lastRed"]["receipt"]["evidence"].as_array().into_iter().flatten()
                    .filter(|item| item["exitCode"] != 0)
                    .map(|item| json!({"command": item["command"], "exitCode": item["exitCode"],
                        "output": item["log"].as_str().map(|log| zodchi_flow_engine::checks::tail(log, 4000)).unwrap_or_default()}))
                    .collect::<Vec<_>>());
            } else {
                done["outcome"] = json!("blocked");
                done["reason"] = json!(format!(
                    "Unexpected integration state: {}",
                    state["reason"].as_str().unwrap_or("no result for this run")
                ));
            }
        }
        Err(error) => {
            done["outcome"] = json!("blocked");
            done["reason"] = json!(error.0);
        }
    }
    journal.append(done)?;
    Ok(())
}

fn find_run(home: &Path, workflow: &str, label: &str) -> Result<Option<String>> {
    let dir = journal::flows_dir(home);
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut found = None;
    for entry in entries {
        let entry = entry?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if !journal::is_run_id(&id) || !entry.file_type()?.is_dir() {
            continue;
        }
        let Ok((_, run)) = Journal::open(home, &id) else {
            continue;
        };
        if run["workflow"] == workflow && run["label"] == label {
            if found.is_some() {
                return Err(GatewayError(format!(
                    "Multiple {workflow} runs have label {label}"
                )));
            }
            found = Some(id);
        }
    }
    Ok(found)
}

fn review_done(generation: u64, tip: &str, id: Option<&str>, result: &Value) -> Value {
    json!({"kind": "wave-review-done", "generation": generation, "tip": tip,
        "runId": id.or_else(|| result["runId"].as_str()), "approved": result["approved"] == true,
        "verdict": result["verdict"], "cause": result["refused"].as_str().or_else(|| result["stoppedAt"].as_str())})
}

/// The final stage of a complete wave: a full verification of the tip, then an
/// independent branch-review of the tip against the generation's base. Returns
/// None when the owner must act.
fn final_stage(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    frozen: &Value,
    plan: &Plan,
    projection: &Projection,
    hooks: Hooks,
) -> Result<Option<Exit>> {
    let g = &projection.generation;
    let tip = projection.tip.clone();
    let repo = Path::new(&plan.repo);
    let mut result = report(wave, plan, projection);
    // An amendment must pass the final gates even if its approved candidate
    // produces no new commit: its base was the tip of a failed final stage.
    let amended = journal
        .events()
        .iter()
        .any(|e| in_generation(e, "wave-amend", g.number));
    let reference = final_reference(wave, journal.events(), g.number);
    let retargeted = journal
        .events()
        .iter()
        .any(|e| in_generation(e, "wave-retarget", g.number));
    if tip != g.base || amended || retargeted {
        if crate::integrate::recorded_tip(home, repo, &reference)?.as_deref() != Some(tip.as_str())
        {
            return Err(GatewayError(format!(
                "{} is not at its recorded tip {tip}",
                reference
            )));
        }
        let at_tip = |event: &Value, kind: &str| {
            in_generation(event, kind, g.number) && event["tip"] == tip.as_str()
        };
        let verify = match projection.final_facts.verify.clone() {
            Some(done) => done,
            None => {
                if !final_events(journal.events(), g.number, &tip)
                    .iter()
                    .any(|e| at_tip(e, "wave-verify-intent"))
                {
                    journal.append(
                        json!({"kind": "wave-verify-intent", "generation": g.number, "tip": tip}),
                    )?;
                }
                cut("wave verify intent");
                // A verification only runs checks on an exported tree; a repeat
                // after a cut has no other effect.
                let linked = final_events(journal.events(), g.number, &tip)
                    .iter()
                    .rev()
                    .find(|e| at_tip(e, "wave-verify-run"))
                    .and_then(|e| e["runId"].as_str().map(str::to_owned));
                let id = match linked {
                    Some(id) => Ok(id),
                    None => zodchi_flow_engine::verify::prepare(
                        &tip,
                        Some(repo),
                        &json!({}),
                        zodchi_flow_engine::verify::Selection::All,
                    )
                    .map(|(id, _)| id),
                };
                let mut done =
                    json!({"kind": "wave-verify-done", "generation": g.number, "tip": tip});
                match id {
                    Ok(id) => {
                        if !final_events(journal.events(), g.number, &tip)
                            .iter()
                            .any(|e| at_tip(e, "wave-verify-run"))
                        {
                            journal.append(json!({"kind": "wave-verify-run", "generation": g.number, "tip": tip, "runId": id}))?;
                        }
                        done["runId"] = json!(id);
                        match zodchi_flow_engine::verify::resume(&id, None, None) {
                            Ok(exit) => {
                                done["verdict"] = exit.result["verdict"].clone();
                                done["cause"] = exit.result["stoppedAt"].clone();
                            }
                            Err(error) => {
                                done["verdict"] = json!("failed");
                                done["cause"] = json!(error.0);
                            }
                        }
                    }
                    Err(error) => {
                        done["verdict"] = json!("failed");
                        done["cause"] = json!(error.0);
                    }
                }
                journal.append(done.clone())?;
                done
            }
        };
        if verify["verdict"] != "passed" {
            return Ok(None);
        }
        let review = match projection.final_facts.review.clone() {
            Some(done) => done,
            None => {
                let retry = journal
                    .events()
                    .iter()
                    .filter(|e| at_tip(e, "wave-final-retry"))
                    .count();
                let key = if retry == 0 {
                    json!([wave, "final", g.number, tip])
                } else {
                    json!([wave, "final", g.number, tip, retry])
                };
                let label =
                    super::journal::short_label(wave, "final", &format!("g{}", g.number), &key);
                if let Some(intent) = final_events(journal.events(), g.number, &tip)
                    .iter()
                    .find(|e| at_tip(e, "wave-review-intent"))
                    .cloned()
                {
                    // A reconciler stopped during the review. Settle it from the
                    // review's own journal; never start a second paid review.
                    let label = intent["label"].as_str().unwrap_or(&label).to_owned();
                    let settled = find_run(home, "branch-review", &label)
                        .ok()
                        .flatten()
                        .and_then(|id| {
                            let (review, _) = Journal::open(home, &id).ok()?;
                            let events = review.snapshot().ok()?;
                            let stored = review.read_value("result.json")?;
                            journal::finished_event(&events, Some(&stored))?;
                            Some(review_done(g.number, &tip, Some(&id), &stored))
                        });
                    let Some(done) = settled else {
                        if projection.final_facts.review_unknown.is_none() {
                            journal.append(json!({"kind": "wave-review-unknown", "generation": g.number, "tip": tip, "label": label,
                                "cause": "the final review was interrupted; its outcome is unknown"}))?;
                        }
                        return Ok(None);
                    };
                    journal.append(done.clone())?;
                    done
                } else {
                    if !review_allowed_or_stop(
                        journal,
                        g.number,
                        &tip,
                        projection.final_facts.limit_stop,
                    )? {
                        return Ok(None);
                    }
                    let args = review_args(
                        home,
                        journal,
                        frozen,
                        plan,
                        projection,
                        &label,
                        verify["runId"].as_str(),
                    )?;
                    journal.append(json!({"kind": "wave-review-intent", "generation": g.number, "tip": tip, "label": label}))?;
                    cut("wave review intent");
                    let done = match (hooks.review)(&args) {
                        Ok(exit) => review_done(g.number, &tip, None, &exit.result),
                        Err(error) => {
                            json!({"kind": "wave-review-done", "generation": g.number, "tip": tip,
                            "runId": null, "approved": false, "verdict": null, "cause": error.0})
                        }
                    };
                    journal.append(done.clone())?;
                    done
                }
            }
        };
        if review["approved"] != true {
            return Ok(None);
        }
        result["final"] = json!({"verify": final_view(&verify), "review": final_view(&review)});
    }
    result["runId"] = json!(wave);
    result["verdict"] = json!("approved");
    result["tip"] = json!(tip);
    result["base"] = json!(g.base);
    // Amend generations start at the previous integration tip, while landing
    // still compares the target branch with the last retarget (or original base).
    result["targetBase"] = journal
        .events()
        .iter()
        .rev()
        .find(|e| e["kind"] == "wave-retarget")
        .map(|e| e["base"].clone())
        .unwrap_or_else(|| frozen["baseCommit"].clone());
    result["reference"] = json!(reference);
    result["generation"] = json!(g.number);
    result["targetBranch"] = frozen["targetBranch"].clone();
    if result["targetBase"] != tip {
        result["next"] = json!(format!("zodchi flow wave land {wave}"));
    }
    journal.append(
        json!({"kind": "finished", "verdict": "approved", "generation": g.number, "tip": tip}),
    )?;
    journal.write_value("result.json", &result)?;
    Ok(Some(Exit { code: 0, result }))
}

fn final_view(done: &Value) -> Value {
    json!({"runId": done["runId"], "verdict": done["verdict"], "approved": done.get("approved"), "cause": done["cause"]})
}

const REVIEW_ANSWER_CHARS: usize = 2_000;
const REVIEW_DECISIONS_CHARS: usize = 24_000;
const REVIEW_TRUNCATED: &str = "\n[truncated]";

fn truncate_review_text(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let keep = limit.saturating_sub(REVIEW_TRUNCATED.chars().count());
    format!(
        "{}{}",
        text.chars().take(keep).collect::<String>(),
        REVIEW_TRUNCATED
    )
}

// Screen the entire paragraph before cutting it, so a secret crossing the limit
// cannot escape the same screening used for recorded owner answers.
fn amendment_reason(
    brief: &str,
    scrubber: &zodchi_flow_engine::input_common::Scrubber,
    places: &[(String, &str)],
) -> Option<String> {
    let mut lines = brief.lines();
    let goal = lines.by_ref().find(|line| {
        let line = line.trim();
        let heading = line.trim_start_matches('#');
        heading.len() < line.len()
            && heading.starts_with(' ')
            && heading
                .trim()
                .trim_end_matches('#')
                .trim()
                .eq_ignore_ascii_case("goal")
    });
    goal?;
    let paragraph: Vec<_> = lines
        .skip_while(|line| line.trim().is_empty())
        .take_while(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
        .collect();
    if paragraph.is_empty() {
        return None;
    }
    Some(truncate_review_text(
        &scrubber.text(&paragraph.join("\n"), places),
        REVIEW_ANSWER_CHARS,
    ))
}

fn amendment_event(
    mut event: Value,
    fix: Value,
    scrubber: &zodchi_flow_engine::input_common::Scrubber,
    places: &[(String, &str)],
) -> Value {
    event["reason"] = json!(amendment_reason(
        fix["brief"].as_str().unwrap_or(""),
        scrubber,
        places
    ));
    event["fix"] = fix;
    event
}

/// Use only a green integration whose committed tip and receipt agree.
fn integration_section(events: &[Value], tip: &str) -> String {
    let mut text = String::from("\n## Integration check\n\n");
    let event = events.iter().rev().find(|e| {
        e["kind"] == "wave-integrate-done"
            && e["outcome"] == "green"
            && e["commit"] == tip
            && e["tree"].is_string()
            && e["receipt"]["ok"] == true
            && e["receipt"]["tree"] == e["tree"]
    });
    let Some(event) = event else {
        text.push_str("No green integration receipt for this tip was recorded.\n");
        return text;
    };
    let tree = event["tree"].as_str().unwrap_or("");
    let at = event["at"].as_str().unwrap_or("time not recorded");
    if let Some(checks) = event["checks"].as_array() {
        text.push_str(&format!("The following commands ran on exactly tree {tree}, the tree of the tip under review. Integration recorded at {at}.\n"));
        for check in checks {
            if let (Some(command), Some(code)) =
                (check["command"].as_str(), check["exitCode"].as_i64())
            {
                // JSON quoting preserves multiline commands while keeping each entry on one line.
                text.push_str(&format!("- {} (exit code {code})\n", json!(command)));
            }
        }
    } else {
        text.push_str(&format!("A green integration of exactly tree {tree} was recorded at {at}; its command results were not recorded in the wave journal.\n"));
    }
    text
}

/// Package journals must belong to the currently integrated attempts only.
fn decisions_section(wave_events: &[Value], packages: &[(String, Vec<Value>)]) -> String {
    let mut body = String::new();
    for (node, events) in packages {
        let mut entries = String::new();
        for (index, event) in events.iter().enumerate() {
            if matches!(event["kind"].as_str(), Some("rerun" | "writer grant")) {
                if let Some(answer) = event.get("ownerAnswer").filter(|v| !v.is_null()) {
                    let question = events[..index]
                        .iter()
                        .rev()
                        .find(|wait| {
                            wait["kind"] == "waiting"
                                && (wait["step"] == event["step"]
                                    || (wait["writerStep"].is_string()
                                        && wait["writerStep"] == event["step"]))
                        })
                        .and_then(|wait| wait["question"].as_str())
                        .unwrap_or("Question not recorded");
                    let answer = answer
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| answer.to_string());
                    entries.push_str(&format!(
                        "- Question: {}\n  Answer: {}\n",
                        question.split_whitespace().collect::<Vec<_>>().join(" "),
                        truncate_review_text(&answer, REVIEW_ANSWER_CHARS)
                    ));
                    for field in ["writerDirection", "fixDirection", "expertDirection"] {
                        if let Some(direction) = event[field].as_str() {
                            entries.push_str(&format!(
                                "  Direction: {}\n",
                                truncate_review_text(direction, REVIEW_ANSWER_CHARS)
                            ));
                        }
                    }
                }
            }
        }
        for approval in journal::scope_approvals(events) {
            for file in approval["files"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                entries.push_str(&format!("- Approved extra file: {file}\n"));
            }
        }
        if !entries.is_empty() {
            body.push_str(&format!("\n### Package {node}\n{entries}"));
        }
    }
    let mut wave = String::new();
    for event in wave_events {
        let kind = match event["kind"].as_str() {
            Some("wave-retry") => "Retry",
            Some("wave-final-retry") => "Final retry",
            Some("wave-skip") => "Skip",
            Some("wave-amend") => "Amendment",
            _ => continue,
        };
        let node = event["node"]
            .as_str()
            .map(|n| format!(" {n}"))
            .unwrap_or_default();
        let reason = event["reason"].as_str().unwrap_or("reason not recorded");
        wave.push_str(&format!(
            "- {kind}{node}: {}\n",
            truncate_review_text(reason, REVIEW_ANSWER_CHARS)
        ));
    }
    if !wave.is_empty() {
        body.push_str(&format!("\n### Wave\n{wave}"));
    }
    if body.is_empty() {
        return String::new();
    }
    let text = format!("\n## Decisions recorded during the wave\n\nThese are settled decisions of the owner and approved scope. Report disagreement as a note, not a finding.\n{body}");
    truncate_review_text(&text, REVIEW_DECISIONS_CHARS)
}

/// The final review compares the tip with the target base. Its authors are
/// the writers of every integrated attempt, so the reviewer differs from them.
fn review_args(
    home: &Path,
    journal: &Journal,
    frozen: &Value,
    plan: &Plan,
    projection: &Projection,
    label: &str,
    verification: Option<&str>,
) -> Result<Value> {
    let repo = Path::new(&plan.repo);
    let mut authors: Vec<String> = Vec::new();
    let mut package_events = Vec::new();
    let mut brief = format!("# Wave {}: final review\n\nThe integration tip combines these packages. Review the whole change against the base.\n", plan.label);
    for node in &plan.packages {
        let Some((run, _)) = projection.integrated.get(&node.id) else {
            continue;
        };
        for writer in
            zodchi_flow_engine::package_source::Source::load(home, repo, run)?.writers()?
        {
            if !authors.contains(&writer) {
                authors.push(writer);
            }
        }
        let (package_journal, _) = Journal::open(home, run)?;
        package_events.push((node.id.clone(), package_journal.snapshot()?));
        let text = frozen["packages"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|p| p["id"] == node.id.as_str())
            .and_then(|p| p["brief"].as_str())
            .unwrap_or("");
        brief.push_str(&format!(
            "\n## Package {}\n\n{}\n",
            node.id,
            text.trim_end()
        ));
    }
    brief.push_str(&integration_section(journal.events(), &projection.tip));
    brief.push_str(&decisions_section(journal.events(), &package_events));
    let name = format!("wave-final-brief-g{}.md", projection.generation.number);
    let path = std::path::absolute(journal.write_text(&name, &brief)?)?;
    let target_base = journal
        .events()
        .iter()
        .rev()
        .find(|e| e["kind"] == "wave-retarget")
        .and_then(|e| e["base"].as_str())
        .or_else(|| frozen["baseCommit"].as_str())
        .ok_or_else(|| GatewayError("Invalid target base".into()))?;
    let mut args = json!({"repo": std::path::absolute(repo)?, "base": target_base, "head": projection.tip,
        "label": label, "author": authors, "brief": path});
    if let Some(id) = verification {
        args["verificationRun"] = json!(id);
    }
    Ok(args)
}

/// A finished wave: the stored result, written after its last finished event and
/// after any later retarget.
pub(crate) fn finished_result(journal: &Journal, events: &[Value]) -> Option<Value> {
    let result = journal.read_value("result.json")?;
    journal::finished_event(events, Some(&result))?;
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

/// Run a previously frozen wave in the current process. A detached facade
/// worker can call the same entry point; taking the lock before loading the
/// events prevents two reconcilers from making scheduling decisions at once.
pub fn reconcile_locked(id: &str, hooks: Hooks) -> Result<Exit> {
    let home = Config::new(None)?.home;
    let (mut journal, run) = Journal::open(&home, id)?;
    if run["workflow"] != "wave" {
        return Err(GatewayError(format!("{id} is not a wave")));
    }
    let _lock = journal.lock()?;
    journal.load()?;
    finish_owner_acceptance(&mut journal)?;
    let frozen = &run["inputs"];
    if let Some(result) = finished_result(&journal, journal.events()) {
        if !retarget(id, &mut journal, frozen, &result)? {
            return Ok(Exit { code: 0, result });
        }
    } else if journal
        .events()
        .iter()
        .any(|e| e["kind"] == "wave-retarget")
    {
        // A cut between the retarget record and the removal of the old result.
        let _ = std::fs::remove_file(journal.file("result.json"));
    }
    let frozen = super::journal::with_fixes(frozen, journal.events())?;
    let plan = super::journal::restore(&frozen)?;
    reconcile(&home, id, &mut journal, &frozen, &plan, hooks)
}

/// The target moved past a finished, unlanded wave: start a new integration
/// generation on the new target. Returns false when nothing is to be done.
fn retarget(wave: &str, journal: &mut Journal, frozen: &Value, result: &Value) -> Result<bool> {
    let (Some(tip), Some(base)) = (
        result["tip"].as_str(),
        result["targetBase"]
            .as_str()
            .or_else(|| result["base"].as_str()),
    ) else {
        return Ok(false);
    };
    if tip == base || landed(journal.events(), result) {
        return Ok(false);
    }
    let repo = frozen["repo"]
        .as_str()
        .ok_or_else(|| GatewayError("Invalid frozen repository".into()))?;
    let branch = frozen["targetBranch"]
        .as_str()
        .ok_or_else(|| GatewayError("Invalid frozen target branch".into()))?;
    let git = Git::new(Path::new(repo));
    let target = git.rev(&format!("refs/heads/{branch}"))?;
    if target == base
        || git
            .run(&["merge-base", "--is-ancestor", tip, &target])
            .is_ok()
    {
        return Ok(false);
    }
    let number = generation(wave, frozen, journal.events())?.number + 1;
    journal.append(
        json!({"kind": "wave-retarget", "generation": number, "base": target,
        "reference": integration_ref(wave, number), "previousTip": tip}),
    )?;
    cut("wave retarget");
    std::fs::remove_file(journal.file("result.json"))?;
    Ok(true)
}

/// Prepare a detached `wave resume`: under the wave lock, start a new integration
/// generation when the target moved past a finished, unlanded wave. Returns
/// whether a reconciler has work. A live reconciler holds the lock; the launch
/// then reports it.
pub fn prepare_resume(id: &str) -> Result<bool> {
    let home = Config::new(None)?.home;
    let (mut journal, run) = Journal::open(&home, id)?;
    if run["workflow"] != "wave" {
        return Err(GatewayError(format!("{id} is not a wave")));
    }
    let Ok(_lock) = journal.lock() else {
        return Ok(true);
    };
    journal.load()?;
    match finished_result(&journal, journal.events()) {
        None => Ok(true),
        Some(result) => retarget(id, &mut journal, &run["inputs"], &result),
    }
}

pub(crate) fn project_wave(
    home: &Path,
    wave: &str,
    frozen: &Value,
    plan: &Plan,
    events: &[Value],
) -> Result<Projection> {
    let mut facts = HashMap::new();
    let mut details = HashMap::new();
    let generation = generation(wave, frozen, events)?;
    for event in events
        .iter()
        .filter(|event| event["kind"] == "wave-launch-intent" || event["kind"] == "wave-launch-run")
    {
        let node = event["node"].as_str().unwrap_or("");
        let attempt = event["attempt"].as_u64().unwrap_or(0);
        if event["wave"] != wave
            || !plan.packages.iter().any(|item| item.id == node)
            || attempt == 0
        {
            return Err(GatewayError("Invalid wave launch record".into()));
        }
        if event["kind"] == "wave-launch-run"
            && !events.iter().any(|intent| {
                intent["kind"] == "wave-launch-intent"
                    && intent["wave"] == wave
                    && intent["node"] == node
                    && intent["attempt"] == attempt
            })
        {
            return Err(GatewayError(format!(
                "Launch link without intent for {node} attempt {attempt}"
            )));
        }
    }
    // The tip is the commit of the last green integration of this generation.
    let mut tip = generation.base.clone();
    let mut integrated = HashMap::new();
    let mut integration_started = HashMap::new();
    // An amendment starts at the previous checked tip, which already contains
    // these dependencies. Retargets instead rebuild the entire graph.
    if let Some(amend) = events
        .iter()
        .rev()
        .find(|e| in_generation(e, "wave-amend", generation.number))
    {
        let carried = amend["integrated"]
            .as_object()
            .ok_or_else(|| GatewayError("Invalid amend integration snapshot".into()))?;
        for (node, record) in carried {
            let run = record["runId"]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid amend run".into()))?;
            let commit = record["commit"]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid amend commit".into()))?;
            integrated.insert(node.clone(), (run.to_owned(), commit.to_owned()));
        }
    }
    for event in events.iter().filter(|e| {
        in_generation(e, "wave-integrate-done", generation.number) && e["outcome"] == "green"
    }) {
        let (Some(node), Some(run), Some(commit)) = (
            event["node"].as_str(),
            event["runId"].as_str(),
            event["commit"].as_str(),
        ) else {
            return Err(GatewayError("Invalid wave integration record".into()));
        };
        // Only a green receipt on the exact committed tree counts.
        if event["receipt"]["ok"] != true
            || event["receipt"]["tree"] != event["tree"]
            || !event["tree"].is_string()
        {
            return Err(GatewayError(format!(
                "Integration record of {node} has no green receipt on its tree"
            )));
        }
        tip = commit.to_owned();
        integrated.insert(node.to_owned(), (run.to_owned(), commit.to_owned()));
    }
    for node in &plan.packages {
        let mut node_facts = NodeFacts::default();
        let intents: Vec<_> = events
            .iter()
            .filter(|event| event["kind"] == "wave-launch-intent" && event["node"] == node.id)
            .collect();
        for (index, intent) in intents.iter().enumerate() {
            let attempt = (index + 1) as u64;
            if intent["wave"] != wave || intent["attempt"].as_u64() != Some(attempt) {
                return Err(GatewayError(format!(
                    "Invalid launch history for {}",
                    node.id
                )));
            }
            let links: Vec<_> = events
                .iter()
                .filter(|event| {
                    event["kind"] == "wave-launch-run"
                        && event["wave"] == wave
                        && event["node"] == node.id
                        && event["attempt"] == attempt
                })
                .collect();
            if links.len() > 1 {
                return Err(GatewayError(format!(
                    "Multiple launch links for {} attempt {attempt}",
                    node.id
                )));
            }
            if let Some(link) = links.first() {
                let id = link["runId"]
                    .as_str()
                    .filter(|id| journal::is_run_id(id))
                    .ok_or_else(|| GatewayError(format!("Invalid launch link for {}", node.id)))?;
                // A linked journal may have disappeared or become unreadable.
                // Its outcome is unknown, but that must not stop supervision
                // of independent packages or permit another launch.
                let mut fact = package_fact(home, id).unwrap_or_else(|error| PackageFact {
                    outcome: Outcome::Unknown,
                    interrupted: false,
                    answered_seq: None,
                    cause: Some(format!("cannot observe package {id}: {}", error.0)),
                    question: None,
                    reply: None,
                    approved_at: None,
                });
                // A lost or rejected resume response is ambiguous. Do not
                // spend another resume until the owner resolves it.
                // A successful launch followed by the same answer and a dead
                // worker is a new interruption, not another free continuation.
                let last_resume = events.iter().rev().find(|event| {
                    event["kind"] == "wave-resume-intent"
                        && event["wave"] == wave
                        && event["node"] == node.id
                        && event["runId"] == id
                });
                let same_answer = fact.answered_seq.is_some_and(|seq| {
                    last_resume.is_some_and(|intent| {
                        intent["reason"] == "answered" && intent["answerSeq"].as_u64() == Some(seq)
                    })
                });
                if fact
                    .answered_seq
                    .is_some_and(|seq| answered_dispatched(events, wave, &node.id, id, seq))
                {
                    fact.answered_seq = None;
                    fact.interrupted = true;
                }
                let mut undispatched = false;
                if fact.interrupted || fact.answered_seq.is_some() {
                    if let Some(intent) = pending_resume(events, wave, &node.id, id) {
                        let safe = resume_not_dispatched(home, id, wave, intent);
                        undispatched = safe && intent["reason"] != "answered";
                        if !safe {
                            fact.interrupted = false;
                            fact.answered_seq = None;
                            fact.outcome = Outcome::Unknown;
                            fact.cause = Some("package resume outcome is unknown or failed".into());
                            fact.question = Some("Inspect the package worker and journal before deciding whether to resume or close it.".into());
                            fact.reply = Some(format!("zodchi flow code-package --resume {id} --detach or zodchi flow close {id} --reason <text>"));
                        }
                    } else if (fact.interrupted || same_answer)
                        && events
                            .iter()
                            .rev()
                            .find(|event| {
                                event["kind"] == "wave-resume-result"
                                    && event["wave"] == wave
                                    && event["node"] == node.id
                                    && event["runId"] == id
                            })
                            .is_some_and(|event| event["code"] != 0)
                    {
                        fact.interrupted = false;
                        fact.answered_seq = None;
                        fact.outcome = Outcome::Unknown;
                        fact.cause = Some("package resume outcome is unknown or failed".into());
                        fact.question = Some("Inspect the package worker and journal before deciding whether to resume or close it.".into());
                        fact.reply = Some(format!("zodchi flow code-package --resume {id} --detach or zodchi flow close {id} --reason <text>"));
                    }
                }
                if undispatched {
                    node_facts.infrastructure_used = 1;
                }
                node_facts.attempts.push(Attempt {
                    run_id: id.to_owned(),
                    outcome: fact.outcome.clone(),
                });
                details.insert(node.id.clone(), fact);
            } else {
                let unknown = events.iter().find(|event| {
                    event["kind"] == "wave-launch-unknown"
                        && event["wave"] == wave
                        && event["node"] == node.id
                        && event["attempt"] == attempt
                });
                let outcome = if unknown.is_some() {
                    Outcome::Unknown
                } else {
                    Outcome::Running
                };
                node_facts.attempts.push(Attempt {
                    run_id: String::new(),
                    outcome: outcome.clone(),
                });
                details.insert(node.id.clone(), PackageFact { outcome, interrupted: false, answered_seq: None,
                    cause: Some(unknown.and_then(|event| event["cause"].as_str()).unwrap_or(
                        "launch intent has no linked run; recovery is required").into()),
                    question: unknown.map(|_| format!("Inspect launch intent ({wave}, {}, {attempt}), expected label {}. No automatic retry will be made.",
                        node.id, intent["label"].as_str().unwrap_or("<missing>"))),
                    reply: None, approved_at: None });
            }
        }
        let pending_credit = node_facts.infrastructure_used;
        node_facts.infrastructure_used = (events
            .iter()
            .filter(|event| {
                event["kind"] == "wave-resume-intent"
                    && event["wave"] == wave
                    && event["node"] == node.id
                    && event["reason"] != "answered"
                    && !events.iter().any(|later| {
                        later["kind"] == "wave-resume-intent"
                            && later["wave"] == wave
                            && later["node"] == node.id
                            && later["supersedes"].as_u64().is_some()
                            && later["supersedes"] == event["seq"]
                    })
            })
            .count() as u32)
            .saturating_sub(pending_credit);
        // Exhaustion matters only after the resumed worker is lost again. A
        // live worker or a successful result must not be marked broken just
        // because it consumed the last available resume.
        if let Some(detail) = details.get_mut(&node.id) {
            apply_resume_budget(&mut node_facts, detail);
        }
        // Integration and owner decisions about the last attempt.
        let last = node_facts.attempts.len() as u64;
        node_facts.integrated = integrated.contains_key(&node.id);
        node_facts.skipped = events
            .iter()
            .any(|e| e["kind"] == "wave-skip" && e["node"] == node.id);
        if last > 0 {
            let of_last = |e: &&Value, kind: &str| {
                in_generation(e, kind, generation.number)
                    && e["node"] == node.id
                    && e["attempt"] == last
            };
            let done = events
                .iter()
                .rev()
                .find(|e| of_last(e, "wave-integrate-done"));
            let approved = node_facts
                .attempts
                .last()
                .is_some_and(|a| a.outcome == Outcome::Approved);
            if approved && !node_facts.integrated {
                match done.and_then(|d| d["outcome"].as_str()) {
                    Some("red" | "stale") => node_facts.rework = true,
                    Some("blocked") => {
                        node_facts.attempts.last_mut().unwrap().outcome = Outcome::Failed;
                        if let Some(detail) = details.get_mut(&node.id) {
                            detail.outcome = Outcome::Failed;
                            detail.cause = Some(format!(
                                "integration blocked: {}",
                                done.unwrap()["reason"].as_str().unwrap_or("unknown")
                            ));
                        }
                    }
                    Some(_) => {}
                    None => {
                        if let Some(intent) =
                            events.iter().find(|e| of_last(e, "wave-integrate-intent"))
                        {
                            node_facts.integrating = true;
                            integration_started.insert(node.id.clone(), intent["at"].clone());
                        }
                    }
                }
            }
            if events
                .iter()
                .any(|e| e["kind"] == "wave-retry" && e["node"] == node.id && e["attempt"] == last)
            {
                node_facts.rework = true;
            }
        }
        // Every attempt after the first is charged; the count cannot be reset.
        node_facts.work_used = node_facts.attempts.len().saturating_sub(1) as u32;
        node_facts.budget_exhausted = node_facts.rework && node_facts.work_used >= WORK_BUDGET;
        facts.insert(node.id.clone(), node_facts);
    }
    // Only probe nodes that are otherwise ready. A waiting or running package
    // owns its own claim and must not be reported as held by itself.
    let initial = state::derive(plan, &facts);
    for node in &plan.packages {
        if !matches!(
            initial.nodes[&node.id],
            NodeState::Ready | NodeState::Rework
        ) {
            continue;
        }
        let attempt = facts[&node.id].attempts.len() as u32 + 1;
        let label = super::journal::launch_label(wave, &node.id, attempt);
        facts.get_mut(&node.id).unwrap().held_by = claim_holder(&plan.repo, node, &label)?;
    }
    let state = state::derive(plan, &facts);
    let mut final_facts = FinalFacts::default();
    let at_tip = |e: &&Value, kind: &str| {
        in_generation(e, kind, generation.number) && e["tip"] == tip.as_str()
    };
    let current = final_events(events, generation.number, &tip);
    final_facts.verify = current
        .iter()
        .rev()
        .find(|e| at_tip(e, "wave-verify-done"))
        .cloned();
    final_facts.review = current
        .iter()
        .rev()
        .find(|e| at_tip(e, "wave-review-done"))
        .cloned();
    final_facts.review_unknown = current
        .iter()
        .rev()
        .find(|e| at_tip(e, "wave-review-unknown"))
        .cloned();
    final_facts.limit_stop = current.iter().any(|e| at_tip(&e, "wave-final-limit"));
    if final_facts.limit_stop && final_facts.review.is_none() {
        // A pre-upgrade retry may already have superseded the third review.
        // No new review started, so retain a settled review of this same tip.
        final_facts.review = events
            .iter()
            .rev()
            .find(|e| {
                at_tip(e, "wave-review-done")
                    && matches!(e["verdict"].as_str(), Some("changes_requested" | "blocked"))
            })
            .cloned();
    }
    let mut rounds = review_rounds(events);
    for round in &mut rounds {
        match review_findings(home, round) {
            Some(findings) => round["findings"] = json!(findings),
            None => round["findings"] = json!("unreadable"),
        }
    }
    Ok(Projection {
        facts,
        details,
        integration_started,
        state,
        generation,
        tip,
        integrated,
        final_facts,
        rounds,
        expert_used: events
            .iter()
            .any(|e| e["kind"] == "wave-amend" && e["expert"] == true),
    })
}

fn pending_resume<'a>(events: &'a [Value], wave: &str, node: &str, id: &str) -> Option<&'a Value> {
    let (index, intent) = events.iter().enumerate().rev().find(|(_, event)| {
        event["kind"] == "wave-resume-intent"
            && event["wave"] == wave
            && event["node"] == node
            && event["runId"] == id
    })?;
    if events[index + 1..].iter().any(|event| {
        event["kind"] == "wave-resume-result"
            && event["wave"] == wave
            && event["node"] == node
            && event["runId"] == id
    }) {
        None
    } else {
        Some(intent)
    }
}

fn answered_dispatched(events: &[Value], wave: &str, node: &str, id: &str, seq: u64) -> bool {
    events.iter().enumerate().any(|(i, intent)| {
        intent["kind"] == "wave-resume-intent"
            && intent["wave"] == wave
            && intent["node"] == node
            && intent["runId"] == id
            && intent["reason"] == "answered"
            && intent["answerSeq"].as_u64() == Some(seq)
            && events[i + 1..]
                .iter()
                .find(|event| {
                    (event["kind"] == "wave-resume-result" || event["kind"] == "wave-resume-intent")
                        && event["wave"] == wave
                        && event["node"] == node
                        && event["runId"] == id
                })
                .is_some_and(|result| result["kind"] == "wave-resume-result" && result["code"] == 0)
    })
}

fn resume_marker(wave: &str, seq: u64) -> String {
    format!("wave-resume-{wave}-{seq}.json")
}

fn resume_not_dispatched(home: &Path, id: &str, wave: &str, intent: &Value) -> bool {
    if intent["dispatchMarker"] != true || !journal::is_run_id(wave) {
        return false;
    }
    let Some(seq) = intent["seq"].as_u64() else {
        return false;
    };
    let Ok((package, _)) = Journal::open(home, id) else {
        return false;
    };
    matches!(std::fs::metadata(package.file(&resume_marker(wave, seq))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

fn apply_resume_budget(facts: &mut NodeFacts, detail: &mut PackageFact) {
    if facts.infrastructure_used >= 2 && detail.interrupted {
        detail.interrupted = false;
        detail.outcome = Outcome::Unknown;
        detail.cause = Some("infrastructure resume budget exhausted".into());
        if let Some(attempt) = facts.attempts.last_mut() {
            attempt.outcome = Outcome::Unknown;
        }
    }
}

fn node_commands(wave: &str, node: &str) -> String {
    format!("zodchi flow wave retry {wave} {node} --reason <text> or zodchi flow wave skip {wave} {node} --reason <text>")
}

/// Render the graph from the same snapshot used for scheduling. Escalations
/// are keyed by root node: blocked descendants do not create duplicates.
pub(crate) fn report(wave: &str, plan: &Plan, projection: &Projection) -> Value {
    let mut nodes = Vec::new();
    let mut escalations = Vec::new();
    for node in &plan.packages {
        let state = &projection.state.nodes[&node.id];
        let facts = &projection.facts[&node.id];
        let detail = projection.details.get(&node.id);
        let rework_cause = || {
            if facts.budget_exhausted {
                "work budget exhausted".to_owned()
            } else {
                "rework after a red integration or an owner retry".to_owned()
            }
        };
        let (name, cause) = match state {
            NodeState::Pending => ("pending", None),
            NodeState::Ready => ("ready", None),
            NodeState::Running => ("running", detail.and_then(|d| d.cause.clone())),
            NodeState::Waiting(kind) => ("waiting", Some(kind.clone())),
            NodeState::Held(holder) => ("held", Some(holder.clone())),
            NodeState::Approved => ("approved", None),
            NodeState::Integrating => ("integrating", None),
            NodeState::Integrated => ("integrated", None),
            NodeState::Rework => ("rework", Some(rework_cause())),
            NodeState::Failed => ("failed", detail.and_then(|d| d.cause.clone())),
            NodeState::BlockedBy(root) => ("blocked-by", Some(root.clone())),
            NodeState::Broken => (
                "broken",
                Some(if facts.budget_exhausted {
                    rework_cause()
                } else {
                    "inconsistent facts or budget exhausted".into()
                }),
            ),
            NodeState::Skipped => ("skipped", None),
        };
        let run_id = facts
            .attempts
            .last()
            .map(|a| a.run_id.as_str())
            .filter(|id| !id.is_empty());
        let answered =
            matches!(state, NodeState::Running) && detail.is_some_and(|d| d.answered_seq.is_some());
        if answered
            || matches!(
                state,
                NodeState::Waiting(_) | NodeState::Failed | NodeState::Broken
            )
        {
            let kind = match state {
                _ if answered => "answered",
                NodeState::Waiting(kind) => kind.as_str(),
                _ if detail.is_some_and(|d| d.outcome == Outcome::Unknown) => "unknown",
                _ => name,
            };
            let reply = match state {
                _ if answered => Some(format!("zodchi flow wave resume {wave} --detach")),
                NodeState::Waiting(_) => detail.and_then(|d| d.reply.clone()),
                NodeState::Broken => Some(format!(
                    "zodchi flow wave skip {wave} {} --reason <text>",
                    node.id
                )),
                _ => detail
                    .and_then(|d| d.reply.clone())
                    .or_else(|| Some(node_commands(wave, &node.id))),
            };
            escalations.push(json!({"node": node.id, "kind": kind, "cause": cause,
                "runId": run_id, "question": detail.and_then(|d| d.question.as_deref()),
                "reply": reply}));
        }
        let mut item = json!({"id": node.id, "state": name, "cause": cause,
            "attempts": facts.attempts.len(), "infrastructureUsed": facts.infrastructure_used,
            "workUsed": facts.work_used, "runId": run_id});
        if *state == NodeState::Integrating {
            item["integrationStartedAt"] = projection
                .integration_started
                .get(&node.id)
                .cloned()
                .unwrap_or(Value::Null);
            item["checkTimeoutMin"] = json!(node.isolated_args["checkTimeoutMin"]
                .as_f64()
                .unwrap_or(60.0));
        }
        nodes.push(item);
    }
    let f = &projection.final_facts;
    if projection.state.complete() {
        if let Some(verify) = f.verify.as_ref().filter(|v| v["verdict"] != "passed") {
            escalations.push(json!({"node": null, "kind": "verify", "cause": verify["cause"].as_str().map(str::to_owned).or_else(|| verify["verdict"].as_str().map(|v| format!("final verification {v}"))),
                "runId": verify["runId"], "question": "The full verification of the integration tip did not pass.", "reply": verify["runId"].as_str().map(|id| format!("zodchi flow status {id}"))}));
        } else if let Some(review) = f.review.as_ref().filter(|r| r["approved"] != true) {
            escalations.push(json!({"node": null, "kind": "review", "cause": review["cause"].as_str().map(str::to_owned).or_else(|| review["verdict"].as_str().map(|v| format!("final review {v}"))),
                "runId": review["runId"], "question": "The final branch-review of the integration tip did not approve it.", "reply": review["runId"].as_str().map(|id| format!("zodchi flow status {id} --handoff"))}));
        } else if let Some(unknown) = f
            .review
            .is_none()
            .then_some(())
            .and(f.review_unknown.as_ref())
        {
            escalations.push(json!({"node": null, "kind": "unknown", "cause": unknown["cause"],
                "runId": null, "question": format!("Inspect the final review with label {}. No automatic retry will be made.", unknown["label"].as_str().unwrap_or("")), "reply": null}));
        }
    }
    let mut result = json!({"nodes": nodes, "frontier": projection.state.frontier,
        "escalations": escalations,
        "integration": {"reference": projection.generation.reference, "base": projection.generation.base,
            "tip": projection.tip, "generation": projection.generation.number},
        "final": {"verify": f.verify.as_ref().map(final_view), "review": f.review.as_ref().map(final_view)}});
    if !projection.rounds.is_empty() {
        result["final"]["roundCount"] = json!(projection.rounds.len());
        result["final"]["roundLimit"] = json!(FINAL_REVIEW_LIMIT);
        result["final"]["rounds"] = json!(projection.rounds);
    }
    if projection.state.complete()
        && projection.rounds.len() >= FINAL_REVIEW_LIMIT
        && (f.verify.as_ref().is_some_and(|v| v["verdict"] != "passed")
            || f.review.as_ref().is_some_and(|r| r["approved"] != true)
            || f.limit_stop)
    {
        let details: Vec<String> = projection
            .rounds
            .iter()
            .enumerate()
            .map(|(i, round)| {
                let id = round["runId"].as_str().unwrap_or("<unavailable>");
                let findings = round["findings"]
                    .as_array()
                    .map(|items| {
                        items
                            .iter()
                            .map(|f| {
                                f["title"]
                                    .as_str()
                                    .or_else(|| f["problem"].as_str())
                                    .unwrap_or("<unreadable>")
                            })
                            .collect::<Vec<_>>()
                            .join("; ")
                    })
                    .unwrap_or_else(|| "unreadable".into());
                format!("round {}: review {id}, findings: {findings}", i + 1)
            })
            .collect();
        let expert = if projection.expert_used {
            String::new()
        } else {
            format!("zodchi flow wave amend {wave} --args <file.json> --expert; ")
        };
        result["escalations"].as_array_mut().unwrap().push(json!({"node": null, "kind": "review-limit",
            "cause": format!("The final review limit is reached for this wave. Three final reviews did not approve. {}", details.join(" | ")),
            "question": "The owner must decide how to proceed; acceptance requires passing final verification.",
            "reply": format!("{expert}zodchi flow wave accept {wave} --reason <text>; zodchi flow wave status {wave}")}));
    }
    result
}

fn status_report(wave: &str, plan: &Plan, projection: &Projection, active: bool) -> Value {
    let mut result = report(wave, plan, projection);
    if active {
        result["escalations"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["kind"] != "answered");
    }
    result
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

/// Probe using the same claim keys as code-package. This is advisory: the
/// package takes the claim atomically at launch, so a racing claim still needs
/// to be handled from the resulting package journal.
pub(crate) fn claim_holder(repo: &str, node: &Node, label: &str) -> Result<Option<String>> {
    let repo = claims::norm(repo)?;
    let dir = claims::claims_dir(&repo);
    let keys: Vec<_> = node.files.iter().map(|file| file.to_lowercase()).collect();
    let conflicts = claims::preview_conflicts(&dir, label, "", &keys);
    Ok(if conflicts.is_empty() {
        None
    } else {
        Some(conflicts.join("; "))
    })
}

#[derive(Debug)]
pub(crate) struct PackageFact {
    pub outcome: Outcome,
    pub interrupted: bool,
    /// Sequence of the owner decision awaiting a worker, if ready.
    pub answered_seq: Option<u64>,
    pub cause: Option<String>,
    pub question: Option<String>,
    pub reply: Option<String>,
    /// When the package finished approved: the integration order among independent nodes.
    pub approved_at: Option<String>,
}

/// Project a single event snapshot, sampling liveness before the completion
/// receipt for interrupted runs and again before handing off an approval.
pub(crate) fn package_fact(home: &Path, id: &str) -> Result<PackageFact> {
    let (journal, run) = Journal::open(home, id)?;
    if run["workflow"] != "code-package" {
        return Err(GatewayError(format!(
            "Wave attempt {id} is not a code-package run"
        )));
    }
    let active = journal.active();
    let receipt = journal.read_value("worker-result.json");
    let events = journal.snapshot()?;
    let result = journal.read_value("result.json");
    let mut fact = project_package(id, &events, result.as_ref(), active, receipt.as_ref());
    // A worker can appear after the first liveness sample. Keep it running
    // rather than integrating its approval or resuming its owner decision.
    if (fact.outcome == Outcome::Approved || fact.answered_seq.is_some()) && journal.active() {
        fact.outcome = Outcome::Running;
        fact.answered_seq = None;
    }
    Ok(fact)
}

fn project_package(
    id: &str,
    events: &[Value],
    result: Option<&Value>,
    active: bool,
    receipt: Option<&Value>,
) -> PackageFact {
    let finished = journal::finished_event(events, result);
    let last = journal::last_state_event(events).unwrap_or(&Value::Null);
    let status = journal::status_outcome(last, finished.is_some(), active, receipt.is_some());
    let mut fact = PackageFact {
        outcome: Outcome::Unknown,
        interrupted: false,
        answered_seq: None,
        cause: None,
        question: None,
        reply: None,
        approved_at: None,
    };
    match status {
        "running" => fact.outcome = Outcome::Running,
        "ready" => {
            fact.outcome = Outcome::Running;
            fact.answered_seq = last["seq"].as_u64();
        }
        "waiting" => {
            fact.question = last["question"].as_str().map(str::to_owned);
            if last["scope"].is_array() {
                // A scope decision is answered with the allowed files.
                fact.outcome = Outcome::Waiting("scope".into());
                fact.reply = Some(format!("zodchi flow reply {id} --allow-files <file.json>"));
            } else {
                let kind = last["reason"]
                    .as_str()
                    .or_else(|| last["step"].as_str())
                    .unwrap_or("answer");
                fact.outcome = Outcome::Waiting(kind.to_owned());
                fact.reply = Some(format!("zodchi flow reply {id} --file <text>"));
            }
        }
        "closed" => {
            fact.outcome = Outcome::Closed;
            fact.cause = Some("package closed".into());
        }
        "finished" => {
            let result = result.unwrap_or(&Value::Null);
            if result["verdict"] == "approved" {
                fact.outcome = Outcome::Approved;
                fact.approved_at = finished
                    .and_then(|event| event["at"].as_str())
                    .map(str::to_owned);
            } else {
                fact.outcome = Outcome::Failed;
                fact.cause = Some(format!(
                    "package verdict: {}",
                    result["verdict"].as_str().unwrap_or("unknown")
                ));
            }
        }
        "interrupted" => {
            // An unresolved external effect cannot be replayed automatically.
            // Model calls have a dedicated engine helper; other outstanding
            // intents are also conservatively treated as unknown.
            let unknown = journal::unknown_model_step(events).is_some() || has_open_intent(events);
            if unknown || journal::safety_block(events).is_some() {
                fact.cause = Some("package has an unresolved effect or safety block".into());
            } else {
                fact.outcome = Outcome::Running;
                fact.interrupted = true;
            }
        }
        _ => {
            // A worker that stopped before its machine journaled a stop (it could not start, or failed outside a
            // step) says why only in its receipt.
            let receipt = receipt.unwrap_or(&Value::Null);
            fact.cause = Some(
                match (last["stoppedAt"].as_str(), receipt["stoppedAt"].as_str()) {
                    (Some(at), _) => at.to_owned(),
                    (None, Some(at)) => match receipt["infra"].as_str() {
                        Some(why) => format!("package stopped at {at}: {why}"),
                        None => format!("package stopped at {at}"),
                    },
                    (None, None) => "package stopped with an unknown outcome".to_owned(),
                },
            );
        }
    }
    fact
}

fn has_open_intent(events: &[Value]) -> bool {
    events.iter().enumerate().any(|(i, event)| {
        if event["kind"] != "intent" {
            return false;
        }
        let (Some(step), Some(attempt)) = (event["step"].as_str(), event["attempt"].as_u64())
        else {
            return true;
        };
        !events[i + 1..].iter().any(|later| {
            later["step"] == step
                && later["attempt"] == json!(attempt)
                && matches!(
                    later["kind"].as_str(),
                    Some("done" | "safety blocked" | "stop")
                )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
