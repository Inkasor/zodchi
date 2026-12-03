mod draft_checks;

use super::review_repair_writer::{
    rr_verify_writer_snapshot, rr_writer_approved, rr_writer_receipt, RrWriterBinding,
    RrWriterReceipt,
};
use super::*;

// Include clean tracked files as well as dirty and claimed paths. A recreated
// workspace can have a different Git baseline even when its dirty list is empty.
pub(super) fn continuation_snapshot(root: &Path, allowed: &[String]) -> Result<Value> {
    let tracked = Git::new(root).run(&["ls-files", "-z"])?;
    let mut paths = allowed.to_vec();
    paths.extend(
        tracked
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(String::from),
    );
    agent::workspace_snapshot(root, &paths)
}

// A newly included path that still does not exist is not a filesystem change.
pub(super) fn continuation_snapshot_changes(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) -> Vec<String> {
    let missing = Value::String("missing".into());
    let mut changed: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|path| {
            before.get(*path).unwrap_or(&missing) != after.get(*path).unwrap_or(&missing)
        })
        .cloned()
        .collect();
    changed.sort();
    changed.dedup();
    changed
}

pub(super) fn writer_effort_label(actual: Option<&str>, selected: Option<&str>) -> String {
    match (actual, selected) {
        (Some(actual), _) => format!("actual {actual}"),
        (None, Some(selected)) => format!("{selected} (selected, not verified actual)"),
        (None, None) => "unavailable".into(),
    }
}

/// Accept only jobs belonging to prepared writer workspaces, after every job is terminal.
pub(super) fn accept_writer_jobs(
    cfg: &Config,
    journal: &Journal,
    events: &[Value],
    filter: Option<(&str, u32)>,
) -> Result<()> {
    let mut jobs: Vec<(Config, String)> = Vec::new();
    for prepared in events
        .iter()
        .filter(|event| event["kind"] == "writer prepared")
    {
        let Some(step) = prepared["step"].as_str() else {
            continue;
        };
        let Some(round) = prepared["round"].as_u64() else {
            continue;
        };
        if filter.is_some_and(|(wanted, n)| wanted != step || u64::from(n) != round) {
            continue;
        }
        let Some(root) = prepared["snapshot"]["workspace"].as_str() else {
            return fail("The writer workspace location is missing; acceptance cannot be settled.");
        };
        let mut local = cfg.clone();
        local.root = Some(PathBuf::from(root));
        local.jobs_dir = Some(Path::new(root).join(".agent-tmp/gateway"));
        for start in events.iter().filter(|event| {
            event["kind"] == "writer turn started"
                && event["writerStep"] == step
                && event["round"].as_u64() == Some(round)
        }) {
            for intent in events.iter().filter(|event| {
                event["kind"] == "intent"
                    && event["step"] == start["step"]
                    && event["attempt"] == start["attempt"]
                    && event["round"].as_u64() == Some(round)
                    && event["role"] == agent::ROLE
            }) {
                let key = intent["key"]
                    .as_str()
                    .ok_or_else(|| GatewayError("Writer intent has no job key.".into()))?;
                let dir = zodchi_core::job::job_dir(&local, key)?;
                let receipt = format!("writer-acceptance-{key}.json");
                if journal.file(&receipt).try_exists()? {
                    if journal
                        .read_value(&receipt)
                        .is_some_and(|value| value["jobKey"] == key && value["accepted"] == true)
                    {
                        continue;
                    }
                    return fail(format!("Writer acceptance record for {key} is invalid."));
                }
                // A rejected submission can leave an intent but no job to accept.
                // A recorded submission without a surviving job remains unknown.
                if !dir.join("job.json").exists()
                    && !dir.join("final.json").exists()
                    && !events
                        .iter()
                        .any(|event| event["kind"] == "submitted" && event["key"] == key)
                {
                    continue;
                }
                let job = zodchi_core::job::job(&local, key)?;
                if !zodchi_core::job::is_terminal(job["status"].as_str().unwrap_or("")) {
                    return fail(format!(
                        "Writer job {key} is still active; acceptance must wait."
                    ));
                }
                if !jobs.iter().any(|(_, existing)| existing == key) {
                    jobs.push((local.clone(), key.to_string()));
                }
            }
        }
    }
    for (local, key) in jobs {
        zodchi_core::job::accept(&local, &key)?;
        // A separate durable journal receipt does not change the run's state or the sequence
        // of a control command holding its own Journal instance while closing the claim.
        journal.write_value(
            &format!("writer-acceptance-{key}.json"),
            &json!({ "jobKey": key, "accepted": true }),
        )?;
    }
    Ok(())
}

impl Run {
    pub(super) fn pin_replacement_writers(&self) -> Result<()> {
        if !self.args.agent {
            return Ok(());
        }
        let replacements: HashSet<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "intent" && event["role"] == agent::ROLE)
            .filter_map(|event| {
                event["model"]
                    .as_str()
                    .filter(|model| *model != self.writer.model.as_str())
            })
            .collect();
        if replacements.is_empty() {
            return Ok(());
        }
        // A successor must keep its reviewer independent of everyone who could have edited its seed.
        // Preserve the pinned pair for replay and include the other authors in the existing provenance list.
        let mut run = self
            .journal
            .read_value("run.json")
            .ok_or_else(|| GatewayError("The run pin is missing.".into()))?;
        let mut authors = strings(&run["priorWriters"]);
        let mut replacements: Vec<_> = replacements.into_iter().collect();
        replacements.sort_unstable();
        for model in replacements {
            let name = format!("codex/{model}");
            if !authors.contains(&name) {
                authors.push(name);
            }
        }
        run["priorWriters"] = json!(authors);
        self.journal.write_value("run.json", &run)?;
        Ok(())
    }

    pub(super) fn writer_snapshot(&mut self, step: &str, round: u32) -> Step<Value> {
        self.writer_snapshot_with_baseline(step, round, None)
    }

    fn writer_snapshot_with_baseline(
        &mut self,
        step: &str,
        round: u32,
        expected_tree: Option<&str>,
    ) -> Step<Value> {
        if expected_tree.is_some() {
            let prepared: Vec<_> = self
                .journal
                .events()
                .iter()
                .filter(|event| event["kind"] == "writer prepared" && event["step"] == step)
                .collect();
            let bound = self
                .journal
                .events()
                .iter()
                .find(|event| event["kind"] == "rr writer bound" && event["step"] == step)
                .and_then(|event| event["seq"].as_u64())
                .unwrap_or(0);
            if prepared.len() > 1
                || prepared.first().is_some_and(|event| {
                    event["round"] != round
                        || event["attempt"] != 1
                        || event["seq"].as_u64().unwrap_or(0) <= bound
                })
            {
                return self.rr_writer_evidence(step, fail("Invalid repair writer preparation."));
            }
            if prepared.is_empty()
                && self.journal.events().iter().any(|event| {
                    event["step"].as_str().is_some_and(|turn| {
                        turn == step || turn.starts_with(&format!("{step} continue "))
                    }) && matches!(
                        event["kind"].as_str(),
                        Some(
                            "intent"
                                | "submitted"
                                | "done"
                                | "writer turn started"
                                | "safety blocked"
                        )
                    )
                })
            {
                return self.rr_writer_evidence(step, fail("Missing repair writer workspace."));
            }
        }
        if let Some(saved) = self.journal.last("writer prepared", step, 1) {
            let snapshot = saved["snapshot"].clone();
            if let Some(tree) = expected_tree {
                let verified = rr_verify_writer_snapshot(tree, &snapshot);
                self.rr_writer_evidence(step, verified)?;
            }
            return Ok(snapshot);
        }
        self.owns(step)?;
        let setup_step = format!("setup {step}");
        let has_setup = !self.verify_plan.setup.is_empty();
        if has_setup {
            if let Some(failure) = self.done(&setup_step) {
                return self.stop_writer_setup(&setup_step, failure);
            }
        }
        let id = format!("{}-{:08x}", gateway::slug(step), rand::random::<u32>());
        let workspace = self.cfg.home.join("flow-writers").join(&self.id).join(id);
        let scratch = self.journal.file("tmp");
        let prepared = agent::prepare_with_tree(
            &self.git,
            &workspace,
            &self.head,
            &self.claimed,
            &self.exec,
            &scratch,
            expected_tree,
        );
        let prepared = self.infra(step, prepared)?;
        if let Some(tree) = expected_tree {
            let verified = rr_verify_writer_snapshot(tree, &prepared);
            self.rr_writer_evidence(step, verified)?;
        }
        let mut event = json!({ "kind": "writer prepared", "step": step, "round": round, "attempt": 1, "snapshot": prepared });
        if has_setup {
            // One receipt admits both the snapshot and the setup. A continuation only reuses a prepared workspace.
            event["setup"] =
                self.run_writer_setup(&setup_step, round, &workspace, &prepared["tree"])?;
        }
        let recorded = self.journal.append(event);
        self.infra(step, recorded)?;
        Ok(prepared)
    }

    pub(super) fn run_writer_setup(
        &mut self,
        step: &str,
        round: u32,
        workspace: &Path,
        tree: &Value,
    ) -> Step<Value> {
        let git = Git::new(workspace);
        let baseline = self.infra(step, git.rev("HEAD"))?;
        let attempt = self.attempt(step);
        let slot = self.acquire_writer_setup_slot(step, attempt);
        let mut slot = self.infra(step, slot)?;
        self.reap_checks(step)?;
        let prepared = slot.prepare_writer_setup(&self.check_paths, &self.verify_plan);
        let prepared = self.infra(step, prepared)?;
        let writer_cache = agent::create_writer_cache(self.verify_plan.writer());
        self.infra(step, writer_cache)?;
        let start = self
            .journal
            .events()
            .iter()
            .filter(|e| e["kind"] == "intent" && e["step"] == step)
            .count()
            + 1;
        let logs = self
            .journal
            .file(&format!("logs/{}-{start}", gateway::slug(step)));
        let intended = self.record_intent(
            step,
            round,
            "run writer setup",
            &sha256_hex(tree.to_string()),
            json!({ "tree": tree, "workspace": workspace, "logs": logs }),
        );
        self.infra(step, intended)?;
        let limit = Duration::from_secs_f64(self.args.check_timeout_min * 60.0);
        let result = slot.run_writer_setup_commands(
            &mut self.journal,
            step,
            attempt,
            &self.verify_plan,
            workspace,
            &logs,
            limit,
            &prepared,
        );
        let (evidence, recorded) = self.infra(step, result)?;
        if !recorded {
            return self.infra(
                step,
                fail(
                    "The journal could not record the start or the end of a writer setup command.",
                ),
            );
        }
        let workspace_clean = || -> Result<()> {
            if git.rev("HEAD")? != baseline {
                return fail("Writer setup moved the workspace HEAD.");
            }
            let paths = git.dirty()?;
            if !paths.is_empty() {
                return fail(format!(
                    "Writer setup must leave tracked files unchanged and write generated files to ignored paths. Git reports {} changed or unignored path(s), including {}.",
                    paths.len(),
                    paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                ));
            }
            Ok(())
        };
        let why = if let Some((i, failed)) = evidence
            .iter()
            .enumerate()
            .find(|(_, e)| e["exitCode"] != 0)
        {
            let exit = failed["exitCode"]
                .as_i64()
                .map(|code| format!("exit {code}"))
                .unwrap_or_else(|| {
                    failed["note"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("no exit status")
                        .to_string()
                });
            Some(format!(
                "{} failed ({exit}). See {}.",
                checks::name(&evidence, i),
                failed["log"].as_str().unwrap_or("the setup log")
            ))
        } else {
            workspace_clean().err().map(|error| error.0)
        };
        let result = json!({ "ok": why.is_none(), "step": step, "attempt": attempt, "evidence": evidence, "why": why });
        if why.is_some() {
            let saved = self.record_done(step, round, result.clone());
            self.infra(step, saved)?;
            return self.stop_writer_setup(step, result);
        }
        Ok(result)
    }

    pub(super) fn stop_writer_setup(&mut self, step: &str, failure: Value) -> Step<Value> {
        let why = failure["why"]
            .as_str()
            .unwrap_or("See the writer setup evidence.")
            .to_string();
        self.halt_infra(step, format!("writer setup failed ({step})"), why);
        self.out.insert("setupFailure".into(), failure);
        self.out.insert("next".into(), json!(format!("Fix the environment, then run zodchi flow code-package --resume {} --rerun \"{step}\". Start a new run to change its pinned commands.", self.id)));
        Err(Halt)
    }

    pub(super) fn wait_for_writer_progress<T>(
        &mut self,
        turn: &str,
        round: u32,
        note: Option<&str>,
    ) -> Step<T> {
        let options = ["continue", "close", "rerun"];
        let mut question = format!(
            "The writer made no progress in two consecutive turns at {turn}. Choose continue to reset the counter, \
             close to close the run, or rerun to use another writer from the role table."
        );
        if let Some(note) = note {
            question.push_str(&format!(" {note}"));
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("{WRITER_NO_PROGRESS} at {turn}")),
        );
        self.out.insert("question".into(), json!(question));
        self.out.insert("options".into(), json!(options));
        self.out.insert("next".into(), json!(format!(
            "For continue or rerun, put that word in a file and use zodchi flow reply {} --file <text>, then resume. \
             To close, use zodchi flow close {} --reason <text>.", self.id, self.id,
        )));
        self.keep_claim = true;
        let attempt = self.attempt(turn);
        if !self
            .journal
            .last("waiting", turn, attempt)
            .is_some_and(|event| event["reason"] == WRITER_NO_PROGRESS)
        {
            let recorded = self.journal.append(json!({
                "kind": "waiting", "step": turn, "round": round, "attempt": attempt, "reason": WRITER_NO_PROGRESS,
                "noProgress": MAX_STALLED_TURNS, "question": question, "options": options, "note": note,
            }));
            self.infra(turn, recorded)?;
        }
        Err(Halt)
    }

    pub(super) fn resume_stalled_writer(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        writer: &mut Pick,
    ) -> Step<()> {
        let resumed = self
            .journal
            .events()
            .iter()
            .rfind(|event| event["kind"] == "writer resumed" && event["step"] == turn);
        let resumed_seq = if let Some(event) = resumed {
            *writer = Pick::from_json(&event["writer"]);
            event["seq"].as_u64().unwrap_or(0)
        } else {
            0
        };
        let Some(waiting) = self.journal.events().iter().rfind(|event| {
            event["kind"] == "waiting"
                && event["step"] == turn
                && event["reason"] == WRITER_NO_PROGRESS
                && event["seq"].as_u64().unwrap_or(0) > resumed_seq
        }) else {
            return Ok(());
        };
        let waiting_seq = waiting["seq"].as_u64().unwrap_or(0);
        let answer = self
            .journal
            .events()
            .iter()
            .rfind(|event| {
                event["kind"] == "rerun"
                    && event["step"] == turn
                    && event["seq"].as_u64().unwrap_or(0) > waiting_seq
            })
            .and_then(|event| event["ownerAnswer"].as_str())
            .map(reply_word);
        let choice = match answer.as_deref() {
            Some("continue") => "continue",
            Some("rerun") => {
                match self.replacement_writer(step, writer) {
                    Ok(next) => *writer = next,
                    Err(why) => return self.wait_for_writer_progress(turn, round, Some(&why)),
                }
                "rerun"
            }
            Some(_) => {
                return self.wait_for_writer_progress(
                    turn,
                    round,
                    Some("Reply with continue or rerun, or close the run with flow close."),
                );
            }
            None => {
                let note = waiting["note"].as_str().map(String::from);
                return self.wait_for_writer_progress(turn, round, note.as_deref());
            }
        };
        let attempt = self.attempt(turn);
        let recorded = self.journal.append(json!({
            "kind": "writer resumed", "step": turn, "writerStep": step, "round": round, "attempt": attempt,
            "choice": choice, "writer": writer.to_json(), "noProgress": 0,
        }));
        self.infra(turn, recorded)
    }

    pub(super) fn replacement_writer(
        &self,
        step: &str,
        current: &Pick,
    ) -> std::result::Result<Pick, String> {
        let table = models::table(&self.cfg, Path::new(&self.args.repo), &self.args.models)?;
        let role = if step == "expert round" {
            "hardWriter"
        } else {
            self.args.writer_role()
        };
        models::candidates(&table, role)?
            .into_iter()
            .find(|pick| {
                pick.provider == "codex"
                    && !pick.model.is_empty()
                    && pick.model != current.model
                    && (pick.provider != self.reviewer.provider
                        || pick.model != self.reviewer.model)
            })
            .ok_or_else(|| {
                "The role table has no other local Codex writer distinct from the reviewer.".into()
            })
    }

    pub(super) fn record_writer_start(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        root: &Path,
        allowed: &[String],
    ) -> Step<()> {
        let captured = agent::workspace_snapshot(root, allowed);
        let snapshot = self.infra(turn, captured)?;
        let attempt = self.attempt(turn);
        // A stop before scheduling a job can leave a start receipt. Refresh it only if its bytes changed.
        if !self
            .journal
            .last("writer turn started", turn, attempt)
            .is_some_and(|event| event["snapshot"] == snapshot)
        {
            let mut event = json!({
                "kind": "writer turn started", "step": turn, "writerStep": step, "round": round, "attempt": attempt,
                "snapshot": snapshot,
            });
            if self.last_writer_answer(turn).is_some_and(|done| {
                done["result"]["status"] != "more"
                    || done["result"]["questions"]
                        .as_array()
                        .is_some_and(|questions| !questions.is_empty())
            }) {
                event["noProgress"] = json!(0);
            }
            let recorded = self.journal.append(event);
            self.infra(turn, recorded)?;
        }
        Ok(())
    }

    pub(super) fn last_writer_answer(&self, turn: &str) -> Option<&Value> {
        self.journal
            .events()
            .iter()
            .rfind(|event| event["kind"] == "done" && event["step"] == turn)
    }

    /// `writer progress` carries the end-of-turn snapshots for open answers; `writer turn ended` carries them for a completed proposal.
    pub(super) fn writer_progress(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        root: &Path,
        allowed: &[String],
        continuation: bool,
    ) -> Step<u64> {
        let attempt = self.attempt(turn);
        let kind = if self
            .journal
            .last("done", turn, attempt)
            .is_some_and(|done| {
                done["result"]["status"] == "done"
                    && done["result"]["questions"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
            }) {
            "writer turn ended"
        } else {
            "writer progress"
        };
        if let Some(event) = self.journal.last(kind, turn, attempt) {
            return Ok(event["noProgress"].as_u64().unwrap_or(0));
        }
        // An earlier engine may have submitted a turn without its starting snapshot. Its work is still replayable.
        if self
            .journal
            .last("writer turn started", turn, attempt)
            .is_none()
        {
            return Ok(0);
        }
        let captured = agent::workspace_snapshot(root, allowed);
        let snapshot = self.infra(turn, captured)?;
        let captured_ready = continuation_snapshot(root, allowed);
        let ready_snapshot = self.infra(turn, captured_ready)?;
        let captured_source = continuation_snapshot(&self.git.root, allowed);
        let source_snapshot = self.infra(turn, captured_source)?;
        let prior: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["writerStep"] == step)
            .collect();
        let start = self
            .journal
            .last("writer turn started", turn, attempt)
            .expect("writer start");
        let changed = start["snapshot"] != snapshot;
        let no_progress = if !continuation || changed {
            0
        } else {
            1 + prior
                .iter()
                .rev()
                .find_map(|event| event["noProgress"].as_u64())
                .unwrap_or(0)
        };
        let recorded = self.journal.append(json!({
            "kind": kind, "step": turn, "writerStep": step, "round": round, "attempt": attempt,
            "snapshot": snapshot, "readySnapshot": ready_snapshot, "sourceSnapshot": source_snapshot, "noProgress": no_progress, "changed": changed,
        }));
        self.infra(turn, recorded)?;
        Ok(no_progress)
    }

    pub(super) fn agent_turn(
        &mut self,
        step: &str,
        round: u32,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
    ) -> Step<Patch> {
        self.agent_turn_inner(step, round, vars, extra, None)
            .map(|(patch, _)| patch)
    }

    pub(super) fn agent_turn_inner(
        &mut self,
        step: &str,
        round: u32,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
        repair: Option<&RrWriterBinding<'_>>,
    ) -> Step<(Patch, Option<RrWriterReceipt>)> {
        let apply_step = repair.map_or_else(
            || format!("apply {step}"),
            |binding| binding.apply_step.clone(),
        );
        // A recorded plan is already validated. Reconcile it without collecting
        // changes against a checkout that the interrupted apply may have updated.
        let planned = repair.is_none()
            && (self.done(&apply_step).is_some()
                || self
                    .journal
                    .last("intent", &apply_step, self.attempt(&apply_step))
                    .is_some());
        let snapshot = if let Some(binding) = repair {
            self.writer_snapshot_with_baseline(step, round, Some(binding.tree))?
        } else {
            self.writer_snapshot(step, round)?
        };
        let root = if planned {
            PathBuf::new()
        } else {
            let root = agent::workspace(&snapshot);
            self.infra(step, root)?
        };
        let mut writer = self.writer.clone();
        let output_schema = schema(agent::SCHEMA);
        let allowed = if let Some(binding) = repair {
            let approved = rr_writer_approved(&self.journal, binding);
            let mut paths: Vec<_> = binding.claimed.keys().cloned().collect();
            paths.extend(self.rr_writer_evidence(step, approved)?);
            paths
        } else {
            self.writer_files(round)
        };
        let boundary = agent_boundary(&allowed);
        let notes = vars
            .into_iter()
            .map(|(_, note)| note)
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut previous_summary: Option<String> = None;
        let grants = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "writer grant" && event["writerStep"] == step)
            .filter_map(|event| event["turns"].as_u64())
            .fold(0u32, |total, turns| total.saturating_add(turns as u32));
        let continuations = if self.args.budget().is_some() {
            u32::MAX
        } else {
            self.args.continuations.saturating_add(grants)
        };
        let mut n = 0u32;
        let mut used = 0u32;
        loop {
            let turn = if n == 0 {
                step.to_string()
            } else {
                format!("{step} continue {n}")
            };
            if !planned {
                self.resume_stalled_writer(step, &turn, round, &mut writer)?;
            }
            let attempt = self.attempt(&turn);
            let prompt = if self.done(&turn).is_some()
                || !self.journal.all("intent", &turn, attempt).is_empty()
            {
                String::new()
            } else {
                let same_turn = attempt > 1 && self.last_writer_answer(&turn).is_some();
                let approval_text = if repair.is_none() && (n > 0 || same_turn) {
                    let scrubber = Ok(self.bound_scrubber());
                    let scrubber = self.infra(&turn, scrubber)?;
                    let paths: Vec<_> = self
                        .approved_paths(round)
                        .into_iter()
                        .filter(|path| patch::claimed_as(&self.claimed, path).is_none())
                        .filter(|path| scrubber.input_withholdings(path).next().is_none())
                        .collect();
                    if paths.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "\n\nOwner-approved additional writable paths for this round:\n{}\nThis approval supersedes earlier writable-path restrictions for the listed paths only.",
                            agent_boundary(&paths)
                        )
                    }
                } else {
                    String::new()
                };
                let turn_budget = if self.args.budget().is_some() {
                    writer_turn_budget(true, 0)
                } else {
                    // Attempts already recorded for this continuation will be counted by
                    // the limit check below when this turn finishes or is replayed.
                    let previous_attempts = if n > 0 {
                        self.journal
                            .events()
                            .iter()
                            .filter(|event| {
                                event["kind"] == "writer progress"
                                    && event["step"] == turn
                                    && self.journal.events().iter().any(|done| {
                                        done["kind"] == "done"
                                            && done["step"] == turn
                                            && done["attempt"] == event["attempt"]
                                            && done["result"]["status"] == "more"
                                            && done["result"]["questions"]
                                                .as_array()
                                                .is_some_and(Vec::is_empty)
                                    })
                            })
                            .count() as u32
                    } else {
                        0
                    };
                    let consumed = used
                        .saturating_add(previous_attempts)
                        .saturating_add(if n > 0 { 1 } else { 0 });
                    writer_turn_budget(false, continuations.saturating_sub(consumed))
                };
                let mut draft_feedback = None;
                let continuation_prompt = if n > 0 || same_turn {
                    let previous = if same_turn {
                        turn.clone()
                    } else if n == 1 {
                        step.to_string()
                    } else {
                        format!("{step} continue {}", n - 1)
                    };
                    let prior = self
                        .journal
                        .events()
                        .iter()
                        .rev()
                        .find(|event| {
                            event["kind"] == "done"
                                && event["step"] == previous
                                && event["round"] == round
                        })
                        .cloned();
                    let prior = self.infra(&turn, prior.ok_or_else(|| GatewayError(
                        "The preceding writer answer is unavailable; cannot continue its conversation.".into(),
                    )))?;
                    if !same_turn
                        && (prior["result"]["status"] != "more"
                            || prior["result"]["questions"]
                                .as_array()
                                .is_none_or(|q| !q.is_empty()))
                    {
                        return self.infra(
                            &turn,
                            fail("The preceding writer answer is not eligible for continuation."),
                        );
                    }
                    let progress = self
                        .journal
                        .events()
                        .iter()
                        .rev()
                        .find(|event| {
                            (event["kind"] == "writer progress"
                                || event["kind"] == "writer turn ended")
                                && event["step"] == previous
                                && event["round"] == round
                                && event["attempt"] == prior["attempt"]
                        })
                        .cloned();
                    let progress = self.infra(&turn, progress.ok_or_else(|| GatewayError(
                        format!("The recorded end-of-turn workspace snapshot for {previous} is unavailable; cannot continue.")
                    )))?;
                    let captured = continuation_snapshot(&root, &allowed);
                    let current = self.infra(&turn, captured)?;
                    if progress["readySnapshot"].is_null() {
                        return self.infra(&turn, fail(format!("The recorded end-of-turn workspace snapshot for {previous} is unavailable; cannot continue.")));
                    }
                    let ready_matches =
                        match (current.as_object(), progress["readySnapshot"].as_object()) {
                            (Some(current), Some(ready)) => {
                                continuation_snapshot_changes(current, ready).is_empty()
                            }
                            _ => current == progress["readySnapshot"],
                        };
                    if !ready_matches
                        && !self.formatter_snapshot_matches(
                            &prior,
                            &root,
                            &current,
                            &progress["readySnapshot"],
                        )
                    {
                        return self.infra(&turn, fail("The writer workspace no longer matches the recorded end of the preceding turn; cannot continue."));
                    }
                    let source = continuation_snapshot(&self.git.root, &allowed);
                    let source = self.infra(&turn, source)?;
                    let before_source = self.infra(&turn, progress["sourceSnapshot"].as_object().cloned().ok_or_else(|| GatewayError(
                        "The preceding source snapshot is unavailable; cannot describe outside changes.".into(),
                    )))?;
                    let after_source = self.infra(
                        &turn,
                        source.as_object().cloned().ok_or_else(|| {
                            GatewayError("The current source snapshot is unavailable.".into())
                        }),
                    )?;
                    let outside = continuation_snapshot_changes(&before_source, &after_source);
                    if let Some(binding) = repair {
                        self.rr_writer_verify(binding)?;
                    }
                    let approval = if let Some(binding) = repair {
                        let approved = rr_writer_approved(&self.journal, binding);
                        self.rr_writer_evidence(&turn, approved)?
                    } else {
                        self.approved_paths(round)
                    };
                    let mut scope = self.claimed.clone();
                    let dirty = self.infra(&turn, Git::new(&root).dirty())?;
                    scope.extend(dirty.into_iter().filter(|path| {
                        if repair.is_some() {
                            approval.contains(path)
                        } else {
                            self.scope_allows(&approval, path)
                        }
                    }));
                    if !(same_turn && prior["result"]["status"] == "done") {
                        self.check_tests_first_writer_workspace(&turn, &root)?;
                        match Git::with_preview(|| {
                            if repair.is_some() {
                                agent::repair_changes(&root, &self.git, &snapshot, &scope)
                                    .map(|(changes, _)| changes)
                            } else {
                                agent::changes(&root, &self.git, &snapshot, &scope)
                            }
                        }) {
                            Ok(agent::Changes::Scoped(_)) => {}
                            Ok(agent::Changes::Outside(paths)) => {
                                return if let Some(binding) = repair {
                                    self.rr_writer_scope_wait(binding, &turn, &paths)
                                } else {
                                    self.scope_decision(&apply_step, &turn, round, &paths)
                                };
                            }
                            Err(error) => return self.infra(&turn, Err(error)),
                        }
                    }
                    if !same_turn && repair.is_none() {
                        draft_feedback = self
                            .draft_check_feedback(step, &turn, &prior, &progress, &root, &scope)?;
                    }
                    let key = self.infra(
                        &turn,
                        prior["key"].as_str().map(str::to_owned).ok_or_else(|| {
                            GatewayError(
                                "The preceding writer job key is unavailable; cannot continue."
                                    .into(),
                            )
                        }),
                    )?;
                    let mut job_cfg = self.cfg.clone();
                    job_cfg.root = Some(root.clone());
                    job_cfg.jobs_dir = Some(root.join(".agent-tmp/gateway"));
                    let job = self.infra(&turn, zodchi_core::job::job(&job_cfg, &key))?;
                    let job_status = job["status"].as_str().unwrap_or("");
                    if !matches!(job_status, "succeeded" | "suspect") {
                        if self
                            .journal
                            .last("writer conversation restarted", &turn, attempt)
                            .is_none()
                        {
                            let recorded = self.journal.append(json!({
                                "kind": "writer conversation restarted", "step": turn, "writerStep": step,
                                "round": round, "attempt": attempt, "jobKey": key, "reason": format!("preceding job status: {job_status}"),
                            }));
                            self.infra(&turn, recorded)?;
                        }
                        previous_summary = prior["result"]["summary"].as_str().map(str::to_owned);
                        None
                    } else {
                        if self
                            .journal
                            .last("writer continuation", &turn, attempt)
                            .is_none()
                        {
                            let recorded = self.journal.append(json!({
                                "kind": "writer continuation", "step": turn, "writerStep": step,
                                "round": round, "attempt": attempt, "jobKey": key,
                            }));
                            self.infra(&turn, recorded)?;
                        }
                        let scrubber = Ok(self.bound_scrubber());
                        let scrubber = self.infra(&turn, scrubber)?;
                        let summary = prior["result"]["summary"]
                            .as_str()
                            .or(previous_summary.as_deref())
                            .unwrap_or("");
                        let mut prompt = format!(
                            "Step: {turn} (code-package v1, run {})\n\nContinue the assigned writer task in the same conversation. Workspace root: {}. Files changed outside the writer since the last turn: {}. Preserve completed work and report the remaining work.\n\n{turn_budget}\n\nPrevious summary: {}",
                            self.id,
                            root.display(),
                            scrubber.text(
                                &if outside.is_empty() {
                                    "none".into()
                                } else {
                                    outside.join(", ")
                                },
                                &self.private_places()
                            ),
                            scrubber.text(summary, &self.private_places())
                        );
                        if let Some(feedback) = &draft_feedback {
                            prompt.push_str("\n\n");
                            prompt.push_str(feedback);
                        }
                        if repair.is_some() {
                            prompt.push_str(&format!("\n\nAllowed files: {}", allowed.join(", ")));
                        }
                        prompt.push_str(&approval_text);
                        self.record_writer_start(step, &turn, round, &root, &allowed)?;
                        Some(prompt)
                    }
                } else {
                    None
                };
                if let Some(prompt) = continuation_prompt {
                    let interface: Vec<_> = extra
                        .iter()
                        .filter(|(name, _)| {
                            name == super::launch::tests_first_lifecycle::INTERFACE_NAME
                        })
                        .cloned()
                        .collect();
                    if interface.is_empty() {
                        prompt
                    } else {
                        let composed = compose_prompt(&prompt, &interface);
                        self.infra(&turn, composed)?
                    }
                } else {
                    if attempt > 1 {
                        if let Some(summary) = self
                            .last_writer_answer(&turn)
                            .and_then(|done| done["result"]["summary"].as_str())
                        {
                            previous_summary = Some(summary.to_string());
                        }
                    }
                    let mut preamble = agent_preamble(
                        &turn,
                        &self.id,
                        &boundary,
                        &notes,
                        &self.browser,
                        &self.args,
                        &self.verify_plan,
                    );
                    preamble.push_str("\n\n");
                    preamble.push_str(&turn_budget);
                    if n > 0 || attempt > 1 {
                        preamble.push_str("\n\nContinue the writer's work in this same private workspace. Inspect its current files and preserve edits that are already complete.");
                    }
                    preamble.push_str(&approval_text);
                    let scrubber = Ok(self.bound_scrubber());
                    let scrubber = self.infra(&turn, scrubber)?;
                    let places = self.private_places();
                    if let Some(summary) = &previous_summary {
                        preamble.push_str("\n\nPrevious writer summary (work status):\n");
                        preamble.push_str(&scrubber.text(summary, &places));
                    }
                    if let Some(feedback) = &draft_feedback {
                        preamble.push_str("\n\n");
                        preamble.push_str(feedback);
                    }
                    let omissions = self.withheld_brief(&scrubber);
                    if !omissions.is_empty() {
                        return self.stop_screening(
                            &turn,
                            "The brief contains material that would be withheld",
                            &omissions,
                        );
                    }
                    let brief = input_attachment(&self.brief, &places);
                    let mut attachments = vec![("brief".into(), brief)];
                    attachments.extend(extra.iter().cloned());
                    let prompt = compose_prompt(&preamble, &attachments);
                    let prompt = self.infra(&turn, prompt)?;
                    self.record_writer_start(step, &turn, round, &root, &allowed)?;
                    prompt
                }
            };
            let data = self.ask(
                &turn,
                round,
                agent::ROLE,
                &writer,
                &output_schema,
                prompt,
                Some(&root),
                agent::validate,
            )?;
            if !planned {
                self.check_tests_first_writer_workspace(&turn, &root)?;
            }
            let questions: Vec<String> = data["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|q| {
                    let text = q["text"].as_str()?;
                    let options = strings(&q["options"]);
                    Some(if options.is_empty() {
                        text.to_string()
                    } else {
                        format!("{text}\n{}", options.join("\n"))
                    })
                })
                .collect();
            let summary = data["summary"].as_str().unwrap_or("").to_string();
            let status = data["status"].as_str().unwrap_or("");
            if !planned && (status != "more" || !questions.is_empty()) {
                self.writer_progress(step, &turn, round, &root, &allowed, false)?;
            }
            if status == "more" && questions.is_empty() {
                if !planned {
                    let stalled =
                        self.writer_progress(step, &turn, round, &root, &allowed, n > 0)?;
                    if self.args.budget().is_some() && n > 0 && stalled == 0 {
                        used = used.saturating_add(1);
                    }
                    if stalled >= MAX_STALLED_TURNS {
                        let mut efforts = Vec::new();
                        for progress in self.journal.events().iter().rev().filter(|event| {
                            event["kind"] == "writer progress"
                                && event["writerStep"] == step
                                && event["round"] == round
                        }) {
                            if progress["changed"] != false {
                                break;
                            }
                            let done = self.journal.events().iter().rev().find(|event| {
                                event["kind"] == "done"
                                    && event["step"] == progress["step"]
                                    && event["attempt"] == progress["attempt"]
                            });
                            let Some(done) = done else { continue };
                            if done["result"]["status"] != "more"
                                || done["result"]["questions"]
                                    .as_array()
                                    .is_none_or(|questions| !questions.is_empty())
                            {
                                break;
                            }
                            let key = &done["key"];
                            let actual = self
                                .journal
                                .events()
                                .iter()
                                .find(|event| {
                                    event["kind"] == "writer turn receipt"
                                        && event["jobKey"] == *key
                                })
                                .and_then(|event| event["turn"]["actualEffort"].as_str());
                            let selected = self
                                .journal
                                .events()
                                .iter()
                                .find(|event| event["kind"] == "intent" && event["key"] == *key)
                                .and_then(|event| event["effort"].as_str());
                            let effort = writer_effort_label(actual, selected);
                            efforts.push(format!(
                                "{}: {effort}",
                                key.as_str().unwrap_or("unknown job")
                            ));
                        }
                        efforts.reverse();
                        let note = format!(
                            "{summary} Effort by unchanged turn: {}.",
                            efforts.join(", ")
                        );
                        return self.wait_for_writer_progress(&turn, round, Some(&note));
                    }
                } else if self.args.budget().is_some() && n > 0 {
                    // Preserve the original budgeted replay accounting.
                    let progress = self.journal.last("writer progress", &turn, attempt);
                    if progress.is_none_or(|event| {
                        event["changed"]
                            .as_bool()
                            .unwrap_or_else(|| event["noProgress"].as_u64() == Some(0))
                    }) {
                        used = used.saturating_add(1);
                    }
                }
                if self.args.budget().is_none() && n > 0 {
                    // Each recorded attempt consumes a turn, even when it made no progress.
                    // Count receipts on replay so a rerun cannot restore spent turns.
                    let attempts = self
                        .journal
                        .events()
                        .iter()
                        .filter(|event| {
                            event["kind"] == "writer progress"
                                && event["step"] == turn
                                && self.journal.events().iter().any(|done| {
                                    done["kind"] == "done"
                                        && done["step"] == turn
                                        && done["attempt"] == event["attempt"]
                                        && done["result"]["status"] == "more"
                                        && done["result"]["questions"]
                                            .as_array()
                                            .is_some_and(Vec::is_empty)
                                })
                        })
                        .count()
                        .max(1);
                    used = used.saturating_add(attempts as u32);
                }
                if used < continuations {
                    previous_summary = Some(summary);
                    n = n.saturating_add(1);
                    continue;
                }
            }
            let receipt = if status != "more" || !questions.is_empty() {
                if let Some(binding) = repair {
                    let receipt = rr_writer_receipt(&self.journal, binding, &turn, attempt, &data);
                    Some(self.rr_writer_evidence(&turn, receipt)?)
                } else {
                    None
                }
            } else {
                None
            };
            let mut changes = Vec::new();
            if status == "done" && questions.is_empty() && !planned {
                if let Some(binding) = repair {
                    self.rr_writer_verify(binding)?;
                }
                let before = self.infra(
                    &turn,
                    snapshot["before"].as_object().ok_or_else(|| {
                        GatewayError("The saved writer baseline is missing.".into())
                    }),
                )?;
                let baseline_paths: Vec<_> = before.keys().cloned().collect();
                let state = candidate::writer_state(&root, &baseline_paths);
                let (dirty, digest) = self.infra(&turn, state)?;
                if let Some(saved) = self.journal.last("writer saved", &turn, attempt) {
                    if saved["workspaceDigest"] != digest {
                        return self.wait_apply_refusal(
                            &apply_step,
                            round,
                            "patch refused",
                            "The retained writer workspace differs from the saved proposal.",
                            None,
                        );
                    }
                } else {
                    let baseline: Map<_, _> = before
                        .iter()
                        .map(|(path, entry)| (path.clone(), entry["original"].clone()))
                        .collect();
                    let workspace_seq = self
                        .journal
                        .last("writer prepared", step, 1)
                        .map(|event| event["seq"].clone())
                        .unwrap_or(Value::Null);
                    let paths: Vec<_> = dirty.iter().filter(|path| patch::plain(path)).collect();
                    self.record_saved_write(
                        &turn,
                        round,
                        json!({
                            "paths": paths, "baselineBlobs": baseline,
                            "workspaceSeq": workspace_seq, "baselineTree": snapshot["tree"],
                        }),
                        Some(digest),
                    )?;
                }
                let outside: Vec<_> = dirty
                    .iter()
                    .filter(|path| patch::claimed_as(&self.claimed, path).is_none())
                    .cloned()
                    .collect();
                let keys = claim_keys(&outside);
                let (conflicts, owners) =
                    candidate::foreign_claims(&self.claims_dir, &self.args.label, &self.id, &keys);
                if !conflicts.is_empty() {
                    return self.wait_for_claim(&apply_step, round, conflicts, owners);
                }
                let approval = if let Some(binding) = repair {
                    let approved = rr_writer_approved(&self.journal, binding);
                    self.rr_writer_evidence(&turn, approved)?
                } else {
                    self.approved_paths(round)
                };
                let mut paths = self.claimed.clone();
                paths.extend(outside.into_iter().filter(|path| {
                    if repair.is_some() {
                        approval.contains(path)
                    } else {
                        self.scope_allows(&approval, path)
                    }
                }));
                let observed = Git::with_preview(|| {
                    if repair.is_some() {
                        agent::repair_changes(&root, &self.git, &snapshot, &paths)
                    } else {
                        agent::changes(&root, &self.git, &snapshot, &paths)
                            .map(|changes| (changes, Default::default()))
                    }
                });
                match observed {
                    Ok((agent::Changes::Scoped(scoped), modes)) => {
                        if let Some(binding) = repair {
                            let writer = receipt.as_ref().expect("terminal repair receipt");
                            let evidence = json!({ "kind": "rr writer modes", "step": turn,
                                "round": round, "attempt": attempt, "bindingDigest": binding.digest,
                                "writerSeq": writer.id.seq, "modes": modes });
                            let existing: Vec<_> = self
                                .journal
                                .events()
                                .iter()
                                .filter(|row| {
                                    row["kind"] == "rr writer modes"
                                        && row["writerSeq"] == writer.id.seq
                                })
                                .collect();
                            if existing.is_empty() {
                                let saved = self.journal.append(evidence);
                                self.rr_writer_evidence(&turn, saved)?;
                            } else if existing.len() != 1
                                || existing[0]["modes"] != evidence["modes"]
                                || existing[0]["bindingDigest"] != binding.digest
                                || existing[0]["step"] != turn
                                || existing[0]["round"] != round
                                || existing[0]["attempt"] != attempt
                                || existing[0]["seq"].as_u64().unwrap_or(0) <= writer.id.seq
                            {
                                return self.rr_writer_evidence(
                                    &turn,
                                    fail("Repair writer mode evidence differs."),
                                );
                            }
                        }
                        changes = scoped;
                    }
                    Ok((agent::Changes::Outside(paths), _)) => {
                        return if let Some(binding) = repair {
                            self.rr_writer_scope_wait(binding, &turn, &paths)
                        } else {
                            self.scope_decision(&apply_step, &turn, round, &paths)
                        };
                    }
                    Err(error) => {
                        return self.wait_apply_refusal(
                            &apply_step,
                            round,
                            "patch refused",
                            &error.0,
                            None,
                        );
                    }
                }
            }
            if status == "more" && questions.is_empty() {
                let question = "The writer reached its continuation limit. Grant 1 to 32 additional turns or close the run.";
                self.out.insert("status".into(), json!("waiting"));
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("{WRITER_LIMIT} at {turn}")),
                );
                self.out.insert("question".into(), json!(question));
                self.keep_claim = true;
                if !self.journal.last_event().is_some_and(|event| {
                    event["kind"] == "waiting"
                        && event["reason"] == WRITER_LIMIT
                        && event["step"] == turn
                }) {
                    let recorded = self.journal.append(json!({ "kind": "waiting", "step": turn, "writerStep": step, "round": round, "attempt": attempt, "reason": WRITER_LIMIT, "question": question }));
                    self.infra(&turn, recorded)?;
                }
                return Err(Halt);
            }
            for question in &questions {
                if !self.questions.contains(question) {
                    self.questions.push(question.clone());
                }
            }
            if !self.questions.is_empty() {
                self.out.insert("questions".into(), json!(self.questions));
            }
            let done = status == "done" && questions.is_empty();
            let accepted = accept_writer_jobs(
                &self.cfg,
                &self.journal,
                self.journal.events(),
                Some((step, round)),
            );
            self.infra(&turn, accepted)?;
            if done {
                gateway::delete_writer_threads(&mut self.journal, Some((step, round)));
            }
            return Ok((
                Patch {
                    status: if done { "done" } else { "blocked" }.into(),
                    summary,
                    changes,
                    unverified: vec![],
                    questions,
                },
                receipt,
            ));
        }
    }
}
