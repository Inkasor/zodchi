//! One question to the junior model through the official client of the same subscription.

use crate::find;
use crate::run::Reply;
use crate::sift;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use zodchi_contract::{
    budget, Answer, Client, Event, Failure, FailureKind, Fault, Limits, Parts, Request, Schema,
    Spent,
};
use zodchi_disk::Root;
use zodchi_provider_claude as claude;
use zodchi_provider_codex as codex;

/// The environment variable that names the model as `provider:model[:effort]`.
pub const VARIABLE: &str = "ZODCHI_COMMUNITY_MODEL";
/// One level of the default models: the extensions that ask for it and, for each client,
/// the model with its effort.
struct Level {
    role: &'static str,
    rank: u8,
    extensions: &'static [&'static str],
    codex: (&'static str, &'static str),
    claude: (&'static str, &'static str),
}

/// Simple, ordinary and strong. The ordinary level takes every language that is not listed.
static LEVELS: [Level; 3] = [
    Level {
        role: "simple",
        rank: 0,
        extensions: &[
            "js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "py", "pyi",
        ],
        codex: ("gpt-6-luna", "high"),
        claude: ("claude-haiku-5-5", "medium"),
    },
    Level {
        role: "ordinary",
        rank: 1,
        extensions: &[],
        codex: ("gpt-6.1-terra", "medium"),
        claude: ("claude-sonnet-5-6", "low"),
    },
    Level {
        role: "strong",
        rank: 2,
        extensions: &["bsl", "os"],
        codex: ("gpt-6.3-astra", "medium"),
        claude: ("claude-sonnet-5-6", "low"),
    },
];
/// The one step of the default choice, by the ranks of `LEVELS`: a first request above the
/// measure of the model of one takes that of the other for the same client, but only when the
/// lead named its files.
static WIDER: [u8; 2] = [0, 1];
/// Markup, styles, data and prose do not tell which level the task needs.
const IGNORED: [&str; 14] = [
    "html", "htm", "css", "scss", "json", "yaml", "yml", "toml", "xml", "svg", "md", "txt", "csv",
    "lock",
];
const INSTRUCTIONS: &str =
    "Answer with only the JSON that the text asks for. Never edit a file marked for reading only.";
/// The instructions of the search, which edits nothing.
const SEARCHING: &str = "Answer with only the JSON that the text asks for.";
/// The form of every answer, with only the keywords that both clients accept in strict mode.
const SCHEMA: &str = r#"{"type":"object","additionalProperties":false,"required":["edits","files"],"properties":{
"edits":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["file","start","end","lines"],"properties":{
"file":{"type":"string"},"start":{"type":"integer"},"end":{"type":"integer"},"lines":{"type":"array","items":{"type":"string"}}}}},
"files":{"type":"array","items":{"type":"string"}}}}"#;
/// The longest time of one answer.
const TIMEOUT: Duration = Duration::from_secs(900);
/// How often the watch looks at the flag of the user and at the clock.
const TICK: Duration = Duration::from_millis(20);
const LINE_LIMIT: usize = 16_777_216;
const TOTAL_LIMIT: usize = 67_108_864;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub provider: &'static str,
    pub model: String,
    pub effort: Option<String>,
}

impl Choice {
    fn new(provider: &'static str, model: &str, effort: Option<&str>) -> Self {
        Self {
            provider,
            model: model.to_owned(),
            effort: effort.map(str::to_owned),
        }
    }
}

/// The model to which the step of `WIDER` leads from `choice`, if it starts there, and what
/// the answer says of a run that took the step.
pub(crate) fn wider(choice: &Choice) -> Option<(Choice, &'static str)> {
    let found = |rank: u8| LEVELS.iter().find(|level| level.rank == rank);
    let [from, to] = WIDER.map(found);
    let (from, to) = (from?, to?);
    let (start, (model, effort), why) = match choice.provider {
        "claude" => (
            from.claude.0,
            to.claude,
            "The files do not fit Haiku's window.",
        ),
        "codex" => (from.codex.0, to.codex, "The files do not fit Luna's limit."),
        _ => return None,
    };
    let starts = choice.model == start;
    starts.then(|| (Choice::new(choice.provider, model, Some(effort)), why))
}

/// The highest level among the files; the ordinary one when no file counts.
fn level(paths: &[&str]) -> &'static Level {
    let [simple, ordinary, strong] = &LEVELS;
    let levels = paths.iter().filter_map(|path| {
        let extension = Path::new(path).extension()?.to_string_lossy();
        let extension = extension.to_ascii_lowercase();
        let listed = |level: &Level| level.extensions.contains(&extension.as_str());
        if IGNORED.contains(&extension.as_str()) {
            None
        } else if listed(strong) {
            Some(strong)
        } else if listed(simple) {
            Some(simple)
        } else {
            Some(ordinary)
        }
    });
    levels.max_by_key(|level| level.rank).unwrap_or(ordinary)
}

/// Saved overrides only; an absent role keeps its client default.
pub type Settings = BTreeMap<String, String>;

pub fn roles() -> impl Iterator<Item = &'static str> {
    std::iter::once("search").chain(LEVELS.iter().map(|level| level.role))
}

pub fn edit_role(paths: &[&str]) -> &'static str {
    level(paths).role
}

fn role_level(role: &str) -> Result<&'static Level, String> {
    let [simple, _, _] = &LEVELS;
    if role == "search" {
        return Ok(simple);
    }
    LEVELS
        .iter()
        .find(|level| level.role == role)
        .ok_or_else(|| format!("Unknown model role: {role:?}"))
}

/// Reject the whole settings file if even an unused override is invalid.
pub fn settings(text: &str) -> Result<Settings, String> {
    let value = zodchi_json::any(text, text.len()).map_err(|error| error.to_string())?;
    let object = value
        .as_object()
        .ok_or("Expected a model settings object")?;
    let mut saved = Settings::new();
    for (role, value) in object {
        role_level(role)?;
        let spec = value
            .as_str()
            .ok_or_else(|| format!("Expected a model string for {role}"))?;
        parse_choice(spec).map_err(|error| format!("{role}: {error}"))?;
        saved.insert(role.clone(), spec.to_owned());
    }
    Ok(saved)
}

/// The source records an explicit selection even when it matches the default.
pub fn route(
    role: &str,
    model: Option<&str>,
    saved: &Settings,
    claude_code: Option<&str>,
) -> Result<(Choice, &'static str), String> {
    let level = role_level(role)?;
    if model.is_some() {
        return Ok((at_level(model, claude_code, level)?, "environment"));
    }
    if let Some(spec) = saved.get(role) {
        return Ok((parse_choice(spec)?, "settings"));
    }
    Ok((at_level(None, claude_code, level)?, "default"))
}

/// Distinct built-in choices in the same syntax as an override.
pub fn built_ins() -> Vec<String> {
    let mut choices = Vec::new();
    for level in &LEVELS {
        for (provider, (model, effort)) in [("codex", level.codex), ("claude", level.claude)] {
            let spec = format!("{provider}:{model}:{effort}");
            if !choices.contains(&spec) {
                choices.push(spec);
            }
        }
    }
    choices
}

/// The choice for the values of `ZODCHI_COMMUNITY_MODEL` and `CLAUDECODE` and the sent files.
pub fn choice(
    model: Option<&str>,
    claude_code: Option<&str>,
    paths: &[&str],
) -> Result<Choice, String> {
    at_level(model, claude_code, level(paths))
}

/// The choice of the search: the simple level for every language, or the model of the variable.
pub fn search_choice(model: Option<&str>, claude_code: Option<&str>) -> Result<Choice, String> {
    let [simple, _, _] = &LEVELS;
    at_level(model, claude_code, simple)
}

/// The model of the variable, or without it that of `level` for the client.
fn at_level(
    model: Option<&str>,
    claude_code: Option<&str>,
    level: &Level,
) -> Result<Choice, String> {
    let Some(value) = model else {
        let (provider, (model, effort)) = if claude_code.is_some_and(|value| !value.is_empty()) {
            ("claude", level.claude)
        } else {
            ("codex", level.codex)
        };
        return Ok(Choice::new(provider, model, Some(effort)));
    };
    parse_choice(value).map_err(|error| format!("{VARIABLE}: {error}"))
}

/// Shared syntax for the environment, saved overrides and command-line values.
pub fn parse_choice(value: &str) -> Result<Choice, String> {
    let refusal = || "Expected codex:model[:effort] or claude:model[:effort]".to_owned();
    let valid = |part: &str| {
        !part.is_empty()
            && !part.starts_with('-')
            && !part.chars().any(|c| c.is_whitespace() || c.is_control())
    };
    let mut parts = value.split(':');
    let provider = match parts.next() {
        Some("codex") => "codex",
        Some("claude") => "claude",
        _ => return Err(refusal()),
    };
    let model = parts
        .next()
        .filter(|part| valid(part))
        .ok_or_else(refusal)?;
    let effort = parts.next();
    if effort.is_some_and(|part| !valid(part)) || parts.next().is_some() {
        return Err(refusal());
    }
    Ok(Choice::new(provider, model, effort))
}

/// The only request of a question: no web, no images, the text as the varying part.
/// It is built for a text of any length, so that the caller can measure it against `window`.
pub fn request(choice: &Choice, text: &str, window: usize) -> Result<Request, String> {
    built(choice, (INSTRUCTIONS, SCHEMA), text, window)
}

/// The only request of the search: the question about the outline, with the form of its answer.
pub fn search_request(
    choice: &Choice,
    task: &str,
    outline: &str,
    window: usize,
) -> Result<Request, String> {
    let text = find::question(task, outline);
    built(choice, (SEARCHING, find::SCHEMA), &text, window)
}

/// The request that comes before it in a project too large for one outline: the question about
/// the words to search for, with the form of its answer.
pub fn words_request(
    choice: &Choice,
    task: &str,
    paths: &[&str],
    window: usize,
) -> Result<Request, String> {
    let text = sift::question(task, paths);
    built(choice, (SEARCHING, sift::SCHEMA), &text, window)
}

/// The request of the question about the routines of all large modules together, built like that
/// of the search: the caller takes `search_choice` and measures it before it is sent.
pub fn routines_request(
    choice: &Choice,
    task: &str,
    large: &[find::Large<'_>],
    window: usize,
) -> Result<Request, String> {
    let text = find::routines_question(task, large);
    built(choice, (SEARCHING, find::ROUTINES_SCHEMA), &text, window)
}

fn built(
    choice: &Choice,
    (instructions, schema): (&str, &str),
    text: &str,
    window: usize,
) -> Result<Request, String> {
    let schema = Schema::parse(schema).map_err(faulted)?;
    let parts = Parts {
        provider: choice.provider.to_owned(),
        model: choice.model.clone(),
        effort: choice.effort.clone(),
        fast: false,
        web: false,
        instructions: instructions.to_owned(),
        constant: String::new(),
        varying: text.to_owned(),
        schema: Some(schema),
        images: Vec::new(),
        timeout: TIMEOUT,
    };
    let limits = Limits {
        text: instructions.len().saturating_add(text.len()),
        images: 0,
        image_bytes: 0,
        timeout: TIMEOUT,
    };
    let mut request = Request::new(parts, limits).map_err(faulted)?;
    request.window = window;
    Ok(request)
}

/// The measure of Community: two fifths of the bytes of all parts of the request, rounded up,
/// and 256 more. That of the shared contract counts a Russian letter as two tokens.
pub fn estimate(request: &Request) -> usize {
    let parts = request.parts();
    let schema = parts.schema.as_ref();
    let sizes = [
        parts.instructions.len(),
        parts.constant.len(),
        parts.varying.len(),
        schema.map_or(0, |schema| schema.text().len()),
    ];
    let total = sizes.into_iter().fold(0, usize::saturating_add);
    total.saturating_mul(2).div_ceil(5).saturating_add(256)
}

fn faulted(fault: Fault) -> String {
    format!("{}: {}. {}", fault.place, fault.reason, fault.next)
}

fn told(failure: &Failure) -> String {
    format!("{}: {}. {}", failure.place, failure.reason, failure.next)
}

/// What a run learns from a call. An unknown payment is a reply, so that nothing repeats it.
pub fn reply(provider: &str, result: Result<Answer, Failure>) -> Result<Reply, String> {
    match result {
        Ok(answer) => {
            let input = answer.usage.context_input(provider);
            let output = answer.usage.output;
            Ok(Reply {
                text: answer.text,
                input: input.unwrap_or_default(),
                output: output.unwrap_or_default(),
                cached: answer.usage.cached,
                spent: input
                    .zip(output)
                    .and_then(|(input, output)| input.checked_add(output)),
            })
        }
        Err(failure) => match failure.spent {
            Spent::No => Err(told(&failure)),
            Spent::Yes => Err(format!("the call was paid; {}", told(&failure))),
            Spent::Unknown => Ok(Reply {
                text: String::new(),
                input: 0,
                output: 0,
                cached: None,
                spent: None,
            }),
        },
    }
}

fn system() -> codex::System {
    let arm64 = cfg!(target_arch = "aarch64");
    if cfg!(windows) {
        codex::System::Windows { arm64 }
    } else if cfg!(target_os = "macos") {
        codex::System::Darwin { arm64 }
    } else {
        codex::System::Linux { arm64 }
    }
}

/// The Codex client found in the PATH folders.
pub fn codex_path(path: &[PathBuf]) -> Result<PathBuf, String> {
    codex::find(None, path, system()).map_err(|failure| told(&failure))
}

/// Whether the PATH folders hold the client of Claude and none of Codex.
pub fn only_claude(path: &[PathBuf]) -> bool {
    codex_path(path).is_err() && claude::find(None, path, cfg!(windows)).is_ok()
}

/// The adapter can represent more than an edit session. Check both the opening
/// request (which selects client tools) and what the caller actually sends.
struct EditClient<'a> {
    provider: &'a str,
    inner: &'a mut dyn Client,
}

fn compatible(provider: &str, request: &Request) -> bool {
    let parts = request.parts();
    matches!(provider, "claude" | "codex")
        && parts.provider == provider
        && !parts.web
        && parts.images.is_empty()
        && !request.generates_image()
}

fn unsupported() -> Failure {
    Failure {
        kind: FailureKind::Unsupported,
        place: "edit session".into(),
        reason: "Incompatible request for this text-only session".into(),
        next: "Use a text request for the selected client without web tools".into(),
        spent: Spent::No,
        usage: None,
    }
}

impl Client for EditClient<'_> {
    fn window(&self, provider: &str, model: &str) -> usize {
        self.inner.window(provider, model)
    }

    fn occupied(&self) -> usize {
        self.inner.occupied()
    }

    fn ask(
        &mut self,
        request: &Request,
        cancel: &AtomicBool,
        note: &mut dyn FnMut(Event),
    ) -> Result<Answer, Failure> {
        if !compatible(self.provider, request) {
            return Err(unsupported());
        }
        self.inner.ask(request, cancel, note)
    }
}

/// One conversation of the official client, opened for `first` and closed after `body`.
/// `cancel` stops the client and its process: a watched run passes `Watch::flag`.
#[allow(clippy::result_large_err)]
pub fn session<T>(
    provider: &str,
    first: &Request,
    cwd: &Root,
    path: &[PathBuf],
    cancel: &AtomicBool,
    body: impl FnOnce(&mut dyn Client) -> T,
) -> Result<T, Failure> {
    if !compatible(provider, first) {
        return Err(unsupported());
    }
    let body = |inner: &mut dyn Client| body(&mut EditClient { provider, inner });
    if provider == "claude" {
        let program = claude::find(None, path, cfg!(windows))?;
        claude::session(&program, cwd, first, cancel, body)
    } else {
        let program = codex::find(None, path, system())?;
        let setup = codex::Setup {
            cwd: cwd.path().to_path_buf(),
            web: false,
            line: LINE_LIMIT,
            total: TOTAL_LIMIT,
        };
        // The process outlives all the answers and the checks between them.
        let limits = zodchi_proc::Limits {
            time: Duration::MAX,
            stdout: TOTAL_LIMIT,
            stderr: 65_536,
            queue: TOTAL_LIMIT,
        };
        codex::session(&program, setup, limits, cancel, body)
    }
}

/// The longest silence and the longest total time of one answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Patience {
    pub quiet: Duration,
    pub total: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            quiet: Duration::from_secs(180),
            total: TIMEOUT,
        }
    }
}

/// What ended a wait: the user or one of the two limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    Cancelled,
    Silent,
    Overdue,
}

struct Wait {
    /// The start and the last event of what is awaited; none between the answers.
    times: Option<(Instant, Instant)>,
    /// The first stop; it stays for the whole session.
    halt: Option<Halt>,
    /// The payment of the last failed call, and whether its client cannot serve at all.
    failed: Option<(Spent, bool)>,
    /// The total time of every wait counts from the start of the watch.
    carried: bool,
}

/// The watch of one session.
pub struct Watch<'a> {
    cancel: &'a AtomicBool,
    patience: Patience,
    began: Instant,
    stop: AtomicBool,
    wait: Mutex<Wait>,
}

impl Watch<'_> {
    /// The flag of the session: set by the user and by patience.
    pub fn flag(&self) -> &AtomicBool {
        &self.stop
    }

    pub fn halted(&self) -> Option<Halt> {
        self.lock().halt
    }

    /// The payment of the last failed call, and whether its client is missing, not signed
    /// in or at its limit.
    pub fn failed(&self) -> Option<(Spent, bool)> {
        self.lock().failed
    }

    /// The stop in words that are safe to show.
    pub fn reason(&self, halt: Halt) -> String {
        let Patience { quiet, total } = self.patience;
        match halt {
            Halt::Cancelled => "the call was cancelled by the user".to_owned(),
            Halt::Silent => format!("the call was stopped: no event of the client for {quiet:?}"),
            Halt::Overdue => format!("the call was stopped: the answer took over {total:?} in all"),
        }
    }

    /// From now on the total time of every wait counts from the start of the watch, so that
    /// a search and the edit after it share one time limit.
    pub fn carry(&self) {
        self.lock().carried = true;
    }

    /// Starts a wait: for an answer, or for one more session to open.
    pub fn begin(&self) {
        let now = Instant::now();
        let mut wait = self.lock();
        let start = if wait.carried { self.began } else { now };
        wait.times = Some((start, now));
        drop(wait);
        self.tick();
    }

    /// Asks one question of the session and times its answer.
    pub fn ask(
        &self,
        provider: &str,
        client: &mut dyn Client,
        request: &Request,
    ) -> Result<Reply, String> {
        // The wait that ends here, then the new one: a carried total may be over already.
        self.tick();
        self.begin();
        if let Some(halt) = self.halted() {
            return Err(format!("{}; no call was made", self.reason(halt)));
        }
        let result = client.ask(request, &self.stop, &mut |_| {
            if let Some((_, heard)) = &mut self.lock().times {
                *heard = Instant::now();
            }
        });
        self.lock().times = None;
        self.ended(provider, result)
    }

    /// The reply of a wait. After a stop only a failure with `Spent::No` is known to be unpaid.
    pub fn ended(&self, provider: &str, result: Result<Answer, Failure>) -> Result<Reply, String> {
        if let Err(failure) = &result {
            // The words of the reply do not keep these.
            let unable = matches!(
                failure.kind,
                FailureKind::Missing | FailureKind::Auth | FailureKind::Limited
            );
            self.lock().failed = Some((failure.spent, unable));
        }
        match (self.halted(), result) {
            (Some(halt), Err(failure)) if failure.spent == Spent::No => {
                Err(format!("{}; {}", self.reason(halt), told(&failure)))
            }
            (Some(_), Err(failure)) => {
                let spent = Spent::Unknown;
                reply(provider, Err(Failure { spent, ..failure }))
            }
            (_, result) => reply(provider, result),
        }
    }

    fn tick(&self) {
        let mut wait = self.lock();
        let halt = match wait.times {
            _ if self.cancel.load(Ordering::SeqCst) => Halt::Cancelled,
            Some((start, _)) if start.elapsed() >= self.patience.total => Halt::Overdue,
            Some((_, heard)) if heard.elapsed() >= self.patience.quiet => Halt::Silent,
            _ => return,
        };
        wait.halt.get_or_insert(halt);
        self.stop.store(true, Ordering::SeqCst);
    }

    fn lock(&self) -> MutexGuard<'_, Wait> {
        self.wait.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs `body` beside an independent watch of the flag of the user and of the patience.
/// The first wait begins at once, so that it also covers the opening of the session.
pub fn watched<T>(patience: Patience, cancel: &AtomicBool, body: impl FnOnce(&Watch) -> T) -> T {
    let now = Instant::now();
    let watch = Watch {
        cancel,
        patience,
        began: now,
        stop: AtomicBool::new(false),
        wait: Mutex::new(Wait {
            times: Some((now, now)),
            halt: None,
            failed: None,
            carried: false,
        }),
    };
    watch.tick();
    thread::scope(|scope| {
        // Dropping `done` wakes the watch at once, also when `body` panics.
        let (done, ended) = mpsc::channel::<()>();
        let seen = &watch;
        scope.spawn(move || {
            while ended.recv_timeout(TICK) == Err(RecvTimeoutError::Timeout) {
                seen.tick();
            }
        });
        let result = body(&watch);
        drop(done);
        result
    })
}

/// Asks once in one session and never retries. `cwd` is a neutral folder outside the project.
pub fn ask(
    choice: &Choice,
    text: &str,
    window: usize,
    cwd: &Root,
    path: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<Reply, String> {
    let request = request(choice, text, window)?;
    let (estimate, allowed) = (estimate(&request), budget(window));
    if estimate > allowed {
        return Err(format!(
            "text: about {estimate} tokens, more than the allowed {allowed}, no call was made. Shorten the request"
        ));
    }
    let provider = choice.provider;
    watched(Patience::default(), cancel, |watch| {
        let mut heard = None;
        let closed = session(provider, &request, cwd, path, watch.flag(), |client| {
            heard = Some(watch.ask(provider, client, &request));
        });
        // An answer already delivered outlives a fault of the closing.
        match (heard, closed) {
            (Some(result), _) => result,
            (None, Err(failure)) => watch.ended(provider, Err(failure)),
            (None, Ok(())) => Err("the session closed before the question".to_owned()),
        }
    })
}
