use super::super::{
    review_repair_commit::{review_repair_confirm::RrConfirmInputs, RrCommitted},
    review_repair_effects::{protected_before_exceptions, rr_path_facts, rr_plan_digest, RrInput},
    review_repair_episode::{rr_reviewer_applied, RrChecked, RrReceiptId},
    review_repair_writer::{RrWriterOutcome, RrWriterSource},
    review_request::review_repair_request::{
        parse_repair_review, pinned_repair_confirmer,
        review_repair_prepare::{
            ConfirmBlob, ConfirmSource, RepairReviewInputs, RepairScope, RunReviewInputs,
        },
    },
    review_rounds::{
        review_repair_ledger::{RrConfirmFresh, RrOutcomeStatus},
        review_repair_plan::{self, Decision, RepairPlan, SizeVerdict},
        review_repair_review::{
            recovery::{rr_recover_review, RrReviewRecovery},
            RrReviewKey, RrReviewReceipt,
        },
        review_repair_round_policy::{
            rr_bind_confirmation, rr_final_effect, rr_owner_effect, RrFinalEffect, RrFinalReview,
            RrFinalVerification, RrOwnerAnswer, RrOwnerChoice, RrOwnerQuestion,
            RrOwnerQuestionKind, RrRoundPin, RrVerificationKind,
        },
    },
    GapEvidence, GapOption, GapReply, GatewayError, Journal, Result, ReviewRound, Run, Scrubber,
    Step, Value,
};
use serde_json::json;
use std::collections::BTreeMap;

pub(in crate::code_package) fn persisted_repair_enabled(run: &Value) -> Result<bool> {
    match run.pointer("/inputs/args/reviewRepair") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => Ok(false),
        Some(Value::Bool(true)) => {
            pinned_repair_confirmer(run).map_err(GatewayError)?;
            Ok(true)
        }
        Some(_) => Err(GatewayError(
            "Invalid persisted review repair option.".into(),
        )),
    }
}

pub(super) fn validate_repair_history(journal: &Journal) -> Result<()> {
    for event in journal.events().iter().filter(|event| {
        matches!(event["kind"].as_str(), Some("intent" | "done"))
            && event["step"]
                .as_str()
                .is_some_and(super::super::review_repair_writer_apply::rr_reserved_apply_step)
    }) {
        let round = event["round"]
            .as_u64()
            .filter(|round| *round > 0)
            .ok_or_else(|| GatewayError("Invalid reserved repair history.".into()))?;
        let seq = event["seq"]
            .as_u64()
            .filter(|seq| *seq > 0)
            .ok_or_else(|| GatewayError("Invalid reserved repair sequence.".into()))?;
        if !journal.events().iter().any(|row| {
            row["kind"] == "intent"
                && row["step"] == format!("rr apply {round}")
                && row["round"].as_u64() == Some(round)
                && row["seq"].as_u64().is_some_and(|origin| origin <= seq)
        }) {
            return Err(GatewayError(
                "Reserved repair history has no bound apply intent.".into(),
            ));
        }
    }
    for event in journal.events().iter().filter(|event| {
        event["kind"] == "intent"
            && event["step"].as_str().is_some_and(|step| {
                step.strip_prefix("rr apply ")
                    .is_some_and(|suffix| suffix.parse::<u32>().is_ok())
            })
    }) {
        let seq = event["seq"]
            .as_u64()
            .filter(|seq| *seq > 0)
            .ok_or_else(|| GatewayError("Invalid repair apply sequence.".into()))?;
        let round = event["round"]
            .as_u64()
            .filter(|round| *round > 0)
            .ok_or_else(|| GatewayError("Invalid repair apply round.".into()))?;
        let decision = journal.events().iter().any(|row| {
            row["kind"] == "done"
                && row["round"].as_u64() == Some(round)
                && row["seq"].as_u64().is_some_and(|n| n < seq)
                && row["step"].as_str().is_some_and(|step| {
                    step.starts_with("rr decision ") || step.starts_with("rr fallback decision ")
                })
                && journal.events().iter().any(|answer| {
                    answer["kind"] == "rr review answer"
                        && answer["round"].as_u64() == Some(round)
                        && answer["seq"] == row["result"]["reviewSeq"]
                        && answer["pinSeq"] == row["result"]["reviewPinSeq"]
                        && answer["answerDigest"] == row["result"]["answerDigest"]
                        && answer["seq"]
                            .as_u64()
                            .zip(row["seq"].as_u64())
                            .is_some_and(|(a, b)| a < b)
                        && journal.events().iter().any(|pin| {
                            pin["kind"] == "rr review pin"
                                && pin["seq"] == answer["pinSeq"]
                                && pin["round"].as_u64() == Some(round)
                                && pin["input"]["key"] == answer["key"]
                                && pin["input"]["requestDigest"] == answer["requestDigest"]
                        })
                })
        });
        if !decision {
            return Err(GatewayError(
                "Repair apply history is not bound to a review decision.".into(),
            ));
        }
    }
    Ok(())
}

pub(super) fn dispatch_repair_review(
    run: &mut Run,
    round: u32,
    gap_cycle: u32,
    candidate: &str,
    tree: &str,
    inputs: &RunReviewInputs<'_, '_>,
) -> Result<RrReviewRecovery> {
    let saved = run
        .journal
        .read_value("run.json")
        .ok_or_else(|| GatewayError("Missing persisted repair configuration.".into()))?;
    pinned_repair_confirmer(&saved).map_err(GatewayError)?;
    let reviewer = run.reviewer.clone();
    let key = RrReviewKey {
        round,
        gap_cycle,
        candidate,
        tree,
        pick: &reviewer,
    };
    run.rr_dispatch_review(&key, inputs)
}

/// Build review material from the checked candidate and previously admitted context.
pub(super) fn dispatch_round_review(
    run: &mut Run,
    round: &ReviewRound<'_>,
    gap_cycle: u32,
    evidence: &Value,
) -> Result<RrReviewRecovery> {
    let tree = round.checks["tree"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing reviewed tree.".into()))?;
    let scrubber = Scrubber::new(&run.cfg)?;
    let places = run.private_places();
    let (diff, _, withheld, choices) = run.review_material(round.candidate, &scrubber, &places)?;
    if !withheld.is_empty() || !choices.is_empty() {
        return Err(GatewayError(
            "Review material requires a privacy decision.".into(),
        ));
    }
    let explicit = super::super::review_request::review_context(
        &run.git,
        round.candidate,
        &run.args.review_context,
    )?;
    let receipts = super::super::review_request::owner_receipts(
        run.journal.events(),
        Some(u64::from(run.review_number)),
    )?;
    let owner =
        super::super::review_request::load_owner_context(&run.git, &receipts, &scrubber, &places)?;
    let automatic_receipts = super::super::review_rounds::gap_context_receipts(
        run.journal.events(),
        round.n,
        round.candidate,
        run.review_number,
    )?;
    let automatic = super::super::review_request::load_owner_context(
        &run.git,
        &automatic_receipts,
        &scrubber,
        &places,
    )?;
    fn sources(items: &[(String, String)]) -> Vec<ConfirmSource<'_>> {
        items
            .iter()
            .map(|(path, body)| ConfirmSource {
                path,
                blob: ConfirmBlob {
                    bytes: body.as_bytes(),
                    allowed_lines: &[],
                },
            })
            .collect()
    }
    let explicit_sources = sources(&explicit);
    let owner_sources = sources(&owner);
    let automatic_sources = sources(&automatic);
    let mut context = owner_sources;
    context.extend(automatic_sources);
    let args = run.args.clone();
    // Validate each saved allowance against the reviewed blob before exposing
    // the corresponding editable preimage to the repair reviewer.
    run.allowed_review_lines(round.candidate)?;
    let mut allowed: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for row in run.journal.events().iter().filter(|row| {
        row["answerType"] == super::super::PRIVACY_GATE
            && row["ownerAnswer"] == "allow"
            && row["candidate"] == round.candidate
    }) {
        for line in row["lines"].as_array().into_iter().flatten() {
            let path = line["file"]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid privacy receipt.".into()))?;
            let number = line["line"]
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| GatewayError("Invalid privacy receipt.".into()))?;
            allowed.entry(path.to_string()).or_default().push(number);
        }
    }
    let comparison = super::super::review_source::PackageReviewDiff {
        git: &run.git,
        base: &run.base,
        seed: &run.seed,
        candidate: round.candidate,
        paths: &run.claimed,
    };
    let (raw_diff, raw_entries, _) = comparison.read_material_and_added_lines()?;
    let mut fields = raw_entries.split_terminator('\0');
    let files: Vec<_> = std::iter::from_fn(|| {
        let mut header = fields.next()?.split_ascii_whitespace();
        let path = fields.next()?;
        let regular = matches!(header.next(), Some(":000000" | ":100644" | ":100755"))
            && matches!(header.next(), Some("000000" | "100644" | "100755"));
        Some(super::super::review_source::File { path, regular })
    })
    .collect();
    let (_, omissions) =
        super::super::review_source::screen_with_locations(&raw_diff, &files, &scrubber, &places);
    let diff_allowed: Vec<usize> = omissions
        .into_iter()
        .filter_map(|item| {
            let (Some(path), Some(super::super::review_source::FileLine::Candidate(number))) =
                (item.file, item.file_line)
            else {
                return None;
            };
            allowed
                .get(path)
                .filter(|lines| lines.contains(&number))
                .map(|_| item.diff_line)
        })
        .collect();
    let previous = if run.review_number > 1 {
        run.journal
            .read_value(&format!("reviews/review-{}.json", run.review_number - 1))
            .ok_or_else(|| GatewayError("Missing prior review for repair context.".into()))?
    } else {
        Value::Null
    };
    let assessed: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "done"
                && row["step"]
                    .as_str()
                    .is_some_and(|step| step.starts_with("rr outcome "))
                && row["round"]
                    .as_u64()
                    .is_some_and(|number| number < u64::from(round.n))
        })
        .map(|row| row["result"].clone())
        .collect();
    let extra = json!({"summary": round.summary, "unverified": round.unverified,
        "reviewEvidence": evidence, "basePolicy": run.review_md, "previousReview": previous,
        "findingsLedger": super::super::findings_ledger(run.journal.events()), "repairAssessments": assessed});
    let inputs = RepairReviewInputs {
        candidate: round.candidate,
        checked_tree: tree,
        scope: RepairScope::Initial {
            diff: diff.as_bytes(),
        },
        diff_sources: &[],
        diff_allowed_lines: &diff_allowed,
        evidence: &extra,
        explicit_context: &explicit_sources,
        automatic_context: &context,
        owner_context: "",
    };
    let bundle = RunReviewInputs {
        inputs: &inputs,
        verification: round.verification,
        pre_approval_args: &args,
        editable_allowed_lines: &allowed,
    };
    dispatch_repair_review(run, round.n, gap_cycle, round.candidate, tree, &bundle)
}

pub(in crate::code_package) fn repair_review_round(
    run: &mut Run,
    round: &ReviewRound<'_>,
    step: &str,
    gap_cycle: u32,
    evidence: &Value,
) -> Step<(Value, Vec<GapEvidence>)> {
    let tree = round.checks["tree"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing reviewed tree.".into()));
    let tree = run.infra(step, tree)?;
    let reviewer = run.reviewer.clone();
    let key = RrReviewKey {
        round: round.n,
        gap_cycle,
        candidate: round.candidate,
        tree,
        pick: &reviewer,
    };
    let recovered = rr_recover_review(&mut run.journal, &run.cfg, &run.git, &run.id, &key);
    let response = match recovered {
        Ok(RrReviewRecovery::NoPin) => dispatch_round_review(run, round, gap_cycle, evidence),
        other => other,
    };
    let response = match response {
        Ok(RrReviewRecovery::Complete(receipt) | RrReviewRecovery::ReviewOnlyComplete(receipt)) => {
            receipt
        }
        Ok(RrReviewRecovery::NoPin | RrReviewRecovery::NoIntent) => {
            run.keep_claim = true;
            run.out
                .insert("stoppedAt".into(), json!("repair review recovery"));
            run.out.insert(
                "infra".into(),
                json!("The repair review has no recoverable submission."),
            );
            return Err(super::super::Halt);
        }
        Ok(RrReviewRecovery::Refused(super::super::review_rounds::review_repair_review::recovery::RrReviewRecoveryRefusal::Withheld(locations))) => {
            return run.stop_screening(step, "The repair review material contains withheld lines", &locations);
        }
        Ok(RrReviewRecovery::Refused(reason)) => {
            run.keep_claim = true;
            run.out
                .insert("stoppedAt".into(), json!("repair review recovery"));
            run.out.insert("infra".into(), json!(reason.message()));
            return Err(super::super::Halt);
        }
        Err(error) => {
            run.keep_claim = true;
            return run.infra(step, Err(error));
        }
    };
    let mut data = response.answer.clone();
    // The ordinary gap machinery requires an explicit closeability flag. The
    // repair protocol supplies no such authorization, so keep gaps owner-owned.
    if let Some(gaps) = data.get_mut("gaps").and_then(Value::as_array_mut) {
        for gap in gaps {
            *gap = json!({"what": gap["what"], "why": gap["why"], "writerCloseable": false});
        }
    }
    if let Some(fields) = data.as_object_mut() {
        fields.remove("repair");
    }
    if let Some(findings) = data.get_mut("findings").and_then(Value::as_array_mut) {
        for finding in findings {
            if let Some(blocker) = finding["blocker"].as_str().map(str::to_string) {
                finding["blocker"] = json!({"reason": blocker});
            }
        }
    }
    let allowed = run.allowed_review_lines(round.candidate);
    let allowed = run.infra(step, allowed)?;
    if !allowed.is_empty() {
        let scrubber = Scrubber::new(&run.cfg);
        let scrubber = run.infra(step, scrubber)?;
        super::super::review_source::scrub_review(
            &mut data,
            &scrubber,
            &run.private_places(),
            &allowed,
        );
    }
    let file = format!("reviews/review-{}.json", run.review_number);
    let saved = run.journal.write_value(&file, &data);
    run.infra(step, saved)?;
    let gaps = super::super::review_rounds::review_gap_evidence(&data).map_err(GatewayError);
    let gaps = run.infra(step, gaps)?;
    let mut findings = Vec::new();
    let mut important = Vec::new();
    for item in data["findings"].as_array().into_iter().flatten() {
        let severity = super::super::severity(item["severity"].as_str().unwrap_or(""));
        let text = super::super::finding_text(item, severity);
        if severity == "important" {
            important.push(text.clone());
        }
        findings.push(text);
    }
    Ok((
        json!({"verdict": data["verdict"], "summary": data["summary"], "findings": findings,
        "important": important, "blocking": important.len(), "reviewFile": run.journal.file(&file).display().to_string(),
        "repairCycle": gap_cycle, "repairReceiptSeq": response.seq}),
        gaps,
    ))
}

pub(super) fn recover_round_review(
    run: &mut Run,
    round: u32,
    cycle: u32,
    candidate: &str,
    tree: &str,
    expected_seq: u64,
) -> Step<(RrReviewReceipt, SizeVerdict)> {
    let reviewer = run.reviewer.clone();
    let key = RrReviewKey {
        round,
        gap_cycle: cycle,
        candidate,
        tree,
        pick: &reviewer,
    };
    let result = rr_recover_review(&mut run.journal, &run.cfg, &run.git, &run.id, &key);
    match result {
        Ok(RrReviewRecovery::Complete(receipt)) if receipt.seq == expected_seq => {
            Ok((receipt, SizeVerdict::Fits))
        }
        Ok(RrReviewRecovery::ReviewOnlyComplete(receipt)) if receipt.seq == expected_seq => {
            Ok((receipt, SizeVerdict::TooLarge))
        }
        _ => {
            run.keep_claim = true;
            run.out
                .insert("stoppedAt".into(), json!("repair review recovery"));
            run.out.insert(
                "infra".into(),
                json!("The bound review receipt could not be recovered."),
            );
            Err(super::super::Halt)
        }
    }
}

/// Construct the baseline from the validated review, retaining each original finding.
pub(super) fn confirmation_ledger(
    review: &RrReviewReceipt,
    prior: Option<&Value>,
    round: u32,
) -> Result<(Value, Value)> {
    let parsed = parse_repair_review(&review.answer).map_err(GatewayError)?;
    let findings = parsed.answer()["findings"]
        .as_array()
        .ok_or_else(|| GatewayError("Missing repair findings.".into()))?;
    let mut ledger = match prior {
        Some(value)
            if super::super::review_rounds::review_repair_ledger::validate_ledger(value, || {}) =>
        {
            value.as_object().expect("validated ledger").clone()
        }
        Some(_) => return Err(GatewayError("Invalid prior repair ledger.".into())),
        None => serde_json::Map::new(),
    };
    for finding in findings {
        let id = finding["id"]
            .as_str()
            .ok_or_else(|| GatewayError("Missing finding identity.".into()))?;
        let must_fix = finding["severity"] == "important";
        if let Some(previous) = ledger.get_mut(id) {
            if previous["kind"] != if must_fix { "must_fix" } else { "follow_up" } {
                return Err(GatewayError(
                    "Repair finding conflicts with its prior identity.".into(),
                ));
            }
            previous["finding"] = finding.clone();
            previous["state"] = json!("open");
            previous["history"]
                .as_array_mut()
                .expect("validated history")
                .push(json!({"round": round, "state": "open", "evidence": null}));
            continue;
        }
        ledger.insert(
            id.to_string(),
            json!({
                "kind": if must_fix { "must_fix" } else { "follow_up" },
                "state": "open", "finding": finding, "history": []
            }),
        );
    }
    let defects: Vec<Value> = ledger
        .values()
        .filter(|entry| entry["kind"] == "must_fix" && entry["state"] == "open")
        .map(|entry| entry["finding"].clone())
        .collect();
    Ok((Value::Object(ledger), json!(defects)))
}

/// Assess only against the tree and claim that the review was bound to.
pub(super) fn assess_repair(
    run: &Run,
    tree: &str,
    review: &RrReviewReceipt,
    screening_passed: bool,
    size: SizeVerdict,
) -> Result<(Decision, BTreeMap<String, bool>)> {
    require_review_tree(&run.journal, review, tree)?;
    let parsed = parse_repair_review(&review.answer).map_err(GatewayError)?;
    let claimed: BTreeMap<_, _> = run
        .claimed
        .iter()
        .map(|path| (path.clone(), protected_before_exceptions(&run.args, path)))
        .collect();
    if claimed.len() != run.claimed.len() {
        return Err(GatewayError(
            "Repair claim contains duplicate paths.".into(),
        ));
    }
    let facts = rr_path_facts(&run.git, tree, &claimed)?;
    let mut admission = parsed.admission(
        &run.args.repo_norm,
        &claimed,
        &facts,
        screening_passed,
        size,
    );
    if admission.open_evidence_gap {
        admission.open_evidence_gap = !review.answer["gaps"].as_array().is_some_and(|gaps| {
            gaps.iter().all(|gap| {
                gap["what"].as_str().is_some_and(|what| {
                    let identity = super::super::review_rounds::gap_identity(what);
                    run.gaps.iter().any(|existing| {
                        existing.state == super::super::GapState::Accepted
                            && super::super::review_rounds::gap_identity(&existing.evidence.what)
                                == identity
                    })
                })
            })
        });
    }
    let decision = review_repair_plan::decide(admission);
    Ok((decision, claimed))
}

/// An existing owner wait or expert authorization takes precedence over a new repair.
pub(super) fn assess_round_repair(
    run: &Run,
    round: u32,
    tree: &str,
    review: &RrReviewReceipt,
    screening_passed: bool,
    size: SizeVerdict,
) -> Result<Option<(Decision, BTreeMap<String, bool>)>> {
    if round == 0
        || round > run.args.rounds
        || run
            .gaps
            .iter()
            .any(|gap| gap.state == super::super::GapState::Open)
        || run.journal.events().iter().any(|row| {
            row["round"] == round
                && ((row["kind"] == "waiting" && row["reason"] == super::super::REVIEW_ROUND_LIMIT)
                    || (row["kind"] == "rerun"
                        && row["answerType"] == super::super::REVIEW_ROUND_LIMIT))
        })
    {
        return Ok(None);
    }
    let assessed = assess_repair(run, tree, review, screening_passed, size)?;
    let prior_convergence = run.journal.events().iter().any(|row| {
        row["kind"] == "waiting"
            && row["reason"] == super::super::NOT_CONVERGING
            && row["round"] == round
    });
    if prior_convergence && matches!(&assessed.0, Decision::Admit(_)) {
        return Ok(None);
    }
    Ok(Some(assessed))
}

pub(super) fn pin_round_wait(run: &mut Run, pin: RrRoundPin<'_>) -> Result<()> {
    if !pin.is_valid() {
        return Err(GatewayError("Invalid repair owner candidate.".into()));
    }
    let step = format!("rr owner pin {}", pin.round);
    let input = json!({"round": pin.round, "gapCycle": pin.gap_cycle,
        "candidate": pin.candidate, "tree": pin.tree});
    let rows: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| row["step"] == step)
        .collect();
    if let Some(row) = rows.first() {
        if rows.len() != 1
            || row["kind"] != "rr owner pin"
            || row["input"] != input
            || row["digest"] != super::super::sha256_hex(input.to_string())
        {
            return Err(GatewayError(
                "Repair owner candidate differs from its saved pin.".into(),
            ));
        }
        return Ok(());
    }
    if run.journal.events().iter().any(|row| {
        row["kind"] == "waiting"
            && (row["reason"] == super::super::REVIEW_ROUND_LIMIT
                || (row["reason"] == super::super::NOT_CONVERGING
                    && row["step"]
                        == format!("{} {}.repair", super::super::NOT_CONVERGING, pin.round)))
            && row["round"] == pin.round
    }) {
        return Err(GatewayError(
            "Repair owner question has no candidate pin.".into(),
        ));
    }
    run.journal.append(
        json!({"kind": "rr owner pin", "step": step, "round": pin.round,
        "input": input, "digest": super::super::sha256_hex(input.to_string())}),
    )?;
    Ok(())
}

pub(super) fn validate_convergence_owner(
    run: &Run,
    pin: RrRoundPin<'_>,
    choice: &str,
) -> Result<()> {
    let step = format!("rr owner pin {}", pin.round);
    let rows: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| row["step"] == step && row["kind"] == "rr owner pin")
        .collect();
    let [saved] = rows.as_slice() else {
        return Err(GatewayError("Missing repair continuation pin.".into()));
    };
    let input = json!({"round": pin.round, "gapCycle": pin.gap_cycle, "candidate": pin.candidate, "tree": pin.tree});
    if saved["input"] != input || saved["digest"] != super::super::sha256_hex(input.to_string()) {
        return Err(GatewayError(
            "Repair continuation pin differs from the candidate.".into(),
        ));
    }
    let waiting: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "waiting"
                && row["reason"] == super::super::NOT_CONVERGING
                && row["round"] == pin.round
                && row["seq"]
                    .as_u64()
                    .zip(saved["seq"].as_u64())
                    .is_some_and(|(a, b)| a > b)
                && row["options"]
                    .as_array()
                    .is_some_and(|options| options.contains(&json!(choice)))
        })
        .collect();
    let [waiting] = waiting.as_slice() else {
        return Err(GatewayError("Invalid repair continuation question.".into()));
    };
    let answers: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "rerun"
                && row["step"] == waiting["step"]
                && row["ownerAnswer"] == choice
                && row["seq"]
                    .as_u64()
                    .zip(waiting["seq"].as_u64())
                    .is_some_and(|(a, b)| a > b)
        })
        .collect();
    if answers.len() != 1 {
        return Err(GatewayError("Invalid repair continuation answer.".into()));
    }
    Ok(())
}

pub(super) fn validate_round_owner(run: &Run, pin: RrRoundPin<'_>) -> Result<()> {
    let step = format!("rr owner pin {}", pin.round);
    let rows: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| row["step"] == step)
        .collect();
    let [saved] = rows.as_slice() else {
        return Err(GatewayError("Missing repair owner pin.".into()));
    };
    let input = json!({"round": pin.round, "gapCycle": pin.gap_cycle, "candidate": pin.candidate, "tree": pin.tree});
    if saved["kind"] != "rr owner pin"
        || saved["input"] != input
        || saved["digest"] != super::super::sha256_hex(input.to_string())
    {
        return Err(GatewayError(
            "Repair owner pin differs from the checked candidate.".into(),
        ));
    }
    let pin_seq = saved["seq"].as_u64().unwrap_or(0);
    let waits: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "waiting"
                && row["reason"] == super::super::REVIEW_ROUND_LIMIT
                && row["round"] == pin.round
                && row["seq"].as_u64().is_some_and(|seq| seq > pin_seq)
        })
        .collect();
    let [waiting] = waits.as_slice() else {
        return Err(GatewayError("Invalid repair owner question.".into()));
    };
    let answers: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "rerun"
                && row["answerType"] == super::super::REVIEW_ROUND_LIMIT
                && row["round"] == pin.round
                && row["step"] == waiting["step"]
                && row["seq"]
                    .as_u64()
                    .zip(waiting["seq"].as_u64())
                    .is_some_and(|(a, b)| a > b)
        })
        .collect();
    let [answer] = answers.as_slice() else {
        return Err(GatewayError("Invalid repair owner answer.".into()));
    };
    let pick = if answer["ownerAnswer"] == "expert" {
        Some(super::super::Pick::from_json(&answer["expertModel"]))
    } else {
        None
    };
    if let Some(model) = &pick {
        if model.to_json() != answer["expertModel"]
            || model.model.trim().is_empty()
            || model.effort.trim().is_empty()
            || (model.provider == run.reviewer.provider && model.model == run.reviewer.model)
        {
            return Err(GatewayError(
                "The repair expert is not independent or valid.".into(),
            ));
        }
    }
    let choice = match answer["ownerAnswer"].as_str() {
        Some("accept") => RrOwnerChoice::Waive,
        Some("expert") if pick.is_some() => RrOwnerChoice::Expert {
            model: pick.as_ref().unwrap(),
            direction: answer["expertDirection"].as_str(),
        },
        _ => return Err(GatewayError("Invalid repair owner choice.".into())),
    };
    let question_seq = waiting["seq"].as_u64().unwrap_or(0);
    let question = RrOwnerQuestion {
        pin,
        seq: question_seq,
        kind: RrOwnerQuestionKind::RoundLimit,
    };
    let response = RrOwnerAnswer {
        pin,
        seq: answer["seq"].as_u64().unwrap_or(0),
        question_seq,
        choice,
    };
    rr_owner_effect(
        pin,
        question,
        response,
        run.args.rounds,
        run.args.isolated,
        pin.round > run.args.rounds,
    )
    .map_err(|message| GatewayError(message.into()))?;
    Ok(())
}

pub(in crate::code_package) fn validate_gap_owner(
    run: &Run,
    round: &ReviewRound<'_>,
    cycle: u32,
    reply: &GapReply,
) -> Result<()> {
    let tree = round.checks["tree"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing gap candidate tree.".into()))?;
    let pin = RrRoundPin {
        round: round.n,
        gap_cycle: cycle,
        candidate: round.candidate,
        tree,
    };
    let review_step = format!("rr review {}.{}", round.n, cycle);
    let only_step = format!("rr review-only {}.{}", round.n, cycle);
    if !run.journal.events().iter().any(|row| {
        row["kind"] == "rr review pin"
            && (row["step"] == review_step || row["step"] == only_step)
            && row["input"]["candidate"] == round.candidate
            && row["input"]["tree"] == tree
    }) {
        return Err(GatewayError(
            "Gap answer has no bound repair review.".into(),
        ));
    }
    let step = format!("review gaps {}", run.review_number);
    let answers: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| row["kind"] == "rerun" && row["step"] == step && row["seq"] == reply.seq)
        .collect();
    let [answer] = answers.as_slice() else {
        return Err(GatewayError("Invalid gap answer receipt.".into()));
    };
    let waits: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "waiting"
                && row["step"] == step
                && row["candidate"] == round.candidate
                && row["round"] == round.n
                && row["seq"].as_u64().is_some_and(|seq| seq < reply.seq)
        })
        .collect();
    let [waiting] = waits.as_slice() else {
        return Err(GatewayError("Invalid gap question receipt.".into()));
    };
    let choice = if reply
        .decisions
        .iter()
        .all(|item| item.option == GapOption::Accept)
    {
        RrOwnerChoice::AcceptGaps
    } else {
        RrOwnerChoice::RetryGaps
    };
    let question_seq = waiting["seq"].as_u64().unwrap_or(0);
    let question = RrOwnerQuestion {
        pin,
        seq: question_seq,
        kind: RrOwnerQuestionKind::Gaps,
    };
    let response = RrOwnerAnswer {
        pin,
        seq: answer["seq"].as_u64().unwrap_or(0),
        question_seq,
        choice,
    };
    rr_owner_effect(
        pin,
        question,
        response,
        run.args.rounds,
        run.args.isolated,
        false,
    )
    .map_err(|message| GatewayError(message.into()))?;
    Ok(())
}

fn require_review_tree(journal: &Journal, review: &RrReviewReceipt, tree: &str) -> Result<()> {
    let matching: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "rr review pin"
                && row["seq"] == review.pin_seq
                && row["input"]["key"] == review.key
                && row["input"]["requestDigest"] == review.request_digest
                && row["input"]["tree"] == tree
        })
        .collect();
    if matching.len() != 1 {
        return Err(GatewayError(
            "Repair review is not bound to this tree.".into(),
        ));
    }
    Ok(())
}

/// The saved assessment, rather than the model's raw verdict, controls approval.
pub(super) fn confirm_reviewer_repair(
    run: &mut Run,
    round: u32,
    gap_cycle: u32,
    committed: &RrCommitted,
    ledger: &Value,
    inputs: Option<&RrConfirmInputs<'_>>,
) -> Result<RrOutcomeStatus> {
    let step = format!("rr confirm {round}");
    let has_pin = run
        .journal
        .events()
        .iter()
        .any(|row| row["kind"] == "rr confirm pin" && row["step"] == step);
    let fresh = if has_pin {
        None
    } else {
        Some(RrConfirmFresh {
            committed,
            inputs: inputs
                .ok_or_else(|| GatewayError("Missing fresh confirmation material.".into()))?,
        })
    };
    let outcome = run.rr_confirm_outcome(round, ledger, fresh)?;
    if matches!(outcome, RrOutcomeStatus::Saved(_)) {
        let pins: Vec<_> = run
            .journal
            .events()
            .iter()
            .filter(|row| row["kind"] == "rr confirm pin" && row["step"] == step)
            .collect();
        let [pin] = pins.as_slice() else {
            return Err(GatewayError(
                "Repair confirmation pin is missing or ambiguous.".into(),
            ));
        };
        let binding = &pin["input"]["binding"];
        if binding["commit"] != committed.commit || binding["checkedTree"] != committed.tree {
            return Err(GatewayError(
                "Repair confirmation does not bind the published tree.".into(),
            ));
        }
        let checked = RrRoundPin {
            round,
            gap_cycle,
            candidate: &committed.commit,
            tree: &committed.tree,
        };
        let seq = pin["seq"]
            .as_u64()
            .ok_or_else(|| GatewayError("Invalid repair confirmation pin.".into()))?;
        rr_bind_confirmation(checked, checked, seq, &outcome, run.journal.events(), || {})
            .map_err(|message| GatewayError(message.into()))?
            .ok_or_else(|| GatewayError("Repair confirmation was not saved.".into()))?;
    }
    Ok(outcome)
}

/// Prepare confirmation with source bytes read from the published repair objects.
#[allow(clippy::too_many_arguments)]
pub(super) fn confirm_round_repair(
    run: &mut Run,
    round: u32,
    gap_cycle: u32,
    checked: &RrChecked,
    committed: &RrCommitted,
    review: &RrReviewReceipt,
    prior_ledger: Option<&Value>,
    repair_summary: &str,
    owner_context: &str,
) -> Result<RrOutcomeStatus> {
    let (ledger, defects) = confirmation_ledger(review, prior_ledger, round)?;
    if run
        .journal
        .events()
        .iter()
        .any(|row| row["kind"] == "rr confirm pin" && row["step"] == format!("rr confirm {round}"))
    {
        return confirm_reviewer_repair(run, round, gap_cycle, committed, &ledger, None);
    }
    let git = if run.args.isolated {
        run.project
            .as_ref()
            .ok_or_else(|| GatewayError("Missing repair destination.".into()))?
    } else {
        &run.git
    };
    let mut files = Vec::new();
    for (_, path) in git.changes(&checked.before_tree, &committed.tree)? {
        for tree in [&checked.before_tree, &committed.tree] {
            if let Some(bytes) = git.show(tree, &path)? {
                files.push((path.clone(), bytes));
            }
        }
    }
    let sources: Vec<_> = files
        .iter()
        .map(|(path, bytes)| ConfirmSource {
            path,
            blob: ConfirmBlob {
                bytes,
                allowed_lines: &[],
            },
        })
        .collect();
    let mut paths = run.args.review_context.clone();
    let owner = super::super::review_request::owner_receipts(run.journal.events(), None)?;
    let reviewed_candidate = run
        .journal
        .events()
        .iter()
        .find(|row| row["kind"] == "rr review pin" && row["seq"] == review.pin_seq)
        .and_then(|row| row["input"]["candidate"].as_str())
        .ok_or_else(|| GatewayError("Missing confirmation review candidate.".into()))?;
    let automatic = super::super::review_rounds::gap_context_receipts(
        run.journal.events(),
        round,
        reviewed_candidate,
        run.review_number,
    )?;
    for (path, _) in owner.into_iter().chain(automatic) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    let mut siblings = Vec::new();
    for path in &paths {
        let body = git.show(&committed.commit, path)?.ok_or_else(|| {
            GatewayError("Confirmation context is missing from the checked commit.".into())
        })?;
        siblings.push((path.clone(), body));
    }
    let sibling_paths: Vec<_> = siblings.iter().map(|(path, _)| path.clone()).collect();
    let sibling_blobs: Vec<_> = siblings
        .iter()
        .map(|(_, body)| ConfirmBlob {
            bytes: body,
            allowed_lines: &[],
        })
        .collect();
    let inputs = RrConfirmInputs {
        defects: &defects,
        repair_summary,
        sibling_paths: &sibling_paths,
        sibling_blobs: &sibling_blobs,
        diff_sources: &sources,
        owner_context,
    };
    confirm_reviewer_repair(run, round, gap_cycle, committed, &ledger, Some(&inputs))
}

pub(super) fn approve_confirmed_repair(
    run: &mut Run,
    round: u32,
    gap_cycle: u32,
    checked: &RrChecked,
    committed: &RrCommitted,
    outcome: &RrOutcomeStatus,
) -> Step<bool> {
    let RrOutcomeStatus::Saved(saved) = outcome else {
        return Ok(false);
    };
    if saved.result["assessment"] != "confirmed" {
        return Ok(false);
    }
    if checked.checks["ok"] != true
        || checked.checks["tree"] != committed.tree
        || checked.checks["evidence"]
            .as_array()
            .is_none_or(|rows| rows.is_empty() || rows.iter().any(|row| row["exitCode"] != 0))
    {
        run.out.insert("verdict".into(), json!("blocked"));
        run.out.insert("stoppedAt".into(), json!("repair checks"));
        run.out.insert(
            "next".into(),
            json!("The repaired candidate needs successful check evidence before approval."),
        );
        return Ok(false);
    }
    let step = format!("rr confirm {round}");
    let pin_seq = run
        .journal
        .events()
        .iter()
        .find(|row| {
            row["kind"] == "rr confirm pin"
                && row["step"] == step
                && row["input"]["binding"]["commit"] == committed.commit
                && row["input"]["binding"]["checkedTree"] == committed.tree
        })
        .and_then(|row| row["seq"].as_u64());
    if pin_seq.is_none() {
        run.keep_claim = true;
    }
    let pin_seq = run.infra(
        "repair confirmation",
        pin_seq.ok_or_else(|| GatewayError("Missing checked confirmation pin.".into())),
    )?;
    let pin = RrRoundPin {
        round,
        gap_cycle,
        candidate: &committed.commit,
        tree: &committed.tree,
    };
    let proof = rr_bind_confirmation(pin, pin, pin_seq, outcome, run.journal.events(), || {})
        .map(|bound| bound.is_some())
        .map_err(|message| GatewayError(message.into()));
    if proof.is_err() {
        run.keep_claim = true;
    }
    if !run.infra("repair confirmation", proof)? {
        return Ok(false);
    }
    let gaps_open = run
        .gaps
        .iter()
        .any(|gap| gap.state == super::super::GapState::Open);
    if gaps_open {
        return Ok(false);
    }
    run.require_named_gap_approval(&committed.tree)?;
    if run.verify_plan.full_in_ci {
        run.out
            .insert("fullVerification".into(), json!({"status": "pending_ci"}));
    }
    let kind = if !run.verify_plan.full_local.is_empty() {
        let full = run.run_checks("verify full", round, Some(&committed.tree))?;
        let passed = full["ok"] == true;
        run.out.insert("fullVerification".into(), json!({"status": if passed { "passed" } else { "failed" }, "evidence": full["evidence"], "tree": committed.tree}));
        if !passed {
            run.out.insert("verdict".into(), json!("blocked"));
            run.out.insert("stoppedAt".into(), json!("verify full"));
            run.out.insert(
                "next".into(),
                json!("Review the full verification evidence. The checked commit remains local."),
            );
            return Err(super::super::Halt);
        }
        RrVerificationKind::Full
    } else {
        RrVerificationKind::ExistingDeferralAllowed
    };
    let bound = rr_bind_confirmation(pin, pin, pin_seq, outcome, run.journal.events(), || {})
        .map_err(|message| GatewayError(message.into()));
    let bound = run.infra("repair confirmation", bound)?;
    let Some(bound) = bound else { return Ok(false) };
    let effect = rr_final_effect(
        pin,
        run.args.rounds,
        false,
        Some(RrFinalReview::Confirmation(bound)),
        Some(RrFinalVerification { pin, kind }),
    )
    .map_err(|message| GatewayError(message.into()));
    let effect = run.infra("repair approval", effect)?;
    if !matches!(
        effect,
        RrFinalEffect::ApproveFull | RrFinalEffect::ApproveDeferred
    ) {
        return Ok(false);
    }
    let verification =
        super::super::check_loop::verification(&checked.checks, &run.verify_plan, run.args.wave);
    run.out
        .insert("verifiedBy".into(), verification["verifiedBy"].clone());
    run.out.insert("verification".into(), verification);
    run.out
        .insert("candidate".into(), committed.receipt.clone());
    let open: Vec<String> = saved.result["ledger"]
        .as_object()
        .into_iter()
        .flat_map(|ledger| ledger.values())
        .filter(|entry| entry["state"] == "open")
        .map(|entry| {
            super::super::finding_text(
                &entry["finding"],
                super::super::severity(entry["finding"]["severity"].as_str().unwrap_or("")),
            )
        })
        .collect();
    let scrubber = Scrubber::new(&run.cfg);
    let scrubber = run.infra("repair findings", scrubber)?;
    let places = run.private_places();
    let mut open = json!(open);
    scrubber.value(&mut open, &places);
    run.out.insert("openFindings".into(), open);
    if run.args.isolated
        && run
            .out
            .get("branchAdmission")
            .is_none_or(|pin| pin["mode"] != "grouped")
    {
        let binding = super::super::launch::tests_first_lifecycle::binding(&run.journal);
        if run.infra("application", binding)?.is_some() {
            run.out.insert("application".into(), json!({"status": "pending", "message": "This tests-first candidate requires a receipt-aware package landing command."}));
        } else {
            run.out.insert(
                "application".into(),
                json!({"status": "pending", "command": format!("zodchi flow apply {}", run.id)}),
            );
        }
    }
    run.out.insert("verdict".into(), json!("approved"));
    run.out.insert("approved".into(), json!(true));
    run.claim_status = "done";
    Ok(true)
}

fn require_repair_checks(run: &mut Run, checked: &RrChecked) -> Step<()> {
    if checked.checks["ok"] != true
        || checked.checks["evidence"]
            .as_array()
            .is_none_or(|rows| rows.is_empty() || rows.iter().any(|row| row["exitCode"] != 0))
    {
        run.keep_claim = true;
        run.out.insert("verdict".into(), json!("blocked"));
        run.out.insert("stoppedAt".into(), json!("repair checks"));
        run.out.insert(
            "next".into(),
            json!("The repaired candidate needs successful check evidence before publication."),
        );
        return Err(super::super::Halt);
    }
    Ok(())
}

/// Apply an admitted reviewer plan, then check and publish exactly its postimage.
pub(super) fn apply_reviewer_repair(
    run: &mut Run,
    round: u32,
    parent: &str,
    tree: &str,
    review: &RrReviewReceipt,
    plan: &RepairPlan,
    claimed: &BTreeMap<String, bool>,
) -> Step<(RrChecked, RrCommitted)> {
    let binding = require_review_tree(&run.journal, review, tree);
    if binding.is_err() {
        run.keep_claim = true;
    }
    run.infra("repair review binding", binding)?;
    let recorded = record_repair_decision(&mut run.journal, round, review, plan);
    if recorded.is_err() {
        run.keep_claim = true;
    }
    let (step, seq) = run.infra("repair decision", recorded)?;
    let repo_norm = run.args.repo_norm.clone();
    let input = RrInput {
        parent,
        tree,
        repo_norm: &repo_norm,
        claimed,
        source_step: &step,
        source_seq: seq,
    };
    let receipt = run.rr_apply(round, &input, plan)?;
    let after = if let Some(tree) = receipt["postimageTree"].as_str() {
        Ok(tree.to_string())
    } else {
        // Older receipts did not save this tree. A check binding, if present,
        // identifies the original postimage even after a later fix changed the checkout.
        let bindings: Vec<_> = run
            .journal
            .events()
            .iter()
            .filter(|row| {
                row["kind"] == "rr check bound" && row["step"] == format!("rr checks {round}")
            })
            .collect();
        match bindings.as_slice() {
            [row] if row["digest"] == super::super::sha256_hex(row["binding"].to_string()) => row
                ["binding"]["tree"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| GatewayError("Invalid saved repair check tree.".into())),
            [] => {
                let paths: Vec<String> =
                    plan.writes.iter().map(|write| write.path.clone()).collect();
                super::super::review_repair_checks::rr_candidate_tree(
                    &run.git,
                    parent,
                    tree,
                    &paths,
                    &[],
                    &run.journal.file("tmp"),
                )
            }
            _ => Err(GatewayError("Ambiguous saved repair check binding.".into())),
        }
    };
    let after = match after {
        Ok(tree) => tree,
        Err(error) => {
            run.keep_claim = true;
            return run.infra("repair postimage", Err(error));
        }
    };
    let applied = rr_reviewer_applied(&run.git, &run.journal, round, &input, &after);
    if applied.is_err() {
        run.keep_claim = true;
    }
    let applied = run.infra("repair postimage", applied)?;
    let checked = run.rr_checked(&applied)?;
    require_repair_checks(run, &checked)?;
    let committed = run.rr_commit(round, &checked)?;
    Ok((checked, committed))
}

/// Run a fallback only after its caller has validated the owner-authorized source.
pub(super) fn apply_writer_fallback(
    run: &mut Run,
    round: u32,
    input: RrInput<'_>,
    source: &RrReceiptId,
    template: &str,
    vars: Vec<(&str, String)>,
    attachments: Vec<(String, Vec<u8>)>,
) -> Step<(RrChecked, RrCommitted, String)> {
    let writer_input = RrInput {
        parent: input.parent,
        tree: input.tree,
        repo_norm: input.repo_norm,
        claimed: input.claimed,
        source_step: input.source_step,
        source_seq: input.source_seq,
    };
    let outcome = run.rr_writer_turn(
        RrWriterSource::Fallback {
            round,
            input: writer_input,
            source,
        },
        template,
        vars,
        attachments,
    )?;
    if let RrWriterOutcome::Answer { patch, .. } = &outcome {
        if patch.status != "done" {
            return run.stop_blocked(&format!("rr writer fallback {round}"), round, patch);
        }
    }
    let applied = run.rr_apply_fallback(round, input, source, &outcome)?;
    let source_rows: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "done"
                && row["step"] == applied.episode.source_step
                && row["seq"] == applied.episode.source_seq
        })
        .collect();
    let summary = match source_rows.as_slice() {
        [row] => row["result"]["summary"]
            .as_str()
            .filter(|summary| !summary.trim().is_empty())
            .map(str::to_string),
        _ => None,
    }
    .ok_or_else(|| GatewayError("Missing bound writer summary.".into()));
    if summary.is_err() {
        run.keep_claim = true;
    }
    let summary = run.infra("repair fallback summary", summary)?;
    let checked = run.rr_checked(&applied)?;
    require_repair_checks(run, &checked)?;
    let committed = run.rr_commit(round, &checked)?;
    Ok((checked, committed, summary))
}

/// Record the admitted plan once, bound to the durable review answer that produced it.
pub(super) fn record_repair_decision(
    journal: &mut Journal,
    round: u32,
    review: &RrReviewReceipt,
    plan: &RepairPlan,
) -> Result<(String, u64)> {
    let digest = rr_plan_digest(plan);
    let source = journal
        .events()
        .iter()
        .filter(|row| {
            row["seq"].as_u64() == Some(review.seq)
                && row["kind"] == "rr review answer"
                && row["round"] == round
                && row["pinSeq"] == review.pin_seq
                && row["key"] == review.key
                && row["requestDigest"] == review.request_digest
                && row["answerDigest"] == review.answer_digest
                && row["result"] == review.answer
        })
        .count();
    if source != 1 {
        return Err(GatewayError(
            "Repair decision has no matching review receipt.".into(),
        ));
    }
    let pins: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| {
            row["seq"].as_u64() == Some(review.pin_seq)
                && row["kind"] == "rr review pin"
                && row["round"] == round
                && row["input"]["key"] == review.key
                && row["input"]["requestDigest"] == review.request_digest
        })
        .collect();
    if pins.len() != 1 || review.pin_seq >= review.seq {
        return Err(GatewayError(
            "Repair decision has no matching review pin.".into(),
        ));
    }
    let pin = pins[0];
    let cycle = pin["input"]["gapCycle"]
        .as_u64()
        .ok_or_else(|| GatewayError("Invalid repair decision review cycle.".into()))?;
    let pin_digest = super::super::sha256_hex(pin["input"].to_string());
    let step = format!("rr decision {round}.{cycle}");
    let rows: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| row["step"] == step)
        .collect();
    if let Some(row) = rows.first() {
        if rows.len() != 1
            || row["kind"] != "done"
            || row["round"] != round
            || row["attempt"] != 1
            || row["result"]["reviewSeq"] != review.seq
            || row["result"]["reviewPinSeq"] != review.pin_seq
            || row["result"]["reviewPinDigest"] != pin_digest
            || row["result"]["answerDigest"] != review.answer_digest
            || row["result"]["planDigest"] != digest
        {
            return Err(GatewayError(
                "Repair decision conflicts with its saved receipt.".into(),
            ));
        }
        let seq = row["seq"]
            .as_u64()
            .filter(|seq| *seq > review.seq)
            .ok_or_else(|| GatewayError("Invalid repair decision ordering.".into()))?;
        return Ok((step, seq));
    }
    journal.append(
        json!({"kind": "done", "step": step, "round": round, "attempt": 1,
        "result": {"reviewSeq": review.seq, "reviewPinSeq": review.pin_seq, "reviewPinDigest": pin_digest,
            "answerDigest": review.answer_digest, "planDigest": digest}}),
    )?;
    let seq = journal
        .last_event()
        .and_then(|row| row["seq"].as_u64())
        .ok_or_else(|| GatewayError("Missing repair decision receipt.".into()))?;
    Ok((step, seq))
}

pub(super) fn record_fallback_decision(
    journal: &mut Journal,
    round: u32,
    tree: &str,
    review: &RrReviewReceipt,
    reason: &super::super::review_rounds::review_repair_plan::FallbackReason,
) -> Result<(String, RrReceiptId)> {
    require_review_tree(journal, review, tree)?;
    let source = journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "rr review answer"
                && row["seq"] == review.seq
                && row["pinSeq"] == review.pin_seq
                && row["result"] == review.answer
                && row["answerDigest"] == review.answer_digest
                && row["round"] == round
        })
        .count();
    if source != 1 {
        return Err(GatewayError("Missing fallback review receipt.".into()));
    }
    let step = format!("rr fallback decision {round}");
    let result = json!({"choice": "writer fallback", "reason": format!("{reason:?}"),
        "reviewSeq": review.seq, "reviewPinSeq": review.pin_seq,
        "answerDigest": review.answer_digest, "tree": tree});
    let rows: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| row["step"] == step)
        .collect();
    let seq = if let Some(row) = rows.first() {
        if rows.len() != 1
            || row["kind"] != "done"
            || row["round"] != round
            || row["attempt"] != 1
            || row["result"] != result
        {
            return Err(GatewayError(
                "Fallback decision differs from saved evidence.".into(),
            ));
        }
        row["seq"]
            .as_u64()
            .filter(|seq| *seq > review.seq)
            .ok_or_else(|| GatewayError("Invalid fallback decision ordering.".into()))?
    } else {
        journal.append(
            json!({"kind": "done", "step": step, "round": round, "attempt": 1, "result": result}),
        )?;
        journal
            .last_event()
            .and_then(|row| row["seq"].as_u64())
            .ok_or_else(|| GatewayError("Missing fallback decision.".into()))?
    };
    Ok((
        step,
        RrReceiptId {
            seq,
            digest: super::super::sha256_hex(result.to_string()),
        },
    ))
}
