use super::check_loop::timeout_retry::CHECK_TIMEOUT;
#[cfg(test)]
pub(in crate::code_package) use super::review_rounds::review_repair_round_policy::rr_owner_effect;
use super::*;

pub(super) fn owner_scrubber(config: &Config, run: &Value) -> Result<Scrubber> {
    Scrubber::for_owner_input(config, run)
}

pub fn credits(
    run: &Value,
    events: &[Value],
    result: &mut Value,
    max_chars: usize,
    max_bytes: usize,
) {
    let gap_context = super::review_rounds::recorded_gap_context(events);
    if !gap_context.is_empty() {
        result["reviewGapContext"] = json!(gap_context);
    }
    if let Some(credits) = gateway::credits_report(events, None) {
        result["credits"] = credits;
    }
    let receipts: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "writer turn receipt")
        .cloned()
        .collect();
    if !receipts.is_empty() {
        result["writerTurns"] = json!(receipts);
    }
    let warnings: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "writer turn warning")
        .cloned()
        .collect();
    if !warnings.is_empty() {
        result["writerTurnWarnings"] = json!(warnings);
    }
    if events
        .iter()
        .any(|event| event["kind"] == "findings ledger")
    {
        result["findings"] = json!(findings_ledger(events));
    }
    if result["status"] == "waiting" {
        if let Some(waiting) = journal::last_state_event(events) {
            let id = result["runId"]
                .as_str()
                .expect("status has a run ID")
                .to_owned();
            if waiting["reason"] == CHECK_FIX_LIMIT && waiting["fixesGranted"].is_null() {
                let wait_index = events
                    .iter()
                    .position(|event| std::ptr::eq(event, waiting))
                    .unwrap_or(events.len());
                if let Some(done) = events[..wait_index].iter().rev().find(|event| {
                    event["kind"] == "done"
                        && event["step"] == waiting["step"]
                        && waiting["attempt"]
                            .as_u64()
                            .is_none_or(|attempt| event["attempt"].as_u64().unwrap_or(1) == attempt)
                }) {
                    let evidence = done["result"]["evidence"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    let failures: Vec<_> = evidence
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| e["exitCode"] != 0)
                        .map(|(i, e)| {
                            format!(
                                "{} exit {}",
                                checks::name(&evidence, i),
                                if e["exitCode"].is_null() {
                                    "none".into()
                                } else {
                                    e["exitCode"].to_string()
                                }
                            )
                        })
                        .collect();
                    let used = waiting["fixesUsed"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(u64::from(u32::MAX)) as u32;
                    let instruction = match check_fix_decision(used, used, 0, false, waiting["expertUsed"] == true, None).0 {
                        CheckFixAction::WaitForFix { max: 1 } => "Reply fix 1 for an additional fix, optionally followed by direction: <one sentence>, or close the run.".to_string(),
                        CheckFixAction::WaitForFix { max } => format!("Reply fix 1 to fix {max} for additional fixes, optionally followed by direction: <one sentence>, or close the run."),
                        CheckFixAction::WaitForExpert => {
                            let proposal = Config::new(run["repo"].as_str().map(Path::new)).map_err(|error| error.0)
                                .and_then(|config| expert_pick(&config, run, None));
                            let note = match proposal {
                                Ok(pick) => format!("Proposed expert: hardWriter {} {} {}.", pick.provider, pick.model, pick.effort),
                                Err(why) => format!("No proposed hardWriter model is available: {why}. Specify model in the answer."),
                            };
                            format!("{note} Reply expert for one expert fix, optionally followed by model: <provider model effort> and direction: <one sentence>, or close the run.")
                        },
                        _ => "The expert fix also failed. Close or redefine the package.".to_string(),
                    };
                    result["question"] = json!(format!(
                        "Checks are still failing after {used} {}: {}. {instruction}",
                        if used == 1 { "fix" } else { "fixes" },
                        failures.join("; ")
                    ));
                }
            }
            if let Some(form) = answer_form(&id, run, waiting, max_chars, max_bytes) {
                result["answerForm"] = form;
            }
        }
    }
}

pub(super) fn resume_command(id: &str) -> String {
    format!("zodchi flow {WORKFLOW} --resume {id} --detach")
}

pub fn choice_form(id: &str, run: &Value, waiting: &Value) -> Option<AnswerForm> {
    if super::run_loop::post_expert::bound_wait(run, waiting) {
        let mut unbound = waiting.clone();
        unbound.as_object_mut()?.remove("postExpert");
        let mut form = choice_form(id, run, &unbound)?;
        form.choices.extend([
            Choice {
                name: "preserve".into(),
                description: "Preserve the reviewed candidate and workspace".into(),
                argument: None,
                fields: vec![],
            },
            Choice {
                name: "correct".into(),
                description: "Preserve and prepare a correction draft".into(),
                argument: None,
                fields: ["label", "brief", "path"]
                    .into_iter()
                    .map(|name| Field {
                        name: name.into(),
                        description: name.into(),
                        kind: FieldType::Text,
                        required: true,
                        repeated: name == "path",
                    })
                    .collect(),
            },
        ]);
        return Some(form);
    }
    if waiting["reason"] == CHECK_TIMEOUT {
        return Some(AnswerForm {
            choices: vec![Choice {
                name: "retry".into(),
                description: "Retry the timed-out checks".into(),
                argument: None,
                fields: vec![],
            }],
            command: vec![
                "zodchi".into(),
                "flow".into(),
                "reply".into(),
                id.into(),
                "--file".into(),
                "<answer.txt>".into(),
            ],
            flags: vec![],
            close_command: Some(vec![
                "zodchi".into(),
                "flow".into(),
                "close".into(),
                id.into(),
                "--reason".into(),
                "<text>".into(),
            ]),
        });
    }
    if let Some(form) = super::launch::starting_check::choice(id, waiting) {
        return Some(form);
    }
    if waiting["reason"] == CHECK_FIX_LIMIT {
        let action = check_fix_snapshot(run, waiting, None).0;
        let mut choices = check_fix_choices(action);
        for choice in &mut choices {
            choice
                .description
                .push_str("; optional explanation lines may follow");
        }
        return Some(AnswerForm {
            choices,
            command: vec![
                "zodchi".into(),
                "flow".into(),
                "reply".into(),
                id.into(),
                "--file".into(),
                "<answer.txt>".into(),
            ],
            flags: vec![],
            close_command: Some(vec![
                "zodchi".into(),
                "flow".into(),
                "close".into(),
                id.into(),
                "--reason".into(),
                "<text>".into(),
            ]),
        });
    }
    if waiting["reason"] == PRIVACY_GATE {
        return Some(AnswerForm {
            choices: ["allow", "revise"]
                .into_iter()
                .map(|name| Choice {
                    name: name.into(),
                    description: if name == "allow" {
                        "Allow the named exact lines for this candidate and run".into()
                    } else {
                        "Ask the writer to revise the named locations".into()
                    },
                    argument: None,
                    fields: vec![Field {
                        name: "line".into(),
                        description: if name == "allow" {
                            "file:line:digest"
                        } else {
                            "file:line"
                        }
                        .into(),
                        kind: FieldType::Text,
                        required: true,
                        repeated: true,
                    }],
                })
                .collect(),
            command: vec![
                "zodchi".into(),
                "flow".into(),
                "reply".into(),
                id.into(),
                "--file".into(),
                "<answer.txt>".into(),
            ],
            flags: vec![],
            close_command: Some(vec![
                "zodchi".into(),
                "flow".into(),
                "close".into(),
                id.into(),
                "--reason".into(),
                "<text>".into(),
            ]),
        });
    }
    let options: Vec<&str> = if waiting["reason"] == WRITER_LIMIT {
        vec!["continue"]
    } else {
        word_reply_options(run, waiting)?
    };
    let direction = matches!(
        waiting["reason"].as_str(),
        Some(WRITER_LIMIT | WRITER_NO_PROGRESS)
    );
    Some(AnswerForm {
        choices: options
            .into_iter()
            .map(|name| Choice {
                name: name.into(),
                description: format!("Choose {name}"),
                argument: if waiting["reason"] == WRITER_LIMIT {
                    Some((1, 32))
                } else {
                    None
                },
                fields: if waiting["reason"] == REVIEW_ROUND_LIMIT && name == "expert" {
                    vec![
                        Field {
                            name: "model".into(),
                            description: "provider model effort".into(),
                            kind: FieldType::Text,
                            required: false,
                            repeated: false,
                        },
                        Field {
                            name: "direction".into(),
                            description: "one sentence".into(),
                            kind: FieldType::Text,
                            required: false,
                            repeated: false,
                        },
                    ]
                } else if direction {
                    vec![Field {
                        name: "direction".into(),
                        description: "one sentence".into(),
                        kind: FieldType::Text,
                        required: false,
                        repeated: false,
                    }]
                } else {
                    vec![]
                },
            })
            .collect(),
        command: vec![
            "zodchi".into(),
            "flow".into(),
            "reply".into(),
            id.into(),
            "--file".into(),
            "<answer.txt>".into(),
        ],
        flags: vec!["--allow-files <file.json> (optional scope approval)".into()],
        close_command: Some(vec![
            "zodchi".into(),
            "flow".into(),
            "close".into(),
            id.into(),
            "--reason".into(),
            "<text>".into(),
        ]),
    })
}

pub(super) fn answer_form(
    id: &str,
    run: &Value,
    waiting: &Value,
    max_chars: usize,
    max_bytes: usize,
) -> Option<Value> {
    if let Some(form) =
        super::review_repair_replies::rr_answer_form(id, waiting, max_chars, max_bytes)
    {
        return Some(form);
    }
    if is_apply_refusal(waiting) {
        return Some(json!({
            "kind": "resolve-and-resume", "command": resume_command(id),
            "instruction": waiting["next"].as_str().unwrap_or("Resolve the patch refusal before resuming, or close the run."),
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"],
        }));
    }
    let text_command = format!("zodchi flow reply {id} --file <answer.txt>");
    if waiting["reason"] == REVIEW_GAPS {
        let gaps = waiting["gaps"].as_array()?;
        return Some(json!({
            "kind": "review-gaps", "command": text_command,
            "gapIds": gap_ids(gaps).collect::<Vec<_>>(), "options": GapOption::ALL.map(GapOption::label),
            "template": format!("For every gap, write <gap id>: <option>, followed by optional explanation lines. Options: {}.\n{}\nAnswer file: at most {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings.", GapOption::ALL.map(GapOption::label).join(", "), gap_template(gaps)),
            "flags": ["--allow-files <file.json> (optional scope approval)", "--context <path> (repeat for exact repository-relative paths from the checked candidate when choosing attach context or verification)"],
            "maxChars": max_chars, "maxBytes": max_bytes,
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"],
        }));
    }
    if waiting["scope"].is_array() {
        let mut form = json!({
            "kind": "allow-files", "command": format!("zodchi flow reply {id} --allow-files <file.json>"),
            "options": ["--allow-files", "--file"], "paths": waiting["scope"],
            "template": scope_template(&waiting["scope"]), "textCommand": text_command,
            "instruction": format!("The --allow-files argument names a JSON file containing exactly the listed distinct relative paths (at most {SCOPE_MAX_BYTES} bytes). An answer supplied with --file does not approve those paths. The answer file is limited to {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings."),
            "maxChars": max_chars, "maxBytes": max_bytes,
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"],
        });
        if waiting["reason"] == "protected change" {
            form["textTemplate"] = json!("drop");
            form["instruction"] = json!(format!(
                "Choose either --allow-files with a JSON file containing exactly the listed distinct relative paths (at most {SCOPE_MAX_BYTES} bytes), or --file with the single word drop to discard the protected changes. The answer file is limited to {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings."
            ));
        }
        return Some(form);
    }
    if let Some(form) = choice_form(id, run, waiting) {
        let options: Vec<_> = form
            .choices
            .iter()
            .map(|choice| choice.name.clone())
            .collect();
        let mut rendered = form.render(max_chars, max_bytes);
        rendered["options"] = json!(options);
        if waiting["reason"] == CHECK_TIMEOUT {
            rendered["resumeCommand"] = json!(resume_command(id));
        }
        if waiting["reason"] == CHECK_FIX_LIMIT && waiting["expertUsed"] == true {
            rendered["template"] =
                json!("The expert fix also failed. Close or redefine the package.");
            if let Some(object) = rendered.as_object_mut() {
                object.remove("command");
                object.remove("commandArgs");
            }
        }
        return Some(rendered);
    }
    if waiting["reason"] == "budget" {
        return Some(
            json!({ "kind": "budget", "command": format!("zodchi flow budget {id} --add-calls <n> or --add-minutes <n>"),
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"] }),
        );
    }
    waiting["question"].as_str()?;
    Some(json!({ "kind": "text", "command": text_command,
        "template": format!("Write the owner's answer in the file. At most {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings."),
        "flags": ["--allow-files <file.json> (optional scope approval)"],
        "maxChars": max_chars, "maxBytes": max_bytes,
        "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"] }))
}

pub(super) fn word_reply_options(run: &Value, waiting: &Value) -> Option<Vec<&'static str>> {
    let isolated = run["inputs"]["args"]["isolated"] == true;
    match waiting["reason"].as_str()? {
        NOT_CONVERGING if isolated => Some(vec!["accept", "continue", "close"]),
        NOT_CONVERGING => Some(vec!["continue", "close"]),
        REVIEW_ROUND_LIMIT => Some(round_limit_options(waiting["expertUsed"] == true, isolated)),
        WRITER_NO_PROGRESS => Some(WRITER_PROGRESS_REPLIES.to_vec()),
        _ => None,
    }
}

pub(super) fn reply_word(text: &str) -> String {
    text.trim().to_ascii_lowercase()
}

pub fn handle_reply(
    journal: &mut Journal,
    reply: ReplyInput<'_>,
    input: &ReplyHooks,
    record_standard_reply: impl FnOnce(&mut Journal, &str, Option<Value>) -> Result<Exit>,
) -> Result<Exit> {
    handle_reply_inner(journal, reply, input, &[], record_standard_reply)
}

impl ReplyInput<'_> {
    pub fn handle_with_context(
        self,
        journal: &mut Journal,
        input: &ReplyHooks,
        context: &[&str],
    ) -> Result<Exit> {
        handle_reply_inner(journal, self, input, context, |_, _, _| {
            fail("Reply needs --context at a review-gap wait.")
        })
    }
}

fn handle_reply_inner(
    journal: &mut Journal,
    reply: ReplyInput<'_>,
    input: &ReplyHooks,
    context: &[&str],
    record_standard_reply: impl FnOnce(&mut Journal, &str, Option<Value>) -> Result<Exit>,
) -> Result<Exit> {
    let ReplyInput {
        id, config, run, ..
    } = reply;
    let events = journal.snapshot()?;
    let last = journal::last_state_event(&events);
    let wait = last.filter(|event| event["kind"] == "waiting");
    let boundary = reply_boundary(run, &events, last);
    if last.is_some_and(|event| event["kind"] == "rerun" && event["answerType"] == CHECK_TIMEOUT) {
        return fail("This check timeout already has a retry answer.");
    }
    if last.is_some_and(|event| {
        event["kind"] == "stop"
            && events.iter().rev().any(|answer| {
                answer["kind"] == "rerun"
                    && answer["answerType"] == CHECK_TIMEOUT
                    && answer["step"] == event["step"]
            })
    }) {
        return fail("This check timeout already has a retry answer.");
    }
    if !matches!(boundary, ReplyBoundary::Legacy) {
        check_repair_reply_open(journal, id, input)?;
    }
    match boundary {
        ReplyBoundary::RepairWait(waiting) => {
            return super::review_repair_replies::rr_handle_reply(
                journal, &reply, input, context, waiting,
            );
        }
        ReplyBoundary::RepairStop => {
            return fail(format!(
                "Run {id} is stopped at a repair step and is not accepting an owner answer."
            ));
        }
        ReplyBoundary::UnsupportedRepairWait => {
            return fail(format!(
                "Run {id} is waiting at an unsupported repair boundary and is not accepting an owner answer."
            ));
        }
        ReplyBoundary::NoRepairWait => {
            return fail(format!("Run {id} has no current repair owner question."));
        }
        ReplyBoundary::Legacy | ReplyBoundary::LegacyInRepair => {}
    }
    if let Some(waiting) = wait.filter(|event| {
        event["step"] == super::launch::starting_check::STEP
            && event["reason"] == super::launch::starting_check::FAILED
    }) {
        if matches!(boundary, ReplyBoundary::Legacy) {
            check_repair_reply_open(journal, id, input)?;
        }
        return super::launch::starting_check::proceed(journal, &reply, input, context, waiting);
    }
    if let Some(waiting) = wait.filter(|event| event["reason"] == CHECK_TIMEOUT) {
        check_repair_reply_open(journal, id, input)?;
        if reply.allow_files.is_some()
            || reply.answered.is_some()
            || reply.no_new_decisions
            || !context.is_empty()
        {
            return fail("Reply needs retry in the answer file.");
        }
        let file = reply
            .file
            .ok_or_else(|| GatewayError("Reply needs retry in the answer file.".into()))?;
        let raw = (input.read_input)(file, false)?;
        if raw.len() > input.max_bytes
            || raw.chars().count() > input.max_chars
            || raw.contains('\0')
        {
            return fail("Reply needs an answer within the input limits and without NUL.");
        }
        let form = choice_form(id, run, waiting).expect("timeout choice form");
        let parsed = form
            .parse(raw.trim().as_bytes(), input.max_chars, input.max_bytes)
            .map_err(|_| GatewayError("Reply needs retry in the answer file.".into()))?;
        if parsed.choice != "retry" {
            return fail("Reply needs retry in the answer file.");
        }
        journal.load()?;
        if journal.events().iter().any(|event| {
            event["kind"] == "rerun"
                && event["answerType"] == CHECK_TIMEOUT
                && event["questionSeq"] == waiting["seq"]
        }) {
            return fail("This check timeout already has a retry answer.");
        }
        if !journal::last_state_event(journal.events()).is_some_and(|event| {
            event["kind"] == "waiting"
                && event["reason"] == CHECK_TIMEOUT
                && event["seq"] == waiting["seq"]
        }) {
            return fail("Check timeout retry evidence is inconsistent.");
        }
        let event = json!({ "kind": "rerun", "answerType": CHECK_TIMEOUT, "ownerAnswer": "retry", "explanation": parsed.explanation, "step": waiting["step"], "round": waiting["round"], "privacyCycle": waiting["privacyCycle"], "originAttempt": waiting["originAttempt"], "tree": waiting["tree"], "originDoneSeq": waiting["originDoneSeq"], "policyDigest": waiting["policyDigest"], "questionSeq": waiting["seq"] });
        let mut result = (input.record_answer)(journal, id, event, None)?;
        result.result["answeredQuestions"] = json!([1]);
        result.result["resumeCommand"] = json!(resume_command(id));
        return Ok(result);
    }
    if !context.is_empty() && reply.file.is_none() {
        return fail("Reply needs --file <answer.txt> when using --context.");
    }
    let gap_wait = wait.filter(|event| event["reason"] == REVIEW_GAPS);
    if !context.is_empty() && gap_wait.is_none() {
        return fail("Reply needs --context at a review-gap wait.");
    }
    let word_options = wait.and_then(|event| word_reply_options(run, event));
    let protected_wait = wait.filter(|event| event["reason"] == "protected change");
    if matches!(boundary, ReplyBoundary::Legacy) {
        (input.check_reply_open)(journal, id)?;
    }
    if wait.is_some_and(|waiting| super::run_loop::post_expert::bound_wait(run, waiting)) {
        let text = reply
            .file
            .map(|file| (input.read_input)(file, false))
            .transpose()?;
        let is_post_expert = text.as_deref().is_some_and(|text| {
            matches!(text.split_whitespace().next(), Some("preserve" | "correct"))
        });
        if is_post_expert {
            if reply.allow_files.is_some()
                || reply.answered.is_some()
                || reply.no_new_decisions
                || !context.is_empty()
            {
                return fail("Post-expert owner answer is invalid.");
            }
            journal.load()?;
            return super::run_loop::post_expert::record_post_expert_answer(
                journal,
                run,
                id,
                text.as_deref().unwrap_or_default(),
                input.max_chars,
                input.max_bytes,
            );
        }
    }
    if let Some(waiting) = wait.filter(|event| is_apply_refusal(event)) {
        let reason = waiting["reason"]
            .as_str()
            .expect("apply refusal has a reason");
        if let Some(next) = waiting["next"].as_str() {
            return fail(format!("Reply needs an owner question. {next}"));
        }
        return fail(format!(
            "Reply needs an owner question. Resolve the {reason}, then run {} or close the run.",
            resume_command(id)
        ));
    }
    if let Some(waiting) = wait.filter(|event| event["reason"] == PRIVACY_GATE) {
        if reply.allow_files.is_some() || reply.answered.is_some() || reply.no_new_decisions {
            return fail("Privacy choices use only --file; path approval is a separate decision.");
        }
        let file = reply
            .file
            .ok_or_else(|| GatewayError("Reply needs --file <answer.txt>.".into()))?;
        let raw = (input.read_input)(file, false)?;
        let form = choice_form(id, run, waiting).expect("privacy choice form");
        let parsed = form
            .parse(raw.as_bytes(), input.max_chars, input.max_bytes)
            .map_err(|error| {
                GatewayError(format!("Reply needs a valid privacy choice. {}", error.0))
            })?;
        let offered = waiting["lines"]
            .as_array()
            .ok_or_else(|| GatewayError("The privacy question has no line receipts.".into()))?;
        let mut selected = Vec::new();
        let mut seen = HashSet::new();
        for value in &parsed.fields["line"] {
            let value = value
                .as_str()
                .ok_or_else(|| GatewayError("Invalid line entry.".into()))?;
            let entry = offered
                .iter()
                .find(|entry| {
                    let location = format!(
                        "{}:{}",
                        entry["file"].as_str().unwrap_or(""),
                        entry["line"].as_u64().unwrap_or(0)
                    );
                    let expected = if parsed.choice == "allow" {
                        format!("{location}:{}", entry["digest"].as_str().unwrap_or(""))
                    } else {
                        location
                    };
                    value == expected
                })
                .ok_or_else(|| GatewayError("Reply names an unknown line or digest.".into()))?;
            if !seen.insert(value.to_string()) {
                return fail("Reply repeats a line.");
            }
            selected.push(entry.clone());
        }
        let event = json!({
            "kind": "rerun", "step": waiting["step"], "ownerAnswer": parsed.choice, "explanation": parsed.explanation,
            "answerType": PRIVACY_GATE, "questionSeq": waiting["seq"],
            "candidate": waiting["candidate"], "tree": waiting["tree"],
            "round": waiting["round"], "lines": selected,
        });
        journal.load()?;
        let mut result = (input.record_answer)(journal, id, event, None)?;
        result.result["answeredQuestions"] = json!([1]);
        return Ok(result);
    }
    if wait.is_some_and(|event| event["reason"] == CHECK_FIX_LIMIT && event["expertUsed"] == true)
        && reply.file.is_none()
    {
        return fail(
            "Reply needs an answer. The expert fix was used; close or redefine the package.",
        );
    }
    let scope = reply
        .allow_files
        .map(|scope| -> Result<_> {
            let wait = wait.ok_or_else(|| (input.no_scope_wait)(id))?;
            Ok((wait, scope_paths(run, wait, scope)?))
        })
        .transpose()?;
    let approval =
        |journal: &Journal| scope.map(|(wait, files)| scope_approval(journal, wait, files));
    let Some(file) = reply.file else {
        journal.load()?;
        let mut approval = approval(journal).expect("reply has an answer or a scope file");
        let awaiting_reply = !wait.is_some_and(|event| event["scope"].is_array());
        approval["kind"] = json!("scope allowed");
        approval["awaitingReply"] = json!(awaiting_reply);
        let mut result = json!({
            "runId": id, "status": if awaiting_reply { "waiting" } else { "ready" },
            "step": approval["step"], "allowFiles": approval["files"],
        });
        if let Some(waiting) = gap_wait {
            let gaps = waiting["gaps"].as_array().expect("waiting review gaps");
            result["remainingGaps"] = json!(gap_ids(gaps).collect::<Vec<_>>());
        } else if !awaiting_reply {
            result["answeredQuestions"] = json!([1]);
        } else if word_options.is_some()
            || wait.is_some_and(|event| event["questionCount"].as_u64() == Some(1))
        {
            result["remainingQuestions"] = json!([1]);
        } else if let Some(question) = wait.and_then(|event| event["question"].as_str()) {
            result["remainingQuestion"] = json!(question);
        }
        journal.append(approval)?;
        return Ok(Exit { result, code: 0 });
    };
    if let Some(waiting) = protected_wait {
        if reply.answered.is_some() || reply.no_new_decisions || reply.allow_files.is_some() {
            return fail(
                "Reply needs either drop in the answer file or --allow-files with the proposed paths.",
            );
        }
        let answer = (input.read_input)(file, false)?.trim().to_ascii_lowercase();
        if answer != "drop" {
            return fail(
                "Reply needs drop in the answer file. You can also approve the proposed paths with --allow-files or close the run.",
            );
        }
        journal.load()?;
        journal.append(json!({
            "kind": "protected dropped", "step": waiting["step"], "round": waiting["round"],
            "paths": waiting["scope"],
        }))?;
        return Ok(Exit {
            result: json!({"runId": id, "status": "ready", "step": waiting["step"], "answeredQuestions": [1]}),
            code: 0,
        });
    }
    if let Some(waiting) = wait.filter(|event| event["reason"] == CHECK_FIX_LIMIT) {
        if reply.answered.is_some() || reply.no_new_decisions {
            return fail("Reply needs a check-fix answer.");
        }
        let raw = (input.read_input)(file, false)?;
        if raw.len() > input.max_bytes
            || raw.chars().count() > input.max_chars
            || raw.contains('\0')
        {
            return fail("Reply needs an answer within the input limits and without NUL.");
        }
        let form = choice_form(id, run, waiting).expect("check-fix choice form");
        let text = if raw.trim().eq_ignore_ascii_case("expert") {
            raw.trim()
        } else {
            &raw
        };
        let answer = form
            .parse_with_explanation(text.as_bytes(), input.max_chars, input.max_bytes)
            .map_err(
                |error| match check_fix_snapshot(run, waiting, Some(&raw)).1 {
                    Some(Err(why)) => GatewayError(format!("Reply needs {why}")),
                    _ => error,
                },
            )?;
        let mut structured = answer.choice.clone();
        if let Some(argument) = answer.argument {
            structured.push_str(&format!(" {argument}"));
        }
        for (name, values) in &answer.fields {
            for value in values {
                structured.push_str(&format!("\n{name}: {}", value.as_str().unwrap_or_default()));
            }
        }
        let parsed = check_fix_snapshot(run, waiting, Some(&structured))
            .1
            .expect("supplied reply")
            .map_err(|why| GatewayError(format!("Reply needs {why}")))?;
        let mut event = json!({ "step": waiting["step"], "round": waiting["round"],
            "privacyCycle": waiting["privacyCycle"], "fixesUsed": waiting["fixesUsed"], "questionSeq": waiting["seq"], "explanation": answer.explanation });
        let (direction, field) = match parsed {
            CheckFixReply::Grant { turns, direction } => {
                event["kind"] = json!("writer grant");
                event["grantType"] = json!("check fixes");
                event["ownerAnswer"] = json!("fix");
                event["turns"] = json!(turns);
                (direction, "fixDirection")
            }
            CheckFixReply::Expert { model, direction } => {
                let pick = if model.is_none() && waiting["expertModel"].is_object() {
                    Ok(Pick::from_json(&waiting["expertModel"]))
                } else {
                    expert_pick(config, run, model.as_deref())
                }
                .map_err(|why| {
                    GatewayError(format!("Reply needs an available expert model: {why}"))
                })?;
                event["kind"] = json!("rerun");
                event["answerType"] = json!(CHECK_FIX_LIMIT);
                event["ownerAnswer"] = json!("expert");
                event["expertModel"] = pick.to_json();
                (direction, "expertDirection")
            }
        };
        if let Some(direction) = direction {
            let scrubber = owner_scrubber(config, run)?;
            event[field] = json!(scrubber.text(&direction, &(input.private_places)(config, run)));
        }
        journal.load()?;
        let approval = approval(journal);
        let mut exit = (input.record_answer)(journal, id, event, approval)?;
        exit.result["answeredQuestions"] = json!([1]);
        return Ok(exit);
    }
    if let Some(waiting) = wait.filter(|waiting| choice_form(id, run, waiting).is_some()) {
        if reply.answered.is_some() || reply.no_new_decisions {
            return fail("--answered and --no-new-decisions apply only to design-brief.");
        }
        let raw = (input.read_input)(file, false)?;
        let form = choice_form(id, run, waiting).expect("choice form");
        // Old word-only replies accepted surrounding whitespace. Keep that form
        // while validating the complete file limits before trimming it.
        let legacy_word = form.choices.iter().any(|choice| {
            choice.argument.is_none() && choice.name.eq_ignore_ascii_case(raw.trim())
        });
        if raw.len() > input.max_bytes
            || raw.chars().count() > input.max_chars
            || raw.contains('\0')
        {
            return fail("Reply needs an answer within the input limits and without NUL.");
        }
        let parsed = form
            .parse(
                if legacy_word { raw.trim() } else { &raw }.as_bytes(),
                input.max_chars,
                input.max_bytes,
            )
            .map_err(|error| {
                if waiting["reason"] == REVIEW_ROUND_LIMIT {
                    let rendered = form.render(input.max_chars, input.max_bytes);
                    GatewayError(format!(
                        "Reply needs a valid answer. {}\n\n{}",
                        error.0,
                        rendered["template"].as_str().unwrap_or("")
                    ))
                } else {
                    GatewayError(format!("Reply needs a valid answer. {}", error.0))
                }
            })?;
        let mut event = json!({ "kind": if waiting["reason"] == WRITER_LIMIT { "writer grant" } else { "rerun" }, "step": waiting["step"], "writerStep": waiting["writerStep"], "ownerAnswer": parsed.choice, "turns": parsed.argument, "explanation": parsed.explanation });
        if waiting["reason"] == REVIEW_ROUND_LIMIT {
            event["answerType"] = json!(REVIEW_ROUND_LIMIT);
            event["round"] = waiting["round"].clone();
            if parsed.choice == "expert" {
                let requested = parsed
                    .fields
                    .get("model")
                    .and_then(|v| v.first())
                    .and_then(Value::as_str);
                let pick = if requested.is_none() && waiting["expertModel"].is_object() {
                    Ok(Pick::from_json(&waiting["expertModel"]))
                } else {
                    expert_pick(config, run, requested)
                }
                .map_err(|why| {
                    GatewayError(format!(
                        "Reply needs an available expert model: {why}\n\n{}",
                        form.render(input.max_chars, input.max_bytes)["template"]
                            .as_str()
                            .unwrap_or("")
                    ))
                })?;
                event["expertModel"] = pick.to_json();
            }
        }
        if let Some(direction) = parsed
            .fields
            .get("direction")
            .and_then(|values| values.first())
            .and_then(Value::as_str)
        {
            let scrubber = owner_scrubber(config, run)?;
            let field = if waiting["reason"] == REVIEW_ROUND_LIMIT {
                "expertDirection"
            } else {
                "writerDirection"
            };
            event[field] = json!(scrubber.text(direction, &(input.private_places)(config, run)));
        }
        if waiting["reason"] == NOT_CONVERGING {
            event["attempt"] = waiting["attempt"].clone();
        }
        journal.load()?;
        let approval = approval(journal);
        let mut exit = (input.record_answer)(journal, id, event, approval)?;
        exit.result["answeredQuestions"] = json!([1]);
        return Ok(exit);
    }
    if let Some(waiting) = gap_wait {
        // Validate the entire gap reply before appending or repairing the journal.
        if reply.answered.is_some() || reply.no_new_decisions {
            return fail("--answered and --no-new-decisions apply only to design-brief.");
        }
        let gaps = waiting["gaps"].as_array().expect("waiting review gaps");
        let answer = (input.read_input)(file, false)?;
        let mut decisions =
            gap_decisions(&answer, gaps).map_err(|error| invalid_gap_reply(gaps, error))?;
        let scrubber = owner_scrubber(config, run)?;
        let places = (input.private_places)(config, run);
        for decision in &mut decisions {
            decision.material = scrubber.text(decision.material.trim_end_matches('\n'), &places);
        }
        let receipts = if context.is_empty() {
            None
        } else if decisions
            .iter()
            .any(|decision| decision.option == GapOption::Attach)
        {
            Some(admit_owner_review_context(
                waiting, run, &events, context, &scrubber, &places,
            )?)
        } else {
            return fail(
                "Reply needs at least one 'attach context or verification' decision when using --context.",
            );
        };
        let step = &waiting["step"];
        journal.load()?;
        let mut event = json!({
            "kind": "rerun", "step": step, "attempt": waiting["attempt"],
            "ownerAnswer": decisions.iter().map(GapDecision::to_json).collect::<Vec<_>>(),
        });
        if let Some(receipts) = receipts {
            event["ownerReviewContext"] = receipts;
        }
        let approval = approval(journal);
        let mut result = (input.record_answer)(journal, id, event, approval)?;
        result.result["answeredGaps"] = json!(decisions
            .iter()
            .map(|decision| &decision.id)
            .collect::<Vec<_>>());
        cut("review gap reply");
        return Ok(result);
    }
    journal.load()?;
    let approval = approval(journal);
    record_standard_reply(journal, file, approval)
}

#[derive(Clone, Copy)]
enum ReplyBoundary<'a> {
    Legacy,
    LegacyInRepair,
    RepairWait(&'a Value),
    RepairStop,
    UnsupportedRepairWait,
    NoRepairWait,
}

fn repair_marker(event: &Value) -> bool {
    [
        "kind",
        "step",
        "writerStep",
        "checkStep",
        "reason",
        "stoppedAt",
    ]
    .iter()
    .any(|field| {
        event[*field]
            .as_str()
            .is_some_and(|value| value.starts_with("rr "))
    })
}

fn reply_boundary<'a>(
    run: &Value,
    events: &'a [Value],
    last: Option<&'a Value>,
) -> ReplyBoundary<'a> {
    if let Some(event) = last.filter(|event| repair_marker(event)) {
        return match event["kind"].as_str() {
            Some("waiting") if super::review_repair_replies::rr_is_reply_stop(event) => {
                ReplyBoundary::RepairWait(event)
            }
            Some("waiting") => ReplyBoundary::UnsupportedRepairWait,
            Some("stop") => ReplyBoundary::RepairStop,
            _ => ReplyBoundary::NoRepairWait,
        };
    }
    let repair = run["inputs"]["args"]["reviewRepair"] == true
        || events.iter().any(|event| {
            !last.is_some_and(|selected| std::ptr::eq(selected, event)) && repair_marker(event)
        });
    if !repair {
        ReplyBoundary::Legacy
    } else if last.is_some_and(|event| event["kind"] == "waiting" || event["kind"] == "stop") {
        ReplyBoundary::LegacyInRepair
    } else {
        ReplyBoundary::NoRepairWait
    }
}

fn check_repair_reply_open(journal: &Journal, id: &str, input: &ReplyHooks) -> Result<()> {
    (input.check_reply_open)(journal, id)?;
    if journal.file(journal::SHUTDOWN_REQUEST).try_exists()? {
        return fail("This run is being closed. Finish closing it before working on it.");
    }
    Ok(())
}

/// Accept only jobs belonging to prepared writer workspaces, after every job is terminal.
pub(super) fn accept_writer_jobs(
    cfg: &Config,
    journal: &Journal,
    events: &[Value],
    filter: Option<(&str, u32)>,
) -> Result<()> {
    let mut jobs: Vec<(Config, String)> = Vec::new();
    for prepared in events
        .iter()
        .filter(|event| event["kind"] == "writer prepared")
    {
        let Some(step) = prepared["step"].as_str() else {
            continue;
        };
        let Some(round) = prepared["round"].as_u64() else {
            continue;
        };
        if filter.is_some_and(|(wanted, n)| wanted != step || u64::from(n) != round) {
            continue;
        }
        let Some(root) = prepared["snapshot"]["workspace"].as_str() else {
            return fail("The writer workspace location is missing; acceptance cannot be settled.");
        };
        let mut local = cfg.clone();
        local.root = Some(PathBuf::from(root));
        local.jobs_dir = Some(Path::new(root).join(".agent-tmp/gateway"));
        for start in events.iter().filter(|event| {
            event["kind"] == "writer turn started"
                && event["writerStep"] == step
                && event["round"].as_u64() == Some(round)
        }) {
            for intent in events.iter().filter(|event| {
                event["kind"] == "intent"
                    && event["step"] == start["step"]
                    && event["attempt"] == start["attempt"]
                    && event["round"].as_u64() == Some(round)
                    && event["role"] == agent::ROLE
            }) {
                let key = intent["key"]
                    .as_str()
                    .ok_or_else(|| GatewayError("Writer intent has no job key.".into()))?;
                let dir = zodchi_core::job::job_dir(&local, key)?;
                let receipt = format!("writer-acceptance-{key}.json");
                if journal.file(&receipt).try_exists()? {
                    if journal
                        .read_value(&receipt)
                        .is_some_and(|value| value["jobKey"] == key && value["accepted"] == true)
                    {
                        continue;
                    }
                    return fail(format!("Writer acceptance record for {key} is invalid."));
                }
                // A rejected submission can leave an intent but no job to accept.
                // A recorded submission without a surviving job remains unknown.
                if !dir.join("job.json").exists()
                    && !dir.join("final.json").exists()
                    && !events
                        .iter()
                        .any(|event| event["kind"] == "submitted" && event["key"] == key)
                {
                    continue;
                }
                let job = zodchi_core::job::job(&local, key)?;
                if !zodchi_core::job::is_terminal(job["status"].as_str().unwrap_or("")) {
                    return fail(format!(
                        "Writer job {key} is still active; acceptance must wait."
                    ));
                }
                if !jobs.iter().any(|(_, existing)| existing == key) {
                    jobs.push((local.clone(), key.to_string()));
                }
            }
        }
    }
    for (local, key) in jobs {
        zodchi_core::job::accept(&local, &key)?;
        // A separate durable journal receipt does not change the run's state or the sequence
        // of a control command holding its own Journal instance while closing the claim.
        journal.write_value(
            &format!("writer-acceptance-{key}.json"),
            &json!({ "jobKey": key, "accepted": true }),
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "owner_io_repair_boundary_tests.rs"]
mod repair_boundary_tests;

#[cfg(test)]
mod explanation_tests {
    use super::*;

    #[test]
    fn check_fix_explanation_is_saved_with_grant() {
        let id = journal::new_run_id();
        let home = checks::temp_dir(&id, "check-fix-explanation").unwrap();
        let config = Config {
            root: None,
            jobs_dir: None,
            roles_dir: home.clone(),
            codex_bin: PathBuf::new(),
            accounts: vec![],
            max_parallel_jobs: 1,
            standalone: true,
            home: home.clone(),
        };
        let run = json!({"workflow": "code-package", "version": "1", "inputs": {"args": {}}});
        let mut journal = Journal::create(&home, &id, &run).unwrap();
        journal.append(json!({"kind": "waiting", "step": "checks", "reason": CHECK_FIX_LIMIT, "fixesUsed": 1, "fixesGranted": 0})).unwrap();
        let file = journal.file("answer.txt");
        std::fs::write(&file, "fix 1\nPlease retain this context.").unwrap();
        let hooks = ReplyHooks {
            check_reply_open: |_, _| Ok(()),
            no_scope_wait: |id| GatewayError(format!("No scope: {id}")),
            read_input: |path, _| Ok(std::fs::read_to_string(path)?),
            private_places: |_, _| [(String::new(), "<one>"), (String::new(), "<two>")],
            record_answer: |journal, id, event, _| {
                journal.append(event)?;
                Ok(Exit {
                    code: 0,
                    result: json!({"runId": id}),
                })
            },
            max_chars: 1000,
            max_bytes: 1000,
        };
        handle_reply(
            &mut journal,
            ReplyInput {
                id: &id,
                config: &config,
                run: &run,
                file: file.to_str(),
                allow_files: None,
                answered: None,
                no_new_decisions: false,
            },
            &hooks,
            |_, _, _| unreachable!(),
        )
        .unwrap();
        let events = journal.snapshot().unwrap();
        let saved = events.last().unwrap();
        assert_eq!(saved["ownerAnswer"], "fix");
        assert_eq!(saved["explanation"], "Please retain this context.");
        checks::remove(&home);
    }
}
