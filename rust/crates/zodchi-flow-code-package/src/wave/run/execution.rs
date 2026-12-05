use super::super::{
    plan::{Node, Plan},
    state::{NodeState, Outcome},
};
use super::{
    final_events, final_reference, final_view, finish_owner_acceptance, finished_result,
    generation, in_generation, integration_ref, landed,
    projection::{package_fact, pending_resume, project_wave, report, resume_marker, Projection},
    review_allowed_or_stop, Hooks,
};
use serde_json::{json, Value};
use std::path::Path;
use zodchi_core::config::Config;
use zodchi_core::util::{GatewayError, Result};
use zodchi_flow_engine::{
    boundary::{cut, Exit},
    git::Git,
    journal::{self, read_project_level, with_project_level, Journal, ProjectLevel},
};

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
    pub(super) fn idle(&self) -> bool {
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn reconcile(
    home: &Path,
    wave: &str,
    journal: &mut Journal,
    frozen: &Value,
    plan: &Plan,
    hooks: Hooks,
    level: Option<ProjectLevel>,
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
                level,
            )? {
                changed = false;
            }
        }
        std::thread::sleep(std::time::Duration::from_secs(delay));
        delay = next_delay(delay, changed);
    }
}

// Dispatch every projected continuation before starting a potentially long integration.
pub(super) fn dispatch_resumes(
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
pub(super) fn rework_note(events: &[Value], node: &str, previous: u32) -> Option<String> {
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
    level: Option<ProjectLevel>,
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
    .and_then(|args| with_project_level(level, || (hooks.start_package)(&args)));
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

pub(super) const REVIEW_ANSWER_CHARS: usize = 2_000;
pub(super) const REVIEW_DECISIONS_CHARS: usize = 24_000;
pub(super) const REVIEW_TRUNCATED: &str = "\n[truncated]";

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
pub(super) fn amendment_reason(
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

pub(super) fn amendment_event(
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
pub(super) fn integration_section(events: &[Value], tip: &str) -> String {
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
pub(super) fn decisions_section(
    wave_events: &[Value],
    packages: &[(String, Vec<Value>)],
) -> String {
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
pub(super) fn review_args(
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

/// Run a previously frozen wave in the current process. A detached facade
/// worker can call the same entry point; taking the lock before loading the
/// events prevents two reconcilers from making scheduling decisions at once.
pub fn reconcile_locked(id: &str, hooks: Hooks) -> Result<Exit> {
    let home = Config::new(None)?.home;
    reconcile_at_home(&home, id, hooks)
}

fn reconcile_at_home(home: &Path, id: &str, hooks: Hooks) -> Result<Exit> {
    let (mut journal, run) = Journal::open(home, id)?;
    if run["workflow"] != "wave" {
        return Err(GatewayError(format!("{id} is not a wave")));
    }
    let level = read_project_level(&run)?;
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
    reconcile(home, id, &mut journal, &frozen, &plan, hooks, level)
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

#[cfg(test)]
mod project_level_tests;
