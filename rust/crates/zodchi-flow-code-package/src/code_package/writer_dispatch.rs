use super::review_repair_writer::{
    rr_writer_approved, rr_writer_receipt, RrWriterBinding, RrWriterReceipt,
};
use super::*;

// Resolve the expert against the reviewer already pinned for this run. This is
// the same candidate gate used at launch, including provider preflight.
pub(super) fn expert_pick(
    cfg: &Config,
    run: &Value,
    requested: Option<&str>,
) -> std::result::Result<Pick, String> {
    let args = args::parse(&run["inputs"]["args"])?;
    let mut table = models::table(cfg, Path::new(&args.repo), &args.models)?;
    let reviewer = &run["pair"][models::REVIEWER_ROLE];
    table.insert(
        models::REVIEWER_ROLE.into(),
        json!({ "candidates": [reviewer] }),
    );
    if let Some(requested) = requested {
        let parts: Vec<_> = requested.split_whitespace().collect();
        if parts.len() != 3 {
            return Err("model needs <provider> <model> <effort>".into());
        }
        if reviewer["provider"] == parts[0] && reviewer["model"] == parts[1] {
            return Err("the expert model is the same model as the reviewer".into());
        }
        table.insert(
            EXPERT_ROLE.into(),
            json!({ "candidates": [{
            "provider": parts[0], "model": parts[1], "effort": parts[2]
        }] }),
        );
    }
    let codex = if executor::flow_server(cfg).is_some() {
        Ok(())
    } else {
        models::local_codex_usable(cfg)
    };
    models::resolve(&table, &codex, EXPERT_ROLE, args.agent, &[]).map(|(writer, _, _)| writer)
}

pub(super) fn expert_rules(args: &Args) -> String {
    let mut rule = format!("\n\n{}", agent::NO_BUILD_RULE);
    if args.wave {
        rule.push(' ');
        rule.push_str(WAVE_WRITER_RULE);
    }
    RULES.replace("{{waveRules}}", &rule)
}

pub(super) fn agent_rules(wave: bool) -> String {
    if wave {
        AGENT_RULES.replace(
            agent::NO_BUILD_RULE,
            &format!("{} {WAVE_WRITER_RULE}", agent::NO_BUILD_RULE),
        )
    } else {
        AGENT_RULES.to_owned()
    }
}

pub(super) fn expert_preamble(
    template: &str,
    step: &str,
    id: &str,
    files: String,
    rules: &str,
    checks: &str,
    vars: Vec<(&str, String)>,
) -> String {
    let rules = format!("{rules}\n{checks}");
    let mut all = vec![
        ("step", step.to_string()),
        ("run", id.to_string()),
        ("files", files),
        ("rules", rules),
    ];
    all.extend(vars);
    render(template, &all)
}

pub(super) fn agent_boundary(files: &[String]) -> String {
    files
        .iter()
        .map(|p| format!("- {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn writer_turn_budget(pinned: bool, remaining: u32) -> String {
    if pinned {
        "This step has a pinned budget and no continuation turn limit.".to_string()
    } else {
        match remaining {
            0 => "This is the last allowed turn; no continuation turn follows.".to_string(),
            1 => "1 continuation turn remains after this one.".to_string(),
            count => format!("{count} continuation turns remain after this one."),
        }
    }
}

pub(super) fn agent_preamble(
    turn: &str,
    id: &str,
    boundary: &str,
    notes: &str,
    browser: &Value,
    args: &Args,
    plan: &verify::Plan,
) -> String {
    let checks = check_rules(args, plan);
    let rules = agent_rules(args.wave);
    let mut text = format!("Step: {turn} (code-package v1, run {id})\n\n{rules}\nAllowed files:\n{boundary}\n\n{checks}\n\n{notes}");
    if !plan.setup.is_empty() {
        text.push_str("\n\nThe engine completed the configured setup in this workspace.");
    }
    if let Some(variable) = browser["variable"].as_str() {
        text.push_str(&format!("\n\nThe pinned browser executable is available in the shell variable {variable}. Project tests choose headless mode."));
    }
    text
}

pub(super) fn writer_file_line(path: &str, blob: Option<&str>, note: &str) -> String {
    match blob {
        Some(blob) => format!("- {path}  blob {blob}{note}"),
        None => format!("- {path}  none (it does not exist)"),
    }
}

pub(super) fn writer_worktree_path(git: &Git, head: &str, path: &str) -> Result<PathBuf> {
    // On a checkout with core.symlinks=false, the file can look regular but actually hold a link's target.
    if !patch::no_links(&git.root, path) {
        return fail(format!(
            "{path}: a link or reparse point lies on its way, so it is not read"
        ));
    }
    if git.tracked_link(head, path)? {
        return fail(format!("{path}: Git keeps it as a link, so it is not read"));
    }
    Ok(git.root.join(path))
}

impl Run {
    pub(super) fn stop_blocked<T>(&mut self, step: &str, round: u32, patch: &Patch) -> Step<T> {
        self.out.insert(
            "stoppedAt".into(),
            json!(if step == "write" {
                "write".to_string()
            } else {
                step.split(' ').next().unwrap_or(step).to_string()
            }),
        );
        let q = if patch.questions.is_empty() {
            patch.summary.clone()
        } else {
            patch.questions.join(" | ")
        };
        self.out.insert("question".into(), json!(q));
        if self.args.agent {
            let checks = self
                .journal
                .events()
                .iter()
                .filter(|event| {
                    event["kind"] == "done"
                        && event["step"] == self.step
                        && event["attempt"].as_u64() == Some(u64::from(self.attempt(&self.step)))
                })
                .flat_map(|event| event["result"]["checks"].as_array().into_iter().flatten())
                .filter(|check| check["exitCode"].as_i64().is_some_and(|code| code != 0));
            for check in checks {
                let result = check["result"].as_str().unwrap_or("");
                let hint = if result.contains("ERR_MODULE_NOT_FOUND") {
                    Some("A recorded writer check reported ERR_MODULE_NOT_FOUND. Install the project's Node dependencies using its configured setup, then reply to the blocked writer before resuming, or use the candidate acceptance runner.")
                } else if result.lines().any(|line| {
                    line.split_once("browserType.launch:")
                        .is_some_and(|(_, diagnostic)| {
                            diagnostic
                                .trim_start()
                                .starts_with("Executable doesn't exist at ")
                        })
                }) {
                    Some("A recorded writer check reports a missing browser executable. Restore the configured executable, then reply to the blocked writer before resuming, or use the candidate acceptance runner.")
                } else {
                    None
                };
                if let Some(hint) = hint {
                    self.out.insert("prerequisiteHint".into(), json!(hint));
                    break;
                }
            }
        }
        self.out.insert("status".into(), json!("waiting"));
        self.keep_claim = true;
        let waiting_step = if self.args.agent {
            self.step.clone()
        } else {
            step.to_string()
        };
        let step = waiting_step.as_str();
        let attempt = self.attempt(step);
        if self.journal.last("waiting", step, attempt).is_none() {
            let event = self.journal.append(json!({
                "kind": "waiting", "step": step, "round": round, "attempt": attempt,
                "question": q, "questionCount": patch.questions.len(),
            }));
            self.infra(step, event)?;
        }
        Err(Halt)
    }

    pub(super) fn record_saved_write(
        &mut self,
        turn: &str,
        round: u32,
        mut handle: Value,
        workspace_digest: Option<String>,
    ) -> Step<()> {
        let attempt = self.attempt(turn);
        if self.journal.last("writer saved", turn, attempt).is_some() {
            return Ok(());
        }
        let receipt = self
            .journal
            .last("done", turn, attempt)
            .expect("saved write has a writer result");
        handle["runId"] = json!(self.id);
        handle["step"] = json!(turn);
        handle["attempt"] = json!(attempt);
        handle["round"] = json!(round);
        handle["resultSeq"] = receipt["seq"].clone();
        let recorded = self.journal.append(json!({
            "kind": "writer saved", "step": turn, "round": round, "attempt": attempt,
            "savedWrite": handle, "workspaceDigest": workspace_digest,
        }));
        self.infra(turn, recorded)
    }

    /// One writer turn: the prompt from its template, the brief, the claimed files and `extra` attachments; the
    /// answer is a patch by this version's schema.
    pub(super) fn writer_turn(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
    ) -> Step<Patch> {
        self.writer_turn_inner(step, round, template, vars, extra, failed_tree, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn writer_turn_inner(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
        expert: Option<&Value>,
    ) -> Step<Patch> {
        self.writer_turn_with_repair(
            step,
            round,
            template,
            vars,
            extra,
            failed_tree,
            expert,
            None,
        )
        .map(|(patch, _)| patch)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn writer_turn_with_repair(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        mut extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
        expert: Option<&Value>,
        repair: Option<&RrWriterBinding<'_>>,
    ) -> Step<(Patch, Option<RrWriterReceipt>)> {
        self.step = step.to_string();
        if matches!(step, "write" | "expert round") && self.history.is_object() {
            extra.push((
                "previous-package.json".into(),
                self.history.to_string().into_bytes(),
            ));
        }
        if self.args.agent && expert.is_none() && !step.starts_with("privacy revise ") {
            return if repair.is_some() {
                self.agent_turn_inner(step, round, vars, extra, repair)
            } else {
                self.agent_turn(step, round, vars, extra)
                    .map(|patch| (patch, None))
            };
        }
        // A recorded answer or request is replayed or polled before anything is read from the live work tree.
        let attempt = self.attempt(step);
        let recorded =
            self.done(step).is_some() || !self.journal.all("intent", step, attempt).is_empty();
        let built = if recorded {
            Ok(ScreenedPrompt::Prompt(String::new()))
        } else {
            (|| -> Result<ScreenedPrompt> {
                let scrubber = Scrubber::new(&self.cfg)?;
                let places = self.private_places();
                let writer_files = if let Some(binding) = repair {
                    let mut paths: Vec<_> = binding.claimed.keys().cloned().collect();
                    paths.extend(rr_writer_approved(&self.journal, binding)?);
                    paths
                } else {
                    self.writer_files(round)
                };
                let (files, attached, mut omissions) = if let Some(binding) = repair {
                    let mut lines = Vec::new();
                    let mut attached = Vec::new();
                    let mut omissions = Vec::new();
                    for (index, path) in writer_files.iter().enumerate() {
                        if let Some((_, reason)) = scrubber.input_withholdings(path).next() {
                            omissions.push(format!(
                                "claimed file #{} (file name, {})",
                                index + 1,
                                reason.reason()
                            ));
                            continue;
                        }
                        let Some((mode, kind, id)) = self.git.entry_at(binding.tree, path)? else {
                            lines.push(writer_file_line(path, None, ""));
                            continue;
                        };
                        if (mode != "100644" && mode != "100755") || kind != "blob" {
                            return fail("Invalid repair writer tree entry.");
                        }
                        let bytes = self.git.show(binding.tree, path)?.ok_or_else(|| {
                            GatewayError("Missing repair writer tree blob.".into())
                        })?;
                        let withheld = if bytes.contains(&0) {
                            Vec::new()
                        } else {
                            withheld_input_lines(&scrubber, &bytes, &self.allowed_input_digests)
                        };
                        let (bytes, note) = if withheld.is_empty() {
                            (bytes, "")
                        } else {
                            let preview = if self.step.starts_with("privacy revise ") {
                                privacy_preview(&self.id, path, &bytes, &withheld)?
                            } else {
                                Scrubber::redact_lines(&String::from_utf8_lossy(&bytes), &withheld)
                                    .into_bytes()
                            };
                            (preview, " (screened preview. Use only visible text in exact old fragments. \
                            Give complete replacement content to remove or replace withheld lines.)")
                        };
                        lines.push(writer_file_line(path, Some(&id), note));
                        attached.push((path.clone(), bytes));
                    }
                    (lines.join("\n"), attached, omissions)
                } else {
                    self.files_view(&scrubber, failed_tree, &writer_files)?
                };
                omissions.extend(self.withheld_brief(&scrubber));
                if !omissions.is_empty() {
                    return Ok(ScreenedPrompt::Withheld(omissions));
                }
                let mut check_text = check_rules(&self.args, &self.verify_plan);
                if expert.is_some() {
                    check_text = check_text.replace("the brief may say what they are; the engine does not pass their command lines", "screened command descriptions may appear in the failure history");
                }
                let text = expert_preamble(
                    template,
                    step,
                    &self.id,
                    files,
                    &expert_rules(&self.args),
                    &check_text,
                    vars,
                );
                let brief = input_attachment(&self.brief, &places);
                let mut attachments = vec![("brief".to_string(), brief)];
                attachments.extend(extra);
                attachments.extend(attached);
                compose_prompt(&text, &attachments).map(ScreenedPrompt::Prompt)
            })()
        };
        let prompt = match built {
            Ok(ScreenedPrompt::Prompt(prompt)) => prompt,
            Ok(ScreenedPrompt::Withheld(locations)) => {
                return self.stop_screening(
                    step,
                    "The brief or claimed working files contain material that would be withheld",
                    &locations,
                );
            }
            Err(e) => {
                if repair.is_some() {
                    return self.rr_writer_evidence(step, Err(e));
                }
                // A binary claimed file cannot be shown to the expert.
                self.out
                    .insert("stoppedAt".into(), json!(format!("context at {step}: {e}")));
                return Err(Halt);
            }
        };
        let writer = self.writer.clone();
        let data = if let Some(answer) = expert {
            let pick = Pick::from_json(&answer["expertModel"]);
            let seq = answer["seq"].as_u64().unwrap_or(0);
            let result = self.call_check_expert(step, round, &pick, prompt, seq, |v| {
                patch::parse(v).map(|_| ())
            });
            self.call_result(step, round, result)?
        } else {
            self.ask(
                step,
                round,
                WRITER_GATEWAY_ROLE,
                &writer,
                &schema(self.patch_schema),
                prompt,
                None,
                |v| patch::parse(v).map(|_| ()),
            )?
        };
        let receipt = if let Some(binding) = repair {
            let result = rr_writer_receipt(&self.journal, binding, step, attempt, &data);
            Some(self.rr_writer_evidence(step, result)?)
        } else {
            None
        };
        let p = patch::parse(&data).expect("validated");
        if p.status == "done" && !p.changes.is_empty() {
            let mut paths = Vec::new();
            let mut baseline = Map::new();
            for change in &p.changes {
                for path in std::iter::once(&change.path)
                    .chain(change.from.iter())
                    .filter(|path| patch::plain(path))
                {
                    if !paths.contains(path) {
                        paths.push(path.clone());
                    }
                }
                let original = change.from.as_ref().unwrap_or(&change.path);
                if patch::plain(original) {
                    baseline.insert(original.clone(), json!(change.base_blob));
                }
            }
            self.record_saved_write(
                step,
                round,
                json!({ "paths": paths, "baselineBlobs": baseline }),
                None,
            )?;
        }
        for q in &p.questions {
            if !self.questions.contains(q) {
                self.questions.push(q.clone());
            }
        }
        if !self.questions.is_empty() {
            self.out.insert("questions".into(), json!(self.questions));
        }
        Ok((p, receipt))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn ask(
        &mut self,
        step: &str,
        round: u32,
        role: &str,
        pick: &Pick,
        schema: &Value,
        mut prompt: String,
        writer_workspace: Option<&Path>,
        validate: impl Fn(&Value) -> std::result::Result<(), String>,
    ) -> Step<Value> {
        self.step = step.to_string();
        let attached = self.attach_remarks(step, round, role, &mut prompt);
        self.infra(step, attached)?;
        let call = gateway::Call {
            id: &self.id,
            step,
            round,
            role,
            pick,
            schema,
            prompt,
            writer_workspace,
        };
        let browser = if writer_workspace.is_some() {
            Some(&self.browser)
        } else {
            None
        };
        let owner_private_places: Vec<_> = ["configuredPath", "path"]
            .into_iter()
            .filter_map(|key| self.browser[key].as_str().filter(|path| !path.is_empty()))
            .map(|path| (path.to_string(), "<browser>"))
            .collect();
        let result = if role == WRITER_GATEWAY_ROLE || role == agent::ROLE {
            gateway::ask_budgeted_writer(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                browser,
                &owner_private_places,
                validate,
            )
        } else {
            gateway::ask_budgeted(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                browser,
                &owner_private_places,
                validate,
            )
        };
        self.call_result(step, round, result)
    }
}
