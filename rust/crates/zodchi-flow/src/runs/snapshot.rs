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
