use super::super::*;
use std::collections::BTreeMap;

const INCONSISTENT: &str = "Starting check evidence is missing or inconsistent.";
pub(in crate::code_package) const STEP: &str = "starting checks";
pub(in crate::code_package) const FAILED: &str = "starting checks failed";
type Credits = BTreeMap<String, (usize, Value)>;
type LogSource = Option<(PathBuf, PathBuf)>;
type Execution = (
    Vec<Value>,
    Vec<LogSource>,
    Vec<(String, &'static str)>,
    Vec<String>,
    Vec<String>,
);

pub(super) fn pin_new(run: &mut Value, applicable: bool) {
    if applicable {
        run["startingCheckVersion"] = Value::from(1);
    }
}

pub(in crate::code_package) fn preserve_before_body(journal: &Journal) -> bool {
    let Some(run) = journal.read_value("run.json").filter(Value::is_object) else {
        return true;
    };
    let Some(marker) = run.get("startingCheckVersion") else {
        return false;
    };
    if *marker != json!(1) {
        return true;
    }
    !std::fs::symlink_metadata(journal.file("starting-check-execution"))
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

pub(in crate::code_package) fn choice(id: &str, waiting: &Value) -> Option<AnswerForm> {
    if waiting["step"] != STEP || waiting["reason"] != FAILED {
        return None;
    }
    Some(AnswerForm {
        choices: vec![Choice {
            name: "proceed".into(),
            description: "Proceed with the starting failure".into(),
            argument: None,
            fields: vec![],
        }],
        command: vec![
            "zodchi".into(),
            "flow".into(),
            "reply".into(),
            id.into(),
            "--file".into(),
            "<answer.txt>".into(),
        ],
        flags: vec![],
        close_command: Some(vec![
            "zodchi".into(),
            "flow".into(),
            "close".into(),
            id.into(),
            "--reason".into(),
            "<text>".into(),
        ]),
    })
}

pub(in crate::code_package) fn proceed(
    journal: &mut Journal,
    reply: &ReplyInput<'_>,
    hooks: &ReplyHooks,
    context: &[&str],
    waiting: &Value,
) -> Result<Exit> {
    let invalid =
        || GatewayError("Reply needs proceed in the answer file, or close the run.".into());
    if !context.is_empty()
        || reply.allow_files.is_some()
        || reply.answered.is_some()
        || reply.no_new_decisions
    {
        return Err(invalid());
    }
    let file = reply.file.ok_or_else(invalid)?;
    let raw = (hooks.read_input)(file, false)?;
    if raw.len() > hooks.max_bytes || raw.chars().count() > hooks.max_chars || raw.contains('\0') {
        return Err(invalid());
    }
    let form = choice(reply.id, waiting).ok_or_else(invalid)?;
    let parsed = form
        .parse(raw.trim().as_bytes(), hooks.max_chars, hooks.max_bytes)
        .map_err(|_| invalid())?;
    if parsed.choice != "proceed" {
        return Err(invalid());
    }
    journal.load()?;
    let current = journal::last_state_event(journal.events()).ok_or_else(invalid)?;
    if current != waiting {
        return Err(invalid());
    }
    let event = json!({ "kind": "rerun", "step": STEP, "answerType": FAILED,
        "ownerAnswer": "proceed", "explanation": parsed.explanation, "questionSeq": waiting["seq"], "tree": waiting["tree"] });
    let mut result = (hooks.record_answer)(journal, reply.id, event, None)?;
    result.result["answeredQuestions"] = json!([1]);
    Ok(result)
}

#[derive(Debug, PartialEq, Eq)]
enum CommandVerdict {
    Passed,
    Failed(i64),
    Infrastructure,
}

fn command_verdict(evidence: &Value) -> CommandVerdict {
    let note = evidence.get("note").and_then(Value::as_str);
    // The Rust test gate turns a command that selected no test into a failure with its own note;
    // that is a command verdict, not an infrastructure stop.
    let zero_tests = evidence["rustTests"]["status"] == "zero";
    if !zero_tests
        && !matches!(
            note,
            Some("") | Some("a damaged check slot receipt was replaced")
        )
    {
        return CommandVerdict::Infrastructure;
    }
    match evidence.get("exitCode").and_then(Value::as_i64) {
        Some(-1073741502 | 3221225794) => CommandVerdict::Infrastructure,
        Some(0) => CommandVerdict::Passed,
        Some(code) => CommandVerdict::Failed(code),
        None => CommandVerdict::Infrastructure,
    }
}

fn preparation_results<'a>(
    tree: &str,
    bindings: &[Value],
    phases: &'a [Value],
) -> Result<BTreeMap<String, (usize, &'a Value)>> {
    let invalid = || GatewayError(INCONSISTENT.into());
    let mut by_id = BTreeMap::new();
    for binding in bindings {
        let id = binding
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let role = binding
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let command = binding
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        if by_id.insert(id, (role, command)).is_some() {
            return Err(invalid());
        }
    }
    let mut results: BTreeMap<String, (usize, &Value)> = BTreeMap::new();
    for (index, phase) in phases.iter().enumerate() {
        let id = phase
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let role = phase
            .get("role")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let input_tree = phase
            .get("inputTree")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        let result = phase.get("result").ok_or_else(invalid)?;
        let command = result
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        if by_id.get(id) != Some(&(role, command)) {
            return Err(invalid());
        }
        if input_tree == tree {
            if let Some((_, previous)) = results.get(command) {
                if command_verdict(previous) != command_verdict(result) {
                    return Err(invalid());
                }
            } else {
                results.insert(command.to_owned(), (index + 1, result));
            }
        }
    }
    Ok(results)
}

fn preparation_credit(
    journal: &Journal,
    run: &Value,
    tree: &str,
) -> Result<(Credits, Vec<String>)> {
    let invalid = || GatewayError(INCONSISTENT.into());
    if journal
        .events()
        .iter()
        .any(|row| row["kind"] == "tests-first admitted")
    {
        ordinary(&journal.file("tests-first-pin.json"), false, false)?;
        ordinary(&journal.file("tests-first-receipt.json"), false, false)?;
    }
    let binding = super::tests_first_lifecycle::binding(journal).map_err(|_| invalid())?;
    if binding.is_none() {
        if run.get("testsFirstReceipt").is_some() {
            return Err(invalid());
        }
        return Ok((BTreeMap::new(), Vec::new()));
    }
    let admitted = journal
        .events()
        .iter()
        .find(|row| row["kind"] == "tests-first admitted")
        .ok_or_else(invalid)?;
    let prepared = journal
        .events()
        .iter()
        .find(|row| row["kind"] == "tests-first prepared")
        .ok_or_else(invalid)?;
    ordinary(&journal.file("tests-first-pin.json"), false, false)?;
    ordinary(&journal.file("tests-first-receipt.json"), false, false)?;
    let pin_text = journal
        .read_verified("tests-first-pin.json", &admitted["pinSha256"])
        .map_err(|_| invalid())?;
    let receipt_text = journal
        .read_verified("tests-first-receipt.json", &prepared["receiptSha256"])
        .map_err(|_| invalid())?;
    let pin: Value = serde_json::from_str(&pin_text).map_err(|_| invalid())?;
    let receipt: Value = serde_json::from_str(&receipt_text).map_err(|_| invalid())?;
    let bindings = pin["checks"].as_array().ok_or_else(invalid)?;
    let phases = receipt["checks"].as_array().ok_or_else(invalid)?;
    let credits = preparation_results(tree, bindings, phases)?
        .into_iter()
        .map(|(command, (phase, result))| (command, (phase, result.clone())))
        .collect();
    Ok((credits, frozen_paths(&pin["manifest"])))
}

fn ordinary(path: &Path, directory: bool, optional: bool) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            let kind_matches = if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            };
            if args::preparation_ordinary_metadata(&meta) && kind_matches {
                Ok(true)
            } else {
                fail(INCONSISTENT)
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && optional => Ok(false),
        _ => fail(INCONSISTENT),
    }
}

fn safe_log_ancestry(parent: &Path, root: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(parent) else {
        return false;
    };
    if !path.starts_with(root)
        || relative
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return false;
    }
    let mut current = parent.to_path_buf();
    let parts: Vec<_> = relative.components().collect();
    for (index, part) in parts.iter().enumerate() {
        current.push(part.as_os_str());
        if ordinary(&current, index + 1 != parts.len(), false).is_err() {
            return false;
        }
    }
    true
}

fn leading_excerpt(text: &str) -> String {
    let mut excerpt = text.lines().take(8).collect::<Vec<_>>().join("\n");
    if excerpt.len() > 2048 {
        let mut end = 2048;
        while !excerpt.is_char_boundary(end) {
            end -= 1;
        }
        excerpt.truncate(end);
    }
    excerpt
}

fn protected_mentions(
    text: &str,
    args: &Args,
    frozen: &[String],
    checkouts: &[String],
) -> Vec<String> {
    let mut found = std::collections::BTreeSet::new();
    let mut consider = |token: &str| {
        let mut path = token
            .trim_matches(|ch: char| matches!(ch, '"' | '\'' | '(' | ')' | '[' | ']' | ',' | ':'));
        while let Some((prefix, suffix)) = path.rsplit_once(':') {
            if !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit()) {
                path = prefix;
            } else {
                break;
            }
        }
        if path.is_empty()
            || path.starts_with('/')
            || path.contains(':')
            || !patch::plain(path)
            || path.split('/').any(|part| {
                part.is_empty()
                    || part == "."
                    || part == ".."
                    || !part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            })
        {
            return;
        }
        if frozen.iter().any(|item| item == path)
            || (is_protected(args, path)
                && !args.allow_check_changes.contains(&path.to_lowercase()))
        {
            found.insert(path.to_string());
        }
    };
    let mut checkout_roots = Vec::new();
    for checkout in checkouts {
        let root = checkout.replace('\\', "/");
        let bytes = root.as_bytes();
        if bytes.get(1..3) == Some(b":/") && bytes[0].is_ascii_alphabetic() {
            let drive = (bytes[0] as char).to_ascii_lowercase();
            checkout_roots.push(format!("/{drive}{}", &root[2..]));
        }
        checkout_roots.push(root);
    }
    for source in text.lines() {
        let line = source.replace('\\', "/");
        for checkout in &checkout_roots {
            for (index, _) in line.match_indices(checkout) {
                let before = &line[..index];
                if before
                    .chars()
                    .next_back()
                    .is_some_and(|ch| !ch.is_whitespace() && !matches!(ch, '"' | '\'' | '(' | '['))
                {
                    continue;
                }
                let Some(relative) = line[index + checkout.len()..].strip_prefix('/') else {
                    continue;
                };
                let end = relative
                    .find(|ch: char| ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']'))
                    .unwrap_or(relative.len());
                consider(&relative[..end]);
            }
        }
        let mut tokens = Vec::new();
        let mut start = None;
        let mut quote = None;
        for (index, ch) in line.char_indices() {
            if let Some(delimiter) = quote {
                if ch == delimiter {
                    if let Some(begin) = start.take() {
                        tokens.push(&line[begin..index]);
                    }
                    quote = None;
                }
            } else if matches!(ch, '"' | '\'') && start.is_none() {
                quote = Some(ch);
                start = Some(index + ch.len_utf8());
            } else if ch.is_whitespace() || matches!(ch, '(' | ')' | '[' | ']' | ',') {
                if let Some(begin) = start.take() {
                    tokens.push(&line[begin..index]);
                }
            } else if start.is_none() {
                start = Some(index);
            }
        }
        if let Some(begin) = start {
            tokens.push(&line[begin..]);
        }
        for token in tokens {
            let bytes = token.as_bytes();
            if token.starts_with('/')
                || (bytes.len() >= 3
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                    && bytes[2] == b'/')
            {
                continue;
            }
            consider(token);
        }
    }
    found.into_iter().collect()
}

fn private_journal(parent: &mut Journal, binding: &Value) -> Result<Journal> {
    let home = parent.file("starting-check-execution");
    let flows = journal::flows_dir(&home);
    let id = binding["runId"]
        .as_str()
        .ok_or_else(|| GatewayError(INCONSISTENT.into()))?;
    let bindings: Vec<_> = parent
        .events()
        .iter()
        .filter(|event| event["kind"] == "starting checks execution binding")
        .collect();
    if bindings.len() > 1
        || bindings
            .first()
            .is_some_and(|event| event["binding"] != *binding)
    {
        return fail(INCONSISTENT);
    }
    if bindings.is_empty() {
        parent
            .append(json!({ "kind": "starting checks execution binding", "binding": binding }))?;
    }
    let exists = ordinary(&home, true, true)?;
    if !exists {
        for index in 0..10_000 {
            let staging = parent.file(&format!("starting-check-initializing-{index}"));
            match std::fs::create_dir(&staging) {
                Ok(()) => {
                    Journal::create(&staging, id, binding)?;
                    std::fs::rename(&staging, &home)?;
                    return Journal::open(&home, id).map(|(journal, _)| journal);
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        return fail(INCONSISTENT);
    }
    ordinary(&flows, true, false)?;
    let dir = flows.join(id);
    ordinary(&dir, true, false)?;
    ordinary(&dir.join("run.json"), false, false)?;
    ordinary(&dir.join("events.jsonl"), false, false)?;
    if ordinary(&dir.join("lock"), true, true)? {
        ordinary(&dir.join("lock").join("owner.json"), false, false)?;
    }
    let (journal, saved) = Journal::open(&home, id)?;
    for field in ["runId", "workflow", "repo", "seed", "tree", "commands"] {
        if saved.get(field) != binding.get(field) {
            return fail(INCONSISTENT);
        }
    }
    Ok(journal)
}

pub(in crate::code_package) fn settle_for_shutdown(
    parent: &Journal,
    run: &Value,
    id: &str,
) -> Result<()> {
    if run.get("startingCheckVersion").is_none() {
        return Ok(());
    }
    if run["startingCheckVersion"] != 1 {
        return fail(INCONSISTENT);
    }
    let home = parent.file("starting-check-execution");
    if !ordinary(&home, true, true)? {
        return Ok(());
    }
    let flows = journal::flows_dir(&home);
    ordinary(&flows, true, false)?;
    let dir = flows.join(id);
    ordinary(&dir, true, false)?;
    ordinary(&dir.join("run.json"), false, false)?;
    ordinary(&dir.join("events.jsonl"), false, false)?;
    if ordinary(&dir.join("lock"), true, true)? {
        ordinary(&dir.join("lock").join("owner.json"), false, false)?;
    }
    let (mut private, binding) = Journal::open(&home, id)?;
    if binding["workflow"] != "starting-check-execution"
        || binding["runId"] != id
        || binding["repo"] != run["repo"]
        || binding["seed"] != run["seed"]
    {
        return fail(INCONSISTENT);
    }
    let parent_home = parent
        .dir
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| GatewayError(INCONSISTENT.into()))?;
    let (mut main, _) = Journal::open(parent_home, id)?;
    main.load_for_shutdown()?;
    let bindings: Vec<_> = main
        .events()
        .iter()
        .filter(|event| event["kind"] == "starting checks execution binding")
        .collect();
    if bindings.len() != 1
        || ["runId", "workflow", "repo", "seed", "tree", "commands"]
            .iter()
            .any(|field| bindings[0]["binding"].get(*field) != binding.get(*field))
    {
        return fail(INCONSISTENT);
    }
    let lock = private.lock()?;
    private.load_for_shutdown()?;
    checks::reap_unended(&mut private)?;
    drop(lock);
    Ok(())
}

enum Replay {
    Fresh,
    Green,
    Waiting(Value),
    Proceed(Value),
}

pub(in crate::code_package) fn guard_saved_result(journal: &Journal, run: &Value) -> Result<()> {
    if run.get("startingCheckVersion").is_none() {
        return Ok(());
    }
    if run["startingCheckVersion"] != 1 {
        return fail(INCONSISTENT);
    }
    if !ordinary(&journal.file("starting-check-execution"), true, true)? {
        return Ok(());
    }
    let repo = run["repo"]
        .as_str()
        .ok_or_else(|| GatewayError(INCONSISTENT.into()))?;
    let seed = run["seed"]
        .as_str()
        .ok_or_else(|| GatewayError(INCONSISTENT.into()))?;
    let tree = Git::new(Path::new(repo)).run(&[
        "--no-replace-objects",
        "rev-parse",
        "--verify",
        &format!("{seed}^{{tree}}"),
    ])?;
    let commands = run["verificationPlan"]["checks"]
        .as_array()
        .ok_or_else(|| GatewayError(INCONSISTENT.into()))?
        .iter()
        .map(|command| {
            command
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| GatewayError(INCONSISTENT.into()))
        })
        .collect::<Result<Vec<_>>>()?;
    if matches!(
        replay(journal.events(), tree.trim(), &commands)?,
        Replay::Green | Replay::Proceed(_)
    ) {
        Ok(())
    } else {
        fail(INCONSISTENT)
    }
}

fn replay(events: &[Value], tree: &str, commands: &[String]) -> Result<Replay> {
    let mut verdict: Option<Value> = None;
    let mut answer = false;
    for (index, event) in events.iter().enumerate() {
        let kind = event["kind"].as_str().unwrap_or("");
        let gate = event["step"] == STEP;
        if !gate
            && (kind == "starting checks passed"
                || event["reason"] == FAILED
                || event["answerType"] == FAILED)
        {
            return fail(INCONSISTENT);
        }
        if gate && matches!(kind, "starting checks passed" | "waiting") {
            let failure = &event["failure"];
            let invalid_wait = kind == "waiting"
                && (event["reason"] != FAILED
                    || !event["seq"].is_u64()
                    || !failure["index"]
                        .as_u64()
                        .is_some_and(|index| index < commands.len() as u64)
                    || !failure["exitCode"].as_i64().is_some_and(|code| code != 0)
                    || question_from_failure(failure).as_deref() != event["question"].as_str()
                    || !event["question"].is_string());
            if verdict.is_some()
                || event["seq"].as_u64() != Some(index as u64 + 1)
                || event["tree"] != tree
                || event["commands"] != json!(commands)
                || invalid_wait
            {
                return fail(INCONSISTENT);
            }
            verdict = Some(event.clone());
        } else if gate && kind == "rerun" {
            let wait = verdict
                .as_ref()
                .ok_or_else(|| GatewayError(INCONSISTENT.into()))?;
            if answer
                || wait["kind"] != "waiting"
                || event["seq"].as_u64() != Some(index as u64 + 1)
                || event["answerType"] != FAILED
                || event["ownerAnswer"] != "proceed"
                || event["questionSeq"] != wait["seq"]
                || event["tree"] != tree
            {
                return fail(INCONSISTENT);
            }
            answer = true;
        } else if (kind == "intent"
            && (event["step"] == "write"
                || event["step"]
                    .as_str()
                    .is_some_and(|step| step.starts_with("write continue "))))
            || (kind == "writer turn started" && event["writerStep"] == "write")
            || (kind == "writer prepared" && event["step"] == "write")
        {
            let authorized = verdict
                .as_ref()
                .is_some_and(|row| row["kind"] == "starting checks passed" || answer);
            if !authorized {
                return fail(INCONSISTENT);
            }
        }
    }
    Ok(match verdict {
        None => Replay::Fresh,
        Some(row) if row["kind"] == "starting checks passed" => Replay::Green,
        Some(row) if answer => Replay::Proceed(row),
        Some(row) => Replay::Waiting(row),
    })
}

fn question_from_failure(failure: &Value) -> Option<String> {
    let command = failure["command"].as_str()?;
    let code = failure["exitCode"].as_i64()?;
    let diagnostic = failure["diagnostic"].as_str()?;
    let protected = failure["protectedPaths"]
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    if code == 0
        || diagnostic.len() > 2048
        || diagnostic.lines().count() > 8
        || diagnostic.contains('\0')
        || command.contains('\0')
        || protected.iter().any(|path| !patch::plain(path))
        || protected.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return None;
    }
    let mut question = format!("Starting checks failed: {command} (exit {code}).\n{diagnostic}");
    if !protected.is_empty() {
        question.push_str(&format!(
            "\nProtected paths mentioned: {}",
            protected.join(", ")
        ));
    }
    question.push_str(
        "\nReply proceed only if this package is meant to fix this failure, or close the run.",
    );
    Some(question)
}

impl Run {
    fn starting_wait(&mut self, waiting: &Value) -> Step<Vec<(String, Vec<u8>)>> {
        self.keep_claim = true;
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("stoppedAt".into(), json!(STEP));
        self.out
            .insert("question".into(), waiting["question"].clone());
        self.out.insert(
            "next".into(),
            json!(format!("Reply to run {} or close the run.", self.id)),
        );
        Err(Halt)
    }

    pub(in crate::code_package) fn starting_check_attachments(
        &mut self,
    ) -> Step<Vec<(String, Vec<u8>)>> {
        if self.levels.is_none() || self.verify_plan.checks.is_empty() {
            return Ok(vec![]);
        }
        let manifest = self
            .journal
            .read_value("run.json")
            .filter(Value::is_object)
            .ok_or_else(|| GatewayError(INCONSISTENT.into()));
        let manifest = self.infra(STEP, manifest)?;
        match manifest.get("startingCheckVersion") {
            None => return Ok(vec![]),
            Some(value) if *value == json!(1) => {}
            _ => return self.infra(STEP, fail(INCONSISTENT)),
        }
        let git = self.project.as_ref().unwrap_or(&self.git);
        let resolved = git
            .run(&[
                "--no-replace-objects",
                "rev-parse",
                "--verify",
                &format!("{}^{{tree}}", self.seed),
            ])
            .map_err(|_| GatewayError(INCONSISTENT.into()));
        let tree = self.infra(STEP, resolved)?.trim().to_string();
        let commands = self.verify_plan.checks.clone();
        let state = replay(self.journal.events(), &tree, &commands);
        match self.infra(STEP, state)? {
            Replay::Green => Ok(vec![]),
            Replay::Waiting(waiting) => self.starting_wait(&waiting),
            Replay::Proceed(waiting) => {
                if self.attempt("write") != 1
                    || self
                        .journal
                        .events()
                        .iter()
                        .any(|event| event["kind"] == "intent" && event["step"] == "write")
                {
                    Ok(vec![])
                } else {
                    Ok(vec![(
                        "starting-check-failure.txt".into(),
                        waiting["question"]
                            .as_str()
                            .unwrap_or("")
                            .as_bytes()
                            .to_vec(),
                    )])
                }
            }
            Replay::Fresh => self.starting_execute(&tree, &commands),
        }
    }

    fn starting_execute(
        &mut self,
        tree: &str,
        commands: &[String],
    ) -> Step<Vec<(String, Vec<u8>)>> {
        let outcome = self.starting_execute_inner(tree, commands);
        let (evidence, logs, places, frozen, checkouts) = self.infra(STEP, outcome)?;
        let failure =
            evidence
                .iter()
                .enumerate()
                .find_map(|(index, row)| match command_verdict(row) {
                    CommandVerdict::Failed(code) => Some((index, code)),
                    _ => None,
                });
        let Some((index, code)) = failure else {
            let result = self.journal.append(json!({ "kind": "starting checks passed", "step": STEP, "tree": tree, "commands": commands }));
            self.infra(STEP, result)?;
            cut("starting checks green");
            return Ok(vec![]);
        };
        let scrubber = Ok(self.bound_scrubber());
        let scrubber = self.infra(STEP, scrubber)?;
        let clean = |raw: &str| {
            let withheld: Vec<_> = scrubber.input_withholdings(raw).collect();
            let redacted = Scrubber::redact_lines(raw, &withheld);
            scrubber.text(&checks::sanitize(&redacted, &places), &places)
        };
        let raw = logs[index].as_ref().and_then(|(root, path)| {
            if safe_log_ancestry(&self.journal.dir, root, path) {
                checks::CheckBatch::read_starting_log(root, path)
            } else {
                None
            }
        });
        let screened = raw
            .as_deref()
            .map(&clean)
            .unwrap_or_else(|| "[log unavailable]".into());
        let diagnostic = leading_excerpt(&screened);
        let path_text = raw
            .as_deref()
            .map(|raw| {
                let withheld: Vec<_> = scrubber.input_withholdings(raw).collect();
                let redacted = Scrubber::redact_lines(raw, &withheld);
                leading_excerpt(&scrubber.text(&checks::sanitize(&redacted, &[]), &[]))
            })
            .unwrap_or_default();
        let protected = protected_mentions(&path_text, &self.args, &frozen, &checkouts);
        let display = clean(&commands[index]);
        let failure = json!({ "index": index, "command": display, "exitCode": code,
            "diagnostic": diagnostic, "protectedPaths": protected });
        let question =
            question_from_failure(&failure).ok_or_else(|| GatewayError(INCONSISTENT.into()));
        let question = self.infra(STEP, question)?;
        let row = json!({ "kind": "waiting", "step": STEP, "reason": FAILED, "tree": tree,
            "commands": commands, "question": question, "failure": failure });
        let result = self.journal.append(row.clone());
        self.infra(STEP, result)?;
        cut("starting checks red");
        self.starting_wait(&row)
    }

    fn starting_execute_inner(&mut self, tree: &str, commands: &[String]) -> Result<Execution> {
        let run = self
            .journal
            .read_value("run.json")
            .ok_or_else(|| GatewayError(INCONSISTENT.into()))?;
        let (credits, frozen) = preparation_credit(&self.journal, &run, tree)?;
        let outstanding: Vec<String> = commands
            .iter()
            .filter(|command| !credits.contains_key(*command))
            .cloned()
            .collect();
        let mut completed = Vec::new();
        let mut places = self.private_places();
        let mut checkouts = Vec::new();
        for (phase, _) in credits.values() {
            let paths = self.check_paths.recorded_check_paths(
                &self.journal,
                &format!("tests-first phase {phase}"),
                1,
                tree,
            )?;
            checkouts.push(paths[0].join("checkout").to_string_lossy().into_owned());
            places.extend(
                paths
                    .iter()
                    .map(|path| (path.to_string_lossy().into_owned(), "<check workspace>")),
            );
        }
        let logs_root = self
            .journal
            .file("starting-check-execution")
            .join("flows")
            .join(&self.id)
            .join("logs");
        let batch_logs = logs_root.join("starting-checks");
        if !outstanding.is_empty() {
            let binding = json!({ "workflow": "starting-check-execution", "runId": self.id,
                "repo": self.args.repo, "seed": self.seed, "tree": tree, "commands": outstanding });
            let mut private = private_journal(&mut self.journal, &binding)?;
            let lock = private.lock()?;
            private.load()?;
            let batch = checks::CheckBatch {
                step: STEP,
                round: 1,
                attempt: 1,
                tree,
                head: Some(&self.seed),
                logs: &batch_logs,
                limit: Duration::from_secs_f64(self.args.check_timeout_min * 60.0),
                environment: checks::CommandEnvironment {
                    repo: Some(Path::new(&self.args.repo)),
                    extra: Some(&self.verify_plan.project().env),
                },
                checks: (self.verify_plan.check_source, &outstanding),
                verify: (self.verify_plan.verify_source, &[]),
            };
            let git = self.project.as_ref().unwrap_or(&self.git);
            let (outcome, aliases) = batch.run_admitted(
                &self.cfg.home,
                &mut private,
                &self.check_paths,
                &self.verify_plan.project().cache,
                Some(&self.verify_plan),
                (&[], &[]),
                &[],
                |staging| git.checkout_for_checks(tree, staging),
            )?;
            if let Some(aliases) = aliases {
                checkouts.push(aliases[0].join("checkout").to_string_lossy().into_owned());
                places.extend(
                    aliases
                        .iter()
                        .map(|path| (path.to_string_lossy().into_owned(), "<check workspace>")),
                );
            }
            completed = match outcome {
                checks::CheckOutcome::Finished { evidence, .. } => evidence,
                checks::CheckOutcome::Unknown(why) => return fail(why),
            };
            drop(lock);
            if completed.len() != outstanding.len()
                || completed.iter().zip(&outstanding).any(|(row, command)| {
                    row["command"] != *command || row["source"] != self.verify_plan.check_source
                })
            {
                return fail(INCONSISTENT);
            }
        }
        let mut results = Vec::new();
        let mut logs = Vec::new();
        let mut executed = completed.into_iter();
        for command in commands {
            let (row, log) = if let Some((phase, row)) = credits.get(command) {
                let root = self.journal.file("tests-first-logs");
                (
                    row.clone(),
                    Some((
                        root.clone(),
                        root.join(phase.to_string()).join("tests-first-1.log"),
                    )),
                )
            } else {
                let row = executed
                    .next()
                    .ok_or_else(|| GatewayError(INCONSISTENT.into()))?;
                let log = row["log"]
                    .as_str()
                    .map(|path| (logs_root.clone(), PathBuf::from(path)));
                (row, log)
            };
            if command_verdict(&row) == CommandVerdict::Infrastructure {
                return fail("Starting checks did not settle with a command verdict.");
            }
            results.push(row);
            logs.push(log);
        }
        Ok((results, logs, places, frozen, checkouts))
    }
}

#[cfg(test)]
#[path = "starting_check_tests.rs"]
mod tests;

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn bash_drive_locations_must_be_under_the_recorded_checkout() {
        let args = args::parse(&json!({
            "label": "paths", "brief": "brief.md", "repo": env!("CARGO_MANIFEST_DIR"),
            "files": ["Cargo.toml"], "protect": ["check.cjs"]
        }))
        .unwrap();
        let checkouts = [format!("{}:/work/checkout", 'C')];
        let mentions = |line: &str| protected_mentions(line, &args, &[], &checkouts);
        assert_eq!(mentions("/c/work/checkout/check.cjs:1:1"), ["check.cjs"]);
        for unrelated in [
            "/d/work/checkout/check.cjs:1:1",
            "/c/work/checkout-other/check.cjs:1:1",
            "/other/c/work/checkout/check.cjs:1:1",
        ] {
            assert!(mentions(unrelated).is_empty(), "{unrelated}");
        }
    }
}
