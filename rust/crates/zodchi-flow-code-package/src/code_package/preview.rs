use super::*;

type GapTracking = (Vec<String>, Vec<Option<Vec<String>>>);

pub(super) struct FrozenReviewSources {
    pub(super) sources: Vec<(String, Vec<u8>)>,
    pub(super) omitted: usize,
}

impl Run {
    pub(super) fn frozen_review_sources(
        &self,
        run: &Value,
        candidate: &str,
        already_attached: &HashSet<&str>,
        limit: usize,
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<FrozenReviewSources> {
        frozen_sources(
            &self.journal,
            &self.git,
            &self.seed,
            run,
            candidate,
            already_attached,
            limit,
            scrubber,
            places,
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn frozen_sources(
    journal: &Journal,
    git: &Git,
    seed: &str,
    run: &Value,
    candidate: &str,
    already_attached: &HashSet<&str>,
    limit: usize,
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> Result<FrozenReviewSources> {
    let mut result = FrozenReviewSources {
        sources: vec![],
        omitted: 0,
    };
    if run["testsFirstReceipt"].is_null() {
        return Ok(result);
    }
    let invalid = || GatewayError("tests-first: red evidence is missing or inconsistent".into());
    let manifest = launch::tests_first_lifecycle::manifest(journal)?.ok_or_else(invalid)?;
    let items = manifest["frozen"].as_array().ok_or_else(invalid)?;
    let mut remaining = limit;
    let mut seen = HashSet::new();
    for item in items {
        let path = item["path"]
            .as_str()
            .filter(|p| review_request::valid_context_path(p))
            .ok_or_else(invalid)?;
        if !seen.insert(path) || already_attached.contains(path) {
            continue;
        }
        let red = git.entry_at(seed, path)?.ok_or_else(invalid)?;
        if git.entry_at(candidate, path)? != Some(red.clone()) {
            return fail(format!("tests-first: frozen path changed: {path}"));
        }
        if !matches!(red.0.as_str(), "100644" | "100755") || red.1 != "blob" {
            return Err(invalid());
        }
        let size = git
            .run(&["cat-file", "-s", &red.2])?
            .trim()
            .parse::<usize>()
            .map_err(|_| invalid())?;
        if size > remaining {
            result.omitted += 1;
            continue;
        }
        let bytes = git.show(seed, path)?.ok_or_else(invalid)?;
        if bytes.len() != size || item["sha256"] != sha256_hex(&bytes) {
            return Err(invalid());
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            result.omitted += 1;
            continue;
        };
        if bytes.contains(&0) || !review_request::safe_context(path, text, scrubber, places) {
            result.omitted += 1;
            continue;
        }
        remaining -= size;
        result.sources.push((path.to_string(), bytes));
    }
    Ok(result)
}

pub(super) fn expert_file_sizes(
    git: &Git,
    seed: &str,
    args: &Args,
    attachments: &mut Vec<Value>,
) -> Result<String> {
    let mut lines = Vec::new();
    for path in &args.files {
        let file = if args.isolated {
            // The future private checkout does not exist during preview. Read source sizes from its pinned tree.
            let entry = git
                .entry_at(seed, path)?
                .filter(|(mode, kind, _)| mode.starts_with("100") && kind == "blob");
            if let Some((_, _, blob)) = entry {
                let size = git
                    .run(&["cat-file", "-s", &blob])?
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| {
                        GatewayError(format!("Git could not report the size of {path}."))
                    })?;
                Some(size)
            } else {
                None
            }
        } else {
            // A file the writer cannot read has no attachment to size.
            writer_worktree_path(git, seed, path)
                .ok()
                .and_then(|path| path.metadata().ok())
                .filter(std::fs::Metadata::is_file)
                .map(|file| file.len())
        };
        if let Some(bytes) = file {
            // Each blob ID in the manifest has the same byte length as the seed commit ID.
            lines.push(writer_file_line(path, Some(seed), ""));
            attachments.push(json!({ "path": path, "bytes": bytes }));
        } else {
            lines.push(writer_file_line(path, None, ""));
        }
    }
    Ok(lines.join("\n"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn preview_writer_prompt(
    args: &Args,
    plan: &verify::Plan,
    id: &str,
    browser: &Value,
    git: &Git,
    seed: &str,
    brief: &str,
    history: &Value,
    places: &[(String, &str)],
) -> Result<Value> {
    let mut attachments =
        vec![json!({ "path": "brief", "bytes": input_attachment(brief, places).len() })];
    if history.is_object() {
        attachments
            .push(json!({ "path": "previous-package.json", "bytes": history.to_string().len() }));
    }
    let checks = check_rules(args, plan);
    let (preamble, files, rules) = if args.agent {
        let files = agent_boundary(&args.files);
        let mut text = agent_preamble("write", id, &files, "", browser, args, plan);
        text.push_str("\n\n");
        text.push_str(&writer_turn_budget(
            args.budget().is_some(),
            args.continuations,
        ));
        (text, files.len(), agent_rules(args.wave).len())
    } else {
        let files = expert_file_sizes(git, seed, args, &mut attachments)?;
        let size = files.len();
        let rules = expert_rules(args);
        (
            expert_preamble(WRITE, "write", id, files, &rules, &checks, vec![]),
            size,
            rules.len(),
        )
    };
    let instructions = preamble.len().saturating_sub(files + rules + checks.len());
    Ok(json!({
        "sections": [
            { "name": "instructions", "bytes": instructions },
            { "name": "files", "bytes": files },
            { "name": "rules", "bytes": rules },
            { "name": "checkRules", "bytes": checks.len() },
        ],
        "attachments": attachments,
    }))
}

/// Separate the origin displayed in the preview from the endpoint used for its read-only preflight.
/// Keep a reverse proxy's path prefix on the endpoint, and discard URL components it does not use.
pub(super) fn preview_server(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let (authority, suffix) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if authority
        .bytes()
        .any(|byte| !byte.is_ascii_graphic() || matches!(byte, b'\\' | b'\'' | b'"'))
    {
        return None;
    }
    let host = match authority.split_once('@') {
        Some((_, host)) if !host.contains('@') => host,
        Some(_) => return None,
        None => authority,
    };
    if host.is_empty() {
        return None;
    }
    let path = suffix.split(['?', '#']).next().unwrap_or("");
    let origin = format!("{scheme}://{host}");
    Some((format!("{origin}{path}"), origin))
}

pub(super) fn preview_pick(pick: &Pick, origin: Option<&str>) -> Value {
    let route = match (pick.provider.as_str(), origin) {
        ("claude", _) => "claude cli".into(),
        (_, Some(origin)) => format!("company server {origin}"),
        _ => "local codex gateway".into(),
    };
    json!({ "provider": pick.provider, "model": pick.model, "effort": pick.effort, "route": route })
}

pub fn dry_run(raw: &Value, require_workflow: ProjectGate) -> Result<Exit> {
    Git::with_preview(|| start_run(raw, StartMode::DryRun, require_workflow))
}

impl Run {
    pub(super) fn round_checked_candidate(
        &mut self,
        n: u32,
        repair: bool,
    ) -> Step<(Value, Value, Value, String, u32)> {
        let mut privacy_cycle = 0;
        let (checks, verification, receipt, reviewed) = loop {
            let deferred = if repair && self.levels.is_none() {
                Some(std::mem::take(&mut self.verify_plan.verify))
            } else {
                None
            };
            let checked = self.checked(n, privacy_cycle);
            if let Some(verify) = deferred {
                self.verify_plan.verify = verify;
            }
            let checks = checked?;
            if let Some(integration) = checks.get("integration") {
                self.out
                    .insert("integrationVerification".into(), integration.clone());
            }
            let evidence: Vec<Value> = checks["evidence"].as_array().cloned().unwrap_or_default();
            if checks["ok"] != json!(true) {
                if let (Some(project), Some(tree)) = (&self.project, checks["tree"].as_str()) {
                    let pin = candidate::pin(
                        project,
                        &self.git,
                        &self.id,
                        n,
                        &self.base,
                        tree,
                        &self.args.label,
                    );
                    let retained = self.infra("pin candidate", pin)?;
                    self.out.insert("candidate".into(), retained);
                }
                let first = evidence
                    .iter()
                    .find(|e| e["exitCode"] != json!(0))
                    .cloned()
                    .unwrap_or(Value::Null);
                let verification = json!({ "verifiedBy": "none", "evidence": evidence, "note": format!("not verified by running: the checks of round {n} failed"), "stamp": "Verified: none" });
                self.push_round(json!({ "n": n, "checks": checks }));
                self.out.insert("verifiedBy".into(), json!("none"));
                self.out.insert("verification".into(), verification);
                let failed = format!(
                    "{} exit {}",
                    first["source"].as_str().unwrap_or("?"),
                    if first["exitCode"].is_null() {
                        "none".to_string()
                    } else {
                        first["exitCode"].to_string()
                    }
                );
                self.out.insert(
                    "stoppedAt".into(),
                    json!(if checks["noProgress"] == true {
                        format!("checks (same failure on unchanged candidate: {failed})")
                    } else {
                        format!("checks ({failed})")
                    }),
                );
                let repository = self.project.as_ref().unwrap_or(&self.git);
                let recovery = if let Some(reference) = self
                    .out
                    .get("candidate")
                    .and_then(|candidate| candidate["ref"].as_str())
                {
                    format!("It is retained at ref {reference}.")
                } else {
                    "This tree is unreferenced; recover it promptly with git commit-tree before garbage collection.".to_string()
                };
                self.out.insert("next".into(), json!(format!("The checks failed after the change and the writer's fixes ({}): see the logs in verification.evidence. Nothing of round {n} was committed. The last checked candidate is tree {} in the object store of repository {}. {recovery} Or decide that the check is flaky (args.allowCheckChanges).", failed, checks["tree"].as_str().unwrap_or("unknown"), repository.root.display())));
                return Err(Halt);
            }
            let verification = verification(&checks, &self.verify_plan, self.args.wave);
            self.out
                .insert("verifiedBy".into(), verification["verifiedBy"].clone());
            self.out.insert("verification".into(), verification.clone());
            let mut receipt = self.commit(
                n,
                privacy_cycle,
                &checks,
                verification["stamp"].as_str().unwrap_or("Verified: none"),
            )?;
            let reviewed = if let Some(project) = &self.project {
                let tree = checks["tree"].as_str().expect("checked tree");
                let pin_id = if privacy_cycle == 0 {
                    self.id.clone()
                } else {
                    format!("{}/privacy-{n}-{privacy_cycle}", self.id)
                };
                let pin = candidate::pin(
                    project,
                    &self.git,
                    &pin_id,
                    n,
                    &self.base,
                    tree,
                    &self.args.label,
                );
                let pinned = self.infra("pin candidate", pin)?;
                let commit = pinned["commit"]
                    .as_str()
                    .expect("pinned commit")
                    .to_string();
                receipt = json!({ "commit": commit, "tree": tree, "parent": self.base, "staging": receipt });
                self.out.insert("candidate".into(), pinned);
                commit
            } else {
                self.head.clone()
            };
            let tree = checks["tree"].as_str().expect("checked tree");
            match self.privacy_choice(n, privacy_cycle, &reviewed, tree)? {
                None => break (checks, verification, receipt, reviewed),
                Some(lines) => {
                    let step = format!("privacy revise {n}.{privacy_cycle}");
                    let locations = lines
                        .iter()
                        .map(|line| {
                            format!(
                                "{}:{}",
                                line["file"].as_str().unwrap_or(""),
                                line["line"].as_u64().unwrap_or(0)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    let instruction = format!(
                            "The owner requested a correction at these candidate locations. Remove or replace the withheld lines; do not ask to see them. Preserve all other withheld lines.\n{locations}"
                        );
                    let mut fix = self.writer_turn(
                        &step,
                        n,
                        PRIVACY_REVISION,
                        vec![("failures", instruction)],
                        vec![],
                        Some(tree),
                    )?;
                    if fix.status != "done" {
                        return self.stop_blocked(&step, n, &fix);
                    }
                    let restored = self.restore_privacy_placeholders(&reviewed, &lines, &mut fix);
                    self.infra(&step, restored)?;
                    self.apply_step(&format!("apply {step}"), n, &fix)?;
                    self.set_changed();
                    privacy_cycle = privacy_cycle.saturating_add(1);
                }
            }
        };
        Ok((checks, verification, receipt, reviewed, privacy_cycle))
    }
}

impl Run {
    pub(super) fn machine_after_legacy_guard(mut self) -> Result<Exit> {
        self.step = "claim".into();
        let conflicts = match self.claim() {
            Ok(c) => c,
            Err(e) => {
                self.halt_infra("claim", "infrastructure at claim".to_string(), e.0);
                return Ok(exit_of(Value::Object(self.out)));
            }
        };
        if !conflicts.is_empty() {
            self.out.insert("conflicts".into(), json!(conflicts));
            add_refusal(
                &mut self.out,
                Some(self.args.mode()),
                claim_refusal(&self.claims_dir, &conflicts),
            );
            return self.finish(false);
        }
        if let Some(project) = &self.project {
            let prepared = if !self.git.root.exists()
                && self
                    .journal
                    .events()
                    .iter()
                    .any(|e| e["effect"] == "apply patch")
            {
                fail("The private checkout is missing. Recover it before continuing this run.")
            } else {
                candidate::prepare(project, &self.git, &self.seed)
            };
            if self.infra("private checkout", prepared).is_err() {
                return self.finish(false);
            }
        }
        // A halt has written its reason into the result already.
        let _ = self.body();
        let keep = self.keep_claim;
        self.finish(!keep)
    }

    /// Writes the result and then closes the claim (unless the run stops to be resumed). The result and the intent to
    /// close are in the journal before the claim changes, so a resume after a cut there returns the result and closes
    /// the claim, instead of reading its own closed claim as a conflict.
    pub(super) fn finish(mut self, close: bool) -> Result<Exit> {
        if !self.keep_claim {
            accept_writer_jobs(&self.cfg, &self.journal, self.journal.events(), None)?;
        }
        let receipts: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "writer turn receipt")
            .cloned()
            .collect();
        if !receipts.is_empty() {
            self.out.insert("writerTurns".into(), json!(receipts));
        }
        let warnings: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "writer turn warning")
            .cloned()
            .collect();
        if !warnings.is_empty() {
            self.out
                .insert("writerTurnWarnings".into(), json!(warnings));
        }
        if let Some(budget) = self.args.budget() {
            self.out
                .insert("budget".into(), budget.report(self.journal.events()));
        }
        let events = self.journal.events();
        if let Some(saved) = journal::saved_write(events) {
            self.out.insert("savedWrite".into(), saved.clone());
        }
        if let Some(credits) = gateway::credits_report(events, None) {
            self.out.insert("credits".into(), credits);
            if let Some(Value::Array(rounds)) = self.out.get_mut("rounds") {
                for round in rounds {
                    if let Some(credits) = round["n"]
                        .as_u64()
                        .and_then(|n| gateway::credits_report(events, Some(n)))
                    {
                        round["credits"] = credits;
                    }
                }
            }
        }
        let open = self.out["openFindings"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        if open > 0 && !self.out.contains_key("next") {
            self.out.insert("next".into(), json!(format!("The last review left {open} finding(s) open (openFindings): close them with the writer, or decide on them.")));
        }
        if self.keep_claim {
            return Ok(exit_of(Value::Object(self.out)));
        }
        self.pin_replacement_writers()?;
        // The intent first: a cut before the saved result runs the machine again from the journal with the claim
        // still open; a cut after it finds both.
        let result = Value::Object(self.out);
        self.journal
            .append(json!({ "kind": "closing", "close": close, "status": self.claim_status }))?;
        self.journal.write_value("result.json", &result)?;
        cut("result");
        finish_result(&mut self.journal, &self.args, &self.id, result)
    }
}

impl Run {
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
    ) -> Step<GapTracking> {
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

pub(super) fn finish_result_with(
    journal: &mut Journal,
    mut result: Value,
    close_claim: impl FnOnce(&str) -> std::result::Result<(), (String, String)>,
    finish_threads: impl FnOnce(&mut Journal),
) -> Result<Exit> {
    let finished = journal
        .events()
        .iter()
        .any(|entry| entry["kind"] == json!("finished"));
    if finished && result.get("claimLeftOpen").is_none() {
        if let Some(application) = application_status(journal.events()) {
            result["application"] = application;
        }
        return Ok(exit_of(result));
    }
    if let Some(closing) = journal
        .events()
        .iter()
        .rev()
        .find(|entry| entry["kind"] == json!("closing"))
    {
        if closing["close"] == json!(true) {
            let status = closing["status"].as_str().unwrap_or("stopped");
            if let Err((path, why)) = close_claim(status) {
                result["approved"] = json!(false);
                result["verdict"] = json!("blocked");
                result["stoppedAt"] = json!("infrastructure at close claim");
                result["infra"] = json!(why);
                result["claimLeftOpen"] = json!(path);
                result["next"] =
                    json!("Resolve the claim error, then resume this run to finish closing it.");
                return Ok(exit_of(result));
            }
        }
    }
    if result
        .as_object_mut()
        .and_then(|out| out.remove("claimLeftOpen"))
        .is_some()
    {
        journal.write_value("result.json", &result)?;
    }
    if !finished {
        journal.append(json!({ "kind": "finished", "verdict": result["verdict"], "stoppedAt": result["stoppedAt"] }))?;
    }
    finish_threads(journal);
    Ok(exit_of(result))
}

#[cfg(test)]
mod frozen_sources_tests {
    use super::*;

    #[test]
    fn ordinary_review_with_null_receipt_needs_no_red_evidence() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.agent-tmp")
            .join(format!("null-receipt-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&root).unwrap();
        let run = json!({ "testsFirstReceipt": null });
        let journal = Journal::create(&root, "null-receipt", &run).unwrap();
        let git = Git::new(&root);
        let cfg = Config::new(Some(&root)).unwrap();
        let scrubber = Scrubber::new(&cfg).unwrap();
        let result = frozen_sources(
            &journal,
            &git,
            "",
            &run,
            "",
            &HashSet::new(),
            100,
            &scrubber,
            &[],
        )
        .unwrap();
        assert!(result.sources.is_empty());
        assert_eq!(result.omitted, 0);
        drop(journal);
        let _ = std::fs::remove_dir_all(root);
    }
}
