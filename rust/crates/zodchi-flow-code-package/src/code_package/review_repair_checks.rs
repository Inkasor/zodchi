use super::review_repair_episode::RrReceiptId;
use super::*;

#[path = "candidate_format.rs"]
pub(in crate::code_package) mod candidate_format;

pub(super) fn rr_candidate_tree(
    git: &Git,
    parent: &str,
    tree: &str,
    claimed: &[String],
    exec: &[String],
    scratch: &Path,
) -> Result<String> {
    let _ = exec;
    rr_verify_tree_modes(git, tree, claimed)?;
    let mut executable = Vec::new();
    let mut non_exec = Vec::new();
    for path in claimed {
        match git.entry_at(tree, path)? {
            Some((mode, _, _)) if mode == "100755" => executable.push(path.clone()),
            Some((mode, _, _)) if mode == "100644" => non_exec.push(path.clone()),
            _ => {}
        }
    }
    git.candidate_tree_exact(parent, claimed, &executable, &non_exec, scratch)
}

pub(super) fn rr_verify_tree_modes(git: &Git, tree: &str, paths: &[String]) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for path in paths {
            if let Some((mode, _, _)) = git.entry_at(tree, path)? {
                if mode == "100644" || mode == "100755" {
                    match std::fs::symlink_metadata(git.root.join(path)) {
                        Ok(metadata) if metadata.file_type().is_file() => {
                            if (metadata.permissions().mode() & 0o100 != 0) != (mode == "100755") {
                                return fail("Repair candidate mode differs.");
                            }
                        }
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(error.into()),
                    }
                }
            }
        }
    }
    #[cfg(not(unix))]
    let _ = (git, tree, paths);
    Ok(())
}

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
    let binding = check_binding(key)?;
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

fn check_binding(key: &RrCheckKey<'_>) -> Result<Value> {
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
        return fail("Invalid repair check binding.");
    }
    Ok(json!({
        "step": rr_checks_step(key.round, key.fixes_used),
        "round": key.round,
        "fixesUsed": key.fixes_used,
        "parent": key.parent,
        "tree": key.tree,
        "apply": { "seq": key.apply_seq, "digest": key.apply_digest },
        "fix": key.last_fix.map(|(seq, digest)| json!({ "seq": seq, "digest": digest })),
    }))
}

pub(super) struct RrCheckBinding {
    pub(super) round: u32,
    pub(super) fixes_used: u32,
    pub(super) parent: String,
    pub(super) tree: String,
    pub(super) apply: RrReceiptId,
    pub(super) last_fix: Option<RrReceiptId>,
    pub(super) bound_seq: u64,
}

pub(super) struct RrCheckReceipt<'a> {
    journal: &'a Journal,
    binding: RrCheckBinding,
    intent_seq: Option<u64>,
    done: RrReceiptId,
    result: &'a Value,
}

impl<'a> RrCheckReceipt<'a> {
    pub(super) fn binding(&self) -> &RrCheckBinding {
        &self.binding
    }

    pub(super) fn intent_seq(&self) -> Option<u64> {
        self.intent_seq
    }

    pub(super) fn done(&self) -> &RrReceiptId {
        &self.done
    }

    pub(super) fn result(&self) -> &'a Value {
        self.result
    }

    pub(super) fn belongs_to(&self, journal: &Journal) -> bool {
        std::ptr::eq(self.journal, journal)
    }
}

pub(super) enum RrCheckChain<'a> {
    Missing,
    Bound(RrCheckBinding),
    Started {
        binding: RrCheckBinding,
        intent_seq: u64,
    },
    Complete(RrCheckReceipt<'a>),
    Conflict(GatewayError),
}

struct RrCheckRecords<'a> {
    bound: Option<&'a Value>,
    intent: Option<&'a Value>,
    done: Option<&'a Value>,
}

fn read_check_records<'a>(
    journal: &'a Journal,
    step: &str,
    round: u32,
    attempt: u32,
    tree: Option<&str>,
) -> Result<RrCheckRecords<'a>> {
    let mut records = RrCheckRecords {
        bound: None,
        intent: None,
        done: None,
    };
    for event in journal
        .events()
        .iter()
        .filter(|event| event["step"] == step)
    {
        let kind = event["kind"].as_str().unwrap_or("");
        if !matches!(kind, "rr check bound" | "intent" | "done") {
            continue;
        }
        if event["seq"].as_u64().unwrap_or(0) == 0 {
            return fail("Invalid repair check sequence.");
        }
        if event["round"] != round || event["attempt"] != attempt {
            return fail("Repair check belongs to another round or attempt.");
        }
        match kind {
            "rr check bound" => {
                if records.bound.replace(event).is_some()
                    || event["digest"] != sha256_hex(event["binding"].to_string())
                {
                    return fail("Invalid repair check binding record.");
                }
            }
            "intent" => {
                if records.intent.replace(event).is_some()
                    || event["effect"] != "run checks"
                    || tree.is_some_and(|tree| {
                        event["tree"] != tree || event["digest"] != sha256_hex(tree)
                    })
                {
                    return fail("Invalid repair check intent.");
                }
            }
            "done" => {
                if records.done.replace(event).is_some() {
                    return fail("Duplicate repair check receipt.");
                }
            }
            _ => unreachable!(),
        }
    }
    let seq = |row: Option<&Value>| row.and_then(|row| row["seq"].as_u64());
    let bound = seq(records.bound);
    let intent = seq(records.intent);
    let done = seq(records.done);
    if (intent.is_some() || done.is_some()) && bound.is_none()
        || intent.zip(bound).is_some_and(|(a, b)| a <= b)
        || done.zip(bound).is_some_and(|(a, b)| a <= b)
        || done.zip(intent).is_some_and(|(a, b)| a <= b)
    {
        return fail("Invalid repair check record order.");
    }
    Ok(records)
}

fn verify_check_sources(
    git: &Git,
    journal: &Journal,
    key: &RrCheckKey<'_>,
    bound_seq: Option<u64>,
    strict: bool,
) -> Result<()> {
    let source = |step: &str, seq: u64, digest: &str| {
        let rows: Vec<_> = journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "done"
                    && event["step"] == step
                    && (strict
                        || (event["seq"] == seq
                            && event["round"] == key.round
                            && sha256_hex(event["result"].to_string()) == digest))
            })
            .collect();
        rows.len() == 1
            && rows[0]["seq"] == seq
            && rows[0]["round"] == key.round
            && (!strict || rows[0]["attempt"] == 1)
            && sha256_hex(rows[0]["result"].to_string()) == digest
            && bound_seq.is_none_or(|bound| seq < bound)
    };
    if !source(
        &review_repair_effects::rr_apply_step(key.round),
        key.apply_seq,
        key.apply_digest,
    ) || key.last_fix.is_some_and(|(seq, digest)| {
        !source(&rr_apply_fix_step(key.round, key.fixes_used), seq, digest)
    }) {
        return fail("Repair check source receipt is missing or changed.");
    }
    if git.rev(&format!("{}^{{commit}}", key.parent))? != key.parent
        || git.rev(&format!("{}^{{tree}}", key.tree))? != key.tree
    {
        return fail("Repair check objects differ.");
    }
    Ok(())
}

pub(super) fn rr_read_check_chain<'a>(
    git: &Git,
    journal: &'a Journal,
    round: u32,
    fixes_used: u32,
    parent: &str,
) -> RrCheckChain<'a> {
    let inspect = || -> Result<RrCheckChain<'a>> {
        let step = rr_checks_step(round, fixes_used);
        if round == 0
            || fixes_used > 3
            || !valid_hex(parent, &[40, 64])
            || journal.attempt(&step) != 1
        {
            return fail("Invalid repair check binding.");
        }
        let records = read_check_records(journal, &step, round, 1, None)?;
        let Some(bound) = records.bound else {
            return Ok(RrCheckChain::Missing);
        };
        let body = &bound["binding"];
        let invalid = || GatewayError("Invalid repair check binding.".into());
        let tree = body["tree"].as_str().ok_or_else(invalid)?;
        let decode = |value: &Value| -> Result<RrReceiptId> {
            Ok(RrReceiptId {
                seq: value["seq"].as_u64().ok_or_else(invalid)?,
                digest: value["digest"].as_str().ok_or_else(invalid)?.to_string(),
            })
        };
        let apply = decode(&body["apply"])?;
        let last_fix = if body["fix"].is_null() {
            None
        } else {
            Some(decode(&body["fix"])?)
        };
        let key = RrCheckKey {
            round,
            fixes_used,
            parent,
            tree,
            apply_seq: apply.seq,
            apply_digest: &apply.digest,
            last_fix: last_fix.as_ref().map(|id| (id.seq, id.digest.as_str())),
        };
        if *body != check_binding(&key)? {
            return fail("Repair check binding conflicts with saved evidence.");
        }
        if records
            .intent
            .is_some_and(|row| row["tree"] != tree || row["digest"] != sha256_hex(tree))
        {
            return fail("Invalid repair check intent.");
        }
        let bound_seq = bound["seq"].as_u64().unwrap_or(0);
        verify_check_sources(git, journal, &key, Some(bound_seq), true)?;
        let binding = RrCheckBinding {
            round,
            fixes_used,
            parent: parent.to_string(),
            tree: tree.to_string(),
            apply,
            last_fix,
            bound_seq,
        };
        let intent_seq = records.intent.and_then(|row| row["seq"].as_u64());
        if let Some(done) = records.done {
            let result = &done["result"];
            validate_result(result, tree, intent_seq.is_some())?;
            return Ok(RrCheckChain::Complete(RrCheckReceipt {
                journal,
                binding,
                intent_seq,
                done: RrReceiptId {
                    seq: done["seq"].as_u64().unwrap_or(0),
                    digest: sha256_hex(result.to_string()),
                },
                result,
            }));
        }
        Ok(match intent_seq {
            Some(intent_seq) => RrCheckChain::Started {
                binding,
                intent_seq,
            },
            None => RrCheckChain::Bound(binding),
        })
    };
    inspect().unwrap_or_else(RrCheckChain::Conflict)
}

pub(super) enum CheckTarget<'a> {
    Legacy(Option<&'a str>),
    Draft(&'a str),
    Repair { tree: &'a str, mode: RrCheckMode },
    Ordinary { retry: Option<checks::TimeoutRetry> },
}

impl Run {
    pub(super) fn run_checks_inner(
        &mut self,
        step: &str,
        round: u32,
        target: CheckTarget<'_>,
    ) -> Step<Value> {
        let (full_tree, draft_tree, repair_tree, repair_mode, ordinary) = match target {
            CheckTarget::Legacy(tree) => (tree, None, None, None, None),
            CheckTarget::Draft(tree) => (None, Some(tree), None, None, None),
            CheckTarget::Repair { tree, mode } => (None, None, Some(tree), Some(mode), None),
            CheckTarget::Ordinary { retry } => (None, None, None, None, Some(retry)),
        };
        self.step = step.to_string();
        let saved_done = self.done(step);
        if let Some(d) = saved_done.clone().filter(|_| ordinary.flatten().is_none()) {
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
                    let (package, _) = verify::levels::Policy::round_package_commands(
                        &self.verify_plan.checks,
                        &plan,
                    );
                    let legacy_count = package.len()
                        + pre_review.as_ref().map_or(0, |p| p.checks.len())
                        + commands.len();
                    if d["evidence"].as_array().is_some_and(Vec::is_empty)
                        && (plan["affectedMode"] == verify::levels::Policy::AFFECTED_MODE
                            || repair_mode == Some(RrCheckMode::Replay))
                    {
                        let status = check_loop::integration_status(
                            &plan,
                            self.args.wave,
                            commands.len(),
                            &[],
                        );
                        if legacy_count != 0
                            || selected.is_some()
                            || d["ok"] != true
                            || d["integration"]["status"] != status
                            || d["integration"]["evidence"] != json!([])
                        {
                            return self.infra(step, fail("Invalid empty integration receipt."));
                        }
                    }
                    if let Some(selected) = &selected {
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
            if self.levels.is_none()
                && repair_mode == Some(RrCheckMode::Replay)
                && d["refused"] != "protected"
                && d["evidence"].as_array().is_some_and(Vec::is_empty)
                && (!self.verify_plan.checks.is_empty() || !self.verify_plan.verify.is_empty())
            {
                return self.infra(step, fail("Empty repair receipt has selected commands."));
            }
            return self.checks_result(step, d);
        }
        if repair_mode == Some(RrCheckMode::Replay) {
            return self.infra(step, fail("Missing completed repair checks."));
        }
        let scratch = self.journal.file("tmp");
        let prior_input = self
            .journal
            .events()
            .iter()
            .rev()
            .find(|row| {
                row["kind"] == "candidate format intent"
                    && row["step"] == step
                    && row["attempt"] == self.attempt(step)
            })
            .and_then(|row| row["inputTree"].as_str())
            .map(str::to_owned);
        let mut tree = if let Some(retry) = ordinary.flatten() {
            let origin = self.journal.events().iter().find(|event| {
                event["seq"] == retry.origin_done_seq
                    && event["kind"] == "done"
                    && event["step"] == step
            });
            let Some(tree) = origin
                .and_then(|event| event["result"]["tree"].as_str())
                .map(str::to_owned)
            else {
                return self.infra(step, fail("Check timeout retry evidence is inconsistent."));
            };
            let resolved = self.git.rev(&format!("{tree}^{{tree}}"));
            if self.infra(step, resolved)? != tree {
                return self.infra(step, fail("Check timeout retry evidence is inconsistent."));
            }
            tree
        } else if let Some(tree) = prior_input {
            tree
        } else if let Some(tree) = repair_tree.or(draft_tree) {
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
            if ordinary.flatten().is_some() {
                return self.infra(step, fail("Check timeout retry evidence is inconsistent."));
            }
            if repair_mode == Some(RrCheckMode::Resume) {
                return self.infra(step, fail("Pending repair checks cannot be refused."));
            }
            let result = json!({ "ok": false, "tree": tree, "evidence": [], "refused": "protected", "paths": protected });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return self.checks_result(step, result);
        }
        let mut candidate_lane = None;
        let formatter = self.verify_plan.candidate_formatter().cloned();
        if let Some(formatter) = formatter.filter(|_| {
            full_tree.is_none() && repair_tree.is_none() && ordinary.flatten().is_none()
        }) {
            let seed_tree = self.git.rev(&format!("{}^{{tree}}", self.seed));
            let seed_tree = self.infra(step, seed_tree)?;
            let saved = self.saved_candidate_format(step, &tree);
            let saved = self.infra(step, saved)?;
            if saved.is_none()
                && self.journal.events().iter().any(|row| {
                    row["kind"] == "candidate format intent"
                        && row["step"] == step
                        && row["attempt"] == self.attempt(step)
                })
            {
                self.reap_checks(step)?;
                return self.formatter_stop(
                    step,
                    "project.formatter outcome unknown or evidence inconsistent".into(),
                );
            }
            if saved.is_some() || tree != seed_tree {
                let attempt = self.attempt(step);
                let effective = saved
                    .as_ref()
                    .and_then(|row| row["outputTree"].as_str())
                    .unwrap_or(&tree)
                    .to_string();
                let name = gateway::slug(step);
                let logs = self.journal.file(&format!("logs/{name}"));
                let repo = self.args.repo.clone();
                let env = self.verify_plan.project().env.clone();
                let formatter_plan = self.verify_plan.clone();
                let checks = self.verify_plan.checks.clone();
                let verify = self.verify_plan.verify.clone();
                let held_tree = if saved.is_some() { &effective } else { &tree };
                let prefix = checks::CheckBatch {
                    step,
                    round,
                    attempt,
                    tree: held_tree,
                    head: None,
                    logs: &logs,
                    limit: Duration::from_secs_f64(self.args.check_timeout_min * 60.0),
                    environment: checks::CommandEnvironment {
                        repo: Some(Path::new(&repo)),
                        extra: Some(&env),
                    },
                    checks: (self.verify_plan.check_source, &checks),
                    verify: (self.verify_plan.verify_source, &verify),
                };
                let held = prefix.hold_candidate_lane(
                    &self.cfg.home,
                    &mut self.journal,
                    &self.check_paths,
                    &self.verify_plan,
                );
                let held = self.infra(step, held)?;
                let mut lane = match held {
                    Ok(lane) => lane,
                    Err(_) => {
                        return self.formatter_stop(
                            step,
                            "project.formatter outcome unknown or evidence inconsistent".into(),
                        )
                    }
                };
                if saved.is_none() {
                    let git = Git::new(&self.git.root);
                    let exported = prefix.export_for_candidate_formatter(
                        &mut lane,
                        &self.verify_plan,
                        |staging| git.checkout_for_checks(&tree, staging),
                    );
                    let checkout = self.infra(step, exported)?;
                    let target = Git::new(&self.git.root);
                    let scratch_path = scratch.clone();
                    let child = format!("format candidate for {step}");
                    let input = candidate_format::FormatExport {
                        check_step: step,
                        round,
                        attempt,
                        input_tree: &tree,
                        checkout: &checkout,
                    };
                    let receipt = self.format_candidate_export(
                        input,
                        |journal| {
                            prefix.run_candidate_formatter(
                                &mut lane,
                                journal,
                                &formatter_plan,
                                &child,
                                &formatter,
                            )
                        },
                        |source, _, input, paths| {
                            candidate_format::capture_candidate_tree(
                                &target,
                                &scratch_path,
                                source,
                                input,
                                paths,
                            )
                        },
                    );
                    let receipt = match receipt {
                        Ok(receipt) => receipt,
                        Err(halt) => {
                            let _ = prefix.discard_candidate_formatter(
                                lane,
                                &mut self.journal,
                                &self.check_paths,
                            );
                            return Err(halt);
                        }
                    };
                    tree = receipt["outputTree"].as_str().unwrap_or("").to_string();
                } else {
                    tree = effective;
                }
                if draft_tree.is_none() {
                    self.sync_candidate_format(
                        step,
                        round,
                        &tree,
                        candidate_format::FormatDestination::Package,
                    )?;
                }
                candidate_lane = Some(lane);
            }
        }
        let full = full_tree.is_some();
        let pinned = self.journal.events().iter().any(|event| {
            event["step"] == step
                && matches!(
                    event["kind"].as_str(),
                    Some("affected packages" | "integration plan")
                )
        });
        let new_selection = self
            .levels
            .as_ref()
            .filter(|_| !full && !pinned)
            .map(|policy| policy.select_package(&self.git, &tree))
            .transpose();
        if let Some(plan) = self
            .infra(step, new_selection)?
            .filter(|plan| plan["version"] == 2)
        {
            let logs = self
                .journal
                .file(&format!("logs/{}/metadata", gateway::slug(step)));
            let repo = self.args.repo.clone();
            let env = self.verify_plan.project().env.clone();
            let package_checks = self.verify_plan.checks.clone();
            let verify_checks = self.verify_plan.verify.clone();
            let prefix = checks::CheckBatch {
                step,
                round,
                attempt: self.attempt(step),
                tree: &tree,
                head: None,
                logs: &logs,
                limit: Duration::from_secs_f64(self.args.check_timeout_min * 60.0),
                environment: checks::CommandEnvironment {
                    repo: Some(Path::new(&repo)),
                    extra: Some(&env),
                },
                checks: (self.verify_plan.check_source, &package_checks),
                verify: (self.verify_plan.verify_source, &verify_checks),
            };
            if candidate_lane.is_none() {
                let held = prefix.hold_candidate_lane(
                    &self.cfg.home,
                    &mut self.journal,
                    &self.check_paths,
                    &self.verify_plan,
                );
                let held = self.infra(step, held)?;
                candidate_lane = Some(match held {
                    Ok(lane) => lane,
                    Err(reason) => return self.infra(step, fail(reason)),
                });
            }
            let exported = prefix.export_for_candidate_formatter(
                candidate_lane.as_mut().unwrap(),
                &self.verify_plan,
                |staging| self.git.checkout_for_checks(&tree, staging),
            );
            let checkout = self.infra(step, exported)?;
            let paths: Vec<_> = plan["changedPaths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let manifest = ["rust/Cargo.toml", "Cargo.toml"]
                .into_iter()
                .find(|path| checkout.join(path).is_file());
            let selection = if let Some(manifest_arg) = manifest {
                let metadata_check = checks::TimedCheck {
                    id: "cargo-metadata".into(),
                    cmd: format!("cargo metadata --offline --locked --all-features --format-version 1 --manifest-path {manifest_arg} 2>/dev/null"),
                    timeout_sec: (self.args.check_timeout_min * 60.0).ceil().max(1.0) as u64,
                };
                let child = format!("metadata for {step}");
                let saved_metadata = self
                    .journal
                    .events()
                    .iter()
                    .find(|event| {
                        event["kind"] == "check ended"
                            && event["step"] == child
                            && event["tree"] == tree
                    })
                    .map(|event| event["result"].clone());
                let receipt = saved_metadata.or_else(|| {
                    prefix
                        .run_candidate_formatter(
                            candidate_lane.as_mut().unwrap(),
                            &mut self.journal,
                            &self.verify_plan,
                            &child,
                            &metadata_check,
                        )
                        .ok()
                });
                receipt
                    .filter(|row| row["exitCode"] == 0)
                    .and_then(|row| std::fs::read(row["log"].as_str()?).ok())
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .and_then(|metadata| {
                        verify::levels::Policy::affected_packages(&metadata, &checkout, &paths).ok()
                    })
                    .ok_or("Cargo metadata unavailable; running whole workspace")
            } else {
                Err("Cargo workspace manifest unavailable; running whole workspace")
            };
            let affected = selection.unwrap_or_else(|reason| json!({"packages": [], "wholeWorkspace": true, "metadataFallback": true, "reasons": [{"reason": reason, "paths": paths}]}));
            let recorded = self.journal.append(json!({"kind": "affected packages", "step": step, "round": round, "tree": tree, "selection": affected}));
            self.infra(step, recorded)?;
        }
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
        let integration_checks = integration
            .as_ref()
            .map(|(_, commands)| commands.as_slice());
        let named = if !full {
            if let Some((plan, _)) = &integration {
                let selected = verify::levels::pre_review::select_named_loop(
                    self.levels.as_ref().expect("managed verification"),
                    step,
                    round,
                    plan,
                );
                let selected = self.infra(step, selected)?;
                let pinned = check_loop::named_loop::pin(
                    &mut self.journal,
                    step,
                    selected.as_ref(),
                    ordinary.flatten().is_none(),
                );
                self.infra(step, pinned)?;
                selected
            } else {
                None
            }
        } else {
            None
        };
        let (package_checks, mut skipped_checks) = integration.as_ref().map_or_else(
            || (self.verify_plan.checks.clone(), Vec::new()),
            |(plan, _)| {
                verify::levels::Policy::round_package_commands(&self.verify_plan.checks, plan)
            },
        );
        if let Some(selection) = &pre_review {
            skipped_checks.extend(selection.skipped.iter().cloned());
        }
        if let Some((plan, _)) = &integration {
            if let Some(affected) = plan.get("affectedPackages") {
                let policy = self.levels.as_ref().expect("managed verification");
                skipped_checks.extend(policy.skipped_integration_commands(plan));
                let paths: Vec<_> = plan["changedPaths"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                let named_checks = policy.resolve_named(verify::levels::NamedPhase::Loop, &paths);
                let named_checks = self.infra(step, named_checks)?;
                let commands: Vec<_> = named_checks.into_iter().map(|check| check.cmd).collect();
                skipped_checks
                    .extend(verify::levels::Policy::narrow_cargo_commands(&commands, affected).1);
            }
        }
        if draft_tree.is_some()
            && integration
                .as_ref()
                .is_some_and(|(plan, _)| plan["draftMode"].is_null())
        {
            if let Some((_, commands)) = &integration {
                skipped_checks.extend(commands.iter().map(|command| json!({"command": command, "status": "skipped", "reason": "deferred until round checks"})));
            }
        }
        let legacy_count = package_checks.len()
            + pre_review.as_ref().map_or(0, |p| p.checks.len())
            + integration_checks
                .as_ref()
                .map_or(0, |commands| commands.len());
        let has_commands = if full {
            !self.verify_plan.full_local.is_empty()
        } else {
            let has_verify = match integration_checks {
                Some(commands) => !commands.is_empty(),
                None => !self.verify_plan.verify.is_empty(),
            };
            !package_checks.is_empty()
                || has_verify
                || pre_review.as_ref().is_some_and(|p| !p.checks.is_empty())
                || named.as_ref().is_some_and(|p| !p.checks.is_empty())
        };
        if !has_commands {
            if ordinary.flatten().is_some() {
                return self.infra(step, fail("Check timeout retry evidence is inconsistent."));
            }
            if repair_mode == Some(RrCheckMode::Resume) {
                return self.infra(step, fail("Pending repair checks have no commands."));
            }
            let mut result = json!({ "ok": true, "tree": tree, "evidence": [] });
            if !skipped_checks.is_empty() {
                result["skipped"] = json!(skipped_checks);
            }
            if let Some((plan, _)) = integration {
                let status = check_loop::integration_status(&plan, self.args.wave, 0, &[]);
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
                (self.verify_plan.check_source, &package_checks)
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
        let legacy_attempt = ordinary == Some(None)
            && matches!(self.journal.all("intent", step, attempt).as_slice(), [intent]
                if ["checkPolicy", "policyDigest", "logs", "timeoutRetry"]
                    .iter()
                    .all(|field| intent.get(*field).is_none()));
        // The named child binds to its parent intent even when narrowing leaves the
        // parent with zero commands. The admitted batch records that empty parent.
        let named_only = legacy_count == 0 && named.is_some();
        if named_only {
            drop(candidate_lane.take());
        }
        let policy_digest = ((ordinary.is_some() && !legacy_attempt) || named_only).then(|| {
            let plans: Vec<_> = self
                .journal
                .events()
                .iter()
                .filter(|event| {
                    event["step"] == step
                        && matches!(
                            event["kind"].as_str(),
                            Some("integration plan" | "pre-review plan" | "named loop plan")
                        )
                })
                .cloned()
                .collect();
            sha256_hex(
                json!([
                    "ordinary candidate",
                    self.project.is_some(),
                    self.args.wave,
                    self.verify_plan.to_json(),
                    plans,
                    named.as_ref().map(|selection| &selection.event)
                ])
                .to_string(),
            )
        });
        let run = if let Some(lane) = candidate_lane {
            batch.run_on_candidate_lane_with_policy(
                lane,
                &mut self.journal,
                &self.check_paths,
                &self.verify_plan,
                pre_review
                    .as_ref()
                    .map_or(&[][..], |selection| selection.checks.as_slice()),
                policy_digest.as_deref(),
                |checkout| candidate_format::rebind_checkout(checkout, &tree),
                |staging| self.git.checkout_for_checks(&tree, staging),
            )
        } else if let Some(policy_digest) = &policy_digest {
            batch.run_candidate_admitted(
                &self.cfg.home,
                &mut self.journal,
                &self.check_paths,
                &self.verify_plan.project().cache,
                &self.verify_plan,
                pre_review
                    .as_ref()
                    .map_or(&[][..], |selection| selection.checks.as_slice()),
                policy_digest,
                ordinary.flatten(),
                |staging| self.git.checkout_for_checks(&tree, staging),
            )
        } else {
            batch.run_admitted(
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
            )
        };
        let (outcome, _) = self.infra(step, run)?;
        let (checkout, evidence) = match outcome {
            checks::CheckOutcome::Finished { checkout, evidence } => (checkout, evidence),
            checks::CheckOutcome::Unknown(why) => {
                self.halt_infra(step, format!("unknown outcome at {step}"), why);
                if ordinary.flatten().is_some() {
                    self.out.insert(
                        "next".into(),
                        json!("Recover the original evidence and resume the answered attempt, or close the run."),
                    );
                }
                return Err(Halt);
            }
        };
        let mut result = json!({ "ok": checks::passed(&evidence), "tree": tree, "checkout": checkout, "evidence": evidence });
        if !skipped_checks.is_empty() {
            result["skipped"] = json!(skipped_checks);
        }
        if let Some((plan, commands)) = integration {
            let receipts: Vec<_> = evidence
                .iter()
                .filter(|entry| entry["source"] == verify::levels::INTEGRATION_SOURCE)
                .cloned()
                .collect();
            let status =
                check_loop::integration_status(&plan, self.args.wave, commands.len(), &receipts);
            result["integration"] = json!({ "status": status, "plan": plan, "evidence": receipts });
        }
        if let Some(saved) = saved_done {
            if let Some(selected) = &named {
                let valid = check_loop::named_loop::validate_completed(
                    self,
                    step,
                    selected,
                    legacy_count,
                    &saved,
                );
                if valid.is_err() {
                    return self.infra(step, fail("Check timeout retry evidence is inconsistent."));
                }
                // Batch replay checked the parent rows. The named-loop validator checked
                // the remaining rows and the combined verdict against the child receipt.
                result["evidence"] = saved["evidence"].clone();
                result["ok"] = saved["ok"].clone();
                result["namedLoop"] = saved["namedLoop"].clone();
            }
            if saved != result {
                return self.infra(step, fail("Check timeout retry evidence is inconsistent."));
            }
        } else {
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
        }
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
        let attempt = self.run.attempt(&self.step);
        let records = read_check_records(
            &self.run.journal,
            &self.step,
            self.key.round,
            attempt,
            Some(self.key.tree),
        )?;
        let bound_seq = records.bound.and_then(|row| row["seq"].as_u64());
        verify_check_sources(&self.run.git, &self.run.journal, self.key, bound_seq, false)?;
        Ok(RrCheckSaved {
            binding: records.bound.map(|row| row["binding"].clone()),
            started: records.intent.is_some(),
            done: records.done.map(|row| row["result"].clone()),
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
        let candidate = super::worktree::rr_candidate_tree(
            &self.run.git,
            parent,
            tree,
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
