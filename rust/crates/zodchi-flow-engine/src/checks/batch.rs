mod resume;
mod timeout_retry;

use super::*;

pub const PRE_REVIEW_SOURCE: &str = "project.levels.preReview";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimedCheck {
    pub id: String,
    pub cmd: String,
    pub timeout_sec: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeoutRetry {
    pub origin_attempt: u32,
    pub origin_done_seq: u64,
    pub question_seq: u64,
    pub answer_seq: u64,
}

impl CheckBatch<'_> {
    pub fn run(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        self.run_prepared(
            slot,
            journal,
            paths,
            cache,
            AdditionalChecks::default(),
            export,
        )
    }

    pub fn run_with_pre_review(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        selected: &[TimedCheck],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        self.run_inner(
            slot,
            journal,
            paths,
            cache,
            AdditionalChecks::default(),
            selected,
            export,
        )
    }

    pub(crate) fn run_prepared(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        additional: AdditionalChecks<'_>,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        self.run_inner(slot, journal, paths, cache, additional, &[], export)
    }

    #[allow(clippy::too_many_arguments)]
    fn run_inner(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        additional: AdditionalChecks<'_>,
        selected: &[TimedCheck],
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        let fast_commands: Vec<String> = selected.iter().map(|c| c.cmd.clone()).collect();
        let groups = self.command_groups(additional, &fast_commands);
        slot.set_repository(paths)?;
        let step = self.step;
        let attempt = self.attempt;
        let tree = self.tree;
        let mut checkout = paths.parent.join("checkout");
        let intent = journal.last("intent", step, attempt);
        if intent.is_some_and(|event| event["tree"] != tree) {
            RoundTemp::reconcile(&checkout, journal, step, attempt);
            return Ok(CheckOutcome::Unknown(
                "the candidate tree changed after this check attempt began".into(),
            ));
        }
        let recovered = if selected.is_empty() {
            self.recover(journal, &groups)
        } else {
            self.recover_inner(journal, &groups, selected)
        };
        let mut evidence = match recovered {
            Ok(evidence) => evidence,
            Err(why) => {
                RoundTemp::reconcile(&checkout, journal, step, attempt);
                return Ok(CheckOutcome::Unknown(why));
            }
        };
        if next_combined(&groups, &evidence).is_some() {
            if evidence.is_empty() {
                let workspace = match intent.and_then(|event| event["workspaceId"].as_str()) {
                    Some(id) => id.to_string(),
                    None => self.append_intent(journal, 1)?,
                };
                RoundTemp::reconcile(&checkout, journal, step, attempt);
                RoundTemp::sweep(&checkout);
                checkout = paths.checkout(cache, |staging| {
                    self.export_pinned(staging, &workspace, export)
                })?;
            } else {
                let workspace = intent
                    .and_then(|event| event["workspaceId"].as_str())
                    .unwrap_or("");
                if !paths.resume_checkout(workspace, tree)? {
                    RoundTemp::reconcile(&checkout, journal, step, attempt);
                    return Ok(CheckOutcome::Unknown("the checkout of the completed commands was replaced or no longer matches the candidate; pending commands may need its files".into()));
                }
            }
            if let Some(env) = self.environment.extra {
                paths.create_env_cache(env)?;
            }
            self.run_pending(
                slot,
                journal,
                &checkout,
                paths.check_root(),
                &self.environment,
                None,
                &groups,
                selected,
                &mut evidence,
                false,
                None,
            )?;
        }
        RoundTemp::reconcile(&checkout, journal, step, attempt);
        slot.annotate_damage(&mut evidence);
        accounting::round(journal, step, attempt, &evidence)?;
        slot.release_and_sweep(journal, paths);
        Ok(CheckOutcome::Finished { checkout, evidence })
    }

    fn command_groups<'a>(
        &'a self,
        additional: AdditionalChecks<'a>,
        selected_commands: &'a [String],
    ) -> Vec<CommandGroup<'a>> {
        let mut groups = vec![
            ("setup", additional.setup, true),
            (self.checks.0, self.checks.1, false),
        ];
        if !selected_commands.is_empty() {
            groups.push((PRE_REVIEW_SOURCE, selected_commands, false));
        }
        groups.push((self.verify.0, self.verify.1, false));
        groups.push(("project.full", additional.full, false));
        groups
    }

    fn append_intent(&self, journal: &mut Journal, lane: usize) -> Result<String> {
        self.append_round_intent(journal, lane, None, None, None, false)
    }

    fn append_round_intent(
        &self,
        journal: &mut Journal,
        lane: usize,
        workspace_id: Option<&str>,
        check_policy: Option<&Value>,
        retry: Option<TimeoutRetry>,
        managed: bool,
    ) -> Result<String> {
        let id =
            workspace_id.map_or_else(|| format!("{:032x}", rand::random::<u128>()), str::to_owned);
        let mut event = json!({ "kind": "intent", "step": self.step, "round": self.round, "attempt": self.attempt,
            "effect": "run checks", "digest": sha256_hex(self.tree), "tree": self.tree, "head": self.head,
            "workspaceId": id });
        if lane > 1 {
            event["workspaceSlot"] = json!(lane);
        }
        if let Some(policy) = check_policy {
            event["checkPolicy"] = policy.clone();
            event["policyDigest"] = json!(sha256_hex(policy.to_string()));
            event["logs"] = json!(self.logs.display().to_string());
        }
        if let Some(retry) = retry {
            event["timeoutRetry"] = json!({ "originAttempt": retry.origin_attempt, "originDoneSeq": retry.origin_done_seq,
                "questionSeq": retry.question_seq, "answerSeq": retry.answer_seq });
        }
        if managed {
            event["cargoTargetPolicy"] = json!(super::workspace::cargo::MANAGED_CARGO_POLICY);
        }
        journal.append(event)?;
        Ok(id)
    }

    fn export_pinned(
        &self,
        staging: &Path,
        workspace_id: &str,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<()> {
        export(staging)?;
        if Git::new(staging).rev("HEAD^{tree}")? != self.tree {
            return fail("The verification checkout does not match the pinned candidate tree.");
        }
        write_json_atomic(
            &staging.join(CHECK_WORKSPACE),
            &json!({ "id": workspace_id, "tree": self.tree }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn run_pending(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        checkout: &Path,
        check_root: &Path,
        environment: &CommandEnvironment<'_>,
        budget: Option<CheckCpuBudget>,
        groups: &[CommandGroup<'_>],
        selected: &[TimedCheck],
        evidence: &mut Vec<Value>,
        single: bool,
        shared_temp: Option<&RoundTemp>,
    ) -> Result<()> {
        let step = self.step;
        let attempt = self.attempt;
        let tree = self.tree;
        let bash = find_bash();
        let _ = fs::create_dir_all(self.logs);
        let descendant_dir = slot.descendant_dir(check_root)?.to_path_buf();
        let owned_temp = if shared_temp.is_none() {
            Some(RoundTemp::for_attempt(checkout, journal, step, attempt)?)
        } else {
            None
        };
        let temp = shared_temp.or(owned_temp.as_ref()).expect("round temp");
        let mut extra = environment.extra.cloned().unwrap_or_default();
        temp.bind(&mut extra);
        let environment = CommandEnvironment {
            repo: environment.repo,
            extra: Some(&extra),
        };
        let outcome = (|| -> Result<()> {
            while let Some((source, cmd, number)) = next_combined(groups, evidence) {
                let log = command_log(self.logs, source, number);
                let mut event = json!({ "step": step, "attempt": attempt, "tree": tree, "commandIndex": evidence.len() + 1 });
                accounting::reset();
                let (pid, mut result) = run_one_for_batch(
                    &bash,
                    cmd,
                    source,
                    checkout,
                    &log,
                    if source == PRE_REVIEW_SOURCE {
                        Duration::from_secs(selected[number - 1].timeout_sec)
                    } else {
                        self.limit
                    },
                    &environment,
                    Some(&descendant_dir),
                    budget,
                    |pid, job| slot.record_start(journal, event.clone(), pid, job),
                )?;
                if source == PRE_REVIEW_SOURCE {
                    result["checkId"] = json!(selected[number - 1].id);
                    result["timeoutSec"] = json!(selected[number - 1].timeout_sec);
                }
                if evidence.is_empty() {
                    slot.annotate_damage(std::slice::from_mut(&mut result));
                }
                event["pid"] = json!(pid);
                event["result"] = result.clone();
                slot.record_end(journal, event)?;
                crate::boundary::cut(&format!("{step} {source} #{number}"));
                accounting::command(
                    journal,
                    step,
                    attempt,
                    evidence.len() + 1,
                    accounting::take(),
                )?;
                evidence.push(result);
                if single {
                    break;
                }
            }
            Ok(())
        })();
        if let Some(temp) = owned_temp {
            temp.finish(journal, step, attempt);
        }
        outcome
    }

    /// A start without a result is ambiguous even after reaping. Only replay a complete prefix of receipts.
    pub(super) fn recover(
        &self,
        journal: &Journal,
        groups: &[CommandGroup<'_>],
    ) -> std::result::Result<Vec<Value>, String> {
        self.recover_inner(journal, groups, &[])
    }

    fn recover_inner(
        &self,
        journal: &Journal,
        groups: &[CommandGroup<'_>],
        selected: &[TimedCheck],
    ) -> std::result::Result<Vec<Value>, String> {
        let mut evidence = Vec::new();
        let mut started = None;
        let unknown = |index| {
            format!("check command {index} has no matching result for this candidate; inspect the logs before rerunning")
        };
        let snapshot;
        let events = if journal.events().is_empty() {
            snapshot = journal.snapshot().map_err(|error| error.to_string())?;
            &snapshot
        } else {
            journal.events()
        };
        for event in events.iter().filter(|event| {
            event["step"] == self.step
                && event["attempt"] == self.attempt
                && matches!(
                    event["kind"].as_str(),
                    Some("check started" | "check ended")
                )
        }) {
            let index = evidence.len() + 1;
            let Some((source, cmd, number)) = next_combined(groups, &evidence) else {
                return Err(unknown(index));
            };
            if event["tree"] != self.tree || event["commandIndex"] != index {
                return Err(unknown(index));
            }
            let pid = event["pid"].as_u64();
            if event["kind"] == "check started" {
                if started.is_some() || pid.is_none() {
                    return Err(unknown(index));
                }
                started = pid;
            } else {
                let result = &event["result"];
                let log = command_log(self.logs, source, number);
                if pid != started
                    || result["command"] != cmd
                    || result["source"] != source
                    || result["log"] != log.display().to_string()
                    || result.get("exitCode").is_none()
                    || (source == PRE_REVIEW_SOURCE
                        && (result["checkId"] != selected[number - 1].id
                            || result["timeoutSec"] != selected[number - 1].timeout_sec))
                {
                    return Err(unknown(index));
                }
                evidence.push(result.clone());
                started = None;
            }
        }
        if started.is_some() {
            return Err(unknown(evidence.len() + 1));
        }
        Ok(evidence)
    }
}

/// Each group needs successful results from the previous groups. Setup also stops on its first failure.
pub(super) fn next_command<'a>(
    groups: &[CommandGroup<'a>],
    mut evidence: &[Value],
) -> Option<(&'a str, &'a str, usize)> {
    for &(source, commands, stop_on_failure) in groups {
        let index = evidence.len();
        if let Some(command) = commands.get(index) {
            return (!stop_on_failure || passed(evidence)).then_some((
                source,
                command.as_str(),
                index + 1,
            ));
        }
        if !passed(&evidence[..commands.len()]) {
            return None;
        }
        evidence = &evidence[commands.len()..];
    }
    None
}

fn next_combined<'a>(
    groups: &[CommandGroup<'a>],
    mut evidence: &[Value],
) -> Option<(&'a str, &'a str, usize)> {
    if !groups.iter().any(|g| g.0 == PRE_REVIEW_SOURCE) {
        return next_command(groups, evidence);
    }
    let mut gate_passed = true;
    for (group_index, &(source, commands, stop_on_failure)) in groups.iter().enumerate() {
        if source == PRE_REVIEW_SOURCE {
            if let Some(command) = commands.get(evidence.len()) {
                return Some((source, command, evidence.len() + 1));
            }
            gate_passed &= passed(&evidence[..commands.len()]);
            evidence = &evidence[commands.len()..];
            if !gate_passed {
                return None;
            }
            continue;
        }
        if let Some(command) = commands.get(evidence.len()) {
            return (!stop_on_failure || passed(evidence)).then_some((
                source,
                command,
                evidence.len() + 1,
            ));
        }
        let ok = passed(&evidence[..commands.len()]);
        evidence = &evidence[commands.len()..];
        if group_index == 1 {
            gate_passed &= ok;
        } else if !ok {
            return None;
        }
    }
    None
}

#[cfg(test)]
#[path = "batch/admitted_caller_tests.rs"]
mod admitted_caller_tests;

#[cfg(test)]
mod temp_batch_tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(temp_dir("test", "check-slot").unwrap())
        }
        fn journal(&self, id: &str) -> Journal {
            Journal::create(&self.0, id, &json!({})).unwrap()
        }
        fn acquire(&self, journal: &mut Journal, step: &str) -> CheckSlot {
            let files = open_slot_in(&self.0.join("locks")).unwrap();
            CheckSlot::acquire_open(&self.0, journal, step, 1, vec![files]).unwrap()
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = clear_export(&self.0);
        }
    }
    #[test]
    fn check_environment_owns_windows_workers_and_reserves_the_name() {
        const NAME: &str = "ZODCHI_FLOW_WINDOWS_HOST_OWNS_WORKERS";
        let mut command = Command::new("unused");
        // Model a caller without the variable without mutating the shared process environment.
        command.env_remove(NAME);
        check_environment(&mut command, None);
        let value = command
            .get_envs()
            .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case(NAME))
            .and_then(|(_, value)| value);
        if cfg!(windows) {
            assert_eq!(value, Some(std::ffi::OsStr::new("1")));
        } else {
            assert_eq!(value, None);
        }

        let fixture = Fixture::new();
        let checkout = fixture.0.join("checkout");
        let mut temp_journal = fixture.journal("environment-temp");
        let temp = RoundTemp::for_attempt(&checkout, &mut temp_journal, "environment", 1).unwrap();
        let mut extra = BTreeMap::new();
        temp.bind(&mut extra);
        for name in ["TMP", "TEMP", "TMPDIR"] {
            assert!(Path::new(&extra[name]).starts_with(RoundTemp::temp_root(&checkout)));
        }
        temp.finish(&mut temp_journal, "environment", 1);
        let repo = fixture.0.join("repo");
        fs::create_dir_all(repo.join(".zodchi")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        let policy = repo.join(".zodchi/verify.json");
        fs::write(&policy, r#"{"checks":["exit 0"]}"#).unwrap();
        git.run(&["add", "--force", "--", ".zodchi/verify.json"])
            .unwrap();
        let commit = || {
            git.run(&[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "--quiet",
                "-m",
                "fixture",
            ])
            .unwrap();
        };
        commit();
        let expected = format!(
            ".zodchi/verify.json.env contains an invalid, reserved or duplicate name {NAME:?}."
        );
        let overrides = json!({ "env": { (NAME): "1" } });
        let error = crate::verify::prepare(
            "HEAD",
            Some(&repo),
            &overrides,
            crate::verify::Selection::All,
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), expected);

        fs::write(
            &policy,
            json!({ "checks": ["exit 0"], "env": { (NAME): "1" } }).to_string(),
        )
        .unwrap();
        git.run(&["add", "--force", "--", ".zodchi/verify.json"])
            .unwrap();
        commit();
        let error = crate::verify::prepare(
            "HEAD",
            Some(&repo),
            &json!({}),
            crate::verify::Selection::All,
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), expected);
    }

    #[test]
    fn batch_temp_is_shared_recorded_and_removed() {
        let fixture = Fixture::new();
        let repo = fixture.0.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--template="]).unwrap();
        fs::write(repo.join("input"), "fixture").unwrap();
        git.run(&["add", "-A"]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ])
        .unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let paths = ProjectPaths::new(&fixture.0, &git).unwrap();
        let mut journal = fixture.journal("temp-batch");
        let mut slot = fixture.acquire(&mut journal, "verify");
        let logs = journal.file("logs");
        let marker = format!("zodchi-round-test-{:016x}", rand::random::<u64>());
        let system_marker = std::env::temp_dir().join(&marker);
        let commands = [format!(
            "printf x > \"$TEMP/{marker}\"; printf '%s' \"$TEMP\""
        )];
        let verify = [
            "test \"$TMP\" = \"$TEMP\" && test \"$TMPDIR\" = \"$TEMP\" && printf '%s' \"$TEMP\""
                .to_owned(),
        ];
        let batch = CheckBatch {
            step: "verify",
            round: 1,
            attempt: 1,
            tree: &tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs(15),
            environment: CommandEnvironment::default(),
            checks: ("checks", &commands),
            verify: ("verify", &verify),
        };
        let outcome = batch
            .run(&mut slot, &mut journal, &paths, &[], |staging| {
                git.checkout_for_checks(&tree, staging)
            })
            .unwrap();
        let CheckOutcome::Finished { checkout, evidence } = outcome else {
            panic!("batch did not finish")
        };
        assert!(passed(&evidence));
        let first = fs::read_to_string(evidence[0]["log"].as_str().unwrap()).unwrap();
        let second = fs::read_to_string(evidence[1]["log"].as_str().unwrap()).unwrap();
        assert_eq!(first, second);
        let temp = PathBuf::from(first);
        assert_eq!(
            temp.parent(),
            Some(RoundTemp::temp_root(&checkout).as_path())
        );
        assert!(!temp.exists());
        assert!(!system_marker.exists());
        let receipt = journal.last("cleanup", "verify", 1).unwrap();
        assert_eq!(receipt["tempLeftovers"]["count"], 1);
        assert_eq!(receipt["tempLeftovers"]["bytes"], 1);
        journal.append(json!({ "kind": "done", "step": "verify", "attempt": 1, "result": { "evidence": evidence } })).unwrap();
        assert_eq!(
            journal::latest_temp_leftovers(journal.events()).unwrap()["count"],
            1
        );
    }
}
