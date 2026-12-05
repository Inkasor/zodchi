//! Withdraw an admission while preserving the queue's settled evidence.

use super::{
    candidate_run, common_dir, direct_commit, recorded_decision,
    runner::{receipt_matches, settled_suffix, validate_pending, Epoch},
    target_tip, Queue,
};
use crate::integrate::field;
use serde_json::{json, Value};
use std::path::Path;
use zodchi_core::util::{fail, iso, Result};
use zodchi_flow_engine::{boundary::cut, git::Git};

// Validate the entire suffix, even when the requested entry is further back.
fn settled(state: &Value) -> Result<Option<Epoch<'_>>> {
    if !state["landIntent"].is_null() {
        return fail("A branch landing is in progress; settle it before withdrawal.");
    }
    let batch = &state["batch"];
    if batch.is_null() {
        return Ok(None);
    }
    let epoch = Epoch::read(state)?;
    if !settled_suffix(batch) {
        return fail("The queue has an unsettled integration; settle it before withdrawal.");
    }
    let hold = &batch["hold"];
    if !hold.is_null() {
        let entries = state["entries"]
            .as_array()
            .expect("validated queue entries");
        let Some(head) = entries.get(epoch.head) else {
            return fail("The settled hold has no matching queue head.");
        };
        let evidence = if hold["status"] == "red" {
            &batch["pending"]
        } else {
            hold
        };
        if evidence["entry"] != *head || evidence["parent"] != epoch.parent() {
            return fail("The settled hold does not match the queue head and green parent.");
        }
    }
    Ok(Some(epoch))
}

pub(crate) fn withdraw(
    git: &Git,
    home: &Path,
    target: &str,
    id: &str,
    reason: &str,
) -> Result<Value> {
    if reason.trim().is_empty() {
        return fail("--reason needs a text.");
    }
    target_tip(git, target)?;
    let common = common_dir(git)?;
    candidate_run(home, id, &common, target)?;
    let queue = Queue::new(home, &common, target)?;
    let locked = queue.try_lock_existing()?;
    let state = queue.read()?;
    if let Some(epoch) = settled(&state)? {
        if direct_commit(git, epoch.reference)?.as_deref() != epoch.expected {
            return fail("The private integration ref differs from the recorded green tip.");
        }
        let batch = &state["batch"];
        if batch["hold"]["status"] == "red" {
            let entry = &state["entries"][epoch.head];
            let pending = &batch["pending"];
            validate_pending(git, pending, entry, epoch.parent())?;
            if !receipt_matches(pending, field(pending, "tree")?) {
                return fail("The failed receipt does not match the pinned checks and exact tree.");
            }
        }
    }
    let (updated, decision) = decide_withdrawal(&state, id, reason, &iso())?;
    if let Some(updated) = updated {
        locked.save(&updated)?;
        cut("branch integration owner decision");
    }
    Ok(json!({"status": "decision recorded", "target": target, "ownerDecision": decision}))
}

pub(super) fn decide_withdrawal(
    state: &Value,
    id: &str,
    reason: &str,
    at: &str,
) -> Result<(Option<Value>, Value)> {
    if reason.trim().is_empty() {
        return fail("--reason needs a text.");
    }
    let epoch = settled(state)?;
    if let Some(previous) = recorded_decision(state, id) {
        if previous["action"] == "withdraw" && previous["reason"] == reason {
            return Ok((None, previous.clone()));
        }
        return fail("This run already landed or has a different owner decision; use a corrective package to undo a published change.");
    }
    let entries = state["entries"]
        .as_array()
        .expect("validated queue entries");
    let Some(index) = entries.iter().position(|entry| entry["runId"] == id) else {
        return fail("The specified run is not queued.");
    };
    if epoch.as_ref().is_some_and(|epoch| index < epoch.head) {
        return fail("This entry is in the checked green prefix. Review and use zodchi flow land <queue-ref> --onto <target> --tip <commit> if wanted; otherwise leave it unpublished and arrange a separate reviewed recovery.");
    }
    let held = epoch
        .as_ref()
        .is_some_and(|epoch| index == epoch.head && !state["batch"]["hold"].is_null());
    let decision = json!({
        "action": "withdraw", "reason": reason, "at": at, "position": index + 1,
        "entry": entries[index],
        "parent": if held { json!(epoch.as_ref().expect("held epoch").parent()) } else { Value::Null },
        "hold": if held { state["batch"]["hold"].clone() } else { Value::Null },
        "pending": if held { state["batch"]["pending"].clone() } else { Value::Null },
        "replacement": null,
    });
    let mut updated = state.clone();
    let entries = updated["entries"]
        .as_array_mut()
        .expect("validated queue entries");
    entries.remove(index);
    if entries.is_empty() {
        updated["batch"] = Value::Null;
    } else if held {
        updated["batch"]["hold"] = Value::Null;
        updated["batch"]["pending"] = Value::Null;
    }
    if updated["ownerDecisions"].is_null() {
        updated["ownerDecisions"] = json!([]);
    }
    updated["ownerDecisions"]
        .as_array_mut()
        .expect("validated owner decisions")
        .push(decision.clone());
    Ok((Some(updated), decision))
}
