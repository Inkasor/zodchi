//! The journal of a run: `~/.zodchi/flows/<run-id>/` (or `$ZODCHI_HOME/flows/<run-id>/`), outside the repository
//! and every folder a model or a check is pointed at. `run.json` pins what the run is (workflow version, base,
//! inputs, the writer/reviewer pair, the policy); `events.jsonl` records, before each effect, its step, round,
//! attempt, input digest, intended effect and gateway key, and after it the validated result or the Git receipt.
//! One process at a time works on a run: `lock/` holds its pid and start.

pub mod owner_delivery;
use crate::{
    boundary::{Exit, WORKFLOW},
    budget::Budget,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use zodchi_core::config::Config;
use zodchi_core::process::{alive, process_start, reused_after_reboot};
use zodchi_core::util::{
    fail, iso, pretty, read_stored, sha256_hex, write_json_atomic, GatewayError, Result,
};

pub struct Journal {
    pub dir: PathBuf,
    events: Vec<Value>,
}

/// Most recent report that contains leftovers or a deletion failure.
pub fn latest_temp_leftovers(events: &[Value]) -> Option<Value> {
    let data = events
        .iter()
        .rev()
        .filter_map(|event| match event["kind"].as_str() {
            Some("temp leftovers") => Some(event),
            Some("check temp leftovers") => event.get("tempLeftovers"),
            Some("cleanup") if event["action"] == "check temp leftovers" => {
                event.get("tempLeftovers")
            }
            _ => None,
        })
        .find(|data| {
            data["count"].as_u64().unwrap_or(0) > 0 || data["deletionError"].is_string()
        })?;
    Some(json!({
        "count": data["count"], "bytes": data["bytes"], "prefixes": data["prefixes"],
        "deletionError": data.get("deletionError")
    }))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProjectLevel {
    Prototype,
    Working,
    Production,
    Enterprise,
}

impl ProjectLevel {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "prototype" => Some(Self::Prototype),
            "working" => Some(Self::Working),
            "production" => Some(Self::Production),
            "enterprise" => Some(Self::Enterprise),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prototype => "prototype",
            Self::Working => "working",
            Self::Production => "production",
            Self::Enterprise => "enterprise",
        }
    }
}

pub fn read_project_level(run: &Value) -> Result<Option<ProjectLevel>> {
    let Some(value) = run
        .get("inputs")
        .and_then(|inputs| inputs.get("projectLevel"))
    else {
        return Ok(None);
    };
    value
        .as_str()
        .and_then(ProjectLevel::from_name)
        .map(Some)
        .ok_or_else(|| {
            GatewayError(
                "run.json inputs.projectLevel: expected prototype, working, production, or enterprise."
                    .into(),
            )
        })
}

thread_local! {
    static LAUNCH_PROJECT_LEVEL: std::cell::Cell<Option<ProjectLevel>> =
        const { std::cell::Cell::new(None) };
}

struct RestoreProjectLevel(Option<ProjectLevel>);

impl Drop for RestoreProjectLevel {
    fn drop(&mut self) {
        LAUNCH_PROJECT_LEVEL.with(|level| level.set(self.0));
    }
}

pub fn with_project_level<T>(level: Option<ProjectLevel>, start: impl FnOnce() -> T) -> T {
    let old = LAUNCH_PROJECT_LEVEL.with(|slot| slot.replace(level));
    let _restore = RestoreProjectLevel(old);
    start()
}

// A durable journal event that can be written while events.jsonl is held by the worker.
pub const SHUTDOWN_REQUEST: &str = "shutdown-request.json";
pub const PENDING_REMARKS: &str = "pending-remarks";
/// A newly created lock directory may still be waiting for its owner file.
pub const OWNERLESS_LOCK_GRACE: Duration = Duration::from_secs(60);

pub fn flows_dir(home: &Path) -> PathBuf {
    home.join("flows")
}

pub fn last_write(dir: &Path) -> Option<SystemTime> {
    ["events.jsonl", "run.json", "result.json"]
        .into_iter()
        .filter_map(|name| {
            let meta = fs::metadata(dir.join(name)).ok()?;
            meta.is_file().then(|| meta.modified().ok()).flatten()
        })
        .max()
}

pub(crate) const CANDIDATE_WORKSPACES: &str = "flow-candidates";

pub fn candidate_workspace(home: &Path, id: &str) -> PathBuf {
    home.join(CANDIDATE_WORKSPACES).join(id)
}

pub fn candidate_applied(events: &[Value]) -> Option<Value> {
    events
        .iter()
        .rev()
        .find(|event| event["kind"] == "application finished")
        .map(|event| event["result"].clone())
}

pub fn application_status(events: &[Value]) -> Option<Value> {
    candidate_applied(events).or_else(|| {
        events
            .iter()
            .any(|event| event["kind"] == "application intent")
            .then(|| json!({ "status": "pending_reconciliation" }))
    })
}

/// The latest retained writer proposal. The handle identifies the exact result
/// receipt and, for an agent, the private workspace prepared for that result.
pub fn saved_write(events: &[Value]) -> Option<&Value> {
    events
        .iter()
        .rev()
        .find(|event| event["kind"] == "writer saved")
        .and_then(|event| event.get("savedWrite"))
}

/// The receipt for the first failed command, with a one-based index within its source.
/// Keep log paths and omit the command itself and any captured output.
pub fn failed_check(evidence: &[Value]) -> Option<Value> {
    let (index, item) = evidence.iter().enumerate().find(|(_, item)| {
        item["source"].is_string() && item.get("exitCode").is_some() && item["exitCode"] != 0
    })?;
    let source = &item["source"];
    let command_index = evidence[..=index]
        .iter()
        .filter(|entry| &entry["source"] == source)
        .count();
    Some(json!({
        "source": source, "index": command_index, "exitCode": item["exitCode"], "log": item["log"],
    }))
}

/// Administrative events leave the stopped step in place.
pub fn last_state_event(events: &[Value]) -> Option<&Value> {
    events
        .iter()
        .rev()
        .find(|event| match event["kind"].as_str() {
            Some(
                "scope auto-approved"
                | "owner clarification"
                | "accounting"
                | "cleanup"
                | "cancel requested"
                | "remarks attached"
                | "writer thread"
                | "writer thread deletion"
                | "check temp leftovers"
                | "temp leftovers"
                | crate::writer_guard::DENIAL,
            ) => false,
            Some("scope allowed") => event["awaitingReply"] != true,
            Some("finished") => event["verdict"] != "closed",
            _ => true,
        })
}

#[cfg(test)]
mod thread_state_tests {
    use super::*;

    #[test]
    fn thread_records_do_not_change_waiting_finished_or_closed_state() {
        for (state, finished, expected) in [
            (
                json!({"kind": "waiting", "step": "write"}),
                false,
                "waiting",
            ),
            (
                json!({"kind": "finished", "verdict": "approved"}),
                true,
                "finished",
            ),
            (json!({"kind": "closed", "step": "write"}), true, "closed"),
        ] {
            let mut events = vec![state.clone()];
            if expected == "closed" {
                events.push(json!({"kind": "finished", "verdict": "closed"}));
            }
            events.push(json!({"kind": "writer thread"}));
            events.push(json!({"kind": "writer thread deletion", "deleted": false}));
            let last = last_state_event(&events).unwrap();
            assert_eq!(last, &state);
            assert_eq!(status_outcome(last, finished, false, false), expected);
        }
    }

    #[test]
    fn accounting_does_not_change_the_last_state() {
        let state = json!({"kind": "waiting", "step": "verify"});
        let events = vec![
            state.clone(),
            json!({"kind": "accounting", "action": "round"}),
        ];
        assert_eq!(last_state_event(&events), Some(&state));
    }
}

pub fn scope_approvals(events: &[Value]) -> impl Iterator<Item = &Value> {
    events.iter().filter_map(|event| {
        if event["kind"] == "scope allowed" || event["kind"] == "scope auto-approved" {
            Some(event)
        } else {
            event.get("scopeApproval")
        }
    })
}

/// Legacy waiting and approval events may predate the round field.
pub fn scope_round(event: &Value) -> u64 {
    let step = event["step"].as_str().unwrap_or("");
    event["round"]
        .as_u64()
        .or_else(|| {
            step.strip_prefix("apply ")
                .unwrap_or(step)
                .split_whitespace()
                .nth(1)?
                .split('.')
                .next()?
                .parse()
                .ok()
        })
        .unwrap_or(1)
        .max(1)
}

pub struct PendingRemark {
    pub id: String,
    pub text: String,
    pub after_step: Option<String>,
    pub target_role: Option<String>,
}

/// Completion requires both a finished event and a stored result with a closed claim.
pub fn finished_event<'a>(events: &'a [Value], result: Option<&Value>) -> Option<&'a Value> {
    let result =
        result.filter(|result| result.is_object() && result.get("claimLeftOpen").is_none())?;
    events.iter().rfind(|event| {
        event["kind"] == "finished"
            && (event["verdict"] == "closed") == (result["verdict"] == "closed")
    })
}

/// A model request can reach its executor before the `submitted` record is durable.
pub fn unknown_model_step(events: &[Value]) -> Option<&str> {
    let mut settled = HashSet::new();
    for event in events.iter().rev() {
        let (Some(step), Some(attempt)) = (event["step"].as_str(), event["attempt"].as_u64())
        else {
            continue;
        };
        let call = (step, attempt);
        let resolved = matches!(event["kind"].as_str(), Some("done" | "safety blocked"))
            || known_model_stop(event);
        let model_intent = event["kind"] == "intent"
            && (event["model"].is_string()
                || matches!(
                    event["effect"].as_str(),
                    Some("gateway job" | "acceptor" | "expert job")
                ));
        if resolved {
            settled.insert(call);
        } else if (event["kind"] == "submitted" || model_intent) && !settled.contains(&call) {
            return Some(step);
        }
    }
    None
}

fn known_model_stop(event: &Value) -> bool {
    event["kind"] == "stop"
        && event["stoppedAt"].as_str().is_some_and(|at| {
            (at.starts_with("gateway ") && !at.starts_with("gateway unknown"))
                || at.starts_with("invalid answer at ")
        })
}

pub fn safety_block(events: &[Value]) -> Option<Value> {
    events.iter().rev().find(|event| event["kind"] == "safety blocked").map(|event| {
        json!({ "step": event["step"], "jobKey": event["key"], "provider": event["provider"] })
    })
}

pub type JournalDetailsHook = fn(&Journal, &Value, &[Value], &mut Value);

/// Optional workflow projections applied at the same points as the common status fields.
#[derive(Default)]
pub struct StatusHooks {
    pub check_result: Option<fn(&Value, Value) -> Value>,
    pub details: Option<fn(&Value, &[Value], &mut Value)>,
    pub journal_details: Option<JournalDetailsHook>,
    pub stop_details: Option<fn(&Value, &Value, &mut Value)>,
}

pub fn status(id: &str, hooks: StatusHooks) -> Result<Exit> {
    status_at(&Config::new(None)?.home, id, hooks)
}

pub fn status_at(home: &Path, id: &str, hooks: StatusHooks) -> Result<Exit> {
    let (journal, run) = Journal::open(home, id)?;
    // The finished event precedes the completion receipt. Sample worker state first
    // so that a completion receipt cannot be paired with a pre-finish snapshot.
    let active = journal.active();
    let receipt = journal.read_value("worker-result.json");
    let events = journal.snapshot()?;
    let final_result = journal
        .read_value("result.json")
        .filter(|result| finished_event(&events, Some(result)).is_some())
        .map(|mut result| {
            if let Some(applied) = application_status(&events) {
                result["application"] = applied;
            }
            if let Some(check_result) = hooks.check_result {
                result = check_result(&run, result);
            }
            result
        });
    let last = last_state_event(&events).unwrap_or(&Value::Null);
    let outcome = status_outcome(last, final_result.is_some(), active, receipt.is_some());
    let mut result = json!({
        "runId": id, "workflow": run["workflow"], "version": run["version"], "release": run["release"], "repo": run["repo"],
        "status": outcome, "step": last["step"], "event": last["kind"], "models": run["pair"],
        "journal": journal.dir.display().to_string(),
    });
    let approvals: Vec<String> = events
        .iter()
        .filter(|event| event["kind"] == "scope auto-approved")
        .map(|event| {
            format!(
                "{}: {}",
                event["path"].as_str().unwrap_or(""),
                event["kindOfChange"].as_str().unwrap_or("")
            )
        })
        .collect();
    if !approvals.is_empty() {
        result["scopeAutoApproved"] = json!(approvals);
    }
    if let Some(leftovers) = latest_temp_leftovers(&events) {
        result["tempLeftovers"] = leftovers;
    }
    if let Some(commit) = run.get("buildCommit") {
        result["buildCommit"] = commit.clone();
    }
    if let Some(saved) = saved_write(&events) {
        result["savedWrite"] = saved.clone();
    }
    if let Some(wait) = crate::external_wait::checked_checkpoint(&events)? {
        result["providerWait"] = wait;
    }
    if let Some(details) = hooks.details {
        details(&run, &events, &mut result);
    }
    if let Some(details) = hooks.journal_details {
        details(&journal, &run, &events, &mut result);
    }
    if let Some(block) = safety_block(&events) {
        result["safetyBlock"] = block;
    }
    if events
        .iter()
        .any(|event| event.get("writerBuildGuard").is_some())
    {
        let denials = events
            .iter()
            .filter(|event| event["kind"] == crate::writer_guard::DENIAL);
        let latest = denials
            .clone()
            .max_by_key(|event| (event["invokedAtMs"].as_i64(), event["seq"].as_u64()));
        result["writerToolDenials"] = json!({ "count": denials.count(), "latest": latest });
    }
    if run["workflow"] == WORKFLOW {
        let pending = journal.all_pending_remarks(&events)?;
        if !pending.is_empty() {
            result["pendingRemarks"] = json!(pending
                .into_iter()
                .map(|remark| {
                    let mut value = json!({
                        "remarkId": remark.id, "text": remark.text, "afterStep": remark.after_step,
                    });
                    if let Some(role) = remark.target_role {
                        value["targetRole"] = json!(role);
                    }
                    value
                })
                .collect::<Vec<_>>());
        }
    }
    if outcome == "waiting" {
        result["question"] = last["question"].clone();
        if let Some(reason) = last.get("reason") {
            result["reason"] = reason.clone();
        }
        for field in ["next", "conflicts", "owningRuns"] {
            if let Some(value) = last.get(field) {
                result[field] = value.clone();
            }
        }
        if last["scope"].is_array() {
            let field = if last["reason"] == "protected change" {
                "protectedChanged"
            } else {
                "outsideClaim"
            };
            result[field] = last["scope"].clone();
        }
        if last["decisions"].is_array() {
            result["ownerDecisions"] = last["decisions"].clone();
            result["draft"] = last["draft"].clone();
        }
    }
    if let Ok(budget) = Budget::parse(&run["inputs"]["args"]["budget"]) {
        result["budget"] = budget.report(&events);
    }
    if let Some(key) = last["key"].as_str() {
        result["jobKey"] = json!(key);
    }
    if last["kind"] == "stop" && !active {
        result["stoppedAt"] = last["stoppedAt"].clone();
        result["infra"] = last["what"].clone();
        if last["providerWait"].is_object() {
            result["next"] = last["next"].clone();
        }
        if let Some(stop_details) = hooks.stop_details {
            stop_details(&run, last, &mut result);
        }
    }
    if let Some(final_result) = final_result {
        result["result"] = final_result;
    } else if !active && outcome != "ready" {
        if let Some(receipt) = receipt {
            result["lastResult"] = receipt;
        }
    }
    Ok(Exit { result, code: 0 })
}

pub fn status_outcome(
    last: &Value,
    finished: bool,
    active: bool,
    has_receipt: bool,
) -> &'static str {
    if finished && last["kind"] == "closed" {
        "closed"
    } else if finished {
        "finished"
    } else if active {
        "running"
    } else if last["kind"] == "waiting" {
        "waiting"
    } else if last["kind"] == "youtube processing" {
        "processing"
    } else if last["kind"] == "scope allowed"
        || last["kind"] == "protected dropped"
        || last["kind"] == "budget extended"
        || last["kind"] == "writer grant"
        || last["kind"] == "provider wait extended"
        || (last["kind"] == "rerun" && last.get("ownerAnswer").is_some())
    {
        "ready"
    } else if has_receipt || last["kind"] == "stop" {
        "stopped"
    } else {
        "interrupted"
    }
}

/// An inaccessible process still owns its receipt unless its PID was demonstrably reused.
pub fn live_pid(owner: &Value) -> Option<u32> {
    let pid = owner_pid(owner)?;
    if !alive(pid) {
        return None;
    }
    // A reboot can give the pid to a protected system process (csrss), whose start this user cannot read.
    if owner["start"]
        .as_str()
        .is_some_and(|start| reused_after_reboot(pid, start))
    {
        return None;
    }
    // A detached process may have exited without being reaped yet. It can no longer hold the lock.
    #[cfg(target_os = "linux")]
    if fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| stat.rsplit_once(") ")?.1.as_bytes().first().copied())
        == Some(b'Z')
    {
        return None;
    }
    // Elsewhere on Unix (macOS) there is no /proc: `ps` reports the zombie state. A wave's reconciler starts its packages
    // and does not wait for them, so a finished package stays a zombie until the reconciler exits.
    #[cfg(all(unix, not(target_os = "linux")))]
    if std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .ok()
        .filter(|out| out.status.success())
        .is_some_and(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim_start()
                .starts_with('Z')
        })
    {
        return None;
    }
    if owner["start"]
        .as_str()
        .is_some_and(|expected| process_start(pid).is_some_and(|actual| expected != actual))
    {
        return None;
    }
    Some(pid)
}

/// A recorded pid outside the range a process can have is no owner. On Unix `kill(pid, 0)` cannot test a pid above
/// `i32::MAX` and reports it as unknown, which `live_pid` would otherwise keep as a live, unreadable owner.
pub(crate) fn owner_pid(owner: &Value) -> Option<u32> {
    u32::try_from(owner["pid"].as_u64()?)
        .ok()
        .filter(|&pid| pid != 0 && pid <= i32::MAX as u32)
}

pub(crate) fn source_ids(run: &Value) -> impl Iterator<Item = &str> {
    [&run["sourceRun"], &run["inputs"]["args"]["sourceRun"]]
        .into_iter()
        .filter_map(Value::as_str)
        .filter(|id| is_run_id(id))
}

pub fn is_run_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && text.as_bytes()[0].is_ascii_alphanumeric()
}

/// Delivery state for one watched run. Sequence zero denotes the start of the journal.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct StagePosition {
    pub seq: u64,
    /// A finish can be confirmed after a later journal sequence was delivered.
    pub finished: bool,
    /// A worker receipt can report a stop at a sequence already delivered as a stage.
    pub receipt_stop_seq: Option<u64>,
}

pub type StageCursor = BTreeMap<String, StagePosition>;

pub fn encode_stage_cursor(positions: &StageCursor) -> String {
    // The optional third field keeps cursors without receipt stops in their original format.
    let stored: BTreeMap<_, _> = positions
        .iter()
        .map(|(id, position)| {
            let StagePosition {
                seq,
                finished,
                receipt_stop_seq,
            } = *position;
            let fields = match receipt_stop_seq {
                Some(stop) => json!([seq, finished, stop]),
                None => json!([seq, finished]),
            };
            (id, fields)
        })
        .collect();
    let bytes = serde_json::to_vec(&stored).expect("run IDs and sequence numbers serialize");
    let digest = sha256_hex(&bytes);
    format!("v1.{}.{digest}", URL_SAFE_NO_PAD.encode(bytes))
}

pub fn decode_stage_cursor(cursor: &str) -> Result<StageCursor> {
    let invalid = || {
        GatewayError("Invalid stage cursor. Use a cursor from flow wait or --after start.".into())
    };
    let (encoded, digest) = cursor
        .strip_prefix("v1.")
        .and_then(|rest| rest.split_once('.'))
        .ok_or_else(invalid)?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| invalid())?;
    if sha256_hex(&bytes) != digest {
        return Err(invalid());
    }
    let stored: BTreeMap<String, Vec<Value>> =
        serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    stored
        .into_iter()
        .map(|(id, fields)| {
            let (seq, finished, receipt_stop_seq) = match fields.as_slice() {
                [seq, finished] => (seq, finished, None),
                [seq, finished, stop] => (seq, finished, Some(stop.as_u64().ok_or_else(invalid)?)),
                _ => return Err(invalid()),
            };
            let seq = seq.as_u64().ok_or_else(invalid)?;
            let finished = finished.as_bool().ok_or_else(invalid)?;
            if !is_run_id(&id)
                || (seq == 0 && finished)
                || receipt_stop_seq.is_some_and(|stop| stop > seq)
            {
                return Err(invalid());
            }
            Ok((
                id,
                StagePosition {
                    seq,
                    finished,
                    receipt_stop_seq,
                },
            ))
        })
        .collect()
}

pub fn new_run_id() -> String {
    let digits: String = iso().chars().filter(char::is_ascii_digit).collect();
    let suffix = rand::random::<u32>() & 0xff_ffff;
    format!("{}-{}-{suffix:06x}", &digits[..8], &digits[8..14])
}

impl Journal {
    /// CLI entry point for reporting a native stand-in invocation before ordinary CLI setup.
    pub fn report_writer_tool_invocation() -> Option<u8> {
        crate::writer_guard::dispatch()
    }

    /// A new run folder; refuses one that exists.
    pub fn create(home: &Path, id: &str, run: &Value) -> Result<Journal> {
        let dir = flows_dir(home).join(id);
        fs::create_dir_all(flows_dir(home))?;
        // Register source dependencies under the same lock the collector uses to retire a source.
        let _sources = if source_ids(run).next().is_some() {
            let lock = crate::cleanup::lock_sources(home, true)?;
            for source in source_ids(run) {
                Self::open(home, source)?;
            }
            Some(lock)
        } else {
            None
        };
        fs::create_dir(&dir)
            .map_err(|e| GatewayError(format!("Cannot make the journal {}: {e}", dir.display())))?;
        // Take the pending owner only once the folder is ours: a refused create leaves it
        // for the caller, which replays the refusal instead of losing the start.
        let pinned_run = owner_delivery::pin_for_create(run);
        let run = &pinned_run;
        fs::File::create(dir.join("events.jsonl"))?.sync_all()?;
        let mut pinned = run.clone();
        if let Some(commit) = zodchi_core::config::dev_build_commit(home) {
            pinned["buildCommit"] = json!(commit);
        }
        if let Some(level) = LAUNCH_PROJECT_LEVEL.with(|slot| slot.get()) {
            pinned["inputs"]["projectLevel"] = json!(level.as_str());
        }
        write_json_atomic(&dir.join("run.json"), &pinned)?;
        if run["workflow"] == WORKFLOW {
            crate::cleanup::note_package_home(home, id);
        }
        Ok(Journal {
            dir,
            events: vec![],
        })
    }

    /// Opens the run folder; its events are read by `load`, under the lock.
    pub fn open(home: &Path, id: &str) -> Result<(Journal, Value)> {
        if !is_run_id(id) {
            return fail(format!("Not a run id: {id}"));
        }
        let dir = flows_dir(home).join(id);
        let Some(run) = read_stored(&dir.join("run.json")) else {
            return fail(format!("No run {id} in {}.", flows_dir(home).display()));
        };
        Ok((
            Journal {
                dir,
                events: vec![],
            },
            run,
        ))
    }

    /// Reads the events; call it holding the lock. Only a record without its line end, the last one, can be cut in
    /// the middle of its write: it is dropped from the file, so the next record starts on a line of its own. Any
    /// other record that does not read is a broken journal, and nothing goes on from it.
    pub fn load(&mut self) -> Result<()> {
        self.load_for_shutdown()?;
        // Closure may have started since the caller checked the run, before it took the lock.
        if self.file(SHUTDOWN_REQUEST).try_exists()?
            && finished_event(&self.events, self.read_value("result.json").as_ref()).is_none()
        {
            return fail("This run is being closed. Finish closing it before working on it.");
        }
        crate::writer_guard::collect(self)?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn load_for_shutdown(&mut self) -> Result<()> {
        let file = self.dir.join("events.jsonl");
        let bytes = fs::read(&file).map_err(|e| {
            GatewayError(format!("Cannot read the journal {}: {e}", file.display()))
        })?;
        let (events, end) = Self::decode_events(&file, &bytes)?;
        if end < bytes.len() {
            let f = fs::OpenOptions::new().write(true).open(&file)?;
            f.set_len(end as u64)?;
            f.sync_all()?;
        }
        self.events = events;
        Ok(())
    }

    /// A status reader sees only complete records, including while a worker is appending.
    pub fn snapshot(&self) -> Result<Vec<Value>> {
        let file = self.dir.join("events.jsonl");
        let bytes = fs::read(&file)?;
        Self::decode_events(&file, &bytes).map(|(events, _)| events)
    }

    #[doc(hidden)]
    pub fn finished(&self, events: &[Value]) -> bool {
        finished_event(events, self.read_value("result.json").as_ref()).is_some()
    }

    fn decode_events(file: &Path, bytes: &[u8]) -> Result<(Vec<Value>, usize)> {
        let end = bytes
            .iter()
            .rposition(|b| *b == b'\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let mut events = Vec::new();
        for (n, line) in bytes[..end].split(|b| *b == b'\n').enumerate() {
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match serde_json::from_slice::<Value>(line) {
                Ok(v) => events.push(v),
                Err(e) => return fail(format!("The journal {} is broken at line {}: {e}. Nothing was run; look at it before resuming.", file.display(), n + 1)),
            }
        }
        crate::external_wait::checked_checkpoint(&events)?;
        Ok((events, end))
    }

    pub fn active(&self) -> bool {
        Self::active_at(&self.dir)
    }

    #[doc(hidden)]
    pub fn active_at(dir: &Path) -> bool {
        Self::live_owner_at(dir, None).is_some()
    }

    #[doc(hidden)]
    pub fn live_owner(&self, ignore_pid: Option<u32>) -> Option<(u32, Value)> {
        Self::live_owner_at(&self.dir, ignore_pid)
    }

    fn live_owner_at(dir: &Path, ignore_pid: Option<u32>) -> Option<(u32, Value)> {
        ["lock/owner.json", "worker.json"]
            .iter()
            .filter_map(|name| read_stored(&dir.join(name)))
            .find_map(|owner| {
                let pid = live_pid(&owner).filter(|&pid| Some(pid) != ignore_pid)?;
                Some((pid, owner))
            })
    }

    /// Takes the lock of the run: one process at a time. A lock whose process is gone (or is another program now)
    /// is stale and taken over.
    pub fn lock(&self) -> Result<RunLock> {
        Self::lock_directory(self.dir.join("lock"))
    }

    #[doc(hidden)]
    pub fn lock_directory(dir: PathBuf) -> Result<RunLock> {
        for _ in 0..2 {
            match fs::create_dir(&dir) {
                Ok(()) => {
                    let me = std::process::id();
                    write_json_atomic(
                        &dir.join("owner.json"),
                        &json!({
                            "pid": me, "start": process_start(me), "at": iso(),
                            "executable": std::env::current_exe().ok().map(|path| path.display().to_string()),
                        }),
                    )?;
                    return Ok(RunLock { dir });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    let owner = read_stored(&dir.join("owner.json")).unwrap_or(Value::Null);
                    if let Some(pid) = live_pid(&owner).filter(|&pid| pid != std::process::id()) {
                        return fail(format!(
                            "Another process (pid {pid}) works on this run; one at a time."
                        ));
                    }
                    if owner.is_null() {
                        // A lock folder without its owner file may be one being made right now.
                        let age = fs::metadata(&dir)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|t| t.elapsed().ok());
                        if age.is_none_or(|a| a < OWNERLESS_LOCK_GRACE) {
                            return fail(
                                "Another process is taking the lock of this run; one at a time.",
                            );
                        }
                    }
                    let _ = fs::remove_dir_all(&dir);
                }
                Err(e) => return Err(e.into()),
            }
        }
        fail("The lock of this run could not be taken.")
    }

    pub fn events(&self) -> &[Value] {
        &self.events
    }

    /// A pinned request is replayed verbatim on resume. Only a `done` or `safety blocked`
    /// event marks the remarks attached to that attempt as delivered.
    #[doc(hidden)]
    pub fn pending_remarks(&self, events: &[Value]) -> Result<Vec<PendingRemark>> {
        self.pending_remarks_for_role(events, None)
    }

    /// Returns untargeted remarks and those addressed to this model role.
    /// Pass `None` when no role is known; targeted remarks remain pending.
    pub fn pending_remarks_for_role(
        &self,
        events: &[Value],
        role: Option<&str>,
    ) -> Result<Vec<PendingRemark>> {
        Ok(self
            .all_pending_remarks(events)?
            .into_iter()
            .filter(|remark| {
                remark
                    .target_role
                    .as_deref()
                    .is_none_or(|target| Some(target) == role)
            })
            .collect())
    }

    fn all_pending_remarks(&self, events: &[Value]) -> Result<Vec<PendingRemark>> {
        let files = match fs::read_dir(self.file(PENDING_REMARKS)) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let mut attached = HashMap::new();
        let mut delivered = HashSet::new();
        for event in events {
            let (Some(step), Some(attempt)) = (event["step"].as_str(), event["attempt"].as_u64())
            else {
                continue;
            };
            let call = (step, attempt);
            if event["kind"] == "remarks attached" {
                attached.insert(call, &event["remarkIds"]);
            } else if matches!(event["kind"].as_str(), Some("done" | "safety blocked")) {
                if let Some(ids) = attached.remove(&call).and_then(Value::as_array) {
                    delivered.extend(ids.iter().filter_map(Value::as_str));
                }
            }
        }
        let mut pending = Vec::new();
        for event in events {
            let (Some(seq), Some(text)) =
                (event["seq"].as_u64(), event["writerDirection"].as_str())
            else {
                continue;
            };
            let id = format!("answer-{seq}");
            if !delivered.contains(id.as_str()) {
                pending.push(PendingRemark {
                    id,
                    text: text.to_string(),
                    after_step: event["step"].as_str().map(String::from),
                    target_role: Some(crate::agent::ROLE.to_string()),
                });
            }
        }
        for entry in files.into_iter().flatten() {
            let name = entry?.file_name();
            let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                continue;
            };
            if delivered.contains(id) {
                continue;
            }
            let Some(value) = self.read_value(&format!("{PENDING_REMARKS}/{id}.json")) else {
                continue;
            };
            let Some(text) = value["text"].as_str() else {
                continue;
            };
            if value
                .get("targetRole")
                .is_some_and(|role| !role.is_null() && !role.is_string())
            {
                continue;
            }
            pending.push(PendingRemark {
                id: id.to_string(),
                text: text.to_string(),
                after_step: value["afterStep"].as_str().map(String::from),
                target_role: value["targetRole"].as_str().map(String::from),
            });
        }
        pending.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(pending)
    }

    #[doc(hidden)]
    pub fn unknown_file_step(&self) -> Option<(&str, Value)> {
        let mut settled = HashSet::new();
        for event in self.events.iter().rev() {
            let (Some(step), Some(attempt)) = (event["step"].as_str(), event["attempt"].as_u64())
            else {
                continue;
            };
            let call = (step, attempt);
            if matches!(event["kind"].as_str(), Some("done" | "index restored")) {
                settled.insert(call);
            } else if !settled.contains(&call) {
                let apply = event["kind"] == "intent" && event["effect"] == "apply patch";
                if apply || event["kind"] == "index planned" {
                    let paths = event.get("paths").cloned().or_else(|| {
                        let plan = self.read_value(event["plan"].as_str()?)?;
                        let plan = crate::patch::Plan::from_json(&plan)?;
                        (event["digest"] == sha256_hex(plan.to_json().to_string()))
                            .then(|| json!(plan.after.keys().collect::<Vec<_>>()))
                    });
                    return Some((step, paths.unwrap_or_else(|| json!([]))));
                }
            }
        }
        None
    }

    /// Appends one event and makes it durable before the effect it announces.
    pub fn append(&mut self, mut event: Value) -> Result<()> {
        event["seq"] = json!(self.events.len() + 1);
        event["at"] = json!(iso());
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(self.dir.join("events.jsonl"))?;
        file.write_all(
            format!("{}\n", serde_json::to_string(&event).unwrap_or_default()).as_bytes(),
        )?;
        file.sync_all()?;
        self.events.push(event);
        Ok(())
    }

    /// The last event of a kind for a step and attempt.
    pub fn last(&self, kind: &str, step: &str, attempt: u32) -> Option<&Value> {
        self.events.iter().rev().find(|e| {
            e["kind"] == json!(kind) && e["step"] == json!(step) && e["attempt"] == json!(attempt)
        })
    }

    pub fn all(&self, kind: &str, step: &str, attempt: u32) -> Vec<&Value> {
        self.events
            .iter()
            .filter(|e| {
                e["kind"] == json!(kind)
                    && e["step"] == json!(step)
                    && e["attempt"] == json!(attempt)
            })
            .collect()
    }

    /// The attempt a step is on: 1, plus one for each recorded rerun of it.
    pub fn attempt(&self, step: &str) -> u32 {
        1 + self
            .events
            .iter()
            .filter(|e| e["kind"] == json!("rerun") && e["step"] == json!(step))
            .count() as u32
    }

    pub fn last_event(&self) -> Option<&Value> {
        last_state_event(&self.events)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// Writes a file of the journal whole and durably (a temporary file, synced, then renamed), before any event that
    /// names it is recorded.
    pub fn write_text(&self, name: &str, text: &str) -> Result<PathBuf> {
        self.write_bytes(name, text.as_bytes())
    }

    #[doc(hidden)]
    pub fn write_bytes(&self, name: &str, bytes: &[u8]) -> Result<PathBuf> {
        let file = self.dir.join(name);
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = file.with_file_name(format!(
            ".{}.{}.tmp",
            file.file_name().and_then(|n| n.to_str()).unwrap_or("file"),
            std::process::id()
        ));
        {
            let mut f = fs::File::create(&temp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        if let Err(e) = fs::rename(&temp, &file) {
            let _ = fs::remove_file(&temp);
            return Err(e.into());
        }
        Ok(file)
    }

    pub fn write_value(&self, name: &str, value: &Value) -> Result<PathBuf> {
        self.write_text(name, &(pretty(value) + "\n"))
    }

    pub fn read_value(&self, name: &str) -> Option<Value> {
        read_stored(&self.dir.join(name))
    }

    pub fn read_verified(&self, name: &str, digest: &Value) -> Result<String> {
        let text = fs::read_to_string(self.file(name))?;
        if digest != &sha256_hex(&text) {
            return fail(format!("{name} does not match its recorded digest."));
        }
        Ok(text)
    }

    /// The Rust port can replay the known version-one definition using the same steps and receipts.
    #[doc(hidden)]
    pub fn verify_legacy_workflow(&self, run: &Value, expected_digest: &str) -> Result<()> {
        let digest = &run["inputs"]["definitionSha256"];
        if digest != expected_digest {
            return fail("The journal identifies an unrecognized version-one workflow.");
        }
        self.read_verified("workflow.js", digest)?;
        Ok(())
    }

    #[doc(hidden)]
    pub fn completed_steps(&self) -> Map<String, Value> {
        self.events
            .iter()
            .filter_map(|event| {
                let step = event["step"].as_str()?;
                if event["kind"] != "done"
                    || event["attempt"].as_u64()? != u64::from(self.attempt(step))
                {
                    return None;
                }
                Some((step.to_string(), event["result"].clone()))
            })
            .collect()
    }
}

#[cfg(test)]
mod pending_remark_role_tests {
    use super::*;

    #[test]
    fn targeted_remarks_wait_for_the_matching_role_and_completion() {
        let root = std::env::temp_dir().join(format!("zodchi-remark-role-{}", new_run_id()));
        let journal =
            Journal::create(&root, "remark-role", &json!({ "workflow": "code-package" })).unwrap();
        journal
            .write_value("pending-remarks/01.json", &json!({ "text": "all" }))
            .unwrap();
        journal
            .write_value(
                "pending-remarks/02.json",
                &json!({ "text": "writer", "targetRole": "writer" }),
            )
            .unwrap();
        let ids = |events: &[Value], role: Option<&str>| -> Vec<String> {
            journal
                .pending_remarks_for_role(events, role)
                .unwrap()
                .into_iter()
                .map(|remark| remark.id)
                .collect()
        };
        assert_eq!(ids(&[], None), vec!["01"]);
        assert_eq!(ids(&[], Some("reviewer")), vec!["01"]);
        assert_eq!(ids(&[], Some("writer")), vec!["01", "02"]);
        let mut events = vec![
            json!({ "kind": "remarks attached", "step": "write", "attempt": 1, "remarkIds": ["01", "02"] }),
        ];
        assert_eq!(ids(&events, Some("writer")), vec!["01", "02"]);
        events.push(json!({ "kind": "done", "step": "write", "attempt": 1 }));
        assert!(ids(&events, Some("writer")).is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}

/// The lock of a run, released when the process is done with it.
pub struct RunLock {
    dir: PathBuf,
}

impl RunLock {
    /// Move a locked journal out of the live namespace before deleting any of its files.
    pub(crate) fn move_journal(&mut self, destination: &Path) -> Result<()> {
        let journal = self.dir.parent().expect("run lock inside a journal");
        fs::rename(journal, destination)?;
        self.dir = destination.join("lock");
        Ok(())
    }
}

impl Drop for RunLock {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[cfg(test)]
mod stage_cursor_tests {
    use super::*;

    fn position(seq: u64, finished: bool) -> StagePosition {
        StagePosition {
            seq,
            finished,
            ..StagePosition::default()
        }
    }

    #[test]
    fn stage_cursor_round_trips_and_keeps_existing_positions_when_a_run_is_added() {
        let old = StageCursor::from([
            ("run-1".into(), position(9, true)),
            ("run_2".into(), position(0, false)),
        ]);
        let encoded = encode_stage_cursor(&old);
        let mut positions = decode_stage_cursor(&encoded).unwrap();
        assert_eq!(positions, old);
        assert_eq!(encode_stage_cursor(&positions), encoded);
        assert_eq!(positions.get("run.3"), None);
        positions.insert("run.3".into(), position(4, false));
        assert_eq!(
            decode_stage_cursor(&encode_stage_cursor(&positions)).unwrap(),
            positions
        );
        assert_eq!(positions["run-1"], position(9, true));
        assert_eq!(positions["run_2"], position(0, false));
    }

    #[test]
    fn stage_cursor_preserves_original_positions_and_adds_receipt_stop_sequences() {
        let bytes = br#"{"run":[5,false]}"#;
        let legacy = format!("v1.{}.{}", URL_SAFE_NO_PAD.encode(bytes), sha256_hex(bytes));
        let mut positions = decode_stage_cursor(&legacy).unwrap();
        assert_eq!(positions["run"], position(5, false));
        assert_eq!(encode_stage_cursor(&positions), legacy);
        positions.insert(
            "start".into(),
            StagePosition {
                receipt_stop_seq: Some(0),
                ..StagePosition::default()
            },
        );
        positions.get_mut("run").unwrap().receipt_stop_seq = Some(4);
        assert_eq!(
            decode_stage_cursor(&encode_stage_cursor(&positions)).unwrap(),
            positions
        );
        positions.get_mut("run").unwrap().receipt_stop_seq = Some(6);
        assert!(decode_stage_cursor(&encode_stage_cursor(&positions)).is_err());
    }

    #[test]
    fn damaged_stage_cursors_are_errors() {
        let old = StageCursor::from([("run".into(), position(21, false))]);
        let encoded = encode_stage_cursor(&old);
        let new = encode_stage_cursor(&StageCursor::from([("run".into(), position(22, false))]));
        let (payload, _) = encoded.rsplit_once('.').unwrap();
        let (_, wrong_digest) = new.rsplit_once('.').unwrap();
        let damaged = format!("{payload}.{wrong_digest}");
        assert!(decode_stage_cursor(&damaged).is_err());
        assert!(decode_stage_cursor(&encoded[..encoded.len() - 1]).is_err());
        assert!(
            decode_stage_cursor(&encode_stage_cursor(&StageCursor::from([(
                "../run".into(),
                position(0, false)
            )])))
            .is_err()
        );
    }
}

#[cfg(all(test, windows))]
mod owner_tests {
    use super::*;

    /// The System process: this user is denied even a limited query unless the test runs elevated.
    const SYSTEM: u32 = 4;

    #[test]
    fn a_system_pid_with_a_start_before_boot_is_no_worker() {
        let own = std::process::id();
        let start = process_start(own).unwrap();
        assert_eq!(live_pid(&json!({"pid": own, "start": start})), Some(own));
        // A readable process with another start is the existing proof of reuse.
        assert_eq!(
            live_pid(&json!({"pid": own, "start": "132223104000000000"})),
            None
        );
        if process_start(SYSTEM).is_some() {
            eprintln!("skipping: the System process is readable (elevated test run)");
            return;
        }
        assert!(alive(SYSTEM));
        // 2020-01-01 as FILETIME: before any boot of a machine running these tests.
        let before_boot = 132_223_104_000_000_000u64.to_string();
        let legacy = (before_boot.parse::<u64>().unwrap() + 504_911_232_000_000_000).to_string();
        assert_eq!(
            live_pid(&json!({"pid": SYSTEM, "start": before_boot})),
            None
        );
        assert_eq!(live_pid(&json!({"pid": SYSTEM, "start": legacy})), None);
        // A start in this boot, or none, keeps the conservative answer for an unreadable process.
        assert_eq!(
            live_pid(&json!({"pid": SYSTEM, "start": start})),
            Some(SYSTEM)
        );
        assert_eq!(live_pid(&json!({"pid": SYSTEM})), Some(SYSTEM));
    }
}
