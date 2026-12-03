use super::*;
use crate::verify::Plan;
use std::ffi::OsStr;

use super::super::slot_workspaces::{usable_slug, workspace_dirs_for};
use super::super::workspace::cargo::{CargoTarget, MANAGED_CARGO_POLICY};
use super::super::workspace::ensure_ordinary_dirs;
use std::time::SystemTime;

type AdmissionSelection<'a> = (&'a [PathBuf], bool, Option<&'a OsStr>, Option<bool>);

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
            home, journal, paths, cache, plan, additional, selected, None, export,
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
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
        let legacy_required = plan.is_some_and(Plan::requires_legacy_check_paths)
            || (plan.is_none() && self.environment.extra.is_some());
        let (request, workspace_id, invalid, recorded_dedicated) =
            match recorded_attempt(journal, self.step, self.attempt, self.tree) {
                RecordedAttempt::Absent => (legacy_required.then_some(1), None, None, false),
                RecordedAttempt::Located { lane, workspace_id } => {
                    (Some(lane), workspace_id.map(str::to_string), None, lane > 1)
                }
                RecordedAttempt::Invalid(reason) => (Some(1), None, Some(reason), false),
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
        let commands: Vec<String> = selected.iter().map(|check| check.cmd.clone()).collect();
        let groups = self.command_groups(
            AdditionalChecks {
                setup: additional.0,
                full: additional.1,
            },
            &commands,
        );
        let mut evidence = match self.recover_inner(journal, &groups, selected) {
            Ok(evidence) => evidence,
            Err(reason) => return Ok((CheckOutcome::Unknown(reason), None)),
        };
        let places = [
            bound.checkout_parent().to_path_buf(),
            bound.cache().to_path_buf(),
        ];
        let checkout = places[0].join("checkout");
        let pending = next_combined(&groups, &evidence).is_some();
        if pending {
            if lane > 1 && legacy_required {
                return Ok((
                    CheckOutcome::Unknown(
                        "the check policy requires legacy workspace paths".into(),
                    ),
                    None,
                ));
            }
            if !evidence.is_empty() {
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
            let reuse = if evidence.is_empty() {
                let id = match workspace_id.as_deref() {
                    Some(id) => id.to_string(),
                    None if recorded.is_some() => self.append_intent(journal, lane)?,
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
            )?;
            let finished_at = SystemTime::now();
            let durable = self
                .recover_inner(journal, &groups, selected)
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
        slot.annotate_damage(&mut evidence);
        if pending {
            slot.release_and_sweep_selected(
                journal,
                paths,
                selection.map(|(dirs, nested, _, _)| (dirs, nested)),
            );
        }
        Ok((CheckOutcome::Finished { checkout, evidence }, Some(places)))
    }
}
