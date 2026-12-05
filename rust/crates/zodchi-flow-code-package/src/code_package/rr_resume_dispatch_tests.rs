use super::*;
use crate::code_package::launch::{resume_dispatch, ResumeDispatch};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("zodchi-rr-4d-{}", journal::new_run_id()));
        std::fs::create_dir(&root).expect("create private fixture directory");
        Self(root)
    }

    fn journal(&self, run: &Value) -> (Journal, String) {
        let id = journal::new_run_id();
        let journal = Journal::create(&self.0, &id, run).expect("create run journal");
        (journal, id)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn rr_4d_saved_approval_retries_closure_without_entering_the_machine() {
    let scratch = Scratch::new();
    let run = json!({"inputs": {"args": {"reviewRepair": true}}});
    let (mut journal, id) = scratch.journal(&run);
    let _lock = journal.lock().expect("lock journal");
    journal.load().expect("load journal");
    journal
        .append(json!({"kind": "closing", "close": true, "status": "done"}))
        .expect("record closing");
    let approved = json!({"approved": true, "verdict": "approved", "openFindings": []});
    journal
        .write_value("result.json", &approved)
        .expect("save approval");

    let error = resume_dispatch(&mut journal, &run, &id, Some("write"))
        .err()
        .expect("a saved result cannot be rerun");
    assert_eq!(
        error.0,
        format!("Run {id} has finished; there is nothing to run again.")
    );
    let ResumeDispatch::Saved(saved) =
        resume_dispatch(&mut journal, &run, &id, None).expect("dispatch saved approval")
    else {
        panic!("a saved repair result must not enter the machine");
    };
    let claim_path = scratch.0.join("claims").join("fixture.json");
    let displayed = claim_path.display().to_string();
    let blocked = finish_result_with(
        &mut journal,
        saved,
        |status| {
            assert_eq!(status, "done");
            Err((displayed.clone(), "fixture claim error".into()))
        },
        |_| panic!("claim closure has not settled"),
    )
    .expect("return a retryable closure failure");
    assert_eq!(blocked.code, 2);
    assert_eq!(blocked.result["approved"], false);
    assert_eq!(blocked.result["infra"], "fixture claim error");
    assert_eq!(blocked.result["claimLeftOpen"], displayed);
    assert_eq!(journal.read_value("result.json"), Some(approved.clone()));
    assert_eq!(journal.snapshot().expect("read durable events").len(), 1);

    let ResumeDispatch::Saved(saved) =
        resume_dispatch(&mut journal, &run, &id, None).expect("retry saved approval")
    else {
        panic!("closure failure must not redirect resume to the machine");
    };
    let threads_finished = std::cell::Cell::new(false);
    let exit = finish_result_with(
        &mut journal,
        saved,
        |status| {
            assert_eq!(status, "done");
            Ok(())
        },
        |journal| {
            assert_eq!(
                journal.last_event().expect("finished event")["kind"],
                "finished"
            );
            threads_finished.set(true);
        },
    )
    .expect("finish the saved approval");
    assert_eq!(exit.code, 0);
    assert_eq!(exit.result, approved);
    assert!(threads_finished.get());
    let events = journal.snapshot().expect("read durable events");
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["kind"], "finished");
    assert_eq!(events[1]["verdict"], "approved");

    let exit = finish_result_with(
        &mut journal,
        approved.clone(),
        |_| panic!("a finished result must not close its claim again"),
        |_| panic!("a finished result must not finish its threads again"),
    )
    .expect("return the finished approval");
    assert_eq!(exit.code, 0);
    assert_eq!(exit.result, approved);
    assert_eq!(journal.snapshot().expect("read durable events"), events);
}

#[test]
fn rr_4d_unfinished_repair_does_not_record_a_manual_rerun() {
    let scratch = Scratch::new();
    let run = json!({"inputs": {"args": {"reviewRepair": true}}});
    let (mut journal, id) = scratch.journal(&run);
    let _lock = journal.lock().expect("lock journal");
    journal.load().expect("load journal");
    journal
        .append(json!({"kind": "stop", "step": "write"}))
        .expect("record stop");
    let before = journal.snapshot().expect("read durable events");

    let error = resume_dispatch(&mut journal, &run, &id, Some("write"))
        .err()
        .expect("repair cannot be manually rerun");
    assert_eq!(
        error.0,
        "--rerun is not supported for reviewer-repair runs. Resume without --rerun to reconcile the saved state, or close the run."
    );
    assert!(matches!(
        resume_dispatch(&mut journal, &run, &id, None).expect("dispatch plain resume"),
        ResumeDispatch::Machine
    ));
    assert_eq!(journal.snapshot().expect("read durable events"), before);
    assert!(journal.read_value("result.json").is_none());
}

#[test]
fn rr_4d_legacy_guard_precedes_the_claim_path_and_owns_its_refusal() {
    for allowed in [false, true] {
        let exit = dispatch_before_claim(
            Vec::new(),
            |order| {
                order.push("legacy guard");
                allowed
            },
            |order| {
                assert!(!allowed);
                assert_eq!(order, ["legacy guard"]);
                Ok(exit_of(json!({"verdict": "blocked"})))
            },
            |order| {
                assert!(allowed);
                assert_eq!(order, ["legacy guard"]);
                Ok(exit_of(json!({"approved": true})))
            },
        )
        .expect("dispatch machine entry");
        assert_eq!(exit.code, if allowed { 0 } else { 2 });
    }
}

#[test]
fn rr_4d_shutdown_dispatch_holds_marked_runs_without_changing_saved_state() {
    let scratch = Scratch::new();
    let run = json!({"workflow": WORKFLOW, "version": VERSION});
    let (mut journal, id) = scratch.journal(&run);
    let _lock = journal.lock().expect("lock journal");
    journal.load().expect("load journal");
    let request = json!({"kind": "close requested", "cancel": false, "reason": "owner request"});
    let claim_path = scratch.0.join("claims").join("fixture.json");

    assert!(PinnedClaim::resume_repair_shutdown(
        &mut journal,
        &run,
        &id,
        Some(&claim_path),
        &request,
        None,
    )
    .expect("classify ordinary shutdown")
    .is_none());

    journal
        .append(json!({"kind": "stop", "step": "rr fixture"}))
        .expect("record repair marker");
    let worker = json!({
        "status": "stopped",
        "unknownOutcome": "rr fixture",
        "unknownModelOutcome": "rr fixture",
    });
    journal
        .write_value("worker-result.json", &worker)
        .expect("save worker result");
    let approved = json!({"approved": true, "verdict": "approved"});
    journal
        .write_value("result.json", &approved)
        .expect("save approval");
    let before = journal.snapshot().expect("read durable events");

    for (stored, previous) in [(None, &worker), (Some(&approved), &approved)] {
        let exit = PinnedClaim::resume_repair_shutdown(
            &mut journal,
            &run,
            &id,
            Some(&claim_path),
            &request,
            stored,
        )
        .expect("dispatch repair shutdown")
        .expect("marked shutdown must not fall through to legacy");
        assert_eq!(exit.code, 2);
        assert_eq!(exit.result["stoppedAt"], "review repair shutdown");
        assert_eq!(
            exit.result["infra"],
            "Repair shutdown has no bound retention target."
        );
        assert_eq!(
            exit.result["claimLeftOpen"],
            claim_path.display().to_string()
        );
        assert_eq!(exit.result["reviewRepairShutdown"]["retention"], "unproved");
        assert_eq!(&exit.result["previousResult"], previous);
    }

    assert_eq!(journal.snapshot().expect("read durable events"), before);
    assert_eq!(journal.read_value("result.json"), Some(approved));
    assert_eq!(journal.read_value("worker-result.json"), Some(worker));
}
