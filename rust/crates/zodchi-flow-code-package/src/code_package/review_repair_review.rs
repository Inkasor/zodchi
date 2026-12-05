//! Durable pin and replay of a repair review (reviewer repairs, slice 4E.1).

use serde_json::{json, Value};
use zodchi_flow_engine::journal::Journal;
use zodchi_flow_engine::models::Pick;

use super::super::{
    gateway, review_request::review_repair_request::parse_repair_review, sha256_hex, GatewayError,
    Git, Result, Run, LIMIT_PROMPT,
};

pub(in crate::code_package) struct RrReviewKey<'a> {
    pub(in crate::code_package) round: u32,
    pub(in crate::code_package) gap_cycle: u32,
    pub(in crate::code_package) candidate: &'a str,
    pub(in crate::code_package) tree: &'a str,
    pub(in crate::code_package) pick: &'a Pick,
}

pub(in crate::code_package) struct RrReviewAnswer<'a> {
    pub(in crate::code_package) key: &'a str,
    pub(in crate::code_package) pin_seq: u64,
    pub(in crate::code_package) request_digest: &'a str,
    pub(in crate::code_package) answer: &'a Value,
}

pub(in crate::code_package) enum RrReviewAction<'a> {
    Inspect,
    Pin(&'a Value),
    Save(RrReviewAnswer<'a>),
}

#[derive(Debug)]
pub(in crate::code_package) struct RrReviewPin {
    pub(in crate::code_package) key: String,
    pub(in crate::code_package) seq: u64,
    pub(in crate::code_package) request_digest: String,
    pub(in crate::code_package) request: Value,
}

#[derive(Debug)]
pub(in crate::code_package) struct RrReviewReceipt {
    pub(in crate::code_package) key: String,
    pub(in crate::code_package) seq: u64,
    pub(in crate::code_package) pin_seq: u64,
    pub(in crate::code_package) request_digest: String,
    pub(in crate::code_package) answer_digest: String,
    pub(in crate::code_package) answer: Value,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::code_package) enum RrReviewRefusal {
    InvalidIdentity,
    UnboundHistory,
    InvalidPin,
    PinMismatch,
    InvalidRequestArtifact,
    InvalidSavedAnswer,
    InvalidPreparedRequest,
    AnswerWithoutPin,
    WrongAnswerSource,
    InvalidNewAnswer,
    AnswerConflict,
}

#[derive(Debug)]
pub(in crate::code_package) enum RrReviewState {
    Fresh,
    Pending(RrReviewPin),
    Complete(RrReviewReceipt),
    Refused(RrReviewRefusal),
}

trait RrReviewLog {
    fn events(&self) -> &[Value];
    fn read_request(&self, path: &str) -> Option<Value>;
    fn write_request(&mut self, path: &str, body: &Value) -> Result<()>;
    fn append(&mut self, row: Value) -> Result<u64>;
    fn verify_candidate(&mut self, candidate: &str, tree: &str) -> Result<()>;
}

fn verify_review_candidate(git: &Git, candidate: &str, tree: &str) -> Result<()> {
    if candidate.len() != tree.len()
        || git.run(&["cat-file", "-t", candidate])?.trim() != "commit"
        || git.rev(&format!("{candidate}^{{tree}}"))? != tree
    {
        return Err(GatewayError(
            "Cannot prove the review candidate tree.".into(),
        ));
    }
    Ok(())
}

fn hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_request(body: &Value) -> bool {
    body["prompt"]
        .as_str()
        .is_some_and(|prompt| !prompt.trim().is_empty() && prompt.len() <= LIMIT_PROMPT)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReviewLane {
    Full,
    Only,
}

impl ReviewLane {
    fn step(self, key: &RrReviewKey<'_>) -> String {
        let name = if self == Self::Full {
            "review"
        } else {
            "review-only"
        };
        format!("rr {name} {}.{}", key.round, key.gap_cycle)
    }

    fn request_path(self, key: &RrReviewKey<'_>, digest: &str) -> String {
        let name = if self == Self::Full {
            "review"
        } else {
            "review-only"
        };
        format!(
            "requests/rr-{name}-{}-{}-{digest}.json",
            key.round, key.gap_cycle
        )
    }
}

fn validate_review_answer(lane: ReviewLane, answer: &Value) -> std::result::Result<(), String> {
    if lane == ReviewLane::Only && answer.get("repair") != Some(&Value::Null) {
        return Err("Review-only answer must have a null repair.".into());
    }
    parse_repair_review(answer).map(|_| ())
}

fn envelope(row: &Value, key: &RrReviewKey<'_>) -> bool {
    row["round"].as_u64() == Some(u64::from(key.round)) && row["attempt"].as_u64() == Some(1)
}

fn classify_rr_review(
    log: &impl RrReviewLog,
    run_id: &str,
    key: &RrReviewKey<'_>,
    lane: ReviewLane,
) -> RrReviewState {
    use RrReviewRefusal as Refusal;
    let refuse = RrReviewState::Refused;
    if run_id.trim().is_empty()
        || key.round == 0
        || key.gap_cycle == 0
        || !hex(key.candidate, &[40, 64])
        || !hex(key.tree, &[40, 64])
    {
        return refuse(Refusal::InvalidIdentity);
    }
    let step = lane.step(key);
    let expected_key = gateway::base_key(run_id, &step, 1);
    let rows: Vec<_> = log
        .events()
        .iter()
        .filter(|row| row["step"] == step)
        .collect();
    if rows.is_empty() {
        return RrReviewState::Fresh;
    }
    let pins: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row["kind"] == "rr review pin")
        .collect();
    if pins.len() > 1 {
        return refuse(Refusal::InvalidPin);
    }
    let Some((index, pin)) = pins.first().copied() else {
        return refuse(Refusal::UnboundHistory);
    };
    if index != 0 {
        return refuse(Refusal::UnboundHistory);
    }
    let input = &pin["input"];
    let Some(seq) = pin["seq"].as_u64().filter(|n| *n > 0) else {
        return refuse(Refusal::InvalidPin);
    };
    let (Some(candidate), Some(tree), Some(saved_key), Some(digest), Some(file)) = (
        input["candidate"].as_str(),
        input["tree"].as_str(),
        input["key"].as_str(),
        input["requestDigest"].as_str(),
        input["request"].as_str(),
    ) else {
        return refuse(Refusal::InvalidPin);
    };
    if !envelope(pin, key)
        || input
            .as_object()
            .is_none_or(|o| o.len() != if lane == ReviewLane::Full { 7 } else { 8 })
        || (lane == ReviewLane::Only
            && (input["primarySize"]
                .as_object()
                .is_none_or(|o| o.len() != 2)
                || input["primarySize"]["verdict"] != "too_large"
                || input["primarySize"]["bytes"]
                    .as_u64()
                    .is_none_or(|n| n <= LIMIT_PROMPT as u64)))
        || input["gapCycle"].as_u64() != Some(u64::from(key.gap_cycle))
        || !hex(candidate, &[40, 64])
        || !hex(tree, &[40, 64])
        || !hex(digest, &[64])
        || !["provider", "model", "effort"]
            .iter()
            .all(|field| input["pick"][field].is_string())
        || Pick::from_json(&input["pick"]).to_json() != input["pick"]
        || saved_key.is_empty()
        || file != lane.request_path(key, digest)
    {
        return refuse(Refusal::InvalidPin);
    }
    if candidate != key.candidate
        || tree != key.tree
        || input["pick"] != key.pick.to_json()
        || saved_key != expected_key
    {
        return refuse(Refusal::PinMismatch);
    }
    let answers: Vec<_> = rows
        .iter()
        .skip(1)
        .filter(|row| row["kind"] == "rr review answer")
        .collect();
    if answers.len() > 1 {
        return refuse(Refusal::InvalidSavedAnswer);
    }
    if let Some(answer) = answers.first() {
        let Some(answer_seq) = answer["seq"].as_u64().filter(|n| *n > seq) else {
            return refuse(Refusal::InvalidSavedAnswer);
        };
        let result = &answer["result"];
        let answer_digest = sha256_hex(result.to_string());
        if !envelope(answer, key)
            || answer["pinSeq"].as_u64() != Some(seq)
            || answer["key"] != saved_key
            || answer["requestDigest"] != digest
            || answer["answerDigest"] != answer_digest
            || validate_review_answer(lane, result).is_err()
        {
            return refuse(Refusal::InvalidSavedAnswer);
        }
        return RrReviewState::Complete(RrReviewReceipt {
            key: saved_key.into(),
            seq: answer_seq,
            pin_seq: seq,
            request_digest: digest.into(),
            answer_digest,
            answer: result.clone(),
        });
    }
    let Some(request) = log.read_request(file) else {
        return refuse(Refusal::InvalidRequestArtifact);
    };
    if !valid_request(&request) || sha256_hex(request.to_string()) != digest {
        return refuse(Refusal::InvalidRequestArtifact);
    }
    RrReviewState::Pending(RrReviewPin {
        key: saved_key.into(),
        seq,
        request_digest: digest.into(),
        request,
    })
}

fn source_matches(source: &RrReviewAnswer<'_>, key: &str, seq: u64, digest: &str) -> bool {
    source.key == key && source.pin_seq == seq && source.request_digest == digest
}

fn pin_fresh_review(
    log: &mut impl RrReviewLog,
    run_id: &str,
    key: &RrReviewKey<'_>,
    body: &Value,
    primary_bytes: Option<usize>,
) -> Result<std::result::Result<RrReviewPin, RrReviewRefusal>> {
    if !valid_request(body) || primary_bytes.is_some_and(|n| n <= LIMIT_PROMPT) {
        return Ok(Err(RrReviewRefusal::InvalidPreparedRequest));
    }
    let lane = if primary_bytes.is_some() {
        ReviewLane::Only
    } else {
        ReviewLane::Full
    };
    log.verify_candidate(key.candidate, key.tree)?;
    let digest = sha256_hex(body.to_string());
    let file = lane.request_path(key, &digest);
    let gateway_key = gateway::base_key(run_id, &lane.step(key), 1);
    log.write_request(&file, body)?;
    let mut input = json!({
        "gapCycle": key.gap_cycle, "candidate": key.candidate, "tree": key.tree,
        "pick": key.pick.to_json(), "key": gateway_key,
        "requestDigest": digest, "request": file
    });
    if let Some(bytes) = primary_bytes {
        input["primarySize"] = json!({"verdict": "too_large", "bytes": bytes});
    }
    let seq = log.append(json!({
        "kind": "rr review pin", "step": lane.step(key), "round": key.round, "attempt": 1,
        "input": input
    }))?;
    Ok(Ok(RrReviewPin {
        key: gateway_key,
        seq,
        request_digest: digest,
        request: body.clone(),
    }))
}

fn save_pending_review(
    log: &mut impl RrReviewLog,
    lane: ReviewLane,
    key: &RrReviewKey<'_>,
    pin: &RrReviewPin,
    source: RrReviewAnswer<'_>,
) -> Result<std::result::Result<RrReviewReceipt, RrReviewRefusal>> {
    if !source_matches(&source, &pin.key, pin.seq, &pin.request_digest) {
        return Ok(Err(RrReviewRefusal::WrongAnswerSource));
    }
    if validate_review_answer(lane, source.answer).is_err() {
        return Ok(Err(RrReviewRefusal::InvalidNewAnswer));
    }
    let answer_digest = sha256_hex(source.answer.to_string());
    let seq = log.append(json!({
        "kind": "rr review answer", "step": lane.step(key), "round": key.round, "attempt": 1,
        "pinSeq": pin.seq, "key": pin.key, "requestDigest": pin.request_digest,
        "answerDigest": answer_digest, "result": source.answer
    }))?;
    Ok(Ok(RrReviewReceipt {
        key: pin.key.clone(),
        seq,
        pin_seq: pin.seq,
        request_digest: pin.request_digest.clone(),
        answer_digest,
        answer: source.answer.clone(),
    }))
}

fn rr_review_record(
    log: &mut impl RrReviewLog,
    run_id: &str,
    key: &RrReviewKey<'_>,
    action: RrReviewAction<'_>,
) -> Result<RrReviewState> {
    use RrReviewRefusal as Refusal;
    let state = classify_rr_review(log, run_id, key, ReviewLane::Full);
    match (state, action) {
        (state, RrReviewAction::Inspect) | (state @ RrReviewState::Refused(_), _) => Ok(state),
        (RrReviewState::Fresh, RrReviewAction::Pin(body)) => {
            Ok(match pin_fresh_review(log, run_id, key, body, None)? {
                Ok(pin) => RrReviewState::Pending(pin),
                Err(reason) => RrReviewState::Refused(reason),
            })
        }
        (RrReviewState::Fresh, RrReviewAction::Save(_)) => {
            Ok(RrReviewState::Refused(Refusal::AnswerWithoutPin))
        }
        (
            state @ (RrReviewState::Pending(_) | RrReviewState::Complete(_)),
            RrReviewAction::Pin(_),
        ) => Ok(state),
        (RrReviewState::Pending(pin), RrReviewAction::Save(source)) => Ok(
            match save_pending_review(log, ReviewLane::Full, key, &pin, source)? {
                Ok(receipt) => RrReviewState::Complete(receipt),
                Err(reason) => RrReviewState::Refused(reason),
            },
        ),
        (RrReviewState::Complete(receipt), RrReviewAction::Save(source)) => {
            if !source_matches(
                &source,
                &receipt.key,
                receipt.pin_seq,
                &receipt.request_digest,
            ) {
                return Ok(RrReviewState::Refused(Refusal::WrongAnswerSource));
            }
            if source.answer != &receipt.answer {
                return Ok(RrReviewState::Refused(Refusal::AnswerConflict));
            }
            Ok(RrReviewState::Complete(receipt))
        }
    }
}

struct JournalReviewLog<'a> {
    journal: &'a mut Journal,
    git: &'a Git,
}

impl RrReviewLog for JournalReviewLog<'_> {
    fn events(&self) -> &[Value] {
        self.journal.events()
    }
    fn read_request(&self, path: &str) -> Option<Value> {
        self.journal.read_value(path)
    }
    fn write_request(&mut self, path: &str, body: &Value) -> Result<()> {
        self.journal.write_value(path, body).map(|_| ())
    }
    fn append(&mut self, row: Value) -> Result<u64> {
        self.journal.append(row)?;
        self.journal
            .last_event()
            .and_then(|row| row["seq"].as_u64())
            .filter(|seq| *seq > 0)
            .ok_or_else(|| GatewayError("Journal did not assign a sequence.".into()))
    }
    fn verify_candidate(&mut self, candidate: &str, tree: &str) -> Result<()> {
        verify_review_candidate(self.git, candidate, tree)
    }
}

impl Run {
    pub(in crate::code_package) fn rr_review_record(
        &mut self,
        key: &RrReviewKey<'_>,
        action: RrReviewAction<'_>,
    ) -> Result<RrReviewState> {
        let id = self.id.clone();
        rr_review_record(
            &mut JournalReviewLog {
                journal: &mut self.journal,
                git: &self.git,
            },
            &id,
            key,
            action,
        )
    }
}

impl RrReviewRefusal {
    pub(in crate::code_package) fn message(&self) -> &'static str {
        match self {
            Self::InvalidIdentity => "Invalid review identity.",
            Self::UnboundHistory => "Review history is not bound to a pin.",
            Self::InvalidPin => "Invalid review pin.",
            Self::PinMismatch => "Review pin does not match.",
            Self::InvalidRequestArtifact => "Invalid review request artifact.",
            Self::InvalidSavedAnswer => "Invalid saved review answer.",
            Self::InvalidPreparedRequest => "Invalid prepared review request.",
            Self::AnswerWithoutPin => "Review answer has no pin.",
            Self::WrongAnswerSource => "Review answer source does not match.",
            Self::InvalidNewAnswer => "Invalid review answer.",
            Self::AnswerConflict => "Review answer conflicts with the saved answer.",
        }
    }
}

#[allow(
    dead_code,
    reason = "repair review transport has no production caller until the opt-in round is wired"
)]
#[path = "review_repair_review_recovery.rs"]
pub(in crate::code_package) mod recovery;

#[cfg(test)]
#[path = "review_repair_review_tests.rs"]
mod tests;
