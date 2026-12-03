use super::*;

pub struct ExactRequest<'a> {
    pub key: &'a str,
    pub pin_seq: u64,
    pub digest: &'a str,
    pub body: &'a Value,
}

pub fn budget_exhausted(journal: &Journal, budget: Option<Budget>) -> bool {
    budget.is_some_and(|budget| budget.exhausted(journal))
}

pub fn submit_exact(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    request: ExactRequest<'_>,
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    submit_exact_with(journal, cfg, call, request, validate, |exec, key, body| {
        exec.submit(key, body)
    })
}

fn submit_exact_with(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    request: ExactRequest<'_>,
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
    submit: impl Fn(&dyn Executor, &str, &Value) -> Result<bool>,
) -> std::result::Result<Value, CallError> {
    run_call_with_submit(
        journal,
        cfg,
        call,
        CallOptions {
            exact: Some(request),
            no_resubmission: true,
            ..Default::default()
        },
        |value| validate(value),
        submit,
    )
    .map(Step::completed)
}

pub(super) fn run_call(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    options: CallOptions<'_>,
    validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
) -> std::result::Result<Step, CallError> {
    run_call_with_submit(journal, cfg, call, options, validate, |exec, key, body| {
        exec.submit(key, body)
    })
}

fn run_call_with_submit(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    options: CallOptions<'_>,
    validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
    submit: impl Fn(&dyn Executor, &str, &Value) -> Result<bool>,
) -> std::result::Result<Step, CallError> {
    let CallOptions {
        decision,
        budget,
        browser,
        owner_private_places,
        local,
        scrub,
        no_resubmission,
        private_writer_result,
        package_scrubber,
        exact,
    } = options;
    let Call {
        id,
        step,
        round,
        role,
        pick,
        schema,
        prompt,
        writer_workspace,
    } = call;
    let attempt = journal.attempt(step);
    if let Some(request) = &exact {
        let valid_pin = journal.events().last().is_some_and(|row| {
            row["seq"].as_u64() == Some(request.pin_seq)
                && request.pin_seq > 0
                && row["kind"]
                    .as_str()
                    .is_some_and(|kind| kind == "pin" || kind.ends_with(" pin"))
                && row["step"] == step
                && row["round"].as_u64() == Some(u64::from(round))
                && row["attempt"].as_u64() == Some(1)
        });
        let clean = !journal.events().iter().any(|row| {
            row["step"] == step
                && row["attempt"].as_u64() == Some(1)
                && matches!(
                    row["kind"].as_str(),
                    Some("intent" | "done" | "safety blocked")
                )
        });
        if attempt != 1
            || !matches!(role, REVIEWER_GATEWAY_ROLE | "reviewer" | "repairConfirmer")
            || writer_workspace.is_some()
            || !prompt.is_empty()
            || decision.is_some()
            || budget.is_some()
            || browser.is_some()
            || !owner_private_places.is_empty()
            || local.is_some()
            || scrub.is_some()
            || private_writer_result
            || !no_resubmission
            || request.key != base_key(id, step, 1)
            || !is_key(request.key)
            || !request.body.is_object()
            || request.body["prompt"]
                .as_str()
                .is_none_or(|p| p.trim().is_empty() || p.len() > LIMIT_PROMPT)
            || sha256_hex(request.body.to_string()) != request.digest
            || !valid_pin
            || !clean
        {
            return Err(CallError::Stop {
                at: format!("exact request at {step}"),
                reason: "The exact gateway request is not a fresh pinned request.".into(),
            });
        }
    }
    if let Some(done) = journal.last("done", step, attempt) {
        let result = &done["result"];
        if private_writer_result && result["writerReceipt"].is_object() {
            let receipt = &result["writerReceipt"];
            let restored = receipt["file"]
                .as_str()
                .filter(|file| file.starts_with("writer-results/") && !file.contains(".."))
                .and_then(|file| journal.read_value(file))
                .filter(|value| receipt["sha256"] == sha256_hex(value.to_string()))
                .ok_or_else(|| CallError::Stop {
                    at: format!("unknown outcome at {step}"),
                    reason: "The saved writer result is missing or does not match its receipt."
                        .into(),
                })?;
            return Ok(Step::Done(restored));
        }
        return Ok(Step::Done(result.clone()));
    }
    let stop = |at: &str, reason| CallError::Stop {
        at: format!("{at} at {step}"),
        reason,
    };
    let unknown = |reason: String| {
        stop(
            "unknown outcome",
            format!("{reason}. An explicit rerun starts a new attempt and may spend again."),
        )
    };
    if journal.last("safety blocked", step, attempt).is_some() {
        return Err(stop("provider safety", SAFETY_MESSAGE.into()));
    }
    let agent_writer = writer_workspace.is_some() && role == agent::ROLE;
    let package_writer = agent_writer || role == WRITER_GATEWAY_ROLE;
    let browser = browser.filter(|pin| agent_writer && !pin.is_null());
    let check_browser = || -> std::result::Result<(), CallError> {
        if let Some(pin) = browser {
            let variable = pin["variable"].as_str().unwrap_or("");
            let path = pin["configuredPath"]
                .as_str()
                .or_else(|| pin["path"].as_str())
                .unwrap_or("");
            let current = pin_browser(variable, Path::new(path))
                .map_err(|e| stop("browser prerequisite", e))?;
            if current["path"] != pin["path"] || current["sha256"] != pin["sha256"] {
                return Err(stop(
                    "browser prerequisite",
                    "The pinned browser executable changed; restore it before resuming.".into(),
                ));
            }
        }
        Ok(())
    };
    let infra = |error: GatewayError| stop("infrastructure", error.0);
    let guard_error = |error: GatewayError| stop("writer build guard prerequisite", error.0);
    let reserve = |journal: &Journal| {
        if budget.is_some_and(|budget| budget.exhausted(journal)) {
            return Err(stop(
                "budget",
                "The package budget for new model calls is exhausted.".into(),
            ));
        }
        Ok(())
    };
    let exec: Box<dyn executor::Executor> = if decision.is_some() || local.is_some() {
        Box::new(executor::local::LocalGateway::new(cfg.clone()))
    } else if let Some(root) = writer_workspace {
        let mut cfg = cfg.clone();
        cfg.root = Some(root.to_path_buf());
        cfg.jobs_dir = Some(root.join(".agent-tmp/gateway"));
        Box::new(executor::local::LocalGateway::new(cfg))
    } else {
        executor::for_pick(cfg, pick).map_err(|reason| stop("infrastructure", reason))?
    };
    let base = base_key(id, step, attempt);
    let intents = journal.all("intent", step, attempt);
    let repair_review = role == "reviewer"
        && (exact.as_ref().is_some_and(|request| {
            journal.events().iter().any(|row| {
                row["kind"] == "rr review pin"
                    && row["step"] == step
                    && row["seq"].as_u64() == Some(request.pin_seq)
            })
        }) || intents.last().is_some_and(|intent| {
            intent["pinSeq"].as_u64().is_some_and(|seq| {
                journal.events().iter().any(|row| {
                    row["kind"] == "rr review pin"
                        && row["step"] == step
                        && row["seq"].as_u64() == Some(seq)
                })
            })
        }));
    if let Some(LocalMode::Drain(expected) | LocalMode::Retry(expected)) = local {
        if intents.last().and_then(|row| row["key"].as_str()) != Some(expected) {
            return Err(unknown(
                "the active intent does not match the scheduled job".into(),
            ));
        }
    }
    let mut retries = intents.len().saturating_sub(1) as u32;
    let file = format!("requests/{}.json", slug(&base));
    let (mut key, stored, guard, mut fresh) = if let Some(request) = &exact {
        let mut stored = request.body.clone();
        let mut prompt = stored["prompt"].as_str().unwrap_or_default().to_string();
        project_level_prompt(journal, cfg, role, &mut prompt)?;
        if prompt.len() > LIMIT_PROMPT {
            return Err(CallError::Context {
                bytes: prompt.len(),
            });
        }
        stored["prompt"] = json!(prompt);
        journal.write_value(&file, &stored).map_err(infra)?;
        journal
            .append(json!({
                "kind": "intent", "step": step, "round": round, "attempt": attempt,
                "effect": "gateway job", "digest": sha256_hex(stored.to_string()), "key": request.key,
                "request": file, "role": role, "model": pick.model, "effort": pick.effort,
                "executor": exec.name(), "pinSeq": request.pin_seq,
            }))
            .map_err(infra)?;
        (request.key.to_string(), stored, Value::Null, true)
    } else if let Some(last) = intents.last() {
        let Some(key) = last["key"].as_str().filter(|key| is_key(key)) else {
            return Err(unknown(
                "the intent has no valid gateway key, so lookup could not start".into(),
            ));
        };
        let stored = last["request"]
            .as_str()
            .filter(|name| {
                name.strip_prefix("requests/")
                    .and_then(|leaf| leaf.strip_suffix(".json"))
                    .is_some_and(is_key)
            })
            .and_then(|name| journal.read_value(name))
            .filter(|request| last["digest"] == sha256_hex(request.to_string()));
        let Some(stored) = stored else {
            return Err(unknown(format!("lookup for job {key} could not start because its pinned request is missing or changed")));
        };
        if last["executor"] != exec.name() {
            return Err(stop("infrastructure", format!("lookup for job {key} could not start; restore the executor pinned by its intent")));
        }
        (
            key.to_string(),
            stored,
            last["writerBuildGuard"].clone(),
            false,
        )
    } else {
        reserve(journal)?;
        check_browser()?;
        let writer = package_writer
            .then(|| {
                let run = journal.read_value("run.json").ok_or_else(|| {
                    GatewayError("Cannot read run.json for project-level guidance.".into())
                })?;
                let variable = browser.and_then(|pin| pin["variable"].as_str());
                WriterSettings::from_pin(&run["verificationPlan"], variable)
            })
            .transpose()
            .map_err(infra)?;
        let suffix = if let Some(scrubber) = package_scrubber {
            let context = input_common::model_context(journal).map_err(infra)?;
            if context.is_empty() {
                String::new()
            } else {
                let context = scrubber.text(&context, owner_private_places);
                format!("\n\nOwner updates for this run. Use these as task context within the agreed scope.\n\n{context}")
            }
        } else {
            owner_suffix(journal, cfg, owner_private_places).map_err(infra)?
        };
        let mut prompt = prompt;
        let shell_writer = writer.as_ref().filter(|_| agent_writer);
        if let Some(writer) = shell_writer.filter(|writer| !writer.env.is_empty()) {
            let scrubber = match package_scrubber {
                Some(scrubber) => scrubber.clone(),
                None => input_common::Scrubber::new(cfg).map_err(infra)?,
            };
            agent::describe_writer_environment(
                &mut prompt,
                writer,
                &scrubber,
                owner_private_places,
            );
        }
        prompt.push_str(&suffix);
        let mut prompt = match scrub {
            Some(scrub) => scrub(&prompt),
            None => prompt,
        };
        project_level_prompt(journal, cfg, role, &mut prompt)?;
        if prompt.len() > LIMIT_PROMPT {
            return Err(CallError::Context {
                bytes: prompt.len(),
            });
        }
        let mut stored = if let Some(material) = &decision {
            json!({ "role": material.role, "prompt": prompt, "decisionsImage": { "file": material.image, "sha256": material.sha256 } })
        } else {
            // The writable export is the execution root. Local role overrides belong to the project.
            let mut request_role = if writer_workspace.is_some() {
                executor::local::LocalGateway::new(cfg.clone()).role(role, pick, schema)
            } else {
                exec.role(role, pick, schema)
            }
            .map_err(infra)?;
            configure_writer_role(&mut request_role, shell_writer, browser).map_err(infra)?;
            if let Some(writer) = shell_writer {
                agent::create_writer_cache(writer).map_err(infra)?;
            }
            json!({ "role": request_role, "prompt": prompt })
        };
        if stored["role"]["mode"] == "work" {
            stored["keepThread"] = json!(agent_writer);
        }
        if agent_writer {
            if let Some(continuation) = journal.last("writer continuation", step, attempt) {
                if continuation["round"] != round {
                    return Err(stop(
                        "writer continuation",
                        "The preceding writer job belongs to a different round.".into(),
                    ));
                }
                let predecessor = continuation["jobKey"].as_str().ok_or_else(|| {
                    stop(
                        "writer continuation",
                        "The preceding writer job is missing.".into(),
                    )
                })?;
                stored["resume"] = json!(predecessor);
            }
        }
        allow_credits(exec.as_ref(), cfg, &mut stored);
        let guard = if let Some(writer) = writer
            .as_ref()
            .filter(|writer| !writer.blocked_tools.is_empty())
        {
            if let Some(reason) = writer_guard::rule_only_reason(
                exec.name(),
                &pick.provider,
                agent_writer,
                cfg!(any(unix, windows)),
            ) {
                json!({ "mode": "rule-only", "reason": reason })
            } else {
                let guard =
                    writer_guard::prepare(journal, &writer.blocked_tools).map_err(guard_error)?;
                // Check the merged role before pinning an intent. Keep the ambient PATH out of the pinned request.
                configure_writer_guard(&mut stored["role"].clone(), journal, &guard)
                    .map_err(guard_error)?;
                guard
            }
        } else {
            Value::Null
        };
        journal.write_value(&file, &stored).map_err(infra)?;
        let mut intent = json!({
            "kind": "intent", "step": step, "round": round, "attempt": attempt, "effect": "gateway job",
            "digest": sha256_hex(stored.to_string()), "key": base, "request": file,
            "role": role, "model": pick.model, "effort": pick.effort, "executor": exec.name(),
        });
        if !guard.is_null() {
            intent["writerBuildGuard"] = guard.clone();
        }
        journal.append(intent).map_err(infra)?;
        (base.clone(), stored, guard, true)
    };
    loop {
        if fresh {
            eprintln!(
                "{id}: {step} · {}/{} {} · {key}",
                pick.provider, pick.model, pick.effort
            );
            let mut submission = stored.clone();
            if guard["mode"] == "native" {
                configure_writer_guard(&mut submission["role"], journal, &guard)
                    .map_err(guard_error)?;
                eprintln!("{id}: {step} · native writer build guard active");
            } else if let Some(reason) = guard["reason"].as_str() {
                eprintln!("{id}: {step} · rule-only writer build enforcement ({reason})");
            }
            // An earlier version may have saved a prompt before the no-build rule was introduced.
            if package_writer {
                if let Some(prompt) = submission["prompt"]
                    .as_str()
                    .filter(|prompt| !prompt.contains(agent::NO_BUILD_RULE))
                {
                    let prompt = prompt
                        .replace(
                            "Run relevant checks from this workspace before handing off.",
                            agent::NO_BUILD_RULE,
                        )
                        .replace(" Use the prepared dependencies for your checks.", "");
                    submission["prompt"] = json!(if prompt.contains(agent::NO_BUILD_RULE) {
                        prompt
                    } else {
                        format!("{prompt}\n\n{}", agent::NO_BUILD_RULE)
                    });
                }
            }
            let created = submit(exec.as_ref(), &key, &submission).map_err(infra)?;
            crate::boundary::cut(&format!("submit {step}"));
            journal.append(json!({ "kind": "submitted", "step": step, "attempt": attempt, "key": key, "created": created })).map_err(infra)?;
        } else if !exec.exists(&key) {
            let submitted = journal
                .events()
                .iter()
                .any(|e| e["kind"] == "submitted" && e["key"] == key);
            let receipt = if submitted {
                "submission recorded"
            } else {
                "only the intent was recorded"
            };
            return Err(unknown(format!(
                "{} lookup did not find job {key} ({receipt})",
                exec.name()
            )));
        }
        if matches!(local, Some(LocalMode::Schedule))
            || (fresh && matches!(local, Some(LocalMode::Retry(_))))
        {
            return Ok(Step::Pending(key));
        }
        let fin = exec.wait_final(&key).map_err(|error| {
            if exec.name() == "local-gateway" && error.0.starts_with(&format!("No job {key} in ")) {
                unknown(format!(
                    "the local gateway could not read a surviving receipt for job {key}"
                ))
            } else {
                stop(
                    "infrastructure",
                    format!(
                        "{} lookup for job {key} could not complete: {}",
                        exec.name(),
                        error.0
                    ),
                )
            }
        })?;
        if fin["key"] != key {
            return Err(unknown(format!(
                "{} lookup found a receipt with a different key for job {key}",
                exec.name()
            )));
        }
        if agent_writer {
            let dir = writer_workspace
                .expect("agent writer workspace")
                .join(".agent-tmp/gateway")
                .join(&key);
            remember_writer_thread(journal, cfg, step, round, attempt, &key, &fin, &dir)
                .map_err(infra)?;
            let turns = fin["turns"]
                .as_array()
                .or_else(|| fin["result"]["turns"].as_array());
            for turn in turns.into_iter().flatten() {
                if !journal.events().iter().any(|event| {
                    event["kind"] == "writer turn receipt"
                        && event["jobKey"] == key
                        && event["turn"]["turnId"] == turn["turnId"]
                }) {
                    journal
                        .append(json!({
                            "kind": "writer turn receipt", "step": step, "round": round,
                            "attempt": attempt, "jobKey": key, "turn": turn, "threadId": fin["threadId"],
                        }))
                        .map_err(infra)?;
                }
            }
            if let Some(reason) = fin["compactionRecovery"].as_str() {
                if !journal
                    .events()
                    .iter()
                    .any(|event| event["kind"] == "writer turn warning" && event["jobKey"] == key)
                {
                    journal
                        .append(json!({
                            "kind": "writer turn warning", "step": step, "round": round,
                            "attempt": attempt, "jobKey": key, "compactionRecovery": reason,
                        }))
                        .map_err(infra)?;
                }
            }
        }
        if guard["mode"] == "native" {
            crate::boundary::cut(&format!("writer guard completed {step}"));
            writer_guard::collect(journal).map_err(guard_error)?;
        }
        let status = fin["status"].as_str().unwrap_or("");
        let timed_out_writer =
            writer_workspace.is_some() && status == "timeout" && fin["turnStartedAt"].is_string();
        let credits = if exec.name() == "local-gateway"
            && pick.provider == "codex"
            && (repair_review
                || matches!(
                    role,
                    agent::ROLE | WRITER_GATEWAY_ROLE | REVIEWER_GATEWAY_ROLE
                )) {
            credit_balances(&fin)
        } else {
            None
        };
        let record_credits_without_result = |journal: &mut Journal| -> Result<()> {
            if let Some(credits) = &credits {
                if !journal
                    .events()
                    .iter()
                    .any(|event| event["kind"] == "job credits" && event["key"] == key)
                {
                    journal.append(json!({ "kind": "job credits", "step": step, "round": round, "attempt": attempt, "key": key, "credits": credits }))?;
                }
            }
            Ok(())
        };
        if status != "succeeded" && !timed_out_writer {
            record_credits_without_result(journal).map_err(infra)?;
        }
        if status == SAFETY_BLOCKED {
            record_safety_block(journal, step, attempt, &key, &pick.provider).map_err(infra)?;
            return Err(stop("provider safety", SAFETY_MESSAGE.into()));
        }
        if status == "suspect" {
            return Err(stop(
                "gateway suspect",
                format!(
                    "job {key} returned a suspect answer: {}. Reason: {}",
                    fin["result"]["text"].as_str().unwrap_or("<unavailable>"),
                    fin["suspectReason"]
                ),
            ));
        }
        if status == "limited" {
            let executor = exec.name();
            let detail = fin["error"]
                .as_str()
                .unwrap_or("The provider reported a usage limit.");
            let (detail, check) = limited_account_help(executor, detail);
            let resume = limited_resume(journal, id, step);
            return Err(stop("gateway limited", format!(
                "job {key}: {detail}\nPinned model for {role} is {} (effort {}, executor {executor}). {check} {resume}",
                pick.name(), pick.effort,
            )));
        }
        let mut data = if status == "succeeded" {
            let mut data = fin["result"]["data"].clone();
            if decision.is_some() && data.is_object() {
                data["inputTokens"] = fin["tokens"]["inputTokens"].clone();
            }
            if let Err(reason) = validate(&mut data) {
                record_credits_without_result(journal).map_err(infra)?;
                return Err(stop(
                    "invalid answer",
                    format!("the answer of job {key} does not hold: {reason}"),
                ));
            }
            data
        } else if timed_out_writer {
            json!({ "status": "more", "summary": "The writer's turn timed out. Inspect the private workspace for edits written before the timeout.", "questions": [] })
        } else if !no_resubmission && exec.died_before_turn(&fin) && retries < 2 {
            if matches!(local, Some(LocalMode::Drain(_))) {
                return Ok(Step::Retryable(key));
            }
            if let Some(scrub) = scrub {
                let prompt = stored["prompt"].as_str().ok_or_else(|| {
                    stop(
                        "privacy",
                        "The saved request has no prompt to check before retry.".into(),
                    )
                })?;
                if scrub(prompt) != prompt.lines().collect::<Vec<_>>().join("\n") {
                    return Err(stop("privacy", "The saved request is covered by a newer privacy rule. Start a fresh round for a new request.".into()));
                }
            }
            reserve(journal)?;
            check_browser()?;
            retries += 1;
            key = format!("{base}-r{}", retries + 1);
            let mut intent = json!({
                "kind": "intent", "step": step, "round": round, "attempt": attempt, "effect": "gateway job",
                "digest": sha256_hex(stored.to_string()), "key": key, "request": file,
                "role": role, "model": pick.model, "effort": pick.effort,
                "after": summary(&fin), "executor": exec.name(),
            });
            if !guard.is_null() {
                intent["writerBuildGuard"] = guard.clone();
            }
            journal.append(intent).map_err(infra)?;
            fresh = true;
            continue;
        } else {
            if status == "unknown" {
                return Err(unknown(format!(
                    "{} found job {key} with an unknown final outcome",
                    exec.name()
                )));
            }
            return Err(stop(
                &format!("gateway {status}"),
                format!("job {key}: {}", fin["error"].as_str().unwrap_or(status)),
            ));
        };
        let writer_scrubber = if private_writer_result {
            Some(match package_scrubber {
                Some(scrubber) => scrubber.clone(),
                None => input_common::Scrubber::new(cfg).map_err(infra)?,
            })
        } else {
            None
        };
        let result = if writer_scrubber
            .as_ref()
            .is_some_and(|scrubber| writer_result_is_private(&data, scrubber))
        {
            let mut saved = data.clone();
            let scrubber = writer_scrubber.as_ref().expect("private writer scrubber");
            for field in ["summary", "questions", "unverified"] {
                if let Some(value) = saved.get_mut(field) {
                    screen_writer_metadata(value, scrubber, owner_private_places);
                }
            }
            let file = format!("writer-results/{}.json", slug(&base));
            journal.write_value(&file, &saved).map_err(infra)?;
            let visible = json!({
                "status": saved["status"], "summary": saved["summary"],
                "questions": saved["questions"],
                "writerReceipt": { "file": file, "sha256": sha256_hex(saved.to_string()) },
            });
            // Return the same screened metadata on the first call and replay.
            data = saved;
            visible
        } else {
            data.clone()
        };
        let mut done = json!({ "kind": "done", "step": step, "round": round, "attempt": attempt, "key": key, "result": result });
        if let Some(credits) = credits {
            done["credits"] = credits;
        }
        journal.append(done).map_err(infra)?;
        return Ok(Step::Done(data));
    }
}

fn project_level_prompt(
    journal: &Journal,
    cfg: &Config,
    role: &str,
    prompt: &mut String,
) -> std::result::Result<(), CallError> {
    let stop = |reason: String| CallError::Stop {
        at: "infrastructure".into(),
        reason,
    };
    let run = journal
        .read_value("run.json")
        .ok_or_else(|| stop("Cannot read run.json for project-level guidance.".into()))?;
    let Some(level) = crate::journal::read_project_level(&run).map_err(|e| stop(e.0))? else {
        return Ok(());
    };
    let stem = if role.to_ascii_lowercase().ends_with(".json") {
        Path::new(role).file_stem().and_then(|stem| stem.to_str())
    } else {
        Some(role)
    };
    let stem = stem.filter(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    let Some(dir) = zodchi_core::role::role_dirs(cfg).pop() else {
        return Ok(());
    };
    let read_paragraph = |path: &Path| -> std::result::Result<Option<String>, CallError> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => {
                return Err(stop(
                    "Project-level guidance is unavailable or invalid.".into(),
                ))
            }
        };
        Ok(level_paragraph(&text, level)
            .map_err(|e| stop(e.0))?
            .map(str::to_string))
    };
    let role_paragraph = match stem {
        Some(stem) => read_paragraph(&dir.join(format!("{stem}.levels.md")))?,
        None => None,
    };
    let paragraph = match role_paragraph {
        Some(paragraph) => Some(paragraph),
        None => read_paragraph(&dir.join("default.levels.md"))?,
    };
    if let Some(paragraph) = paragraph {
        prompt.push_str(&format!(
            "\n\n<zodchi-project-level>\nProject level: {}\n{}\n</zodchi-project-level>",
            level.as_str(),
            paragraph
        ));
    }
    Ok(())
}

fn level_paragraph(
    text: &str,
    level: crate::journal::ProjectLevel,
) -> std::result::Result<Option<&str>, GatewayError> {
    let invalid = || GatewayError("Project-level guidance is unavailable or invalid.".into());
    let mut seen = std::collections::HashSet::new();
    let mut current = None;
    let mut selected = None;
    let mut has_line = false;
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if let Some(name) = line.strip_prefix("## ") {
            let section = crate::journal::ProjectLevel::from_name(name).ok_or_else(invalid)?;
            if !seen.insert(name) {
                return Err(invalid());
            }
            current = Some(section);
            has_line = false;
        } else {
            let section = current.ok_or_else(invalid)?;
            if has_line || line.starts_with('#') {
                return Err(invalid());
            }
            has_line = true;
            if section == level {
                selected = Some(line);
            }
        }
    }
    Ok(selected)
}

#[cfg(test)]
#[path = "gateway_project_level_tests.rs"]
mod project_level_tests;

#[cfg(test)]
#[path = "gateway_project_level_default_tests.rs"]
mod project_level_default_tests;

#[cfg(test)]
#[path = "gateway_exact_tests.rs"]
mod tests;
