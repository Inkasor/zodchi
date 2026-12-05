use super::launch::tests_first_lifecycle::manifest;
use super::*;

pub(super) fn rr_saved_index_paths(
    git: &Git,
    claimed: &[String],
    parent: &str,
    made: &str,
) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for path in claimed {
        if git.exists_at(parent, path)? || git.exists_at(made, path)? {
            paths.push(path.clone());
        }
    }
    Ok(paths)
}

pub(super) fn scope_template(paths: &Value) -> String {
    serde_json::to_string_pretty(paths).expect("JSON paths can be formatted")
}

pub(super) fn is_apply_refusal(waiting: &Value) -> bool {
    waiting["step"]
        .as_str()
        .is_some_and(|step| step.starts_with("apply "))
        && matches!(
            waiting["reason"].as_str(),
            Some("claim conflict" | "patch refused" | "stale patch" | "patch outside the claim")
        )
}

pub(super) fn scope_paths(run: &Value, wait: &Value, file: &str) -> Result<Value> {
    let mut raw = String::new();
    std::fs::File::open(file)?
        .take(SCOPE_MAX_BYTES as u64 + 1)
        .read_to_string(&mut raw)?;
    let mut keys = HashSet::new();
    let fold = |path: &str| claims::fold(run["repo"].as_str().unwrap_or(""), path);
    let names: Vec<String> = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .ok().filter(|names: &Vec<String>| raw.len() <= SCOPE_MAX_BYTES && !names.is_empty()
            && names.iter().all(|path| patch::plain(path) && keys.insert(fold(path))))
        .ok_or_else(|| GatewayError("Reply needs a scope decision file containing a JSON array of distinct relative file paths.".into()))?;
    if let Some(pending) = wait["scope"].as_array() {
        if names.len() != pending.len()
            || pending
                .iter()
                .any(|path| path.as_str().is_none_or(|path| !keys.contains(&fold(path))))
        {
            return fail(format!(
                "Reply needs approval for precisely these paths:\n{}",
                scope_template(&wait["scope"])
            ));
        }
        Ok(wait["scope"].clone())
    } else {
        Ok(json!(names))
    }
}

pub(super) fn scope_approval(journal: &Journal, wait: &Value, files: Value) -> Value {
    let step = wait["step"].as_str().unwrap_or("");
    json!({
        "step": step, "attempt": wait["attempt"].as_u64().unwrap_or_else(|| u64::from(journal.attempt(step))),
        "round": journal::scope_round(wait), "files": files, "allowCheckChanges": files,
    })
}

pub fn shutdown_candidate(run: &Value, id: &str) -> Option<Value> {
    let repo = run["repo"].as_str()?;
    let project = Git::new(Path::new(repo));
    let normal = candidate::latest(&project, id).ok().flatten();
    // Waiting snapshots have their own refs so a later fix can still pin the
    // reviewed tree under the ordinary round ref. Prefer that ordinary ref
    // once it exists for the same round.
    let prefix = format!("refs/zodchi/candidates/{id}/check-fixes/");
    let Ok(refs) = project.run(&["for-each-ref", "--format=%(refname)", &prefix]) else {
        return normal;
    };
    let waiting = refs
        .lines()
        .filter_map(|reference| {
            let (round, fixes) = reference.strip_prefix(&prefix)?.split_once('/')?;
            Some((
                round.parse::<u32>().ok()?,
                fixes.parse::<u32>().ok()?,
                reference,
            ))
        })
        .max_by_key(|(round, fixes, _)| (*round, *fixes));
    if let Some((round, _, reference)) = waiting {
        if normal
            .as_ref()
            .and_then(|value| value["round"].as_u64())
            .unwrap_or(0)
            < u64::from(round)
        {
            let commit = project.rev(reference).ok()?;
            let tree = project.rev(&format!("{commit}^{{tree}}")).ok()?;
            return Some(
                json!({ "commit": commit, "tree": tree, "ref": reference, "round": round }),
            );
        }
    }
    normal
}

pub(super) fn claim_keys(files: &[String]) -> Vec<String> {
    files.iter().map(|file| file.to_lowercase()).collect()
}

pub(super) fn rr_claim_transition(
    dir: &Path,
    label: &str,
    run: &str,
    original: &[String],
    added: &[String],
    action: claims::ExactClaimAction,
) -> Result<bool> {
    let original_keys = claim_keys(original);
    let added_keys = claim_keys(added);
    let mut seen = HashSet::new();
    if original
        .iter()
        .chain(added)
        .any(|path| !patch::plain(path) || claims::norm(path).ok().as_deref() != Some(path))
        || original_keys
            .iter()
            .chain(&added_keys)
            .any(|key| !seen.insert(key))
    {
        return fail("Repair writer claim membership differs.");
    }
    claims::exact_claim(dir, label, run, &original_keys, &added_keys, action)
}

pub(super) fn rr_replay_exec(exec: &mut Vec<String>, paths: &[String], post_exec: &[String]) {
    exec.retain(|path| !paths.contains(path));
    for path in post_exec {
        if !exec.contains(path) {
            exec.push(path.clone());
        }
    }
}

pub(super) use super::review_repair_checks::{rr_candidate_tree, rr_verify_tree_modes};

pub(super) fn claim_refusal(dir: &Path, conflicts: &[String]) -> String {
    format!(
        "Open packages claim the same files: {}. Finish them, or close a stale one (status \"closed\" in {}).",
        conflicts.join("; "),
        dir.display()
    )
}

pub(super) fn normalized(path: &str) -> String {
    let mut parts = Vec::new();
    let path = path.replace('\\', "/").to_lowercase();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    parts.join("/")
}

pub(super) fn overlaps(left: &str, right: &str) -> bool {
    let left = normalized(left);
    let right = normalized(right);
    left == right || left.starts_with(&(right.clone() + "/")) || right.starts_with(&(left + "/"))
}

pub(super) fn frozen_paths(pin: &Value) -> Vec<String> {
    let mut frozen = vec![".zodchi/verify.json".to_string()];
    if let Some(items) = pin["frozen"].as_array() {
        for item in items {
            for path in [item["path"].as_str(), item["target"]["manifest"].as_str()]
                .into_iter()
                .flatten()
            {
                frozen.push(path.to_string());
            }
        }
    }
    frozen
}

pub(super) fn inline_hosts(pin: &Value) -> Vec<&Value> {
    pin["registrations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|registration| registration["kind"] == "inline")
        .collect()
}

pub(super) fn host_valid(pin: &Value, path: &str, source: &str, baseline: &str) -> bool {
    let (Some(current), Some(original)) = (inner_attributes(source), inner_attributes(baseline))
    else {
        return false;
    };
    if current != original {
        return false;
    }
    let mut groups = std::collections::BTreeMap::<String, Vec<String>>::new();
    for host in inline_hosts(pin)
        .into_iter()
        .filter(|host| host["path"] == path)
    {
        let Some(entries) = host["entries"].as_array() else {
            return false;
        };
        for entry in entries {
            let (Some(anchor), Some(module)) = (entry["anchor"].as_str(), entry["module"].as_str())
            else {
                return false;
            };
            groups
                .entry(anchor.to_string())
                .or_default()
                .push(module.to_string());
        }
    }
    let mut projected = source.to_string();
    let mut probes = Vec::new();
    for (index, (anchor, modules)) in groups.iter().enumerate() {
        if source
            .match_indices(anchor)
            .filter(|(offset, _)| {
                let rest = &source[*offset + anchor.len()..];
                (*offset == 0 || source.as_bytes().get(offset - 1) == Some(&b'\n'))
                    && (anchor.ends_with('\n')
                        || rest.is_empty()
                        || rest.starts_with('\n')
                        || rest.starts_with("\r\n"))
            })
            .count()
            != 1
        {
            return false;
        }
        let mut suffix = String::new();
        for module in modules {
            if !anchor.ends_with('\n') {
                suffix.push('\n');
            }
            suffix.push_str(&format!("#[cfg(test)]\nmod {module};\n"));
        }
        let sequence = format!("{anchor}{suffix}");
        let matches: Vec<_> = projected
            .match_indices(&sequence)
            .filter(|(offset, _)| {
                *offset == 0 || projected.as_bytes().get(offset - 1) == Some(&b'\n')
            })
            .map(|(offset, _)| offset)
            .collect();
        if matches.len() != 1 {
            return false;
        }
        let start = matches[0] + anchor.len();
        let probe = format!("// zodchi registration probe {index}\n");
        if projected.contains(&probe) {
            return false;
        }
        let separator = if anchor.ends_with('\n') { "" } else { "\n" };
        projected.replace_range(start..start + suffix.len(), &format!("{separator}{probe}"));
        probes.push((probe, modules));
    }
    probes.into_iter().all(|(probe, modules)| {
        projected.find(&probe).is_some_and(|offset| {
            modules
                .iter()
                .all(|module| args::preparation_item_anchor(&projected, offset, &probe, module))
        })
    })
}

pub(super) fn tests_first_context(journal: &Journal, run: &Value, git: &Git) -> Result<()> {
    let inputs = &run["inputs"];
    let may_restore = !journal.events().iter().any(|event| {
        matches!(
            event["kind"].as_str(),
            Some("tests-first admitted" | "tests-first execution intent" | "tests-first prepared")
        )
    });
    let parent = run["testsFirstReceipt"]["parent"]
        .as_str()
        .ok_or_else(red_error)?;
    let brief_path = inputs["brief"].as_str().ok_or_else(red_error)?;
    let brief_file = journal.file("brief.md");
    let brief = match std::fs::symlink_metadata(&brief_file) {
        Ok(metadata) if metadata.is_file() && args::preparation_ordinary_metadata(&metadata) => {
            std::fs::read(&brief_file)?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && may_restore => {
            let bytes = std::fs::read(brief_path)?;
            if inputs["briefSha256"] != sha256_hex(&bytes) {
                return Err(red_error());
            }
            journal.write_bytes("brief.md", &bytes)?;
            bytes
        }
        _ => return Err(red_error()),
    };
    if inputs["briefSha256"] != sha256_hex(&brief) {
        return Err(red_error());
    }
    let review = match red_entry(git, parent, "REVIEW.md")? {
        Some((mode, kind, _)) if kind == "blob" && matches!(mode.as_str(), "100644" | "100755") => {
            red_blob(git, parent, "REVIEW.md")?
        }
        _ => None,
    };
    if inputs["reviewMd"] != json!(review.is_some()) {
        return Err(red_error());
    }
    match (
        std::fs::symlink_metadata(journal.file("REVIEW.base.md")),
        review,
    ) {
        (Ok(metadata), Some(bytes))
            if metadata.is_file() && args::preparation_ordinary_metadata(&metadata) =>
        {
            if std::fs::read(journal.file("REVIEW.base.md"))? != bytes {
                return Err(red_error());
            }
        }
        (Err(error), Some(bytes))
            if error.kind() == std::io::ErrorKind::NotFound && may_restore =>
        {
            journal.write_bytes("REVIEW.base.md", &bytes)?;
        }
        (Err(error), None) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(red_error()),
    }
    match std::fs::symlink_metadata(journal.file("initialized")) {
        Ok(metadata)
            if metadata.is_file()
                && args::preparation_ordinary_metadata(&metadata)
                && std::fs::read(journal.file("initialized"))? == b"1\n" => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && may_restore => {
            journal.write_text("initialized", "1\n")?;
        }
        _ => return Err(red_error()),
    }
    Ok(())
}

impl Run {
    pub(super) fn check_tests_first_patch_impl(&mut self, step: &str, patch: &Patch) -> Step<()> {
        let pin = manifest(&self.journal);
        let Some(pin) = self.infra(step, pin)? else {
            return Ok(());
        };
        let frozen = frozen_paths(&pin);
        for change in &patch.changes {
            for candidate in std::iter::once(change.path.as_str()).chain(change.from.as_deref()) {
                if let Some(path) = frozen.iter().find(|path| overlaps(path, candidate)) {
                    return self.stop_tests_first_freeze(
                        step,
                        format!("tests-first: frozen path changed: {path}"),
                    );
                }
                for host in inline_hosts(&pin) {
                    if let Some(path) = host["path"].as_str().filter(|path| {
                        overlaps(path, candidate)
                            && (candidate != *path
                                || change.op != "modify"
                                || change.from.is_some())
                    }) {
                        return self.stop_tests_first_freeze(
                            step,
                            format!("tests-first: pinned registration changed: {path}"),
                        );
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_tests_first_plan_impl(
        &mut self,
        step: &str,
        plan: &patch::Plan,
    ) -> Step<()> {
        let pin = manifest(&self.journal);
        let Some(pin) = self.infra(step, pin)? else {
            return Ok(());
        };
        for candidate in plan.after.keys() {
            if let Some(path) = frozen_paths(&pin)
                .iter()
                .find(|path| overlaps(path, candidate))
            {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: frozen path changed: {path}"),
                );
            }
        }
        for host in inline_hosts(&pin) {
            let Some(path) = host["path"].as_str() else {
                return self.infra(step, Err(red_error()));
            };
            if plan
                .after
                .keys()
                .any(|candidate| overlaps(path, candidate) && candidate != path)
            {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: pinned registration changed: {path}"),
                );
            }
            if plan.after.contains_key(path) && !plan.writes.contains_key(path) {
                return self.infra(step, Err(red_error()));
            }
            if let Some(image) = plan.writes.get(path) {
                let original = red_blob(&self.git, &self.seed, path)
                    .and_then(|bytes| bytes.ok_or_else(red_error));
                let original = self.infra(step, original)?;
                let entry = red_entry(&self.git, &self.seed, path)
                    .and_then(|entry| entry.ok_or_else(red_error));
                let entry = self.infra(step, entry)?;
                let original = std::str::from_utf8(&original).map_err(|_| red_error());
                let original = self.infra(step, original)?;
                let valid = image
                    .as_deref()
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .is_some_and(|source| {
                        entry.1 == "blob"
                            && (entry.0 == "100755") == plan.exec.iter().any(|item| item == path)
                            && host_valid(&pin, path, source, original)
                    });
                if !valid {
                    return self.stop_tests_first_freeze(
                        step,
                        format!("tests-first: pinned registration changed: {path}"),
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn check_tests_first_preview(&mut self, step: &str, proposal: &Patch) -> Step<()> {
        let pin = manifest(&self.journal);
        let Some(pin) = self.infra(step, pin)? else {
            return Ok(());
        };
        let touches_host = proposal.changes.iter().any(|change| {
            inline_hosts(&pin).iter().any(|host| {
                host["path"].as_str().is_some_and(|path| {
                    overlaps(path, &change.path)
                        || change
                            .from
                            .as_deref()
                            .is_some_and(|from| overlaps(path, from))
                })
            })
        });
        if !touches_host {
            return Ok(());
        }
        let mut claims = self.claimed.clone();
        claims.extend(patch::outside(proposal, &claims));
        let mut preview_args = self.args.clone();
        preview_args.protect.clear();
        for change in &proposal.changes {
            preview_args
                .allow_check_changes
                .push(change.path.to_lowercase());
            if let Some(from) = &change.from {
                preview_args.allow_check_changes.push(from.to_lowercase());
            }
        }
        let preview = Git::with_preview(|| {
            patch::plan(&self.git, &preview_args, &self.seed, proposal, &claims)
        });
        let preview = self.infra(step, preview)?;
        match preview {
            Ok(plan) => self.check_tests_first_plan(step, &plan),
            Err(_) => self.infra(
                step,
                Err(GatewayError(
                    "tests-first: inline proposal cannot be verified".into(),
                )),
            ),
        }
    }

    pub(super) fn check_tests_first_writer_workspace_impl(
        &mut self,
        step: &str,
        root: &Path,
    ) -> Step<()> {
        let pin = manifest(&self.journal);
        let Some(pin) = self.infra(step, pin)? else {
            return Ok(());
        };
        let dirty = Git::with_preview(|| Git::new(root).dirty());
        for changed in self.infra(step, dirty)? {
            if let Some(path) = frozen_paths(&pin)
                .iter()
                .find(|path| overlaps(path, &changed))
            {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: frozen path changed: {path}"),
                );
            }
            for host in inline_hosts(&pin) {
                if let Some(path) = host["path"]
                    .as_str()
                    .filter(|path| overlaps(path, &changed) && changed != *path)
                {
                    return self.stop_tests_first_freeze(
                        step,
                        format!("tests-first: pinned registration changed: {path}"),
                    );
                }
            }
        }
        for path in frozen_paths(&pin) {
            let alias = workspace_alias(root, &path);
            if self.infra(step, alias)? {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: frozen path changed: {path}"),
                );
            }
            let baseline = red_blob(&self.git, &self.seed, &path)
                .and_then(|bytes| bytes.ok_or_else(red_error));
            let baseline = self.infra(step, baseline)?;
            let entry = red_entry(&self.git, &self.seed, &path)
                .and_then(|entry| entry.ok_or_else(red_error));
            let entry = self.infra(step, entry)?;
            let mode_ok = if entry.1 == "blob" {
                ordinary_mode(root, &path, &entry.0)
            } else {
                Err(red_error())
            };
            let mode_ok = self.infra(step, mode_ok)?;
            if !mode_ok {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: frozen path changed: {path}"),
                );
            }
            let actual = workspace_bytes(root, &path);
            let actual = self.infra(step, actual)?;
            if actual.as_deref() != Some(baseline.as_slice()) {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: frozen path changed: {path}"),
                );
            }
        }
        for host in inline_hosts(&pin) {
            let Some(path) = host["path"].as_str() else {
                return self.infra(step, Err(red_error()));
            };
            let alias = workspace_alias(root, path);
            if self.infra(step, alias)? {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: pinned registration changed: {path}"),
                );
            }
            let baseline =
                red_blob(&self.git, &self.seed, path).and_then(|bytes| bytes.ok_or_else(red_error));
            let baseline = self.infra(step, baseline)?;
            let entry = red_entry(&self.git, &self.seed, path)
                .and_then(|entry| entry.ok_or_else(red_error));
            let entry = self.infra(step, entry)?;
            let index_mode = Git::with_preview(|| Git::new(root).index_mode(path));
            let index_mode = self.infra(step, index_mode)?;
            let mode_ok = if entry.1 == "blob" {
                ordinary_mode(root, path, &entry.0)
            } else {
                Err(red_error())
            };
            let mode_ok = self.infra(step, mode_ok)?;
            if !mode_ok || index_mode.as_deref() != Some(entry.0.as_str()) {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: pinned registration changed: {path}"),
                );
            }
            let actual = workspace_bytes(root, path);
            let actual = self.infra(step, actual)?;
            let baseline = std::str::from_utf8(&baseline).map_err(|_| red_error());
            let baseline = self.infra(step, baseline)?;
            let valid = actual
                .as_deref()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .is_some_and(|source| host_valid(&pin, path, source, baseline));
            if !valid {
                return self.stop_tests_first_freeze(
                    step,
                    format!("tests-first: pinned registration changed: {path}"),
                );
            }
        }
        Ok(())
    }

    pub(super) fn guard_tests_first_candidate_impl(&self, git: &Git, tree: &str) -> Result<()> {
        let Some(pin) = manifest(&self.journal)? else {
            return Ok(());
        };
        let frozen = frozen_paths(&pin);
        for candidate in red_paths(git, tree)? {
            if let Some(path) = frozen
                .iter()
                .find(|path| candidate.as_str() != path.as_str() && overlaps(path, &candidate))
            {
                return Err(GatewayError(format!(
                    "tests-first: frozen path changed: {path}"
                )));
            }
            for host in inline_hosts(&pin) {
                if let Some(path) = host["path"]
                    .as_str()
                    .filter(|path| candidate != *path && overlaps(path, &candidate))
                {
                    return Err(GatewayError(format!(
                        "tests-first: pinned registration changed: {path}"
                    )));
                }
            }
        }
        for path in frozen {
            let baseline = red_entry(git, &self.seed, &path)?;
            if !baseline.as_ref().is_some_and(|(mode, kind, _)| {
                kind == "blob" && matches!(mode.as_str(), "100644" | "100755")
            }) {
                return Err(red_error());
            }
            if baseline != red_entry(git, tree, &path)? {
                return Err(GatewayError(format!(
                    "tests-first: frozen path changed: {path}"
                )));
            }
        }
        for host in inline_hosts(&pin) {
            let path = host["path"].as_str().ok_or_else(red_error)?;
            let original_entry = red_entry(git, &self.seed, path)?;
            let candidate_entry = red_entry(git, tree, path)?;
            if original_entry.as_ref().map(|entry| (&entry.0, &entry.1))
                != candidate_entry.as_ref().map(|entry| (&entry.0, &entry.1))
            {
                return Err(GatewayError(format!(
                    "tests-first: pinned registration changed: {path}"
                )));
            }
            let original = red_blob(git, &self.seed, path)?.ok_or_else(red_error)?;
            let candidate = red_blob(git, tree, path)?.ok_or_else(|| {
                GatewayError(format!("tests-first: pinned registration changed: {path}"))
            })?;
            let baseline = std::str::from_utf8(&original).map_err(|_| red_error())?;
            let source = std::str::from_utf8(&candidate).map_err(|_| {
                GatewayError(format!("tests-first: pinned registration changed: {path}"))
            })?;
            if !host_valid(&pin, path, source, baseline) {
                return Err(GatewayError(format!(
                    "tests-first: pinned registration changed: {path}"
                )));
            }
        }
        Ok(())
    }
}

impl Run {
    pub(super) fn claim(&mut self) -> Result<Vec<String>> {
        let keys = claim_keys(&self.claimed);
        if let Some(done) = self.done("claim") {
            let conflicts = strings(&done["conflicts"]);
            if conflicts.is_empty()
                && !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys)
            {
                return Ok(vec![format!(
                    "{}: the claim is no longer the open claim of run {} (it was closed or taken over meanwhile)",
                    self.args.label, self.id
                )]);
            }
            return Ok(conflicts);
        }
        let conflicts = claims::open(
            &self.claims_dir,
            &self.args.label,
            &self.id,
            &keys,
            &self.args.brief,
            &self.base,
        )?;
        self.record_done("claim", 0, json!({ "conflicts": conflicts, "file": claims::file(&self.claims_dir, &self.args.label).display().to_string() }))?;
        Ok(conflicts)
    }

    pub(super) fn scope_decision<T>(
        &mut self,
        step: &str,
        writer_step: &str,
        round: u32,
        paths: &[String],
    ) -> Step<T> {
        if let Some(path) = paths.iter().find(|path| !patch::plain(path)) {
            return self.wait_apply_refusal(
                step,
                round,
                "patch refused",
                &format!("{path:?} is not a plain path relative to the repository."),
                None,
            );
        }
        let protected = self.out.contains_key("protectedChanged");
        let reason = self
            .out
            .remove("scopeReason")
            .and_then(|v| v.as_str().map(str::to_owned));
        let mut question = if protected {
            format!(
                "Accept the protected changes to exactly these paths: {}? Reply drop to discard those edits.",
                paths.join(", ")
            )
        } else {
            format!(
                "Accept the saved changes to exactly these additional paths: {}?",
                paths.join(", ")
            )
        };
        if let Some(reason) = reason {
            question.push_str(&format!(" Automatic approval was refused: {reason}."));
        }
        let next = format!(
            "To accept, use zodchi flow reply {} --allow-files <file.json> with exactly the proposed paths, then resume. To change the patch, close this run and start a new package.",
            self.id
        );
        if protected {
            self.out.insert("protectedChanged".into(), json!(paths));
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("protected checks changed at {step}")),
            );
        } else {
            self.out.insert("outsideClaim".into(), json!(paths));
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("patch outside the claim at {step}")),
            );
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("question".into(), json!(question));
        self.out.insert("next".into(), json!(next));
        self.keep_claim = true;
        let attempt = self.attempt(step);
        let already_waiting = self.journal.last_event().is_some_and(|event| {
            event["kind"] == "waiting" && event["step"] == step && event["scope"] == json!(paths)
        });
        if !already_waiting {
            let event = self.journal.append(json!({
                "kind": "waiting", "step": step, "writerStep": writer_step, "round": round, "attempt": attempt,
                "question": question, "next": next, "scope": paths, "reason": if protected { "protected change" } else { "scope" },
            }));
            self.infra(step, event)?;
        }
        Err(Halt)
    }

    /// A refusal is not an apply receipt: retain the writer result and retry planning on resume.
    pub(super) fn wait_apply_refusal<T>(
        &mut self,
        step: &str,
        round: u32,
        reason: &str,
        detail: &str,
        claim: Option<(Vec<String>, Vec<String>)>,
    ) -> Step<T> {
        let question = format!("{detail} Nothing of this patch was applied.");
        let resume = resume_command(&self.id);
        let next = if claim.is_some() {
            format!("Wait for the other package to release the claim, then run {resume}.")
        } else if reason == "stale patch" {
            format!(
                "Resolve the stale patch by restoring the expected checkout state, then run {resume} to retry the saved patch. To change the patch, close this run and start a new package."
            )
        } else {
            "To change the patch, close this run and start a new package.".to_string()
        };
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("{reason} at {step}: {detail}")),
        );
        self.out.insert("question".into(), json!(question));
        self.out.insert("next".into(), json!(next));
        self.keep_claim = true;
        let attempt = self.attempt(step);
        let mut waiting = json!({ "kind": "waiting", "step": step, "round": round,
            "attempt": attempt, "reason": reason, "question": question, "next": next });
        if let Some((conflicts, owners)) = claim {
            waiting["conflicts"] = json!(conflicts);
            self.out
                .insert("conflicts".into(), waiting["conflicts"].clone());
            if !owners.is_empty() {
                waiting["owningRuns"] = json!(owners);
                self.out
                    .insert("owningRuns".into(), waiting["owningRuns"].clone());
            }
        }
        if !self.journal.last_event().is_some_and(|event| {
            waiting
                .as_object()
                .expect("waiting event")
                .iter()
                .all(|(key, value)| event.get(key) == Some(value))
        }) {
            let recorded = self.journal.append(waiting);
            self.infra(step, recorded)?;
        }
        Err(Halt)
    }

    pub(super) fn wait_for_claim<T>(
        &mut self,
        step: &str,
        round: u32,
        conflicts: Vec<String>,
        owners: Vec<String>,
    ) -> Step<T> {
        let detail = format!("Open packages claim these files: {}.", conflicts.join("; "));
        self.wait_apply_refusal(
            step,
            round,
            "claim conflict",
            &detail,
            Some((conflicts, owners)),
        )
    }

    pub(super) fn approved_paths(&self, round: u32) -> Vec<String> {
        let mut seen = HashSet::new();
        journal::scope_approvals(self.journal.events())
            .filter(|approval| journal::scope_round(approval) == u64::from(round.max(1)))
            .flat_map(|approval| strings(&approval["files"]))
            .filter(|path| seen.insert(claims::fold(&self.args.repo_norm, path)))
            .collect()
    }

    pub(super) fn scope_allows(&self, approval: &[String], path: &str) -> bool {
        let key = claims::fold(&self.args.repo_norm, path);
        approval
            .iter()
            .any(|p| claims::fold(&self.args.repo_norm, p) == key)
    }

    pub(super) fn writer_files(&self, round: u32) -> Vec<String> {
        let mut allowed = self.claimed.clone();
        for path in self.approved_paths(round) {
            if patch::claimed_as(&allowed, &path).is_none() {
                allowed.push(path);
            }
        }
        allowed
    }

    pub(super) fn set_changed(&mut self) {
        let root = if self.args.isolated {
            self.git.root.to_string_lossy()
        } else {
            self.args.repo_norm.as_str().into()
        };
        let abs: Vec<String> = self.changed.iter().map(|p| format!("{root}/{p}")).collect();
        if let Some(w) = self.out.get_mut("write") {
            w["changed"] = json!(abs);
        }
        if !self.questions.is_empty() {
            self.out.insert("questions".into(), json!(self.questions));
        }
    }

    pub(super) fn apply_step(&mut self, step: &str, round: u32, p: &Patch) -> Step<()> {
        self.rr_refuse_legacy_apply(step)?;
        self.step = step.to_string();
        if let Some(done) = self.done(step) {
            return self.replay_apply(step, &done);
        }
        let attempt = self.attempt(step);
        if let Some(intent) = self.journal.last("intent", step, attempt).cloned() {
            // The saved plan must be the one the intent names, whole: a lost plan is never read as an empty patch.
            let file = intent["plan"].as_str().unwrap_or("").to_string();
            let saved = self
                .journal
                .read_value(&file)
                .filter(|v| sha256_hex(v.to_string()) == intent["digest"].as_str().unwrap_or(""));
            let loaded = match saved {
                Some(value) => patch::Plan::from_object_json(&self.git, &value),
                None => Ok(None),
            };
            let plan = self.infra(step, loaded)?;
            let Some(plan) = plan else {
                self.halt_infra(step, format!("unknown outcome at {step}"), format!("the saved plan {file} of the interrupted apply is missing or does not match the digest of its intent"));
                return Err(Halt);
            };
            self.check_tests_first_plan(step, &plan)?;
            for k in strings(&intent["claimAdded"]) {
                if patch::claimed_as(&self.claimed, &k).is_none() {
                    self.claimed.push(k);
                }
            }
            self.owns(step)?;
            let state = patch::reconcile(&self.git, &plan);
            match self.infra(step, state)? {
                "applied" => {}
                "partial" => {
                    let r = patch::apply(&self.git.root, &plan);
                    self.infra(step, r)?;
                }
                _ => {
                    self.halt_infra(step, format!("unknown outcome at {step}"), "a file of the patch is neither as before nor as after it; somebody else changed it".into());
                    return Err(Halt);
                }
            }
            let result = json!({ "paths": plan.after.keys().collect::<Vec<_>>(), "claimAdded": intent["claimAdded"], "exec": plan.exec });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return self.replay_apply(step, &result);
        }
        self.check_tests_first_patch(step, p)?;
        self.check_tests_first_preview(step, p)?;
        self.owns(step)?;
        // Outside the claim: refused, or the claim is extended under its lock before anything is written.
        let outside = patch::outside(p, &self.claimed);
        let mut added = Vec::new();
        if let Some(folder) = outside
            .iter()
            .find(|o| plain_ok(o) && self.git.root.join(o.as_str()).is_dir())
        {
            return self.wait_apply_refusal(
                step,
                round,
                "patch refused",
                &format!("{folder} is a folder; a patch names files."),
                None,
            );
        }
        if !outside.is_empty()
            && p.changes
                .iter()
                .all(|c| plain_ok(&c.path) && c.from.as_deref().is_none_or(plain_ok))
        {
            let keys = claim_keys(&outside);
            let (conflicts, owners) =
                candidate::foreign_claims(&self.claims_dir, &self.args.label, &self.id, &keys);
            if !conflicts.is_empty() {
                return self.wait_for_claim(step, round, conflicts, owners);
            }
            let approval = self.approved_paths(round);
            if !self.args.extend_claim {
                let requested: Vec<_> = outside
                    .iter()
                    .filter(|path| !self.scope_allows(&approval, path))
                    .cloned()
                    .collect();
                if !requested.is_empty() {
                    return self.scope_decision(
                        step,
                        step.strip_prefix("apply ").unwrap_or(step),
                        round,
                        &requested,
                    );
                }
            }
            let dirty = Git::with_preview(|| self.git.dirty());
            if let Some(path) = self
                .infra(step, dirty)?
                .into_iter()
                .find(|path| patch::claimed_as(&outside, path).is_some())
            {
                return self.wait_apply_refusal(
                    step,
                    round,
                    "stale patch",
                    &format!("The new claim would overwrite local work at {path}."),
                    None,
                );
            }
            let ext = claims::extend(&self.claims_dir, &self.args.label, &self.id, &keys);
            let conflicts = self.infra(step, ext)?;
            if !conflicts.is_empty() {
                let (current, owners) =
                    candidate::foreign_claims(&self.claims_dir, &self.args.label, &self.id, &keys);
                let owners = if current == conflicts { owners } else { vec![] };
                return self.wait_for_claim(step, round, conflicts, owners);
            }
            self.claimed.extend(outside.iter().cloned());
            added = outside;
        }
        let dropped: Vec<String> = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "protected dropped"
                    && event["step"] == step
                    && event["round"] == round
            })
            .flat_map(|event| strings(&event["paths"]))
            .collect();
        let mut retained = p.clone();
        retained.changes.retain(|change| {
            !self.scope_allows(&dropped, &change.path)
                && change
                    .from
                    .as_deref()
                    .is_none_or(|path| !self.scope_allows(&dropped, path))
        });
        let planned = Git::with_preview(|| {
            patch::plan(&self.git, &self.args, &self.seed, &retained, &self.claimed)
        });
        let planned = self.infra(step, planned)?;
        let plan = match planned {
            Ok(plan) => plan,
            Err(Refusal::Protected(paths)) => {
                self.out.insert("protectedChanged".into(), json!(paths));
                return self.scope_decision(
                    step,
                    step.strip_prefix("apply ").unwrap_or(step),
                    round,
                    &paths,
                );
            }
            Err(refusal) => {
                let (reason, detail) = match refusal {
                    Refusal::Outside(paths) => ("patch outside the claim", paths.join(", ")),
                    Refusal::Protected(paths) => ("protected change", paths.join(", ")),
                    Refusal::BadPath(why) => ("patch refused", why),
                    Refusal::Stale(why) => ("stale patch", why),
                    Refusal::EditConflict(why) => ("patch refused", why),
                };
                return self.wait_apply_refusal(step, round, reason, &detail, None);
            }
        };
        self.check_tests_first_plan(step, &plan)?;
        let file = format!("plans/{}.json", gateway::slug(step));
        let reference = format!("refs/zodchi/plans/{}/{}", self.id, gateway::slug(step));
        let saved = plan.to_object_json(&self.git, &reference);
        let saved = self.infra(step, saved)?;
        let w = self.journal.write_value(&file, &saved);
        self.infra(step, w)?;
        let digest = sha256_hex(saved.to_string());
        let r = self.record_intent(
            step,
            round,
            "apply patch",
            &digest,
            json!({
                "plan": file, "claimAdded": added, "paths": plan.after.keys().collect::<Vec<_>>(),
            }),
        );
        self.infra(step, r)?;
        let a = patch::apply(&self.git.root, &plan);
        self.infra(step, a)?;
        cut(step);
        let result = json!({ "paths": plan.after.keys().collect::<Vec<_>>(), "claimAdded": added, "exec": plan.exec });
        let r = self.record_done(step, round, result.clone());
        self.infra(step, r)?;
        self.replay_apply(step, &result)
    }

    /// Before a write into the work tree: the pinned branch is checked out, and the claim is still this run's open
    /// claim with every claimed file. A claim closed or taken over meanwhile stops the run; nothing is written.
    pub(super) fn owns(&mut self, step: &str) -> Step<()> {
        let on = self.git.branch();
        let on = self.infra(step, on)?;
        if on.as_deref() != Some(self.branch.as_str()) {
            let what = format!(
                "the run writes on {}, but {} is checked out: check it out again",
                self.branch,
                on.unwrap_or_else(|| "a detached HEAD".into())
            );
            self.halt_infra(
                step,
                format!("{step} (the branch of the run is not checked out)"),
                what,
            );
            return Err(Halt);
        }
        let keys: Vec<String> = self.claimed.iter().map(|c| c.to_lowercase()).collect();
        if !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys) {
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("{step} (the claim is not open)")),
            );
            self.out.insert("next".into(), json!(format!("The claim {} is no longer the open claim of this run with all its files (closed or taken over meanwhile). Nothing of {step} was written.", claims::file(&self.claims_dir, &self.args.label).display())));
            return Err(Halt);
        }
        Ok(())
    }

    /// The effect of a recorded apply on the run: its paths and claim extension, or its refusal.
    pub(super) fn replay_apply(&mut self, step: &str, done: &Value) -> Step<()> {
        for k in strings(&done["claimAdded"]) {
            if patch::claimed_as(&self.claimed, &k).is_none() {
                self.claimed.push(k.clone());
            }
            let mut list: Vec<String> = self.out.get("claimAdded").map(strings).unwrap_or_default();
            if !list.contains(&k) {
                list.push(k);
                self.out.insert("claimAdded".into(), json!(list));
            }
        }
        for p in strings(&done["exec"]) {
            if !self.exec.contains(&p) {
                self.exec.push(p);
            }
        }
        let kind = done["refused"].as_str().unwrap_or("");
        if kind.is_empty() {
            for p in strings(&done["paths"]) {
                if !self.changed.contains(&p) {
                    self.changed.push(p);
                }
            }
            return Ok(());
        }
        let nothing = "Nothing of this patch was applied";
        let patch_note = format!("the patch is in the journal {}", self.journal.dir.display());
        match kind {
            "outside" => {
                let paths = strings(&done["paths"]);
                self.out.insert("outsideClaim".into(), json!(paths));
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("patch outside the claim at {step}")),
                );
                self.out.insert("next".into(), json!(format!("The writer's patch names files outside the claim: {}. {nothing}; {patch_note}. Add them to args.files (or run with args.extendClaim true) and start a new run.", paths.join(", "))));
            }
            "conflict" => {
                let c = strings(&done["conflicts"]);
                self.out.insert("conflicts".into(), json!(c));
                self.out.insert("stoppedAt".into(), json!("claim conflict"));
                self.out.insert("next".into(), json!(format!("The patch needs files that another open package claims: {}. {nothing}; settle it with that package.", c.join("; "))));
            }
            "protected" => {
                let paths = strings(&done["paths"]);
                self.out.insert("protectedChanged".into(), json!(paths));
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("protected checks changed at {step}")),
                );
                self.out.insert("next".into(), json!(format!("The patch changes or deletes existing checks: {}. A change must not edit the checks that judge it, so the package stopped before review. {nothing}; {patch_note}. If the change is right, start again with args.allowCheckChanges listing those paths.", paths.join(", "))));
            }
            _ => {
                let why = done["why"].as_str().unwrap_or("");
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!(
                        "{} at {step}: {why}",
                        if kind == "stale" {
                            "stale patch"
                        } else {
                            "patch refused"
                        }
                    )),
                );
                self.out
                    .insert("next".into(), json!(format!("{nothing}; {patch_note}.")));
            }
        }
        Err(Halt)
    }

    /// Commits the checked tree on the branch, path-limited by construction (the parent's tree with the claimed
    /// paths only), after rechecking the branch, the claim and the work tree. Never pushes.
    pub(super) fn commit(
        &mut self,
        n: u32,
        privacy_cycle: u32,
        checks: &Value,
        stamp: &str,
    ) -> Step<Value> {
        let step = if privacy_cycle == 0 {
            format!("commit {n}")
        } else {
            format!("privacy {n}.{privacy_cycle} commit")
        };
        self.step = step.clone();
        self.check_tests_first_tree(&step, checks["tree"].as_str())?;
        if let Some(done) = self.done(&step) {
            self.check_tests_first_commit(
                &step,
                done["commit"].as_str(),
                checks["tree"].as_str().unwrap_or(""),
            )?;
            if let Some(c) = done["commit"].as_str() {
                self.head = c.to_string();
            }
            return Ok(done);
        }
        let attempt = self.attempt(&step);
        let tree = checks["tree"].as_str().unwrap_or("").to_string();
        let events = self.journal.events();
        let intent = events
            .iter()
            .rev()
            .find(|e| e["kind"] == "intent" && e["step"] == step)
            .cloned();
        let made = events
            .iter()
            .rev()
            .find(|e| e["kind"] == "made" && e["step"] == step)
            .and_then(|e| e["commit"].as_str())
            .map(String::from);
        let pending_index = events
            .iter()
            .rev()
            .find(|e| {
                e["step"] == step && (e["kind"] == "index planned" || e["kind"] == "index restored")
            })
            .filter(|e| e["kind"] == "index planned")
            .map(|e| strings(&e["paths"]));
        if let Some(intent) = &intent {
            let parent = intent["parent"].as_str().unwrap_or("");
            let tip = self.git.rev(&self.branch);
            let tip = self.infra(&step, tip)?;
            if made.as_deref() == Some(tip.as_str()) {
                return self.commit_receipt(&step, n, parent, &tip, &tree);
            }
            if let (Some(paths), Some(commit)) = (pending_index, &made) {
                let restored = self.restore_index(&step, n, parent, commit, &tip, &paths);
                self.infra(&step, restored)?;
            }
            if tip != parent {
                self.halt_infra(&step, format!("unknown outcome at {step}"), format!("the branch {} moved to {tip}, which is not the commit this run made for round {n} on {parent} ({})", self.branch, made.as_deref().unwrap_or("none was recorded")));
                return Err(Halt);
            }
        }
        // Recheck the base, the claim and the tree that was checked.
        let tip = self.git.rev(&self.branch);
        let tip = self.infra(&step, tip)?;
        let on = self.git.branch();
        let on = self.infra(&step, on)?;
        if tip != self.head || on.as_deref() != Some(self.branch.as_str()) {
            self.out
                .insert("stoppedAt".into(), json!("commit (the branch moved)"));
            self.out.insert("next".into(), json!(format!("{} is at {tip} (checked out: {}), not at {}: somebody else committed or switched branches during the run. Nothing of round {n} was committed; the work stays in the work tree.", self.branch, on.unwrap_or_else(|| "detached".into()), self.head)));
            return Err(Halt);
        }
        let keys: Vec<String> = self.claimed.iter().map(|c| c.to_lowercase()).collect();
        if !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys) {
            self.out
                .insert("stoppedAt".into(), json!("commit (the claim is not open)"));
            self.out.insert("next".into(), json!(format!("The claim {} is no longer the open claim of this run with all its files. Nothing of round {n} was committed.", claims::file(&self.claims_dir, &self.args.label).display())));
            return Err(Halt);
        }
        let scratch = self.journal.file("tmp");
        let now = self
            .git
            .candidate_tree(&self.head, &self.claimed, &self.exec, &scratch);
        let now = self.infra(&step, now)?;
        if now != tree {
            self.out.insert(
                "stoppedAt".into(),
                json!("commit (the work tree changed after the checks)"),
            );
            self.out.insert("next".into(), json!(format!("A claimed file changed in the work tree after the checks of round {n} ran: the checked tree {tree} is not the tree now ({now}). Nothing was committed.")));
            return Err(Halt);
        }
        let parent_tree = self.git.rev(&format!("{}^{{tree}}", self.head));
        let parent_tree = self.infra(&step, parent_tree)?;
        if parent_tree == tree {
            let receipt = json!({ "commit": null, "parent": self.head, "tree": tree, "note": "nothing to commit" });
            let r = self.record_done(&step, n, receipt.clone());
            self.infra(&step, r)?;
            return Ok(receipt);
        }
        let parent = self.head.clone();
        let message = format!("{}: round {n}\n\n{stamp}\n", self.args.label);
        if intent.is_none() {
            let r = self.record_intent(
                &step,
                n,
                "commit",
                &sha256_hex(format!("{parent}{tree}{message}")),
                json!({ "parent": parent, "tree": tree, "ref": self.branch, "message": message }),
            );
            self.infra(&step, r)?;
        }
        let commit = match made {
            Some(commit) => commit,
            None => {
                let made = self.git.run_env(
                    &["commit-tree", &tree, "-p", &parent, "-F", "-"],
                    &[],
                    Some(message.as_bytes()),
                );
                let commit = self.infra(&step, made)?.trim().to_string();
                let r = self.journal.append(json!({ "kind": "made", "step": step, "round": n, "attempt": attempt, "commit": commit }));
                self.infra(&step, r)?;
                commit
            }
        };
        // The index entries of the claimed paths follow the commit before the branch does, so that after the branch
        // moved the engine never has to touch the index again: an entry that differs from the commit then is
        // somebody's staging. Staged entries that are neither the parent's nor the commit's are somebody's work
        // already: nothing is published.
        let paths = self.index_paths(&parent, &commit);
        let paths = self.infra(&step, paths)?;
        let from_parent = self.git.staged_paths(&parent, &paths);
        let from_parent = self.infra(&step, from_parent)?;
        let from_commit = self.git.staged_paths(&commit, &paths);
        let from_commit = self.infra(&step, from_commit)?;
        let conflicts: Vec<_> = from_commit
            .iter()
            .filter(|p| from_parent.contains(p))
            .cloned()
            .collect();
        if !conflicts.is_empty() {
            let why = format!(
                "staged changes in {} are neither the parent's nor the round's commit",
                conflicts.join(", ")
            );
            self.halt_infra(&step, format!("{step} (staged work in claimed files)"), why);
            return Err(Halt);
        }
        // Only paths that differed from the candidate initially belong to our index transition. Remember them
        // before reset so an interrupted publication can still undo them without touching already-staged work.
        let r = self.journal.append(json!({ "kind": "index planned", "step": step, "round": n, "attempt": attempt, "paths": from_commit }));
        self.infra(&step, r)?;
        let changed = self.git.reset_index_paths(&commit, &from_commit);
        self.infra(&step, changed)?;
        cut(&format!("index {n}"));
        let moved = self.git.run(&[
            "update-ref",
            "-m",
            &format!("zodchi flow {}: round {n}", self.args.label),
            &self.branch,
            &commit,
            &parent,
        ]);
        if let Err(error) = moved {
            let tip = match self.git.rev(&self.branch) {
                Ok(tip) => tip,
                Err(read_error) => {
                    self.halt_infra(
                        &step,
                        format!("unknown outcome at {step}"),
                        format!(
                            "{}; could not verify the branch tip: {}",
                            error.0, read_error.0
                        ),
                    );
                    return Err(Halt);
                }
            };
            if tip == commit {
                return self.commit_receipt(&step, n, &parent, &commit, &tree);
            }
            let restored = self.restore_index(&step, n, &parent, &commit, &tip, &from_commit);
            let why = match restored {
                Ok(()) => error.0,
                Err(rollback) => format!(
                    "{}; restoring the run's index entries failed: {}",
                    error.0, rollback.0
                ),
            };
            let stop = if tip == parent {
                "infrastructure"
            } else {
                "unknown outcome"
            };
            self.halt_infra(&step, format!("{stop} at {step}"), why);
            return Err(Halt);
        }
        cut(&step);
        self.commit_receipt(&step, n, &parent, &commit, &tree)
    }

    /// Restore the run's index entries while keeping any staging and branch changes made by someone else.
    pub(super) fn restore_index(
        &mut self,
        step: &str,
        round: u32,
        parent: &str,
        candidate: &str,
        tip: &str,
        paths: &[String],
    ) -> Result<()> {
        if !paths.is_empty() {
            if self.git.branch()?.as_deref() != Some(self.branch.as_str()) {
                return fail("the checked-out branch changed; its index was left in place");
            }
            let externally_staged = self.git.staged_paths(candidate, paths)?;
            let published_changes: Vec<_> = self
                .git
                .changes(parent, tip)?
                .into_iter()
                .map(|(_, path)| path)
                .collect();
            let ours: Vec<_> = paths
                .iter()
                .filter(|p| !externally_staged.contains(p) && !published_changes.contains(p))
                .cloned()
                .collect();
            self.git.reset_index_paths(parent, &ours)?;
        }
        self.journal.append(json!({ "kind": "index restored", "step": step, "round": round, "attempt": self.attempt(step) }))?;
        Ok(())
    }

    /// The claimed paths the parent or the commit holds: those whose index entries follow the round's commit.
    pub(super) fn index_paths(&self, parent: &str, commit: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for p in &self.claimed {
            if self.git.exists_at(commit, p)? || self.git.exists_at(parent, p)? {
                out.push(p.clone());
            }
        }
        Ok(out)
    }

    /// After the branch moved to the round's commit: the receipt goes into the journal. The index is never touched
    /// here (its entries followed the commit before the branch moved); claimed entries that differ from the commit
    /// now are somebody's staging since, left as they are and named in the receipt. The claim, with every path it was
    /// extended by, must still be this run's.
    pub(super) fn commit_receipt(
        &mut self,
        step: &str,
        n: u32,
        parent: &str,
        commit: &str,
        tree: &str,
    ) -> Step<Value> {
        self.check_tests_first_commit(step, Some(commit), tree)?;
        let keys: Vec<String> = self.claimed.iter().map(|c| c.to_lowercase()).collect();
        if !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys) {
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("{step} (the claim is not open)")),
            );
            self.out.insert("next".into(), json!(format!("The round's commit {commit} is on {}, but the claim {} is no longer the open claim of this run with all its files (closed, narrowed or taken over meanwhile). The index was left as it is; nothing was reviewed.", self.branch, claims::file(&self.claims_dir, &self.args.label).display())));
            return Err(Halt);
        }
        let on = self.git.branch();
        let on = self.infra(step, on)?;
        let mut left = Vec::new();
        if on.as_deref() == Some(self.branch.as_str()) {
            let paths = self.index_paths(parent, commit);
            let paths = self.infra(step, paths)?;
            let staged = self.git.staged_paths(commit, &paths);
            left = self.infra(step, staged)?;
        }
        let files = self
            .git
            .run(&["diff", "--name-only", "--no-renames", parent, commit]);
        let files: Vec<String> = self.infra(step, files)?.lines().map(String::from).collect();
        let mut receipt =
            json!({ "commit": commit, "parent": parent, "tree": tree, "files": files });
        if !left.is_empty() {
            receipt["indexLeft"] = json!(left);
            self.out.insert("indexLeft".into(), json!(format!("Staged entries of {} differ from the round's commit {commit} and were left as they are: they are somebody's staging (git diff --cached shows them).", left.join(", "))));
        }
        let r = self.record_done(step, n, receipt.clone());
        self.infra(step, r)?;
        self.head = commit.to_string();
        Ok(receipt)
    }
}

pub(super) fn plain_ok(p: &str) -> bool {
    !p.is_empty()
        && !p.contains("..")
        && !p.starts_with('/')
        && !p.contains('\\')
        && !p.contains(':')
}
