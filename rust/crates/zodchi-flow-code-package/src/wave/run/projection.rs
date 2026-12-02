use super::super::{
    plan::{Node, Plan},
    state::{self, Attempt, NodeFacts, NodeState, Outcome, WaveState, WORK_BUDGET},
};
use super::{
    final_events, final_view, generation, in_generation, review_findings, review_rounds, FinalFacts,
    Generation, FINAL_REVIEW_LIMIT,
};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};
use zodchi_core::util::{GatewayError, Result};
use zodchi_flow_engine::{
    claims,
    journal::{self, Journal},
};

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

pub(super) fn pending_resume<'a>(
    events: &'a [Value],
    wave: &str,
    node: &str,
    id: &str,
) -> Option<&'a Value> {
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

pub(super) fn resume_marker(wave: &str, seq: u64) -> String {
    format!("wave-resume-{wave}-{seq}.json")
}

pub(super) fn resume_not_dispatched(home: &Path, id: &str, wave: &str, intent: &Value) -> bool {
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

pub(super) fn apply_resume_budget(facts: &mut NodeFacts, detail: &mut PackageFact) {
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

pub(super) fn status_report(
    wave: &str,
    plan: &Plan,
    projection: &Projection,
    active: bool,
) -> Value {
    let mut result = report(wave, plan, projection);
    if active {
        result["escalations"]
            .as_array_mut()
            .unwrap()
            .retain(|e| e["kind"] != "answered");
    }
    result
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

pub(super) fn project_package(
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
