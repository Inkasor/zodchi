//! Capture Git sources for design-brief. Models receive aliases, screened material, and actual cited lines.

use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use zodchi_core::config::Config;
use zodchi_core::job::{compose_prompt, LIMIT_PROMPT};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};
use zodchi_flow_engine::{
    args, checks, claims,
    git::Git,
    input_common::{self, places, Scrubber, Withholding},
    review_source::source_path,
};

const MAX_SOURCE: usize = LIMIT_PROMPT / 3;
const PRIVATE_PATH: &str = "[private path removed]";

enum SourceText {
    Screened(String),
    TooLarge(usize),
    Unavailable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Repository,
    Context,
}

pub(crate) struct Source {
    pub text: String,
    pub origin: Origin,
}

impl Source {
    pub fn context(text: String) -> Self {
        Self {
            text,
            origin: Origin::Context,
        }
    }
}

pub fn absolute(value: &Value, name: &str) -> Result<PathBuf> {
    value
        .as_str()
        .map(PathBuf::from)
        .filter(|path| {
            path.is_absolute()
                && !path
                    .components()
                    .any(|component| component == Component::ParentDir)
        })
        .ok_or_else(|| {
            GatewayError(format!(
                "{name} must be an absolute path without parent components."
            ))
        })
}

fn text_list(value: &Value, name: &str) -> Result<Vec<String>> {
    match value {
        Value::String(text) => Ok(vec![text.to_string()]),
        Value::Array(items) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(String::from)
                    .ok_or_else(|| GatewayError(format!("{name} contains non-text data.")))
            })
            .collect(),
        _ => fail(format!("{name} must be text or an array of text.")),
    }
}

pub fn capture(raw: &Value, cfg: &Config) -> Result<(Value, bool)> {
    let repos = text_list(&raw["repos"], "args.repos")?;
    if repos.is_empty() {
        return fail("Design brief needs at least one repository.");
    }
    let mut sources = Vec::new();
    let mut inventory = Vec::new();
    let mut oversized = BTreeMap::new();
    let public = raw["publicRepo"] == true;
    let allowed = allowed_words(&raw["allowPrivateWords"], public)?;
    let scrubber = input_common::Scrubber::new(cfg)?.allow_words(&allowed);
    for (index, value) in repos.iter().enumerate() {
        let root = absolute(&json!(value), "args.repos")?;
        let git = Git::new(&root);
        let top = git.run(&["rev-parse", "--show-toplevel"])?;
        if fs::canonicalize(top.trim())? != fs::canonicalize(&root)? {
            return fail("Each design source must be the top folder of a Git checkout.");
        }
        let id = format!("repo{}", index + 1);
        let head = git.rev("HEAD^{commit}")?;
        let paths = git.run(&["ls-tree", "-r", "--full-tree", "-l", "-z", &head])?;
        for (entry, file) in paths.split('\0').filter_map(|row| row.split_once('\t')) {
            if !entry.starts_with("100")
                || !source_path(file)
                || scrubber.private(file)
                || scrubber.answer_is_private(file)
            {
                continue;
            }
            let Some(size) = entry
                .split_ascii_whitespace()
                .nth(3)
                .and_then(|size| size.parse::<usize>().ok())
            else {
                continue;
            };
            let alias = format!("{id}/{file}");
            if size > MAX_SOURCE {
                oversized.insert(alias, size);
            } else {
                inventory.push(alias);
            }
        }
        sources.push(json!({ "id": id, "root": root, "head": head }));
    }
    let material = json!({
        "inventory": inventory, "sources": sources, "public": public,
        "allowPrivateWords": allowed, "oversized": oversized,
    });
    let captured = capture_task(raw, cfg, &material, &scrubber)?;
    finish_capture(material, captured)
}

fn finish_capture(mut material: Value, captured: CapturedTask) -> Result<(Value, bool)> {
    let CapturedTask {
        screened,
        locations,
        word_exception,
        rewrote_paths,
    } = captured;
    let screened_size = task_context_size(&screened);
    let restored_size = word_exception.as_ref().map(|snapshot| {
        snapshot["withWords"]["context"]
            .as_str()
            .expect("task context")
            .len()
    });
    if locations.is_empty()
        || (screened_size > LIMIT_PROMPT / 2
            && screened
                .get("taskProblem")
                .and_then(Value::as_str)
                .is_some_and(|problem| problem.starts_with("The goal and screened context need "))
            && restored_size.is_none_or(|size| size > LIMIT_PROMPT / 2))
    {
        if let Some(problem) = screened.get("taskProblem").and_then(Value::as_str) {
            return fail(problem);
        }
    } else {
        material["taskScreening"] = json!({ "locations": locations });
        material["taskScreening"]["screenedBytes"] = json!(screened_size);
        if let Some(approved) = word_exception {
            // Bind a future approval to this snapshot without storing its words or lines.
            material["taskScreening"]["wordApprovalSha256"] =
                json!(sha256_hex(approved.to_string()));
            material["taskScreening"]["restoredBytes"] = json!(restored_size);
            material["taskScreening"]["restoredTooLarge"] = json!(approved["withWords"]
                ["taskProblem"]
                .as_str()
                .is_some_and(|problem| problem.starts_with("The goal and screened context need ")));
        }
    }
    material
        .as_object_mut()
        .expect("pinned material")
        .extend(screened);
    Ok((material, rewrote_paths))
}

fn task_context_size(material: &Map<String, Value>) -> usize {
    material["context"].as_str().expect("task context").len()
}

struct CapturedTask {
    screened: Map<String, Value>,
    locations: Vec<String>,
    word_exception: Option<Value>,
    rewrote_paths: bool,
}

struct TaskDocument {
    alias: String,
    label: String,
    extract: bool,
    text: TaskText,
}

pub(crate) fn task_word_exception(
    raw: &Value,
    cfg: &Config,
    material: &Value,
) -> Result<Option<Value>> {
    let scrubber = scrubber(cfg, material)?;
    Ok(capture_task(raw, cfg, material, &scrubber)?.word_exception)
}

fn capture_task(
    raw: &Value,
    cfg: &Config,
    material: &Value,
    scrubber: &Scrubber,
) -> Result<CapturedTask> {
    let sources = material["sources"].as_array().expect("pinned sources");
    let inventory = material["inventory"].as_array().expect("pinned inventory");
    let public = material["public"] == true;
    let places = places(cfg, sources);
    let screen = |text: &str| clean(scrubber, text, &places, public);
    // Document labels must not reveal words even when the task permits an exception.
    let label_scrubber = input_common::Scrubber::new(cfg)?;
    let screen_label = |name: &str| {
        let label = clean(&label_scrubber, name, &places, public);
        let screened = label_scrubber
            .design_lines(&label)
            .map(|(line, reason)| reason.map_or(line, |reason| reason.marker()))
            .collect::<Vec<_>>()
            .join(" ");
        screened
    };
    let mut task = TaskScreening::new(scrubber, &places, public);
    let goal = raw["goal"]
        .as_str()
        .filter(|goal| !goal.trim().is_empty())
        .ok_or_else(|| GatewayError("Design brief needs args.goal.".into()))?;
    let goal = task.screen("goal", goal);
    let mut documents = Vec::new();
    for key in ["context", "template"] {
        if let Some(files) = raw.get(key) {
            for (index, value) in text_list(files, key)?.into_iter().enumerate() {
                let file = absolute(&json!(value), key)?;
                if !source_path(
                    file.file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or(""),
                ) || !fs::symlink_metadata(&file)?.file_type().is_file()
                {
                    return fail("A design input document must be a regular text file.");
                }
                let mut text = String::new();
                fs::File::open(&file)?
                    .take((MAX_SOURCE + 1) as u64)
                    .read_to_string(&mut text)?;
                if text.len() > MAX_SOURCE || text.contains('\0') {
                    return fail(
                        "A design input document is larger than the supported prompt material.",
                    );
                }
                let alias = format!("{key}-{}.md", index + 1);
                let text = task.screen(&alias, &text);
                let name = file
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("");
                let label = screen_label(name);
                documents.push(TaskDocument {
                    alias,
                    label,
                    extract: key == "context",
                    text,
                });
            }
        }
    }
    for source in sources {
        let alias = source["id"].as_str().unwrap_or("");
        for path in ["AGENTS.md", "CLAUDE.md"] {
            let name = format!("{alias}/{path}");
            if inventory
                .iter()
                .any(|file| file.as_str() == Some(name.as_str()))
            {
                if let SourceText::Screened(text) = read_source(sources, &name, &screen)? {
                    documents.push(TaskDocument {
                        label: screen_label(&name),
                        alias: name,
                        extract: false,
                        text: TaskText::same(text),
                    });
                }
            }
        }
    }
    let mut questions = Vec::new();
    if let Some(input_questions) = raw.get("questions") {
        let list = input_questions
            .as_array()
            .ok_or_else(|| GatewayError("args.questions is an array.".into()))?;
        if list.len() > 8 {
            return fail(
                "Design brief handles up to eight supplied questions in a single package.",
            );
        }
        for (index, question) in list.iter().enumerate() {
            let text = question
                .as_str()
                .or_else(|| question["question"].as_str())
                .filter(|text| !text.trim().is_empty())
                .ok_or_else(|| GatewayError("A design question needs nonempty text.".into()))?;
            let repo = match question.get("repo") {
                Some(value) => {
                    let wanted = value.as_str().ok_or_else(|| {
                        GatewayError("A question's repo is an absolute path.".into())
                    })?;
                    sources
                        .iter()
                        .find(|source| paths_equal(source["root"].as_str().unwrap_or(""), wanted))
                        .ok_or_else(|| {
                            GatewayError(
                                "A question refers to a repository outside args.repos.".into(),
                            )
                        })?
                }
                None => &sources[0],
            };
            let mut files = Vec::new();
            if let Some(hints) = question.get("files") {
                for hint in text_list(hints, "question.files")? {
                    let root = claims::norm(repo["root"].as_str().unwrap_or(""))?;
                    let name = args::rel(&root, &hint).map_err(GatewayError)?;
                    let alias = format!("{}/{name}", repo["id"].as_str().unwrap_or(""));
                    if let Some(bytes) = material["oversized"][&alias].as_u64() {
                        return fail(source_size_error(&alias, bytes as usize));
                    }
                    if !repository_alias(material, &alias)
                        || question_source(sources, &alias, &screen)?.is_none()
                    {
                        return fail(
                            "A question file is outside the available, screened Git source.",
                        );
                    }
                    if !files.contains(&alias) {
                        files.push(alias);
                    }
                }
            }
            questions.push((
                task.screen(&format!("questions[{}]", index + 1), text),
                files,
            ));
        }
    }
    let screened = task_material(&goal, &documents, &questions, false)?;
    let word_exception = if task.words.is_empty() {
        None
    } else {
        Some(json!({
            "allowPrivateWords": task.words,
            "withWords": task_material(&goal, &documents, &questions, true)?,
        }))
    };
    Ok(CapturedTask {
        screened,
        locations: task.locations,
        word_exception,
        rewrote_paths: task.rewrote_paths,
    })
}

struct TaskText {
    screened: String,
    with_words: Option<String>,
    affected: bool,
}

impl TaskText {
    fn same(screened: String) -> Self {
        Self {
            screened,
            with_words: None,
            affected: false,
        }
    }

    fn select(&self, allow: bool) -> &str {
        self.with_words
            .as_deref()
            .filter(|_| allow)
            .unwrap_or(&self.screened)
    }

    fn usable(&self, allow: bool) -> bool {
        !self.affected
            || self
                .select(allow)
                .lines()
                .map(str::trim)
                .any(|line| !line.is_empty() && !withheld_line(line))
    }
}

struct TaskScreening<'a> {
    scrubber: &'a Scrubber,
    places: &'a [(String, &'static str)],
    public: bool,
    locations: Vec<String>,
    words: BTreeSet<String>,
    rewrote_paths: bool,
}

impl<'a> TaskScreening<'a> {
    fn new(scrubber: &'a Scrubber, places: &'a [(String, &'static str)], public: bool) -> Self {
        Self {
            scrubber,
            places,
            public,
            locations: Vec::new(),
            words: BTreeSet::new(),
            rewrote_paths: false,
        }
    }

    fn screen(&mut self, name: &str, raw: &str) -> TaskText {
        let prior = self.locations.len();
        let paths =
            screen_public_paths(checks::screen_paths(raw.lines(), self.places), self.public);
        let mut screened = Vec::new();
        let mut with_words = Vec::new();
        for (index, ((line, reason), path_screened)) in self
            .scrubber
            .design_lines(raw)
            .zip(paths.split('\n'))
            .enumerate()
        {
            let location = index + 1;
            let (visible, allowed) =
                match (reason, line != path_screened, path_screened == PRIVATE_PATH) {
                    (Some(Withholding::PrivateWord), true, _) | (None, true, true) => {
                        self.locations
                            .push(format!("{name}:{location} (private-path)"));
                        (PRIVATE_PATH, PRIVATE_PATH)
                    }
                    (Some(reason), _, _) => {
                        self.locations
                            .push(format!("{name}:{location} ({})", reason.reason()));
                        let marker = reason.marker();
                        let allowed = if self.public && matches!(reason, Withholding::PrivateWord) {
                            self.words
                                .extend(self.scrubber.matching_words(line).map(String::from));
                            line
                        } else {
                            marker
                        };
                        (marker, allowed)
                    }
                    (None, rewritten, _) => {
                        self.rewrote_paths |= rewritten;
                        (path_screened, path_screened)
                    }
                };
            screened.push(visible);
            with_words.push(allowed);
        }
        TaskText {
            with_words: (screened != with_words).then(|| join_screened(with_words, self.public)),
            screened: join_screened(screened, self.public),
            affected: self.locations.len() != prior,
        }
    }
}

fn task_material(
    goal: &TaskText,
    documents: &[TaskDocument],
    questions: &[(TaskText, Vec<String>)],
    allow: bool,
) -> Result<Map<String, Value>> {
    let documents_for = |include_extracts| {
        documents
            .iter()
            .filter(|document| include_extracts || !document.extract)
            .map(|document| {
                (
                    document.alias.clone(),
                    document.text.select(allow).as_bytes().to_vec(),
                )
            })
            .collect::<Vec<_>>()
    };
    let context = compose_prompt(goal.select(allow), &documents_for(true))?;
    let extracts: BTreeMap<_, _> = documents
        .iter()
        .filter(|document| document.extract)
        .map(|document| (&document.alias, document.text.select(allow)))
        .collect();
    let research_context = if extracts.is_empty() {
        None
    } else {
        Some(compose_prompt(goal.select(allow), &documents_for(false))?)
    };
    let questions: Vec<_> = questions
        .iter()
        .filter(|(text, _)| text.usable(allow))
        .map(|(text, files)| json!({ "question": text.select(allow), "files": files }))
        .collect();
    let needs_plan = questions.is_empty()
        || questions
            .iter()
            .any(|question| question["files"].as_array().is_some_and(Vec::is_empty));
    let mut material = Map::from_iter([
        ("context".into(), json!(context)),
        ("researchContext".into(), json!(research_context)),
        ("extracts".into(), json!(extracts)),
        ("questions".into(), json!(questions)),
        ("needsPlan".into(), json!(needs_plan)),
    ]);
    let max_context = LIMIT_PROMPT / 2;
    if !goal.usable(allow) {
        material.insert("taskProblem".into(), json!("No goal remains after screening. Start a new design-brief run with a rephrased goal."));
    } else if context.len() > max_context {
        let goal_bytes = goal.select(allow).trim_end().len();
        let mut parts: Vec<_> = documents
            .iter()
            .map(|document| (document, document.text.select(allow).trim_end().len()))
            .collect();
        parts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.alias.cmp(&b.0.alias)));
        // compose_prompt includes trimmed text verbatim, plus attachment tags and newlines.
        let framing = context
            .len()
            .checked_sub(goal_bytes + parts.iter().map(|(_, bytes)| bytes).sum::<usize>())
            .ok_or_else(|| GatewayError("Cannot account for the composed context size.".into()))?;
        let mut problem = format!(
            "The goal and screened context need {} UTF-8 bytes (limit {max_context}). Shorten the goal or the input documents.\nGoal: {goal_bytes} bytes",
            context.len(),
        );
        for (document, bytes) in parts {
            problem.push_str(&format!(
                "\nDocument {}: {bytes} bytes",
                json!(document.label)
            ));
        }
        problem.push_str(&format!(
            "\nAttachment tags and separating newlines: {framing} bytes"
        ));
        material.insert("taskProblem".into(), json!(problem));
    }
    Ok(material)
}

fn allowed_words(value: &Value, public: bool) -> Result<Vec<String>> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let values = value.as_array().ok_or_else(|| {
        GatewayError("args.allowPrivateWords is an array of private-word entries.".into())
    })?;
    if public && !values.is_empty() {
        return fail("args.allowPrivateWords is available only for private design briefs.");
    }
    values
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty() && !text.contains(['\r', '\n', '\0']))
                .map(str::to_lowercase)
                .ok_or_else(|| {
                    GatewayError(
                        "args.allowPrivateWords requires nonempty, single-line entries.".into(),
                    )
                })
        })
        .collect()
}

pub(crate) fn scrubber(cfg: &Config, material: &Value) -> Result<input_common::Scrubber> {
    let allowed = allowed_words(&material["allowPrivateWords"], material["public"] == true)?;
    Ok(input_common::Scrubber::new(cfg)?.allow_words(&allowed))
}

fn paths_equal(a: &str, b: &str) -> bool {
    match (claims::norm(a), claims::norm(b)) {
        (Ok(a), Ok(b)) => claims::fold(&a, &a) == claims::fold(&a, &b),
        _ => false,
    }
}

pub fn public_path(line: &str) -> bool {
    line.contains("/Users/")
        || line.contains("/home/")
        || line.as_bytes().windows(3).any(|part| {
            part[0].is_ascii_alphabetic() && part[1] == b':' && matches!(part[2], b'/' | b'\\')
        })
}

pub fn clean(
    scrubber: &input_common::Scrubber,
    text: &str,
    places: &[(String, &str)],
    public: bool,
) -> String {
    trim_public_text(scrubber.text(text, places), public)
}

fn trim_public_text(text: String, public: bool) -> String {
    let mut screened = screen_public_paths(text, public);
    if public && screened.ends_with('\n') {
        screened.pop();
    }
    screened
}

fn screen_public_paths(screened: String, public: bool) -> String {
    if !public {
        return screened;
    }
    screened
        .split('\n')
        .map(|line| {
            if public_path(line) {
                PRIVATE_PATH
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn join_screened(mut lines: Vec<&str>, public: bool) -> String {
    if public && lines.last() == Some(&"") {
        lines.pop();
    }
    lines.join("\n")
}

fn withheld_line(line: &str) -> bool {
    line.starts_with("[private ")
        || matches!(line, checks::WITHHELD_LINE | checks::LEGACY_WITHHELD_LINE)
}

pub(crate) struct AnswerScreening<'a> {
    pub scrubber: &'a Scrubber,
    pub places: &'a [(String, &'static str)],
    pub public: bool,
    pub supplied: &'a BTreeSet<&'a str>,
    pub rejected: Vec<Value>,
}

impl AnswerScreening<'_> {
    fn is_supplied(&self, line: &str) -> bool {
        let line = line.trim();
        let quoted = line.strip_prefix("> ").map(str::trim_start).unwrap_or(line);
        self.supplied.contains(line)
            || self.supplied.contains(quoted)
            || quoted
                .strip_prefix('`')
                .and_then(|quote| quote.strip_suffix('`'))
                .is_some_and(|quote| self.supplied.contains(quote))
    }

    fn withholdings(&self, text: &str) -> Vec<(usize, &'static str)> {
        let paths =
            screen_public_paths(checks::screen_paths(text.lines(), self.places), self.public);
        self.scrubber
            .design_lines(text)
            .zip(paths.split('\n'))
            .enumerate()
            .filter_map(|(index, ((line, reason), path_screened))| {
                if self.is_supplied(line) {
                    return None;
                }
                reason
                    .map(|reason| reason.reason())
                    .or_else(|| (line != path_screened).then_some("private-path"))
                    .map(|reason| (index + 1, reason))
            })
            .collect()
    }

    pub fn keep_lines(&mut self, field: &str, text: &str) -> String {
        let mut omitted = self.withholdings(text).into_iter().peekable();
        let first_reason = omitted.peek().map(|(_, reason)| *reason);
        let kept: String = text
            .split_inclusive('\n')
            .enumerate()
            .filter_map(|(index, line)| {
                let number = index + 1;
                if let Some((_, reason)) = omitted.next_if(|(at, _)| *at == number) {
                    self.rejected
                        .push(json!({ "field": field, "line": number, "reason": reason }));
                    None
                } else {
                    Some(line)
                }
            })
            .collect();
        match (kept.is_empty(), first_reason) {
            (true, Some(reason)) => format!("[removed by screening: {reason}]"),
            _ => kept,
        }
    }

    fn reason(&self, text: &Value) -> Option<&'static str> {
        self.withholdings(text.as_str()?)
            .first()
            .map(|(_, reason)| *reason)
    }
}

fn read_source(
    sources: &[Value],
    name: &str,
    screen: &impl Fn(&str) -> String,
) -> Result<SourceText> {
    let Some((repo, file)) = name.split_once('/').filter(|(_, file)| source_path(file)) else {
        return Ok(SourceText::Unavailable);
    };
    let Some(source) = sources.iter().find(|source| source["id"] == repo) else {
        return Ok(SourceText::Unavailable);
    };
    let git = Git::new(Path::new(source["root"].as_str().unwrap_or("")));
    let Some(bytes) = git.show(source["head"].as_str().unwrap_or(""), file)? else {
        return Ok(SourceText::Unavailable);
    };
    if bytes.len() > MAX_SOURCE {
        return Ok(SourceText::TooLarge(bytes.len()));
    }
    if bytes.contains(&0) {
        return Ok(SourceText::Unavailable);
    }
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(SourceText::Unavailable);
    };
    Ok(SourceText::Screened(screen(text)))
}

fn question_source(
    sources: &[Value],
    name: &str,
    screen: &impl Fn(&str) -> String,
) -> Result<Option<String>> {
    match read_source(sources, name, screen)? {
        SourceText::Screened(text) => Ok(Some(text)),
        SourceText::Unavailable => Ok(None),
        SourceText::TooLarge(bytes) => fail(source_size_error(name, bytes)),
    }
}

fn source_size_error(name: &str, bytes: usize) -> String {
    format!("The question file {name} has {bytes} bytes (limit {MAX_SOURCE}). Select a smaller source or put a focused extract in args.context.")
}

pub(crate) fn repository_alias(material: &Value, alias: &str) -> bool {
    material["extracts"].get(alias).is_none()
        && (material["oversized"].get(alias).is_some()
            || material["inventory"]
                .as_array()
                .is_some_and(|files| files.iter().any(|file| file.as_str() == Some(alias))))
}

pub(crate) fn question_sources(
    cfg: &Config,
    material: &Value,
    question: &Value,
) -> Result<(BTreeMap<String, Source>, Vec<String>)> {
    let available = material["sources"].as_array().expect("pinned Git sources");
    let scrubber = scrubber(cfg, material)?;
    let places = places(cfg, available);
    let screen = |text: &str| {
        trim_public_text(
            scrubber.repository_text(text, &places),
            material["public"] == true,
        )
    };
    let mut sources = BTreeMap::new();
    let mut omitted = Vec::new();
    for file in text_list(&question["files"], "question.files")? {
        if let Some(extract) = material["extracts"][&file].as_str() {
            sources.insert(file, Source::context(extract.to_owned()));
            continue;
        }
        if let Some(bytes) = material["oversized"][&file].as_u64() {
            omitted.push(source_size_error(&file, bytes as usize));
            continue;
        }
        match read_source(available, &file, &screen)? {
            SourceText::Screened(text) => {
                sources.insert(
                    file,
                    Source {
                        text,
                        origin: Origin::Repository,
                    },
                );
            }
            SourceText::TooLarge(bytes) => omitted.push(source_size_error(&file, bytes)),
            SourceText::Unavailable => omitted.push(format!(
                "The question file {file} is unavailable as screened text."
            )),
        }
    }
    if sources.is_empty() || !omitted.is_empty() {
        for (file, value) in material["extracts"].as_object().into_iter().flatten() {
            if let Some(text) = value.as_str() {
                sources
                    .entry(file.clone())
                    .or_insert_with(|| Source::context(text.to_owned()));
            }
        }
    }
    Ok((sources, omitted))
}

pub(crate) fn retain_verified_facts(
    data: &mut Value,
    sources: &BTreeMap<String, Source>,
    screening: &AnswerScreening<'_>,
) -> std::result::Result<usize, String> {
    if !data["unknowns"]
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
    {
        return Err("The research response needs an array of unknowns.".into());
    }
    let Some(facts) = data["facts"].as_array_mut() else {
        return Err("The research response needs facts.".into());
    };
    let mut accepted = Vec::with_capacity(facts.len());
    let mut rejected = Vec::new();
    let mut repository_facts = 0;
    for (index, mut fact) in facts.drain(..).enumerate() {
        let claim_reason = screening.reason(&fact["claim"]);
        let verified = match cited_line(&fact, sources) {
            Ok(citation) => claim_reason.map_or(Ok(citation), Err),
            Err(citation_reason) => Err(claim_reason
                .or_else(|| screening.reason(&fact["quote"]))
                .or_else(|| screening.reason(&fact["file"]))
                .unwrap_or(citation_reason)),
        };
        match verified {
            Ok((line, origin)) => {
                if origin == Origin::Repository {
                    repository_facts += 1;
                }
                fact.as_object_mut()
                    .expect("verified fields")
                    .retain(|field, _| {
                        matches!(field.as_str(), "claim" | "file" | "line" | "quote")
                    });
                // This is the supplied line, even when the answer used a verbatim excerpt.
                fact["quote"] = json!(line);
                accepted.push(fact);
            }
            Err(reason) => rejected.push(json!({ "fact": index + 1, "reason": reason })),
        }
    }
    *facts = accepted;
    data.as_object_mut()
        .expect("validated fact response")
        .retain(|field, _| matches!(field.as_str(), "facts" | "unknowns"));
    if !rejected.is_empty() {
        data["rejectedFacts"] = json!(rejected);
    }
    Ok(repository_facts)
}

fn cited_line<'a>(
    fact: &Value,
    sources: &'a BTreeMap<String, Source>,
) -> std::result::Result<(&'a str, Origin), &'static str> {
    if fact["claim"]
        .as_str()
        .is_none_or(|claim| claim.trim().is_empty())
    {
        return Err("missing claim");
    }
    let source = fact["file"]
        .as_str()
        .and_then(|name| sources.get(name))
        .ok_or("source unavailable")?;
    let number = fact["line"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .filter(|n| *n > 0)
        .ok_or("invalid line number")?;
    let line = source
        .text
        .lines()
        .nth(number - 1)
        .map(str::trim)
        .ok_or("line unavailable")?;
    if withheld_line(line) {
        return Err("source line withheld");
    }
    let quote = fact["quote"]
        .as_str()
        .map(str::trim)
        .filter(|quote| !quote.is_empty())
        .ok_or("missing quote")?;
    if line.contains(quote) {
        return Ok((line, source.origin));
    }
    // The source attachment displays each line with its number before the text.
    let prefix = format!("{number} ");
    let excerpt = quote.strip_prefix(&prefix).unwrap_or(quote).trim_start();
    if !excerpt.is_empty()
        && (line.contains(excerpt) || line.contains(&excerpt.replace("\\`", "`")))
    {
        Ok((line, source.origin))
    } else {
        Err("quote does not match the stated line")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_scrubber() -> Scrubber {
        let config = Config {
            root: None,
            jobs_dir: None,
            home: std::env::temp_dir().join(format!(
                "zodchi-design-material-no-denylist-{}",
                std::process::id()
            )),
            roles_dir: PathBuf::new(),
            codex_bin: PathBuf::new(),
            accounts: Vec::new(),
            max_parallel_jobs: 1,
            standalone: false,
        };
        Scrubber::new(&config).expect("create screening fixture")
    }

    #[test]
    fn oversized_screened_task_is_refused_before_a_choice_and_breakdown_adds_up() {
        let scrubber = test_scrubber();
        let mut screening = TaskScreening::new(&scrubber, &[], false);
        let hidden = ["api", "_key", " = ", "\"fixture", "-value\""].concat();
        let goal = screening.screen("goal", &format!("Build a brief.\n{hidden}"));
        assert!(!screening.locations.is_empty());
        let large = format!("{}  \n", "a".repeat(LIMIT_PROMPT / 2));
        let small = "\u{e9} and notes \n";
        let documents = vec![
            TaskDocument {
                alias: "context-1.md".into(),
                label: "small.txt".into(),
                extract: true,
                text: TaskText::same(small.into()),
            },
            TaskDocument {
                alias: "template-1.md".into(),
                label: "large.txt".into(),
                extract: false,
                text: TaskText::same(large),
            },
        ];
        let screened = task_material(&goal, &documents, &[], false).unwrap();
        let total = task_context_size(&screened);
        let error = finish_capture(
            json!({}),
            CapturedTask {
                screened,
                locations: screening.locations,
                word_exception: None,
                rewrote_paths: false,
            },
        )
        .unwrap_err()
        .0;
        assert!(!error.contains(&hidden));
        assert!(error.contains(&format!(
            "need {total} UTF-8 bytes (limit {})",
            LIMIT_PROMPT / 2
        )));
        let lines: Vec<_> = error.lines().collect();
        assert!(lines[2].contains("large.txt"));
        assert!(lines[3].contains("small.txt"));
        let sum: usize = lines[1..]
            .iter()
            .map(|line| {
                line.rsplit_once(": ")
                    .unwrap()
                    .1
                    .strip_suffix(" bytes")
                    .unwrap()
                    .parse::<usize>()
                    .unwrap()
            })
            .sum();
        assert_eq!(sum, total);
        assert!(lines
            .last()
            .unwrap()
            .contains("Attachment tags and separating newlines"));
    }

    #[test]
    fn capture_preserves_a_fitting_word_variant_and_only_records_size_facts() {
        let limit = LIMIT_PROMPT / 2;
        for restored_fits in [true, false] {
            let filler = "x".repeat(limit - 10);
            let longer = format!("{filler}\n{}", "y".repeat(40));
            let shorter = format!("{filler}\nshort");
            let goal = TaskText {
                screened: if restored_fits {
                    longer.clone()
                } else {
                    shorter.clone()
                },
                with_words: Some(if restored_fits { shorter } else { longer }),
                affected: true,
            };
            let screened = task_material(&goal, &[], &[], false).unwrap();
            let restored = task_material(&goal, &[], &[], true).unwrap();
            let mut snapshot = json!({ "withWords": restored });
            let field = ["allow", "Private", "Words"].concat();
            snapshot[field] = json!([(["fix", "ture"].concat())]);
            let (material, _) = finish_capture(
                json!({}),
                CapturedTask {
                    screened,
                    locations: vec!["goal:2 (private-word)".into()],
                    word_exception: Some(snapshot.clone()),
                    rewrote_paths: false,
                },
            )
            .unwrap();
            assert_eq!(
                material["taskScreening"]["restoredTooLarge"],
                !restored_fits
            );
            assert_eq!(
                material["taskScreening"]["wordApprovalSha256"],
                sha256_hex(snapshot.to_string())
            );
            assert!(material["taskScreening"].get("withWords").is_none());
            assert!(material["taskScreening"].get("words").is_none());
            assert_eq!(material["taskProblem"].is_string(), restored_fits);
        }
    }

    #[test]
    fn capture_refuses_when_both_word_variants_are_too_large() {
        let filler = "x".repeat(LIMIT_PROMPT / 2);
        let goal = TaskText {
            screened: format!("{filler}\nscreened"),
            with_words: Some(format!("{filler}\nrestored")),
            affected: true,
        };
        let screened = task_material(&goal, &[], &[], false).unwrap();
        let restored = task_material(&goal, &[], &[], true).unwrap();
        let expected = screened["taskProblem"].as_str().unwrap().to_owned();
        let error = finish_capture(
            json!({}),
            CapturedTask {
                screened,
                locations: vec!["goal:2 (private-word)".into()],
                word_exception: Some(json!({ "withWords": restored })),
                rewrote_paths: false,
            },
        )
        .unwrap_err()
        .0;
        assert_eq!(error, expected);
    }

    #[test]
    fn no_goal_after_screening_still_waits_for_the_owner() {
        let goal = TaskText {
            screened: "[private line removed]".into(),
            with_words: None,
            affected: true,
        };
        let screened = task_material(&goal, &[], &[], false).unwrap();
        let (material, _) = finish_capture(
            json!({}),
            CapturedTask {
                screened,
                locations: vec!["goal:1 (private-word)".into()],
                word_exception: None,
                rewrote_paths: false,
            },
        )
        .unwrap();
        assert!(material["taskScreening"]["locations"].is_array());
        assert!(material["taskProblem"]
            .as_str()
            .unwrap()
            .starts_with("No goal remains"));
    }

    #[test]
    fn marker_words_alone_remain_in_task_and_answer() {
        let scrubber = test_scrubber();
        let supplied = BTreeSet::new();
        let mut task = TaskScreening::new(&scrubber, &[], false);
        let mut answer = AnswerScreening {
            scrubber: &scrubber,
            places: &[],
            public: false,
            supplied: &supplied,
            rejected: Vec::new(),
        };
        for word in [
            "password",
            "passwd",
            "secret",
            "token",
            "api_key",
            "apikey",
            "api-key",
            "authorization",
            "bearer",
            "private key",
            "credential",
            "cookie",
        ] {
            let line = format!("Review the {word} handling.");
            let screened = task.screen("goal", &line);
            assert_eq!(screened.screened, line);
            assert!(!screened.affected);
            assert_eq!(answer.keep_lines("summary", &line), line);
        }
        assert!(task.locations.is_empty());
        assert!(answer.rejected.is_empty());
    }

    #[test]
    fn sensitive_lines_are_withheld_and_empty_answers_are_explained() {
        let scrubber = test_scrubber();
        let supplied = BTreeSet::new();
        let mut task = TaskScreening::new(&scrubber, &[], false);
        let mut answer = AnswerScreening {
            scrubber: &scrubber,
            places: &[],
            public: false,
            supplied: &supplied,
            rejected: Vec::new(),
        };
        let assignment = concat!("api_key", " = ", "\"fixture-value\"");
        let url = concat!(
            "https://",
            "fixture-user:fixture-pass@",
            "example.invalid/path"
        );
        for (index, line) in [assignment, url].into_iter().enumerate() {
            let name = format!("field{}", index + 1);
            let screened = task.screen(&name, line);
            assert!(screened.affected);
            assert_ne!(screened.screened, line);
            assert_eq!(
                answer.keep_lines(&name, line),
                "[removed by screening: credential]"
            );
        }
        assert_eq!(
            task.locations,
            ["field1:1 (credential)", "field2:1 (credential)"]
        );
        assert_eq!(
            answer.rejected,
            vec![
                json!({"field": "field1", "line": 1, "reason": "credential"}),
                json!({"field": "field2", "line": 1, "reason": "credential"}),
            ]
        );

        let mixed = format!("Keep the first line.\n{assignment}\nKeep the last line.");
        assert_eq!(
            answer.keep_lines("mixed", &mixed),
            "Keep the first line.\nKeep the last line."
        );
        assert_eq!(
            answer.rejected.last(),
            Some(&json!({"field": "mixed", "line": 2, "reason": "credential"}))
        );
        assert_eq!(answer.keep_lines("empty", ""), "");
    }

    #[test]
    fn literal_comparison_shape_and_private_path_still_get_screened() {
        let scrubber = test_scrubber();
        let supplied = BTreeSet::new();
        let places = [(String::from("/fixture/workspace"), "<repo>")];
        let mut task = TaskScreening::new(&scrubber, &places, true);
        let mut answer = AnswerScreening {
            scrubber: &scrubber,
            places: &places,
            public: true,
            supplied: &supplied,
            rejected: Vec::new(),
        };
        let comparison = concat!("if token", " == ", "\"fixture-value\"");
        let shape = format!("{}{}", "sk-", "a".repeat(24));
        for line in [comparison, shape.as_str()] {
            assert!(task.screen("context", line).affected);
            assert_eq!(
                answer.keep_lines("detail", line),
                "[removed by screening: credential]"
            );
        }
        let path = ["Review ", "/Users/", "fixture/private.txt."].concat();
        assert_eq!(task.screen("context", &path).screened, PRIVATE_PATH);
        assert_eq!(
            answer.keep_lines("detail", &path),
            "[removed by screening: private-path]"
        );
        assert_eq!(
            answer.rejected.last(),
            Some(&json!({"field": "detail", "line": 1, "reason": "private-path"}))
        );
    }
}
