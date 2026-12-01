//! Read-only discovery and waiting for Flow journals.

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

fn stale(live: bool, age: Option<u64>, wait: Option<&Value>) -> bool {
    live && age.is_some_and(|seconds| seconds > STALE_SECONDS)
        && !wait.is_some_and(|wait| wait.is_object() && wait["stopReason"].is_null())
}

fn run_ids(flows: &Path) -> Result<Vec<String>> {
    let entries = match fs::read_dir(flows) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound && !flows.try_exists()? => {
            return Ok(Vec::new());
        }
        Err(error) => return Err(error.into()),
    };
    let mut ids = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        if journal::is_run_id(&id) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            ids.push(id);
        }
    }
    ids.sort();
    Ok(ids)
}

// The result is optional and published by rename. A present, unreadable result is journal damage.
fn read_result(journal: &Journal) -> Result<Option<Value>> {
    let path = journal.file("result.json");
    match fs::metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return fail(format!(
                "Cannot read the journal {}: {error}",
                path.display()
            ))
        }
        Ok(metadata) if metadata.is_file() => {}
        Ok(_) => return fail(format!("The journal {} is not a file.", path.display())),
    }
    journal
        .read_value("result.json")
        .filter(Value::is_object)
        .map(Some)
        .ok_or_else(|| {
            GatewayError(format!(
                "The journal {} is not a readable JSON object.",
                path.display()
            ))
        })
}

fn finished_approved(workflow: &str, result: &Value) -> bool {
    match registry::get(workflow).and_then(|entry| entry.finished_approved) {
        Some(approved) => approved(result),
        None => result["approved"]
            .as_bool()
            .unwrap_or(result["verdict"] == "approved"),
    }
}

struct WorkerReceipt {
    value: Value,
    modified: SystemTime,
}

impl WorkerReceipt {
    fn read(journal: &Journal) -> Option<Self> {
        let file = File::open(journal.file("worker-result.json")).ok()?;
        let modified = file.metadata().ok()?.modified().ok()?;
        let value: Value = serde_json::from_reader(file).ok()?;
        value.is_object().then_some(Self { value, modified })
    }

    fn current(&self, journal: &Journal, events: &[Value]) -> Option<&Value> {
        let Some(last) = last_state_event(events) else {
            return Some(&self.value);
        };
        if last["kind"] == "stop" && self.value["status"] == "waiting" {
            return None;
        }
        // A foreground resume appends to the journal without publishing a worker
        // receipt. Compare to the last state transition, even after a remark or cleanup.
        if let Some(at) = last["at"].as_str().and_then(parse_iso_ms) {
            let modified_ms = self.modified.duration_since(UNIX_EPOCH).ok()?.as_millis() as i128;
            if modified_ms != at {
                return (modified_ms > at).then_some(&self.value);
            }
            if !events.last().is_some_and(|tail| std::ptr::eq(tail, last)) {
                return Some(&self.value);
            }
        }
        // Times with equal millisecond precision and legacy records without `at`.
        let events_modified = fs::metadata(journal.file("events.jsonl"))
            .ok()?
            .modified()
            .ok()?;
        (self.modified >= events_modified).then_some(&self.value)
    }
}

pub(crate) fn discard_stale_receipt(id: &str, status: &mut Value) -> Result<()> {
    if status.get("lastResult").is_none() {
        return Ok(());
    }
    let (journal, _) = Journal::open(&Config::new(None)?.home, id)?;
    let receipt = WorkerReceipt::read(&journal);
    let records = journal.snapshot()?;
    if receipt
        .as_ref()
        .and_then(|receipt| receipt.current(&journal, &records))
        != status.get("lastResult")
    {
        status
            .as_object_mut()
            .expect("status is an object")
            .remove("lastResult");
        let last = last_state_event(&records).unwrap_or(&Value::Null);
        if status["event"] == last["kind"] && status["step"] == last["step"] {
            status["status"] = json!(status_outcome(last, false, journal.active(), false));
        }
    }
    Ok(())
}

fn identify(id: &str, run: &Value, row: &mut Value) -> Result<()> {
    let Some(workflow) = run["workflow"].as_str().filter(|name| !name.is_empty()) else {
        return fail(format!("The journal for {id} has no workflow in run.json."));
    };
    row["workflow"] = json!(workflow);
    // Code-package journals store the label inside the pinned arguments.
    let label = run["label"]
        .as_str()
        .or_else(|| run["inputs"]["args"]["label"].as_str());
    row["label"] = json!(label);
    Ok(())
}

fn read_state(
    id: &str,
    snapshot: StageSnapshot<'_>,
    details: bool,
    row: &mut Value,
) -> Result<bool> {
    let StageSnapshot {
        records: events,
        result: stored,
        worker,
        live,
        ..
    } = snapshot;
    if events.iter().any(|event| !event["kind"].is_string()) {
        return fail(format!("The journal for {id} has an event without a kind."));
    }
    let last = last_state_event(events).unwrap_or(&Value::Null);
    let result = stored.filter(|result| finished_event(events, Some(result)).is_some());
    let status = status_outcome(last, result.is_some(), live, worker.is_some());
    let workflow = row["workflow"].as_str().unwrap_or_default().to_owned();
    row["status"] = json!(status);
    row["step"] = last["step"].clone();
    if let Some(wait) = zodchi_flow_engine::external_wait::checked_checkpoint(events)? {
        row["providerWait"] = wait;
    }
    if status == "waiting" {
        let decision = ["decisions", "scope", "video", "planSha256", "frames"]
            .iter()
            .any(|field| !last[*field].is_null())
            || last["reason"] == "budget"
            || registry::get(&workflow)
                .and_then(|entry| entry.waiting_decision)
                .is_some_and(|is_decision| is_decision(last));
        row["waiting"] = json!(if decision { "decision" } else { "question" });
    }
    if details {
        let receipt = result.or(worker.filter(|_| !matches!(status, "running" | "ready")));
        for field in ["question", "next"] {
            let from_event = last.get(field).filter(|value| !value.is_null());
            let from_receipt = receipt
                .and_then(|value| value.get(field))
                .filter(|value| !value.is_null());
            if let Some(value) = from_event.or(from_receipt) {
                row[field] = value.clone();
            }
        }
    }
    Ok(result.is_some_and(|result| finished_approved(&workflow, result)))
}

struct Observation {
    row: Value,
    approved: bool,
    line: Option<String>,
}

fn empty_row(id: &str) -> Value {
    json!({
        "runId": id, "workflow": null, "label": null, "status": null, "step": null, "waiting": null,
    })
}

fn observe(home: &Path, id: &str, live: bool, details: bool, short: bool) -> Observation {
    let mut row = empty_row(id);
    let mut line = None;
    let state = (|| {
        let (journal, run) = Journal::open(home, id)?;
        identify(id, &run, &mut row)?;
        let data = JournalSnapshot::read(&journal)?;
        let snapshot = data.view(&journal, live, StageView::Snapshot);
        let approved = read_state(id, snapshot, details, &mut row)?;
        if short {
            line = Some(summary_line(id, &run, snapshot, &row));
        }
        Ok::<_, GatewayError>(approved)
    })();
    let approved = match state {
        Ok(approved) => approved,
        Err(error) => {
            row["error"] = json!(error.0);
            false
        }
    };
    Observation {
        row,
        approved,
        line,
    }
}

struct JournalSnapshot {
    receipt: Option<WorkerReceipt>,
    records: Vec<Value>,
    result: Option<Value>,
}

impl JournalSnapshot {
    fn read(journal: &Journal) -> Result<Self> {
        // Sample the worker receipt first and the final result after the events.
        let receipt = WorkerReceipt::read(journal);
        let records = journal.snapshot()?;
        let result = read_result(journal)?;
        Ok(Self {
            receipt,
            records,
            result,
        })
    }

    fn view(&self, journal: &Journal, live: bool, view: StageView) -> StageSnapshot<'_> {
        StageSnapshot {
            records: &self.records,
            result: self.result.as_ref(),
            worker: self
                .receipt
                .as_ref()
                .and_then(|receipt| receipt.current(journal, &self.records)),
            live,
            view,
        }
    }
}

/// The waves that own package runs: by linked run id, and by the launch label of
/// an intent whose run was not linked yet.
fn wave_owners(home: &Path, ids: &[String]) -> (HashMap<String, String>, HashMap<String, String>) {
    let (mut runs, mut labels) = (HashMap::new(), HashMap::new());
    for id in ids {
        let Ok((journal, run)) = Journal::open(home, id) else {
            continue;
        };
        if run["workflow"] != "wave" {
            continue;
        }
        let Ok(events) = journal.snapshot() else {
            continue;
        };
        for event in events {
            if let Some(run) = event["runId"]
                .as_str()
                .filter(|_| event["kind"] == "wave-launch-run")
            {
                runs.insert(run.to_owned(), id.clone());
            }
            if let Some(label) = event["label"]
                .as_str()
                .filter(|_| event["kind"] == "wave-launch-intent")
            {
                labels.insert(label.to_owned(), id.clone());
            }
        }
    }
    (runs, labels)
}

pub(crate) fn package_isolated(run: &Value) -> bool {
    // Older journals may have only the top-level flag. The default is in-place.
    run["inputs"]["args"]["isolated"]
        .as_bool()
        .or_else(|| run["isolated"].as_bool())
        .unwrap_or(false)
}

pub(crate) fn repo_identity(path: &Path) -> Result<PathBuf> {
    if !path.is_dir() {
        return fail(format!(
            "Expected a Git repository directory: {}",
            path.display()
        ));
    }
    let common = Git::new(path).run(&["rev-parse", "--git-common-dir"])?;
    let common = Path::new(common.trim_end_matches(['\r', '\n']));
    if common.is_absolute() {
        return Ok(fs::canonicalize(common)?);
    }
    // Resolve relative output from Git against the physical directory, including through aliases.
    Ok(fs::canonicalize(fs::canonicalize(path)?.join(common))?)
}

fn filter_repo(home: &Path, ids: &mut Vec<String>, repo: Option<&Path>) {
    let Some(repo) = repo else { return };
    let mut identities = HashMap::new();
    ids.retain(|id| {
        let Ok((_, run)) = Journal::open(home, id) else {
            return false;
        };
        // A wave's frozen target identifies its row. Its launch links identify ownership.
        let path = if run["workflow"] == "wave" {
            run["inputs"]["repo"]
                .as_str()
                .or_else(|| run["repo"].as_str())
        } else {
            run["repo"].as_str()
        };
        let Some(path) = path else { return false };
        let identity = identities
            .entry(path.to_owned())
            .or_insert_with(|| repo_identity(Path::new(path)).ok());
        identity.as_deref() == Some(repo)
    });
}

struct Integration {
    reference: String,
    commit: String,
    landed: bool,
    landable: bool,
    legacy_base: Option<String>,
}

impl Integration {
    fn landed(&self, run: &Value) -> bool {
        if self.landed {
            return true;
        }
        // Older land calls left only the fast-forward in Git. Use the run's pinned
        // branch and the recorded integration commit. A base/no-op proves nothing.
        let (Some(base), Some(repo), Some(branch)) = (
            self.legacy_base.as_deref(),
            run["repo"].as_str(),
            run["branch"].as_str(),
        ) else {
            return false;
        };
        self.commit != base
            && branch.starts_with("refs/heads/")
            && Git::with_preview(|| {
                Git::new(Path::new(repo))
                    .test(&["merge-base", "--is-ancestor", &self.commit, branch])
                    .is_ok_and(|ancestor| ancestor)
            })
    }
}

fn integration_records(home: &Path) -> HashMap<String, Vec<Integration>> {
    let mut by_run: HashMap<String, Vec<Integration>> = HashMap::new();
    let Ok(dirs) = fs::read_dir(home.join("integrations")) else {
        return by_run;
    };
    for dir in dirs.flatten() {
        if !dir.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some(state) = read_stored(&dir.path().join("state.json")) else {
            continue;
        };
        let (Some(reference), Some(items)) =
            (state["reference"].as_str(), state["integrated"].as_array())
        else {
            continue;
        };
        let landed = state["landed"]["count"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
            .filter(|count| {
                count
                    .checked_sub(1)
                    .and_then(|index| items.get(index))
                    .is_some_and(|item| {
                        item["commit"].is_string() && item["commit"] == state["landed"]["commit"]
                    })
            });
        let landable = state["status"] == "green" && state["pending"].is_null();
        for (index, item) in items.iter().enumerate() {
            let (Some(id), Some(commit)) = (item["runId"].as_str(), item["commit"].as_str()) else {
                continue;
            };
            by_run.entry(id.to_owned()).or_default().push(Integration {
                reference: reference.to_owned(),
                commit: commit.to_owned(),
                landed: landed.is_some_and(|count| index < count),
                landable,
                legacy_base: landed
                    .is_none()
                    .then(|| state["base"].as_str().map(str::to_owned))
                    .flatten(),
            });
        }
    }
    by_run
}

struct AttentionRow {
    modified: Option<SystemTime>,
    row: Value,
    line: Option<String>,
}

fn attention_rows(home: &Path, repo: Option<&Path>, short: bool) -> Result<Vec<AttentionRow>> {
    let flows = journal::flows_dir(home);
    let now = SystemTime::now();
    let mut rows = Vec::new();
    let mut ids = run_ids(&flows)?;
    let (wave_runs, wave_labels) = wave_owners(home, &ids);
    filter_repo(home, &mut ids, repo);
    let integrations = integration_records(home);
    for id in ids {
        let dir = flows.join(&id);
        let live = Journal::active_at(&dir);
        let Ok((journal, run)) = Journal::open(home, &id) else {
            continue;
        };
        let mut row = empty_row(&id);
        if identify(&id, &run, &mut row).is_err() {
            continue;
        }
        let Ok(data) = JournalSnapshot::read(&journal) else {
            continue;
        };
        let snapshot = data.view(&journal, live, StageView::Snapshot);
        let Ok(approved) = read_state(&id, snapshot, true, &mut row) else {
            continue;
        };
        let last = last_state_event(snapshot.records).unwrap_or(&Value::Null);
        let receipt = snapshot.worker.unwrap_or(&Value::Null);
        let modified = journal::last_write(&dir);
        let elapsed = modified.map(|time| now.duration_since(time).unwrap_or_default());
        let age = elapsed.map(|elapsed| elapsed.as_secs());
        let status = row["status"].as_str().unwrap_or("");
        let candidate = status == "finished"
            && approved
            && row["workflow"] == "code-package"
            && package_isolated(&run)
            && !snapshot
                .records
                .iter()
                .any(|event| event["kind"] == "application finished");
        // Waves own the integration and landing of their packages.
        let wave = wave_runs
            .get(&id)
            .or_else(|| {
                run["inputs"]["args"]["label"]
                    .as_str()
                    .and_then(|label| wave_labels.get(label))
            })
            .filter(|_| row["workflow"] == "code-package");
        let integration = if candidate && wave.is_none() {
            let records = integrations.get(&id).map(Vec::as_slice).unwrap_or_default();
            if records.iter().any(|record| record.landed(&run)) {
                continue;
            }
            records.iter().min_by(|a, b| a.reference.cmp(&b.reference))
        } else {
            None
        };
        let kind = match status {
            "waiting" => "waiting",
            "stopped" => "stopped",
            "interrupted" => "interrupted",
            _ if integration.is_some() => "integrated",
            _ if candidate => "candidate",
            "running" if stale(live, age, row.get("providerWait")) => "stale",
            _ => continue,
        };
        let workflow = row["workflow"].as_str().unwrap_or("");
        let resume = if workflow == "wave" {
            format!("zodchi flow wave resume {id}")
        } else if row["providerWait"]["stopReason"] == "timed_out" {
            format!("zodchi flow {workflow} --resume {id} --resume-approval <file.json>")
        } else {
            format!("zodchi flow {workflow} --resume {id}")
        };
        let close = format!("zodchi flow close {id} --reason <text>");
        let commands = match (kind, integration, wave) {
            ("waiting", _, _) => vec![
                format!("zodchi flow reply {id} --file <text>"),
                resume,
                close,
            ],
            ("stopped" | "interrupted", _, _) => vec![resume, close],
            ("integrated", Some(record), _) => vec![if record.landable {
                format!("zodchi flow land {}", record.reference)
            } else {
                format!("zodchi flow integrate --status {}", record.reference)
            }],
            ("candidate", _, Some(wave)) => vec![format!("zodchi flow wave status {wave}")],
            ("candidate", _, None) => vec![format!("zodchi flow apply {id}")],
            _ => vec![],
        };
        let cause = row["question"]
            .as_str()
            .or_else(|| last["question"].as_str())
            .or_else(|| last["what"].as_str())
            .or_else(|| last["reason"].as_str())
            .or_else(|| last["stoppedAt"].as_str())
            .or_else(|| receipt["reason"].as_str())
            .or_else(|| receipt["stoppedAt"].as_str())
            .unwrap_or(match kind {
                "interrupted" => "Worker gone; run can be resumed",
                "candidate" => "Approved candidate awaits application",
                "stale" => "Live journal has not changed for over an hour",
                "waiting" => "Waiting for owner",
                _ => "Run stopped",
            });
        let cause = match (kind, integration, wave) {
            ("integrated", Some(record), _) if record.landable => {
                format!("Integrated into {}, awaiting landing", record.reference)
            }
            ("integrated", Some(record), _) => {
                format!(
                    "Integration into {} needs attention before landing",
                    record.reference
                )
            }
            ("candidate", _, Some(wave)) => {
                format!("Approved candidate belongs to wave {wave}, which integrates it")
            }
            _ => cause.split_whitespace().collect::<Vec<_>>().join(" "),
        };
        let line = short.then(|| summary_line(&id, &run, snapshot, &row));
        let age_days = age.map(|seconds| seconds / SECONDS_PER_DAY);
        let old = kind == "waiting"
            && elapsed
                .is_some_and(|elapsed| elapsed > Duration::from_secs(OLD_DAYS * SECONDS_PER_DAY));
        let row = json!({
            "runId": id, "workflow": row["workflow"], "label": row["label"], "kind": kind,
            "cause": cause, "secondsSinceLastWrite": age, "commands": commands,
            "lastWriteAt": modified.and_then(utc_timestamp), "ageDays": age_days, "old": old,
        });
        rows.push(AttentionRow {
            modified,
            row,
            line,
        });
    }
    rows.sort_by(|a, b| {
        a.modified
            .cmp(&b.modified)
            .then_with(|| a.row["runId"].as_str().cmp(&b.row["runId"].as_str()))
    });
    Ok(rows)
}

#[derive(Default)]
struct ListOptions {
    repo: Option<PathBuf>,
    short: bool,
    active: bool,
    live: bool,
    json: bool,
}

impl ListOptions {
    fn parse(args: &[String], attention: bool) -> Result<Self> {
        let mut options = Self::default();
        let mut args = args.iter().map(String::as_str);
        while let Some(flag) = args.next() {
            match flag {
                "--repo" if options.repo.is_none() => options.repo = Some(repo_arg(args.next())?),
                "--short" if !options.short => options.short = true,
                "--json" if attention && !options.json => options.json = true,
                "--active" if !attention && !options.active => options.active = true,
                "--live" if !attention && !options.live => options.live = true,
                _ => return fail(USAGE),
            }
        }
        options.short &= !options.json;
        Ok(options)
    }
}

fn repo_arg(arg: Option<&str>) -> Result<PathBuf> {
    let Some(path) = arg.filter(|arg| !arg.is_empty() && !arg.starts_with("--")) else {
        return fail("--repo needs a Git repository directory.");
    };
    repo_identity(Path::new(path))
}

pub(crate) fn attention_output(args: &[String], text: Option<&mut Option<String>>) -> Result<Exit> {
    let options = ListOptions::parse(args, true)?;
    let text = text.filter(|_| options.short);
    let rows = attention_rows(
        &Config::new(None)?.home,
        options.repo.as_deref(),
        text.is_some(),
    )?;
    if let Some(text) = text {
        let mut lines = Vec::new();
        for item in rows.iter().filter(|item| item.row["old"] != true) {
            render_attention(item, &mut lines);
        }
        let mut old = rows
            .iter()
            .filter(|item| item.row["old"] == true)
            .peekable();
        if old.peek().is_some() {
            lines.push("older than 7 days:".to_owned());
        }
        for item in old {
            render_attention(item, &mut lines);
        }
        *text = Some(lines.join("\n"));
    }
    Ok(Exit {
        code: if rows.is_empty() { 0 } else { 2 },
        result: Value::Array(rows.into_iter().map(|item| item.row).collect()),
    })
}

fn render_attention(item: &AttentionRow, lines: &mut Vec<String>) {
    if let Some(line) = &item.line {
        let cause = item.row["cause"].as_str().unwrap_or_default();
        lines.push(format!("{line}  {cause}"));
        lines.extend(
            item.row["commands"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|command| format!("  {command}")),
        );
    }
}

fn hint(home: &Path, repo: Option<&Path>, shown: &[String]) {
    if let Ok(rows) = attention_rows(home, repo, false) {
        let count = rows
            .iter()
            .filter(|item| {
                item.row["runId"]
                    .as_str()
                    .is_some_and(|id| !shown.iter().any(|shown| shown == id))
            })
            .count();
        if count > 0 {
            eprintln!("{count} runs need attention: zodchi flow attention");
        }
    }
}

pub(crate) fn list_output(args: &[String], text: Option<&mut Option<String>>) -> Result<Exit> {
    let options = ListOptions::parse(args, false)?;
    let text = text.filter(|_| options.short);
    let home = Config::new(None)?.home;
    let flows = journal::flows_dir(&home);
    let now = SystemTime::now();
    let mut rows = Vec::new();
    let repo = options.repo.as_deref();
    let mut ids = run_ids(&flows)?;
    filter_repo(&home, &mut ids, repo);
    for id in ids {
        let dir = flows.join(&id);
        let live = Journal::active_at(&dir);
        if options.live && !live {
            continue;
        }
        let Observation { mut row, line, .. } = observe(&home, &id, live, false, text.is_some());
        if options.active
            && (matches!(row["status"].as_str(), Some("finished" | "closed"))
                || (!live && row["waiting"].is_null()))
        {
            continue;
        }
        let modified = journal::last_write(&dir);
        let timestamp = modified.and_then(utc_timestamp);
        let age = modified.map(|time| now.duration_since(time).unwrap_or_default().as_secs());
        if row["error"].is_null() {
            row["error"] = if timestamp.is_some() {
                Value::Null
            } else {
                json!("No readable journal file modification time.")
            };
        }
        row["lastWriteAt"] = json!(timestamp);
        row["secondsSinceLastWrite"] = json!(age);
        row["live"] = json!(live);
        row["stale"] = json!(stale(live, age, row.get("providerWait")));
        rows.push((modified, id, row, line));
    }
    rows.sort_by(|(a_time, a_id, ..), (b_time, b_id, ..)| {
        b_time.cmp(a_time).then_with(|| a_id.cmp(b_id))
    });
    hint(
        &home,
        repo,
        &rows
            .iter()
            .map(|(_, id, ..)| id.clone())
            .collect::<Vec<_>>(),
    );
    if let Some(text) = text {
        *text = Some(
            rows.iter()
                .map(|(_, _, row, line)| {
                    line.clone().unwrap_or_else(|| {
                        let mut row = row.clone();
                        row["state"] = json!("error");
                        control::run_line(&row)
                    })
                })
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    Ok(Exit {
        code: 0,
        result: Value::Array(rows.into_iter().map(|(_, _, row, _)| row).collect()),
    })
}

fn utc_timestamp(time: SystemTime) -> Option<String> {
    const NANOS_PER_SECOND: i128 = 1_000_000_000;
    const SECONDS_PER_DAY: i128 = 86_400;
    const DAYS_PER_CYCLE: i128 = 146_097;
    let nanos = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(error) => -(error.duration().as_nanos() as i128),
    };
    let seconds = nanos.div_euclid(NANOS_PER_SECOND);
    let days = seconds.div_euclid(SECONDS_PER_DAY);
    // Every 400 Gregorian years contain 97 leap days. Start at the cycle containing the file time.
    let mut year = 1970 + 400 * days.div_euclid(DAYS_PER_CYCLE);
    let mut day = days.rem_euclid(DAYS_PER_CYCLE);
    let leap = loop {
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let year_days = 365 + leap as i128;
        if day < year_days {
            break leap;
        }
        day -= year_days;
        year += 1;
    };
    if !(0..=9999).contains(&year) {
        return None;
    }
    let mut month = 1;
    for length in [
        31,
        28 + leap as i128,
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if day < length {
            break;
        }
        day -= length;
        month += 1;
    }
    let day = day + 1;
    let clock = seconds.rem_euclid(SECONDS_PER_DAY);
    let (hour, minute, second) = (clock / 3600, clock / 60 % 60, clock % 60);
    let fraction = nanos.rem_euclid(NANOS_PER_SECOND);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:09}Z"
    ))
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

impl<'a> WaitOptions<'a> {
    fn parse(args: &'a [String]) -> Result<Self> {
        let stage_mode = args.windows(2).any(|pair| pair == ["--on", "stage"]);
        let mut options = Self {
            ids: Vec::new(),
            all: false,
            repo: None,
            timeout: None,
            on_stage: false,
            json: false,
            after: None,
        };
        let mut args = args.iter().map(String::as_str);
        while let Some(arg) = args.next() {
            match arg {
                "--all" if !options.all => options.all = true,
                "--repo" if options.repo.is_none() => options.repo = Some(repo_arg(args.next())?),
                "--on" if stage_mode && !options.on_stage => {
                    if args.next() != Some("stage") {
                        return fail(USAGE);
                    }
                    options.on_stage = true;
                }
                "--after" if stage_mode && options.after.is_none() => {
                    options.after = Some(args.next().ok_or_else(|| {
                        GatewayError("--after needs a stage cursor or start.".into())
                    })?);
                }
                "--json" if stage_mode => options.json = true,
                "--timeout-min" if options.timeout.is_none() => {
                    let Some(timeout) = args
                        .next()
                        .and_then(|value| value.parse::<f64>().ok())
                        .and_then(|minutes| Duration::try_from_secs_f64(minutes * 60.0).ok())
                    else {
                        return fail(format!(
                            "--timeout-min needs a finite, nonnegative duration in minutes.\n{USAGE}"
                        ));
                    };
                    options.timeout = Some(timeout);
                }
                id if journal::is_run_id(id) => options.ids.push(id),
                _ => return fail(USAGE),
            }
        }
        // --all takes no IDs. A named wait takes at least one ID.
        if options.all != options.ids.is_empty()
            || stage_mode != options.on_stage
            || (!options.all && options.repo.is_some())
        {
            return fail(USAGE);
        }
        Ok(options)
    }
}

pub(crate) fn wait(args: &[String], text: Option<&mut Option<String>>) -> Result<Exit> {
    let options = WaitOptions::parse(args)?;
    let started = Instant::now();
    if options.on_stage {
        return wait_stages(options, started, text);
    }
    let home = Config::new(None)?.home;
    let flows = journal::flows_dir(&home);
    let repo = options.repo.as_deref();
    let ids = if options.all {
        let mut ids = run_ids(&flows)?;
        filter_repo(&home, &mut ids, repo);
        ids.retain(|id| Journal::active_at(&flows.join(id)));
        if ids.is_empty() {
            hint(&home, repo, &[]);
            return fail("No live runs to wait for.");
        }
        ids
    } else {
        for id in &options.ids {
            let dir = flows.join(id);
            if !dir.is_dir() || matches!(dir.join("run.json").try_exists(), Ok(false)) {
                return fail(format!("No run {id} in {}.", flows.display()));
            }
        }
        options.ids.into_iter().map(str::to_owned).collect()
    };

    loop {
        let mut rows = Vec::with_capacity(ids.len());
        for id in &ids {
            let live = Journal::active_at(&flows.join(id));
            let Observation { row, approved, .. } = observe(&home, id, live, true, false);
            if row["status"] != "running" {
                hint(&home, repo, std::slice::from_ref(id));
                return Ok(Exit {
                    code: if approved { 0 } else { 2 },
                    result: row,
                });
            }
            rows.push(row);
        }
        let sleep = if let Some(timeout) = options.timeout {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                hint(&home, repo, &ids);
                return Ok(Exit {
                    code: 3,
                    result: json!({ "status": "timeout", "runs": rows }),
                });
            }
            remaining.min(POLL_INTERVAL)
        } else {
            POLL_INTERVAL
        };
        thread::sleep(sleep);
    }
}

#[derive(Clone, Copy)]
struct StageVisit<'a> {
    definition: Stage<'a>,
    step: &'a str,
    round: Option<u64>,
    attempt: u64,
    since: Option<&'a str>,
}

impl<'a> StageVisit<'a> {
    fn same_step(self, other: Stage<'_>) -> bool {
        self.definition.name == other.name
            && self.definition.round == other.round
            && self.definition.attempt == other.attempt
    }

    fn same_stage(self, other: Self) -> bool {
        self.same_step(other.definition)
            && (self.round == other.round || self.round.is_none() || other.round.is_none())
    }

    fn point(self) -> StagePoint<'a> {
        StagePoint {
            name: Some(self.definition.name),
            round: self.round,
            attempt: Some(self.attempt),
            since: self.since,
            queued_behind: None,
        }
    }
}

#[derive(Default)]
struct StepAttempts {
    reruns: u64,
    started: u64,
}

fn stage_visit<'a>(
    workflow: &str,
    run: &Value,
    event: &'a Value,
    step: &'a str,
    current: Option<StageVisit<'a>>,
    attempts: &HashMap<&str, StepAttempts>,
    wait_stage: Option<&'a str>,
) -> Option<StageVisit<'a>> {
    let queued_setup =
        if workflow == "code-package" && event["kind"] == "waiting for the check slot" {
            step.strip_prefix("setup ")
        } else {
            None
        };
    let explicit = wait_stage;
    let mut definition = if let Some(name) = explicit {
        let existing = current.filter(|visit| visit.definition.name == name);
        Stage {
            name,
            round: existing.and_then(|visit| visit.definition.round),
            attempt: existing.and_then(|visit| visit.definition.attempt),
            continuation_of: None,
        }
    } else {
        public_stage(workflow, queued_setup.unwrap_or(step))?
    };
    if queued_setup.is_some() {
        // Writer setup shares the check slot, and the queue itself belongs to checks.
        definition.name = public_stage(workflow, "checks")?.name;
        if current.is_some_and(|visit| {
            visit.definition.name == definition.name && visit.round == definition.round
        }) {
            return current;
        }
    }
    let previous = current.filter(|visit| visit.same_step(definition));
    let round = event["round"]
        .as_u64()
        .or_else(|| previous.and_then(|visit| visit.round))
        .or(definition.round)
        .or_else(|| run["round"].as_u64())
        .or_else(|| {
            current
                .filter(|_| workflow == "code-package")
                .and_then(|visit| visit.round)
        });
    // Continuations belong to their parent's attempt. Preparation records use
    // attempt 1 for the saved checkout, even when a later writer attempt uses it.
    let step = definition.continuation_of.unwrap_or(step);
    let known_attempt = attempts
        .get(step)
        .map(|known| known.started.max(known.reruns + 1));
    let recorded_attempt = event["attempt"].as_u64();
    let attempt = if definition.continuation_of.is_some() {
        Some(known_attempt.unwrap_or(1))
    } else if event["kind"] == "writer prepared" {
        known_attempt.or(recorded_attempt)
    } else {
        recorded_attempt.or(known_attempt)
    }
    .or(definition.attempt)
    .unwrap_or(1);
    Some(StageVisit {
        definition,
        step,
        round,
        attempt,
        since: event["at"].as_str(),
    })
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

fn public_record(
    id: &str,
    run: &Value,
    state: &str,
    seq: u64,
    outcome: Option<&str>,
    stage: StagePoint<'_>,
    as_of_ms: Option<i128>,
) -> Value {
    let label = run["label"]
        .as_str()
        .or_else(|| run["inputs"]["args"]["label"].as_str());
    let mut row = json!({
        "runId": id, "label": label, "workflow": run["workflow"], "state": state, "seq": seq,
    });
    stage.describe(&mut row, as_of_ms);
    if let Some(outcome) = outcome {
        row["outcome"] = json!(outcome);
    }
    row
}

fn finish_outcome<'a>(event: &'a Value, result: &'a Value) -> &'a str {
    result["verdict"]
        .as_str()
        .or_else(|| event["verdict"].as_str())
        .or_else(|| result["status"].as_str())
        .or_else(|| event["status"].as_str())
        .unwrap_or_else(|| {
            if !result["refused"].is_null() {
                "refused"
            } else {
                "finished"
            }
        })
}

fn summary_line(id: &str, run: &Value, snapshot: StageSnapshot<'_>, row: &Value) -> String {
    match stage_batch(id, run, snapshot, None) {
        Ok(batch) => control::run_line(&batch.current),
        Err(_) => {
            let mut row = row.clone();
            row["state"] = row["status"].clone();
            control::run_line(&row)
        }
    }
}

fn stage_batch(
    id: &str,
    run: &Value,
    snapshot: StageSnapshot<'_>,
    after: Option<StagePosition>,
) -> Result<StageBatch> {
    let StageSnapshot {
        records,
        result,
        worker,
        live,
        view,
    } = snapshot;
    let has_wait = records.iter().any(|event| {
        matches!(
            event["kind"].as_str(),
            Some(
                "provider wait entered"
                    | "provider wait changed"
                    | "provider wait extended"
                    | "provider wait exited"
            )
        ) || (event["kind"] == "stop" && event.get("providerWait").is_some())
    });
    let mut checkpoint = has_wait.then(zodchi_flow_engine::external_wait::Checkpoint::default);
    let Some(workflow) = run["workflow"].as_str().filter(|name| !name.is_empty()) else {
        return fail(format!("The journal for {id} has no workflow in run.json."));
    };
    let finish = finished_event(records, result);
    let finish_seq = finish.and_then(|event| event["seq"].as_u64());
    let last = last_state_event(records).unwrap_or(&Value::Null);
    let tail = records
        .last()
        .and_then(|event| event["seq"].as_u64())
        .unwrap_or(if view == StageView::Snapshot {
            records.len() as u64
        } else {
            0
        });
    if after.is_some_and(|position| position.seq > tail) {
        return fail(format!(
            "The stage cursor is ahead of the journal for {id}."
        ));
    }
    let position = after.unwrap_or_else(|| {
        let mut seq = tail;
        if finish_seq.is_none()
            && matches!(last["kind"].as_str(), Some("waiting" | "stop" | "finished"))
        {
            seq = last["seq"].as_u64().unwrap_or(tail).saturating_sub(1);
        }
        StagePosition {
            seq,
            ..StagePosition::default()
        }
    });
    let mut batch = StageBatch {
        position,
        needs_attention: false,
        events: Vec::new(),
        text: Vec::new(),
        current: Value::Null,
    };
    if position.finished {
        if let Some(checkpoint) = checkpoint.as_mut() {
            for event in records {
                checkpoint.advance(event)?;
            }
        }
        return Ok(batch);
    }
    let mut current: Option<StageVisit> = None;
    let mut attention_stage = None;
    let mut finish_stage = None;
    let mut queued_behind = None;
    let mut attempts: HashMap<&str, StepAttempts> = HashMap::new();
    let mut last_seq = 0_u64;
    for (index, event) in records.iter().enumerate() {
        // This is the only transition in the replay loop, before any early continue.
        if let Some(checkpoint) = checkpoint.as_mut() {
            checkpoint.advance(event)?;
        }
        // Short status can read legacy events. Stage cursors still require explicit sequences.
        let seq = event["seq"].as_u64().or_else(|| {
            (view == StageView::Snapshot && event["seq"].is_null())
                .then_some(last_seq.saturating_add(1))
        });
        let (Some(seq), Some(kind)) = (seq.filter(|seq| *seq > last_seq), event["kind"].as_str())
        else {
            return fail(format!(
                "The journal for {id} has an event with an invalid sequence or kind."
            ));
        };
        last_seq = seq;
        let wait_stage = if matches!(
            kind,
            "provider wait entered" | "provider wait changed" | "provider wait exited"
        ) || (kind == "stop" && event.get("providerWait").is_some())
        {
            checkpoint
                .as_ref()
                .and_then(|checkpoint| checkpoint.stage())
        } else {
            None
        };
        let step = wait_stage
            .or_else(|| event["checkStep"].as_str())
            .or_else(|| event["step"].as_str());
        let previous = current;
        let mut stage = current;
        let reported = match kind {
            "rerun" => {
                if let Some(step) = step {
                    attempts.entry(step).or_default().reruns += 1;
                }
                continue;
            }
            "waiting" | "stop" => {
                stage = step
                    .and_then(|step| {
                        stage_visit(workflow, run, event, step, current, &attempts, wait_stage)
                    })
                    .or(current);
                if let Some((visit, before)) = stage
                    .zip(current)
                    .filter(|(visit, before)| visit.same_stage(*before))
                {
                    stage = Some(StageVisit {
                        since: before.since,
                        ..visit
                    });
                }
                if std::ptr::eq(event, last) {
                    attention_stage = stage;
                }
                if kind == "waiting" {
                    "question"
                } else {
                    "stopped"
                }
            }
            "finished" if finish.is_some_and(|finish| std::ptr::eq(finish, event)) => {
                finish_stage = stage;
                "finished"
            }
            "provider wait entered"
            | "provider wait changed"
            | "provider wait extended"
            | "provider wait exited" => {
                let visit = if kind == "provider wait extended" {
                    current
                } else {
                    step.and_then(|step| {
                        stage_visit(workflow, run, event, step, current, &attempts, wait_stage)
                    })
                };
                let Some(mut visit) = visit else {
                    continue;
                };
                if let Some(before) = current.filter(|before| visit.same_stage(*before)) {
                    visit.since = before.since;
                }
                current = Some(visit);
                stage = current;
                "stage"
            }
            "intent"
            | "submitted"
            | "done"
            | "writer prepared"
            | "writer turn started"
            | "sources"
            | "fact batch"
            | "waiting for the check slot"
            | "check slot acquired"
            | "check started"
            | "child intent"
            | "editor intent"
            | "read intent"
            | "publishing"
            | "ops-start"
            | "ops-done"
            | "render allocation"
            | "render intent"
            | "youtube channel checked"
            | "youtube session saved"
            | "youtube uploaded"
            | "youtube processing" => {
                let Some(visit) = step.and_then(|step| {
                    stage_visit(workflow, run, event, step, current, &attempts, None)
                }) else {
                    continue;
                };
                let started = &mut attempts.entry(visit.step).or_default().started;
                let retry = visit.attempt > (*started).max(1);
                *started = (*started).max(visit.attempt);
                if kind == "waiting for the check slot" {
                    queued_behind = event["holder"].as_str();
                } else if matches!(kind, "check slot acquired" | "check started" | "done")
                    || previous.is_some_and(|before| !visit.same_stage(before))
                    || retry
                {
                    queued_behind = None;
                }
                if let Some(before) = previous.filter(|before| visit.same_stage(*before) && !retry)
                {
                    current = Some(StageVisit {
                        round: before.round.or(visit.round),
                        ..before
                    });
                    continue;
                }
                current = Some(StageVisit {
                    since: event["at"].as_str(),
                    ..visit
                });
                stage = current;
                "stage"
            }
            _ => continue,
        };
        // A confirmed finish can still be undelivered after a later stage or stop.
        if view == StageView::Snapshot || (seq <= position.seq && finish_seq != Some(seq)) {
            continue;
        }
        let (state, outcome) = match reported {
            "question" => ("waiting", None),
            "stopped" => ("stopped", None),
            "finished" => (
                "finished",
                result.map(|result| finish_outcome(event, result)),
            ),
            _ => ("running", None),
        };
        let mut point = stage.map(StageVisit::point).unwrap_or_default();
        // Keep the legacy JSON queue field restricted to the transition into the queue.
        if view != StageView::Events
            || (reported == "stage" && kind == "waiting for the check slot")
        {
            point.queued_behind = queued_behind;
        }
        let mut row = public_record(
            id,
            run,
            state,
            seq,
            outcome,
            point,
            event["at"].as_str().and_then(parse_iso_ms),
        );
        if let Some(wait) = checkpoint.as_ref().and_then(|checkpoint| checkpoint.wait()) {
            row["providerWait"] = wait.clone();
        }
        if view != StageView::Text {
            row["at"] = event["at"].clone();
            row["kind"] = json!(reported);
        }
        match reported {
            "stage" => {
                row["previousStage"] = json!(previous.map(|visit| visit.definition.name));
            }
            "question" => {
                batch.needs_attention = true;
                if view != StageView::Text {
                    row["question"] = event["question"].clone();
                }
            }
            "stopped" => {
                batch.needs_attention = true;
                row["stoppedAt"] = json!(event["stoppedAt"].as_str().or(step));
            }
            "finished" => {
                let result = result.expect("a confirmed finish has a result");
                batch.position.finished = true;
                batch.position.receipt_stop_seq = None;
                batch.needs_attention |= !finished_approved(workflow, result);
                if let Some(at) = result["stoppedAt"]
                    .as_str()
                    .or_else(|| event["stoppedAt"].as_str())
                {
                    row["stoppedAt"] = json!(at);
                }
            }
            _ => unreachable!(),
        }
        let receipt = worker.filter(|_| std::ptr::eq(event, last));
        batch.push(
            row,
            run,
            &records[..=index],
            result.filter(|_| reported == "finished"),
            receipt,
            view,
        );
        batch.position.seq = batch.position.seq.max(seq);
    }
    let seq = last["seq"].as_u64().unwrap_or(0);
    if view == StageView::Snapshot {
        let state = match status_outcome(last, finish.is_some(), live, worker.is_some()) {
            "closed" => "finished",
            "processing" => "running",
            state => state,
        };
        let visit = match state {
            "finished" => finish_stage,
            "waiting" | "stopped" => attention_stage.or(current),
            "ready" => last["step"]
                .as_str()
                .and_then(|step| stage_visit(workflow, run, last, step, current, &attempts, None))
                .or(current),
            _ => current,
        };
        let mut point = visit.map(StageVisit::point).unwrap_or_default();
        if state != "finished" {
            point.queued_behind = queued_behind;
        }
        let outcome = finish
            .zip(result)
            .map(|(event, result)| finish_outcome(event, result));
        let as_of_ms = match finish {
            Some(event) => event["at"].as_str().and_then(parse_iso_ms),
            None => Some(now_ms()),
        };
        let mut row = public_record(id, run, state, last_seq, outcome, point, as_of_ms);
        control::describe_run(&mut row, run, records, finish.and(result), worker);
        if let Some(wait) = checkpoint.as_ref().and_then(|checkpoint| checkpoint.wait()) {
            row["providerWait"] = wait.clone();
        }
        batch.current = row;
    } else if let Some(receipt) = worker.filter(|_| {
        last["kind"] != "stop"
            && batch.position.receipt_stop_seq != Some(seq)
            && status_outcome(last, finish_seq.is_some(), live, true) == "stopped"
    }) {
        let mut point = current.map(StageVisit::point).unwrap_or_default();
        if view != StageView::Events {
            point.queued_behind = queued_behind;
        }
        let mut row = public_record(
            id,
            run,
            "stopped",
            seq,
            None,
            point,
            last["at"].as_str().and_then(parse_iso_ms),
        );
        if view != StageView::Text {
            row["at"] = last["at"].clone();
            row["kind"] = json!("stopped");
        }
        row["stoppedAt"] = json!(receipt["stoppedAt"]
            .as_str()
            .or_else(|| last["stoppedAt"].as_str())
            .or_else(|| last["checkStep"].as_str())
            .or_else(|| last["step"].as_str()));
        batch.push(row, run, records, None, Some(receipt), view);
        batch.needs_attention = true;
        batch.position.seq = batch.position.seq.max(seq);
        batch.position.receipt_stop_seq = Some(seq);
    }
    Ok(batch)
}

impl StageBatch {
    fn push(
        &mut self,
        mut row: Value,
        run: &Value,
        records: &[Value],
        result: Option<&Value>,
        worker: Option<&Value>,
        view: StageView,
    ) {
        if view == StageView::Events {
            // Preserve the wire field order as well as the fields of the existing watcher.
            let mut event = json!({
                "runId": row["runId"], "seq": row["seq"], "at": row["at"],
                "workflow": row["workflow"], "label": row["label"], "kind": row["kind"],
            });
            if !has_stage_table(run["workflow"].as_str().unwrap_or_default()) {
                event["stageCoverage"] = json!("generic");
            }
            for field in [
                "stage",
                "round",
                "attempt",
                "previousStage",
                "queuedBehind",
                "question",
                "outcome",
                "stoppedAt",
                "providerWait",
            ] {
                if let Some(value) = row.get(field) {
                    event[field] = value.clone();
                }
            }
            if row["providerWait"].is_object() {
                event["stageSince"] = row["stageSince"].clone();
                event["elapsedSec"] = row["elapsedSec"].clone();
            }
            row = event;
        } else {
            control::describe_run(&mut row, run, records, result, worker);
            if view == StageView::Text {
                self.text.push(control::render_run(&row));
                return;
            }
        }
        self.events.push(row);
    }
}

pub(crate) fn short_status(id: &str, handoff: bool) -> Result<Exit> {
    let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    let live = journal.active();
    let data = JournalSnapshot::read(&journal)?;
    let snapshot = data.view(&journal, live, StageView::Snapshot);
    let current = stage_batch(id, &run, snapshot, None)?.current;
    Ok(Exit {
        code: 0,
        result: if handoff {
            // A reply or resume supersedes an earlier worker receipt.
            let receipt = match current["state"].as_str() {
                Some("finished") => snapshot.result,
                Some("waiting" | "stopped") => snapshot.worker,
                _ => None,
            };
            json!({ "schemaVersion": 1, "run": current,
                "handoff": control::describe_handoff(&run, snapshot.records, receipt) })
        } else {
            json!({ "schemaVersion": 1, "run": current })
        },
    })
}

fn wait_stages(
    options: WaitOptions<'_>,
    started: Instant,
    text: Option<&mut Option<String>>,
) -> Result<Exit> {
    let (view, text) = match (options.json, text) {
        (true, _) => (StageView::Events, None),
        (false, Some(text)) => (StageView::Text, Some(text)),
        (false, None) => (StageView::DetailedEvents, None),
    };
    let replay = options.after == Some("start");
    let mut positions = match options.after {
        Some(cursor) if !replay => decode_stage_cursor(cursor)?,
        _ => StageCursor::new(),
    };
    let home = std::env::var_os("ZODCHI_HOME")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| user_home().join(".zodchi"));
    let flows = journal::flows_dir(&home);
    let mut ids = if options.all {
        let mut live = run_ids(&flows)?;
        live.retain(|id| Journal::active_at(&flows.join(id)));
        live.extend(positions.keys().cloned());
        live
    } else {
        options.ids.iter().map(|id| (*id).to_owned()).collect()
    };
    ids.sort();
    ids.dedup();
    filter_repo(&home, &mut ids, options.repo.as_deref());
    if ids.is_empty() {
        return fail("No live runs to wait for.");
    }
    positions.retain(|id, _| ids.binary_search(id).is_ok());

    loop {
        let mut events = Vec::new();
        let mut lines = Vec::new();
        let mut all_finished = true;
        let mut needs_attention = false;
        for id in &ids {
            let position = positions.get(id).copied();
            if position.is_some_and(|position| position.finished) {
                continue;
            }
            let (journal, run) = Journal::open(&home, id)?;
            // Sample worker state before its receipt and the journal, as status does.
            let live = journal.active();
            let data = JournalSnapshot::read(&journal)?;
            let snapshot = data.view(&journal, live, view);
            let after = position.or_else(|| replay.then(StagePosition::default));
            let batch = stage_batch(id, &run, snapshot, after)?;
            positions.insert(id.clone(), batch.position);
            all_finished &= batch.position.finished;
            needs_attention |= batch.needs_attention;
            events.extend(batch.events);
            lines.extend(batch.text);
        }
        if !events.is_empty() || !lines.is_empty() {
            let cursor = encode_stage_cursor(&positions);
            if let Some(text) = text {
                lines.push(format!("cursor: {cursor}"));
                *text = Some(lines.join("\n"));
            }
            return Ok(Exit {
                code: if needs_attention { 2 } else { 0 },
                result: json!({ "schemaVersion": 1, "status": "changed", "events": events, "cursor": cursor }),
            });
        }
        if all_finished {
            return fail(
                "All selected runs have finished and their finishes were already delivered.",
            );
        }
        let sleep = if let Some(timeout) = options.timeout {
            let remaining = timeout.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                let cursor = encode_stage_cursor(&positions);
                if let Some(text) = text {
                    *text = Some(format!("timeout\ncursor: {cursor}"));
                }
                return Ok(Exit {
                    code: 3,
                    result: json!({ "schemaVersion": 1, "status": "timeout", "events": [], "cursor": cursor }),
                });
            }
            remaining.min(POLL_INTERVAL)
        } else {
            POLL_INTERVAL
        };
        thread::sleep(sleep);
    }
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
