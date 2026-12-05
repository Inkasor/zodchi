use super::{
    RrFinalEffect, RrFinalReview, RrFinalVerification, RrOwnerAnswer, RrOwnerChoice, RrOwnerEffect,
    RrOwnerQuestion, RrOwnerQuestionKind, RrRoundPin, RrVerificationKind,
};
use crate::code_package::{
    owner_io::rr_owner_effect,
    review_repair_commit::review_repair_confirm::exec::RrConfirmRefusal,
    review_rounds::{
        review_repair_ledger::{RrOutcome, RrOutcomeStatus},
        review_round_action, rr_bind_confirmation, rr_final_effect,
    },
    ReviewAction,
};
use serde_json::{json, Value};
use zodchi_flow_engine::models::Pick;

const CANDIDATE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TREE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER_TREE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const OTHER_CANDIDATE: &str = "dddddddddddddddddddddddddddddddddddddddd";
const LIMIT: u32 = 2;

fn checked() -> RrRoundPin<'static> {
    RrRoundPin {
        round: LIMIT,
        gap_cycle: 3,
        candidate: CANDIDATE,
        tree: TREE,
    }
}

fn question(pin: RrRoundPin<'_>, kind: RrOwnerQuestionKind) -> RrOwnerQuestion<'_> {
    RrOwnerQuestion { pin, seq: 5, kind }
}

fn answer<'a>(pin: RrRoundPin<'a>, choice: RrOwnerChoice<'a>) -> RrOwnerAnswer<'a> {
    RrOwnerAnswer {
        pin,
        seq: 6,
        question_seq: 5,
        choice,
    }
}

fn verification(pin: RrRoundPin<'_>, kind: RrVerificationKind) -> RrFinalVerification<'_> {
    RrFinalVerification { pin, kind }
}

fn outcome(assessment: &str, state: &str) -> (Value, RrOutcomeStatus) {
    let result = json!({
        "assessment": assessment,
        "modelVerdict": "confirmed",
        "message": null,
        "invalidReason": null,
        "ledger": {
            "F1": {
                "kind": "must_fix",
                "state": state,
                "finding": {"id": "F1"},
                "history": [{"round": LIMIT, "state": state, "evidence": "reviewed"}],
            },
        },
    });
    let row = json!({
        "kind": "done",
        "step": "rr outcome 2",
        "round": LIMIT,
        "attempt": 1,
        "seq": 142,
        "pinSeq": 140,
        "rawSeq": 141,
        "result": result,
    });
    let saved = RrOutcomeStatus::Saved(RrOutcome { seq: 142, result });
    (row, saved)
}

#[test]
fn gap_retry_changes_only_the_cycle_and_all_accepts_do_not_waive_the_candidate() {
    let pin = checked();
    let wait = question(pin, RrOwnerQuestionKind::Gaps);
    let next = rr_owner_effect(
        pin,
        wait,
        answer(pin, RrOwnerChoice::RetryGaps),
        LIMIT,
        false,
        false,
    )
    .unwrap();
    let RrOwnerEffect::RetryGaps(next) = next else {
        panic!("expected a retry of the checked round");
    };
    assert_eq!(
        next,
        RrRoundPin {
            gap_cycle: pin.gap_cycle + 1,
            ..pin
        }
    );
    assert!(matches!(
        rr_owner_effect(
            pin,
            wait,
            answer(pin, RrOwnerChoice::AcceptGaps),
            LIMIT,
            true,
            false,
        ),
        Ok(RrOwnerEffect::GapsAccepted)
    ));
    let last_cycle = RrRoundPin {
        gap_cycle: u32::MAX,
        ..pin
    };
    assert_eq!(
        rr_owner_effect(
            last_cycle,
            question(last_cycle, RrOwnerQuestionKind::Gaps),
            answer(last_cycle, RrOwnerChoice::RetryGaps),
            LIMIT,
            false,
            false,
        )
        .err(),
        Some("The repair gap cycle cannot advance.")
    );
}

#[test]
fn owner_replay_must_match_the_active_question_and_entire_checked_pin() {
    let pin = checked();
    let wait = question(pin, RrOwnerQuestionKind::Gaps);
    let valid = answer(pin, RrOwnerChoice::RetryGaps);
    let stale_answers = [
        RrOwnerAnswer {
            question_seq: 4,
            ..valid
        },
        RrOwnerAnswer { seq: 5, ..valid },
        RrOwnerAnswer {
            pin: RrRoundPin { round: 1, ..pin },
            ..valid
        },
        RrOwnerAnswer {
            pin: RrRoundPin {
                gap_cycle: 2,
                ..pin
            },
            ..valid
        },
        RrOwnerAnswer {
            pin: RrRoundPin {
                candidate: OTHER_CANDIDATE,
                ..pin
            },
            ..valid
        },
        RrOwnerAnswer {
            pin: RrRoundPin {
                tree: OTHER_TREE,
                ..pin
            },
            ..valid
        },
    ];
    for stale in stale_answers {
        assert_eq!(
            rr_owner_effect(pin, wait, stale, LIMIT, true, false).err(),
            Some("The repair owner answer does not match the current checked question.")
        );
    }

    let stale_wait = question(
        RrRoundPin {
            tree: OTHER_TREE,
            ..pin
        },
        RrOwnerQuestionKind::Gaps,
    );
    assert_eq!(
        rr_owner_effect(pin, stale_wait, valid, LIMIT, true, false).err(),
        Some("The repair owner answer does not match the current checked question.")
    );
}

#[test]
fn waiver_is_isolated_and_has_no_confirmation_or_approval_effect() {
    let pin = checked();
    let waive = answer(pin, RrOwnerChoice::Waive);
    let limit_wait = question(pin, RrOwnerQuestionKind::RoundLimit);
    assert!(matches!(
        rr_owner_effect(pin, limit_wait, waive, LIMIT, true, false),
        Ok(RrOwnerEffect::Waived)
    ));
    assert_eq!(
        rr_owner_effect(pin, limit_wait, waive, LIMIT, false, false).err(),
        Some("Only an isolated checked candidate can be waived.")
    );
    assert_eq!(
        rr_owner_effect(
            pin,
            question(pin, RrOwnerQuestionKind::Gaps),
            waive,
            LIMIT,
            true,
            false,
        )
        .err(),
        Some("The repair owner choice was not offered at this question.")
    );
    assert_eq!(
        rr_final_effect(
            pin,
            LIMIT,
            false,
            None,
            Some(verification(pin, RrVerificationKind::Full)),
        )
        .unwrap(),
        RrFinalEffect::NeedsReview
    );
}

#[test]
fn expert_grant_replays_the_pinned_pick_once_and_requires_the_second_review() {
    let pin = checked();
    let model = Pick::from_json(&json!({
        "provider": "fixture",
        "model": "expert",
        "effort": "high",
    }));
    let grant = answer(
        pin,
        RrOwnerChoice::Expert {
            model: &model,
            direction: Some("Keep the fix narrow."),
        },
    );
    let wait = question(pin, RrOwnerQuestionKind::RoundLimit);
    let effect = rr_owner_effect(pin, wait, grant, LIMIT, false, false).unwrap();
    let RrOwnerEffect::LegacyExpert {
        round,
        model: saved,
        direction,
    } = effect
    else {
        panic!("expected the authorized legacy expert round");
    };
    assert_eq!(round, LIMIT + 1);
    assert_eq!(saved.to_json(), model.to_json());
    assert_eq!(direction, Some("Keep the fix narrow."));
    assert_eq!(
        rr_owner_effect(pin, wait, grant, LIMIT, false, true).err(),
        Some("The legacy expert review round was already used.")
    );

    let expert = RrRoundPin {
        round,
        gap_cycle: 1,
        candidate: OTHER_CANDIDATE,
        tree: OTHER_TREE,
    };
    let full = Some(verification(expert, RrVerificationKind::Full));
    assert_eq!(
        rr_final_effect(expert, LIMIT, false, None, full).unwrap(),
        RrFinalEffect::NeedsReview
    );
    assert_eq!(
        rr_final_effect(
            expert,
            LIMIT,
            false,
            Some(RrFinalReview::Initial {
                pin: expert,
                approved: true,
            }),
            full,
        )
        .unwrap_err(),
        "The final review does not belong to the authorized review lane."
    );
    for (reported, expected) in [
        ("blocked", RrFinalEffect::NotApproved),
        ("changes_requested", RrFinalEffect::NotApproved),
        ("approved", RrFinalEffect::ApproveFull),
    ] {
        assert_eq!(
            rr_final_effect(
                expert,
                LIMIT,
                false,
                Some(RrFinalReview::LegacyExpert {
                    pin: expert,
                    authorized_round: round,
                    reported,
                    assessed: "approved",
                }),
                full,
            )
            .unwrap(),
            expected
        );
    }
    assert!(matches!(
        review_round_action(round, LIMIT, "blocked", "approved", &[]),
        ("blocked", ReviewAction::Wait { expert_used: true })
    ));
}

#[test]
fn confirmation_exposes_only_the_saved_assessment_for_the_bound_tree() {
    let pin = checked();
    let (row, saved) = outcome("changes_requested", "open");
    let rows = [row];
    let bound = rr_bind_confirmation(pin, pin, 140, &saved, &rows, || {})
        .unwrap()
        .unwrap();
    assert_eq!(bound.result()["ledger"]["F1"]["state"], "open");
    assert_eq!(
        rr_final_effect(
            pin,
            LIMIT,
            false,
            Some(RrFinalReview::Confirmation(bound)),
            Some(verification(pin, RrVerificationKind::Full)),
        )
        .unwrap(),
        RrFinalEffect::NotApproved
    );

    let wrong_tree = RrRoundPin {
        tree: OTHER_TREE,
        ..pin
    };
    assert_eq!(
        rr_bind_confirmation(pin, wrong_tree, 140, &saved, &rows, || {}).unwrap_err(),
        "The repair confirmation outcome does not match the checked candidate."
    );
    assert_eq!(
        rr_bind_confirmation(pin, pin, 139, &saved, &rows, || {}).unwrap_err(),
        "The repair confirmation outcome does not match the checked candidate."
    );
    let duplicated = [rows[0].clone(), rows[0].clone()];
    assert_eq!(
        rr_bind_confirmation(pin, pin, 140, &saved, &duplicated, || {}).unwrap_err(),
        "The repair confirmation outcome does not match the checked candidate."
    );
    let refused = RrOutcomeStatus::Unconfirmed(RrConfirmRefusal::InvalidOutcome);
    assert!(rr_bind_confirmation(pin, pin, 140, &refused, &rows, || {
        panic!("a refused confirmation has no saved outcome to look up");
    })
    .unwrap()
    .is_none());
}

#[test]
fn approval_requires_current_full_verification_or_an_existing_deferral() {
    let pin = checked();
    let (row, saved) = outcome("confirmed", "resolved");
    let mut rows: Vec<_> = (1..=128)
        .map(|seq| json!({"seq": seq, "kind": "note"}))
        .collect();
    rows.push(row);
    let budget = rows.len();
    let mut actual = 0;
    let bound = rr_bind_confirmation(pin, pin, 140, &saved, &rows, || {
        actual += 1;
        assert!(
            actual <= budget,
            "confirmation outcome row lookup: rows={budget}, actual={actual}, budget={budget}"
        );
    })
    .unwrap()
    .unwrap();
    assert_eq!(actual, budget);
    let review = Some(RrFinalReview::Confirmation(bound));

    assert_eq!(
        rr_final_effect(pin, LIMIT, false, review, None).unwrap(),
        RrFinalEffect::NeedsFinalVerification
    );
    for (kind, expected) in [
        (
            RrVerificationKind::Insufficient,
            RrFinalEffect::NeedsFinalVerification,
        ),
        (RrVerificationKind::Full, RrFinalEffect::ApproveFull),
        (
            RrVerificationKind::ExistingDeferralAllowed,
            RrFinalEffect::ApproveDeferred,
        ),
    ] {
        assert_eq!(
            rr_final_effect(pin, LIMIT, false, review, Some(verification(pin, kind))).unwrap(),
            expected
        );
    }
    let stale = RrRoundPin {
        tree: OTHER_TREE,
        ..pin
    };
    assert_eq!(
        rr_final_effect(
            pin,
            LIMIT,
            false,
            review,
            Some(verification(stale, RrVerificationKind::Full)),
        )
        .unwrap_err(),
        "Final verification does not match the checked candidate."
    );
    assert_eq!(
        rr_final_effect(
            pin,
            LIMIT,
            true,
            review,
            Some(verification(pin, RrVerificationKind::Full)),
        )
        .unwrap(),
        RrFinalEffect::GapsOpen
    );
}
