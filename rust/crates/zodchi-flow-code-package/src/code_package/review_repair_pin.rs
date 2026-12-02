use super::review_repair_commit::review_repair_inspect::{RrPublication, RrPublicationProof};
use super::review_repair_episode::RrReceiptId;
use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RrPinKind {
    Failed,
    Isolated,
}

pub(super) struct RrPinKey<'a> {
    pub(super) kind: RrPinKind,
    pub(super) round: u32,
    pub(super) fixes_used: u32,
    pub(super) parent: &'a str,
    pub(super) tree: &'a str,
    pub(super) check_seq: u64,
    pub(super) check_digest: &'a str,
}

fn hex_id(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn object_type(git: &Git, oid: &str, expected: &str) -> Result<()> {
    if !hex_id(oid, &[40, 64])
        || git
            .run(&["--no-replace-objects", "cat-file", "-t", oid])?
            .trim()
            != expected
    {
        return fail("Invalid repair pin object type.");
    }
    let resolved = git.run(&[
        "--no-replace-objects",
        "rev-parse",
        "--verify",
        "--end-of-options",
        oid,
    ])?;
    if resolved.trim() != oid {
        return fail("Repair pin object id is not full.");
    }
    Ok(())
}

fn direct_ref(git: &Git, reference: &str) -> Result<Option<String>> {
    let symbolic = git.output(
        &["symbolic-ref", "--quiet", "--no-recurse", reference],
        &[],
        None,
    )?;
    if symbolic.status.code() != Some(1)
        || !symbolic.stdout.is_empty()
        || !symbolic.stderr.is_empty()
    {
        return fail("Repair pin ref is symbolic or cannot be inspected.");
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
        return fail("Cannot inspect repair pin ref.");
    }
    if output.stdout.is_empty() {
        return Ok(None);
    }
    let row = std::str::from_utf8(&output.stdout)
        .map_err(|_| GatewayError("Invalid repair pin ref output.".into()))?;
    let fields: Vec<_> = row.strip_suffix('\n').unwrap_or("").split('\t').collect();
    if fields.len() != 3
        || fields[0] != reference
        || !hex_id(fields[1], &[40, 64])
        || !fields[2].is_empty()
    {
        return fail("Malformed repair pin ref output.");
    }
    Ok(Some(fields[1].to_string()))
}

fn verify_commit(git: &Git, commit: &str, parent: &str, tree: &str, unchanged: bool) -> Result<()> {
    object_type(git, tree, "tree")?;
    if unchanged {
        if commit != parent {
            return fail("Unchanged repair pin differs from parent.");
        }
        return Ok(());
    }
    if commit == parent {
        return fail("Changed repair pin equals parent.");
    }
    object_type(git, commit, "commit")?;
    let output = git.output(
        &["--no-replace-objects", "cat-file", "commit", commit],
        &[],
        None,
    )?;
    if !output.status.success() {
        return fail("Cannot read repair pin commit.");
    }
    let separator = output
        .stdout
        .windows(2)
        .position(|bytes| bytes == b"\n\n")
        .ok_or_else(|| GatewayError("Missing repair pin header separator.".into()))?;
    let mut lines = output.stdout[..separator].split(|b| *b == b'\n');
    let tree_header = [b"tree ".as_slice(), tree.as_bytes()].concat();
    let parent_header = [b"parent ".as_slice(), parent.as_bytes()].concat();
    if lines.next() != Some(tree_header.as_slice())
        || lines.next() != Some(parent_header.as_slice())
        || lines.any(|line| line.starts_with(b"tree ") || line.starts_with(b"parent "))
    {
        return fail("Repair pin commit headers differ.");
    }
    Ok(())
}

struct RrPinSaved {
    step: String,
    reference: String,
    project_root: String,
    unchanged: bool,
    current: Option<String>,
    intent: Option<Value>,
    done: Option<Value>,
}

impl RrPinSaved {
    fn binding(&self, key: &RrPinKey<'_>, commit: &str, message: &str) -> Value {
        json!({
            "projectRoot": self.project_root, "ref": self.reference, "old": null, "parent": key.parent,
            "tree": key.tree, "commit": commit, "fixesUsed": key.fixes_used, "message": message,
            "check": { "seq": key.check_seq, "digest": key.check_digest },
        })
    }

    fn result(&self, key: &RrPinKey<'_>, commit: &str, intent: &RrReceiptId) -> Value {
        json!({
            "ref": self.reference, "commit": commit, "tree": key.tree, "parent": key.parent,
            "round": key.round, "intentSeq": intent.seq, "intentDigest": intent.digest,
        })
    }
}

fn load_pin_saved(project: &Git, journal: &Journal, key: &RrPinKey<'_>) -> Result<RrPinSaved> {
    let id = journal
        .dir
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .ok_or_else(|| GatewayError("Invalid repair pin run id.".into()))?;
    if key.round == 0
        || key.check_seq == 0
        || key.fixes_used > 3
        || !hex_id(key.parent, &[40, 64])
        || !hex_id(key.tree, &[40, 64])
        || !hex_id(key.check_digest, &[64])
    {
        return fail("Invalid repair pin request.");
    }
    let (step, reference) = match key.kind {
        RrPinKind::Failed => (
            format!("rr retain failed {}.{}", key.round, key.fixes_used),
            format!(
                "refs/zodchi/rr/failed/{id}/{}/{}",
                key.round, key.fixes_used
            ),
        ),
        RrPinKind::Isolated => (
            format!("rr pin isolated {}", key.round),
            format!("refs/zodchi/rr/isolated/{id}/{}", key.round),
        ),
    };
    project.run(&["check-ref-format", &reference])?;
    let root = std::fs::canonicalize(&project.root)?;
    let root = root
        .to_str()
        .ok_or_else(|| GatewayError("Invalid project root.".into()))?
        .to_string();
    let check_step = review_repair_checks::rr_checks_step(key.round, key.fixes_used);
    if journal.attempt(&check_step) != 1 || journal.attempt(&step) != 1 {
        return fail("Invalid repair pin attempt.");
    }
    let checks: Vec<_> = journal
        .events()
        .iter()
        .filter(|e| e["step"] == check_step && e["kind"] == "done")
        .collect();
    if checks.len() != 1 {
        return fail("Repair check receipt is missing or duplicated.");
    }
    let check = checks[0];
    let result = &check["result"];
    let evidence = result["evidence"]
        .as_array()
        .ok_or_else(|| GatewayError("Missing check evidence.".into()))?;
    if check["round"] != key.round
        || check["attempt"] != 1
        || check["seq"].as_u64() != Some(key.check_seq)
        || sha256_hex(result.to_string()) != key.check_digest
        || result["tree"] != key.tree
        || !result["refused"].is_null()
        || match key.kind {
            RrPinKind::Failed => result["ok"] != false || evidence.is_empty(),
            RrPinKind::Isolated => result["ok"] != true,
        }
    {
        return fail("Repair check receipt differs.");
    }
    let mut intent = None;
    let mut done = None;
    for event in journal
        .events()
        .iter()
        .filter(|e| e["step"] == step && (e["kind"] == "intent" || e["kind"] == "done"))
    {
        if event["round"] != key.round || event["attempt"] != 1 {
            return fail("Repair pin record belongs to another attempt.");
        }
        let slot = if event["kind"] == "intent" {
            &mut intent
        } else {
            &mut done
        };
        if slot.replace(event.clone()).is_some() {
            return fail("Duplicate repair pin record.");
        }
    }
    if intent.is_none() && done.is_some() {
        return fail("Repair pin receipt has no intent.");
    }
    object_type(project, key.parent, "commit")?;
    let parent_tree = project.run(&[
        "--no-replace-objects",
        "rev-parse",
        "--verify",
        "--end-of-options",
        &format!("{}^{{tree}}", key.parent),
    ])?;
    let unchanged = parent_tree.trim() == key.tree;
    if unchanged && key.kind == RrPinKind::Isolated {
        return fail("Isolated repair pin is unchanged.");
    }
    let current = direct_ref(project, &reference)?;
    Ok(RrPinSaved {
        step,
        reference,
        project_root: root,
        unchanged,
        current,
        intent,
        done,
    })
}

fn classify_pin_saved(
    project: &Git,
    journal: &Journal,
    key: &RrPinKey<'_>,
    saved: &RrPinSaved,
    message: Option<&str>,
) -> Result<RrPublication> {
    let Some(row) = &saved.intent else {
        if saved.current.is_some() {
            return fail("Unrecorded repair pin ref exists.");
        }
        if key.check_seq > journal.events().len() as u64 {
            return fail("Repair check sequence follows the pin intent.");
        }
        return Ok(RrPublication::Missing);
    };
    let commit = row["binding"]["commit"]
        .as_str()
        .ok_or_else(|| GatewayError("Missing pin commit.".into()))?;
    let saved_message = row["binding"]["message"]
        .as_str()
        .ok_or_else(|| GatewayError("Repair pin intent differs.".into()))?;
    let expected = saved.binding(key, commit, message.unwrap_or(saved_message));
    let digest = sha256_hex(expected.to_string());
    let seq = row["seq"]
        .as_u64()
        .filter(|seq| *seq > key.check_seq)
        .ok_or_else(|| GatewayError("Invalid pin intent sequence.".into()))?;
    if row["effect"] != "rr pin" || row["binding"] != expected || row["digest"] != digest {
        return fail("Repair pin intent differs.");
    }
    verify_commit(project, commit, key.parent, key.tree, saved.unchanged)?;
    let intent = RrReceiptId { seq, digest };
    let receipt = saved.result(key, commit, &intent);
    if let Some(done) = &saved.done {
        if done["seq"].as_u64().is_none_or(|seq| seq <= intent.seq)
            || done["result"] != receipt
            || saved.current.as_deref() != Some(commit)
        {
            return fail("Completed repair pin differs.");
        }
        return Ok(RrPublication::Complete {
            publication: RrPublicationProof {
                intent,
                receipt: receipt.clone(),
            },
            done: RrReceiptId {
                seq: done["seq"].as_u64().unwrap_or(0),
                digest: sha256_hex(receipt.to_string()),
            },
        });
    }
    match saved.current.as_deref() {
        Some(value) if value == commit => {
            Ok(RrPublication::Published(RrPublicationProof { intent, receipt }))
        }
        Some(_) => fail("Repair pin ref conflicts."),
        None => Ok(RrPublication::IntentOnly {
            intent,
            index_planned: false,
            expected: Some(receipt),
        }),
    }
}

pub(super) fn rr_inspect_pin(
    project: &Git,
    journal: &Journal,
    key: &RrPinKey<'_>,
    message: Option<&str>,
) -> RrPublication {
    load_pin_saved(project, journal, key)
        .and_then(|saved| classify_pin_saved(project, journal, key, &saved, message))
        .unwrap_or_else(RrPublication::Conflict)
}

pub(super) fn rr_pin(
    project: &Git,
    stage: &Git,
    journal: &mut Journal,
    key: &RrPinKey<'_>,
    message: &str,
) -> Result<Value> {
    let saved = load_pin_saved(project, journal, key)?;
    let classified = classify_pin_saved(project, journal, key, &saved, Some(message))?;
    let step = &saved.step;
    let reference = &saved.reference;
    let (commit, intent) = match classified {
        RrPublication::Complete { publication, .. } => return Ok(publication.receipt),
        RrPublication::Published(publication) => {
            let result = publication.receipt;
            journal.append(json!({
                "kind": "done", "step": step, "round": key.round, "attempt": 1, "result": result,
            }))?;
            return Ok(result);
        }
        RrPublication::IntentOnly {
            intent,
            expected: Some(result),
            ..
        } => {
            (result["commit"].as_str().unwrap_or("").to_string(), intent)
        }
        RrPublication::Missing => {
            let commit = if saved.unchanged {
                key.parent.to_string()
            } else {
                object_type(stage, key.parent, "commit")?;
                object_type(stage, key.tree, "tree")?;
                let made = stage.run_env(
                    &[
                        "--no-replace-objects",
                        "commit-tree",
                        key.tree,
                        "-p",
                        key.parent,
                        "--no-gpg-sign",
                        "-F",
                        "-",
                    ],
                    &[],
                    Some(message.as_bytes()),
                )?;
                let made = made.trim().to_string();
                if !hex_id(&made, &[40, 64]) {
                    return fail("Invalid created pin commit.");
                }
                if std::fs::canonicalize(&stage.root)? != std::fs::canonicalize(&project.root)? {
                    let revisions = format!("{made}\n^{}\n", key.parent);
                    let pack = stage.output(
                        &["--no-replace-objects", "pack-objects", "--stdout", "--revs"],
                        &[],
                        Some(revisions.as_bytes()),
                    )?;
                    if !pack.status.success() || pack.stdout.is_empty() {
                        return fail("Cannot prepare repair pin pack.");
                    }
                    project.run_env(
                        &["--no-replace-objects", "index-pack", "--stdin", "--strict"],
                        &[],
                        Some(&pack.stdout),
                    )?;
                }
                made
            };
            verify_commit(project, &commit, key.parent, key.tree, saved.unchanged)?;
            let bound = saved.binding(key, &commit, message);
            let digest = sha256_hex(bound.to_string());
            cut(&format!("before intent {step}"));
            journal.append(json!({
                "kind": "intent", "effect": "rr pin", "step": step, "round": key.round,
                "attempt": 1, "digest": digest, "binding": bound,
            }))?;
            cut(&format!("intent {step}"));
            let seq = journal
                .events()
                .last()
                .and_then(|e| e["seq"].as_u64())
                .ok_or_else(|| GatewayError("Missing pin intent sequence.".into()))?;
            (commit, RrReceiptId { seq, digest })
        }
        RrPublication::IntentOnly { .. } => unreachable!(),
        RrPublication::Conflict(error) => return Err(error),
    };
    let result = saved.result(key, &commit, &intent);
    match saved.current.as_deref() {
        Some(value) if value == commit => {}
        Some(_) => return fail("Repair pin ref conflicts."),
        None => {
            let zero = "0".repeat(commit.len());
            let update = project.run(&["update-ref", "--no-deref", reference, &commit, &zero]);
            let actual = direct_ref(project, reference)?;
            if actual.as_deref() != Some(commit.as_str()) {
                return match update {
                    Err(error) => Err(error),
                    Ok(_) => fail("Repair pin ref did not settle."),
                };
            }
            cut(step);
        }
    }
    journal.append(json!({
        "kind": "done", "step": step, "round": key.round, "attempt": 1, "result": result,
    }))?;
    Ok(result)
}

#[cfg(test)]
#[path = "review_repair_pin_tests.rs"]
mod tests;
