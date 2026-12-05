//! Frozen operator text and advice, using plain journal rows and fixed offsets.

use super::{render_operator_view, stopped_details, OperatorResume, OperatorView};
use serde_json::{json, Value};

const ID: &str = "run-fixture";
const EVIDENCE: &str = "2026-12-02T23:15:00.000Z";
const RESUME: &str = "zodchi flow code-package --resume run-fixture --detach";
const HANDOFF: &str = "zodchi flow status run-fixture --handoff --text";
const REPLY: &str = "zodchi flow reply run-fixture --file answer.txt";
const CLOSE: &str =
    "zodchi flow close run-fixture --reason \"Expert round ended without approval\"";

fn row(state: &str) -> Value {
    json!({ "runId": ID, "workflow": "code-package", "state": state })
}

fn render(row: &Value, evidence: Option<&Value>, resume: OperatorResume, offset: i32) -> String {
    render_operator_view(
        OperatorView {
            row,
            event: evidence,
            resume,
        },
        |_| Some(offset),
    )
}

fn field<'a>(text: &'a str, prefix: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("missing {prefix:?} in {text}"))
}

#[test]
fn operator_selects_the_current_check_attempt_and_its_evidence_time() {
    let result = json!({
        "source": "args.verify",
        "exitCode": 7,
        "log": "args-verify-1.log",
        "output": "raw fixture output",
    });
    let records = [
        json!({
            "kind": "check ended", "step": "checks 2.1", "attempt": 1,
            "commandIndex": 1, "pid": 41, "result": result,
            "at": "2026-12-02T22:00:00.000Z",
        }),
        json!({
            "kind": "check ended", "step": "checks 2.1", "attempt": 2,
            "commandIndex": 1, "pid": 42, "result": result, "at": EVIDENCE,
        }),
        json!({
            "kind": "stop", "step": "checks 2.1", "attempt": 2,
            "stoppedAt": "checks (args.verify exit 7)",
            "at": "2026-12-02T23:16:00.000Z",
        }),
        json!({ "kind": "heartbeat", "at": "2026-12-02T23:17:00.000Z" }),
    ];
    let mut row = row("stopped");
    row["stoppedAt"] = records[2]["stoppedAt"].clone();
    row["stop"] = stopped_details(&row, &records, &records[2], &Value::Null);
    assert_eq!(row["stop"]["evidenceAt"], EVIDENCE);
    assert_eq!(row["stop"]["lastHeartbeat"], records[3]["at"]);
    let before = row.clone();

    let text = render(&row, Some(&records[2]), OperatorResume::NotProved, 3_600);
    assert_eq!(
        text,
        concat!(
            "Operator: run-fixture\n",
            "Reason: check_failed (command_exit)\n",
            "Check: checks 2.1; args.verify #1; log args-verify-1.log\n",
            "Last evidence: verification record at 2026-12-03 00:15:00+01:00\n",
            "Next: zodchi flow status run-fixture --handoff --text\n",
            "Guard: Inspect the failed check; no retry is advised.",
        ),
    );
    assert!(!text.contains("raw fixture output"));
    assert_eq!(
        render(&row, Some(&records[2]), OperatorResume::NotProved, 3_600),
        text
    );
    assert_eq!(row, before);
}

#[test]
fn operator_distinguishes_preflight_timeout_and_unproved_retry() {
    let mut infra = row("stopped");
    let stop = json!({
        "kind": "stop", "step": "verify full", "stoppedAt": "infrastructure at verify full",
        "what": "Verification environment is missing required tools: fixture-tool.",
        "at": EVIDENCE,
    });
    infra["stop"] = stopped_details(&infra, std::slice::from_ref(&stop), &stop, &Value::Null);
    let text = render(&infra, Some(&stop), OperatorResume::RetryAllowed, 3_600);
    assert_eq!(
        field(&text, "Reason: "),
        "retryable_infrastructure (preflight)"
    );
    assert_eq!(field(&text, "Check: "), "verify full");
    assert_eq!(
        field(&text, "Last evidence: "),
        "verification record at 2026-12-03 00:15:00+01:00"
    );
    assert_eq!(field(&text, "Next: "), RESUME);
    assert_eq!(
        field(&text, "Guard: "),
        "Restore the failed infrastructure before retrying."
    );

    let mut timed_out = row("stopped");
    timed_out["stop"] = json!({
        "step": "checks 2.1", "failureKind": "timeout", "evidenceAt": EVIDENCE,
        "command": {"source": "args.verify", "index": 1, "log": "args-verify-1.log"},
    });
    let text = render(&timed_out, None, OperatorResume::RetryAllowed, -12_600);
    assert_eq!(field(&text, "Reason: "), "check_timeout (timeout)");
    assert_eq!(
        field(&text, "Check: "),
        "checks 2.1; args.verify #1; log args-verify-1.log"
    );
    assert_eq!(
        field(&text, "Last evidence: "),
        "verification record at 2026-12-02 19:45:00-03:30"
    );
    assert_eq!(field(&text, "Next: "), RESUME);
    assert_eq!(
        field(&text, "Guard: "),
        "Inspect the timed-out check log before retrying."
    );

    let text = render(&timed_out, None, OperatorResume::NotProved, 3_600);
    assert_eq!(field(&text, "Reason: "), "check_timeout (timeout)");
    assert_eq!(field(&text, "Next: "), HANDOFF);
    assert_eq!(field(&text, "Guard: "), "Safe retry is not established.");
}

#[test]
fn operator_never_offers_resume_for_unknown_paid_effect_or_already_running() {
    let mut stopped = row("stopped");
    stopped["stop"] = json!({
        "step": "checks 2.1", "failureKind": "timeout", "evidenceAt": EVIDENCE,
    });
    let submitted = json!({
        "kind": "submitted", "step": "expert round", "attempt": 1,
        "at": "2026-12-02T23:00:00.000Z", "request": "raw fixture request",
    });
    let text = render(
        &stopped,
        Some(&submitted),
        OperatorResume::UnknownPaidEffect,
        3_600,
    );
    assert_eq!(field(&text, "Reason: "), "unknown_paid_effect");
    assert_eq!(field(&text, "Check: "), "none");
    assert_eq!(
        field(&text, "Last evidence: "),
        "paid submission at 2026-12-03 00:00:00+01:00"
    );
    assert_eq!(field(&text, "Next: "), HANDOFF);
    assert_eq!(
        field(&text, "Guard: "),
        "Reconcile the paid effect before any retry."
    );
    assert!(!text.contains("raw fixture request"));

    let mut running = stopped;
    running["state"] = json!("running");
    for _ in 0..2 {
        let text = render(&running, None, OperatorResume::RetryAllowed, 3_600);
        assert_eq!(field(&text, "Reason: "), "no_action");
        assert_eq!(field(&text, "Check: "), "none");
        assert_eq!(field(&text, "Last evidence: "), "unrecorded");
        assert_eq!(field(&text, "Next: "), HANDOFF);
        assert_eq!(
            field(&text, "Guard: "),
            "No retry is advised for the current state."
        );
    }
}

fn waiting_row(options: &[&str]) -> Value {
    let mut waiting = row("waiting");
    waiting["questions"] = json!([{
        "answerForm": {
            "command": ["zodchi", "flow", "reply", ID, "--file", "<answer.txt>"],
            "closeCommand": ["zodchi", "flow", "close", ID, "--reason", "<text>"],
            "options": options,
        },
        "resumeCommand": ["zodchi", "flow", "code-package", "--resume", ID, "--detach"],
    }]);
    waiting
}

#[test]
fn operator_reuses_owner_forms_without_turning_a_wait_into_a_resume() {
    let waiting = json!({ "kind": "waiting", "reason": "review gaps", "at": EVIDENCE });
    let text = render(
        &waiting_row(&["accept"]),
        Some(&waiting),
        OperatorResume::RetryAllowed,
        3_600,
    );
    assert_eq!(field(&text, "Reason: "), "human_decision");
    assert_eq!(
        field(&text, "Last evidence: "),
        "owner wait at 2026-12-03 00:15:00+01:00"
    );
    assert_eq!(field(&text, "Next: "), REPLY);
    assert_eq!(
        field(&text, "Guard: "),
        "The owner must put a valid reply in answer.txt."
    );

    for (expert_used, options, reason, command, guard) in [
        (
            false,
            &["expert"][..],
            "review_round_limit",
            REPLY,
            "The owner must put a valid reply in answer.txt.",
        ),
        (
            true,
            &["accept"][..],
            "expert_round_stop",
            REPLY,
            "The owner must put a valid reply in answer.txt.",
        ),
        (
            true,
            &[][..],
            "expert_round_stop",
            CLOSE,
            "Only the owner may choose to close; no further expert round is offered.",
        ),
    ] {
        let event = json!({
            "kind": "waiting", "reason": "review round limit",
            "expertUsed": expert_used, "at": EVIDENCE,
        });
        let text = render(
            &waiting_row(options),
            Some(&event),
            OperatorResume::NotProved,
            3_600,
        );
        assert_eq!(field(&text, "Reason: "), reason);
        assert_eq!(field(&text, "Check: "), "none");
        assert_eq!(field(&text, "Next: "), command);
        assert_eq!(field(&text, "Guard: "), guard);
        assert!(!text.contains("--resume"));
    }

    let text = render(
        &row("waiting"),
        Some(&waiting),
        OperatorResume::NotProved,
        3_600,
    );
    assert_eq!(field(&text, "Next: "), HANDOFF);
    assert_eq!(
        field(&text, "Guard: "),
        "No current owner command is established."
    );
}

#[test]
fn operator_resolves_offset_for_the_evidence_instant_only() {
    let mut stopped = row("stopped");
    stopped["stop"] = json!({
        "step": "verify full", "failureKind": "preflight", "evidenceAt": EVIDENCE,
        "lastHeartbeat": "2026-07-01T00:00:00.000Z",
    });
    let mut calls = 0;
    let text = render_operator_view(
        OperatorView {
            row: &stopped,
            event: None,
            resume: OperatorResume::NotProved,
        },
        |instant_ms| {
            calls += 1;
            assert!(
                calls <= 1,
                "resolve local offset: rows=1, actual={calls}, budget=1"
            );
            assert_eq!(instant_ms, 1_796_253_300_000);
            Some(3_600)
        },
    );
    assert_eq!(calls, 1);
    assert_eq!(
        field(&text, "Last evidence: "),
        "verification record at 2026-12-03 00:15:00+01:00"
    );

    stopped["stop"]["evidenceAt"] = json!("not a timestamp");
    let text = render_operator_view(
        OperatorView {
            row: &stopped,
            event: None,
            resume: OperatorResume::NotProved,
        },
        |_| panic!("must not resolve an offset for invalid evidence"),
    );
    assert_eq!(
        field(&text, "Last evidence: "),
        "verification record at unknown local time"
    );

    stopped["runId"] = json!("run-fixture; unexpected");
    let text = render(&stopped, None, OperatorResume::RetryAllowed, 3_600);
    assert_eq!(field(&text, "Next: "), "none");
    assert_eq!(
        field(&text, "Guard: "),
        "Run identifier is not safe to print."
    );
}
