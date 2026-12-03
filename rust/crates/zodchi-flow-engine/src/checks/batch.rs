mod resume;
mod timeout_retry;

use super::*;

pub const PRE_REVIEW_SOURCE: &str = "project.levels.preReview";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedCheck {
    pub id: String,
    pub cmd: String,
    pub timeout_sec: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeoutRetry {
    pub origin_attempt: u32,
    pub origin_done_seq: u64,
    pub question_seq: u64,
    pub answer_seq: u64,
}

impl CheckBatch<'_> {
    pub fn run(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        self.run_prepared(
            slot,
            journal,
            paths,
            cache,
            AdditionalChecks::default(),
            export,
        )
    }

    pub fn run_with_pre_review(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        selected: &[TimedCheck],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        self.run_inner(
            slot,
            journal,
            paths,
            cache,
            AdditionalChecks::default(),
            selected,
            export,
        )
    }

    pub(crate) fn run_prepared(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        additional: AdditionalChecks<'_>,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        self.run_inner(slot, journal, paths, cache, additional, &[], export)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_inner(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        additional: AdditionalChecks<'_>,
        selected: &[TimedCheck],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        let fast_commands: Vec<String> = selected.iter().map(|c| c.cmd.clone()).collect();
        let groups = self.command_groups(additional, &fast_commands);
        slot.set_repository(paths)?;
        let step = self.step;
        let attempt = self.attempt;
        let tree = self.tree;
        let intent = journal.last("intent", step, attempt);
        if intent.is_some_and(|event| event["tree"] != tree) {
            return Ok(CheckOutcome::Unknown(
                "the candidate tree changed after this check attempt began".into(),
            ));
        }
        let recovered = if selected.is_empty() {
            self.recover(journal, &groups)
        } else {
            self.recover_inner(journal, &groups, selected)
        };
        let mut evidence = match recovered {
            Ok(evidence) => evidence,
            Err(why) => return Ok(CheckOutcome::Unknown(why)),
        };
        let mut checkout = paths.parent.join("checkout");
        if next_combined(&groups, &evidence).is_some() {
            if evidence.is_empty() {
                let workspace = match intent.and_then(|event| event["workspaceId"].as_str()) {
                    Some(id) => id.to_string(),
                    None => self.append_intent(journal, 1)?,
                };
                checkout = paths.checkout(cache, |staging| {
                    self.export_pinned(staging, &workspace, export)
                })?;
            } else {
                let workspace = intent
                    .and_then(|event| event["workspaceId"].as_str())
                    .unwrap_or("");
                if !paths.resume_checkout(workspace, tree)? {
                    return Ok(CheckOutcome::Unknown("the checkout of the completed commands was replaced or no longer matches the candidate; pending commands may need its files".into()));
                }
            }
            if let Some(env) = self.environment.extra {
                paths.create_env_cache(env)?;
            }
            self.run_pending(
                slot,
                journal,
                &checkout,
                paths.check_root(),
                &self.environment,
                None,
                &groups,
                selected,
                &mut evidence,
                false,
            )?;
        }
        slot.annotate_damage(&mut evidence);
        slot.release_and_sweep(journal, paths);
        Ok(CheckOutcome::Finished { checkout, evidence })
    }

    fn command_groups<'a>(
        &'a self,
        additional: AdditionalChecks<'a>,
        selected_commands: &'a [String],
    ) -> Vec<CommandGroup<'a>> {
        let mut groups = vec![
            ("setup", additional.setup, true),
            (self.checks.0, self.checks.1, false),
        ];
        if !selected_commands.is_empty() {
            groups.push((PRE_REVIEW_SOURCE, selected_commands, false));
        }
        groups.push((self.verify.0, self.verify.1, false));
        groups.push(("project.full", additional.full, false));
        groups
    }

    fn append_intent(&self, journal: &mut Journal, lane: usize) -> Result<String> {
        self.append_intent_with_cargo(journal, lane, None)
    }

    fn append_intent_with_cargo(
        &self,
        journal: &mut Journal,
        lane: usize,
        cargo_policy: Option<&str>,
    ) -> Result<String> {
        let id = format!("{:032x}", rand::random::<u128>());
        let mut event = json!({ "kind": "intent", "step": self.step, "round": self.round, "attempt": self.attempt,
            "effect": "run checks", "digest": sha256_hex(self.tree), "tree": self.tree, "head": self.head, "workspaceId": id });
        if lane > 1 {
            event["workspaceSlot"] = json!(lane);
        }
        if let Some(policy) = cargo_policy {
            event["cargoTargetPolicy"] = json!(policy);
        }
        journal.append(event)?;
        Ok(id)
    }

    fn append_candidate_intent(
        &self,
        journal: &mut Journal,
        lane: usize,
        policy: &Value,
        borrowed: Option<(&str, TimeoutRetry)>,
    ) -> Result<String> {
        let id = borrowed.map_or_else(
            || format!("{:032x}", rand::random::<u128>()),
            |(id, _)| id.to_string(),
        );
        let mut event = json!({ "kind": "intent", "step": self.step, "round": self.round, "attempt": self.attempt,
            "effect": "run checks", "digest": sha256_hex(self.tree), "tree": self.tree, "head": self.head,
            "workspaceId": id, "checkPolicy": policy, "policyDigest": sha256_hex(policy.to_string()),
            "logs": self.logs.display().to_string() });
        if let Some((_, retry)) = borrowed {
            event["timeoutRetry"] = json!({ "originAttempt": retry.origin_attempt,
                "originDoneSeq": retry.origin_done_seq, "questionSeq": retry.question_seq,
                "answerSeq": retry.answer_seq });
        }
        if lane > 1 {
            event["workspaceSlot"] = json!(lane);
        }
        journal.append(event)?;
        Ok(id)
    }

    fn export_pinned(
        &self,
        staging: &Path,
        workspace_id: &str,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        export(staging)?;
        if Git::new(staging).rev("HEAD^{tree}")? != self.tree {
            return fail("The verification checkout does not match the pinned candidate tree.");
        }
        write_json_atomic(
            &staging.join(CHECK_WORKSPACE),
            &json!({ "id": workspace_id, "tree": self.tree }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_pending(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        checkout: &Path,
        check_root: &Path,
        environment: &CommandEnvironment<'_>,
        budget: Option<CheckCpuBudget>,
        groups: &[CommandGroup<'_>],
        selected: &[TimedCheck],
        evidence: &mut Vec<Value>,
        single: bool,
    ) -> Result<()> {
        let step = self.step;
        let attempt = self.attempt;
        let tree = self.tree;
        let bash = find_bash();
        let _ = fs::create_dir_all(self.logs);
        let descendant_dir = slot.descendant_dir(check_root)?.to_path_buf();
        while let Some((source, cmd, number)) = next_combined(groups, evidence) {
            let log = command_log(self.logs, source, number);
            let mut event = json!({ "step": step, "attempt": attempt, "tree": tree, "commandIndex": evidence.len() + 1 });
            let (pid, mut result) = run_one_for_batch(
                &bash,
                cmd,
                source,
                checkout,
                &log,
                if source == PRE_REVIEW_SOURCE {
                    Duration::from_secs(selected[number - 1].timeout_sec)
                } else {
                    self.limit
                },
                environment,
                Some(&descendant_dir),
                budget,
                |pid, job| slot.record_start(journal, event.clone(), pid, job),
            )?;
            if source == PRE_REVIEW_SOURCE {
                result["checkId"] = json!(selected[number - 1].id);
                result["timeoutSec"] = json!(selected[number - 1].timeout_sec);
            }
            if evidence.is_empty() {
                slot.annotate_damage(std::slice::from_mut(&mut result));
            }
            event["pid"] = json!(pid);
            event["result"] = result.clone();
            slot.record_end(journal, event)?;
            crate::boundary::cut(&format!("{step} {source} #{number}"));
            evidence.push(result);
            if single {
                break;
            }
        }
        Ok(())
    }

    /// A start without a result is ambiguous even after reaping. Only replay a complete prefix of receipts.
    pub(super) fn recover(
        &self,
        journal: &Journal,
        groups: &[CommandGroup<'_>],
    ) -> std::result::Result<Vec<Value>, String> {
        self.recover_inner(journal, groups, &[])
    }

    fn recover_inner(
        &self,
        journal: &Journal,
        groups: &[CommandGroup<'_>],
        selected: &[TimedCheck],
    ) -> std::result::Result<Vec<Value>, String> {
        let mut evidence = Vec::new();
        let mut started = None;
        let unknown = |index| {
            format!("check command {index} has no matching result for this candidate; inspect the logs before rerunning")
        };
        for event in journal.events().iter().filter(|event| {
            event["step"] == self.step
                && event["attempt"] == self.attempt
                && matches!(
                    event["kind"].as_str(),
                    Some("check started" | "check ended")
                )
        }) {
            let index = evidence.len() + 1;
            let Some((source, cmd, number)) = next_combined(groups, &evidence) else {
                return Err(unknown(index));
            };
            if event["tree"] != self.tree || event["commandIndex"] != index {
                return Err(unknown(index));
            }
            let pid = event["pid"].as_u64();
            if event["kind"] == "check started" {
                if started.is_some() || pid.is_none() {
                    return Err(unknown(index));
                }
                started = pid;
            } else {
                let result = &event["result"];
                let log = command_log(self.logs, source, number);
                if pid != started
                    || result["command"] != cmd
                    || result["source"] != source
                    || result["log"] != log.display().to_string()
                    || result.get("exitCode").is_none()
                    || (source == PRE_REVIEW_SOURCE
                        && (result["checkId"] != selected[number - 1].id
                            || result["timeoutSec"] != selected[number - 1].timeout_sec))
                {
                    return Err(unknown(index));
                }
                evidence.push(result.clone());
                started = None;
            }
        }
        if started.is_some() {
            return Err(unknown(evidence.len() + 1));
        }
        Ok(evidence)
    }
}

/// Each group needs successful results from the previous groups. Setup also stops on its first failure.
pub(super) fn next_command<'a>(
    groups: &[CommandGroup<'a>],
    mut evidence: &[Value],
) -> Option<(&'a str, &'a str, usize)> {
    for &(source, commands, stop_on_failure) in groups {
        let index = evidence.len();
        if let Some(command) = commands.get(index) {
            return (!stop_on_failure || passed(evidence)).then_some((
                source,
                command.as_str(),
                index + 1,
            ));
        }
        if !passed(&evidence[..commands.len()]) {
            return None;
        }
        evidence = &evidence[commands.len()..];
    }
    None
}

fn next_combined<'a>(
    groups: &[CommandGroup<'a>],
    mut evidence: &[Value],
) -> Option<(&'a str, &'a str, usize)> {
    if !groups.iter().any(|g| g.0 == PRE_REVIEW_SOURCE) {
        return next_command(groups, evidence);
    }
    let mut gate_passed = true;
    for (group_index, &(source, commands, stop_on_failure)) in groups.iter().enumerate() {
        if source == PRE_REVIEW_SOURCE {
            if let Some(command) = commands.get(evidence.len()) {
                return Some((source, command, evidence.len() + 1));
            }
            gate_passed &= passed(&evidence[..commands.len()]);
            evidence = &evidence[commands.len()..];
            if !gate_passed {
                return None;
            }
            continue;
        }
        if let Some(command) = commands.get(evidence.len()) {
            return (!stop_on_failure || passed(evidence)).then_some((
                source,
                command,
                evidence.len() + 1,
            ));
        }
        let ok = passed(&evidence[..commands.len()]);
        evidence = &evidence[commands.len()..];
        if group_index == 1 {
            gate_passed &= ok;
        } else if !ok {
            return None;
        }
    }
    None
}

#[cfg(test)]
#[path = "batch/admitted_caller_tests.rs"]
mod admitted_caller_tests;
