use super::*;
use std::path::PathBuf;

pub(super) mod named_loop;
pub(super) mod timeout_retry;

pub(super) fn integration_status(
    plan: &Value,
    wave: bool,
    selected: usize,
    receipts: &[Value],
) -> &'static str {
    if receipts.is_empty() {
        if wave
            && (plan["affectedMode"].is_null() || plan["draftMode"] != "narrow-v1")
            && (selected == 0 || plan["affectedMode"] != verify::levels::Policy::AFFECTED_MODE)
        {
            "deferred"
        } else {
            "not_run"
        }
    } else if receipts.len() == selected && checks::passed(receipts) {
        "passed"
    } else {
        "failed"
    }
}

fn rust_test_failure_note(row: &Value) -> Option<&str> {
    if row["exitCode"] != 1 || row["processExitCode"] != 0 {
        return None;
    }
    match row["rustTests"]["status"].as_str() {
        Some("zero") => Some("Cargo test ran zero tests."),
        Some("unavailable") => Some("Cargo test has no complete libtest evidence."),
        _ => None,
    }
}

fn fix_evidence_name(evidence: &[Value], index: usize) -> String {
    if evidence[index]["source"] == verify::levels::pre_review::NAMED_LOOP_SOURCE {
        evidence[index]["checkId"]
            .as_str()
            .unwrap_or("")
            .to_string()
    } else {
        checks::name(evidence, index)
    }
}

const FIX_INSTRUCTION: &str = "Repair the candidate on the named tree using the evidence below and check-failure.json. Do not run builds or checks, change their policy, or alter protected or frozen scenarios. If the evidence points outside your writable scope, report it as blocked.";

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

fn screened_shape<'a>(
    result: &'a Value,
    logs: &Path,
    places: &[(String, &str)],
    scrubber: &Scrubber,
) -> Option<Vec<(&'a Value, &'a Value, String)>> {
    check_failure::failure_shape(result, logs, places, |raw| {
        let withheld: Vec<_> = scrubber.input_withholdings(raw).collect();
        let redacted = Scrubber::redact_lines(raw, &withheld);
        scrubber.text(&checks::sanitize(&redacted, places), places)
    })
}

enum CheckOutputStyle {
    OrdinaryFix,
    Candidate,
}

fn attempt_output_places(
    events: &[Value],
    check_step: Option<&str>,
    result: &Value,
    mut base: Vec<(String, &'static str)>,
    legacy: &[(String, &'static str); 2],
    style: CheckOutputStyle,
    resolve: impl FnOnce(&str, u32, &str) -> Result<[PathBuf; 2]>,
) -> Result<Vec<(String, &'static str)>> {
    let alias = match style {
        CheckOutputStyle::OrdinaryFix => "<tmp>",
        CheckOutputStyle::Candidate => "<candidate>",
    };
    if result["evidence"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty())
    {
        let mut matches = events.iter().filter(|event| {
            event["kind"] == "done"
                && event["result"] == *result
                && check_step.is_none_or(|step| event["step"] == step)
        });
        let receipt = matches
            .next()
            .ok_or_else(|| GatewayError("Invalid check output receipt.".into()))?;
        if matches.next().is_some() {
            return fail("Invalid check output receipt.");
        }
        let step = receipt["step"]
            .as_str()
            .filter(|step| !step.is_empty())
            .ok_or_else(|| GatewayError("Invalid check output receipt.".into()))?;
        let tree = result["tree"]
            .as_str()
            .filter(|tree| !tree.is_empty())
            .ok_or_else(|| GatewayError("Invalid check output receipt.".into()))?;
        let attempt = receipt["attempt"]
            .as_u64()
            .and_then(|attempt| u32::try_from(attempt).ok())
            .ok_or_else(|| GatewayError("Invalid check output receipt.".into()))?;
        let [parent, cache] = resolve(step, attempt, tree)?;
        let actual = [
            (parent.display().to_string(), "<check-workspace>"),
            (cache.display().to_string(), "<cache>"),
        ];
        if &actual != legacy {
            let mut places = vec![
                (parent.join("checkout").display().to_string(), alias),
                actual[0].clone(),
                actual[1].clone(),
            ];
            places.extend(base);
            return Ok(places);
        }
    }
    if let Some(checkout) = result["checkout"].as_str() {
        base.push((checkout.to_string(), alias));
    }
    Ok(base)
}

impl Run {
    fn check_result_output_places(
        &self,
        check_step: Option<&str>,
        result: &Value,
        style: CheckOutputStyle,
    ) -> Result<Vec<(String, &'static str)>> {
        let alias = match style {
            CheckOutputStyle::OrdinaryFix => "<tmp>",
            CheckOutputStyle::Candidate => "<candidate>",
        };
        let mut places = attempt_output_places(
            self.journal.events(),
            check_step,
            result,
            self.private_places(),
            &self.check_paths.private_places(),
            style,
            |step, attempt, tree| {
                self.check_paths
                    .recorded_check_paths(&self.journal, step, attempt, tree)
            },
        )?;
        named_loop::extend_places(self, result, alias, &mut places)?;
        Ok(places)
    }

    fn check_failure_prose(
        &self,
        result: &Value,
        scrubber: &Scrubber,
        budget: usize,
        expert: bool,
        places: &[(String, &str)],
    ) -> String {
        let clean = |raw: &str| {
            let withheld: Vec<_> = scrubber.input_withholdings(raw).collect();
            let redacted = Scrubber::redact_lines(raw, &withheld);
            let mut text = scrubber.text(&checks::sanitize(&redacted, places), places);
            if raw.ends_with('\n') && !text.ends_with('\n') {
                text.push('\n');
            }
            text
        };
        let evidence = result["evidence"].as_array().cloned().unwrap_or_default();
        let default_logs = self.journal.file("logs");
        let named_logs = named_loop::output_logs_root(self, result);
        evidence
            .iter()
            .enumerate()
            .filter(|(_, row)| row["exitCode"] != 0)
            .map(|(i, row)| {
                let name = clean(&fix_evidence_name(&evidence, i));
                let exit: String = if row["exitCode"].is_null() {
                    "none".into()
                } else {
                    row["exitCode"].to_string()
                };
                let output = row["log"]
                    .as_str()
                    .and_then(|path| {
                        checks::CheckBatch::failure_excerpt(
                            if row["source"] == verify::levels::pre_review::NAMED_LOOP_SOURCE {
                                named_logs.as_deref().unwrap_or(&default_logs)
                            } else {
                                &default_logs
                            },
                            Path::new(path),
                            budget,
                            expert,
                            clean,
                        )
                    })
                    .unwrap_or_else(|| "[log unavailable]".into());
                if expert {
                    let command: String = clean(row["command"].as_str().unwrap_or(""))
                        .chars()
                        .take(512)
                        .collect();
                    let reason = rust_test_failure_note(row)
                        .map(|note| format!("\n{}", clean(note)))
                        .unwrap_or_default();
                    format!("{name} exit {exit}{reason}\nCommand: {command}\n{output}")
                } else {
                    let note = row["note"]
                        .as_str()
                        .filter(|note| !note.is_empty())
                        .map(|note| format!(" ({})", clean(note)))
                        .unwrap_or_default();
                    format!("{name} exit {exit}{note}\n```\n{output}\n```")
                }
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    pub(super) fn check_fix_history(
        &self,
        history: &[(Option<String>, Value)],
        direction: Option<&str>,
    ) -> Result<String> {
        let scrubber = self.bound_scrubber();
        let count: usize = history
            .iter()
            .map(|(_, result)| result["evidence"].as_array().map_or(0, Vec::len))
            .sum();
        let budget = (24 * 1024 / count.max(1)).min(4096);
        let mut lines = Vec::new();
        let mut last_places = self.private_places();
        for (step, result) in history {
            let places =
                self.check_result_output_places(None, result, CheckOutputStyle::Candidate)?;
            let clean = |raw: &str| {
                let withheld: Vec<_> = scrubber.input_withholdings(raw).collect();
                let redacted = Scrubber::redact_lines(raw, &withheld);
                scrubber.text(&checks::sanitize(&redacted, &places), &places)
            };
            if let Some(step) = step {
                lines.push(clean(step));
                if let Some(summary) = self
                    .done(step)
                    .and_then(|done| done["summary"].as_str().map(str::to_owned))
                {
                    lines.push(
                        clean(&summary)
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
            lines.push(self.check_failure_prose(result, &scrubber, budget, true, &places));
            last_places = places;
        }
        if let Some(direction) = direction {
            let places = last_places;
            let withheld: Vec<_> = scrubber.input_withholdings(direction).collect();
            let redacted = Scrubber::redact_lines(direction, &withheld);
            lines.push(format!(
                "Owner direction: {}",
                scrubber.text(&checks::sanitize(&redacted, &places), &places)
            ));
        }
        Ok(lines.join("\n\n"))
    }

    fn check_packet(
        &self,
        checkpoint: &str,
        result: &Value,
        round: u32,
        privacy_cycle: u32,
        fix_number: u32,
        direction: Option<&str>,
    ) -> Result<String> {
        if self.done(checkpoint).as_ref() != Some(result) {
            return fail("Invalid check checkpoint.");
        }
        let tree = result["tree"].as_str().unwrap_or("");
        let events = self.journal.events();
        let plans: Vec<_> = events
            .iter()
            .filter(|event| event["step"] == checkpoint && event["kind"] == "integration plan")
            .collect();
        let (digest, verify_count) = if let Some(levels) = &self.levels {
            if plans.len() != 1
                || plans[0]["round"] != round
                || plans[0]["plan"]["tree"] != tree
                || plans[0]["digest"] != sha256_hex(plans[0]["plan"].to_string())
            {
                return fail("Invalid integration plan.");
            }
            let commands =
                levels.replay_round_integration(tree, &plans[0]["plan"], self.args.wave)?;
            (plans[0]["digest"].clone(), commands.len())
        } else {
            if !plans.is_empty() {
                return fail("Unexpected integration plan.");
            }
            (Value::Null, self.verify_plan.verify.len())
        };
        let selections: Vec<_> = events
            .iter()
            .filter(|event| event["step"] == checkpoint && event["kind"] == "pre-review plan")
            .collect();
        if selections.len() > 1 {
            return fail("Invalid pre-review plan.");
        }
        let ids = if let Some(selection) = selections.first() {
            if selection["tree"] != tree || selection["round"] != round {
                return fail("Invalid pre-review plan.");
            }
            selection["checkIds"]
                .as_array()
                .ok_or_else(|| GatewayError("Invalid pre-review plan.".into()))?
                .clone()
        } else {
            Vec::new()
        };
        let package_count = plans
            .first()
            .map_or(self.verify_plan.checks.len(), |event| {
                verify::levels::Policy::round_package_commands(
                    &self.verify_plan.checks,
                    &event["plan"],
                )
                .0
                .len()
            });
        let named = if let Some(levels) = &self.levels {
            let selected = verify::levels::pre_review::select_named_loop(
                levels,
                checkpoint,
                round,
                &plans[0]["plan"],
            )?;
            verify::levels::pre_review::named_loop_pin_needed(
                events,
                checkpoint,
                selected.as_ref().map(|selection| &selection.event),
                false,
            )?;
            if let Some(selection) = &selected {
                named_loop::validate_completed(
                    self,
                    checkpoint,
                    selection,
                    package_count + ids.len() + verify_count,
                    result,
                )?;
            } else if !result["namedLoop"].is_null() {
                return fail("The completed checks lack matching named loop receipts.");
            }
            selected
        } else {
            None
        };
        let planned_checks = if named.is_some() {
            result["namedLoop"]["plannedChecks"]
                .as_u64()
                .and_then(|count| usize::try_from(count).ok())
                .ok_or_else(|| GatewayError("Invalid named loop check count.".into()))?
        } else {
            package_count + ids.len() + verify_count
        };
        let plan_digest = sha256_hex(
            if let Some(selection) = &named {
                json!([
                    "check-failure-plan-v2",
                    tree,
                    self.verify_plan.to_json(),
                    digest,
                    ids,
                    self.args.wave,
                    sha256_hex(selection.event.to_string())
                ])
            } else {
                json!([
                    "check-failure-plan-v1",
                    tree,
                    self.verify_plan.to_json(),
                    digest,
                    ids,
                    self.args.wave
                ])
            }
            .to_string(),
        );
        let places =
            self.check_result_output_places(Some(checkpoint), result, CheckOutputStyle::Candidate)?;
        let logs_root = if result["namedLoop"]["status"] == "failed" {
            named_loop::output_logs_root(self, result)
                .ok_or_else(|| GatewayError("Invalid named loop log location.".into()))?
        } else {
            self.journal.file("logs")
        };
        let scrubber = self.bound_scrubber();
        let clean = |raw: &str| {
            let withheld: Vec<_> = scrubber.input_withholdings(raw).collect();
            let redacted = Scrubber::redact_lines(raw, &withheld);
            scrubber.text(&checks::sanitize(&redacted, &places), &places)
        };
        check_failure::build_packet(
            check_failure::PacketInput {
                result,
                logs_root: &logs_root,
                places: &places,
                round,
                privacy_cycle,
                fix_number,
                plan_digest: &plan_digest,
                planned_checks,
                direction,
            },
            clean,
        )
    }

    /// The checks of round n, with the configured fixes and any additional owner grants.
    pub(super) fn checked(&mut self, n: u32, privacy_cycle: u32) -> Step<Value> {
        let checks_step = if privacy_cycle == 0 {
            format!("checks {n}")
        } else {
            format!("privacy {n}.{privacy_cycle} checks")
        };
        let mut res = self.run_ordinary_checks(&checks_step, n, privacy_cycle)?;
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
            let step = fix_name;
            let recorded = self.done(&step).is_some()
                || !self
                    .journal
                    .all("intent", &step, self.attempt(&step))
                    .is_empty();
            let mut failure_text = String::new();
            let attachments = if recorded {
                vec![]
            } else {
                let scrubber = Ok(self.bound_scrubber());
                let scrubber = self.infra(&step, scrubber)?;
                let places = self.check_result_output_places(
                    Some(&checkpoint),
                    &res,
                    CheckOutputStyle::OrdinaryFix,
                );
                let places = self.infra(&step, places)?;
                failure_text = format!(
                    "{FIX_INSTRUCTION}\n\n{}",
                    self.check_failure_prose(&res, &scrubber, 8 * 1024, false, &places)
                );
                if let Some(direction) = grant.and_then(|event| event["fixDirection"].as_str()) {
                    let places = self.check_result_output_places(
                        Some(&checkpoint),
                        &res,
                        CheckOutputStyle::Candidate,
                    );
                    let places = self.infra(&step, places)?;
                    let withheld: Vec<_> = scrubber.input_withholdings(direction).collect();
                    let redacted = Scrubber::redact_lines(direction, &withheld);
                    failure_text.push_str(&format!(
                        "\n\nOwner direction: {}",
                        scrubber.text(&checks::sanitize(&redacted, &places), &places)
                    ));
                }
                let packet = self.check_packet(
                    &checkpoint,
                    &res,
                    n,
                    privacy_cycle,
                    f,
                    grant.and_then(|event| event["fixDirection"].as_str()),
                );
                vec![(
                    "check-failure.json".into(),
                    self.infra(&step, packet)?.into_bytes(),
                )]
            };
            let fix = self.writer_turn(
                &step,
                n,
                FIX,
                vec![("failures", failure_text)],
                attachments,
                res["tree"].as_str(),
            )?;
            if fix.status != "done" {
                return self.stop_blocked(&step, n, &fix);
            }
            self.apply_step(&format!("apply {step}"), n, &fix)?;
            self.set_changed();
            let next = self.run_ordinary_checks(&check_name, n, privacy_cycle)?;
            if next["ok"] != true {
                history.push((Some(step.clone()), next.clone()));
            }
            if self.args.budget().is_some()
                && next["ok"] == false
                && next["tree"].is_string()
                && next["tree"] == res["tree"]
            {
                let scrubber = Ok(self.bound_scrubber());
                let scrubber = self.infra(&step, scrubber)?;
                let old_places = self.check_result_output_places(
                    Some(&checkpoint),
                    &res,
                    CheckOutputStyle::Candidate,
                );
                let old_places = self.infra(&step, old_places)?;
                let next_places = self.check_result_output_places(
                    Some(&check_name),
                    &next,
                    CheckOutputStyle::Candidate,
                );
                let next_places = self.infra(&step, next_places)?;
                let old_shape =
                    screened_shape(&res, &self.journal.file("logs"), &old_places, &scrubber);
                let next_shape =
                    screened_shape(&next, &self.journal.file("logs"), &next_places, &scrubber);
                if next_shape
                    .zip(old_shape)
                    .is_some_and(|(next, previous)| next == previous)
                {
                    res = next;
                    res["noProgress"] = json!(true);
                    break;
                }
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
                let mut failure_text = String::new();
                let attachments = if recorded {
                    vec![]
                } else {
                    let built =
                        self.check_fix_history(&history, answer["expertDirection"].as_str());
                    failure_text =
                        format!("{FIX_INSTRUCTION}\n\n{}", self.infra(&expert_step, built)?);
                    let packet = self.check_packet(
                        &checkpoint,
                        &res,
                        n,
                        privacy_cycle,
                        used.saturating_add(1),
                        answer["expertDirection"].as_str(),
                    );
                    vec![(
                        "check-failure.json".into(),
                        self.infra(&expert_step, packet)?.into_bytes(),
                    )]
                };
                let expert = self.writer_turn_inner(
                    &expert_step,
                    n,
                    EXPERT_FIX,
                    vec![("failures", failure_text)],
                    attachments,
                    res["tree"].as_str(),
                    Some(&answer),
                )?;
                if expert.status == "done" {
                    self.apply_step(&format!("apply {expert_step}"), n, &expert)?;
                    self.set_changed();
                }
                res =
                    self.run_ordinary_checks(&format!("{checks_step}.expert"), n, privacy_cycle)?;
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
                        "{} exit {}{}",
                        fix_evidence_name(&evidence, i),
                        if e["exitCode"].is_null() {
                            "none".to_string()
                        } else {
                            e["exitCode"].to_string()
                        },
                        rust_test_failure_note(e)
                            .map(|note| format!(" ({note})"))
                            .unwrap_or_default()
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
        let result = self.run_checks_inner(
            step,
            round,
            review_repair_checks::CheckTarget::Legacy(full_tree),
        )?;
        self.check_tests_first_tree(step, result["tree"].as_str())?;
        Ok(result)
    }

    pub(super) fn run_draft_checks(&mut self, step: &str, round: u32, tree: &str) -> Step<Value> {
        self.check_tests_first_tree(step, Some(tree))?;
        self.run_checks_inner(step, round, review_repair_checks::CheckTarget::Draft(tree))
    }

    pub(super) fn draft_check_text(&self, step: &str, result: &Value) -> Result<String> {
        if result["ok"] == true {
            return Ok("Draft checks passed. Finish any remaining work; if everything is written, answer done.".into());
        }
        let scrubber = self.bound_scrubber();
        let places =
            self.check_result_output_places(Some(step), result, CheckOutputStyle::OrdinaryFix)?;
        let mut excerpt = self.check_failure_prose(result, &scrubber, 12 * 1024, false, &places);
        if excerpt.len() > 12 * 1024 {
            let mut end = 12 * 1024;
            while !excerpt.is_char_boundary(end) {
                end -= 1;
            }
            excerpt.truncate(end);
        }
        Ok(format!("Draft checks failed. Use the evidence below and finish any remaining work. Do not run builds or checks.\n\n{excerpt}"))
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
            return Ok((
                plan.clone(),
                policy.replay_round_integration(tree, plan, self.args.wave)?,
            ));
        }
        if events.iter().any(|event| {
            event["step"] == step && (event["effect"] == "run checks" || event["kind"] == "done")
        }) {
            return fail(format!("The saved integration plan for {step} is missing. Recover the original journal before resuming."));
        }
        let mut plan = policy.select_package(&self.git, tree)?;
        if let Some(event) = self.journal.events().iter().find(|event| {
            event["kind"] == "affected packages" && event["step"] == step && plan["version"] == 2
        }) {
            if event["round"] != round || event["tree"] != tree {
                return fail("The affected package selection does not match the candidate tree.");
            }
            plan["affectedPackages"] = event["selection"].clone();
            plan["affectedMode"] = json!(verify::levels::Policy::AFFECTED_MODE);
        }
        if step.starts_with("draft checks after ") && plan["version"] == 2 {
            plan["draftMode"] = json!("narrow-v1");
        }
        let commands = policy.replay_round_integration(tree, &plan, self.args.wave)?;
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
                    &self
                        .bound_owner_suffix(&self.private_places())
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
                    "{}: {step} Р’В· {}/{} {} Р’В· {key}",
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
        gateway::ask_code_package(
            &mut self.journal,
            &self.cfg,
            call,
            None,
            None,
            &[],
            &self.scrubber,
            false,
            true,
            validate,
        )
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

#[cfg(test)]
#[path = "check_loop/attempt_redaction_tests.rs"]
mod attempt_redaction_tests;
