use super::*;

pub(super) const RR_CHECKS: &str = "rr checks";
pub(super) const RR_FIX: &str = "rr fix";
pub(super) const RR_APPLY_FIX: &str = "rr apply fix";
pub(super) const RR_COMMIT: &str = "rr commit";

pub(super) fn rr_checks_step(n: u32, m: u32) -> String {
    if m == 0 {
        format!("{RR_CHECKS} {n}")
    } else {
        format!("{RR_CHECKS} {n}.{m}")
    }
}

pub(super) fn rr_fix_step(n: u32, m: u32) -> String {
    format!("{RR_FIX} {n}.{m}")
}

pub(super) fn rr_apply_fix_step(n: u32, m: u32) -> String {
    format!("{RR_APPLY_FIX} {n}.{m}")
}

pub(super) fn rr_commit_step(n: u32) -> String {
    format!("{RR_COMMIT} {n}")
}

pub(super) struct RrCheckKey<'a> {
    pub(super) round: u32,
    pub(super) fixes_used: u32,
    pub(super) parent: &'a str,
    pub(super) tree: &'a str,
    pub(super) apply_seq: u64,
    pub(super) apply_digest: &'a str,
    pub(super) last_fix: Option<(u64, &'a str)>,
}

#[derive(Clone, Default)]
pub(super) struct RrCheckSaved {
    pub(super) binding: Option<Value>,
    pub(super) started: bool,
    pub(super) done: Option<Value>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RrCheckMode {
    Start,
    Resume,
    Replay,
}

#[derive(Debug)]
pub(super) enum RrCheckError {
    Evidence(GatewayError),
    Stopped,
}

impl From<GatewayError> for RrCheckError {
    fn from(error: GatewayError) -> Self {
        Self::Evidence(error)
    }
}

pub(super) type RrCheckResult<T> = std::result::Result<T, RrCheckError>;

pub(super) trait RrCheckLog {
    fn load(&self) -> Result<RrCheckSaved>;
    fn save_binding(&mut self, binding: Value) -> Result<()>;
    fn verify_candidate(&mut self, parent: &str, tree: &str) -> RrCheckResult<()>;
    fn execute(&mut self, tree: &str, mode: RrCheckMode) -> RrCheckResult<Value>;
}

fn valid_hex(value: &str, sizes: &[usize]) -> bool {
    sizes.contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn validate_result(result: &Value, tree: &str, started: bool) -> Result<()> {
    let ok = result["ok"].as_bool();
    let Some(evidence) = result["evidence"].as_array() else {
        return fail("Invalid repair check receipt.");
    };
    if result["tree"] != tree || ok.is_none() {
        return fail("Invalid repair check receipt.");
    }
    if evidence.is_empty() {
        let protected = ok == Some(false)
            && result["refused"] == "protected"
            && result["paths"]
                .as_array()
                .is_some_and(|paths| !paths.is_empty());
        if started
            || (ok != Some(true) && !protected)
            || (ok == Some(true) && !result["refused"].is_null())
        {
            return fail("Invalid empty repair check receipt.");
        }
    } else if !started
        || result["refused"] == "protected"
        || evidence.iter().any(|row| row.get("exitCode").is_none())
        || ok != Some(checks::passed(evidence))
    {
        return fail("Repair check verdict disagrees with evidence.");
    }
    Ok(())
}

pub(super) fn rr_check_effect(
    key: &RrCheckKey<'_>,
    log: &mut impl RrCheckLog,
) -> RrCheckResult<Value> {
    let fix_valid = match (key.fixes_used, key.last_fix) {
        (0, None) => true,
        (1..=3, Some((seq, digest))) => seq > key.apply_seq && valid_hex(digest, &[64]),
        _ => false,
    };
    if key.round == 0
        || key.apply_seq == 0
        || !fix_valid
        || !valid_hex(key.parent, &[40, 64])
        || !valid_hex(key.tree, &[40, 64])
        || !valid_hex(key.apply_digest, &[64])
    {
        return Err(GatewayError("Invalid repair check binding.".into()).into());
    }
    let binding = json!({
        "step": rr_checks_step(key.round, key.fixes_used),
        "round": key.round,
        "fixesUsed": key.fixes_used,
        "parent": key.parent,
        "tree": key.tree,
        "apply": { "seq": key.apply_seq, "digest": key.apply_digest },
        "fix": key.last_fix.map(|(seq, digest)| json!({ "seq": seq, "digest": digest })),
    });
    let saved = log.load()?;
    if saved
        .binding
        .as_ref()
        .is_some_and(|value| value != &binding)
        || (saved.binding.is_none() && (saved.started || saved.done.is_some()))
    {
        return Err(
            GatewayError("Repair check binding conflicts with saved evidence.".into()).into(),
        );
    }
    if let Some(done) = saved.done {
        validate_result(&done, key.tree, saved.started)?;
        let replayed = log.execute(key.tree, RrCheckMode::Replay)?;
        if replayed != done {
            return Err(GatewayError("Repair check replay changed its receipt.".into()).into());
        }
        return Ok(done);
    }
    log.verify_candidate(key.parent, key.tree)?;
    if saved.binding.is_none() {
        log.save_binding(binding)?;
    }
    let mode = if saved.started {
        RrCheckMode::Resume
    } else {
        RrCheckMode::Start
    };
    let result = log.execute(key.tree, mode)?;
    let completed = log.load()?;
    validate_result(&result, key.tree, completed.started)?;
    Ok(result)
}

pub(super) enum CheckTarget<'a> {
    Legacy(Option<&'a str>),
    Draft(&'a str),
    Repair { tree: &'a str, mode: RrCheckMode },
}

impl Run {
    pub(super) fn run_checks_inner(
        &mut self,
        step: &str,
        round: u32,
        target: CheckTarget<'_>,
    ) -> Step<Value> {
        let (full_tree, draft_tree, repair_tree, repair_mode) = match target {
            CheckTarget::Legacy(tree) => (tree, None, None, None),
            CheckTarget::Draft(tree) => (None, Some(tree), None, None),
            CheckTarget::Repair { tree, mode } => (None, None, Some(tree), Some(mode)),
        };
        self.step = step.to_string();
        if let Some(d) = self.done(step) {
            if self.levels.is_some() && d["refused"] != "protected" {
                let selected = self.integration_plan(step, round, d["tree"].as_str().unwrap_or(""));
                let (plan, commands) = self.infra(step, selected)?;
                if d["integration"]["plan"] != plan {
                    return self.infra(
                        step,
                        fail("The completed checks do not match the saved integration plan."),
                    );
                }
                if full_tree.is_none() || repair_mode.is_some() {
                    let pinned = verify::levels::pre_review::pin_pre_review(
                        &mut self.journal,
                        self.levels.as_ref().expect("managed verification"),
                        step,
                        round,
                        &plan,
                    );
                    let pre_review = self.infra(step, pinned)?;
                    if let Some(selection) = &pre_review {
                        let receipts: Vec<_> = d["evidence"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|row| row["source"] == checks::PRE_REVIEW_SOURCE)
                            .collect();
                        if receipts.len() != selection.checks.len()
                            || receipts.iter().zip(&selection.checks).any(|(row, check)| {
                                row["checkId"] != check.id
                                    || row["command"] != check.cmd
                                    || row["timeoutSec"] != check.timeout_sec
                                    || row.get("exitCode").is_none()
                            })
                        {
                            return self.infra(
                                step,
                                fail("The completed checks lack matching pre-review receipts."),
                            );
                        }
                        let evidence = d["evidence"].as_array().cloned().unwrap_or_default();
                        if d["ok"].as_bool() != Some(checks::passed(&evidence)) {
                            return self.infra(
                                step,
                                fail("The completed checks verdict disagrees with its evidence."),
                            );
                        }
                    }
                    let selected = verify::levels::pre_review::select_named_loop(
                        self.levels.as_ref().expect("managed verification"),
                        step,
                        round,
                        &plan,
                    );
                    let selected = self.infra(step, selected)?;
                    let pinned = check_loop::named_loop::pin(
                        &mut self.journal,
                        step,
                        selected.as_ref(),
                        false,
                    );
                    self.infra(step, pinned)?;
                    if let Some(selected) = &selected {
                        let legacy_count = self.verify_plan.checks.len()
                            + pre_review.as_ref().map_or(0, |p| p.checks.len())
                            + if self.args.wave { 0 } else { commands.len() };
                        let valid = check_loop::named_loop::validate_completed(
                            self,
                            step,
                            selected,
                            legacy_count,
                            &d,
                        );
                        self.infra(step, valid)?;
                    } else if !d["namedLoop"].is_null() {
                        return self.infra(
                            step,
                            fail("The completed checks lack matching named loop receipts."),
                        );
                    }
                }
            }
            if repair_mode == Some(RrCheckMode::Replay)
                && d["refused"] != "protected"
                && d["evidence"].as_array().is_some_and(Vec::is_empty)
            {
                let has_verify = if self.levels.is_some() {
                    let selected =
                        self.integration_plan(step, round, d["tree"].as_str().unwrap_or(""));
                    let (plan, commands) = self.infra(step, selected)?;
                    let status = if self.args.wave {
                        "deferred"
                    } else {
                        "not_run"
                    };
                    if d["integration"]["status"] != status
                        || d["integration"]["evidence"] != json!([])
                    {
                        return self.infra(step, fail("Invalid empty integration receipt."));
                    }
                    let pinned = verify::levels::pre_review::pin_pre_review(
                        &mut self.journal,
                        self.levels.as_ref().expect("managed verification"),
                        step,
                        round,
                        &plan,
                    );
                    let pre_review = self.infra(step, pinned)?;
                    (!self.args.wave && !commands.is_empty())
                        || pre_review.is_some_and(|selection| !selection.checks.is_empty())
                } else {
                    !self.verify_plan.verify.is_empty()
                };
                if !self.verify_plan.checks.is_empty() || has_verify {
                    return self.infra(step, fail("Empty repair receipt has selected commands."));
                }
            }
            return self.checks_result(step, d);
        }
        if repair_mode == Some(RrCheckMode::Replay) {
            return self.infra(step, fail("Missing completed repair checks."));
        }
        let scratch = self.journal.file("tmp");
        let tree = if let Some(tree) = repair_tree.or(draft_tree) {
            tree.to_string()
        } else {
            match full_tree {
                Some(tree) => tree.to_string(),
                None => {
                    let tree =
                        self.git
                            .candidate_tree(&self.head, &self.claimed, &self.exec, &scratch);
                    self.infra(step, tree)?
                }
            }
        };
        let changed = self.git.changes(&self.seed, &tree);
        let changed = self.infra(step, changed)?;
        let protected: Vec<String> = changed
            .into_iter()
            .filter(|(status, p)| {
                (status != "A" || args::is_project_configuration(p))
                    && is_protected(&self.args, p)
                    && !self.args.allow_check_changes.contains(&p.to_lowercase())
            })
            .map(|(_, p)| p)
            .collect();
        if !protected.is_empty() {
            if repair_mode == Some(RrCheckMode::Resume) {
                return self.infra(step, fail("Pending repair checks cannot be refused."));
            }
            let result = json!({ "ok": false, "tree": tree, "evidence": [], "refused": "protected", "paths": protected });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return self.checks_result(step, result);
        }
        let full = full_tree.is_some();
        let integration = if self.levels.is_some() {
            let selected = self.integration_plan(step, round, &tree);
            Some(self.infra(step, selected)?)
        } else {
            None
        };
        let pre_review = if !full {
            if let Some((plan, _)) = &integration {
                let pinned = verify::levels::pre_review::pin_pre_review(
                    &mut self.journal,
                    self.levels.as_ref().expect("managed verification"),
                    step,
                    round,
                    plan,
                );
                self.infra(step, pinned)?
            } else {
                None
            }
        } else {
            None
        };
        let integration_checks = integration.as_ref().map(|(_, commands)| {
            if self.args.wave {
                &[][..]
            } else {
                commands.as_slice()
            }
        });
        let named = if !full {
            if let Some((plan, _)) = &integration {
                let selected = verify::levels::pre_review::select_named_loop(
                    self.levels.as_ref().expect("managed verification"),
                    step,
                    round,
                    plan,
                );
                let selected = self.infra(step, selected)?;
                let pinned =
                    check_loop::named_loop::pin(&mut self.journal, step, selected.as_ref(), true);
                self.infra(step, pinned)?;
                selected
            } else {
                None
            }
        } else {
            None
        };
        let legacy_count = self.verify_plan.checks.len()
            + pre_review.as_ref().map_or(0, |p| p.checks.len())
            + integration_checks.map_or(0, |commands| commands.len());
        let has_commands = if full {
            !self.verify_plan.full_local.is_empty()
        } else {
            let has_verify = match integration_checks {
                Some(commands) => !commands.is_empty(),
                None => !self.verify_plan.verify.is_empty(),
            };
            !self.verify_plan.checks.is_empty()
                || has_verify
                || pre_review.as_ref().is_some_and(|p| !p.checks.is_empty())
        };
        if !has_commands {
            if repair_mode == Some(RrCheckMode::Resume) {
                return self.infra(step, fail("Pending repair checks have no commands."));
            }
            let mut result = json!({ "ok": true, "tree": tree, "evidence": [] });
            if let (Some(_), Some((plan, _))) = (repair_mode, integration) {
                let status = if self.args.wave {
                    "deferred"
                } else {
                    "not_run"
                };
                result["integration"] = json!({ "status": status, "plan": plan, "evidence": [] });
            }
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return Ok(result);
        }
        let attempt = self.attempt(step);
        let prior_runs = self
            .journal
            .events()
            .iter()
            .filter(|e| {
                e["kind"] == "intent"
                    && e["step"] == step
                    && e["effect"] == "run checks"
                    && e["attempt"] != attempt
            })
            .count();
        let name = gateway::slug(step);
        let name = if prior_runs == 0 {
            name
        } else {
            format!("{name}-retry-{}", prior_runs + 1)
        };
        let logs = self.journal.file(&format!("logs/{name}"));
        let batch = checks::CheckBatch {
            step,
            round,
            attempt,
            tree: &tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs_f64(self.args.check_timeout_min * 60.0),
            environment: checks::CommandEnvironment {
                repo: Some(Path::new(&self.args.repo)),
                extra: Some(&self.verify_plan.project().env),
            },
            checks: if full {
                ("project.full", &self.verify_plan.full_local)
            } else {
                (self.verify_plan.check_source, &self.verify_plan.checks)
            },
            verify: match integration_checks {
                Some(commands) => (verify::levels::INTEGRATION_SOURCE, commands),
                None if full => (self.verify_plan.verify_source, &[]),
                None => (
                    self.verify_plan.verify_source,
                    self.verify_plan.verify.as_slice(),
                ),
            },
        };
        let run = batch.run_admitted(
            &self.cfg.home,
            &mut self.journal,
            &self.check_paths,
            &self.verify_plan.project().cache,
            Some(&self.verify_plan),
            (&[], &[]),
            pre_review
                .as_ref()
                .map_or(&[][..], |selection| selection.checks.as_slice()),
            |staging| self.git.checkout_for_checks(&tree, staging),
        );
        let (outcome, _) = self.infra(step, run)?;
        let (checkout, evidence) = match outcome {
            checks::CheckOutcome::Finished { checkout, evidence } => (checkout, evidence),
            checks::CheckOutcome::Unknown(why) => {
                self.halt_infra(step, format!("unknown outcome at {step}"), why);
                return Err(Halt);
            }
        };
        let mut result = json!({ "ok": checks::passed(&evidence), "tree": tree, "checkout": checkout, "evidence": evidence });
        if let Some((plan, commands)) = integration {
            let receipts: Vec<_> = evidence
                .iter()
                .filter(|entry| entry["source"] == verify::levels::INTEGRATION_SOURCE)
                .cloned()
                .collect();
            let status = if self.args.wave {
                "deferred"
            } else if receipts.is_empty() {
                "not_run"
            } else if receipts.len() == commands.len() && checks::passed(&receipts) {
                "passed"
            } else {
                "failed"
            };
            result["integration"] = json!({ "status": status, "plan": plan, "evidence": receipts });
        }
        if let Some(selected) = &named {
            check_loop::named_loop::complete(
                self,
                selected,
                attempt,
                &logs,
                legacy_count,
                &mut result,
            )?;
        }
        let r = self.record_done(step, round, result.clone());
        self.infra(step, r)?;
        cut(step);
        Ok(result)
    }
}

struct RunCheckLog<'a> {
    run: &'a mut Run,
    key: &'a RrCheckKey<'a>,
    step: String,
}

impl RrCheckLog for RunCheckLog<'_> {
    fn load(&self) -> Result<RrCheckSaved> {
        let events = self.run.journal.events();
        let attempt = self.run.attempt(&self.step);
        let mut binding = None;
        let mut binding_seq = None;
        let mut intent_seq = None;
        let mut done_seq = None;
        let mut done = None;
        for event in events.iter().filter(|event| event["step"] == self.step) {
            let kind = event["kind"].as_str().unwrap_or("");
            if !matches!(kind, "rr check bound" | "intent" | "done") {
                continue;
            }
            let seq = event["seq"]
                .as_u64()
                .filter(|seq| *seq > 0)
                .ok_or_else(|| GatewayError("Invalid repair check sequence.".into()))?;
            if event["round"] != self.key.round || event["attempt"] != attempt {
                return fail("Repair check belongs to another round or attempt.");
            }
            match kind {
                "rr check bound" => {
                    if binding.is_some()
                        || event["digest"] != sha256_hex(event["binding"].to_string())
                    {
                        return fail("Invalid repair check binding record.");
                    }
                    binding = Some(event["binding"].clone());
                    binding_seq = Some(seq);
                }
                "intent" => {
                    if event["effect"] != "run checks"
                        || event["tree"] != self.key.tree
                        || event["digest"] != sha256_hex(self.key.tree)
                        || intent_seq.replace(seq).is_some()
                    {
                        return fail("Invalid repair check intent.");
                    }
                }
                "done" => {
                    if done_seq.replace(seq).is_some() {
                        return fail("Duplicate repair check receipt.");
                    }
                    done = Some(event["result"].clone());
                }
                _ => unreachable!(),
            }
        }
        if (intent_seq.is_some() || done_seq.is_some()) && binding_seq.is_none()
            || intent_seq
                .zip(binding_seq)
                .is_some_and(|(intent, bound)| intent <= bound)
            || done_seq
                .zip(binding_seq)
                .is_some_and(|(done, bound)| done <= bound)
            || done_seq
                .zip(intent_seq)
                .is_some_and(|(done, intent)| done <= intent)
        {
            return fail("Invalid repair check record order.");
        }
        let source = |step: &str, seq: u64, digest: &str| {
            events
                .iter()
                .filter(|event| {
                    event["kind"] == "done"
                        && event["step"] == step
                        && event["seq"] == seq
                        && event["round"] == self.key.round
                        && sha256_hex(event["result"].to_string()) == digest
                })
                .count()
                == 1
                && binding_seq.is_none_or(|bound| seq < bound)
        };
        if !source(
            &review_repair_effects::rr_apply_step(self.key.round),
            self.key.apply_seq,
            self.key.apply_digest,
        ) || self.key.last_fix.is_some_and(|(seq, digest)| {
            !source(
                &rr_apply_fix_step(self.key.round, self.key.fixes_used),
                seq,
                digest,
            )
        }) {
            return fail("Repair check source receipt is missing or changed.");
        }
        if self
            .run
            .git
            .rev(&format!("{}^{{commit}}", self.key.parent))?
            != self.key.parent
            || self.run.git.rev(&format!("{}^{{tree}}", self.key.tree))? != self.key.tree
        {
            return fail("Repair check objects differ.");
        }
        Ok(RrCheckSaved {
            binding,
            started: intent_seq.is_some(),
            done,
        })
    }

    fn save_binding(&mut self, binding: Value) -> Result<()> {
        let digest = sha256_hex(binding.to_string());
        let attempt = self.run.attempt(&self.step);
        self.run.journal.append(json!({
            "kind": "rr check bound", "step": self.step, "round": self.key.round,
            "attempt": attempt, "binding": binding, "digest": digest,
        }))?;
        cut(&format!("rr binding {}", self.step));
        Ok(())
    }

    fn verify_candidate(&mut self, parent: &str, tree: &str) -> RrCheckResult<()> {
        self.run
            .owns(&self.step)
            .map_err(|_| RrCheckError::Stopped)?;
        if self.run.head != parent || self.run.git.rev("HEAD")? != parent {
            return Err(GatewayError("Repair check parent changed.".into()).into());
        }
        let candidate = self.run.git.candidate_tree(
            parent,
            &self.run.claimed,
            &self.run.exec,
            &self.run.journal.file("tmp"),
        )?;
        if candidate != tree {
            return Err(GatewayError("Repair check candidate changed.".into()).into());
        }
        Ok(())
    }

    fn execute(&mut self, tree: &str, mode: RrCheckMode) -> RrCheckResult<Value> {
        self.run
            .run_checks_inner(
                &self.step,
                self.key.round,
                CheckTarget::Repair { tree, mode },
            )
            .map_err(|_| RrCheckError::Stopped)
    }
}

impl Run {
    pub(super) fn rr_check_candidate(&mut self, key: &RrCheckKey<'_>) -> Step<Value> {
        let step = rr_checks_step(key.round, key.fixes_used);
        self.step = step.clone();
        let result = rr_check_effect(
            key,
            &mut RunCheckLog {
                run: self,
                key,
                step: step.clone(),
            },
        );
        match result {
            Ok(value) => self.checks_result(&step, value),
            Err(RrCheckError::Stopped) => {
                self.keep_claim = true;
                if self.out.contains_key("infra") {
                    self.out.insert("next".into(), json!("Inspect and recover the original repair check evidence before resuming."));
                }
                Err(Halt)
            }
            Err(RrCheckError::Evidence(error)) => {
                self.halt_infra(&step, format!("recovery at {step}"), error.0);
                self.out.insert(
                    "next".into(),
                    json!(
                        "Inspect and recover the original repair check evidence before resuming."
                    ),
                );
                Err(Halt)
            }
        }
    }
}
