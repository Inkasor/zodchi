use super::*;

pub(super) fn failed_item<'a>(
    command: &Value,
    evidence: &'a [Value],
) -> Option<(usize, &'a Value)> {
    let index = usize::try_from(command["index"].as_u64()?)
        .ok()?
        .checked_sub(1)?;
    evidence
        .iter()
        .enumerate()
        .filter(|(_, item)| item["source"] == command["source"])
        .nth(index)
}

pub(super) fn command_started(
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

pub(super) fn check_started(event: &Value) -> bool {
    event["kind"] == "check started" && event["pid"].as_u64().is_some_and(|pid| pid > 0)
}

pub(super) fn safe_log_name(command: &Value) -> Option<&str> {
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

pub(super) fn infrastructure_kind(
    at: Option<&str>,
    event: &Value,
    receipt: &Value,
) -> Option<&'static str> {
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

pub(super) fn next_after_failure(
    failure: Option<&str>,
    step: Option<&str>,
    recorded: &Value,
) -> Value {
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

pub(super) fn stopped_details(
    row: &Value,
    records: &[Value],
    event: &Value,
    receipt: &Value,
) -> Value {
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

pub(super) fn verification_step(step: &str) -> Option<&str> {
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
