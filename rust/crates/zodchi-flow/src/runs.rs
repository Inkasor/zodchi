//! Read-only discovery and waiting for Flow journals.

mod discovery;
mod polling;
mod snapshot;
mod stage_replay;
mod status_view;

use self::discovery::*;
pub(crate) use self::discovery::{attention_output, list_output, package_isolated, repo_identity};
pub(crate) use self::polling::wait;
use self::snapshot::*;
pub(crate) use self::snapshot::{current_status_event, discard_stale_receipt};
use self::stage_replay::*;
use self::status_view::*;
pub(crate) use self::status_view::{
    accounting_line, attach_accounting, operator_status, short_status,
};

use crate::{
    control,
    journal::{self, finished_event, last_state_event, status_outcome, Journal},
    registry, Exit, USAGE,
};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use zodchi_core::{
    config::{user_home, Config},
    util::{fail, now_ms, parse_iso_ms, read_stored, GatewayError, Result},
};
use zodchi_flow_engine::{
    git::Git,
    journal::{decode_stage_cursor, encode_stage_cursor, StageCursor, StagePosition},
    stages::{has_stage_table, public_stage, Stage, StagePoint},
};

const STALE_SECONDS: u64 = 3600;
const SECONDS_PER_DAY: u64 = 86_400;
const OLD_DAYS: u64 = 7;
const POLL_INTERVAL: Duration = Duration::from_secs(2);

struct WorkerReceipt {
    value: Value,
    modified: SystemTime,
}

struct Observation {
    row: Value,
    approved: bool,
    line: Option<String>,
}

struct JournalSnapshot {
    receipt: Option<WorkerReceipt>,
    records: Vec<Value>,
    result: Option<Value>,
}

struct Integration {
    reference: String,
    commit: String,
    landed: bool,
    landable: bool,
    legacy_base: Option<String>,
}

struct AttentionRow {
    modified: Option<SystemTime>,
    row: Value,
    line: Option<String>,
}

#[derive(Default)]
struct ListOptions {
    repo: Option<PathBuf>,
    short: bool,
    active: bool,
    live: bool,
    json: bool,
}

struct WaitOptions<'a> {
    ids: Vec<&'a str>,
    all: bool,
    repo: Option<PathBuf>,
    timeout: Option<Duration>,
    on_stage: bool,
    json: bool,
    after: Option<&'a str>,
}

#[derive(Clone, Copy)]
struct StageVisit<'a> {
    definition: Stage<'a>,
    step: &'a str,
    round: Option<u64>,
    attempt: u64,
    since: Option<&'a str>,
}

#[derive(Default)]
struct StepAttempts {
    reruns: u64,
    started: u64,
}

struct StageBatch {
    position: StagePosition,
    needs_attention: bool,
    events: Vec<Value>,
    text: Vec<String>,
    current: Value,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum StageView {
    #[default]
    Events,
    DetailedEvents,
    Text,
    Snapshot,
}

#[derive(Clone, Copy, Default)]
struct StageSnapshot<'a> {
    records: &'a [Value],
    result: Option<&'a Value>,
    worker: Option<&'a Value>,
    live: bool,
    view: StageView,
}

#[cfg(test)]
mod stage_wait_tests {
    use super::*;

    #[test]
    fn provider_progress_replays_in_order_without_restarting_the_stage_clock() {
        let run = json!({"workflow": "example"});
        let mut records = journal(vec![
            json!({"kind": "provider wait entered", "step": "checks", "providerWait": {
                "key": "ci", "target": "repo", "stage": "checks", "deadline": "2026-11-28T01:00:00Z",
                "initialDeadline": "2026-11-28T01:00:00Z", "cap": null,
                "evidence": null, "observation": null, "stopReason": null, "closed": false}}),
            json!({"kind": "provider wait changed", "step": "checks", "providerWait": {
                "key": "ci", "stage": "checks", "evidence": {"job": "queued"}, "observation": "pending"}}),
            json!({"kind": "provider wait changed", "step": "checks", "providerWait": {
                "key": "ci", "stage": "checks", "evidence": {"job": "running"}, "observation": "pending"}}),
            json!({"kind": "stop", "step": "checks", "stoppedAt": "provider wait", "providerWait": {
                "key": "ci", "stage": "checks", "stopReason": "timed_out"}}),
        ]);
        // The writer emits the whole checkpoint with every transition.
        let initial = records[0]["providerWait"].clone();
        for event in records.iter_mut().skip(1) {
            let fields = event["providerWait"].as_object().unwrap().clone();
            event["providerWait"] = initial.clone();
            for (key, value) in fields {
                event["providerWait"][key.as_str()] = value;
            }
            if event["kind"] == "stop" {
                event["what"] = json!("timed_out");
                event["next"] = json!("resume");
            }
        }
        records[3]["providerWait"]["evidence"] = records[2]["providerWait"]["evidence"].clone();
        records[3]["providerWait"]["observation"] =
            records[2]["providerWait"]["observation"].clone();
        records[1]["at"] = json!("2026-11-28T00:01:00.000Z");
        records[2]["at"] = json!("2026-11-28T00:02:00.000Z");
        records[3]["at"] = json!("2026-11-28T00:03:00.000Z");
        let batch = scan("run", &run, &records, None, START).unwrap();
        assert_eq!(
            kinds(&batch),
            [
                ("stage", Some("checks"), 1),
                ("stage", Some("checks"), 2),
                ("stage", Some("checks"), 3),
                ("stopped", Some("checks"), 4)
            ]
        );
        assert_eq!(
            batch
                .events
                .iter()
                .map(|event| event["seq"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(
            batch.events[2]["providerWait"]["evidence"]["job"],
            "running"
        );
        assert_eq!(batch.events[2]["stageSince"], records[0]["at"]);
        assert_eq!(batch.events[3]["kind"], "stopped");
        assert_eq!(batch.events[3]["providerWait"]["stopReason"], "timed_out");
        assert!(scan("run", &run, &records, None, Some(batch.position))
            .unwrap()
            .events
            .is_empty());
        let active = StageSnapshot {
            records: &records[..3],
            live: true,
            view: StageView::Snapshot,
            ..StageSnapshot::default()
        };
        let snapshot = stage_batch("run", &run, active, None).unwrap().current;
        assert_eq!(snapshot["state"], "running");
        assert_eq!(snapshot["stageSince"], records[0]["at"]);
        assert!(!stale(
            true,
            Some(STALE_SECONDS + 1),
            snapshot.get("providerWait")
        ));
        let mut forged = records.clone();
        forged[1]["providerWait"]["stage"] = json!("other");
        assert!(scan("run", &run, &forged, None, START)
            .err()
            .unwrap()
            .to_string()
            .contains("provider wait changed"));
        assert!(stale(true, Some(STALE_SECONDS + 1), None));
        let last = last_state_event(&records[..3]).unwrap();
        assert_eq!(status_outcome(last, false, false, false), "interrupted");

        {
            let mut completed = records[..3].to_vec();
            completed.push(json!({"kind": "provider wait exited", "step": "checks", "providerWait": {
                "key": "ci", "stage": "checks", "evidence": {"job": "green"}, "observation": "satisfied", "stopReason": "satisfied"}}));
            let exit = completed.last_mut().unwrap();
            let fields = exit["providerWait"].as_object().unwrap().clone();
            exit["providerWait"] = initial.clone();
            for (key, value) in fields {
                exit["providerWait"][key.as_str()] = value;
            }
            exit["reason"] = json!("satisfied");
            completed.push(json!({"kind": "finished", "verdict": "approved"}));
            let mut completed = journal(completed);
            for (index, event) in completed.iter_mut().enumerate().skip(1) {
                event["at"] = json!(format!("2026-11-28T00:{index:02}:00.000Z"));
            }
            let result = json!({"approved": true, "verdict": "approved"});
            let early = scan("run", &run, &completed[..2], None, START).unwrap();
            let tail = scan("run", &run, &completed, Some(&result), Some(early.position)).unwrap();
            let replay =
                scan("run", &run, &completed, Some(&result), Some(early.position)).unwrap();
            assert_eq!(tail.events, replay.events);
            assert_eq!(
                tail.events
                    .iter()
                    .map(|event| event["seq"].as_u64().unwrap())
                    .collect::<Vec<_>>(),
                (3..=completed.len() as u64).collect::<Vec<_>>()
            );
            let exit = &tail.events[tail.events.len() - 2];
            assert_eq!(exit["kind"], "stage");
            assert_eq!(exit["providerWait"]["stopReason"], "satisfied");
            assert_eq!(exit["providerWait"]["evidence"], json!({"job": "green"}));
            assert_eq!(exit["stageSince"], completed[0]["at"]);
            assert_eq!(tail.events.last().unwrap()["kind"], "finished");
            let snapshot = stage_batch(
                "run",
                &run,
                StageSnapshot {
                    records: &completed,
                    result: Some(&result),
                    view: StageView::Snapshot,
                    ..StageSnapshot::default()
                },
                None,
            )
            .unwrap()
            .current;
            assert_eq!(snapshot["providerWait"]["stopReason"], "satisfied");
            assert_eq!(snapshot["providerWait"]["closed"], true);
            assert!(
                scan("run", &run, &completed, Some(&result), Some(tail.position))
                    .unwrap()
                    .events
                    .is_empty()
            );
        }
    }

    const START: Option<StagePosition> = Some(StagePosition {
        seq: 0,
        finished: false,
        receipt_stop_seq: None,
    });

    fn journal(mut events: Vec<Value>) -> Vec<Value> {
        for (index, event) in events.iter_mut().enumerate() {
            event["seq"] = json!(index + 1);
            event["at"] = json!("2026-11-28T00:00:00.000Z");
        }
        events
    }

    fn scan(
        id: &str,
        run: &Value,
        records: &[Value],
        result: Option<&Value>,
        after: Option<StagePosition>,
    ) -> Result<StageBatch> {
        let snapshot = StageSnapshot {
            records,
            result,
            ..StageSnapshot::default()
        };
        stage_batch(id, run, snapshot, after)
    }

    fn kinds(batch: &StageBatch) -> Vec<(&str, Option<&str>, u64)> {
        batch
            .events
            .iter()
            .map(|event| {
                (
                    event["kind"].as_str().unwrap(),
                    event["stage"].as_str(),
                    event["seq"].as_u64().unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn stage_changes_coalesce_technical_records_and_keep_new_attempts_and_rounds() {
        let run = json!({ "workflow": "code-package", "inputs": { "args": { "label": "clamp" } } });
        let records = journal(vec![
            json!({ "kind": "done", "step": "claim" }),
            json!({ "kind": "intent", "step": "setup write" }),
            json!({ "kind": "writer prepared", "step": "write", "round": 0, "attempt": 1 }),
            json!({ "kind": "intent", "step": "write", "round": 0, "attempt": 1 }),
            json!({ "kind": "submitted", "step": "write", "attempt": 1 }),
            json!({ "kind": "done", "step": "write continue 1", "round": 0, "attempt": 1 }),
            json!({ "kind": "done", "step": "apply write" }),
            json!({ "kind": "waiting for the check slot", "step": "checks 1 (held by another)", "checkStep": "checks 1", "holder": "another", "attempt": 1 }),
            json!({ "kind": "check slot acquired", "step": "checks 1", "attempt": 1 }),
            json!({ "kind": "done", "step": "checks 1", "round": 1, "attempt": 1 }),
            json!({ "kind": "intent", "step": "fix 1.1", "round": 1, "attempt": 1 }),
            json!({ "kind": "done", "step": "checks 1.1", "round": 1, "attempt": 1 }),
            json!({ "kind": "done", "step": "commit 1" }),
            json!({ "kind": "intent", "step": "review 1", "round": 1, "attempt": 1 }),
            json!({ "kind": "waiting", "step": "review gaps 1", "round": 1, "question": "More evidence?\nWhich rule?" }),
            json!({ "kind": "intent", "step": "review 2", "round": 1, "attempt": 1 }),
            json!({ "kind": "intent", "step": "close 1" }),
            json!({ "kind": "intent", "step": "checks 2", "round": 2, "attempt": 1 }),
            json!({ "kind": "stop", "step": "checks 2", "stoppedAt": "infrastructure at checks 2" }),
            json!({ "kind": "rerun", "step": "checks 2" }),
            json!({ "kind": "check slot acquired", "step": "checks 2", "attempt": 2 }),
            json!({ "kind": "intent", "step": "checks 2", "round": 2, "attempt": 2 }),
            json!({ "kind": "intent", "step": "review 3", "round": 2, "attempt": 1 }),
            json!({ "kind": "check slot acquired", "step": "verify full", "attempt": 1 }),
            json!({ "kind": "done", "step": "verify full", "round": 2, "attempt": 1 }),
            json!({ "kind": "finished", "verdict": "approved" }),
        ]);
        let result = json!({ "approved": true, "verdict": "approved" });
        let began = scan("run", &run, &records[..10], None, START).unwrap();
        assert_eq!(
            kinds(&began),
            [("stage", Some("writer"), 3), ("stage", Some("checks"), 8)]
        );
        assert_eq!(began.events[1]["queuedBehind"], "another");
        assert_eq!(began.events[1]["previousStage"], "writer");
        assert_eq!(began.events[1]["round"], 1);
        let ran = scan("run", &run, &records, Some(&result), Some(began.position)).unwrap();
        assert_eq!(
            kinds(&ran),
            [
                ("stage", Some("writer"), 11),
                ("stage", Some("checks"), 12),
                ("stage", Some("review"), 14),
                ("question", Some("review"), 15),
                ("stage", Some("review"), 16),
                ("stage", Some("close"), 17),
                ("stage", Some("checks"), 18),
                ("stopped", Some("checks"), 19),
                ("stage", Some("checks"), 21),
                ("stage", Some("review"), 23),
                ("stage", Some("checks"), 24),
                ("finished", Some("checks"), 26),
            ]
        );
        assert_eq!(ran.events[3]["question"], "More evidence?\nWhich rule?");
        assert_eq!(ran.events[7]["stoppedAt"], "infrastructure at checks 2");
        assert_eq!(ran.events[8]["attempt"], 2);
        assert_eq!(ran.events[10]["round"], 2);
        assert!(ran.position.finished && ran.needs_attention);
        let consumed = scan("run", &run, &records, Some(&result), Some(ran.position)).unwrap();
        assert!(consumed.position.finished && consumed.events.is_empty());
    }

    #[test]
    fn stage_baseline_skips_history_except_for_current_attention_or_finish() {
        let run = json!({ "workflow": "research", "round": 3 });
        let records = journal(vec![
            json!({ "kind": "intent", "step": "constraints", "round": 3 }),
            json!({ "kind": "intent", "step": "ask q1", "round": 3 }),
            json!({ "kind": "intent", "step": "ask q2", "round": 3 }),
            json!({ "kind": "done", "step": "ask q1" }),
            json!({ "kind": "fact batch", "step": "check f1", "attempt": 1 }),
            json!({ "kind": "done", "step": "check f2", "round": 3 }),
            json!({ "kind": "waiting", "step": "owner decisions", "question": "What should we keep?" }),
            json!({ "kind": "cleanup" }),
            json!({ "kind": "stop", "step": "apply decisions", "stoppedAt": "apply decisions" }),
            json!({ "kind": "finished", "step": "result" }),
        ]);
        let replay = scan("other", &run, &records[..6], None, START).unwrap();
        assert_eq!(
            kinds(&replay),
            [
                ("stage", Some("constraints"), 1),
                ("stage", Some("experts"), 2),
                ("stage", Some("fact-check"), 5),
            ]
        );
        let new_run = scan("other", &run, &records[..6], None, None).unwrap();
        assert!(new_run.events.is_empty());
        assert_eq!(new_run.position.seq, 6);
        let waiting = scan("other", &run, &records[..8], None, None).unwrap();
        assert_eq!(kinds(&waiting), [("question", Some("fact-check"), 7)]);
        let text_view = StageSnapshot {
            records: &records[..8],
            view: StageView::Text,
            ..StageSnapshot::default()
        };
        let text = stage_batch("other", &run, text_view, None).unwrap();
        assert_eq!(text.position, waiting.position);
        assert_eq!(text.needs_attention, waiting.needs_attention);
        assert!(text.events.is_empty());
        assert_eq!(text.text.len(), 1);
        assert!(text.text[0].contains("What should we keep?"));
        let stopped = scan("other", &run, &records[..9], None, None).unwrap();
        assert_eq!(kinds(&stopped), [("stopped", Some("fact-check"), 9)]);
        let pending = scan("other", &run, &records, None, None).unwrap();
        assert!(!pending.position.finished && pending.events.is_empty());
        assert_eq!(pending.position.seq, 9);
        let result = json!({ "approved": false, "refused": "Refusal from the workflow" });
        for after in [None, Some(pending.position)] {
            let finished = scan("other", &run, &records, Some(&result), after).unwrap();
            assert_eq!(kinds(&finished), [("finished", Some("fact-check"), 10)]);
            assert_eq!(finished.events[0]["outcome"], "refused");
            assert!(finished.position.finished && finished.needs_attention);
        }
    }

    #[test]
    fn receipt_stop_is_delivered_once_even_at_the_cursor_sequence() {
        let run = json!({ "workflow": "code-package" });
        let records = journal(vec![
            json!({ "kind": "intent", "step": "write" }),
            json!({ "kind": "cleanup" }),
        ]);
        let worker = json!({ "status": "stopped", "stoppedAt": "worker" });
        let inactive = StageSnapshot {
            records: &records,
            worker: Some(&worker),
            ..StageSnapshot::default()
        };
        let active = StageSnapshot {
            live: true,
            ..inactive
        };
        let began = stage_batch("run", &run, active, START).unwrap();
        assert_eq!(kinds(&began), [("stage", Some("writer"), 1)]);
        for after in [None, Some(began.position)] {
            let stopped = stage_batch("run", &run, inactive, after).unwrap();
            assert_eq!(kinds(&stopped), [("stopped", Some("writer"), 1)]);
            assert_eq!(stopped.events[0]["stoppedAt"], "worker");
            assert_eq!(stopped.events[0]["at"], records[0]["at"]);
            assert!(stopped.needs_attention && !stopped.position.finished);
            let next = stage_batch("run", &run, inactive, Some(stopped.position)).unwrap();
            assert!(next.events.is_empty());
            assert_eq!(next.position, stopped.position);

            let text_view = StageSnapshot {
                view: StageView::Text,
                ..inactive
            };
            let text = stage_batch("run", &run, text_view, after).unwrap();
            assert_eq!(text.position, stopped.position);
            assert_eq!(text.needs_attention, stopped.needs_attention);
            assert_eq!(text.text.len(), 1);
            assert!(text.text[0].contains("stoppedAt: worker"));
            assert!(text.events.is_empty());
            let next = stage_batch("run", &run, text_view, Some(text.position)).unwrap();
            assert!(next.text.is_empty());
            assert_eq!(next.position, text.position);

            let detail_view = StageSnapshot {
                view: StageView::DetailedEvents,
                ..inactive
            };
            let detail = stage_batch("run", &run, detail_view, after).unwrap();
            assert_eq!(detail.position, stopped.position);
            assert_eq!(detail.events[0]["state"], "stopped");
            assert_eq!(detail.events[0]["stop"]["stoppedAt"], "worker");
            assert!(detail.text.is_empty());
        }
    }

    #[test]
    fn receipt_stop_can_be_delivered_before_the_first_journal_record() {
        let run = json!({ "workflow": "code-package" });
        let worker = json!({ "status": "stopped", "stoppedAt": "start worker" });
        let snapshot = StageSnapshot {
            worker: Some(&worker),
            ..StageSnapshot::default()
        };
        let stopped = stage_batch("run", &run, snapshot, None).unwrap();
        assert_eq!(kinds(&stopped), [("stopped", None, 0)]);
        assert_eq!(stopped.events[0]["stoppedAt"], "start worker");
        assert!(stopped.events[0]["at"].is_null());
        let next = stage_batch("run", &run, snapshot, Some(stopped.position)).unwrap();
        assert!(next.events.is_empty());
    }

    #[test]
    fn stop_after_an_unconfirmed_finish_is_visible_in_replay_and_at_baseline() {
        let run = json!({ "workflow": "code-package" });
        let records = journal(vec![
            json!({ "kind": "intent", "step": "write" }),
            json!({ "kind": "finished", "verdict": "approved" }),
            json!({ "kind": "stop", "step": "write", "stoppedAt": "close claim" }),
        ]);
        let claim_open = json!({ "verdict": "blocked", "claimLeftOpen": "claim.json" });
        let confirmed = json!({ "approved": true, "verdict": "approved" });
        for result in [None, Some(&claim_open)] {
            let replay = scan("run", &run, &records, result, START).unwrap();
            assert_eq!(
                kinds(&replay),
                [("stage", Some("writer"), 1), ("stopped", Some("writer"), 3)]
            );
            let baseline = scan("run", &run, &records, result, None).unwrap();
            assert_eq!(kinds(&baseline), [("stopped", Some("writer"), 3)]);
            for batch in [replay, baseline] {
                assert!(batch.needs_attention && !batch.position.finished);
                let pending = scan("run", &run, &records, result, Some(batch.position)).unwrap();
                assert!(pending.events.is_empty());
                assert_eq!(pending.position, batch.position);

                let finished = scan(
                    "run",
                    &run,
                    &records,
                    Some(&confirmed),
                    Some(pending.position),
                )
                .unwrap();
                assert_eq!(kinds(&finished), [("finished", Some("writer"), 2)]);
                assert!(finished.position.finished && !finished.needs_attention);
                assert_eq!(finished.position.seq, 3);
                let consumed = scan(
                    "run",
                    &run,
                    &records,
                    Some(&confirmed),
                    Some(finished.position),
                )
                .unwrap();
                assert!(consumed.events.is_empty());
            }
        }

        let replay = scan("run", &run, &records, Some(&confirmed), START).unwrap();
        assert_eq!(
            kinds(&replay),
            [
                ("stage", Some("writer"), 1),
                ("finished", Some("writer"), 2),
                ("stopped", Some("writer"), 3),
            ]
        );
    }

    #[test]
    fn stage_retry_counts_once_even_when_the_next_batch_starts_at_attempt_one() {
        let run = json!({ "workflow": "design-brief" });
        let records = journal(vec![
            json!({ "kind": "intent", "step": "plan", "attempt": 1 }),
            json!({ "kind": "done", "step": "replan", "attempt": 1 }),
            json!({ "kind": "sources", "step": "facts 1", "attempt": 1 }),
            json!({ "kind": "sources", "step": "facts 2", "attempt": 1 }),
            json!({ "kind": "stop", "step": "facts 2" }),
            json!({ "kind": "rerun", "step": "facts 2" }),
            json!({ "kind": "sources", "step": "facts 2", "attempt": 2 }),
            json!({ "kind": "done", "step": "facts 2", "attempt": 2 }),
            json!({ "kind": "sources", "step": "facts 3", "attempt": 1 }),
            json!({ "kind": "done", "step": "facts 3", "attempt": 1 }),
            json!({ "kind": "intent", "step": "draft", "attempt": 1 }),
        ]);
        let batch = scan("brief", &run, &records, None, START).unwrap();
        assert_eq!(
            kinds(&batch),
            [
                ("stage", Some("facts"), 1),
                ("stopped", Some("facts"), 5),
                ("stage", Some("facts"), 7),
                ("stage", Some("draft"), 11),
            ]
        );
        assert_eq!(batch.events[2]["attempt"], 2);
    }

    #[test]
    fn stage_writer_retry_uses_the_turn_attempt_instead_of_the_checkout_receipt_attempt() {
        let run = json!({ "workflow": "code-package" });
        let records = journal(vec![
            json!({ "kind": "done", "step": "checks 2.2", "round": 2, "attempt": 1 }),
            json!({ "kind": "waiting for the check slot", "checkStep": "setup fix 2.3", "holder": "another", "attempt": 1 }),
            json!({ "kind": "stop", "step": "fix 2.3" }),
            json!({ "kind": "rerun", "step": "fix 2.3" }),
            json!({ "kind": "writer prepared", "step": "fix 2.3", "round": 2, "attempt": 1 }),
            json!({ "kind": "writer turn started", "step": "fix 2.3", "round": 2, "attempt": 2 }),
            json!({ "kind": "done", "step": "fix 2.3 continue 1", "round": 2, "attempt": 1 }),
        ]);
        let batch = scan("repair", &run, &records, None, START).unwrap();
        assert_eq!(
            kinds(&batch),
            [
                ("stage", Some("checks"), 1),
                ("stopped", Some("writer"), 3),
                ("stage", Some("writer"), 5),
            ]
        );
        assert_eq!(batch.events[2]["attempt"], 2);
    }

    #[test]
    fn stage_generic_steps_keep_their_counters_and_coverage_marker() {
        let run = json!({ "workflow": "unknown" });
        let records = journal(vec![
            json!({ "kind": "intent", "step": "process 4.3" }),
            json!({ "kind": "done", "step": "process 4.3" }),
            json!({ "kind": "intent", "step": "process 5" }),
        ]);
        let batch = scan("run", &run, &records, None, START).unwrap();
        assert_eq!(
            kinds(&batch),
            [("stage", Some("process"), 1), ("stage", Some("process"), 3)]
        );
        assert_eq!(batch.events[0]["stageCoverage"], "generic");
        assert_eq!(batch.events[0]["round"], 4);
        assert_eq!(batch.events[0]["attempt"], 3);
    }
}

#[cfg(test)]
mod operator_recovery_pre_review {

    use crate::{
        checks,
        journal::{new_run_id, Journal},
        terminal_cli,
    };
    use serde_json::json;
    use std::{path::Path, process::Command};
    use zodchi_flow_code_package::status_fixtures::{StatusFixture, ID};

    const CHILD: &str = "ZODCHI_OPERATOR_RECOVERY_CHILD";

    #[test]
    fn operator_command_child() {
        let Ok(mode) = std::env::var(CHILD) else {
            return;
        };
        let id = std::env::var("ZODCHI_OPERATOR_RECOVERY_ID").unwrap();
        let args = if mode == "attention" {
            vec!["attention", "--operator"]
        } else {
            vec!["status", id.as_str(), "--operator"]
        };
        let (_, text) =
            terminal_cli(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).unwrap();
        println!("{}", text.unwrap());
    }

    fn command(home: &Path, id: &str, mode: &str) -> String {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "runs::operator_recovery_pre_review::operator_command_child",
                "--nocapture",
            ])
            .env(CHILD, mode)
            .env("ZODCHI_OPERATOR_RECOVERY_ID", id)
            .env("ZODCHI_HOME", home)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    }

    #[test]
    fn preflight_stop_offers_resume_on_both_operator_commands() {
        let home = checks::temp_dir("test", "operator-recovery").unwrap();
        let id = new_run_id();
        let mut journal = Journal::create(
            &home,
            &id,
            &json!({
                "workflow": "code-package", "version": "1", "inputs": {"args": {"label": "fixture"}}
            }),
        )
        .unwrap();
        journal
            .append(json!({"kind": "stop", "step": "verify full", "attempt": 1,
                "stoppedAt": "infrastructure at verify full",
                "what": "Verification environment is missing required tools: fixture-tool."
            }))
            .unwrap();
        for mode in ["status", "attention"] {
            let text = command(&home, &id, mode);
            assert!(
                text.contains("retryable_infrastructure (preflight)"),
                "{text}"
            );
            assert!(
                text.contains(&format!(
                    "Next: zodchi flow code-package --resume {id} --detach"
                )),
                "{text}"
            );
        }
        journal
            .append(
                json!({"kind": "intent", "step": "write", "attempt": 1, "effect": "gateway job"}),
            )
            .unwrap();
        journal
            .append(json!({"kind": "stop", "step": "verify full", "attempt": 1,
                "stoppedAt": "infrastructure at verify full",
                "what": "Verification environment is missing required tools: fixture-tool."
            }))
            .unwrap();
        for mode in ["status", "attention"] {
            let text = command(&home, &id, mode);
            assert!(text.contains("Reason: unknown_paid_effect"), "{text}");
            assert!(!text.contains("--resume"), "{text}");
        }
        checks::remove(&home);
    }

    #[test]
    fn scope_wait_and_rejected_answers_keep_owner_guidance() {
        let mut fixture = StatusFixture::scope();
        for mode in ["status", "attention"] {
            let text = command(&fixture.home, ID, mode);
            assert!(text.contains("Last evidence: owner wait at "), "{text}");
            assert!(
                text.contains(&format!(
                    "Next: zodchi flow reply {ID} --allow-files scope.json"
                )),
                "{text}"
            );
            assert!(!text.contains("--resume"), "{text}");
        }
        let mut rejected = fixture.receipt.clone();
        rejected["files"] = json!(["legacy.txt"]);
        fixture.journal.append(rejected).unwrap();
        for mode in ["status", "attention"] {
            let text = command(&fixture.home, ID, mode);
            assert!(text.contains("Last evidence: owner wait at "), "{text}");
            assert!(
                text.contains(&format!(
                    "Next: zodchi flow reply {ID} --allow-files scope.json"
                )),
                "{text}"
            );
        }
    }
}
