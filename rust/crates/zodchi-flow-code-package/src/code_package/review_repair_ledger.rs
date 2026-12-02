//! Durable assessment and ledger for repair confirmations.

use serde_json::{json, Value};
use zodchi_core::util::sha256_hex;
use zodchi_flow_engine::{gateway, journal::Journal};

use crate::code_package::{
    review_repair_commit::review_repair_confirm::{
        exec::{
            call_confirmation_gateway, dispatch_confirmation, RrConfirmOp, RrConfirmPort,
            RrConfirmRefusal, RrConfirmResult, RrRawConfirmation,
        },
        RrConfirmInputs, RrPreparedConfirmation,
    },
    review_repair_commit::RrCommitted,
    review_request::review_repair_request::{
        parse_confirmation, ConfirmationScope, ConfirmationVerdict,
    },
    Result, Run,
};

pub(in crate::code_package) struct RrConfirmFresh<'a, 'b> {
    pub(in crate::code_package) committed: &'a RrCommitted,
    pub(in crate::code_package) inputs: &'a RrConfirmInputs<'b>,
}

pub(in crate::code_package) struct RrOutcome {
    pub(in crate::code_package) seq: u64,
    pub(in crate::code_package) result: Value,
}

pub(in crate::code_package) enum RrOutcomeStatus {
    Saved(RrOutcome),
    Unconfirmed(RrConfirmRefusal),
}

pub(in crate::code_package) fn validate_ledger(ledger: &Value, mut observe: impl FnMut()) -> bool {
    ledger_details(ledger, |_, _| observe()).is_some()
}

pub(in crate::code_package) fn ledger_details(
    ledger: &Value,
    mut observe: impl FnMut(&str, &Value),
) -> Option<(Vec<String>, usize)> {
    let entries = ledger.as_object()?;
    let mut known = Vec::new();
    let mut open = 0;
    for (id, entry) in entries {
        observe(id, entry);
        let mut chars = id.bytes();
        if id.len() > 64
            || !chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            || !chars.all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
            || !entry.is_object()
            || entry["finding"].as_object().is_none()
            || entry["finding"]["id"] != *id
            || !entry["history"].is_array()
            || !matches!(entry["kind"].as_str(), Some("must_fix" | "follow_up"))
            || !matches!(entry["state"].as_str(), Some("open" | "resolved"))
            || (entry["kind"] == "follow_up" && entry["state"] != "open")
        {
            return None;
        }
        known.push(id.clone());
        if entry["kind"] == "must_fix" && entry["state"] == "open" {
            open += 1;
        }
    }
    Some((known, open))
}

fn digest(value: &Value) -> String {
    sha256_hex(value.to_string())
}

fn assess(port: &impl RrConfirmPort, round: u32, ledger: &Value, raw: &RrRawConfirmation) -> Value {
    let list = |name: &str| -> Vec<&str> {
        raw.scope[name]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect()
    };
    let outstanding = list("outstandingIds");
    let hunks = list("hunkIds");
    let siblings = list("siblingIds");
    let known: Vec<&str> = raw.known_ids.iter().map(String::as_str).collect();
    let mut open = raw.open_count;
    let scope = ConfirmationScope {
        outstanding_ids: &outstanding,
        known_finding_ids: &known,
        hunk_ids: &hunks,
        sibling_ids: &siblings,
    };
    let parsed = match parse_confirmation(&raw.answer, &scope) {
        Ok(parsed) => parsed,
        Err(reason) => {
            return json!({"assessment": "unconfirmed", "modelVerdict": null, "message": "Invalid repair confirmation answer.", "invalidReason": reason, "ledger": ledger});
        }
    };
    let mut next = ledger.clone();
    for disposition in parsed.answer()["dispositions"].as_array().unwrap() {
        port.observe(RrConfirmOp::Disposition);
        let id = disposition["id"].as_str().unwrap();
        let state = if disposition["state"] == "resolved" {
            "resolved"
        } else {
            "open"
        };
        if state == "resolved" {
            open -= 1;
        }
        next[id]["state"] = json!(state);
        next[id]["history"]
            .as_array_mut()
            .unwrap()
            .push(json!({"round": round, "state": state, "evidence": disposition["evidence"]}));
    }
    for finding in parsed.answer()["newMustFix"].as_array().unwrap() {
        port.observe(RrConfirmOp::NewFinding);
        let id = finding["id"].as_str().unwrap();
        open += 1;
        next[id] = json!({"kind": "must_fix", "state": "open", "finding": finding, "history": [{"round": round, "state": "open", "evidence": null}]});
    }
    let confirmed = parsed.verdict == ConfirmationVerdict::Confirmed;
    json!({"assessment": if confirmed && open == 0 { "confirmed" } else { "changes_requested" }, "modelVerdict": if confirmed { "confirmed" } else { "changes_requested" }, "message": null, "invalidReason": null, "ledger": next})
}

pub(in crate::code_package) fn finish_confirmation(
    port: &mut impl RrConfirmPort,
    run_id: &str,
    round: u32,
    ledger: &Value,
    defects: Option<&Value>,
) -> Result<RrOutcomeStatus> {
    let raw = match dispatch_confirmation(port, run_id, round, ledger, defects)? {
        RrConfirmResult::Refused(reason) => return Ok(RrOutcomeStatus::Unconfirmed(reason)),
        RrConfirmResult::Raw(raw) => raw,
    };
    let result = assess(port, round, ledger, &raw);
    let step = format!("rr outcome {round}");
    if let Some(row) = raw.saved_outcome {
        let valid = row["kind"] == "done"
            && row["step"] == step
            && row["round"].as_u64() == Some(u64::from(round))
            && row["attempt"] == 1
            && row["seq"].as_u64().is_some_and(|seq| seq > raw.seq)
            && row["pinSeq"] == raw.pin_seq
            && row["rawSeq"] == raw.seq
            && row["key"] == raw.key
            && row["requestDigest"] == raw.request_digest
            && row["answerDigest"] == digest(&raw.answer)
            && row["ledgerDigest"] == raw.ledger_digest
            && row["resultDigest"] == digest(&result)
            && row["result"] == result;
        return Ok(if valid {
            RrOutcomeStatus::Saved(RrOutcome {
                seq: row["seq"].as_u64().unwrap(),
                result,
            })
        } else {
            RrOutcomeStatus::Unconfirmed(RrConfirmRefusal::InvalidOutcome)
        });
    }
    port.journal().append(json!({"kind": "done", "step": step, "round": round, "attempt": 1, "pinSeq": raw.pin_seq, "rawSeq": raw.seq, "key": raw.key, "requestDigest": raw.request_digest, "answerDigest": digest(&raw.answer), "ledgerDigest": raw.ledger_digest, "resultDigest": digest(&result), "result": result}))?;
    let seq = port.journal().last_event().unwrap()["seq"]
        .as_u64()
        .unwrap();
    Ok(RrOutcomeStatus::Saved(RrOutcome { seq, result }))
}

struct RunConfirmPort<'run, 'a, 'b> {
    run: &'run mut Run,
    fresh: Option<RrConfirmFresh<'a, 'b>>,
}

impl RrConfirmPort for RunConfirmPort<'_, '_, '_> {
    fn journal(&mut self) -> &mut Journal {
        &mut self.run.journal
    }

    fn prepare(&self, _defects: &Value) -> Result<RrPreparedConfirmation> {
        let fresh = self.fresh.as_ref().expect("fresh confirmation inputs");
        self.run
            .rr_prepare_checked_confirmation(fresh.committed, fresh.inputs)
    }

    fn budget_exhausted(&self) -> bool {
        gateway::exact::budget_exhausted(&self.run.journal, self.run.args.budget())
    }

    fn gateway(
        &mut self,
        call: gateway::Call<'_>,
        first: Option<gateway::exact::ExactRequest<'_>>,
    ) -> std::result::Result<(), gateway::CallError> {
        call_confirmation_gateway(&mut self.run.journal, &self.run.cfg, call, first)
    }
}

pub(super) fn finish_run_confirmation(
    run: &mut Run,
    round: u32,
    ledger: &Value,
    fresh: Option<RrConfirmFresh<'_, '_>>,
) -> Result<RrOutcomeStatus> {
    let id = run.id.clone();
    let defects = fresh.as_ref().map(|f| f.inputs.defects);
    finish_confirmation(
        &mut RunConfirmPort { run, fresh },
        &id,
        round,
        ledger,
        defects,
    )
}

#[cfg(test)]
#[path = "rr_outcome_ledger_tests.rs"]
mod tests;
