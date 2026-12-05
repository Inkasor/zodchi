use super::{journal, record_manual_rerun, Journal, VERSION, WORKFLOW};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};

struct TempHome(PathBuf);

impl Drop for TempHome {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn with_journal(flag: Option<Value>, test: impl FnOnce(&mut Journal, &Value)) {
    let id = journal::new_run_id();
    let home = TempHome(std::env::temp_dir().join(format!("zodchi-rr-rerun-{id}")));
    fs::create_dir(&home.0).unwrap();
    let mut run = json!({
        "runId": id,
        "workflow": WORKFLOW,
        "version": VERSION,
        "repo": home.0,
        "inputs": { "args": { "label": "rerun-fixture", "repo": home.0 } },
    });
    if let Some(flag) = flag {
        run["inputs"]["args"]["reviewRepair"] = flag;
    }
    let mut journal = Journal::create(&home.0, &id, &run).unwrap();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    test(&mut journal, &run);
}

fn stop(journal: &mut Journal, step: &str) {
    journal
        .append(json!({
            "kind": "stop", "step": step, "round": 1, "attempt": 1,
            "stoppedAt": format!("infrastructure at {step}"),
        }))
        .unwrap();
}

fn assert_refused(journal: &mut Journal, run: &Value, step: &str, expected: &str) {
    let path = journal.file("events.jsonl");
    let before = fs::read(&path).unwrap();
    let rows = journal.events().len();
    let attempt = journal.attempt(step);

    let error = record_manual_rerun(journal, run, step).unwrap_err();

    assert_eq!(error.0, expected);
    assert_eq!(journal.events().len(), rows);
    assert_eq!(journal.attempt(step), attempt);
    assert_eq!(fs::read(path).unwrap(), before);
}

const REPAIR_REFUSAL: &str =
    "--rerun is not supported for reviewer-repair runs. Resume without --rerun to reconcile the saved state, or close the run.";

#[test]
fn legacy_rerun_preserves_the_record_and_advances_the_attempt() {
    for flag in [None, Some(json!(false)), Some(Value::Null)] {
        with_journal(flag, |journal, run| {
            let step = "review 1";
            stop(journal, step);
            let rows = journal.events().len();
            let attempt = journal.attempt(step);

            record_manual_rerun(journal, run, step).unwrap();

            assert_eq!(journal.events().len(), rows + 1);
            assert_eq!(journal.attempt(step), attempt + 1);
            let mut saved = journal.last_event().unwrap().clone();
            let body = saved.as_object_mut().unwrap();
            body.remove("seq");
            body.remove("at");
            assert_eq!(saved, json!({ "kind": "rerun", "step": step }));
        });
    }
}

#[test]
fn legacy_rerun_requires_the_exact_raw_tail_stop() {
    with_journal(None, |journal, run| {
        stop(journal, "review 1");
        assert_refused(
            journal,
            run,
            "checks 1",
            "--rerun names the step the run stopped at (review 1); \"checks 1\" is not it.",
        );

        journal
            .append(json!({
                "kind": "waiting", "step": "review 1", "round": 1, "attempt": 1,
                "question": "What evidence should the reviewer use?",
            }))
            .unwrap();
        assert_refused(
            journal,
            run,
            "review 1",
            "--rerun names the step the run stopped at (review 1); \"review 1\" is not it.",
        );
    });
}

#[test]
fn a_saved_legacy_expert_intent_keeps_its_existing_refusal() {
    with_journal(None, |journal, run| {
        journal
            .append(json!({
                "kind": "rerun", "step": "stop rule: 1 review rounds without approval",
                "round": 1, "answerType": "review round limit", "ownerAnswer": "expert",
            }))
            .unwrap();
        let answer_seq = journal.last_event().unwrap()["seq"].as_u64().unwrap();
        journal
            .append(json!({
                "kind": "intent", "step": "expert round", "round": 1, "attempt": 1,
                "expertAnswerSeq": answer_seq,
            }))
            .unwrap();
        stop(journal, "expert round");

        assert_refused(
            journal,
            run,
            "expert round",
            "An expert request already exists for expert round; resume without --rerun to reconcile it.",
        );
    });
}

#[test]
fn pinned_repair_mode_fences_even_a_stop_before_the_first_repair_record() {
    with_journal(Some(json!(true)), |journal, run| {
        stop(journal, "write");
        assert_refused(journal, run, "write", REPAIR_REFUSAL);
    });
}

#[test]
fn repair_history_cannot_be_bypassed_by_a_legacy_tail_or_missing_opt_in() {
    for marker in [
        json!({
            "kind": "intent", "step": "rr apply 1", "round": 1, "attempt": 1,
            "effect": "apply patch",
        }),
        json!({ "kind": "rr fix grant" }),
        json!({ "kind": "writer turn receipt", "writerStep": "rr writer close 1" }),
    ] {
        with_journal(None, |journal, run| {
            journal.append(marker).unwrap();
            stop(journal, "checks 1");
            assert_refused(journal, run, "checks 1", REPAIR_REFUSAL);
        });
    }

    with_journal(Some(json!(false)), |journal, run| {
        stop(journal, "rr checks 1.1");
        assert_refused(journal, run, "rr checks 1.1", REPAIR_REFUSAL);
    });
}
