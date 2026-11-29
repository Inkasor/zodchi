//! Owner decisions on settled failures in a branch queue.

use super::{
    approved_entry, candidate_run, common_dir, direct_commit, recorded_decision,
    runner::{receipt_matches, target_drift, validate_candidate, validate_pending, Epoch},
    target_tip, Queue,
};
use crate::integrate::field;
use serde_json::{json, Value};
use std::path::Path;
use zodchi_core::util::{fail, iso, Result};
use zodchi_flow_engine::{boundary::cut, git::Git};

pub(crate) fn resolve_head(
    git: &Git,
    home: &Path,
    target: &str,
    id: &str,
    replacement: Option<&str>,
    reason: &str,
) -> Result<Value> {
    if reason.trim().is_empty() {
        return fail("--reason needs a text.");
    }
    target_tip(git, target)?;
    let common = common_dir(git)?;
    let queue = Queue::new(home, &common, target)?;
    let locked = queue.lock_existing()?;
    let mut state = queue.read()?;
    let tip = target_tip(git, target)?;
    if let Some(reason) = target_drift(&state, &tip) {
        return fail(reason);
    }

    let action = if replacement.is_some() {
        "replace"
    } else {
        "skip"
    };
    if let Some(previous) = recorded_decision(&state, id) {
        if previous["action"] == action
            && previous["reason"] == reason
            && previous["replacement"]["runId"].as_str() == replacement
        {
            return Ok(reply(target, previous));
        }
        return fail("A different owner decision is already recorded for this run.");
    }

    let batch = &state["batch"];
    if batch["hold"].is_null() {
        return fail("The queue has no held head with a settled failure.");
    }
    let epoch = Epoch::read(&state)?;
    let entries = state["entries"]
        .as_array()
        .expect("validated queue entries");
    let Some(entry) = entries.get(epoch.head).filter(|entry| entry["runId"] == id) else {
        return fail("The specified run is not the held queue head.");
    };
    let pending = &batch["pending"];
    let hold = &batch["hold"];
    let parent = epoch.parent();
    if hold["status"] == "red" && pending["receipt"]["ok"] == false {
        validate_pending(git, pending, entry, parent)?;
        if !receipt_matches(pending, field(pending, "tree")?) {
            return fail("The failed receipt does not match the pinned checks and exact tree.");
        }
    } else if !(hold["status"] == "blocked"
        && pending.is_null()
        && hold["entry"] == *entry
        && hold["parent"] == parent)
    {
        return fail(
            "The head has no settled failure. Inspect any unresolved integration effects first.",
        );
    }

    let replacement = if let Some(new_id) = replacement {
        if entries.iter().any(|entry| entry["runId"] == new_id)
            || recorded_decision(&state, new_id).is_some()
        {
            return fail("The replacement run already has a queue admission or owner decision.");
        }
        let (journal, repo) = candidate_run(home, new_id, &common, target)?;
        // A replacement uses the same finished-package proof as enqueue. Reading
        // the immutable approval leaves the replacement journal untouched.
        let (entry, _) = approved_entry(git, home, new_id, target, &journal, &repo)?;
        let reference = field(&entry, "candidateRef")?;
        let (_, commit, _) = validate_candidate(git, parent, &entry)?;
        if direct_commit(git, reference)?.as_deref() != Some(commit) {
            return fail("The replacement ref differs from the approved commit.");
        }
        Some(entry)
    } else {
        None
    };

    if direct_commit(git, epoch.reference)?.as_deref() != epoch.expected {
        return fail("The private integration ref differs from the recorded green tip.");
    }
    if let Some(reason) = target_drift(&state, &target_tip(git, target)?) {
        return fail(reason);
    }

    let head = epoch.head;
    let decision = json!({
        "action": action, "reason": reason, "at": iso(), "position": head + 1,
        "entry": entry, "parent": parent, "hold": hold, "pending": pending,
        "replacement": replacement,
    });
    let entries = state["entries"]
        .as_array_mut()
        .expect("validated queue entries");
    match replacement {
        Some(entry) => entries[head] = entry,
        None => {
            entries.remove(head);
        }
    }
    state["batch"]["hold"] = Value::Null;
    state["batch"]["pending"] = Value::Null;
    if state["ownerDecisions"].is_null() {
        state["ownerDecisions"] = json!([]);
    }
    state["ownerDecisions"]
        .as_array_mut()
        .expect("validated owner decisions")
        .push(decision.clone());
    // One durable write covers both the history and the change to the FIFO.
    locked.save(&state)?;
    cut("branch integration owner decision");
    Ok(reply(target, &decision))
}

fn reply(target: &str, decision: &Value) -> Value {
    json!({
        "status": "decision recorded", "target": target, "ownerDecision": decision,
        "next": format!("zodchi flow integrate --drain {target}"),
    })
}
