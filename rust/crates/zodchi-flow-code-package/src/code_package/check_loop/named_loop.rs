use super::super::*;
use verify::levels::pre_review::{self, NamedLoopSelection};

pub(in crate::code_package) fn pin(
    journal: &mut Journal,
    step: &str,
    selected: Option<&NamedLoopSelection>,
    allow_append: bool,
) -> Result<()> {
    if pre_review::named_loop_pin_needed(
        journal.events(),
        step,
        selected.map(|selection| &selection.event),
        allow_append,
    )? {
        journal.append(selected.expect("selection required").event.clone())?;
        cut(&format!("named loop plan {step}"));
    }
    Ok(())
}

fn receipt_error() -> GatewayError {
    GatewayError("The saved named loop receipt is inconsistent.".into())
}

fn ordinary_path(path: &Path, directory: bool) -> std::io::Result<()> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink()
        || (directory && !metadata.is_dir())
        || (!directory && !metadata.is_file())
    {
        return Err(std::io::Error::other("invalid log path"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(std::io::Error::other("invalid log path"));
        }
    }
    Ok(())
}

fn valid_workspace(intent: &Value) -> bool {
    intent["workspaceId"].as_str().is_some_and(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }) && intent.get("head") == Some(&Value::Null)
        && intent
            .get("workspaceSlot")
            .is_none_or(|slot| slot.as_u64().is_some_and(|slot| (2..=8).contains(&slot)))
}

fn legacy_result_matches(raw: &Value, result: &Value) -> bool {
    if raw == result {
        return true;
    }
    let mut annotated = raw.clone();
    let note = raw["note"].as_str().unwrap_or("");
    let separator = if note.is_empty() { "" } else { "\n" };
    annotated["note"] = json!(format!(
        "{note}{separator}a damaged check slot receipt was replaced"
    ));
    &annotated == result
}

fn legacy_row_has_receipt(
    events: &[Value],
    step: &str,
    tree: &Value,
    attempt: u32,
    index: usize,
    row: &Value,
) -> bool {
    let ends: Vec<_> = events
        .iter()
        .filter(|event| {
            event["kind"] == "check ended"
                && event["step"] == step
                && event["attempt"] == attempt
                && event["commandIndex"] == index + 1
        })
        .collect();
    if let [end] = ends.as_slice() {
        let starts: Vec<_> = events
            .iter()
            .filter(|event| {
                event["kind"] == "check started"
                    && event["step"] == step
                    && event["attempt"] == attempt
                    && event["commandIndex"] == index + 1
            })
            .collect();
        let paired = if end["pid"].is_null() {
            starts.is_empty()
        } else if let [start] = starts.as_slice() {
            start["pid"] == end["pid"]
                && start["tree"] == *tree
                && start["seq"]
                    .as_u64()
                    .zip(end["seq"].as_u64())
                    .is_some_and(|(a, b)| a < b)
        } else {
            false
        };
        return paired && end["tree"] == *tree && legacy_result_matches(&end["result"], row);
    }
    if !ends.is_empty() || checks::command_timed_out(row) {
        return false;
    }
    let intents: Vec<_> = events
        .iter()
        .filter(|event| {
            event["kind"] == "intent" && event["step"] == step && event["attempt"] == attempt
        })
        .collect();
    let [intent] = intents.as_slice() else {
        return false;
    };
    let retry = &intent["timeoutRetry"];
    let Some(origin_attempt) = retry["originAttempt"]
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
    else {
        return false;
    };
    if origin_attempt.checked_add(1) != Some(attempt) || intent["tree"] != *tree {
        return false;
    }
    let find = |seq: &Value| {
        let mut found = events.iter().filter(|event| event["seq"] == *seq);
        let event = found.next()?;
        found.next().is_none().then_some(event)
    };
    let Some(done) = find(&retry["originDoneSeq"]) else {
        return false;
    };
    let Some(wait) = find(&retry["questionSeq"]) else {
        return false;
    };
    let Some(answer) = find(&retry["answerSeq"]) else {
        return false;
    };
    let origin_intents: Vec<_> = events
        .iter()
        .filter(|event| {
            event["kind"] == "intent" && event["step"] == step && event["attempt"] == origin_attempt
        })
        .collect();
    let [origin_intent] = origin_intents.as_slice() else {
        return false;
    };
    let seq = |event: &Value| event["seq"].as_u64().unwrap_or(0);
    if done["kind"] != "done"
        || done["step"] != step
        || done["attempt"] != origin_attempt
        || done["result"]["tree"] != *tree
        || done["result"]["evidence"].get(index) != Some(row)
        || wait["kind"] != "waiting"
        || wait["reason"] != "check timeout"
        || wait["step"] != step
        || wait["tree"] != *tree
        || wait["originAttempt"] != origin_attempt
        || wait["originDoneSeq"] != done["seq"]
        || answer["kind"] != "rerun"
        || answer["answerType"] != "check timeout"
        || !(answer["ownerAnswer"] == "retry"
            || (answer["actor"] == "program" && answer["ownerAnswer"].is_null()))
        || answer["step"] != step
        || answer["questionSeq"] != wait["seq"]
        || answer["originDoneSeq"] != done["seq"]
        || answer["originAttempt"] != origin_attempt
        || answer["tree"] != *tree
        || wait["policyDigest"] != intent["policyDigest"]
        || answer["policyDigest"] != intent["policyDigest"]
        || origin_intent["policyDigest"] != intent["policyDigest"]
        || origin_intent["workspaceId"] != intent["workspaceId"]
        || origin_intent["workspaceSlot"] != intent["workspaceSlot"]
        || !valid_workspace(intent)
        || !valid_workspace(origin_intent)
        || !(seq(done) < seq(wait) && seq(wait) < seq(answer) && seq(answer) < seq(intent))
    {
        return false;
    }
    legacy_row_has_receipt(events, step, tree, origin_attempt, index, row)
}

fn legacy_matches(
    run: &Run,
    step: &str,
    selected: &NamedLoopSelection,
    attempt: u32,
    evidence: &[Value],
) -> Result<bool> {
    let plan = &run
        .journal
        .events()
        .iter()
        .find(|event| event["kind"] == "integration plan" && event["step"] == step)
        .ok_or_else(receipt_error)?["plan"];
    let policy = run.levels.as_ref().ok_or_else(receipt_error)?;
    let paths = plan["changedPaths"]
        .as_array()
        .ok_or_else(receipt_error)?
        .iter()
        .map(|path| path.as_str().ok_or_else(receipt_error))
        .collect::<Result<Vec<_>>>()?;
    let pre_review = if plan["version"] == 2 {
        pre_review::select_package_pre_review(policy, plan)?
    } else {
        pre_review::select_pre_review(&paths, policy)
    };
    let (package_checks, _) =
        verify::levels::Policy::round_package_commands(&run.verify_plan.checks, plan);
    let mut expected: Vec<(&str, &str, Option<&checks::TimedCheck>)> = package_checks
        .iter()
        .map(|command| (run.verify_plan.check_source, command.as_str(), None))
        .collect();
    if let Some(selection) = &pre_review {
        expected.extend(
            selection
                .checks
                .iter()
                .map(|check| (checks::PRE_REVIEW_SOURCE, check.cmd.as_str(), Some(check))),
        );
    }
    let gate_len = expected.len();
    let integration = policy.replay_round_integration(
        selected.event["tree"].as_str().ok_or_else(receipt_error)?,
        plan,
        run.args.wave,
    )?;
    expected.extend(
        integration
            .iter()
            .map(|command| (verify::levels::INTEGRATION_SOURCE, command.as_str(), None)),
    );
    if evidence.len() > expected.len()
        || evidence.len() < gate_len
        || (checks::passed(&evidence[..gate_len]) && evidence.len() != expected.len())
        || (!checks::passed(&evidence[..gate_len]) && evidence.len() != gate_len)
    {
        return Ok(false);
    }
    let mut previous = 0;
    for end in run.journal.events().iter().filter(|event| {
        event["kind"] == "check ended" && event["step"] == step && event["attempt"] == attempt
    }) {
        let Some(index) = end["commandIndex"].as_u64() else {
            return Ok(false);
        };
        if index <= previous || index > evidence.len() as u64 {
            return Ok(false);
        }
        previous = index;
    }
    Ok(evidence
        .iter()
        .zip(expected)
        .enumerate()
        .all(|(index, (row, (source, command, check)))| {
            row["source"] == source
                && row["command"] == command
                && row.get("exitCode").is_some()
                && check.is_none_or(|check| {
                    row["checkId"] == check.id && row["timeoutSec"] == check.timeout_sec
                })
                && legacy_row_has_receipt(
                    run.journal.events(),
                    step,
                    &selected.event["tree"],
                    attempt,
                    index,
                    row,
                )
        }))
}

fn child_logs(run: &Run, step: &str, attempt: u32) -> PathBuf {
    let prior = run
        .journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "intent"
                && event["step"] == step
                && event["effect"] == "run checks"
                && event["attempt"]
                    .as_u64()
                    .is_some_and(|n| n < u64::from(attempt))
        })
        .count();
    let name = gateway::slug(step);
    let name = if prior == 0 {
        name
    } else {
        format!("{name}-retry-{}", prior + 1)
    };
    run.journal.file(&format!("logs/{name}")).join("named-loop")
}

// A parent retry can inherit a completed child batch. Validate that receipt before
// borrowing its settled rows, including through multiple timeout attempts.
fn retry_child_origin(
    run: &Run,
    step: &str,
    selected: &NamedLoopSelection,
    attempt: u32,
) -> Result<Option<(Vec<Value>, Vec<Value>)>> {
    let Some(intent) = run.journal.last("intent", step, attempt) else {
        return Ok(None);
    };
    let Some(origin) = intent["timeoutRetry"]["originAttempt"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
    else {
        return Ok(None);
    };
    if origin.checked_add(1) != Some(attempt) {
        return Err(receipt_error());
    }
    let child = format!("{step} named loop");
    let receipts: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "named loop receipt"
                && event["step"] == child
                && event["parentStep"] == step
                && event["attempt"] == origin
        })
        .collect();
    if receipts.is_empty() {
        return Ok(None);
    }
    if receipts.len() != 1 {
        return Err(receipt_error());
    }
    let normalized = validate_saved_receipt(run, step, selected, origin, receipts[0])?.to_vec();
    let done = run
        .journal
        .events()
        .iter()
        .find(|event| {
            event["seq"] == intent["timeoutRetry"]["originDoneSeq"]
                && event["kind"] == "done"
                && event["step"] == step
                && event["attempt"] == origin
        })
        .ok_or_else(receipt_error)?;
    let rows = done["result"]["evidence"]
        .as_array()
        .ok_or_else(receipt_error)?;
    if !rows.ends_with(&normalized) || !normalized.iter().any(checks::command_timed_out) {
        return Err(receipt_error());
    }
    let (raw, _) = raw_records(run, step, selected, origin)?;
    Ok(Some((raw, normalized)))
}

pub(super) fn output_logs_root(run: &Run, result: &Value) -> Option<PathBuf> {
    let named = &result["namedLoop"];
    if !matches!(named["status"].as_str(), Some("passed" | "failed")) {
        return None;
    }
    let step = named["step"].as_str()?.strip_suffix(" named loop")?;
    let attempt = u32::try_from(named["attempt"].as_u64()?).ok()?;
    child_logs(run, step, attempt)
        .parent()
        .map(Path::to_path_buf)
}

fn validate_pending(
    run: &Run,
    step: &str,
    selected: &NamedLoopSelection,
    attempt: u32,
) -> Result<()> {
    let child = format!("{step} named loop");
    let rows: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|event| {
            event["step"] == child
                && event["attempt"] == attempt
                && matches!(
                    event["kind"].as_str(),
                    Some("intent" | "check started" | "check ended")
                )
        })
        .collect();
    if rows.is_empty() {
        return Ok(());
    }
    let intent = rows[0];
    let mut sequence = intent["seq"].as_u64().unwrap_or(0);
    let parent_end = run
        .journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "check ended" && event["step"] == step && event["attempt"] == attempt
        })
        .filter_map(|event| event["seq"].as_u64())
        .max()
        .or_else(|| {
            run.journal
                .last("intent", step, attempt)
                .and_then(|event| event["seq"].as_u64())
        })
        .ok_or_else(receipt_error)?;
    if sequence <= parent_end
        || intent["kind"] != "intent"
        || intent["effect"] != "run checks"
        || intent["tree"] != selected.event["tree"]
        || intent["round"] != selected.event["round"]
        || intent["digest"] != sha256_hex(selected.event["tree"].as_str().unwrap_or(""))
        || !valid_workspace(intent)
    {
        return Err(receipt_error());
    }
    for event in rows.iter().skip(1) {
        let next = event["seq"].as_u64().unwrap_or(0);
        if next <= sequence || event["kind"] == "intent" {
            return Err(receipt_error());
        }
        sequence = next;
    }
    Ok(())
}

fn raw_records(
    run: &Run,
    step: &str,
    selected: &NamedLoopSelection,
    attempt: u32,
) -> Result<(Vec<Value>, u64)> {
    let child = format!("{step} named loop");
    let events = run.journal.events();
    let rows: Vec<_> = events
        .iter()
        .filter(|event| event["step"] == child && event["attempt"] == attempt)
        .collect();
    let intents: Vec<_> = rows
        .iter()
        .filter(|event| event["kind"] == "intent")
        .collect();
    let tree = &selected.event["tree"];
    let round = &selected.event["round"];
    if intents.len() != 1 {
        return Err(receipt_error());
    }
    let intent = intents[0];
    let mut seq = intent["seq"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(receipt_error)?;
    let parent_end = events
        .iter()
        .filter(|event| {
            event["step"] == step && event["attempt"] == attempt && event["kind"] == "check ended"
        })
        .filter_map(|event| event["seq"].as_u64())
        .max()
        .or_else(|| {
            run.journal
                .last("intent", step, attempt)
                .and_then(|event| event["seq"].as_u64())
        })
        .ok_or_else(receipt_error)?;
    if intent["effect"] != "run checks"
        || intent["round"] != *round
        || intent["tree"] != *tree
        || intent["digest"] != sha256_hex(tree.as_str().unwrap_or(""))
        || seq <= parent_end
        || !valid_workspace(intent)
    {
        return Err(receipt_error());
    }
    let effects: Vec<_> = rows
        .iter()
        .filter(|event| {
            matches!(
                event["kind"].as_str(),
                Some("check started" | "check ended")
            )
        })
        .collect();
    let origin = retry_child_origin(run, step, selected, attempt)?;
    let active: Vec<_> = selected
        .checks
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            origin
                .as_ref()
                .is_none_or(|(_, rows)| checks::command_timed_out(&rows[*index]))
        })
        .collect();
    if effects.len() != active.len() * 2 {
        return Err(receipt_error());
    }
    let mut raw = origin
        .as_ref()
        .map(|(rows, _)| rows.clone())
        .unwrap_or_default();
    let logs = child_logs(run, step, attempt);
    for (number, (index, check)) in active.into_iter().enumerate() {
        let start = effects[number * 2];
        let end = effects[number * 2 + 1];
        let start_seq = start["seq"].as_u64().unwrap_or(0);
        let end_seq = end["seq"].as_u64().unwrap_or(0);
        let log = logs.join(format!("project-levels-preReview-{}.log", number + 1));
        let result = &end["result"];
        if start["kind"] != "check started"
            || end["kind"] != "check ended"
            || start_seq <= seq
            || end_seq <= start_seq
            || start["pid"].as_u64().is_none_or(|pid| pid == 0)
            || start["pid"] != end["pid"]
            || start["tree"] != *tree
            || end["tree"] != *tree
            || start["commandIndex"] != number + 1
            || end["commandIndex"] != number + 1
            || result["source"] != checks::PRE_REVIEW_SOURCE
            || result["command"] != check.cmd
            || result["checkId"] != check.id
            || result["timeoutSec"] != check.timeout_sec
            || result["log"] != log.display().to_string()
            || result.get("exitCode").is_none()
        {
            return Err(receipt_error());
        }
        seq = end_seq;
        if origin.is_some() {
            raw[index] = result.clone();
        } else {
            raw.push(result.clone());
        }
    }
    Ok((raw, seq))
}

fn saved_receipt(
    run: &Run,
    step: &str,
    selected: &NamedLoopSelection,
    attempt: u32,
) -> Result<Option<Vec<Value>>> {
    let child = format!("{step} named loop");
    let mut parent_attempt = None;
    let mut seen = HashSet::new();
    let mut current = None;
    for event in run.journal.events() {
        if event["kind"] == "intent" && event["effect"] == "run checks" && event["step"] != child {
            parent_attempt = if event["step"] == step {
                event["attempt"].as_u64()
            } else {
                None
            };
        }
        if event["kind"] != "named loop receipt" {
            continue;
        }
        // Either step name or the attempt bound to the preceding parent intent identifies
        // a candidate. Reuse requires all three, a unique receipt, its raw digest and
        // journal order. A conflicting candidate must stop replay before recovery.
        let matches_child = event["step"] == child;
        let matches_parent = event["parentStep"] == step;
        let matches_attempt = parent_attempt.is_some_and(|n| event["attempt"] == n);
        if !(matches_child || matches_parent || matches_attempt) {
            continue;
        }
        if !(matches_child && matches_parent && matches_attempt) {
            return Err(receipt_error());
        }
        let saved_attempt = event["attempt"]
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
            .ok_or_else(receipt_error)?;
        if !seen.insert(saved_attempt) {
            return Err(receipt_error());
        }
        let evidence = validate_saved_receipt(run, step, selected, saved_attempt, event)?;
        if saved_attempt == attempt {
            current = Some(evidence.to_vec());
        }
    }
    Ok(current)
}

fn validate_saved_receipt<'a>(
    run: &Run,
    step: &str,
    selected: &NamedLoopSelection,
    attempt: u32,
    receipt: &'a Value,
) -> Result<&'a [Value]> {
    if receipt["round"] != selected.event["round"]
        || receipt["tree"] != selected.event["tree"]
        || receipt["planDigest"] != sha256_hex(selected.event.to_string())
    {
        return Err(receipt_error());
    }
    let (raw, seq) = raw_records(run, step, selected, attempt)?;
    let receipt_seq = receipt["seq"].as_u64().unwrap_or(0);
    if receipt_seq <= seq || receipt["rawDigest"] != sha256_hex(json!(raw).to_string()) {
        return Err(receipt_error());
    }
    if run.journal.events().iter().any(|event| {
        event["kind"] == "done"
            && event["step"] == step
            && event["attempt"] == attempt
            && event["seq"].as_u64().unwrap_or(0) <= receipt_seq
    }) {
        return Err(receipt_error());
    }
    let evidence = receipt["evidence"].as_array().ok_or_else(receipt_error)?;
    if evidence.len() != raw.len() {
        return Err(receipt_error());
    }
    for (original, normalized) in raw.iter().zip(evidence) {
        let mut expected = original.clone();
        expected["source"] = json!(pre_review::NAMED_LOOP_SOURCE);
        if *normalized != expected {
            let mut words = original["command"]
                .as_str()
                .unwrap_or("")
                .split_whitespace();
            if original["exitCode"] != 0
                || !matches!(words.next(), Some("cargo" | "cargo.exe"))
                || words.next() != Some("test")
            {
                return Err(receipt_error());
            }
            expected["exitCode"] = json!(1);
            expected["processExitCode"] = json!(0);
            expected["note"] = normalized["note"].clone();
            if !matches!(
                normalized["note"].as_str(),
                Some(
                    "Named Cargo check ran zero passing tests in a suite."
                        | "Named Cargo check has no complete libtest evidence."
                )
            ) || *normalized != expected
            {
                return Err(receipt_error());
            }
        }
    }
    Ok(evidence)
}

pub(in crate::code_package) fn complete(
    run: &mut Run,
    selected: &NamedLoopSelection,
    attempt: u32,
    logs: &Path,
    legacy_count: usize,
    result: &mut Value,
) -> Step<()> {
    let step = selected.event["step"].as_str().unwrap_or("");
    let child = format!("{step} named loop");
    let tree = result["tree"].as_str().unwrap_or("").to_string();
    let round = selected.event["round"].as_u64().unwrap_or(0) as u32;
    let plan_digest = sha256_hex(selected.event.to_string());
    let saved = saved_receipt(run, step, selected, attempt);
    let saved = run.infra(step, saved)?;
    let legacy = result["evidence"].as_array().cloned().unwrap_or_default();
    let valid_legacy = legacy_matches(run, step, selected, attempt, &legacy);
    if !run.infra(step, valid_legacy)? {
        return run.infra(step, Err(receipt_error()));
    }
    if !checks::passed(&legacy) {
        if saved.is_some()
            || run.journal.events().iter().any(|event| {
                event["step"] == child
                    && event["attempt"] == attempt
                    && matches!(
                        event["kind"].as_str(),
                        Some("intent" | "check started" | "check ended")
                    )
            })
        {
            return run.infra(step, Err(receipt_error()));
        }
        result["namedLoop"] = json!({ "status": "not_run", "plannedChecks": legacy_count + selected.checks.len(), "step": child, "attempt": attempt, "planDigest": plan_digest });
        return Ok(());
    }
    if legacy.len() != legacy_count {
        return run.infra(step, Err(receipt_error()));
    }
    let evidence = if let Some(saved) = saved {
        saved
    } else {
        let pending = validate_pending(run, step, selected, attempt);
        run.infra(step, pending)?;
        let origin = retry_child_origin(run, step, selected, attempt);
        let origin = run.infra(step, origin)?;
        let active: Vec<_> = selected
            .checks
            .iter()
            .enumerate()
            .filter(|(index, _)| {
                origin
                    .as_ref()
                    .is_none_or(|(_, rows)| checks::command_timed_out(&rows[*index]))
            })
            .map(|(_, check)| check.clone())
            .collect();
        let child_logs = logs.join("named-loop");
        let batch = checks::CheckBatch {
            step: &child,
            round,
            attempt,
            tree: &tree,
            head: None,
            logs: &child_logs,
            limit: Duration::from_secs_f64(run.args.check_timeout_min * 60.0),
            environment: checks::CommandEnvironment {
                repo: Some(Path::new(&run.args.repo)),
                extra: Some(&run.verify_plan.project().env),
            },
            checks: ("", &[]),
            verify: ("", &[]),
        };
        let outcome = if origin.is_some() {
            batch.run_named_retry_admitted(
                &run.cfg.home,
                &mut run.journal,
                &run.check_paths,
                &run.verify_plan.project().cache,
                &run.verify_plan,
                &active,
                attempt - 1,
                |staging| run.git.checkout_for_checks(&tree, staging),
            )
        } else {
            batch.run_admitted(
                &run.cfg.home,
                &mut run.journal,
                &run.check_paths,
                &run.verify_plan.project().cache,
                Some(&run.verify_plan),
                (&[], &[]),
                &active,
                |staging| run.git.checkout_for_checks(&tree, staging),
            )
        };
        let (outcome, _) = run.infra(step, outcome)?;
        let returned = match outcome {
            checks::CheckOutcome::Finished { evidence, .. } => evidence,
            checks::CheckOutcome::Unknown(why) => {
                run.halt_infra(step, format!("unknown outcome at {step}"), why);
                return Err(Halt);
            }
        };
        let recorded = raw_records(run, step, selected, attempt);
        let (raw, _) = run.infra(step, recorded)?;
        if returned.len() != active.len() {
            return run.infra(step, Err(receipt_error()));
        }
        let mut evidence = Vec::new();
        let mut active_index = 0;
        for (index, row) in raw.iter().enumerate() {
            if let Some((_, prior)) = &origin {
                if !checks::command_timed_out(&prior[index]) {
                    evidence.push(prior[index].clone());
                    continue;
                }
            }
            active_index += 1;
            let path = child_logs.join(format!("project-levels-preReview-{active_index}.log"));
            let check = &selected.checks[index];
            if row["source"] != checks::PRE_REVIEW_SOURCE
                || row["command"] != check.cmd
                || row["checkId"] != check.id
                || row["timeoutSec"] != check.timeout_sec
                || row["log"] != path.display().to_string()
                || row.get("exitCode").is_none()
            {
                return run.infra(step, Err(receipt_error()));
            }
            let logs_root = run.journal.file("logs");
            let normalized = pre_review::named_loop_receipt(row, || {
                for directory in [logs_root.as_path(), logs, child_logs.as_path()] {
                    ordinary_path(directory, true)?;
                }
                if logs.canonicalize()?.parent() != Some(logs_root.canonicalize()?.as_path())
                    || child_logs.canonicalize()?.parent() != Some(logs.canonicalize()?.as_path())
                {
                    return Err(std::io::Error::other("invalid log directory"));
                }
                ordinary_path(&path, false)?;
                if path.canonicalize()?.parent() != Some(child_logs.canonicalize()?.as_path()) {
                    return Err(std::io::Error::other("invalid log location"));
                }
                Ok(std::io::BufReader::new(std::fs::File::open(&path)?))
            });
            evidence.push(run.infra(step, normalized)?);
        }
        let saved = run.journal.append(json!({ "kind": "named loop receipt", "step": child, "parentStep": step, "round": round, "attempt": attempt, "tree": tree, "planDigest": plan_digest, "rawDigest": sha256_hex(json!(raw).to_string()), "evidence": evidence }));
        run.infra(step, saved)?;
        cut(&format!("named loop receipt {child}"));
        let checked = saved_receipt(run, step, selected, attempt);
        run.infra(step, checked)?.ok_or(Halt)?
    };
    let status = if checks::passed(&evidence) {
        "passed"
    } else {
        "failed"
    };
    result["evidence"]
        .as_array_mut()
        .expect("evidence array")
        .extend(evidence);
    result["ok"] = json!(checks::passed(
        result["evidence"].as_array().expect("evidence array")
    ));
    result["namedLoop"] = json!({ "status": status, "plannedChecks": legacy_count + selected.checks.len(), "step": child, "attempt": attempt, "planDigest": plan_digest });
    Ok(())
}

pub(in crate::code_package) fn validate_completed(
    run: &Run,
    step: &str,
    selected: &NamedLoopSelection,
    legacy_count: usize,
    result: &Value,
) -> Result<()> {
    let invalid = || GatewayError("The completed checks lack matching named loop receipts.".into());
    let attempt = run.attempt(step);
    let child = format!("{step} named loop");
    let plan_digest = sha256_hex(selected.event.to_string());
    let named = &result["namedLoop"];
    let done: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "done" && event["step"] == step && event["attempt"] == attempt
        })
        .collect();
    if done.len() != 1
        || done[0]["round"] != selected.event["round"]
        || done[0]["result"] != *result
        || done[0]["seq"].as_u64().is_none_or(|seq| seq == 0)
    {
        return Err(invalid());
    }
    if named["step"] != child
        || named["attempt"] != attempt
        || named["plannedChecks"] != legacy_count + selected.checks.len()
        || named["planDigest"] != plan_digest
        || result["tree"] != selected.event["tree"]
    {
        return Err(invalid());
    }
    let plans: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|event| event["kind"] == "integration plan" && event["step"] == step)
        .collect();
    if plans.len() != 1
        || plans[0]["plan"] != result["integration"]["plan"]
        || plans[0]["digest"] != sha256_hex(plans[0]["plan"].to_string())
        || selected.event["integrationDigest"] != plans[0]["digest"]
    {
        return Err(invalid());
    }
    let evidence = result["evidence"].as_array().ok_or_else(invalid)?;
    let saved = saved_receipt(run, step, selected, attempt).map_err(|_| invalid())?;
    let integration: Vec<_> = evidence
        .iter()
        .filter(|row| row["source"] == verify::levels::INTEGRATION_SOURCE)
        .cloned()
        .collect();
    let commands = run
        .levels
        .as_ref()
        .ok_or_else(invalid)?
        .replay_round_integration(
            selected.event["tree"].as_str().ok_or_else(invalid)?,
            &result["integration"]["plan"],
            run.args.wave,
        )
        .map_err(|_| invalid())?;
    let status = super::integration_status(
        &result["integration"]["plan"],
        run.args.wave,
        commands.len(),
        &integration,
    );
    if result["integration"]["status"] != status
        || result["integration"]["evidence"] != json!(integration)
    {
        return Err(invalid());
    }
    if named["status"] == "not_run" {
        if saved.is_some()
            || checks::passed(evidence)
            || !legacy_matches(run, step, selected, attempt, evidence).map_err(|_| invalid())?
            || run.journal.events().iter().any(|event| {
                event["step"] == child
                    && event["attempt"] == attempt
                    && matches!(
                        event["kind"].as_str(),
                        Some("intent" | "check started" | "check ended")
                    )
            })
        {
            return Err(invalid());
        }
    } else {
        let saved = saved.ok_or_else(invalid)?;
        if evidence.len() != legacy_count + saved.len()
            || !checks::passed(&evidence[..legacy_count])
            || !legacy_matches(run, step, selected, attempt, &evidence[..legacy_count])
                .map_err(|_| invalid())?
            || evidence[legacy_count..] != saved
            || named["status"]
                != if checks::passed(&saved) {
                    "passed"
                } else {
                    "failed"
                }
        {
            return Err(invalid());
        }
    }
    if result["ok"].as_bool() != Some(checks::passed(evidence)) {
        return Err(invalid());
    }
    Ok(())
}

pub(super) fn extend_places(
    run: &Run,
    result: &Value,
    alias: &'static str,
    places: &mut Vec<(String, &'static str)>,
) -> Result<()> {
    let named = &result["namedLoop"];
    if !matches!(named["status"].as_str(), Some("passed" | "failed")) {
        return Ok(());
    }
    let step = named["step"].as_str().ok_or_else(receipt_error)?;
    let attempt = named["attempt"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(receipt_error)?;
    let tree = result["tree"].as_str().ok_or_else(receipt_error)?;
    let [parent, cache] =
        run.check_paths
            .recorded_check_paths(&run.journal, step, attempt, tree)?;
    places.splice(
        0..0,
        [
            (parent.join("checkout").display().to_string(), alias),
            (parent.display().to_string(), "<check-workspace>"),
            (cache.display().to_string(), "<cache>"),
        ],
    );
    Ok(())
}

#[cfg(test)]
mod wave_tests {
    use super::*;
    use std::fs;
    use verify::levels::Policy;

    const PACKAGE: &str = "cargo test --offline -p other --lib";
    const DEPENDENT: &str = "cargo test --offline -p consumer --lib";
    const NAMED: &str = "echo smoke";

    fn wave_run(root: &Path) -> Run {
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q", "--template="]).unwrap();
        fs::write(
            repo.join("Cargo.toml"),
            "[workspace]\nmembers = ['base', 'consumer', 'other']\nresolver = '2'\n",
        )
        .unwrap();
        let mut lock = String::from("version = 3\n");
        for name in ["base", "consumer", "other"] {
            let dir = repo.join(name);
            fs::create_dir_all(dir.join("src")).unwrap();
            fs::write(dir.join("src/lib.rs"), "#[test] fn smoke() {}\n").unwrap();
            let mut manifest =
                format!("[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2021'\n");
            lock.push_str(&format!(
                "\n[[package]]\nname = '{name}'\nversion = '0.1.0'\n"
            ));
            if name == "consumer" {
                manifest.push_str("[dev-dependencies]\nbase = { path = '../base' }\n");
                lock.push_str("dependencies = ['base']\n");
            }
            fs::write(dir.join("Cargo.toml"), manifest).unwrap();
        }
        fs::write(repo.join("Cargo.lock"), lock).unwrap();
        git.run(&["add", "-f", "."]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "workspace",
        ])
        .unwrap();
        let base = git.rev("HEAD").unwrap();
        let cfg = Config {
            root: Some(root.to_owned()),
            jobs_dir: Some(root.join("jobs")),
            home: root.join("home"),
            roles_dir: root.join("roles"),
            codex_bin: root.join("unused"),
            accounts: Vec::new(),
            max_parallel_jobs: 1,
            standalone: true,
        };
        let args = args::parse(&json!({"label":"wave","repo":repo,"brief":"brief.md",
            "files":["base/src/lib.rs"],"wave":true,"checks":[PACKAGE]}))
        .unwrap();
        let saved = json!({"base": base, "seed": base});
        let journal = Journal::create(&cfg.home, "wave", &saved).unwrap();
        let scrubber = Scrubber::new(&cfg).unwrap();
        let mut run = Run::new(
            "wave".into(),
            args,
            cfg,
            git,
            journal,
            &saved,
            String::new(),
            None,
            scrubber,
        )
        .unwrap();
        let policy = json!({
            "version": 1, "packageSelection": true, "package": [PACKAGE],
            "integration": {"areas": [
                {"paths":["base/"],"cargo":["base"],"e2e":[],"commands":["cargo test --offline -p other", "echo deferred"]},
                {"paths":["consumer/"],"cargo":["consumer"],"e2e":[],"commands":[DEPENDENT]}
            ], "fallback":{"cargo":[],"e2e":["smoke"],"commands":["echo fallback"]}},
            "release":{"run":"ci"},
            "namedChecks":{"templates":{"say":"echo {target}"},"checks":{
                "smoke":{"template":"say","target":"smoke","uses":["loop"],"timeoutSec":30}
            }},
            "pathChecks":[{"paths":["base/", "README.md"],"loop":["smoke"]}]
        });
        run.levels = Some(
            Policy::parse(&base, &base, "fixture".into(), &policy)
                .unwrap()
                .0,
        );
        fs::write(repo.join("base/src/lib.rs"), "pub fn changed() {}\n").unwrap();
        run
    }

    fn completed_round(run: &mut Run, step: &str, round: u32) -> Value {
        use crate::code_package::review_repair_checks::CheckTarget;
        let execute = |run: &mut Run| {
            run.run_checks_inner(step, round, CheckTarget::Ordinary { retry: None })
                .unwrap_or_else(|_| panic!("check round stopped: {:?}", run.out))
        };
        let result = execute(run);
        let count = run.journal.events().len();
        assert_eq!(execute(run), result);
        assert_eq!(run.journal.events().len(), count);
        result
    }

    #[test]
    fn normal_wave_runs_dependent_before_named_and_replays_the_pinned_rules() {
        let root = checks::temp_dir("integration", "named-wave").unwrap();
        let mut run = wave_run(&root);
        let result = completed_round(&mut run, "checks 1", 1);
        let integration = &result["integration"];
        assert_eq!(
            integration["plan"]["affectedPackages"]["packages"],
            json!(["base", "consumer"])
        );
        assert_eq!(integration["status"], "passed");
        assert_eq!(result["namedLoop"]["status"], "passed");
        assert_eq!(result["namedLoop"]["plannedChecks"], 2);
        assert_eq!(result["evidence"][0]["command"], DEPENDENT);
        assert_eq!(result["evidence"][1]["command"], NAMED);
        assert_eq!(result["evidence"].as_array().unwrap().len(), 2);

        // An older pin listed a Cargo test even though its wave deferred integration.
        let tree = result["tree"].as_str().unwrap();
        let old = run
            .levels
            .as_ref()
            .unwrap()
            .select_package(&run.git, tree)
            .unwrap();
        assert_eq!(old["commands"][0], "cargo test --offline -p other");
        run.journal
            .append(
                json!({"kind":"integration plan", "step":"checks 2", "round":2,
            "digest":sha256_hex(old.to_string()), "plan":old}),
            )
            .unwrap();
        let old = completed_round(&mut run, "checks 2", 2);
        assert_eq!(old["integration"]["status"], "deferred");
        assert_eq!(old["integration"]["evidence"], json!([]));
        assert_eq!(old["namedLoop"]["plannedChecks"], 2);
        assert_eq!(old["evidence"][0]["command"], PACKAGE);
        assert_eq!(old["evidence"][1]["command"], NAMED);

        // With only documentation changed, the only remaining command is named.
        run.claimed = vec!["README.md".into()];
        fs::write(run.git.root.join("README.md"), "Fixture\n").unwrap();
        let only_named = completed_round(&mut run, "checks 3", 3);
        assert_eq!(only_named["namedLoop"]["plannedChecks"], 1);
        assert_eq!(only_named["evidence"][0]["command"], NAMED);

        run.claimed = vec!["guide.md".into()];
        fs::write(run.git.root.join("guide.md"), "Guide\n").unwrap();
        let empty = completed_round(&mut run, "checks 4", 4);
        assert_eq!(empty["ok"], true);
        assert_eq!(empty["evidence"], json!([]));
        assert_eq!(empty["skipped"][0]["command"], PACKAGE);
        assert_eq!(empty["skipped"][0]["status"], "skipped");
        drop(run);
        checks::remove(&root);
    }
}
