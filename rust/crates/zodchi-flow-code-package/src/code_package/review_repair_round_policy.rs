use super::{review_repair_ledger::RrOutcomeStatus, Value};
use zodchi_flow_engine::models::Pick;

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::code_package) struct RrRoundPin<'a> {
    pub(in crate::code_package) round: u32,
    pub(in crate::code_package) gap_cycle: u32,
    pub(in crate::code_package) candidate: &'a str,
    pub(in crate::code_package) tree: &'a str,
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
impl RrRoundPin<'_> {
    pub(in crate::code_package) fn is_valid(self) -> bool {
        let valid_id = |id: &str| {
            matches!(id.len(), 40 | 64)
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        self.round > 0
            && self.gap_cycle > 0
            && self.candidate.len() == self.tree.len()
            && valid_id(self.candidate)
            && valid_id(self.tree)
    }
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy)]
pub(in crate::code_package) enum RrOwnerQuestionKind {
    Gaps,
    RoundLimit,
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy)]
pub(in crate::code_package) struct RrOwnerQuestion<'a> {
    pub(in crate::code_package) pin: RrRoundPin<'a>,
    pub(in crate::code_package) seq: u64,
    pub(in crate::code_package) kind: RrOwnerQuestionKind,
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy)]
pub(in crate::code_package) enum RrOwnerChoice<'a> {
    AcceptGaps,
    RetryGaps,
    Waive,
    Expert {
        model: &'a Pick,
        direction: Option<&'a str>,
    },
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy)]
pub(in crate::code_package) struct RrOwnerAnswer<'a> {
    pub(in crate::code_package) pin: RrRoundPin<'a>,
    pub(in crate::code_package) seq: u64,
    pub(in crate::code_package) question_seq: u64,
    pub(in crate::code_package) choice: RrOwnerChoice<'a>,
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
pub(in crate::code_package) enum RrOwnerEffect<'a> {
    GapsAccepted,
    RetryGaps(RrRoundPin<'a>),
    Waived,
    LegacyExpert {
        round: u32,
        model: &'a Pick,
        direction: Option<&'a str>,
    },
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
pub(in crate::code_package) fn rr_owner_effect<'a>(
    checked: RrRoundPin<'a>,
    question: RrOwnerQuestion<'_>,
    answer: RrOwnerAnswer<'a>,
    limit: u32,
    isolated: bool,
    expert_used: bool,
) -> Result<RrOwnerEffect<'a>, &'static str> {
    if !checked.is_valid()
        || limit == 0
        || question.pin != checked
        || answer.pin != checked
        || question.seq == 0
        || answer.question_seq != question.seq
        || answer.seq <= question.seq
    {
        return Err("The repair owner answer does not match the current checked question.");
    }
    let misplaced = "The repair owner choice was not offered at this question.";
    match (question.kind, answer.choice) {
        (RrOwnerQuestionKind::Gaps, RrOwnerChoice::AcceptGaps) => Ok(RrOwnerEffect::GapsAccepted),
        (RrOwnerQuestionKind::Gaps, RrOwnerChoice::RetryGaps) => {
            let gap_cycle = checked
                .gap_cycle
                .checked_add(1)
                .ok_or("The repair gap cycle cannot advance.")?;
            Ok(RrOwnerEffect::RetryGaps(RrRoundPin {
                gap_cycle,
                ..checked
            }))
        }
        (RrOwnerQuestionKind::RoundLimit, RrOwnerChoice::Waive) => {
            if !(checked.round == limit
                || expert_used && limit.checked_add(1) == Some(checked.round))
            {
                return Err(misplaced);
            }
            if !isolated {
                return Err("Only an isolated checked candidate can be waived.");
            }
            Ok(RrOwnerEffect::Waived)
        }
        (RrOwnerQuestionKind::RoundLimit, RrOwnerChoice::Expert { model, direction }) => {
            if checked.round != limit {
                return Err(misplaced);
            }
            if expert_used {
                return Err("The legacy expert review round was already used.");
            }
            let round = limit
                .checked_add(1)
                .ok_or("The legacy expert review round cannot advance.")?;
            Ok(RrOwnerEffect::LegacyExpert {
                round,
                model,
                direction,
            })
        }
        _ => Err(misplaced),
    }
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy)]
pub(in crate::code_package) enum RrFinalReview<'a> {
    Initial {
        pin: RrRoundPin<'a>,
        approved: bool,
    },
    Confirmation(RrBoundConfirmation<'a>),
    LegacyExpert {
        pin: RrRoundPin<'a>,
        authorized_round: u32,
        reported: &'a str,
        assessed: &'a str,
    },
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy)]
pub(in crate::code_package) enum RrVerificationKind {
    Full,
    ExistingDeferralAllowed,
    Insufficient,
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy)]
pub(in crate::code_package) struct RrFinalVerification<'a> {
    pub(in crate::code_package) pin: RrRoundPin<'a>,
    pub(in crate::code_package) kind: RrVerificationKind,
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Debug, Eq, PartialEq)]
pub(in crate::code_package) enum RrFinalEffect {
    GapsOpen,
    NeedsReview,
    NotApproved,
    NeedsFinalVerification,
    ApproveFull,
    ApproveDeferred,
}

// The 4H dispatcher must project owner decisions from 4B admission, the checked pin
// from 4E candidate selection, and confirmation identity and rows from the same
// 4F confirmation and journal. Final verification comes from the verifier or the
// existing deferral decision for that pin; expert review comes from the legacy route.
// Initial approval comes from the current resolved assessment after findings and
// gap decisions, not the reviewer's reported verdict. Expert usage comes from
// evidence that the extra round was consumed, not merely an admitted grant; the
// authorized expert round comes from that admitted grant and survives replay.

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[derive(Clone, Copy, Debug)]
pub(in crate::code_package) struct RrBoundConfirmation<'a> {
    pin: RrRoundPin<'a>,
    result: &'a Value,
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
impl<'a> RrBoundConfirmation<'a> {
    pub(in crate::code_package) fn result(self) -> &'a Value {
        self.result
    }
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
pub(in crate::code_package) fn rr_bind_confirmation<'a>(
    checked: RrRoundPin<'a>,
    confirmation_pin: RrRoundPin<'_>,
    confirmation_pin_seq: u64,
    status: &'a RrOutcomeStatus,
    events: &[Value],
    mut observe_row: impl FnMut(),
) -> std::result::Result<Option<RrBoundConfirmation<'a>>, &'static str> {
    let RrOutcomeStatus::Saved(outcome) = status else {
        return Ok(None);
    };
    let error = "The repair confirmation outcome does not match the checked candidate.";
    if !checked.is_valid() || checked != confirmation_pin || confirmation_pin_seq == 0 {
        return Err(error);
    }
    let mut found = None;
    for row in events {
        observe_row();
        if row["seq"].as_u64() == Some(outcome.seq) {
            if found.is_some() {
                return Err(error);
            }
            found = Some(row);
        }
    }
    let row = found.ok_or(error)?;
    let raw_seq = row["rawSeq"].as_u64().ok_or(error)?;
    if row["kind"] != "done"
        || row["step"] != format!("rr outcome {}", checked.round)
        || row["round"].as_u64() != Some(u64::from(checked.round))
        || row["attempt"].as_u64() != Some(1)
        || row["pinSeq"].as_u64() != Some(confirmation_pin_seq)
        || !(confirmation_pin_seq < raw_seq && raw_seq < outcome.seq)
        || row["result"] != outcome.result
        || !matches!(
            outcome.result["assessment"].as_str(),
            Some("confirmed" | "changes_requested" | "unconfirmed")
        )
        || !outcome.result["ledger"].is_object()
    {
        return Err(error);
    }
    Ok(Some(RrBoundConfirmation {
        pin: checked,
        result: &outcome.result,
    }))
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
pub(in crate::code_package) fn rr_final_effect(
    checked: RrRoundPin<'_>,
    limit: u32,
    gaps_open: bool,
    review: Option<RrFinalReview<'_>>,
    verification: Option<RrFinalVerification<'_>>,
) -> std::result::Result<RrFinalEffect, &'static str> {
    if !checked.is_valid() || limit == 0 {
        return Err("Invalid checked candidate for final review.");
    }
    if gaps_open {
        return Ok(RrFinalEffect::GapsOpen);
    }
    let Some(review) = review else {
        return Ok(RrFinalEffect::NeedsReview);
    };
    let (pin, lane, approved) = match review {
        RrFinalReview::Initial { pin, approved } => (pin, checked.round <= limit, approved),
        RrFinalReview::Confirmation(bound) => (
            bound.pin,
            checked.round <= limit,
            bound.result["assessment"] == "confirmed",
        ),
        RrFinalReview::LegacyExpert {
            pin,
            authorized_round,
            reported,
            assessed,
        } => (
            pin,
            limit.checked_add(1) == Some(checked.round) && authorized_round == checked.round,
            reported == "approved" && assessed == "approved",
        ),
    };
    if pin != checked {
        return Err("The final review does not match the checked candidate.");
    }
    if !lane {
        return Err("The final review does not belong to the authorized review lane.");
    }
    if !approved {
        return Ok(RrFinalEffect::NotApproved);
    }
    let Some(verification) = verification else {
        return Ok(RrFinalEffect::NeedsFinalVerification);
    };
    if verification.pin != checked {
        return Err("Final verification does not match the checked candidate.");
    }
    Ok(match verification.kind {
        RrVerificationKind::Full => RrFinalEffect::ApproveFull,
        RrVerificationKind::ExistingDeferralAllowed => RrFinalEffect::ApproveDeferred,
        RrVerificationKind::Insufficient => RrFinalEffect::NeedsFinalVerification,
    })
}

#[cfg(test)]
#[path = "review_repair_round_policy_tests.rs"]
mod tests;
