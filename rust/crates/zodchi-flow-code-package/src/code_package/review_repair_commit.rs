use self::review_repair_inspect::{RrPublication, RrPublicationProof};
use super::review_repair_checks::{
    rr_apply_fix_step, rr_checks_step, rr_commit_step, rr_read_check_chain, RrCheckChain,
    RrCheckReceipt,
};
use super::review_repair_effects::rr_apply_step;
use super::review_repair_episode::{commit_destination, rr_commit_object_type as object_type};
use super::review_repair_episode::{
    direct_ref, initial_anchor, matches_transition, reflog_rows, transition,
};
use super::review_repair_episode::{RrApplyKind, RrChecked, RrEpisodeId, RrReceiptId};
use super::review_repair_pin::{rr_inspect_pin, rr_pin, RrPinKey, RrPinKind};
use super::*;

pub(super) struct RrCommitted {
    pub(super) commit: String,
    pub(super) tree: String,
    pub(super) receipt: Value,
    confirmation: RrConfirmBasis,
}

struct RrConfirmBasis {
    destination: std::path::PathBuf,
    journal_dir: std::path::PathBuf,
    round: u32,
    before_tree: String,
    checked_tree: String,
    commit: String,
    checks: Value,
    check: RrReceiptId,
    publication: RrReceiptId,
}

struct RrCommitInput<'a> {
    round: u32,
    head: &'a str,
    branch: &'a str,
    repo_norm: &'a str,
    claimed: &'a [String],
    exec: &'a [String],
    isolated: bool,
    message: &'a str,
}

trait RrCommitPort {
    fn parts(&mut self) -> (&Git, Option<&Git>, &mut Journal);
    fn owns(&mut self, step: &str) -> Result<()>;
    fn index_paths(&self, parent: &str, made: &str) -> Result<Vec<String>>;
}

fn id(id: &RrReceiptId) -> Value {
    json!({ "seq": id.seq, "digest": id.digest })
}

fn seq(event: &Value) -> u64 {
    event["seq"].as_u64().unwrap_or(0)
}

fn admit(journal: &Journal, input: &RrCommitInput<'_>, checked: &RrChecked) -> Result<()> {
    let proof = checked.proof();
    let episode = &proof.episode;
    let step = rr_checks_step(input.round, proof.fixes_used);
    if input.round == 0
        || !input.branch.starts_with("refs/heads/")
        || episode.round != input.round
        || episode.repo_norm != input.repo_norm
        || checked.before_tree != episode.before_tree
        || checked.fixes_used != proof.fixes_used
        || proof.fixes_used > 3
        || proof.check_step != step
        || proof.check_attempt != 1
        || journal.attempt(&step) != 1
        || checked.checks["tree"] != proof.tree
        || checked.checks["ok"] != true
        || checked.checks.get("refused").is_some()
        || sha256_hex(checked.checks.to_string()) != proof.check.digest
        || (proof.fixes_used == 0) != proof.last_fix.is_none()
    {
        return fail("Invalid checked repair proof.");
    }
    let evidence = checked.checks["evidence"]
        .as_array()
        .ok_or_else(|| GatewayError("Missing repair evidence.".into()))?;
    let events = journal.events();
    let source = |source_step: &str, receipt: &RrReceiptId| {
        events
            .iter()
            .filter(|event| {
                event["kind"] == "done"
                    && event["step"] == source_step
                    && event["round"] == input.round
                    && event["attempt"] == 1
                    && seq(event) == receipt.seq
                    && sha256_hex(event["result"].to_string()) == receipt.digest
            })
            .count()
            == 1
    };
    if episode.source_seq == 0
        || episode.source_seq >= episode.intent.seq
        || episode.intent.seq >= episode.apply.seq
        || events
            .iter()
            .filter(|event| {
                event["kind"] == "done"
                    && event["step"] == episode.source_step
                    && event["round"] == input.round
                    && seq(event) == episode.source_seq
            })
            .count()
            != 1
        || !source(&rr_apply_step(input.round), &episode.apply)
        || proof.last_fix.as_ref().is_some_and(|fix| {
            fix.seq <= episode.apply.seq
                || !source(&rr_apply_fix_step(input.round, proof.fixes_used), fix)
        })
    {
        return fail("Missing repair source receipt.");
    }
    let binding = json!({
        "step": step, "round": input.round, "fixesUsed": proof.fixes_used,
        "parent": episode.parent, "tree": proof.tree, "apply": id(&episode.apply),
        "fix": proof.last_fix.as_ref().map(id),
    });
    let mut bound = None;
    let mut intent = None;
    let mut done = None;
    for event in events.iter().filter(|event| event["step"] == step) {
        let kind = event["kind"].as_str().unwrap_or("");
        if !matches!(kind, "rr check bound" | "intent" | "done") {
            continue;
        }
        if event["round"] != input.round || event["attempt"] != 1 || seq(event) == 0 {
            return fail("Invalid repair check record.");
        }
        let slot = match kind {
            "rr check bound" => &mut bound,
            "intent" => &mut intent,
            _ => &mut done,
        };
        if slot.replace(event).is_some() {
            return fail("Duplicate repair check record.");
        }
    }
    let bound = bound.ok_or_else(|| GatewayError("Missing repair binding.".into()))?;
    let done = done.ok_or_else(|| GatewayError("Missing repair check.".into()))?;
    let previous = proof.last_fix.as_ref().unwrap_or(&episode.apply).seq;
    if bound["binding"] != binding
        || bound["digest"] != sha256_hex(binding.to_string())
        || seq(bound) <= previous
        || seq(done) <= seq(bound)
        || seq(done) != proof.check.seq
        || done["result"] != checked.checks
    {
        return fail("Repair check binding differs.");
    }
    if evidence.is_empty() {
        if intent.is_some() {
            return fail("Unexpected empty check intent.");
        }
    } else {
        let intent = intent.ok_or_else(|| GatewayError("Missing check intent.".into()))?;
        if intent["effect"] != "run checks"
            || intent["tree"] != proof.tree
            || intent["digest"] != sha256_hex(proof.tree.as_bytes())
            || seq(intent) <= seq(bound)
            || seq(intent) >= seq(done)
            || evidence.iter().any(|row| row.get("exitCode").is_none())
            || !checks::passed(evidence)
        {
            return fail("Invalid repair check evidence.");
        }
    }
    Ok(())
}

fn verify_commit(git: &Git, commit: &str, parent: &str, tree: &str) -> Result<()> {
    object_type(git, commit, "commit")?;
    object_type(git, tree, "tree")?;
    let output = git.output(
        &["--no-replace-objects", "cat-file", "commit", commit],
        &[],
        None,
    )?;
    if !output.status.success() {
        return fail("Cannot read repair commit.");
    }
    let end = output
        .stdout
        .windows(2)
        .position(|bytes| bytes == b"\n\n")
        .ok_or_else(|| GatewayError("Missing commit header separator.".into()))?;
    let mut lines = output.stdout[..end].split(|byte| *byte == b'\n');
    let tree_line = format!("tree {tree}");
    let parent_line = format!("parent {parent}");
    if lines.next() != Some(tree_line.as_bytes())
        || lines.next() != Some(parent_line.as_bytes())
        || lines.any(|line| line.starts_with(b"tree ") || line.starts_with(b"parent "))
    {
        return fail("Repair commit headers differ.");
    }
    Ok(())
}

struct RecordedAdvance {
    parent: String,
    commit: String,
    marker: String,
    done_seq: u64,
}

fn recorded_advance(
    git: &Git,
    journal: &Journal,
    branch: &str,
    row: &Value,
    label: &str,
    run_id: &str,
) -> Result<RecordedAdvance> {
    let round = row["round"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or_else(|| GatewayError("Invalid later commit round.".into()))?;
    let step = row["step"]
        .as_str()
        .ok_or_else(|| GatewayError("Invalid later commit step.".into()))?;
    let parent = row["result"]["parent"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing later commit parent.".into()))?;
    let commit = row["result"]["commit"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing later commit.".into()))?;
    let tree = row["result"]["tree"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing later commit tree.".into()))?;
    let intents: Vec<_> = journal
        .events()
        .iter()
        .filter(|event| {
            event["kind"] == "intent"
                && event["step"] == step
                && event["round"] == round
                && event["attempt"] == row["attempt"]
                && seq(event) > 0
                && seq(event) < seq(row)
        })
        .collect();
    let [intent] = intents.as_slice() else {
        return fail("Invalid later commit intent.");
    };
    let marker = if step == format!("rr commit {round}") {
        let binding = &intent["binding"];
        let check = &binding["check"];
        let checks: Vec<_> = journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "done"
                    && event["step"] == check["step"]
                    && event["seq"] == check["seq"]
                    && event["round"] == round
                    && event["attempt"] == check["attempt"]
            })
            .collect();
        let [checked] = checks.as_slice() else {
            return fail("Invalid later repair check.");
        };
        let round_number =
            u32::try_from(round).map_err(|_| GatewayError("Invalid later repair round.".into()))?;
        let fixes = check["fixesUsed"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| GatewayError("Invalid later repair allowance.".into()))?;
        let RrCheckChain::Complete(proved) =
            rr_read_check_chain(git, journal, round_number, fixes, parent)
        else {
            return fail("Later repair check chain is not complete.");
        };
        if intent["effect"] != "rr commit"
            || binding["mode"] != "branch"
            || binding["branch"] != branch
            || binding["ref"] != branch
            || binding["old"] != parent
            || binding["commit"] != commit
            || binding["tree"] != tree
            || binding["episode"]["parent"] != parent
            || binding["episode"]["round"] != round
            || intent["digest"] != sha256_hex(binding.to_string())
            || row["result"]["intentSeq"] != intent["seq"]
            || row["result"]["intentDigest"] != intent["digest"]
            || check["digest"] != sha256_hex(checked["result"].to_string())
            || checked["result"]["tree"] != tree
            || checked["result"]["ok"] != true
            || proved.done().seq != seq(checked)
            || proved.done().digest != check["digest"].as_str().unwrap_or("")
            || proved.binding().tree != tree
            || seq(checked) >= seq(intent)
        {
            return fail("Invalid later repair publication.");
        }
        format!(
            "zodchi rr {run_id} {} {}",
            seq(intent),
            intent["digest"].as_str().unwrap_or("")
        )
    } else {
        let ordinary = step == format!("commit {round}")
            || (step.starts_with(&format!("privacy {round}.")) && step.ends_with(" commit"));
        let message = intent["message"]
            .as_str()
            .ok_or_else(|| GatewayError("Missing later commit message.".into()))?;
        let made = journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "made"
                    && event["step"] == step
                    && event["round"] == round
                    && event["attempt"] == row["attempt"]
                    && event["commit"] == commit
                    && seq(event) > seq(intent)
                    && seq(event) < seq(row)
            })
            .count();
        if !ordinary
            || intent["effect"] != "commit"
            || intent["parent"] != parent
            || intent["tree"] != tree
            || intent["ref"] != branch
            || intent["digest"] != sha256_hex(format!("{parent}{tree}{message}"))
            || made != 1
        {
            return fail("Invalid later ordinary commit.");
        }
        format!("zodchi flow {label}: round {round}")
    };
    verify_commit(git, commit, parent, tree)?;
    Ok(RecordedAdvance {
        parent: parent.to_string(),
        commit: commit.to_string(),
        marker,
        done_seq: seq(row),
    })
}

/// A later tip is replayable only when every intervening ref transition is a
/// completed journaled commit following an explicit owner continuation.
#[allow(clippy::too_many_arguments)]
fn prove_later_history(
    git: &Git,
    journal: &Journal,
    branch: &str,
    anchor: &str,
    origin: Option<(&str, &str)>,
    done_seq: u64,
    round: u32,
) -> Result<()> {
    let tip =
        direct_ref(git, branch)?.ok_or_else(|| GatewayError("Missing repair branch.".into()))?;
    if tip == anchor {
        return Ok(());
    }
    let run = journal
        .read_value("run.json")
        .ok_or_else(|| GatewayError("Missing repair run.".into()))?;
    let label = run["inputs"]["args"]["label"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing package label.".into()))?;
    let run_id = journal
        .dir
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| GatewayError("Invalid run identity.".into()))?;
    let mut current = anchor.to_string();
    let mut cursor = done_seq;
    let mut chain = Vec::new();
    while current != tip {
        let candidates: Vec<_> = journal
            .events()
            .iter()
            .filter(|row| {
                row["kind"] == "done"
                    && seq(row) > cursor
                    && row["round"].as_u64().is_some_and(|n| n > u64::from(round))
                    && row["result"]["parent"] == current
                    && row["result"]["commit"]
                        .as_str()
                        .is_some_and(|commit| commit != current)
                    && row["step"].as_str().is_some_and(|step| {
                        step.starts_with("commit ")
                            || (step.starts_with("privacy ") && step.ends_with(" commit"))
                            || (step.starts_with("rr commit ") && row["result"]["ref"] == branch)
                    })
            })
            .collect();
        let [row] = candidates.as_slice() else {
            return fail("Later branch history is missing or ambiguous.");
        };
        let advance = recorded_advance(git, journal, branch, row, label, run_id)?;
        current.clone_from(&advance.commit);
        cursor = advance.done_seq;
        chain.push(advance);
        if chain.len() > journal.events().len() {
            return fail("Invalid later branch history.");
        }
    }
    let first = chain
        .first()
        .ok_or_else(|| GatewayError("Missing later branch transition.".into()))?;
    let publication = journal
        .events()
        .iter()
        .find(|row| {
            row["kind"] == "done" && row["step"] == rr_commit_step(round) && seq(row) == done_seq
        })
        .ok_or_else(|| GatewayError("Missing completed repair publication.".into()))?;
    let authorized = journal.events().iter().any(|answer| {
        answer["kind"] == "rerun"
            && matches!(answer["ownerAnswer"].as_str(), Some("continue" | "expert"))
            && answer["round"]
                .as_u64()
                .is_none_or(|n| n == u64::from(round))
            && seq(answer) > done_seq
            && seq(answer) < first.done_seq
            && journal.events().iter().any(|wait| {
                wait["kind"] == "waiting"
                    && wait["step"] == answer["step"]
                    && wait["round"] == round
                    && seq(wait) > done_seq
                    && seq(wait) < seq(answer)
                    && match answer["ownerAnswer"].as_str() {
                        Some("continue") => {
                            wait["reason"] == NOT_CONVERGING
                                && wait["options"]
                                    .as_array()
                                    .is_some_and(|options| options.contains(&json!("continue")))
                        }
                        Some("expert") => {
                            wait["reason"] == REVIEW_ROUND_LIMIT
                                && answer["answerType"] == REVIEW_ROUND_LIMIT
                        }
                        _ => false,
                    }
                    && journal.events().iter().any(|pin| {
                        pin["kind"] == "rr owner pin"
                            && pin["round"] == round
                            && pin["input"]["candidate"] == publication["result"]["commit"]
                            && pin["input"]["tree"] == publication["result"]["tree"]
                            && pin["digest"] == sha256_hex(pin["input"].to_string())
                            && seq(pin) > done_seq
                            && seq(pin) < seq(wait)
                    })
            })
    });
    if !authorized {
        return fail("Later branch history has no owner continuation.");
    }
    let rows = reflog_rows(git, branch)?;
    let origin_index = if let Some((parent, marker)) = origin {
        let origins: Vec<_> = rows
            .iter()
            .enumerate()
            .filter_map(
                |(index, row)| match matches_transition(row, parent, anchor, marker) {
                    Ok(true) => Some(Ok(index)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                },
            )
            .collect::<Result<Vec<_>>>()?;
        let [index] = origins.as_slice() else {
            return fail("Missing or duplicate branch origin transition.");
        };
        *index
    } else {
        let origins: Vec<_> = journal
            .events()
            .iter()
            .filter(|row| {
                row["kind"] == "done"
                    && row["result"]["commit"] == anchor
                    && seq(row) < done_seq
                    && row["step"].as_str().is_some_and(|step| {
                        step.starts_with("commit ")
                            || (step.starts_with("privacy ") && step.ends_with(" commit"))
                    })
            })
            .collect();
        if let [row] = origins.as_slice() {
            let prior = recorded_advance(git, journal, branch, row, label, run_id)?;
            let matching: Vec<_> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| {
                    match matches_transition(row, &prior.parent, anchor, &prior.marker) {
                        Ok(true) => Some(Ok(index)),
                        Ok(false) => None,
                        Err(error) => Some(Err(error)),
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            let [index] = matching.as_slice() else {
                return fail("Missing or duplicate branch origin transition.");
            };
            *index
        } else if origins.is_empty() && run["seed"] == anchor {
            let matching: Vec<_> = rows
                .iter()
                .enumerate()
                .filter_map(|(index, row)| match initial_anchor(row, anchor) {
                    Ok(true) => Some(Ok(index)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                })
                .collect::<Result<Vec<_>>>()?;
            let [index] = matching.as_slice() else {
                return fail("Missing or ambiguous seed branch origin.");
            };
            *index
        } else {
            return fail("Missing unambiguous branch origin.");
        }
    };
    let tail = &rows[origin_index + 1..];
    if tail.len() != chain.len() {
        return fail("Branch reflog has unrecorded later transitions.");
    }
    for (row, advance) in tail.iter().zip(&chain) {
        if !matches_transition(row, &advance.parent, &advance.commit, &advance.marker)? {
            return fail("Branch reflog differs from recorded continuation.");
        }
    }
    Ok(())
}

fn live_gate(
    port: &mut impl RrCommitPort,
    input: &RrCommitInput<'_>,
    checked: &RrChecked,
    step: &str,
) -> Result<()> {
    port.owns(step)?;
    let (git, _, journal) = port.parts();
    let parent = &checked.proof().episode.parent;
    if input.head != parent.as_str()
        || git.branch()?.as_deref() != Some(input.branch)
        || git.rev("HEAD")? != *parent
        || super::worktree::rr_candidate_tree(
            git,
            parent,
            &checked.proof().tree,
            input.claimed,
            input.exec,
            &journal.file("tmp"),
        )? != checked.proof().tree
    {
        return fail("Repair candidate changed.");
    }
    Ok(())
}

fn rr_commit_effect(
    port: &mut impl RrCommitPort,
    input: &RrCommitInput<'_>,
    checked: &RrChecked,
) -> Result<RrCommitted> {
    let proof = checked.proof();
    let episode = &proof.episode;
    let parent = &episode.parent;
    let tree = &proof.tree;
    let step = rr_commit_step(input.round);
    let (intent, plan, done, root, run_id, pin_ref) = {
        let (stage, project, journal) = port.parts();
        admit(journal, input, checked)?;
        let destination = if input.isolated {
            project.ok_or_else(|| GatewayError("Missing isolated destination.".into()))?
        } else {
            stage
        };
        let (root, run_id, pin_ref) = commit_destination(
            stage,
            destination,
            journal,
            parent,
            &episode.before_tree,
            input.round,
        )?;
        let RrCommitRecords { intent, plan, done } =
            read_commit_records(journal, &step, input.round)?;
        (intent, plan, done, root, run_id, pin_ref)
    };
    let unchanged = *tree == episode.before_tree;
    let mut paths = input.claimed.to_vec();
    paths.sort();
    paths.dedup();
    let mut exec = input.exec.to_vec();
    exec.sort();
    exec.dedup();
    let reference = if unchanged {
        None
    } else if input.isolated {
        Some(pin_ref.as_str())
    } else {
        Some(input.branch)
    };
    let old = if input.isolated && !unchanged {
        None
    } else {
        Some(parent.as_str())
    };
    let binding = RrCommitBinding {
        root: &root,
        branch: input.branch,
        reference,
        old,
        isolated: input.isolated,
        message: input.message,
        claimed: &paths,
        exec: &exec,
        episode,
        tree,
        check: &proof.check,
        last_fix: proof.last_fix.as_ref(),
        fixes_used: proof.fixes_used,
    };
    let (current, pin_published, pin_exists) = {
        let (stage, project, journal) = port.parts();
        let current = direct_ref(stage, input.branch)?;
        let destination = if input.isolated {
            project.unwrap()
        } else {
            stage
        };
        let pin = direct_ref(destination, &pin_ref)?;
        let pin_step = format!("rr pin isolated {}", input.round);
        let pin_records = journal
            .events()
            .iter()
            .any(|e| e["step"] == pin_step && (e["kind"] == "intent" || e["kind"] == "done"));
        (current, pin.is_some(), pin.is_some() || pin_records)
    };
    if current.is_none()
        || (unchanged
            && (pin_exists || (current.as_deref() != Some(parent.as_str()) && done.is_none())))
        || (input.isolated && current.as_deref() != Some(parent.as_str()) && done.is_none())
        || (intent.is_none() && (current.as_deref() != Some(parent.as_str()) || pin_exists))
    {
        return fail("Unrecorded repair publication.");
    }
    let mut made = if unchanged {
        Some(parent.clone())
    } else if input.isolated {
        None
    } else {
        intent
            .as_ref()
            .and_then(|e| e["binding"]["commit"].as_str())
            .map(str::to_string)
    };
    if let Some(saved) = &intent {
        binding.verify_intent(saved, made.as_deref())?;
    }
    if !input.isolated && !unchanged {
        if let Some(commit) = &made {
            let (git, _, _) = port.parts();
            verify_commit(git, commit, parent, tree)?;
        } else if intent.is_some() {
            return fail("Missing recorded commit.");
        }
    }
    let published = if unchanged {
        false
    } else if input.isolated {
        pin_published
    } else {
        let commit = made.as_deref();
        if current.as_deref() == Some(parent.as_str()) {
            false
        } else if (current.as_deref() == commit && intent.is_some()) || done.is_some() {
            true
        } else {
            return fail("Repair branch moved.");
        }
    };
    if done.is_none() && !published {
        live_gate(port, input, checked, &step)?;
    }
    if made.is_none() && !input.isolated {
        let (git, _, _) = port.parts();
        object_type(git, tree, "tree")?;
        let value = git.run_env(
            &[
                "--no-replace-objects",
                "commit-tree",
                tree,
                "-p",
                parent,
                "--no-gpg-sign",
                "-F",
                "-",
            ],
            &[],
            Some(input.message.as_bytes()),
        )?;
        made = Some(value.trim().to_string());
        verify_commit(git, made.as_deref().unwrap(), parent, tree)?;
    }
    let intent = if let Some(saved) = intent {
        saved
    } else {
        let bound = binding.body(made.as_deref());
        let digest = sha256_hex(bound.to_string());
        cut(&format!("before intent {step}"));
        let (_, _, journal) = port.parts();
        journal.append(json!({ "kind": "intent", "effect": "rr commit", "step": step, "round": input.round, "attempt": 1, "digest": digest, "binding": bound }))?;
        cut(&format!("intent {step}"));
        journal
            .events()
            .last()
            .cloned()
            .ok_or_else(|| GatewayError("Missing commit intent.".into()))?
    };
    let intent_seq = seq(&intent);
    let digest = intent["digest"].as_str().unwrap_or("");
    verify_commit_order(
        &RrCommitRecords {
            intent: Some(intent.clone()),
            plan: plan.clone(),
            done: done.clone(),
        },
        &intent,
        !unchanged && !input.isolated,
    )?;
    if input.isolated && !unchanged {
        let (stage, project, journal) = port.parts();
        let pin_step = format!("rr pin isolated {}", input.round);
        if let Some(outer) = &done {
            let nested = journal
                .last("done", &pin_step, 1)
                .ok_or_else(|| GatewayError("Missing completed pin.".into()))?;
            if seq(nested) >= seq(outer) {
                return fail("Invalid completed pin order.");
            }
        }
        if journal
            .events()
            .iter()
            .any(|e| e["step"] == pin_step && e["kind"] == "intent" && seq(e) <= intent_seq)
        {
            return fail("Invalid pin order.");
        }
        // The staging parent may postdate the destination clone. Find an
        // ancestor whose entire reachable object graph is already available so
        // strict validation applies only to objects that actually need transfer.
        let destination = project.unwrap();
        if std::fs::canonicalize(&stage.root)? != std::fs::canonicalize(&destination.root)? {
            let ancestors = stage.run(&["--no-replace-objects", "rev-list", parent])?;
            let mut common = None;
            for ancestor in ancestors.lines() {
                let available = destination.output(
                    &[
                        "--no-replace-objects",
                        "rev-list",
                        "--objects",
                        "--quiet",
                        ancestor,
                    ],
                    &[],
                    None,
                )?;
                if available.status.success() {
                    common = Some(ancestor);
                    break;
                }
            }
            if common != Some(parent.as_str()) {
                let revisions = match common {
                    Some(base) => format!("{parent}\n^{base}\n"),
                    None => format!("{parent}\n"),
                };
                let pack = stage.output(
                    &["--no-replace-objects", "pack-objects", "--stdout", "--revs"],
                    &[],
                    Some(revisions.as_bytes()),
                )?;
                if !pack.status.success() || pack.stdout.is_empty() {
                    return fail("Cannot prepare repair parent pack.");
                }
                destination.run_env(
                    &["--no-replace-objects", "index-pack", "--stdin", "--strict"],
                    &[],
                    Some(&pack.stdout),
                )?;
            }
        }
        let pin = rr_pin(
            project.unwrap(),
            stage,
            journal,
            &RrPinKey {
                kind: RrPinKind::Isolated,
                round: input.round,
                fixes_used: proof.fixes_used,
                parent,
                tree,
                check_seq: proof.check.seq,
                check_digest: &proof.check.digest,
            },
            input.message,
        )?;
        if pin["ref"] != pin_ref || pin["tree"] != *tree {
            return fail("Repair pin differs.");
        }
        made = pin["commit"].as_str().map(str::to_string);
    }
    let made = made.ok_or_else(|| GatewayError("Missing repair commit.".into()))?;
    let anchor = if input.isolated || unchanged {
        parent.as_str()
    } else {
        made.as_str()
    };
    let advanced = current
        .as_deref()
        .is_some_and(|tip| tip != anchor && tip != parent.as_str());
    if advanced {
        let saved = done
            .as_ref()
            .ok_or_else(|| GatewayError("Later branch has no completed repair.".into()))?;
        let receipt = binding.receipt(&made, &intent);
        verify_commit_receipt(saved, &receipt)?;
        let marker = format!(
            "zodchi rr {run_id} {} {}",
            seq(&intent),
            intent["digest"].as_str().unwrap_or("")
        );
        let origin = (!input.isolated && !unchanged).then_some((parent.as_str(), marker.as_str()));
        let (git, _, journal) = port.parts();
        prove_later_history(
            git,
            journal,
            input.branch,
            anchor,
            origin,
            seq(saved),
            input.round,
        )?;
    }
    if !input.isolated && !unchanged && !advanced {
        branch_publish(
            port,
            input,
            &step,
            parent,
            &made,
            intent_seq,
            digest,
            plan.as_ref(),
            done.is_some(),
            &run_id,
        )?;
    }
    let receipt = binding.receipt(&made, &intent);
    let publication_seq = if let Some(saved) = done {
        verify_commit_receipt(&saved, &receipt)?;
        seq(&saved)
    } else {
        cut(&step);
        let (_, _, journal) = port.parts();
        journal.append(json!({ "kind": "done", "step": step, "round": input.round, "attempt": 1, "result": receipt }))?;
        journal.last_event().map(seq).unwrap_or(0)
    };
    if publication_seq == 0 {
        return fail("Missing commit receipt sequence.");
    }
    let (stage, project, journal) = port.parts();
    let destination = if input.isolated {
        project.unwrap()
    } else {
        stage
    };
    let confirmation = RrConfirmBasis {
        destination: destination.root.clone(),
        journal_dir: journal.dir.clone(),
        round: input.round,
        before_tree: episode.before_tree.clone(),
        checked_tree: tree.clone(),
        commit: made.clone(),
        checks: checked.checks.clone(),
        check: proof.check.clone(),
        publication: RrReceiptId {
            seq: publication_seq,
            digest: sha256_hex(receipt.to_string()),
        },
    };
    Ok(RrCommitted {
        commit: made,
        tree: tree.clone(),
        receipt,
        confirmation,
    })
}

#[allow(clippy::too_many_arguments)]
fn branch_publish(
    port: &mut impl RrCommitPort,
    input: &RrCommitInput<'_>,
    step: &str,
    parent: &str,
    made: &str,
    intent_seq: u64,
    digest: &str,
    plan: Option<&Value>,
    completed: bool,
    run_id: &str,
) -> Result<()> {
    let marker = format!("zodchi rr {run_id} {intent_seq} {digest}");
    if let Some(saved) = plan {
        let all_paths = port.index_paths(parent, made)?;
        read_index_plan(saved, &all_paths)?;
    }
    {
        let (git, _, _) = port.parts();
        if matches!(
            classify_branch_witness(
                git,
                input.branch,
                parent,
                made,
                &marker,
                plan.is_some(),
                completed,
            )?,
            RrBranchWitness::Published
        ) {
            return Ok(());
        }
    }
    let mut all_paths = port.index_paths(parent, made)?;
    all_paths.sort();
    all_paths.dedup();
    let (from_parent, mut pending) = {
        let (git, _, _) = port.parts();
        (
            git.staged_paths(parent, &all_paths)?,
            git.staged_paths(made, &all_paths)?,
        )
    };
    pending.sort();
    pending.dedup();
    if pending.iter().any(|path| from_parent.contains(path)) {
        return fail("Conflicting staged work.");
    }
    let planned = if let Some(saved) = plan {
        read_index_plan(saved, &all_paths)?
    } else {
        let (_, _, journal) = port.parts();
        journal.append(
            json!({ "kind": "index planned", "step": step, "round": input.round,
            "attempt": 1, "intentSeq": intent_seq, "intentDigest": digest, "paths": pending }),
        )?;
        pending.clone()
    };
    if pending.iter().any(|path| !planned.contains(path)) {
        return fail("Index plan would widen.");
    }
    port.owns(step)?;
    {
        let (git, _, _) = port.parts();
        if direct_ref(git, input.branch)?.as_deref() != Some(parent)
            || transition(git, input.branch, parent, made, &marker)?
        {
            return fail("Repair branch changed before index update.");
        }
        git.reset_index_paths(made, &pending)?;
        if !git.staged_paths(made, &all_paths)?.is_empty() {
            return fail("Repair index differs.");
        }
    }
    cut(&format!("index {step}"));
    port.owns(step)?;
    let (git, _, _) = port.parts();
    if direct_ref(git, input.branch)?.as_deref() != Some(parent)
        || transition(git, input.branch, parent, made, &marker)?
    {
        return fail("Repair branch changed before publication.");
    }
    let update = git.run(&[
        "update-ref",
        "--create-reflog",
        "--no-deref",
        "-m",
        &marker,
        input.branch,
        made,
        parent,
    ]);
    if direct_ref(git, input.branch)?.as_deref() != Some(made)
        || !transition(git, input.branch, parent, made, &marker)?
    {
        return match update {
            Err(error) => Err(error),
            Ok(_) => fail("Unproved repair publication."),
        };
    }
    Ok(())
}

struct RunCommitPort<'a> {
    run: &'a mut Run,
    stopped: bool,
}

impl RrCommitPort for RunCommitPort<'_> {
    fn parts(&mut self) -> (&Git, Option<&Git>, &mut Journal) {
        (
            &self.run.git,
            self.run.project.as_ref(),
            &mut self.run.journal,
        )
    }

    fn owns(&mut self, step: &str) -> Result<()> {
        if self.run.owns(step).is_err() {
            self.stopped = true;
            return fail("Repair ownership lost.");
        }
        Ok(())
    }

    fn index_paths(&self, parent: &str, made: &str) -> Result<Vec<String>> {
        self.run.index_paths(parent, made)
    }
}

impl Run {
    pub(super) fn rr_commit(&mut self, n: u32, checked: &RrChecked) -> Step<RrCommitted> {
        let step = rr_commit_step(n);
        self.step = step.clone();
        let verification =
            check_loop::verification(&checked.checks, &self.verify_plan, self.args.wave);
        let message = format!(
            "{}: round {n}\n\n{}\n",
            self.args.label,
            verification["stamp"].as_str().unwrap_or("Verified: none")
        );
        let head = self.head.clone();
        let branch = self.branch.clone();
        let repo_norm = self.args.repo_norm.clone();
        let claimed = self.claimed.clone();
        let exec = self.exec.clone();
        let isolated = self.args.isolated;
        let input = RrCommitInput {
            round: n,
            head: &head,
            branch: &branch,
            repo_norm: &repo_norm,
            claimed: &claimed,
            exec: &exec,
            isolated,
            message: &message,
        };
        let mut port = RunCommitPort {
            run: self,
            stopped: false,
        };
        let result = rr_commit_effect(&mut port, &input, checked);
        let stopped = port.stopped;
        match result {
            Ok(result) => {
                if !isolated {
                    self.head = result.commit.clone();
                }
                Ok(result)
            }
            Err(error) => {
                self.keep_claim = true;
                if !stopped {
                    self.halt_infra(&step, format!("recovery at {step}"), error.0);
                }
                Err(Halt)
            }
        }
    }
}

pub(super) struct RrSavedCommitInput<'a> {
    pub(super) branch: &'a str,
    pub(super) episode: &'a RrEpisodeId,
    pub(super) claimed: &'a [String],
    pub(super) exec: &'a [String],
    pub(super) isolated: bool,
}

struct RrCommitRecords {
    intent: Option<Value>,
    plan: Option<Value>,
    done: Option<Value>,
}

struct RrCommitBinding<'a> {
    root: &'a str,
    branch: &'a str,
    reference: Option<&'a str>,
    old: Option<&'a str>,
    isolated: bool,
    message: &'a str,
    claimed: &'a [String],
    exec: &'a [String],
    episode: &'a RrEpisodeId,
    tree: &'a str,
    check: &'a RrReceiptId,
    last_fix: Option<&'a RrReceiptId>,
    fixes_used: u32,
}

impl RrCommitBinding<'_> {
    fn body(&self, commit: Option<&str>) -> Value {
        let episode = self.episode;
        let kind = match episode.kind {
            RrApplyKind::Reviewer => "reviewer",
            RrApplyKind::WriterFallback => "writerFallback",
        };
        json!({
            "root": self.root, "mode": if self.isolated { "isolated" } else { "branch" },
            "branch": self.branch, "ref": self.reference, "old": self.old, "commit": commit,
            "tree": self.tree, "message": self.message, "paths": self.claimed, "exec": self.exec,
            "episode": { "kind": kind, "round": episode.round, "parent": episode.parent,
                "beforeTree": episode.before_tree, "repoNorm": episode.repo_norm, "claimed": episode.claimed,
                "source": { "step": episode.source_step, "seq": episode.source_seq },
                "intent": id(&episode.intent), "apply": id(&episode.apply) },
            "check": { "step": rr_checks_step(episode.round, self.fixes_used), "attempt": 1,
                "seq": self.check.seq, "digest": self.check.digest, "fix": self.last_fix.map(id),
                "fixesUsed": self.fixes_used },
        })
    }

    fn verify_intent(&self, saved: &Value, made: Option<&str>) -> Result<()> {
        if saved["effect"] != "rr commit"
            || saved["binding"] != self.body(made)
            || saved["digest"] != sha256_hex(saved["binding"].to_string())
            || seq(saved) <= self.check.seq
        {
            return fail("Repair commit intent differs.");
        }
        Ok(())
    }

    fn receipt(&self, made: &str, intent: &Value) -> Value {
        json!({ "ref": self.reference, "commit": made, "parent": self.episode.parent, "tree": self.tree,
            "unchanged": self.tree == self.episode.before_tree, "intentSeq": seq(intent), "intentDigest": intent["digest"] })
    }
}

fn read_commit_records(journal: &Journal, step: &str, round: u32) -> Result<RrCommitRecords> {
    let mut records = RrCommitRecords {
        intent: None,
        plan: None,
        done: None,
    };
    if journal.attempt(step) != 1 {
        return fail("Invalid commit attempt.");
    }
    for event in journal
        .events()
        .iter()
        .filter(|event| event["step"] == step)
    {
        let slot = match event["kind"].as_str().unwrap_or("") {
            "intent" => &mut records.intent,
            "index planned" => &mut records.plan,
            "done" => &mut records.done,
            _ => continue,
        };
        if event["round"] != round
            || event["attempt"] != 1
            || seq(event) == 0
            || slot.replace(event.clone()).is_some()
        {
            return fail("Invalid repair commit records.");
        }
    }
    if records.intent.is_none() && (records.plan.is_some() || records.done.is_some()) {
        return fail("Orphan repair commit record.");
    }
    Ok(records)
}

fn verify_commit_order(
    records: &RrCommitRecords,
    intent: &Value,
    permits_plan: bool,
) -> Result<()> {
    let intent_seq = seq(intent);
    let digest = &intent["digest"];
    let invalid_plan = records.plan.as_ref().is_some_and(|p| {
        seq(p) <= intent_seq || p["intentSeq"] != intent_seq || p["intentDigest"] != *digest
    });
    let invalid_done = records.done.as_ref().is_some_and(|d| {
        seq(d) <= intent_seq || records.plan.as_ref().is_some_and(|p| seq(d) <= seq(p))
    });
    if invalid_plan || invalid_done || (!permits_plan && records.plan.is_some()) {
        return fail("Invalid commit record order.");
    }
    Ok(())
}

fn verify_commit_receipt(done: &Value, receipt: &Value) -> Result<()> {
    if done["result"] != *receipt {
        return fail("Repair receipt differs.");
    }
    Ok(())
}

fn read_index_plan(saved: &Value, all_paths: &[String]) -> Result<Vec<String>> {
    let paths = saved["paths"]
        .as_array()
        .ok_or_else(|| GatewayError("Invalid index plan.".into()))?;
    let paths: Vec<String> = paths
        .iter()
        .map(|p| p.as_str().map(str::to_string))
        .collect::<Option<_>>()
        .ok_or_else(|| GatewayError("Invalid planned path.".into()))?;
    let mut sorted = paths.clone();
    sorted.sort();
    sorted.dedup();
    if sorted != paths || paths.iter().any(|p| !all_paths.contains(p)) {
        return fail("Invalid index plan paths.");
    }
    Ok(paths)
}

enum RrBranchWitness {
    AtParent,
    Published,
}

fn classify_branch_witness(
    git: &Git,
    branch: &str,
    parent: &str,
    made: &str,
    marker: &str,
    has_plan: bool,
    completed: bool,
) -> Result<RrBranchWitness> {
    let tip = direct_ref(git, branch)?;
    let witnessed = transition(git, branch, parent, made, marker)?;
    if tip.as_deref() == Some(made) {
        if !witnessed || !has_plan {
            return fail("Unproved repair transition.");
        }
        return Ok(RrBranchWitness::Published);
    }
    if tip.as_deref() != Some(parent) || witnessed || completed {
        return fail("Repair branch transition differs.");
    }
    Ok(RrBranchWitness::AtParent)
}

pub(super) fn rr_inspect_saved_commit(
    stage: &Git,
    project: Option<&Git>,
    journal: &Journal,
    input: &RrSavedCommitInput<'_>,
    check: &RrCheckReceipt<'_>,
    index_paths: impl FnOnce(&Git, &[String], &str, &str) -> Result<Vec<String>>,
) -> RrPublication {
    let inspect = || -> Result<RrPublication> {
        let episode = input.episode;
        let checked = check.binding();
        if !check.belongs_to(journal)
            || !input.branch.starts_with("refs/heads/")
            || checked.round != episode.round
            || checked.parent != episode.parent
            || checked.apply != episode.apply
            || check.result()["ok"] != true
            || check.result().get("refused").is_some()
        {
            return fail("Invalid checked repair proof.");
        }
        let destination = if input.isolated {
            project.ok_or_else(|| GatewayError("Missing isolated destination.".into()))?
        } else {
            stage
        };
        let (root, run_id, pin_ref) = commit_destination(
            stage,
            destination,
            journal,
            &episode.parent,
            &episode.before_tree,
            episode.round,
        )?;
        let step = rr_commit_step(episode.round);
        let records = read_commit_records(journal, &step, episode.round)?;
        let unchanged = checked.tree == episode.before_tree;
        if unchanged || records.intent.is_none() {
            let stage_tip = direct_ref(stage, input.branch)?;
            let pin = direct_ref(destination, &pin_ref)?;
            let pin_step = format!("rr pin isolated {}", episode.round);
            let pin_records = journal
                .events()
                .iter()
                .any(|e| e["step"] == pin_step && (e["kind"] == "intent" || e["kind"] == "done"));
            if (stage_tip.as_deref() != Some(episode.parent.as_str())
                && (records.intent.is_none() || records.done.is_none()))
                || pin.is_some()
                || pin_records
            {
                return fail("Unrecorded repair publication.");
            }
        }
        let Some(intent) = &records.intent else {
            return Ok(RrPublication::Missing);
        };
        let message = intent["binding"]["message"]
            .as_str()
            .ok_or_else(|| GatewayError("Repair commit intent differs.".into()))?;
        let mut claimed = input.claimed.to_vec();
        claimed.sort();
        claimed.dedup();
        let mut exec = input.exec.to_vec();
        exec.sort();
        exec.dedup();
        let reference = if unchanged {
            None
        } else if input.isolated {
            Some(pin_ref.as_str())
        } else {
            Some(input.branch)
        };
        let old = if input.isolated && !unchanged {
            None
        } else {
            Some(episode.parent.as_str())
        };
        let binding = RrCommitBinding {
            root: &root,
            branch: input.branch,
            reference,
            old,
            isolated: input.isolated,
            message,
            claimed: &claimed,
            exec: &exec,
            episode,
            tree: &checked.tree,
            check: check.done(),
            last_fix: checked.last_fix.as_ref(),
            fixes_used: checked.fixes_used,
        };
        let made = if unchanged {
            Some(episode.parent.as_str())
        } else if input.isolated {
            None
        } else {
            intent["binding"]["commit"].as_str()
        };
        binding.verify_intent(intent, made)?;
        verify_commit_order(&records, intent, !unchanged && !input.isolated)?;
        let intent_id = RrReceiptId {
            seq: seq(intent),
            digest: intent["digest"].as_str().unwrap_or("").to_string(),
        };
        if unchanged {
            let receipt = binding.receipt(&episode.parent, intent);
            if let Some(done) = &records.done {
                verify_commit_receipt(done, &receipt)?;
                if direct_ref(stage, input.branch)?.as_deref() != Some(episode.parent.as_str()) {
                    prove_later_history(
                        stage,
                        journal,
                        input.branch,
                        &episode.parent,
                        None,
                        seq(done),
                        episode.round,
                    )?;
                }
                return Ok(RrPublication::Complete {
                    publication: RrPublicationProof {
                        intent: intent_id,
                        receipt: receipt.clone(),
                    },
                    done: RrReceiptId {
                        seq: seq(done),
                        digest: sha256_hex(receipt.to_string()),
                    },
                });
            }
            return Ok(RrPublication::IntentOnly {
                intent: intent_id,
                index_planned: false,
                expected: Some(receipt),
            });
        }
        if input.isolated {
            if direct_ref(stage, input.branch)?.is_none() {
                return fail("Unrecorded repair publication.");
            }
            let key = RrPinKey {
                kind: RrPinKind::Isolated,
                round: episode.round,
                fixes_used: checked.fixes_used,
                parent: &episode.parent,
                tree: &checked.tree,
                check_seq: check.done().seq,
                check_digest: &check.done().digest,
            };
            let nested = rr_inspect_pin(destination, journal, &key, Some(message));
            let (proof, nested_done) = match nested {
                RrPublication::Missing => (None, None),
                RrPublication::IntentOnly {
                    intent: nested_intent,
                    expected,
                    ..
                } => {
                    if nested_intent.seq <= intent_id.seq {
                        return fail("Invalid pin order.");
                    }
                    if records.done.is_some() {
                        return fail("Missing completed pin.");
                    }
                    let receipt = expected.and_then(|value| {
                        value["commit"]
                            .as_str()
                            .map(|made| binding.receipt(made, intent))
                    });
                    return Ok(RrPublication::IntentOnly {
                        intent: intent_id,
                        index_planned: false,
                        expected: receipt,
                    });
                }
                RrPublication::Published(proof) => (Some(proof), None),
                RrPublication::Complete { publication, done } => (Some(publication), Some(done)),
                RrPublication::Conflict(error) => return Err(error),
            };
            let Some(proof) = proof else {
                if records.done.is_some() {
                    return fail("Missing completed pin.");
                }
                return Ok(RrPublication::IntentOnly {
                    intent: intent_id,
                    index_planned: false,
                    expected: None,
                });
            };
            if proof.intent.seq <= intent_id.seq {
                return fail("Invalid pin order.");
            }
            if proof.receipt["ref"] != pin_ref || proof.receipt["tree"] != checked.tree {
                return fail("Repair pin differs.");
            }
            let made = proof.receipt["commit"]
                .as_str()
                .ok_or_else(|| GatewayError("Missing repair commit.".into()))?;
            let receipt = binding.receipt(made, intent);
            if let Some(done) = &records.done {
                let nested_done =
                    nested_done.ok_or_else(|| GatewayError("Missing completed pin.".into()))?;
                if nested_done.seq >= seq(done) {
                    return fail("Invalid completed pin order.");
                }
                verify_commit_receipt(done, &receipt)?;
                if direct_ref(stage, input.branch)?.as_deref() != Some(episode.parent.as_str()) {
                    prove_later_history(
                        stage,
                        journal,
                        input.branch,
                        &episode.parent,
                        None,
                        seq(done),
                        episode.round,
                    )?;
                }
                return Ok(RrPublication::Complete {
                    publication: RrPublicationProof {
                        intent: intent_id,
                        receipt: receipt.clone(),
                    },
                    done: RrReceiptId {
                        seq: seq(done),
                        digest: sha256_hex(receipt.to_string()),
                    },
                });
            }
            return Ok(RrPublication::Published(RrPublicationProof {
                intent: intent_id,
                receipt,
            }));
        }
        let made = made.ok_or_else(|| GatewayError("Missing recorded commit.".into()))?;
        verify_commit(stage, made, &episode.parent, &checked.tree)?;
        if let Some(plan) = &records.plan {
            let paths = index_paths(stage, input.claimed, &episode.parent, made)?;
            read_index_plan(plan, &paths)?;
        }
        let marker = format!("zodchi rr {run_id} {} {}", intent_id.seq, intent_id.digest);
        let receipt = binding.receipt(made, intent);
        if let Some(done) = &records.done {
            let tip = direct_ref(stage, input.branch)?;
            if tip.as_deref() != Some(episode.parent.as_str()) && tip.as_deref() != Some(made) {
                verify_commit_receipt(done, &receipt)?;
                prove_later_history(
                    stage,
                    journal,
                    input.branch,
                    made,
                    Some((&episode.parent, &marker)),
                    seq(done),
                    episode.round,
                )?;
                return Ok(RrPublication::Complete {
                    publication: RrPublicationProof {
                        intent: intent_id,
                        receipt: receipt.clone(),
                    },
                    done: RrReceiptId {
                        seq: seq(done),
                        digest: sha256_hex(receipt.to_string()),
                    },
                });
            }
        }
        let witness = classify_branch_witness(
            stage,
            input.branch,
            &episode.parent,
            made,
            &marker,
            records.plan.is_some(),
            records.done.is_some(),
        )?;
        match witness {
            RrBranchWitness::AtParent => Ok(RrPublication::IntentOnly {
                intent: intent_id,
                index_planned: records.plan.is_some(),
                expected: Some(receipt),
            }),
            RrBranchWitness::Published => {
                if let Some(done) = &records.done {
                    verify_commit_receipt(done, &receipt)?;
                    Ok(RrPublication::Complete {
                        publication: RrPublicationProof {
                            intent: intent_id,
                            receipt: receipt.clone(),
                        },
                        done: RrReceiptId {
                            seq: seq(done),
                            digest: sha256_hex(receipt.to_string()),
                        },
                    })
                } else {
                    Ok(RrPublication::Published(RrPublicationProof {
                        intent: intent_id,
                        receipt,
                    }))
                }
            }
        }
    };
    inspect().unwrap_or_else(RrPublication::Conflict)
}

#[allow(dead_code, reason = "checked confirmation is not wired until slice 4H")]
#[path = "review_repair_confirm.rs"]
pub(in crate::code_package) mod review_repair_confirm;

#[path = "review_repair_inspect.rs"]
pub(in crate::code_package) mod review_repair_inspect;

#[allow(dead_code, reason = "repair retention is not wired in this package")]
#[path = "review_repair_retention.rs"]
pub(in crate::code_package) mod review_repair_retention;

#[cfg(test)]
#[path = "review_repair_commit_tests.rs"]
mod tests;
