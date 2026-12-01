use super::*;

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

    pub(crate) fn run_prepared(
        &self,
        slot: &mut CheckSlot,
        journal: &mut Journal,
        paths: &ProjectPaths,
        cache: &[String],
        additional: AdditionalChecks<'_>,
        export: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<CheckOutcome> {
        let groups = [
            ("setup", additional.setup, true),
            (self.checks.0, self.checks.1, false),
            (self.verify.0, self.verify.1, false),
            ("project.full", additional.full, false),
        ];
        slot.set_repository(paths)?;
        let step = self.step;
        let attempt = self.attempt;
        let tree = self.tree;
        let intent = journal.last("intent", step, attempt);
        if intent.is_some_and(|event| event["tree"] != tree) {
            return Ok(CheckOutcome::Unknown(
                "the candidate tree changed after this check attempt began".into(),
            ));
        }
        let mut evidence = match self.recover(journal, &groups) {
            Ok(evidence) => evidence,
            Err(why) => return Ok(CheckOutcome::Unknown(why)),
        };
        let mut checkout = paths.parent.join("checkout");
        if next_command(&groups, &evidence).is_some() {
            if evidence.is_empty() {
                let workspace = match intent.and_then(|event| event["workspaceId"].as_str()) {
                    Some(id) => id.to_string(),
                    None => {
                        let id = format!("{:032x}", rand::random::<u128>());
                        journal.append(json!({ "kind": "intent", "step": step, "round": self.round, "attempt": attempt,
                            "effect": "run checks", "digest": sha256_hex(tree), "tree": tree, "head": self.head, "workspaceId": id }))?;
                        id
                    }
                };
                checkout = paths.checkout(cache, |staging| {
                    export(staging)?;
                    if Git::new(staging).rev("HEAD^{tree}")? != tree {
                        return fail(
                            "The verification checkout does not match the pinned candidate tree.",
                        );
                    }
                    write_json_atomic(
                        &staging.join(CHECK_WORKSPACE),
                        &json!({ "id": workspace, "tree": tree }),
                    )
                })?;
            } else {
                let workspace = intent
                    .and_then(|event| event["workspaceId"].as_str())
                    .unwrap_or("");
                if !paths.resume_checkout(workspace, tree)? {
                    return Ok(CheckOutcome::Unknown("the checkout of the completed commands was replaced or no longer matches the candidate; pending commands may need its files".into()));
                }
            }
            if let Some(env) = self.environment.extra {
                paths.create_env_cache(env)?;
            }
            let bash = find_bash();
            let _ = fs::create_dir_all(self.logs);
            let descendant_dir = slot.descendant_dir(paths.check_root())?.to_path_buf();
            while let Some((source, cmd, number)) = next_command(&groups, &evidence) {
                let log = command_log(self.logs, source, number);
                let mut event = json!({ "step": step, "attempt": attempt, "tree": tree, "commandIndex": evidence.len() + 1 });
                let exit = run_one(
                    &bash,
                    cmd,
                    &checkout,
                    &log,
                    self.limit,
                    &self.environment,
                    Some(&descendant_dir),
                    |pid, job| slot.record_start(journal, event.clone(), pid, job),
                )?;
                let mut result = exit.evidence(cmd, source, &log);
                if evidence.is_empty() {
                    slot.annotate_damage(std::slice::from_mut(&mut result));
                }
                event["pid"] = json!(exit.pid);
                event["result"] = result.clone();
                slot.record_end(journal, event)?;
                crate::boundary::cut(&format!("{step} {source} #{number}"));
                evidence.push(result);
            }
        }
        slot.annotate_damage(&mut evidence);
        slot.release_and_sweep(journal, paths);
        Ok(CheckOutcome::Finished { checkout, evidence })
    }

    /// A start without a result is ambiguous even after reaping. Only replay a complete prefix of receipts.
    pub(super) fn recover(
        &self,
        journal: &Journal,
        groups: &[CommandGroup<'_>],
    ) -> std::result::Result<Vec<Value>, String> {
        let mut evidence = Vec::new();
        let mut started = None;
        let unknown = |index| {
            format!("check command {index} has no matching result for this candidate; inspect the logs before rerunning")
        };
        for event in journal.events().iter().filter(|event| {
            event["step"] == self.step
                && event["attempt"] == self.attempt
                && matches!(
                    event["kind"].as_str(),
                    Some("check started" | "check ended")
                )
        }) {
            let index = evidence.len() + 1;
            let Some((source, cmd, number)) = next_command(groups, &evidence) else {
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
