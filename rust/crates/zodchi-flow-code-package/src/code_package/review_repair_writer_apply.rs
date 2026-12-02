use super::review_repair_effects::{
    check_boundary, full_id, protected_before_exceptions, replace_files, sync_postimages,
    tree_entry, RrInput,
};
use super::review_repair_episode::{RrApplied, RrApplyKind, RrEpisodeId, RrReceiptId};
use super::review_repair_writer::{
    rr_writer_approved, rr_writer_binding, rr_writer_receipt, RrWriterBinding, RrWriterOutcome,
    RrWriterReceipt, RrWriterSource,
};
use super::*;
use std::collections::BTreeSet;

struct RrWriterApplyPlan {
    plan: patch::Plan,
    intent: RrReceiptId,
    writer_step: String,
    writer_seq: u64,
}

pub(super) struct RrWriterApplied {
    pub(super) tree: String,
    pub(super) done: RrReceiptId,
    intent: RrReceiptId,
    writer_step: String,
    writer_seq: u64,
    result: Value,
}

impl RrWriterApplied {
    pub(super) fn intent(&self) -> &RrReceiptId {
        &self.intent
    }

    pub(super) fn writer_source(&self) -> (&str, u64) {
        (&self.writer_step, self.writer_seq)
    }
}

pub(super) enum RrWriterApplyChain {
    Missing,
    Pending {
        intent: RrReceiptId,
        writer_step: String,
        writer_seq: u64,
        paths: Vec<String>,
    },
    Complete(RrWriterApplied),
    Conflict(GatewayError),
}

pub(super) fn rr_read_writer_apply(
    git: &Git,
    journal: &Journal,
    binding: &RrWriterBinding<'_>,
) -> RrWriterApplyChain {
    match classify_rr_writer_apply(git, journal, Some(binding)) {
        RrWriterApplyState::Fresh => RrWriterApplyChain::Missing,
        RrWriterApplyState::Pending(saved) => RrWriterApplyChain::Pending {
            intent: saved.intent,
            writer_step: saved.writer_step,
            writer_seq: saved.writer_seq,
            paths: saved.plan.after.keys().cloned().collect(),
        },
        RrWriterApplyState::Complete(saved) => RrWriterApplyChain::Complete(saved),
        RrWriterApplyState::Refused(error) => RrWriterApplyChain::Conflict(error),
        RrWriterApplyState::Reserved => unreachable!(),
    }
}

#[allow(clippy::large_enum_variant)]
enum RrWriterApplyState {
    Fresh,
    Pending(RrWriterApplyPlan),
    Complete(RrWriterApplied),
    Reserved,
    Refused(GatewayError),
}

pub(super) trait RrWriterApplyPort {
    fn parts(&mut self) -> (&Git, &mut Journal);
    fn owns(&mut self, binding: &RrWriterBinding<'_>, paths: &[String]) -> Result<()>;
    fn plan(&mut self, binding: &RrWriterBinding<'_>) -> Result<patch::Plan>;
}

pub(super) fn rr_reserved_apply_step(step: &str) -> bool {
    ["rr apply", "apply rr fix", "apply rr writer fallback"]
        .iter()
        .any(|prefix| {
            step == *prefix
                || step
                    .strip_prefix(*prefix)
                    .is_some_and(|s| s.starts_with(' '))
        })
}

fn bare(row: &Value) -> Value {
    let mut body = row.clone();
    if let Some(map) = body.as_object_mut() {
        map.remove("seq");
        map.remove("at");
    }
    body
}

fn marker(receipt: &RrWriterReceipt) -> Value {
    json!({ "bindingDigest": receipt.binding_digest, "turn": receipt.step,
        "attempt": receipt.attempt, "seq": receipt.id.seq, "digest": receipt.id.digest })
}

fn input<'a>(binding: &'a RrWriterBinding<'a>) -> RrInput<'a> {
    RrInput {
        parent: binding.parent,
        tree: binding.tree,
        repo_norm: binding.repo_norm,
        claimed: binding.claimed,
        source_step: &binding.step,
        source_seq: 0,
    }
}

fn validate_plan(git: &Git, binding: &RrWriterBinding<'_>, plan: &patch::Plan) -> Result<()> {
    full_id(git, binding.parent, "commit")?;
    full_id(git, binding.tree, "tree")?;
    if binding.apply_step == format!("rr apply {}", binding.round)
        && git.rev(&format!("{}^{{tree}}", binding.parent))? != binding.tree
    {
        return fail("Fallback tree differs from parent.");
    }
    if claims::norm(binding.repo_norm).ok().as_deref() != Some(binding.repo_norm) {
        return fail("Invalid repository identity.");
    }
    let mut identities = Vec::new();
    for path in binding.claimed.keys() {
        if !patch::plain(path) || claims::norm(path).ok().as_deref() != Some(path) {
            return fail("Invalid claim path.");
        }
        let folded = claims::fold(binding.repo_norm, path);
        if identities.iter().any(|other: &String| {
            other == &folded
                || other
                    .strip_prefix(folded.as_str())
                    .is_some_and(|s| s.starts_with('/'))
                || folded
                    .strip_prefix(other.as_str())
                    .is_some_and(|s| s.starts_with('/'))
        }) {
            return fail("Overlapping claim paths.");
        }
        identities.push(folded);
    }
    let keys: BTreeSet<_> = plan.writes.keys().cloned().collect();
    if plan.before.keys().cloned().collect::<BTreeSet<_>>() != keys
        || plan.after.keys().cloned().collect::<BTreeSet<_>>() != keys
        || plan.modes.keys().any(|p| !keys.contains(p))
    {
        return fail("Plan paths differ.");
    }
    let mut exec = Vec::new();
    for path in &keys {
        if binding.claimed.get(path) != Some(&false) {
            return fail("Write outside claim.");
        }
        let bytes = plan.writes[path]
            .as_ref()
            .ok_or_else(|| GatewayError("Deletion unsupported.".into()))?;
        let before = tree_entry(git, binding.tree, path)?;
        let id = match before {
            None => {
                if plan.modes.contains_key(path) {
                    return fail("Unexpected saved mode.");
                }
                None
            }
            Some((mode, kind, id)) if kind == "blob" && (mode == "100644" || mode == "100755") => {
                #[cfg(unix)]
                if !plan.modes.contains_key(path) {
                    return fail("Missing saved mode.");
                }
                if plan
                    .modes
                    .get(path)
                    .is_some_and(|bits| (bits & 0o100 != 0) != (mode == "100755"))
                {
                    return fail("Saved mode differs.");
                }
                if mode == "100755" {
                    exec.push(path.clone());
                }
                Some(id)
            }
            _ => return fail("Unsafe preimage."),
        };
        if plan.before[path] != id || plan.after[path] != Some(git.blob_of(bytes)?) {
            return fail("Plan image differs.");
        }
    }
    if plan.exec != exec {
        return fail("Executable list differs.");
    }
    Ok(())
}

fn prove_after(
    git: &Git,
    binding: &RrWriterBinding<'_>,
    plan: &patch::Plan,
    after: &str,
) -> Result<()> {
    full_id(git, after, "tree")?;
    for path in plan.after.keys() {
        let mode = if plan.exec.contains(path) {
            "100755"
        } else {
            "100644"
        };
        if tree_entry(git, after, path)?
            != Some((
                mode.into(),
                "blob".into(),
                plan.after[path].clone().unwrap_or_default(),
            ))
        {
            return fail("Postimage differs from tree.");
        }
    }
    if plan.after.is_empty() {
        if after != binding.tree {
            return fail("Empty plan changed tree.");
        }
    } else {
        let exclusions: Vec<_> = plan
            .after
            .keys()
            .map(|path| format!(":(exclude,literal){path}"))
            .collect();
        let mut args = vec![
            "diff-tree",
            "--quiet",
            "--exit-code",
            "-r",
            "--no-renames",
            binding.tree,
            after,
            "--",
        ];
        args.extend(exclusions.iter().map(String::as_str));
        if !git.output(&args, &[], None)?.status.success() {
            return fail("Changes outside plan.");
        }
    }
    Ok(())
}

fn classify_rr_writer_apply(
    git: &Git,
    journal: &Journal,
    binding: Option<&RrWriterBinding<'_>>,
) -> RrWriterApplyState {
    let Some(binding) = binding else {
        return if journal.events().iter().any(|e| {
            (rr_reserved_apply_step(e["step"].as_str().unwrap_or(""))
                && matches!(
                    e["kind"].as_str(),
                    Some("intent" | "done" | "rerun" | "waiting")
                ))
                || (e["kind"] == "intent" && e.get("rrWriter").is_some())
        }) {
            RrWriterApplyState::Reserved
        } else {
            RrWriterApplyState::Fresh
        };
    };
    let classify = || -> Result<RrWriterApplyState> {
        rr_writer_approved(journal, binding)?;
        if journal.attempt(&binding.apply_step) != 1 {
            return fail("Invalid apply attempt.");
        }
        let intents: Vec<_> = journal
            .events()
            .iter()
            .filter(|e| {
                e["kind"] == "intent"
                    && (e["step"] == binding.apply_step
                        || e["rrWriter"]["bindingDigest"] == binding.digest)
            })
            .collect();
        let dones: Vec<_> = journal
            .events()
            .iter()
            .filter(|e| e["kind"] == "done" && e["step"] == binding.apply_step)
            .collect();
        if intents.len() > 1 || dones.len() > 1 || (intents.is_empty() && !dones.is_empty()) {
            return fail("Conflicting apply records.");
        }
        let Some(event) = intents.first() else {
            return Ok(RrWriterApplyState::Fresh);
        };
        let name = format!("plans/{}.json", gateway::slug(&binding.apply_step));
        let raw = journal
            .read_value(&name)
            .ok_or_else(|| GatewayError("Missing plan artifact.".into()))?;
        let plan = patch::Plan::from_json(&raw)
            .ok_or_else(|| GatewayError("Invalid plan artifact.".into()))?;
        let seq = event["seq"].as_u64().unwrap_or(0);
        let writer_seq = event["rrWriter"]["seq"].as_u64().unwrap_or(0);
        let writers: Vec<_> = journal
            .events()
            .iter()
            .filter(|row| row["seq"] == writer_seq)
            .collect();
        if writers.len() != 1 || writer_seq >= seq {
            return fail("Invalid writer ordering.");
        }
        let writer = writers[0];
        let turn = writer["step"].as_str().unwrap_or("");
        let attempt = writer["attempt"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let receipt = rr_writer_receipt(journal, binding, turn, attempt, &writer["result"])?;
        let expected = json!({ "kind": "intent", "effect": "apply patch", "step": binding.apply_step,
            "round": binding.round, "attempt": 1, "plan": name, "digest": sha256_hex(raw.to_string()),
            "paths": plan.after.keys().collect::<Vec<_>>(), "claimAdded": [], "rrWriter": marker(&receipt) });
        if raw != plan.to_json() || bare(event) != expected {
            return fail("Invalid apply intent.");
        }
        validate_plan(git, binding, &plan)?;
        let intent = RrReceiptId {
            seq,
            digest: sha256_hex(expected.to_string()),
        };
        let pending = RrWriterApplyPlan {
            plan,
            intent,
            writer_step: receipt.step,
            writer_seq,
        };
        let Some(done) = dones.first() else {
            return Ok(RrWriterApplyState::Pending(pending));
        };
        let after = done["result"]["afterTree"].as_str().unwrap_or("");
        let result = result_body(binding, &pending, after);
        if done["seq"].as_u64().unwrap_or(0) <= seq
            || bare(done)
                != json!({ "kind": "done", "step": binding.apply_step,
                    "round": binding.round, "attempt": 1, "result": result })
        {
            return fail("Invalid apply completion.");
        }
        prove_after(git, binding, &pending.plan, after)?;
        Ok(RrWriterApplyState::Complete(RrWriterApplied {
            tree: after.to_string(),
            done: RrReceiptId {
                seq: done["seq"].as_u64().unwrap_or(0),
                digest: sha256_hex(result.to_string()),
            },
            intent: pending.intent,
            writer_step: pending.writer_step,
            writer_seq,
            result,
        }))
    };
    classify().unwrap_or_else(RrWriterApplyState::Refused)
}

fn result_body(binding: &RrWriterBinding<'_>, saved: &RrWriterApplyPlan, tree: &str) -> Value {
    json!({ "paths": saved.plan.after.keys().collect::<Vec<_>>(), "exec": saved.plan.exec,
        "claimAdded": [], "tree": binding.tree, "afterTree": tree,
        "intentSeq": saved.intent.seq, "intentDigest": saved.intent.digest })
}

pub(super) fn rr_apply_writer_effect(
    port: &mut impl RrWriterApplyPort,
    binding: &RrWriterBinding<'_>,
    offered: Option<&RrWriterReceipt>,
) -> Result<RrWriterApplied> {
    let state = {
        let (git, journal) = port.parts();
        classify_rr_writer_apply(git, journal, Some(binding))
    };
    let saved = match state {
        RrWriterApplyState::Complete(done) => return Ok(done),
        RrWriterApplyState::Refused(err) => return Err(err),
        RrWriterApplyState::Reserved => return fail("Reserved apply evidence."),
        RrWriterApplyState::Pending(saved) => saved,
        RrWriterApplyState::Fresh => {
            let offered = offered.ok_or_else(|| GatewayError("Missing writer receipt.".into()))?;
            {
                let (_, journal) = port.parts();
                let verified = rr_writer_receipt(
                    journal,
                    binding,
                    &offered.step,
                    offered.attempt,
                    &offered.result,
                )?;
                if marker(&verified) != marker(offered) {
                    return fail("Writer receipt differs.");
                }
            }
            port.owns(binding, &[])?;
            let plan = port.plan(binding)?;
            let (git, journal) = port.parts();
            validate_plan(git, binding, &plan)?;
            if !check_boundary(git, &input(binding), &plan)?.0 {
                return fail("Apply preimage differs.");
            }
            let raw = plan.to_json();
            let name = format!("plans/{}.json", gateway::slug(&binding.apply_step));
            let body = json!({ "kind": "intent", "effect": "apply patch", "step": binding.apply_step,
                "round": binding.round, "attempt": 1, "plan": name, "digest": sha256_hex(raw.to_string()),
                "paths": plan.after.keys().collect::<Vec<_>>(), "claimAdded": [], "rrWriter": marker(offered) });
            journal.write_value(&name, &raw)?;
            journal.append(body.clone())?;
            let seq = journal
                .events()
                .last()
                .and_then(|e| e["seq"].as_u64())
                .unwrap_or(0);
            cut(&format!("intent {}", binding.apply_step));
            RrWriterApplyPlan {
                plan,
                intent: RrReceiptId {
                    seq,
                    digest: sha256_hex(body.to_string()),
                },
                writer_step: offered.step.clone(),
                writer_seq: offered.id.seq,
            }
        }
    };
    let paths: Vec<_> = saved.plan.after.keys().cloned().collect();
    port.owns(binding, &paths)?;
    let (git, journal) = port.parts();
    let (before, after) = check_boundary(git, &input(binding), &saved.plan)?;
    if !after {
        if !before {
            return fail("Apply state is mixed or changed.");
        }
        replace_files(git, &saved.plan)?;
        if !check_boundary(git, &input(binding), &saved.plan)?.1 {
            return fail("Postimage differs.");
        }
    }
    sync_postimages(git, &saved.plan)?;
    let claimed: Vec<_> = binding.claimed.keys().cloned().collect();
    let mut exec = Vec::new();
    for path in &claimed {
        if tree_entry(git, binding.tree, path)?.is_some_and(|entry| entry.0 == "100755") {
            exec.push(path.clone());
        }
    }
    let tree = git.candidate_tree(binding.parent, &claimed, &exec, &journal.file("tmp"))?;
    prove_after(git, binding, &saved.plan, &tree)?;
    let result = result_body(binding, &saved, &tree);
    cut(&binding.apply_step);
    journal.append(
        json!({ "kind": "done", "step": binding.apply_step, "round": binding.round,
        "attempt": 1, "result": result }),
    )?;
    let seq = journal
        .events()
        .last()
        .and_then(|e| e["seq"].as_u64())
        .unwrap_or(0);
    Ok(RrWriterApplied {
        tree,
        done: RrReceiptId {
            seq,
            digest: sha256_hex(result.to_string()),
        },
        intent: saved.intent,
        writer_step: saved.writer_step,
        writer_seq: saved.writer_seq,
        result,
    })
}

fn fallback_applied(binding: &RrWriterBinding<'_>, applied: RrWriterApplied) -> RrApplied {
    RrApplied {
        episode: RrEpisodeId {
            kind: RrApplyKind::WriterFallback,
            round: binding.round,
            parent: binding.parent.into(),
            before_tree: binding.tree.into(),
            repo_norm: binding.repo_norm.into(),
            claimed: binding.claimed.clone(),
            source_step: applied.writer_step,
            source_seq: applied.writer_seq,
            intent: applied.intent,
            apply: applied.done,
        },
        tree: applied.tree,
    }
}

struct RunPort<'a> {
    run: &'a mut Run,
    patch: Option<&'a Patch>,
    writer_step: Option<&'a str>,
    stopped: bool,
}

impl RrWriterApplyPort for RunPort<'_> {
    fn parts(&mut self) -> (&Git, &mut Journal) {
        (&self.run.git, &mut self.run.journal)
    }

    fn owns(&mut self, binding: &RrWriterBinding<'_>, paths: &[String]) -> Result<()> {
        if self.run.owns(&binding.apply_step).is_err() {
            if let Some(next) = self.run.out.get_mut("next") {
                if let Some(message) = next.as_str() {
                    *next = if message.starts_with("Fix the cause, then resume:") {
                        json!(format!(
                            "Fix the ownership failure, restore the pinned branch if needed, then resume the original attempt: zodchi flow code-package --resume {}. The claim stays open.",
                            self.run.id
                        ))
                    } else {
                        json!(message.replace(
                            &format!("Nothing of {} was written.", binding.apply_step),
                            "This invocation made no further writes; earlier writes may still be present.",
                        ))
                    };
                }
            }
            self.stopped = true;
            return fail("Ownership could not be verified.");
        }
        let actual: BTreeSet<_> = self.run.claimed.iter().cloned().collect();
        let expected: BTreeSet<_> = binding.claimed.keys().cloned().collect();
        if self.run.head != binding.parent
            || self.run.args.repo_norm != binding.repo_norm
            || actual.len() != self.run.claimed.len()
            || actual != expected
            || paths
                .iter()
                .any(|p| protected_before_exceptions(&self.run.args, p))
        {
            return fail("Apply ownership or protection differs.");
        }
        Ok(())
    }

    fn plan(&mut self, binding: &RrWriterBinding<'_>) -> Result<patch::Plan> {
        let patch = self
            .patch
            .ok_or_else(|| GatewayError("Missing writer patch.".into()))?;
        if patch.status == "blocked" {
            let step = self.writer_step.unwrap_or(&binding.step);
            self.run.step = step.to_string();
            self.stopped = true;
            let _ = self.run.stop_blocked::<()>(step, binding.round, patch);
            return fail("Writer is blocked.");
        }
        if patch.changes.iter().any(|change| {
            !matches!(change.op.as_str(), "create" | "modify")
                || change.from.is_some()
                || binding.claimed.get(&change.path) != Some(&false)
                || protected_before_exceptions(&self.run.args, &change.path)
        }) {
            return fail("Unsupported or protected writer change.");
        }
        let planned = Git::with_preview(|| {
            patch::plan(
                &self.run.git,
                &self.run.args,
                &self.run.seed,
                patch,
                &self.run.claimed,
            )
        })?;
        planned.map_err(|refusal| {
            let detail = match refusal {
                Refusal::Outside(paths) | Refusal::Protected(paths) => paths.join(", "),
                Refusal::BadPath(why) | Refusal::Stale(why) | Refusal::EditConflict(why) => why,
            };
            GatewayError(detail)
        })
    }
}

impl Run {
    fn rr_apply_refusal<T>(&mut self, step: &str, round: u32, detail: &str) -> Step<T> {
        let body = json!({ "kind": "waiting", "reason": "rr apply refusal", "step": step,
            "round": round, "attempt": 1, "detail": detail });
        let saved = if self
            .journal
            .last_event()
            .is_some_and(|event| bare(event) == body)
        {
            Ok(())
        } else {
            self.journal.append(body.clone())
        };
        if let Err(error) = saved {
            self.keep_claim = true;
            self.out
                .insert("stoppedAt".into(), json!(format!("recovery at {step}")));
            self.out.insert("infra".into(), json!(error.0));
            return Err(Halt);
        }
        self.keep_claim = true;
        self.out.insert("status".into(), json!("waiting"));
        self.out
            .insert("stoppedAt".into(), json!(format!("recovery at {step}")));
        self.out.insert("infra".into(), json!(detail));
        if let Some(form) = super::review_repair_replies::rr_answer_form(&self.id, &body, 0, 0) {
            self.out.insert("answerForm".into(), form);
        }
        Err(Halt)
    }

    pub(super) fn rr_refuse_legacy_apply(&mut self, step: &str) -> Step<()> {
        if rr_reserved_apply_step(step) {
            self.keep_claim = true;
            self.out
                .insert("stoppedAt".into(), json!(format!("recovery at {step}")));
            self.out.insert(
                "infra".into(),
                json!("Repair apply requires episode-aware recovery."),
            );
            return Err(Halt);
        }
        Ok(())
    }

    pub(super) fn rr_refuse_legacy_recovery(&mut self) -> Step<()> {
        if matches!(
            classify_rr_writer_apply(&self.git, &self.journal, None),
            RrWriterApplyState::Reserved
        ) {
            self.keep_claim = true;
            self.out
                .insert("stoppedAt".into(), json!("repair apply recovery"));
            self.out.insert(
                "infra".into(),
                json!("Repair apply requires episode-aware recovery."),
            );
            return Err(Halt);
        }
        Ok(())
    }

    fn rr_apply_bound(
        &mut self,
        binding: &RrWriterBinding<'_>,
        turn: &RrWriterOutcome,
    ) -> Step<RrWriterApplied> {
        self.step = binding.apply_step.clone();
        let (patch, receipt, writer_step) = match turn {
            RrWriterOutcome::Answer { patch, receipt } => {
                (Some(patch), Some(receipt), Some(receipt.step.as_str()))
            }
            RrWriterOutcome::RecordedApply => (None, None, None),
        };
        let mut port = RunPort {
            run: self,
            patch,
            writer_step,
            stopped: false,
        };
        let result = rr_apply_writer_effect(&mut port, binding, receipt);
        let stopped = port.stopped;
        let applied = match result {
            Ok(applied) => applied,
            Err(_) if stopped => {
                self.keep_claim = true;
                return Err(Halt);
            }
            Err(error) => {
                return self.rr_apply_refusal(&binding.apply_step, binding.round, &error.0);
            }
        };
        self.replay_apply(&binding.apply_step, &applied.result)?;
        self.set_changed();
        Ok(applied)
    }

    pub(super) fn rr_apply_fallback(
        &mut self,
        round: u32,
        input: RrInput<'_>,
        source: &RrReceiptId,
        turn: &RrWriterOutcome,
    ) -> Step<RrApplied> {
        let binding = match rr_writer_binding(
            &self.journal,
            RrWriterSource::Fallback {
                round,
                input,
                source,
            },
        ) {
            Ok(binding) => binding,
            Err(error) => {
                return self.rr_apply_refusal(&format!("rr apply {round}"), round, &error.0);
            }
        };
        let applied = self.rr_apply_bound(&binding, turn)?;
        Ok(fallback_applied(&binding, applied))
    }

    pub(super) fn rr_apply_fix(
        &mut self,
        episode: &RrEpisodeId,
        number: u32,
        failed_tree: &str,
        failed: &RrReceiptId,
        turn: &RrWriterOutcome,
    ) -> Step<RrWriterApplied> {
        let binding = match rr_writer_binding(
            &self.journal,
            RrWriterSource::Fix {
                episode,
                number,
                failed_tree,
                failed,
            },
        ) {
            Ok(binding) => binding,
            Err(error) => {
                let step = super::review_repair_checks::rr_apply_fix_step(episode.round, number);
                return self.rr_apply_refusal(&step, episode.round, &error.0);
            }
        };
        self.rr_apply_bound(&binding, turn)
    }
}

#[cfg(test)]
#[path = "review_repair_writer_apply_tests.rs"]
mod tests;
