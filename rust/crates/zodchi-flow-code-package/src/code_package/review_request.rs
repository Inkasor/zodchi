use super::review_rounds::gap_context_receipts;
use super::*;

#[path = "automatic_context.rs"]
mod automatic_context;
#[path = "named_review_gap.rs"]
pub(super) mod named_review_gap;
#[path = "review_repair_request.rs"]
pub(super) mod review_repair_request;
pub(super) use automatic_context::plan_automatic_context;

#[derive(Clone, Copy)]
pub(super) enum GapReviewTrigger<'a> {
    Initial,
    Owner(&'a GapReply),
    Automatic(u64),
    NamedCheck { seq: u64, evidence: &'a Value },
}

pub(super) struct ReviewPromptInput<'a> {
    pub(super) review_number: u32,
    pub(super) trigger: GapReviewTrigger<'a>,
    pub(super) staged_gap_context: Option<&'a Value>,
}

pub(super) fn check_package_review(review: &Value) -> std::result::Result<(), String> {
    check_review(review)?;
    review_gap_evidence(review).map(|_| ())
}

pub(super) fn package_review_schema(reviewer: &Pick) -> Value {
    let mut schema = schema(REVIEW_SCHEMA);
    schema["properties"]["gaps"]["items"]["properties"]
        .as_object_mut()
        .expect("gap schema properties")
        .remove("candidateFiles");
    if reviewer.provider == "claude" {
        // The text executor validates locally before handing the answer to the package decoder.
        // Only the structured output request needs every property to be required.
        schema["required"]
            .as_array_mut()
            .expect("review schema required fields")
            .retain(|field| field != "gaps");
        schema["properties"]["findings"]["items"]["required"]
            .as_array_mut()
            .expect("finding required fields")
            .retain(|field| field != "blocker");
    }
    schema
}

fn gap_file_review_schema(reviewer: &Pick, enabled: bool) -> Value {
    if !enabled {
        return package_review_schema(reviewer);
    }
    let mut result = schema(REVIEW_SCHEMA);
    if reviewer.provider == "claude" {
        result["required"]
            .as_array_mut()
            .expect("review schema required fields")
            .retain(|field| field != "gaps");
        result["properties"]["findings"]["items"]["required"]
            .as_array_mut()
            .expect("finding required fields")
            .retain(|field| field != "blocker");
    } else {
        result["properties"]["gaps"]["items"]["required"]
            .as_array_mut()
            .expect("gap required fields")
            .push(json!("candidateFiles"));
    }
    result
}

pub(super) fn gap_files_enabled(run: &Value) -> bool {
    run["reviewGapContextVersion"].as_u64() == Some(1)
}

fn check_gap_file_review(review: &Value, enabled: bool) -> std::result::Result<(), String> {
    let mut legacy = review.clone();
    if let Some(gaps) = legacy.get_mut("gaps").and_then(Value::as_array_mut) {
        for gap in gaps {
            if let Some(files) = gap
                .as_object_mut()
                .and_then(|fields| fields.remove("candidateFiles"))
            {
                if !enabled {
                    return Err("a gap has unexpected fields".into());
                }
                if !files.is_null()
                    && files.as_array().is_none_or(|items| {
                        items.is_empty() || items.len() > 8 || items.iter().any(|v| !v.is_string())
                    })
                {
                    return Err(
                        "candidateFiles must be null or a list of one to eight paths".into(),
                    );
                }
            }
        }
    }
    check_package_review(&legacy)
}

pub(super) fn review_context(
    git: &Git,
    commit: &str,
    files: &[String],
) -> Result<Vec<(String, String)>> {
    review_context_with_limit(git, commit, files, LIMIT_PROMPT / 2)
}

fn review_context_with_limit(
    git: &Git,
    commit: &str,
    files: &[String],
    limit: usize,
) -> Result<Vec<(String, String)>> {
    let mut context = Vec::with_capacity(files.len());
    let mut size = 0;
    for file in files {
        let (_, _, blob) = git
            .entry_at(commit, file)?
            .filter(|(mode, kind, _)| mode.starts_with("100") && kind == "blob")
            .ok_or_else(|| {
                GatewayError(format!(
                    "The review context file {file} is not a regular file in {commit}."
                ))
            })?;
        let length = git
            .run(&["cat-file", "-s", &blob])?
            .trim()
            .parse::<usize>()
            .map_err(|_| GatewayError(format!("Git could not report the size of {file}.")))?;
        if length > limit - size {
            return fail(format!("The review context exceeds {limit} bytes at {file}. Supply smaller regular text sources."));
        }
        size += length;
        let bytes = git.show(commit, file)?.ok_or_else(|| {
            GatewayError(format!(
                "The review context file {file} is no longer readable in {commit}."
            ))
        })?;
        let text = String::from_utf8(bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
            .ok_or_else(|| {
                GatewayError(format!("The review context file {file} is not UTF-8 text."))
            })?;
        context.push((file.clone(), text));
    }
    Ok(context)
}

pub(super) fn valid_context_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
}

pub(super) fn safe_context(
    path: &str,
    text: &str,
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> bool {
    if !review_source::source_path(path)
        || scrubber.input_withholdings(path).next().is_some()
        || scrubber.text(path, places) != path
    {
        return false;
    }
    let screened = scrubber.text(text, places);
    if !text.is_empty() && !text.lines().eq(screened.split('\n')) {
        return false;
    }
    let mut diff = String::from("diff --git a/file b/file\n@@ -0,0 +1 @@\n");
    for line in text.lines() {
        diff.push('+');
        diff.push_str(line);
        diff.push('\n');
    }
    let files = [review_source::File {
        path,
        regular: true,
    }];
    let (_, omissions) = review_source::screen_with_locations(&diff, &files, scrubber, places);
    omissions.is_empty()
}

pub(super) fn blob_size(git: &Git, blob: &str) -> Result<usize> {
    let format = git.run(&["rev-parse", "--show-object-format=storage"])?;
    let length = match format.trim() {
        "sha1" => 40,
        "sha256" => 64,
        _ => return fail("Invalid owner review context receipt."),
    };
    if blob.len() != length || !blob.bytes().all(|b| b.is_ascii_hexdigit()) {
        return fail("Invalid owner review context receipt.");
    }
    let kind = git.run(&["cat-file", "-t", blob])?;
    if kind.trim() != "blob" {
        return fail("Invalid owner review context receipt.");
    }
    git.run(&["cat-file", "-s", blob])?
        .trim()
        .parse()
        .map_err(|_| GatewayError("Invalid owner review context receipt.".into()))
}

pub(super) fn blob_text(git: &Git, blob: &str, size: usize) -> Result<String> {
    let output = git.output(&["cat-file", "blob", blob], &[], None)?;
    if !output.status.success() || output.stdout.len() != size || output.stdout.contains(&0) {
        return fail("Invalid owner review context blob.");
    }
    String::from_utf8(output.stdout)
        .map_err(|_| GatewayError("Invalid owner review context blob.".into()))
}

pub(super) fn owner_receipts(
    events: &[Value],
    before: Option<u64>,
) -> Result<Vec<(String, String)>> {
    let mut receipts = Vec::new();
    let mut seen = HashSet::new();
    for event in events {
        if event["kind"] != "rerun" {
            continue;
        }
        let Some(step) = event["step"]
            .as_str()
            .and_then(|step| step.strip_prefix("review gaps "))
        else {
            continue;
        };
        let Some(value) = event.get("ownerReviewContext") else {
            continue;
        };
        let number = step
            .parse::<u64>()
            .map_err(|_| GatewayError("Invalid owner review context receipt.".into()))?;
        if before.is_some_and(|limit| number >= limit) {
            continue;
        }
        for item in value
            .as_array()
            .ok_or_else(|| GatewayError("Invalid owner review context receipt.".into()))?
        {
            let path = item["path"]
                .as_str()
                .filter(|p| valid_context_path(p))
                .ok_or_else(|| GatewayError("Invalid owner review context receipt.".into()))?;
            let blob = item["blob"]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid owner review context receipt.".into()))?;
            if !seen.insert(path.to_string()) {
                return fail("Invalid owner review context receipt.");
            }
            receipts.push((path.to_string(), blob.to_string()));
        }
    }
    Ok(receipts)
}

pub(super) fn load_owner_context(
    git: &Git,
    receipts: &[(String, String)],
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> Result<Vec<(String, String)>> {
    let mut total = 0usize;
    let mut result = Vec::new();
    for (path, blob) in receipts {
        let size = blob_size(git, blob)?;
        total = total
            .checked_add(size)
            .filter(|n| *n <= LIMIT_PROMPT / 2)
            .ok_or_else(|| GatewayError("Invalid owner review context reservation.".into()))?;
        let text = blob_text(git, blob, size)?;
        if !safe_context(path, &text, scrubber, places) {
            return fail("Owner review context failed screening.");
        }
        result.push((path.clone(), text));
    }
    Ok(result)
}

pub(super) fn admit_owner_review_context(
    waiting: &Value,
    run: &Value,
    events: &[Value],
    paths: &[&str],
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> Result<Value> {
    super::review_rounds::admit_candidate_context(
        waiting, run, events, paths, scrubber, places, false,
    )
    .map_err(super::review_rounds::CandidateContextError::owner_error)
}

impl Run {
    /// The owner requested one new review of the same candidate. Save the reply's sequence on the
    /// gateway intent, reserve its budget once per attempt, and keep the same key across dispatch and recovery.
    /// An explicit rerun after a stop starts a new attempt with the same reply.
    pub(super) fn call_gap_review(
        &mut self,
        step: &str,
        round: u32,
        pick: &Pick,
        mut prompt: String,
        trigger: GapReviewTrigger<'_>,
        validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
    ) -> std::result::Result<Value, gateway::CallError> {
        let attempt = self.attempt(step);
        let run = self
            .journal
            .read_value("run.json")
            .ok_or_else(|| gateway::CallError::Stop {
                at: format!("infrastructure at {step}"),
                reason: "Cannot read run.json for gap context eligibility.".into(),
            })?;
        let schema = gap_file_review_schema(pick, gap_files_enabled(&run));
        let (trigger_key, trigger_seq) = match trigger {
            GapReviewTrigger::Owner(reply) => ("gapReplySeq", reply.seq),
            GapReviewTrigger::Automatic(seq) => ("gapContextSeq", seq),
            GapReviewTrigger::NamedCheck { seq, .. } => ("gapCheckSeq", seq),
            GapReviewTrigger::Initial => unreachable!("initial review uses the regular dispatch"),
        };
        let stop = |at, reason| gateway::CallError::Stop {
            at: format!("{at} at {step}"),
            reason,
        };
        let infra = |error: GatewayError| stop("infrastructure", error.0);
        let saved_key = gateway::base_key(&self.id, step, attempt);
        if let Some(intent) = self.journal.last("intent", step, attempt) {
            let conflict = ["gapReplySeq", "gapContextSeq", "gapCheckSeq"]
                .iter()
                .any(|field| *field != trigger_key && !intent[*field].is_null());
            let validate_binding = trigger_key == "gapCheckSeq" || self.done(step).is_none();
            if (validate_binding
                && (intent[trigger_key] != trigger_seq || conflict || intent["key"] != saved_key))
                || (trigger_key != "gapCheckSeq" && !intent["gapCheckSeq"].is_null())
            {
                let label = match trigger_key {
                    "gapReplySeq" => "gap reply",
                    "gapContextSeq" => "gap context",
                    _ => "gap check evidence",
                };
                return Err(stop(
                    "unknown outcome",
                    format!("The saved review intent does not match {label} {trigger_seq}."),
                ));
            }
        }
        if self.done(step).is_none() && self.journal.last("safety blocked", step, attempt).is_none()
        {
            let intent = self.journal.last("intent", step, attempt);
            if intent.is_none()
                && self
                    .args
                    .budget()
                    .is_some_and(|budget| budget.exhausted(&self.journal))
            {
                return Err(stop(
                    "budget",
                    "The package budget for new model calls is exhausted.".into(),
                ));
            }
            let key = gateway::base_key(&self.id, step, attempt);
            let exec = executor::for_pick(&self.cfg, pick)
                .map_err(|reason| stop("infrastructure", reason))?;
            let dispatch = if let Some(intent) = intent {
                let other_key = if trigger_key == "gapReplySeq" {
                    "gapContextSeq"
                } else {
                    "gapReplySeq"
                };
                if intent[trigger_key] != trigger_seq
                    || !intent[other_key].is_null()
                    || intent["key"] != key
                {
                    let reason = if trigger_key == "gapReplySeq" {
                        format!("The saved review intent does not match gap reply {trigger_seq}.")
                    } else {
                        format!("The saved review intent does not match gap context {trigger_seq}.")
                    };
                    return Err(stop("unknown outcome", reason));
                }
                // The server executor has its own account-bound recovery for an intent with a missing key.
                // For a local executor, recover an absent key only inside the gateway's retention window
                // and before a submission receipt. A known job is always reattached below.
                const RECOVERY_WINDOW_MS: i128 = 6 * 86_400_000;
                let recent = intent["at"]
                    .as_str()
                    .and_then(parse_iso_ms)
                    .is_some_and(|at| now_ms() - at < RECOVERY_WINDOW_MS);
                let submitted = self.journal.last("submitted", step, attempt).is_some();
                if matches!(exec.name(), "local-gateway" | "claude")
                    && intent["executor"] == exec.name()
                    && recent
                    && !submitted
                    && !exec.exists(&key)
                {
                    let stored = intent["request"]
                        .as_str()
                        .and_then(|file| self.journal.read_value(file))
                        .filter(|stored| intent["digest"] == sha256_hex(stored.to_string()))
                        .ok_or_else(|| {
                            stop(
                                "unknown outcome",
                                format!("The saved request for {key} is missing or changed."),
                            )
                        })?;
                    Some(stored)
                } else {
                    None
                }
            } else {
                self.attach_remarks(step, round, REVIEWER_GATEWAY_ROLE, &mut prompt)
                    .map_err(infra)?;
                prompt.push_str(
                    &gateway::owner_suffix(&self.journal, &self.cfg, &self.private_places())
                        .map_err(infra)?,
                );
                if prompt.len() > LIMIT_PROMPT {
                    return Err(gateway::CallError::Context {
                        bytes: prompt.len(),
                    });
                }
                let role = exec
                    .role(REVIEWER_GATEWAY_ROLE, pick, &schema)
                    .map_err(infra)?;
                let mut stored = json!({ "role": role, "prompt": prompt });
                if stored["role"]["mode"] == "work" {
                    stored["keepThread"] = json!(false);
                }
                gateway::allow_credits(exec.as_ref(), &self.cfg, &mut stored);
                let file = format!("requests/{key}.json");
                self.journal.write_value(&file, &stored).map_err(infra)?;
                let mut intent = json!({
                    "key": key, "request": file, "role": REVIEWER_GATEWAY_ROLE, "model": pick.model,
                    "effort": pick.effort, "executor": exec.name(),
                });
                intent[trigger_key] = json!(trigger_seq);
                self.record_intent(
                    step,
                    round,
                    "gateway job",
                    &sha256_hex(stored.to_string()),
                    intent,
                )
                .map_err(infra)?;
                Some(stored)
            };
            if let Some(stored) = dispatch {
                cut(&format!("intent {step}"));
                eprintln!(
                    "{}: {step} · {}/{} {} · {key}",
                    self.id, pick.provider, pick.model, pick.effort
                );
                let created = exec.submit(&key, &stored).map_err(infra)?;
                cut(&format!("submit {step}"));
                self.journal.append(json!({
                    "kind": "submitted", "step": step, "attempt": attempt, "key": key, "created": created,
                })).map_err(infra)?;
            }
        }
        let call = gateway::Call {
            id: &self.id,
            step,
            round,
            role: REVIEWER_GATEWAY_ROLE,
            pick,
            schema: &schema,
            prompt: String::new(),
            writer_workspace: None,
        };
        gateway::ask_without_resubmission_normalizing(&mut self.journal, &self.cfg, call, validate)
    }

    pub(super) fn review(
        &mut self,
        round: &ReviewRound<'_>,
        step: &str,
        previous_writer_review: u32,
        trigger: GapReviewTrigger<'_>,
    ) -> Step<(Value, Vec<GapEvidence>)> {
        let n = self.review_number;
        self.step = step.to_string();
        let reviews = format!("reviews/review-{n}.json");
        let review_file = self.journal.file(&reviews).display().to_string();
        let attempt = self.attempt(step);
        let run = self.journal.read_value("run.json").ok_or_else(|| {
            GatewayError("Cannot read run.json for gap context eligibility.".into())
        });
        let run = self.infra(step, run)?;
        let repair = super::run_loop::review_repair_loop::persisted_repair_enabled(&run);
        let repair = self.infra(step, repair)?;
        let enabled = gap_files_enabled(&run);
        let prompt = if repair
            || self.done(step).is_some()
            || self.journal.last("intent", step, attempt).is_some()
        {
            String::new()
        } else {
            let built = match trigger {
                GapReviewTrigger::Initial => {
                    self.review_prompt(round, step, previous_writer_review, None)
                }
                GapReviewTrigger::Owner(reply) => {
                    self.review_prompt(round, step, previous_writer_review, Some(reply))
                }
                GapReviewTrigger::Automatic(_) | GapReviewTrigger::NamedCheck { .. } => self
                    .build_review_prompt(
                        round,
                        step,
                        previous_writer_review,
                        ReviewPromptInput {
                            review_number: n,
                            trigger,
                            staged_gap_context: None,
                        },
                    ),
            };
            match self.infra(step, built)? {
                ScreenedPrompt::Prompt(prompt) => prompt,
                ScreenedPrompt::Withheld(locations) => {
                    self.push_round(json!({
                        "n": round.n, "checks": round.checks, "commit": round.commit,
                        "verification": round.verification, "verdict": "blocked",
                    }));
                    let commit = round.candidate;
                    let n = round.n;
                    let location = if self.args.isolated {
                        format!(
                            "is retained at {}",
                            self.out["candidate"]["ref"]
                                .as_str()
                                .expect("pinned candidate ref")
                        )
                    } else {
                        format!("is on {}", self.branch)
                    };
                    self.out.insert("next".into(), json!(format!(
                        "Commit {commit} for round {n} {location}. Inspect it locally and remove the marked material before starting a new package."
                    )));
                    let description = format!("The review material for round {n} at commit {commit} contains lines that would be withheld");
                    return self.stop_screening(step, &description, &locations);
                }
            }
        };
        if repair {
            let evidence = match trigger {
                GapReviewTrigger::Initial => json!({"kind": "initial"}),
                GapReviewTrigger::Owner(reply) => json!({"kind": "owner", "seq": reply.seq,
                    "decisions": reply.decisions.iter().map(|decision| json!({"id": decision.id,
                        "option": decision.option.label(), "material": decision.material})).collect::<Vec<_>>()}),
                GapReviewTrigger::Automatic(seq) => json!({"kind": "automatic", "seq": seq}),
                GapReviewTrigger::NamedCheck { seq, evidence } => {
                    json!({"kind": "named check", "seq": seq, "evidence": evidence})
                }
            };
            let cycle = n.saturating_sub(previous_writer_review);
            return super::run_loop::review_repair_loop::repair_review_round(
                self, round, step, cycle, &evidence,
            );
        }
        let reviewer = self.reviewer.clone();
        // A completed answer is already normalized in the journal and replays as-is.
        let approved = if self.done(step).is_some() {
            Vec::new()
        } else {
            let approved = self.allowed_review_lines(round.candidate);
            self.infra(step, approved)?
        };
        let scrubber = if approved.is_empty() {
            None
        } else {
            let scrubber = Scrubber::new(&self.cfg);
            Some(self.infra(step, scrubber)?)
        };
        let places = self.private_places();
        let cfg = self.cfg.clone();
        let named_enabled = self
            .levels
            .as_ref()
            .is_some_and(|policy| policy.gap_check_ids().next().is_some());
        let normalize = |data: &mut Value| {
            check_gap_file_review(data, enabled)?;
            let original_whats: Vec<_> = data["gaps"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|gap| gap["what"].as_str().unwrap_or("").to_string())
                .collect();
            let mut paths = Vec::new();
            let gaps = if enabled {
                data.get_mut("gaps").and_then(Value::as_array_mut)
            } else {
                None
            };
            if let Some(gaps) = gaps {
                for gap in gaps {
                    paths.push(
                        gap.as_object_mut()
                            .and_then(|fields| fields.remove("candidateFiles")),
                    );
                }
            }
            if let Some(scrubber) = &scrubber {
                review_source::scrub_review(data, scrubber, &places, &approved);
            }
            if named_enabled {
                if let Some(gaps) = data.get_mut("gaps").and_then(Value::as_array_mut) {
                    for (gap, original) in gaps.iter_mut().zip(original_whats) {
                        if gap["what"]
                            .as_str()
                            .is_some_and(|what| what.starts_with("check:") && what != original)
                        {
                            gap["what"] = json!("check:[screened]");
                        }
                    }
                }
            }
            if paths
                .iter()
                .any(|value| value.as_ref().is_some_and(Value::is_array))
            {
                let path_scrubber = Scrubber::new(&cfg).map_err(|error| error.0)?;
                for value in paths.iter_mut().flatten() {
                    if let Some(items) = value.as_array_mut() {
                        for item in items {
                            let path = item.as_str().expect("validated path");
                            if !valid_context_path(path) {
                                *item = json!(".");
                            } else if !review_source::source_path(path)
                                || path_scrubber.input_withholdings(path).next().is_some()
                                || path_scrubber.text(path, &places) != path
                            {
                                *item = json!("..");
                            }
                        }
                    }
                }
            }
            if let Some(gaps) = data.get_mut("gaps").and_then(Value::as_array_mut) {
                for (gap, value) in gaps.iter_mut().zip(paths) {
                    if let (Some(fields), Some(value)) = (gap.as_object_mut(), value) {
                        fields.insert("candidateFiles".into(), value);
                    }
                }
            }
            check_gap_file_review(data, enabled)
        };
        let call_result = if !matches!(trigger, GapReviewTrigger::Initial) {
            self.call_gap_review(step, round.n, &reviewer, prompt, trigger, normalize)
        } else {
            let mut prompt = prompt;
            let attached = self.attach_remarks(step, round.n, REVIEWER_GATEWAY_ROLE, &mut prompt);
            self.infra(step, attached)?;
            let schema = gap_file_review_schema(&reviewer, enabled);
            let call = gateway::Call {
                id: &self.id,
                step,
                round: round.n,
                role: REVIEWER_GATEWAY_ROLE,
                pick: &reviewer,
                schema: &schema,
                prompt,
                writer_workspace: None,
            };
            let owner_private_places: Vec<_> = ["configuredPath", "path"]
                .into_iter()
                .filter_map(|key| self.browser[key].as_str().filter(|path| !path.is_empty()))
                .map(|path| (path.to_string(), "<browser>"))
                .collect();
            gateway::ask_budgeted_normalizing(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                None,
                &owner_private_places,
                normalize,
            )
        };
        let call_result = call_result.map_err(|error| match error {
            gateway::CallError::Stop { at, reason } if scrubber.is_some() => {
                let mut reason = json!(reason);
                review_source::scrub_review(
                    &mut reason,
                    scrubber.as_ref().unwrap(),
                    &places,
                    &approved,
                );
                gateway::CallError::Stop {
                    at,
                    reason: reason.as_str().unwrap_or("Review failed.").to_string(),
                }
            }
            other => other,
        });
        let data = self.call_result(step, round.n, call_result)?;
        let w = self.journal.write_value(&reviews, &data);
        self.infra(step, w)?;
        let mut gap_data = data.clone();
        if let Some(gaps) = gap_data.get_mut("gaps").and_then(Value::as_array_mut) {
            for gap in gaps {
                if let Some(fields) = gap.as_object_mut() {
                    fields.remove("candidateFiles");
                }
            }
        }
        let gaps = self.infra(step, review_gap_evidence(&gap_data).map_err(GatewayError))?;
        // The severity comes from the structured field; the strings are only how the result and the prompts show them.
        let mut findings = Vec::new();
        let mut important = Vec::new();
        for f in data["findings"].as_array().cloned().unwrap_or_default() {
            let sev = severity(f["severity"].as_str().unwrap_or(""));
            let line = finding_text(&f, sev);
            if sev == "important" {
                important.push(line.clone());
            }
            findings.push(line);
        }
        Ok((
            json!({ "verdict": data["verdict"], "summary": data["summary"], "findings": findings, "important": important, "blocking": important.len(), "reviewFile": review_file }),
            gaps,
        ))
    }

    pub(super) fn review_verification(
        &self,
        candidate: &str,
        verification: &Value,
        evidence: &[Value],
    ) -> Result<Vec<u8>> {
        let tree = self.git.rev(&format!("{candidate}^{{tree}}"))?;
        if verification["tree"].as_str() != Some(tree.as_str()) {
            return fail("The reviewed commit does not have the tree recorded by checks.");
        }
        let mut places = self.private_places();
        if let Some(checkout) = verification["checkout"].as_str() {
            places.push((checkout.to_string(), "<candidate>"));
        }
        let scrubber = Scrubber::new(&self.cfg)?;
        let logs = self.journal.file("logs");
        let output_budget = (24 * 1024 / evidence.len().max(1)).min(4096);
        let commands: Vec<Value> = evidence
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let command = scrubber.text(entry["command"].as_str().unwrap_or(""), &places);
                let mut chars = command.chars();
                let mut description: String = chars.by_ref().take(512).collect();
                if chars.next().is_some() {
                    description.push_str("...");
                }
                let output = entry["log"]
                    .as_str()
                    .map(Path::new)
                    .filter(|log| log.starts_with(&logs))
                    .map(|log| {
                        checks::review_output(log, output_budget, |raw| scrubber.text(raw, &places))
                    });
                json!({
                    "check": checks::name(evidence, i), "command": description,
                    "exitCode": entry["exitCode"], "ms": entry["ms"], "output": output,
                })
            })
            .collect();
        serde_json::to_vec_pretty(&json!({
            "commit": candidate, "tree": tree, "verifiedBy": verification["verifiedBy"], "commands": commands,
        })).map_err(|error| GatewayError(format!("Cannot encode the verification attachment: {error}")))
    }

    pub(super) fn review_writer_checks(
        &self,
        previous_writer_review: u32,
    ) -> Result<Option<Vec<u8>>> {
        if !self.args.agent {
            return Ok(None);
        }
        let previous_review = format!("review {previous_writer_review}");
        let mut reported: Vec<_> = self
            .journal
            .events()
            .iter()
            .rev()
            .filter(|event| event["kind"] == "done")
            .take_while(|event| event["step"] != previous_review)
            .filter_map(|event| {
                let step = event["step"].as_str()?;
                let checks = event["result"]["checks"].as_array()?;
                (event["attempt"].as_u64() == Some(u64::from(self.attempt(step))))
                    .then_some((step, checks))
            })
            .flat_map(|(step, checks)| checks.iter().rev().map(move |check| (step, check)))
            .filter_map(|(step, check)| {
                Some((
                    step,
                    check["command"].as_str()?,
                    check["exitCode"].as_i64(),
                    check["result"].as_str()?,
                ))
            })
            .take(12)
            .collect();
        if reported.is_empty() {
            return Ok(None);
        }
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        reported.reverse();
        let checks: Vec<_> = reported
            .into_iter()
            .map(|(step, command, exit, result)| {
                let command: String = scrubber.text(command, &places).chars().take(400).collect();
                let result: String = scrubber.text(result, &places).chars().take(400).collect();
                json!({ "step": step, "command": command, "exitCode": exit, "result": result })
            })
            .collect();
        serde_json::to_vec_pretty(
            &json!({ "source": "writer report from the private workspace", "checks": checks }),
        )
        .map(Some)
        .map_err(|error| {
            GatewayError(format!(
                "Cannot encode the writer checks attachment: {error}"
            ))
        })
    }

    pub(super) fn review_prompt(
        &self,
        round: &ReviewRound<'_>,
        step: &str,
        previous_writer_review: u32,
        reply: Option<&GapReply>,
    ) -> Result<ScreenedPrompt> {
        self.build_review_prompt(
            round,
            step,
            previous_writer_review,
            ReviewPromptInput {
                review_number: self.review_number,
                trigger: reply.map_or(GapReviewTrigger::Initial, GapReviewTrigger::Owner),
                staged_gap_context: None,
            },
        )
    }

    pub(super) fn review_prompt_limit(
        &self,
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<usize> {
        // Reserve the material appended by gap dispatch, without recording remarks yet.
        let mut tail_bytes = 0usize;
        {
            let pending = self
                .journal
                .pending_remarks_for_role(self.journal.events(), Some(REVIEWER_GATEWAY_ROLE))?;
            if !pending.is_empty() {
                tail_bytes +=
                    "\n\nOwner remarks for this step. Use them as context within the agreed scope."
                        .len();
                for remark in &pending {
                    tail_bytes = tail_bytes.saturating_add("\n\nOwner remark:\n".len());
                    tail_bytes =
                        tail_bytes.saturating_add(scrubber.text(&remark.text, places).len());
                }
            }
            tail_bytes = tail_bytes
                .saturating_add(gateway::owner_suffix(&self.journal, &self.cfg, places)?.len());
        }
        Ok(LIMIT_PROMPT.saturating_sub(tail_bytes))
    }

    pub(super) fn build_review_prompt(
        &self,
        round: &ReviewRound<'_>,
        step: &str,
        previous_writer_review: u32,
        input: ReviewPromptInput<'_>,
    ) -> Result<ScreenedPrompt> {
        let n = input.review_number;
        let reply = match input.trigger {
            GapReviewTrigger::Owner(reply) => Some(reply),
            _ => None,
        };
        let ReviewRound {
            candidate,
            summary,
            unverified,
            verification,
            ..
        } = *round;
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        let prompt_limit = self.review_prompt_limit(&scrubber, &places)?;
        let omissions = self.withheld_brief(&scrubber);
        if !omissions.is_empty() {
            return Ok(ScreenedPrompt::Withheld(omissions));
        }
        let (diff, files, mut omissions, choices) =
            self.review_material(candidate, &scrubber, &places)?;
        omissions.extend(choices.iter().map(privacy_line_description));
        if !omissions.is_empty() {
            return Ok(ScreenedPrompt::Withheld(omissions));
        }
        let evidence = verification["evidence"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let how = format!(
            "{}{}{}{}",
            verification["stamp"].as_str().unwrap_or(""),
            verification["note"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!(": {s}"))
                .unwrap_or_default(),
            if evidence.is_empty() {
                ""
            } else {
                ". Per-command results are attached as verification.json"
            },
            if self.verify_plan.full_local.is_empty() {
                ""
            } else {
                ". The configured Full verification will run on this candidate tree after an approving review"
            }
        );
        let history = if matches!(input.trigger, GapReviewTrigger::NamedCheck { .. }) {
            format!("This is review {n} of the same candidate. Read the previous review (review-{}.json) and reassess the open gaps using the attached check evidence. This is an evidence-only reassessment.", n - 1)
        } else if matches!(input.trigger, GapReviewTrigger::Automatic(_)) {
            format!("This is review {n} of the same candidate. Read the previous review (review-{}.json) and reassess the open gaps using the program-attached candidate files.", n - 1)
        } else if reply.is_some() {
            format!("This is review {n} of the same candidate. Read the previous review (review-{}.json) and the owner's gap decisions (owner-gap-reply.json). Reassess the open gaps using the evidence provided.", n - 1)
        } else if n > 1 {
            format!("This is review round {n}. The previous review is attached as review-{}.json; the writer closed its important findings (its words are in the summary above), and the package's commits sit on top of the base.", n - 1)
        } else {
            "This is the first review of the change; its commit sits on top of the base.".into()
        };
        let focus = if self.review_md.is_some() {
            "REVIEW.md as of the base commit is attached as REVIEW.base.md: apply it; it says what the owner wants flagged and what not."
        } else {
            "The base commit has no REVIEW.md: judge by the brief."
        };
        let summary = scrubber.text(summary, &places);
        let run = self.journal.read_value("run.json").ok_or_else(|| {
            GatewayError("Cannot read run.json for gap context eligibility.".into())
        })?;
        let review_template = if gap_files_enabled(&run) {
            REVIEW
        } else {
            REVIEW
                .split_once("\n<!-- gap-file-context -->")
                .map_or(REVIEW, |(legacy, _)| legacy)
        };
        let automatic_template;
        let review_template = if matches!(
            input.trigger,
            GapReviewTrigger::Automatic(_) | GapReviewTrigger::NamedCheck { .. }
        ) {
            automatic_template =
                review_template.replace("owner-gap-reply.json", "the owner reply attachment");
            automatic_template.as_str()
        } else {
            review_template
        };
        let mut text = render(
            review_template,
            &[
                ("step", step.to_string()),
                ("run", self.id.clone()),
                ("base", self.base.clone()),
                ("summary", summary),
                (
                    "unverified",
                    if unverified.is_empty() {
                        "nothing named".into()
                    } else {
                        unverified.join("; ")
                    },
                ),
                ("verification", how),
                ("history", history),
                ("focus", focus.to_string()),
                (
                    "wave",
                    if self.args.wave {
                        "End-to-end verification runs at wave integration. Missing local end-to-end evidence alone is not an important finding.\n".into()
                    } else {
                        String::new()
                    },
                ),
            ],
        );
        let brief = input_attachment(&self.brief, &places);
        let mut required = vec![
            ("change.diff".to_string(), diff.into_bytes()),
            ("brief".to_string(), brief),
        ];
        let ledger = findings_ledger(self.journal.events());
        let used_ids: Vec<_> = ledger
            .iter()
            .filter_map(|entry| entry["id"].as_str())
            .collect();
        if !used_ids.is_empty() {
            required.push((
                "used-finding-ids.json".into(),
                screen_attachment(&scrubber, json!(used_ids).to_string().into_bytes(), &places),
            ));
        }
        let open: Vec<_> = ledger
            .into_iter()
            .filter(|entry| {
                entry["history"]
                    .as_array()
                    .and_then(|history| history.last())
                    .is_some_and(|item| item["state"] != "closed")
            })
            .collect();
        if !open.is_empty() {
            required.push((
                "open-findings.json".into(),
                screen_attachment(&scrubber, json!(open).to_string().into_bytes(), &places),
            ));
        }
        if self.history.is_object() {
            required.push((
                "previous-package.json".into(),
                self.history.to_string().into_bytes(),
            ));
            let changes = self.git.changes(&self.seed, candidate)?;
            let unchanged: Vec<_> = self
                .git
                .changes(&self.base, &self.seed)?
                .into_iter()
                .map(|(_, path)| path)
                .filter(|path| !changes.iter().any(|(_, changed)| changed == path))
                .collect();
            let delta = json!({ "seed": self.seed, "candidate": candidate,
                "changedSinceSeed": changes.iter().map(|(status, path)| json!({ "status": status, "path": path })).collect::<Vec<_>>(),
                "inheritedUnchanged": unchanged });
            required.push(("source-delta.json".into(), delta.to_string().into_bytes()));
        }
        if !evidence.is_empty() {
            required.push((
                "verification.json".into(),
                self.review_verification(candidate, verification, evidence)?,
            ));
        }
        if let Some(r) = &self.review_md {
            required.push((
                "REVIEW.base.md".into(),
                screen_attachment(&scrubber, r.as_bytes().to_vec(), &places),
            ));
        }
        if n > 1 {
            let previous =
                std::fs::read(self.journal.file(&format!("reviews/review-{}.json", n - 1)));
            let prev = if matches!(input.trigger, GapReviewTrigger::NamedCheck { .. }) {
                previous.map_err(|error| {
                    GatewayError(format!("Cannot read previous review: {error}"))
                })?
            } else {
                previous.unwrap_or_default()
            };
            required.push((format!("review-{}.json", n - 1), prev));
        }
        if let Some(reply) = reply {
            let decisions: Vec<_> = reply
                .decisions
                .iter()
                .map(|decision| {
                    let gap = self
                        .gaps
                        .iter()
                        .find(|gap| gap.id == decision.id)
                        .expect("validated gap id");
                    let mut detail = json!({
                        "id": gap.id,
                        "what": gap.evidence.what,
                        "why": gap.evidence.why,
                        "option": decision.option.label(),
                    });
                    if decision.option == GapOption::Attach {
                        detail["material"] = json!(scrubber.text(&decision.material, &places));
                    }
                    detail
                })
                .collect();
            required.push((
                "owner-gap-reply.json".into(),
                json!({ "decisions": decisions }).to_string().into_bytes(),
            ));
        }
        let receipts = owner_receipts(self.journal.events(), Some(u64::from(n)))?;
        let owner = load_owner_context(&self.git, &receipts, &scrubber, &places)?;
        let mut gap_receipts = gap_context_receipts(self.journal.events(), round.n, candidate, n)?;
        if let Some(staged) = input.staged_gap_context {
            let invalid = || GatewayError("Invalid staged automatic gap context.".into());
            for item in staged.as_array().ok_or_else(invalid)? {
                let path = item["path"]
                    .as_str()
                    .filter(|p| valid_context_path(p))
                    .ok_or_else(invalid)?;
                let blob = item["blob"].as_str().ok_or_else(invalid)?;
                gap_receipts.push((path.to_string(), blob.to_string()));
            }
        }
        let gap_context = load_owner_context(&self.git, &gap_receipts, &scrubber, &places)?;
        let owner_bytes = owner
            .iter()
            .chain(&gap_context)
            .try_fold(0usize, |n, (_, text)| n.checked_add(text.len()))
            .ok_or_else(|| GatewayError("Invalid owner review context reservation.".into()))?;
        if owner_bytes > LIMIT_PROMPT / 2 {
            return fail("Invalid owner review context reservation.");
        }
        let mut explicit_bytes = 0usize;
        if !self.args.review_context.is_empty() {
            let limit = if owner.is_empty() && gap_context.is_empty() {
                LIMIT_PROMPT / 2
            } else {
                (LIMIT_PROMPT / 2).checked_sub(owner_bytes).ok_or_else(|| {
                    GatewayError("Invalid owner review context reservation.".into())
                })?
            };
            let explicit =
                review_context_with_limit(&self.git, candidate, &self.args.review_context, limit)
                    .map_err(|error| {
                        if (!owner.is_empty() || !gap_context.is_empty()) && error.0.starts_with("The review context exceeds ") {
                            GatewayError(format!(
                                "Explicit review context conflicts with the owner review context reservation ({} bytes).",
                                LIMIT_PROMPT / 2
                            ))
                        } else {
                            error
                        }
                    })?;
            for (number, (file, text)) in explicit.into_iter().enumerate() {
                explicit_bytes = explicit_bytes.checked_add(text.len()).ok_or_else(|| {
                    GatewayError("Invalid explicit review context reservation.".into())
                })?;
                if (!owner.is_empty() || !gap_context.is_empty())
                    && explicit_bytes
                        .checked_add(owner_bytes)
                        .is_none_or(|total| total > LIMIT_PROMPT / 2)
                {
                    return fail(format!(
                        "Explicit review context conflicts with the owner review context reservation ({} bytes).",
                        LIMIT_PROMPT / 2
                    ));
                }
                if self.claimed.contains(&file) {
                    required.push((file, input_attachment(&text, &places)));
                    continue;
                }
                let label = if scrubber.text(&file, &places) == file {
                    file
                } else {
                    format!("context-{}.txt", number + 1)
                };
                required.push((label, scrubber.text(&text, &places).into_bytes()));
            }
        }
        if !owner.is_empty() {
            text.push_str("\n\nOwner review context from checked candidates:");
            let mut label_number = 1usize;
            for (path, body) in &owner {
                let label = loop {
                    let label = format!("owner-context-{label_number}.txt");
                    label_number += 1;
                    if !required.iter().any(|(name, _)| name == &label)
                        && !files.iter().any(|(name, _)| name == &label)
                        && label != "writer-checks.json"
                    {
                        break label;
                    }
                };
                text.push_str(&format!("\n{label}: {path}"));
                required.push((label, body.as_bytes().to_vec()));
            }
        }
        if !gap_context.is_empty() {
            text.push_str("\n\nAutomatic gap context from the checked candidate:");
            let mut label_number = 1usize;
            for (path, body) in &gap_context {
                let label = loop {
                    let label = format!("gap-context-{label_number}.txt");
                    label_number += 1;
                    if !required.iter().any(|(name, _)| name == &label)
                        && !files.iter().any(|(name, _)| name == &label)
                        && label != "writer-checks.json"
                    {
                        break label;
                    }
                };
                text.push_str(&format!("\n{label}: {path}"));
                required.push((label, body.as_bytes().to_vec()));
            }
        }
        let run = self.journal.read_value("run.json").ok_or_else(|| {
            GatewayError("Cannot read run.json for automatic review context.".into())
        })?;
        let mut automatic: Vec<(String, String, Vec<u8>)> = Vec::new();
        let mut automatic_omissions: Vec<(String, String)> = Vec::new();
        let mut unsafe_count = 0u64;
        if run.get("automaticReviewContextVersion").is_some()
            && run.get("automaticReviewContext").is_none()
        {
            return fail("Missing automatic review context pin in run.json.");
        }
        if let Some(pin) = run.get("automaticReviewContext") {
            let invalid =
                || GatewayError("Invalid automatic review context pin in run.json.".into());
            let selected = pin
                .get("selected")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            let omitted = pin
                .get("omitted")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?;
            let limit = pin
                .get("limitBytes")
                .and_then(Value::as_u64)
                .ok_or_else(invalid)?;
            if limit != (LIMIT_PROMPT / 2) as u64
                || pin.get("targetTip").and_then(Value::as_str).is_none()
            {
                return Err(invalid());
            }
            unsafe_count = pin
                .get("unsafePathCount")
                .and_then(Value::as_u64)
                .ok_or_else(invalid)?;
            for item in omitted {
                let path = item
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|p| review_source::source_path(p))
                    .ok_or_else(invalid)?;
                let reason = item
                    .get("reason")
                    .and_then(Value::as_str)
                    .filter(|r| matches!(*r, "size" | "deleted" | "non-text" | "not-regular"))
                    .ok_or_else(invalid)?;
                automatic_omissions.push((path.to_string(), reason.to_string()));
            }
            let mut remaining =
                (LIMIT_PROMPT / 2).saturating_sub(explicit_bytes.saturating_add(owner_bytes));
            let mut pinned_remaining = LIMIT_PROMPT / 2;
            let mut full = false;
            let mut next_label = 1usize;
            for item in selected {
                let path = item
                    .get("path")
                    .and_then(Value::as_str)
                    .filter(|p| review_source::source_path(p))
                    .ok_or_else(invalid)?;
                let size = item
                    .get("bytes")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(invalid)?;
                pinned_remaining = pinned_remaining.checked_sub(size).ok_or_else(invalid)?;
                let (mode, kind, blob) =
                    self.git.entry_at(&self.base, path)?.ok_or_else(invalid)?;
                if !mode.starts_with("100") || kind != "blob" {
                    return Err(invalid());
                }
                let actual_size = self
                    .git
                    .run(&["cat-file", "-s", &blob])?
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| invalid())?;
                if actual_size != size {
                    return Err(invalid());
                }
                if self.args.review_context.iter().any(|p| p.as_str() == path)
                    || owner.iter().any(|(p, _)| p == path)
                    || gap_context.iter().any(|(p, _)| p == path)
                {
                    continue;
                }
                if full || size > remaining {
                    full = true;
                    automatic_omissions.push((path.to_string(), "size".into()));
                    continue;
                }
                remaining -= size;
                let bytes = self.git.show(&self.base, path)?.ok_or_else(invalid)?;
                if bytes.len() != size || std::str::from_utf8(&bytes).is_err() || bytes.contains(&0)
                {
                    return Err(invalid());
                }
                let label = loop {
                    let label = format!("frozen-context-{next_label}.txt");
                    next_label += 1;
                    if !required.iter().any(|(name, _)| name == &label)
                        && !files.iter().any(|(name, _)| name == &label)
                    {
                        break label;
                    }
                };
                let body = screen_attachment(&scrubber, bytes, &places);
                automatic.push((label, path.to_string(), body));
            }
        }
        self.append_named_gap_prompt(
            input.trigger,
            &mut text,
            &mut required,
            &files,
            &scrubber,
            &places,
        )?;
        // Drop the largest optional attachments first when the request is too large.
        let mut optional: Vec<(String, Vec<u8>)> = Vec::new();
        if let Some(checks) = self.review_writer_checks(previous_writer_review)? {
            optional.push(("writer-checks.json".into(), checks));
        }
        optional.extend(files);
        let mut dropped: Vec<String> = Vec::new();
        let mut compact_omissions = false;
        loop {
            let mut note = if dropped.is_empty() {
                String::new()
            } else {
                format!("\n\nNot attached for size: {}", dropped.join(", "))
            };
            if !automatic.is_empty() {
                note.push_str(&format!(
                    "\n\nAutomatic review context from base {}:",
                    self.base
                ));
                for (label, path, _) in &automatic {
                    let display = scrubber.text(path, &places).replace(['\r', '\n'], " ");
                    note.push_str(&format!("\n{label}: {display}"));
                }
            }
            let mut omission_note = String::new();
            for (path, reason) in &automatic_omissions {
                let display = scrubber.text(path, &places).replace(['\r', '\n'], " ");
                omission_note.push_str(&format!(
                    "\nAutomatic review context not attached ({reason}): {display}"
                ));
            }
            if unsafe_count > 0 {
                omission_note.push_str(&format!(
                    "\nAutomatic review context: {unsafe_count} unsafe paths omitted."
                ));
            }
            if compact_omissions {
                let short = format!("\nAutomatic review context omissions: {} paths and {} unsafe paths; see run.json for launch lists.", automatic_omissions.len(), unsafe_count);
                if short.len() < omission_note.len() {
                    omission_note = short;
                }
                if compose_prompt(&format!("{text}{omission_note}"), &required)?.len()
                    > prompt_limit
                {
                    omission_note.clear();
                }
            }
            note.push_str(&omission_note);
            let mut all = required.clone();
            all.extend(optional.iter().cloned());
            all.extend(
                automatic
                    .iter()
                    .map(|(label, _, body)| (label.clone(), body.clone())),
            );
            let prompt = compose_prompt(&format!("{text}{note}"), &all)?;
            if prompt.len() <= prompt_limit {
                return Ok(ScreenedPrompt::Prompt(prompt));
            }
            if !compact_omissions && (!automatic_omissions.is_empty() || unsafe_count > 0) {
                compact_omissions = true;
                continue;
            }
            if (!owner.is_empty() || !gap_context.is_empty()) && !automatic.is_empty() {
                let (_, path, _) = automatic.pop().expect("automatic context is nonempty");
                automatic_omissions.push((path, "size".into()));
                compact_omissions = false;
                continue;
            }
            if !optional.is_empty() {
                let largest = optional
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, (_, b))| b.len())
                    .map(|(i, _)| i)
                    .unwrap();
                dropped.push(optional.remove(largest).0);
                compact_omissions = false;
                continue;
            }
            if let Some((_, path, _)) = automatic.pop() {
                automatic_omissions.push((path, "size".into()));
                compact_omissions = false;
                continue;
            }
            let short = format!("\nAutomatic review context omissions: {} paths and {} unsafe paths; see run.json for launch lists.", automatic_omissions.len(), unsafe_count);
            let prompt = compose_prompt(&format!("{text}{short}"), &required)?;
            if prompt.len() <= prompt_limit {
                return Ok(ScreenedPrompt::Prompt(prompt));
            }
            return Ok(ScreenedPrompt::Prompt(compose_prompt(&text, &required)?));
        }
    }
}
