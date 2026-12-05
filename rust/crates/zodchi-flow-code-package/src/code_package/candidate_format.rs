use crate::code_package::*;
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::code_package) struct FormatExport<'a> {
    pub(in crate::code_package) check_step: &'a str,
    pub(in crate::code_package) round: u32,
    pub(in crate::code_package) attempt: u32,
    pub(in crate::code_package) input_tree: &'a str,
    pub(in crate::code_package) checkout: &'a Path,
}

pub(in crate::code_package) enum FormatDestination<'a> {
    Package,
    Draft {
        git: &'a Git,
        head: &'a str,
        claimed: &'a [String],
        executable: &'a [String],
    },
}

fn snapshot(root: &Path) -> Result<BTreeMap<String, Value>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Value>) -> Result<()> {
        for item in std::fs::read_dir(dir)? {
            let path = item?.path();
            let relative = path.strip_prefix(root).map_err(|_| {
                GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
            })?;
            let name = relative
                .to_str()
                .ok_or_else(|| {
                    GatewayError(
                        "project.formatter outcome unknown or evidence inconsistent".into(),
                    )
                })?
                .replace('\\', "/");
            let meta = std::fs::symlink_metadata(&path)?;
            if !args::preparation_ordinary_metadata(&meta) {
                let target = std::fs::read_link(&path)
                    .ok()
                    .map(|target| target.to_string_lossy().into_owned());
                out.insert(name, json!({ "type": "link", "target": target }));
            } else if meta.is_dir() {
                out.insert(name, json!({ "type": "directory" }));
                walk(root, &path, out)?;
            } else if meta.is_file() {
                let bytes = std::fs::read(&path)?;
                #[cfg(unix)]
                let executable = {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode() & 0o111 != 0
                };
                #[cfg(not(unix))]
                let executable = false;
                out.insert(name, json!({ "type": "file", "digest": sha256_hex(bytes), "executable": executable }));
            } else {
                out.insert(name, json!({ "type": "other" }));
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out)?;
    Ok(out)
}

fn changed_paths(git: &Git, from: &str, to: &str) -> Result<BTreeSet<String>> {
    let output = git.output(
        &[
            "diff-tree",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=none",
            from,
            to,
        ],
        &[],
        None,
    )?;
    if !output.status.success() || (!output.stdout.is_empty() && !output.stdout.ends_with(&[0])) {
        return fail("project.formatter outcome unknown or evidence inconsistent");
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let path = std::str::from_utf8(part).map_err(|_| {
                GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
            })?;
            if !patch::plain(path) {
                return fail("project.formatter outcome unknown or evidence inconsistent");
            }
            Ok(path.to_string())
        })
        .collect()
}

pub(in crate::code_package) fn capture_candidate_tree(
    target: &Git,
    scratch: &Path,
    source: &Git,
    input: &str,
    paths: &[String],
) -> Result<String> {
    let mut executable = Vec::new();
    for path in paths {
        match target.entry_at(input, path)? {
            Some((mode, kind, _)) if kind == "blob" && mode == "100755" => {
                executable.push(path.clone())
            }
            Some((mode, kind, _)) if kind == "blob" && mode == "100644" => {}
            _ => return fail("project.formatter outcome unknown or evidence inconsistent"),
        }
    }
    let captured = source.candidate_tree(input, paths, &executable, scratch)?;
    let changes = changed_paths(source, input, &captured)?;
    if changes.iter().any(|path| !paths.contains(path)) {
        return fail("project.formatter outcome unknown or evidence inconsistent");
    }
    std::fs::create_dir_all(scratch)?;
    let index = scratch.join(format!("format-index-{}", rand::random::<u64>()));
    let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
    let built = (|| -> Result<String> {
        target.run_env(&["read-tree", input], &env, None)?;
        let mut entries = Vec::new();
        for path in &changes {
            let (mode, kind, blob) = source.entry_at(&captured, path)?.ok_or_else(|| {
                GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
            })?;
            let input_entry = target.entry_at(input, path)?.ok_or_else(|| {
                GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
            })?;
            if kind != "blob" || mode != input_entry.0 {
                return fail("project.formatter outcome unknown or evidence inconsistent");
            }
            let output = source.output(&["cat-file", "blob", &blob], &[], None)?;
            if !output.status.success() {
                return fail("project.formatter outcome unknown or evidence inconsistent");
            }
            let imported =
                target.run_env(&["hash-object", "-w", "--stdin"], &[], Some(&output.stdout))?;
            if imported.trim() != blob {
                return fail("project.formatter outcome unknown or evidence inconsistent");
            }
            entries.extend_from_slice(format!("{mode} {blob}\t{path}\0").as_bytes());
        }
        if !entries.is_empty() {
            target.run_env(
                &["update-index", "-z", "--index-info"],
                &env,
                Some(&entries),
            )?;
        }
        Ok(target
            .run_env(&["write-tree"], &env, None)?
            .trim()
            .to_string())
    })();
    let _ = std::fs::remove_file(index);
    let output = built?;
    let actual = changed_paths(target, input, &output)?;
    if actual != changes {
        return fail("project.formatter outcome unknown or evidence inconsistent");
    }
    Ok(output)
}

pub(in crate::code_package) fn rebind_checkout(checkout: &Path, tree: &str) -> Result<()> {
    let git = Git::new(checkout);
    git.run(&["read-tree", tree])?;
    let env = [
        ("GIT_AUTHOR_NAME", "Zodchi".into()),
        ("GIT_AUTHOR_EMAIL", "zodchi@localhost".into()),
        ("GIT_COMMITTER_NAME", "Zodchi".into()),
        ("GIT_COMMITTER_EMAIL", "zodchi@localhost".into()),
    ];
    let commit = git.run_env(
        &["commit-tree", tree],
        &env,
        Some(b"Candidate check export\n"),
    )?;
    git.run(&["update-ref", "HEAD", commit.trim()])?;
    if git.rev("HEAD^{tree}")? != tree || git.run(&["write-tree"])?.trim() != tree {
        return fail("project.formatter outcome unknown or evidence inconsistent");
    }
    Ok(())
}

impl Run {
    pub(in crate::code_package) fn formatter_stop<T>(
        &mut self,
        step: &str,
        message: String,
    ) -> Step<T> {
        self.keep_claim = true;
        self.out
            .insert("stoppedAt".into(), json!("candidate formatter"));
        self.out.insert("formatterError".into(), json!(message));
        let attempt = self.attempt(step);
        let _ = self.journal.append(json!({ "kind": "stop", "step": step, "attempt": attempt, "stoppedAt": "candidate formatter", "what": message }));
        Err(Halt)
    }

    pub(in crate::code_package) fn saved_candidate_format(
        &self,
        check_step: &str,
        proposed_tree: &str,
    ) -> Result<Option<Value>> {
        let pin = self.verify_plan.candidate_formatter();
        let Some(pin) = pin else { return Ok(None) };
        let pin_digest =
            sha256_hex(json!({ "cmd": pin.cmd, "timeoutSec": pin.timeout_sec }).to_string());
        for row in self
            .journal
            .events()
            .iter()
            .rev()
            .filter(|row| row["kind"] == "candidate formatted")
        {
            if row["base"] != self.base
                || row["policyDigest"] != pin_digest
                || (row["inputTree"] != proposed_tree && row["outputTree"] != proposed_tree)
            {
                continue;
            }
            let source = row["step"].as_str().unwrap_or("");
            if source != check_step && !source.starts_with("draft checks after ") {
                continue;
            }
            let file = row["replacementFile"].as_str().ok_or_else(|| {
                GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
            })?;
            let attempt = row["attempt"].as_u64().ok_or_else(|| {
                GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
            })?;
            if file != format!("candidate-format/{}-{attempt}.json", gateway::slug(source)) {
                return fail("project.formatter outcome unknown or evidence inconsistent");
            }
            let bytes = self
                .journal
                .read_verified(file, &row["replacementDigest"])?;
            let _: Value = serde_json::from_str(&bytes).map_err(|_| {
                GatewayError("project.formatter outcome unknown or evidence inconsistent".into())
            })?;
            let child = format!("format candidate for {source}");
            let intent = self.journal.events().iter().find(|event| {
                event["kind"] == "candidate format intent"
                    && event["step"] == source
                    && event["attempt"] == row["attempt"]
                    && event["round"] == row["round"]
                    && event["base"] == row["base"]
                    && event["inputTree"] == row["inputTree"]
                    && event["policyDigest"] == row["policyDigest"]
            });
            let success = self.journal.events().iter().find(|event| {
                event["kind"] == "check ended"
                    && event["step"] == child
                    && event["attempt"] == row["attempt"]
                    && event["tree"] == row["inputTree"]
                    && event["seq"] == row["commandSeq"]
                    && event["result"]["exitCode"] == 0
                    && event["result"]["timedOut"] == false
                    && event["result"]["command"] == pin.cmd
                    && event["result"]["timeoutSec"] == pin.timeout_sec
            });
            let valid = intent.zip(success).is_some_and(|(intent, ended)| {
                let starts: Vec<_> = self
                    .journal
                    .events()
                    .iter()
                    .filter(|event| {
                        event["kind"] == "check started"
                            && event["step"] == child
                            && event["attempt"] == row["attempt"]
                    })
                    .collect();
                starts.len() == 1
                    && starts[0]["pid"].as_u64().is_some()
                    && starts[0]["pid"] == ended["pid"]
                    && starts[0]["tree"] == row["inputTree"]
                    && ended["result"]["checkId"] == "project.formatter"
                    && [intent, starts[0], ended, row]
                        .iter()
                        .all(|event| event["seq"].as_u64().is_some())
                    && intent["seq"].as_u64() < starts[0]["seq"].as_u64()
                    && starts[0]["seq"].as_u64() < ended["seq"].as_u64()
                    && ended["seq"].as_u64() < row["seq"].as_u64()
            });
            if !valid {
                return fail("project.formatter outcome unknown or evidence inconsistent");
            }
            return Ok(Some(row.clone()));
        }
        Ok(None)
    }

    pub(in crate::code_package) fn format_candidate_export(
        &mut self,
        input: FormatExport<'_>,
        execute: impl FnOnce(&mut Journal) -> Result<Value>,
        capture: impl FnOnce(&Git, &Path, &str, &[String]) -> Result<String>,
    ) -> Step<Value> {
        let step = input.check_step;
        let unknown = "project.formatter outcome unknown or evidence inconsistent";
        let formatter = self
            .verify_plan
            .candidate_formatter()
            .expect("active formatter")
            .clone();
        let pin_digest = sha256_hex(
            json!({ "cmd": formatter.cmd, "timeoutSec": formatter.timeout_sec }).to_string(),
        );
        if self.journal.events().iter().any(|row| {
            row["kind"] == "candidate format intent"
                && row["step"] == step
                && row["attempt"] == input.attempt
        }) {
            return self.formatter_stop(step, unknown.into());
        }
        let before = match snapshot(input.checkout) {
            Ok(snapshot) => snapshot,
            Err(_) => return self.formatter_stop(step, unknown.into()),
        };
        let allowed = changed_paths(&self.git, &self.base, input.input_tree);
        let allowed = match allowed {
            Ok(allowed) => allowed,
            Err(_) => return self.formatter_stop(step, unknown.into()),
        };
        let intent = self.journal.append(json!({ "kind": "candidate format intent", "step": step, "round": input.round, "attempt": input.attempt, "base": self.base, "inputTree": input.input_tree, "policyDigest": pin_digest }));
        self.infra(step, intent)?;
        let result = match execute(&mut self.journal) {
            Ok(result) => result,
            Err(_) => return self.formatter_stop(step, unknown.into()),
        };
        if result["timedOut"] == true {
            return self.formatter_stop(step, "project.formatter timed out".into());
        }
        if let Some(code) = result["exitCode"].as_i64().filter(|code| *code != 0) {
            return self.formatter_stop(step, format!("project.formatter exited {code}"));
        }
        if result["exitCode"] != 0 {
            return self.formatter_stop(step, unknown.into());
        }
        let after = match snapshot(input.checkout) {
            Ok(snapshot) => snapshot,
            Err(_) => return self.formatter_stop(step, unknown.into()),
        };
        let changed: BTreeSet<String> = before
            .keys()
            .chain(after.keys())
            .filter(|path| before.get(*path) != after.get(*path))
            .cloned()
            .collect();
        let frozen = match launch::tests_first_lifecycle::manifest(&self.journal) {
            Ok(frozen) => frozen,
            Err(_) => return self.formatter_stop(step, unknown.into()),
        };
        let Some(run) = self.journal.read_value("run.json") else {
            return self.formatter_stop(step, unknown.into());
        };
        let protected_args = match args::parse(&run["inputs"]["args"]) {
            Ok(args) => args,
            Err(_) => return self.formatter_stop(step, unknown.into()),
        };
        let mut forbidden = Vec::new();
        let mut replacements = Vec::new();
        for path in changed {
            let host_valid = if let Some(pin) = &frozen {
                if worktree::inline_hosts(pin)
                    .iter()
                    .any(|host| host["path"] == path)
                {
                    let baseline = self.git.show(&self.seed, &path);
                    match (
                        baseline,
                        std::fs::read_to_string(input.checkout.join(&path)),
                    ) {
                        (Ok(Some(baseline)), Ok(source)) => std::str::from_utf8(&baseline)
                            .is_ok_and(|baseline| {
                                worktree::host_valid(pin, &path, &source, baseline)
                            }),
                        _ => false,
                    }
                } else {
                    !worktree::inline_hosts(pin).iter().any(|host| {
                        host["path"]
                            .as_str()
                            .is_some_and(|host| worktree::overlaps(host, &path))
                    })
                }
            } else {
                true
            };
            let valid = allowed.contains(&path)
                && before.get(&path).is_some_and(|v| v["type"] == "file")
                && after.get(&path).is_some_and(|v| v["type"] == "file")
                && before[&path]["executable"] == after[&path]["executable"]
                && patch::no_links(input.checkout, &path)
                && !is_protected(&protected_args, &path)
                && host_valid
                && !frozen.as_ref().is_some_and(|pin| {
                    worktree::frozen_paths(pin)
                        .iter()
                        .any(|frozen| worktree::overlaps(frozen, &path))
                });
            if valid {
                replacements.push(path);
            } else {
                forbidden.push(path);
            }
        }
        if !forbidden.is_empty() {
            return self.formatter_stop(
                step,
                format!(
                    "project.formatter changed forbidden paths: {}",
                    forbidden.join(", ")
                ),
            );
        }
        let source = Git::new(input.checkout);
        let output = match capture(&source, input.checkout, input.input_tree, &replacements) {
            Ok(output) => output,
            Err(_) => return self.formatter_stop(step, unknown.into()),
        };
        let guard = self.guard_tests_first_candidate_impl(&self.git, &output);
        if guard.is_err() {
            return self.formatter_stop(step, unknown.into());
        }
        let mut images = BTreeMap::new();
        for path in &replacements {
            match std::fs::read(input.checkout.join(path)) {
                Ok(bytes) => {
                    images.insert(path.clone(), bytes);
                }
                Err(_) => return self.formatter_stop(step, unknown.into()),
            }
        }
        let file = format!(
            "candidate-format/{}-{}.json",
            gateway::slug(step),
            input.attempt
        );
        let payload = json!({ "images": images });
        let written = self.journal.write_value(&file, &payload);
        self.infra(step, written)?;
        let stored = std::fs::read(self.journal.file(&file));
        let digest = sha256_hex(self.infra(step, stored.map_err(GatewayError::from))?);
        let child = format!("format candidate for {step}");
        let command_seq = self
            .journal
            .events()
            .iter()
            .rev()
            .find(|row| {
                row["kind"] == "check ended"
                    && row["step"] == child
                    && row["attempt"] == input.attempt
            })
            .map(|row| row["seq"].clone())
            .unwrap_or(Value::Null);
        if command_seq.is_null() {
            return self.formatter_stop(step, unknown.into());
        }
        let row = json!({ "kind": "candidate formatted", "step": step, "round": input.round, "attempt": input.attempt, "base": self.base, "inputTree": input.input_tree, "outputTree": output, "policyDigest": pin_digest, "replacementFile": file, "replacementDigest": digest, "commandSeq": command_seq });
        let appended = self.journal.append(row.clone());
        self.infra(step, appended)?;
        cut(&format!("candidate formatted {step}"));
        Ok(row)
    }

    pub(in crate::code_package) fn sync_candidate_format(
        &mut self,
        check_step: &str,
        round: u32,
        checked_tree: &str,
        destination: FormatDestination<'_>,
    ) -> Step<()> {
        let error = "project.formatter could not synchronize the writer workspace";
        let saved = self.saved_candidate_format(check_step, checked_tree);
        let Some(receipt) = self.infra(check_step, saved)? else {
            return Ok(());
        };
        let input = receipt["inputTree"].as_str().unwrap_or("");
        let output = receipt["outputTree"].as_str().unwrap_or("");
        if output != checked_tree {
            return self.formatter_stop(check_step, error.into());
        }
        let (root, head, claimed, executable, ordinary) = match destination {
            FormatDestination::Package => (
                self.git.root.clone(),
                self.head.clone(),
                self.claimed.clone(),
                self.exec.clone(),
                true,
            ),
            FormatDestination::Draft {
                git,
                head,
                claimed,
                executable,
            } => (
                git.root.clone(),
                head.to_string(),
                claimed.to_vec(),
                executable.to_vec(),
                false,
            ),
        };
        let git = Git::new(&root);
        let step = format!("apply candidate format for {check_step}");
        let binding = json!({ "root": root, "head": head, "claimed": claimed, "executable": executable, "inputTree": input, "outputTree": output, "receiptSeq": receipt["seq"] });
        if let Some(done) = self.done(&step) {
            if done["tree"] != output || done["workspace"] != json!(root) {
                return self.formatter_stop(&step, error.into());
            }
            return Ok(());
        }
        if ordinary {
            self.owns(&step)?;
        }
        let attempt = self.attempt(&step);
        let intent = self.journal.last("intent", &step, attempt).cloned();
        let plan = if let Some(intent) = intent {
            if intent["binding"] != binding || intent["effect"] != "apply patch" {
                return self.formatter_stop(&step, error.into());
            }
            let file = format!("plans/{}.json", gateway::slug(&step));
            let saved = self.journal.read_value(&file).filter(|value| {
                intent["plan"] == file && intent["digest"] == sha256_hex(value.to_string())
            });
            let loaded = match saved {
                Some(value) => patch::Plan::from_object_json(&git, &value),
                None => Ok(None),
            };
            let plan = self.infra(&step, loaded)?;
            let Some(plan) = plan else {
                return self.formatter_stop(&step, error.into());
            };
            if intent["paths"] != json!(plan.after.keys().collect::<Vec<_>>()) {
                return self.formatter_stop(&step, error.into());
            }
            plan
        } else {
            let current =
                git.candidate_tree(&head, &claimed, &executable, &self.journal.file("tmp"));
            let current = match current {
                Ok(tree) => tree,
                Err(_) => return self.formatter_stop(&step, error.into()),
            };
            if current == output && input != output {
                let recorded =
                    self.record_done(&step, round, json!({ "tree": output, "workspace": root }));
                return self.infra(&step, recorded);
            }
            if current != input {
                return self.formatter_stop(&step, error.into());
            }
            let file = receipt["replacementFile"].as_str().unwrap_or("");
            let saved = self
                .journal
                .read_verified(file, &receipt["replacementDigest"]);
            let saved = self.infra(&step, saved)?;
            let payload: Value = match serde_json::from_str(&saved) {
                Ok(value) => value,
                Err(_) => return self.formatter_stop(&step, error.into()),
            };
            let Some(images) = payload["images"].as_object() else {
                return self.formatter_stop(&step, error.into());
            };
            if images.is_empty() {
                if input != output {
                    return self.formatter_stop(&step, error.into());
                }
                let recorded =
                    self.record_done(&step, round, json!({ "tree": output, "workspace": root }));
                return self.infra(&step, recorded);
            }
            let mut changes = Vec::new();
            for (path, image) in images {
                if patch::claimed_as(&claimed, path).is_none() || !patch::no_links(&root, path) {
                    return self.formatter_stop(&step, error.into());
                }
                let bytes: Vec<u8> = match serde_json::from_value(image.clone()) {
                    Ok(bytes) => bytes,
                    Err(_) => return self.formatter_stop(&step, error.into()),
                };
                let before = match std::fs::read(root.join(path)) {
                    Ok(bytes) => bytes,
                    Err(_) => return self.formatter_stop(&step, error.into()),
                };
                let hash = git.blob_of(&before);
                let hash = self.infra(&step, hash)?;
                changes.push(patch::Change {
                    op: "modify".into(),
                    path: path.clone(),
                    from: None,
                    base_blob: Some(hash),
                    content: Some(bytes),
                    edits: None,
                });
            }
            let patch = Patch {
                status: "done".into(),
                summary: String::new(),
                changes,
                unverified: vec![],
                questions: vec![],
            };
            let planned =
                Git::with_preview(|| patch::plan(&git, &self.args, &head, &patch, &claimed));
            let planned = self.infra(&step, planned)?;
            let Ok(plan) = planned else {
                return self.formatter_stop(&step, error.into());
            };
            let file = format!("plans/{}.json", gateway::slug(&step));
            let reference = format!("refs/zodchi/plans/{}/{}", self.id, gateway::slug(&step));
            let saved = plan.to_object_json(&git, &reference);
            let saved = self.infra(&step, saved)?;
            let written = self.journal.write_value(&file, &saved);
            self.infra(&step, written)?;
            let digest = sha256_hex(saved.to_string());
            let before_snapshot = writer_agent::continuation_snapshot(&root, &claimed);
            let before_snapshot = self.infra(&step, before_snapshot)?;
            let recorded = self.record_intent(&step, round, "apply patch", &digest, json!({ "plan": file, "paths": plan.after.keys().collect::<Vec<_>>(), "binding": binding, "beforeSnapshot": before_snapshot }));
            self.infra(&step, recorded)?;
            plan
        };
        let current = git.candidate_tree(&head, &claimed, &executable, &self.journal.file("tmp"));
        let current = match current {
            Ok(tree) => tree,
            Err(_) => return self.formatter_stop(&step, error.into()),
        };
        let changed = changed_paths(&git, input, &current);
        let changed = match changed {
            Ok(changed) => changed,
            Err(_) => return self.formatter_stop(&step, error.into()),
        };
        if changed.iter().any(|path| !plan.after.contains_key(path)) {
            return self.formatter_stop(&step, error.into());
        }
        let state = patch::reconcile(&git, &plan);
        match self.infra(&step, state)? {
            "applied" => {}
            "partial" => {
                let applied = patch::apply(&root, &plan);
                self.infra(&step, applied)?;
                cut(&step);
            }
            _ => return self.formatter_stop(&step, error.into()),
        }
        let actual = git.candidate_tree(&head, &claimed, &executable, &self.journal.file("tmp"));
        if !actual.is_ok_and(|tree| tree == output) {
            return self.formatter_stop(&step, error.into());
        }
        let recorded = self.record_done(&step, round, json!({ "tree": output, "workspace": root }));
        self.infra(&step, recorded)
    }

    pub(in crate::code_package) fn add_candidate_format_evidence(
        &self,
        checked_tree: &str,
        report: &mut Value,
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<()> {
        let Some(row) =
            self.journal.events().iter().rev().find(|row| {
                row["kind"] == "candidate formatted" && row["outputTree"] == checked_tree
            })
        else {
            return Ok(());
        };
        let Some(step) = row["step"].as_str() else {
            return fail("project.formatter outcome unknown or evidence inconsistent");
        };
        if self.saved_candidate_format(step, checked_tree)?.is_none() {
            return Ok(());
        }
        let Some(formatter) = self.verify_plan.candidate_formatter() else {
            return Ok(());
        };
        let command = scrubber.text(&formatter.cmd, places);
        let mut chars = command.chars();
        let mut description: String = chars.by_ref().take(512).collect();
        if chars.next().is_some() {
            description.push_str("...");
        }
        report["candidateFormatting"] = json!(format!("Candidate formatted by the program (project.formatter): {description}. Do not report layout alone."));
        Ok(())
    }

    pub(in crate::code_package) fn formatter_snapshot_matches(
        &self,
        prior: &Value,
        root: &Path,
        current: &Value,
        ready: &Value,
    ) -> bool {
        let Some(draft) = self.journal.events().iter().rev().find(|row| {
            row["kind"] == "writer draft"
                && row["turn"] == prior["step"]
                && row["turnAttempt"] == prior["attempt"]
                && row["resultSeq"] == prior["seq"]
        }) else {
            return false;
        };
        let Some(draft_step) = draft["step"].as_str() else {
            return false;
        };
        let apply_step = format!("apply candidate format for {draft_step}");
        let Some(intent) = self.journal.events().iter().rev().find(|row| {
            row["kind"] == "intent" && row["effect"] == "apply patch" && row["step"] == apply_step
        }) else {
            return false;
        };
        if intent["binding"]["root"].as_str() != root.to_str() || intent["beforeSnapshot"] != *ready
        {
            return false;
        }
        let Some(output) = intent["binding"]["outputTree"].as_str() else {
            return false;
        };
        let Ok(Some(receipt)) = self.saved_candidate_format(draft_step, output) else {
            return false;
        };
        if intent["binding"]["receiptSeq"] != receipt["seq"]
            || intent["binding"]["inputTree"] != receipt["inputTree"]
        {
            return false;
        }
        let file = format!("plans/{}.json", gateway::slug(&apply_step));
        let Some(plan) = self
            .journal
            .read_value(&file)
            .filter(|value| {
                intent["plan"] == file && intent["digest"] == sha256_hex(value.to_string())
            })
            .and_then(|value| {
                patch::Plan::from_object_json(&Git::new(root), &value)
                    .ok()
                    .flatten()
            })
        else {
            return false;
        };
        let Some(after) = current.as_object() else {
            return false;
        };
        let Some(before) = ready.as_object() else {
            return false;
        };
        for path in writer_agent::continuation_snapshot_changes(before, after) {
            let Some(Some(image)) = plan.writes.get(&path) else {
                return false;
            };
            if after.get(&path).and_then(Value::as_str) != Some(sha256_hex(image).as_str()) {
                return false;
            }
        }
        true
    }
}
