use super::review_repair_checks::{rr_apply_fix_step, rr_checks_step, rr_commit_step};
use super::review_repair_effects::rr_apply_step;
use super::review_repair_episode::{RrApplyKind, RrChecked, RrReceiptId};
use super::review_repair_pin::{rr_pin, RrPinKey, RrPinKind};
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

fn object_type(git: &Git, oid: &str, expected: &str) -> Result<()> {
    if !matches!(oid.len(), 40 | 64)
        || !oid
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || git
            .run(&["--no-replace-objects", "cat-file", "-t", oid])?
            .trim()
            != expected
        || git
            .run(&[
                "--no-replace-objects",
                "rev-parse",
                "--verify",
                "--end-of-options",
                oid,
            ])?
            .trim()
            != oid
    {
        return fail("Invalid repair object.");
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

fn direct_ref(git: &Git, reference: &str) -> Result<Option<String>> {
    git.run(&["check-ref-format", reference])?;
    let symbolic = git.output(
        &["symbolic-ref", "--quiet", "--no-recurse", reference],
        &[],
        None,
    )?;
    if symbolic.status.code() != Some(1)
        || !symbolic.stdout.is_empty()
        || !symbolic.stderr.is_empty()
    {
        return fail("Cannot inspect direct repair ref.");
    }
    let output = git.output(
        &[
            "for-each-ref",
            "--format=%(refname)%09%(objectname)%09%(symref)",
            "--",
            reference,
        ],
        &[],
        None,
    )?;
    if !output.status.success() || !output.stderr.is_empty() {
        return fail("Cannot inspect repair ref.");
    }
    if output.stdout.is_empty() {
        return Ok(None);
    }
    let row = std::str::from_utf8(&output.stdout)
        .map_err(|_| GatewayError("Invalid ref output.".into()))?;
    let fields: Vec<_> = row.strip_suffix('\n').unwrap_or("").split('\t').collect();
    if fields.len() != 3
        || fields[0] != reference
        || !fields[2].is_empty()
        || !matches!(fields[1].len(), 40 | 64)
        || !fields[1]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return fail("Malformed repair ref.");
    }
    Ok(Some(fields[1].to_string()))
}

fn reflog_field(input: &[u8], separator: u8) -> Result<(&[u8], &[u8])> {
    let end = input
        .iter()
        .position(|byte| *byte == separator)
        .ok_or_else(|| GatewayError("Malformed branch reflog.".into()))?;
    Ok((&input[..end], &input[end + 1..]))
}

fn matches_transition(row: &[u8], parent: &str, made: &str, marker: &str) -> Result<bool> {
    let (old, rest) = reflog_field(row, b' ')?;
    let (new, committer) = reflog_field(rest, b' ')?;
    for oid in [old, new] {
        if oid.len() != parent.len() || !oid.iter().all(u8::is_ascii_hexdigit) {
            return fail("Malformed branch reflog.");
        }
    }
    if !committer
        .strip_suffix(marker.as_bytes())
        .is_some_and(|prefix| prefix.ends_with(b"\t"))
    {
        return Ok(false);
    }
    let (name, rest) = reflog_field(committer, b'<')?;
    let (email, rest) = reflog_field(rest, b'>')?;
    let date = rest
        .strip_prefix(b" ")
        .ok_or_else(|| GatewayError("Malformed branch reflog.".into()))?;
    let (timestamp, rest) = reflog_field(date, b' ')?;
    let (timezone, message) = reflog_field(rest, b'\t')?;
    if message != marker.as_bytes() {
        return Ok(false);
    }
    if old != parent.as_bytes()
        || new != made.as_bytes()
        || !name.ends_with(b" ")
        || name.iter().all(u8::is_ascii_whitespace)
        || name.contains(&b'>')
        || email.contains(&b'<')
        || timestamp.is_empty()
        || !timestamp.iter().all(u8::is_ascii_digit)
        || timezone.len() != 5
        || !matches!(timezone[0], b'+' | b'-')
        || !timezone[1..].iter().all(u8::is_ascii_digit)
    {
        return fail("Invalid repair transition.");
    }
    Ok(true)
}

fn transition(git: &Git, reference: &str, parent: &str, made: &str, marker: &str) -> Result<bool> {
    let config = git.output(&["config", "--get", "extensions.refStorage"], &[], None)?;
    if !config.stderr.is_empty()
        || !(config.status.success() && config.stdout == b"files\n"
            || config.status.code() == Some(1) && config.stdout.is_empty())
    {
        return fail("Unsupported ref storage.");
    }
    let path = git.run(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        &format!("logs/{reference}"),
    ])?;
    let bytes = match std::fs::read(path.trim()) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        return fail("Incomplete branch reflog.");
    }
    let rows: Vec<_> = if bytes.is_empty() {
        Vec::new()
    } else {
        bytes[..bytes.len() - 1]
            .split(|byte| *byte == b'\n')
            .collect()
    };
    let mut found = None;
    for (index, row) in rows.iter().enumerate() {
        if matches_transition(row, parent, made, marker)? && found.replace(index).is_some() {
            return fail("Duplicate repair transition.");
        }
    }
    if found.is_some_and(|index| index + 1 != rows.len()) {
        return fail("Repair transition is not latest.");
    }
    Ok(found.is_some())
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
        || git.candidate_tree(parent, input.claimed, input.exec, &journal.file("tmp"))?
            != checked.proof().tree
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
        object_type(destination, parent, "commit")?;
        let parent_tree = destination.run(&[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{parent}^{{tree}}"),
        ])?;
        if parent_tree.trim() != episode.before_tree {
            return fail("Repair parent tree differs.");
        }
        let root = std::fs::canonicalize(&destination.root)?;
        let root = root
            .to_str()
            .ok_or_else(|| GatewayError("Invalid destination root.".into()))?
            .to_string();
        let run_id = journal
            .dir
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| {
                !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            })
            .ok_or_else(|| GatewayError("Invalid journal id.".into()))?
            .to_string();
        let pin_ref = format!("refs/zodchi/rr/isolated/{run_id}/{}", input.round);
        let mut intent = None;
        let mut plan = None;
        let mut done = None;
        if journal.attempt(&step) != 1 {
            return fail("Invalid commit attempt.");
        }
        for event in journal
            .events()
            .iter()
            .filter(|event| event["step"] == step)
        {
            let slot = match event["kind"].as_str().unwrap_or("") {
                "intent" => &mut intent,
                "index planned" => &mut plan,
                "done" => &mut done,
                _ => continue,
            };
            if event["round"] != input.round
                || event["attempt"] != 1
                || seq(event) == 0
                || slot.replace(event.clone()).is_some()
            {
                return fail("Invalid repair commit records.");
            }
        }
        if intent.is_none() && (plan.is_some() || done.is_some()) {
            return fail("Orphan repair commit record.");
        }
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
    let kind = match episode.kind {
        RrApplyKind::Reviewer => "reviewer",
        RrApplyKind::WriterFallback => "writerFallback",
    };
    let binding = |commit: Option<&str>| {
        json!({
            "root": root, "mode": if input.isolated { "isolated" } else { "branch" },
            "branch": input.branch, "ref": reference, "old": old, "commit": commit,
            "tree": tree, "message": input.message, "paths": paths, "exec": exec,
            "episode": { "kind": kind, "round": episode.round, "parent": parent,
                "beforeTree": episode.before_tree, "repoNorm": episode.repo_norm, "claimed": episode.claimed,
                "source": { "step": episode.source_step, "seq": episode.source_seq },
                "intent": id(&episode.intent), "apply": id(&episode.apply) },
            "check": { "step": proof.check_step, "attempt": proof.check_attempt,
                "seq": proof.check.seq, "digest": proof.check.digest, "fix": proof.last_fix.as_ref().map(id),
                "fixesUsed": proof.fixes_used },
        })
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
        || (unchanged && (current.as_deref() != Some(parent.as_str()) || pin_exists))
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
        if saved["effect"] != "rr commit"
            || saved["binding"] != binding(made.as_deref())
            || saved["digest"] != sha256_hex(saved["binding"].to_string())
            || seq(saved) <= proof.check.seq
        {
            return fail("Repair commit intent differs.");
        }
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
        } else if current.as_deref() == commit && intent.is_some() {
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
        let bound = binding(made.as_deref());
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
    let invalid_plan = plan.as_ref().is_some_and(|p| {
        seq(p) <= intent_seq || p["intentSeq"] != intent_seq || p["intentDigest"] != digest
    });
    let invalid_done = done
        .as_ref()
        .is_some_and(|d| seq(d) <= intent_seq || plan.as_ref().is_some_and(|p| seq(d) <= seq(p)));
    if invalid_plan || invalid_done || (unchanged || input.isolated) && plan.is_some() {
        return fail("Invalid commit record order.");
    }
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
    if !input.isolated && !unchanged {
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
    let receipt = json!({ "ref": reference, "commit": made, "parent": parent, "tree": tree,
        "unchanged": unchanged, "intentSeq": intent_seq, "intentDigest": digest });
    let publication_seq = if let Some(saved) = done {
        if saved["result"] != receipt {
            return fail("Repair receipt differs.");
        }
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
    }
    let (tip, witnessed) = {
        let (git, _, _) = port.parts();
        (
            direct_ref(git, input.branch)?,
            transition(git, input.branch, parent, made, &marker)?,
        )
    };
    if tip.as_deref() == Some(made) {
        if !witnessed || plan.is_none() {
            return fail("Unproved repair transition.");
        }
        return Ok(());
    }
    if tip.as_deref() != Some(parent) || witnessed || completed {
        return fail("Repair branch transition differs.");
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
        paths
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

#[allow(dead_code, reason = "checked confirmation is not wired until slice 4H")]
#[path = "review_repair_confirm.rs"]
pub(in crate::code_package) mod review_repair_confirm;

#[path = "review_repair_inspect.rs"]
pub(in crate::code_package) mod review_repair_inspect;

#[cfg(test)]
#[path = "review_repair_commit_tests.rs"]
mod tests;
