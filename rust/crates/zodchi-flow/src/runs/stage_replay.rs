use super::*;

#[cfg(test)]
mod slot_wait_tests;

impl<'a> StageVisit<'a> {
    pub(super) fn same_step(self, other: Stage<'_>) -> bool {
        self.definition.name == other.name
            && self.definition.round == other.round
            && self.definition.attempt == other.attempt
    }

    pub(super) fn same_stage(self, other: Self) -> bool {
        self.same_step(other.definition)
            && (self.round == other.round || self.round.is_none() || other.round.is_none())
    }

    pub(super) fn point(self) -> StagePoint<'a> {
        StagePoint {
            name: Some(self.definition.name),
            round: self.round,
            attempt: Some(self.attempt),
            since: self.since,
            queued_behind: None,
        }
    }
}

pub(super) fn stage_visit<'a>(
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

pub(super) fn public_record(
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

pub(super) fn finish_outcome<'a>(event: &'a Value, result: &'a Value) -> &'a str {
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

pub(super) fn stage_batch(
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
    let mut slot_wait = SlotWait::default();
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
        slot_wait.advance(event);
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
                if current.is_some_and(|before| {
                    !visit.same_stage(before) || visit.attempt != before.attempt
                }) {
                    slot_wait.clear();
                }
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
                if kind != "waiting for the check slot"
                    && (retry || previous.is_some_and(|before| !visit.same_stage(before)))
                {
                    slot_wait.clear();
                }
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
        if state == "running" {
            if let Some(text) = as_of_ms.and_then(|now| slot_wait.text(now)) {
                row["checkSlotWait"] = json!(text);
            }
        }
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
    pub(super) fn push(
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

#[derive(Default)]
struct SlotWait<'a> {
    episode: Option<(&'a Value, &'a Value)>,
}

impl<'a> SlotWait<'a> {
    fn advance(&mut self, event: &'a Value) {
        let kind = event["kind"].as_str();
        if kind == Some("waiting for the check slot") {
            let identity = (event["checkStep"].as_str(), event["attempt"].as_u64());
            if identity.0.is_none() || identity.1.is_none() {
                self.clear();
                return;
            }
            let first = self
                .episode
                .filter(|(first, _)| {
                    (first["checkStep"].as_str(), first["attempt"].as_u64()) == identity
                })
                .map_or(event, |(first, _)| first);
            self.episode = Some((first, event));
        } else if matches!(kind, Some("stop" | "waiting" | "finished"))
            || (matches!(
                kind,
                Some("check slot acquired" | "check started" | "done" | "rerun")
            ) && self.episode.is_some_and(|(first, _)| {
                event["checkStep"]
                    .as_str()
                    .or_else(|| event["step"].as_str())
                    == first["checkStep"].as_str()
                    && (kind == Some("rerun")
                        || event["attempt"]
                            .as_u64()
                            .is_none_or(|attempt| Some(attempt) == first["attempt"].as_u64()))
            }))
        {
            self.clear();
        }
    }

    fn clear(&mut self) {
        self.episode = None;
    }

    fn text(&self, as_of_ms: i128) -> Option<String> {
        let (first, latest) = self.episode?;
        let at = parse_iso_ms(first["at"].as_str()?)?;
        let reason = latest["reason"].as_str().filter(|reason| {
            matches!(
                *reason,
                "check slot maintenance"
                    | "all lanes busy"
                    | "same repository on a shared workspace"
                    | "check workspace ownership unknown"
                    | "older waiter first"
                    | "descendant in use"
            )
        })?;
        let count = latest["laneCount"]
            .as_u64()
            .filter(|count| (1..=8).contains(count))?;
        let minutes = (as_of_ms - at).max(0) / 60_000;
        let mut text = format!("waiting for a check slot {minutes}m · {reason}");
        if let Some(held) = latest["lanesHeld"].as_u64().filter(|held| *held <= count) {
            text.push_str(&format!(" · lanes held {held}/{count}"));
        } else if reason != "check slot maintenance"
            || latest.get("lanesHeld") != Some(&Value::Null)
        {
            return None;
        }
        Some(text)
    }
}
