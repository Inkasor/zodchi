mod execution;
mod owner_questions;
mod reporting;
mod shutdown;
mod sign_in;
mod stop_details;

use self::execution::*;
pub use self::execution::{extend_budget, resume, resume_with_approval, worker};
pub(crate) use self::execution::{launch_start, launch_wave, resume_wave, resume_wave_package};
use self::owner_questions::*;
#[cfg(test)]
use self::reporting::*;
pub(crate) use self::reporting::{
    current_printed_at, describe_handoff, describe_run, render_handoff, render_run, run_line,
};
pub use self::reporting::{handoff, status};
pub(crate) use self::reporting::{
    render_operator_view, system_offset_at, OperatorResume, OperatorView,
};
pub(crate) use self::shutdown::stop_run;
use self::shutdown::*;
pub use self::sign_in::sign_in_required;
use self::stop_details::*;

use crate::{
    boundary, budget, checks, cleanup, input,
    input_common::args_match,
    journal::{self, safety_block, Journal, SHUTDOWN_REQUEST},
    registry::{self, ShutdownClaim},
    Exit,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fmt::Write as _,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use zodchi_core::{
    config::Config,
    process::stop_process,
    util::{fail, iso, now_ms, parse_iso_ms, GatewayError, Result},
};

#[cfg(test)]
mod rendering_tests {
    use super::*;

    #[test]
    fn printed_at_formats_local_and_unknown_offsets() {
        let instant = time::OffsetDateTime::parse(
            "2026-12-04T04:44:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let offset = time::UtcOffset::from_hms(1, 0, 0).unwrap();
        let (text, row) = printed_at(instant, Some(offset));
        assert_eq!(text, "at 05:44 local (UTC+01:00) · 04:44 UTC");
        assert_eq!(row["utc"], "2026-12-04T04:44:00Z");
        assert_eq!(row["local"], "2026-12-04T05:44:00+01:00");
        let (text, row) = printed_at(instant, None);
        assert_eq!(text, "at 04:44 UTC");
        assert!(row["local"].is_null());
    }

    #[test]
    fn empty_form_flags_receive_default_decision_flags_in_json_and_text() {
        let expected = json!(["--answered <numbers|all>", "--no-new-decisions"]);
        let mut result = json!({ "workflow": "design-brief", "runId": "run",
            "ownerDecisions": [{"question": "What next?"}],
            "answerForm": {"kind": "choices", "flags": []} });
        add_form_limits(&mut result);
        assert_eq!(result["answerForm"]["flags"], expected);
        let mut text = String::new();
        render_questions(
            &mut text,
            &json!({ "questions": [{
            "question": "What next?", "answerForm": result["answerForm"]
        }] }),
        );
        assert!(text.contains("--answered <numbers|all>"));
        assert!(text.contains("--no-new-decisions"));

        result["answerForm"]["flags"] = json!(["--custom"]);
        add_form_limits(&mut result);
        assert_eq!(result["answerForm"]["flags"], json!(["--custom"]));
    }

    #[test]
    fn answer_form_limits_and_commands_match_text_and_json() {
        let run = json!({ "workflow": "design-brief" });
        let event = json!({ "kind": "waiting", "step": "write", "question": "What next?",
            "decisions": [{ "question": "What next?" }] });
        let details = questions("run", "design-brief", &run, &[], &event);
        let form = &details[0]["answerForm"];
        assert_eq!(form["maxChars"], input::MAX_TEXT_CHARS);
        assert_eq!(form["maxBytes"], input::MAX_INPUT_BYTES);
        assert_eq!(
            form["command"],
            json!(["zodchi", "flow", "reply", "run", "--file", "<answer.txt>"])
        );
        let mut text = String::new();
        render_questions(&mut text, &json!({ "questions": details }));
        assert!(text.contains(&format!(
            "{} Unicode characters and {} bytes",
            input::MAX_TEXT_CHARS,
            input::MAX_INPUT_BYTES
        )));
        assert!(text.contains("zodchi flow reply run --file <answer.txt>"));
        assert!(text.contains("--answered <numbers|all>"));
        assert!(text.contains("zodchi flow close run --reason <text>"));
    }

    #[test]
    fn run_lines_name_the_state_stage_counters_queue_and_outcome() {
        let mut row = json!({
            "runId": "run", "label": "clamp", "workflow": "code-package", "state": "running",
            "stage": "checks", "round": 2, "attempt": 3, "queuedBehind": "other", "elapsedSec": 72, "seq": 15,
        });
        assert_eq!(run_line(&row),
            "clamp  run  code-package  running  checks r2 attempt 3 · queued behind other  01m12s  #15");
        row["previousStage"] = json!("writer");
        assert_eq!(run_line(&row),
            "clamp  run  code-package  running  writer → checks r2 attempt 3 · queued behind other  01m12s  #15");

        row.as_object_mut().unwrap().remove("previousStage");
        row.as_object_mut().unwrap().remove("queuedBehind");
        row["attempt"] = json!(1);
        for state in ["waiting", "stopped"] {
            row["state"] = json!(state);
            assert_eq!(
                run_line(&row),
                format!("clamp  run  code-package  {state}  checks r2  01m12s  #15")
            );
        }
        row["state"] = json!("finished");
        row["outcome"] = json!("blocked");
        row["finish"] = json!({ "applied": false });
        assert_eq!(
            run_line(&row),
            "clamp  run  code-package  finished · blocked  checks r2  applied: no  01m12s  #15"
        );
    }

    #[test]
    fn stopped_checks_show_the_source_index_and_log_name() {
        let evidence = json!([
            { "source": "checks", "exitCode": 0 },
            { "source": "args.verify", "exitCode": 0 },
            { "source": "args.verify", "exitCode": 7, "log": r"fixture-private\logs\verify-2.log",
                "command": "fixture command", "output": "log contents" },
        ]);
        let row = json!({ "state": "stopped" });
        let event = json!({ "kind": "stop", "step": "checks 1", "stoppedAt": "checks (args.verify exit 7)" });
        let receipt =
            json!({ "verification": { "evidence": evidence }, "next": "Fix the failing command." });
        let stop = stopped_details(&row, &[], &event, &receipt);
        assert_eq!(
            stop["command"],
            json!({
                "source": "args.verify", "index": 2, "exitCode": 7, "log": "verify-2.log",
            })
        );
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert_eq!(text, "\n  stoppedAt: checks (args.verify exit 7)\n  step: checks 1\n  args.verify 2 · exit 7\n  log: verify-2.log\n  next: Fix the failing command.");
        let mut text = String::new();
        render_stop(&mut text, &stopped_details(&row, &[], &event, &Value::Null));
        assert_eq!(
            text,
            "\n  stoppedAt: checks (args.verify exit 7)\n  step: checks 1"
        );

        let mut receipt = receipt;
        receipt["verification"]["evidence"][2]["exitCode"] = Value::Null;
        let event = json!({ "kind": "stop", "step": "checks 1", "stoppedAt": "checks (args.verify exit none)" });
        let mut records = vec![
            json!({ "kind": "check started", "step": "checks 1", "attempt": 1, "commandIndex": 2, "pid": 41 }),
            json!({ "kind": "check ended", "step": "checks 1", "attempt": 1, "commandIndex": 3,
                "pid": 42, "result": receipt["verification"]["evidence"][2] }),
        ];
        // The retained evidence can include an output excerpt absent from the end record.
        records[1]["result"]
            .as_object_mut()
            .unwrap()
            .remove("output");
        let stop = stopped_details(&row, &records, &event, &receipt);
        assert_eq!(stop["commandStarted"], true);
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert!(text.contains("args.verify 2 · no exit code recorded"));
        assert!(!text.contains("no command started"));

        records[1]["pid"] = Value::Null;
        let stop = stopped_details(&row, &records, &event, &receipt);
        assert_eq!(stop["commandStarted"], false);
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert!(text.contains("no command started for this stop"));
        assert!(stopped_details(&row, &records[..1], &event, &receipt)["commandStarted"].is_null());
        records[0]["commandIndex"] = json!(3);
        assert_eq!(
            stopped_details(&row, &records[..1], &event, &receipt)["commandStarted"],
            true
        );

        let worker = json!({ "stoppedAt": "start worker" });
        let stop = stopped_details(&row, &records[..1], &records[0], &worker);
        assert_eq!(stop["stoppedAt"], "start worker");
        assert_eq!(stop["failureKind"], "process_start");
        assert_eq!(stop["commandStarted"], false);
        assert!(stop["command"].is_null());

        receipt["verification"]["evidence"][2]["note"] = json!("stopped at its time limit of 30 s");
        assert_eq!(
            stopped_details(&row, &[], &event, &receipt)["commandStarted"],
            true
        );
        receipt["verification"]["evidence"][2]["note"] =
            json!("bash could not start (private path): private error");
        let stop = stopped_details(&row, &[], &event, &receipt);
        assert_eq!(stop["commandStarted"], false);
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert!(text.contains("no command started for this stop"));
        assert!(!text.contains("private"));
    }

    #[test]
    fn finish_and_handoff_use_the_persisted_package_mode_and_commit() {
        let result =
            json!({ "verdict": "approved", "rounds": [{ "commit": { "commit": "committed" } }] });
        for (input, isolated) in [
            (
                json!({ "inputs": { "args": { "isolated": false } }, "isolated": true }),
                false,
            ),
            (
                json!({ "inputs": { "args": { "isolated": true } }, "isolated": false }),
                true,
            ),
            (json!({ "inputs": { "args": {} }, "isolated": true }), true),
            (
                json!({ "inputs": { "args": null }, "isolated": true }),
                true,
            ),
            (json!({ "isolated": true }), true),
            (json!({ "isolated": false }), false),
            (json!({ "inputs": { "args": {} } }), false),
        ] {
            let mut run = input;
            run["workflow"] = json!("code-package");
            let mut row = json!({ "state": "finished" });
            describe_run(&mut row, &run, &[], Some(&result), None);
            assert_eq!(row["finish"]["applied"], !isolated);
            assert!(render_run(&row).contains(if isolated {
                "applied: no"
            } else {
                "applied: yes"
            }));
            let handoff = describe_handoff(&run, &[], Some(&result));
            assert_eq!(handoff["candidateCommit"], "committed");
            assert_eq!(
                handoff["appliedCommit"],
                json!((!isolated).then_some("committed"))
            );
            assert_eq!(
                handoff["applicationStatus"],
                if isolated { "not applied" } else { "applied" }
            );
            assert_eq!(
                row["finish"]["applicationStatus"],
                json!((!isolated).then_some("applied"))
            );
        }

        let run =
            json!({ "workflow": "code-package", "inputs": { "args": { "isolated": false } } });
        let records = [
            json!({ "kind": "done", "step": "commit 1", "result": { "commit": "journal-commit" } }),
        ];
        let handoff = describe_handoff(&run, &records, None);
        assert_eq!(handoff["applicationStatus"], "applied");
        assert_eq!(handoff["appliedCommit"], "journal-commit");
    }

    #[test]
    fn handoff_reports_the_failed_receipt_after_a_passing_round() {
        let run = json!({ "workflow": "code-package" });
        let passed = json!({ "ok": true, "tree": "passed-tree", "evidence": [
            { "source": "args.verify", "exitCode": 0 }
        ] });
        let mut records = vec![json!({ "kind": "done", "step": "checks 1", "result": passed })];
        let evidence = json!([{ "source": "args.verify", "exitCode": 7 }]);
        let mut receipt = json!({
            "rounds": [{ "n": 1, "checks": passed }],
            "stoppedAt": "checks (args.verify exit 7)",
            "verification": { "tree": "failed-tree", "evidence": evidence },
        });

        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "failed");
        assert_eq!(handoff["verificationTree"], "failed-tree");

        receipt["verification"]
            .as_object_mut()
            .unwrap()
            .remove("tree");
        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "failed");
        assert!(handoff["verificationTree"].is_null());

        records.push(json!({ "kind": "done", "step": "checks 2", "result": {
            "ok": false, "tree": "failed-tree", "evidence": evidence,
        } }));
        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "failed");
        assert_eq!(handoff["verificationTree"], "failed-tree");
    }

    #[test]
    fn handoff_uses_the_latest_journal_check_attempt() {
        let run = json!({ "workflow": "code-package" });
        let passed = json!({ "ok": true, "tree": "passed-tree", "evidence": [
            { "source": "args.verify", "exitCode": 0 }
        ] });
        let mut records = vec![
            json!({ "kind": "done", "step": "checks 1", "attempt": 1, "result": passed }),
            json!({ "kind": "intent", "step": "verify full", "attempt": 1, "effect": "run checks", "tree": "stopped-tree" }),
            json!({ "kind": "stop", "step": "verify full", "attempt": 1, "stoppedAt": "unknown outcome at verify full" }),
        ];
        let receipt = json!({
            "rounds": [{ "n": 1, "checks": passed }],
            "verification": { "tree": "passed-tree", "evidence": passed["evidence"] },
        });

        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "stopped");
        assert_eq!(handoff["verificationTree"], "stopped-tree");

        records.push(json!({ "kind": "done", "step": "verify full", "attempt": 2, "result": {
            "ok": true, "tree": "retried-tree", "evidence": [{ "source": "project.full", "exitCode": 0 }],
        } }));
        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "passed");
        assert_eq!(handoff["verificationTree"], "retried-tree");
    }
}

#[derive(Clone, Copy)]
pub enum SignIn {
    Codex,
    Claude,
    Server,
    ApiKey,
    YouTube,
}

pub(crate) const NO_CONSENT_TERMINAL: &str = "YouTube consent requires a controlling terminal.";

/// The effects a wave reconciler uses: detached package starts and resumes, and the final review.
pub(crate) const WAVE_HOOKS: zodchi_flow_code_package::wave::Hooks =
    zodchi_flow_code_package::wave::Hooks {
        start_package: crate::code_package::start_detached,
        resume_package: resume_wave_package,
        review: wave_review,
    };
