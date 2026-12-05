use super::*;
use crate::verify::Plan;
use std::ffi::OsStr;

use super::super::slot_workspaces::{usable_slug, workspace_dirs_for};
use super::super::workspace::cargo::{CargoTarget, MANAGED_CARGO_POLICY};
use super::super::workspace::CheckoutRound;

type AdmissionSelection<'a> = (&'a [PathBuf], bool, Option<&'a OsStr>, Option<bool>);

pub struct CandidateCheckLane {
    slot: CheckSlot,
    bound: ProjectPaths,
    prefix_workspace_id: Option<String>,
    prefix_steps: Vec<String>,
}

impl CheckBatch<'_> {
    pub fn hold_candidate_lane(
        &self,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        plan: &Plan,
    ) -> Result<std::result::Result<CandidateCheckLane, String>> {
        let recorded = recorded_attempt(journal, self.step, self.attempt, self.tree);
        let request = match recorded {
            RecordedAttempt::Absent => plan.requires_legacy_check_paths().then_some(1),
            RecordedAttempt::Located { lane, .. } => Some(lane),
            RecordedAttempt::Invalid(reason) => return Ok(Err(reason.into())),
        };
        let slot = match if request.is_some_and(|lane| lane > 1) {
            CheckSlot::acquire_production_for(
                home,
                journal,
                self.step,
                self.attempt,
                paths,
                request,
            )
        } else {
            CheckSlot::acquire_for(home, journal, self.step, self.attempt, paths)
        } {
            Ok(slot) => slot,
            Err(error) if request.is_some_and(|lane| lane > 1) => {
                return Ok(Err(error.to_string()))
            }
            Err(error) => return Err(error),
        };
        reap_unended(journal)?;
        if request.is_some_and(|lane| lane != slot.workspace_lane()) {
            return Ok(Err(
                "the admitted workspace lane does not match the recorded lane".into(),
            ));
        }
        paths.bind_slot(&slot, None)?;
        let prefix_steps = [
            format!("format candidate for {}", self.step),
            format!("metadata for {}", self.step),
        ]
        .into_iter()
        .filter(|step| {
            journal.events().iter().any(|row| {
                row["kind"] == "check ended"
                    && row["step"] == *step
                    && row["attempt"] == self.attempt
                    && row["result"].is_object()
            })
        })
        .collect();
        Ok(Ok(CandidateCheckLane {
            slot,
            bound: ProjectPaths {
                parent: paths.parent.clone(),
                cache: paths.cache.clone(),
                repository: paths.repository.clone(),
            },
            prefix_workspace_id: None,
            prefix_steps,
        }))
    }

    pub fn export_for_candidate_formatter(
        &self,
        lane: &mut CandidateCheckLane,
        plan: &Plan,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        let bound = lane.bound.bind_slot(&lane.slot, None)?;
        let env = bound.bind_check_environment(plan)?;
        bound.create_env_cache(&env)?;
        let id = format!("{:032x}", rand::random::<u128>());
        let cargo = (!CargoTarget::explicit(&env)).then(|| CargoTarget::new(bound.cache()));
        RoundTemp::sweep(&bound.checkout_parent().join("checkout"));
        let checkout = bound.checkout_persistent_admitted(
            &plan.project().cache,
            cargo.as_ref(),
            CheckoutRound::New,
            |staging| self.export_pinned(staging, &id, export),
        )?;
        lane.prefix_workspace_id = Some(id);
        Ok(checkout)
    }

    pub fn run_candidate_formatter(
        &self,
        lane: &mut CandidateCheckLane,
        journal: &mut Journal,
        plan: &Plan,
        child_step: &str,
        formatter: &TimedCheck,
    ) -> Result<Value> {
        let bound = lane.bound.bind_slot(&lane.slot, None)?;
        let checkout = bound.checkout_parent().join("checkout");
        if let Some(prior) = journal.events().iter().rev().find(|row| {
            row["step"] == child_step
                && matches!(row["kind"].as_str(), Some("check started" | "check ended"))
        }) {
            let attempt = prior["attempt"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok());
            if let Some(attempt) = attempt {
                RoundTemp::reconcile(&checkout, journal, child_step, attempt);
            }
            return fail("project.formatter outcome unknown or evidence inconsistent");
        }
        let id = lane.prefix_workspace_id.as_deref().ok_or_else(|| {
            GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
        })?;
        if !bound.resume_checkout(id, self.tree)? {
            return fail("project.formatter outcome unknown or evidence inconsistent");
        }
        let mut env = bound.bind_check_environment(plan)?;
        if !CargoTarget::explicit(&env) {
            CargoTarget::new(bound.cache()).bind(&mut env)?;
        }
        bound.create_env_cache(&env)?;
        fs::create_dir_all(self.logs)?;
        let descendant = lane.slot.descendant_dir(bound.check_root())?.to_path_buf();
        let temp = RoundTemp::for_attempt(&checkout, journal, child_step, self.attempt)?;
        temp.bind(&mut env);
        let environment = CommandEnvironment {
            repo: self.environment.repo,
            extra: Some(&env),
        };
        let log = command_log(self.logs, "project.formatter", 1);
        let mut event = json!({ "step": child_step, "round": self.round, "attempt": self.attempt, "tree": self.tree, "commandIndex": 1 });
        accounting::reset();
        let outcome = super::super::runner::run_one(
            &find_bash(),
            &formatter.cmd,
            &checkout,
            &log,
            Duration::from_secs(formatter.timeout_sec),
            &environment,
            Some(&descendant),
            |pid, job| lane.slot.record_start(journal, event.clone(), pid, job),
        );
        temp.finish(journal, child_step, self.attempt);
        let (exit, timed_out) = outcome?;
        let pid = exit.pid.ok_or_else(|| {
            GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
        })?;
        if exit.code.is_none() && !timed_out {
            return fail("project.formatter outcome unknown or evidence inconsistent");
        }
        let mut result =
            exit.observed_evidence(&formatter.cmd, "project.formatter", &log, timed_out);
        result["checkId"] = json!(formatter.id);
        result["timeoutSec"] = json!(formatter.timeout_sec);
        result["timedOut"] = json!(timed_out);
        event["pid"] = json!(pid);
        event["result"] = result.clone();
        lane.slot.record_end(journal, event)?;
        accounting::command(journal, child_step, self.attempt, 1, accounting::take())?;
        if !lane.prefix_steps.iter().any(|step| step == child_step) {
            lane.prefix_steps.push(child_step.to_owned());
        }
        Ok(result)
    }

    pub fn discard_candidate_formatter(
        &self,
        mut lane: CandidateCheckLane,
        journal: &mut Journal,
        paths: &ProjectPaths,
    ) -> Result<()> {
        let bound = lane.bound.bind_slot(&lane.slot, None)?;
        let checkout = bound.checkout_parent().join("checkout");
        let id = lane.prefix_workspace_id.as_deref().ok_or_else(|| {
            GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
        })?;
        if !lane.slot.owner["child"].is_null()
            || !super::super::workspace::directory_path(bound.storage_base()?, &checkout, false)?
            || !bound.resume_checkout(id, self.tree)?
        {
            return fail("project.formatter outcome unknown or evidence inconsistent");
        }
        super::super::workspace::clear_export(&checkout)?;
        lane.slot.release_and_sweep_selected(journal, paths, None);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_on_candidate_lane(
        &self,
        lane: CandidateCheckLane,
        journal: &mut Journal,
        paths: &ProjectPaths,
        plan: &Plan,
        selected: &[TimedCheck],
        rebind_export: impl FnOnce(&Path) -> Result<()>,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        self.run_on_candidate_lane_with_policy(
            lane,
            journal,
            paths,
            plan,
            selected,
            None,
            rebind_export,
            export,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_on_candidate_lane_with_policy(
        &self,
        mut lane: CandidateCheckLane,
        journal: &mut Journal,
        paths: &ProjectPaths,
        plan: &Plan,
        selected: &[TimedCheck],
        policy_digest: Option<&str>,
        rebind_export: impl FnOnce(&Path) -> Result<()>,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        let commands: Vec<String> = selected.iter().map(|check| check.cmd.clone()).collect();
        let groups = self.command_groups(AdditionalChecks::default(), &commands);
        let policy = policy_digest.map(|digest| self.candidate_policy(&groups, selected, digest));
        let mut evidence = match self.recover_inner(journal, &groups, selected) {
            Ok(evidence) => evidence,
            Err(reason) => {
                let bound = lane.bound.bind_slot(&lane.slot, None)?;
                RoundTemp::reconcile(
                    &bound.checkout_parent().join("checkout"),
                    journal,
                    self.step,
                    self.attempt,
                );
                return Ok((CheckOutcome::Unknown(reason), None));
            }
        };
        let bound = lane.bound.bind_slot(&lane.slot, None)?;
        let places = [
            bound.checkout_parent().to_path_buf(),
            bound.cache().to_path_buf(),
        ];
        let checkout = places[0].join("checkout");
        if next_combined(&groups, &evidence).is_some() {
            let recorded = journal.last("intent", self.step, self.attempt);
            if recorded.is_some_and(|row| row["tree"] != self.tree || row["effect"] != "run checks")
            {
                return Ok((
                    CheckOutcome::Unknown(
                        "the candidate tree changed after this check attempt began".into(),
                    ),
                    None,
                ));
            }
            if let (Some(row), Some(policy)) = (recorded, policy.as_ref()) {
                if row["checkPolicy"] != *policy
                    || row["policyDigest"] != sha256_hex(policy.to_string())
                    || row["logs"] != self.logs.display().to_string()
                {
                    return Ok((
                        CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                        None,
                    ));
                }
            }
            let mut env = bound.bind_check_environment(plan)?;
            let explicit = CargoTarget::explicit(&env);
            let managed = recorded.map_or(!explicit, |row| {
                row["cargoTargetPolicy"] == MANAGED_CARGO_POLICY && !explicit
            });
            let cargo = managed.then(|| CargoTarget::new(bound.cache()));
            let id = match recorded.and_then(|row| row["workspaceId"].as_str()) {
                Some(id) => id.to_owned(),
                None => self.append_round_intent(
                    journal,
                    lane.slot.workspace_lane(),
                    lane.prefix_workspace_id.as_deref(),
                    policy.as_ref(),
                    None,
                    managed,
                )?,
            };
            let workspace = json!({ "id": id, "tree": self.tree });
            if !evidence.is_empty() {
                if !bound.resume_checkout(&id, self.tree)? {
                    return Ok((CheckOutcome::Unknown("the checkout of the completed commands was replaced or no longer matches the candidate; pending commands may need its files".into()), None));
                }
                if let Some(target) = &cargo {
                    if !target.resume(bound.storage_base()?, &workspace)? {
                        return Ok((CheckOutcome::Unknown("the managed Cargo target of the completed commands was replaced or is unsafe".into()), None));
                    }
                }
                bound.activate_persistent_cache(&workspace)?;
            } else {
                let round = if lane.prefix_workspace_id.is_some() {
                    rebind_export(&checkout)?;
                    if Git::new(&checkout).rev("HEAD^{tree}")? != self.tree {
                        return fail(
                            "The verification checkout does not match the pinned candidate tree.",
                        );
                    }
                    CheckoutRound::AfterFormatter
                } else {
                    CheckoutRound::New
                };
                RoundTemp::reconcile(&checkout, journal, self.step, self.attempt);
                RoundTemp::sweep(&checkout);
                bound.checkout_persistent_admitted(
                    &plan.project().cache,
                    cargo.as_ref(),
                    round,
                    |staging| self.export_pinned(staging, &id, export),
                )?;
            }
            if let Some(target) = &cargo {
                target.bind(&mut env)?;
            }
            bound.create_env_cache(&env)?;
            let environment = CommandEnvironment {
                repo: self.environment.repo,
                extra: Some(&env),
            };
            let budget = check_cpu_budget(paths)?;
            self.run_pending(
                &mut lane.slot,
                journal,
                &checkout,
                bound.check_root(),
                &environment,
                budget,
                &groups,
                selected,
                &mut evidence,
                false,
                None,
            )?;
            // A completed round settles the target whether its checks passed or failed: Cargo keeps
            // fingerprints per artifact and the next checkout fences every changed source. Only an
            // interrupted round leaves the target unsettled.
            if next_combined(&groups, &evidence).is_none() {
                if let Err(error) = bound.settle_round(&workspace, cargo.as_ref()) {
                    let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": lane.slot.workspace_lane(), "error": error.to_string() });
                    let _ = journal.write_value("check-workspace-usage-note.json", &note);
                }
            }
            if let Err(error) = lane.slot.record_settled_use(&bound, None) {
                let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": lane.slot.workspace_lane(), "error": error.to_string() });
                let _ = journal.write_value("check-workspace-usage-note.json", &note);
            }
        }
        RoundTemp::reconcile(&checkout, journal, self.step, self.attempt);
        lane.slot.annotate_damage(&mut evidence);
        accounting::round_with_prefix(
            journal,
            self.step,
            self.attempt,
            &evidence,
            &lane.prefix_steps,
        )?;
        lane.slot.release_and_sweep_selected(journal, paths, None);
        Ok((CheckOutcome::Finished { checkout, evidence }, Some(places)))
    }
}

enum RecordedAttempt<'a> {
    Absent,
    Located {
        lane: usize,
        workspace_id: Option<&'a str>,
    },
    Invalid(&'static str),
}

impl CheckBatch<'_> {
    pub fn run_preparation_admitted(
        &self,
        journal: &mut Journal,
        lane: (&Path, &ProjectPaths, &Plan),
        export: impl FnOnce(&Path) -> Result<()>,
        capture: impl FnOnce(&Path, &[Value]) -> Result<Value>,
    ) -> Result<Value> {
        let (home, paths, plan) = lane;
        if self.checks.1.len() + self.verify.1.len() != 1 {
            return fail("tests-first: invalid manifest");
        }
        let previously_recorded = journal
            .events()
            .iter()
            .any(|event| event["step"] == self.step);
        let mut slot = CheckSlot::acquire_for(home, journal, self.step, self.attempt, paths)?;
        reap_unended(journal)?;
        if !matches!(
            recorded_attempt(journal, self.step, self.attempt, self.tree),
            RecordedAttempt::Absent
        ) || previously_recorded
        {
            let bound = paths.bind_slot(&slot, None)?;
            RoundTemp::reconcile(
                &bound.checkout_parent().join("checkout"),
                journal,
                self.step,
                self.attempt,
            );
            return fail("tests-first: preparation outcome unknown");
        }
        let bound = paths.bind_slot(&slot, None)?;
        let budget = check_cpu_budget(paths)?;
        let workspace_lane = slot.workspace_lane();
        let mut bound_env = if workspace_lane > 1 {
            bound.bind_check_environment(plan)?
        } else {
            self.environment.extra.cloned().unwrap_or_default()
        };
        let cargo = (!CargoTarget::explicit(&bound_env)).then(|| CargoTarget::new(bound.cache()));
        if let Some(target) = &cargo {
            target.bind(&mut bound_env)?;
        }
        bound.create_env_cache(&bound_env)?;
        let id =
            self.append_round_intent(journal, workspace_lane, None, None, None, cargo.is_some())?;
        let workspace = json!({ "id": id, "tree": self.tree });
        RoundTemp::sweep(&bound.checkout_parent().join("checkout"));
        let checkout = bound.checkout_persistent_admitted(
            &[],
            cargo.as_ref(),
            CheckoutRound::Preparation,
            |staging| {
                export(staging)?;
                write_json_atomic(&staging.join(CHECK_WORKSPACE), &workspace)
            },
        )?;
        let environment = CommandEnvironment {
            repo: self.environment.repo,
            extra: Some(&bound_env),
        };
        let commands = Vec::new();
        let groups = self.command_groups(AdditionalChecks::default(), &commands);
        let mut evidence = Vec::new();
        self.run_pending(
            &mut slot,
            journal,
            &checkout,
            bound.check_root(),
            &environment,
            budget,
            &groups,
            &[],
            &mut evidence,
            false,
            None,
        )?;
        if let Err(error) = slot.record_settled_use(&bound, None) {
            let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": workspace_lane, "error": error.to_string() });
            let _ = journal.write_value("check-workspace-usage-note.json", &note);
        }
        slot.annotate_damage(&mut evidence);
        let result = capture(&checkout, &evidence);
        let marker_path = checkout.join(CHECK_WORKSPACE);
        if !super::super::workspace::directory_path(bound.storage_base()?, &checkout, false)?
            || !fs::symlink_metadata(&marker_path)
                .is_ok_and(|meta| super::super::slots::ordinary_file(&meta))
            || read_stored(&marker_path) != Some(json!({ "id": id, "tree": self.tree }))
        {
            return fail("tests-first: preparation outcome unknown");
        }
        if result.is_ok() {
            accounting::round(journal, self.step, self.attempt, &evidence)?;
            // Capture decides success, including a tests-first command expected to fail.
            // Leave its sources in place so the next checkout fences every restoration.
            if let Err(error) = bound.settle_round(&workspace, cargo.as_ref()) {
                let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": workspace_lane, "error": error.to_string() });
                let _ = journal.write_value("check-workspace-usage-note.json", &note);
            }
        }
        slot.release_and_sweep(journal, paths);
        result
    }
}

fn recorded_attempt<'a>(
    journal: &'a Journal,
    step: &str,
    attempt: u32,
    tree: &str,
) -> RecordedAttempt<'a> {
    let Some(intent) = journal.last("intent", step, attempt) else {
        return RecordedAttempt::Absent;
    };
    if intent["tree"].as_str() != Some(tree) {
        return RecordedAttempt::Invalid(
            "the candidate tree changed after this check attempt began",
        );
    }
    let lane = match intent.get("workspaceSlot") {
        None => 1,
        Some(value) => match value.as_u64().filter(|lane| (2..=8).contains(lane)) {
            Some(lane) => lane as usize,
            None => return RecordedAttempt::Invalid("the recorded workspace lane is invalid"),
        },
    };
    RecordedAttempt::Located {
        lane,
        workspace_id: intent["workspaceId"].as_str(),
    }
}

impl ProjectPaths {
    pub fn recorded_check_paths(
        &self,
        journal: &Journal,
        step: &str,
        attempt: u32,
        tree: &str,
    ) -> Result<[PathBuf; 2]> {
        let lane = match recorded_attempt(journal, step, attempt, tree) {
            RecordedAttempt::Absent => 1,
            RecordedAttempt::Located { lane, .. } => lane,
            RecordedAttempt::Invalid(reason) => return fail(reason),
        };
        if lane == 1 {
            return Ok([self.parent.clone(), self.cache.clone()]);
        }
        let slug = self
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|slug| usable_slug(slug))
            .ok_or_else(|| GatewayError("The check workspace slug is invalid.".into()))?;
        let home = self
            .check_root()
            .parent()
            .ok_or_else(|| GatewayError("The check workspace home is invalid.".into()))?;
        let (parent, cache) = workspace_dirs_for(home, slug, lane);
        Ok([parent, cache])
    }
}

impl CheckBatch<'_> {
    #[allow(clippy::too_many_arguments)]
    pub fn run_admitted(
        &self,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        plan: Option<&Plan>,
        additional: (&[String], &[String]),
        selected: &[TimedCheck],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        self.run_admitted_inner(
            home, journal, paths, cache, plan, additional, selected, None, None, None, export,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_candidate_admitted(
        &self,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        plan: &Plan,
        selected: &[TimedCheck],
        policy_digest: &str,
        retry: Option<TimeoutRetry>,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        self.run_admitted_inner(
            home,
            journal,
            paths,
            cache,
            Some(plan),
            (&[], &[]),
            selected,
            None,
            Some((policy_digest, retry)),
            None,
            export,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_named_retry_admitted(
        &self,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        plan: &Plan,
        selected: &[TimedCheck],
        origin_attempt: u32,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        self.run_admitted_inner(
            home,
            journal,
            paths,
            cache,
            Some(plan),
            (&[], &[]),
            selected,
            None,
            None,
            Some(origin_attempt),
            export,
        )
    }

    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn run_admitted_in(
        &self,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        plan: Option<&Plan>,
        additional: (&[String], &[String]),
        selected: &[TimedCheck],
        selection: (&[PathBuf], bool, Option<&OsStr>, bool),
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        let (dirs, nested, setting, per_slot) = selection;
        self.run_admitted_inner(
            home,
            journal,
            paths,
            cache,
            plan,
            additional,
            selected,
            Some((dirs, nested, setting, Some(per_slot))),
            None,
            None,
            export,
        )
    }

    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    pub fn run_admitted_production_in(
        &self,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        plan: Option<&Plan>,
        additional: (&[String], &[String]),
        selected: &[TimedCheck],
        selection: (&[PathBuf], bool, Option<&OsStr>),
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        let (dirs, nested, setting) = selection;
        self.run_admitted_inner(
            home,
            journal,
            paths,
            cache,
            plan,
            additional,
            selected,
            Some((dirs, nested, setting, None)),
            None,
            None,
            export,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_admitted_inner(
        &self,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        plan: Option<&Plan>,
        additional: (&[String], &[String]),
        selected: &[TimedCheck],
        selection: Option<AdmissionSelection<'_>>,
        candidate: Option<(&str, Option<TimeoutRetry>)>,
        child_origin: Option<u32>,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        let commands: Vec<String> = selected.iter().map(|check| check.cmd.clone()).collect();
        let groups = self.command_groups(
            AdditionalChecks {
                setup: additional.0,
                full: additional.1,
            },
            &commands,
        );
        let policy = candidate.map(|(digest, _)| self.candidate_policy(&groups, selected, digest));
        let retry = candidate.and_then(|(_, retry)| retry);
        let origin = if let (Some(policy), Some(retry)) = (&policy, retry) {
            match self.retry_origin(journal, policy, retry, &groups, selected) {
                Ok(origin) => Some(origin),
                Err(reason) => return Ok((CheckOutcome::Unknown(reason), None)),
            }
        } else {
            None
        };
        let legacy_required = plan.is_some_and(Plan::requires_legacy_check_paths)
            || (plan.is_none() && self.environment.extra.is_some());
        let recorded = recorded_attempt(journal, self.step, self.attempt, self.tree);
        let (request, workspace_id, invalid, recorded_dedicated) = if let Some(retry) = retry {
            let RecordedAttempt::Located {
                lane,
                workspace_id: Some(id),
            } = recorded_attempt(journal, self.step, retry.origin_attempt, self.tree)
            else {
                return Ok((
                    CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                    None,
                ));
            };
            let matches_origin = match recorded {
                RecordedAttempt::Absent => true,
                RecordedAttempt::Located {
                    lane: current,
                    workspace_id,
                } => current == lane && workspace_id == Some(id),
                RecordedAttempt::Invalid(_) => false,
            };
            if !matches_origin || !crate::writer_guard::valid_identifier(id) {
                return Ok((
                    CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                    None,
                ));
            }
            (Some(lane), Some(id.to_owned()), None, lane > 1)
        } else if let Some(origin_attempt) = child_origin {
            let RecordedAttempt::Located {
                lane,
                workspace_id: Some(id),
            } = recorded_attempt(journal, self.step, origin_attempt, self.tree)
            else {
                return Ok((
                    CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                    None,
                ));
            };
            let matches = match recorded {
                RecordedAttempt::Absent => true,
                RecordedAttempt::Located {
                    lane: current,
                    workspace_id,
                } => current == lane && workspace_id == Some(id),
                RecordedAttempt::Invalid(_) => false,
            };
            if !matches || !crate::writer_guard::valid_identifier(id) {
                return Ok((
                    CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                    None,
                ));
            }
            (Some(lane), Some(id.to_owned()), None, lane > 1)
        } else {
            match recorded {
                RecordedAttempt::Absent => (legacy_required.then_some(1), None, None, false),
                RecordedAttempt::Located { lane, workspace_id } => {
                    (Some(lane), workspace_id.map(str::to_string), None, lane > 1)
                }
                RecordedAttempt::Invalid(reason) => (Some(1), None, Some(reason), false),
            }
        };
        let slug = paths
            .parent
            .file_name()
            .and_then(|name| name.to_str())
            .expect("repository slug");
        let acquired = match selection {
            Some((dirs, nested, setting, _)) if !recorded_dedicated => CheckSlot::acquire_in_for(
                home,
                journal,
                self.step,
                self.attempt,
                dirs,
                nested,
                setting,
                Some(slug),
            ),
            None if !recorded_dedicated => {
                CheckSlot::acquire_for(home, journal, self.step, self.attempt, paths)
            }
            Some((dirs, nested, setting, None)) => CheckSlot::acquire_production_selected_for(
                home,
                journal,
                self.step,
                self.attempt,
                dirs,
                nested,
                setting,
                paths,
                request,
            ),
            Some((dirs, nested, setting, Some(per_slot))) => CheckSlot::acquire_production_in_for(
                home,
                journal,
                self.step,
                self.attempt,
                dirs,
                nested,
                setting,
                paths,
                request,
                per_slot,
            ),
            None => CheckSlot::acquire_production_for(
                home,
                journal,
                self.step,
                self.attempt,
                paths,
                request,
            ),
        };
        let mut slot = match acquired {
            Ok(slot) => slot,
            Err(error) if recorded_dedicated => {
                return Ok((CheckOutcome::Unknown(error.to_string()), None));
            }
            Err(error) => return Err(error),
        };
        reap_unended(journal)?;
        let bound = match paths.bind_slot(&slot, None) {
            Ok(bound) => bound,
            Err(error) if recorded_dedicated => {
                return Ok((CheckOutcome::Unknown(error.to_string()), None));
            }
            Err(error) => return Err(error),
        };
        let lane = slot.workspace_lane();
        if let Some(reason) = invalid {
            return Ok((CheckOutcome::Unknown(reason.into()), None));
        }
        if request.is_some_and(|requested| requested != lane) {
            return Ok((
                CheckOutcome::Unknown(
                    "the admitted workspace lane does not match the recorded lane".into(),
                ),
                None,
            ));
        }
        if let Some(policy) = &policy {
            if journal.all("intent", self.step, self.attempt).len() > 1 {
                return Ok((
                    CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                    None,
                ));
            }
            if let Some(intent) = journal.last("intent", self.step, self.attempt) {
                let expected_retry = retry.map(|r| json!({ "originAttempt": r.origin_attempt, "originDoneSeq": r.origin_done_seq, "questionSeq": r.question_seq, "answerSeq": r.answer_seq }));
                if intent["round"] != self.round
                    || intent["effect"] != "run checks"
                    || intent["digest"] != sha256_hex(self.tree)
                    || intent["checkPolicy"] != *policy
                    || intent["policyDigest"] != sha256_hex(policy.to_string())
                    || intent["logs"] != self.logs.display().to_string()
                    || intent.get("timeoutRetry") != expected_retry.as_ref()
                    || retry.is_some_and(|r| {
                        intent["seq"].as_u64().is_none_or(|seq| seq <= r.answer_seq)
                    })
                    || journal.events().iter().any(|event| {
                        event["step"] == self.step
                            && event["attempt"] == self.attempt
                            && matches!(
                                event["kind"].as_str(),
                                Some("check started" | "check ended")
                            )
                            && event["seq"].as_u64() <= intent["seq"].as_u64()
                    })
                {
                    return Ok((
                        CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                        None,
                    ));
                }
            } else if retry.is_some()
                && journal.events().iter().any(|event| {
                    event["step"] == self.step
                        && event["attempt"] == self.attempt
                        && matches!(
                            event["kind"].as_str(),
                            Some("check started" | "check ended")
                        )
                })
            {
                return Ok((
                    CheckOutcome::Unknown(timeout_retry::INCONSISTENT.into()),
                    None,
                ));
            }
        }
        let recovered = if let Some((_, origin_rows)) = &origin {
            self.retry_recover(journal, &groups, selected, origin_rows)
                .map(|(evidence, _)| evidence)
        } else {
            self.recover_inner(journal, &groups, selected)
        };
        let mut evidence = match recovered {
            Ok(evidence) => evidence,
            Err(reason) => {
                RoundTemp::reconcile(
                    &bound.checkout_parent().join("checkout"),
                    journal,
                    self.step,
                    self.attempt,
                );
                return Ok((CheckOutcome::Unknown(reason), None));
            }
        };
        let places = [
            bound.checkout_parent().to_path_buf(),
            bound.cache().to_path_buf(),
        ];
        let checkout = places[0].join("checkout");
        let pending = next_combined(&groups, &evidence).is_some();
        if !pending {
            if let Some(retry) = retry {
                if journal.last("intent", self.step, self.attempt).is_none() {
                    let origin_managed = journal
                        .last("intent", self.step, retry.origin_attempt)
                        .is_some_and(|intent| intent["cargoTargetPolicy"] == MANAGED_CARGO_POLICY);
                    self.append_round_intent(
                        journal,
                        lane,
                        workspace_id.as_deref(),
                        policy.as_ref(),
                        Some(retry),
                        origin_managed,
                    )?;
                }
            } else if let Some(policy) = &policy {
                if journal.last("intent", self.step, self.attempt).is_none()
                    && groups.iter().all(|(_, commands, _)| commands.is_empty())
                {
                    self.append_round_intent(journal, lane, None, Some(policy), None, false)?;
                }
            }
        }
        if pending {
            if lane > 1 && legacy_required {
                return Ok((
                    CheckOutcome::Unknown(
                        "the check policy requires legacy workspace paths".into(),
                    ),
                    None,
                ));
            }
            if let Some(retry) = retry {
                let id = workspace_id.as_deref().unwrap_or("");
                if !bound.resume_checkout(id, self.tree).unwrap_or(false) {
                    return Ok((
                        CheckOutcome::Unknown(
                            "Check timeout retry requires the original verification checkout."
                                .into(),
                        ),
                        None,
                    ));
                }
                if journal.last("intent", self.step, self.attempt).is_none() {
                    let origin_managed = journal
                        .last("intent", self.step, retry.origin_attempt)
                        .is_some_and(|intent| intent["cargoTargetPolicy"] == MANAGED_CARGO_POLICY);
                    self.append_round_intent(
                        journal,
                        lane,
                        Some(id),
                        policy.as_ref(),
                        Some(retry),
                        origin_managed,
                    )?;
                }
            } else if let Some(child_origin) = child_origin {
                let id = workspace_id.as_deref().unwrap_or("");
                if !bound.resume_checkout(id, self.tree).unwrap_or(false) {
                    return Ok((
                        CheckOutcome::Unknown(
                            "Check timeout retry requires the original verification checkout."
                                .into(),
                        ),
                        None,
                    ));
                }
                if journal.last("intent", self.step, self.attempt).is_none() {
                    let origin = journal
                        .last("intent", self.step, child_origin)
                        .ok_or_else(|| GatewayError(timeout_retry::INCONSISTENT.into()))?;
                    let mut event = json!({ "kind": "intent", "step": self.step, "round": self.round,
                        "attempt": self.attempt, "effect": "run checks", "digest": sha256_hex(self.tree),
                        "tree": self.tree, "head": self.head, "workspaceId": id });
                    if lane > 1 {
                        event["workspaceSlot"] = json!(lane);
                    }
                    if let Some(value) = origin.get("cargoTargetPolicy") {
                        event["cargoTargetPolicy"] = value.clone();
                    }
                    journal.append(event)?;
                }
            } else if !evidence.is_empty() {
                let id = workspace_id.as_deref().unwrap_or("");
                let matches = if lane > 1 && workspace_id.is_none() {
                    Ok(false)
                } else {
                    bound.resume_checkout(id, self.tree)
                };
                let valid = if lane > 1 {
                    matches.unwrap_or(false)
                } else {
                    matches?
                };
                if !valid {
                    return Ok((
                        CheckOutcome::Unknown(
                            "the checkout of the completed commands was replaced or no longer matches the candidate; pending commands may need its files".into(),
                        ),
                        None,
                    ));
                }
            }
            let mut bound_env = if lane > 1 {
                plan.map(|plan| bound.bind_check_environment(plan))
                    .transpose()?
                    .unwrap_or_default()
            } else {
                self.environment.extra.cloned().unwrap_or_default()
            };
            let explicit = CargoTarget::explicit(&bound_env);
            let recorded = journal.last("intent", self.step, self.attempt);
            let managed = match recorded.and_then(|intent| intent.get("cargoTargetPolicy")) {
                Some(value) if value.as_str() == Some(MANAGED_CARGO_POLICY) && !explicit => true,
                Some(_) => {
                    return Ok((
                        CheckOutcome::Unknown(
                            "the managed Cargo target of the completed commands was replaced or is unsafe".into(),
                        ),
                        None,
                    ));
                }
                None => recorded.is_none() && !explicit,
            };
            let cargo = managed.then(|| CargoTarget::new(bound.cache()));
            let resuming = retry.is_some() || child_origin.is_some() || !evidence.is_empty();
            let id = match workspace_id.as_deref() {
                Some(id) => id.to_owned(),
                None if resuming => String::new(),
                None if recorded.is_some() => self.append_intent(journal, lane)?,
                None => {
                    self.append_round_intent(journal, lane, None, policy.as_ref(), None, managed)?
                }
            };
            let workspace = json!({ "id": id, "tree": self.tree });
            if resuming {
                if let Some(target) = &cargo {
                    if !bound
                        .storage_base()
                        .and_then(|base| target.resume(base, &workspace))
                        .unwrap_or(false)
                    {
                        return Ok((CheckOutcome::Unknown(
                            "the managed Cargo target of the completed commands was replaced or is unsafe".into(),
                        ), None));
                    }
                }
                bound.activate_persistent_cache(&workspace)?;
            }
            let budget = check_cpu_budget(paths)?;
            if let Some(target) = &cargo {
                target.bind(&mut bound_env)?;
            }
            if !resuming {
                RoundTemp::reconcile(&checkout, journal, self.step, self.attempt);
                RoundTemp::sweep(&checkout);
                bound.checkout_persistent_admitted(
                    cache,
                    cargo.as_ref(),
                    CheckoutRound::New,
                    |staging| self.export_pinned(staging, &id, export),
                )?;
            }
            bound.create_env_cache(&bound_env)?;
            let environment = CommandEnvironment {
                repo: self.environment.repo,
                extra: Some(&bound_env),
            };
            if let Some((_, origin_rows)) = &origin {
                let temp = RoundTemp::for_attempt(&checkout, journal, self.step, self.attempt)?;
                let outcome = (|| -> Result<Option<String>> {
                    loop {
                        let (recovered, pending) =
                            match self.retry_recover(journal, &groups, selected, origin_rows) {
                                Ok(value) => value,
                                Err(reason) => return Ok(Some(reason)),
                            };
                        evidence = recovered;
                        if !pending {
                            break;
                        }
                        self.run_pending(
                            &mut slot,
                            journal,
                            &checkout,
                            bound.check_root(),
                            &environment,
                            budget,
                            &groups,
                            selected,
                            &mut evidence,
                            true,
                            Some(&temp),
                        )?;
                    }
                    Ok(None)
                })();
                temp.finish(journal, self.step, self.attempt);
                if let Some(reason) = outcome? {
                    return Ok((CheckOutcome::Unknown(reason), None));
                }
            } else {
                self.run_pending(
                    &mut slot,
                    journal,
                    &checkout,
                    bound.check_root(),
                    &environment,
                    budget,
                    &groups,
                    selected,
                    &mut evidence,
                    false,
                    None,
                )?;
            }
            let durable = (if let Some((_, origin_rows)) = &origin {
                self.retry_recover(journal, &groups, selected, origin_rows)
                    .map(|(rows, _)| rows)
            } else {
                self.recover_inner(journal, &groups, selected)
            })
            .is_ok_and(|recovered| {
                recovered == evidence && next_combined(&groups, &recovered).is_none()
            });
            if durable {
                if let Err(error) = bound.settle_round(&workspace, cargo.as_ref()) {
                    let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": lane, "error": error.to_string() });
                    let _ = journal.write_value("check-workspace-usage-note.json", &note);
                }
            }
            if let Err(error) = slot.record_settled_use(&bound, None) {
                let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": lane, "error": error.to_string() });
                let _ = journal.write_value("check-workspace-usage-note.json", &note);
            }
        }
        RoundTemp::reconcile(&checkout, journal, self.step, self.attempt);
        if retry.is_none() {
            slot.annotate_damage(&mut evidence);
        }
        accounting::round(journal, self.step, self.attempt, &evidence)?;
        if pending || retry.is_some() || policy.is_some() {
            slot.release_and_sweep_selected(
                journal,
                paths,
                selection.map(|(dirs, nested, _, _)| (dirs, nested)),
            );
        }
        Ok((CheckOutcome::Finished { checkout, evidence }, Some(places)))
    }
}
