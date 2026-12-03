use super::*;
use crate::verify::Plan;
use std::ffi::OsStr;

use super::super::slot_workspaces::{usable_slug, workspace_dirs_for};
use super::super::workspace::cargo::{CargoTarget, MANAGED_CARGO_POLICY};
use super::super::workspace::ensure_ordinary_dirs;
use std::time::SystemTime;

type AdmissionSelection<'a> = (&'a [PathBuf], bool, Option<&'a OsStr>, Option<bool>);

pub struct CandidateCheckLane {
    slot: CheckSlot,
    bound: ProjectPaths,
    prefix_workspace_id: Option<String>,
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
        let slot = match CheckSlot::acquire_production_for(
            home,
            journal,
            self.step,
            self.attempt,
            paths,
            request,
        ) {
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
        Ok(Ok(CandidateCheckLane {
            slot,
            bound: ProjectPaths {
                parent: paths.parent.clone(),
                cache: paths.cache.clone(),
                repository: paths.repository.clone(),
            },
            prefix_workspace_id: None,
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
        let checkout = bound.checkout(&plan.project().cache, |staging| {
            self.export_pinned(staging, &id, export)
        })?;
        // A prefix is not a reusable cache source until its output is accepted.
        write_json_atomic(&checkout.join(".git/zodchi-check-cache.json"), &json!([]))?;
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
        let id = lane.prefix_workspace_id.as_deref().ok_or_else(|| {
            GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
        })?;
        if !bound.resume_checkout(id, self.tree)? {
            return fail("project.formatter outcome unknown or evidence inconsistent");
        }
        if journal.events().iter().any(|row| {
            row["step"] == child_step
                && matches!(row["kind"].as_str(), Some("check started" | "check ended"))
        }) {
            return fail("project.formatter outcome unknown or evidence inconsistent");
        }
        let env = bound.bind_check_environment(plan)?;
        bound.create_env_cache(&env)?;
        let environment = CommandEnvironment {
            repo: self.environment.repo,
            extra: Some(&env),
        };
        fs::create_dir_all(self.logs)?;
        let log = command_log(self.logs, "project.formatter", 1);
        let checkout = bound.checkout_parent().join("checkout");
        let descendant = lane.slot.descendant_dir(bound.check_root())?.to_path_buf();
        let mut event = json!({ "step": child_step, "round": self.round, "attempt": self.attempt, "tree": self.tree, "commandIndex": 1 });
        let (exit, timed_out) = super::super::runner::run_one(
            &find_bash(),
            &formatter.cmd,
            &checkout,
            &log,
            Duration::from_secs(formatter.timeout_sec),
            &environment,
            Some(&descendant),
            |pid, job| lane.slot.record_start(journal, event.clone(), pid, job),
        )?;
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
            Err(reason) => return Ok((CheckOutcome::Unknown(reason), None)),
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
            let id = match recorded.and_then(|row| row["workspaceId"].as_str()) {
                Some(id) => id.to_owned(),
                None => match &policy {
                    Some(policy) => self.append_cached_candidate_intent(
                        journal,
                        lane.slot.workspace_lane(),
                        policy,
                        None,
                        false,
                    )?,
                    None => self.append_intent(journal, lane.slot.workspace_lane())?,
                },
            };
            if !evidence.is_empty() {
                if !bound.resume_checkout(&id, self.tree)? {
                    return Ok((CheckOutcome::Unknown("the checkout of the completed commands was replaced or no longer matches the candidate; pending commands may need its files".into()), None));
                }
            } else if lane.prefix_workspace_id.is_some() {
                rebind_export(&checkout)?;
                if Git::new(&checkout).rev("HEAD^{tree}")? != self.tree {
                    return fail(
                        "The verification checkout does not match the pinned candidate tree.",
                    );
                }
                let git = Git::new(&checkout);
                let receipt_path = checkout.join(".git/zodchi-check-cache.json");
                if read_stored(&receipt_path) != Some(json!([])) {
                    return fail("project.formatter outcome unknown or evidence inconsistent");
                }
                let mut eligible = Vec::new();
                for entry in &plan.project().cache {
                    let cache = checkout.join(entry);
                    let vacant = super::super::workspace::directory_path(&checkout, &cache, true)?;
                    let present = if vacant {
                        false
                    } else {
                        super::super::workspace::directory_path(&checkout, &cache, false)?
                    };
                    if !vacant && !present {
                        return fail("project.formatter outcome unknown or evidence inconsistent");
                    }
                    let tracked = git.run(&["ls-files", "-z", "--", entry])?;
                    if tracked.is_empty() && super::super::checkout::ignored_cache(&git, entry)? {
                        eligible.push(entry.clone());
                    } else if present {
                        super::super::workspace::clear_export(&cache)?;
                    }
                }
                write_json_atomic(&receipt_path, &json!(eligible))?;
                write_json_atomic(
                    &checkout.join(CHECK_WORKSPACE),
                    &json!({ "id": id, "tree": self.tree }),
                )?;
            } else {
                bound.checkout(&plan.project().cache, |staging| {
                    self.export_pinned(staging, &id, export)
                })?;
            }
            let env = bound.bind_check_environment(plan)?;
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
            )?;
            if let Err(error) = lane.slot.record_settled_use(&bound, None) {
                let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": lane.slot.workspace_lane(), "error": error.to_string() });
                let _ = journal.write_value("check-workspace-usage-note.json", &note);
            }
        }
        lane.slot.annotate_damage(&mut evidence);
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
    fn append_cached_candidate_intent(
        &self,
        journal: &mut Journal,
        lane: usize,
        policy: &Value,
        borrowed: Option<(&str, TimeoutRetry)>,
        managed: bool,
    ) -> Result<String> {
        if !managed {
            return self.append_candidate_intent(journal, lane, policy, borrowed);
        }
        let id = borrowed.map_or_else(
            || format!("{:032x}", rand::random::<u128>()),
            |(id, _)| id.to_string(),
        );
        let mut event = json!({ "kind": "intent", "step": self.step, "round": self.round, "attempt": self.attempt,
            "effect": "run checks", "digest": sha256_hex(self.tree), "tree": self.tree, "head": self.head,
            "workspaceId": id, "checkPolicy": policy, "policyDigest": sha256_hex(policy.to_string()),
            "logs": self.logs.display().to_string(), "cargoTargetPolicy": MANAGED_CARGO_POLICY });
        if let Some((_, retry)) = borrowed {
            event["timeoutRetry"] = json!({ "originAttempt": retry.origin_attempt, "originDoneSeq": retry.origin_done_seq,
                "questionSeq": retry.question_seq, "answerSeq": retry.answer_seq });
        }
        if lane > 1 {
            event["workspaceSlot"] = json!(lane);
        }
        journal.append(event)?;
        Ok(id)
    }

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
        let request = plan.requires_legacy_check_paths().then_some(1);
        let mut slot = CheckSlot::acquire_production_for(
            home,
            journal,
            self.step,
            self.attempt,
            paths,
            request,
        )?;
        reap_unended(journal)?;
        if !matches!(
            recorded_attempt(journal, self.step, self.attempt, self.tree),
            RecordedAttempt::Absent
        ) || previously_recorded
        {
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
        if !bound_env.keys().any(|name| {
            name == "CARGO_TARGET_DIR"
                || (cfg!(windows) && name.eq_ignore_ascii_case("CARGO_TARGET_DIR"))
        }) {
            bound_env.insert(
                "CARGO_TARGET_DIR".into(),
                bound.cache().join("cargo-target").display().to_string(),
            );
        }
        bound.create_env_cache(&bound_env)?;
        let id = self.append_intent(journal, workspace_lane)?;
        let checkout = bound.checkout(&[], |staging| {
            export(staging)?;
            write_json_atomic(
                &staging.join(CHECK_WORKSPACE),
                &json!({ "id": id, "tree": self.tree }),
            )
        })?;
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
        super::super::workspace::clear_export(&checkout)
            .map_err(|_| GatewayError("tests-first: preparation outcome unknown".into()))?;
        if !fs::symlink_metadata(&checkout).is_err_and(|error| error.kind() == ErrorKind::NotFound)
        {
            return fail("tests-first: preparation outcome unknown");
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
        let acquired = match selection {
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
            Err(reason) => return Ok((CheckOutcome::Unknown(reason), None)),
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
                    self.append_cached_candidate_intent(
                        journal,
                        lane,
                        policy.as_ref().expect("candidate policy"),
                        Some((workspace_id.as_deref().unwrap_or(""), retry)),
                        origin_managed,
                    )?;
                }
            } else if let Some(policy) = &policy {
                if journal.last("intent", self.step, self.attempt).is_none()
                    && groups.iter().all(|(_, commands, _)| commands.is_empty())
                {
                    self.append_candidate_intent(journal, lane, policy, None)?;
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
                    self.append_cached_candidate_intent(
                        journal,
                        lane,
                        policy.as_ref().expect("candidate policy"),
                        Some((id, retry)),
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
            let explicit = bound_env.keys().any(|name| {
                name == "CARGO_TARGET_DIR"
                    || (cfg!(windows) && name.eq_ignore_ascii_case("CARGO_TARGET_DIR"))
            });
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
            if !evidence.is_empty() {
                let workspace =
                    json!({ "id": workspace_id.as_deref().unwrap_or(""), "tree": self.tree });
                if let Some(target) = &cargo {
                    if !bound
                        .storage_base()
                        .and_then(|base| target.usable_for_prefix(base, &workspace))
                        .unwrap_or(false)
                    {
                        return Ok((
                            CheckOutcome::Unknown(
                                "the managed Cargo target of the completed commands was replaced or is unsafe".into(),
                            ),
                            None,
                        ));
                    }
                }
            }
            let budget = check_cpu_budget(paths)?;
            if let Some(target) = &cargo {
                let target_path = target.path().to_str().ok_or_else(|| {
                    GatewayError("The managed Cargo target path is not valid UTF-8.".into())
                })?;
                bound_env.insert("CARGO_TARGET_DIR".into(), target_path.to_owned());
            }
            let workspace;
            let mut prior_fence = None;
            let reuse = if retry.is_some() || child_origin.is_some() {
                let id = workspace_id.as_deref().unwrap_or("");
                workspace = json!({ "id": id, "tree": self.tree });
                if let Some(target) = &cargo {
                    prior_fence = target.warm_fence(bound.storage_base()?, &workspace)?;
                }
                cargo.is_some()
            } else if evidence.is_empty() {
                let id = match workspace_id.as_deref() {
                    Some(id) => id.to_string(),
                    None if recorded.is_some() => self.append_intent(journal, lane)?,
                    None if policy.is_some() => self.append_cached_candidate_intent(
                        journal,
                        lane,
                        policy.as_ref().expect("candidate policy"),
                        None,
                        managed,
                    )?,
                    None => self.append_intent_with_cargo(
                        journal,
                        lane,
                        managed.then_some(MANAGED_CARGO_POLICY),
                    )?,
                };
                workspace = json!({ "id": id, "tree": self.tree });
                let (_, warm) =
                    bound.checkout_persistent_admitted(cache, cargo.as_ref(), |staging| {
                        self.export_pinned(staging, &id, export)
                    })?;
                warm
            } else {
                let id = workspace_id.as_deref().unwrap_or("");
                workspace = json!({ "id": id, "tree": self.tree });
                if let Some(target) = &cargo {
                    prior_fence = target.warm_fence(bound.storage_base()?, &workspace)?;
                }
                cargo.is_some()
            };
            let environment = CommandEnvironment {
                repo: self.environment.repo,
                extra: Some(&bound_env),
            };
            if let Some(target) = &cargo {
                ensure_ordinary_dirs(
                    bound.storage_base()?,
                    target.path().parent().expect("target parent"),
                )?;
            }
            bound.create_env_cache(&bound_env)?;
            if let Some(target) = &cargo {
                target.activate(bound.storage_base()?, &workspace, reuse)?;
            }
            bound.activate_persistent_cache(&workspace)?;
            let started_at = SystemTime::now();
            if let Some((_, origin_rows)) = &origin {
                loop {
                    let (recovered, pending) =
                        match self.retry_recover(journal, &groups, selected, origin_rows) {
                            Ok(value) => value,
                            Err(reason) => return Ok((CheckOutcome::Unknown(reason), None)),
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
                    )?;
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
                )?;
            }
            let finished_at = SystemTime::now();
            let durable = (if let Some((_, origin_rows)) = &origin {
                self.retry_recover(journal, &groups, selected, origin_rows)
                    .map(|(rows, _)| rows)
            } else {
                self.recover_inner(journal, &groups, selected)
            })
            .is_ok_and(|recovered| {
                recovered == evidence
                    && next_combined(&groups, &recovered).is_none()
                    && passed(&recovered)
            });
            if durable {
                let maintenance = (|| -> Result<()> {
                    if let Some(target) = &cargo {
                        let receipt = checkout.join(".git/zodchi-check-cache.json");
                        if !read_stored(&receipt).is_some_and(|value| value["version"] == 1) {
                            return fail("The check cache receipt is missing or obsolete.");
                        }
                        target.settle(
                            bound.storage_base()?,
                            &workspace,
                            started_at
                                .max(finished_at)
                                .max(prior_fence.unwrap_or(SystemTime::UNIX_EPOCH)),
                        )?;
                        bound.settle_persistent_cache(&workspace)?;
                    } else {
                        bound.settle_persistent_cache(&workspace)?;
                    }
                    Ok(())
                })();
                if let Err(error) = maintenance {
                    let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": lane, "error": error.to_string() });
                    let _ = journal.write_value("check-workspace-usage-note.json", &note);
                }
            }
            if let Err(error) = slot.record_settled_use(&bound, None) {
                let note = json!({ "step": self.step, "attempt": self.attempt, "workspaceLane": lane, "error": error.to_string() });
                let _ = journal.write_value("check-workspace-usage-note.json", &note);
            }
        }
        if retry.is_none() {
            slot.annotate_damage(&mut evidence);
        }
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
