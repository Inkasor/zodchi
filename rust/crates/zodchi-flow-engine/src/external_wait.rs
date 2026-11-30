//! Durable, provider-neutral waits. Callers hold the run lock and load the journal.
//!
//! A probe must enforce the supplied timeout on all of its provider requests and
//! return normalized evidence without observation timestamps or volatile fields.

use crate::{input_common::args_match, journal::Journal};
use serde_json::{json, Value};
use std::time::Duration;
use zodchi_core::util::{fail, now_ms, parse_iso_ms, sha256_hex, Result};

const ENTRY: &str = "provider wait entered";
const CHANGE: &str = "provider wait changed";
const EXTENSION: &str = "provider wait extended";
const EXIT: &str = "provider wait exited";

/// A provider adapter classifies the outcome and supplies stable, public evidence.
pub enum Observation {
    Pending(Value),
    Satisfied(Value),
    Negative(Value),
    Retryable { evidence: Value, retry_after: Option<Duration> },
    Fatal(Value),
}

pub trait Probe {
    fn probe(&mut self, timeout: Duration) -> Result<Observation>;
}

pub trait Clock {
    fn now_ms(&self) -> i128;
    fn sleep(&mut self, duration: Duration);
    /// A jittered delay for the given normal backoff, in milliseconds.
    fn jitter(&mut self, normal_ms: u64) -> u64;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now_ms(&self) -> i128 { now_ms() }
    fn sleep(&mut self, duration: Duration) { std::thread::sleep(duration); }
    fn jitter(&mut self, normal_ms: u64) -> u64 {
        // Start at 20 seconds and keep the normal two-minute cap.
        (normal_ms * (100 + u64::from(rand::random::<u8>()) % 21) / 100).min(120_000)
    }
}

/// `deadline` and optional `cap` are absolute RFC 3339 timestamps.
pub struct Wait<'a> {
    pub key: &'a str,
    pub target: Value,
    pub stage: &'a str,
    pub deadline: &'a str,
    pub cap: Option<&'a str>,
}

fn timestamp(value: &Value) -> Option<i128> { value.as_str().and_then(parse_iso_ms) }

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitState { Missing, Waiting, TimedOut, Ended, Closed }

fn wait_state(wait: Option<&Value>, closed: bool) -> WaitState {
    if closed { return WaitState::Closed; }
    match wait {
        None => WaitState::Missing,
        Some(wait) if wait["stopReason"].is_null() => WaitState::Waiting,
        Some(wait) if wait["stopReason"] == "timed_out" => WaitState::TimedOut,
        Some(_) => WaitState::Ended,
    }
}

enum ExtensionError { Key, State, Timestamp, Deadline, Digest }

// Used both before writing an approval and when replaying it, without a clock.
fn validate_extension(wait: &Value, key: &Value, previous: &Value, new: &Value, digest: &Value) -> std::result::Result<(), ExtensionError> {
    if key != &wait["key"] { return Err(ExtensionError::Key); }
    if wait_state(Some(wait), wait["closed"] == true) != WaitState::TimedOut || previous != &wait["deadline"] {
        return Err(ExtensionError::State);
    }
    let (Some(old_ms), Some(new_ms)) = (timestamp(previous), timestamp(new)) else {
        return Err(ExtensionError::Timestamp);
    };
    if new_ms <= old_ms || timestamp(&wait["cap"]).is_some_and(|cap| new_ms > cap) {
        return Err(ExtensionError::Deadline);
    }
    if digest.as_str().is_none_or(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))) {
        return Err(ExtensionError::Digest);
    }
    Ok(())
}

/// Recover the latest checkpoint, including its last normalized evidence.
pub fn checkpoint(events: &[Value]) -> Option<Value> {
    checked_checkpoint(events).ok().flatten()
}

/// Reject unrecognized provider-wait records rather than reconstructing incomplete state.
pub fn checked_checkpoint(events: &[Value]) -> Result<Option<Value>> {
    let mut state: Option<Value> = None;
    let mut closed = false;
    for event in events {
        let kind = event["kind"].as_str();
        let phase = wait_state(state.as_ref(), closed);
        match (phase, kind) {
            (_, Some("finished" | "closed")) => {
                closed = true;
                if let Some(wait) = state.as_mut() { wait["closed"] = json!(true); }
            }
            (WaitState::Missing | WaitState::Ended, Some(ENTRY)) => {
                let record = &event["providerWait"];
                if record["key"].as_str().is_none_or(str::is_empty)
                    || record["stage"].as_str().is_none_or(str::is_empty)
                    || timestamp(&record["deadline"]).is_none()
                    || record["initialDeadline"] != record["deadline"]
                    || record["target"].is_null() || record.get("cap").is_none()
                    || (!record["cap"].is_null() && timestamp(&record["cap"]).is_none())
                    || record.get("evidence") != Some(&Value::Null)
                    || record.get("observation") != Some(&Value::Null)
                    || record.get("stopReason") != Some(&Value::Null)
                    || state.as_ref().is_some_and(|wait| wait["key"] == record["key"]) {
                    return fail(format!("Unrecognized provider wait entered record: {event}"));
                }
                let mut wait = record.clone();
                wait["closed"] = json!(false);
                state = Some(wait);
            }
            (WaitState::Waiting, Some(CHANGE)) => {
                if state.as_ref().is_none_or(|wait| event["providerWait"]["key"] != wait["key"])
                    || !matches!(event["providerWait"]["observation"].as_str(), Some("pending" | "retryable"))
                    || event["providerWait"].get("evidence").is_none() {
                    return fail(format!("Unrecognized provider wait changed record: {event}"));
                }
                if let Some(wait) = state.as_mut() {
                    wait["evidence"] = event["providerWait"]["evidence"].clone();
                    wait["observation"] = event["providerWait"]["observation"].clone();
                }
            }
            (WaitState::TimedOut, Some(EXTENSION)) => {
                let Some(wait) = state.as_mut() else { return fail(format!("Unrecognized provider wait extended record: {event}")); };
                if validate_extension(wait, &event["key"], &event["previousDeadline"], &event["newDeadline"], &event["approvalSha256"]).is_err() {
                    return fail(format!("Unrecognized provider wait extended record: {event}"));
                }
                wait["deadline"] = event["newDeadline"].clone();
                wait["stopReason"] = Value::Null;
            }
            (WaitState::Waiting, Some(EXIT)) => {
                let record = &event["providerWait"];
                if state.as_ref().is_none_or(|wait| record["key"] != wait["key"])
                    || !matches!(record["stopReason"].as_str(), Some("satisfied" | "negative" | "fatal"))
                    || record["observation"] != record["stopReason"] || record.get("evidence").is_none() {
                    return fail(format!("Unrecognized provider wait exited record: {event}"));
                }
                if let Some(wait) = state.as_mut() {
                    wait["evidence"] = record["evidence"].clone();
                    wait["observation"] = record["observation"].clone();
                    wait["stopReason"] = record["stopReason"].clone();
                }
            }
            (WaitState::Waiting, Some("stop")) if event.get("providerWait").is_some() => {
                if !event["providerWait"].is_object()
                    || state.as_ref().is_none_or(|wait| event["providerWait"]["key"] != wait["key"])
                    || event["providerWait"]["stopReason"] != "timed_out" {
                    return fail(format!("Unrecognized stop record: {event}"));
                }
                if let Some(wait) = state.as_mut() {
                    for field in ["evidence", "observation"] {
                        if let Some(value) = event["providerWait"].get(field) {
                            wait[field] = value.clone();
                        }
                    }
                    wait["stopReason"] = event["providerWait"]["stopReason"].clone();
                }
            }
            (_, Some(ENTRY | CHANGE | EXTENSION | EXIT)) => return fail(format!("Unrecognized {} record: {event}", kind.unwrap())),
            (_, Some("stop")) if event.get("providerWait").is_some() => return fail(format!("Unrecognized stop record: {event}")),
            _ => {}
        }
    }
    Ok(state)
}

/// Apply an operator-supplied extension under the run lock, after `journal.load()`.
/// The digest covers the complete approval object, not provider output.
pub fn approve_extension(
    journal: &mut Journal, run: &Value, run_id: &str, approval: &Value, now: i128,
) -> Result<bool> {
    if !run["inputs"]["argsSha256"].is_string()
        || !args_match(&run["inputs"], &run["inputs"]["args"]) {
        return fail("The original args do not match their recorded digest.");
    }
    let extension = &approval["waitExtension"];
    let Some(wait) = checked_checkpoint(journal.events())? else { return fail("No provider wait checkpoint."); };
    let digest = sha256_hex(approval.to_string());
    let previous = &extension["previousDeadline"];
    let new = &extension["newDeadline"];
    if extension["runId"] != run_id {
        return fail("The wait extension names another run or wait.");
    }
    if let Some(last) = journal.events().iter().rev().find(|event| event["kind"] == EXTENSION) {
        if wait["closed"] != true && extension["waitKey"] == wait["key"]
            && last["approvalSha256"] == digest && last["previousDeadline"] == *previous
            && last["newDeadline"] == *new && wait["deadline"] == *new
            && (wait["stopReason"].is_null() || wait["stopReason"] == "timed_out") {
            return Ok(false);
        }
    }
    match validate_extension(&wait, &extension["waitKey"], previous, new, &json!(digest)) {
        Ok(()) => {}
        Err(ExtensionError::Key) => return fail("The wait extension names another run or wait."),
        Err(ExtensionError::State) => return fail("The checkpoint is closed or its previous deadline is stale."),
        Err(ExtensionError::Timestamp) => return fail("The wait extension deadlines must be RFC 3339 timestamps."),
        Err(ExtensionError::Deadline | ExtensionError::Digest) => return fail("The new wait deadline is expired, not later, or exceeds the enclosing cap."),
    }
    if timestamp(new).is_some_and(|new_ms| new_ms <= now) {
        return fail("The new wait deadline is expired, not later, or exceeds the enclosing cap.");
    }
    journal.append(json!({ "kind": EXTENSION, "step": wait["stage"], "key": wait["key"],
        "previousDeadline": previous, "newDeadline": new, "approvalSha256": digest }))?;
    Ok(true)
}

/// Run the wait with an already locked and loaded journal. A timeout is a resumable stop.
pub fn run<P: Probe, C: Clock>(
    journal: &mut Journal, spec: &Wait<'_>, probe: &mut P, clock: &mut C,
) -> Result<Value> {
    let Some(initial_deadline) = parse_iso_ms(spec.deadline) else { return fail("Invalid wait deadline."); };
    if spec.key.is_empty() || spec.stage.is_empty() || spec.target.is_null()
        || spec.cap.is_some_and(|cap| parse_iso_ms(cap).is_none_or(|cap| initial_deadline > cap)) {
        return fail("Invalid provider wait checkpoint.");
    }
    let prior = checked_checkpoint(journal.events())?;
    if prior.as_ref().is_some_and(|wait| wait["closed"] == true) {
        return fail("The provider wait checkpoint is closed.");
    }
    let prior = prior.filter(|prior| {
        prior["key"] == spec.key || prior["stopReason"].is_null() || prior["stopReason"] == "timed_out"
    });
    let mut wait = if let Some(prior) = prior {
        if prior["key"] != spec.key || prior["target"] != spec.target || prior["stage"] != spec.stage
            || prior["cap"] != json!(spec.cap) || prior["initialDeadline"] != spec.deadline {
            return fail("A different provider wait checkpoint is already recorded.");
        }
        match prior["stopReason"].as_str() {
            Some("satisfied" | "negative" | "fatal") => return Ok(prior),
            Some("timed_out") => {}
            Some(_) => return fail("The provider wait checkpoint is closed."),
            None if !prior["stopReason"].is_null() => return fail("The provider wait checkpoint is closed."),
            None => {}
        }
        prior
    } else {
        let wait = json!({ "key": spec.key, "target": spec.target, "stage": spec.stage,
            "deadline": spec.deadline, "initialDeadline": spec.deadline, "cap": spec.cap,
            "evidence": null, "observation": null, "stopReason": null, "closed": false });
        journal.append(json!({ "kind": ENTRY, "step": spec.stage, "providerWait": wait }))?;
        wait
    };
    let Some(deadline) = timestamp(&wait["deadline"]) else { return fail("Invalid recorded wait deadline."); };
    if wait["stopReason"] == "timed_out" { return Ok(wait); }
    let mut backoff = 20_000u64;
    let mut expired_after_probe = false;
    loop {
        let remaining = deadline.saturating_sub(clock.now_ms());
        if expired_after_probe || remaining <= 0 {
            wait["stopReason"] = json!("timed_out");
            let id = journal.dir.file_name().and_then(|name| name.to_str()).unwrap_or("");
            let run = journal.read_value("run.json").unwrap_or(Value::Null);
            let workflow = run["workflow"].as_str().unwrap_or("<workflow>");
            let instruction = format!("zodchi flow {workflow} --resume {id} --resume-approval <file.json> [--detach]");
            journal.append(json!({ "kind": "stop", "step": spec.stage, "stoppedAt": "provider wait",
                "what": "timed_out", "next": instruction, "providerWait": wait }))?;
            return Ok(wait);
        }
        let timeout = Duration::from_millis(u64::try_from(remaining).unwrap_or(u64::MAX));
        let result = probe.probe(timeout);
        let expired = clock.now_ms() >= deadline;
        if expired && result.is_err() {
            expired_after_probe = true;
            continue;
        }
        let (kind, evidence, retry_after, exit) = match result? {
            Observation::Pending(e) => ("pending", e, None, None),
            Observation::Satisfied(e) => ("satisfied", e, None, Some("satisfied")),
            Observation::Negative(e) => ("negative", e, None, Some("negative")),
            Observation::Retryable { evidence, retry_after } => ("retryable", evidence, retry_after, None),
            Observation::Fatal(e) => ("fatal", e, None, Some("fatal")),
        };
        let changed = wait["evidence"] != evidence || wait["observation"] != kind;
        wait["evidence"] = evidence;
        wait["observation"] = json!(kind);
        // A probe can finish after its request timeout; the absolute deadline wins.
        if expired {
            expired_after_probe = true;
            continue;
        }
        if let Some(reason) = exit {
            wait["stopReason"] = json!(reason);
            journal.append(json!({ "kind": EXIT, "step": spec.stage, "reason": reason, "providerWait": wait }))?;
            return Ok(wait);
        }
        if changed {
            journal.append(json!({ "kind": CHANGE, "step": spec.stage, "providerWait": wait }))?;
            if kind == "pending" { backoff = 20_000; }
        }
        let remaining = deadline.saturating_sub(clock.now_ms()).max(0);
        let delay = retry_after.map(|delay| u64::try_from(delay.as_millis()).unwrap_or(u64::MAX))
            .unwrap_or_else(|| clock.jitter(backoff).min(120_000));
        clock.sleep(Duration::from_millis(delay.min(u64::try_from(remaining).unwrap_or(u64::MAX))));
        backoff = backoff.saturating_mul(2).min(120_000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct FakeClock;
    impl Clock for FakeClock {
        fn now_ms(&self) -> i128 { 0 }
        fn sleep(&mut self, _: Duration) { panic!("unexpected sleep"); }
        fn jitter(&mut self, _: u64) -> u64 { panic!("unexpected jitter"); }
    }

    struct OneProbe(Option<Observation>);
    impl Probe for OneProbe {
        fn probe(&mut self, _: Duration) -> Result<Observation> {
            Ok(self.0.take().expect("unexpected probe"))
        }
    }

    #[test]
    fn terminal_checkpoint_recovers_after_reopening_without_probing_or_writing() {
        for reason in ["satisfied", "negative", "fatal"] {
            let home = std::env::temp_dir().join(format!("zodchi-wait-recovery-{:016x}", rand::random::<u64>()));
            let mut journal = Journal::create(&home, "run", &json!({"workflow": "example"})).unwrap();
            let lock = journal.lock().unwrap();
            let spec = Wait { key: "ci", target: json!({"repository": "owner/repo"}), stage: "checks",
                deadline: "1970-01-01T00:05:00Z", cap: Some("1970-01-01T00:10:00Z") };
            let evidence = json!({"result": reason});
            let observation = match reason {
                "satisfied" => Observation::Satisfied(evidence),
                "negative" => Observation::Negative(evidence),
                _ => Observation::Fatal(evidence),
            };
            let mut clock = FakeClock;
            let expected = run(&mut journal, &spec, &mut OneProbe(Some(observation)), &mut clock).unwrap();
            assert_eq!(expected["stopReason"], reason);
            let events = journal.events().to_vec();
            assert_eq!(events.iter().map(|event| event["kind"].as_str().unwrap()).collect::<Vec<_>>(),
                [ENTRY, EXIT]);
            assert_eq!(events[1]["providerWait"]["evidence"], json!({"result": reason}));
            assert_eq!(events[1]["providerWait"]["stopReason"], reason);
            drop(lock);
            drop(journal);

            let (mut journal, _) = Journal::open(&home, "run").unwrap();
            let lock = journal.lock().unwrap();
            journal.load().unwrap();
            let mut no_probe = OneProbe(None);
            assert_eq!(run(&mut journal, &spec, &mut no_probe, &mut clock).unwrap(), expected);
            assert_eq!(journal.events(), events);
            let different = Wait { target: json!({"repository": "other/repo"}), ..spec };
            assert!(run(&mut journal, &different, &mut no_probe, &mut clock).is_err());
            assert_eq!(journal.events(), events);
            journal.append(json!({"kind": "finished"})).unwrap();
            assert!(run(&mut journal, &spec, &mut no_probe, &mut clock).is_err());
            drop(lock);
            fs::remove_dir_all(home).unwrap();
        }
    }

}
