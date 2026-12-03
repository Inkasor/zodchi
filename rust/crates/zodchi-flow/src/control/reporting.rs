use super::*;

pub fn status(id: &str) -> Result<Exit> {
    let mut exit = journal::status(id, registry::status_hooks())?;
    crate::runs::discard_stale_receipt(id, &mut exit.result)?;
    let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    if let Ok(Some(level)) = zodchi_flow_engine::journal::read_project_level(&run) {
        exit.result["projectLevel"] = json!(level.as_str());
    }
    let events = journal.snapshot()?;
    add_check_slot_skips(&events, &mut exit.result);
    if exit.result["status"] == "waiting" {
        if let Some(event) = journal::last_state_event(&events)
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
    let mut text = run_line(row);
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
