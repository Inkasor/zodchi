//! Shutdown interlock of a reviewer-repair run (reviewer repairs, slice 4C.1).

use crate::code_package::review_repair_writer_apply::rr_reserved_apply_step;
use serde_json::{json, Value};
use std::path::Path;
use zodchi_flow_engine::{
    boundary::{Exit, WORKFLOW},
    journal::{self, Journal},
};

pub(super) enum RrShutdownGate {
    Legacy,
    Hold(Exit),
}

pub(super) fn rr_shutdown_gate(
    journal: &Journal,
    run: &Value,
    id: &str,
    claim_path: Option<&Path>,
    request: &Value,
    prior: Option<&Value>,
) -> RrShutdownGate {
    if run["workflow"] != WORKFLOW {
        return RrShutdownGate::Legacy;
    }
    let marked = journal.events().iter().rev().find(|row| {
        ["step", "kind", "effect"]
            .iter()
            .any(|field| row[*field].as_str().is_some_and(|s| s.starts_with("rr ")))
            || row["step"].as_str().is_some_and(rr_reserved_apply_step)
            || (row["kind"] == "intent" && row.get("rrWriter").is_some())
    });
    if run["inputs"]["args"]["reviewRepair"] != true && marked.is_none() {
        return RrShutdownGate::Legacy;
    }
    let mut result = json!({
        "runId": id,
        "workflow": WORKFLOW,
        "version": run["version"],
        "reason": request["reason"],
        "status": "stopped",
        "verdict": "blocked",
        "approved": false,
        "stoppedAt": "review repair shutdown",
        "next": "Keep the claim and recovery files in place until durable retention is proved.",
        "reviewRepairShutdown": {
            "retention": "unproved",
            "recordedStep": marked.and_then(|row| row["step"].as_str()),
        },
        "claimLeftOpen": claim_path.map(|path| path.display().to_string()),
    });
    if let Some(prior) = prior {
        result["previousResult"] = prior.clone();
    }
    if let Some((step, files)) = journal.unknown_file_step() {
        result["unknownOutcome"] = json!(step);
        result["unknownOutcomeFiles"] = files;
    }
    if let Some(step) = journal::unknown_model_step(journal.events()) {
        if result.get("unknownOutcome").is_none() {
            result["unknownOutcome"] = json!(step);
        }
        result["unknownModelOutcome"] = json!(step);
    }
    RrShutdownGate::Hold(Exit { code: 2, result })
}

#[cfg(test)]
#[path = "review_repair_shutdown_tests.rs"]
mod tests;
