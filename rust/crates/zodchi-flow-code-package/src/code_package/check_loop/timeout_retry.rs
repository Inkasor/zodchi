use super::super::*;

pub(in crate::code_package) const CHECK_TIMEOUT: &str = "check timeout";

fn initial_receipts_trusted(events: &[Value], intent: &Value, done: &Value) -> bool {
    let Some(rows) = done["result"]["evidence"].as_array() else {
        return false;
    };
    let relevant: Vec<_> = events
        .iter()
        .filter(|event| {
            event["step"] == done["step"]
                && event["attempt"] == done["attempt"]
                && matches!(
                    event["kind"].as_str(),
                    Some("check started" | "check ended")
                )
        })
        .collect();
    let mut position = 0;
    for (index, row) in rows
        .iter()
        .filter(|row| row["source"] != verify::levels::pre_review::NAMED_LOOP_SOURCE)
        .enumerate()
    {
        let Some(start) = relevant.get(position) else {
            return false;
        };
        let (start, end) = if start["kind"] == "check started" {
            position += 1;
            (Some(*start), relevant.get(position).copied())
        } else {
            (None, Some(*start))
        };
        let Some(end) = end else {
            return false;
        };
        position += 1;
        let start_seq = start.and_then(|event| event["seq"].as_u64());
        let end_seq = end["seq"].as_u64();
        let mut annotated = end["result"].clone();
        let note = annotated["note"].as_str().unwrap_or("");
        let separator = if note.is_empty() { "" } else { "\n" };
        annotated["note"] = json!(format!(
            "{note}{separator}a damaged check slot receipt was replaced"
        ));
        if end["kind"] != "check ended"
            || end["tree"] != done["result"]["tree"]
            || end["commandIndex"] != index + 1
            || (end["result"] != *row && (index != 0 || annotated != *row))
            || end_seq.is_none_or(|seq| {
                seq <= intent["seq"].as_u64().unwrap_or(0)
                    || seq >= done["seq"].as_u64().unwrap_or(0)
            })
            || start.is_some_and(|event| {
                event["pid"] != end["pid"]
                    || event["tree"] != end["tree"]
                    || event["commandIndex"] != end["commandIndex"]
                    || start_seq.is_none_or(|seq| {
                        seq <= intent["seq"].as_u64().unwrap_or(0) || seq >= end_seq.unwrap_or(0)
                    })
            })
            || (start.is_none() && !end["pid"].is_null())
        {
            return false;
        }
    }
    position == relevant.len()
}

impl Run {
    pub(in crate::code_package) fn run_ordinary_checks(
        &mut self,
        step: &str,
        round: u32,
        privacy_cycle: u32,
    ) -> Step<Value> {
        let wait = self
            .journal
            .events()
            .iter()
            .rev()
            .find(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == CHECK_TIMEOUT
                    && event["step"] == step
            })
            .cloned();
        let retry = if let Some(waiting) = &wait {
            let origin = waiting["originAttempt"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok());
            let question_seq = waiting["seq"].as_u64();
            let answers: Vec<_> = self
                .journal
                .events()
                .iter()
                .filter(|event| {
                    event["kind"] == "rerun"
                        && event["step"] == step
                        && event["answerType"] != CHECK_FIX_LIMIT
                        && event["seq"].as_u64() > question_seq
                })
                .collect();
            if answers.len() > 1
                || answers.first().is_some_and(|answer| {
                    answer["answerType"] != CHECK_TIMEOUT || answer["questionSeq"] != waiting["seq"]
                })
            {
                return self.timeout_inconsistent(step);
            }
            match (origin, question_seq, answers.first()) {
                (Some(origin_attempt), Some(question_seq), Some(answer)) => {
                    if self.attempt(step) != origin_attempt.saturating_add(1) {
                        return self.timeout_inconsistent(step);
                    }
                    Some(checks::TimeoutRetry {
                        origin_attempt,
                        origin_done_seq: waiting["originDoneSeq"].as_u64().unwrap_or(0),
                        question_seq,
                        answer_seq: answer["seq"].as_u64().unwrap_or(0),
                    })
                }
                (Some(origin_attempt), Some(_), None) if self.attempt(step) == origin_attempt => {
                    return self.wait_check_timeout(step, round, privacy_cycle, waiting.clone());
                }
                _ => return self.timeout_inconsistent(step),
            }
        } else if self.journal.events().iter().any(|event| {
            event["kind"] == "done"
                && event["step"] == step
                && event["attempt"]
                    .as_u64()
                    .is_some_and(|attempt| attempt < u64::from(self.attempt(step)))
                && event["result"]["evidence"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(checks::command_timed_out))
        }) {
            return self.timeout_inconsistent(step);
        } else {
            None
        };
        let result = self.run_checks_inner(
            step,
            round,
            review_repair_checks::CheckTarget::Ordinary { retry },
        );
        let result = match result {
            Ok(result) => result,
            Err(halt) => {
                if retry.is_some() {
                    self.out.insert(
                        "next".into(),
                        json!("Recover the original evidence and resume the answered attempt, or close the run."),
                    );
                }
                return Err(halt);
            }
        };
        self.check_tests_first_tree(step, result["tree"].as_str())?;
        let rows = result["evidence"].as_array().cloned().unwrap_or_default();
        if !rows.iter().any(checks::command_timed_out) {
            return Ok(result);
        }
        let attempt = self.attempt(step);
        let done = self.journal.last("done", step, attempt).cloned();
        let intent = self.journal.last("intent", step, attempt).cloned();
        let (Some(done), Some(intent)) = (done, intent) else {
            return self.infra(
                step,
                fail("Check timeout retry is unavailable for this candidate."),
            );
        };
        if !intent["policyDigest"].is_string() {
            self.stop_unsupported_timeout(step, &result)?;
            return Ok(result);
        }
        if done["result"] != result
            || self.journal.all("intent", step, attempt).len() != 1
            || self.journal.all("done", step, attempt).len() != 1
        {
            return self.timeout_inconsistent(step);
        }
        if retry.is_none() && !initial_receipts_trusted(self.journal.events(), &intent, &done) {
            return self.timeout_inconsistent(step);
        }
        let failures: Vec<String> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row["exitCode"] != 0 && !checks::command_timed_out(row))
            .map(|(index, row)| {
                format!("{} (exit {})", checks::name(&rows, index), row["exitCode"])
            })
            .collect();
        let question = if failures.is_empty() {
            "Checks reached their time limit. Reply retry to rerun only timed-out commands, then run the resume command.".to_string()
        } else {
            format!("Settled checks failed: {}. These failures remain after a retry. Reply retry to rerun only timed-out commands, then run the resume command.", failures.join(", "))
        };
        let waiting = json!({ "kind": "waiting", "step": step, "round": round,
            "attempt": attempt, "originAttempt": attempt, "originDoneSeq": done["seq"],
            "privacyCycle": privacy_cycle, "tree": result["tree"], "policyDigest": intent["policyDigest"],
            "reason": CHECK_TIMEOUT, "question": question });
        self.retain_timeout_candidate(step, round, privacy_cycle, &waiting)?;
        let recorded = self.journal.append(waiting.clone());
        self.infra(step, recorded)?;
        self.wait_check_timeout(step, round, privacy_cycle, waiting)
    }

    fn wait_check_timeout(
        &mut self,
        step: &str,
        round: u32,
        privacy_cycle: u32,
        waiting: Value,
    ) -> Step<Value> {
        let valid = waiting["round"] == round
            && waiting["privacyCycle"] == privacy_cycle
            && waiting["attempt"] == waiting["originAttempt"]
            && self.journal.events().iter().any(|event| {
                event["kind"] == "done"
                    && event["step"] == step
                    && event["round"] == round
                    && event["attempt"] == waiting["originAttempt"]
                    && event["seq"] == waiting["originDoneSeq"]
                    && event["result"]["tree"] == waiting["tree"]
            })
            && self.journal.events().iter().any(|event| {
                event["kind"] == "intent"
                    && event["step"] == step
                    && event["attempt"] == waiting["originAttempt"]
                    && event["tree"] == waiting["tree"]
                    && event["policyDigest"] == waiting["policyDigest"]
                    && event["policyDigest"].is_string()
            });
        if !valid {
            return self.timeout_inconsistent(step);
        }
        self.retain_timeout_candidate(step, round, privacy_cycle, &waiting)?;
        self.keep_claim = true;
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("reason".into(), json!(CHECK_TIMEOUT));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("{CHECK_TIMEOUT} at {step}")),
        );
        self.out
            .insert("question".into(), waiting["question"].clone());
        self.out.insert(
            "next".into(),
            json!(format!(
                "Reply retry and run {}.",
                owner_io::resume_command(&self.id)
            )),
        );
        Err(Halt)
    }

    fn retain_timeout_candidate(
        &mut self,
        step: &str,
        round: u32,
        privacy_cycle: u32,
        waiting: &Value,
    ) -> Step<()> {
        let tree = waiting["tree"].as_str().unwrap_or("");
        let attempt = waiting["originAttempt"].as_u64().unwrap_or(0) as u32;
        if let Some(project) = &self.project {
            let waiting_id = format!(
                "{}/check-timeout/{}/{privacy_cycle}",
                self.id,
                gateway::slug(step)
            );
            let pin = candidate::pin(
                project,
                &self.git,
                &waiting_id,
                attempt,
                &self.base,
                tree,
                &self.args.label,
            );
            let mut retained = self.infra("pin candidate", pin)?;
            retained["round"] = json!(round);
            self.out.insert("candidate".into(), retained);
        }
        Ok(())
    }

    fn timeout_inconsistent<T>(&mut self, step: &str) -> Step<T> {
        self.halt_infra(
            step,
            format!("check timeout at {step}"),
            "Check timeout retry evidence is inconsistent.".into(),
        );
        self.out.insert(
            "next".into(),
            json!(
                "Recover the original evidence and resume the answered attempt, or close the run."
            ),
        );
        Err(Halt)
    }

    pub(in crate::code_package) fn stop_unsupported_timeout(
        &mut self,
        step: &str,
        result: &Value,
    ) -> Step<()> {
        let evidence = result["evidence"].as_array();
        let timeout_only = evidence.is_some_and(|rows| {
            rows.iter().any(checks::command_timed_out)
                && rows
                    .iter()
                    .all(|row| row["exitCode"] == 0 || checks::command_timed_out(row))
        });
        if timeout_only {
            self.halt_infra(
                step,
                format!("check timeout at {step}"),
                "Check timeout retry is unavailable for this candidate.".into(),
            );
            self.out
                .insert("next".into(), json!("Close or redefine the package."));
            return Err(Halt);
        }
        Ok(())
    }
}
