use super::*;

pub(super) fn check_fix_choices(action: CheckFixAction) -> Vec<Choice> {
    let (name, argument) = match action {
        CheckFixAction::WaitForFix { max } => ("fix", Some((1, max))),
        CheckFixAction::WaitForExpert => ("expert", None),
        _ => return vec![],
    };
    let field = |name: &str, description: &str| Field {
        name: name.into(),
        description: description.into(),
        kind: FieldType::Text,
        required: false,
        repeated: false,
    };
    let mut fields = Vec::new();
    if name == "expert" {
        fields.push(field("model", "provider model effort"));
    }
    fields.push(field("direction", "one sentence"));
    vec![Choice {
        name: name.into(),
        description: format!("Choose {name}"),
        argument,
        fields,
    }]
}

pub fn check_fix_decision(
    used: u32,
    configured: u32,
    granted: u32,
    wave: bool,
    expert_used: bool,
    reply: Option<&str>,
) -> (
    CheckFixAction,
    Option<std::result::Result<CheckFixReply, String>>,
) {
    use CheckFixAction::*;
    let action = if !expert_used && used < 3.min(configured.saturating_add(granted)) {
        RunWriter
    } else if wave {
        Stop
    } else if expert_used {
        WaitForClose
    } else if used < 3 {
        WaitForFix { max: 3 - used }
    } else {
        WaitForExpert
    };
    let parsed = reply.map(|raw| {
        match action {
            Stop => return Err("Wave packages stop without an owner fix question.".into()),
            RunWriter => return Err("The writer still has authorized fixes.".into()),
            WaitForClose => {
                return Err("The expert fix was used; close or redefine the package.".into())
            }
            WaitForFix { .. }
                if raw
                    .split_whitespace()
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case("expert")) =>
            {
                return Err(
                    "The expert fix is available only after three writer fixes have failed.".into(),
                )
            }
            WaitForExpert
                if raw
                    .split_whitespace()
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case("fix")) =>
            {
                return Err("The three writer fixes for this check episode have been used.".into())
            }
            _ => {}
        }
        let form = AnswerForm {
            choices: check_fix_choices(action),
            command: vec![],
            flags: vec![],
            close_command: None,
        };
        let text = if raw.trim().eq_ignore_ascii_case("expert") {
            raw.trim()
        } else {
            raw
        };
        let answer = form
            .parse(text.as_bytes(), usize::MAX, usize::MAX)
            .map_err(|e| match action {
                WaitForFix { max } => format!("Use fix <1..{max}>: {}", e.0),
                _ => format!("Use expert: {}", e.0),
            })?;
        let get = |name: &str| {
            answer
                .fields
                .get(name)
                .and_then(|v| v.first())
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Ok(if answer.choice == "fix" {
            CheckFixReply::Grant {
                turns: answer.argument.expect("fix argument"),
                direction: get("direction"),
            }
        } else {
            CheckFixReply::Expert {
                model: get("model"),
                direction: get("direction"),
            }
        })
    });
    (action, parsed)
}

pub(super) fn check_fix_snapshot(
    run: &Value,
    waiting: &Value,
    reply: Option<&str>,
) -> (
    CheckFixAction,
    Option<std::result::Result<CheckFixReply, String>>,
) {
    let used = waiting["fixesUsed"]
        .as_u64()
        .unwrap_or(0)
        .min(u64::from(u32::MAX)) as u32;
    let args = args::parse(&run["inputs"]["args"]).ok();
    let configured = args.as_ref().map_or(used, |args| args.fixes);
    let granted = waiting["fixesGranted"]
        .as_u64()
        .map(|v| v.min(u64::from(u32::MAX)) as u32)
        .unwrap_or_else(|| used.saturating_sub(configured));
    let wave = args.as_ref().is_some_and(|args| args.wave);
    check_fix_decision(
        used,
        configured,
        granted,
        wave,
        waiting["expertUsed"] == true,
        reply,
    )
}

/// The checks are named by source and number in the prompt, since a command may contain private material.
pub(super) fn check_rules(args: &Args, plan: &verify::Plan) -> String {
    let list = |v: &[String]| {
        v.iter()
            .map(|x| format!("{x:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut cmds: Vec<String> = (1..=plan.checks.len())
        .map(|i| format!("{} #{i}", plan.check_source))
        .collect();
    cmds.extend((1..=plan.verify.len()).map(|i| format!("{} #{i} (verify)", plan.verify_source)));
    render(
        CHECK_RULES,
        &[
            (
                "protect",
                if args.protect.is_empty() {
                    String::new()
                } else {
                    format!(", or under {}", list(&args.protect))
                },
            ),
            (
                "allowed",
                if args.allow_check_changes.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", except {}, which the lead allowed",
                        list(&args.allow_check_changes_display)
                    )
                },
            ),
            (
                "checks",
                if cmds.is_empty() {
                    "none are given, so nothing is verified by running".into()
                } else {
                    format!("{} (the brief may say what they are; the engine does not pass their command lines)", cmds.join(", "))
                },
            ),
        ],
    )
}

impl Run {
    pub(super) fn check_fix_history(
        &self,
        history: &[(Option<String>, Value)],
        direction: Option<&str>,
    ) -> Result<String> {
        let scrubber = Scrubber::new(&self.cfg)?;
        let logs = self.journal.file("logs");
        let count: usize = history
            .iter()
            .map(|(_, result)| result["evidence"].as_array().map_or(0, Vec::len))
            .sum();
        let budget = (24 * 1024 / count.max(1)).min(4096);
        let mut lines = Vec::new();
        for (step, result) in history {
            let mut places = self.private_places();
            if let Some(checkout) = result["checkout"].as_str() {
                places.push((checkout.to_string(), "<candidate>"));
            }
            if let Some(step) = step {
                lines.push(step.clone());
                if let Some(summary) = self
                    .done(step)
                    .and_then(|done| done["summary"].as_str().map(str::to_owned))
                {
                    let summary = scrubber.text(&summary, &places);
                    lines.push(
                        summary
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(512)
                            .collect(),
                    );
                }
            } else {
                lines.push("Initial failed checks:".into());
            }
            let evidence = result["evidence"].as_array().cloned().unwrap_or_default();
            for (i, entry) in evidence
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry["exitCode"] != 0)
            {
                let command: String = scrubber
                    .text(entry["command"].as_str().unwrap_or(""), &places)
                    .chars()
                    .take(512)
                    .collect();
                let output = entry["log"]
                    .as_str()
                    .map(Path::new)
                    .filter(|path| path.starts_with(&logs))
                    .map(|path| {
                        checks::review_output(path, budget, |text| scrubber.text(text, &places))
                    })
                    .unwrap_or_else(|| "[log unavailable]".into());
                let exit = if entry["exitCode"].is_null() {
                    "none".into()
                } else {
                    entry["exitCode"].to_string()
                };
                lines.push(format!(
                    "{} exit {exit}\nCommand: {command}\n{output}",
                    checks::name(&evidence, i)
                ));
            }
        }
        if let Some(direction) = direction {
            lines.push(format!(
                "Owner direction: {}",
                scrubber.text(direction, &self.private_places())
            ));
        }
        Ok(lines.join("\n\n"))
    }

    /// The checks of round n, with the configured fixes and any additional owner grants.
    pub(super) fn checked(&mut self, n: u32, privacy_cycle: u32) -> Step<Value> {
        let checks_step = if privacy_cycle == 0 {
            format!("checks {n}")
        } else {
            format!("privacy {n}.{privacy_cycle} checks")
        };
        let mut res = self.run_checks(&checks_step, n, None)?;
        let grants: Vec<Value> = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "writer grant"
                    && event["grantType"] == "check fixes"
                    && event["round"] == n
                    && event["privacyCycle"].as_u64().unwrap_or(0) == u64::from(privacy_cycle)
            })
            .cloned()
            .collect();
        let mut history = vec![(None, res.clone())];
        let mut used = 0u32;
        let mut granted = 0u32;
        while res["ok"] != true {
            let checkpoint = if used == 0 {
                checks_step.clone()
            } else {
                format!("{checks_step}.{used}")
            };
            let wait = self.journal.events().iter().rev().find(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == CHECK_FIX_LIMIT
                    && event["step"] == checkpoint
                    && event["round"] == n
                    && event["privacyCycle"].as_u64().unwrap_or(0) == u64::from(privacy_cycle)
                    && event["fixesUsed"] == used
            });
            if wait.is_some_and(|event| event["fixesGranted"].is_null()) {
                granted = granted.max(used.saturating_sub(self.args.fixes));
            }
            let grant = grants.iter().find(|event| {
                event["step"] == checkpoint
                    && event["fixesUsed"] == used
                    && (event["questionSeq"].is_null()
                        || wait.is_some_and(|w| event["questionSeq"] == w["seq"]))
            });
            if let Some(grant) = grant {
                granted = granted.saturating_add(
                    grant["turns"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(u64::from(u32::MAX)) as u32,
                );
            }
            let f = used.saturating_add(1);
            let check_name = format!("{checks_step}.{f}");
            let fix_name = if privacy_cycle == 0 {
                format!("fix {n}.{f}")
            } else {
                format!("privacy {n}.{privacy_cycle} fix {f}")
            };
            let completed = self.done(&check_name).is_some();
            let beyond_cap = check_fix_decision(used, u32::MAX, 0, false, false, None).0
                == CheckFixAction::WaitForExpert;
            if beyond_cap && completed && self.done(&fix_name).is_none() {
                self.keep_claim = true;
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("legacy check fix recovery at {fix_name}")),
                );
                self.out.insert(
                    "next".into(),
                    json!("Settle the old attempt and close or redefine the package."),
                );
                return Err(Halt);
            }
            if beyond_cap && !completed {
                let begun = self.journal.events().iter().any(|event| {
                    (event["step"] == fix_name
                        || event["step"] == format!("apply {fix_name}")
                        || event["step"] == check_name)
                        && (event["kind"] == "intent"
                            || event["kind"] == "done"
                            || event["kind"] == "writer prepared"
                            || event["kind"] == "writer turn started")
                });
                if begun {
                    self.keep_claim = true;
                    self.out.insert(
                        "stoppedAt".into(),
                        json!(format!("legacy check fix recovery at {fix_name}")),
                    );
                    self.out.insert(
                        "next".into(),
                        json!("Settle the old attempt and close or redefine the package."),
                    );
                    return Err(Halt);
                }
            }
            if !completed
                && check_fix_decision(used, self.args.fixes, granted, self.args.wave, false, None).0
                    != CheckFixAction::RunWriter
            {
                break;
            }
            // The writer sees each failed command by its source and number, and the end of its log without the
            // private folders and without lines that may hold a credential; the raw logs stay in the journal.
            let evidence = res["evidence"].as_array().cloned().unwrap_or_default();
            let mut places = self.private_places();
            if let Some(export) = res["checkout"].as_str() {
                places.push((export.to_string(), "<tmp>"));
            }
            let failures: Vec<String> = evidence
                .iter()
                .enumerate()
                .filter(|(_, e)| e["exitCode"] != json!(0))
                .map(|(i, e)| {
                    format!(
                        "{} exit {}{}\n```\n{}\n```",
                        checks::name(&evidence, i),
                        if e["exitCode"].is_null() {
                            "none".into()
                        } else {
                            e["exitCode"].to_string()
                        },
                        e["note"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(|s| format!(" ({})", checks::sanitize(s, &places)))
                            .unwrap_or_default(),
                        checks::sanitize(
                            &checks::tail(e["log"].as_str().unwrap_or(""), 8 * 1024),
                            &places
                        )
                    )
                })
                .collect();
            let step = fix_name;
            let direction = grant
                .and_then(|event| event["fixDirection"].as_str())
                .map(|text| format!("Owner direction: {text}"));
            let mut failure_text = failures.join("\n\n");
            if let Some(direction) = direction {
                failure_text.push_str("\n\n");
                failure_text.push_str(&direction);
            }
            let fix = self.writer_turn(
                &step,
                n,
                FIX,
                vec![("failures", failure_text)],
                vec![],
                res["tree"].as_str(),
            )?;
            if fix.status != "done" {
                return self.stop_blocked(&step, n, &fix);
            }
            self.apply_step(&format!("apply {step}"), n, &fix)?;
            self.set_changed();
            let next = self.run_checks(&format!("{checks_step}.{f}"), n, None)?;
            history.push((Some(step.clone()), next.clone()));
            let failure_shape = |result: &Value| -> Vec<_> {
                let mut places = places.clone();
                if let Some(export) = result["checkout"].as_str() {
                    places.push((export.to_string(), "<tmp>"));
                }
                result["evidence"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|e| e["exitCode"] != 0)
                    .map(|e| {
                        (
                            e["command"].clone(),
                            e["exitCode"].clone(),
                            checks::sanitize(
                                &checks::tail(e["log"].as_str().unwrap_or(""), 8192),
                                &places,
                            ),
                        )
                    })
                    .collect()
            };
            if self.args.budget().is_some()
                && next["ok"] == false
                && next["tree"].is_string()
                && next["tree"] == res["tree"]
                && failure_shape(&next) == failure_shape(&res)
            {
                res = next;
                res["noProgress"] = json!(true);
                break;
            }
            res = next;
            if res["ok"] != true {
                used = f;
            }
        }
        let mut expert_used = false;
        let checkpoint = if used == 0 {
            checks_step.clone()
        } else {
            format!("{checks_step}.{used}")
        };
        if res["ok"] != true
            && res["noProgress"] != true
            && !self.args.wave
            && check_fix_decision(used, self.args.fixes, granted, false, false, None).0
                == CheckFixAction::WaitForExpert
        {
            let answer = self
                .journal
                .events()
                .iter()
                .rev()
                .find(|event| {
                    event["kind"] == "rerun"
                        && event["answerType"] == CHECK_FIX_LIMIT
                        && event["ownerAnswer"] == "expert"
                        && event["step"] == checkpoint
                        && event["round"] == n
                        && event["fixesUsed"] == used
                        && event["privacyCycle"].as_u64().unwrap_or(0) == u64::from(privacy_cycle)
                        && self.journal.events().iter().any(|wait| {
                            wait["kind"] == "waiting"
                                && wait["reason"] == CHECK_FIX_LIMIT
                                && wait["step"] == checkpoint
                                && wait["seq"] == event["questionSeq"]
                        })
                })
                .cloned();
            if let Some(answer) = answer {
                let expert_step = if privacy_cycle == 0 {
                    format!("expert fix {n}")
                } else {
                    format!("privacy {n}.{privacy_cycle} expert fix")
                };
                let recorded = self
                    .journal
                    .events()
                    .iter()
                    .any(|event| event["kind"] == "intent" && event["step"] == expert_step)
                    || self.done(&expert_step).is_some();
                let failure_text = if recorded {
                    String::new()
                } else {
                    let built =
                        self.check_fix_history(&history, answer["expertDirection"].as_str());
                    self.infra(&expert_step, built)?
                };
                let expert = self.writer_turn_inner(
                    &expert_step,
                    n,
                    EXPERT_FIX,
                    vec![("failures", failure_text)],
                    vec![],
                    res["tree"].as_str(),
                    Some(&answer),
                )?;
                if expert.status == "done" {
                    self.apply_step(&format!("apply {expert_step}"), n, &expert)?;
                    self.set_changed();
                }
                res = self.run_checks(&format!("{checks_step}.expert"), n, None)?;
                expert_used = true;
            }
        }
        if res["ok"] != true && res["noProgress"] != true && !self.args.wave {
            if let (Some(project), Some(tree)) = (&self.project, res["tree"].as_str()) {
                // A grant can change this tree in the same round; keep each
                // waiting snapshot separate from the final round ref.
                let waiting_id = if privacy_cycle == 0 {
                    format!("{}/check-fixes/{n}", self.id)
                } else {
                    format!("{}/privacy-{n}-{privacy_cycle}/check-fixes/{n}", self.id)
                };
                let pin = candidate::pin(
                    project,
                    &self.git,
                    &waiting_id,
                    used.saturating_add(u32::from(expert_used)),
                    &self.base,
                    tree,
                    &self.args.label,
                );
                let mut retained = self.infra("pin candidate", pin)?;
                retained["round"] = json!(n);
                self.out.insert("candidate".into(), retained);
            }
            let evidence = res["evidence"].as_array().cloned().unwrap_or_default();
            let failures: Vec<String> = evidence
                .iter()
                .enumerate()
                .filter(|(_, e)| e["exitCode"] != 0)
                .map(|(i, e)| {
                    format!(
                        "{} exit {}",
                        checks::name(&evidence, i),
                        if e["exitCode"].is_null() {
                            "none".to_string()
                        } else {
                            e["exitCode"].to_string()
                        }
                    )
                })
                .collect();
            let step = if expert_used {
                format!("{checks_step}.expert")
            } else if used == 0 {
                checks_step.clone()
            } else {
                format!("{checks_step}.{used}")
            };
            let fix_word = if used == 1 { "fix" } else { "fixes" };
            let action = check_fix_decision(
                used,
                self.args.fixes,
                granted,
                self.args.wave,
                expert_used,
                None,
            )
            .0;
            let prior = self
                .journal
                .events()
                .iter()
                .rev()
                .find(|event| {
                    event["kind"] == "waiting"
                        && event["reason"] == CHECK_FIX_LIMIT
                        && event["step"] == step
                        && event["fixesGranted"] == granted
                })
                .cloned();
            let (model, model_note) = if action == CheckFixAction::WaitForExpert {
                if let Some(waiting) = &prior {
                    (
                        waiting["expertModel"].clone(),
                        waiting["modelNote"].as_str().unwrap_or("").to_string(),
                    )
                } else {
                    let run = self.journal.read_value("run.json").unwrap_or(Value::Null);
                    match expert_pick(&self.cfg, &run, None) {
                        Ok(pick) => (pick.to_json(), format!("Proposed expert: hardWriter {} {} {}.", pick.provider, pick.model, pick.effort)),
                        Err(why) => (Value::Null, format!("No proposed hardWriter model is available: {why}. Specify model in the answer.")),
                    }
                }
            } else {
                (Value::Null, String::new())
            };
            let instruction = match action {
                CheckFixAction::WaitForFix { max: 1 } => "Reply fix 1 for an additional fix, optionally followed by direction: <one sentence>, or close the run.".to_string(),
                CheckFixAction::WaitForFix { max } => format!("Reply fix 1 to fix {max} for additional fixes, optionally followed by direction: <one sentence>, or close the run."),
                CheckFixAction::WaitForExpert => format!("{model_note} Reply expert for one expert fix, optionally followed by model: <provider model effort> and direction: <one sentence>, or close the run."),
                _ => "The expert fix also failed. Close or redefine the package.".to_string(),
            };
            let question = format!(
                "Checks are still failing after {used} {fix_word}: {}. {instruction}",
                failures.join("; ")
            );
            self.out.insert("status".into(), json!("waiting"));
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("{CHECK_FIX_LIMIT} at {step}")),
            );
            self.out.insert("question".into(), json!(question));
            self.keep_claim = true;
            if !self.journal.last_event().is_some_and(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == CHECK_FIX_LIMIT
                    && event["step"] == step
                    && event["fixesGranted"] == granted
                    && event["expertUsed"] == expert_used
            }) {
                let model_note = if action == CheckFixAction::WaitForExpert {
                    json!(model_note)
                } else {
                    Value::Null
                };
                let recorded = self.journal.append(json!({ "kind": "waiting", "step": step, "round": n, "attempt": self.attempt(&step), "reason": CHECK_FIX_LIMIT, "fixesUsed": used, "fixesGranted": granted, "privacyCycle": privacy_cycle, "expertUsed": expert_used, "expertModel": model, "modelNote": model_note, "question": question }));
                self.infra(&step, recorded)?;
            }
            return Err(Halt);
        }
        Ok(res)
    }

    /// One run of the checks on the candidate tree: the parent commit with the claimed paths from the work tree,
    /// exported to the repository's shared check checkout. The cheap checks first, then verify once they pass.
    ///
    /// The candidate tree, whatever brought it into the work tree, must leave the protected checks of the base as they
    /// were (content, mode, existence), except those args.allowCheckChanges names; else the package stops before
    /// review. An interrupted attempt reuses its saved command results and continues in the same checkout when
    /// available. An uncertain result or a replaced checkout that pending commands need requires a new attempt.
    pub(super) fn run_checks(
        &mut self,
        step: &str,
        round: u32,
        full_tree: Option<&str>,
    ) -> Step<Value> {
        self.step = step.to_string();
        if let Some(d) = self.done(step) {
            if self.levels.is_some() && d["refused"] != "protected" {
                let selected = self.integration_plan(step, round, d["tree"].as_str().unwrap_or(""));
                let (plan, _) = self.infra(step, selected)?;
                if d["integration"]["plan"] != plan {
                    return self.infra(
                        step,
                        fail("The completed checks do not match the saved integration plan."),
                    );
                }
                if full_tree.is_none() {
                    let pinned = verify::levels::pre_review::pin_pre_review(
                        &mut self.journal,
                        self.levels.as_ref().expect("managed verification"),
                        step,
                        round,
                        &plan,
                    );
                    if let Some(selection) = self.infra(step, pinned)? {
                        let receipts: Vec<_> = d["evidence"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|row| row["source"] == checks::PRE_REVIEW_SOURCE)
                            .collect();
                        if receipts.len() != selection.checks.len()
                            || receipts.iter().zip(&selection.checks).any(|(row, check)| {
                                row["checkId"] != check.id
                                    || row["command"] != check.cmd
                                    || row["timeoutSec"] != check.timeout_sec
                                    || row.get("exitCode").is_none()
                            })
                        {
                            return self.infra(
                                step,
                                fail("The completed checks lack matching pre-review receipts."),
                            );
                        }
                        let evidence = d["evidence"].as_array().cloned().unwrap_or_default();
                        if d["ok"].as_bool() != Some(checks::passed(&evidence)) {
                            return self.infra(
                                step,
                                fail("The completed checks verdict disagrees with its evidence."),
                            );
                        }
                    }
                }
            }
            return self.checks_result(step, d);
        }
        let scratch = self.journal.file("tmp");
        let tree = match full_tree {
            Some(tree) => tree.to_string(),
            None => {
                let tree = self
                    .git
                    .candidate_tree(&self.head, &self.claimed, &self.exec, &scratch);
                self.infra(step, tree)?
            }
        };
        let changed = self.git.changes(&self.seed, &tree);
        let changed = self.infra(step, changed)?;
        let protected: Vec<String> = changed
            .into_iter()
            .filter(|(status, p)| {
                (status != "A" || args::is_project_configuration(p))
                    && is_protected(&self.args, p)
                    && !self.args.allow_check_changes.contains(&p.to_lowercase())
            })
            .map(|(_, p)| p)
            .collect();
        if !protected.is_empty() {
            let result = json!({ "ok": false, "tree": tree, "evidence": [], "refused": "protected", "paths": protected });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return self.checks_result(step, result);
        }
        let full = full_tree.is_some();
        let integration = if self.levels.is_some() {
            let selected = self.integration_plan(step, round, &tree);
            Some(self.infra(step, selected)?)
        } else {
            None
        };
        let pre_review = if !full {
            if let Some((plan, _)) = &integration {
                let pinned = verify::levels::pre_review::pin_pre_review(
                    &mut self.journal,
                    self.levels.as_ref().expect("managed verification"),
                    step,
                    round,
                    plan,
                );
                self.infra(step, pinned)?
            } else {
                None
            }
        } else {
            None
        };
        let integration_checks = integration.as_ref().map(|(_, commands)| {
            if self.args.wave {
                &[][..]
            } else {
                commands.as_slice()
            }
        });
        let has_commands = if full {
            !self.verify_plan.full_local.is_empty()
        } else {
            let has_verify = match integration_checks {
                Some(commands) => !commands.is_empty(),
                None => !self.verify_plan.verify.is_empty(),
            };
            !self.verify_plan.checks.is_empty()
                || has_verify
                || pre_review.as_ref().is_some_and(|p| !p.checks.is_empty())
        };
        if !has_commands {
            let result = json!({ "ok": true, "tree": tree, "evidence": [] });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return Ok(result);
        }
        let attempt = self.attempt(step);
        let slot = checks::CheckSlot::acquire_for(
            &self.cfg.home,
            &mut self.journal,
            step,
            attempt,
            &self.check_paths,
        );
        let mut slot = self.infra(step, slot)?;
        self.reap_checks(step)?;
        let prior_runs = self
            .journal
            .events()
            .iter()
            .filter(|e| {
                e["kind"] == "intent"
                    && e["step"] == step
                    && e["effect"] == "run checks"
                    && e["attempt"] != attempt
            })
            .count();
        let name = gateway::slug(step);
        let name = if prior_runs == 0 {
            name
        } else {
            format!("{name}-retry-{}", prior_runs + 1)
        };
        let logs = self.journal.file(&format!("logs/{name}"));
        let batch = checks::CheckBatch {
            step,
            round,
            attempt,
            tree: &tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs_f64(self.args.check_timeout_min * 60.0),
            environment: checks::CommandEnvironment {
                repo: Some(Path::new(&self.args.repo)),
                extra: Some(&self.verify_plan.project().env),
            },
            checks: if full {
                ("project.full", &self.verify_plan.full_local)
            } else {
                (self.verify_plan.check_source, &self.verify_plan.checks)
            },
            verify: match integration_checks {
                Some(commands) => (verify::levels::INTEGRATION_SOURCE, commands),
                None if full => (self.verify_plan.verify_source, &[]),
                None => (
                    self.verify_plan.verify_source,
                    self.verify_plan.verify.as_slice(),
                ),
            },
        };
        let run = if let Some(selected) = &pre_review {
            batch.run_with_pre_review(
                &mut slot,
                &mut self.journal,
                &self.check_paths,
                &self.verify_plan.project().cache,
                &selected.checks,
                |staging| self.git.checkout_for_checks(&tree, staging),
            )
        } else {
            batch.run(
                &mut slot,
                &mut self.journal,
                &self.check_paths,
                &self.verify_plan.project().cache,
                |staging| self.git.checkout_for_checks(&tree, staging),
            )
        };
        let (checkout, evidence) = match self.infra(step, run)? {
            checks::CheckOutcome::Finished { checkout, evidence } => (checkout, evidence),
            checks::CheckOutcome::Unknown(why) => {
                self.halt_infra(step, format!("unknown outcome at {step}"), why);
                return Err(Halt);
            }
        };
        let mut result = json!({ "ok": checks::passed(&evidence), "tree": tree, "checkout": checkout, "evidence": evidence });
        if let Some((plan, commands)) = integration {
            let receipts: Vec<_> = evidence
                .iter()
                .filter(|entry| entry["source"] == verify::levels::INTEGRATION_SOURCE)
                .cloned()
                .collect();
            let status = if self.args.wave {
                "deferred"
            } else if receipts.is_empty() {
                "not_run"
            } else if receipts.len() == commands.len() && checks::passed(&receipts) {
                "passed"
            } else {
                "failed"
            };
            result["integration"] = json!({ "status": status, "plan": plan, "evidence": receipts });
        }
        let r = self.record_done(step, round, result.clone());
        self.infra(step, r)?;
        cut(step);
        Ok(result)
    }

    /// One immutable selection per checks step, including across attempts of that step.
    pub(super) fn integration_plan(
        &mut self,
        step: &str,
        round: u32,
        tree: &str,
    ) -> Result<(Value, Vec<String>)> {
        let policy = self.levels.as_ref().expect("managed verification");
        let events = self.journal.events();
        let mut saved = events
            .iter()
            .filter(|event| event["step"] == step && event["kind"] == "integration plan");
        if let Some(event) = saved.next() {
            let plan = &event["plan"];
            if saved.next().is_some()
                || event["round"] != round
                || event["digest"] != sha256_hex(plan.to_string())
            {
                return fail(format!("The saved integration plan for {step} is inconsistent. Recover the original journal before resuming."));
            }
            return Ok((plan.clone(), policy.replay(tree, plan)?));
        }
        if events.iter().any(|event| {
            event["step"] == step && (event["effect"] == "run checks" || event["kind"] == "done")
        }) {
            return fail(format!("The saved integration plan for {step} is missing. Recover the original journal before resuming."));
        }
        let plan = policy.select(&self.git, tree)?;
        let commands = policy.replay(tree, &plan)?;
        self.journal.append(
            json!({ "kind": "integration plan", "step": step, "round": round,
            "digest": sha256_hex(plan.to_string()), "plan": plan }),
        )?;
        cut(&format!("integration plan {step}"));
        Ok((plan, commands))
    }

    /// A recorded run of the checks; one that found changed protected checks stops the package before review.
    pub(super) fn checks_result(&mut self, step: &str, d: Value) -> Step<Value> {
        if d["refused"] != json!("protected") {
            return Ok(d);
        }
        let paths = strings(&d["paths"]);
        self.out.insert("protectedChanged".into(), json!(paths));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("protected checks changed at {step}")),
        );
        self.out.insert("next".into(), json!(format!("The candidate tree changes or deletes existing checks: {}. A change must not edit the checks that judge it, so the package stopped before the checks ran and before review; nothing was committed. Restore them in the work tree, or, if the change is right, start again with args.allowCheckChanges listing those paths.", paths.join(", "))));
        Err(Halt)
    }

    /// Stops every check command of this run that started and has no recorded end, whatever step or attempt started
    /// it (by pid and start time), before checks start again; each one settled gets its end recorded. One that cannot
    /// be stopped, or an end the journal cannot record, stops the run.
    pub(super) fn reap_checks(&mut self, step: &str) -> Step<()> {
        let result = checks::reap_unended(&mut self.journal);
        self.infra(step, result)
    }

    pub(super) fn call_check_expert(
        &mut self,
        step: &str,
        round: u32,
        pick: &Pick,
        mut prompt: String,
        reply_seq: u64,
        validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
    ) -> std::result::Result<Value, gateway::CallError> {
        let attempt = self.attempt(step);
        if self.journal.events().iter().any(|event| {
            event["kind"] == "intent" && event["step"] == step && event["attempt"] != attempt
        }) {
            return Err(gateway::CallError::Stop { at: format!("unknown outcome at {step}"), reason: "An expert request already exists; reconcile its original attempt before closing or redefining the package.".into() });
        }
        let schema = schema(self.patch_schema);
        let stop = |at, reason| gateway::CallError::Stop {
            at: format!("{at} at {step}"),
            reason,
        };
        let infra = |error: GatewayError| stop("infrastructure", error.0);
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
                if intent["expertAnswerSeq"] != reply_seq || intent["key"] != key {
                    return Err(stop(
                        "unknown outcome",
                        format!("The saved expert intent does not match answer {reply_seq}."),
                    ));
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
                self.attach_remarks(step, round, WRITER_GATEWAY_ROLE, &mut prompt)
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
                    .role(WRITER_GATEWAY_ROLE, pick, &schema)
                    .map_err(infra)?;
                let mut stored = json!({ "role": role, "prompt": prompt });
                if stored["role"]["mode"] == "work" {
                    stored["keepThread"] = json!(false);
                }
                gateway::allow_credits(exec.as_ref(), &self.cfg, &mut stored);
                let file = format!("requests/{key}.json");
                self.journal.write_value(&file, &stored).map_err(infra)?;
                self.record_intent(step, round, "gateway job", &sha256_hex(stored.to_string()), json!({
                    "key": key, "request": file, "role": WRITER_GATEWAY_ROLE, "model": pick.model,
                    "effort": pick.effort, "executor": exec.name(), "expertAnswerSeq": reply_seq,
                })).map_err(infra)?;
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
            role: WRITER_GATEWAY_ROLE,
            pick,
            schema: &schema,
            prompt: String::new(),
            writer_workspace: None,
        };
        gateway::ask_without_resubmission_normalizing(&mut self.journal, &self.cfg, call, validate)
    }
}

/// What verified a round: the slowest source that ran and passed, from the real exit codes. The stamp names the
/// sources and exit codes only, never a command.
pub(super) fn verification(checks: &Value, plan: &verify::Plan, wave: bool) -> Value {
    let evidence = checks["evidence"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let receipts = !evidence.is_empty() && evidence.iter().all(|e| e["exitCode"].is_i64());
    let mut sources: Vec<(String, Vec<i64>)> = Vec::new();
    if receipts {
        for e in evidence {
            let s = e["source"].as_str().unwrap_or("").to_string();
            let code = e["exitCode"].as_i64().unwrap_or(-1);
            match sources.iter_mut().find(|(x, _)| *x == s) {
                Some((_, codes)) => {
                    if !codes.contains(&code) {
                        codes.push(code);
                    }
                }
                None => sources.push((s, vec![code])),
            }
        }
    }
    let by = if !receipts {
        "none"
    } else {
        sources
            .iter()
            .rev()
            .find(|(s, _)| s.ends_with(".verify"))
            .or_else(|| sources.first())
            .map(|(s, _)| s.as_str())
            .unwrap_or("none")
    };
    let stamp = if by == "none" {
        "Verified: none".to_string()
    } else {
        format!(
            "Verified: {}",
            sources
                .iter()
                .map(|(s, c)| format!(
                    "{s} exit {}",
                    c.iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join("/")
                ))
                .collect::<Vec<_>>()
                .join("; ")
        )
    };
    let note = if wave {
        "End-to-end verification is deferred to wave integration."
    } else if by != "none" {
        ""
    } else if plan.verify.is_empty() && plan.checks.is_empty() {
        "not verified by running: no args.verify and no checks"
    } else {
        "not verified by running: a command has no exit code"
    };
    let by = if wave && checks.get("integration").is_none() {
        WAVE_INTEGRATION
    } else {
        by
    };
    json!({ "verifiedBy": by, "evidence": evidence, "note": note, "stamp": stamp, "tree": checks["tree"], "checkout": checks["checkout"] })
}
