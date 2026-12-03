mod limit_question;
#[path = "review_repair_round_policy.rs"]
pub(super) mod review_repair_round_policy;

#[allow(unused_imports)]
pub(in crate::code_package) use review_repair_round_policy::{
    rr_bind_confirmation, rr_final_effect, RrBoundConfirmation,
};

use super::review_request::named_review_gap::NamedGapDecision;
use super::review_request::{
    blob_size, blob_text, gap_files_enabled, load_owner_context, owner_receipts, review_context,
    safe_context, valid_context_path, GapReviewTrigger, ReviewPromptInput,
};
use super::*;

pub(super) fn gap_context_receipts(
    events: &[Value],
    round: u32,
    candidate: &str,
    through_review: u32,
) -> Result<Vec<(String, String)>> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for event in events.iter().filter(|event| {
        event["kind"] == "automatic gap context"
            && event["outcome"] == "attached"
            && event["round"] == round
            && event["candidate"] == candidate
    }) {
        let invalid = || GatewayError("Invalid automatic gap context receipt.".into());
        let next = event["nextReview"].as_u64().ok_or_else(invalid)?;
        if next > u64::from(through_review) {
            continue;
        }
        for item in event["receipts"].as_array().ok_or_else(invalid)? {
            let path = item["path"]
                .as_str()
                .filter(|p| valid_context_path(p))
                .ok_or_else(invalid)?;
            let blob = item["blob"].as_str().ok_or_else(invalid)?;
            if !seen.insert(path.to_string()) {
                return Err(invalid());
            }
            result.push((path.to_string(), blob.to_string()));
        }
    }
    Ok(result)
}

pub(super) enum CandidateContextError {
    Pin,
    Prior(GatewayError),
    Budget(Option<usize>),
    InvalidPath(usize),
    NotRegular(usize),
    TooLarge(usize),
    NonText(usize),
    Screened(usize),
    AlreadyAttached(usize),
}

impl CandidateContextError {
    pub(super) fn owner_error(self) -> GatewayError {
        match self {
            Self::Pin => GatewayError("Reply needs a checked candidate pin to use --context.".into()),
            Self::Prior(error) => error,
            Self::Budget(_) | Self::TooLarge(_) => GatewayError(format!(
                "Reply needs explicit and owner review context within {} bytes.", LIMIT_PROMPT / 2
            )),
            Self::InvalidPath(number) => GatewayError(format!("Reply needs --context path #{number} to be an exact repository-relative Git path.")),
            Self::NotRegular(number) => GatewayError(format!("Reply needs --context path #{number} to be a regular file in the checked candidate.")),
            Self::NonText(number) => GatewayError(format!("Reply needs --context path #{number} to be UTF-8 text without NUL.")),
            Self::Screened(number) => GatewayError(format!("Reply needs --context path #{number} that review screening does not withhold.")),
            Self::AlreadyAttached(_) => unreachable!("owner admission skips duplicates"),
        }
    }

    fn automatic_reason(self) -> Result<String> {
        let reason = match self {
            Self::Pin => return fail("Invalid checked candidate pin for automatic gap context."),
            Self::Prior(error) => return Err(error),
            Self::Budget(None) => "the shared context budget is exhausted.".into(),
            Self::Budget(Some(n)) => {
                format!("requested path #{n} exceeds the shared context budget.")
            }
            Self::InvalidPath(n) => {
                format!("requested path #{n} is not an exact repository-relative Git path.")
            }
            Self::NotRegular(n) => format!(
                "requested path #{n} is missing or not a regular file in the checked candidate."
            ),
            Self::TooLarge(n) => {
                format!("requested path #{n} exceeds the individual context size limit.")
            }
            Self::NonText(n) => format!("requested path #{n} is not UTF-8 text without NUL."),
            Self::Screened(n) => format!("requested path #{n} was withheld by review screening."),
            Self::AlreadyAttached(n) => format!("requested path #{n} is already attached."),
        };
        Ok(reason)
    }
}

pub(super) fn admit_candidate_context(
    waiting: &Value,
    run: &Value,
    events: &[Value],
    paths: &[&str],
    scrubber: &Scrubber,
    places: &[(String, &str)],
    reject_attached: bool,
) -> std::result::Result<Value, CandidateContextError> {
    use CandidateContextError as Error;
    let candidate = waiting["candidate"]
        .as_str()
        .filter(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or(Error::Pin)?;
    let repo = waiting["contextRepo"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Pin)?;
    let git = Git::new(Path::new(repo));
    let explicit: Vec<String> = run["inputs"]["args"]["reviewContext"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let mut prior = owner_receipts(events, None).map_err(Error::Prior)?;
    if let (Some(round), Some(review)) = (
        waiting["round"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok()),
        waiting["step"]
            .as_str()
            .and_then(|s| s.strip_prefix("review gaps "))
            .and_then(|s| s.parse::<u32>().ok()),
    ) {
        prior.extend(gap_context_receipts(events, round, candidate, review).map_err(Error::Prior)?);
    }
    let retained = load_owner_context(&git, &prior, scrubber, places).map_err(Error::Prior)?;
    let explicit_files = review_context(&git, candidate, &explicit).map_err(|error| {
        if !reject_attached || error.0.starts_with("The review context exceeds ") {
            Error::Budget(None)
        } else {
            Error::Prior(error)
        }
    })?;
    let limit = LIMIT_PROMPT / 2;
    let mut used = retained
        .iter()
        .chain(&explicit_files)
        .try_fold(0usize, |n, (_, text)| n.checked_add(text.len()))
        .ok_or(Error::Budget(None))?;
    if used > limit || (reject_attached && used == limit) {
        return Err(Error::Budget(None));
    }
    let mut seen: HashSet<String> = explicit
        .into_iter()
        .chain(prior.into_iter().map(|(path, _)| path))
        .collect();
    let mut result = Vec::new();
    for (index, path) in paths.iter().enumerate() {
        let number = index + 1;
        if reject_attached && *path == ".." {
            return Err(Error::Screened(number));
        }
        if !valid_context_path(path) {
            return Err(Error::InvalidPath(number));
        }
        if !seen.insert((*path).to_string()) {
            if reject_attached {
                return Err(Error::AlreadyAttached(number));
            }
            continue;
        }
        let out = git
            .output(
                &[
                    "--literal-pathspecs",
                    "ls-tree",
                    "-z",
                    candidate,
                    "--",
                    path,
                ],
                &[],
                None,
            )
            .map_err(|error| {
                if reject_attached {
                    Error::Prior(error)
                } else {
                    Error::NotRegular(number)
                }
            })?;
        if reject_attached && !out.status.success() {
            return Err(Error::Prior(GatewayError(
                "Cannot read checked candidate tree.".into(),
            )));
        }
        let entry = std::str::from_utf8(&out.stdout)
            .ok()
            .and_then(|s| s.strip_suffix('\0'))
            .and_then(|s| s.split_once('\t'));
        let (meta, actual) = entry.ok_or(Error::NotRegular(number))?;
        let parts: Vec<_> = meta.split(' ').collect();
        if !out.status.success()
            || actual != *path
            || parts.len() != 3
            || !matches!(parts[0], "100644" | "100755")
            || parts[1] != "blob"
        {
            return Err(Error::NotRegular(number));
        }
        let size = blob_size(&git, parts[2]).map_err(|error| {
            if reject_attached {
                Error::Prior(error)
            } else {
                Error::NotRegular(number)
            }
        })?;
        if reject_attached && size > limit {
            return Err(Error::TooLarge(number));
        }
        used = used
            .checked_add(size)
            .filter(|n| *n <= limit)
            .ok_or(Error::Budget(Some(number)))?;
        let text = if reject_attached {
            let output = git
                .output(&["cat-file", "blob", parts[2]], &[], None)
                .map_err(Error::Prior)?;
            if !output.status.success() || output.stdout.len() != size {
                return Err(Error::Prior(GatewayError(
                    "Cannot read checked candidate blob.".into(),
                )));
            }
            if output.stdout.contains(&0) {
                return Err(Error::NonText(number));
            }
            String::from_utf8(output.stdout).map_err(|_| Error::NonText(number))?
        } else {
            blob_text(&git, parts[2], size).map_err(|_| Error::NonText(number))?
        };
        if !safe_context(path, &text, scrubber, places) {
            return Err(Error::Screened(number));
        }
        result.push(json!({ "path": path, "blob": parts[2] }));
    }
    Ok(json!(result))
}

pub(super) fn recorded_gap_context(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| event["kind"] == "automatic gap context")
        .filter_map(|event| event["message"].as_str().map(String::from))
        .collect()
}

enum GapContextDecision {
    Unchanged,
    Attached(u64),
    Owner(String),
}

type TrackedGaps = (Vec<String>, Vec<Option<Vec<String>>>);

impl Run {
    fn preflight_gap_context(
        &self,
        round: &ReviewRound<'_>,
        previous_writer_review: u32,
        receipts: &Value,
    ) -> Result<Option<&'static str>> {
        let number = self.review_number + 1;
        let step = format!("review {number}");
        let built = self.build_review_prompt(
            round,
            &step,
            previous_writer_review,
            ReviewPromptInput {
                review_number: number,
                trigger: GapReviewTrigger::Automatic(0),
                staged_gap_context: Some(receipts),
            },
        )?;
        let ScreenedPrompt::Prompt(prompt) = built else {
            return Ok(Some("required review material is withheld."));
        };
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        let pending = self
            .journal
            .pending_remarks_for_role(self.journal.events(), Some(REVIEWER_GATEWAY_ROLE))?;
        let mut size =
            prompt.len() + gateway::owner_suffix(&self.journal, &self.cfg, &places)?.len();
        if !pending.is_empty() {
            size += "\n\nOwner remarks for this step. Use them as context within the agreed scope."
                .len();
            for remark in pending {
                size = size.saturating_add(
                    "\n\nOwner remark:\n".len() + scrubber.text(&remark.text, &places).len(),
                );
            }
        }
        Ok((size > LIMIT_PROMPT)
            .then_some("the next review request would exceed the prompt limit."))
    }

    fn plan_gap_context_batch(
        &self,
        round: &ReviewRound<'_>,
        paths: &[String],
    ) -> Result<std::result::Result<Value, String>> {
        let root = self.git.run(&["rev-parse", "--show-toplevel"])?;
        let waiting = json!({
            "step": format!("review gaps {}", self.review_number),
            "round": round.n,
            "candidate": round.candidate,
            "contextRepo": root.trim(),
        });
        let run = self.journal.read_value("run.json").ok_or_else(|| {
            GatewayError("Cannot read run.json for automatic gap context.".into())
        })?;
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
        match admit_candidate_context(
            &waiting,
            &run,
            self.journal.events(),
            &paths,
            &scrubber,
            &places,
            true,
        ) {
            Ok(receipts) => Ok(Ok(receipts)),
            Err(error) => Ok(Err(error.automatic_reason()?)),
        }
    }
    fn automatic_gap_context(
        &mut self,
        round: &ReviewRound<'_>,
        step: &str,
        previous_writer_review: u32,
        requests: &[Option<Vec<String>>],
    ) -> Step<GapContextDecision> {
        let attempt = self.attempt(step);
        if let Some(saved) = self
            .journal
            .last("automatic gap context", step, attempt)
            .cloned()
        {
            let valid = saved["round"] == round.n
                && saved["candidate"] == round.candidate
                && saved["seq"].as_u64().is_some_and(|seq| seq > 0)
                && saved["message"].is_string()
                && match saved["outcome"].as_str() {
                    Some("attached") => {
                        saved["nextReview"] == self.review_number + 1
                            && saved["receipts"].as_array().is_some_and(|items| {
                                let mut paths = HashSet::new();
                                !items.is_empty()
                                    && items.len() <= 8
                                    && items.iter().all(|item| {
                                        item.as_object().is_some_and(|fields| fields.len() == 2)
                                            && item["path"].as_str().is_some_and(|path| {
                                                valid_context_path(path) && paths.insert(path)
                                            })
                                            && item["blob"].as_str().is_some_and(|blob| {
                                                matches!(blob.len(), 40 | 64)
                                                    && blob
                                                        .bytes()
                                                        .all(|byte| byte.is_ascii_hexdigit())
                                            })
                                    })
                            })
                    }
                    Some("owner") => {
                        saved.get("receipts").is_none() && saved.get("nextReview").is_none()
                    }
                    _ => false,
                };
            let saved = if valid {
                Ok(saved)
            } else {
                Err(GatewayError("The saved automatic gap context decision is unreadable or does not match this review.".into()))
            };
            let saved = self.infra(step, saved)?;
            return Ok(if saved["outcome"] == "attached" {
                GapContextDecision::Attached(saved["seq"].as_u64().expect("journal sequence"))
            } else {
                GapContextDecision::Owner(
                    saved["message"]
                        .as_str()
                        .expect("validated message")
                        .to_string(),
                )
            });
        }
        if requests.is_empty() || requests.iter().any(Option::is_none) {
            return Ok(GapContextDecision::Unchanged);
        }
        let attached: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "automatic gap context" && event["outcome"] == "attached"
            })
            .collect();
        let mut paths = Vec::new();
        let mut seen = HashSet::new();
        let reason = if attached.len() >= 2
            || attached
                .iter()
                .filter(|event| event["round"] == round.n)
                .count()
                >= 2
        {
            Some("the automatic re-review limit is reached.".to_string())
        } else {
            for path in requests.iter().flatten().flatten() {
                if seen.insert(path.clone()) {
                    paths.push(path.clone());
                }
            }
            (paths.len() > 8).then(|| "more than eight distinct paths were requested.".to_string())
        };
        let mut receipts = None;
        let reason = if reason.is_some() {
            reason
        } else {
            let plan = self.plan_gap_context_batch(round, &paths);
            match self.infra(step, plan)? {
                Err(reason) => Some(reason),
                Ok(value) => {
                    let preflight =
                        self.preflight_gap_context(round, previous_writer_review, &value);
                    let failure = self.infra(step, preflight)?;
                    if failure.is_none() {
                        receipts = Some(value);
                    }
                    failure.map(String::from)
                }
            }
        };
        let message = if let Some(reason) = reason {
            format!("Automatic gap context not attached after {step}: {reason}")
        } else {
            format!(
                "Automatic gap context attached after {step}: {}.",
                json!(paths)
            )
        };
        let mut row = json!({ "kind": "automatic gap context", "step": step, "round": round.n,
            "attempt": attempt, "candidate": round.candidate, "message": message,
            "outcome": if receipts.is_some() { "attached" } else { "owner" } });
        if let Some(receipts) = receipts {
            row["nextReview"] = json!(self.review_number + 1);
            row["receipts"] = receipts;
        }
        let record = self.journal.append(row);
        self.infra(step, record)?;
        let saved = self
            .journal
            .last("automatic gap context", step, attempt)
            .expect("saved decision");
        let decision = if saved["outcome"] == "attached" {
            GapContextDecision::Attached(saved["seq"].as_u64().expect("journal sequence"))
        } else {
            GapContextDecision::Owner(message)
        };
        cut(&format!("automatic gap context {step}"));
        Ok(decision)
    }
}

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
    pub(super) fn wait_round_limit(
        &mut self,
        round: u32,
        review: &Value,
        used: bool,
        post_expert: Option<Value>,
    ) -> Step<()> {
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
        let question = self.render_round_limit_question(review, used, prior.as_ref(), &open);
        let (model, model_note, mut question) = self.infra(&step, question)?;
        let active_wait = self.journal.last_event().filter(|event| {
            event["kind"] == "waiting"
                && event["reason"] == REVIEW_ROUND_LIMIT
                && event["round"] == round
        });
        if let Some(waiting) = active_wait {
            if let Some(saved) = waiting["question"].as_str() {
                question = saved.to_string();
            }
        } else {
            let attempt = self.attempt(&step);
            let mut waiting = json!({ "kind": "waiting", "step": step, "round": round,
                "attempt": attempt, "reason": REVIEW_ROUND_LIMIT, "question": question,
                "findings": open, "expertUsed": used, "expertModel": model, "modelNote": model_note });
            if let Some(binding) = post_expert {
                waiting["postExpert"] = binding;
            }
            let record = self.journal.append(waiting);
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
        let mut automatic = None;
        let mut named: Option<(u64, Value)> = None;
        loop {
            self.review_number += 1;
            let step = format!("review {}", self.review_number);
            let trigger = if let Some((seq, evidence)) = named.as_ref() {
                GapReviewTrigger::NamedCheck {
                    seq: *seq,
                    evidence,
                }
            } else if let Some(seq) = automatic.take() {
                GapReviewTrigger::Automatic(seq)
            } else if let Some(reply) = reply.as_ref() {
                GapReviewTrigger::Owner(reply)
            } else {
                GapReviewTrigger::Initial
            };
            let (review, reported) = self.review(round, &step, previous_writer_review, trigger)?;
            let named_review = named.take().is_some();
            reply = None;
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
            let (writer_findings, requests) =
                self.track_gaps(round.n, &step, &outcome.review, reported, &raw)?;
            let mut waiting = false;
            if blocked_on_gaps {
                if !writer_findings.is_empty() {
                    outcome.findings = writer_findings.clone();
                    outcome.important = writer_findings;
                    outcome.verdict = "changes_requested";
                    waiting =
                        self.gaps.iter().any(|gap| {
                            gap.state == GapState::Open
                                && (named_review
                                    || (self.levels.as_ref().is_some_and(|policy| {
                                        policy.gap_check_ids().next().is_some()
                                    }) && gap.evidence.what.starts_with("check:")))
                        });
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
                let wait_step = format!("{REVIEW_GAPS} {}", self.review_number);
                let attempt = self.attempt(&step);
                let has_decision = self
                    .journal
                    .last("automatic gap context", &step, attempt)
                    .is_some();
                let has_reply = self.journal.last("rerun", &wait_step, attempt).is_some();
                let existing_wait = self.journal.last("waiting", &wait_step, attempt).is_some();
                let has_named = self
                    .journal
                    .last("named gap plan", &step, attempt)
                    .is_some();
                if has_named && (has_reply || !outcome.important.is_empty()) {
                    self.named_gap_decision(round, &step, previous_writer_review, &raw, &requests)?;
                }
                let mut fallback = None;
                if !has_reply
                    && !named_review
                    && outcome.important.is_empty()
                    && (has_decision || has_named || !existing_wait)
                {
                    let run = self.journal.read_value("run.json").ok_or_else(|| {
                        GatewayError("Cannot read run.json for gap context eligibility.".into())
                    });
                    let enabled = gap_files_enabled(&self.infra(&step, run)?);
                    if !has_decision {
                        match self.named_gap_decision(
                            round,
                            &step,
                            previous_writer_review,
                            &raw,
                            &requests,
                        )? {
                            NamedGapDecision::Unchanged => {}
                            NamedGapDecision::Owner => {
                                let answer =
                                    self.review_gap_reply(round.n, &step, round.candidate, None)?;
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
                                return Ok(outcome);
                            }
                            NamedGapDecision::ReReview { seq, evidence } => {
                                named = Some((seq, evidence));
                                continue;
                            }
                        }
                    }
                    if enabled {
                        match self.automatic_gap_context(
                            round,
                            &step,
                            previous_writer_review,
                            &requests,
                        )? {
                            GapContextDecision::Unchanged => {}
                            GapContextDecision::Attached(seq) => {
                                automatic = Some(seq);
                                continue;
                            }
                            GapContextDecision::Owner(message) => fallback = Some(message),
                        }
                    }
                }
                let answer =
                    self.review_gap_reply(round.n, &step, round.candidate, fallback.as_deref())?;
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
        raw: &Value,
    ) -> Step<TrackedGaps> {
        let (mut accepted, mut previous): (Vec<_>, Vec<_>) = std::mem::take(&mut self.gaps)
            .into_iter()
            .partition(|gap| gap.state == GapState::Accepted);
        let mut current = Vec::new();
        let mut requests = Vec::new();
        if let Some(reported) = reported {
            if reported.is_empty() {
                requests.push(None);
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
                let named_request = evidence.what.starts_with("check:")
                    && self
                        .levels
                        .as_ref()
                        .is_some_and(|policy| policy.gap_check_ids().next().is_some());
                let state =
                    if evidence.writer_closeable && round < self.args.rounds && !named_request {
                        GapState::Finding
                    } else {
                        GapState::Open
                    };
                if state == GapState::Open {
                    requests.push(
                        raw["gaps"][index]["candidateFiles"]
                            .as_array()
                            .map(|items| {
                                items
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(String::from)
                                    .collect()
                            }),
                    );
                }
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
        Ok((writer_findings, requests))
    }

    pub(super) fn review_gap_reply(
        &mut self,
        round: u32,
        review_step: &str,
        candidate: &str,
        fallback: Option<&str>,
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
        let mut question = format!(
            "The reviewer needs a decision on each of these evidence gaps.\n{}\n\n\
             For each gap, use `<gap id>: accept`, `<gap id>: attach context or verification`, or `<gap id>: review again`. \
             Put any supporting material under that gap's line. Repeat --context <path> for exact repository-relative paths from the checked candidate when choosing attach context or verification.", items.join("\n"),
        );
        if let Some(message) = fallback {
            question.push_str("\n\n");
            question.push_str(message);
        }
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

impl Run {
    #[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
    pub(in crate::code_package) fn rr_confirm_outcome(
        &mut self,
        round: u32,
        ledger: &Value,
        fresh: Option<review_repair_ledger::RrConfirmFresh<'_, '_>>,
    ) -> Result<review_repair_ledger::RrOutcomeStatus> {
        review_repair_ledger::finish_run_confirmation(self, round, ledger, fresh)
    }
}

#[allow(dead_code, reason = "repair outcomes are not wired until slice 4H")]
#[path = "review_repair_ledger.rs"]
pub(super) mod review_repair_ledger;
