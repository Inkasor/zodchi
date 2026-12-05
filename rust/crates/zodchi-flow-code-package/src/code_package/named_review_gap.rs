use super::super::*;
use super::{GapReviewTrigger, ReviewPromptInput};
use verify::levels::NamedPhase;

pub(in crate::code_package) enum NamedGapDecision {
    Unchanged,
    Owner,
    ReReview { seq: u64, evidence: Value },
}

fn inconsistent() -> GatewayError {
    GatewayError("The saved named gap check evidence is inconsistent.".into())
}

impl Run {
    pub(in crate::code_package) fn append_named_gap_prompt(
        &self,
        trigger: GapReviewTrigger<'_>,
        text: &mut String,
        required: &mut Vec<(String, Vec<u8>)>,
        candidate_files: &[(String, Vec<u8>)],
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<()> {
        if self.journal.events().iter().any(|event| {
            event["kind"] == "rerun"
                && event["actor"] == "program"
                && event["answerType"] == "check timeout"
        }) {
            text.push_str("\n\nDuring this run, the program automatically authorized a retry of timed-out checks. The journal records each authorization.");
        }
        if let GapReviewTrigger::NamedCheck { evidence, .. } = trigger {
            let mut number = 0usize;
            let name = loop {
                let name = if number == 0 {
                    "gap-check-evidence.json".to_string()
                } else {
                    format!("gap-check-evidence-{number}.json")
                };
                if !required
                    .iter()
                    .chain(candidate_files)
                    .any(|(item, _)| item == &name)
                {
                    break name;
                }
                number += 1;
            };
            text.push_str(&format!(
                "\n\nProgram-produced named check evidence is attached as {name}."
            ));
            required.push((name, evidence.to_string().into_bytes()));
            return Ok(());
        }
        if self
            .journal
            .events()
            .iter()
            .any(|event| event["kind"] == "named gap plan")
        {
            return Ok(());
        }
        let Some(policy) = &self.levels else {
            return Ok(());
        };
        let ids: Vec<_> = policy
            .gap_check_ids()
            .filter(|id| {
                scrubber.input_withholdings(id).next().is_none() && scrubber.text(id, places) == *id
            })
            .take(33)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        text.push_str("\n\nAvailable named gap checks: request one or two distinct checks using exactly check:<id> as each gap's what, explain why in prose, set writerCloseable to false, and request no candidate files.");
        for id in ids.iter().take(32) {
            text.push_str(&format!("\n- check:{id}"));
        }
        if ids.len() > 32 {
            text.push_str("\nAdditional checks are available but not listed.");
        }
        Ok(())
    }

    pub(in crate::code_package) fn named_gap_decision(
        &mut self,
        round: &ReviewRound<'_>,
        step: &str,
        previous_writer_review: u32,
        raw: &Value,
        requests: &[Option<Vec<String>>],
    ) -> Step<NamedGapDecision> {
        let plans: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "named gap plan")
            .cloned()
            .collect();
        if plans.len() > 1 {
            return self.infra(step, Err(inconsistent()));
        }
        if let Some(plan) = plans.first() {
            if plan["step"] != step {
                return Ok(
                    if self.gaps.iter().any(|gap| {
                        gap.state == GapState::Open && gap.evidence.what.starts_with("check:")
                    }) {
                        NamedGapDecision::Owner
                    } else {
                        NamedGapDecision::Unchanged
                    },
                );
            }
            return self.replay_named_gap(round, step, previous_writer_review, raw, plan);
        }
        let Some(policy) = &self.levels else {
            return Ok(NamedGapDecision::Unchanged);
        };
        if policy.gap_check_ids().next().is_none() {
            return Ok(NamedGapDecision::Unchanged);
        }
        let gaps: Vec<_> = self
            .gaps
            .iter()
            .filter(|gap| gap.state == GapState::Open)
            .map(|gap| (gap.evidence.what.clone(), gap.evidence.writer_closeable))
            .collect();
        if !gaps.iter().any(|(what, _)| what.starts_with("check:")) {
            return Ok(NamedGapDecision::Unchanged);
        }
        if raw["gaps"].as_array().is_none_or(Vec::is_empty)
            || gaps.is_empty()
            || gaps.len() > 2
            || requests.len() != gaps.len()
            || requests.iter().any(Option::is_some)
            || gaps.iter().any(|(_, closeable)| *closeable)
        {
            return Ok(NamedGapDecision::Owner);
        }
        let scrubber = Ok(self.bound_scrubber());
        let scrubber = self.infra(step, scrubber)?;
        let places = self.private_places();
        let mut ids = Vec::new();
        for (what, _) in gaps {
            let Some(id) = what.strip_prefix("check:") else {
                return Ok(NamedGapDecision::Owner);
            };
            if id.is_empty()
                || ids.iter().any(|existing| existing == id)
                || scrubber.input_withholdings(id).next().is_some()
                || scrubber.text(id, &places) != id
            {
                return Ok(NamedGapDecision::Owner);
            }
            ids.push(id.to_string());
        }
        let policy = self.levels.as_ref().expect("policy present");
        let id_refs: Vec<_> = ids.iter().map(String::as_str).collect();
        let Ok(mut selected) = policy.resolve_named(NamedPhase::Gap(&id_refs), &[]) else {
            return Ok(NamedGapDecision::Owner);
        };
        if self
            .args
            .budget()
            .is_some_and(|budget| budget.exhausted(&self.journal))
        {
            return Ok(NamedGapDecision::Owner);
        }
        let limit = Duration::from_secs_f64(self.args.check_timeout_min * 60.0);
        let seconds = limit.as_secs().min(600 / selected.len() as u64);
        if seconds == 0 {
            return Ok(NamedGapDecision::Owner);
        }
        for check in &mut selected {
            check.timeout_sec = check.timeout_sec.min(seconds);
        }
        let tree_result = self.git.rev(&format!("{}^{{tree}}", round.candidate));
        let tree = self.infra(step, tree_result)?;
        if round.checks["tree"] != tree || round.verification["tree"] != tree {
            return self.infra(step, Err(inconsistent()));
        }
        let attempt = self.attempt(step);
        let done: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "done" && event["step"] == step && event["attempt"] == attempt
            })
            .collect();
        if done.len() != 1 || done[0]["result"] != *raw {
            return self.infra(step, Err(inconsistent()));
        }
        let binding = json!({ "reviewSeq": done[0]["seq"], "reviewDigest": sha256_hex(raw.to_string()), "candidate": round.candidate, "tree": tree,
            "policyBlob": self.levels.as_ref().expect("policy").blob_id(), "checkIds": ids,
            "checkStep": format!("gap checks after {step}"), "checkAttempt": 1,
            "selection": selected.iter().map(|check| json!({ "id": check.id, "commandDigest": sha256_hex(&check.cmd), "timeoutSec": check.timeout_sec })).collect::<Vec<_>>() });
        let event = json!({ "kind": "named gap plan", "step": step, "round": round.n, "attempt": attempt, "digest": sha256_hex(binding.to_string()), "binding": binding });
        let saved = self.journal.append(event);
        self.infra(step, saved)?;
        cut(&format!("named gap plan {step}"));
        self.run_fresh_named_gap(round, step, previous_writer_review, raw, &selected, limit)
    }
}

fn ordinary(path: &Path, directory: bool) -> std::io::Result<()> {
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

fn read_log(root: &Path, path: &Path, cap: u64) -> std::io::Result<Vec<u8>> {
    let directory = path
        .parent()
        .ok_or_else(|| std::io::Error::other("invalid log path"))?;
    ordinary(root, true)?;
    ordinary(directory, true)?;
    ordinary(path, false)?;
    if directory.canonicalize()?.parent() != Some(root.canonicalize()?.as_path())
        || path.canonicalize()?.parent() != Some(directory.canonicalize()?.as_path())
    {
        return Err(std::io::Error::other("invalid log path"));
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(cap + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

fn plan_selection(run: &Run, plan: &Value) -> Result<Vec<checks::TimedCheck>> {
    let binding = &plan["binding"];
    if plan["digest"] != sha256_hex(binding.to_string()) {
        return Err(inconsistent());
    }
    let policy = run.levels.as_ref().ok_or_else(inconsistent)?;
    if binding["policyBlob"] != policy.blob_id() {
        return Err(inconsistent());
    }
    let ids = binding["checkIds"].as_array().ok_or_else(inconsistent)?;
    let ids = ids
        .iter()
        .map(|id| id.as_str().ok_or_else(inconsistent))
        .collect::<Result<Vec<_>>>()?;
    if ids.is_empty() || ids.len() > 2 {
        return Err(inconsistent());
    }
    let mut selected = policy
        .resolve_named(NamedPhase::Gap(&ids), &[])
        .map_err(|_| inconsistent())?;
    let limit = Duration::from_secs_f64(run.args.check_timeout_min * 60.0)
        .as_secs()
        .min(600 / ids.len() as u64);
    if limit == 0 {
        return Err(inconsistent());
    }
    for check in &mut selected {
        check.timeout_sec = check.timeout_sec.min(limit);
    }
    let selection = selected.iter().map(|check| json!({ "id": check.id, "commandDigest": sha256_hex(&check.cmd), "timeoutSec": check.timeout_sec })).collect::<Vec<_>>();
    if binding["selection"] != json!(selection)
        || binding["checkAttempt"] != 1
        || binding["checkStep"]
            != format!("gap checks after {}", plan["step"].as_str().unwrap_or(""))
    {
        return Err(inconsistent());
    }
    let source: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "done"
                && event["step"] == plan["step"]
                && event["attempt"] == plan["attempt"]
        })
        .collect();
    if source.len() != 1
        || source[0]["seq"] != binding["reviewSeq"]
        || binding["reviewDigest"] != sha256_hex(source[0]["result"].to_string())
        || source[0]["seq"].as_u64().unwrap_or(0) >= plan["seq"].as_u64().unwrap_or(0)
        || source[0]["round"] != plan["round"]
    {
        return Err(inconsistent());
    }
    let candidate = binding["candidate"].as_str().ok_or_else(inconsistent)?;
    if run.git.rev(&format!("{candidate}^{{tree}}"))?
        != binding["tree"].as_str().ok_or_else(inconsistent)?
    {
        return Err(inconsistent());
    }
    Ok(selected)
}

fn recorded_results(
    run: &Run,
    plan: &Value,
    selected: &[checks::TimedCheck],
) -> Result<Vec<(usize, bool, Value)>> {
    let binding = &plan["binding"];
    let step = binding["checkStep"].as_str().ok_or_else(inconsistent)?;
    let tree = binding["tree"].as_str().ok_or_else(inconsistent)?;
    let rows: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|event| {
            event["step"] == step
                && event["attempt"] == 1
                && matches!(
                    event["kind"].as_str(),
                    Some("intent" | "check started" | "check ended")
                )
        })
        .collect();
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let intent = rows[0];
    let valid_id = intent["workspaceId"].as_str().is_some_and(|id| {
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if intent["kind"] != "intent"
        || intent["effect"] != "run checks"
        || intent["round"] != plan["round"]
        || intent["tree"] != tree
        || intent["digest"] != sha256_hex(tree)
        || intent.get("head") != Some(&Value::Null)
        || !valid_id
        || intent
            .get("workspaceSlot")
            .is_some_and(|slot| slot.as_u64().is_none_or(|n| !(2..=8).contains(&n)))
        || intent["seq"].as_u64().unwrap_or(0) <= plan["seq"].as_u64().unwrap_or(0)
    {
        return Err(inconsistent());
    }
    let root = run.journal.file("logs").join("named-gap-evidence");
    let mut result = Vec::new();
    let mut next = 1usize;
    let mut started: Option<u64> = None;
    let mut settled = false;
    let mut incomplete = false;
    let mut last_seq = intent["seq"].as_u64().unwrap_or(0);
    for row in rows.iter().skip(1) {
        let seq = row["seq"].as_u64().ok_or_else(inconsistent)?;
        if seq <= last_seq || row["kind"] == "intent" {
            return Err(inconsistent());
        }
        last_seq = seq;
        if row["kind"] == "check ended"
            && row.get("result").is_none()
            && row.get("commandIndex").is_none()
        {
            if started != row["pid"].as_u64() || started.is_none() || settled {
                return Err(inconsistent());
            }
            settled = true;
            continue;
        }
        if settled || incomplete {
            return Err(inconsistent());
        }
        if next > selected.len() || row["tree"] != tree || row["commandIndex"] != next {
            return Err(inconsistent());
        }
        if row["kind"] == "check started" {
            if started.is_some() {
                return Err(inconsistent());
            }
            started = Some(
                row["pid"]
                    .as_u64()
                    .filter(|pid| *pid > 0)
                    .ok_or_else(inconsistent)?,
            );
            continue;
        }
        let pid = row["pid"].as_u64();
        if pid.is_some() && pid != started {
            return Err(inconsistent());
        }
        if pid.is_none() && started.is_some() {
            return Err(inconsistent());
        }
        let value = &row["result"];
        let check = &selected[next - 1];
        let path = root.join(format!("project-levels-preReview-{next}.log"));
        if value
            .get("source")
            .is_some_and(|item| *item != checks::PRE_REVIEW_SOURCE)
            || value.get("command").is_some_and(|item| *item != check.cmd)
            || value.get("checkId").is_some_and(|item| *item != check.id)
            || value
                .get("timeoutSec")
                .is_some_and(|item| *item != check.timeout_sec)
            || value
                .get("log")
                .is_some_and(|item| *item != path.display().to_string())
            || (!value["exitCode"].is_null() && value["exitCode"].as_i64().is_none())
            || value.get("ms").is_some_and(|item| item.as_u64().is_none())
        {
            return Err(inconsistent());
        }
        if [
            "source",
            "command",
            "checkId",
            "timeoutSec",
            "log",
            "exitCode",
            "ms",
        ]
        .iter()
        .any(|field| value.get(*field).is_none())
        {
            result.push((next - 1, false, value.clone()));
            incomplete = true;
            continue;
        }
        result.push((next - 1, pid.is_some(), value.clone()));
        next += 1;
        started = None;
    }
    Ok(result)
}

impl Run {
    fn run_fresh_named_gap(
        &mut self,
        round: &ReviewRound<'_>,
        step: &str,
        previous: u32,
        raw: &Value,
        selected: &[checks::TimedCheck],
        limit: Duration,
    ) -> Step<NamedGapDecision> {
        let plan = self
            .journal
            .events()
            .iter()
            .find(|event| event["kind"] == "named gap plan")
            .cloned()
            .expect("appended plan");
        let child = plan["binding"]["checkStep"]
            .as_str()
            .expect("check step")
            .to_string();
        let tree = plan["binding"]["tree"].as_str().expect("tree").to_string();
        let logs = self.journal.file("logs").join("named-gap-evidence");
        let batch = checks::CheckBatch {
            step: &child,
            round: round.n,
            attempt: 1,
            tree: &tree,
            head: None,
            logs: &logs,
            limit,
            environment: checks::CommandEnvironment {
                repo: Some(Path::new(&self.args.repo)),
                extra: Some(&self.verify_plan.project().env),
            },
            checks: ("", &[]),
            verify: ("", &[]),
        };
        let outcome = batch.run_admitted(
            &self.cfg.home,
            &mut self.journal,
            &self.check_paths,
            &self.verify_plan.project().cache,
            Some(&self.verify_plan),
            (&[], &[]),
            selected,
            |staging| self.git.checkout_for_checks(&tree, staging),
        );
        let outcome = match outcome {
            Ok((outcome, _)) => outcome,
            Err(error) => {
                self.halt_infra(
                    step,
                    format!("infrastructure at {step}"),
                    format!("Cannot settle the named gap check batch. {}", error.0),
                );
                return Err(Halt);
            }
        };
        if matches!(outcome, checks::CheckOutcome::Unknown(_)) {
            if let Err(error) = checks::reap_unended(&mut self.journal) {
                self.halt_infra(
                    step,
                    format!("infrastructure at {step}"),
                    format!("Cannot settle the named gap check batch. {}", error.0),
                );
                return Err(Halt);
            }
        }
        let recorded = recorded_results(self, &plan, selected);
        let rows = self.infra(step, recorded)?;
        if matches!(outcome, checks::CheckOutcome::Finished { .. }) {
            cut(&format!("named gap checks settled {step}"));
        }
        self.finish_named_gap(round, step, previous, raw, &plan, selected, &rows, false)
    }

    fn replay_named_gap(
        &mut self,
        round: &ReviewRound<'_>,
        step: &str,
        previous: u32,
        raw: &Value,
        plan: &Value,
    ) -> Step<NamedGapDecision> {
        let selected = plan_selection(self, plan);
        let selected = self.infra(step, selected)?;
        let binding = &plan["binding"];
        if binding["candidate"] != round.candidate
            || binding["tree"] != round.checks["tree"]
            || binding["tree"] != round.verification["tree"]
            || binding["reviewDigest"] != sha256_hex(raw.to_string())
            || plan["round"] != round.n
            || plan["attempt"] != self.attempt(step)
        {
            return self.infra(step, Err(inconsistent()));
        }
        let receipts: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "named gap receipt")
            .cloned()
            .collect();
        if receipts.len() > 1 {
            return self.infra(step, Err(inconsistent()));
        }
        if let Some(receipt) = receipts.first() {
            let checked = self.validate_named_receipt(plan, &selected, receipt);
            self.infra(step, checked)?;
            return Ok(if receipt["outcome"] == "attached" {
                NamedGapDecision::ReReview {
                    seq: receipt["seq"].as_u64().expect("validated sequence"),
                    evidence: receipt["evidence"].clone(),
                }
            } else {
                NamedGapDecision::Owner
            });
        }
        if let Err(error) = checks::reap_unended(&mut self.journal) {
            self.halt_infra(
                step,
                format!("infrastructure at {step}"),
                format!("Cannot settle the named gap check batch. {}", error.0),
            );
            return Err(Halt);
        }
        let recorded = recorded_results(self, plan, &selected);
        let rows = self.infra(step, recorded)?;
        self.finish_named_gap(round, step, previous, raw, plan, &selected, &rows, true)
    }
}

impl Run {
    #[allow(clippy::too_many_arguments)]
    fn finish_named_gap(
        &mut self,
        round: &ReviewRound<'_>,
        step: &str,
        previous: u32,
        _raw: &Value,
        plan: &Value,
        selected: &[checks::TimedCheck],
        rows: &[(usize, bool, Value)],
        replay: bool,
    ) -> Step<NamedGapDecision> {
        let tree = plan["binding"]["tree"].as_str().expect("tree");
        let child = plan["binding"]["checkStep"].as_str().expect("step");
        let aliases = self
            .check_paths
            .recorded_check_paths(&self.journal, child, 1, tree);
        let [parent, cache] = self.infra(step, aliases)?;
        let mut places = vec![
            (parent.join("checkout").display().to_string(), "<candidate>"),
            (parent.display().to_string(), "<check-workspace>"),
            (cache.display().to_string(), "<cache>"),
        ];
        places.extend(self.private_places());
        let scrubber = Ok(self.bound_scrubber());
        let scrubber = self.infra(step, scrubber)?;
        let root = self.journal.file("logs");
        let mut checks = Vec::new();
        for (index, spawned, row) in rows {
            let index = *index;
            let Some(exit) = row["exitCode"].as_i64().filter(|_| *spawned) else {
                continue;
            };
            if (125..=127).contains(&exit) {
                continue;
            }
            let path = root
                .join("named-gap-evidence")
                .join(format!("project-levels-preReview-{}.log", index + 1));
            let mut status = if exit == 0 { "passed" } else { "failed" };
            let mut note = None;
            if exit == 0 {
                let normalized = verify::levels::pre_review::named_loop_receipt(row, || {
                    let bytes = read_log(&root, &path, 256 * 1024)?;
                    if bytes.len() > 256 * 1024 {
                        return Err(std::io::Error::other("log too large"));
                    }
                    Ok(std::io::Cursor::new(bytes))
                })
                .ok();
                match normalized {
                    Some(value) if value["exitCode"] == 0 => {}
                    Some(value)
                        if value["note"]
                            == "Named Cargo check ran zero passing tests in a suite." =>
                    {
                        status = "failed";
                        note = Some("Named Cargo check ran zero passing tests in a suite.");
                    }
                    _ => continue,
                }
            }
            let (output, truncated) = match read_log(&root, &path, 16 * 1024) {
                Ok(mut bytes) => {
                    let mut clipped = bytes.len() > 16 * 1024;
                    if clipped {
                        bytes.truncate(16 * 1024);
                        if let Some(end) = bytes.iter().rposition(|byte| *byte == b'\n') {
                            bytes.truncate(end + 1);
                        } else {
                            bytes.clear();
                        }
                    }
                    match String::from_utf8(bytes) {
                        Ok(text) if !text.contains('\0') => {
                            let withheld: Vec<_> = scrubber.input_withholdings(&text).collect();
                            let clean = Scrubber::redact_lines(&text, &withheld);
                            let clean = checks::sanitize(&clean, &places);
                            let mut clean = scrubber.text(&clean, &places);
                            if clean.len() > 4096 {
                                let mut end = 4096;
                                while !clean.is_char_boundary(end) {
                                    end -= 1;
                                }
                                clean.truncate(end);
                                clipped = true;
                            }
                            (clean, clipped)
                        }
                        _ => ("Output unavailable.".to_string(), clipped),
                    }
                }
                Err(_) => ("Output unavailable.".to_string(), false),
            };
            let mut item = json!({ "id": selected[index].id, "exitCode": exit, "status": status, "ms": row["ms"], "output": output, "truncated": truncated });
            if let Some(note) = note {
                item["note"] = json!(note);
            }
            checks.push(item);
        }
        let evidence = json!({ "candidate": round.candidate, "tree": tree, "checks": checks });
        let mut reason = if checks.len() != selected.len() {
            Some(if replay {
                "The reserved named gap batch has no complete recorded result."
            } else {
                "A named gap check could not start or finish with a known result."
            })
        } else {
            None
        };
        if reason.is_none() && checks.iter().any(|item| item["status"] == "failed") {
            reason = Some("A named gap check failed.");
        }
        if reason.is_none() {
            let number = self.review_number + 1;
            let next_step = format!("review {number}");
            let built = self.build_review_prompt(
                round,
                &next_step,
                previous,
                ReviewPromptInput {
                    review_number: number,
                    trigger: GapReviewTrigger::NamedCheck {
                        seq: 0,
                        evidence: &evidence,
                    },
                    staged_gap_context: None,
                },
            );
            let built = self.infra(step, built)?;
            let limit = self.review_prompt_limit(&scrubber, &self.private_places());
            let limit = self.infra(step, limit)?;
            if !matches!(built, ScreenedPrompt::Prompt(ref prompt) if prompt.len() <= limit) {
                reason = Some("The named gap evidence does not fit a screened review request.");
            }
        }
        let mut receipt = json!({ "kind": "named gap receipt", "actor": "program", "step": step, "round": round.n, "attempt": self.attempt(step), "planSeq": plan["seq"], "planDigest": plan["digest"],
            "rawDigest": sha256_hex(json!(rows).to_string()), "outcome": if reason.is_some() { "owner" } else { "attached" }, "evidence": evidence });
        if let Some(reason) = reason {
            receipt["reason"] = json!(reason);
        } else {
            receipt["nextReview"] = json!(self.review_number + 1);
        }
        receipt["digest"] = json!(sha256_hex(receipt.to_string()));
        let append = self.journal.append(receipt);
        self.infra(step, append)?;
        cut(&format!("named gap receipt {step}"));
        let receipt = self.journal.events().last().expect("receipt appended");
        Ok(if reason.is_some() {
            NamedGapDecision::Owner
        } else {
            NamedGapDecision::ReReview {
                seq: receipt["seq"].as_u64().expect("sequence"),
                evidence,
            }
        })
    }
}

impl Run {
    fn validate_named_receipt(
        &self,
        plan: &Value,
        selected: &[checks::TimedCheck],
        receipt: &Value,
    ) -> Result<()> {
        let rows = recorded_results(self, plan, selected)?;
        let mut body = receipt.clone();
        let fields = body.as_object_mut().ok_or_else(inconsistent)?;
        fields.remove("seq");
        fields.remove("at");
        fields.remove("digest");
        if receipt["digest"] != sha256_hex(body.to_string())
            || receipt["planSeq"] != plan["seq"]
            || receipt["planDigest"] != plan["digest"]
            || receipt["step"] != plan["step"]
            || receipt["round"] != plan["round"]
            || receipt["attempt"] != plan["attempt"]
            || receipt["seq"].as_u64().unwrap_or(0) <= plan["seq"].as_u64().unwrap_or(0)
            || receipt["rawDigest"] != sha256_hex(json!(rows).to_string())
            || receipt["evidence"]["candidate"] != plan["binding"]["candidate"]
            || receipt["evidence"]["tree"] != plan["binding"]["tree"]
            || self.journal.events().iter().any(|event| {
                event["step"] == plan["binding"]["checkStep"]
                    && event["attempt"] == 1
                    && matches!(
                        event["kind"].as_str(),
                        Some("intent" | "check started" | "check ended")
                    )
                    && event["seq"].as_u64().unwrap_or(0) >= receipt["seq"].as_u64().unwrap_or(0)
            })
        {
            return Err(inconsistent());
        }
        let evidence = receipt["evidence"]["checks"]
            .as_array()
            .ok_or_else(inconsistent)?;
        let mut previous = 0usize;
        for item in evidence {
            let index = selected
                .iter()
                .position(|check| item["id"] == check.id)
                .ok_or_else(inconsistent)?;
            let row = rows
                .iter()
                .find(|(number, spawned, _)| *number == index && *spawned)
                .map(|(_, _, row)| row)
                .ok_or_else(inconsistent)?;
            if index < previous
                || item["exitCode"] != row["exitCode"]
                || item["ms"] != row["ms"]
                || item["output"]
                    .as_str()
                    .is_none_or(|output| output.len() > 4096)
                || !item["truncated"].is_boolean()
            {
                return Err(inconsistent());
            }
            let exit = row["exitCode"].as_i64().ok_or_else(inconsistent)?;
            if (125..=127).contains(&exit)
                || (exit != 0 && item["status"] != "failed")
                || (exit == 0
                    && item["status"] != "passed"
                    && !(item["status"] == "failed"
                        && item["note"] == "Named Cargo check ran zero passing tests in a suite."))
            {
                return Err(inconsistent());
            }
            previous = index + 1;
        }
        for (index, spawned, row) in &rows {
            let Some(exit) = row["exitCode"].as_i64().filter(|_| *spawned) else {
                continue;
            };
            if exit != 0
                && !(125..=127).contains(&exit)
                && !evidence
                    .iter()
                    .any(|item| item["id"] == selected[*index].id && item["status"] == "failed")
            {
                return Err(inconsistent());
            }
        }
        match receipt["outcome"].as_str() {
            Some("attached")
                if evidence.len() == selected.len()
                    && receipt["nextReview"].as_u64()
                        == plan["step"]
                            .as_str()
                            .and_then(|s| s.strip_prefix("review "))
                            .and_then(|n| n.parse::<u64>().ok())
                            .map(|n| n + 1)
                    && receipt.get("reason").is_none() => {}
            Some("owner")
                if receipt.get("nextReview").is_none()
                    && matches!(
                        receipt["reason"].as_str(),
                        Some(
                            "A named gap check failed."
                                | "The reserved named gap batch has no complete recorded result."
                                | "A named gap check could not start or finish with a known result."
                                | "The named gap evidence does not fit a screened review request."
                        )
                    )
                    && if receipt["reason"] == "A named gap check failed." {
                        evidence.iter().any(|item| item["status"] == "failed")
                    } else if receipt["reason"]
                        == "The named gap evidence does not fit a screened review request."
                    {
                        evidence.len() == selected.len()
                    } else {
                        evidence.len() < selected.len()
                    } => {}
            _ => return Err(inconsistent()),
        }
        Ok(())
    }

    pub(in crate::code_package) fn require_named_gap_approval(&mut self, tree: &str) -> Step<()> {
        let plans: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "named gap plan")
            .cloned()
            .collect();
        if plans.is_empty() {
            return Ok(());
        }
        if plans.len() != 1 {
            return self.infra("named gap checks", Err(inconsistent()));
        }
        let plan = &plans[0];
        let selected = plan_selection(self, plan);
        let selected = self.infra("named gap checks", selected)?;
        let receipts: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "named gap receipt")
            .cloned()
            .collect();
        if receipts.len() != 1 {
            return self.infra("named gap checks", Err(inconsistent()));
        }
        let validated = self.validate_named_receipt(plan, &selected, &receipts[0]);
        self.infra("named gap checks", validated)?;
        if plan["binding"]["tree"] == tree
            && receipts[0]["evidence"]["checks"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item["status"] == "failed"))
        {
            self.out.insert("verdict".into(), json!("blocked"));
            if let Some(round) = self
                .out
                .get_mut("rounds")
                .and_then(Value::as_array_mut)
                .and_then(|rounds| rounds.last_mut())
            {
                round["verdict"] = json!("blocked");
            }
            self.out
                .insert("stoppedAt".into(), json!("named gap check failed"));
            self.out.insert(
                "next".into(),
                json!("Inspect the named gap check evidence. This tree cannot be approved."),
            );
            return Err(Halt);
        }
        Ok(())
    }
}
