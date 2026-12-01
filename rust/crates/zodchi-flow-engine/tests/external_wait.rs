use serde_json::{json, Value};
use std::{cell::Cell, collections::VecDeque, fs, path::PathBuf, rc::Rc, time::Duration};
use zodchi_core::util::Result;
use zodchi_flow_engine::{
    external_wait::{self, Clock, Observation, Probe, Wait},
    input_common::args_digest,
    journal::Journal,
};

struct FakeClock {
    now: i128,
    sleeps: Vec<u64>,
}
impl Clock for FakeClock {
    fn now_ms(&self) -> i128 {
        self.now
    }
    fn sleep(&mut self, duration: Duration) {
        let ms = duration.as_millis() as u64;
        self.sleeps.push(ms);
        self.now += i128::from(ms);
    }
    fn jitter(&mut self, normal_ms: u64) -> u64 {
        normal_ms
    }
}
struct FakeProbe {
    observations: VecDeque<Observation>,
    timeouts: Vec<u64>,
}
impl Probe for FakeProbe {
    fn probe(&mut self, timeout: Duration) -> Result<Observation> {
        self.timeouts.push(timeout.as_millis() as u64);
        Ok(self.observations.pop_front().expect("unexpected probe"))
    }
}
fn fixture() -> (PathBuf, Journal, Value) {
    let home = std::env::temp_dir().join(format!("zodchi-wait-{:016x}", rand::random::<u64>()));
    let args = json!({"approved": true});
    let run =
        json!({"workflow": "example", "inputs": {"args": args, "argsSha256": args_digest(&args)}});
    let journal = Journal::create(&home, "run", &run).unwrap();
    (home, journal, run)
}
fn spec() -> Wait<'static> {
    Wait {
        key: "ci",
        target: json!({"repository": "owner/repo"}),
        stage: "checks",
        deadline: "1970-01-01T00:05:00Z",
        cap: Some("1970-01-01T00:10:00Z"),
    }
}
fn pending(state: &str) -> Observation {
    Observation::Pending(json!({"job": state}))
}

#[test]
fn progress_is_durable_and_identical_observations_do_not_write_ticks() {
    let (home, mut journal, _) = fixture();
    let _lock = journal.lock().unwrap();
    let mut clock = FakeClock {
        now: 0,
        sleeps: vec![],
    };
    let mut probe = FakeProbe {
        observations: VecDeque::from([
            pending("missing"),
            pending("queued"),
            pending("queued"),
            pending("running"),
            Observation::Satisfied(json!({"job": "green"})),
        ]),
        timeouts: vec![],
    };
    let result = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(result["stopReason"], "satisfied");
    assert_eq!(clock.sleeps, [20_000, 20_000, 40_000, 20_000]);
    assert_eq!(
        probe.timeouts,
        [300_000, 280_000, 260_000, 220_000, 200_000]
    );
    assert_eq!(
        journal
            .events()
            .iter()
            .map(|e| e["kind"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "provider wait entered",
            "provider wait changed",
            "provider wait changed",
            "provider wait changed",
            "provider wait exited"
        ]
    );
    assert_eq!(external_wait::checkpoint(journal.events()).unwrap(), result);
    drop(_lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn retry_delays_are_honored_and_identical_provider_errors_are_coalesced() {
    let (home, mut journal, _) = fixture();
    let lock = journal.lock().unwrap();
    let mut clock = FakeClock {
        now: 0,
        sleeps: vec![],
    };
    let error = || Observation::Retryable {
        evidence: json!({"error": "rate limited"}),
        retry_after: Some(Duration::from_secs(75)),
    };
    let mut probe = FakeProbe {
        observations: VecDeque::from([
            error(),
            error(),
            Observation::Negative(json!({"job": "failed"})),
        ]),
        timeouts: vec![],
    };
    let result = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(clock.sleeps, [75_000, 75_000]);
    assert_eq!(probe.timeouts, [300_000, 225_000, 150_000]);
    assert_eq!(result["stopReason"], "negative");
    assert_eq!(
        journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "provider wait changed")
            .count(),
        1
    );
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn terminal_observation_at_deadline_times_out_with_evidence() {
    struct SharedClock(Rc<Cell<i128>>);
    impl Clock for SharedClock {
        fn now_ms(&self) -> i128 {
            self.0.get()
        }
        fn sleep(&mut self, _: Duration) {
            panic!("unexpected sleep");
        }
        fn jitter(&mut self, _: u64) -> u64 {
            panic!("unexpected jitter");
        }
    }
    struct LateProbe(Rc<Cell<i128>>);
    impl Probe for LateProbe {
        fn probe(&mut self, timeout: Duration) -> Result<Observation> {
            assert_eq!(timeout, Duration::from_secs(300));
            self.0.set(300_000);
            Ok(Observation::Satisfied(json!({"job": "green"})))
        }
    }
    let (home, mut journal, _) = fixture();
    let lock = journal.lock().unwrap();
    let time = Rc::new(Cell::new(0));
    let result = external_wait::run(
        &mut journal,
        &spec(),
        &mut LateProbe(time.clone()),
        &mut SharedClock(time),
    )
    .unwrap();
    assert_eq!(result["stopReason"], "timed_out");
    assert_eq!(result["observation"], "satisfied");
    assert_eq!(result["evidence"], json!({"job": "green"}));
    assert_eq!(journal.events().last().unwrap()["kind"], "stop");
    assert_eq!(external_wait::checkpoint(journal.events()).unwrap(), result);
    assert!(!journal
        .events()
        .iter()
        .any(|event| event["kind"] == "provider wait exited"));
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn failed_probe_at_deadline_times_out_with_retained_evidence() {
    struct SharedClock(Rc<Cell<i128>>);
    impl Clock for SharedClock {
        fn now_ms(&self) -> i128 {
            self.0.get()
        }
        fn sleep(&mut self, duration: Duration) {
            self.0.set(self.0.get() + duration.as_millis() as i128);
        }
        fn jitter(&mut self, normal_ms: u64) -> u64 {
            normal_ms
        }
    }
    struct FailingProbe {
        time: Rc<Cell<i128>>,
        calls: u8,
    }
    impl Probe for FailingProbe {
        fn probe(&mut self, timeout: Duration) -> Result<Observation> {
            self.calls += 1;
            if self.calls == 1 {
                assert_eq!(timeout, Duration::from_secs(300));
                Ok(pending("running"))
            } else {
                assert_eq!(timeout, Duration::from_secs(280));
                self.time.set(300_000);
                zodchi_core::util::fail("provider probe failed")
            }
        }
    }
    let (home, mut journal, _) = fixture();
    let lock = journal.lock().unwrap();
    let time = Rc::new(Cell::new(0));
    let mut probe = FailingProbe {
        time: time.clone(),
        calls: 0,
    };
    let result =
        external_wait::run(&mut journal, &spec(), &mut probe, &mut SharedClock(time)).unwrap();
    assert_eq!(probe.calls, 2);
    assert_eq!(result["stopReason"], "timed_out");
    assert_eq!(result["observation"], "pending");
    assert_eq!(result["evidence"], json!({"job": "running"}));
    let stop = journal.events().last().unwrap();
    assert_eq!(stop["kind"], "stop");
    assert_eq!(stop["what"], "timed_out");
    assert_eq!(stop["providerWait"], result);
    assert_eq!(external_wait::checkpoint(journal.events()).unwrap(), result);
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn unrecognized_wait_record_is_reported() {
    let event = json!({"kind": "provider wait changed", "seq": 12, "providerWait": {
        "evidence": {"job": "unknown"}, "observation": "unknown"}});
    let error = external_wait::checked_checkpoint(&[event])
        .unwrap_err()
        .to_string();
    assert!(error.contains("provider wait changed"));
    assert!(error.contains("12"));
}

fn entry_record() -> Value {
    json!({"kind": "provider wait entered", "step": "checks", "providerWait": {
        "key": "ci", "target": {"repository": "owner/repo"}, "stage": "checks",
        "deadline": "1970-01-01T00:05:00Z", "initialDeadline": "1970-01-01T00:05:00Z",
        "cap": "1970-01-01T00:10:00Z", "evidence": null, "observation": null, "stopReason": null, "closed": false
    }})
}

fn transition(kind: &str, observation: Value, evidence: Value, reason: Value) -> Value {
    let mut wait = entry_record()["providerWait"].clone();
    wait["observation"] = observation;
    wait["evidence"] = evidence;
    wait["stopReason"] = reason.clone();
    let mut event = json!({"kind": kind, "step": "checks", "providerWait": wait});
    if kind == "provider wait exited" {
        event["reason"] = reason;
    }
    if kind == "stop" {
        event["stoppedAt"] = json!("provider wait");
        event["what"] = json!("timed_out");
        event["next"] = json!("resume");
    }
    event
}

#[test]
fn closure_preserves_the_wait_stop_reason() {
    for reason in ["satisfied", "negative", "fatal"] {
        let exit = transition(
            "provider wait exited",
            json!(reason),
            json!({"result": reason}),
            json!(reason),
        );
        let snapshot =
            external_wait::checked_checkpoint(&[entry_record(), exit, json!({"kind": "finished"})])
                .unwrap()
                .unwrap();
        assert_eq!(snapshot["stopReason"], reason);
        assert_eq!(snapshot["closed"], true);
    }
    let stop = transition("stop", Value::Null, Value::Null, json!("timed_out"));
    let snapshot =
        external_wait::checked_checkpoint(&[entry_record(), stop, json!({"kind": "closed"})])
            .unwrap()
            .unwrap();
    assert_eq!(snapshot["stopReason"], "timed_out");
    assert_eq!(snapshot["closed"], true);
    let snapshot = external_wait::checked_checkpoint(&[entry_record(), json!({"kind": "closed"})])
        .unwrap()
        .unwrap();
    assert!(snapshot["stopReason"].is_null());
    assert_eq!(snapshot["closed"], true);
    let mut next = entry_record();
    next["providerWait"]["key"] = json!("next");
    assert!(
        external_wait::checked_checkpoint(&[entry_record(), json!({"kind": "closed"}), next])
            .is_err()
    );
}

#[test]
fn closure_without_a_wait_refuses_entry_without_writing_or_probing() {
    for kind in ["finished", "closed"] {
        let (home, mut journal, _) = fixture();
        let lock = journal.lock().unwrap();
        journal.append(json!({"kind": kind})).unwrap();
        let events = journal.events().to_vec();
        let bytes = fs::read(journal.dir.join("events.jsonl")).unwrap();
        let mut clock = FakeClock {
            now: 0,
            sleeps: vec![],
        };
        let mut probe = FakeProbe {
            observations: VecDeque::new(),
            timeouts: vec![],
        };
        let error = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock)
            .unwrap_err()
            .to_string();
        assert!(error.contains("provider wait entered"), "{kind}: {error}");
        assert_eq!(journal.events(), events);
        assert_eq!(fs::read(journal.dir.join("events.jsonl")).unwrap(), bytes);
        assert!(probe.timeouts.is_empty());
        assert!(clock.sleeps.is_empty());
        let error = external_wait::checked_checkpoint(&[json!({"kind": kind}), entry_record()])
            .unwrap_err()
            .to_string();
        assert!(error.contains("provider wait entered"), "{kind}: {error}");
        drop(lock);
        drop(journal);
        fs::remove_dir_all(home).unwrap();
    }
}

#[test]
fn provider_wait_stop_without_payload_is_rejected_during_recovery() {
    let stop = json!({"kind": "stop", "stoppedAt": "provider wait", "what": "timed_out", "next": "resume"});
    for events in [vec![stop.clone()], vec![entry_record(), stop.clone()]] {
        let error = external_wait::checked_checkpoint(&events)
            .unwrap_err()
            .to_string();
        assert!(error.contains("stop"), "{error}");
        assert!(error.contains(&stop.to_string()), "{error}");
        let mut state = external_wait::Checkpoint::default();
        for event in &events[..events.len() - 1] {
            state.advance(event).unwrap();
        }
        let error = state
            .advance(events.last().unwrap())
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("stop") && error.contains(&stop.to_string()),
            "{error}"
        );
    }
    assert!(external_wait::checked_checkpoint(&[
        entry_record(),
        json!({"kind": "stop", "stoppedAt": "another step"})
    ])
    .is_ok());
}

#[test]
fn recovery_transition_table_covers_every_state_and_record_kind() {
    let entry = entry_record();
    let mut next = entry.clone();
    next["providerWait"]["key"] = json!("next");
    let change = transition(
        "provider wait changed",
        json!("pending"),
        json!({"job": "running"}),
        Value::Null,
    );
    let exit = transition(
        "provider wait exited",
        json!("satisfied"),
        json!({}),
        json!("satisfied"),
    );
    let stop = transition("stop", Value::Null, Value::Null, json!("timed_out"));
    let extension = json!({"kind": "provider wait extended", "step": "checks", "key": "ci",
        "previousDeadline": "1970-01-01T00:05:00Z", "newDeadline": "1970-01-01T00:07:00Z",
        "approvalSha256": "a".repeat(64)});
    let states = [
        ("missing", vec![], [true, false, false, false, false]),
        (
            "waiting",
            vec![entry.clone()],
            [false, true, true, true, false],
        ),
        (
            "timed out",
            vec![entry.clone(), stop.clone()],
            [false, false, false, false, true],
        ),
        (
            "ended",
            vec![entry.clone(), exit.clone()],
            [true, false, false, false, false],
        ),
        (
            "closed",
            vec![entry.clone(), json!({"kind": "finished"})],
            [false, false, false, false, false],
        ),
    ];
    for (name, prefix, accepted) in states {
        for (index, record) in [&next, &change, &exit, &stop, &extension]
            .into_iter()
            .enumerate()
        {
            let mut events = prefix.clone();
            events.push(record.clone());
            let result = external_wait::checked_checkpoint(&events);
            if accepted[index] {
                let wait = result.unwrap().unwrap();
                match index {
                    0 => assert_eq!(wait["key"], "next"),
                    1 => assert_eq!(wait["observation"], "pending"),
                    2 => assert_eq!(wait["stopReason"], "satisfied"),
                    3 => assert_eq!(wait["stopReason"], "timed_out"),
                    4 => {
                        assert_eq!(wait["deadline"], "1970-01-01T00:07:00Z");
                        assert!(wait["stopReason"].is_null());
                    }
                    _ => unreachable!(),
                }
            } else {
                let error = result.unwrap_err().to_string();
                assert!(
                    error.contains(record["kind"].as_str().unwrap()),
                    "{name}: {error}"
                );
                assert!(error.contains(&record.to_string()), "{name}: {error}");
            }
        }
    }
    // The same key resumes its terminal checkpoint; run never writes a new entry for it.
    assert!(external_wait::checked_checkpoint(&[entry.clone(), exit, entry.clone()]).is_err());
    for reason in ["satisfied", "negative", "fatal", "unknown"] {
        let mut bad = stop.clone();
        bad["providerWait"]["stopReason"] = json!(reason);
        let error = external_wait::checked_checkpoint(&[entry.clone(), bad.clone()])
            .unwrap_err()
            .to_string();
        assert!(error.contains("stop") && error.contains(&bad.to_string()));
    }
    let mut retryable = change;
    retryable["providerWait"]["observation"] = json!("retryable");
    assert_eq!(
        external_wait::checked_checkpoint(&[entry, retryable])
            .unwrap()
            .unwrap()["observation"],
        "retryable"
    );
}

#[test]
fn extension_approval_and_recovery_share_validation() {
    use zodchi_core::util::sha256_hex;
    let stop = transition("stop", Value::Null, Value::Null, json!("timed_out"));
    // Invalid previous timestamps also fail the current-deadline equality rule.
    let cases = [
        (
            "valid",
            "ci",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:07:00Z",
            "timed_out",
            true,
        ),
        (
            "at cap",
            "ci",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:10:00Z",
            "timed_out",
            true,
        ),
        (
            "key",
            "other",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:07:00Z",
            "timed_out",
            false,
        ),
        (
            "waiting",
            "ci",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:07:00Z",
            "waiting",
            false,
        ),
        (
            "closed",
            "ci",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:07:00Z",
            "closed",
            false,
        ),
        (
            "stale",
            "ci",
            "1970-01-01T00:04:00Z",
            "1970-01-01T00:07:00Z",
            "timed_out",
            false,
        ),
        (
            "bad previous",
            "ci",
            "invalid",
            "1970-01-01T00:07:00Z",
            "timed_out",
            false,
        ),
        (
            "bad new",
            "ci",
            "1970-01-01T00:05:00Z",
            "invalid",
            "timed_out",
            false,
        ),
        (
            "equal",
            "ci",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:05:00Z",
            "timed_out",
            false,
        ),
        (
            "earlier",
            "ci",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:04:00Z",
            "timed_out",
            false,
        ),
        (
            "cap",
            "ci",
            "1970-01-01T00:05:00Z",
            "1970-01-01T00:11:00Z",
            "timed_out",
            false,
        ),
    ];
    for (name, key, previous, new, phase, expected) in cases {
        let (home, mut journal, run) = fixture();
        let lock = journal.lock().unwrap();
        journal.append(entry_record()).unwrap();
        if phase != "waiting" {
            journal.append(stop.clone()).unwrap();
        }
        if phase == "closed" {
            journal.append(json!({"kind": "closed"})).unwrap();
        }
        let approval = json!({"waitExtension": {"runId": "run", "waitKey": key,
            "previousDeadline": previous, "newDeadline": new}});
        let record = json!({"kind": "provider wait extended", "step": "checks", "key": key,
            "previousDeadline": previous, "newDeadline": new, "approvalSha256": sha256_hex(approval.to_string())});
        let mut events = journal.events().to_vec();
        events.push(record);
        let recovered = external_wait::checked_checkpoint(&events).is_ok();
        let approved =
            external_wait::approve_extension(&mut journal, &run, "run", &approval, 0).is_ok();
        assert_eq!(recovered, expected, "recovery: {name}");
        assert_eq!(approved, expected, "approval: {name}");
        if expected {
            assert_eq!(
                external_wait::checked_checkpoint(journal.events())
                    .unwrap()
                    .unwrap()["deadline"],
                new
            );
        }
        drop(lock);
        drop(journal);
        fs::remove_dir_all(home).unwrap();
    }
    // The approval writer always computes this digest; recovery must reject shapes it cannot emit.
    for digest in [
        Value::Null,
        json!(""),
        json!("A".repeat(64)),
        json!("g".repeat(64)),
        json!("a".repeat(63)),
    ] {
        let record = json!({"kind": "provider wait extended", "step": "checks", "key": "ci", "previousDeadline": "1970-01-01T00:05:00Z",
            "newDeadline": "1970-01-01T00:07:00Z", "approvalSha256": digest});
        let error =
            external_wait::checked_checkpoint(&[entry_record(), stop.clone(), record.clone()])
                .unwrap_err()
                .to_string();
        assert!(error.contains("provider wait extended") && error.contains(&record.to_string()));
    }
    let missing = json!({"kind": "provider wait extended", "step": "checks", "key": "ci", "previousDeadline": "1970-01-01T00:05:00Z",
        "newDeadline": "1970-01-01T00:07:00Z"});
    assert!(external_wait::checked_checkpoint(&[entry_record(), stop, missing]).is_err());
}

#[test]
fn closed_wait_rejects_extension_and_continuation() {
    let (home, mut journal, run) = fixture();
    let lock = journal.lock().unwrap();
    let mut clock = FakeClock {
        now: 300_000,
        sleeps: vec![],
    };
    let mut probe = FakeProbe {
        observations: VecDeque::new(),
        timeouts: vec![],
    };
    external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    journal.append(json!({"kind": "closed"})).unwrap();
    let approval = json!({"waitExtension": {"runId": "run", "waitKey": "ci",
        "previousDeadline": "1970-01-01T00:05:00Z", "newDeadline": "1970-01-01T00:07:00Z"}});
    let error = external_wait::approve_extension(&mut journal, &run, "run", &approval, clock.now)
        .unwrap_err()
        .to_string();
    assert!(error.contains("The checkpoint is closed or its previous deadline is stale."));
    let error = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock)
        .unwrap_err()
        .to_string();
    assert!(error.contains("The provider wait checkpoint is closed."));
    assert!(probe.timeouts.is_empty());
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn invalid_wait_records_are_rejected_with_the_offending_kind_and_json() {
    let change = transition(
        "provider wait changed",
        json!("pending"),
        json!({}),
        Value::Null,
    );
    let exit = transition(
        "provider wait exited",
        json!("satisfied"),
        json!({}),
        json!("satisfied"),
    );
    let stop = transition("stop", Value::Null, Value::Null, json!("timed_out"));
    let extension = json!({"kind": "provider wait extended", "step": "checks", "key": "ci",
        "previousDeadline": "1970-01-01T00:05:00Z", "newDeadline": "1970-01-01T00:07:00Z",
        "approvalSha256": "a".repeat(64)});
    let mut cases: Vec<Vec<Value>> = vec![];
    for record in [&change, &exit, &stop, &extension] {
        cases.push(vec![record.clone()]);
        let mut foreign = record.clone();
        if foreign["kind"] == "provider wait extended" {
            foreign["key"] = json!("other");
        } else {
            foreign["providerWait"]["key"] = json!("other");
        }
        if foreign["kind"] == "provider wait extended" {
            cases.push(vec![entry_record(), stop.clone(), foreign]);
        } else {
            cases.push(vec![entry_record(), foreign]);
        }
    }
    let mut stale = extension.clone();
    stale["previousDeadline"] = json!("1970-01-01T00:04:00Z");
    cases.push(vec![entry_record(), stop.clone(), stale]);
    cases.push(vec![entry_record(), extension.clone()]);
    cases.push(vec![
        entry_record(),
        stop.clone(),
        json!({"kind": "closed"}),
        extension,
    ]);
    let mut malformed = entry_record();
    malformed["providerWait"]["deadline"] = json!({});
    cases.push(vec![malformed]);
    for events in cases {
        let offending = events.last().unwrap();
        let error = external_wait::checked_checkpoint(&events)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(offending["kind"].as_str().unwrap()),
            "{error}"
        );
        assert!(error.contains(&offending.to_string()), "{error}");
        assert!(external_wait::checkpoint(&events).is_none());
    }
}

#[test]
fn recovery_rejects_deadline_and_stage_mismatches() {
    let mut entry = entry_record();
    entry["providerWait"]["deadline"] = json!("1970-01-01T00:11:00Z");
    entry["providerWait"]["initialDeadline"] = entry["providerWait"]["deadline"].clone();
    let mut cases = vec![vec![entry]];
    for record in [
        transition(
            "provider wait changed",
            json!("pending"),
            json!({}),
            Value::Null,
        ),
        transition(
            "provider wait exited",
            json!("satisfied"),
            json!({}),
            json!("satisfied"),
        ),
        transition("stop", Value::Null, Value::Null, json!("timed_out")),
    ] {
        let mut bad_stage = record.clone();
        bad_stage["providerWait"]["stage"] = json!("other");
        cases.push(vec![entry_record(), bad_stage]);
        let mut bad_step = record;
        bad_step["step"] = json!("other");
        cases.push(vec![entry_record(), bad_step]);
    }
    for events in cases {
        let record = events.last().unwrap();
        let error = external_wait::checked_checkpoint(&events)
            .unwrap_err()
            .to_string();
        assert!(error.contains(record["kind"].as_str().unwrap()), "{error}");
        assert!(error.contains(&record.to_string()), "{error}");
    }
}

#[test]
fn expiry_clips_retry_delay_and_extension_is_checked_and_durable() {
    let (home, mut journal, run) = fixture();
    let lock = journal.lock().unwrap();
    let mut clock = FakeClock {
        now: 290_000,
        sleeps: vec![],
    };
    let mut probe = FakeProbe {
        observations: VecDeque::from([Observation::Retryable {
            evidence: json!({"error": "throttled"}),
            retry_after: Some(Duration::from_secs(30)),
        }]),
        timeouts: vec![],
    };
    let timed_out = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(timed_out["stopReason"], "timed_out");
    assert_eq!(clock.sleeps, [10_000]);
    assert_eq!(probe.timeouts, [10_000]);
    assert!(external_wait::run(
        &mut journal,
        &Wait {
            key: "other",
            ..spec()
        },
        &mut probe,
        &mut clock
    )
    .is_err());
    let count = journal.events().len();
    external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(journal.events().len(), count);
    let approval = json!({"waitExtension": {"runId": "run", "waitKey": "ci",
        "previousDeadline": "1970-01-01T00:05:00Z", "newDeadline": "1970-01-01T00:07:00Z"}});
    for (field, value) in [
        ("runId", "other"),
        ("waitKey", "other"),
        ("previousDeadline", "1970-01-01T00:04:00Z"),
        ("newDeadline", "1970-01-01T00:04:00Z"),
        ("newDeadline", "1970-01-01T00:11:00Z"),
    ] {
        let mut invalid = approval.clone();
        invalid["waitExtension"][field] = json!(value);
        assert!(
            external_wait::approve_extension(&mut journal, &run, "run", &invalid, clock.now)
                .is_err()
        );
    }
    let mut bad_run = run.clone();
    bad_run["inputs"]["args"]["approved"] = json!(false);
    assert!(
        external_wait::approve_extension(&mut journal, &bad_run, "run", &approval, clock.now)
            .is_err()
    );
    assert!(
        external_wait::approve_extension(&mut journal, &run, "run", &approval, clock.now).unwrap()
    );
    assert!(
        !external_wait::approve_extension(&mut journal, &run, "run", &approval, clock.now).unwrap()
    );
    let mut overlapping = approval.clone();
    overlapping["waitExtension"]["newDeadline"] = json!("1970-01-01T00:08:00Z");
    assert!(
        external_wait::approve_extension(&mut journal, &run, "run", &overlapping, clock.now)
            .is_err()
    );
    drop(lock);
    let (mut journal, _) = Journal::open(&home, "run").unwrap();
    let lock = journal.lock().unwrap();
    journal.load().unwrap();
    assert_eq!(
        external_wait::checkpoint(journal.events()).unwrap()["deadline"],
        "1970-01-01T00:07:00Z"
    );
    probe
        .observations
        .push_back(Observation::Satisfied(json!({"job": "green"})));
    external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert!(
        external_wait::approve_extension(&mut journal, &run, "run", &approval, clock.now).is_err()
    );
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}
