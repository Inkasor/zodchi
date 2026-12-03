use super::review_repair_checks::{
    rr_checks_step, rr_fix_step, RrCheckError, RrCheckKey, RrCheckResult,
};
use super::review_repair_effects::{
    full_id, rr_apply_step, rr_read_reviewer_intent, tree_entry, RrInput,
};
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RrApplyKind {
    Reviewer,
    WriterFallback,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RrReceiptId {
    pub(super) seq: u64,
    pub(super) digest: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RrEpisodeId {
    pub(super) kind: RrApplyKind,
    pub(super) round: u32,
    pub(super) parent: String,
    pub(super) before_tree: String,
    pub(super) repo_norm: String,
    pub(super) claimed: BTreeMap<String, bool>,
    pub(super) source_step: String,
    pub(super) source_seq: u64,
    pub(super) intent: RrReceiptId,
    pub(super) apply: RrReceiptId,
}

pub(super) struct RrApplied {
    pub(super) episode: RrEpisodeId,
    pub(super) tree: String,
}

#[derive(Debug)]
pub(super) struct RrCheckedProof {
    pub(super) episode: RrEpisodeId,
    pub(super) check_step: String,
    pub(super) check_attempt: u32,
    pub(super) check: RrReceiptId,
    pub(super) last_fix: Option<RrReceiptId>,
    pub(super) tree: String,
    pub(super) fixes_used: u32,
}

#[derive(Debug)]
pub(super) struct RrChecked {
    pub(super) before_tree: String,
    pub(super) checks: Value,
    pub(super) fixes_used: u32,
    proof: RrCheckedProof,
}

impl RrChecked {
    pub(super) fn proof(&self) -> &RrCheckedProof {
        &self.proof
    }
}

struct RrCheckpoint {
    step: String,
    attempt: u32,
    done: RrReceiptId,
    result: Value,
}

struct RrFixed {
    tree: String,
    done: RrReceiptId,
}

trait RrEpisodePort {
    fn check(&mut self, key: &RrCheckKey<'_>) -> RrCheckResult<RrCheckpoint>;

    fn next_fix(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        used: u32,
        history: &[(Option<String>, Value)],
    ) -> RrCheckResult<RrFixed>;

    fn exhausted(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        history: &[(Option<String>, Value)],
    ) -> RrCheckResult<()>;
}

fn valid_hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn rr_checked_effect(
    applied: &RrApplied,
    port: &mut impl RrEpisodePort,
) -> RrCheckResult<RrChecked> {
    let episode = &applied.episode;
    let mut tree = applied.tree.clone();
    let mut last_fix: Option<RrReceiptId> = None;
    let mut history = Vec::new();
    for used in 0..=3 {
        let key = RrCheckKey {
            round: episode.round,
            fixes_used: used,
            parent: &episode.parent,
            tree: &tree,
            apply_seq: episode.apply.seq,
            apply_digest: &episode.apply.digest,
            last_fix: last_fix.as_ref().map(|id| (id.seq, id.digest.as_str())),
        };
        let checkpoint = port.check(&key)?;
        let previous = last_fix.as_ref().unwrap_or(&episode.apply);
        let ok = checkpoint.result["ok"].as_bool();
        let evidence = checkpoint.result["evidence"].as_array();
        if checkpoint.step != rr_checks_step(episode.round, used)
            || checkpoint.attempt != 1
            || checkpoint.done.seq <= previous.seq
            || checkpoint.done.digest != sha256_hex(checkpoint.result.to_string())
            || checkpoint.result["tree"] != tree
            || ok.is_none()
            || evidence.is_none()
            || evidence.is_some_and(|rows| rows.iter().any(|row| row.get("exitCode").is_none()))
            || checkpoint.result.get("refused").is_some()
            || (ok == Some(false) && evidence.is_some_and(Vec::is_empty))
        {
            return Err(GatewayError("Invalid repair checkpoint.".into()).into());
        }
        if ok == Some(true) {
            return Ok(RrChecked {
                before_tree: episode.before_tree.clone(),
                checks: checkpoint.result,
                fixes_used: used,
                proof: RrCheckedProof {
                    episode: episode.clone(),
                    check_step: checkpoint.step,
                    check_attempt: checkpoint.attempt,
                    check: checkpoint.done,
                    last_fix,
                    tree,
                    fixes_used: used,
                },
            });
        }
        history.push((
            (used > 0).then(|| rr_fix_step(episode.round, used)),
            checkpoint.result.clone(),
        ));
        if used == 3 {
            port.exhausted(episode, &checkpoint, &history)?;
            return Err(RrCheckError::Stopped);
        }
        let fixed = port.next_fix(episode, &checkpoint, used, &history)?;
        if !valid_hex(&fixed.tree, &[40, 64])
            || !valid_hex(&fixed.done.digest, &[64])
            || fixed.done.seq <= checkpoint.done.seq
        {
            return Err(GatewayError("Invalid repair fix receipt.".into()).into());
        }
        tree = fixed.tree;
        last_fix = Some(fixed.done);
    }
    unreachable!()
}

pub(super) fn rr_reviewer_applied(
    git: &Git,
    journal: &Journal,
    n: u32,
    input: &RrInput<'_>,
    after_tree: &str,
) -> Result<RrApplied> {
    let step = rr_apply_step(n);
    let events = journal.events();
    let intents: Vec<_> = events
        .iter()
        .filter(|event| event["step"] == step && event["kind"] == "intent")
        .collect();
    let dones: Vec<_> = events
        .iter()
        .filter(|event| event["step"] == step && event["kind"] == "done")
        .collect();
    if n == 0 || journal.attempt(&step) != 1 || intents.len() != 1 || dones.len() != 1 {
        return fail("Invalid repair apply journal.");
    }
    let intent_event = intents[0];
    let done = dones[0];
    let intent_seq = intent_event["seq"].as_u64().unwrap_or(0);
    let done_seq = done["seq"].as_u64().unwrap_or(0);
    if intent_event["round"] != n
        || done["round"] != n
        || intent_event["attempt"] != 1
        || done["attempt"] != 1
        || input.source_seq == 0
        || input.source_seq >= intent_seq
        || intent_seq >= done_seq
    {
        return fail("Invalid repair apply ordering.");
    }
    let intent_fields = [
        "kind",
        "step",
        "round",
        "attempt",
        "effect",
        "digest",
        "plan",
        "paths",
        "claimAdded",
        "rrData",
        "rrDigest",
        "seq",
        "at",
    ];
    if !intent_event.as_object().is_some_and(|object| {
        object
            .keys()
            .all(|key| intent_fields.contains(&key.as_str()))
    }) {
        return fail("Unexpected repair intent fields.");
    }
    let done_fields = ["kind", "step", "round", "attempt", "result", "seq", "at"];
    if !done
        .as_object()
        .is_some_and(|object| object.keys().all(|key| done_fields.contains(&key.as_str())))
    {
        return fail("Unexpected repair receipt fields.");
    }
    let intent = rr_read_reviewer_intent(journal, &step, intent_event)?;
    let data = &intent["data"];
    let source = &data["source"];
    let source_digest = source["planDigest"].as_str().unwrap_or("");
    if !valid_hex(source_digest, &[64])
        || *source
            != json!({ "step": input.source_step, "seq": input.source_seq, "planDigest": source_digest })
        || *data
            != json!({ "round": n, "parent": input.parent, "tree": input.tree,
            "repoNorm": input.repo_norm, "claimed": input.claimed, "source": source, "plan": data["plan"] })
        || events
            .iter()
            .filter(|event| event["seq"] == input.source_seq)
            .count()
            != 1
        || events
            .iter()
            .filter(|event| {
                event["kind"] == "done"
                    && event["step"] == input.source_step
                    && event["seq"] == input.source_seq
                    && event["round"] == n
                    && event["result"]["planDigest"] == source_digest
            })
            .count()
            != 1
    {
        return fail("Invalid repair source binding.");
    }
    let plan = patch::Plan::from_json(&data["plan"])
        .ok_or_else(|| GatewayError("Invalid repair plan.".into()))?;
    let paths: BTreeSet<_> = plan.writes.keys().cloned().collect();
    let mut receipt = done["result"].clone();
    if let Some(fields) = receipt.as_object_mut() {
        if let Some(tree) = fields.remove("postimageTree") {
            if tree.as_str() != Some(after_tree) {
                return fail("Repair receipt postimage differs.");
            }
        }
    }
    if paths.is_empty()
        || plan.before.keys().cloned().collect::<BTreeSet<_>>() != paths
        || plan.after.keys().cloned().collect::<BTreeSet<_>>() != paths
        || plan.modes.keys().any(|path| !paths.contains(path))
        || receipt
            != json!({ "paths": plan.after.keys().collect::<Vec<_>>(),
            "exec": plan.exec, "claimAdded": [], "source": source, "tree": input.tree,
            "intentDigest": intent["digest"] })
    {
        return fail("Invalid repair apply receipt.");
    }
    full_id(git, input.parent, "commit")?;
    full_id(git, input.tree, "tree")?;
    full_id(git, after_tree, "tree")?;
    if git.rev(&format!("{}^{{tree}}", input.parent))? != input.tree {
        return fail("Repair parent tree differs.");
    }
    let mut executable = Vec::new();
    let mut changed = BTreeSet::new();
    for path in &paths {
        let bytes = plan.writes[path]
            .as_ref()
            .ok_or_else(|| GatewayError("Repair deletion is unsupported.".into()))?;
        if !patch::plain(path)
            || claims::norm(path).ok().as_deref() != Some(path)
            || input.claimed.get(path) != Some(&false)
            || bytes.contains(&0)
            || std::str::from_utf8(bytes).is_err()
        {
            return fail("Invalid repair write.");
        }
        let before = tree_entry(git, input.tree, path)?;
        let (before_id, mode) = match before {
            None => {
                if plan.modes.contains_key(path) {
                    return fail("Unexpected saved mode.");
                }
                (None, "100644".to_string())
            }
            Some((mode, kind, id)) if kind == "blob" && (mode == "100644" || mode == "100755") => {
                if plan
                    .modes
                    .get(path)
                    .is_some_and(|bits| (bits & 0o100 != 0) != (mode == "100755"))
                {
                    return fail("Repair mode differs.");
                }
                #[cfg(unix)]
                if !plan.modes.contains_key(path) {
                    return fail("Missing saved mode.");
                }
                (Some(id), mode)
            }
            _ => return fail("Invalid repair preimage."),
        };
        if mode == "100755" {
            executable.push(path.clone());
        }
        let after_id = git.blob_of(bytes)?;
        if plan.before[path] != before_id
            || plan.after[path].as_ref() != Some(&after_id)
            || tree_entry(git, after_tree, path)? != Some((mode, "blob".into(), after_id.clone()))
        {
            return fail("Repair postimage differs.");
        }
        if before_id.as_ref() != Some(&after_id) {
            changed.insert(path.clone());
        }
    }
    if executable != plan.exec {
        return fail("Repair executable list differs.");
    }
    let output = git.output(
        &[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-r",
            "-z",
            input.tree,
            after_tree,
        ],
        &[],
        None,
    )?;
    if !output.status.success() || (!output.stdout.is_empty() && output.stdout.last() != Some(&0)) {
        return fail("Cannot compare repair trees.");
    }
    let mut actual = BTreeSet::new();
    for path in output
        .stdout
        .strip_suffix(&[0])
        .unwrap_or(&[])
        .split(|byte| *byte == 0)
    {
        if output.stdout.is_empty() {
            break;
        }
        if path.is_empty() {
            return fail("Empty changed path.");
        }
        let path =
            std::str::from_utf8(path).map_err(|_| GatewayError("Invalid changed path.".into()))?;
        if !actual.insert(path.to_string()) {
            return fail("Duplicate changed path.");
        }
    }
    if actual != changed {
        return fail("Unexpected repair tree changes.");
    }
    Ok(RrApplied {
        episode: RrEpisodeId {
            kind: RrApplyKind::Reviewer,
            round: n,
            parent: input.parent.to_string(),
            before_tree: input.tree.to_string(),
            repo_norm: input.repo_norm.to_string(),
            claimed: input.claimed.clone(),
            source_step: input.source_step.to_string(),
            source_seq: input.source_seq,
            intent: RrReceiptId {
                seq: intent_seq,
                digest: intent["digest"].as_str().unwrap_or("").to_string(),
            },
            apply: RrReceiptId {
                seq: done_seq,
                digest: sha256_hex(done["result"].to_string()),
            },
        },
        tree: after_tree.to_string(),
    })
}

#[cfg(test)]
pub(super) fn rr_test_checked(
    applied: &RrApplied,
    step: String,
    check: RrReceiptId,
    result: Value,
) -> RrCheckResult<RrChecked> {
    struct FirstPass(Option<RrCheckpoint>);

    impl RrEpisodePort for FirstPass {
        fn check(&mut self, _key: &RrCheckKey<'_>) -> RrCheckResult<RrCheckpoint> {
            Ok(self.0.take().expect("one scripted checkpoint"))
        }

        fn next_fix(
            &mut self,
            _episode: &RrEpisodeId,
            _failed: &RrCheckpoint,
            _used: u32,
            _history: &[(Option<String>, Value)],
        ) -> RrCheckResult<RrFixed> {
            unreachable!("the commit fixture supplies a passing checkpoint")
        }

        fn exhausted(
            &mut self,
            _episode: &RrEpisodeId,
            _failed: &RrCheckpoint,
            _history: &[(Option<String>, Value)],
        ) -> RrCheckResult<()> {
            unreachable!("the commit fixture supplies a passing checkpoint")
        }
    }

    rr_checked_effect(
        applied,
        &mut FirstPass(Some(RrCheckpoint {
            step,
            attempt: 1,
            done: check,
            result,
        })),
    )
}

#[path = "review_repair_fix.rs"]
mod review_repair_fix;

#[path = "review_repair_episode_run.rs"]
mod review_repair_episode_run;

#[cfg(test)]
#[path = "review_repair_episode_tests.rs"]
mod tests;

pub(super) fn rr_commit_object_type(git: &Git, oid: &str, expected: &str) -> Result<()> {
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

pub(super) fn commit_destination(
    stage: &Git,
    git: &Git,
    journal: &Journal,
    parent: &str,
    before_tree: &str,
    round: u32,
) -> Result<(String, String, String)> {
    rr_commit_object_type(stage, parent, "commit")?;
    let tree = stage.run(&[
        "--no-replace-objects",
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{parent}^{{tree}}"),
    ])?;
    if tree.trim() != before_tree {
        return Err(GatewayError("Repair parent tree differs.".into()));
    }
    let root = std::fs::canonicalize(&git.root)?;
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
    let reference = format!("refs/zodchi/rr/isolated/{run_id}/{round}");
    Ok((root, run_id, reference))
}

pub(super) fn direct_ref(git: &Git, reference: &str) -> Result<Option<String>> {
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

pub(super) fn matches_transition(
    row: &[u8],
    parent: &str,
    made: &str,
    marker: &str,
) -> Result<bool> {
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

pub(super) fn reflog_rows(git: &Git, reference: &str) -> Result<Vec<Vec<u8>>> {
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
    Ok(if bytes.is_empty() {
        Vec::new()
    } else {
        bytes[..bytes.len() - 1]
            .split(|byte| *byte == b'\n')
            .map(|row| row.to_vec())
            .collect()
    })
}

pub(super) fn transition(
    git: &Git,
    reference: &str,
    parent: &str,
    made: &str,
    marker: &str,
) -> Result<bool> {
    let rows = reflog_rows(git, reference)?;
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

pub(super) fn initial_anchor(row: &[u8], anchor: &str) -> Result<bool> {
    let Some(space) = row.iter().position(|byte| *byte == b' ') else {
        return fail("Malformed branch reflog.");
    };
    let old = &row[..space];
    let rest = &row[space + 1..];
    let Some(next) = rest.iter().position(|byte| *byte == b' ') else {
        return fail("Malformed branch reflog.");
    };
    if &rest[..next] != anchor.as_bytes() {
        return Ok(false);
    }
    if old.len() != anchor.len() || !old.iter().all(u8::is_ascii_hexdigit) {
        return fail("Invalid branch origin.");
    }
    let tab = row
        .iter()
        .position(|byte| *byte == b'\t')
        .ok_or_else(|| GatewayError("Malformed branch reflog.".into()))?;
    let marker = std::str::from_utf8(&row[tab + 1..])
        .map_err(|_| GatewayError("Invalid branch origin marker.".into()))?;
    let old =
        std::str::from_utf8(old).map_err(|_| GatewayError("Invalid branch origin.".into()))?;
    matches_transition(row, old, anchor, marker)
}
