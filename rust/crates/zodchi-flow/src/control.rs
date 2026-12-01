use crate::{
    boundary, budget, checks, cleanup, input,
    input_common::args_match,
    journal::{self, safety_block, Journal, SHUTDOWN_REQUEST},
    registry::{self, ShutdownClaim},
    Exit,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fmt::Write as _,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use zodchi_core::{
    config::Config,
    process::stop_process,
    util::{fail, iso, now_ms, parse_iso_ms, GatewayError, Result},
};

pub fn status(id: &str) -> Result<Exit> {
    let mut exit = journal::status(id, registry::status_hooks())?;
    crate::runs::discard_stale_receipt(id, &mut exit.result)?;
    if exit.result["status"] == "waiting" {
        let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
        let events = journal.snapshot()?;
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

fn add_workflow_form(id: &str, run: &Value, event: &Value, result: &mut Value) {
    if let Some(form) = registry::for_run(run)
        .and_then(|entry| entry.answer_form)
        .and_then(|hook| hook(id, run, event))
    {
        result["answerForm"] = form.render(input::MAX_TEXT_CHARS, input::MAX_INPUT_BYTES);
    }
}

fn add_form_limits(result: &mut Value) {
    let policy = result["workflow"]
        .as_str()
        .and_then(registry::get)
        .map(|entry| entry.reply_policy);
    let id = result["runId"].as_str().unwrap_or_default().to_string();
    let decision_flags =
        policy.is_some_and(|policy| policy.decision_flags) && result["ownerDecisions"].is_array();
    let Some(form) = result.get_mut("answerForm").filter(|form| form.is_object()) else {
        return;
    };
    if form.get("closeCommand").is_none_or(Value::is_null) {
        form["closeCommand"] = json!(["zodchi", "flow", "close", id, "--reason", "<text>"]);
    }
    if decision_flags
        && form
            .get("flags")
            .is_none_or(|flags| flags.as_array().is_some_and(Vec::is_empty))
    {
        form["flags"] = json!(["--answered <numbers|all>", "--no-new-decisions"]);
    }
    if !policy.is_some_and(|policy| policy.media_decision.is_some() || policy.read_text.is_some())
        && ["command", "textCommand"].iter().any(|key| {
            form[*key]
                .as_str()
                .is_some_and(|command| command.contains("--file"))
        })
    {
        form["maxChars"] = json!(input::MAX_TEXT_CHARS);
        form["maxBytes"] = json!(input::MAX_INPUT_BYTES);
    }
}

fn add_free_text_form(id: &str, result: &mut Value) {
    if result["status"] == "waiting"
        && result["question"].is_string()
        && result["reason"] != "budget"
        && result.get("answerForm").is_none()
    {
        result["answerForm"] = json!({
            "kind": "free-text",
            "command": format!("zodchi flow reply {id} --file <answer.txt>"),
        });
    }
}

fn command_args(command: &Value) -> Value {
    // Status answer forms generate fixed commands with a run ID and a file placeholder.
    json!(command
        .as_str()
        .map(|form| form.split_whitespace().collect::<Vec<_>>()))
}

fn questions(id: &str, workflow: &str, run: &Value, records: &[Value], event: &Value) -> Value {
    let mut reported = json!({ "runId": id, "workflow": workflow, "status": "waiting" });
    if let Some(details) = registry::status_hooks().details {
        details(run, records, &mut reported);
    }
    reported["question"] = event["question"].clone();
    if let Some(reason) = event.get("reason") {
        reported["reason"] = reason.clone();
    }
    if event["decisions"].is_array() {
        reported["ownerDecisions"] = event["decisions"].clone();
    }
    add_workflow_form(id, run, event, &mut reported);
    add_free_text_form(id, &mut reported);
    add_form_limits(&mut reported);
    let form = reported["answerForm"].as_object().map(|form| {
        let mut form = form.clone();
        if let Some(args) = form.get("commandArgs").cloned() {
            form.insert("command".into(), args);
        }
        for key in ["command", "textCommand"] {
            if let Some(command) = form.get_mut(key) {
                if command.is_string() {
                    *command = command_args(command);
                }
            }
        }
        form
    });
    let resume = json!(["zodchi", "flow", workflow, "--resume", id, "--detach"]);
    let question = &reported["question"];
    let decisions: Vec<_> = event["decisions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|decision| {
            decision
                .get("question")
                .filter(|question| question.is_string())
        })
        .cloned()
        .collect();
    let separate = decisions.len() > 1
        && question.as_str().is_some_and(|question| {
            decisions
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
                == question
        });
    let questions = match question {
        Value::Array(items) => items.as_slice(),
        Value::Null => &[],
        _ if separate => &decisions,
        question => std::slice::from_ref(question),
    };
    json!(questions
        .iter()
        .map(|question| {
            let mut detail = json!({ "question": question, "resumeCommand": resume });
            if let Some(form) = &form {
                detail["answerForm"] = json!(form);
            }
            detail
        })
        .collect::<Vec<_>>())
}

fn latest_round(result: &Value) -> &Value {
    result["rounds"]
        .as_array()
        .and_then(|rounds| rounds.last())
        .unwrap_or(&Value::Null)
}

fn candidate_commit(result: &Value) -> Option<&str> {
    result["candidate"]["commit"]
        .as_str()
        .or_else(|| latest_round(result)["commit"]["commit"].as_str())
        .or_else(|| result["commit"].as_str())
}

fn in_place_commit<'a>(run: &Value, records: &'a [Value], result: &'a Value) -> Option<&'a str> {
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

fn application(run: &Value, records: &[Value], result: &Value) -> (Option<bool>, Value) {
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

fn failed_item<'a>(command: &Value, evidence: &'a [Value]) -> Option<(usize, &'a Value)> {
    let index = usize::try_from(command["index"].as_u64()?)
        .ok()?
        .checked_sub(1)?;
    evidence
        .iter()
        .enumerate()
        .filter(|(_, item)| item["source"] == command["source"])
        .nth(index)
}

fn command_started(
    item: &Value,
    offset: usize,
    count: usize,
    failure: &str,
    events: &[&Value],
) -> Option<bool> {
    match failure {
        "shell_start" | "process_start" | "log_setup" => return Some(false),
        "command_exit" | "timeout" | "process_wait" => return Some(true),
        _ => {}
    }
    let command_index = offset as u64 + 1;
    // A per-command end receipt has a PID only if the check shell started.
    for event in events
        .iter()
        .rev()
        .filter(|event| event["kind"] == "check ended")
    {
        let result = &event["result"];
        let matches = match event["commandIndex"].as_u64() {
            Some(index) => index == command_index && result["source"] == item["source"],
            None => result == item,
        };
        if matches {
            match event.get("pid") {
                Some(Value::Null) => return Some(false),
                Some(pid) if pid.as_u64().is_some_and(|pid| pid > 0) => return Some(true),
                _ => {}
            }
        }
    }
    let started = events.iter().filter(|event| check_started(event));
    (started.clone().any(|event| event["commandIndex"].as_u64() == Some(command_index))
        // Legacy setup has no command indices. A matching start for every result is sufficient.
        || (started.clone().all(|event| event.get("commandIndex").is_none())
            && started.count() == count))
        .then_some(true)
}

fn check_started(event: &Value) -> bool {
    event["kind"] == "check started" && event["pid"].as_u64().is_some_and(|pid| pid > 0)
}

fn safe_log_name(command: &Value) -> Option<&str> {
    let name = command["log"].as_str()?.rsplit(['/', '\\']).next()?;
    let source = command["source"].as_str()?;
    let index = command["index"].as_u64()?;
    if name.len() > 96
        || source.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        || zodchi_flow_engine::checks::credential_line(name)
    {
        return None;
    }
    // The legacy verify source and the standalone verifier also use the shorter label.
    (name == format!("{}-{index}.log", source.replace(['.', ' '], "-"))
        || source == "args.verify" && name == format!("verify-{index}.log")
        || source == "verify" && name == format!("project-full-{index}.log"))
    .then_some(name)
}

fn infrastructure_kind(at: Option<&str>, event: &Value, receipt: &Value) -> Option<&'static str> {
    let why = event["what"]
        .as_str()
        .or_else(|| receipt["infra"].as_str())
        .unwrap_or_default();
    if why.starts_with("The configured checks require Bash, but ")
        || why.starts_with("Git Bash is required to run the configured checks.")
        || why.starts_with("Could not inspect the verification tools on PATH")
        || why.starts_with("Verification environment is missing required tools:")
    {
        Some("preflight")
    } else if at == Some("start worker")
        || why.starts_with("Cannot create the check process job:")
        || why.starts_with("Cannot open the check gate:")
        || why == "The check gate has no input pipe."
    {
        Some("process_start")
    } else if at.is_some_and(|at| at.starts_with("infrastructure at "))
        || receipt["infra"].is_string()
    {
        Some("infrastructure")
    } else {
        None
    }
}

fn next_after_failure(failure: Option<&str>, step: Option<&str>, recorded: &Value) -> Value {
    let next = match failure {
        Some("preflight") => "Restore Bash and the configured verification tools, then resume the stopped verification step.",
        Some("process_start") if step != Some("start worker") => "Check the Bash executable and process startup permissions, then retry the stopped step.",
        Some("shell_start") => "Restore the Bash runtime and its DLLs, then retry the stopped step.",
        Some("log_setup") => "Restore write access to the run's check logs, then retry the stopped step.",
        Some("process_wait") => "Inspect the check process and its log before retrying the stopped step.",
        Some("timeout") => "Inspect the timed-out command's log before retrying the stopped step.",
        _ if recorded.is_string() => return recorded.clone(),
        Some("process_start") => "Resume this run to start its worker.",
        Some("command_exit") => "Inspect the failed command's log, fix the failure, and verify the candidate again.",
        Some("unknown") => "Inspect the recorded command evidence before retrying the stopped step.",
        _ => return Value::Null,
    };
    json!(next)
}

fn stopped_details(row: &Value, records: &[Value], event: &Value, receipt: &Value) -> Value {
    let at = row["stoppedAt"]
        .as_str()
        .or_else(|| {
            (event["kind"] == "stop")
                .then(|| event["stoppedAt"].as_str())
                .flatten()
        })
        .or_else(|| receipt["stoppedAt"].as_str())
        .or_else(|| {
            event["checkStep"]
                .as_str()
                .or_else(|| event["step"].as_str())
        });
    let event = if event["kind"] == "finished" {
        records
            .iter()
            .rposition(|record| record["kind"] == "stop" && record["stoppedAt"].as_str() == at)
            .filter(|&index| {
                !records[index + 1..].iter().any(|later| {
                    later["kind"] == "rerun" && later["step"] == records[index]["step"]
                })
            })
            .map(|index| &records[index])
            .unwrap_or(event)
    } else {
        event
    };
    let event_step = event["checkStep"]
        .as_str()
        .or_else(|| event["step"].as_str());
    let step = match at {
        Some("verify full") => Some("verify full"),
        Some(at) if at.starts_with("checks (") => event_step
            .filter(|step| step.starts_with("checks "))
            .or_else(|| {
                records.iter().rev().find_map(|record| {
                    record["step"].as_str().filter(|step| {
                        step.starts_with("checks ")
                            && matches!(
                                record["kind"].as_str(),
                                Some("check ended" | "check started" | "done")
                            )
                    })
                })
            }),
        _ => receipt["setupFailure"]["step"]
            .as_str()
            .or_else(|| at.and_then(verification_step))
            .or(event_step.filter(|step| {
                event["kind"] == "stop"
                    || at == Some(*step)
                    || at.is_some_and(|at| {
                        step.strip_prefix(at)
                            .is_some_and(|suffix| suffix.starts_with(' '))
                    })
            }))
            .or_else(|| {
                let at = at.filter(|at| {
                    matches!(*at, "worker" | "collect" | "write" | "fix" | "package")
                })?;
                records
                    .iter()
                    .rev()
                    .filter(|record| {
                        matches!(
                            record["kind"].as_str(),
                            Some("intent" | "submitted" | "done")
                        )
                    })
                    .filter_map(|record| record["step"].as_str())
                    .find(|step| {
                        step.strip_prefix(at)
                            .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(' '))
                    })
            })
            .or(at),
    };
    let retained = if at == Some("verify full") {
        &receipt["fullVerification"]["evidence"]
    } else if at.is_some_and(|at| at.starts_with("checks")) {
        &receipt["verification"]["evidence"]
    } else {
        &receipt["setupFailure"]["evidence"]
    };
    let attempt = step.map(|step| {
        let stopped_attempt = event["attempt"]
            .as_u64()
            .filter(|_| event_step == Some(step));
        stopped_attempt.unwrap_or_else(|| {
            records
                .iter()
                .rev()
                .find(|event| event["step"] == step && event["attempt"].is_u64())
                .and_then(|event| event["attempt"].as_u64())
                .unwrap_or(1)
        })
    });
    let check_events: Vec<_> = records
        .iter()
        .filter(|event| {
            step.is_some_and(|step| event["step"] == step)
                && Some(event["attempt"].as_u64().unwrap_or(1)) == attempt
        })
        .collect();
    let failed = zodchi_flow_engine::journal::failed_check;
    let ended: Vec<_> = check_events
        .iter()
        .filter(|event| event["kind"] == "check ended")
        .filter_map(|event| event.get("result").cloned())
        .collect();
    let aggregate = check_events
        .iter()
        .rev()
        .copied()
        .find(|event| event["result"]["evidence"].is_array());
    let evidence = retained
        .as_array()
        .into_iter()
        .chain(aggregate.and_then(|event| event["result"]["evidence"].as_array()))
        .chain(std::iter::once(&ended))
        .find_map(|evidence| failed(evidence).map(|command| (evidence, command)));
    let (evidence, mut command) = evidence.map_or((&[][..], None), |(evidence, command)| {
        (evidence.as_slice(), Some(command))
    });
    let mut failure = infrastructure_kind(at, event, receipt);
    let mut started = check_events
        .iter()
        .any(|event| check_started(event))
        .then_some(true);
    let mut evidence_event = None;
    let mut excerpt = None;
    if let Some(command) = &mut command {
        if let Some((offset, item)) = failed_item(command, evidence) {
            let kind = zodchi_flow_engine::checks::command_failure(item);
            failure = Some(kind);
            started = command_started(item, offset, evidence.len(), kind, &check_events);
            evidence_event = check_events
                .iter()
                .rev()
                .copied()
                .find(|event| {
                    event["kind"] == "check ended"
                        && event["result"]["source"] == item["source"]
                        && event["result"]["exitCode"] == item["exitCode"]
                        && event["result"]["log"] == item["log"]
                        && event["commandIndex"]
                            .as_u64()
                            .is_none_or(|index| index == offset as u64 + 1)
                })
                .or(aggregate);
            excerpt = item["safeExcerpt"].as_str().filter(|excerpt| {
                safe_log_name(command).is_some()
                    && started == Some(true)
                    && excerpt.len() <= zodchi_flow_engine::checks::STOPPED_EXCERPT_LIMIT
                    && !excerpt
                        .chars()
                        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
            });
        }
        command["log"] = json!(safe_log_name(command).filter(|_| failure != Some("log_setup")));
    } else if matches!(failure, Some("preflight" | "process_start")) {
        started = Some(false);
    }
    let timestamp = |value: &'_ Value| value.as_str().and_then(parse_iso_ms);
    let evidence_at = evidence_event
        .or_else(|| {
            (event["kind"] == "stop" || event_step.is_some() && event_step == step).then_some(event)
        })
        .map(|event| &event["at"])
        .filter(|at| timestamp(at).is_some())
        .or_else(|| timestamp(&receipt["at"]).map(|_| &receipt["at"]));
    let heartbeat = records
        .iter()
        .map(|record| {
            if record["kind"] == "heartbeat" {
                &record["at"]
            } else {
                &record["lastHeartbeat"]
            }
        })
        .chain(std::iter::once(&receipt["lastHeartbeat"]))
        .filter_map(|heartbeat| timestamp(heartbeat).map(|at| (at, heartbeat)))
        .max_by_key(|(at, _)| *at)
        .map(|(_, heartbeat)| heartbeat);
    let age = evidence_at
        .and_then(timestamp)
        .map(|at| (now_ms() - at).max(0) / 1000);
    let next = next_after_failure(
        failure,
        step,
        event
            .get("next")
            .filter(|value| !value.is_null())
            .unwrap_or(&receipt["next"]),
    );
    json!({ "stoppedAt": at, "step": step, "command": command, "commandStarted": started,
        "failureKind": failure, "evidenceAt": evidence_at, "evidenceAgeSec": age, "lastHeartbeat": heartbeat,
        "excerpt": excerpt, "next": next })
}

pub(crate) fn describe_run(
    row: &mut Value,
    run: &Value,
    records: &[Value],
    result: Option<&Value>,
    worker: Option<&Value>,
) {
    let event = journal::last_state_event(records).unwrap_or(&Value::Null);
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

fn single_line(value: &str) -> String {
    value.replace(['\r', '\n'], " ")
}

pub(crate) fn run_line(row: &Value) -> String {
    let mut columns = Vec::new();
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
    columns.join("  ")
}

fn block(text: &mut String, label: &str, value: &str) {
    let _ = write!(text, "\n  {label}:");
    for line in value.split('\n') {
        let _ = write!(text, "\n    {line}");
    }
}

fn render_questions(text: &mut String, row: &Value) {
    for detail in row["questions"].as_array().into_iter().flatten() {
        let question = &detail["question"];
        let formatted;
        let question = if let Some(question) = question.as_str() {
            question
        } else {
            formatted = question.to_string();
            &formatted
        };
        block(text, "question", question);
        let form = &detail["answerForm"];
        for (key, label) in [
            ("template", "answer template"),
            ("textTemplate", "text answer template"),
        ] {
            if let Some(template) = form[key].as_str() {
                block(text, label, template);
            }
        }
        if let (Some(chars), Some(bytes)) = (form["maxChars"].as_u64(), form["maxBytes"].as_u64()) {
            let _ = write!(text, "\n  answer file limit: {chars} Unicode characters and {bytes} bytes, including whitespace and line endings");
        }
        if let Some(options) = form["options"].as_array() {
            let options = options.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            if !options.is_empty() {
                let _ = write!(text, "\n  options: {}", options.join(", "));
            }
        }
        if let Some(flags) = form["flags"].as_array() {
            let flags = flags.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            if !flags.is_empty() {
                let _ = write!(
                    text,
                    "\n  command flags (not file contents): {}",
                    flags.join(", ")
                );
            }
        }
        if let Some(instruction) = form["instruction"].as_str() {
            block(text, "instruction", instruction);
        }
        for (command, label) in [
            (&form["command"], "reply"),
            (&form["textCommand"], "text reply"),
            (&form["closeCommand"], "close"),
            (&detail["resumeCommand"], "resume"),
        ] {
            if let Some(args) = command.as_array() {
                let command = args
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" ");
                let _ = write!(text, "\n  {label}: {command}");
            }
        }
    }
}

fn render_stop(text: &mut String, stop: &Value) {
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
fn answered_models(records: &[Value]) -> impl Iterator<Item = &Value> {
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

fn model_identity(model: &Value, provider: Option<&str>) -> Option<String> {
    let model_name = model["model"].as_str()?;
    let mut identity =
        provider.map_or_else(|| model_name.to_owned(), |p| format!("{p}/{model_name}"));
    if let Some(effort) = model["effort"].as_str().filter(|effort| !effort.is_empty()) {
        let _ = write!(identity, " {effort}");
    }
    Some(identity)
}

fn role_lines(run: &Value, records: &[Value]) -> Vec<String> {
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

fn verification_step(step: &str) -> Option<&str> {
    let is_verification =
        |step: &str| matches!(step.split_whitespace().next(), Some("checks" | "verify"));
    if is_verification(step) {
        Some(step)
    } else {
        step.split_once(" at ")
            .map(|(_, step)| step)
            .filter(|step| is_verification(step))
    }
}

fn handoff_verification<'a>(records: &'a [Value], result: &'a Value) -> (&'a str, Option<&'a str>) {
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

fn finding_place(finding: &Value) -> Option<String> {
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

#[cfg(test)]
mod rendering_tests {
    use super::*;

    #[test]
    fn empty_form_flags_receive_default_decision_flags_in_json_and_text() {
        let expected = json!(["--answered <numbers|all>", "--no-new-decisions"]);
        let mut result = json!({ "workflow": "design-brief", "runId": "run",
            "ownerDecisions": [{"question": "What next?"}],
            "answerForm": {"kind": "choices", "flags": []} });
        add_form_limits(&mut result);
        assert_eq!(result["answerForm"]["flags"], expected);
        let mut text = String::new();
        render_questions(
            &mut text,
            &json!({ "questions": [{
            "question": "What next?", "answerForm": result["answerForm"]
        }] }),
        );
        assert!(text.contains("--answered <numbers|all>"));
        assert!(text.contains("--no-new-decisions"));

        result["answerForm"]["flags"] = json!(["--custom"]);
        add_form_limits(&mut result);
        assert_eq!(result["answerForm"]["flags"], json!(["--custom"]));
    }

    #[test]
    fn answer_form_limits_and_commands_match_text_and_json() {
        let run = json!({ "workflow": "design-brief" });
        let event = json!({ "kind": "waiting", "step": "write", "question": "What next?",
            "decisions": [{ "question": "What next?" }] });
        let details = questions("run", "design-brief", &run, &[], &event);
        let form = &details[0]["answerForm"];
        assert_eq!(form["maxChars"], input::MAX_TEXT_CHARS);
        assert_eq!(form["maxBytes"], input::MAX_INPUT_BYTES);
        assert_eq!(
            form["command"],
            json!(["zodchi", "flow", "reply", "run", "--file", "<answer.txt>"])
        );
        let mut text = String::new();
        render_questions(&mut text, &json!({ "questions": details }));
        assert!(text.contains(&format!(
            "{} Unicode characters and {} bytes",
            input::MAX_TEXT_CHARS,
            input::MAX_INPUT_BYTES
        )));
        assert!(text.contains("zodchi flow reply run --file <answer.txt>"));
        assert!(text.contains("--answered <numbers|all>"));
        assert!(text.contains("zodchi flow close run --reason <text>"));
    }

    #[test]
    fn run_lines_name_the_state_stage_counters_queue_and_outcome() {
        let mut row = json!({
            "runId": "run", "label": "clamp", "workflow": "code-package", "state": "running",
            "stage": "checks", "round": 2, "attempt": 3, "queuedBehind": "other", "elapsedSec": 72, "seq": 15,
        });
        assert_eq!(run_line(&row),
            "clamp  run  code-package  running  checks r2 attempt 3 · queued behind other  01m12s  #15");
        row["previousStage"] = json!("writer");
        assert_eq!(run_line(&row),
            "clamp  run  code-package  running  writer → checks r2 attempt 3 · queued behind other  01m12s  #15");

        row.as_object_mut().unwrap().remove("previousStage");
        row.as_object_mut().unwrap().remove("queuedBehind");
        row["attempt"] = json!(1);
        for state in ["waiting", "stopped"] {
            row["state"] = json!(state);
            assert_eq!(
                run_line(&row),
                format!("clamp  run  code-package  {state}  checks r2  01m12s  #15")
            );
        }
        row["state"] = json!("finished");
        row["outcome"] = json!("blocked");
        row["finish"] = json!({ "applied": false });
        assert_eq!(
            run_line(&row),
            "clamp  run  code-package  finished · blocked  checks r2  applied: no  01m12s  #15"
        );
    }

    #[test]
    fn stopped_checks_show_the_source_index_and_log_name() {
        let evidence = json!([
            { "source": "checks", "exitCode": 0 },
            { "source": "args.verify", "exitCode": 0 },
            { "source": "args.verify", "exitCode": 7, "log": r"fixture-private\logs\verify-2.log",
                "command": "fixture command", "output": "log contents" },
        ]);
        let row = json!({ "state": "stopped" });
        let event = json!({ "kind": "stop", "step": "checks 1", "stoppedAt": "checks (args.verify exit 7)" });
        let receipt =
            json!({ "verification": { "evidence": evidence }, "next": "Fix the failing command." });
        let stop = stopped_details(&row, &[], &event, &receipt);
        assert_eq!(
            stop["command"],
            json!({
                "source": "args.verify", "index": 2, "exitCode": 7, "log": "verify-2.log",
            })
        );
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert_eq!(text, "\n  stoppedAt: checks (args.verify exit 7)\n  step: checks 1\n  args.verify 2 · exit 7\n  log: verify-2.log\n  next: Fix the failing command.");
        let mut text = String::new();
        render_stop(&mut text, &stopped_details(&row, &[], &event, &Value::Null));
        assert_eq!(
            text,
            "\n  stoppedAt: checks (args.verify exit 7)\n  step: checks 1"
        );

        let mut receipt = receipt;
        receipt["verification"]["evidence"][2]["exitCode"] = Value::Null;
        let event = json!({ "kind": "stop", "step": "checks 1", "stoppedAt": "checks (args.verify exit none)" });
        let mut records = vec![
            json!({ "kind": "check started", "step": "checks 1", "attempt": 1, "commandIndex": 2, "pid": 41 }),
            json!({ "kind": "check ended", "step": "checks 1", "attempt": 1, "commandIndex": 3,
                "pid": 42, "result": receipt["verification"]["evidence"][2] }),
        ];
        // The retained evidence can include an output excerpt absent from the end record.
        records[1]["result"]
            .as_object_mut()
            .unwrap()
            .remove("output");
        let stop = stopped_details(&row, &records, &event, &receipt);
        assert_eq!(stop["commandStarted"], true);
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert!(text.contains("args.verify 2 · no exit code recorded"));
        assert!(!text.contains("no command started"));

        records[1]["pid"] = Value::Null;
        let stop = stopped_details(&row, &records, &event, &receipt);
        assert_eq!(stop["commandStarted"], false);
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert!(text.contains("no command started for this stop"));
        assert!(stopped_details(&row, &records[..1], &event, &receipt)["commandStarted"].is_null());
        records[0]["commandIndex"] = json!(3);
        assert_eq!(
            stopped_details(&row, &records[..1], &event, &receipt)["commandStarted"],
            true
        );

        let worker = json!({ "stoppedAt": "start worker" });
        let stop = stopped_details(&row, &records[..1], &records[0], &worker);
        assert_eq!(stop["stoppedAt"], "start worker");
        assert_eq!(stop["failureKind"], "process_start");
        assert_eq!(stop["commandStarted"], false);
        assert!(stop["command"].is_null());

        receipt["verification"]["evidence"][2]["note"] = json!("stopped at its time limit of 30 s");
        assert_eq!(
            stopped_details(&row, &[], &event, &receipt)["commandStarted"],
            true
        );
        receipt["verification"]["evidence"][2]["note"] =
            json!("bash could not start (private path): private error");
        let stop = stopped_details(&row, &[], &event, &receipt);
        assert_eq!(stop["commandStarted"], false);
        let mut text = String::new();
        render_stop(&mut text, &stop);
        assert!(text.contains("no command started for this stop"));
        assert!(!text.contains("private"));
    }

    #[test]
    fn finish_and_handoff_use_the_persisted_package_mode_and_commit() {
        let result =
            json!({ "verdict": "approved", "rounds": [{ "commit": { "commit": "committed" } }] });
        for (input, isolated) in [
            (
                json!({ "inputs": { "args": { "isolated": false } }, "isolated": true }),
                false,
            ),
            (
                json!({ "inputs": { "args": { "isolated": true } }, "isolated": false }),
                true,
            ),
            (json!({ "inputs": { "args": {} }, "isolated": true }), true),
            (
                json!({ "inputs": { "args": null }, "isolated": true }),
                true,
            ),
            (json!({ "isolated": true }), true),
            (json!({ "isolated": false }), false),
            (json!({ "inputs": { "args": {} } }), false),
        ] {
            let mut run = input;
            run["workflow"] = json!("code-package");
            let mut row = json!({ "state": "finished" });
            describe_run(&mut row, &run, &[], Some(&result), None);
            assert_eq!(row["finish"]["applied"], !isolated);
            assert!(render_run(&row).contains(if isolated {
                "applied: no"
            } else {
                "applied: yes"
            }));
            let handoff = describe_handoff(&run, &[], Some(&result));
            assert_eq!(handoff["candidateCommit"], "committed");
            assert_eq!(
                handoff["appliedCommit"],
                json!((!isolated).then_some("committed"))
            );
            assert_eq!(
                handoff["applicationStatus"],
                if isolated { "not applied" } else { "applied" }
            );
            assert_eq!(
                row["finish"]["applicationStatus"],
                json!((!isolated).then_some("applied"))
            );
        }

        let run =
            json!({ "workflow": "code-package", "inputs": { "args": { "isolated": false } } });
        let records = [
            json!({ "kind": "done", "step": "commit 1", "result": { "commit": "journal-commit" } }),
        ];
        let handoff = describe_handoff(&run, &records, None);
        assert_eq!(handoff["applicationStatus"], "applied");
        assert_eq!(handoff["appliedCommit"], "journal-commit");
    }

    #[test]
    fn handoff_reports_the_failed_receipt_after_a_passing_round() {
        let run = json!({ "workflow": "code-package" });
        let passed = json!({ "ok": true, "tree": "passed-tree", "evidence": [
            { "source": "args.verify", "exitCode": 0 }
        ] });
        let mut records = vec![json!({ "kind": "done", "step": "checks 1", "result": passed })];
        let evidence = json!([{ "source": "args.verify", "exitCode": 7 }]);
        let mut receipt = json!({
            "rounds": [{ "n": 1, "checks": passed }],
            "stoppedAt": "checks (args.verify exit 7)",
            "verification": { "tree": "failed-tree", "evidence": evidence },
        });

        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "failed");
        assert_eq!(handoff["verificationTree"], "failed-tree");

        receipt["verification"]
            .as_object_mut()
            .unwrap()
            .remove("tree");
        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "failed");
        assert!(handoff["verificationTree"].is_null());

        records.push(json!({ "kind": "done", "step": "checks 2", "result": {
            "ok": false, "tree": "failed-tree", "evidence": evidence,
        } }));
        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "failed");
        assert_eq!(handoff["verificationTree"], "failed-tree");
    }

    #[test]
    fn handoff_uses_the_latest_journal_check_attempt() {
        let run = json!({ "workflow": "code-package" });
        let passed = json!({ "ok": true, "tree": "passed-tree", "evidence": [
            { "source": "args.verify", "exitCode": 0 }
        ] });
        let mut records = vec![
            json!({ "kind": "done", "step": "checks 1", "attempt": 1, "result": passed }),
            json!({ "kind": "intent", "step": "verify full", "attempt": 1, "effect": "run checks", "tree": "stopped-tree" }),
            json!({ "kind": "stop", "step": "verify full", "attempt": 1, "stoppedAt": "unknown outcome at verify full" }),
        ];
        let receipt = json!({
            "rounds": [{ "n": 1, "checks": passed }],
            "verification": { "tree": "passed-tree", "evidence": passed["evidence"] },
        });

        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "stopped");
        assert_eq!(handoff["verificationTree"], "stopped-tree");

        records.push(json!({ "kind": "done", "step": "verify full", "attempt": 2, "result": {
            "ok": true, "tree": "retried-tree", "evidence": [{ "source": "project.full", "exitCode": 0 }],
        } }));
        let handoff = describe_handoff(&run, &records, Some(&receipt));
        assert_eq!(handoff["verificationStatus"], "passed");
        assert_eq!(handoff["verificationTree"], "retried-tree");
    }
}

#[derive(Clone, Copy)]
pub enum SignIn {
    Codex,
    Claude,
    Server,
    ApiKey,
    YouTube,
}

pub(crate) const NO_CONSENT_TERMINAL: &str = "YouTube consent requires a controlling terminal.";

impl SignIn {
    pub fn for_job(job: &Value) -> Option<Self> {
        if job["status"] != "auth_required" || job["kind"] == "decisions" {
            return None;
        }
        if job["provider"] == "claude" {
            return job["error"]
                .as_str()
                .filter(|why| claude_signed_out(why))
                .map(|_| Self::Claude);
        }
        // LOGIN_HINT is the unsigned-account outcome. Provider auth errors come after account selection.
        // A missing account for a resumed thread has the legacy status but neither of these signals.
        (job["error"] == zodchi_core::job::LOGIN_HINT || job["account"].is_string())
            .then_some(Self::Codex)
    }

    /// Recognize the legacy diagnostic when a workflow reports a gate failure as text.
    pub fn for_gate(why: &str) -> Option<Self> {
        if why == NO_CONSENT_TERMINAL {
            return Some(Self::YouTube);
        }
        if why == zodchi_core::job::LOGIN_HINT {
            return Some(Self::Codex);
        }
        if why.starts_with("auth_required: your ChatGPT subscription on the flow server ") {
            return Some(Self::Server);
        }
        if why.starts_with("No writer/reviewer pair of distinct models: ")
            || why.starts_with("No available candidate for ")
        {
            if why.contains(": Codex is not signed in (zodchi account)") {
                return Some(Self::Codex);
            }
            if why
                .split(": Claude preflight: ")
                .skip(1)
                .any(claude_signed_out)
            {
                return Some(Self::Claude);
            }
        }
        None
    }
}

fn stop_sign_in(result: &Value) -> Option<SignIn> {
    if result["status"] == "closed" || result["verdict"] == "closed" {
        return None;
    }
    if let Some(sign_in) = registry::for_run(result)
        .and_then(|entry| entry.stop_sign_in)
        .and_then(|detect| detect(result))
    {
        return Some(sign_in);
    }
    let stopped = result["stoppedAt"].as_str().unwrap_or_default();
    let why = result["infra"]
        .as_str()
        .or_else(|| result["reason"].as_str())
        .unwrap_or_default();
    if stopped == "worker" {
        return SignIn::for_gate(why);
    }
    let job_error = why
        .strip_prefix("job ")
        .or_else(|| why.split_once(". job ").map(|(_, job)| job))
        .and_then(|job| job.split_once(": ").map(|(_, error)| error));
    // The gateway has already recorded the provider's auth status in these stop reasons.
    if stopped.starts_with("gateway auth_required at ")
        || why.starts_with("gateway auth_required at ")
    {
        let error = job_error.unwrap_or(why);
        return Some(if let Some(provider) = SignIn::for_gate(error) {
            provider
        } else if error.starts_with("OPENAI_API_KEY ")
            || error.starts_with("The Realtime API refused ")
        {
            SignIn::ApiKey
        } else {
            SignIn::Codex
        });
    }
    ((stopped.starts_with("gateway refused at ") || why.starts_with("gateway refused at "))
        && job_error.is_some_and(claude_signed_out))
    .then_some(SignIn::Claude)
}

fn claude_signed_out(why: &str) -> bool {
    why.starts_with("Claude Code is not signed in with a Claude subscription (claude auth status:")
}

/// Classify the existing result without changing the stdout or journal schema.
pub fn sign_in_required(args: &[String], exit: &Exit) -> Option<SignIn> {
    if exit.code != 2 || matches!(args.first().map(String::as_str), Some("close" | "cancel")) {
        return None;
    }
    let result = &exit.result;
    let sign_in = result["refused"]
        .as_str()
        .and_then(SignIn::for_gate)
        .or_else(|| stop_sign_in(result));
    if sign_in.is_some() {
        return sign_in;
    }
    // Detached wait keeps its terse observation on stdout; its journal has the actual stop cause.
    if args.first().is_some_and(|command| command == "wait")
        && matches!(result["status"].as_str(), Some("stopped" | "finished"))
    {
        let observed = status(result["runId"].as_str()?).ok()?.result;
        return [&observed, &observed["result"], &observed["lastResult"]]
            .into_iter()
            .find_map(stop_sign_in);
    }
    None
}

pub(crate) fn stop_run(id: &str, reason: &str, cancel: bool) -> Result<Exit> {
    if reason.trim().is_empty() || reason.chars().count() > 500 {
        return fail("--reason must contain between 1 and 500 characters of text.");
    }
    let cfg = Config::new(None)?;
    let (mut journal, run) = Journal::open(&cfg.home, id)?;
    if journal.finished(&journal.snapshot()?) {
        return fail(format!("run {id} has finished"));
    }
    let live_error =
        |pid| format!("Run {id} is live (pid {pid}). Use zodchi flow cancel {id} --reason <text>.");
    if !cancel {
        if let Some((pid, _)) = journal.live_owner(None) {
            return fail(live_error(pid));
        }
    }
    let claim = registry::shutdown_claim(&run, id)?;
    let places = [
        (cfg.home.to_string_lossy().into_owned(), "<zodchi-home>"),
        (run["repo"].as_str().unwrap_or("").to_owned(), "<repo>"),
    ];
    let reason = input::scrub(&cfg, reason.trim(), &places)?;
    let Some(_shutdown) = cleanup::lock_shutdown(&journal)? else {
        return fail(format!("Another command is closing run {id}."));
    };

    let deadline = Instant::now() + Duration::from_secs(60);
    let lock = loop {
        if let Some((pid, owner)) = journal.live_owner(None) {
            if !cancel {
                return fail(live_error(pid));
            }
            if Instant::now() >= deadline {
                return fail(format!(
                    "Run {id} is still live (pid {pid}) after waiting 60 seconds."
                ));
            }
            cancel_worker(
                &journal,
                claim.as_ref(),
                id,
                (pid, &owner),
                &reason,
                deadline,
            )?;
        }
        match journal.lock() {
            Ok(lock) if journal.live_owner(Some(std::process::id())).is_none() => break lock,
            Ok(_) => {} // A detached worker appeared before we took the lock.
            Err(error) => match journal.live_owner(None) {
                Some((pid, _)) if !cancel => return fail(live_error(pid)),
                Some(_) if Instant::now() < deadline => {}
                _ => return Err(error),
            },
        }
    };
    journal.load_for_shutdown()?;
    let stored = journal.read_value("result.json");
    if journal::finished_event(journal.events(), stored.as_ref()).is_some() {
        return fail(format!("run {id} has finished"));
    }
    let request = match shutdown_request(&journal)? {
        Some(request) => request,
        None => {
            let request = json!({ "kind": "close requested", "at": iso(), "reason": reason, "cancel": cancel });
            journal.write_value(SHUTDOWN_REQUEST, &request)?;
            request
        }
    };
    let result = finish_shutdown(
        &mut journal,
        &run,
        id,
        claim.as_ref(),
        &request,
        stored.as_ref(),
    )?;
    drop(lock);
    Ok(cleanup::after_run(Exit { code: 0, result }))
}

fn cancel_worker(
    journal: &Journal,
    claim: Option<&ShutdownClaim<'_>>,
    id: &str,
    (pid, owner): (u32, &Value),
    reason: &str,
    deadline: Instant,
) -> Result<()> {
    let start = owner["start"]
        .as_str()
        .filter(|start| !start.trim().is_empty())
        .ok_or_else(|| {
            GatewayError(format!(
                "Cannot verify the start time of run {id}'s worker (pid {pid})."
            ))
        })?;
    let events = journal.snapshot()?;
    if journal.finished(&events) {
        return fail(format!("run {id} has finished"));
    }
    // A live worker owns events.jsonl. Record the event separately before signalling
    // and merge it into the event stream once the run lock has been recovered.
    if shutdown_request(journal)?.is_none() {
        journal.write_value(
            SHUTDOWN_REQUEST,
            &json!({
                "kind": "cancel requested", "at": iso(), "pid": pid, "reason": reason,
                "step": journal::last_state_event(&events).and_then(|event| event["step"].as_str()),
            }),
        )?;
        boundary::cut("flow cancel request");
    }

    let _claim_lock = if let Some(claim) = claim {
        std::fs::create_dir_all(&claim.dir)?;
        // A killed worker cannot release the legacy repository-wide claim lock. Wait
        // for claim writes to finish and hold the lock while signalling the worker.
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(Duration::from_secs(10));
        Some(cleanup::ClaimLock::wait(&claim.dir, wait)?)
    } else {
        None
    };
    if journal.finished(&journal.snapshot()?) {
        return fail(format!("run {id} has finished"));
    }
    if journal::live_pid(owner).is_none() {
        return Ok(());
    }
    let signal = stop_process(i64::from(pid), Some(start));
    while journal::live_pid(owner).is_some() {
        if signal == "unknown" {
            return fail(format!("Could not signal run {id}'s worker (pid {pid})."));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return fail(format!(
                "Run {id} is still live (pid {pid}) after waiting 60 seconds."
            ));
        }
        thread::sleep(remaining.min(Duration::from_millis(100)));
    }
    Ok(())
}

fn shutdown_request(journal: &Journal) -> Result<Option<Value>> {
    if !journal.file(SHUTDOWN_REQUEST).try_exists()? {
        return Ok(None);
    }
    let request = journal
        .read_value(SHUTDOWN_REQUEST)
        .filter(|request| {
            matches!(
                request["kind"].as_str(),
                Some("cancel requested" | "close requested")
            ) && request["reason"].is_string()
                && request["at"].is_string()
        })
        .ok_or_else(|| GatewayError("The run's shutdown request is unreadable.".into()))?;
    Ok(Some(request))
}

fn finish_shutdown(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    claim: Option<&ShutdownClaim<'_>>,
    request: &Value,
    stored: Option<&Value>,
) -> Result<Value> {
    if request["kind"] == "cancel requested"
        && !journal
            .events()
            .iter()
            .any(|event| event["kind"] == "cancel requested")
    {
        let mut event = request.clone();
        event["requestedAt"] = request["at"].clone();
        journal.append(event)?;
    }
    let result = if let Some(closed) = journal
        .events()
        .iter()
        .rfind(|event| event["kind"] == "closed")
    {
        closed["result"].clone()
    } else {
        let worker = journal.read_value("worker-result.json");
        let prior = stored.or(worker.as_ref()).unwrap_or(&Value::Null);
        let shutdown = registry::for_run(run).and_then(|entry| entry.shutdown.as_ref());
        let step = journal
            .last_event()
            .and_then(|event| event["step"].as_str())
            .or_else(|| prior["stoppedAt"].as_str())
            .or_else(|| {
                journal
                    .events()
                    .iter()
                    .rev()
                    .find_map(|event| event["step"].as_str())
            })
            .unwrap_or("start");
        let findings = stored
            .and_then(|result| result.get("openFindings").cloned())
            .or_else(|| {
                shutdown
                    .and_then(|hooks| (hooks.findings)(journal.events()))
                    .map(|findings| json!(findings))
            })
            .or_else(|| prior.get("openFindings").cloned())
            .unwrap_or_else(|| json!([]));
        let mut result = json!({
            "runId": id, "workflow": run["workflow"], "version": run["version"],
            "status": "closed", "verdict": "closed", "approved": false,
            "stoppedAt": step, "reason": request["reason"],
            "openFindings": findings,
        });
        let files = shutdown.and_then(|hooks| (hooks.unknown_files)(journal, run));
        if let Some((step, paths)) = files {
            result["unknownOutcome"] = json!(step);
            result["unknownOutcomeFiles"] = paths;
        } else if let Some(step) = journal::unknown_model_step(journal.events()) {
            result["unknownOutcome"] = json!(step);
        }
        for key in ["candidate", "claimAdded"] {
            if let Some(value) = prior.get(key) {
                result[key] = value.clone();
            }
        }
        if let Some(hooks) =
            shutdown.filter(|_| stored.is_none_or(|result| result["candidate"].is_null()))
        {
            if let Some(candidate) = (hooks.candidate)(run, id) {
                result["candidate"] = candidate;
            }
        }
        // A cut worker can leave independently contained checks. Settle the recorded
        // processes before cleanup can remove their checkouts.
        checks::reap_unended(journal)?;
        let event = json!({ "kind": "closed", "step": result["stoppedAt"], "reason": request["reason"], "result": result });
        journal.append(event)?;
        result
    };
    if let Some(claim) = claim {
        if request["kind"] == "cancel requested" && claim.dir.join(".lock").try_exists()? {
            // Recover a cancel cut while it held the signalling lock before closing under the normal claim lock.
            drop(cleanup::ClaimLock::wait(
                &claim.dir,
                Duration::from_secs(120),
            )?);
        }
        claim.close(id)?;
    }
    boundary::cut("flow close claim");
    journal.write_value("result.json", &result)?;
    journal
        .append(json!({ "kind": "finished", "step": result["stoppedAt"], "verdict": "closed" }))?;
    zodchi_flow_engine::gateway::finish_writer_threads(journal);
    Ok(result)
}

fn saved_shutdown(
    id: &str,
    result: Option<Value>,
    rerun: Option<&str>,
    code: u8,
) -> Result<Option<Exit>> {
    let Some(result) = result.filter(|result| result["verdict"] == "closed") else {
        return Ok(None);
    };
    if rerun.is_some() {
        return fail(format!("run {id} has finished"));
    }
    Ok(Some(Exit { code, result }))
}

fn resume_shutdown(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    rerun: Option<&str>,
) -> Result<Option<Exit>> {
    let Some(request) = shutdown_request(journal)? else {
        return Ok(None);
    };
    let code = if request["kind"] == "close requested" && request["cancel"] != true {
        0
    } else {
        2
    };
    let events = journal.snapshot()?;
    let stored = journal.read_value("result.json");
    if journal::finished_event(&events, stored.as_ref()).is_some() {
        return saved_shutdown(id, stored, rerun, code);
    }
    if journal.live_owner(Some(std::process::id())).is_some() {
        return status(id).map(Some);
    }
    let Some(_shutdown) = cleanup::lock_shutdown(journal)? else {
        return status(id).map(Some);
    };
    let lock = journal.lock()?;
    if journal.live_owner(Some(std::process::id())).is_some() {
        drop(lock);
        return status(id).map(Some);
    }
    journal.load_for_shutdown()?;
    let stored = journal.read_value("result.json");
    if journal::finished_event(journal.events(), stored.as_ref()).is_some() {
        return saved_shutdown(id, stored, rerun, code);
    }
    let claim = registry::shutdown_claim(run, id)?;
    let result = finish_shutdown(journal, run, id, claim.as_ref(), &request, stored.as_ref())?;
    drop(lock);
    Ok(Some(cleanup::after_run(Exit { code, result })))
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

pub(crate) fn launch_start(journal: &Journal, id: &str) -> Result<Exit> {
    launch(journal, id, None)
}

/// Start a wave's reconciler as a detached worker. It is never a paid worker: packages start their own.
pub(crate) fn launch_wave(journal: &Journal, id: &str) -> Result<Exit> {
    boundary::launch(
        journal,
        id,
        None,
        |_| false,
        zodchi_flow_code_package::wave::status,
    )
}

/// Resume a wave's reconciler in the background unless it has nothing to do (finished, and its target did not
/// move) or is still live.
pub(crate) fn resume_wave(id: &str) -> Result<Exit> {
    let (journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    if run["workflow"] != "wave" {
        return fail(format!("{id} is not a wave"));
    }
    if !zodchi_flow_code_package::wave::prepare_resume(id)? {
        return zodchi_flow_code_package::wave::status(id);
    }
    launch_wave(&journal, id)
}

/// The wave's final review: a branch-review in the reconciler's process.
fn wave_review(args: &Value) -> Result<Exit> {
    zodchi_flow_branch_review::start(args, None, crate::registry::require_workflow)
}

/// The effects a wave reconciler uses: detached package starts and resumes, and the final review.
pub(crate) const WAVE_HOOKS: zodchi_flow_code_package::wave::Hooks =
    zodchi_flow_code_package::wave::Hooks {
        start_package: crate::code_package::start_detached,
        resume_package: resume_wave_package,
        review: wave_review,
    };

/// The wave's package resume: detached, so the reconciler never waits for a package.
pub(crate) fn resume_wave_package(id: &str) -> Result<Exit> {
    resume(crate::code_package::WORKFLOW, id, None, None, true)
}

fn wave_worker(journal: &Journal, id: &str) -> Result<Exit> {
    let exit = zodchi_flow_code_package::wave::reconcile_locked(id, WAVE_HOOKS).unwrap_or_else(|error| Exit {
        result: json!({ "runId": id, "status": "stopped", "stoppedAt": "worker", "infra": error.0 }), code: 2,
    });
    journal.write_value("worker-result.json", &exit.result)?;
    Ok(exit)
}

fn launch(journal: &Journal, id: &str, rerun: Option<&str>) -> Result<Exit> {
    boundary::launch(
        journal,
        id,
        rerun,
        |run| registry::for_run(run).is_some_and(|entry| entry.allows_paid_worker),
        status,
    )
}

pub fn extend_budget(id: &str, options: &[String]) -> Result<Exit> {
    let (pairs, remainder) = options.as_chunks::<2>();
    if pairs.is_empty() || !remainder.is_empty() {
        return fail(crate::USAGE);
    }
    let mut calls = None;
    let mut minutes = None;
    for [option, value] in pairs {
        let destination = match option.as_str() {
            "--add-calls" => &mut calls,
            "--add-minutes" => &mut minutes,
            _ => return fail(crate::USAGE),
        };
        let amount = value
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                GatewayError("Budget additions must be positive whole numbers.".into())
            })?;
        if destination.replace(amount).is_some() {
            return fail(crate::USAGE);
        }
    }
    budget::extend(id, calls, minutes, |run| {
        registry::for_run(run).is_some_and(|entry| entry.allows_budget_extension)
    })
}

fn refused_rerun(journal: &Journal, id: &str, rerun: Option<&str>) -> Result<Option<Exit>> {
    if rerun.is_none() || safety_block(&journal.snapshot()?).is_none() {
        return Ok(None);
    }
    let mut exit = handoff(id)?;
    exit.code = 2;
    exit.result["reason"] = json!("The provider blocked this frozen request for safety. Its recorded receipts are available for inspection.");
    Ok(Some(exit))
}

pub fn resume(
    workflow: &str,
    id: &str,
    given: Option<&Value>,
    rerun: Option<&str>,
    detach: bool,
) -> Result<Exit> {
    resume_with_approval(workflow, id, given, None, rerun, detach)
}

pub fn resume_with_approval(
    workflow: &str,
    id: &str,
    given: Option<&Value>,
    approval: Option<&Value>,
    rerun: Option<&str>,
    detach: bool,
) -> Result<Exit> {
    let (mut journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    if run["workflow"] != workflow {
        return zodchi_core::util::fail(format!("Run {id} belongs to {}.", run["workflow"]));
    }
    if let Some(given) = given {
        if !args_match(&run["inputs"], given) {
            return zodchi_core::util::fail(format!(
                "The args differ from those run {id} started with."
            ));
        }
    }
    if let Some(exit) = resume_shutdown(&mut journal, &run, id, rerun)? {
        return Ok(exit);
    }
    if approval.is_some()
        || zodchi_flow_engine::external_wait::checkpoint(&journal.snapshot()?)
            .is_some_and(|wait| wait["stopReason"] == "timed_out")
    {
        let still_expired = {
            let _lock = journal.lock()?;
            journal.load()?;
            if let Some(approval) = approval {
                zodchi_flow_engine::external_wait::approve_extension(
                    &mut journal,
                    &run,
                    id,
                    approval,
                    now_ms(),
                )?;
            }
            zodchi_flow_engine::external_wait::checkpoint(journal.events())
                .is_some_and(|wait| wait["stopReason"] == "timed_out")
        };
        if still_expired {
            return status(id);
        }
    }
    if let Some(exit) = refused_rerun(&journal, id, rerun)? {
        return Ok(exit);
    }
    if journal.active() && rerun.is_none() {
        return status(id);
    }
    if detach && !journal.file("result.json").is_file() && !journal.active() {
        return launch(&journal, id, rerun);
    }
    registry::resume(workflow, id, given, rerun).map(cleanup::after_run)
}

pub fn worker(id: &str, rerun: Option<&str>) -> Result<Exit> {
    zodchi_core::job::mark_flow_worker();
    let (mut journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    if run["workflow"] == "wave" && rerun.is_none() {
        return wave_worker(&journal, id);
    }
    if let Some(exit) = resume_shutdown(&mut journal, &run, id, rerun)? {
        return Ok(exit);
    }
    if let Some(exit) = refused_rerun(&journal, id, rerun)? {
        return Ok(exit);
    }
    let exit = match registry::resume(run["workflow"].as_str().unwrap_or(""), id, None, rerun) {
        Ok(exit) => cleanup::after_run(exit),
        Err(error) => {
            let infra = registry::for_run(&run)
                .and_then(|entry| entry.worker_error)
                .map(str::to_owned)
                .unwrap_or(error.0);
            Exit {
                result: json!({ "runId": id, "status": "stopped", "stoppedAt": "worker", "infra": infra }),
                code: 2,
            }
        }
    };
    journal.write_value("worker-result.json", &exit.result)?;
    Ok(exit)
}
