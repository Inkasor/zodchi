//! Transport of a repair review: recovery and first submission.

use super::super::super::{
    review_request::review_repair_request::{
        repair_review_schema,
        review_repair_prepare::{
            review_only_schema, Preparation, RrReviewPreparation, RunReviewInputs,
        },
    },
    Config,
};
use super::super::review_repair_plan::SizeVerdict;
use super::*;

pub(in crate::code_package) enum RrReviewRecovery {
    NoPin,
    NoIntent,
    Complete(RrReviewReceipt),
    ReviewOnlyComplete(RrReviewReceipt),
    Refused(RrReviewRecoveryRefusal),
}

pub(in crate::code_package) enum RrReviewRecoveryRefusal {
    Record(RrReviewRefusal),
    MixedLaneHistory,
    InvalidJobHistory,
    SafetyBlocked,
    GatewayStopped { at: String, reason: String },
    UnexpectedGatewayContext { bytes: usize },
    Withheld(Vec<String>),
    InvalidSizeEvidence,
    ReviewOnlyTooLarge { bytes: usize },
    BudgetExhausted,
}

impl RrReviewRecoveryRefusal {
    pub(in crate::code_package) fn message(&self) -> &'static str {
        match self {
            Self::Record(reason) => reason.message(),
            Self::MixedLaneHistory => "Repair review history contains both review lanes.",
            Self::InvalidJobHistory => "Invalid repair review gateway history.",
            Self::SafetyBlocked => "The repair review job is blocked by provider safety.",
            Self::GatewayStopped { .. } => "The repair review gateway lookup stopped.",
            Self::UnexpectedGatewayContext { .. } => {
                "The repair review gateway unexpectedly reported a context size."
            }
            Self::Withheld(_) => "Repair review evidence was withheld by screening.",
            Self::InvalidSizeEvidence => "Invalid repair review size evidence.",
            Self::ReviewOnlyTooLarge { .. } => "The screened review-only request is too large.",
            Self::BudgetExhausted => "The package budget for new model calls is exhausted.",
        }
    }
}

enum SavedReviewJob<'a> {
    NoIntent,
    Reattach,
    Done(&'a Value),
    Refused(RrReviewRecoveryRefusal),
}

enum TransportState {
    Fresh,
    NoIntent,
    Reattach(ReviewLane, RrReviewPin),
    Done(ReviewLane, RrReviewPin, Value),
    Complete(ReviewLane, RrReviewReceipt),
    Refused(RrReviewRecoveryRefusal),
}

type ValidateReview = fn(&Value) -> std::result::Result<(), String>;

trait ReviewPort {
    fn parts(&mut self) -> (&mut Journal, &Git, &Config);
    fn call(
        &mut self,
        call: gateway::Call<'_>,
        first: Option<&RrReviewPin>,
        validate: ValidateReview,
    ) -> std::result::Result<Value, gateway::CallError> {
        let (journal, _, cfg) = self.parts();
        if let Some(pin) = first {
            gateway::exact::submit_exact(
                journal,
                cfg,
                call,
                gateway::exact::ExactRequest {
                    key: &pin.key,
                    pin_seq: pin.seq,
                    digest: &pin.request_digest,
                    body: &pin.request,
                },
                validate,
            )
        } else {
            gateway::ask_without_resubmission(journal, cfg, call, validate)
        }
    }
}

trait FreshReviewPort: ReviewPort {
    fn prepare(
        &self,
        step: &str,
        only_step: &str,
        key: &RrReviewKey<'_>,
    ) -> Result<RrReviewPreparation>;
    fn budget_exhausted(&self) -> bool;
}

struct JournalPort<'a> {
    journal: &'a mut Journal,
    cfg: &'a Config,
    git: &'a Git,
}
struct RunPort<'a, 'b, 'c> {
    run: &'a mut Run,
    inputs: &'b RunReviewInputs<'b, 'c>,
}

impl ReviewPort for JournalPort<'_> {
    fn parts(&mut self) -> (&mut Journal, &Git, &Config) {
        (self.journal, self.git, self.cfg)
    }
}
impl ReviewPort for RunPort<'_, '_, '_> {
    fn parts(&mut self) -> (&mut Journal, &Git, &Config) {
        (&mut self.run.journal, &self.run.git, &self.run.cfg)
    }
}
impl FreshReviewPort for RunPort<'_, '_, '_> {
    fn prepare(
        &self,
        step: &str,
        only_step: &str,
        key: &RrReviewKey<'_>,
    ) -> Result<RrReviewPreparation> {
        if self.inputs.inputs.candidate != key.candidate
            || self.inputs.inputs.checked_tree != key.tree
        {
            return Err(GatewayError(
                "Review evidence does not match the candidate.".into(),
            ));
        }
        self.run
            .prepare_repair_review_transport(step, only_step, key.round, key.pick, self.inputs)
    }
    fn budget_exhausted(&self) -> bool {
        gateway::exact::budget_exhausted(&self.run.journal, self.run.args.budget())
    }
}

fn classify_saved_review_job<'a>(
    journal: &'a Journal,
    step: &str,
    key: &RrReviewKey<'_>,
    pin: &RrReviewPin,
) -> SavedReviewJob<'a> {
    let invalid = || SavedReviewJob::Refused(RrReviewRecoveryRefusal::InvalidJobHistory);
    if journal.attempt(step) != 1 {
        return invalid();
    }
    let mut seq = pin.seq;
    let mut intent = false;
    let mut submitted = false;
    let mut credits = false;
    let mut terminal = None;
    for row in journal
        .events()
        .iter()
        .filter(|row| row["step"] == step && row["kind"] != "rr review pin")
    {
        let Some(next) = row["seq"].as_u64().filter(|n| *n > seq) else {
            return invalid();
        };
        seq = next;
        if row["attempt"].as_u64() != Some(1) || row["key"] != pin.key || terminal.is_some() {
            return invalid();
        }
        match row["kind"].as_str() {
            Some("intent") if !intent => {
                if row["effect"] != "gateway job"
                    || row["round"].as_u64() != Some(u64::from(key.round))
                    || row["pinSeq"].as_u64() != Some(pin.seq)
                    || row["digest"] != pin.request_digest
                    || row["role"] != "reviewer"
                    || row["model"] != key.pick.model
                    || row["effort"] != key.pick.effort
                    || row["executor"].as_str().is_none_or(|s| s.trim().is_empty())
                    || row["request"] != format!("requests/{}.json", gateway::slug(&pin.key))
                    || row.get("after").is_some()
                    || row.get("writerBuildGuard").is_some()
                {
                    return invalid();
                }
                intent = true;
            }
            Some("submitted")
                if intent && !submitted && !credits && row["created"].is_boolean() =>
            {
                submitted = true;
            }
            Some("job credits")
                if intent
                    && !credits
                    && row["round"].as_u64() == Some(u64::from(key.round))
                    && row["credits"].is_object() =>
            {
                credits = true;
            }
            Some("done")
                if intent
                    && row["round"].as_u64() == Some(u64::from(key.round))
                    && row.get("result").is_some() =>
            {
                terminal = Some(SavedReviewJob::Done(&row["result"]));
            }
            Some("safety blocked") if intent && row["provider"] == key.pick.provider => {
                terminal = Some(SavedReviewJob::Refused(
                    RrReviewRecoveryRefusal::SafetyBlocked,
                ));
            }
            _ => return invalid(),
        }
    }
    terminal.unwrap_or(if intent {
        SavedReviewJob::Reattach
    } else {
        SavedReviewJob::NoIntent
    })
}

fn inspect_transport(
    port: &mut impl ReviewPort,
    run_id: &str,
    key: &RrReviewKey<'_>,
) -> TransportState {
    let (journal, git, _) = port.parts();
    let full = ReviewLane::Full.step(key);
    let only = ReviewLane::Only.step(key);
    let has_full = journal.events().iter().any(|row| row["step"] == full);
    let has_only = journal.events().iter().any(|row| row["step"] == only);
    if has_full && has_only {
        return TransportState::Refused(RrReviewRecoveryRefusal::MixedLaneHistory);
    }
    let lane = if has_only {
        ReviewLane::Only
    } else {
        ReviewLane::Full
    };
    let log = JournalReviewLog { journal, git };
    match classify_rr_review(&log, run_id, key, lane) {
        RrReviewState::Fresh => TransportState::Fresh,
        RrReviewState::Refused(reason) => {
            TransportState::Refused(RrReviewRecoveryRefusal::Record(reason))
        }
        RrReviewState::Complete(receipt) => TransportState::Complete(lane, receipt),
        RrReviewState::Pending(pin) => {
            match classify_saved_review_job(log.journal, &lane.step(key), key, &pin) {
                SavedReviewJob::NoIntent => TransportState::NoIntent,
                SavedReviewJob::Reattach => TransportState::Reattach(lane, pin),
                SavedReviewJob::Done(answer) => TransportState::Done(lane, pin, answer.clone()),
                SavedReviewJob::Refused(reason) => TransportState::Refused(reason),
            }
        }
    }
}

fn promote_review(
    port: &mut impl ReviewPort,
    lane: ReviewLane,
    key: &RrReviewKey<'_>,
    pin: &RrReviewPin,
    answer: &Value,
) -> Result<RrReviewRecovery> {
    let (journal, git, _) = port.parts();
    let mut log = JournalReviewLog { journal, git };
    let source = RrReviewAnswer {
        key: &pin.key,
        pin_seq: pin.seq,
        request_digest: &pin.request_digest,
        answer,
    };
    Ok(
        match save_pending_review(&mut log, lane, key, pin, source)? {
            Ok(receipt) if lane == ReviewLane::Full => RrReviewRecovery::Complete(receipt),
            Ok(receipt) => RrReviewRecovery::ReviewOnlyComplete(receipt),
            Err(reason) => RrReviewRecovery::Refused(RrReviewRecoveryRefusal::Record(reason)),
        },
    )
}

fn validate_full(answer: &Value) -> std::result::Result<(), String> {
    validate_review_answer(ReviewLane::Full, answer)
}
fn validate_only(answer: &Value) -> std::result::Result<(), String> {
    validate_review_answer(ReviewLane::Only, answer)
}

fn run_review_job(
    port: &mut impl ReviewPort,
    run_id: &str,
    key: &RrReviewKey<'_>,
    lane: ReviewLane,
    pin: &RrReviewPin,
    first: bool,
) -> Result<RrReviewRecovery> {
    let step = lane.step(key);
    let schema = if lane == ReviewLane::Full {
        repair_review_schema()
    } else {
        review_only_schema()
    };
    let validate: ValidateReview = if lane == ReviewLane::Full {
        validate_full
    } else {
        validate_only
    };
    let before = port.parts().0.events().len();
    let call = gateway::Call {
        id: run_id,
        step: &step,
        round: key.round,
        role: "reviewer",
        pick: key.pick,
        schema: &schema,
        prompt: String::new(),
        writer_workspace: None,
    };
    match port.call(call, first.then_some(pin), validate) {
        Ok(answer) => promote_review(port, lane, key, pin, &answer),
        Err(gateway::CallError::Context { bytes }) => Ok(RrReviewRecovery::Refused(
            RrReviewRecoveryRefusal::UnexpectedGatewayContext { bytes },
        )),
        Err(gateway::CallError::Stop { at, reason }) => {
            let safety = port.parts().0.events()[before..].iter().any(|row| {
                row["kind"] == "safety blocked"
                    && row["step"] == step
                    && row["attempt"].as_u64() == Some(1)
                    && row["key"] == pin.key
                    && row["provider"] == key.pick.provider
            });
            Ok(RrReviewRecovery::Refused(if safety {
                RrReviewRecoveryRefusal::SafetyBlocked
            } else {
                RrReviewRecoveryRefusal::GatewayStopped { at, reason }
            }))
        }
    }
}

fn continue_review(
    port: &mut impl ReviewPort,
    run_id: &str,
    key: &RrReviewKey<'_>,
    state: TransportState,
) -> Result<RrReviewRecovery> {
    match state {
        TransportState::Fresh => Ok(RrReviewRecovery::NoPin),
        TransportState::NoIntent => Ok(RrReviewRecovery::NoIntent),
        TransportState::Refused(reason) => Ok(RrReviewRecovery::Refused(reason)),
        TransportState::Complete(ReviewLane::Full, receipt) => {
            Ok(RrReviewRecovery::Complete(receipt))
        }
        TransportState::Complete(ReviewLane::Only, receipt) => {
            Ok(RrReviewRecovery::ReviewOnlyComplete(receipt))
        }
        TransportState::Done(lane, pin, answer) => promote_review(port, lane, key, &pin, &answer),
        TransportState::Reattach(lane, pin) => run_review_job(port, run_id, key, lane, &pin, false),
    }
}

fn dispatch_review(
    port: &mut impl FreshReviewPort,
    run_id: &str,
    key: &RrReviewKey<'_>,
) -> Result<RrReviewRecovery> {
    let state = inspect_transport(port, run_id, key);
    if !matches!(state, TransportState::Fresh) {
        return continue_review(port, run_id, key, state);
    }
    let prepared = port.prepare(
        &ReviewLane::Full.step(key),
        &ReviewLane::Only.step(key),
        key,
    )?;
    let (lane, primary, result) = match prepared {
        RrReviewPreparation::Primary(result) => (ReviewLane::Full, None, result),
        RrReviewPreparation::ReviewOnly {
            primary_bytes,
            result,
        } if primary_bytes > LIMIT_PROMPT => (ReviewLane::Only, Some(primary_bytes), result),
        _ => {
            return Ok(RrReviewRecovery::Refused(
                RrReviewRecoveryRefusal::InvalidSizeEvidence,
            ));
        }
    };
    let request = match result {
        Preparation::Ready(request) => request,
        Preparation::Withheld(locations) => {
            return Ok(RrReviewRecovery::Refused(
                RrReviewRecoveryRefusal::Withheld(locations),
            ));
        }
        Preparation::TooLarge {
            size: SizeVerdict::TooLarge,
            bytes,
        } if lane == ReviewLane::Only && bytes > LIMIT_PROMPT => {
            return Ok(RrReviewRecovery::Refused(
                RrReviewRecoveryRefusal::ReviewOnlyTooLarge { bytes },
            ));
        }
        _ => {
            return Ok(RrReviewRecovery::Refused(
                RrReviewRecoveryRefusal::InvalidSizeEvidence,
            ));
        }
    };
    if port.budget_exhausted() {
        return Ok(RrReviewRecovery::Refused(
            RrReviewRecoveryRefusal::BudgetExhausted,
        ));
    }
    let (journal, git, _) = port.parts();
    let mut log = JournalReviewLog { journal, git };
    let pin = match pin_fresh_review(&mut log, run_id, key, request.body(), primary)? {
        Ok(pin) => pin,
        Err(reason) => {
            return Ok(RrReviewRecovery::Refused(RrReviewRecoveryRefusal::Record(
                reason,
            )));
        }
    };
    run_review_job(port, run_id, key, lane, &pin, true)
}

pub(in crate::code_package) fn rr_recover_review(
    journal: &mut Journal,
    cfg: &Config,
    git: &Git,
    run_id: &str,
    key: &RrReviewKey<'_>,
) -> Result<RrReviewRecovery> {
    let mut port = JournalPort { journal, cfg, git };
    let state = inspect_transport(&mut port, run_id, key);
    continue_review(&mut port, run_id, key, state)
}

impl Run {
    pub(in crate::code_package) fn rr_dispatch_review(
        &mut self,
        key: &RrReviewKey<'_>,
        inputs: &RunReviewInputs<'_, '_>,
    ) -> Result<RrReviewRecovery> {
        let id = self.id.clone();
        dispatch_review(&mut RunPort { run: self, inputs }, &id, key)
    }
}

#[cfg(test)]
#[path = "review_repair_review_recovery_tests.rs"]
mod tests;
