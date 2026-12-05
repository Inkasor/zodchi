use super::review_repair_plan::{
    decide, BlockReason, Decision, FallbackReason, PathFact, RepairOffer, ReviewVerdict,
    SizeVerdict,
};
use super::review_request::review_repair_request::{
    parse_confirmation, parse_repair_review, repair_confirmation_schema, repair_review_schema,
    ConfirmationScope, ConfirmationVerdict,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn repair_review() -> Value {
    json!({
        "verdict": "changes_requested",
        "summary": "Fix the important defect only",
        "findings": [
            {
                "id": "F1", "severity": "important", "location": "code.txt:1",
                "problem": "Wrong value", "consequence": "Wrong result",
                "fix": "Return the right value", "blocker": null
            },
            {
                "id": "F2", "severity": "nit", "location": "code.txt:2",
                "problem": "Unclear name", "consequence": "Harder to read",
                "fix": "Rename later", "blocker": null
            }
        ],
        "notVerified": ["Performance"],
        "gaps": [],
        "repair": {
            "kind": "proposed",
            "patch": {
                "status": "done", "summary": "Correct the value",
                "unverified": [], "questions": [],
                "changes": [{
                    "op": "modify", "path": "code.txt", "from": null,
                    "baseBlob": "pinned-blob", "content": "café\r\nnext\n", "edits": null
                }]
            },
            "fileFindings": [{"path": "code.txt", "mustFixIds": ["F1"]}]
        }
    })
}

fn claim_and_fact() -> (BTreeMap<String, bool>, BTreeMap<String, PathFact>) {
    (
        BTreeMap::from([("code.txt".into(), false)]),
        BTreeMap::from([(
            "code.txt".into(),
            PathFact::Regular {
                blob: "pinned-blob".into(),
                is_text: true,
            },
        )]),
    )
}

#[test]
fn repairing_answer_projects_only_must_fixes_and_preserves_patch_bytes() {
    let raw = repair_review();
    let review = parse_repair_review(&raw).unwrap();
    assert_eq!(review.answer(), &raw);
    let (claims, facts) = claim_and_fact();
    let input = review.admission("/repo", &claims, &facts, true, SizeVerdict::Fits);
    assert!(matches!(input.verdict, ReviewVerdict::ChangesRequested));
    assert!(input.screening_passed);
    assert!(!input.open_evidence_gap);
    assert!(matches!(input.size, SizeVerdict::Fits));
    assert_eq!(input.must_fix_ids, ["F1"]);
    assert!(matches!(&input.offer, RepairOffer::Proposed { .. }));

    let Decision::Admit(plan) = decide(input) else {
        panic!("expected an admitted repair");
    };
    assert_eq!(plan.summary, "Correct the value");
    assert_eq!(plan.writes.len(), 1);
    assert_eq!(plan.writes[0].before.as_deref(), Some("pinned-blob"));
    assert_eq!(
        plan.writes[0].content.as_slice(),
        "café\r\nnext\n".as_bytes()
    );
    assert_eq!(plan.writes[0].must_fix_ids, ["F1"]);
}

#[test]
fn projection_leaves_repair_policy_to_admission() {
    let raw = repair_review();
    let (claims, facts) = claim_and_fact();
    let review = parse_repair_review(&raw).unwrap();
    assert_eq!(
        decide(review.admission("/repo", &claims, &facts, false, SizeVerdict::TooLarge)),
        Decision::Block(BlockReason::ScreeningBlocked)
    );
    assert_eq!(
        decide(review.admission("/repo", &claims, &facts, true, SizeVerdict::TooLarge)),
        Decision::WriterFallback(FallbackReason::SizeLimit)
    );

    let mut raw = raw;
    raw["repair"]["fileFindings"][0]["mustFixIds"] = json!(["F2"]);
    let review = parse_repair_review(&raw).unwrap();
    assert_eq!(
        decide(review.admission("/repo", &claims, &facts, true, SizeVerdict::Fits)),
        Decision::WriterFallback(FallbackReason::UnknownMustFixId)
    );

    raw["verdict"] = json!("approved");
    let review = parse_repair_review(&raw).unwrap();
    assert_eq!(
        decide(review.admission("/repo", &claims, &facts, true, SizeVerdict::Fits)),
        Decision::Block(BlockReason::ContradictoryApproval)
    );
}

#[test]
fn omitted_and_unavailable_repairs_are_distinct_and_gaps_block() {
    let (claims, facts) = claim_and_fact();
    let mut raw = repair_review();
    raw["repair"] = Value::Null;
    let review = parse_repair_review(&raw).unwrap();
    assert!(matches!(
        review
            .admission("/repo", &claims, &facts, true, SizeVerdict::Fits)
            .offer,
        RepairOffer::NotSupplied
    ));

    raw["repair"] = json!({"kind": "cannot_supply", "patch": null, "fileFindings": []});
    let review = parse_repair_review(&raw).unwrap();
    assert!(matches!(
        review
            .admission("/repo", &claims, &facts, true, SizeVerdict::Fits)
            .offer,
        RepairOffer::CannotSupply
    ));

    raw["gaps"] = json!([{"id": "G1", "what": "Adapter trace", "why": "Show which path ran"}]);
    raw["findings"][0]["blocker"] = json!("G1");
    let review = parse_repair_review(&raw).unwrap();
    let input = review.admission("/repo", &claims, &facts, true, SizeVerdict::Fits);
    assert!(input.open_evidence_gap);
    assert_eq!(decide(input), Decision::Block(BlockReason::OpenEvidenceGap));
}

#[test]
fn repairing_answer_rejects_bad_shape_and_ambiguous_ids() {
    let good = repair_review();
    let mut bad = good.clone();
    bad.as_object_mut().unwrap().remove("repair");
    assert!(parse_repair_review(&bad).is_err());

    let mut bad = good.clone();
    bad["findings"][1]["id"] = json!("F1");
    assert!(parse_repair_review(&bad).is_err());

    let mut bad = good.clone();
    bad["findings"][0]["blocker"] = json!("G1");
    assert!(parse_repair_review(&bad).is_err());

    let mut bad = good.clone();
    bad["repair"]["kind"] = json!("cannot_supply");
    assert!(parse_repair_review(&bad).is_err());

    let mut bad = good.clone();
    bad["repair"]["patch"]["changes"][0]["mode"] = json!("100755");
    assert!(parse_repair_review(&bad).is_err());

    let mut bad = good;
    bad["repair"]["patch"]["changes"][0]["baseBlob"] = Value::Null;
    assert!(parse_repair_review(&bad).is_err());
}

fn confirmation() -> Value {
    json!({
        "verdict": "confirmed",
        "summary": "The checked diff resolves both defects",
        "dispositions": [
            {"id": "F1", "state": "resolved", "evidence": "Correct value in the checked diff"},
            {"id": "F2", "state": "resolved", "evidence": "Check covers the empty input"}
        ],
        "newMustFix": [],
        "unaccountedHunks": [],
        "siblingCases": [{"contextId": "S1", "evidence": "Caller passes an empty input"}]
    })
}

fn scope() -> ConfirmationScope<'static> {
    ConfirmationScope {
        outstanding_ids: &["F1", "F2"],
        known_finding_ids: &["F0", "F1", "F2"],
        hunk_ids: &["H1", "H2"],
        sibling_ids: &["S1"],
    }
}

#[test]
fn confirmation_projects_explicit_dispositions_and_scoped_new_defects() {
    let scope = scope();
    let mut raw = confirmation();
    let confirmed = parse_confirmation(&raw, &scope).unwrap();
    assert_eq!(confirmed.answer(), &raw);
    assert_eq!(confirmed.verdict, ConfirmationVerdict::Confirmed);
    assert_eq!(confirmed.resolved_ids, ["F1", "F2"]);
    assert!(confirmed.unresolved_ids.is_empty());

    raw["verdict"] = json!("changes_requested");
    raw["dispositions"][1]["state"] = json!("unresolved");
    raw["dispositions"][1]["evidence"] = json!("The old empty-input path still fails");
    raw["newMustFix"] = json!([{
        "id": "F3", "hunkId": "H2", "problem": "Dropped validation",
        "consequence": "Bad input is accepted", "fix": "Restore the validation"
    }]);
    raw["unaccountedHunks"] = json!([{"hunkId": "H2", "evidence": "Not part of the named repair"}]);
    let requested = parse_confirmation(&raw, &scope).unwrap();
    assert_eq!(requested.verdict, ConfirmationVerdict::ChangesRequested);
    assert_eq!(requested.resolved_ids, ["F1"]);
    assert_eq!(requested.unresolved_ids, ["F2"]);
    assert_eq!(requested.answer()["newMustFix"][0]["id"], "F3");

    raw["dispositions"][1]["state"] = json!("resolved");
    assert!(parse_confirmation(&raw, &scope).is_ok());
    raw["verdict"] = json!("confirmed");
    assert!(parse_confirmation(&raw, &scope).is_err());
}

#[test]
fn confirmation_rejects_missing_unknown_duplicate_and_contradictory_dispositions() {
    let good = confirmation();
    let scope = scope();
    let mut bad = good.clone();
    bad["dispositions"].as_array_mut().unwrap().pop();
    assert!(parse_confirmation(&bad, &scope).is_err());

    for (field, replacement) in [
        ("id", json!("F0")),
        ("id", json!("F1")),
        ("state", json!("unresolved")),
        ("evidence", json!(" \n")),
    ] {
        let mut bad = good.clone();
        bad["dispositions"][1][field] = replacement;
        assert!(parse_confirmation(&bad, &scope).is_err(), "{field}: {bad}");
    }

    for verdict in ["blocked", "changes_requested"] {
        let mut bad = good.clone();
        bad["verdict"] = json!(verdict);
        assert!(parse_confirmation(&bad, &scope).is_err());
    }

    let mut bad = good;
    bad["siblingCases"][0]["contextId"] = json!("S2");
    assert!(parse_confirmation(&bad, &scope).is_err());
}

#[test]
fn confirmation_rejects_out_of_diff_reused_and_untracked_blockers() {
    let scope = scope();
    let mut raw = confirmation();
    raw["verdict"] = json!("changes_requested");
    raw["newMustFix"] = json!([{
        "id": "F3", "hunkId": "H9", "problem": "Bad value",
        "consequence": "Wrong result", "fix": "Preserve the value"
    }]);
    assert!(parse_confirmation(&raw, &scope).is_err());

    raw["newMustFix"][0]["hunkId"] = json!("H1");
    raw["newMustFix"][0]["id"] = json!("F0");
    assert!(parse_confirmation(&raw, &scope).is_err());

    raw["newMustFix"][0]["id"] = json!("F3");
    assert!(parse_confirmation(&raw, &scope).is_ok());
    raw["unaccountedHunks"] = json!([{"hunkId": "H2", "evidence": "Unrelated rewrite"}]);
    assert!(parse_confirmation(&raw, &scope).is_err());
}

#[test]
fn schema_roots_publish_the_frozen_fields() {
    for (schema, fields, verdicts) in [
        (
            repair_review_schema(),
            &[
                "verdict",
                "summary",
                "findings",
                "notVerified",
                "gaps",
                "repair",
            ][..],
            json!(["approved", "changes_requested", "blocked"]),
        ),
        (
            repair_confirmation_schema(),
            &[
                "verdict",
                "summary",
                "dispositions",
                "newMustFix",
                "unaccountedHunks",
                "siblingCases",
            ][..],
            json!(["confirmed", "changes_requested"]),
        ),
    ] {
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["verdict"]["enum"], verdicts);
        let required = schema["required"].as_array().unwrap();
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(required.len(), fields.len());
        assert_eq!(properties.len(), fields.len());
        for field in fields {
            assert!(required.contains(&json!(field)));
            assert!(properties.contains_key(*field));
        }
    }
}
