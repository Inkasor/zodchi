#[path = "post_expert.rs"]
pub(super) mod post_expert;
use super::*;

#[allow(
    dead_code,
    reason = "repair shutdown dispatch is not wired in this package"
)]
#[path = "review_repair_shutdown.rs"]
mod review_repair_shutdown;

#[allow(dead_code, reason = "repair decision dispatch is not wired yet")]
#[path = "review_repair_loop.rs"]
pub(super) mod review_repair_loop;

pub(super) fn exit_of(result: Value) -> Exit {
    let code = if result["approved"] == json!(true) {
        0
    } else {
        2
    };
    Exit { result, code }
}

impl<'a> PinnedClaim<'a> {
    pub fn path(&self) -> PathBuf {
        claims::file(&self.dir, self.label)
    }

    /// Resolve the claim from the journal even if the checkout or brief is gone.
    pub fn for_shutdown(run: &'a Value, id: &str) -> Result<Option<Self>> {
        if run["workflow"] != WORKFLOW {
            return Ok(None);
        }
        // The stored label names an existing claim. Check filename safety without
        // imposing the length limit for new runs.
        let label = run["inputs"]["args"]["label"]
            .as_str()
            .or_else(|| run["label"].as_str())
            .filter(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            })
            .ok_or_else(|| {
                GatewayError(format!(
                    "Run {id} has no valid package label in its run.json."
                ))
            })?;
        let repo = run["repo"]
            .as_str()
            .filter(|repo| Path::new(repo).is_absolute())
            .ok_or_else(|| {
                GatewayError(format!(
                    "Run {id} has no absolute repository in its run.json."
                ))
            })?;
        let dir = claims::claims_dir(&claims::norm(repo)?);
        Ok(Some(Self { dir, label }))
    }

    pub fn close(&self, id: &str) -> Result<()> {
        let cfg = Config::new(None)?;
        let (journal, run) = Journal::open(&cfg.home, id)?;
        super::launch::starting_check::settle_for_shutdown(&journal, &run, id)?;
        accept_writer_jobs(&cfg, &journal, &journal.snapshot()?, None)?;
        if self.dir.try_exists()? {
            claims::close(&self.dir, self.label, id, "closed")?;
        }
        Ok(())
    }
}

pub fn unknown_shutdown_files<'a>(journal: &'a Journal, run: &Value) -> Option<(&'a str, Value)> {
    if run["inputs"]["args"]["isolated"] != true {
        journal.unknown_file_step()
    } else {
        None
    }
}

/// A saved result provides the verdict after the claim can be closed. Keep it for a later resume if closure fails.
pub(super) fn finish_result(
    journal: &mut Journal,
    args: &Args,
    id: &str,
    result: Value,
) -> Result<Exit> {
    finish_result_with(
        journal,
        result,
        |status| {
            let dir = claims::claims_dir(&args.repo_norm);
            let path = claims::file(&dir, &args.label);
            let displayed = path.display().to_string();
            match claims::close(&dir, &args.label, id, status) {
                Ok(true) => Ok(()),
                Ok(false) => Err((
                    displayed.clone(),
                    format!("claim {displayed} belongs to another run"),
                )),
                Err(error) => Err((displayed, error.0)),
            }
        },
        gateway::finish_writer_threads,
    )
}

fn dispatch_before_claim<S>(
    mut state: S,
    legacy_guard: impl FnOnce(&mut S) -> bool,
    refused: impl FnOnce(S) -> Result<Exit>,
    proceed: impl FnOnce(S) -> Result<Exit>,
) -> Result<Exit> {
    if legacy_guard(&mut state) {
        proceed(state)
    } else {
        refused(state)
    }
}

impl Run {
    pub(super) fn machine(mut self) -> Result<Exit> {
        if self.levels.is_some()
            && !self.verify_plan.checks.is_empty()
            && super::launch::starting_check::preserve_before_body(&self.journal)
        {
            self.keep_claim = true;
        }
        let stored = self
            .journal
            .read_value("run.json")
            .ok_or_else(|| GatewayError("Missing persisted package configuration.".into()));
        let repair = stored.and_then(|run| review_repair_loop::persisted_repair_enabled(&run));
        match repair {
            Ok(true) => {
                if let Err(error) = review_repair_loop::validate_repair_history(&self.journal) {
                    self.keep_claim = true;
                    self.halt_infra("repair recovery", "repair recovery".into(), error.0);
                    return self.finish(false);
                }
                return self.machine_after_legacy_guard();
            }
            Ok(false) => {}
            Err(error) => {
                self.keep_claim = true;
                self.halt_infra(
                    "repair configuration",
                    "repair configuration".into(),
                    error.0,
                );
                return self.finish(false);
            }
        }
        dispatch_before_claim(
            self,
            |run| run.rr_refuse_legacy_recovery().is_ok(),
            |run| run.finish(false),
            Run::machine_after_legacy_guard,
        )
    }

    pub(super) fn body(&mut self) -> Step<()> {
        self.keep_claim = true;
        let starting_attachments = self.starting_check_attachments()?;
        self.keep_claim = false;
        let stored = self
            .journal
            .read_value("run.json")
            .ok_or_else(|| GatewayError("Missing package configuration.".into()));
        let stored = self.infra("repair configuration", stored)?;
        let repair = review_repair_loop::persisted_repair_enabled(&stored);
        let repair = self.infra("repair configuration", repair)?;
        if self.args.fixes > 3
            && !self
                .journal
                .events()
                .iter()
                .any(|event| event["kind"] == "check fix limit clamped")
        {
            let recorded = self.journal.append(json!({ "kind": "check fix limit clamped", "configuredFixes": self.args.fixes, "effectiveFixes": 3 }));
            self.infra("check fix limit", recorded)?;
        }
        let write = WRITE.to_string();
        let patch = self.writer_turn("write", 0, &write, vec![], starting_attachments, None)?;
        self.out.insert("write".into(), json!({
            "done": patch.status == "done", "summary": patch.summary, "changed": [], "unverified": patch.unverified, "questions": patch.questions,
        }));
        if patch.status != "done" {
            return self.stop_blocked("write", 0, &patch);
        }
        self.apply_step("apply write", 0, &patch)?;
        self.set_changed();
        let mut summary = patch.summary.clone();
        let mut unverified = patch.unverified.clone();
        for n in 1..=self.args.rounds.saturating_add(1) {
            self.out.remove("repairWithheld");
            let mut repair_checked = false;
            let (mut checks, mut verification, receipt, mut reviewed, privacy_cycle) =
                self.round_checked_candidate(n, repair)?;
            let RoundVerdict {
                review,
                mut findings,
                mut important,
                mut verdict,
            } = self.review_round(&ReviewRound {
                n,
                candidate: &reviewed,
                summary: &summary,
                unverified: &unverified,
                verification: &verification,
                checks: &checks,
                commit: &receipt,
            })?;
            if repair {
                let previous = self
                    .journal
                    .events()
                    .iter()
                    .rev()
                    .find(|event| {
                        event["kind"] == "done"
                            && event["step"]
                                .as_str()
                                .is_some_and(|step| step.starts_with("rr outcome "))
                            && event["round"]
                                .as_u64()
                                .is_some_and(|round| round < u64::from(n))
                    })
                    .and_then(|event| event["result"]["ledger"].as_object().cloned());
                if let Some(ledger) = previous {
                    let scrubber = Scrubber::new(&self.cfg);
                    let scrubber = self.infra("repair findings", scrubber)?;
                    let places = self.private_places();
                    for entry in ledger
                        .values()
                        .filter(|entry| entry["kind"] == "must_fix" && entry["state"] == "open")
                    {
                        let text =
                            scrubber.text(&finding_text(&entry["finding"], "important"), &places);
                        if !important.contains(&text) {
                            important.push(text.clone());
                        }
                        if !findings.contains(&text) {
                            findings.push(text);
                        }
                    }
                    if !important.is_empty() && verdict == "approved" {
                        verdict = "changes_requested";
                        self.out.insert("verdict".into(), json!(verdict));
                    }
                }
            }
            let mut accepted_open = false;
            if let (Some(cycle), Some(source_seq)) = (
                review["repairCycle"]
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok()),
                review["repairReceiptSeq"].as_u64(),
            ) {
                let original_tree = checks["tree"].as_str().expect("checked tree").to_string();
                let (source, size) = review_repair_loop::recover_round_review(
                    self,
                    n,
                    cycle,
                    &reviewed,
                    &original_tree,
                    source_seq,
                )?;
                let repair_started = self.journal.events().iter().any(|event| {
                    event["step"] == format!("rr apply {n}")
                        && matches!(event["kind"].as_str(), Some("intent" | "done"))
                });
                let assessment = if repair_started {
                    review_repair_loop::assess_repair(self, &original_tree, &source, true, size)
                        .map(Some)
                } else if verdict == "approved" {
                    Ok(None)
                } else {
                    review_repair_loop::assess_round_repair(
                        self,
                        n,
                        &original_tree,
                        &source,
                        true,
                        size,
                    )
                };
                if assessment.is_err() {
                    self.keep_claim = true;
                }
                let assessment = self.infra("repair admission", assessment)?;
                let repair = match assessment {
                    Some((review_repair_plan::Decision::Admit(plan), claimed)) => {
                        let parent = self.head.clone();
                        let (checked, committed) = review_repair_loop::apply_reviewer_repair(
                            self,
                            n,
                            &parent,
                            &original_tree,
                            &source,
                            &plan,
                            &claimed,
                        )?;
                        Some((checked, committed, plan.summary))
                    }
                    Some((review_repair_plan::Decision::WriterFallback(reason), claimed))
                        if n < self.args.rounds =>
                    {
                        let continuing = if !repair_started
                            && (continued_before_round(self.journal.events(), n)
                                || not_converging(self.journal.events(), n))
                        {
                            self.convergence_reply(n)? == "continue"
                        } else {
                            true
                        };
                        if !continuing {
                            None
                        } else {
                            let source_decision = review_repair_loop::record_fallback_decision(
                                &mut self.journal,
                                n,
                                &original_tree,
                                &source,
                                &reason,
                            );
                            if source_decision.is_err() {
                                self.keep_claim = true;
                            }
                            let (decision_step, decision) =
                                self.infra("repair fallback decision", source_decision)?;
                            let parent = self.head.clone();
                            let repo_norm = self.args.repo_norm.clone();
                            let input = review_repair_effects::RrInput {
                                parent: &parent,
                                tree: &original_tree,
                                repo_norm: &repo_norm,
                                claimed: &claimed,
                                source_step: &decision_step,
                                source_seq: decision.seq,
                            };
                            let review_file = std::fs::read(
                                review["reviewFile"].as_str().unwrap_or(""),
                            )
                            .map_err(|error| {
                                GatewayError(format!("Cannot read repair review: {error}"))
                            });
                            let review_file = self.infra("repair fallback", review_file)?;
                            let vars = vec![
                                ("round", self.review_number.to_string()),
                                (
                                    "findings",
                                    important
                                        .iter()
                                        .map(|finding| format!("- {finding}"))
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                ),
                            ];
                            let attachments =
                                vec![(format!("review-{}.json", self.review_number), review_file)];
                            let (checked, committed, summary) =
                                review_repair_loop::apply_writer_fallback(
                                    self,
                                    n,
                                    input,
                                    &decision,
                                    CLOSE,
                                    vars,
                                    attachments,
                                )?;
                            Some((checked, committed, summary))
                        }
                    }
                    Some((review_repair_plan::Decision::Block(_), _)) => {
                        if repair_started {
                            self.keep_claim = true;
                            return self.infra(
                                "repair recovery",
                                Err(GatewayError(
                                    "A recorded repair is no longer admitted.".into(),
                                )),
                            );
                        }
                        if n < self.args.rounds {
                            match self.convergence_reply(n)?.as_str() {
                                "accept" => {
                                    verdict = "approved";
                                    accepted_open = true;
                                    self.out.insert("ownerDecision".into(), json!("accept"));
                                    None
                                }
                                "close" => {
                                    self.out.insert("ownerDecision".into(), json!("close"));
                                    self.out.insert("stoppedAt".into(), json!(NOT_CONVERGING));
                                    return Err(Halt);
                                }
                                "continue" => {
                                    self.out.insert("ownerDecision".into(), json!("continue"));
                                    summary = format!("{summary} | owner requested another review after the blocked repair");
                                    continue;
                                }
                                _ => {
                                    self.keep_claim = true;
                                    self.out
                                        .insert("stoppedAt".into(), json!("repair admission"));
                                    self.out.insert("next".into(), json!("The repair remains blocked; resolve the named issue before continuing."));
                                    return Err(Halt);
                                }
                            }
                        } else {
                            None
                        }
                    }
                    Some((review_repair_plan::Decision::NoRepairNeeded, _)) if repair_started => {
                        self.keep_claim = true;
                        return self.infra(
                            "repair recovery",
                            Err(GatewayError(
                                "An existing repair apply has no admitted repair.".into(),
                            )),
                        );
                    }
                    Some((review_repair_plan::Decision::NoRepairNeeded, _))
                        if verdict == "changes_requested" =>
                    {
                        if n < self.args.rounds {
                            match self.convergence_reply(n)?.as_str() {
                                "accept" => {
                                    verdict = "approved";
                                    accepted_open = true;
                                    self.out.insert("ownerDecision".into(), json!("accept"));
                                }
                                "close" => {
                                    self.out.insert("ownerDecision".into(), json!("close"));
                                    self.out.insert("stoppedAt".into(), json!(NOT_CONVERGING));
                                    return Err(Halt);
                                }
                                "continue" => {
                                    self.out.insert("ownerDecision".into(), json!("continue"));
                                    summary = format!("{summary} | owner requested another review of the unresolved findings");
                                    continue;
                                }
                                _ => {
                                    self.keep_claim = true;
                                    self.out
                                        .insert("stoppedAt".into(), json!("repair admission"));
                                    self.out.insert("next".into(), json!("Resolve the prior findings before another writer turn."));
                                    return Err(Halt);
                                }
                            }
                        }
                        None
                    }
                    _ => None,
                };
                if let Some((checked_repair, committed, repair_summary)) = repair {
                    repair_checked = true;
                    let prior_ledger = self
                        .journal
                        .events()
                        .iter()
                        .rev()
                        .find(|event| {
                            event["kind"] == "done"
                                && event["step"]
                                    .as_str()
                                    .is_some_and(|step| step.starts_with("rr outcome "))
                                && event["round"]
                                    .as_u64()
                                    .is_some_and(|round| round < u64::from(n))
                        })
                        .map(|event| event["result"]["ledger"].clone());
                    let outcome = review_repair_loop::confirm_round_repair(
                        self,
                        n,
                        cycle,
                        &checked_repair,
                        &committed,
                        &source,
                        prior_ledger.as_ref(),
                        &repair_summary,
                        "",
                    );
                    if outcome.is_err() {
                        self.keep_claim = true;
                    }
                    let outcome = self.infra("repair confirmation", outcome)?;
                    if let review_rounds::review_repair_ledger::RrOutcomeStatus::Saved(saved) =
                        &outcome
                    {
                        self.out.insert(
                            "repairConfirmation".into(),
                            json!({"status": saved.result["assessment"]}),
                        );
                    }
                    if let review_rounds::review_repair_ledger::RrOutcomeStatus::Unconfirmed(
                        reason,
                    ) = &outcome
                    {
                        use review_repair_commit::review_repair_confirm::exec::RrConfirmRefusal as Refusal;
                        self.out.insert(
                            "repairConfirmation".into(),
                            json!({"status": "unconfirmed", "reason": reason.message()}),
                        );
                        if let Refusal::Withheld(locations) = reason {
                            self.out.insert("repairWithheld".into(), json!(locations));
                        }
                        if matches!(
                            reason,
                            Refusal::NoPin
                                | Refusal::NoIntent
                                | Refusal::InvalidIdentity
                                | Refusal::InvalidModelPin
                                | Refusal::InvalidCheckedPublication
                                | Refusal::InvalidPin
                                | Refusal::PinMismatch
                                | Refusal::InvalidRequestArtifact
                                | Refusal::InvalidGatewayHistory
                                | Refusal::UnknownOutcome
                                | Refusal::InvalidPreparedRequest
                                | Refusal::InvalidLedger
                                | Refusal::InvalidScope
                                | Refusal::LedgerMismatch
                                | Refusal::OrphanOutcome
                                | Refusal::InvalidOutcome
                        ) {
                            self.keep_claim = true;
                            self.out
                                .insert("stoppedAt".into(), json!("repair confirmation recovery"));
                            self.out.insert(
                                "next".into(),
                                json!("Inspect the saved confirmation evidence before resuming."),
                            );
                            return Err(Halt);
                        }
                    }
                    if review_repair_loop::approve_confirmed_repair(
                        self,
                        n,
                        cycle,
                        &checked_repair,
                        &committed,
                        &outcome,
                    )? {
                        return Ok(());
                    }
                    checks = checked_repair.checks.clone();
                    verification =
                        check_loop::verification(&checks, &self.verify_plan, self.args.wave);
                    reviewed = committed.commit.clone();
                    self.out.insert("candidate".into(), committed.receipt);
                    self.out
                        .insert("verifiedBy".into(), verification["verifiedBy"].clone());
                    self.out.insert("verification".into(), verification.clone());
                    if n < self.args.rounds {
                        let pin = review_rounds::review_repair_round_policy::RrRoundPin {
                            round: n,
                            gap_cycle: cycle,
                            candidate: &reviewed,
                            tree: checks["tree"].as_str().expect("checked tree"),
                        };
                        let pinned = review_repair_loop::pin_round_wait(self, pin);
                        if pinned.is_err() {
                            self.keep_claim = true;
                        }
                        self.infra("repair continuation pin", pinned)?;
                        let choice = self.repair_convergence_reply(n)?;
                        let validated =
                            review_repair_loop::validate_convergence_owner(self, pin, &choice);
                        if validated.is_err() {
                            self.keep_claim = true;
                        }
                        self.infra("repair continuation", validated)?;
                        match choice.as_str() {
                            "accept" => {
                                verdict = "approved";
                                accepted_open = true;
                                self.out.insert("ownerDecision".into(), json!("accept"));
                            }
                            "close" => {
                                self.out.insert("ownerDecision".into(), json!("close"));
                                self.out.insert("stoppedAt".into(), json!(NOT_CONVERGING));
                                return Err(Halt);
                            }
                            "continue" => {
                                self.out.insert("ownerDecision".into(), json!("continue"));
                                summary = format!("{summary} | owner requested another review of the checked repair");
                                continue;
                            }
                            _ => {
                                self.keep_claim = true;
                                self.out
                                    .insert("stoppedAt".into(), json!("unresolved repair"));
                                self.out.insert("next".into(), json!("The repair is unresolved; close or redefine the package before continuing."));
                                return Err(Halt);
                            }
                        }
                    } else if !self.journal.events().iter().any(|event| {
                        event["kind"] == "rerun"
                            && event["answerType"] == REVIEW_ROUND_LIMIT
                            && event["round"] == n
                    }) {
                        let pin = review_rounds::review_repair_round_policy::RrRoundPin {
                            round: n,
                            gap_cycle: cycle,
                            candidate: &reviewed,
                            tree: checks["tree"].as_str().expect("checked tree"),
                        };
                        let pinned = review_repair_loop::pin_round_wait(self, pin);
                        if pinned.is_err() {
                            self.keep_claim = true;
                        }
                        self.infra("repair owner pin", pinned)?;
                        return self.wait_round_limit(n, &review, false, None);
                    }
                }
            }
            let word = review["verdict"].as_str().unwrap_or("");
            let mut owner_continued = false;
            if self.gaps.iter().all(|gap| gap.state != GapState::Open)
                && (word != "blocked" || self.gaps.iter().all(|gap| gap.state != GapState::Finding))
                && verdict == "changes_requested"
                && n < self.args.rounds
                && (continued_before_round(self.journal.events(), n)
                    || (repair
                        && self.journal.events().iter().any(|event| {
                            event["kind"] == "waiting"
                                && event["reason"] == NOT_CONVERGING
                                && event["round"] == n
                        }))
                    || (word != "blocked" && not_converging(self.journal.events(), n)))
            {
                match self.convergence_reply(n)?.as_str() {
                    "accept" => {
                        verdict = "approved";
                        accepted_open = true;
                        self.out.insert("verdict".into(), json!("approved"));
                        self.out.insert("ownerDecision".into(), json!("accept"));
                    }
                    "close" => {
                        self.out.insert("ownerDecision".into(), json!("close"));
                        self.out.insert("stoppedAt".into(), json!(NOT_CONVERGING));
                        return Err(Halt);
                    }
                    "continue" => owner_continued = true,
                    _ => {}
                }
            }
            let round_events = self.journal.events().to_vec();
            let (effective, action) =
                review_round_action(n, self.args.rounds, word, verdict, &round_events);
            if repair
                && owner_continued
                && !repair_checked
                && matches!(&action, ReviewAction::CloseFindings)
            {
                self.out.insert("ownerDecision".into(), json!("continue"));
                summary =
                    format!("{summary} | owner requested another review of the checked candidate");
                continue;
            }
            if repair && matches!(&action, ReviewAction::Accept | ReviewAction::Expert { .. }) {
                let cycle = review["repairCycle"]
                    .as_u64()
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| GatewayError("Missing repair review cycle.".into()));
                let cycle = self.infra("repair owner choice", cycle)?;
                let pin = review_rounds::review_repair_round_policy::RrRoundPin {
                    round: n,
                    gap_cycle: cycle,
                    candidate: &reviewed,
                    tree: checks["tree"].as_str().expect("checked tree"),
                };
                let validated = review_repair_loop::validate_round_owner(self, pin);
                if validated.is_err() {
                    self.keep_claim = true;
                }
                self.infra("repair owner choice", validated)?;
            }
            if effective != verdict {
                self.out.insert("verdict".into(), json!(effective));
                if let Some(round) = self
                    .out
                    .get_mut("rounds")
                    .and_then(Value::as_array_mut)
                    .and_then(|rounds| rounds.last_mut())
                {
                    round["verdict"] = json!(effective);
                }
            }
            let mut expert_answer = None;
            let approved = match action {
                ReviewAction::Wait { expert_used } => {
                    if repair {
                        let cycle = review["repairCycle"]
                            .as_u64()
                            .and_then(|n| u32::try_from(n).ok())
                            .ok_or_else(|| GatewayError("Missing repair review cycle.".into()));
                        let cycle = self.infra("repair owner pin", cycle)?;
                        let pin = review_rounds::review_repair_round_policy::RrRoundPin {
                            round: n,
                            gap_cycle: cycle,
                            candidate: &reviewed,
                            tree: checks["tree"].as_str().expect("checked tree"),
                        };
                        let pinned = review_repair_loop::pin_round_wait(self, pin);
                        if pinned.is_err() {
                            self.keep_claim = true;
                        }
                        self.infra("repair owner pin", pinned)?;
                    }
                    let binding = if expert_used && !self.args.wave && self.project.is_some() {
                        let review_step = format!("review {}", self.review_number);
                        let decision =
                            self.journal.events().iter().rev().find(|event| {
                                event["kind"] == "done" && event["step"] == review_step
                            });
                        decision.and_then(|decision| {
                            let candidate = self.out.get("candidate")?;
                            let root = std::fs::canonicalize(&self.git.root).ok()?;
                            let head = self.git.rev("HEAD").ok()?;
                            let run = self.journal.read_value("run.json")?;
                            let mut workspaces = vec![json!({"name": "stage", "root": root, "head": head})];
                            if self.args.agent {
                                let prepared = self.journal.events().iter().rev().find(|event| {
                                    event["kind"] == "writer prepared" && event["step"] == "expert round"
                                })?;
                                let writer_root = agent::workspace(&prepared["snapshot"]).ok()?;
                                let parent = std::fs::canonicalize(self.cfg.home.join("flow-writers").join(&self.id)).ok()?;
                                let writer_root = std::fs::canonicalize(writer_root).ok()?;
                                if writer_root.parent() != Some(parent.as_path()) { return None; }
                                let writer = Git::new(&writer_root);
                                let writer_head = writer.rev("HEAD").ok()?;
                                if writer.rev("HEAD^{tree}").ok().as_deref() != prepared["snapshot"]["tree"].as_str() { return None; }
                                workspaces.push(json!({"name": "writer", "root": writer_root, "head": writer_head,
                                    "preparationRoot": prepared["snapshot"]["workspace"],
                                    "preparationSeq": prepared["seq"], "preparationDigest": sha256_hex(prepared.to_string())}));
                            }
                            Some(json!({"version": 1, "mode": "isolated", "writerMode": "expert",
                                "base": self.base, "branch": run["branch"], "candidate": candidate, "privacyCycle": privacy_cycle,
                                "reviewSeq": decision["seq"], "reviewDigest": sha256_hex(decision.to_string()),
                                "paths": self.claimed, "workspaces": workspaces}))
                        })
                    } else {
                        None
                    };
                    return self.wait_round_limit(n, &review, expert_used, binding);
                }
                ReviewAction::Accept => {
                    accepted_open = true;
                    self.out.insert("verdict".into(), json!("approved"));
                    self.out.insert("ownerDecision".into(), json!("accept"));
                    self.out.insert(
                        "acceptedFindings".into(),
                        json!(open_important(&findings_ledger(self.journal.events()))),
                    );
                    true
                }
                ReviewAction::Expert { role, answer } => {
                    expert_answer = Some((role, answer.clone()));
                    false
                }
                ReviewAction::Approve => true,
                ReviewAction::CloseFindings => false,
                ReviewAction::Stop(reason) => {
                    self.out.insert("stoppedAt".into(), json!(reason));
                    self.out.insert("question".into(), json!(format!("The reviewer could not approve or name what to change ({word}): {} See {}.", review["summary"].as_str().unwrap_or(""), review["reviewFile"].as_str().unwrap_or(""))));
                    return Err(Halt);
                }
            };
            if approved {
                if repair
                    && self.journal.events().iter().any(|event| {
                        event["kind"] == "intent"
                            && event["step"].as_str().is_some_and(|step| {
                                step.strip_prefix("rr apply ")
                                    .and_then(|value| value.parse::<u32>().ok())
                                    .is_some_and(|round| {
                                        round > n || (round == n && !repair_checked)
                                    })
                            })
                    })
                {
                    self.keep_claim = true;
                    return self.infra(
                        "repair recovery",
                        Err(GatewayError(
                            "An unreconciled repair apply prevents approval.".into(),
                        )),
                    );
                }
                if repair
                    && !repair_checked
                    && self.levels.is_none()
                    && !self.verify_plan.verify.is_empty()
                {
                    let tree = checks["tree"].as_str().expect("checked tree").to_string();
                    let verified =
                        self.run_checks(&format!("verify reviewed {n}"), n, Some(&tree))?;
                    if verified["ok"] != true {
                        self.out.insert("verdict".into(), json!("blocked"));
                        self.out
                            .insert("stoppedAt".into(), json!("verify reviewed"));
                        self.out.insert("verification".into(), verified);
                        return Err(Halt);
                    }
                    checks = verified;
                    verification =
                        check_loop::verification(&checks, &self.verify_plan, self.args.wave);
                    self.out
                        .insert("verifiedBy".into(), verification["verifiedBy"].clone());
                    self.out.insert("verification".into(), verification.clone());
                }
                self.require_named_gap_approval(checks["tree"].as_str().expect("checked tree"))?;
                if self.verify_plan.full_in_ci {
                    self.out
                        .insert("fullVerification".into(), json!({ "status": "pending_ci" }));
                }
                if !self.verify_plan.full_local.is_empty() {
                    let tree = checks["tree"].as_str().expect("checked tree");
                    let full = self.run_checks("verify full", n, Some(tree))?;
                    let passed = full["ok"] == json!(true);
                    self.out.insert("fullVerification".into(), json!({ "status": if passed { "passed" } else { "failed" }, "evidence": full["evidence"], "tree": tree }));
                    if !passed {
                        self.out.insert("verdict".into(), json!("blocked"));
                        self.out.insert("stoppedAt".into(), json!("verify full"));
                        self.out.insert("next".into(), json!("Review the full verification evidence. The checked commit remains local."));
                        return Err(Halt);
                    }
                }
                self.out.insert("approved".into(), json!(true));
                self.claim_status = "done";
                let mut deferred: Vec<Value> = findings_ledger(self.journal.events())
                    .iter()
                    .filter(|entry| {
                        entry["deferred"] == true
                            && entry["history"].as_array().and_then(|h| h.last())
                                .is_some_and(|h| h["state"] != "closed")
                    })
                    .map(|entry| json!({
                        "id": entry["id"], "severity": entry["severity"], "firstRound": entry["firstRound"],
                        "finding": finding_text(&entry["finding"], severity(entry["severity"].as_str().unwrap_or(""))),
                    }))
                    .collect();
                if !deferred.is_empty() {
                    let scrubber = Scrubber::new(&self.cfg);
                    let scrubber = self.infra("review findings", scrubber)?;
                    let places = self.private_places();
                    for entry in &mut deferred {
                        scrubber.value(entry, &places);
                    }
                    self.out.insert("deferredFindings".into(), json!(deferred));
                }
                if accepted_open {
                    self.out.insert("next".into(), json!("The owner accepted the isolated candidate with its open important findings."));
                } else if !findings.is_empty() {
                    self.out.insert("next".into(), json!(format!("Approved with {} open finding(s) in openFindings (none is important): read them and decide, or close them in a new package.", findings.len())));
                }
                if self.out.contains_key("deferredFindings") {
                    let follow_up = "Deferred findings were not fixed by this run; start a new package for them or obtain the owner's acceptance.";
                    let next = self
                        .out
                        .get("next")
                        .and_then(Value::as_str)
                        .map(|next| format!("{next} {follow_up}"))
                        .unwrap_or_else(|| follow_up.to_string());
                    self.out.insert("next".into(), json!(next));
                }
                if self.args.isolated
                    && self
                        .out
                        .get("branchAdmission")
                        .is_none_or(|pin| pin["mode"] != "grouped")
                {
                    let binding = super::launch::tests_first_lifecycle::binding(&self.journal);
                    if self.infra("application", binding)?.is_some() {
                        self.out.insert("application".into(), json!({ "status": "pending", "message": "This tests-first candidate requires a receipt-aware package landing command." }));
                    } else {
                        self.out.insert("application".into(), json!({ "status": "pending", "command": format!("zodchi flow apply {}", self.id) }));
                    }
                }
                return Ok(());
            }
            let step = if expert_answer.is_some() {
                "expert round".to_string()
            } else {
                format!("close {n}")
            };
            let review_number = self.review_number;
            let mut vars = vec![
                ("round", review_number.to_string()),
                (
                    "findings",
                    important
                        .iter()
                        .map(|f| format!("- {f}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            ];
            let review_file =
                std::fs::read(review["reviewFile"].as_str().unwrap_or("")).unwrap_or_default();
            let mut attachments = vec![(format!("review-{review_number}.json"), review_file)];
            let original_writer = self.writer.clone();
            if let Some((role, answer)) = &expert_answer {
                let pick = Pick::from_json(&answer["expertModel"]);
                self.out.insert(
                    "expertRound".into(),
                    json!({ "used": true, "role": role, "model": pick.to_json() }),
                );
                self.writer = pick;
                let open = open_important(&findings_ledger(self.journal.events()));
                let mut context =
                    format!("Open important findings and their history: {}", json!(open));
                if let Some(direction) = answer["expertDirection"].as_str() {
                    context.push_str(&format!("\nOwner direction: {direction}"));
                }
                if let Some((_, findings)) = vars.iter_mut().find(|(key, _)| *key == "findings") {
                    findings.push_str("\n\n");
                    findings.push_str(&context);
                }
                let scrubber = Scrubber::new(&self.cfg);
                let scrubber = self.infra(&step, scrubber)?;
                let material = self.review_material(&reviewed, &scrubber, &self.private_places());
                let (diff, _, mut omissions, choices) = self.infra(&step, material)?;
                omissions.extend(choices.iter().map(privacy_line_description));
                if !omissions.is_empty() {
                    return self.stop_screening(
                        &step,
                        "The candidate diff contains material that would be withheld",
                        &omissions,
                    );
                }
                attachments.push(("change.diff".into(), diff.into_bytes()));
            }
            let fix_result = self.writer_turn(&step, n, CLOSE, vars, attachments, None);
            self.writer = original_writer;
            let fix = fix_result?;
            if expert_answer.is_some() {
                let mut writers = vec![self.out["expertRound"]["model"].clone()];
                for resumed in self.journal.events().iter().filter(|event| {
                    event["kind"] == "writer resumed" && event["writerStep"] == step
                }) {
                    if !writers.contains(&resumed["writer"]) {
                        writers.push(resumed["writer"].clone());
                    }
                }
                if writers.len() > 1 {
                    self.out.get_mut("expertRound").expect("expert round")["model"] =
                        writers.last().expect("expert writer").clone();
                    self.out.get_mut("expertRound").expect("expert round")["models"] =
                        json!(writers);
                }
            }
            if fix.status != "done" {
                return self.stop_blocked(&step, n, &fix);
            }
            self.apply_step(&format!("apply {step}"), n, &fix)?;
            self.set_changed();
            summary = format!("{summary} | round {n} fixes: {}", fix.summary);
            if !fix.unverified.is_empty() {
                unverified = fix.unverified.clone();
            }
            if let Some(w) = self.out.get_mut("write") {
                w["summary"] = json!(summary);
                w["unverified"] = json!(unverified);
            }
        }
        Ok(())
    }

    pub(super) fn push_round(&mut self, round: Value) {
        if let Some(Value::Array(list)) = self.out.get_mut("rounds") {
            if let Some(last) = list.last_mut() {
                if last["n"] == round["n"] {
                    *last = round;
                    return;
                }
            }
            list.push(round);
        }
    }
}

pub(super) fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

use self::review_repair_shutdown::{rr_shutdown_gate, RrShutdownGate};
use super::review_repair_commit::review_repair_retention::{
    rr_inspect_retention, RrRetention, RrRetentionInput, RrRetentionKind,
};

#[allow(dead_code, reason = "repair shutdown is not wired in this package")]
pub(super) struct RrCloseInput<'a> {
    pub(super) run: &'a Value,
    pub(super) id: &'a str,
    pub(super) claim_path: Option<&'a Path>,
    pub(super) request: &'a Value,
    pub(super) stored: Option<&'a Value>,
    pub(super) target: Option<RrRetentionInput<'a>>,
}

#[allow(dead_code, reason = "repair shutdown is not wired in this package")]
pub(super) fn rr_finish_repair_shutdown(
    journal: &mut Journal,
    input: &RrCloseInput<'_>,
    release: impl FnOnce(&Journal) -> Result<()>,
) -> Result<Option<Exit>> {
    let worker = journal.read_value("worker-result.json");
    let closed_results: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| row["kind"] == "closed")
        .map(|row| row["result"].clone())
        .collect();
    let closed_result = closed_results.last();
    let prior = input.stored.or(worker.as_ref()).or(closed_result);
    let mut hold = match rr_shutdown_gate(
        journal,
        input.run,
        input.id,
        input.claim_path,
        input.request,
        prior,
    ) {
        RrShutdownGate::Legacy => return Ok(None),
        RrShutdownGate::Hold(exit) => exit,
    };
    if let Some(closed) = closed_result.filter(|closed| Some(*closed) != prior) {
        hold.result["closedResult"] = closed.clone();
    }
    let refuse = |mut hold: Exit, reason: &str| {
        hold.result["infra"] = json!(reason);
        Ok(Some(hold))
    };
    let uncertain = hold.result.get("unknownOutcomeFiles").is_some()
        || hold.result.get("unknownModelOutcome").is_some();
    let Some(target) = &input.target else {
        let reason = if uncertain {
            "Repair shutdown has unresolved effects."
        } else {
            "Repair shutdown has no bound retention target."
        };
        return refuse(hold, reason);
    };
    let destination = target.project.unwrap_or(target.stage);
    let repo = input.run["repo"]
        .as_str()
        .filter(|s| Path::new(s).is_absolute());
    let roots_match = repo
        .and_then(|repo| std::fs::canonicalize(repo).ok())
        .zip(std::fs::canonicalize(&destination.root).ok())
        .is_some_and(|(a, b)| a == b);
    let norm_matches = repo
        .and_then(|repo| claims::norm(repo).ok())
        .is_some_and(|norm| norm == target.applied.episode.repo_norm);
    let paths: std::collections::BTreeSet<_> = target.claimed.iter().cloned().collect();
    let episode_paths: std::collections::BTreeSet<_> =
        target.applied.episode.claimed.keys().cloned().collect();
    if journal.dir.file_name().and_then(|s| s.to_str()) != Some(input.id)
        || !roots_match
        || !norm_matches
        || !target.branch.starts_with("refs/heads/")
        || input.run["branch"] != target.branch
        || (input.run["inputs"]["args"]["isolated"] == true) != target.project.is_some()
        || paths.len() != target.claimed.len()
        || paths != episode_paths
    {
        let reason = if uncertain {
            "Repair shutdown has unresolved effects."
        } else {
            "Repair shutdown target differs from the run."
        };
        return refuse(hold, reason);
    }
    if uncertain {
        if hold.result.get("unknownModelOutcome").is_none() {
            let commit_step =
                super::review_repair_checks::rr_commit_step(target.applied.episode.round);
            if hold.result["unknownOutcome"] == commit_step
                && matches!(
                    rr_inspect_retention(journal, target),
                    RrRetention::Published
                )
            {
                hold.result["reviewRepairShutdown"]["retention"] = json!("proved");
                return refuse(hold, "Repair retention publication is not settled.");
            }
        }
        return refuse(hold, "Repair shutdown has unresolved effects.");
    }
    let retained = match rr_inspect_retention(journal, target) {
        RrRetention::Complete(proof) => proof,
        state => {
            if matches!(state, RrRetention::Published) {
                hold.result["reviewRepairShutdown"]["retention"] = json!("proved");
            }
            return refuse(
                hold,
                state
                    .refusal()
                    .unwrap_or("Repair retention publication is missing."),
            );
        }
    };
    let proof = json!({
        "retention": "proved", "publication": "settled",
        "kind": match retained.kind { RrRetentionKind::Failed => "failed", RrRetentionKind::Checked => "checked" },
        "checks": retained.checks,
        "check": {"seq": retained.check.seq, "digest": retained.check.digest},
        "done": {"seq": retained.done.seq, "digest": retained.done.digest},
    });
    let digest = sha256_hex(input.request.to_string());
    let closed: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| row["kind"] == "closed")
        .collect();
    let finished: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| row["kind"] == "finished")
        .collect();
    let cancels: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| row["kind"] == "cancel requested")
        .collect();
    if closed.len() > 1
        || finished.len() > 1
        || cancels.len() > 1
        || (closed.is_empty() && !finished.is_empty())
        || cancels.first().is_some_and(|row| {
            let mut actual = (*row).clone();
            if let Some(map) = actual.as_object_mut() {
                map.remove("seq");
                map.remove("at");
                map.remove("requestedAt");
            }
            let mut expected = input.request.clone();
            if let Some(map) = expected.as_object_mut() {
                map.remove("at");
            }
            input.request["kind"] != "cancel requested"
                || row["requestedAt"] != input.request["at"]
                || actual != expected
        })
        || (!closed.is_empty() && input.request["kind"] == "cancel requested" && cancels.is_empty())
    {
        return refuse(hold, "Repair shutdown records conflict.");
    }
    let code = if input.request["kind"] == "close requested" && input.request["cancel"] != true {
        0
    } else {
        2
    };
    let existing = if let Some(row) = closed.first() {
        let result = &row["result"];
        let valid = row["seq"].as_u64() > Some(retained.done.seq)
            && cancels.first().is_none_or(|cancel| {
                cancel["seq"]
                    .as_u64()
                    .zip(row["seq"].as_u64())
                    .is_some_and(|(cancel_seq, closed_seq)| cancel_seq < closed_seq)
            })
            && row["requestDigest"] == digest
            && row["step"] == result["stoppedAt"]
            && row["reason"] == input.request["reason"]
            && result["reason"] == input.request["reason"]
            && result["runId"] == input.id
            && result["workflow"] == input.run["workflow"]
            && result["version"] == input.run["version"]
            && result["status"] == "closed"
            && result["verdict"] == "closed"
            && result["approved"] == false
            && result["stoppedAt"].is_string()
            && result["openFindings"].is_array()
            && result.get("confirmation").is_none()
            && result.get("waiver").is_none()
            && result.get("claimLeftOpen").is_none()
            && result["candidate"] == retained.receipt
            && result["reviewRepairShutdown"] == proof;
        if !valid {
            return refuse(hold, "Repair shutdown records conflict.");
        }
        Some(result.clone())
    } else {
        None
    };
    if input.stored.is_some_and(|stored| {
        (stored["status"] == "closed" || stored["verdict"] == "closed")
            && existing.as_ref() != Some(stored)
    }) {
        return refuse(hold, "Repair shutdown records conflict.");
    }
    if let Some(row) = finished.first() {
        let valid = existing.as_ref().is_some_and(|result| {
            input.stored == Some(result)
                && row["verdict"] == "closed"
                && row["step"] == result["stoppedAt"]
                && row["seq"].as_u64() > closed[0]["seq"].as_u64()
        });
        if !valid {
            return refuse(hold, "Repair shutdown records conflict.");
        }
        return Ok(Some(Exit {
            code,
            result: existing.expect("validated close"),
        }));
    }
    let result = if let Some(result) = existing {
        result
    } else {
        if input.request["kind"] == "cancel requested" && cancels.is_empty() {
            let mut event = input.request.clone();
            event["requestedAt"] = input.request["at"].clone();
            journal.append(event)?;
        }
        let step = journal
            .last_event()
            .and_then(|row| row["step"].as_str())
            .or_else(|| prior.and_then(|value| value["stoppedAt"].as_str()))
            .or_else(|| {
                journal
                    .events()
                    .iter()
                    .rev()
                    .find_map(|row| row["step"].as_str())
            })
            .unwrap_or("start");
        let findings = input
            .stored
            .and_then(|value| value.get("openFindings").cloned())
            .or_else(|| recorded_findings(journal.events()).map(|v| json!(v)))
            .or_else(|| prior.and_then(|value| value.get("openFindings").cloned()))
            .unwrap_or_else(|| json!([]));
        let mut result = json!({"runId": input.id, "workflow": input.run["workflow"], "version": input.run["version"],
            "status": "closed", "verdict": "closed", "approved": false, "reason": input.request["reason"],
            "stoppedAt": step, "openFindings": findings, "candidate": retained.receipt, "reviewRepairShutdown": proof});
        if let Some(prior) = prior {
            result["previousResult"] = prior.clone();
            if let Some(value) = prior.get("claimAdded") {
                result["claimAdded"] = value.clone();
            }
        }
        checks::reap_unended(journal)?;
        journal.append(json!({"kind": "closed", "step": result["stoppedAt"], "reason": input.request["reason"], "requestDigest": digest, "result": result}))?;
        result
    };
    if release(journal).is_err() {
        if Some(&result) != prior {
            hold.result["closedResult"] = result.clone();
        }
        return refuse(hold, "Repair shutdown claim release did not settle.");
    }
    cut("flow close claim");
    journal.write_value("result.json", &result)?;
    journal
        .append(json!({"kind": "finished", "step": result["stoppedAt"], "verdict": "closed"}))?;
    gateway::finish_writer_threads(journal);
    Ok(Some(Exit { code, result }))
}

impl PinnedClaim<'_> {
    pub fn resume_repair_shutdown(
        journal: &mut Journal,
        run: &Value,
        id: &str,
        claim_path: Option<&Path>,
        request: &Value,
        stored: Option<&Value>,
    ) -> Result<Option<Exit>> {
        rr_finish_repair_shutdown(
            journal,
            &RrCloseInput {
                run,
                id,
                claim_path,
                request,
                stored,
                target: None,
            },
            |_| fail("Repair shutdown claim release did not settle."),
        )
    }

    #[allow(dead_code, reason = "repair shutdown is not wired in this package")]
    pub fn rr_release_retained(&self, id: &str) -> Result<()> {
        if !self.dir.try_exists()? || !claims::close(&self.dir, self.label, id, "closed")? {
            return fail("Repair shutdown claim release did not settle.");
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "rr_resume_dispatch_tests.rs"]
mod rr_resume_dispatch_tests;
