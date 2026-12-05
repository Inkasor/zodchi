use super::*;

impl Run {
    pub(super) fn draft_check_feedback(
        &mut self,
        writer_step: &str,
        next_turn: &str,
        prior: &Value,
        progress: &Value,
        root: &Path,
        scope: &[String],
    ) -> Step<Option<String>> {
        let eligible_step = writer_step == "write"
            || writer_step.starts_with("fix ")
            || (writer_step.starts_with("privacy ") && writer_step.contains(" fix "))
            || writer_step.starts_with("close ");
        if !eligible_step
            || !self.verify_plan.writer_blocks_rust_build()
            || (self.verify_plan.checks.is_empty()
                && self.verify_plan.verify.is_empty()
                && self.levels.is_none())
            || progress["kind"] != "writer progress"
            || progress["changed"] != true
            || !preceding_more(self.journal.events(), writer_step, prior)
        {
            return Ok(None);
        }
        let turn = prior["step"].as_str().unwrap_or("");
        let attempt = prior["attempt"].as_u64().unwrap_or(0);
        let round = prior["round"].as_u64().unwrap_or(0) as u32;
        let step = format!("draft checks after {turn} attempt {attempt}");
        let pin = self
            .journal
            .events()
            .iter()
            .find(|event| event["kind"] == "writer draft" && event["step"] == step)
            .cloned();
        let tree = if let Some(pin) = pin {
            if pin["writerStep"] != writer_step
                || pin["round"] != prior["round"]
                || pin["turn"] != turn
                || pin["turnAttempt"] != prior["attempt"]
                || pin["resultSeq"] != prior["seq"]
                || pin["progressSeq"] != progress["seq"]
                || pin["tree"].as_str().is_none()
            {
                return self.infra(
                    next_turn,
                    fail("The saved draft check does not match the preceding writer turn."),
                );
            }
            pin["tree"].as_str().unwrap_or("").to_string()
        } else {
            if self
                .journal
                .events()
                .iter()
                .any(|event| event["kind"] == "intent" && event["step"] == next_turn)
                || self
                    .args
                    .budget()
                    .is_some_and(|budget| budget.exhausted(&self.journal))
            {
                return Ok(None);
            }
            let stored = store_draft_tree(&self.git, root, scope);
            let tree = self.infra(next_turn, stored)?;
            let recorded = self.journal.append(json!({
                "kind": "writer draft", "step": step, "writerStep": writer_step,
                "round": round, "turn": turn, "turnAttempt": attempt,
                "resultSeq": prior["seq"], "progressSeq": progress["seq"], "tree": tree,
            }));
            self.infra(next_turn, recorded)?;
            tree
        };
        let result = self.run_draft_checks(&step, round, &tree)?;
        if let Some(checked_tree) = result["tree"].as_str() {
            let writer = Git::new(root);
            let head = writer.rev("HEAD^{tree}");
            let head = self.infra(next_turn, head)?;
            let mut executable = Vec::new();
            for path in scope {
                let entry = self.git.entry_at(&tree, path);
                if self
                    .infra(next_turn, entry)?
                    .is_some_and(|(mode, kind, _)| mode == "100755" && kind == "blob")
                {
                    executable.push(path.clone());
                }
            }
            self.sync_candidate_format(
                &step,
                round,
                checked_tree,
                super::super::review_repair_checks::candidate_format::FormatDestination::Draft {
                    git: &writer,
                    head: &head,
                    claimed: scope,
                    executable: &executable,
                },
            )?;
        }
        cut(&format!("writer draft checked after {step}"));
        let text = self.draft_check_text(&step, &result);
        self.infra(next_turn, text).map(Some)
    }
}

fn preceding_more(events: &[Value], writer_step: &str, prior: &Value) -> bool {
    let Some(bound) = prior["seq"].as_u64() else {
        return false;
    };
    let start = events.iter().rev().find(|event| {
        event["kind"] == "writer turn started"
            && event["writerStep"] == writer_step
            && event["round"] == prior["round"]
            && event["step"] == prior["step"]
            && event["attempt"] == prior["attempt"]
            && event["seq"].as_u64().is_some_and(|seq| seq < bound)
    });
    let Some(start) = start else { return false };
    let start_seq = start["seq"].as_u64().unwrap_or(0);
    for previous in events.iter().rev().filter(|event| {
        event["kind"] == "writer turn started"
            && event["writerStep"] == writer_step
            && event["round"] == prior["round"]
            && event["seq"].as_u64().is_some_and(|seq| seq < start_seq)
    }) {
        let answer = events.iter().rev().find(|event| {
            event["kind"] == "done"
                && event["step"] == previous["step"]
                && event["round"] == previous["round"]
                && event["attempt"] == previous["attempt"]
                && event["seq"].as_u64().is_some_and(|seq| seq < start_seq)
        });
        let Some(answer) = answer else { continue };
        let more = {
            answer["result"]["status"] == "more"
                && answer["result"]["questions"]
                    .as_array()
                    .is_some_and(Vec::is_empty)
        };
        if !more {
            return false;
        }
        if previous["step"] != prior["step"] {
            return true;
        }
    }
    false
}

fn store_draft_tree(git: &Git, root: &Path, scope: &[String]) -> Result<String> {
    let dir = checks::temp_dir("draft", "tree")?;
    let result = (|| -> Result<String> {
        let writer = Git::new(root);
        let format = writer.run(&["rev-parse", "--show-object-format"])?;
        let objects = writer.run(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "objects",
        ])?;
        let objects = objects.trim();
        if objects.contains(['\n', '\r']) || !Path::new(objects).is_absolute() {
            return fail("The writer object directory is ambiguous.");
        }
        let scratch = Git::new(&dir);
        let object_format = format!("--object-format={}", format.trim());
        scratch.run(&["init", "--bare", "--quiet", "--template=", &object_format])?;
        std::fs::write(
            dir.join("objects").join("info").join("alternates"),
            format!("{objects}\n"),
        )?;
        let git_dir = format!("--git-dir={}", dir.display());
        let work_tree = format!("--work-tree={}", root.display());
        let seed = writer.run(&["rev-parse", "HEAD^{tree}"])?;
        scratch.run(&[&git_dir, &work_tree, "read-tree", seed.trim()])?;
        scratch.run(&[&git_dir, &work_tree, "add", "-u", "--", "."])?;
        let untracked = writer.run(&["ls-files", "--others", "--exclude-standard", "-z"])?;
        for path in untracked.split('\0').filter(|path| !path.is_empty()) {
            scratch.run(&[
                "--literal-pathspecs",
                &git_dir,
                &work_tree,
                "add",
                "-f",
                "--",
                path,
            ])?;
        }
        let staged = writer.run(&[
            "diff",
            "--cached",
            "--name-only",
            "--diff-filter=A",
            "--no-renames",
            "-z",
        ])?;
        for path in staged.split('\0').filter(|path| !path.is_empty()) {
            if root.join(path).exists() {
                scratch.run(&[
                    "--literal-pathspecs",
                    &git_dir,
                    &work_tree,
                    "add",
                    "-f",
                    "--",
                    path,
                ])?;
            }
        }
        let tree = scratch.run(&[&git_dir, &work_tree, "write-tree"])?;
        let tree = tree.trim();
        let changed = scratch.run(&[
            &git_dir,
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            "--no-renames",
            seed.trim(),
            tree,
        ])?;
        if changed
            .split('\0')
            .filter(|path| !path.is_empty())
            .any(|path| patch::claimed_as(scope, path).is_none())
        {
            return fail("The draft tree changes paths outside the accepted scope.");
        }
        scratch.run(&[&git_dir, "update-ref", "refs/zodchi/draft-tree", tree])?;
        let source = dir.to_string_lossy();
        git.run(&[
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            &source,
            "refs/zodchi/draft-tree",
        ])?;
        let kind = git.run(&["cat-file", "-t", tree])?;
        if kind.trim() != "tree" {
            return fail("The imported draft object is not a tree.");
        }
        Ok(tree.to_string())
    })();
    checks::remove(&dir);
    result
}
