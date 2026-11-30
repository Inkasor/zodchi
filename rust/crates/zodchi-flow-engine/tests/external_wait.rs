use serde_json::{json, Value};
use std::{cell::Cell, collections::VecDeque, fs, path::PathBuf, rc::Rc, time::Duration};
use zodchi_flow_engine::{external_wait::{self, Clock, Observation, Probe, Wait}, input_common::args_digest, journal::Journal};
use zodchi_core::util::Result;

struct FakeClock { now: i128, sleeps: Vec<u64> }
impl Clock for FakeClock {
    fn now_ms(&self) -> i128 { self.now }
    fn sleep(&mut self, duration: Duration) {
        let ms = duration.as_millis() as u64;
        self.sleeps.push(ms);
        self.now += i128::from(ms);
    }
    fn jitter(&mut self, normal_ms: u64) -> u64 { normal_ms }
}
struct FakeProbe { observations: VecDeque<Observation>, timeouts: Vec<u64> }
impl Probe for FakeProbe {
    fn probe(&mut self, timeout: Duration) -> Result<Observation> {
        self.timeouts.push(timeout.as_millis() as u64);
        Ok(self.observations.pop_front().expect("unexpected probe"))
    }
}
fn fixture() -> (PathBuf, Journal, Value) {
    let home = std::env::temp_dir().join(format!("zodchi-wait-{:016x}", rand::random::<u64>()));
    let args = json!({"approved": true});
    let run = json!({"workflow": "example", "inputs": {"args": args, "argsSha256": args_digest(&args)}});
    let journal = Journal::create(&home, "run", &run).unwrap();
    (home, journal, run)
}
fn spec() -> Wait<'static> {
    Wait { key: "ci", target: json!({"repository": "owner/repo"}), stage: "checks",
        deadline: "1970-01-01T00:05:00Z", cap: Some("1970-01-01T00:10:00Z") }
}
fn pending(state: &str) -> Observation { Observation::Pending(json!({"job": state})) }

#[test]
fn progress_is_durable_and_identical_observations_do_not_write_ticks() {
    let (home, mut journal, _) = fixture();
    let _lock = journal.lock().unwrap();
    let mut clock = FakeClock { now: 0, sleeps: vec![] };
    let mut probe = FakeProbe { observations: VecDeque::from([
        pending("missing"), pending("queued"), pending("queued"), pending("running"),
        Observation::Satisfied(json!({"job": "green"})),
    ]), timeouts: vec![] };
    let result = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(result["stopReason"], "satisfied");
    assert_eq!(clock.sleeps, [20_000, 20_000, 40_000, 20_000]);
    assert_eq!(probe.timeouts, [300_000, 280_000, 260_000, 220_000, 200_000]);
    assert_eq!(journal.events().iter().map(|e| e["kind"].as_str().unwrap()).collect::<Vec<_>>(),
        ["provider wait entered", "provider wait changed", "provider wait changed", "provider wait changed", "provider wait exited"]);
    assert_eq!(external_wait::checkpoint(journal.events()).unwrap(), result);
    drop(_lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn retry_delays_are_honored_and_identical_provider_errors_are_coalesced() {
    let (home, mut journal, _) = fixture();
    let lock = journal.lock().unwrap();
    let mut clock = FakeClock { now: 0, sleeps: vec![] };
    let error = || Observation::Retryable {
        evidence: json!({"error": "rate limited"}), retry_after: Some(Duration::from_secs(75)),
    };
    let mut probe = FakeProbe { observations: VecDeque::from([
        error(), error(), Observation::Negative(json!({"job": "failed"})),
    ]), timeouts: vec![] };
    let result = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(clock.sleeps, [75_000, 75_000]);
    assert_eq!(probe.timeouts, [300_000, 225_000, 150_000]);
    assert_eq!(result["stopReason"], "negative");
    assert_eq!(journal.events().iter().filter(|event| event["kind"] == "provider wait changed").count(), 1);
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn terminal_observation_at_deadline_times_out_with_evidence() {
    struct SharedClock(Rc<Cell<i128>>);
    impl Clock for SharedClock {
        fn now_ms(&self) -> i128 { self.0.get() }
        fn sleep(&mut self, _: Duration) { panic!("unexpected sleep"); }
        fn jitter(&mut self, _: u64) -> u64 { panic!("unexpected jitter"); }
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
    let result = external_wait::run(&mut journal, &spec(), &mut LateProbe(time.clone()), &mut SharedClock(time)).unwrap();
    assert_eq!(result["stopReason"], "timed_out");
    assert_eq!(result["observation"], "satisfied");
    assert_eq!(result["evidence"], json!({"job": "green"}));
    assert_eq!(journal.events().last().unwrap()["kind"], "stop");
    assert_eq!(external_wait::checkpoint(journal.events()).unwrap(), result);
    assert!(!journal.events().iter().any(|event| event["kind"] == "provider wait exited"));
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}

#[test]
fn failed_probe_at_deadline_times_out_with_retained_evidence() {
    struct SharedClock(Rc<Cell<i128>>);
    impl Clock for SharedClock {
        fn now_ms(&self) -> i128 { self.0.get() }
        fn sleep(&mut self, duration: Duration) { self.0.set(self.0.get() + duration.as_millis() as i128); }
        fn jitter(&mut self, normal_ms: u64) -> u64 { normal_ms }
    }
    struct FailingProbe { time: Rc<Cell<i128>>, calls: u8 }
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
    let mut probe = FailingProbe { time: time.clone(), calls: 0 };
    let result = external_wait::run(&mut journal, &spec(), &mut probe, &mut SharedClock(time)).unwrap();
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
    let error = external_wait::checked_checkpoint(&[event]).unwrap_err().to_string();
    assert!(error.contains("provider wait changed"));
    assert!(error.contains("12"));
}

#[test]
fn expiry_clips_retry_delay_and_extension_is_checked_and_durable() {
    let (home, mut journal, run) = fixture();
    let lock = journal.lock().unwrap();
    let mut clock = FakeClock { now: 290_000, sleeps: vec![] };
    let mut probe = FakeProbe { observations: VecDeque::from([Observation::Retryable {
        evidence: json!({"error": "throttled"}), retry_after: Some(Duration::from_secs(30)),
    }]), timeouts: vec![] };
    let timed_out = external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(timed_out["stopReason"], "timed_out");
    assert_eq!(clock.sleeps, [10_000]);
    assert_eq!(probe.timeouts, [10_000]);
    assert!(external_wait::run(&mut journal, &Wait { key: "other", ..spec() }, &mut probe, &mut clock).is_err());
    let count = journal.events().len();
    external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert_eq!(journal.events().len(), count);
    let approval = json!({"waitExtension": {"runId": "run", "waitKey": "ci",
        "previousDeadline": "1970-01-01T00:05:00Z", "newDeadline": "1970-01-01T00:07:00Z"}});
    for (field, value) in [("runId", "other"), ("waitKey", "other"),
        ("previousDeadline", "1970-01-01T00:04:00Z"), ("newDeadline", "1970-01-01T00:04:00Z"),
        ("newDeadline", "1970-01-01T00:11:00Z")] {
        let mut invalid = approval.clone();
        invalid["waitExtension"][field] = json!(value);
        assert!(external_wait::approve_extension(&mut journal, &run, "run", &invalid, clock.now).is_err());
    }
    let mut bad_run = run.clone();
    bad_run["inputs"]["args"]["approved"] = json!(false);
    assert!(external_wait::approve_extension(&mut journal, &bad_run, "run", &approval, clock.now).is_err());
    assert!(external_wait::approve_extension(&mut journal, &run, "run", &approval, clock.now).unwrap());
    assert!(!external_wait::approve_extension(&mut journal, &run, "run", &approval, clock.now).unwrap());
    let mut overlapping = approval.clone();
    overlapping["waitExtension"]["newDeadline"] = json!("1970-01-01T00:08:00Z");
    assert!(external_wait::approve_extension(&mut journal, &run, "run", &overlapping, clock.now).is_err());
    drop(lock);
    let (mut journal, _) = Journal::open(&home, "run").unwrap();
    let lock = journal.lock().unwrap();
    journal.load().unwrap();
    assert_eq!(external_wait::checkpoint(journal.events()).unwrap()["deadline"], "1970-01-01T00:07:00Z");
    probe.observations.push_back(Observation::Satisfied(json!({"job": "green"})));
    external_wait::run(&mut journal, &spec(), &mut probe, &mut clock).unwrap();
    assert!(external_wait::approve_extension(&mut journal, &run, "run", &approval, clock.now).is_err());
    drop(lock);
    fs::remove_dir_all(home).unwrap();
}
