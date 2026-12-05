use serde_json::{json, Value};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};
use zodchi_flow_engine::{
    boundary::Exit,
    checks, claims, cleanup,
    git::Git,
    journal::{self, Journal, SHUTDOWN_REQUEST},
    patch,
};

pub(crate) struct Workspace<'a> {
    pub(crate) name: &'a str,
    pub(crate) git: &'a Git,
}

pub(crate) enum Point {
    ProbePath,
    ReadPath,
    SnapshotDurable,
    ClaimReleased,
}

fn capture(
    binding: &Value,
    paths: &[String],
    workspaces: &[Workspace<'_>],
    point: &mut impl FnMut(Point) -> Result<()>,
) -> Result<Value> {
    let baseline_error = || GatewayError("Post-expert workspace baseline does not match.".into());
    let path_error = || GatewayError("Post-expert workspace path is not a regular file.".into());
    let scope_error = || {
        GatewayError("Post-expert workspace has edits that cannot be preserved in scope.".into())
    };
    let rows = binding["workspaces"]
        .as_array()
        .ok_or_else(baseline_error)?;
    if rows.len() != workspaces.len() {
        return Err(baseline_error());
    }
    let mut captured = serde_json::Map::new();
    let mut total = 0u64;
    for (row, workspace) in rows.iter().zip(workspaces) {
        let root = row["root"].as_str().ok_or_else(baseline_error)?;
        let head = row["head"].as_str().ok_or_else(baseline_error)?;
        let bound_root = std::fs::canonicalize(root).map_err(|_| baseline_error())?;
        let actual_root =
            std::fs::canonicalize(&workspace.git.root).map_err(|_| baseline_error())?;
        if row["name"] != workspace.name
            || bound_root != actual_root
            || claims::norm(&bound_root.to_string_lossy())?
                != claims::norm(&actual_root.to_string_lossy())?
            || workspace.git.rev("HEAD").ok().as_deref() != Some(head)
        {
            return Err(baseline_error());
        }
        if Git::with_preview(|| workspace.git.dirty())?
            .iter()
            .any(|path| patch::claimed_as(paths, path).as_deref() != Some(path))
            || !workspace.git.staged_paths(head, paths)?.is_empty()
        {
            return Err(scope_error());
        }
        let mut files = serde_json::Map::new();
        for path in paths {
            point(Point::ProbePath)?;
            if !patch::plain(path) || !patch::no_links(&workspace.git.root, path) {
                return Err(path_error());
            }
            let entry = workspace.git.entry_at(head, path)?;
            if entry.as_ref().is_some_and(|(mode, kind, _)| {
                kind != "blob" || (mode != "100644" && mode != "100755")
            }) {
                return Err(path_error());
            }
            let file = workspace.git.root.join(path);
            let metadata = match std::fs::symlink_metadata(&file) {
                Ok(metadata) if metadata.file_type().is_file() => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    files.insert(path.clone(), Value::Null);
                    continue;
                }
                _ => return Err(path_error()),
            };
            total = total.saturating_add(metadata.len());
            if total > 64 * 1024 * 1024 {
                return fail("Post-expert snapshot could not be sealed.");
            }
            let index_mode = workspace.git.index_mode(path)?;
            if index_mode
                .as_deref()
                .is_some_and(|mode| mode != "100644" && mode != "100755")
            {
                return Err(path_error());
            }
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o111 != 0 {
                    "100755"
                } else {
                    "100644"
                }
            };
            #[cfg(not(unix))]
            let mode = index_mode.as_deref().unwrap_or("100644");
            point(Point::ReadPath)?;
            let bytes = std::fs::read(file)
                .map_err(|_| GatewayError("Post-expert snapshot could not be sealed.".into()))?;
            if bytes.len() as u64 != metadata.len() {
                return fail("Post-expert snapshot could not be sealed.");
            }
            files.insert(path.clone(), json!({"bytes": bytes, "mode": mode}));
        }
        if captured
            .insert(
                workspace.name.to_string(),
                json!({"baseline": row, "files": files}),
            )
            .is_some()
        {
            return Err(baseline_error());
        }
    }
    Ok(Value::Object(captured))
}

pub(in crate::code_package) fn bound_wait(run: &Value, waiting: &Value) -> bool {
    run["inputs"]["args"]["isolated"] == true
        && waiting["kind"] == "waiting"
        && waiting["reason"] == "review round limit"
        && waiting["expertUsed"] == true
        && waiting["postExpert"]["version"] == 1
        && waiting["postExpert"]["mode"] == "isolated"
        && waiting["postExpert"]["writerMode"] == "expert"
        && waiting["postExpert"]["base"].is_string()
        && waiting["postExpert"]["branch"].is_string()
        && waiting["postExpert"]["candidate"]["ref"].is_string()
        && waiting["postExpert"]["candidate"]["commit"].is_string()
        && waiting["postExpert"]["candidate"]["tree"].is_string()
        && waiting["postExpert"]["reviewSeq"].is_u64()
        && waiting["postExpert"]["reviewDigest"].is_string()
        && waiting["postExpert"]["paths"]
            .as_array()
            .is_some_and(|paths| !paths.is_empty())
        && waiting["postExpert"]["workspaces"]
            .as_array()
            .is_some_and(|rows| !rows.is_empty())
}

fn result_for(run: &Value, id: &str, answer: &Value, binding: &Value, digest: &str) -> Value {
    let mut result = json!({"runId": id, "status": "closed", "verdict": "closed", "approved": false,
        "candidate": binding["candidate"], "preservation": {"digest": digest}});
    if answer["ownerAnswer"] == "correct" {
        result["correction"] = json!({"status": "not_started", "sourceRunId": id, "draft": {
            "repo": run["repo"], "label": answer["correction"]["label"], "brief": answer["correction"]["brief"],
            "isolated": true, "files": answer["correction"]["files"]}});
    }
    result
}

pub(crate) fn record_post_expert_answer(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    text: &str,
    max_chars: usize,
    max_bytes: usize,
) -> Result<Exit> {
    let waiting = journal::last_state_event(journal.events())
        .filter(|waiting| bound_wait(run, waiting))
        .cloned()
        .ok_or_else(|| {
            GatewayError("This run has no current bound post-expert decision.".into())
        })?;
    let _shutdown = cleanup::lock_shutdown(journal)?
        .ok_or_else(|| GatewayError("Post-expert owner answer is invalid.".into()))?;
    if journal.file(SHUTDOWN_REQUEST).try_exists()?
        || text.len() > max_bytes
        || text.chars().count() > max_chars
        || text.contains('\0')
    {
        return fail("Post-expert owner answer is invalid.");
    }
    let form = super::super::owner_io::choice_form(id, run, &waiting)
        .ok_or_else(|| GatewayError("Post-expert owner answer is invalid.".into()))?;
    let parsed = form
        .parse(text.trim().as_bytes(), max_chars, max_bytes)
        .map_err(|_| {
            let is_correction = text
                .lines()
                .next()
                .is_some_and(|line| line.trim().eq_ignore_ascii_case("correct"));
            let has_scope = text.lines().skip(1).any(|line| {
                line.split_once(':').is_some_and(|(field, value)| {
                    field.trim().eq_ignore_ascii_case("path") && !value.trim().is_empty()
                })
            });
            GatewayError(
                if is_correction && !has_scope {
                    "Post-expert correction scope is invalid."
                } else {
                    "Post-expert owner answer is invalid."
                }
                .into(),
            )
        })?;
    let mut correction = Value::Null;
    if parsed.choice == "correct" {
        let held = waiting["postExpert"]["paths"]
            .as_array()
            .ok_or_else(|| GatewayError("Post-expert correction scope is invalid.".into()))?;
        let fields = &parsed.fields;
        // Reuse the same argument parser used when a package is started.
        zodchi_flow_engine::args::parse(&json!({
            "label": fields["label"][0], "brief": "draft", "repo": ".", "files": ["draft"]
        }))
        .map_err(|_| GatewayError("Post-expert correction label is invalid.".into()))?;
        let paths = fields
            .get("path")
            .ok_or_else(|| GatewayError("Post-expert correction scope is invalid.".into()))?;
        let mut seen = std::collections::HashSet::new();
        for path in paths {
            let path = path
                .as_str()
                .filter(|path| patch::plain(path))
                .ok_or_else(|| GatewayError("Post-expert correction scope is invalid.".into()))?;
            if !held.iter().any(|value| value.as_str() == Some(path))
                || !seen.insert(path.to_lowercase())
            {
                return fail("Post-expert correction scope is invalid.");
            }
        }
        correction =
            json!({"label": fields["label"][0], "brief": fields["brief"][0], "files": paths});
    }
    journal.append(
        json!({"kind": "rerun", "step": waiting["step"], "answerType": "post-expert",
        "ownerAnswer": parsed.choice, "explanation": parsed.explanation, "questionSeq": waiting["seq"],
        "questionDigest": sha256_hex(waiting.to_string()), "correction": correction}),
    )?;
    Ok(Exit {
        code: 0,
        result: json!({"runId": id, "status": "ready", "answeredQuestions": [1]}),
    })
}

pub(crate) fn resume_post_expert(
    journal: &mut Journal,
    run: &Value,
    id: &str,
    project: &Git,
    workspaces: &[Workspace<'_>],
    quiesce: impl FnOnce(&Journal) -> Result<()>,
    mut point: impl FnMut(Point) -> Result<()>,
) -> Result<Option<Exit>> {
    let events = journal.events().to_vec();
    let answers: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "rerun" && row["answerType"] == "post-expert")
        .collect();
    if answers.is_empty() {
        return Ok(None);
    }
    let conflict = || GatewayError("Post-expert preservation records conflict.".into());
    if answers.len() != 1 {
        return Err(conflict());
    }
    let answer = answers[0];
    let waiting = events
        .iter()
        .find(|row| row["seq"] == answer["questionSeq"] && row["kind"] == "waiting")
        .ok_or_else(conflict)?;
    let answer_index = events
        .iter()
        .position(|row| row["seq"] == answer["seq"])
        .ok_or_else(conflict)?;
    if journal::last_state_event(&events[..answer_index])
        .is_none_or(|row| row["seq"] != waiting["seq"])
        || events[answer_index + 1..]
            .iter()
            .any(|row| row["kind"] == "rerun")
    {
        return Err(conflict());
    }
    if !bound_wait(run, waiting) || run["isolated"] == false || binding_mode_invalid(waiting) {
        return fail("Post-expert preservation requires the bound isolated mode.");
    }
    if answer["questionDigest"] != sha256_hex(waiting.to_string()) {
        return Err(conflict());
    }
    let binding = &waiting["postExpert"];
    if !matches!(answer["ownerAnswer"].as_str(), Some("preserve" | "correct"))
        || answer["seq"]
            .as_u64()
            .zip(waiting["seq"].as_u64())
            .is_none_or(|(a, b)| a <= b)
    {
        return Err(conflict());
    }
    if let Some(rows) = binding["workspaces"].as_array() {
        for row in rows.iter().filter(|row| row["name"] == "writer") {
            let prepared = events
                .iter()
                .find(|event| event["seq"] == row["preparationSeq"])
                .ok_or_else(conflict)?;
            if prepared["kind"] != "writer prepared"
                || prepared["step"] != "expert round"
                || row["preparationDigest"] != sha256_hex(prepared.to_string())
                || prepared["snapshot"]["workspace"] != row["preparationRoot"]
            {
                return fail("Post-expert workspace baseline does not match.");
            }
        }
    }
    let paths: Vec<String> = binding["paths"]
        .as_array()
        .ok_or_else(conflict)?
        .iter()
        .map(|value| value.as_str().map(str::to_owned).ok_or_else(conflict))
        .collect::<Result<_>>()?;
    let mut seen = std::collections::HashSet::new();
    for path in &paths {
        if !patch::plain(path) {
            return fail("Post-expert workspace path is not a regular file.");
        }
        if !seen.insert(path.to_lowercase())
            || paths.iter().any(|other| {
                let a = path.to_lowercase();
                let b = other.to_lowercase();
                a != b && (a.starts_with(&(b.clone() + "/")) || b.starts_with(&(a + "/")))
            })
        {
            return fail("Post-expert correction scope is invalid.");
        }
    }
    if answer["ownerAnswer"] == "correct" {
        let correction = &answer["correction"];
        let selected = correction["files"].as_array().ok_or_else(conflict)?;
        let mut distinct = std::collections::HashSet::new();
        if correction["label"]
            .as_str()
            .is_none_or(|value| value.trim().is_empty())
            || correction["brief"]
                .as_str()
                .is_none_or(|value| value.trim().is_empty())
            || selected.is_empty()
            || selected.iter().any(|value| {
                value.as_str().is_none_or(|path| {
                    !patch::plain(path)
                        || !paths.iter().any(|held| held == path)
                        || !distinct.insert(path.to_lowercase())
                })
            })
        {
            return Err(conflict());
        }
    } else if !answer["correction"].is_null() {
        return Err(conflict());
    }
    let label = run["inputs"]["args"]["label"]
        .as_str()
        .ok_or_else(conflict)?;
    let repo = run["repo"].as_str().ok_or_else(conflict)?;
    let dir = claims::claims_dir(&claims::norm(repo)?);
    let claim_path = claims::file(&dir, label);
    let proofs: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "post-expert snapshot")
        .collect();
    let intents: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "post-expert release intent")
        .collect();
    let closed: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "closed")
        .collect();
    let finished: Vec<_> = events
        .iter()
        .filter(|row| row["kind"] == "finished")
        .collect();
    if proofs.len() > 1 || intents.len() > 1 || closed.len() > 1 || finished.len() > 1 {
        return Err(conflict());
    }
    let artifact = journal.read_value("post-expert.json");
    let proof_error = || GatewayError("Post-expert snapshot proof does not match.".into());
    if artifact.is_none() && journal.file("post-expert.json").try_exists()? {
        return Err(proof_error());
    }
    if let Some(proof) = proofs.first() {
        let snapshot = artifact.as_ref().ok_or_else(proof_error)?;
        if proof["digest"] != sha256_hex(snapshot.to_string())
            || snapshot["authorization"] != *answer
            || snapshot["binding"] != *binding
            || proof["questionSeq"] != answer["questionSeq"]
            || proof["answerSeq"] != answer["seq"]
        {
            return Err(proof_error());
        }
    } else if !intents.is_empty() || !closed.is_empty() || !finished.is_empty() {
        return Err(conflict());
    }
    if let Some(intent) = intents.first() {
        if proofs
            .first()
            .is_none_or(|proof| intent["digest"] != proof["digest"])
            || intent["answerSeq"] != answer["seq"]
        {
            return Err(proof_error());
        }
    }
    if !finished.is_empty() {
        let result = journal.read_value("result.json").ok_or_else(conflict)?;
        let snapshot = artifact.as_ref().ok_or_else(proof_error)?;
        let expected = result_for(run, id, answer, binding, &sha256_hex(snapshot.to_string()));
        if closed.first().is_none_or(|row| row["result"] != result)
            || result != expected
            || intents.is_empty()
            || finished[0]["verdict"] != "closed"
        {
            return Err(conflict());
        }
        return Ok(Some(Exit { code: 2, result }));
    }
    let claim = zodchi_core::util::read_stored(&claim_path);
    let receipt = journal.read_value("post-expert-release.json");
    if receipt.is_none() && journal.file("post-expert-release.json").try_exists()? {
        return Err(conflict());
    }
    if let Some(receipt) = &receipt {
        if intents.first().is_none_or(|intent| {
            receipt != &json!({"runId": id, "answerSeq": answer["seq"], "digest": intent["digest"]})
        }) {
            return Err(conflict());
        }
    }
    let released = !intents.is_empty()
        && (claim
            .as_ref()
            .is_some_and(|claim| claim["run"] == id && claim["status"] == "closed")
            || (receipt.is_some() && claim.as_ref().is_none_or(|claim| claim["run"] != id)));
    if !released && !closed.is_empty() {
        return Err(conflict());
    }
    if released && proofs.is_empty() {
        return Err(conflict());
    }
    if !released {
        if !claims::holds(&dir, label, id, &paths) {
            return fail("Post-expert claim release did not settle.");
        }
        let actual_claim = claim.as_ref().ok_or_else(conflict)?;
        let claim_files = actual_claim["files"].as_array().ok_or_else(conflict)?;
        if claim_files.len() != paths.len()
            || paths.iter().any(|path| !claim_files.contains(&json!(path)))
        {
            return fail("Post-expert correction scope is invalid.");
        }
        let candidate = &binding["candidate"];
        let base = binding["base"].as_str().ok_or_else(conflict)?;
        let commit = candidate["commit"].as_str().ok_or_else(conflict)?;
        let tree = candidate["tree"].as_str().ok_or_else(conflict)?;
        let reference = candidate["ref"].as_str().ok_or_else(conflict)?;
        let round = waiting["round"].as_u64().ok_or_else(conflict)?;
        let cycle = binding["privacyCycle"].as_u64().unwrap_or(0);
        let expected = if cycle == 0 {
            format!("refs/zodchi/candidates/{id}/{round}")
        } else {
            format!("refs/zodchi/candidates/{id}/privacy-{round}-{cycle}/{round}")
        };
        let review = events
            .iter()
            .find(|row| row["seq"] == binding["reviewSeq"])
            .ok_or_else(conflict)?;
        if std::fs::canonicalize(repo)
            .ok()
            .zip(std::fs::canonicalize(&project.root).ok())
            .is_none_or(|(a, b)| a != b)
            || binding["base"] != run["base"]
            || binding["branch"] != run["branch"]
            || candidate["round"] != waiting["round"]
            || review["kind"] != "done"
            || !review["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("review "))
            || review["seq"]
                .as_u64()
                .zip(waiting["seq"].as_u64())
                .is_none_or(|(a, b)| a >= b)
            || events.iter().any(|row| {
                row["kind"] == "done"
                    && row["step"]
                        .as_str()
                        .is_some_and(|step| step.starts_with("review "))
                    && row["seq"]
                        .as_u64()
                        .zip(review["seq"].as_u64())
                        .is_some_and(|(a, b)| a > b)
                    && row["seq"]
                        .as_u64()
                        .zip(waiting["seq"].as_u64())
                        .is_some_and(|(a, b)| a < b)
            })
            || binding["reviewDigest"] != sha256_hex(review.to_string())
            || reference != expected
            || !crate::candidate::retained_candidate_matches(project, reference, commit, tree, base)
                .unwrap_or(false)
            || project
                .changes(base, commit)?
                .iter()
                .any(|(_, path)| patch::claimed_as(&paths, path).as_deref() != Some(path))
        {
            return fail("Post-expert candidate receipt does not match.");
        }
        quiesce(journal)?;
        checks::reap_unended(journal)?;
        let captured = capture(binding, &paths, workspaces, &mut point).map_err(|error| {
            if artifact.is_some() {
                proof_error()
            } else {
                error
            }
        })?;
        let snapshot = json!({"authorization": answer, "binding": binding, "candidate": candidate, "workspaces": captured});
        if let Some(existing) = artifact.as_ref() {
            if existing != &snapshot {
                return Err(proof_error());
            }
        } else {
            journal
                .write_value("post-expert.json", &snapshot)
                .map_err(|_| GatewayError("Post-expert snapshot could not be sealed.".into()))?;
            if journal.read_value("post-expert.json").as_ref() != Some(&snapshot) {
                return Err(proof_error());
            }
        }
        let digest = sha256_hex(snapshot.to_string());
        if proofs.is_empty() {
            journal.append(json!({"kind": "post-expert snapshot", "digest": digest, "questionSeq": answer["questionSeq"], "answerSeq": answer["seq"]}))?;
            point(Point::SnapshotDurable)?;
        }
        if capture(binding, &paths, workspaces, &mut point).map_err(|_| proof_error())? != captured
            || !crate::candidate::retained_candidate_matches(project, reference, commit, tree, base)
                .unwrap_or(false)
            || !claims::holds(&dir, label, id, &paths)
        {
            return Err(proof_error());
        }
        if intents.is_empty() {
            journal.append(json!({"kind": "post-expert release intent", "digest": digest, "answerSeq": answer["seq"]}))?;
        }
        let release_receipt = json!({"runId": id, "answerSeq": answer["seq"], "digest": digest});
        if receipt
            .as_ref()
            .is_some_and(|saved| saved != &release_receipt)
        {
            return Err(conflict());
        }
        if receipt.is_none() {
            journal.write_value("post-expert-release.json", &release_receipt)?;
            if journal.read_value("post-expert-release.json").as_ref() != Some(&release_receipt) {
                return Err(conflict());
            }
        }
        if !claims::close(&dir, label, id, "closed")? {
            return fail("Post-expert claim release did not settle.");
        }
        point(Point::ClaimReleased)?;
    }
    let snapshot = journal
        .read_value("post-expert.json")
        .ok_or_else(proof_error)?;
    let digest = sha256_hex(snapshot.to_string());
    let result = result_for(run, id, answer, binding, &digest);
    if journal
        .read_value("result.json")
        .is_some_and(|saved| saved != result)
    {
        return Err(conflict());
    }
    if let Some(row) = closed.first() {
        if row["result"] != result {
            return Err(conflict());
        }
    } else {
        journal.append(json!({"kind": "closed", "result": result}))?;
    }
    journal.write_value("result.json", &result)?;
    journal.append(json!({"kind": "finished", "verdict": "closed"}))?;
    zodchi_flow_engine::gateway::finish_writer_threads(journal);
    Ok(Some(Exit { code: 2, result }))
}

fn binding_mode_invalid(waiting: &Value) -> bool {
    waiting["postExpert"]["writerMode"] != "expert"
}

#[cfg(test)]
#[path = "post_expert_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "post_expert_regression_tests.rs"]
mod regression_tests;
