use super::*;

pub(crate) fn printed_at(
    instant: time::OffsetDateTime,
    offset: Option<time::UtcOffset>,
) -> (String, Value) {
    let utc = instant.to_offset(time::UtcOffset::UTC);
    let format = &time::format_description::well_known::Rfc3339;
    let utc_text = utc
        .format(format)
        .expect("current UTC time is RFC3339 representable");
    let utc_clock = format!("{:02}:{:02} UTC", utc.hour(), utc.minute());
    let local_formatted = offset.and_then(|offset| {
        let local = instant.to_offset(offset);
        local
            .format(format)
            .ok()
            .map(|formatted| (offset, local, formatted))
    });
    let (line, local) = if let Some((offset, local, formatted)) = local_formatted {
        let seconds = offset.whole_seconds();
        let sign = if seconds < 0 { '-' } else { '+' };
        let magnitude = seconds.unsigned_abs();
        (
            format!(
                "at {:02}:{:02} local (UTC{}{:02}:{:02}) · {}",
                local.hour(),
                local.minute(),
                sign,
                magnitude / 3600,
                magnitude / 60 % 60,
                utc_clock
            ),
            Some(formatted),
        )
    } else {
        (format!("at {utc_clock}"), None)
    };
    (line, json!({ "utc": utc_text, "local": local }))
}

pub(crate) fn current_printed_at() -> (String, Value) {
    let now = time::OffsetDateTime::now_utc();
    printed_at(now, time::UtcOffset::local_offset_at(now).ok())
}

pub fn status(id: &str) -> Result<Exit> {
    let mut exit = journal::status(id, registry::status_hooks())?;
    crate::runs::discard_stale_receipt(id, &mut exit.result)?;
    // The structured result and its text view carry the same printed-at stamp.
    exit.result["printedAt"] = current_printed_at().1;
    let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    if run["workflow"] == "code-package" && exit.result["status"] == "running" {
        if let Some(startup) = super::execution::worker_startup(&journal) {
            exit.result["workerStartup"] = json!(startup);
        }
    }
    if let Ok(Some(level)) = zodchi_flow_engine::journal::read_project_level(&run) {
        exit.result["projectLevel"] = json!(level.as_str());
    }
    let events = journal.snapshot()?;
    crate::runs::attach_accounting(&mut exit.result, &events);
    add_check_slot_skips(&events, &mut exit.result);
    if exit.result["status"] == "waiting" {
        if let Some(event) = crate::runs::current_status_event(&events)
            .filter(|event| event["kind"] == "waiting" && event["step"] == exit.result["step"])
        {
            add_workflow_form(id, &run, event, &mut exit.result);
        }
    }
    add_free_text_form(id, &mut exit.result);
    add_form_limits(&mut exit.result);
    if exit.result["status"] == "stopped" || exit.result["result"]["stoppedAt"].is_string() {
        if let Ok(short) = crate::runs::short_status(id, false) {
            let row = &short.result["run"];
            if row["state"] == exit.result["status"] && row["stop"].is_object() {
                exit.result["stop"] = row["stop"].clone();
            }
        }
    }
    Ok(exit)
}

fn add_check_slot_skips(events: &[Value], result: &mut Value) {
    let skips: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "check slot skipped")
        .map(|event| {
            json!({ "step": event["step"], "attempt": event["attempt"],
                "slot": event["slot"], "reason": event["reason"] })
        })
        .collect();
    if !skips.is_empty() {
        result["checkSlotSkips"] = json!(skips);
    }
}

pub(super) fn latest_round(result: &Value) -> &Value {
    result["rounds"]
        .as_array()
        .and_then(|rounds| rounds.last())
        .unwrap_or(&Value::Null)
}

pub(super) fn candidate_commit(result: &Value) -> Option<&str> {
    result["candidate"]["commit"]
        .as_str()
        .or_else(|| latest_round(result)["commit"]["commit"].as_str())
        .or_else(|| result["commit"].as_str())
}

pub(super) fn in_place_commit<'a>(
    run: &Value,
    records: &'a [Value],
    result: &'a Value,
) -> Option<&'a str> {
    if run["workflow"] != "code-package" || crate::runs::package_isolated(run) {
        return None;
    }
    latest_round(result)["commit"]["commit"]
        .as_str()
        .or_else(|| result["commit"].as_str())
        .or_else(|| {
            records.iter().rev().find_map(|event| {
                if event["kind"] == "done"
                    && event["step"]
                        .as_str()
                        .is_some_and(|step| step.starts_with("commit "))
                {
                    event["result"]["commit"].as_str()
                } else {
                    None
                }
            })
        })
}

pub(super) fn application(run: &Value, records: &[Value], result: &Value) -> (Option<bool>, Value) {
    let receipt = zodchi_flow_engine::journal::application_status(records)
        .unwrap_or_else(|| result["application"].clone());
    match receipt["status"].as_str() {
        Some("applied") => (Some(true), receipt),
        Some("pending_reconciliation") => (None, receipt),
        _ => {
            if let Some(commit) = in_place_commit(run, records, result) {
                return (Some(true), json!({ "status": "applied", "commit": commit }));
            }
            let applied = (run["workflow"] == "code-package" || receipt["status"] == "pending")
                .then_some(false);
            (applied, receipt)
        }
    }
}

pub(crate) fn describe_run(
    row: &mut Value,
    run: &Value,
    records: &[Value],
    result: Option<&Value>,
    worker: Option<&Value>,
) {
    if let Ok(Some(level)) = zodchi_flow_engine::journal::read_project_level(run) {
        row["projectLevel"] = json!(level.as_str());
    }
    let event = journal::last_state_event(records).unwrap_or(&Value::Null);
    add_check_slot_skips(records, row);
    if let Some(wait) = zodchi_flow_engine::external_wait::checkpoint(records) {
        row["providerWait"] = wait;
    }
    let receipt = result.or(worker).unwrap_or(&Value::Null);
    match row["state"].as_str() {
        Some("waiting") => {
            row["questions"] = questions(
                row["runId"].as_str().unwrap_or_default(),
                row["workflow"].as_str().unwrap_or_default(),
                run,
                records,
                event,
            );
        }
        Some("stopped") => row["stop"] = stopped_details(row, records, event, receipt),
        Some("finished") => {
            let (applied, application) = application(run, records, receipt);
            let verdict = receipt["verdict"].as_str().or_else(|| {
                journal::finished_event(records, result).and_then(|event| event["verdict"].as_str())
            });
            row["finish"] = json!({
                "verdict": verdict, "openFindings": receipt["openFindings"].as_array().map(Vec::len),
                "candidateCommit": candidate_commit(receipt).or_else(|| in_place_commit(run, records, receipt)),
                "applied": applied,
                "applicationStatus": application["status"],
            });
            if verdict == Some("approved") {
                if let Some(count) = receipt["deferredFindings"]
                    .as_array()
                    .map(Vec::len)
                    .filter(|count| *count > 0)
                {
                    row["finish"]["deferredFindings"] = json!(count);
                }
            }
            if row["stoppedAt"].is_string() || receipt["stoppedAt"].is_string() {
                row["stop"] = stopped_details(row, records, event, receipt);
            }
        }
        _ => {}
    }
}

pub(super) fn single_line(value: &str) -> String {
    value.replace(['\r', '\n'], " ")
}

pub(crate) fn run_line(row: &Value) -> String {
    let mut columns = Vec::new();
    if let Some(level) = row["projectLevel"].as_str() {
        columns.push(format!("project level: {level}"));
    }
    if let Some(label) = row["label"].as_str().filter(|label| !label.is_empty()) {
        columns.push(single_line(label));
    }
    for key in ["runId", "workflow"] {
        columns.push(single_line(row[key].as_str().unwrap_or_default()));
    }
    let mut state = row["state"].as_str().unwrap_or_default().to_owned();
    if let Some(outcome) = row["outcome"].as_str() {
        let _ = write!(state, " · {}", single_line(outcome));
        if outcome == "approved" {
            if let Some(count) = row["finish"]["deferredFindings"]
                .as_u64()
                .filter(|count| *count > 0)
            {
                let _ = write!(state, " · {count} deferred");
            }
        }
    }
    columns.push(state);
    if let Some(stage) = row["stage"].as_str() {
        let mut stage = single_line(stage);
        if let Some(previous) = row["previousStage"].as_str() {
            stage = format!("{} → {stage}", single_line(previous));
        }
        if let Some(round) = row["round"].as_u64() {
            let _ = write!(stage, " r{round}");
        }
        if let Some(attempt) = row["attempt"].as_u64().filter(|attempt| *attempt > 1) {
            let _ = write!(stage, " attempt {attempt}");
        }
        if let Some(holder) = row["queuedBehind"].as_str() {
            let _ = write!(stage, " · queued behind {}", single_line(holder));
        }
        columns.push(stage);
    }
    if let Some(applied) = row["finish"]["applied"].as_bool() {
        columns.push(format!("applied: {}", if applied { "yes" } else { "no" }));
    }
    if row["providerWait"].is_object() {
        columns.push(format!(
            "provider wait: {}",
            single_line(&row["providerWait"].to_string())
        ));
    }
    columns.push(row["elapsedSec"].as_u64().map_or_else(
        || "time unknown".to_owned(),
        |seconds| format!("{:02}m{:02}s", seconds / 60, seconds % 60),
    ));
    columns.push(format!("#{}", row["seq"].as_u64().unwrap_or(0)));
    let mut text = columns.join("  ");
    if let Some(wait) = row["checkSlotWait"].as_str() {
        let _ = write!(text, "\n  {}", single_line(wait));
    }
    if let Some(skips) = row["checkSlotSkips"].as_array() {
        for skip in skips {
            let _ = write!(
                text,
                "\n  check slot {} skipped: descendant still in use ({}, attempt {})",
                skip["slot"].as_u64().unwrap_or_default(),
                single_line(skip["step"].as_str().unwrap_or_default()),
                skip["attempt"].as_u64().unwrap_or_default()
            );
        }
    }
    text
}

pub(super) fn render_stop(text: &mut String, stop: &Value) {
    if !stop.is_object() {
        return;
    }
    if let Some(at) = stop["stoppedAt"].as_str() {
        let _ = write!(text, "\n  stoppedAt: {}", single_line(at));
    }
    if let Some(step) = stop["step"]
        .as_str()
        .filter(|step| stop["stoppedAt"].as_str() != Some(step))
    {
        let _ = write!(text, "\n  step: {}", single_line(step));
    }
    let failure = match stop["failureKind"].as_str() {
        Some("preflight") => Some("verification preflight failed"),
        Some("process_start") => Some("process could not start"),
        Some("shell_start") => Some("check shell failed to initialize"),
        Some("log_setup") => Some("check log could not be opened for writing"),
        Some("process_wait") => Some("could not obtain the check process result"),
        Some("timeout") => Some("check timed out"),
        Some("infrastructure") => Some("infrastructure failure"),
        _ => None,
    };
    if let Some(failure) = failure {
        let _ = write!(text, "\n  failure: {failure}");
    }
    let command = &stop["command"];
    if let (Some(source), Some(index)) = (command["source"].as_str(), command["index"].as_u64()) {
        let _ = write!(text, "\n  {source} {index}");
        if let Some(code) = command["exitCode"].as_i64() {
            let _ = write!(text, " · exit {code}");
        } else {
            text.push_str(" · no exit code recorded");
        }
        if let Some(log) = command["log"].as_str() {
            let _ = write!(text, "\n  log: {}", single_line(log));
        }
    } else if stop["commandStarted"] == true {
        text.push_str("\n  command start recorded");
    }
    if stop["commandStarted"] == false {
        text.push_str("\n  no command started for this stop");
    }
    if let Some(at) = stop["evidenceAt"].as_str() {
        let _ = write!(text, "\n  evidence: {at}");
        if let Some(age) = stop["evidenceAgeSec"].as_u64() {
            let _ = write!(text, " ({age}s ago)");
        }
    }
    if let Some(heartbeat) = stop["lastHeartbeat"].as_str() {
        let _ = write!(text, "\n  last heartbeat: {heartbeat}");
    }
    if let Some(excerpt) = stop["excerpt"].as_str() {
        block(text, "log excerpt", excerpt);
    }
    if let Some(next) = stop["next"].as_str() {
        let _ = write!(text, "\n  next: {next}");
    }
}

pub(crate) fn render_run(row: &Value) -> String {
    let stamp = row["printedAt"]["utc"]
        .as_str()
        .and_then(|utc| {
            let instant =
                time::OffsetDateTime::parse(utc, &time::format_description::well_known::Rfc3339)
                    .ok()?;
            let offset = row["printedAt"]["local"]
                .as_str()
                .and_then(|local| {
                    time::OffsetDateTime::parse(
                        local,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .ok()
                })
                .map(|local| local.offset());
            Some(printed_at(instant, offset).0)
        })
        .unwrap_or_else(|| current_printed_at().0);
    let mut text = format!("{stamp}\n{}", run_line(row));
    render_questions(&mut text, row);
    render_stop(&mut text, &row["stop"]);
    let finish = &row["finish"];
    for message in row["reviewGapContext"].as_array().into_iter().flatten() {
        if let Some(message) = message.as_str() {
            let _ = write!(text, "\n  {message}");
        }
    }
    if let Some(count) = finish["openFindings"].as_u64() {
        let _ = write!(text, "\n  open findings: {count}");
    }
    if let Some(commit) = finish["candidateCommit"].as_str() {
        let _ = write!(text, "\n  candidate commit: {commit}");
    }
    if finish.is_object() && finish["applied"].is_null() {
        let _ = write!(
            text,
            "\n  application: {}",
            finish["applicationStatus"].as_str().unwrap_or("unrecorded")
        );
    }
    if let Some(line) = crate::runs::accounting_line(row) {
        let _ = write!(text, "\n{line}");
    }
    text
}

/// Match a completed call to its recorded intent. A submitted or selected model may never answer.
pub(super) fn answered_models(records: &[Value]) -> impl Iterator<Item = &Value> {
    let mut done = HashSet::new();
    records.iter().rev().filter(move |&event| {
        let (Some(step), Some(attempt)) = (event["step"].as_str(), event["attempt"].as_u64())
        else {
            return false;
        };
        match event["kind"].as_str() {
            Some("done") => {
                done.insert((step, attempt));
                false
            }
            Some("intent") if event["model"].is_string() => done.remove(&(step, attempt)),
            _ => false,
        }
    })
}

pub(super) fn model_identity(model: &Value, provider: Option<&str>) -> Option<String> {
    let model_name = model["model"].as_str()?;
    let mut identity =
        provider.map_or_else(|| model_name.to_owned(), |p| format!("{p}/{model_name}"));
    if let Some(effort) = model["effort"].as_str().filter(|effort| !effort.is_empty()) {
        let _ = write!(identity, " {effort}");
    }
    Some(identity)
}

pub(super) fn role_lines(run: &Value, records: &[Value]) -> Vec<String> {
    let mut lines = Vec::new();
    let answered: Vec<_> = answered_models(records).collect();
    for (role, selected) in run["pair"].as_object().into_iter().flatten() {
        let Some(pick) = model_identity(selected, selected["provider"].as_str()) else {
            continue;
        };
        let mut seen = HashSet::new();
        for event in &answered {
            let recorded_role = event["role"].as_str();
            let code_package_role = if run["workflow"] == "code-package" {
                match recorded_role {
                    Some(crate::code_package::REVIEWER_GATEWAY_ROLE) => role == "reviewer",
                    Some(
                        crate::code_package::WRITER_GATEWAY_ROLE | zodchi_flow_engine::agent::ROLE,
                    ) => matches!(role.as_str(), "expertWriter" | "writer" | "hardWriter"),
                    _ => false,
                }
            } else {
                false
            };
            if !code_package_role
                && recorded_role != Some(role.as_str())
                && !(selected["role"].is_string() && selected["role"] == event["role"])
                && event["model"] != selected["model"]
            {
                continue;
            }
            let provider =
                event["provider"]
                    .as_str()
                    .or_else(|| match event["executor"].as_str() {
                        Some("claude") => Some("claude"),
                        Some("local-gateway") => Some("codex"),
                        _ if event["model"] == selected["model"] => selected["provider"].as_str(),
                        _ => None,
                    });
            if let Some(identity) = model_identity(event, provider) {
                if seen.insert(identity.clone()) {
                    lines.push(format!("{role}: {identity} (answered)"));
                }
            }
        }
        if !seen.contains(&pick) {
            lines.push(format!("{role}: {pick} (selected)"));
        }
    }
    lines
}

pub(super) fn handoff_verification<'a>(
    records: &'a [Value],
    result: &'a Value,
) -> (&'a str, Option<&'a str>) {
    let latest = records.iter().rev().find(|event| {
        let step = event["checkStep"]
            .as_str()
            .or_else(|| event["step"].as_str())
            .or_else(|| event["stoppedAt"].as_str());
        step.and_then(verification_step).is_some()
            && match event["kind"].as_str() {
                Some("done") => event["result"]["evidence"].is_array(),
                Some("intent") => event["effect"] == "run checks",
                Some(
                    "stop"
                    | "rerun"
                    | "waiting for the check slot"
                    | "check slot acquired"
                    | "check started"
                    | "check ended",
                ) => true,
                _ => false,
            }
    });
    let checks = match latest {
        Some(event) if event["kind"] == "done" => &event["result"],
        Some(_) => &Value::Null,
        None => &latest_round(result)["checks"],
    };
    let journal_stop = latest.filter(|event| event["kind"] == "stop");
    let receipt_stop = result["stoppedAt"].as_str().and_then(verification_step);
    let stopped_step = receipt_stop.or_else(|| {
        journal_stop.and_then(|event| {
            event["step"]
                .as_str()
                .or_else(|| event["stoppedAt"].as_str())
                .and_then(verification_step)
        })
    });
    let verification = &result["verification"];
    let full = &result["fullVerification"];
    let receipt = if stopped_step == Some("verify full") {
        full
    } else {
        verification
    };
    let failed = receipt["status"] == "failed"
        || receipt["evidence"]
            .as_array()
            .is_some_and(|evidence| zodchi_flow_engine::journal::failed_check(evidence).is_some());
    if failed {
        // Some failure receipts retain the commands but leave the tree in the check result.
        let tree = receipt["tree"].as_str().or_else(|| {
            checks["tree"].as_str().filter(|_| {
                receipt["evidence"].is_array() && checks["evidence"] == receipt["evidence"]
            })
        });
        return ("failed", tree);
    }
    if stopped_step.is_some() {
        let attempt_tree = journal_stop.and_then(|stop| {
            records
                .iter()
                .rev()
                .filter(|event| {
                    event["step"] == stop["step"] && event["attempt"] == stop["attempt"]
                })
                .find_map(|event| {
                    event["tree"]
                        .as_str()
                        .or_else(|| event["result"]["tree"].as_str())
                })
        });
        // A stop before completion can leave the previous round's passing receipt in result.json.
        let previous = &latest_round(result)["checks"];
        let receipt_tree = receipt["tree"].as_str().filter(|_| {
            receipt_stop.is_some()
                && !(previous["ok"] == true
                    && previous["tree"] == receipt["tree"]
                    && previous["evidence"] == receipt["evidence"])
        });
        return ("stopped", attempt_tree.or(receipt_tree));
    }
    if latest.is_some_and(|event| event["kind"] != "done") {
        return ("unrecorded", None);
    }
    if let Some(status) = full["status"].as_str() {
        return (status, full["tree"].as_str());
    }
    if let (Some(ok), Some(evidence)) = (checks["ok"].as_bool(), checks["evidence"].as_array()) {
        if !evidence.is_empty() {
            return (
                if ok { "passed" } else { "failed" },
                checks["tree"].as_str(),
            );
        }
    }
    let status = verification["verifiedBy"]
        .as_str()
        .or_else(|| result["verifiedBy"].as_str());
    (status.unwrap_or("unrecorded"), None)
}

pub(crate) fn describe_handoff(run: &Value, records: &[Value], result: Option<&Value>) -> Value {
    let result = result.unwrap_or(&Value::Null);
    let in_place_commit = in_place_commit(run, records, result);
    let candidate = candidate_commit(result)
        .or(in_place_commit)
        .or_else(|| run["head"].as_str())
        .or_else(|| run["commit"].as_str());
    let (applied, application) = application(run, records, result);
    let (status, tree) = handoff_verification(records, result);
    let findings: Vec<String> = if let Some(ledger) = records.iter().rev().find_map(|event| {
        (event["kind"] == "findings ledger")
            .then(|| event["findings"].as_array())
            .flatten()
    }) {
        ledger
            .iter()
            .filter(|entry| {
                entry["history"]
                    .as_array()
                    .and_then(|history| history.last())
                    .is_some_and(|item| item["state"] != "closed")
            })
            .filter_map(|entry| {
                let place = finding_place(&entry["finding"])?;
                Some(if entry["deferred"] == true {
                    format!("{place} · deferred")
                } else {
                    place
                })
            })
            .collect()
    } else {
        result["openFindings"]
            .as_array()
            .or_else(|| result["blocking"].as_array())
            .into_iter()
            .flatten()
            .filter_map(finding_place)
            .collect()
    };
    let mut findings = findings;
    for entry in result["openFindings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(finding_place)
    {
        if !findings.contains(&entry) {
            findings.push(entry);
        }
    }
    json!({
        "roles": role_lines(run, records), "base": run["base"].as_str().or_else(|| result["base"].as_str()),
        "candidateCommit": candidate, "appliedCommit": application["commit"].as_str()
            .or(in_place_commit),
        "applicationStatus": application["status"].as_str().unwrap_or(match applied {
            Some(true) => "applied",
            Some(false) => "not applied",
            None => "unrecorded",
        }),
        "verificationStatus": status, "verificationTree": tree, "findings": findings,
    })
}

pub(super) fn finding_place(finding: &Value) -> Option<String> {
    if let Some(description) = finding.as_str() {
        let first = description.lines().next()?;
        return Some(
            first
                .split_once(": ")
                .map_or(first, |(place, _)| place)
                .to_owned(),
        );
    }
    let id = finding["id"].as_str()?;
    let severity = finding["severity"].as_str().unwrap_or("");
    let place = finding["location"].as_str().unwrap_or("");
    Some(format!("{id} {severity} {place}").trim_end().to_owned())
}

pub(crate) fn render_handoff(result: &Value) -> String {
    let row = &result["run"];
    let handoff = &result["handoff"];
    let mut text = run_line(row);
    for role in handoff["roles"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let _ = write!(text, "\n  {role}");
    }
    for (key, label) in [
        ("base", "base commit"),
        ("candidateCommit", "candidate commit"),
        ("appliedCommit", "applied commit"),
        ("applicationStatus", "application"),
        ("verificationStatus", "verification"),
        ("verificationTree", "verification tree"),
    ] {
        if let Some(value) = handoff[key].as_str() {
            let _ = write!(text, "\n  {label}: {value}");
        }
    }
    for finding in handoff["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let _ = write!(text, "\n  finding: {finding}");
    }
    render_questions(&mut text, row);
    render_stop(&mut text, &row["stop"]);
    text
}

/// The state a new executor needs to continue safely, without model responses, commands or log contents.
pub fn handoff(id: &str) -> Result<Exit> {
    let (_, run) = Journal::open(&Config::new(None)?.home, id)?;
    let current = status(id)?.result;
    let result = current
        .get("result")
        .or_else(|| current.get("lastResult"))
        .unwrap_or(&Value::Null);
    let review = result["rounds"].as_array().and_then(|rounds| {
        rounds
            .iter()
            .rev()
            .find_map(|round| round["review"]["verdict"].as_str())
    });
    let full = &result["fullVerification"];
    let evidence: Vec<_> = full["evidence"].as_array().into_iter().flatten()
        .map(|entry| json!({ "source": entry["source"], "exitCode": entry["exitCode"], "log": entry["log"] }))
        .collect();
    let result_file = if current.get("result").is_some() {
        "result.json"
    } else {
        "worker-result.json"
    };
    let result_path = Path::new(current["journal"].as_str().unwrap()).join(result_file);
    let entry = registry::for_run(&run);
    let handoff = entry
        .and_then(|entry| entry.handoff_from_run)
        .or_else(|| registry::for_run(&current).and_then(|entry| entry.handoff_from_status));
    if let Some(handoff) = handoff {
        return Ok(Exit {
            code: 0,
            result: handoff(id, &run, &current, result, &result_path),
        });
    }
    let mut handoff = json!({
        "runId": id, "workflow": current["workflow"], "version": current["version"], "repo": current["repo"],
        "status": current["status"], "step": current["step"], "journal": current["journal"],
        "resultFile": (!result.is_null()).then_some(result_path), "base": run["base"],
        "targetBranch": result.get("targetBranch").unwrap_or(&run["branch"]),
        "candidate": { "commit": result["candidate"]["commit"], "tree": result["candidate"]["tree"], "ref": result["candidate"]["ref"] },
        "verdict": result["verdict"], "stoppedAt": result.get("stoppedAt").unwrap_or(&current["stoppedAt"]),
        "review": { "verdict": review, "openFindings": result["openFindings"].as_array().map(Vec::len) },
        "fullVerification": { "status": full["status"], "tree": full["tree"], "evidence": evidence },
        "application": { "status": result["application"]["status"] },
        "safetyBlock": current["safetyBlock"],
    });
    if let Some(project_handoff) = entry.and_then(|entry| entry.project_handoff) {
        project_handoff(&run, result, &mut handoff);
    }
    Ok(Exit {
        code: 0,
        result: handoff,
    })
}

#[allow(dead_code)]
pub(crate) enum OperatorResume {
    NotProved,
    RetryAllowed,
    UnknownPaidEffect,
}

pub(crate) struct OperatorView<'a> {
    pub(crate) row: &'a Value,
    pub(crate) event: Option<&'a Value>,
    pub(crate) resume: OperatorResume,
}

pub(crate) fn system_offset_at(instant_ms: i64) -> Option<i32> {
    crate::local_offset::offset_at(instant_ms)
}

fn operator_time(value: &Value, mut offset_at: impl FnMut(i64) -> Option<i32>) -> String {
    let formatted = (|| {
        let instant = i64::try_from(zodchi_core::util::parse_iso_ms(value.as_str()?)?).ok()?;
        let offset = offset_at(instant)?;
        if offset.unsigned_abs() >= 86_400 || offset % 60 != 0 {
            return None;
        }
        let seconds = instant.div_euclid(1000).checked_add(i64::from(offset))?;
        let days = seconds.div_euclid(86_400);
        let clock = seconds.rem_euclid(86_400);
        let z = days.checked_add(719_468)?;
        let era = z.div_euclid(146_097);
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let mut year = yoe + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = doy - (153 * mp + 2) / 5 + 1;
        let month = mp + if mp < 10 { 3 } else { -9 };
        year += i64::from(month <= 2);
        if !(0..=9999).contains(&year) {
            return None;
        }
        let sign = if offset < 0 { '-' } else { '+' };
        let magnitude = offset.unsigned_abs();
        Some(format!(
            "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}{sign}{:02}:{:02}",
            clock / 3600,
            clock % 3600 / 60,
            clock % 60,
            magnitude / 3600,
            magnitude % 3600 / 60
        ))
    })();
    formatted.unwrap_or_else(|| "unknown local time".into())
}

pub(crate) fn render_operator_view(
    view: OperatorView<'_>,
    offset_at: impl FnMut(i64) -> Option<i32>,
) -> String {
    let row = view.row;
    let id = row["runId"].as_str().unwrap_or("");
    let safe = id.bytes().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'));
    let state = row["state"].as_str().unwrap_or("");
    let event = view.event.unwrap_or(&Value::Null);
    let stop = &row["stop"];
    let mut reason = "no_action".to_string();
    let mut guard = "No retry is advised for the current state.";
    let mut next = if safe {
        format!("zodchi flow status {id} --handoff --text")
    } else {
        "none".into()
    };
    let mut evidence: Option<(&str, &Value)> = None;
    let mut check = "none".to_string();
    if matches!(view.resume, OperatorResume::UnknownPaidEffect) {
        reason = "unknown_paid_effect".into();
        guard = "Reconcile the paid effect before any retry.";
        evidence = match event["kind"].as_str() {
            Some("submitted") => Some(("paid submission", &event["at"])),
            Some("intent") => Some(("paid intent", &event["at"])),
            _ => None,
        };
    } else if state == "stopped" {
        if let Some(kind) = stop["failureKind"].as_str().filter(|_| {
            stop["command"].is_object()
                || stop["step"].as_str().is_some_and(|step| {
                    verification_step(step).is_some() || step.starts_with("rr checks ")
                })
        }) {
            let retryable = matches!(
                kind,
                "preflight"
                    | "process_start"
                    | "shell_start"
                    | "log_setup"
                    | "process_wait"
                    | "infrastructure"
                    | "timeout"
            );
            if retryable || kind == "command_exit" {
                reason = format!(
                    "{} ({kind})",
                    if kind == "timeout" {
                        "check_timeout"
                    } else if kind == "command_exit" {
                        "check_failed"
                    } else {
                        "retryable_infrastructure"
                    }
                );
                guard = if kind == "command_exit" {
                    "Inspect the failed check; no retry is advised."
                } else if matches!(view.resume, OperatorResume::RetryAllowed)
                    && row["workflow"] == "code-package"
                    && safe
                {
                    next = format!("zodchi flow code-package --resume {id} --detach");
                    if kind == "timeout" {
                        "Inspect the timed-out check log before retrying."
                    } else {
                        "Restore the failed infrastructure before retrying."
                    }
                } else {
                    "Safe retry is not established."
                };
                if let Some(step) = stop["step"].as_str().filter(|s| {
                    s.len() <= 128
                        && !zodchi_flow_engine::checks::credential_line(s)
                        && s.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'_' | b'-')
                        })
                }) {
                    check = step.to_string();
                    let command = &stop["command"];
                    if let Some(source) = command["source"].as_str().filter(|s| {
                        s.len() <= 64
                            && !zodchi_flow_engine::checks::credential_line(s)
                            && s.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
                            })
                    }) {
                        check.push_str(&format!("; {source}"));
                        if let Some(index) = command["index"].as_u64() {
                            check.push_str(&format!(" #{index}"));
                        }
                    }
                    if let Some(log) = safe_log_name(command) {
                        check.push_str(&format!("; log {log}"));
                    }
                }
                if !stop["evidenceAt"].is_null() || event["kind"] == "stop" {
                    evidence = Some(("verification record", &stop["evidenceAt"]));
                }
            }
        }
        if evidence.is_none() && (!stop["evidenceAt"].is_null() || event["kind"] == "stop") {
            evidence = Some(("stop record", &stop["evidenceAt"]));
        }
    } else if state == "waiting" {
        let limit = event["reason"] == "review round limit";
        let expert = limit && event["expertUsed"] == true;
        reason = if expert {
            "expert_round_stop"
        } else if limit {
            "review_round_limit"
        } else {
            "human_decision"
        }
        .into();
        guard = "No current owner command is established.";
        if event["kind"] == "waiting" {
            evidence = Some(("owner wait", &event["at"]));
        }
        if safe && event["kind"] == "waiting" {
            let run = json!({"workflow": row["workflow"]});
            let mut fallback =
                json!({"runId": id, "workflow": row["workflow"], "status": "waiting"});
            if row["workflow"] == "code-package" && event["reason"] == "rr writer scope" {
                if let Some(details) = registry::status_hooks().details {
                    details(&run, std::slice::from_ref(event), &mut fallback);
                }
            }
            add_workflow_form(id, &run, event, &mut fallback);
            if let Some(form) = row["questions"]
                .as_array()
                .and_then(|q| q.first())
                .map(|q| &q["answerForm"])
                .filter(|form| form.is_object())
                .or_else(|| fallback.get("answerForm"))
            {
                let reply = json!(["zodchi", "flow", "reply", id, "--file", "<answer.txt>"]);
                let close = json!(["zodchi", "flow", "close", id, "--reason", "<text>"]);
                let exhausted = expert && form["options"].as_array().is_some_and(Vec::is_empty);
                if exhausted && form["closeCommand"] == close {
                    next = format!(
                        "zodchi flow close {id} --reason \"Expert round ended without approval\""
                    );
                    guard =
                        "Only the owner may choose to close; no further expert round is offered.";
                } else if form["kind"] == "rr writer scope"
                    && (form["command"]
                        == json!([
                            "zodchi",
                            "flow",
                            "reply",
                            id,
                            "--allow-files",
                            "<file.json>"
                        ])
                        || form["command"]
                            == format!("zodchi flow reply {id} --allow-files <file.json>"))
                {
                    next = format!("zodchi flow reply {id} --allow-files scope.json");
                    guard = "The owner must put the requested paths in scope.json.";
                } else if form["command"] == reply && !exhausted {
                    next = format!("zodchi flow reply {id} --file answer.txt");
                    guard = "The owner must put a valid reply in answer.txt.";
                }
            }
        }
    }
    if !safe {
        next = "none".into();
        guard = "Run identifier is not safe to print.";
    }
    let evidence = evidence
        .map(|(kind, at)| format!("{kind} at {}", operator_time(at, offset_at)))
        .unwrap_or_else(|| "unrecorded".into());
    format!(
        "Operator: {}\nReason: {reason}\nCheck: {check}\nLast evidence: {evidence}\nNext: {next}\nGuard: {guard}",
        if safe { id } else { "unknown" }
    )
}

#[cfg(test)]
#[path = "operator_view_frozen.rs"]
mod operator_view_frozen;
