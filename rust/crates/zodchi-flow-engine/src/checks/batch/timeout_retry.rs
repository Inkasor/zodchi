use super::*;

pub(super) const INCONSISTENT: &str = "Check timeout retry evidence is inconsistent.";

struct Receipt {
    index: usize,
    end: Value,
}

fn retry_fields(value: &Value) -> Option<TimeoutRetry> {
    Some(TimeoutRetry {
        origin_attempt: u32::try_from(value["originAttempt"].as_u64()?).ok()?,
        origin_done_seq: value["originDoneSeq"].as_u64()?,
        question_seq: value["questionSeq"].as_u64()?,
        answer_seq: value["answerSeq"].as_u64()?,
    })
}

fn unique_event(events: &[Value], seq: u64) -> Option<&Value> {
    let mut found = events.iter().filter(|event| event["seq"] == seq);
    let event = found.next()?;
    found.next().is_none().then_some(event)
}

impl CheckBatch<'_> {
    pub(super) fn retry_origin(
        &self,
        journal: &Journal,
        policy: &Value,
        retry: TimeoutRetry,
        groups: &[CommandGroup<'_>],
        selected: &[TimedCheck],
    ) -> std::result::Result<(Value, Vec<Value>), String> {
        let invalid = || INCONSISTENT.to_string();
        if retry.origin_attempt.checked_add(1) != Some(self.attempt)
            || !(retry.origin_done_seq < retry.question_seq
                && retry.question_seq < retry.answer_seq)
        {
            return Err(invalid());
        }
        let events = journal.events();
        let done = unique_event(events, retry.origin_done_seq).ok_or_else(invalid)?;
        let wait = unique_event(events, retry.question_seq).ok_or_else(invalid)?;
        let answer = unique_event(events, retry.answer_seq).ok_or_else(invalid)?;
        let digest = sha256_hex(policy.to_string());
        if done["kind"] != "done"
            || done["step"] != self.step
            || done["round"] != self.round
            || done["attempt"] != retry.origin_attempt
            || done["result"]["tree"] != self.tree
            || wait["kind"] != "waiting"
            || wait["reason"] != "check timeout"
            || answer["kind"] != "rerun"
            || answer["answerType"] != "check timeout"
            || !(answer["ownerAnswer"] == "retry"
                || (answer["actor"] == "program" && answer["ownerAnswer"].is_null()))
            || wait["step"] != self.step
            || answer["step"] != self.step
            || wait["round"] != self.round
            || answer["round"] != self.round
            || wait["originAttempt"] != retry.origin_attempt
            || wait["attempt"] != retry.origin_attempt
            || answer["originAttempt"] != retry.origin_attempt
            || wait["tree"] != self.tree
            || answer["tree"] != self.tree
            || wait["originDoneSeq"] != retry.origin_done_seq
            || answer["originDoneSeq"] != retry.origin_done_seq
            || answer["questionSeq"] != retry.question_seq
            || wait["policyDigest"] != digest
            || answer["policyDigest"] != digest
            || done["result"]["ok"] != false
            || wait["privacyCycle"] != answer["privacyCycle"]
            || events
                .iter()
                .filter(|event| {
                    event["kind"] == "rerun" && event["questionSeq"] == retry.question_seq
                })
                .count()
                != 1
            || events
                .iter()
                .filter(|event| {
                    event["kind"] == "done"
                        && event["step"] == self.step
                        && event["attempt"] == retry.origin_attempt
                })
                .count()
                != 1
            || events
                .iter()
                .filter(|event| {
                    event["kind"] == "waiting"
                        && event["reason"] == "check timeout"
                        && event["step"] == self.step
                        && event["originDoneSeq"] == retry.origin_done_seq
                })
                .count()
                != 1
            || events.iter().any(|event| {
                event["kind"] == "rerun"
                    && event["step"] == self.step
                    && event["seq"]
                        .as_u64()
                        .is_some_and(|seq| seq > retry.origin_done_seq && seq < retry.answer_seq)
            })
        {
            return Err(invalid());
        }
        let mut intents = events.iter().filter(|event| {
            event["kind"] == "intent"
                && event["step"] == self.step
                && event["attempt"] == retry.origin_attempt
        });
        let intent = intents.next().ok_or_else(invalid)?;
        let prior_count = events
            .iter()
            .filter(|event| {
                event["kind"] == "intent"
                    && event["step"] == self.step
                    && event["effect"] == "run checks"
                    && event["seq"].as_u64() < intent["seq"].as_u64()
            })
            .count();
        let name = crate::gateway::slug(self.step);
        let name = if prior_count == 0 {
            name
        } else {
            format!("{name}-retry-{}", prior_count + 1)
        };
        let expected_logs = journal.file(&format!("logs/{name}"));
        if intents.next().is_some()
            || intent["tree"] != self.tree
            || intent["round"] != self.round
            || intent["checkPolicy"] != *policy
            || intent["policyDigest"] != digest
            || intent["logs"] != expected_logs.display().to_string()
            || intent["effect"] != "run checks"
            || intent["digest"] != sha256_hex(self.tree)
            || intent["seq"]
                .as_u64()
                .is_none_or(|seq| seq >= retry.origin_done_seq)
            || events.iter().any(|event| {
                event["step"] == self.step
                    && event["attempt"] == retry.origin_attempt
                    && matches!(
                        event["kind"].as_str(),
                        Some("check started" | "check ended")
                    )
                    && event["seq"].as_u64().is_none_or(|seq| {
                        seq <= intent["seq"].as_u64().unwrap_or(0) || seq >= retry.origin_done_seq
                    })
            })
        {
            return Err(invalid());
        }
        let origin_batch = CheckBatch {
            step: self.step,
            round: self.round,
            attempt: retry.origin_attempt,
            tree: self.tree,
            head: self.head,
            logs: Path::new(intent["logs"].as_str().ok_or_else(invalid)?),
            limit: self.limit,
            environment: CommandEnvironment {
                repo: self.environment.repo,
                extra: self.environment.extra,
            },
            checks: self.checks,
            verify: self.verify,
        };
        let prior = if intent["timeoutRetry"].is_null() {
            Vec::new()
        } else {
            let prior_retry = retry_fields(&intent["timeoutRetry"]).ok_or_else(invalid)?;
            let (prior_intent, evidence) =
                origin_batch.retry_origin(journal, policy, prior_retry, groups, selected)?;
            if intent["workspaceId"] != prior_intent["workspaceId"]
                || intent["workspaceSlot"] != prior_intent["workspaceSlot"]
                || intent["seq"]
                    .as_u64()
                    .is_none_or(|seq| seq <= prior_retry.answer_seq)
            {
                return Err(invalid());
            }
            evidence
        };
        let (evidence, pending) = origin_batch.retry_recover(journal, groups, selected, &prior)?;
        let rows = done["result"]["evidence"].as_array().ok_or_else(invalid)?;
        if pending
            || !rows.starts_with(&evidence)
            || rows[evidence.len()..]
                .iter()
                .any(|row| row["source"] != "project.levels.namedChecks")
            || !rows.iter().any(command_timed_out)
        {
            return Err(invalid());
        }
        Ok((intent.clone(), evidence))
    }

    pub(super) fn retry_recover(
        &self,
        journal: &Journal,
        groups: &[CommandGroup<'_>],
        selected: &[TimedCheck],
        origin: &[Value],
    ) -> std::result::Result<(Vec<Value>, bool), String> {
        let invalid = || INCONSISTENT.to_string();
        let mut sequence = 0;
        let mut done = None;
        let mut receipts = Vec::new();
        let mut start: Option<Value> = None;
        for event in journal.events().iter().filter(|event| {
            event["step"] == self.step
                && event["attempt"] == self.attempt
                && matches!(
                    event["kind"].as_str(),
                    Some("intent" | "check started" | "check ended" | "done")
                )
        }) {
            let seq = event["seq"].as_u64().ok_or_else(invalid)?;
            let first_event = sequence == 0;
            if done.is_some() || seq <= sequence || first_event != (event["kind"] == "intent") {
                return Err(invalid());
            }
            sequence = seq;
            if event["kind"] == "intent" {
                continue;
            }
            if event["kind"] == "done" {
                if event["round"] != self.round || event["result"]["tree"] != self.tree {
                    return Err(invalid());
                }
                done = Some(event);
                continue;
            }
            if event["kind"] == "check ended" && event.get("result").is_none() {
                let index = start
                    .as_ref()
                    .map_or(&event["commandIndex"], |value| &value["commandIndex"]);
                return Err(format!("check command {index} has no matching result for this candidate; inspect the logs before rerunning"));
            }
            if event["tree"] != self.tree {
                return Err(invalid());
            }
            if event["kind"] == "check started" {
                if start.is_some() || event["pid"].as_u64().is_none() {
                    return Err(invalid());
                }
                start = Some(event.clone());
            } else {
                if let Some(begun) = start.take() {
                    if event["pid"] != begun["pid"]
                        || event["commandIndex"] != begun["commandIndex"]
                    {
                        return Err(format!("check command {} has no matching result for this candidate; inspect the logs before rerunning", begun["commandIndex"]));
                    }
                } else if !event["pid"].is_null() {
                    return Err(invalid());
                }
                let index = event["commandIndex"]
                    .as_u64()
                    .and_then(|v| usize::try_from(v).ok())
                    .ok_or_else(invalid)?;
                receipts.push(Receipt {
                    index,
                    end: event.clone(),
                });
            }
        }
        if let Some(begun) = start {
            return Err(format!("check command {} has no matching result for this candidate; inspect the logs before rerunning", begun["commandIndex"]));
        }
        let mut evidence = Vec::new();
        let mut receipt_index = 0;
        let mut pending = false;
        while let Some((source, cmd, number)) = next_combined(groups, &evidence) {
            let index = evidence.len() + 1;
            if origin
                .get(index - 1)
                .is_some_and(|row| !command_timed_out(row))
            {
                evidence.push(origin[index - 1].clone());
                continue;
            }
            let Some(receipt) = receipts.get(receipt_index) else {
                pending = true;
                break;
            };
            let result = &receipt.end["result"];
            let log = command_log(self.logs, source, number);
            if receipt.index != index
                || result["command"] != cmd
                || result["source"] != source
                || result["log"] != log.display().to_string()
                || result.get("exitCode").is_none()
                || (source == PRE_REVIEW_SOURCE
                    && (result["checkId"] != selected[number - 1].id
                        || result["timeoutSec"] != selected[number - 1].timeout_sec))
            {
                return Err(invalid());
            }
            evidence.push(result.clone());
            receipt_index += 1;
        }
        if receipt_index != receipts.len() {
            return Err(invalid());
        }
        if let Some(done) = done {
            let rows = done["result"]["evidence"].as_array().ok_or_else(invalid)?;
            if let (Some(first), Some(saved)) = (evidence.first_mut(), rows.first()) {
                if first != saved {
                    let mut annotated = first.clone();
                    let note = annotated["note"].as_str().unwrap_or("");
                    let separator = if note.is_empty() { "" } else { "\n" };
                    annotated["note"] = json!(format!(
                        "{note}{separator}a damaged check slot receipt was replaced"
                    ));
                    if annotated == *saved {
                        *first = saved.clone();
                    }
                }
            }
            if pending || !rows.starts_with(&evidence) {
                return Err(invalid());
            }
        }
        Ok((evidence, pending))
    }
}

impl CheckBatch<'_> {
    pub(super) fn candidate_policy(
        &self,
        groups: &[CommandGroup<'_>],
        selected: &[TimedCheck],
        package_digest: &str,
    ) -> Value {
        let groups: Vec<_> = groups
            .iter()
            .map(|(source, commands, stop)| {
                let durations: Vec<_> = commands
                    .iter()
                    .enumerate()
                    .map(|(index, _)| {
                        if *source == PRE_REVIEW_SOURCE {
                            json!({ "secs": selected[index].timeout_sec, "nanos": 0 })
                        } else {
                            json!({ "secs": self.limit.as_secs(), "nanos": self.limit.subsec_nanos() })
                        }
                    })
                    .collect();
                json!({ "source": source, "commands": commands, "stopOnFailure": stop, "durations": durations })
            })
            .collect();
        let ids: Vec<_> = selected.iter().map(|check| &check.id).collect();
        json!({ "packageDigest": package_digest, "groups": groups, "selectedIds": ids })
    }
}
