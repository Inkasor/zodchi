use super::review_repair_checks::{rr_apply_fix_step, rr_checks_step, rr_fix_step};
use super::review_repair_effects::{full_id, rr_apply_step, RrInput};
use super::review_repair_episode::{RrEpisodeId, RrReceiptId};
use super::*;
use std::collections::{BTreeMap, BTreeSet};

pub(super) enum RrWriterSource<'a> {
    Fix {
        episode: &'a RrEpisodeId,
        number: u32,
        failed_tree: &'a str,
        failed: &'a RrReceiptId,
    },
    Fallback {
        round: u32,
        input: RrInput<'a>,
        source: &'a RrReceiptId,
    },
}

pub(super) struct RrWriterBinding<'a> {
    pub(super) step: String,
    pub(super) apply_step: String,
    pub(super) round: u32,
    pub(super) parent: &'a str,
    pub(super) tree: &'a str,
    pub(super) repo_norm: &'a str,
    pub(super) claimed: BTreeMap<String, bool>,
    data: Value,
    pub(super) digest: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RrWriterGate {
    Fresh,
    Bound,
    RecordedApply,
}

pub(super) struct RrWriterReceipt {
    pub(super) step: String,
    pub(super) attempt: u32,
    pub(super) id: RrReceiptId,
    pub(super) result: Value,
    pub(super) binding_digest: String,
}

#[allow(clippy::large_enum_variant)]
pub(super) enum RrWriterOutcome {
    Answer {
        patch: Patch,
        receipt: RrWriterReceipt,
    },
    RecordedApply,
}

fn receipt_event<'a>(
    journal: &'a Journal,
    step: &str,
    round: u32,
    id: &RrReceiptId,
    first_attempt: bool,
) -> Result<&'a Value> {
    let rows: Vec<_> = journal
        .events()
        .iter()
        .filter(|event| event["seq"] == id.seq)
        .collect();
    if rows.len() != 1
        || rows[0]["kind"] != "done"
        || rows[0]["step"] != step
        || rows[0]["round"] != round
        || rows[0]["attempt"].as_u64().unwrap_or(0) == 0
        || (first_attempt && rows[0]["attempt"] != 1)
        || sha256_hex(rows[0]["result"].to_string()) != id.digest
    {
        return fail("Invalid repair writer source receipt.");
    }
    Ok(rows[0])
}

pub(super) fn rr_writer_binding<'a>(
    journal: &Journal,
    source: RrWriterSource<'a>,
) -> Result<RrWriterBinding<'a>> {
    let (prior_fixes, prior_limit) = match &source {
        RrWriterSource::Fix { number, failed, .. } => (number.saturating_sub(1), failed.seq),
        RrWriterSource::Fallback { .. } => (0, 0),
    };
    let (step, apply_step, round, parent, tree, repo_norm, claimed, source_data) = match source {
        RrWriterSource::Fix {
            episode,
            number,
            failed_tree,
            failed,
        } => {
            if episode.round == 0 || !(1..=3).contains(&number) {
                return fail("Invalid repair fix identity.");
            }
            let apply_step = rr_apply_step(episode.round);
            receipt_event(journal, &apply_step, episode.round, &episode.apply, true)?;
            let check_step = rr_checks_step(episode.round, number - 1);
            let check = receipt_event(journal, &check_step, episode.round, failed, true)?;
            let result = &check["result"];
            if failed.seq <= episode.apply.seq
                || result["tree"] != failed_tree
                || result["ok"] != false
                || result.get("refused").is_some()
                || result["evidence"].as_array().is_none_or(|rows| {
                    rows.is_empty() || rows.iter().any(|row| row.get("exitCode").is_none())
                })
            {
                return fail("Invalid failed repair check.");
            }
            (
                rr_fix_step(episode.round, number),
                rr_apply_fix_step(episode.round, number),
                episode.round,
                episode.parent.as_str(),
                failed_tree,
                episode.repo_norm.as_str(),
                &episode.claimed,
                json!({ "kind": "fix", "step": check_step, "seq": failed.seq, "digest": failed.digest,
                    "episodeApply": { "seq": episode.apply.seq, "digest": episode.apply.digest } }),
            )
        }
        RrWriterSource::Fallback {
            round,
            input,
            source,
        } => {
            if round == 0 || source.seq != input.source_seq {
                return fail("Invalid repair fallback identity.");
            }
            receipt_event(journal, input.source_step, round, source, false)?;
            (
                format!("rr writer fallback {round}"),
                rr_apply_step(round),
                round,
                input.parent,
                input.tree,
                input.repo_norm,
                input.claimed,
                json!({ "kind": "fallback", "step": input.source_step, "seq": source.seq, "digest": source.digest }),
            )
        }
    };
    let mut claimed = claimed.clone();
    for number in 1..=prior_fixes {
        let prior_step = rr_apply_fix_step(round, number);
        let intents = journal.all("intent", &prior_step, 1);
        let dones = journal.all("done", &prior_step, 1);
        if intents.len() != 1 || dones.len() != 1 {
            return fail("Missing prior repair apply evidence.");
        }
        let intent = intents[0];
        let done = dones[0];
        let intent_seq = intent["seq"].as_u64().unwrap_or(0);
        let done_seq = done["seq"].as_u64().unwrap_or(0);
        let mut intent_body = intent.clone();
        if let Some(object) = intent_body.as_object_mut() {
            object.remove("seq");
            object.remove("at");
        }
        let name = intent["plan"].as_str().unwrap_or("");
        let raw = journal
            .read_value(name)
            .ok_or_else(|| GatewayError("Missing plan artifact.".into()))?;
        let plan = patch::Plan::from_json(&raw)
            .ok_or_else(|| GatewayError("Invalid apply intent.".into()))?;
        let added = strings(&intent["claimAdded"]);
        let derived: Vec<_> = plan
            .after
            .keys()
            .filter(|path| !claimed.contains_key(*path))
            .cloned()
            .collect();
        if intent_seq == 0
            || done_seq <= intent_seq
            || done_seq >= prior_limit
            || intent["digest"] != sha256_hex(raw.to_string())
            || raw != plan.to_json()
            || done["result"]["intentSeq"] != intent_seq
            || done["result"]["intentDigest"] != sha256_hex(intent_body.to_string())
            || done["result"]["claimAdded"] != intent["claimAdded"]
            || intent["claimAdded"] != json!(derived)
            || added
                .iter()
                .any(|path| !plan.after.contains_key(path) || claimed.contains_key(path))
        {
            return fail("Invalid prior repair apply evidence.");
        }
        if !added.is_empty() {
            let approval_seq = intent["scopeApproval"]["seq"].as_u64().unwrap_or(0);
            let approvals: Vec<_> = journal
                .events()
                .iter()
                .filter(|row| {
                    row["kind"] == "rr writer scope approved" && row["seq"] == approval_seq
                })
                .collect();
            if approvals.len() != 1 || approval_seq >= intent_seq {
                return fail("Invalid prior repair scope evidence.");
            }
            let approval = approvals[0];
            let mut body = approval.clone();
            if let Some(object) = body.as_object_mut() {
                object.remove("seq");
                object.remove("at");
            }
            if approval["files"] != intent["claimAdded"]
                || approval["bindingDigest"] != intent["rrWriter"]["bindingDigest"]
                || intent["scopeApproval"]["digest"] != sha256_hex(body.to_string())
            {
                return fail("Invalid prior repair scope evidence.");
            }
        }
        claimed.extend(added.into_iter().map(|path| (path, false)));
    }
    let data = json!({ "step": step, "applyStep": apply_step, "round": round, "parent": parent,
        "tree": tree, "repoNorm": repo_norm, "claimed": claimed, "source": source_data });
    let digest = sha256_hex(data.to_string());
    Ok(RrWriterBinding {
        step,
        apply_step,
        round,
        parent,
        tree,
        repo_norm,
        claimed,
        data,
        digest,
    })
}

pub(super) fn rr_writer_gate(
    journal: &Journal,
    binding: &RrWriterBinding<'_>,
) -> Result<RrWriterGate> {
    rr_writer_gate_records(journal.events(), binding, &mut || {})
}

fn rr_writer_gate_records(
    records: &[Value],
    binding: &RrWriterBinding<'_>,
    visit: &mut dyn FnMut(),
) -> Result<RrWriterGate> {
    let mut bound = None;
    let mut applied = false;
    for event in records {
        visit();
        let step = event["step"].as_str().unwrap_or("");
        let kind = event["kind"].as_str().unwrap_or("");
        if step == binding.step && kind == "rr writer bound" {
            if bound.is_some()
                || event["round"] != binding.round
                || event["attempt"] != 1
                || event["binding"] != binding.data
                || event["digest"] != binding.digest
            {
                return fail("Conflicting repair writer binding.");
            }
            bound = event["seq"].as_u64();
            if bound.is_none()
                || bound.unwrap_or(0) <= binding.data["source"]["seq"].as_u64().unwrap_or(0)
            {
                return fail("Invalid repair writer sequence.");
            }
        } else if step == binding.apply_step && (kind == "intent" || kind == "done") {
            if bound.is_none()
                || event["round"] != binding.round
                || event["attempt"] != 1
                || event["seq"].as_u64().unwrap_or(0) <= bound.unwrap_or(0)
            {
                return fail("Unbound repair apply evidence.");
            }
            applied = true;
        } else if (step == binding.step
            || step.starts_with(&format!("{} continue ", binding.step))
            || step.strip_prefix("setup ") == Some(binding.step.as_str()))
            && matches!(
                kind,
                "writer prepared"
                    | "writer turn started"
                    | "intent"
                    | "submitted"
                    | "safety blocked"
                    | "done"
                    | "writer saved"
                    | "writer progress"
                    | "writer turn ended"
                    | "writer turn receipt"
                    | "writer turn warning"
            )
            && (bound.is_none() || event["seq"].as_u64().unwrap_or(0) <= bound.unwrap_or(0))
        {
            return fail("Unbound repair writer evidence.");
        }
    }
    Ok(if applied {
        RrWriterGate::RecordedApply
    } else if bound.is_some() {
        RrWriterGate::Bound
    } else {
        RrWriterGate::Fresh
    })
}

pub(super) fn rr_record_writer_binding(
    journal: &mut Journal,
    binding: &RrWriterBinding<'_>,
) -> Result<()> {
    if rr_writer_gate(journal, binding)? != RrWriterGate::Fresh {
        return fail("Repair writer already bound.");
    }
    journal.append(
        json!({ "kind": "rr writer bound", "step": binding.step, "round": binding.round,
        "attempt": 1, "binding": binding.data, "digest": binding.digest }),
    )
}

fn rr_verify_writer_baseline(
    git: &Git,
    parent: &str,
    tree: &str,
    claimed: &[String],
    exec: &[String],
    scratch: &Path,
) -> Result<()> {
    full_id(git, parent, "commit")?;
    full_id(git, tree, "tree")?;
    if git.rev("HEAD")? != parent {
        return fail("Repair writer baseline differs.");
    }
    let actual = super::worktree::rr_candidate_tree(git, parent, tree, claimed, exec, scratch)
        .map_err(|_| GatewayError("Repair writer baseline differs.".into()))?;
    if actual != tree {
        return fail("Repair writer baseline differs.");
    }
    Ok(())
}

pub(super) fn rr_verify_writer_snapshot(tree: &str, snapshot: &Value) -> Result<()> {
    if snapshot["tree"] != tree {
        return fail("Repair writer snapshot differs.");
    }
    Ok(())
}

fn valid_paths(binding: &RrWriterBinding<'_>, paths: &Value) -> Result<Vec<String>> {
    let rows = paths
        .as_array()
        .ok_or_else(|| GatewayError("Invalid repair scope.".into()))?;
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for row in rows {
        let path = row
            .as_str()
            .ok_or_else(|| GatewayError("Invalid repair scope path.".into()))?;
        if path.is_empty()
            || !patch::plain(path)
            || claims::norm(path).ok().as_deref() != Some(path)
            || !seen.insert(claims::fold(binding.repo_norm, path))
        {
            return fail("Invalid repair scope path.");
        }
        result.push(path.to_string());
    }
    if result.is_empty() {
        return fail("Empty repair scope.");
    }
    Ok(result)
}

fn valid_turn(binding: &RrWriterBinding<'_>, turn: &str) -> bool {
    turn == binding.step
        || turn
            .strip_prefix(&format!("{} continue ", binding.step))
            .is_some_and(|number| {
                number
                    .parse::<u32>()
                    .is_ok_and(|value| value > 0 && value.to_string() == number)
            })
}

pub(super) fn rr_writer_approved(
    journal: &Journal,
    binding: &RrWriterBinding<'_>,
) -> Result<Vec<String>> {
    rr_writer_approved_with(journal, binding, None)
}

fn rr_writer_approved_with(
    journal: &Journal,
    binding: &RrWriterBinding<'_>,
    prospective: Option<&Value>,
) -> Result<Vec<String>> {
    rr_writer_approved_records(journal.events(), binding, prospective, &mut || {})
}

fn rr_writer_approved_records(
    records: &[Value],
    binding: &RrWriterBinding<'_>,
    prospective: Option<&Value>,
    visit: &mut dyn FnMut(),
) -> Result<Vec<String>> {
    if rr_writer_gate_records(records, binding, visit)? == RrWriterGate::Fresh {
        return fail("Missing repair writer binding.");
    }
    let bound_seq = records
        .iter()
        .inspect(|_| visit())
        .find(|event| event["kind"] == "rr writer bound" && event["step"] == binding.step)
        .and_then(|event| event["seq"].as_u64())
        .unwrap_or(0);
    let mut waits = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    let mut by_seq = BTreeMap::new();
    for row in records {
        visit();
        if let Some(seq) = row["seq"].as_u64() {
            by_seq.entry(seq).or_insert_with(Vec::new).push(row);
        }
    }
    for event in records.iter().chain(prospective) {
        visit();
        if event["kind"] != "rr writer scope approved" || event["bindingDigest"] != binding.digest {
            continue;
        }
        let seq = event["waitingSeq"].as_u64().unwrap_or(0);
        let matches = by_seq.get(&seq).map(Vec::as_slice).unwrap_or_default();
        if event["step"] != binding.apply_step
            || event["round"] != binding.round
            || event["attempt"] != 1
            || seq <= bound_seq
            || seq >= event["seq"].as_u64().unwrap_or(0)
            || !waits.insert(seq)
            || matches.len() != 1
        {
            return fail("Invalid repair scope approval.");
        }
        visit();
        let wait = matches[0];
        if wait["kind"] != "waiting"
            || wait["reason"] != "rr writer scope"
            || wait["step"] != binding.apply_step
            || wait["round"] != binding.round
            || wait["attempt"] != 1
            || wait["writerStep"] != binding.step
            || wait["bindingDigest"] != binding.digest
            || wait["turn"]
                .as_str()
                .is_none_or(|turn| !valid_turn(binding, turn))
            || wait["writerAttempt"].as_u64().unwrap_or(0) == 0
            || wait["scope"] != event["files"]
        {
            return fail("Invalid repair scope wait.");
        }
        for path in valid_paths(binding, &event["files"])? {
            if seen.insert(path.clone()) {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

pub(super) fn checked_scope_answer(
    records: &[Value],
    wait: &Value,
    answer: &Value,
    visit: &mut dyn FnMut(),
) -> bool {
    let mut proof = || -> Result<()> {
        let rows: Vec<_> = records
            .iter()
            .inspect(|_| visit())
            .filter(|row| row["kind"] == "rr writer bound" && row["step"] == wait["writerStep"])
            .collect();
        if rows.len() != 1 {
            return fail("Invalid repair writer binding.");
        }
        visit();
        let row = rows[0];
        let data = &row["binding"];
        let string = |name: &str| -> Result<&str> {
            data[name]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid repair writer binding.".into()))
        };
        let round = data["round"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| GatewayError("Invalid repair writer round.".into()))?;
        let binding = RrWriterBinding {
            step: string("step")?.to_string(),
            apply_step: string("applyStep")?.to_string(),
            round,
            parent: string("parent")?,
            tree: string("tree")?,
            repo_norm: string("repoNorm")?,
            claimed: serde_json::from_value(data["claimed"].clone())
                .map_err(|_| GatewayError("Invalid repair writer claims.".into()))?,
            data: data.clone(),
            digest: sha256_hex(data.to_string()),
        };
        let turn = wait["turn"].as_str().unwrap_or("");
        let mut attempt = |step: &str| {
            1 + records
                .iter()
                .inspect(|_| visit())
                .filter(|row| row["kind"] == "rerun" && row["step"] == step)
                .count() as u64
        };
        let apply_attempt = attempt(&binding.apply_step);
        let writer_attempt = attempt(turn);
        if row["digest"] != binding.digest
            || wait["bindingDigest"] != binding.digest
            || rr_writer_gate_records(records, &binding, visit)? != RrWriterGate::Bound
            || apply_attempt != 1
            || wait["writerAttempt"] != writer_attempt
            || answer["waitingSeq"] != wait["seq"]
            || answer["files"] != wait["scope"]
        {
            return fail("Invalid repair scope binding.");
        }
        let mut attempts = BTreeMap::<&str, u64>::new();
        let mut previous = None;
        for event in records {
            visit();
            let kind = event["kind"].as_str().unwrap_or("");
            let step = event["step"].as_str().unwrap_or("");
            if kind == "rerun" {
                *attempts.entry(step).or_default() += 1;
            }
            if kind == "rr writer scope approved" && event["bindingDigest"] == binding.digest {
                let Some(prior): Option<&Value> = previous else {
                    return fail("Invalid repair scope admission.");
                };
                visit();
                let prior_turn = prior["turn"].as_str().unwrap_or("");
                if prior["kind"] != "waiting"
                    || prior["seq"] != event["waitingSeq"]
                    || prior["writerAttempt"] != 1 + attempts.get(prior_turn).copied().unwrap_or(0)
                    || 1 + attempts
                        .get(binding.apply_step.as_str())
                        .copied()
                        .unwrap_or(0)
                        != 1
                {
                    return fail("Invalid repair scope admission.");
                }
            }
            let state_event = match kind {
                "owner clarification"
                | "cleanup"
                | "cancel requested"
                | "remarks attached"
                | "writer thread"
                | "writer thread deletion"
                | "writer tool denied" => false,
                "scope allowed" => event["awaitingReply"] != true,
                "finished" => event["verdict"] != "closed",
                _ => true,
            };
            if state_event {
                previous = Some(event);
            }
        }
        rr_writer_approved_records(records, &binding, None, visit)?;
        Ok(())
    };
    proof().is_ok()
}

pub(super) fn rr_scope_reply(journal: &Journal, waiting: &Value, files: &Value) -> Result<Value> {
    if journal.last_event() != Some(waiting) || *files != waiting["scope"] {
        return fail("Repair scope wait differs.");
    }
    let rows: Vec<_> = journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "rr writer bound" && event["step"] == waiting["writerStep"]
        })
        .collect();
    if rows.len() != 1 {
        return fail("Invalid repair writer binding.");
    }
    let row = rows[0];
    let data = &row["binding"];
    let string = |name: &str| -> Result<&str> {
        data[name]
            .as_str()
            .ok_or_else(|| GatewayError("Invalid repair writer binding.".into()))
    };
    let claimed: BTreeMap<String, bool> = serde_json::from_value(data["claimed"].clone())
        .map_err(|_| GatewayError("Invalid repair writer claims.".into()))?;
    let round = data["round"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| GatewayError("Invalid repair writer round.".into()))?;
    let digest = sha256_hex(data.to_string());
    let binding = RrWriterBinding {
        step: string("step")?.to_string(),
        apply_step: string("applyStep")?.to_string(),
        round,
        parent: string("parent")?,
        tree: string("tree")?,
        repo_norm: string("repoNorm")?,
        claimed,
        data: data.clone(),
        digest,
    };
    let turn = waiting["turn"].as_str().unwrap_or("");
    if row["digest"] != binding.digest
        || waiting["bindingDigest"] != binding.digest
        || rr_writer_gate(journal, &binding)? != RrWriterGate::Bound
        || journal.attempt(&binding.apply_step) != 1
        || waiting["writerAttempt"] != journal.attempt(turn)
    {
        return fail("Invalid repair scope binding.");
    }
    let receipt = json!({ "kind": "rr writer scope approved", "step": binding.apply_step,
        "round": binding.round, "attempt": 1, "bindingDigest": binding.digest,
        "waitingSeq": waiting["seq"], "files": files });
    let mut prospective = receipt.clone();
    prospective["seq"] = json!(journal.events().len() + 1);
    rr_writer_approved_with(journal, &binding, Some(&prospective))?;
    Ok(receipt)
}

pub(super) fn rr_writer_receipt(
    journal: &Journal,
    binding: &RrWriterBinding<'_>,
    turn: &str,
    attempt: u32,
    result: &Value,
) -> Result<RrWriterReceipt> {
    if rr_writer_gate(journal, binding)? == RrWriterGate::Fresh || attempt == 0 {
        return fail("Missing repair writer binding.");
    }
    if !valid_turn(binding, turn)
        || (result["status"] == "more" && result["questions"].as_array().is_none_or(Vec::is_empty))
    {
        return fail("Nonterminal repair writer receipt.");
    }
    let bound_seq = journal
        .events()
        .iter()
        .find(|event| event["kind"] == "rr writer bound" && event["step"] == binding.step)
        .and_then(|event| event["seq"].as_u64())
        .unwrap_or(0);
    let rows: Vec<_> = journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "done" && event["step"] == turn && event["attempt"] == attempt
        })
        .collect();
    if rows.len() != 1
        || rows[0]["round"] != binding.round
        || rows[0]["result"] != *result
        || rows[0]["seq"].as_u64().unwrap_or(0) <= bound_seq
    {
        return fail("Invalid repair writer receipt.");
    }
    Ok(RrWriterReceipt {
        step: turn.to_string(),
        attempt,
        id: RrReceiptId {
            seq: rows[0]["seq"].as_u64().unwrap_or(0),
            digest: sha256_hex(result.to_string()),
        },
        result: result.clone(),
        binding_digest: binding.digest.clone(),
    })
}

impl Run {
    pub(super) fn rr_writer_evidence<T>(&mut self, step: &str, result: Result<T>) -> Step<T> {
        result.map_err(|error| {
            self.halt_infra(step, format!("repair evidence at {step}"), error.0);
            self.out.insert(
                "next".into(),
                json!("Inspect the saved repair evidence; the claim remains open."),
            );
            Halt
        })
    }

    pub(super) fn rr_writer_verify(&mut self, binding: &RrWriterBinding<'_>) -> Step<()> {
        if self.owns(&binding.step).is_err() {
            self.keep_claim = true;
            self.out.insert(
                "next".into(),
                json!("Inspect the saved repair evidence; the claim remains open."),
            );
            return Err(Halt);
        }
        let keys: BTreeSet<_> = self.claimed.iter().cloned().collect();
        let expected: BTreeSet<_> = binding.claimed.keys().cloned().collect();
        let result = if self.head != binding.parent
            || self.args.repo_norm != binding.repo_norm
            || keys.len() != self.claimed.len()
            || keys != expected
        {
            fail("Repair writer ownership differs.")
        } else {
            rr_verify_writer_baseline(
                &self.git,
                binding.parent,
                binding.tree,
                &self.claimed,
                &self.exec,
                &self.journal.file("tmp"),
            )
        };
        self.rr_writer_evidence(&binding.step, result)
    }

    pub(super) fn rr_writer_scope_wait<T>(
        &mut self,
        binding: &RrWriterBinding<'_>,
        turn: &str,
        paths: &[String],
    ) -> Step<T> {
        let mut canonical = paths.to_vec();
        canonical.sort();
        let paths = canonical.as_slice();
        let valid = valid_paths(binding, &json!(paths));
        self.rr_writer_evidence(&binding.step, valid)?;
        if !valid_turn(binding, turn) {
            return self.rr_writer_evidence(&binding.step, fail("Invalid repair writer turn."));
        }
        let attempt = self.attempt(turn);
        let existing = self.journal.events().iter().any(|event| {
            event["kind"] == "waiting"
                && event["reason"] == "rr writer scope"
                && event["step"] == binding.apply_step
                && event["round"] == binding.round
                && event["attempt"] == 1
                && event["writerStep"] == binding.step
                && event["bindingDigest"] == binding.digest
                && event["turn"] == turn
                && event["writerAttempt"] == attempt
                && event["scope"] == json!(paths)
                && !self.journal.events().iter().any(|approval| {
                    approval["kind"] == "rr writer scope approved"
                        && approval["waitingSeq"] == event["seq"]
                        && approval["bindingDigest"] == binding.digest
                })
        });
        if !existing {
            let saved =
                self.journal
                    .append(json!({ "kind": "waiting", "reason": "rr writer scope",
                "step": binding.apply_step, "round": binding.round, "attempt": 1,
                "writerStep": binding.step, "turn": turn, "writerAttempt": attempt,
                "bindingDigest": binding.digest, "scope": paths }));
            self.rr_writer_evidence(&binding.step, saved)?;
        }
        self.keep_claim = true;
        self.out.insert("status".into(), json!("waiting"));
        self.out
            .insert("stoppedAt".into(), json!("rr writer scope"));
        self.out.insert("scope".into(), json!(paths));
        self.out.insert(
            "question".into(),
            json!(format!(
                "Repair writer requested additional paths: {}",
                paths.join(", ")
            )),
        );
        Err(Halt)
    }

    pub(super) fn rr_writer_turn(
        &mut self,
        source: RrWriterSource<'_>,
        template: &str,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
    ) -> Step<RrWriterOutcome> {
        let binding = rr_writer_binding(&self.journal, source);
        let binding = self.rr_writer_evidence("rr writer", binding)?;
        let gate = rr_writer_gate(&self.journal, &binding);
        let gate = self.rr_writer_evidence(&binding.step, gate)?;
        if gate == RrWriterGate::RecordedApply {
            return Ok(RrWriterOutcome::RecordedApply);
        }
        self.rr_writer_verify(&binding)?;
        if gate == RrWriterGate::Fresh {
            let recorded = rr_record_writer_binding(&mut self.journal, &binding);
            self.rr_writer_evidence(&binding.step, recorded)?;
        }
        let (patch, receipt) = self.writer_turn_with_repair(
            &binding.step,
            binding.round,
            template,
            vars,
            extra,
            Some(binding.tree),
            None,
            Some(&binding),
        )?;
        let receipt = self.rr_writer_evidence(
            &binding.step,
            receipt.ok_or_else(|| GatewayError("Missing repair writer receipt.".into())),
        )?;
        Ok(RrWriterOutcome::Answer { patch, receipt })
    }
}

#[cfg(test)]
#[path = "review_repair_writer_tests.rs"]
mod tests;
