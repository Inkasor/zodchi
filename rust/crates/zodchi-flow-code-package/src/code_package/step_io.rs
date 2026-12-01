use super::*;

pub fn queue_remark(journal: &Journal, name: &str, text: &str, result: &mut Value) -> Result<bool> {
    let live = journal.active();
    let events = journal.snapshot()?;
    let last = journal::last_state_event(&events).unwrap_or(&Value::Null);
    let awaiting_model = last["kind"] == "submitted"
        || (last["kind"] == "intent" && last["effect"] == "gateway job");
    result["step"] = json!("next model step");
    if live || awaiting_model {
        result["afterStep"] = last["step"].clone();
        journal.write_value(
            &format!("{}/{name}.json", journal::PENDING_REMARKS),
            &json!({
                "text": text, "afterStep": last["step"],
            }),
        )?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn render(template: &str, vars: &[(&str, String)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{{{k}}}}}"), v);
    }
    out
}

pub(super) fn schema(text: &str) -> Value {
    serde_json::from_str(text).expect("the schemas of this version are JSON")
}

impl Run {
    pub(super) fn attempt(&self, step: &str) -> u32 {
        let answers = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "rerun"
                    && event["answerType"] == CHECK_FIX_LIMIT
                    && event["step"] == step
            })
            .count() as u32;
        self.journal.attempt(step).saturating_sub(answers)
    }

    pub(super) fn done(&self, step: &str) -> Option<Value> {
        self.journal
            .last("done", step, self.attempt(step))
            .map(|e| e["result"].clone())
    }

    pub(super) fn record_done(&mut self, step: &str, round: u32, result: Value) -> Result<()> {
        let attempt = self.attempt(step);
        self.journal.append(json!({ "kind": "done", "step": step, "round": round, "attempt": attempt, "result": result }))
    }

    pub(super) fn record_intent(
        &mut self,
        step: &str,
        round: u32,
        effect: &str,
        digest: &str,
        extra: Value,
    ) -> Result<()> {
        let attempt = self.attempt(step);
        let mut e = json!({ "kind": "intent", "step": step, "round": round, "attempt": attempt, "effect": effect, "digest": digest });
        if let (Some(m), Some(x)) = (e.as_object_mut(), extra.as_object()) {
            for (k, v) in x {
                m.insert(k.clone(), v.clone());
            }
        }
        self.journal.append(e)
    }

    /// A stop the run can be resumed from: the claim stays open; `next` says how to go on.
    pub(super) fn halt_infra(&mut self, step: &str, stopped_at: String, what: String) {
        self.keep_claim = true;
        let attempt = self.attempt(step);
        let _ = self.journal.append(json!({ "kind": "stop", "step": step, "attempt": attempt, "stoppedAt": stopped_at, "what": what }));
        let claim = claims::file(&self.claims_dir, &self.args.label);
        let next = if stopped_at.starts_with("unknown outcome") {
            format!("Neither the journal, Git nor the gateway can settle whether {step} took effect ({what}). Look at it; when you are sure, run it again under a new key: zodchi flow code-package --resume {} --rerun \"{step}\". The claim {} stays open meanwhile.", self.id, claim.display())
        } else {
            format!("Fix the cause, then resume: zodchi flow code-package --resume {} (it polls what was submitted), or with --rerun \"{step}\" to run that step again under a new key. The claim {} stays open meanwhile.", self.id, claim.display())
        };
        self.out.insert("stoppedAt".into(), json!(stopped_at));
        self.out.insert("infra".into(), json!(what));
        self.out.insert("next".into(), json!(next));
    }

    /// Turns an error of a step into a resumable stop.
    pub(super) fn infra<T>(&mut self, step: &str, r: Result<T>) -> Step<T> {
        r.map_err(|e| {
            self.halt_infra(step, format!("infrastructure at {step}"), e.0);
            Halt
        })
    }

    pub(super) fn attach_remarks(
        &mut self,
        step: &str,
        round: u32,
        role: &str,
        prompt: &mut String,
    ) -> Result<()> {
        let attempt = self.attempt(step);
        if ["intent", "done", "safety blocked"]
            .iter()
            .any(|kind| self.journal.last(kind, step, attempt).is_some())
        {
            return Ok(());
        }
        let pending = self
            .journal
            .pending_remarks_for_role(self.journal.events(), Some(role))?;
        if pending.is_empty() {
            return Ok(());
        }
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        prompt.push_str(
            "\n\nOwner remarks for this step. Use them as context within the agreed scope.",
        );
        for remark in &pending {
            prompt.push_str("\n\nOwner remark:\n");
            prompt.push_str(&scrubber.text(&remark.text, &places));
        }
        let ids = json!(pending.iter().map(|remark| &remark.id).collect::<Vec<_>>());
        if !self
            .journal
            .last("remarks attached", step, attempt)
            .is_some_and(|event| event["remarkIds"] == ids)
        {
            self.journal.append(json!({ "kind": "remarks attached", "step": step, "round": round, "attempt": attempt, "remarkIds": ids }))?;
        }
        Ok(())
    }

    pub(super) fn call_result(
        &mut self,
        step: &str,
        round: u32,
        result: std::result::Result<Value, gateway::CallError>,
    ) -> Step<Value> {
        match result {
            Ok(data) => Ok(data),
            Err(gateway::CallError::Stop { at, reason }) if at == format!("budget at {step}") => {
                self.keep_claim = true;
                self.out.insert("stoppedAt".into(), json!(at));
                self.out.insert("status".into(), json!("waiting"));
                self.out.insert("question".into(), json!(reason));
                self.out.insert("next".into(), json!(format!("Extend the budget with zodchi flow budget {} --add-calls <n> or --add-minutes <n>, then resume.", self.id)));
                if !self.journal.last_event().is_some_and(|e| {
                    e["kind"] == "waiting" && e["reason"] == "budget" && e["step"] == step
                }) {
                    let record = self.journal.append(json!({ "kind": "waiting", "step": step, "round": round, "reason": "budget", "question": reason }));
                    self.infra(step, record)?;
                }
                Err(Halt)
            }
            Err(gateway::CallError::Stop { at, reason })
                if at == format!("provider safety at {step}") =>
            {
                self.out.insert("verdict".into(), json!("blocked"));
                self.out.insert("stoppedAt".into(), json!(at));
                self.out.insert("reason".into(), json!(reason));
                Err(Halt)
            }
            Err(gateway::CallError::Stop { at, reason }) => {
                self.halt_infra(step, at, reason);
                Err(Halt)
            }
            Err(gateway::CallError::Context { bytes }) => {
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("context too large at {step}")),
                );
                self.out.insert("next".into(), json!(format!("The request of {step} is {} KB with its required attachments, over the gateway's {} KB: split the package or claim fewer files. Nothing was submitted.", bytes / 1024, LIMIT_PROMPT / 1024)));
                Err(Halt)
            }
        }
    }
}
