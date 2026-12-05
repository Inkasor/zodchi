use super::review_repair_writer::{rr_writer_approved, RrWriterBinding};
use super::*;

pub(super) struct ScopeInput<'a> {
    pub path: &'a str,
    pub kind: &'a str,
    pub same_area: bool,
    pub protected: bool,
    pub lines: usize,
}

pub(super) fn eligible(input: &ScopeInput<'_>) -> std::result::Result<(), &'static str> {
    if !patch::plain(input.path) {
        return Err("invalid repository-relative path");
    }
    if input.protected {
        return Err("protected test or check file");
    }
    if !matches!(
        input.kind,
        "module-declaration" | "test-registration" | "sibling-test" | "cargo-lock" | "caller"
    ) {
        return Err("kind is not eligible for automatic approval");
    }
    if !input.same_area && input.path != "rust/Cargo.lock" {
        return Err("outside the same Cargo crate or parent directory");
    }
    if input.lines > 1000 {
        return Err("the 1000-line limit was exceeded");
    }
    Ok(())
}

fn crate_dir(root: &Path, path: &str) -> Option<PathBuf> {
    let mut dir = root.join(path).parent()?.to_path_buf();
    while dir.starts_with(root) {
        if std::fs::read_to_string(dir.join("Cargo.toml"))
            .is_ok_and(|text| text.lines().any(|line| line.trim() == "[package]"))
        {
            return Some(dir);
        }
        if dir == root || !dir.pop() {
            break;
        }
    }
    None
}

pub(super) fn same_area(root: &Path, scope: &[String], path: &str) -> bool {
    let target = crate_dir(root, path);
    scope
        .iter()
        .any(|existing| match (&target, crate_dir(root, existing)) {
            (Some(a), Some(b)) => *a == b,
            (None, None) => Path::new(path).parent() == Path::new(existing).parent(),
            _ => false,
        })
}

pub(super) fn changed_lines(root: &Path, seed: &str) -> Result<usize> {
    let git = Git::new(root);
    let diff = git.run(&["diff", "--numstat", "--no-renames", seed, "--"])?;
    let mut total = 0usize;
    for row in diff.lines() {
        let mut fields = row.split('\t');
        let added = fields.next().unwrap_or("").parse::<usize>().unwrap_or(1001);
        let removed = fields.next().unwrap_or("").parse::<usize>().unwrap_or(1001);
        total = total.saturating_add(added).saturating_add(removed);
    }
    let untracked = git.run(&["ls-files", "--others", "--exclude-standard"])?;
    for path in untracked.lines().filter(|p| !p.starts_with(".agent-tmp/")) {
        let bytes = std::fs::read(root.join(path))?;
        total = total.saturating_add(
            bytes.iter().filter(|&&b| b == b'\n').count()
                + usize::from(!bytes.is_empty() && !bytes.ends_with(b"\n")),
        );
    }
    Ok(total)
}

impl Run {
    pub(super) fn auto_scope_validate(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        root: &Path,
    ) -> Step<()> {
        let approvals: Vec<Value> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "scope auto-approved")
            .cloned()
            .collect();
        if approvals.is_empty() {
            return Ok(());
        }
        let lines = self.infra(turn, changed_lines(root, &self.seed))?;
        let owner_paths: Vec<String> = journal::scope_approvals(self.journal.events())
            .filter(|event| event["kind"] != "scope auto-approved")
            .flat_map(|event| strings(&event["files"]))
            .collect();
        if lines > 1000
            && approvals.iter().any(|event| {
                event["path"]
                    .as_str()
                    .is_some_and(|path| !self.scope_allows(&owner_paths, path))
            })
        {
            let paths: Vec<String> = approvals
                .iter()
                .filter_map(|event| event["path"].as_str().map(str::to_owned))
                .collect();
            self.out.insert(
                "scopeReason".into(),
                json!("the 1000-line limit was exceeded"),
            );
            return self.scope_decision(step, turn, round, &paths);
        }
        Ok(())
    }

    pub(super) fn auto_scope_requests(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        root: &Path,
        requests: &[Value],
    ) -> Step<()> {
        for request in requests {
            let path = request["path"].as_str().unwrap_or("");
            let kind = request["kind"].as_str().unwrap_or("");
            let reason = request["reason"].as_str().unwrap_or("").trim();
            let protected = is_protected(&self.args, path);
            if !protected
                && self.journal.events().iter().any(|event| {
                    event["kind"] == "scope auto-approved"
                        && event["step"] == step
                        && event["path"] == path
                })
            {
                continue;
            }
            let owner_paths: Vec<String> = journal::scope_approvals(self.journal.events())
                .filter(|event| !protected || event["kind"] != "scope auto-approved")
                .filter(|event| journal::scope_round(event) == u64::from(round.max(1)))
                .flat_map(|event| strings(&event["files"]))
                .collect();
            let owner_approved = self.scope_allows(&owner_paths, path);
            let lines = self.infra(turn, changed_lines(root, &self.seed))?;
            let rule = eligible(&ScopeInput {
                path,
                kind,
                same_area: same_area(&self.git.root, &self.claimed, path),
                protected,
                lines,
            });
            if !owner_approved
                && (rule.is_err()
                    || reason.is_empty()
                    || reason.contains('\n')
                    || reason.contains('\r'))
            {
                self.out.insert(
                    "scopeReason".into(),
                    json!(rule.err().unwrap_or("a one-line reason is required")),
                );
                return self.scope_decision(step, turn, round, &[path.to_string()]);
            }
            let keys = claim_keys(&[path.to_string()]);
            let extended = claims::extend(&self.claims_dir, &self.args.label, &self.id, &keys);
            let conflicts = self.infra(turn, extended)?;
            if !conflicts.is_empty() {
                self.out.insert(
                    "scopeReason".into(),
                    json!(format!("claimed by {}", conflicts.join(", "))),
                );
                return self.scope_decision(step, turn, round, &[path.to_string()]);
            }
            if !owner_approved {
                let event = self.journal.append(json!({"kind":"scope auto-approved", "step":step, "round":round, "path":path, "files":[path], "kindOfChange":kind, "reason":reason, "actor":"program"}));
                self.infra(turn, event)?;
            }
            if patch::claimed_as(&self.claimed, path).is_none() {
                self.claimed.push(path.to_string());
            }
        }
        Ok(())
    }
}

pub(super) fn initial_write_claim_refusal(
    args: &Args,
    preparation: Option<&Value>,
) -> Option<String> {
    if let Some(preparation) = preparation {
        let frozen = worktree::frozen_paths(&preparation["testsFirst"]);
        for path in &args.files {
            if frozen.iter().any(|item| worktree::overlaps(path, item)) {
                return Some(format!(
                    "tests-first: frozen path cannot be claimed for writing: {path}"
                ));
            }
        }
    }
    for path in &args.files {
        if args::is_protected(args, path)
            && !args.allow_check_changes.contains(&path.to_lowercase())
        {
            return Some(format!(
                "Protected write claim requires args.allowCheckChanges: {path}."
            ));
        }
    }
    None
}

pub(super) fn pin_inherited_protected_context(
    history: &mut Value,
    evidence: package_source::RetainedProtectedEdits,
    scrubber: &Scrubber,
    places: &[(String, &str)],
) {
    let mut omitted = evidence.omitted;
    let mut edits = Vec::new();
    for edit in evidence.edits {
        if !review_request::safe_context(
            &edit.path,
            edit.after.as_deref().unwrap_or(""),
            scrubber,
            places,
        ) {
            omitted += 1;
            continue;
        }
        edits.push(json!({ "path": edit.path, "mode": edit.mode, "after": edit.after }));
    }
    let note = "Retained source-run postimages are historical evidence, not write permission.";
    loop {
        let value = json!({ "note": note, "edits": edits, "omitted": omitted });
        if value.to_string().len() <= 16 * 1024 || edits.is_empty() {
            history["ownerApprovedProtectedEdits"] = value;
            break;
        }
        edits.pop();
        omitted += 1;
    }
}

impl Run {
    pub(super) fn handle_writer_scope_result(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        root: &Path,
        data: &Value,
        repair: Option<&RrWriterBinding<'_>>,
    ) -> Step<bool> {
        let requests = data["scopeRequest"].as_array().cloned().unwrap_or_default();
        if requests.is_empty() {
            return Ok(false);
        }
        if let Some(binding) = repair {
            let paths: Vec<String> = requests
                .iter()
                .filter_map(|request| request["path"].as_str().map(str::to_owned))
                .collect();
            let approved = rr_writer_approved(&self.journal, binding);
            let approved = self.rr_writer_evidence(turn, approved)?;
            let mut allowed: Vec<String> = binding.claimed.keys().cloned().collect();
            allowed.extend(approved);
            let missing: Vec<String> = paths
                .into_iter()
                .filter(|path| !self.scope_allows(&allowed, path))
                .collect();
            if !missing.is_empty() {
                return self.rr_writer_scope_wait(binding, turn, &missing);
            }
            return Ok(true);
        }
        self.auto_scope_requests(step, turn, round, root, &requests)?;
        Ok(true)
    }
}

/// A scope request made only of protected check files is a protected change: the owner allows
/// or drops it, rather than extending the claim.
pub(super) fn only_protected(args: &Args, paths: &[String]) -> bool {
    !paths.is_empty()
        && paths.iter().all(|path| {
            args::is_protected(args, path)
                && !args.allow_check_changes.contains(&path.to_lowercase())
        })
}

impl Run {
    /// Paths of protected edits the owner dropped at this apply step and round.
    pub(super) fn dropped_paths(&self, step: &str, round: u32) -> Vec<String> {
        self.journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "protected dropped"
                    && event["step"] == step
                    && event["round"] == round
            })
            .flat_map(|event| strings(&event["paths"]))
            .collect()
    }
}

impl Run {
    /// Paths an agent writer's workspace may show beyond the claim: approved paths, and edits
    /// the owner dropped, which the apply step removes from the patch instead of asking again.
    pub(super) fn agent_scope_approval(&self, apply_step: &str, round: u32) -> Vec<String> {
        let mut paths = self.approved_paths(round);
        paths.extend(self.dropped_paths(apply_step, round));
        paths
    }
}
