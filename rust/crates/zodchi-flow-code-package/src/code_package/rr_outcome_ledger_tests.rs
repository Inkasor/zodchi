use serde_json::{json, Value};

use crate::code_package::review_repair_commit::review_repair_confirm::exec::tests::{
    answer, baseline, defects, digest, Fixture, Script, ROUND, RUN, STEP,
};

use super::{finish_confirmation, RrOutcome, RrOutcomeStatus};

const OUTCOME_STEP: &str = "rr outcome 2";

fn saved(status: RrOutcomeStatus) -> RrOutcome {
    let RrOutcomeStatus::Saved(outcome) = status else {
        panic!("expected a durable outcome");
    };
    outcome
}

fn refused(status: RrOutcomeStatus, text: &str) {
    let RrOutcomeStatus::Unconfirmed(reason) = status else {
        panic!("expected an unconfirmed stop: {text}");
    };
    assert_eq!(reason.message(), text);
}

fn add_prior_entries(ledger: &mut Value) {
    ledger["F2"] = json!({
        "kind": "must_fix", "state": "open",
        "finding": {"id": "F2", "problem": "Outside the named scope."},
        "history": [{"round": 1, "state": "open", "evidence": null}]
    });
    ledger["N1"] = json!({
        "kind": "follow_up", "state": "open",
        "finding": {"id": "N1", "problem": "Handoff only."},
        "history": [{"round": 1, "state": "open", "evidence": null}]
    });
    ledger["F0"] = json!({
        "kind": "must_fix", "state": "resolved",
        "finding": {"id": "F0", "problem": "Resolved earlier."},
        "history": [{"round": 1, "state": "resolved", "evidence": "Earlier evidence."}]
    });
}

#[test]
fn scoped_confirmation_closes_only_named_obligations_and_replays_one_atomic_snapshot() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    let mut prior = baseline();
    add_prior_entries(&mut prior);
    let mut script = Script::new(&fixture, &mut journal, answer());
    let outcome =
        saved(finish_confirmation(&mut script, RUN, ROUND, &prior, Some(&defects())).unwrap());
    let rows = script.journal.events();
    assert_eq!(rows.len(), 7);
    let raw = &rows[5];
    let row = &rows[6];
    assert_eq!(row["kind"], "done");
    assert_eq!(row["step"], OUTCOME_STEP);
    assert_eq!(row["seq"], outcome.seq);
    assert_eq!(row["pinSeq"], rows[3]["seq"]);
    assert_eq!(row["rawSeq"], raw["seq"]);
    assert_eq!(row["key"], raw["key"]);
    assert_eq!(row["requestDigest"], rows[4]["digest"]);
    assert_eq!(row["answerDigest"], digest(&answer()));
    assert_eq!(row["ledgerDigest"], digest(&prior));
    assert_eq!(row["resultDigest"], digest(&row["result"]));
    assert_eq!(row["result"], outcome.result);
    assert_eq!(outcome.result["modelVerdict"], "confirmed");
    assert_eq!(outcome.result["assessment"], "changes_requested");
    assert!(outcome.result.get("approved").is_none());
    let ledger = &outcome.result["ledger"];
    assert_eq!(ledger["F1"]["state"], "resolved");
    assert_eq!(
        ledger["F1"]["history"],
        json!([{"round": ROUND, "state": "resolved", "evidence": "Checked the boundary."}])
    );
    for id in ["F0", "F2", "N1"] {
        assert_eq!(ledger[id], prior[id], "{id}");
    }
    let before = rows.to_vec();
    let replay = saved(finish_confirmation(&mut script, RUN, ROUND, &prior, None).unwrap());
    assert_eq!(replay.seq, outcome.seq);
    assert_eq!(replay.result, outcome.result);
    assert_eq!(script.journal.events(), before.as_slice());

    let mut truncated = prior.clone();
    truncated.as_object_mut().unwrap().remove("F2");
    refused(
        finish_confirmation(&mut script, RUN, ROUND, &truncated, None).unwrap(),
        "Repair confirmation does not match the input ledger.",
    );
    assert_eq!(script.journal.events(), before.as_slice());
}

#[test]
fn anchored_new_obligations_survive_and_the_only_positive_assessment_is_confirmation() {
    for new_finding in [false, true] {
        let fixture = Fixture::new();
        let mut journal = fixture.journal();
        let _lock = journal.lock().unwrap();
        let mut response = answer();
        let finding = json!({
            "id": "F3", "hunkId": "H1", "problem": "New regression",
            "consequence": "Incorrect result", "fix": "Preserve the invariant"
        });
        if new_finding {
            response["verdict"] = json!("changes_requested");
            response["newMustFix"] = json!([finding]);
            response["unaccountedHunks"] =
                json!([{"hunkId": "H1", "evidence": "The hunk introduces the regression."}]);
        }
        let mut script = Script::new(&fixture, &mut journal, response);
        let outcome = saved(
            finish_confirmation(&mut script, RUN, ROUND, &baseline(), Some(&defects())).unwrap(),
        );
        assert_eq!(outcome.result["ledger"]["F1"]["state"], "resolved");
        assert!(outcome.result.get("approved").is_none());
        if new_finding {
            assert_eq!(outcome.result["assessment"], "changes_requested");
            let entry = &outcome.result["ledger"]["F3"];
            assert_eq!(entry["kind"], "must_fix");
            assert_eq!(entry["state"], "open");
            assert_eq!(entry["finding"], finding);
        } else {
            assert_eq!(outcome.result["assessment"], "confirmed");
        }
    }
}

#[test]
fn invalid_raw_answers_are_preserved_but_cannot_change_the_ledger() {
    for case in [
        "missing",
        "partial and out of diff",
        "contradiction",
        "reused id",
    ] {
        let fixture = Fixture::new();
        let mut journal = fixture.journal();
        let _lock = journal.lock().unwrap();
        let mut response = answer();
        let mut ledger = baseline();
        add_prior_entries(&mut ledger);
        match case {
            "missing" => response["dispositions"] = json!([]),
            "contradiction" => response["dispositions"][0]["state"] = json!("unresolved"),
            _ => {
                let (id, hunk) = if case == "reused id" {
                    ("N1", "H1")
                } else {
                    ("F3", "H99")
                };
                response["verdict"] = json!("changes_requested");
                response["newMustFix"] = json!([{
                    "id": id, "hunkId": hunk, "problem": "Regression",
                    "consequence": "Incorrect result", "fix": "Preserve the invariant"
                }]);
            }
        }
        let mut script = Script::new(&fixture, &mut journal, response.clone());
        let outcome =
            saved(finish_confirmation(&mut script, RUN, ROUND, &ledger, Some(&defects())).unwrap());
        assert_eq!(outcome.result["assessment"], "unconfirmed", "{case}");
        assert_eq!(
            outcome.result["message"],
            "Invalid repair confirmation answer."
        );
        assert!(outcome.result["modelVerdict"].is_null());
        assert_eq!(outcome.result["ledger"], ledger, "{case}");
        assert_eq!(
            script.journal.last("done", STEP, 1).unwrap()["result"],
            response
        );
        let rows = script.journal.events().to_vec();
        let replay = saved(finish_confirmation(&mut script, RUN, ROUND, &ledger, None).unwrap());
        assert_eq!(replay.seq, outcome.seq);
        assert_eq!(replay.result, outcome.result);
        assert_eq!(script.journal.events(), rows.as_slice());
    }
}

#[test]
fn a_missing_raw_answer_or_an_orphan_outcome_cannot_assess_or_start_a_job() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    let mut script = Script::new(&fixture, &mut journal, answer());
    let before = script.journal.events().to_vec();
    refused(
        finish_confirmation(&mut script, RUN, ROUND, &baseline(), None).unwrap(),
        "Repair confirmation has no pin.",
    );
    assert_eq!(script.journal.events(), before.as_slice());
    script
        .journal
        .append(json!({
            "kind": "done", "step": OUTCOME_STEP, "round": ROUND, "attempt": 1,
            "result": {"assessment": "confirmed", "ledger": {}}
        }))
        .unwrap();
    let before = script.journal.events().to_vec();
    refused(
        finish_confirmation(&mut script, RUN, ROUND, &baseline(), Some(&defects())).unwrap(),
        "Repair outcome has no bound raw confirmation.",
    );
    assert_eq!(script.journal.events(), before.as_slice());
}

#[test]
fn an_extra_outcome_row_is_not_replayed_or_repaired() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    let ledger = baseline();
    let mut script = Script::new(&fixture, &mut journal, answer());
    saved(finish_confirmation(&mut script, RUN, ROUND, &ledger, Some(&defects())).unwrap());
    script
        .journal
        .append(json!({
            "kind": "done", "step": OUTCOME_STEP, "round": ROUND, "attempt": 1,
            "result": {"assessment": "confirmed", "ledger": {}}
        }))
        .unwrap();
    let before = script.journal.events().to_vec();
    refused(
        finish_confirmation(&mut script, RUN, ROUND, &ledger, None).unwrap(),
        "Invalid saved repair outcome.",
    );
    assert_eq!(script.journal.events(), before.as_slice());
}

#[test]
fn ledger_and_history_work_do_not_rescan_per_obligation() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    let mut prior = baseline();
    for n in 0..128 {
        let id = format!("N{n}");
        prior[&id] = json!({
            "kind": "follow_up", "state": "open",
            "finding": {"id": id, "problem": "Handoff only."}, "history": []
        });
        journal
            .append(json!({"kind": "fixture noise", "step": format!("other {n}")}))
            .unwrap();
    }
    let budget = journal.events().len() + 3;
    let mut script = Script::new(&fixture, &mut journal, answer());
    script.work_budget = Some(budget);
    let outcome =
        saved(finish_confirmation(&mut script, RUN, ROUND, &prior, Some(&defects())).unwrap());
    assert_eq!(outcome.result["assessment"], "confirmed");
    assert_eq!(outcome.result["ledger"].as_object().unwrap().len(), 129);
    assert_eq!(outcome.result["ledger"]["N127"], prior["N127"]);
}
