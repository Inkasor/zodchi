#[path = "post_expert.rs"]
pub(super) mod post_expert;
use super::*;

#[allow(
    dead_code,
    reason = "repair shutdown dispatch is not wired in this package"
)]
#[path = "review_repair_shutdown.rs"]
mod review_repair_shutdown;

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

fn finish_result_with(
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
        dispatch_before_claim(
            self,
            |run| run.rr_refuse_legacy_recovery().is_ok(),
            |run| run.finish(false),
            Run::machine_after_legacy_guard,
        )
    }

    fn machine_after_legacy_guard(mut self) -> Result<Exit> {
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

    pub(super) fn body(&mut self) -> Step<()> {
        self.keep_claim = true;
        let starting_attachments = self.starting_check_attachments()?;
        self.keep_claim = false;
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
            let mut privacy_cycle = 0;
            let (checks, verification, receipt, reviewed) = loop {
                let checks = self.checked(n, privacy_cycle)?;
                if let Some(integration) = checks.get("integration") {
                    self.out
                        .insert("integrationVerification".into(), integration.clone());
                }
                let evidence: Vec<Value> =
                    checks["evidence"].as_array().cloned().unwrap_or_default();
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
                        let restored =
                            self.restore_privacy_placeholders(&reviewed, &lines, &mut fix);
                        self.infra(&step, restored)?;
                        self.apply_step(&format!("apply {step}"), n, &fix)?;
                        self.set_changed();
                        privacy_cycle = privacy_cycle.saturating_add(1);
                    }
                }
            };
            let RoundVerdict {
                review,
                findings,
                important,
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
            let word = review["verdict"].as_str().unwrap_or("");
            let mut accepted_open = false;
            if self.gaps.iter().all(|gap| gap.state != GapState::Open)
                && (word != "blocked" || self.gaps.iter().all(|gap| gap.state != GapState::Finding))
                && verdict == "changes_requested"
                && n < self.args.rounds
                && (continued_before_round(self.journal.events(), n)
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
                    _ => {}
                }
            }
            let (effective, action) =
                review_round_action(n, self.args.rounds, word, verdict, self.journal.events());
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
