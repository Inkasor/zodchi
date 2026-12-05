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

macro_rules! rr_commit_history_items {
    () => {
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
        let advance = if let [row] = candidates.as_slice() {
            recorded_advance(git, journal, branch, row, label, run_id)?
        } else if candidates.is_empty() {
            // Only the final transition may lack its completion receipt. Reuse
            // the completed-row verifier with a provisional receipt and require
            // the complete reflog tail below to witness the publication.
            let pending: Vec<_> = journal
                .events()
                .iter()
                .filter(|intent| {
                    let step = intent["step"].as_str().unwrap_or("");
                    let repair = step.starts_with("rr commit ");
                    let ordinary = step.starts_with("commit ")
                        || (step.starts_with("privacy ") && step.ends_with(" commit"));
                    intent["kind"] == "intent"
                        && seq(intent) > cursor
                        && intent["round"]
                            .as_u64()
                            .is_some_and(|n| n > u64::from(round))
                        && (repair || ordinary)
                        && (if repair {
                            intent["binding"]["old"] == current
                                && intent["binding"]["commit"] == tip
                                && intent["binding"]["ref"] == branch
                        } else {
                            intent["parent"] == current
                                && intent["ref"] == branch
                                && journal.events().iter().any(|made| {
                                    made["kind"] == "made"
                                        && made["step"] == intent["step"]
                                        && made["round"] == intent["round"]
                                        && made["attempt"] == intent["attempt"]
                                        && made["commit"] == tip
                                        && seq(made) > seq(intent)
                                })
                        })
                        && !journal
                            .events()
                            .iter()
                            .any(|done| done["kind"] == "done" && done["step"] == intent["step"])
                })
                .collect();
            let [intent] = pending.as_slice() else {
                return fail("Later branch history is missing or ambiguous.");
            };
            let repair = intent["step"]
                .as_str()
                .unwrap_or("")
                .starts_with("rr commit ");
            let tree = if repair {
                &intent["binding"]["tree"]
            } else {
                &intent["tree"]
            };
            let end = journal
                .events()
                .iter()
                .map(seq)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or_else(|| GatewayError("Invalid later sequence.".into()))?;
            let provisional = json!({"kind": "done", "step": intent["step"],
                "round": intent["round"], "attempt": intent["attempt"], "seq": end,
                "result": {"parent": current, "commit": tip, "tree": tree, "ref": branch,
                    "intentSeq": intent["seq"], "intentDigest": intent["digest"]}});
            let mut advance = recorded_advance(git, journal, branch, &provisional, label, run_id)?;
            // The owner must have authorized the transition before its intent.
            advance.done_seq = seq(intent);
            advance
        } else {
            return fail("Later branch history is missing or ambiguous.");
        };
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
            .filter_map(|(index, row)| {
                match if row.starts_with(format!("{parent} {anchor} ").as_bytes()) {
                    matches_transition(row, parent, anchor, marker)
                } else {
                    Ok(false)
                } {
                    Ok(true) => Some(Ok(index)),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                }
            })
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
                    match if row.starts_with(format!("{} {anchor} ", prior.parent).as_bytes()) {
                        matches_transition(row, &prior.parent, anchor, &prior.marker)
                    } else {
                        Ok(false)
                    } {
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

    };
}
pub(crate) use rr_commit_history_items;

macro_rules! rr_loop_assessment_items {
    () => {
pub(super) fn confirmation_ledger(
    review: &RrReviewReceipt,
    prior: Option<&Value>,
    round: u32,
) -> Result<(Value, Value)> {
    let parsed = parse_repair_review(&review.answer).map_err(GatewayError)?;
    let findings = parsed.answer()["findings"]
        .as_array()
        .ok_or_else(|| GatewayError("Missing repair findings.".into()))?;
    let mut ledger = match prior {
        Some(value)
            if super::super::review_rounds::review_repair_ledger::validate_ledger(value, || {}) =>
        {
            value.as_object().expect("validated ledger").clone()
        }
        Some(_) => return Err(GatewayError("Invalid prior repair ledger.".into())),
        None => serde_json::Map::new(),
    };
    for finding in findings {
        let id = finding["id"]
            .as_str()
            .ok_or_else(|| GatewayError("Missing finding identity.".into()))?;
        let must_fix = finding["severity"] == "important";
        if let Some(previous) = ledger.get_mut(id) {
            if previous["kind"] != if must_fix { "must_fix" } else { "follow_up" } {
                return Err(GatewayError(
                    "Repair finding conflicts with its prior identity.".into(),
                ));
            }
            previous["finding"] = finding.clone();
            previous["state"] = json!("open");
            previous["history"]
                .as_array_mut()
                .expect("validated history")
                .push(json!({"round": round, "state": "open", "evidence": null}));
            continue;
        }
        ledger.insert(
            id.to_string(),
            json!({
                "kind": if must_fix { "must_fix" } else { "follow_up" },
                "state": "open", "finding": finding, "history": []
            }),
        );
    }
    let defects: Vec<Value> = ledger
        .values()
        .filter(|entry| entry["kind"] == "must_fix" && entry["state"] == "open")
        .map(|entry| entry["finding"].clone())
        .collect();
    Ok((Value::Object(ledger), json!(defects)))
}

/// Assess only against the tree and claim that the review was bound to.
pub(super) fn assess_repair(
    run: &Run,
    tree: &str,
    review: &RrReviewReceipt,
    screening_passed: bool,
    size: SizeVerdict,
) -> Result<(Decision, BTreeMap<String, bool>)> {
    require_review_tree(&run.journal, review, tree)?;
    let parsed = parse_repair_review(&review.answer).map_err(GatewayError)?;
    let claimed: BTreeMap<_, _> = run
        .claimed
        .iter()
        .map(|path| (path.clone(), protected_before_exceptions(&run.args, path)))
        .collect();
    if claimed.len() != run.claimed.len() {
        return Err(GatewayError(
            "Repair claim contains duplicate paths.".into(),
        ));
    }
    let facts = rr_path_facts(&run.git, tree, &claimed)?;
    let mut admission = parsed.admission(
        &run.args.repo_norm,
        &claimed,
        &facts,
        screening_passed,
        size,
    );
    if admission.open_evidence_gap {
        admission.open_evidence_gap = !review.answer["gaps"].as_array().is_some_and(|gaps| {
            gaps.iter().all(|gap| {
                gap["what"].as_str().is_some_and(|what| {
                    let identity = super::super::review_rounds::gap_identity(what);
                    run.gaps.iter().any(|existing| {
                        existing.state == super::super::GapState::Accepted
                            && super::super::review_rounds::gap_identity(&existing.evidence.what)
                                == identity
                    })
                })
            })
        });
    }
    let decision = review_repair_plan::decide(admission);
    Ok((decision, claimed))
}

/// An existing owner wait or expert authorization takes precedence over a new repair.
pub(super) fn assess_round_repair(
    run: &Run,
    round: u32,
    tree: &str,
    review: &RrReviewReceipt,
    screening_passed: bool,
    size: SizeVerdict,
) -> Result<Option<(Decision, BTreeMap<String, bool>)>> {
    if round == 0
        || round > run.args.rounds
        || run
            .gaps
            .iter()
            .any(|gap| gap.state == super::super::GapState::Open)
        || run.journal.events().iter().any(|row| {
            row["round"] == round
                && ((row["kind"] == "waiting" && row["reason"] == super::super::REVIEW_ROUND_LIMIT)
                    || (row["kind"] == "rerun"
                        && row["answerType"] == super::super::REVIEW_ROUND_LIMIT))
        })
    {
        return Ok(None);
    }
    let assessed = assess_repair(run, tree, review, screening_passed, size)?;
    let prior_convergence = run.journal.events().iter().any(|row| {
        row["kind"] == "waiting"
            && row["reason"] == super::super::NOT_CONVERGING
            && row["round"] == round
    });
    if prior_convergence && matches!(&assessed.0, Decision::Admit(_)) {
        return Ok(None);
    }
    Ok(Some(assessed))
}

pub(super) fn pin_round_wait(run: &mut Run, pin: RrRoundPin<'_>) -> Result<()> {
    if !pin.is_valid() {
        return Err(GatewayError("Invalid repair owner candidate.".into()));
    }
    let step = format!("rr owner pin {}", pin.round);
    let input = json!({"round": pin.round, "gapCycle": pin.gap_cycle,
        "candidate": pin.candidate, "tree": pin.tree});
    let rows: Vec<_> = run
        .journal
        .events()
        .iter()
        .filter(|row| row["step"] == step)
        .collect();
    if let Some(row) = rows.first() {
        if rows.len() != 1
            || row["kind"] != "rr owner pin"
            || row["input"] != input
            || row["digest"] != super::super::sha256_hex(input.to_string())
        {
            return Err(GatewayError(
                "Repair owner candidate differs from its saved pin.".into(),
            ));
        }
        return Ok(());
    }
    if run.journal.events().iter().any(|row| {
        row["kind"] == "waiting"
            && (row["reason"] == super::super::REVIEW_ROUND_LIMIT
                || (row["reason"] == super::super::NOT_CONVERGING
                    && row["step"]
                        == format!("{} {}.repair", super::super::NOT_CONVERGING, pin.round)))
            && row["round"] == pin.round
    }) {
        return Err(GatewayError(
            "Repair owner question has no candidate pin.".into(),
        ));
    }
    run.journal.append(
        json!({"kind": "rr owner pin", "step": step, "round": pin.round,
        "input": input, "digest": super::super::sha256_hex(input.to_string())}),
    )?;
    Ok(())
}

    };
}
pub(crate) use rr_loop_assessment_items;

#[cfg(test)]
mod pin_resume_regression {
    use super::super::{gateway, sha256_hex, Config, Git};
    use super::*;
    use crate::code_package::review_request::review_repair_request::parse_repair_review;
    use crate::code_package::review_rounds::review_repair_review::{
        recovery::{rr_recover_review, RrReviewRecovery},
        RrReviewKey,
    };
    use crate::code_package::run_loop::review_repair_loop::resume_pinned_review_with;
    use serde_json::json;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use zodchi_flow_engine::models::Pick;

    #[test]
    fn saved_pin_resumes_the_same_request_once_and_ambiguous_history_halts() {
        for only in [false, true] {
            let root = std::env::temp_dir().join(format!(
                "rr-review-cut-{}-{}",
                std::process::id(),
                rand::random::<u64>()
            ));
            fs::create_dir_all(&root).unwrap();
            let git = Git::new(&root);
            git.run(&["init", "--quiet", "--template="]).unwrap();
            git.run(&["config", "user.name", "Fixture"]).unwrap();
            git.run(&["config", "user.email", "fixture@localhost"])
                .unwrap();
            let tree = git
                .run_env(&["mktree"], &[], Some(b""))
                .unwrap()
                .trim()
                .to_string();
            let candidate = git
                .run_env(&["commit-tree", &tree], &[], Some(b"fixture"))
                .unwrap()
                .trim()
                .to_string();
            let cfg = Config {
                root: Some(root.clone()),
                jobs_dir: Some(root.join("jobs")),
                home: root.join("home"),
                roles_dir: root.join("roles"),
                codex_bin: root.join("unused"),
                accounts: Vec::new(),
                max_parallel_jobs: 1,
                standalone: true,
            };
            let pick =
                Pick::from_json(&json!({"provider":"codex", "model":"fixture", "effort":"medium"}));
            let key = RrReviewKey {
                round: 2,
                gap_cycle: 3,
                candidate: &candidate,
                tree: &tree,
                pick: &pick,
            };
            let run_id = "fixture-pin-cut";
            let step = if only {
                "rr review-only 2.3"
            } else {
                "rr review 2.3"
            };
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let server = format!("http://{}", listener.local_addr().unwrap());
            fs::create_dir_all(&cfg.home).unwrap();
            let fixture_file = "fixture-auth";
            fs::write(cfg.home.join(fixture_file), ["fixture", "value"].concat()).unwrap();
            let field = ["token", "File"].concat();
            let mut settings = json!({"server":server});
            settings[field.as_str()] = json!(fixture_file);
            fs::write(cfg.home.join("flow.json"), settings.to_string()).unwrap();
            let request = json!({"prompt":"Saved reviewed request", "keepThread":false,
                "role":{"name":"reviewer", "model":pick.model, "effort":pick.effort,
                    "outputSchema":{}, "server":server, "user":"fixture"}});
            let digest = sha256_hex(request.to_string());
            let request_file = format!(
                "requests/rr-{}-2-3-{digest}.json",
                if only { "review-only" } else { "review" }
            );
            let gateway_key = gateway::base_key(run_id, step, 1);
            {
                let mut journal = Journal::create(&cfg.home, run_id, &json!({})).unwrap();
                let _lock = journal.lock().unwrap();
                journal.write_value(&request_file, &request).unwrap();
                let mut input = json!({"gapCycle":3, "candidate":candidate, "tree":tree, "pick":pick.to_json(),
                    "key":gateway_key, "requestDigest":digest, "request":request_file});
                if only {
                    input["primarySize"] =
                        json!({"verdict":"too_large", "bytes": super::super::LIMIT_PROMPT + 1});
                }
                journal.append(json!({"kind":"rr review pin", "step":step, "round":2, "attempt":1, "input":input})).unwrap();
            }
            let (mut journal, _) = Journal::open(&cfg.home, run_id).unwrap();
            let _lock = journal.lock().unwrap();
            journal.load().unwrap();
            assert!(matches!(
                rr_recover_review(&mut journal, &cfg, &git, run_id, &key).unwrap(),
                RrReviewRecovery::NoIntent
            ));
            let answer = json!({"verdict":"approved", "summary":"Checked", "findings":[], "notVerified":[], "gaps":[], "repair":null});
            let journal_dir = journal.dir.clone();
            let expected_key = gateway_key.clone();
            let expected_request = request.clone();
            let expected_digest = digest.clone();
            let response = answer.clone();
            let pin_seq = journal.last_event().unwrap()["seq"].as_u64().unwrap();
            let transport = std::thread::spawn(move || {
                for index in 0..3 {
                    let (mut socket, _) = listener.accept().unwrap();
                    socket
                        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                        .unwrap();
                    let mut bytes = Vec::new();
                    let (header_end, length) = loop {
                        let mut part = [0; 4096];
                        let count = socket.read(&mut part).unwrap();
                        assert!(count > 0);
                        bytes.extend_from_slice(&part[..count]);
                        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                            let headers = String::from_utf8_lossy(&bytes[..end]);
                            let length = headers
                                .lines()
                                .find_map(|line| {
                                    let (name, value) = line.split_once(':')?;
                                    name.eq_ignore_ascii_case("content-length")
                                        .then(|| value.trim().parse::<usize>().unwrap())
                                })
                                .unwrap_or(0);
                            break (end + 4, length);
                        }
                    };
                    while bytes.len() < header_end + length {
                        let mut part = [0; 4096];
                        let count = socket.read(&mut part).unwrap();
                        assert!(count > 0);
                        bytes.extend_from_slice(&part[..count]);
                    }
                    let reply = if index == 0 {
                        assert!(bytes.starts_with(b"POST /v1/jobs "));
                        let sent: Value =
                            serde_json::from_slice(&bytes[header_end..header_end + length])
                                .unwrap();
                        assert_eq!(sent["key"], expected_key);
                        assert_eq!(sent["prompt"], expected_request["prompt"]);
                        for field in ["model", "effort"] {
                            assert_eq!(sent[field], expected_request["role"][field]);
                        }
                        assert_eq!(sent["role"], expected_request["role"]["name"]);
                        assert_eq!(sent["schema"], expected_request["role"]["outputSchema"]);
                        let events = fs::read_to_string(journal_dir.join("events.jsonl")).unwrap();
                        let intents: Vec<Value> = events
                            .lines()
                            .map(|line| serde_json::from_str(line).unwrap())
                            .filter(|row: &Value| row["kind"] == "intent")
                            .collect();
                        assert_eq!(intents.len(), 1);
                        assert_eq!(intents[0]["key"], expected_key);
                        assert_eq!(intents[0]["pinSeq"], pin_seq);
                        assert_eq!(intents[0]["digest"], expected_digest);
                        let saved = fs::read_to_string(
                            journal_dir.join(intents[0]["request"].as_str().unwrap()),
                        )
                        .unwrap();
                        assert_eq!(
                            serde_json::from_str::<Value>(&saved).unwrap(),
                            expected_request
                        );
                        json!({"job":{"key":expected_key}, "created":true})
                    } else if index == 1 {
                        json!({"job":{"key":expected_key, "status":"succeeded"}})
                    } else {
                        response.clone()
                    };
                    let body = reply.to_string();
                    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", body.len(), body).unwrap();
                }
            });
            let result = resume_pinned_review_with(
                &mut journal,
                &cfg,
                &git,
                run_id,
                &key,
                |journal, cfg, call, exact, is_only| {
                    gateway::exact::submit_exact(journal, cfg, call, exact, |value| {
                        if is_only && value.get("repair") != Some(&Value::Null) {
                            return Err("Review-only answer must have a null repair.".into());
                        }
                        parse_repair_review(value).map(|_| ())
                    })
                },
            )
            .unwrap();
            transport.join().unwrap();
            let receipt = match result {
                RrReviewRecovery::Complete(receipt)
                | RrReviewRecovery::ReviewOnlyComplete(receipt) => receipt,
                _ => panic!("expected saved review"),
            };
            assert_eq!(receipt.answer, answer);
            assert_eq!(
                journal
                    .events()
                    .iter()
                    .filter(|row| row["kind"] == "intent")
                    .count(),
                1
            );
            let replay = resume_pinned_review_with(
                &mut journal,
                &cfg,
                &git,
                run_id,
                &key,
                |_, _, _, _, _| panic!("completed request must not be submitted again"),
            )
            .unwrap();
            assert!(matches!(
                replay,
                RrReviewRecovery::Complete(_) | RrReviewRecovery::ReviewOnlyComplete(_)
            ));

            let ambiguous_id = "fixture-ambiguous";
            let mut ambiguous = Journal::create(&cfg.home, ambiguous_id, &json!({})).unwrap();
            let _ambiguous_lock = ambiguous.lock().unwrap();
            ambiguous.write_value(&request_file, &request).unwrap();
            let ambiguous_key = gateway::base_key(ambiguous_id, step, 1);
            let mut input = json!({"gapCycle":3, "candidate":candidate, "tree":tree, "pick":pick.to_json(),
                "key":ambiguous_key, "requestDigest":digest, "request":request_file});
            if only {
                input["primarySize"] =
                    json!({"verdict":"too_large", "bytes": super::super::LIMIT_PROMPT + 1});
            }
            ambiguous.append(json!({"kind":"rr review pin", "step":step, "round":2, "attempt":1, "input":input})).unwrap();
            ambiguous
                .append(
                    json!({"kind":"submitted", "step":step, "round":2, "attempt":1,
                "key":ambiguous_key, "created":true}),
                )
                .unwrap();
            let refused = resume_pinned_review_with(
                &mut ambiguous,
                &cfg,
                &git,
                ambiguous_id,
                &key,
                |_, _, _, _, _| panic!("ambiguous history must not submit"),
            )
            .unwrap();
            assert!(matches!(refused, RrReviewRecovery::Refused(_)));
        }
    }
}
