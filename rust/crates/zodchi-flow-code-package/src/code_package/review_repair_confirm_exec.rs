//! Transport of a checked confirmation: pin the exact request, submit once, recover or replay the saved answer.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};
use zodchi_core::util::sha256_hex;
use zodchi_flow_engine::{gateway, journal::Journal, models::Pick};

use super::RrPreparedConfirmation;
use crate::code_package::{
    review_repair_checks::{rr_checks_step, rr_commit_step},
    review_request::review_repair_request::{
        pinned_repair_confirmer, repair_confirmation_schema, review_repair_prepare::Preparation,
    },
    review_rounds::{review_repair_ledger::ledger_details, review_repair_plan::SizeVerdict},
    Config, Result, LIMIT_PROMPT,
};

pub(in crate::code_package) enum RrConfirmRefusal {
    InvalidIdentity,
    InvalidModelPin,
    InvalidCheckedPublication,
    NoPin,
    NoIntent,
    InvalidPin,
    PinMismatch,
    InvalidRequestArtifact,
    InvalidGatewayHistory,
    SafetyBlocked,
    UnknownOutcome,
    UnexpectedContext { bytes: usize },
    Withheld(Vec<String>),
    TooLarge { bytes: usize },
    InvalidPreparedRequest,
    BudgetExhausted,
    InvalidLedger,
    InvalidScope,
    LedgerMismatch,
    OrphanOutcome,
    InvalidOutcome,
}

impl RrConfirmRefusal {
    pub(in crate::code_package) fn message(&self) -> &'static str {
        match self {
            Self::InvalidIdentity => "Invalid repair confirmation identity.",
            Self::InvalidModelPin => "Invalid repair confirmer model pin.",
            Self::InvalidCheckedPublication => {
                "Invalid checked repair publication for confirmation."
            }
            Self::NoPin => "Repair confirmation has no pin.",
            Self::NoIntent => "Repair confirmation is pinned but has no gateway intent.",
            Self::InvalidPin => "Invalid repair confirmation pin.",
            Self::PinMismatch => "Repair confirmation pin does not match.",
            Self::InvalidRequestArtifact => "Invalid repair confirmation request artifact.",
            Self::InvalidGatewayHistory => "Invalid repair confirmation gateway history.",
            Self::SafetyBlocked => "The repair confirmation job is blocked by provider safety.",
            Self::UnknownOutcome => "Repair confirmation gateway outcome is unavailable.",
            Self::UnexpectedContext { .. } => {
                "The repair confirmation gateway unexpectedly reported a context size."
            }
            Self::Withheld(_) => "Repair confirmation evidence was withheld by screening.",
            Self::TooLarge { .. } => "The screened repair confirmation request is too large.",
            Self::InvalidPreparedRequest => "Invalid prepared repair confirmation request.",
            Self::BudgetExhausted => "The package budget for new model calls is exhausted.",
            Self::InvalidLedger => "Invalid repair confirmation input ledger.",
            Self::InvalidScope => "Invalid repair confirmation scope.",
            Self::LedgerMismatch => "Repair confirmation does not match the input ledger.",
            Self::OrphanOutcome => "Repair outcome has no bound raw confirmation.",
            Self::InvalidOutcome => "Invalid saved repair outcome.",
        }
    }
}

pub(in crate::code_package) struct RrRawConfirmation {
    pub(in crate::code_package) known_ids: Vec<String>,
    pub(in crate::code_package) open_count: usize,
    pub(in crate::code_package) seq: u64,
    pub(in crate::code_package) pin_seq: u64,
    pub(in crate::code_package) key: String,
    pub(in crate::code_package) request_digest: String,
    pub(in crate::code_package) ledger_digest: String,
    pub(in crate::code_package) scope: Value,
    pub(in crate::code_package) answer: Value,
    pub(in crate::code_package) saved_outcome: Option<Value>,
}

#[allow(
    clippy::large_enum_variant,
    reason = "the raw confirmation is returned by value"
)]
pub(in crate::code_package) enum RrConfirmResult {
    Raw(RrRawConfirmation),
    Refused(RrConfirmRefusal),
}

#[derive(Debug)]
pub(in crate::code_package) enum RrConfirmOp {
    HistoryRow,
    LedgerEntry,
    Disposition,
    NewFinding,
}

pub(in crate::code_package) trait RrConfirmPort {
    fn journal(&mut self) -> &mut Journal;
    fn prepare(&self, defects: &Value) -> Result<RrPreparedConfirmation>;
    fn budget_exhausted(&self) -> bool;
    fn gateway(
        &mut self,
        call: gateway::Call<'_>,
        first: Option<gateway::exact::ExactRequest<'_>>,
    ) -> std::result::Result<(), gateway::CallError>;
    fn observe(&self, _op: RrConfirmOp) {}
}
pub(in crate::code_package) fn call_confirmation_gateway(
    journal: &mut Journal,
    cfg: &Config,
    call: gateway::Call<'_>,
    first: Option<gateway::exact::ExactRequest<'_>>,
) -> std::result::Result<(), gateway::CallError> {
    match first {
        Some(request) => {
            gateway::exact::submit_exact(journal, cfg, call, request, |_| Ok(())).map(|_| ())
        }
        None => gateway::ask_without_resubmission(journal, cfg, call, |_| Ok(())).map(|_| ()),
    }
}

fn digest(value: &Value) -> String {
    sha256_hex(value.to_string())
}

fn hex(value: &Value, lengths: &[usize]) -> bool {
    value.as_str().is_some_and(|s| {
        lengths.contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn seq(row: &Value) -> u64 {
    row["seq"].as_u64().unwrap_or(0)
}

fn prompt(body: &Value) -> bool {
    body["prompt"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty() && s.len() <= LIMIT_PROMPT)
}

fn ids(value: &Value, prefix: &str) -> bool {
    value.as_array().is_some_and(|items| {
        items
            .iter()
            .enumerate()
            .all(|(i, v)| *v == format!("{prefix}{}", i + 1))
    })
}

fn scope_valid(scope: &Value, ledger: &Value) -> bool {
    let Some(outstanding) = scope["outstandingIds"].as_array() else {
        return false;
    };
    let mut seen = HashSet::new();
    !outstanding.is_empty()
        && outstanding.iter().all(|v| {
            v.as_str().is_some_and(|id| {
                seen.insert(id) && ledger[id]["kind"] == "must_fix" && ledger[id]["state"] == "open"
            })
        })
        && ids(&scope["hunkIds"], "H")
        && ids(&scope["siblingIds"], "S")
}

struct Stream {
    seq: u64,
    intent: bool,
    submitted: bool,
    credits: bool,
    terminal: Option<Value>,
    safety: bool,
    invalid: bool,
}

enum Transport {
    Fresh,
    PinOnly,
    Lookup,
    Raw(Value),
    Refused(RrConfirmRefusal),
}

fn classify(stream: Option<&Stream>) -> Transport {
    let Some(stream) = stream else {
        return Transport::Fresh;
    };
    if stream.invalid {
        Transport::Refused(RrConfirmRefusal::InvalidGatewayHistory)
    } else if stream.safety {
        Transport::Refused(RrConfirmRefusal::SafetyBlocked)
    } else if let Some(row) = &stream.terminal {
        Transport::Raw(row.clone())
    } else if stream.intent {
        Transport::Lookup
    } else {
        Transport::PinOnly
    }
}

impl Stream {
    fn new(seq: u64) -> Self {
        Self {
            seq,
            intent: false,
            submitted: false,
            credits: false,
            terminal: None,
            safety: false,
            invalid: false,
        }
    }

    fn row(&mut self, row: &Value, pin: &Value, pick: &Pick, round: u32) {
        if seq(row) <= self.seq
            || row["attempt"] != 1
            || row["key"] != pin["input"]["key"]
            || self.terminal.is_some()
            || self.safety
        {
            self.invalid = true;
            return;
        }
        self.seq = seq(row);
        let input = &pin["input"];
        match row["kind"].as_str() {
            Some("intent")
                if !self.intent
                    && row["effect"] == "gateway job"
                    && row["round"].as_u64() == Some(u64::from(round))
                    && row["pinSeq"] == pin["seq"]
                    && row["digest"] == input["requestDigest"]
                    && row["role"] == "repairConfirmer"
                    && row["model"] == pick.model
                    && row["effort"] == pick.effort
                    && row["executor"]
                        .as_str()
                        .is_some_and(|s| !s.trim().is_empty())
                    && row["request"]
                        == format!(
                            "requests/{}.json",
                            gateway::slug(input["key"].as_str().unwrap_or(""))
                        )
                    && row.get("after").is_none()
                    && row.get("writerBuildGuard").is_none() =>
            {
                self.intent = true;
            }
            Some("submitted")
                if self.intent
                    && !self.submitted
                    && !self.credits
                    && row["created"].is_boolean() =>
            {
                self.submitted = true;
            }
            Some("job credits")
                if self.intent
                    && !self.credits
                    && row["round"].as_u64() == Some(u64::from(round))
                    && row["credits"].is_object() =>
            {
                self.credits = true;
            }
            Some("done")
                if self.intent
                    && row["round"].as_u64() == Some(u64::from(round))
                    && row.get("result").is_some() =>
            {
                self.terminal = Some(row.clone());
            }
            Some("safety blocked") if self.intent && row["provider"] == pick.provider => {
                self.safety = true;
            }
            _ => self.invalid = true,
        }
    }
}

fn publication(
    intents: &[Value],
    done: &[Value],
    checks: &HashMap<String, Vec<Value>>,
    round: u32,
) -> Option<Value> {
    if intents.len() != 1 || done.len() != 1 {
        return None;
    }
    let (intent, receipt) = (&intents[0], &done[0]);
    let binding = &intent["binding"];
    let result = &receipt["result"];
    let check = &binding["check"];
    let checks = checks.get(check["step"].as_str()?)?;
    if checks.len() != 1 {
        return None;
    }
    let c = &checks[0];
    let objects = [
        &binding["episode"]["beforeTree"],
        &binding["tree"],
        &binding["episode"]["parent"],
        &result["commit"],
    ];
    let width = objects[0].as_str()?.len();
    if !objects
        .iter()
        .all(|v| hex(v, &[40, 64]) && v.as_str().unwrap().len() == width)
        || !hex(&check["digest"], &[64])
        || !hex(&intent["digest"], &[64])
        || intent["effect"] != "rr commit"
        || intent["round"].as_u64() != Some(u64::from(round))
        || intent["attempt"] != 1
        || receipt["round"].as_u64() != Some(u64::from(round))
        || receipt["attempt"] != 1
        || binding["episode"]["round"].as_u64() != Some(u64::from(round))
        || result["intentSeq"] != intent["seq"]
        || result["intentDigest"] != intent["digest"]
        || intent["digest"] != digest(binding)
        || result["tree"] != binding["tree"]
        || result["parent"] != binding["episode"]["parent"]
        || (!binding["commit"].is_null() && result["commit"] != binding["commit"])
        || check["fixesUsed"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .is_none_or(|n| check["step"] != rr_checks_step(round, n))
        || check["attempt"] != 1
        || c["attempt"] != 1
        || c["round"].as_u64() != Some(u64::from(round))
        || check["seq"] != c["seq"]
        || check["digest"] != digest(&c["result"])
        || c["result"]["tree"] != binding["tree"]
        || c["result"]["ok"] != true
        || !c["result"]["evidence"].is_array()
        || c["result"].get("refused").is_some()
        || seq(c) == 0
        || seq(c) >= seq(intent)
        || seq(intent) >= seq(receipt)
    {
        return None;
    }
    Some(
        json!({"beforeTree": binding["episode"]["beforeTree"], "checkedTree": binding["tree"], "commit": result["commit"], "check": {"seq": seq(c), "digest": digest(&c["result"])}, "publication": {"seq": seq(receipt), "digest": digest(result)}}),
    )
}

fn same_binding(binding: &Value, publication: &Value) -> bool {
    [
        "beforeTree",
        "checkedTree",
        "commit",
        "check",
        "publication",
    ]
    .iter()
    .all(|field| binding[*field] == publication[*field])
        && hex(&binding["diffDigest"], &[64])
}

pub(in crate::code_package) fn dispatch_confirmation(
    port: &mut impl RrConfirmPort,
    run_id: &str,
    round: u32,
    ledger: &Value,
    defects: Option<&Value>,
) -> Result<RrConfirmResult> {
    use RrConfirmRefusal as Refusal;
    macro_rules! refuse {
        ($reason:expr) => {
            return Ok(RrConfirmResult::Refused($reason))
        };
    }
    if round == 0 || port.journal().dir.file_name().and_then(|s| s.to_str()) != Some(run_id) {
        refuse!(Refusal::InvalidIdentity);
    }
    let Some((known_ids, open_count)) =
        ledger_details(ledger, |_, _| port.observe(RrConfirmOp::LedgerEntry))
    else {
        refuse!(Refusal::InvalidLedger);
    };
    let run = port.journal().read_value("run.json");
    let Some(pick) = run.as_ref().and_then(|v| pinned_repair_confirmer(v).ok()) else {
        refuse!(Refusal::InvalidModelPin);
    };
    let step = format!("rr confirm {round}");
    let outcome_step = format!("rr outcome {round}");
    let row_count = port.journal().events().len();
    let mut intents = Vec::new();
    let mut publications = Vec::new();
    let mut checks: HashMap<String, Vec<Value>> = HashMap::new();
    let mut outcomes = Vec::new();
    let mut pin_row: Option<Value> = None;
    let mut stream: Option<Stream> = None;
    let mut duplicate_pin = false;
    let mut orphan_row = false;
    let commit_step = rr_commit_step(round);
    let check_prefix = format!("rr checks {round}");
    for index in 0..row_count {
        port.observe(RrConfirmOp::HistoryRow);
        let row = &port.journal().events()[index];
        if row["step"] == outcome_step {
            outcomes.push(row.clone());
        } else if row["step"] == step {
            if row["kind"] == "rr confirm pin" {
                if pin_row.is_some() {
                    duplicate_pin = true;
                } else {
                    stream = Some(Stream::new(seq(row)));
                    pin_row = Some(row.clone());
                }
            } else if let (Some(state), Some(pin)) = (&mut stream, &pin_row) {
                state.row(row, pin, &pick, round);
            } else {
                orphan_row = true;
            }
        } else if row["step"] == commit_step {
            match row["kind"].as_str() {
                Some("intent") => intents.push(row.clone()),
                Some("done") => publications.push(row.clone()),
                _ => {}
            }
        } else if row["kind"] == "done"
            && row["step"].as_str().is_some_and(|s| {
                s == check_prefix
                    || s.strip_prefix(check_prefix.as_str())
                        .is_some_and(|suffix| suffix.starts_with('.'))
            })
        {
            checks
                .entry(row["step"].as_str().unwrap().to_string())
                .or_default()
                .push(row.clone());
        }
    }
    if outcomes.len() > 1 {
        refuse!(Refusal::InvalidOutcome);
    }
    let Some(publication) = publication(&intents, &publications, &checks, round) else {
        refuse!(Refusal::InvalidCheckedPublication);
    };
    if duplicate_pin {
        refuse!(Refusal::InvalidPin);
    }
    if orphan_row {
        refuse!(Refusal::InvalidGatewayHistory);
    }
    if pin_row.is_none() && !outcomes.is_empty() {
        refuse!(Refusal::OrphanOutcome);
    }
    let key = gateway::base_key(run_id, &step, 1);
    let ledger_digest = digest(ledger);
    let mut first_body = None;
    let pin = if let Some(pin) = pin_row {
        pin
    } else {
        let Some(defects) = defects else {
            refuse!(Refusal::NoPin);
        };
        let Some(items) = defects.as_array() else {
            refuse!(Refusal::InvalidScope);
        };
        let mut seen = HashSet::new();
        let mut outstanding = Vec::new();
        for item in items {
            let Some(id) = item["id"].as_str() else {
                refuse!(Refusal::InvalidScope);
            };
            if !seen.insert(id)
                || ledger[id]["kind"] != "must_fix"
                || ledger[id]["state"] != "open"
                || ledger[id]["finding"] != *item
            {
                refuse!(Refusal::InvalidScope);
            }
            outstanding.push(id.to_string());
        }
        if outstanding.is_empty() {
            refuse!(Refusal::InvalidScope);
        }
        let prepared = port.prepare(defects)?;
        let b = prepared.binding;
        let binding = json!({"beforeTree": b.before_tree, "checkedTree": b.checked_tree, "commit": b.commit, "check": {"seq": b.check.seq, "digest": b.check.digest}, "publication": {"seq": b.publication.seq, "digest": b.publication.digest}, "diffDigest": b.diff_digest});
        if b.step != step || b.round != round || !same_binding(&binding, &publication) {
            refuse!(Refusal::InvalidPreparedRequest);
        }
        let request = match prepared.preparation {
            Preparation::Withheld(locations) => refuse!(Refusal::Withheld(locations)),
            Preparation::TooLarge {
                size: SizeVerdict::TooLarge,
                bytes,
            } if bytes > LIMIT_PROMPT => refuse!(Refusal::TooLarge { bytes }),
            Preparation::Ready(request) => request,
            _ => refuse!(Refusal::InvalidPreparedRequest),
        };
        let scope = json!({"outstandingIds": outstanding, "hunkIds": request.hunk_ids(), "siblingIds": request.sibling_ids()});
        if !prompt(request.body()) || !scope_valid(&scope, ledger) {
            refuse!(Refusal::InvalidPreparedRequest);
        }
        if port.budget_exhausted() {
            refuse!(Refusal::BudgetExhausted);
        }
        let body = request.body().clone();
        let request_digest = digest(&body);
        let name = format!("requests/rr-confirm-{round}-{request_digest}.json");
        port.journal().write_value(&name, &body)?;
        let input = json!({"binding": binding, "pick": pick.to_json(), "key": key, "requestDigest": request_digest, "request": name, "ledgerDigest": ledger_digest, "scope": scope});
        port.journal().append(json!({"kind": "rr confirm pin", "step": step, "round": round, "attempt": 1, "inputDigest": digest(&input), "input": input}))?;
        first_body = Some(body);
        port.journal().last_event().unwrap().clone()
    };
    let input = &pin["input"];
    let request_digest = input["requestDigest"].as_str().unwrap_or("");
    if seq(&pin) == 0
        || pin["round"].as_u64() != Some(u64::from(round))
        || pin["attempt"] != 1
        || !input.is_object()
        || pin["inputDigest"] != digest(input)
        || !hex(&input["requestDigest"], &[64])
        || !hex(&input["ledgerDigest"], &[64])
        || input["request"] != format!("requests/rr-confirm-{round}-{request_digest}.json")
        || !input["key"].as_str().is_some_and(|s| !s.is_empty())
        || !input["pick"].is_object()
        || !input["binding"].is_object()
        || !hex(&input["binding"]["diffDigest"], &[64])
        || !["beforeTree", "checkedTree", "commit"]
            .iter()
            .all(|field| hex(&input["binding"][*field], &[40, 64]))
        || !["check", "publication"].iter().all(|field| {
            input["binding"][*field]["seq"]
                .as_u64()
                .is_some_and(|n| n > 0)
                && hex(&input["binding"][*field]["digest"], &[64])
        })
        || !["model", "effort"].iter().all(|field| {
            input["pick"][*field]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty())
        })
        || !match input["pick"]["provider"].as_str() {
            Some("codex") => input["pick"].get("account").is_none(),
            Some("claude") => input["pick"]["account"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()),
            _ => false,
        }
        || Pick::from_json(&input["pick"]).to_json() != input["pick"]
    {
        refuse!(Refusal::InvalidPin);
    }
    if input["key"] != key
        || input["pick"] != pick.to_json()
        || !same_binding(&input["binding"], &publication)
        || seq(&pin) <= publication["publication"]["seq"].as_u64().unwrap()
    {
        refuse!(Refusal::PinMismatch);
    }
    if input["ledgerDigest"] != ledger_digest {
        refuse!(Refusal::LedgerMismatch);
    }
    if !scope_valid(&input["scope"], ledger) {
        refuse!(Refusal::InvalidScope);
    }
    let mut stream = stream.unwrap_or_else(|| Stream::new(seq(&pin)));
    if let Transport::Refused(reason) = classify(Some(&stream)) {
        if !matches!(reason, Refusal::SafetyBlocked) || outcomes.is_empty() {
            refuse!(reason);
        }
    }
    if !outcomes.is_empty() && stream.terminal.is_none() {
        refuse!(Refusal::OrphanOutcome);
    }
    if let (Some(outcome), Some(raw)) = (outcomes.first(), stream.terminal.as_ref()) {
        if seq(outcome) <= seq(raw) {
            refuse!(Refusal::OrphanOutcome);
        }
    }
    if stream.terminal.is_none() && !stream.safety {
        if !stream.intent && first_body.is_none() {
            let artifact = port
                .journal()
                .read_value(input["request"].as_str().unwrap());
            if artifact
                .as_ref()
                .is_none_or(|v| digest(v) != request_digest || !prompt(v))
            {
                refuse!(Refusal::InvalidRequestArtifact);
            }
            refuse!(Refusal::NoIntent);
        }
        let before = port.journal().events().len();
        let schema = repair_confirmation_schema();
        let call = gateway::Call {
            id: run_id,
            step: &step,
            round,
            role: "repairConfirmer",
            pick: &pick,
            schema: &schema,
            prompt: String::new(),
            writer_workspace: None,
        };
        let first = first_body
            .as_ref()
            .map(|body| gateway::exact::ExactRequest {
                key: &key,
                pin_seq: seq(&pin),
                digest: request_digest,
                body,
            });
        let result = port.gateway(call, first);
        let end = port.journal().events().len();
        for index in before..end {
            port.observe(RrConfirmOp::HistoryRow);
            let row = &port.journal().events()[index];
            if row["step"] == step {
                stream.row(row, &pin, &pick, round);
            }
        }
        if let Transport::Refused(reason) = classify(Some(&stream)) {
            refuse!(reason);
        }
        if stream.terminal.is_none() && !stream.safety {
            if let Err(gateway::CallError::Context { bytes }) = result {
                refuse!(Refusal::UnexpectedContext { bytes });
            }
            if !stream.intent {
                refuse!(Refusal::NoIntent);
            }
            refuse!(Refusal::UnknownOutcome);
        }
    }
    let row = match classify(Some(&stream)) {
        Transport::Raw(row) => row,
        Transport::Refused(reason) => refuse!(reason),
        Transport::PinOnly => refuse!(Refusal::NoIntent),
        Transport::Lookup => refuse!(Refusal::UnknownOutcome),
        Transport::Fresh => unreachable!(),
    };
    Ok(RrConfirmResult::Raw(RrRawConfirmation {
        known_ids,
        open_count,
        seq: seq(&row),
        pin_seq: seq(&pin),
        key,
        request_digest: request_digest.to_string(),
        ledger_digest,
        scope: input["scope"].clone(),
        answer: row["result"].clone(),
        saved_outcome: outcomes.into_iter().next(),
    }))
}

#[cfg(test)]
#[path = "rr_confirm_dispatch_tests.rs"]
pub(in crate::code_package) mod tests;
