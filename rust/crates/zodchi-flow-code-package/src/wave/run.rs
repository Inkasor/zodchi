//! Projection of package journals for the wave reconciler.
//!
//! A stopped or ambiguous package must not be treated as an interruption that
//! can safely be resumed. The caller decides how to journal an escalation.

use std::{collections::HashMap, path::Path};
use serde_json::{json, Value};
use zodchi_core::util::{GatewayError, Result};
use zodchi_core::config::Config;
use zodchi_flow_engine::boundary::Exit;
use zodchi_flow_engine::{claims, journal::{self, Journal}};
use super::{plan::{Node, Plan}, state::{self, Attempt, NodeFacts, Outcome, WaveState}};

/// Validate and pin a wave before starting its reconciler. The facade supplies
/// the same worker launcher it uses for detached package runs.
pub fn start(
    path: &str, detach: bool, launch: zodchi_flow_engine::boundary::Launch,
    start_package: fn(&Value) -> Result<Exit>, resume_package: fn(&str) -> Result<Exit>,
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
        reconcile_locked(&id, start_package, resume_package)
    }
}

/// A projection is rebuilt from journal records on every tick. An intent with
/// no run link occupies a slot until recovery resolves it; it is never ready
/// for another launch merely because its package journal was not found.
pub(crate) struct Projection {
    pub facts: HashMap<String, NodeFacts>,
    pub details: HashMap<String, PackageFact>,
    pub state: WaveState,
}

/// Decide which effects a tick may perform from one projection. Waiting nodes
/// do not occupy a worker slot, while an unlinked launch intent does.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Tick {
    pub recover: Vec<(String, u32)>,
    pub resume: Vec<(String, String)>,
    pub launch: Vec<String>,
    pub finished: bool,
}

pub(crate) fn plan_tick(plan: &Plan, projection: &Projection) -> Tick {
    use state::NodeState;
    let mut recover = Vec::new();
    let mut resume = Vec::new();
    let mut occupied = 0usize;
    for node in &plan.packages {
        // An ambiguous launch remains probeable even after it has become an
        // escalation. A late journal may settle it, but never launch again.
        if let Some(attempt) = projection.facts[&node.id].attempts.last() {
            if attempt.run_id.is_empty() && attempt.outcome == Outcome::Unknown {
                recover.push((node.id.clone(), projection.facts[&node.id].attempts.len() as u32));
                // The worker may still appear on a later lookup. Keep its slot
                // reserved while reporting the unknown outcome as an escalation.
                occupied += 1;
            }
        }
        if projection.state.nodes[&node.id] != NodeState::Running { continue; }
        occupied += 1;
        let facts = &projection.facts[&node.id];
        if let Some(attempt) = facts.attempts.last() {
            if attempt.run_id.is_empty() {
                recover.push((node.id.clone(), facts.attempts.len() as u32));
            } else if projection.details.get(&node.id).is_some_and(|detail| detail.interrupted) {
                resume.push((node.id.clone(), attempt.run_id.clone()));
            }
        }
    }
    let launch = projection.state.frontier.iter()
        .take(plan.max_parallel.saturating_sub(occupied)).cloned().collect();
    // W2 cannot integrate approved nodes. Pending descendants therefore do
    // not keep the reconciler alive after every actionable node has settled.
    let finished = projection.state.nodes.values().all(|state| matches!(state,
        NodeState::Approved | NodeState::Integrated | NodeState::Pending));
    Tick { recover, resume, launch, finished }
}

/// Resolve only already-recorded intents. A missing match is deliberately
/// left unresolved; it is never permission to start another package.
/// The caller holds the wave lock and must re-project after this returns.
pub(crate) fn recover_launches(home: &Path, wave: &str, journal: &mut Journal, tick: &Tick) -> Result<()> {
    for (node, attempt) in &tick.recover {
        let cause = match super::journal::reconcile_launch(home, journal, wave, node, *attempt) {
            Ok(Some(_)) => continue,
            Ok(None) => "launch intent has no matching package run; outcome is unknown".to_owned(),
            Err(error) => format!("cannot reconcile launch: {}", error.0),
        };
        if !journal.events().iter().any(|event| event["kind"] == "wave-launch-unknown"
                && event["wave"] == wave && event["node"] == *node && event["attempt"] == *attempt)
        {
            journal.append(json!({"kind": "wave-launch-unknown", "wave": wave,
                "node": node, "attempt": attempt,
                "cause": cause}))?;
        }
    }
    Ok(())
}

/// Execute the reconciler with the wave lock held by the caller. The callbacks are the
/// facade's detached package start and resume operations; neither may wait for
/// a package to complete. A cut after an intent is deliberately recoverable
/// only by looking up the recorded label.
pub(crate) fn reconcile(
    home: &Path, wave: &str, journal: &mut Journal, frozen: &Value, plan: &Plan,
    start_package: fn(&Value) -> Result<Exit>, resume_package: fn(&str) -> Result<Exit>,
) -> Result<Exit> {
    let mut delay = 2u64;
    loop {
        let projection = project_wave(home, wave, plan, journal.events())?;
        let tick = plan_tick(plan, &projection);
        if tick.finished {
            let mut result = report(plan, &projection);
            result["runId"] = json!(wave);
            result["verdict"] = json!("approved");
            journal.append(json!({"kind": "finished", "verdict": "approved"}))?;
            journal.write_value("result.json", &result)?;
            return Ok(Exit { code: 0, result });
        }
        recover_launches(home, wave, journal, &tick)?;
        // Recovery can change both the available slots and the graph's
        // failure propagation. Schedule only from a fresh snapshot.
        let projection = project_wave(home, wave, plan, journal.events())?;
        let tick = plan_tick(plan, &projection);
        let mut changed = !tick.launch.is_empty() || !tick.resume.is_empty();
        for (node, id) in tick.resume {
            let pending = pending_resume(journal.events(), wave, &node, &id);
            let seq = if let Some(intent) = pending {
                intent["seq"].as_u64().ok_or_else(|| GatewayError("Invalid resume intent sequence".into()))?
            } else {
                journal.append(json!({"kind": "wave-resume-intent", "wave": wave, "node": node,
                    "runId": id, "dispatchMarker": true}))?;
                journal.events().last().and_then(|event| event["seq"].as_u64())
                    .ok_or_else(|| GatewayError("Missing resume intent sequence".into()))?
            };
            zodchi_flow_engine::boundary::cut("wave resume intent");
            let (package, _) = Journal::open(home, &id)?;
            package.write_value(&resume_marker(wave, seq), &json!({"wave": wave, "node": node, "seq": seq}))?;
            zodchi_flow_engine::boundary::cut("wave resume dispatch marker");
            match resume_package(&id) {
                Ok(exit) => journal.append(json!({"kind": "wave-resume-result", "wave": wave, "node": node,
                    "runId": id, "code": exit.code, "result": exit.result}))?,
                Err(error) => journal.append(json!({"kind": "wave-resume-result", "wave": wave, "node": node,
                    "runId": id, "code": 2, "error": error.0}))?,
            };
        }
        for node in tick.launch {
            let (label, fresh) = super::journal::launch_intent(journal, wave, &node, 1)?;
            if !fresh { continue; }
            zodchi_flow_engine::boundary::cut("wave launch intent");
            let exit = super::journal::verify_base(frozen)
                .and_then(|()| super::journal::launch_args(journal, frozen, &node, &label))
                .and_then(|args| start_package(&args));
            zodchi_flow_engine::boundary::cut("wave launch run");
            if let Some(id) = exit.as_ref().ok().and_then(|exit| exit.result["runId"].as_str()).filter(|id| journal::is_run_id(id)) {
                journal.append(json!({"kind": "wave-launch-run", "wave": wave, "node": node,
                    "attempt": 1, "runId": id}))?;
            } else {
                // Probe once before escalating: the launcher may have created a
                // package even when its response was lost.
                let lookup = super::journal::reconcile_launch(home, journal, wave, &node, 1);
                if !matches!(&lookup, Ok(Some(_))) {
                    let mut cause = match exit {
                        Ok(exit) => format!("package launch returned no run id (exit {})", exit.code),
                        Err(error) => format!("package launch failed: {}", error.0),
                    };
                    if let Err(error) = lookup {
                        cause.push_str(&format!("; launch lookup failed: {}", error.0));
                    }
                    journal.append(json!({"kind": "wave-launch-unknown", "wave": wave,
                        "node": node, "attempt": 1, "cause": cause}))?;
                }
                changed = false;
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(delay));
        delay = if changed { 2 } else { (delay * 2).min(30) };
    }
}

/// Run a previously frozen wave in the current process. A detached facade
/// worker can call the same entry point; taking the lock before loading the
/// events prevents two reconcilers from making scheduling decisions at once.
pub fn reconcile_locked(
    id: &str, start_package: fn(&Value) -> Result<Exit>, resume_package: fn(&str) -> Result<Exit>,
) -> Result<Exit> {
    let home = Config::new(None)?.home;
    let (mut journal, run) = Journal::open(&home, id)?;
    if run["workflow"] != "wave" {
        return Err(GatewayError(format!("{id} is not a wave")));
    }
    let _lock = journal.lock()?;
    journal.load()?;
    if let Some(result) = journal.read_value("result.json") {
        if journal::finished_event(journal.events(), Some(&result)).is_some() {
            return Ok(Exit { code: 0, result });
        }
    }
    let frozen = &run["inputs"];
    let plan = super::journal::restore(frozen)?;
    reconcile(&home, id, &mut journal, frozen, &plan, start_package, resume_package)
}

pub(crate) fn project_wave(home: &Path, wave: &str, plan: &Plan, events: &[Value]) -> Result<Projection> {
    let mut facts = HashMap::new();
    let mut details = HashMap::new();
    for event in events.iter().filter(|event| event["kind"] == "wave-launch-intent" || event["kind"] == "wave-launch-run") {
        let node = event["node"].as_str().unwrap_or("");
        let attempt = event["attempt"].as_u64().unwrap_or(0);
        if event["wave"] != wave || !plan.packages.iter().any(|item| item.id == node) || attempt == 0 {
            return Err(GatewayError("Invalid wave launch record".into()));
        }
        if event["kind"] == "wave-launch-run" && !events.iter().any(|intent| intent["kind"] == "wave-launch-intent"
            && intent["wave"] == wave && intent["node"] == node && intent["attempt"] == attempt) {
            return Err(GatewayError(format!("Launch link without intent for {node} attempt {attempt}")));
        }
    }
    for node in &plan.packages {
        let mut node_facts = NodeFacts::default();
        let intents: Vec<_> = events.iter().filter(|event| event["kind"] == "wave-launch-intent"
            && event["node"] == node.id).collect();
        for (index, intent) in intents.iter().enumerate() {
            let attempt = (index + 1) as u64;
            if intent["wave"] != wave || intent["attempt"].as_u64() != Some(attempt) {
                return Err(GatewayError(format!("Invalid launch history for {}", node.id)));
            }
            let links: Vec<_> = events.iter().filter(|event| event["kind"] == "wave-launch-run"
                && event["wave"] == wave && event["node"] == node.id && event["attempt"] == attempt).collect();
            if links.len() > 1 {
                return Err(GatewayError(format!("Multiple launch links for {} attempt {attempt}", node.id)));
            }
            if let Some(link) = links.first() {
                let id = link["runId"].as_str().filter(|id| journal::is_run_id(id))
                    .ok_or_else(|| GatewayError(format!("Invalid launch link for {}", node.id)))?;
                // A linked journal may have disappeared or become unreadable.
                // Its outcome is unknown, but that must not stop supervision
                // of independent packages or permit another launch.
                let mut fact = package_fact(home, id).unwrap_or_else(|error| PackageFact {
                    outcome: Outcome::Unknown, interrupted: false,
                    cause: Some(format!("cannot observe package {id}: {}", error.0)),
                    question: None, reply: None,
                });
                // A lost or rejected resume response is ambiguous. Do not
                // spend another resume until the owner resolves it.
                let mut undispatched = false;
                if fact.interrupted {
                    if let Some(intent) = pending_resume(events, wave, &node.id, id) {
                        undispatched = resume_not_dispatched(home, id, wave, intent);
                        if !undispatched {
                            fact.interrupted = false;
                            fact.outcome = Outcome::Unknown;
                            fact.cause = Some("package resume outcome is unknown or failed".into());
                            fact.question = Some("Inspect the package worker and journal before deciding whether to resume or close it.".into());
                            fact.reply = Some(format!("zodchi flow code-package --resume {id} --detach or zodchi flow close {id} --reason <text>"));
                        }
                    } else if events.iter().rev().find(|event| event["kind"] == "wave-resume-result"
                        && event["wave"] == wave && event["node"] == node.id && event["runId"] == id)
                        .is_some_and(|event| event["code"] != 0) {
                        fact.interrupted = false;
                        fact.outcome = Outcome::Unknown;
                        fact.cause = Some("package resume outcome is unknown or failed".into());
                        fact.question = Some("Inspect the package worker and journal before deciding whether to resume or close it.".into());
                        fact.reply = Some(format!("zodchi flow code-package --resume {id} --detach or zodchi flow close {id} --reason <text>"));
                    }
                }
                if undispatched { node_facts.infrastructure_used = 1; }
                node_facts.attempts.push(Attempt { run_id: id.to_owned(), outcome: fact.outcome.clone() });
                details.insert(node.id.clone(), fact);
            } else {
                let unknown = events.iter().find(|event| event["kind"] == "wave-launch-unknown"
                    && event["wave"] == wave && event["node"] == node.id && event["attempt"] == attempt);
                let outcome = if unknown.is_some() { Outcome::Unknown } else { Outcome::Running };
                node_facts.attempts.push(Attempt { run_id: String::new(), outcome: outcome.clone() });
                details.insert(node.id.clone(), PackageFact { outcome, interrupted: false,
                    cause: Some(unknown.and_then(|event| event["cause"].as_str()).unwrap_or(
                        "launch intent has no linked run; recovery is required").into()),
                    question: unknown.map(|_| format!("Inspect launch intent ({wave}, {}, {attempt}), expected label {}. No automatic retry will be made.",
                        node.id, intent["label"].as_str().unwrap_or("<missing>"))),
                    reply: unknown.map(|_| format!("zodchi flow close {wave} --reason <text>")) });
            }
        }
        let pending_credit = node_facts.infrastructure_used;
        node_facts.infrastructure_used = (events.iter().filter(|event| event["kind"] == "wave-resume-intent"
            && event["wave"] == wave && event["node"] == node.id).count() as u32).saturating_sub(pending_credit);
        // Exhaustion matters only after the resumed worker is lost again. A
        // live worker or a successful result must not be marked broken just
        // because it consumed the last available resume.
        if let Some(detail) = details.get_mut(&node.id) {
            apply_resume_budget(&mut node_facts, detail);
        }
        facts.insert(node.id.clone(), node_facts);
    }
    // Only probe nodes that are otherwise ready. A waiting or running package
    // owns its own claim and must not be reported as held by itself.
    let initial = state::derive(plan, &facts);
    for id in &initial.frontier {
        let node = plan.packages.iter().find(|node| &node.id == id)
            .ok_or_else(|| GatewayError(format!("Unknown frontier node {id}")))?;
        let label = super::journal::launch_label(wave, id, 1);
        facts.get_mut(id).unwrap().held_by = claim_holder(&plan.repo, node, &label)?;
    }
    let state = state::derive(plan, &facts);
    Ok(Projection { facts, details, state })
}

fn pending_resume<'a>(events: &'a [Value], wave: &str, node: &str, id: &str) -> Option<&'a Value> {
    let (index, intent) = events.iter().enumerate().rev().find(|(_, event)|
        event["kind"] == "wave-resume-intent" && event["wave"] == wave
            && event["node"] == node && event["runId"] == id)?;
    if events[index + 1..].iter().any(|event| event["kind"] == "wave-resume-result"
        && event["wave"] == wave && event["node"] == node && event["runId"] == id) { None } else { Some(intent) }
}

fn resume_marker(wave: &str, seq: u64) -> String {
    format!("wave-resume-{wave}-{seq}.json")
}

fn resume_not_dispatched(home: &Path, id: &str, wave: &str, intent: &Value) -> bool {
    if intent["dispatchMarker"] != true || !journal::is_run_id(wave) { return false; }
    let Some(seq) = intent["seq"].as_u64() else { return false };
    let Ok((package, _)) = Journal::open(home, id) else { return false };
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

/// Render the graph from the same snapshot used for scheduling. Escalations
/// are keyed by root node: blocked descendants do not create duplicates.
pub(crate) fn report(plan: &Plan, projection: &Projection) -> Value {
    use state::NodeState;
    let mut nodes = Vec::new();
    let mut escalations = Vec::new();
    for node in &plan.packages {
        let state = &projection.state.nodes[&node.id];
        let facts = &projection.facts[&node.id];
        let detail = projection.details.get(&node.id);
        let (name, cause) = match state {
            NodeState::Pending => ("pending", None), NodeState::Ready => ("ready", None),
            NodeState::Running => ("running", detail.and_then(|d| d.cause.clone())),
            NodeState::Waiting(kind) => ("waiting", Some(kind.clone())),
            NodeState::Held(holder) => ("held", Some(holder.clone())),
            NodeState::Approved => ("approved", None), NodeState::Integrated => ("integrated", None),
            NodeState::Failed => ("failed", detail.and_then(|d| d.cause.clone())),
            NodeState::BlockedBy(root) => ("blocked-by", Some(root.clone())),
            NodeState::Broken => ("broken", Some("inconsistent facts or budget exhausted".into())),
        };
        let run_id = facts.attempts.last().map(|a| a.run_id.as_str()).filter(|id| !id.is_empty());
        if matches!(state, NodeState::Waiting(_) | NodeState::Failed | NodeState::Broken) {
            let kind = match state { NodeState::Waiting(kind) => kind.as_str(),
                _ if detail.is_some_and(|d| d.outcome == Outcome::Unknown) => "unknown", _ => name };
            escalations.push(json!({"node": node.id, "kind": kind, "cause": cause,
                "runId": run_id, "question": detail.and_then(|d| d.question.as_deref()),
                "reply": detail.and_then(|d| d.reply.as_deref())}));
        }
        nodes.push(json!({"id": node.id, "state": name, "cause": cause,
            "attempts": facts.attempts.len(), "infrastructureUsed": facts.infrastructure_used,
            "runId": run_id}));
    }
    json!({"nodes": nodes, "frontier": projection.state.frontier,
        "escalations": escalations,
        "integrationLimit": "Approved nodes are not integrated in W2; dependents remain pending until integration."})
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
    let finished = journal::finished_event(&events, journal.read_value("result.json").as_ref()).is_some();
    let plan = super::journal::restore(&run["inputs"])?;
    let projection = project_wave(&home, id, &plan, &events)?;
    let mut result = report(&plan, &projection);
    result["runId"] = json!(id);
    result["reconciler"] = json!(if finished { "finished" } else if active { "live" } else { "dead" });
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
        if observed.result["escalations"].as_array().is_some_and(|items| !items.is_empty()) {
            observed.code = 2;
            return Ok(observed);
        }
        if observed.result["reconciler"] == "finished" { return Ok(observed); }
        let Some(remaining) = limit.checked_sub(started.elapsed()) else {
            observed.code = 3;
            return Ok(observed);
        };
        std::thread::sleep(remaining.min(std::time::Duration::from_secs(2)));
    }
}

/// Probe using the same claim keys as code-package. This is advisory: the
/// package takes the claim atomically at launch, so a racing claim still needs
/// to be handled from the resulting package journal.
pub(crate) fn claim_holder(repo: &str, node: &Node, label: &str) -> Result<Option<String>> {
    let repo = claims::norm(repo)?;
    let dir = claims::claims_dir(&repo);
    let keys: Vec<_> = node.files.iter().map(|file| file.to_lowercase()).collect();
    let conflicts = claims::preview_conflicts(&dir, label, "", &keys);
    Ok(if conflicts.is_empty() { None } else { Some(conflicts.join("; ")) })
}

#[derive(Debug)]
pub(crate) struct PackageFact {
    pub outcome: Outcome,
    pub interrupted: bool,
    pub cause: Option<String>,
    pub question: Option<String>,
    pub reply: Option<String>,
}

/// Project a single consistent event snapshot, sampling liveness before the
/// completion receipt just as the engine's status reader does.
pub(crate) fn package_fact(home: &Path, id: &str) -> Result<PackageFact> {
    let (journal, run) = Journal::open(home, id)?;
    if run["workflow"] != "code-package" {
        return Err(GatewayError(format!("Wave attempt {id} is not a code-package run")));
    }
    let active = journal.active();
    let receipt = journal.read_value("worker-result.json");
    let events = journal.snapshot()?;
    let result = journal.read_value("result.json");
    Ok(project_package(id, &events, result.as_ref(), active, receipt.is_some()))
}

fn project_package(id: &str, events: &[Value], result: Option<&Value>, active: bool, receipt: bool) -> PackageFact {
    let finished = journal::finished_event(events, result).is_some();
    let last = journal::last_state_event(events).unwrap_or(&Value::Null);
    let status = journal::status_outcome(last, finished, active, receipt);
    let mut fact = PackageFact { outcome: Outcome::Unknown, interrupted: false, cause: None, question: None, reply: None };
    match status {
        "running" | "ready" => fact.outcome = Outcome::Running,
        "waiting" => {
            let kind = last["reason"].as_str().or_else(|| last["step"].as_str()).unwrap_or("answer");
            fact.outcome = Outcome::Waiting(kind.to_owned());
            fact.question = last["question"].as_str().map(str::to_owned);
            fact.reply = Some(format!("zodchi flow reply {id} --file <text>"));
        }
        "closed" => { fact.outcome = Outcome::Closed; fact.cause = Some("package closed".into()); }
        "finished" => {
            let result = result.unwrap_or(&Value::Null);
            if result["verdict"] == "approved" {
                fact.outcome = Outcome::Approved;
            } else {
                fact.outcome = Outcome::Failed;
                fact.cause = Some(format!("package verdict: {}", result["verdict"].as_str().unwrap_or("unknown")));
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
            fact.cause = Some(last["stoppedAt"].as_str().unwrap_or("package stopped with an unknown outcome").to_owned());
        }
    }
    fact
}

fn has_open_intent(events: &[Value]) -> bool {
    events.iter().enumerate().any(|(i, event)| {
        if event["kind"] != "intent" { return false; }
        let (Some(step), Some(attempt)) = (event["step"].as_str(), event["attempt"].as_u64()) else { return true };
        !events[i + 1..].iter().any(|later| later["step"] == step && later["attempt"] == json!(attempt)
            && matches!(later["kind"].as_str(), Some("done" | "safety blocked" | "stop")))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_intent_requires_absent_dispatch_marker_to_continue() {
        let home = std::env::temp_dir().join(format!("wave-resume-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let wave = "20261128-181615-000020";
        let id = "20261128-181615-000021";
        let package = Journal::create(&home, id, &json!({"workflow": "code-package"})).unwrap();
        let intent = json!({"kind": "wave-resume-intent", "wave": wave, "node": "a",
            "runId": id, "seq": 7, "dispatchMarker": true});
        assert!(resume_not_dispatched(&home, id, wave, &intent));
        assert!(pending_resume(&[intent.clone()], wave, "a", id).is_some());
        assert!(!resume_not_dispatched(&home, id, wave, &json!({"seq": 7})));
        package.write_value(&resume_marker(wave, 7), &json!({"seq": 7})).unwrap();
        assert!(!resume_not_dispatched(&home, id, wave, &intent));
        let result = json!({"kind": "wave-resume-result", "wave": wave, "node": "a", "runId": id, "code": 0});
        assert!(pending_resume(&[intent, result], wave, "a", id).is_none());
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn tick_respects_slots_and_w2_completion() {
        let node = |id: &str, after: Vec<String>| Node { id: id.into(), args: Default::default(),
            after, files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 2,
            check: vec![], derived: vec![], layers: vec![vec!["a".into(), "b".into()], vec!["c".into()]],
            packages: vec![node("a", vec![]), node("b", vec![]), node("c", vec!["a".into(), "b".into()])] };
        let mut facts = HashMap::new();
        facts.insert("a".into(), NodeFacts { attempts: vec![Attempt { run_id: String::new(), outcome: Outcome::Running }], ..Default::default() });
        facts.insert("b".into(), NodeFacts::default());
        facts.insert("c".into(), NodeFacts::default());
        let state = state::derive(&plan, &facts);
        let projection = Projection { facts, details: HashMap::new(), state };
        let tick = plan_tick(&plan, &projection);
        assert_eq!(tick.recover, vec![("a".into(), 1)]);
        assert_eq!(tick.launch, vec!["b"]);
        assert!(!tick.finished);

        let mut facts = projection.facts;
        for id in ["a", "b"] {
            facts.get_mut(id).unwrap().attempts = vec![Attempt { run_id: id.into(), outcome: Outcome::Approved }];
        }
        let state = state::derive(&plan, &facts);
        let tick = plan_tick(&plan, &Projection { facts, details: HashMap::new(), state });
        assert!(tick.finished);
        assert!(tick.launch.is_empty());
    }

    #[test]
    fn resume_budget_only_escalates_a_further_interruption() {
        let mut facts = NodeFacts { infrastructure_used: 2, attempts: vec![Attempt {
            run_id: "run".into(), outcome: Outcome::Running,
        }], ..Default::default() };
        let mut detail = PackageFact { outcome: Outcome::Running, interrupted: false,
            cause: None, question: None, reply: None };
        apply_resume_budget(&mut facts, &mut detail);
        assert_eq!(facts.attempts[0].outcome, Outcome::Running);
        detail.interrupted = true;
        apply_resume_budget(&mut facts, &mut detail);
        assert_eq!(facts.attempts[0].outcome, Outcome::Unknown);
        assert!(!detail.interrupted);
        assert_eq!(detail.cause.as_deref(), Some("infrastructure resume budget exhausted"));
    }

    #[test]
    fn unresolved_launch_occupies_a_slot_and_invalid_history_is_refused() {
        let node = Node { id: "a".into(), args: Default::default(), after: vec![],
            files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 2,
            check: vec![], derived: vec![], layers: vec![vec!["a".into()]], packages: vec![node] };
        let intent = json!({"kind":"wave-launch-intent", "wave":"wave-id", "node":"a", "attempt":1, "label":"key"});
        let projected = project_wave(Path::new("unused"), "wave-id", &plan, &[intent.clone()]).unwrap();
        assert_eq!(projected.state.nodes["a"], state::NodeState::Running);
        assert!(projected.state.frontier.is_empty());
        assert!(projected.details["a"].cause.is_some());
        assert!(project_wave(Path::new("unused"), "wave-id", &plan, &[intent.clone(), intent]).is_err());
    }

    #[test]
    fn failed_launch_is_escalated_without_another_attempt() {
        let node = Node { id: "a".into(), args: Default::default(), after: vec![],
            files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 2,
            check: vec![], derived: vec![], layers: vec![vec!["a".into()]], packages: vec![node] };
        let events = vec![
            json!({"kind":"wave-launch-intent", "wave":"wave-id", "node":"a", "attempt":1, "label":"key"}),
            json!({"kind":"wave-launch-unknown", "wave":"wave-id", "node":"a", "attempt":1, "cause":"launch failed"}),
        ];
        let projection = project_wave(Path::new("unused"), "wave-id", &plan, &events).unwrap();
        assert_eq!(projection.state.nodes["a"], state::NodeState::Failed);
        assert!(plan_tick(&plan, &projection).launch.is_empty());
        assert_eq!(report(&plan, &projection)["escalations"][0]["cause"], "launch failed");
        assert_eq!(plan_tick(&plan, &projection).recover, vec![("a".into(), 1)]);
    }

    #[test]
    fn unknown_unlinked_launch_reserves_slot_while_escalated() {
        let node = |id: &str| Node { id: id.into(), args: Default::default(), after: vec![],
            files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 1,
            check: vec![], derived: vec![], layers: vec![vec!["a".into(), "b".into()]],
            packages: vec![node("a"), node("b")] };
        let mut facts = HashMap::new();
        facts.insert("a".into(), NodeFacts { attempts: vec![Attempt { run_id: String::new(),
            outcome: Outcome::Unknown }], ..Default::default() });
        facts.insert("b".into(), NodeFacts::default());
        let state = state::derive(&plan, &facts);
        let projection = Projection { facts, details: HashMap::new(), state };
        let tick = plan_tick(&plan, &projection);
        assert!(tick.launch.is_empty());
        assert_eq!(tick.recover, vec![("a".into(), 1)]);
        assert_eq!(report(&plan, &projection)["escalations"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn unknown_launch_reports_recorded_identity_and_owner_action() {
        let node = Node { id: "a".into(), args: Default::default(), after: vec![],
            files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 1,
            check: vec![], derived: vec![], layers: vec![vec!["a".into()]], packages: vec![node] };
        let events = vec![
            json!({"kind":"wave-launch-intent", "wave":"wave-id", "node":"a", "attempt":1, "label":"recorded-label"}),
            json!({"kind":"wave-launch-unknown", "wave":"wave-id", "node":"a", "attempt":1, "cause":"not found"}),
        ];
        let projection = project_wave(Path::new("unused"), "wave-id", &plan, &events).unwrap();
        let result = report(&plan, &projection);
        let escalation = &result["escalations"][0];
        assert_eq!(escalation["kind"], "unknown");
        assert!(escalation["question"].as_str().unwrap().contains("(wave-id, a, 1)"));
        assert!(escalation["question"].as_str().unwrap().contains("recorded-label"));
        assert_eq!(escalation["reply"], "zodchi flow close wave-id --reason <text>");
        assert!(plan_tick(&plan, &projection).launch.is_empty());
    }

    #[test]
    fn missing_linked_package_escalates_without_stopping_independent_work() {
        let node = |id: &str| Node { id: id.into(), args: Default::default(), after: vec![],
            files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 2,
            check: vec![], derived: vec![], layers: vec![vec!["a".into(), "b".into()]],
            packages: vec![node("a"), node("b")] };
        let events = vec![
            json!({"kind":"wave-launch-intent", "wave":"wave-id", "node":"a", "attempt":1, "label":"key"}),
            json!({"kind":"wave-launch-run", "wave":"wave-id", "node":"a", "attempt":1, "runId":"20261128-181615-000021"}),
        ];
        let projection = project_wave(Path::new("unused"), "wave-id", &plan, &events).unwrap();
        assert_eq!(projection.state.nodes["a"], state::NodeState::Failed);
        assert_eq!(plan_tick(&plan, &projection).launch, vec!["b"]);
        assert!(report(&plan, &projection)["escalations"][0]["cause"].as_str().unwrap().contains("cannot observe package"));
    }

    #[test]
    fn missing_launch_is_escalated_and_late_run_is_linked() {
        let home = std::env::temp_dir().join(format!("wave-recovery-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let wave = "20261128-181615-000020";
        let id = "20261128-181615-000021";
        let mut journal = Journal::create(&home, wave, &json!({"workflow":"wave"})).unwrap();
        let (label, _) = super::super::journal::launch_intent(&mut journal, wave, "a", 1).unwrap();
        let tick = Tick { recover: vec![("a".into(), 1)], resume: vec![], launch: vec![], finished: false };
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        assert_eq!(journal.events().iter().filter(|e| e["kind"] == "wave-launch-unknown").count(), 1);
        Journal::create(&home, id, &json!({"workflow":"code-package", "inputs":{"args":{"label":label}}})).unwrap();
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        assert!(journal.events().iter().any(|e| e["kind"] == "wave-launch-run" && e["runId"] == id));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn unreadable_launch_lookup_escalates_without_stopping_reconciliation() {
        let home = std::env::temp_dir().join(format!("wave-lookup-error-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let wave = "20261128-181615-000020";
        let mut journal = Journal::create(&home, wave, &json!({"workflow":"wave"})).unwrap();
        super::super::journal::launch_intent(&mut journal, wave, "a", 1).unwrap();
        std::fs::create_dir_all(journal::flows_dir(&home).join("20261128-181615-000021")).unwrap();
        let tick = Tick { recover: vec![("a".into(), 1)], resume: vec![], launch: vec![], finished: false };
        recover_launches(&home, wave, &mut journal, &tick).unwrap();
        let event = journal.events().iter().find(|event| event["kind"] == "wave-launch-unknown").unwrap();
        assert!(event["cause"].as_str().unwrap().contains("cannot reconcile launch"));
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn package_projection_does_not_resume_unknown_effects() {
        let safe = project_package("run", &[], None, false, false);
        assert!(safe.interrupted);
        let events = vec![json!({"kind":"intent", "step":"write", "attempt":1, "effect":"gateway job"})];
        let unknown = project_package("run", &events, None, false, false);
        assert!(!unknown.interrupted);
        assert_eq!(unknown.outcome, Outcome::Unknown);
        let stopped = project_package("run", &[json!({"kind":"stop", "stoppedAt":"infrastructure at write"})], None, false, false);
        assert!(!stopped.interrupted);
        assert_eq!(stopped.outcome, Outcome::Unknown);
    }

    #[test]
    fn package_projection_keeps_owner_question() {
        let events = vec![json!({"kind":"waiting", "step":"review", "question":"Continue?"})];
        let fact = project_package("run", &events, None, false, false);
        assert_eq!(fact.outcome, Outcome::Waiting("review".into()));
        assert_eq!(fact.question.as_deref(), Some("Continue?"));
        assert_eq!(fact.reply.as_deref(), Some("zodchi flow reply run --file <text>"));
    }

    #[test]
    fn report_escalates_root_once_and_keeps_blocked_descendant() {
        let node = |id: &str, after: Vec<String>| Node { id: id.into(), args: Default::default(),
            after, files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 2,
            check: vec![], derived: vec![], layers: vec![vec!["a".into()], vec!["b".into()]],
            packages: vec![node("a", vec![]), node("b", vec!["a".into()])] };
        let mut facts = HashMap::new();
        facts.insert("a".into(), NodeFacts { attempts: vec![Attempt { run_id: "run".into(), outcome: Outcome::Failed }], ..Default::default() });
        facts.insert("b".into(), NodeFacts::default());
        let state = state::derive(&plan, &facts);
        let projection = Projection { facts, details: HashMap::new(), state };
        let result = report(&plan, &projection);
        assert_eq!(result["escalations"].as_array().unwrap().len(), 1);
        assert_eq!(result["nodes"][1]["state"], "blocked-by");
        assert_eq!(result["nodes"][1]["cause"], "a");
    }

    #[test]
    fn report_preserves_waiting_kind_and_reply() {
        let node = Node { id: "a".into(), args: Default::default(), after: vec![],
            files: vec![], isolated_args: json!({}) };
        let plan = Plan { label: "wave".into(), repo: "repo".into(), max_parallel: 2,
            check: vec![], derived: vec![], layers: vec![vec!["a".into()]], packages: vec![node] };
        let mut facts = HashMap::new();
        facts.insert("a".into(), NodeFacts { attempts: vec![Attempt { run_id: "run".into(),
            outcome: Outcome::Waiting("scope".into()) }], ..Default::default() });
        let mut details = HashMap::new();
        details.insert("a".into(), PackageFact { outcome: Outcome::Waiting("scope".into()),
            interrupted: false, cause: None, question: Some("Allow?".into()),
            reply: Some("zodchi flow reply run --file <text>".into()) });
        let state = state::derive(&plan, &facts);
        let result = report(&plan, &Projection { facts, details, state });
        assert_eq!(result["escalations"][0]["kind"], "scope");
        assert_eq!(result["escalations"][0]["question"], "Allow?");
        assert_eq!(result["escalations"][0]["reply"], "zodchi flow reply run --file <text>");
    }
}
