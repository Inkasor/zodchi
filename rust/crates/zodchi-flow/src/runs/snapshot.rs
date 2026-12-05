use super::*;

// The result is optional and published by rename. A present, unreadable result is journal damage.
pub(super) fn read_result(journal: &Journal) -> Result<Option<Value>> {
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

pub(super) fn finished_approved(workflow: &str, result: &Value) -> bool {
    match registry::get(workflow).and_then(|entry| entry.finished_approved) {
        Some(approved) => approved(result),
        None => result["approved"]
            .as_bool()
            .unwrap_or(result["verdict"] == "approved"),
    }
}

impl WorkerReceipt {
    pub(super) fn read(journal: &Journal) -> Option<Self> {
        let file = File::open(journal.file("worker-result.json")).ok()?;
        let modified = file.metadata().ok()?.modified().ok()?;
        let value: Value = serde_json::from_reader(file).ok()?;
        value.is_object().then_some(Self { value, modified })
    }

    pub(super) fn current(&self, journal: &Journal, events: &[Value]) -> Option<&Value> {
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
    let (journal, _) = Journal::open(&Config::new(None)?.home, id)?;
    reconcile_long_status(&journal, status)
}

#[derive(Clone, Copy)]
pub(super) enum RepairReadiness {
    Unchanged,
    BoundFixGrant,
    BoundScopeAnswer,
}

pub(super) enum RepairStatusSurface {
    Long,
    List,
    Short,
}

pub(super) fn project_repair_readiness(
    row: &mut Value,
    surface: RepairStatusSurface,
    readiness: RepairReadiness,
) {
    if matches!(readiness, RepairReadiness::Unchanged) {
        return;
    }
    let Some(object) = row.as_object_mut() else {
        return;
    };
    match surface {
        RepairStatusSurface::Short => {
            object.insert("state".into(), json!("ready"));
            object.remove("questions");
        }
        RepairStatusSurface::List => {
            object.insert("status".into(), json!("ready"));
            object.insert("waiting".into(), Value::Null);
            object.remove("question");
            object.remove("next");
        }
        RepairStatusSurface::Long => {
            object.insert("status".into(), json!("ready"));
            for field in ["lastResult", "answerForm", "question", "next"] {
                object.remove(field);
            }
        }
    }
}

pub(super) fn repair_readiness(records: &[Value], last: Option<&Value>) -> RepairReadiness {
    match zodchi_flow_code_package::checked_repair_answer(records, last) {
        Some(zodchi_flow_code_package::RecordedRepairAnswer::FixGrant) => {
            RepairReadiness::BoundFixGrant
        }
        Some(zodchi_flow_code_package::RecordedRepairAnswer::ScopeApproval) => {
            RepairReadiness::BoundScopeAnswer
        }
        None => RepairReadiness::Unchanged,
    }
}

pub(crate) fn current_status_event(records: &[Value]) -> Option<&Value> {
    let last = last_state_event(records)?;
    if !matches!(
        last["kind"].as_str(),
        Some("rr fix grant" | "rr writer scope approved")
    ) || !matches!(
        repair_readiness(records, Some(last)),
        RepairReadiness::Unchanged
    ) {
        return Some(last);
    }
    let index = records.iter().position(|row| std::ptr::eq(row, last))?;
    let wait = last_state_event(&records[..index]);
    wait.filter(|event| {
        event["kind"] == "waiting"
            && matches!(
                event["reason"].as_str(),
                Some("rr fix limit" | "rr writer scope")
            )
    })
    .or(Some(last))
}

pub(super) fn repair_snapshot(snapshot: StageSnapshot<'_>) -> StageSnapshot<'_> {
    if snapshot.live
        || snapshot
            .result
            .is_some_and(|result| finished_event(snapshot.records, Some(result)).is_some())
    {
        return snapshot;
    }
    let Some(last) = last_state_event(snapshot.records) else {
        return snapshot;
    };
    if !matches!(
        last["kind"].as_str(),
        Some("rr fix grant" | "rr writer scope approved")
    ) || !matches!(
        repair_readiness(snapshot.records, Some(last)),
        RepairReadiness::Unchanged
    ) {
        return snapshot;
    }
    let Some(index) = snapshot
        .records
        .iter()
        .position(|row| std::ptr::eq(row, last))
    else {
        return snapshot;
    };
    let before = &snapshot.records[..index];
    if last_state_event(before).is_some_and(|wait| {
        wait["kind"] == "waiting"
            && matches!(
                wait["reason"].as_str(),
                Some("rr fix limit" | "rr writer scope")
            )
    }) {
        StageSnapshot {
            records: before,
            worker: None,
            ..snapshot
        }
    } else {
        snapshot
    }
}

fn prune_stale_long_receipt(status: &mut Value, current: &Value) {
    let matches = status["event"] == current["kind"] && status["step"] == current["step"];
    let Some(object) = status.as_object_mut() else {
        return;
    };
    object.remove("lastResult");
    if matches {
        for field in ["question", "next", "answerForm"] {
            object.remove(field);
            if let Some(value) = current.get(field).filter(|value| !value.is_null()) {
                object.insert(field.into(), value.clone());
            }
        }
    }
}

fn reconcile_long_status(journal: &Journal, status: &mut Value) -> Result<()> {
    let data = JournalSnapshot::read(journal)?;
    let live = journal.active();
    let snapshot = data.view(journal, live, StageView::Snapshot);
    let last = last_state_event(snapshot.records);
    let effective = repair_snapshot(snapshot);
    let current = last_state_event(effective.records).unwrap_or(&Value::Null);
    if status.get("lastResult").is_some() && snapshot.worker != status.get("lastResult") {
        prune_stale_long_receipt(status, current);
        if status["event"] == current["kind"] && status["step"] == current["step"] {
            status["status"] = json!(status_outcome(current, false, live, false));
        }
    }
    if !live
        && !snapshot
            .result
            .is_some_and(|result| finished_event(snapshot.records, Some(result)).is_some())
    {
        if effective.records.len() != snapshot.records.len() {
            status["status"] = json!("waiting");
            status["event"] = current["kind"].clone();
            status["step"] = current["step"].clone();
            if let Some(object) = status.as_object_mut() {
                object.remove("lastResult");
                object.remove("answerForm");
                object.remove("question");
                object.remove("next");
            }
            for field in ["question", "next"] {
                if let Some(value) = current.get(field).filter(|value| !value.is_null()) {
                    status[field] = value.clone();
                }
            }
        }
        project_repair_readiness(
            status,
            RepairStatusSurface::Long,
            repair_readiness(snapshot.records, last),
        );
    }
    Ok(())
}

pub(super) fn identify(id: &str, run: &Value, row: &mut Value) -> Result<()> {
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

pub(super) fn read_state(
    id: &str,
    snapshot: StageSnapshot<'_>,
    details: bool,
    row: &mut Value,
) -> Result<bool> {
    let snapshot = repair_snapshot(snapshot);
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
    if !live && result.is_none() {
        project_repair_readiness(
            row,
            RepairStatusSurface::List,
            repair_readiness(events, Some(last)),
        );
    }
    Ok(result.is_some_and(|result| finished_approved(&workflow, result)))
}

pub(super) fn empty_row(id: &str) -> Value {
    json!({
        "runId": id, "workflow": null, "label": null, "status": null, "step": null, "waiting": null,
    })
}

impl JournalSnapshot {
    pub(super) fn read(journal: &Journal) -> Result<Self> {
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

    pub(super) fn view(&self, journal: &Journal, live: bool, view: StageView) -> StageSnapshot<'_> {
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

#[cfg(test)]
#[path = "snapshot_repair_live_status_tests.rs"]
mod repair_live_status_tests;
