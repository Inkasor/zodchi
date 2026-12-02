use super::*;

/// Waiting foreground runs have no result file. The journal has their latest review and its evidence gaps.
pub fn recorded_findings(events: &[Value]) -> Option<Vec<String>> {
    let (index, review) = events.iter().enumerate().rfind(|(_, event)| {
        event["kind"] == "done"
            && event["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("review "))
            && event["result"]["findings"].is_array()
    })?;
    let findings = review["result"]["findings"].as_array()?;
    if !findings.is_empty() || review["result"]["verdict"] != "blocked" {
        return Some(
            findings
                .iter()
                .map(|finding| {
                    finding_text(
                        finding,
                        severity(finding["severity"].as_str().unwrap_or("")),
                    )
                })
                .collect(),
        );
    }
    let gaps = events[index + 1..].iter().find(|event| {
        event["kind"] == "gaps"
            && event["step"] == review["step"]
            && event["attempt"] == review["attempt"]
    });
    Some(
        gaps.into_iter()
            .flat_map(|event| event["gaps"].as_array().into_iter().flatten())
            .filter(|gap| gap["state"] == "finding")
            .map(|gap| {
                gap_finding_text(
                    gap["id"].as_str().unwrap_or(""),
                    gap["what"].as_str().unwrap_or(""),
                    gap["why"].as_str().unwrap_or(""),
                )
            })
            .collect(),
    )
}

// Each ledger event is a complete snapshot. This makes replay independent of review files, which
// are attachments rather than journal receipts, and lets a cut between reviews resume exactly.
pub(super) fn findings_ledger(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .rev()
        .find(|event| event["kind"] == "findings ledger")
        .and_then(|event| event["findings"].as_array())
        .cloned()
        .unwrap_or_default()
}

// A zero-context Git diff reports new-side ranges; a deletion-only hunk is at its start.
pub(super) fn changed_line_in_diff(diff: &str, line: u64) -> bool {
    diff.lines()
        .filter_map(|text| {
            let hunk = text.strip_prefix("@@ ")?;
            let new_range = hunk.split_ascii_whitespace().nth(1)?.strip_prefix('+')?;
            let (start, count) = match new_range.split_once(',') {
                Some((start, count)) => (start.parse::<u64>().ok()?, count.parse::<u64>().ok()?),
                None => (new_range.parse::<u64>().ok()?, 1),
            };
            Some((start, count))
        })
        .any(|(start, count)| {
            let end = start.saturating_add(count.saturating_sub(1));
            line >= start.saturating_sub(FINDING_HUNK_DISTANCE)
                && line <= end.saturating_add(FINDING_HUNK_DISTANCE)
        })
}

pub(super) fn finding_location(location: &str) -> Option<(&str, Option<u64>)> {
    let location = location.trim();
    let (path, line) = match location.split_once(':') {
        Some((path, suffix)) => {
            let digits = suffix
                .split(|ch: char| !ch.is_ascii_digit())
                .next()
                .unwrap_or("");
            (path, digits.parse::<u64>().ok().filter(|line| *line > 0))
        }
        None => (location, None),
    };
    (!path.is_empty()).then_some((path, line))
}

// `changed` identifies a location in the latest fix, not the cumulative package diff. A finding
// once deferred stays deferred: repeating it in a later review must not turn it into a blocker.
pub(super) fn advance_findings_ledger(
    previous: &[Value],
    round: u32,
    findings: &[Value],
    changed: impl Fn(&str) -> bool,
) -> Vec<Value> {
    let mut ledger = previous.to_vec();
    for entry in &mut ledger {
        let id = entry["id"].as_str().unwrap_or("");
        let current = findings
            .iter()
            .find(|finding| finding["id"].as_str() == Some(id));
        let state = if current.is_some() { "open" } else { "closed" };
        if let Some(finding) = current {
            entry["finding"] = finding.clone();
            entry["severity"] = finding["severity"].clone();
        }
        if let Some(history) = entry["history"].as_array_mut() {
            history.push(json!({ "round": round, "state": state }));
        }
    }
    for finding in findings {
        let id = finding["id"].as_str().unwrap_or("");
        if ledger.iter().any(|entry| entry["id"].as_str() == Some(id)) {
            continue;
        }
        let blocker = finding["blocker"]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.trim().is_empty());
        let deferred =
            round > 1 && !blocker && !changed(finding["location"].as_str().unwrap_or(""));
        ledger.push(json!({
            "id": id, "firstRound": round, "severity": finding["severity"],
            "finding": finding, "deferred": deferred,
            "history": [{ "round": round, "state": "new" }],
        }));
    }
    ledger
}

pub(super) fn round_limit_options(expert_used: bool, isolated: bool) -> Vec<&'static str> {
    let mut options = Vec::new();
    if !expert_used {
        options.push("expert");
    }
    if isolated {
        options.push("accept");
    }
    options
}

/// `assessed` includes the findings ledger and any resolved gap decisions. An
/// open gap waits in the review step, before this decision can be reached.
pub fn review_round_action<'a>(
    round: u32,
    limit: u32,
    word: &str,
    assessed: &'static str,
    events: &'a [Value],
) -> (&'static str, ReviewAction<'a>) {
    let expert_used = round > limit;
    let verdict = match (expert_used, assessed, word) {
        (true, "approved", "changes_requested") => "changes_requested",
        (true, "approved", "blocked") => "blocked",
        _ => assessed,
    };
    let action = if round >= limit
        && (verdict == "changes_requested" || (expert_used && word == "blocked"))
    {
        // Admission happened at reply time. Replay the pinned model and direction,
        // without consulting the current model table or revalidating an old receipt.
        match events.iter().rfind(|event| {
            event["kind"] == "rerun"
                && event["answerType"] == REVIEW_ROUND_LIMIT
                && event["round"] == round
        }) {
            Some(answer) if answer["ownerAnswer"] == "accept" => ReviewAction::Accept,
            Some(answer) => ReviewAction::Expert {
                role: EXPERT_ROLE,
                answer,
            },
            None => ReviewAction::Wait { expert_used },
        }
    } else {
        match verdict {
            "approved" => ReviewAction::Approve,
            "blocked" if word == "blocked" => ReviewAction::Stop("review verdict blocked"),
            "blocked" => ReviewAction::Stop("review verdict changes_requested without findings"),
            _ => ReviewAction::CloseFindings,
        }
    };
    (verdict, action)
}

pub(super) fn open_important(ledger: &[Value]) -> Vec<Value> {
    ledger
        .iter()
        .filter(|entry| {
            entry["deferred"] != true
                && severity(entry["severity"].as_str().unwrap_or("")) == "important"
                && entry["history"]
                    .as_array()
                    .and_then(|history| history.last())
                    .is_some_and(|item| item["state"] != "closed")
        })
        .cloned()
        .collect()
}

pub(super) fn not_converging(events: &[Value], round: u32) -> bool {
    if round < 3 {
        return false;
    }
    let counts: Option<Vec<usize>> = (round - 2..=round)
        .map(|n| {
            events
                .iter()
                .rev()
                .find(|event| {
                    event["kind"] == "findings ledger"
                        && event["round"] == n
                        && event["assessed"] != false
                })
                .and_then(|event| event["findings"].as_array())
                .map(|ledger| open_important(ledger).len())
        })
        .collect();
    counts.is_some_and(|counts| counts[2] > 0 && counts[1] >= counts[0] && counts[2] >= counts[1])
}

pub(super) fn continued_before_round(events: &[Value], round: u32) -> bool {
    events
        .iter()
        .rev()
        .find_map(|event| {
            if event["kind"] != "rerun" {
                return None;
            }
            let decision_round = event["step"]
                .as_str()?
                .strip_prefix("not-converging ")?
                .parse::<u32>()
                .ok()?;
            (decision_round < round).then_some(event["ownerAnswer"] == "continue")
        })
        .unwrap_or(false)
}

impl GapOption {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Attach => "attach context or verification",
            Self::ReviewAgain => "review again",
        }
    }

    pub(super) fn parse(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|option| option.label() == label)
    }
}

pub(super) fn gap_ids(gaps: &[Value]) -> impl Iterator<Item = &str> {
    gaps.iter()
        .map(|gap| gap["id"].as_str().expect("waiting review gap has an id"))
}

pub(super) fn gap_template(gaps: &[Value]) -> String {
    gap_ids(gaps)
        .map(|id| {
            format!(
                "{id}: {}\n<one or more lines of explanation>",
                GapOption::Accept.label()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn invalid_gap_reply(gaps: &[Value], error: GatewayError) -> GatewayError {
    let options = GapOption::ALL.map(GapOption::label).join(", ");
    let choices = gap_ids(gaps)
        .map(|id| format!("{id}: {options}"))
        .collect::<Vec<_>>()
        .join("\n");
    // The CLI recognizes the `Reply needs` prefix as a wrong call in agent mode.
    GatewayError(format!(
        "Reply needs a decision for every open review gap. {}\n\nOpen gaps and accepted options:\n{choices}\n\nAnswer file template:\n{}",
        error.0, gap_template(gaps),
    ))
}

impl GapDecision {
    pub(super) fn to_json(&self) -> Value {
        json!({ "id": self.id, "option": self.option.label(), "material": self.material })
    }

    pub(super) fn from_json(decision: &Value) -> Option<Self> {
        Some(Self {
            id: decision["id"].as_str()?.to_string(),
            option: GapOption::parse(decision["option"].as_str()?)?,
            material: decision["material"].as_str()?.to_string(),
        })
    }
}

pub(super) fn gap_decisions(text: &str, gaps: &[Value]) -> Result<Vec<GapDecision>> {
    let mut decisions: Vec<GapDecision> = Vec::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let number = index + 1;
        let header = line.split_once(':').filter(|(id, _)| is_gap_id(id.trim()));
        if let Some((id, option)) = header {
            let id = id.trim();
            if !gap_ids(gaps).any(|open| open == id) {
                return fail(format!("Line {number}: Unknown review gap {id}."));
            }
            if decisions.iter().any(|decision| decision.id == id) {
                return fail(format!("Line {number}: Repeated review gap {id}."));
            }
            let option = GapOption::parse(option.trim()).ok_or_else(|| {
                GatewayError(format!(
                    "Line {number}: Unrecognized option for review gap {id}."
                ))
            })?;
            decisions.push(GapDecision {
                id: id.to_string(),
                option,
                material: String::new(),
            });
        } else if let Some(decision) = decisions.last_mut() {
            decision.material.push_str(line);
            decision.material.push('\n');
        } else if !line.trim().is_empty() {
            return fail(format!(
                "Line {number}: Start the reply with a line of the form <gap id>: <option>."
            ));
        }
    }
    for id in gap_ids(gaps) {
        if !decisions.iter().any(|decision| decision.id == id) {
            return fail(format!("Missing decision for review gap {id}."));
        }
    }
    Ok(decisions)
}

pub(super) fn is_gap_id(id: &str) -> bool {
    id.strip_prefix('g')
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(review, index)| {
            [review, index]
                .into_iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

/// Severity of a finding: important blocks; nit and pre-existing do not. Older words are mapped; anything else is
/// read as important, so an unreadable finding never approves a change.
pub(super) fn severity(word: &str) -> &'static str {
    match word.to_lowercase().as_str() {
        "important" | "blocking" => "important",
        "nit" | "should_fix" | "note" | "minor" => "nit",
        "pre-existing" => "pre-existing",
        _ => "important",
    }
}

pub(super) fn finding_text(finding: &Value, severity: &str) -> String {
    let id = finding["id"].as_str().unwrap_or("F?");
    let location = finding["location"].as_str().unwrap_or("");
    let problem = finding["problem"].as_str().unwrap_or("");
    format!("{id} {severity} {location}: {problem}")
}

pub(super) fn gap_finding_text(id: &str, what: &str, why: &str) -> String {
    format!("{id} important evidence gap: {what}\n  {why}")
}

pub(super) fn review_gap_evidence(review: &Value) -> std::result::Result<Vec<GapEvidence>, String> {
    let Some(gaps) = review.get("gaps") else {
        return Ok(Vec::new());
    };
    let gaps = gaps.as_array().ok_or("gaps is a list")?;
    gaps.iter()
        .map(|gap| {
            let (Some(what), Some(why), Some(writer_closeable)) = (
                gap["what"].as_str(),
                gap["why"].as_str(),
                gap["writerCloseable"].as_bool(),
            ) else {
                return Err("a gap needs what and why text and a writerCloseable boolean".into());
            };
            if gap.as_object().is_none_or(|fields| fields.len() != 3) {
                return Err("a gap has unexpected fields".into());
            }
            Ok(GapEvidence {
                what: what.into(),
                why: why.into(),
                writer_closeable,
            })
        })
        .collect()
}

// Match an open gap across reviews by its "what", ignoring case and runs of whitespace.
pub(super) fn gap_identity(what: &str) -> String {
    what.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl ReviewGap {
    pub(super) fn to_json(&self) -> Value {
        let state = match self.state {
            GapState::Open => "open",
            GapState::Finding => "finding",
            GapState::Accepted => "accepted",
            GapState::ContextAttached => "context attached",
            GapState::ReviewAgain => "review again",
            GapState::Superseded => "superseded",
        };
        json!({
            "id": self.id, "what": self.evidence.what, "why": self.evidence.why,
            "writerCloseable": self.evidence.writer_closeable, "state": state,
        })
    }
}

impl Run {
    pub(super) fn wait_round_limit(&mut self, round: u32, review: &Value, used: bool) -> Step<()> {
        let step = format!(
            "stop rule: {} review rounds without approval",
            self.args.rounds
        );
        let open = open_important(&findings_ledger(self.journal.events()));
        let prior = self
            .journal
            .events()
            .iter()
            .rev()
            .find(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == REVIEW_ROUND_LIMIT
                    && event["round"] == round
            })
            .cloned();
        let (model, model_note) = if used {
            (Value::Null, "The expert round was used.".to_string())
        } else if let Some(waiting) = &prior {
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
        };
        let mut choices = String::new();
        for option in round_limit_options(used, self.args.isolated) {
            choices.push_str(option);
            choices.push_str(if option == "accept" { " or " } else { ", " });
        }
        choices.push_str("the close command");
        let question = if used {
            let raw = self
                .journal
                .read_value(&format!("reviews/review-{}.json", self.review_number))
                .unwrap_or(Value::Null);
            format!("After {} ordinary rounds, {model_note} Expert review verdict: {}. Summary: {}. Not verified: {}. Open important findings and history: {}. Choose {choices}.", self.args.rounds, review["verdict"].as_str().unwrap_or(""), review["summary"].as_str().unwrap_or(""), raw["notVerified"], json!(open))
        } else {
            format!("After {} review rounds, open important findings and history: {}. {model_note} Choose {choices}.", self.args.rounds, json!(open))
        };
        if !self.journal.last_event().is_some_and(|event| {
            event["kind"] == "waiting"
                && event["reason"] == REVIEW_ROUND_LIMIT
                && event["round"] == round
        }) {
            let attempt = self.attempt(&step);
            let record = self.journal.append(json!({ "kind": "waiting", "step": step, "round": round,
                "attempt": attempt, "reason": REVIEW_ROUND_LIMIT, "question": question,
                "findings": open, "expertUsed": used, "expertModel": model, "modelNote": model_note }));
            self.infra(&step, record)?;
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out
            .insert("stoppedAt".into(), json!(REVIEW_ROUND_LIMIT));
        self.out.insert("question".into(), json!(question));
        self.out.insert(
            "next".into(),
            json!(format!(
                "Use zodchi flow reply {} --file <text>, then resume, or close the run.",
                self.id
            )),
        );
        self.keep_claim = true;
        Err(Halt)
    }

    pub(super) fn convergence_reply(&mut self, round: u32) -> Step<String> {
        let step = format!("{NOT_CONVERGING} {round}");
        if let Some(answer) = self
            .journal
            .events()
            .iter()
            .rev()
            .find(|event| event["kind"] == "rerun" && event["step"] == step)
            .and_then(|event| event["ownerAnswer"].as_str())
            .map(String::from)
        {
            return Ok(answer);
        }
        let open = open_important(&findings_ledger(self.journal.events()));
        let question = format!("Open important findings and history: {}. Reply with accept (isolated candidate only), continue (one more round), or close.", json!(open));
        if !self
            .journal
            .last_event()
            .is_some_and(|event| event["kind"] == "waiting" && event["step"] == step)
        {
            let attempt = self.attempt(&step);
            let record =
                self.journal
                    .append(json!({ "kind": "waiting", "step": step, "round": round,
                "attempt": attempt, "reason": NOT_CONVERGING, "question": question,
                "findings": open, "options": ["accept", "continue", "close"] }));
            self.infra(&step, record)?;
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("stoppedAt".into(), json!(NOT_CONVERGING));
        self.out.insert("question".into(), json!(question));
        self.out.insert(
            "next".into(),
            json!(format!(
                "Use zodchi flow reply {} --file <text>, then resume.",
                self.id
            )),
        );
        self.keep_claim = true;
        Err(Halt)
    }

    pub(super) fn review_round(&mut self, round: &ReviewRound<'_>) -> Step<RoundVerdict> {
        let previous_writer_review = self.review_number;
        let mut reply = None;
        loop {
            self.review_number += 1;
            let step = format!("review {}", self.review_number);
            let (review, reported) =
                self.review(round, &step, previous_writer_review, reply.as_ref())?;
            let findings = strings(&review["findings"]);
            let raw = self
                .journal
                .read_value(&format!("reviews/review-{}.json", self.review_number))
                .ok_or_else(|| GatewayError("The recorded review is missing.".into()));
            let raw = self.infra(&step, raw)?;
            let saved = self
                .journal
                .events()
                .iter()
                .find(|event| event["kind"] == "findings ledger" && event["step"] == step)
                .cloned();
            let ledger = if let Some(event) = saved {
                event["findings"].as_array().cloned().unwrap_or_default()
            } else {
                let previous = findings_ledger(self.journal.events());
                let staging = if round.commit["staging"].is_object() {
                    &round.commit["staging"]
                } else {
                    round.commit
                };
                let parent = staging["parent"].as_str().unwrap_or("");
                let commit = staging["commit"].as_str().unwrap_or(parent);
                let mut changed = HashSet::new();
                for finding in raw["findings"].as_array().into_iter().flatten() {
                    if let Some((path, line)) =
                        finding_location(finding["location"].as_str().unwrap_or(""))
                    {
                        let diff = self.git.run(&[
                            "diff",
                            "--no-color",
                            "--no-ext-diff",
                            "--no-textconv",
                            "--no-renames",
                            "--unified=0",
                            "--inter-hunk-context=0",
                            parent,
                            commit,
                            "--",
                            path,
                        ]);
                        let diff = self.infra(&step, diff)?;
                        if line.map_or(!diff.is_empty(), |line| changed_line_in_diff(&diff, line)) {
                            changed.insert(finding["location"].as_str().unwrap_or("").to_string());
                        }
                    }
                }
                let ledger = if raw["verdict"] == "blocked" && findings.is_empty() {
                    previous
                } else {
                    advance_findings_ledger(
                        &previous,
                        round.n,
                        raw["findings"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                        |location| changed.contains(location),
                    )
                };
                let assessed = !(raw["verdict"] == "blocked" && findings.is_empty());
                let record = self.journal.append(json!({ "kind": "findings ledger", "step": step, "round": round.n, "assessed": assessed, "findings": ledger }));
                self.infra(&step, record)?;
                ledger
            };
            self.out.insert("findings".into(), json!(ledger));
            let important: Vec<String> = ledger
                .iter()
                .filter(|entry| {
                    entry["deferred"] != true
                        && severity(entry["severity"].as_str().unwrap_or("")) == "important"
                        && entry["history"]
                            .as_array()
                            .and_then(|h| h.last())
                            .is_some_and(|h| h["state"] != "closed")
                })
                .map(|entry| finding_text(&entry["finding"], "important"))
                .collect();
            let word = review["verdict"].as_str().unwrap_or("");
            let blocked_on_gaps = word == "blocked" && findings.is_empty();
            let verdict =
                if word == "blocked" || (word == "changes_requested" && findings.is_empty()) {
                    "blocked"
                } else if !important.is_empty() {
                    "changes_requested"
                } else {
                    "approved"
                };
            let active_findings = ledger
                .iter()
                .filter(|entry| {
                    entry["deferred"] != true
                        && entry["history"]
                            .as_array()
                            .and_then(|h| h.last())
                            .is_some_and(|h| h["state"] != "closed")
                })
                .map(|entry| {
                    finding_text(
                        &entry["finding"],
                        severity(entry["severity"].as_str().unwrap_or("")),
                    )
                })
                .collect();
            let mut outcome = RoundVerdict {
                review,
                findings: active_findings,
                important,
                verdict,
            };
            let reported = blocked_on_gaps.then_some(reported);
            let writer_findings = self.track_gaps(round.n, &step, &outcome.review, reported)?;
            let mut waiting = false;
            if blocked_on_gaps {
                if !writer_findings.is_empty() {
                    outcome.findings = writer_findings.clone();
                    outcome.important = writer_findings;
                    outcome.verdict = "changes_requested";
                } else if self.gaps.iter().any(|gap| gap.state == GapState::Open) {
                    waiting = true;
                } else {
                    outcome.verdict = if outcome.important.is_empty() {
                        "approved"
                    } else {
                        "changes_requested"
                    };
                }
            }
            self.show_review_round(round, &outcome);
            if waiting {
                let answer = self.review_gap_reply(round.n, &step, round.candidate)?;
                if answer
                    .decisions
                    .iter()
                    .any(|decision| decision.option != GapOption::Accept)
                {
                    reply = Some(answer);
                    continue;
                }
                outcome.verdict = if outcome.important.is_empty() {
                    "approved"
                } else {
                    "changes_requested"
                };
                self.show_review_round(round, &outcome);
            }
            return Ok(outcome);
        }
    }

    pub(super) fn show_review_round(&mut self, round: &ReviewRound<'_>, outcome: &RoundVerdict) {
        self.out
            .insert("openFindings".into(), json!(outcome.findings));
        self.out.insert("verdict".into(), json!(outcome.verdict));
        self.push_round(json!({
            "n": round.n, "checks": round.checks, "commit": round.commit, "review": outcome.review,
            "verification": round.verification, "verdict": outcome.verdict,
        }));
    }

    pub(super) fn record_gaps(
        &mut self,
        step: &str,
        round: u32,
        attempt: u32,
        gaps: Vec<Value>,
    ) -> Step<()> {
        if !gaps.is_empty() && self.journal.last("gaps", step, attempt).is_none() {
            let record = self.journal.append(json!({
                "kind": "gaps", "step": step, "round": round, "attempt": attempt, "gaps": gaps,
            }));
            self.infra(step, record)?;
        }
        Ok(())
    }

    pub(super) fn track_gaps(
        &mut self,
        round: u32,
        step: &str,
        review: &Value,
        reported: Option<Vec<GapEvidence>>,
    ) -> Step<Vec<String>> {
        let (mut accepted, mut previous): (Vec<_>, Vec<_>) = std::mem::take(&mut self.gaps)
            .into_iter()
            .partition(|gap| gap.state == GapState::Accepted);
        let mut current = Vec::new();
        if let Some(reported) = reported {
            if reported.is_empty() {
                current.push(ReviewGap {
                    id: format!("g{}-0", self.review_number),
                    evidence: GapEvidence {
                        what: review["summary"]
                            .as_str()
                            .unwrap_or("The reviewer could not establish enough evidence.")
                            .to_string(),
                        why: "The reviewer did not name a specific evidence gap.".into(),
                        writer_closeable: false,
                    },
                    state: GapState::Open,
                });
            }
            // An accepted gap stays waived. Match each remaining report to at most one unresolved gap,
            // including one sent to a writer or re-review that has yet to settle it.
            for (index, evidence) in reported.into_iter().enumerate() {
                let identity = gap_identity(&evidence.what);
                let id = match previous
                    .iter()
                    .position(|gap| gap_identity(&gap.evidence.what) == identity)
                {
                    Some(index) => previous.remove(index).id,
                    None if accepted
                        .iter()
                        .any(|gap| gap_identity(&gap.evidence.what) == identity) =>
                    {
                        continue
                    }
                    None => format!("g{}-{}", self.review_number, index + 1),
                };
                let state = if evidence.writer_closeable && round < self.args.rounds {
                    GapState::Finding
                } else {
                    GapState::Open
                };
                current.push(ReviewGap {
                    id,
                    evidence,
                    state,
                });
            }
        }
        for gap in &mut previous {
            gap.state = GapState::Superseded;
        }
        let writer_findings = current
            .iter()
            .filter(|gap| gap.state == GapState::Finding)
            .map(|gap| gap_finding_text(&gap.id, &gap.evidence.what, &gap.evidence.why))
            .collect();
        if !current.is_empty() || !previous.is_empty() {
            let snapshot = current
                .iter()
                .chain(&previous)
                .chain(&accepted)
                .map(ReviewGap::to_json)
                .collect();
            self.record_gaps(step, round, self.attempt(step), snapshot)?;
        }
        accepted.extend(current);
        self.gaps = accepted;
        Ok(writer_findings)
    }

    pub(super) fn review_gap_reply(
        &mut self,
        round: u32,
        review_step: &str,
        candidate: &str,
    ) -> Step<GapReply> {
        let step = format!("{REVIEW_GAPS} {}", self.review_number);
        let attempt = self.attempt(review_step);
        if let Some(event) = self.journal.last("rerun", &step, attempt) {
            let seq = event["seq"].as_u64().expect("journal sequence");
            let decisions = event["ownerAnswer"]
                .as_array()
                .and_then(|answers| {
                    answers
                        .iter()
                        .map(GapDecision::from_json)
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| GatewayError("The saved review gap reply is unreadable.".into()));
            let decisions = self.infra(&step, decisions)?;
            let mut changed = Vec::with_capacity(decisions.len());
            for decision in &decisions {
                let gap = self
                    .gaps
                    .iter_mut()
                    .find(|gap| gap.id == decision.id)
                    .expect("validated gap id");
                gap.state = match decision.option {
                    GapOption::Accept => GapState::Accepted,
                    GapOption::Attach => GapState::ContextAttached,
                    GapOption::ReviewAgain => GapState::ReviewAgain,
                };
                changed.push(gap.to_json());
            }
            self.record_gaps(&step, round, attempt, changed)?;
            return Ok(GapReply { seq, decisions });
        }
        let gaps: Vec<_> = self
            .gaps
            .iter()
            .filter(|gap| gap.state == GapState::Open)
            .collect();
        let items = gaps
            .iter()
            .map(|gap| {
                format!(
                    "- {}  {}\n  {}",
                    gap.id, gap.evidence.what, gap.evidence.why
                )
            })
            .collect::<Vec<_>>();
        let question = format!(
            "The reviewer needs a decision on each of these evidence gaps.\n{}\n\n\
             For each gap, use `<gap id>: accept`, `<gap id>: attach context or verification`, or `<gap id>: review again`. \
             Put any supporting material under that gap's line. Repeat --context <path> for exact repository-relative paths from the checked candidate when choosing attach context or verification.", items.join("\n"),
        );
        let gaps: Vec<_> = gaps.into_iter().map(ReviewGap::to_json).collect();
        if self.journal.last("waiting", &step, attempt).is_none() {
            let repo = self.git.run(&["rev-parse", "--show-toplevel"]);
            let repo = self.infra(&step, repo)?;
            let record = self.journal.append(json!({
                "kind": "waiting", "step": step, "round": round, "attempt": attempt, "reason": REVIEW_GAPS,
                "candidate": candidate, "contextRepo": repo.trim(),
                "question": question, "gaps": gaps, "options": GapOption::ALL.map(GapOption::label),
            }));
            self.infra(&step, record)?;
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("stoppedAt".into(), json!(REVIEW_GAPS));
        self.out.insert("question".into(), json!(question));
        self.out.insert("openGaps".into(), json!(gaps));
        self.out.insert(
            "next".into(),
            json!(format!(
                "Use zodchi flow reply {} --file <answer.txt> [--context <path> ...], then resume.",
                self.id
            )),
        );
        self.keep_claim = true;
        Err(Halt)
    }
}

#[allow(
    dead_code,
    reason = "repair admission has no production caller until the opt-in round is wired"
)]
#[path = "review_repair_plan.rs"]
pub(super) mod review_repair_plan;

#[allow(
    dead_code,
    reason = "the repair review record has no production caller until the opt-in round is wired"
)]
#[path = "review_repair_review.rs"]
pub(super) mod review_repair_review;
