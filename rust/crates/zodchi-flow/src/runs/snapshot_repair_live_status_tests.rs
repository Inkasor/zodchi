use super::super::status_view::{observe, short_status_at};
use super::*;
use zodchi_flow_code_package::status_fixtures::{StatusFixture, ID};
use zodchi_flow_code_package::{
    checked_repair_answer, checked_repair_answer_observed, RecordedRepairAnswer,
};

fn assert_ready_on_all_surfaces(readiness: RepairReadiness) {
    let mut long = json!({
        "runId": "repair-live",
        "status": "waiting",
        "step": "repair step",
        "question": "Old question",
        "next": "Old instruction",
        "answerForm": {"command": "old reply command"},
        "lastResult": {"status": "waiting", "next": "Old worker instruction"},
        "projectLevel": "working"
    });
    project_repair_readiness(&mut long, RepairStatusSurface::Long, readiness);
    assert_eq!(
        long,
        json!({
            "runId": "repair-live",
            "status": "ready",
            "step": "repair step",
            "projectLevel": "working"
        })
    );

    let mut list = json!({
        "runId": "repair-live",
        "status": "waiting",
        "step": "repair step",
        "waiting": "decision",
        "question": "Old question",
        "next": "Old instruction",
        "label": "fixture"
    });
    project_repair_readiness(&mut list, RepairStatusSurface::List, readiness);
    assert_eq!(
        list,
        json!({
            "runId": "repair-live",
            "status": "ready",
            "step": "repair step",
            "waiting": null,
            "label": "fixture"
        })
    );

    let mut short = json!({
        "runId": "repair-live",
        "state": "waiting",
        "stage": "repair step",
        "questions": [{"question": "Old question"}],
        "seq": 17
    });
    project_repair_readiness(&mut short, RepairStatusSurface::Short, readiness);
    assert_eq!(
        short,
        json!({
            "runId": "repair-live",
            "state": "ready",
            "stage": "repair step",
            "seq": 17
        })
    );
}

#[test]
fn checked_fix_grant_projects_ready_without_old_guidance() {
    assert_ready_on_all_surfaces(RepairReadiness::BoundFixGrant);
}

#[test]
fn checked_scope_answer_projects_ready_without_old_guidance() {
    assert_ready_on_all_surfaces(RepairReadiness::BoundScopeAnswer);
}

#[test]
fn no_bound_answer_preserves_a_current_journal_question() {
    let records = [json!({
        "kind": "waiting",
        "step": "repair step",
        "reason": "rr writer scope",
        "scope": ["fixture.txt"],
        "question": "Approve the proposed path."
    })];
    let snapshot = StageSnapshot {
        records: &records,
        result: None,
        worker: None,
        live: false,
        view: StageView::Snapshot,
    };
    let mut row = empty_row("repair-live");
    identify(
        "repair-live",
        &json!({"workflow": "code-package"}),
        &mut row,
    )
    .unwrap();
    assert!(!read_state("repair-live", snapshot, true, &mut row).unwrap());
    assert_eq!(row["status"], "waiting");
    assert_eq!(row["waiting"], "decision");
    assert_eq!(row["question"], "Approve the proposed path.");

    let before = row.clone();
    project_repair_readiness(
        &mut row,
        RepairStatusSurface::List,
        RepairReadiness::Unchanged,
    );
    assert_eq!(row, before);
}

#[test]
fn discarding_a_stale_long_receipt_keeps_only_current_event_guidance() {
    let current = json!({
        "kind": "waiting",
        "step": "repair step",
        "question": "Current journal question"
    });
    let mut status = json!({
        "runId": "repair-live",
        "event": "waiting",
        "status": "waiting",
        "step": "repair step",
        "lastResult": {"status": "waiting", "next": "Old worker instruction"},
        "question": "Old worker question",
        "next": "Old worker instruction"
    });

    prune_stale_long_receipt(&mut status, &current);

    assert_eq!(
        status,
        json!({
            "runId": "repair-live",
            "event": "waiting",
            "status": "waiting",
            "step": "repair step",
            "question": "Current journal question"
        })
    );
}

fn waiting_report(current: &Value) -> Value {
    json!({
        "runId": ID,
        "event": current["kind"],
        "status": "waiting",
        "step": current["step"],
        "projectLevel": "working",
        "question": "Old worker question",
        "next": "Old worker instruction",
        "lastResult": {"status": "waiting", "next": "Old worker instruction"}
    })
}

fn assert_recorded_answer_is_ready(f: &StatusFixture) {
    let events_path = f.journal.file("events.jsonl");
    let before = fs::read(&events_path).unwrap();

    let observation = observe(&f.home, ID, false, true, true);
    let list = observation.row;
    assert_eq!(list["status"], "ready", "{list}");
    assert_eq!(list["runId"], ID);
    assert_eq!(list["step"], f.waiting["step"]);
    assert_eq!(list["label"], "fixture");
    assert_eq!(list.get("waiting"), Some(&Value::Null));
    for field in ["question", "next"] {
        assert!(list.get(field).is_none(), "{field}: {list}");
    }

    let short = short_status_at(&f.home, ID, false).unwrap();
    let current = &short.result["run"];
    assert_eq!(short.code, 0);
    assert_eq!(current["runId"], ID);
    assert_eq!(current["state"], "ready", "{current}");
    assert!(current.get("questions").is_none(), "{current}");
    assert_eq!(observation.line, Some(control::run_line(current)));

    let mut long = waiting_report(&f.waiting);
    long["answerForm"] = json!({"command": "old reply command"});
    reconcile_long_status(&f.journal, &mut long).unwrap();
    assert_eq!(long["status"], "ready", "{long}");
    assert_eq!(long["runId"], ID);
    assert_eq!(long["step"], f.waiting["step"]);
    assert_eq!(long["projectLevel"], "working");
    for field in ["lastResult", "answerForm", "question", "next"] {
        assert!(long.get(field).is_none(), "{field}: {long}");
    }

    assert_eq!(fs::read(events_path).unwrap(), before);
    assert!(!f.journal.file("worker-result.json").try_exists().unwrap());
}

#[test]
fn recorded_fix_grant_updates_the_status_readers() {
    let mut f = StatusFixture::fix();
    let before = observe(&f.home, ID, false, true, false).row;
    assert_eq!(before["status"], "waiting", "{before}");
    assert_eq!(before["question"], f.waiting["question"]);
    f.journal.append(f.receipt.clone()).unwrap();
    f.journal
        .append(json!({"kind": "remarks attached", "remarkIds": []}))
        .unwrap();

    assert_recorded_answer_is_ready(&f);
}

#[test]
fn recorded_scope_approval_updates_the_status_readers() {
    let mut f = StatusFixture::scope();
    let before = observe(&f.home, ID, false, true, false).row;
    assert_eq!(before["status"], "waiting", "{before}");
    assert_eq!(before["waiting"], "decision");
    f.journal.append(f.receipt.clone()).unwrap();

    assert_recorded_answer_is_ready(&f);
}

#[test]
fn matching_wait_references_do_not_authorize_an_invalid_answer() {
    for (mut f, field, wrong) in [
        (StatusFixture::fix(), "turns", json!(4)),
        (StatusFixture::scope(), "files", json!(["legacy.txt"])),
    ] {
        let mut receipt = f.receipt.clone();
        receipt[field] = wrong;
        f.journal.append(receipt).unwrap();
        let records = f.journal.events();
        assert_eq!(
            checked_repair_answer(records, last_state_event(records)),
            None
        );

        let list = observe(&f.home, ID, false, true, false).row;
        assert_ne!(list["status"], "ready", "{list}");
        assert!(list.get("error").is_none(), "{list}");
        let short = short_status_at(&f.home, ID, false).unwrap();
        assert_ne!(
            short.result["run"]["state"],
            "ready",
            "{short_result}",
            short_result = short.result
        );
        let mut long = waiting_report(&f.waiting);
        reconcile_long_status(&f.journal, &mut long).unwrap();
        assert_ne!(long["status"], "ready", "{long}");
    }
}

#[test]
fn a_later_wait_keeps_its_own_question_after_a_real_approval() {
    let mut f = StatusFixture::scope();
    f.journal.append(f.receipt.clone()).unwrap();
    let later = json!({
        "kind": "waiting",
        "step": "write",
        "reason": "writer question",
        "question": "Which path?"
    });
    f.journal.append(later.clone()).unwrap();

    let list = observe(&f.home, ID, false, true, false).row;
    assert_eq!(list["status"], "waiting", "{list}");
    assert_eq!(list["step"], "write");
    assert_eq!(list["question"], "Which path?");
    let short = short_status_at(&f.home, ID, false).unwrap();
    assert_eq!(short.result["run"]["state"], "waiting");

    let mut long = waiting_report(&later);
    reconcile_long_status(&f.journal, &mut long).unwrap();
    assert_eq!(long["status"], "waiting", "{long}");
    assert_eq!(long["question"], "Which path?");
    assert!(long.get("lastResult").is_none(), "{long}");
    assert!(long.get("next").is_none(), "{long}");
}

fn measured_answer(
    records: &[Value],
    expected: RecordedRepairAnswer,
    proof_operation: usize,
) -> [usize; 3] {
    let rows = records.len();
    let mut counts = [0; 3];
    let actual = checked_repair_answer_observed(records, last_state_event(records), |operation| {
        let (index, visits_per_row) = match operation {
            "candidate" => (0, 6),
            "fix proof" => (1, 24),
            "scope proof" => (2, 24),
            _ => panic!("unknown operation {operation}: rows={rows}"),
        };
        counts[index] += 1;
        let actual = counts[index];
        let budget = visits_per_row * rows;
        assert!(
            actual <= budget,
            "{operation}: rows={rows} actual={actual} budget={budget}"
        );
    });
    assert_eq!(actual, Some(expected));
    assert!(counts[0] > 0, "candidate operation was not measured");
    assert!(
        counts[proof_operation] > 0,
        "proof operation was not measured"
    );
    counts
}

fn append_row(records: &mut Vec<Value>, mut row: Value) {
    row["seq"] = json!(records.len() + 1);
    records.push(row);
}

fn scope_history(f: &StatusFixture, answers: usize) -> Vec<Value> {
    let pending = f.journal.events();
    let mut records = pending[..pending.len() - 1].to_vec();
    for i in 0..answers {
        let mut wait = f.waiting.clone();
        let mut answer = f.receipt.clone();
        let paths = json!([format!("extra-{i}.txt")]);
        wait["scope"] = paths.clone();
        answer["files"] = paths;
        answer["waitingSeq"] = json!(records.len() + 1);
        append_row(&mut records, wait);
        append_row(&mut records, answer);
    }
    records
}

fn assert_broken_binding_is_not_an_answer(records: &mut [Value], kind: &str) {
    let binding = records.iter_mut().find(|row| row["kind"] == kind).unwrap();
    binding["digest"] = Value::Null;
    assert_eq!(
        checked_repair_answer(records, last_state_event(records)),
        None
    );
}

#[test]
fn repair_answer_proof_has_a_per_operation_budget() {
    let fix = StatusFixture::fix();
    let mut records = fix.journal.events().to_vec();
    append_row(&mut records, fix.receipt.clone());
    for _ in 0..128 {
        append_row(
            &mut records,
            json!({"kind": "remarks attached", "remarkIds": []}),
        );
    }
    measured_answer(&records, RecordedRepairAnswer::FixGrant, 1);
    assert_broken_binding_is_not_an_answer(&mut records, "rr check bound");

    let scope = StatusFixture::scope();
    let small = scope_history(&scope, 16);
    let mut large = scope_history(&scope, 32);
    let small_counts = measured_answer(&small, RecordedRepairAnswer::ScopeApproval, 2);
    let large_counts = measured_answer(&large, RecordedRepairAnswer::ScopeApproval, 2);
    for (index, operation) in ["candidate", "fix proof", "scope proof"]
        .into_iter()
        .enumerate()
    {
        let actual = large_counts[index];
        let budget = 3 * small_counts[index];
        assert!(
            actual <= budget,
            "{operation}: rows={} actual={actual} budget={budget}; smaller rows={} actual={}",
            large.len(),
            small.len(),
            small_counts[index]
        );
    }
    assert_broken_binding_is_not_an_answer(&mut large, "rr writer bound");
}
