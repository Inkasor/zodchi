use super::*;

pub(super) fn input_lines_with_bytes<'a>(
    scrubber: &'a Scrubber,
    text: &'a str,
    bytes: &'a [u8],
) -> impl Iterator<Item = (usize, &'a [u8], Withholding)> + 'a {
    // Screen decoded text, but hash the exact bytes of the line, excluding LF or CRLF.
    let mut lines = bytes.split_inclusive(|&b| b == b'\n').enumerate();
    scrubber
        .input_withholdings(text)
        .map(move |(number, reason)| {
            let (_, original) = lines
                .find(|(index, _)| *index + 1 == number)
                .expect("decoded text preserves line boundaries");
            let content = original
                .strip_suffix(b"\r\n")
                .or_else(|| original.strip_suffix(b"\n"))
                .unwrap_or(original);
            (number, content, reason)
        })
}

pub(super) fn withheld_input_lines(
    scrubber: &Scrubber,
    bytes: &[u8],
    allowed: &HashSet<String>,
) -> Vec<(usize, Withholding)> {
    input_lines_with_bytes(scrubber, &String::from_utf8_lossy(bytes), bytes)
        .filter_map(|(line, content, reason)| {
            let exempt = reason.allows_input_exception()
                && !allowed.is_empty()
                && allowed.contains(&sha256_hex(content));
            (!exempt).then_some((line, reason))
        })
        .collect()
}

pub(super) fn input_locations<'a>(
    name: &'a str,
    suffix: &'a str,
    lines: Vec<(usize, Withholding)>,
) -> impl Iterator<Item = String> + 'a {
    lines
        .into_iter()
        .map(move |(line, reason)| format!("{name}:{line}{suffix} ({})", reason.reason()))
}

pub(super) fn privacy_line_digest(run: &str, candidate: &str, bytes: &[u8]) -> String {
    sha256_hex(
        json!([
            "code-package privacy line v1",
            run,
            candidate,
            sha256_hex(bytes)
        ])
        .to_string(),
    )
}

// Keep the displayed reason in one place so a future rule identifier can replace it.
pub(super) fn privacy_line_description(line: &Value) -> String {
    format!(
        "{}:{} ({}) digest {}",
        line["file"].as_str().unwrap_or(""),
        line["line"].as_u64().unwrap_or(0),
        line["reason"].as_str().unwrap_or(""),
        line["digest"].as_str().unwrap_or("")
    )
}

pub(super) fn privacy_placeholder(run: &str, file: &str, line: usize, bytes: &[u8]) -> String {
    let key = sha256_hex(json!([run, file, line, sha256_hex(bytes)]).to_string());
    format!("[withheld line {line} {key}]")
}

pub(super) fn privacy_preview(
    run: &str,
    file: &str,
    bytes: &[u8],
    withheld: &[(usize, Withholding)],
) -> Result<Vec<u8>> {
    let mut preview = Vec::new();
    for (index, original) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
        let number = index + 1;
        if withheld.iter().any(|(line, _)| *line == number) {
            let content = original
                .strip_suffix(b"\r\n")
                .or_else(|| original.strip_suffix(b"\n"))
                .unwrap_or(original);
            let marker = privacy_placeholder(run, file, number, content);
            if bytes
                .windows(marker.len())
                .any(|window| window == marker.as_bytes())
            {
                return fail("A privacy preview marker collides with file content.");
            }
            preview.extend_from_slice(marker.as_bytes());
            preview.extend_from_slice(&original[content.len()..]);
        } else {
            preview.extend_from_slice(original);
        }
    }
    Ok(preview)
}

pub(crate) fn pin_input_allowances(
    git: &Git,
    base: &str,
    repo: &str,
    value: &Value,
    scrubber: &Scrubber,
) -> Result<Vec<Value>> {
    let entries = value.as_array().ok_or_else(|| {
        GatewayError("args.allowInputLines must be an array of path:line strings.".into())
    })?;
    let mut receipts = Vec::with_capacity(entries.len());
    let mut errors = Vec::new();
    let mut named_files = Vec::new();
    let mut passed_line = false;
    for (index, entry) in entries.iter().enumerate() {
        if let Some(raw) = entry.as_str() {
            let candidate = raw.rsplit_once(':').map_or(raw, |(path, _)| path);
            if let Ok(path) = args::rel(repo, candidate) {
                if scrubber.input_withholdings(&path).next().is_none()
                    && !named_files.contains(&path)
                {
                    named_files.push(path);
                }
            }
        }
        let result = (|| -> Result<Value> {
            let at = format!("args.allowInputLines entry {}", index + 1);
            let invalid = || {
                GatewayError(format!(
                    "{at} must name a repository file and positive line number as path:line."
                ))
            };
            let (path, line) = entry
                .as_str()
                .and_then(|s| s.rsplit_once(':'))
                .ok_or_else(invalid)?;
            let path = args::rel(repo, path).map_err(|_| invalid())?;
            let path_withheld = scrubber.input_withholdings(&path).next().is_some();
            let line = line
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(invalid)?;
            if path_withheld {
                return fail(format!("{at} names a file whose path would be withheld."));
            }
            let bytes = git
                .show(base, &path)?
                .filter(|bytes| !bytes.contains(&0))
                .ok_or_else(|| {
                    GatewayError(format!(
                        "{at} does not name a regular text file in the base commit."
                    ))
                })?;
            let text = String::from_utf8_lossy(&bytes);
            if text.lines().nth(line - 1).is_none() {
                return fail(format!("{at} is outside the file in the base commit."));
            }
            let Some((_, content, reason)) = input_lines_with_bytes(scrubber, &text, &bytes)
                .find(|(number, _, _)| *number == line)
            else {
                passed_line = true;
                return fail(format!("{at} names a line the input gate would pass."));
            };
            if !reason.allows_input_exception() {
                return fail(format!(
                    "{at} names a private word or private-key block. These lines cannot be allowed."
                ));
            }
            Ok(json!({ "path": path, "line": line, "sha256": sha256_hex(content) }))
        })();
        match result {
            Ok(receipt) => receipts.push(receipt),
            Err(error) => errors.push(error.0),
        }
    }
    if !errors.is_empty() {
        if passed_line {
            let mut locations = Vec::new();
            for path in named_files {
                if let Some(bytes) = git.show(base, &path)?.filter(|bytes| !bytes.contains(&0)) {
                    locations.extend(input_locations(
                        &path,
                        "",
                        withheld_input_lines(scrubber, &bytes, &HashSet::new()),
                    ));
                }
            }
            if !locations.is_empty() {
                errors.push(format!(
                    "Lines the input gate would refuse now: {}.",
                    locations.join(", ")
                ));
            }
        }
        return fail(errors.join(" "));
    }
    Ok(receipts)
}

pub(crate) fn input_allowance_digests(receipts: &[Value]) -> Result<HashSet<String>> {
    receipts
        .iter()
        .map(|receipt| {
            receipt["sha256"]
                .as_str()
                .filter(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .map(String::from)
                .ok_or_else(|| {
                    GatewayError("The journal has an invalid input line allowance digest.".into())
                })
        })
        .collect()
}

pub(crate) fn input_omissions(
    git: &Git,
    base: &str,
    files: &[String],
    brief: &str,
    scrubber: &Scrubber,
    allowed: &HashSet<String>,
) -> Result<Vec<String>> {
    let mut omissions: Vec<_> = input_locations(
        "the brief",
        "",
        withheld_input_lines(scrubber, brief.as_bytes(), allowed),
    )
    .collect();
    for (index, file) in files.iter().enumerate() {
        let private_name = scrubber.input_withholdings(file).next();
        let display = if let Some((_, reason)) = private_name {
            let entry = format!("args.files entry {}", index + 1);
            omissions.push(format!("{entry} (file name, {})", reason.reason()));
            entry
        } else {
            file.clone()
        };
        // NUL-containing blobs cannot be sent as text attachments.
        if let Some(bytes) = git.show(base, file)?.filter(|bytes| !bytes.contains(&0)) {
            omissions.extend(input_locations(
                &display,
                "",
                withheld_input_lines(scrubber, &bytes, allowed),
            ));
        }
    }
    Ok(omissions)
}

pub(crate) fn input_refusal(omissions: &[String]) -> String {
    format!(
        "Package inputs contain lines that would be withheld: {}. Rewrite the brief, remove the marked files from the claim, or list the lines in allowInputLines after checking they are not secrets.",
        omissions.join(", "),
    )
}

/// Screen read-only material outside the package inputs with the outbound rules.
pub(super) fn screen_attachment(
    scrubber: &Scrubber,
    bytes: Vec<u8>,
    places: &[(String, &str)],
) -> Vec<u8> {
    // Keep the existing handling of binary files and preserve line endings in unchanged text.
    if bytes.contains(&0) {
        return bytes;
    }
    let text = String::from_utf8_lossy(&bytes);
    let screened = scrubber.text(&text, places);
    if text.lines().eq(screened.split('\n')) {
        bytes
    } else {
        screened.into_bytes()
    }
}

/// The gate has already checked this input. Keep the original text and line endings around path substitutions.
pub(super) fn input_attachment(text: &str, places: &[(String, &str)]) -> Vec<u8> {
    checks::screen_paths(text.split('\n'), places).into_bytes()
}

pub(super) fn private_places(
    cfg: &Config,
    args: &Args,
    journal: &Path,
    check_paths: &checks::ProjectPaths,
    browser: &Value,
) -> Vec<(String, &'static str)> {
    let mut v = vec![
        (std::env::temp_dir().display().to_string(), "<tmp>"),
        (journal.display().to_string(), "<journal>"),
        (cfg.home.display().to_string(), "<zodchi-home>"),
        (args.repo_norm.clone(), "<repo>"),
    ];
    v.extend(check_paths.private_places());
    for key in ["configuredPath", "path"] {
        if let Some(path) = browser[key].as_str().filter(|s| !s.is_empty()) {
            v.push((path.to_string(), "<browser>"));
        }
    }
    for k in ["HOME", "USERPROFILE"] {
        if let Some(h) = std::env::var_os(k).filter(|h| !h.is_empty()) {
            v.push((h.to_string_lossy().into_owned(), "~"));
        }
    }
    v
}

impl Run {
    pub(super) fn stop_screening<T>(
        &mut self,
        step: &str,
        description: &str,
        locations: &[String],
    ) -> Step<T> {
        self.out.insert("verdict".into(), json!("blocked"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("privacy screening at {step}")),
        );
        self.out.insert(
            "question".into(),
            json!(format!(
                "{description}: {}. Can you remove the marked material and start a new package?",
                locations.join(", "),
            )),
        );
        Err(Halt)
    }

    /// Resolve only additions made after this package's seed. Base and other
    /// screening failures retain their existing stop behavior.
    pub(super) fn privacy_choice(
        &mut self,
        n: u32,
        cycle: u32,
        candidate: &str,
        tree: &str,
    ) -> Step<Option<Vec<Value>>> {
        let step = format!("privacy {n}.{cycle}");
        self.step = step.clone();
        let scrubber = Scrubber::new(&self.cfg);
        let scrubber = self.infra(&step, scrubber)?;
        let material = self.review_material(candidate, &scrubber, &self.private_places());
        let (_, _, locations, choices) = self.infra(&step, material)?;
        if !locations.is_empty() {
            // Leave the existing review stop and its base-input policy unchanged.
            return Ok(None);
        }
        if choices.is_empty()
            && !self.journal.events().iter().any(|event| {
                event["answerType"] == PRIVACY_GATE
                    && event["candidate"] == candidate
                    && event["tree"] == tree
            })
        {
            return Ok(None);
        }
        let revise = self
            .journal
            .events()
            .iter()
            .find(|event| {
                event["kind"] == "rerun"
                    && event["answerType"] == PRIVACY_GATE
                    && event["step"] == step
                    && event["candidate"] == candidate
                    && event["tree"] == tree
                    && event["ownerAnswer"] == "revise"
            })
            .cloned();
        let apply_step = format!("apply privacy revise {n}.{cycle}");
        let apply_started = self.done(&apply_step).is_some()
            || self
                .journal
                .last("intent", &apply_step, self.attempt(&apply_step))
                .is_some();
        // Once review has started, this resolved gate belongs to an earlier
        // candidate. Later fixes may legitimately have changed the work tree.
        let review_step = format!("review {}", self.review_number + 1);
        let review_started = self.journal.events().iter().any(|event| {
            event["step"] == review_step
                && event["round"] == n
                && (event["kind"] == "intent" || event["kind"] == "done")
        });
        if !apply_started && !(review_started && choices.is_empty() && revise.is_none()) {
            let tip = self.git.rev(&self.branch);
            let tip = self.infra(&step, tip)?;
            let current = self.git.candidate_tree(
                &self.head,
                &self.claimed,
                &self.exec,
                &self.journal.file("tmp"),
            );
            let current = self.infra(&step, current)?;
            if tip != self.head || current != tree {
                self.halt_infra(&step, format!("candidate changed at {step}"), "The checked candidate or work tree changed after screening; restore it before resuming.".into());
                return Err(Halt);
            }
        }
        if let Some(answer) = revise {
            let selected = answer["lines"].as_array().cloned().unwrap_or_default();
            let question = self
                .journal
                .events()
                .iter()
                .find(|event| event["seq"] == answer["questionSeq"]);
            if selected.is_empty()
                || !question.is_some_and(|event| {
                    event["kind"] == "waiting"
                        && event["reason"] == PRIVACY_GATE
                        && event["candidate"] == candidate
                        && event["tree"] == tree
                        && event["lines"].as_array().is_some_and(|offered| {
                            selected.iter().all(|line| offered.contains(line))
                        })
                })
                || selected.iter().any(|line| !choices.contains(line))
            {
                return self.infra(
                    &step,
                    fail("The saved privacy revision does not match the checked candidate."),
                );
            }
            return Ok(Some(selected));
        }
        if choices.is_empty() {
            return Ok(None);
        }
        let question = format!("The checked candidate for round {n} contains withheld writer lines:\n{}\nChoose allow or revise for one or more listed lines. Unnamed lines remain withheld; repeat for the rest.", choices.iter().map(privacy_line_description).collect::<Vec<_>>().join("\n"));
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("privacy screening at {step}")),
        );
        self.out.insert("question".into(), json!(question));
        self.out.insert("next".into(), json!(format!("Use zodchi flow reply {} --file <answer.txt>, then resume; path approval is separate.", self.id)));
        self.keep_claim = true;
        let already_waiting =
            journal::last_state_event(self.journal.events()).is_some_and(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == PRIVACY_GATE
                    && event["step"] == step
                    && event["candidate"] == candidate
                    && event["tree"] == tree
                    && event["lines"] == json!(choices)
            });
        if !already_waiting {
            let saved = self
                .journal
                .append(json!({"kind": "waiting", "step": step, "round": n,
                "reason": PRIVACY_GATE, "candidate": candidate, "tree": tree,
                "question": question, "lines": choices, "questionCount": 1}));
            self.infra(&step, saved)?;
        }
        Err(Halt)
    }

    pub(super) fn withheld_brief(&self, scrubber: &Scrubber) -> Vec<String> {
        let withheld =
            withheld_input_lines(scrubber, self.brief.as_bytes(), &self.allowed_input_digests);
        input_locations("the brief", "", withheld).collect()
    }

    /// The claimed paths and current blob IDs, editable attachments, and any omissions that block sending them.
    pub(super) fn files_view(
        &self,
        scrubber: &Scrubber,
        failed_tree: Option<&str>,
        files: &[String],
    ) -> Result<(String, Attachments, Vec<String>)> {
        let mut lines = Vec::new();
        let mut attached = Vec::new();
        let mut omissions = Vec::new();
        for (index, p) in files.iter().enumerate() {
            if let Some((_, reason)) = scrubber.input_withholdings(p).next() {
                omissions.push(format!(
                    "claimed file #{} (file name, {})",
                    index + 1,
                    reason.reason()
                ));
                continue;
            }
            match std::fs::read(writer_worktree_path(&self.git, &self.head, p)?) {
                Ok(bytes) => {
                    let withheld = if bytes.contains(&0) {
                        Vec::new()
                    } else {
                        withheld_input_lines(scrubber, &bytes, &self.allowed_input_digests)
                    };
                    let blob = self.git.blob_of(&bytes)?;
                    let (bytes, note) = if withheld.is_empty() {
                        (bytes, "")
                    } else {
                        // A fix can use a screened preview of the exact file whose check failed.
                        let matches_failed_tree = match failed_tree {
                            Some(tree) => {
                                self.git.entry_at(tree, p)?.is_some_and(|(mode, kind, id)| {
                                    mode.starts_with("100") && kind == "blob" && id == blob
                                })
                            }
                            None => false,
                        };
                        if !matches_failed_tree {
                            omissions.extend(input_locations(p, "", withheld));
                            continue;
                        }
                        let preview = if self.step.starts_with("privacy revise ") {
                            privacy_preview(&self.id, p, &bytes, &withheld)?
                        } else {
                            Scrubber::redact_lines(&String::from_utf8_lossy(&bytes), &withheld)
                                .into_bytes()
                        };
                        (preview, " (screened preview. Use only visible text in exact old fragments. \
                            Give complete replacement content to remove or replace withheld lines.)")
                    };
                    lines.push(writer_file_line(p, Some(&blob), note));
                    attached.push((p.clone(), bytes));
                }
                Err(_) => lines.push(writer_file_line(p, None, "")),
            }
        }
        Ok((lines.join("\n"), attached, omissions))
    }

    /// The private folders a check's output may name, each with the word a model sees instead.
    pub(super) fn private_places(&self) -> Vec<(String, &'static str)> {
        private_places(
            &self.cfg,
            &self.args,
            &self.journal.dir,
            &self.check_paths,
            &self.browser,
        )
    }

    pub(super) fn allowed_review_lines(&self, candidate: &str) -> Result<Vec<String>> {
        let mut approved = Vec::new();
        for event in self.journal.events().iter().filter(|event| {
            event["answerType"] == PRIVACY_GATE
                && event["ownerAnswer"] == "allow"
                && event["candidate"] == candidate
        }) {
            for entry in event["lines"].as_array().into_iter().flatten() {
                let file = entry["file"]
                    .as_str()
                    .ok_or_else(|| GatewayError("Invalid privacy receipt.".into()))?;
                let number = entry["line"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| GatewayError("Invalid privacy receipt.".into()))?;
                let bytes = self
                    .git
                    .show(candidate, file)?
                    .ok_or_else(|| GatewayError("The allowed candidate line is missing.".into()))?;
                let original = bytes
                    .split_inclusive(|byte| *byte == b'\n')
                    .nth(number - 1)
                    .ok_or_else(|| GatewayError("The allowed candidate line is missing.".into()))?;
                let content = original
                    .strip_suffix(b"\r\n")
                    .or_else(|| original.strip_suffix(b"\n"))
                    .unwrap_or(original);
                if entry["digest"] != privacy_line_digest(&self.id, candidate, content) {
                    return fail("The allowed candidate line does not match its privacy receipt.");
                }
                approved.push(String::from_utf8_lossy(content).into_owned());
            }
        }
        Ok(approved)
    }

    /// Put untouched hidden lines back after the writer edits a screened preview.
    /// A missing or duplicated unselected marker refuses the whole correction.
    pub(super) fn restore_privacy_placeholders(
        &self,
        candidate: &str,
        selected: &[Value],
        patch: &mut Patch,
    ) -> Result<()> {
        let scrubber = Scrubber::new(&self.cfg)?;
        for change in &mut patch.changes {
            let file = change.from.as_deref().unwrap_or(&change.path);
            let Some(original) = self.git.show(candidate, file)? else {
                continue;
            };
            if original.contains(&0) {
                continue;
            }
            let withheld = withheld_input_lines(&scrubber, &original, &self.allowed_input_digests);
            if withheld.is_empty() {
                continue;
            }
            let is_selected = |number: usize| {
                selected.iter().any(|line| {
                    line["file"] == file && line["line"].as_u64() == Some(number as u64)
                })
            };
            if change.op == "delete" && withheld.iter().all(|(line, _)| is_selected(*line)) {
                continue;
            }
            if change.op != "modify" || change.edits.is_some() {
                return fail(
                    "A privacy correction must use full replacement content for a screened file.",
                );
            }
            let content = change.content.as_mut().ok_or_else(|| {
                GatewayError("A privacy correction is missing replacement content.".into())
            })?;
            let text = String::from_utf8_lossy(&original);
            for (number, bytes, reason) in input_lines_with_bytes(&scrubber, &text, &original) {
                if !withheld.iter().any(|(line, _)| *line == number) {
                    continue;
                }
                let marker = privacy_placeholder(&self.id, file, number, bytes);
                let positions: Vec<_> = content
                    .windows(marker.len())
                    .enumerate()
                    .filter_map(|(index, window)| (window == marker.as_bytes()).then_some(index))
                    .collect();
                if positions.len() > 1 || (positions.is_empty() && !is_selected(number)) {
                    return fail(
                        "A privacy correction changed or duplicated an unselected screened line.",
                    );
                }
                if let Some(position) = positions.first() {
                    content.splice(*position..*position + marker.len(), bytes.iter().copied());
                }
                let _ = reason;
            }
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    pub(super) fn review_files(
        &self,
        candidate: &str,
        changed: &[review_source::File<'_>],
        added: &HashSet<(String, usize)>,
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<(Attachments, Vec<&str>, Vec<String>, Vec<Value>)> {
        let mut attachments = Vec::new();
        let mut binary = Vec::new();
        let mut omissions = Vec::new();
        let mut choices = Vec::new();
        for (index, file) in self.claimed.iter().enumerate() {
            if let Some((_, reason)) = scrubber.input_withholdings(file).next() {
                omissions.push(format!(
                    "claimed file #{} (file name, {})",
                    index + 1,
                    reason.reason()
                ));
                continue;
            }
            // The diff can include both deleted lines and unchanged context. Screen the whole blobs so
            // a hunk boundary cannot hide part of a credential and full candidate attachments are safe.
            if changed.iter().any(|entry| entry.path == file.as_str()) {
                if let Some(bytes) = self.git.show(&self.base, file)? {
                    if bytes.contains(&0) {
                        binary.push(file.as_str());
                    } else {
                        let withheld =
                            withheld_input_lines(scrubber, &bytes, &self.allowed_input_digests);
                        omissions.extend(input_locations(file, " in the base", withheld));
                    }
                }
            }
            if let Some(bytes) = self.git.show(candidate, file)? {
                if bytes.contains(&0) {
                    binary.push(file.as_str());
                } else {
                    let text = String::from_utf8_lossy(&bytes);
                    for (line, content, reason) in input_lines_with_bytes(scrubber, &text, &bytes) {
                        if reason.allows_input_exception()
                            && self.allowed_input_digests.contains(&sha256_hex(content))
                        {
                            continue;
                        }
                        let digest = privacy_line_digest(&self.id, candidate, content);
                        let allowed = self.journal.events().iter().any(|event| {
                            event["answerType"] == PRIVACY_GATE
                                && event["ownerAnswer"] == "allow"
                                && event["candidate"] == candidate
                                && event["lines"].as_array().is_some_and(|lines| {
                                    lines.iter().any(|entry| {
                                        entry["file"] == *file
                                            && entry["line"].as_u64() == Some(line as u64)
                                            && entry["digest"] == digest
                                    })
                                })
                        });
                        if allowed && added.contains(&(file.clone(), line)) {
                            continue;
                        }
                        if added.contains(&(file.clone(), line)) {
                            choices.push(json!({"file": file, "line": line, "reason": reason.reason(), "digest": digest}));
                        } else {
                            omissions.push(format!("{file}:{line} ({})", reason.reason()));
                        }
                    }
                    if patch::claimed_as(&self.args.review_context, file).is_none() {
                        attachments.push((
                            file.clone(),
                            input_attachment(&String::from_utf8_lossy(&bytes), places),
                        ));
                    }
                }
            }
        }
        Ok((attachments, binary, omissions, choices))
    }

    pub(super) fn candidate_added_lines(
        &self,
        candidate: &str,
    ) -> Result<HashSet<(String, usize)>> {
        let alignment_error = "The candidate diff cannot be aligned for privacy screening.";
        let (diff, raw, stats) = review_source::read_review_diff(
            &self.git,
            &self.seed,
            candidate,
            &["--no-renames"],
            &self.claimed,
            &[],
            alignment_error,
        )?;
        let mut fields = raw.split_terminator('\0');
        let files: Vec<_> = std::iter::from_fn(|| {
            let mut header = fields.next()?.split_ascii_whitespace();
            let path = fields.next()?;
            let regular = matches!(header.next(), Some(":000000" | ":100644" | ":100755"))
                && matches!(header.next(), Some("000000" | "100644" | "100755"));
            Some(review_source::File { path, regular })
        })
        .collect();
        let added = review_source::added_candidate_lines(&diff, &files, &raw, &stats)
            .ok_or_else(|| GatewayError(alignment_error.into()))?;
        Ok(added
            .into_iter()
            .map(|(file, line)| (file.to_string(), line))
            .collect())
    }

    pub(super) fn review_material(
        &self,
        candidate: &str,
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<(String, Attachments, Vec<String>, Vec<Value>)> {
        let mut args = review_source::DIFF_ARGS.to_vec();
        args.extend(["--no-renames", &self.base, candidate, "--"]);
        args.extend(self.claimed.iter().map(String::as_str));
        let diff = self.git.run(&args)?;
        args.splice(1..1, ["--raw", "-z"]);
        let raw = self.git.run(&args)?;
        // --no-renames gives one path per raw record, in the same order as the patch.
        let mut fields = raw.split_terminator('\0');
        let files: Vec<_> = std::iter::from_fn(|| {
            let mut header = fields.next()?.split_ascii_whitespace();
            let path = fields.next()?;
            let regular = matches!(header.next(), Some(":000000" | ":100644" | ":100755"))
                && matches!(header.next(), Some("000000" | "100644" | "100755"));
            Some(review_source::File { path, regular })
        })
        .collect();
        let added = self.candidate_added_lines(candidate)?;
        let (attachments, binary, mut locations, choices) =
            self.review_files(candidate, &files, &added, scrubber, places)?;
        if !locations.is_empty() || !choices.is_empty() {
            return Ok((String::new(), attachments, locations, choices));
        }
        // Keep the outbound rule for any diff payload that did not come from a screened text blob.
        let needs_screening = |path| {
            binary.contains(&path)
                || !self.claimed.iter().any(|claimed| claimed.as_str() == path)
                || !files.iter().any(|file| file.path == path && file.regular)
        };
        if files.iter().any(|file| needs_screening(file.path)) {
            let (_, omissions) =
                review_source::screen_with_locations(&diff, &files, scrubber, places);
            let lines: Vec<_> = diff.lines().collect();
            locations.extend(
                omissions
                    .into_iter()
                    .filter(|omission| {
                        let Some(file) = omission.file else {
                            return true;
                        };
                        if !needs_screening(file) {
                            return false;
                        }
                        // These headers contain only paths, which have already passed the input gate.
                        omission.file_line.is_some()
                            || !self.claimed.iter().any(|p| p.as_str() == file)
                            || !["diff --git ", "--- ", "+++ ", "Binary files "]
                                .iter()
                                .any(|prefix| lines[omission.diff_line - 1].starts_with(prefix))
                    })
                    .map(|omission| {
                        let file = match omission.file {
                            Some(file) if scrubber.input_withholdings(file).next().is_none() => {
                                file
                            }
                            Some(_) => "claimed file",
                            None => "candidate diff",
                        };
                        let location = match omission.file_line {
                            Some(FileLine::Base(line)) => format!("{file}:{line} in the base"),
                            Some(FileLine::Candidate(line)) => format!("{file}:{line}"),
                            None => format!("{file} at diff line {}", omission.diff_line),
                        };
                        format!("{location} ({})", omission.reason)
                    }),
            );
        }
        let diff = checks::screen_paths(diff.split('\n'), places);
        Ok((diff, attachments, locations, choices))
    }
}
