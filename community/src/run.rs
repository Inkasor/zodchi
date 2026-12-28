//! One checked edit: ask, apply, write, check; a correctable failure goes back to its author.

use crate::ask::{answered, sized_after, Prepared, Refusal, LOOK};
use crate::edits::{apply, Changed, Rejected};
use crate::hunks::draft;
use crate::model::{choice, Choice};
use crate::window::Window;

/// One reply of the junior model; no `spent` means that the payment is unknown.
#[derive(Clone, Debug)]
pub struct Reply {
    pub text: String,
    pub input: u64,
    pub output: u64,
    /// The input tokens read from the cache, when the client says it.
    pub cached: Option<u64>,
    pub spent: Option<u64>,
}

/// The sum over the calls of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Calls {
    pub count: usize,
    pub input: u64,
    /// None as soon as one counted call does not say it.
    pub cached: Option<u64>,
    pub output: u64,
}

impl Default for Calls {
    fn default() -> Self {
        Self {
            count: 0,
            input: 0,
            cached: Some(0),
            output: 0,
        }
    }
}

impl Calls {
    /// Adds one asked call, of the edit or of the search; a failed one says nothing about its
    /// tokens.
    pub(crate) fn add(&mut self, reply: Option<&Reply>) {
        let (input, output) = reply.map_or((0, 0), |reply| (reply.input, reply.output));
        let cached = reply.and_then(|reply| reply.cached);
        self.count = self.count.saturating_add(1);
        self.input = self.input.saturating_add(input);
        self.cached = self
            .cached
            .zip(cached)
            .map(|(sum, cached)| sum.saturating_add(cached));
        self.output = self.output.saturating_add(output);
    }
}

#[derive(Clone, Debug)]
pub enum Outcome {
    Passed,
    /// `finished` is false for a check that its time limit stopped.
    Failed {
        name: String,
        output: String,
        finished: bool,
    },
    Unstarted(String),
}

/// Everything outside this crate that one edit needs.
pub trait World {
    /// The next turn of the one conversation of the run: `text` is only what is new.
    fn ask(&mut self, text: &str) -> Result<Reply, String>;
    fn write(&mut self, files: &[Changed]) -> Result<(), String>;
    /// Release the backup only after the checks and the final cancellation test.
    fn accept(&mut self) -> Result<(), String> {
        Ok(())
    }
    /// Puts back the old texts, also after a write that failed halfway.
    fn restore(&mut self, files: &[Changed]) -> Result<(), String>;
    /// The edits that a failed restore verifiably left in the files.
    fn residual(&mut self) -> &[Changed] {
        &[]
    }
    /// Record only checks that ran and passed. An empty list cannot justify an edit.
    fn check(&mut self, ran: &mut Vec<String>) -> Outcome;
    fn cancelled(&mut self) -> bool;
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most answers of the model that are asked for, the first included.
    pub attempts: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Route {
    #[default]
    Direct,
    Delegated,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub route: Route,
    /// How many answers of the model were asked for.
    pub attempts: usize,
    /// The sum over the whole run; none when a payment is unknown.
    pub spent: Option<Calls>,
    /// What the files hold: "changed", "unchanged" or "partly restored".
    pub state: &'static str,
    pub changed: Vec<Changed>,
    /// The checks that passed in the last attempt.
    pub checks: Vec<String>,
    /// The check of the last attempt that finished with a failure.
    pub failed: Option<String>,
    pub failure: Option<Refusal>,
    /// The last placed edit of a failed run as a patch, or why there is none; none also when
    /// not everything was put back.
    pub draft: Option<Result<String, &'static str>>,
}

impl Default for Report {
    fn default() -> Self {
        Self {
            route: Route::default(),
            attempts: 0,
            state: "unchanged",
            spent: Some(Calls::default()),
            changed: Vec::new(),
            checks: Vec::new(),
            failed: None,
            failure: None,
            draft: None,
        }
    }
}

const CUT: &str = "... the diff is cut";

/// The changes as a unified diff without context: at most `limit` lines, the cut marker included.
pub fn diff(changed: &[Changed], limit: usize) -> String {
    let mut lines: Vec<String> = changed
        .iter()
        .filter(|file| !file.changes.is_empty())
        .flat_map(hunk)
        .take(limit.saturating_add(1))
        .collect();
    if lines.len() > limit {
        lines.truncate(limit.saturating_sub(1));
        if limit > 0 {
            lines.push(CUT.to_owned());
        }
    }
    lines.join("\n")
}

/// The headers of a file and one hunk for each of its changes.
fn hunk(file: &Changed) -> Vec<String> {
    let mut lines = vec![
        format!("--- a/{}", file.path),
        format!("+++ b/{}", file.path),
    ];
    // An empty range is named by the line before it.
    let start = |first: usize, count: usize| first.saturating_sub(usize::from(count == 0));
    for change in &file.changes {
        let (removed, added) = (change.removed.len(), change.added.len());
        lines.push(format!(
            "@@ -{},{removed} +{},{added} @@",
            start(change.old_start, removed),
            start(change.new_start, added)
        ));
        lines.extend(change.removed.iter().map(|line| format!("-{line}")));
        lines.extend(change.added.iter().map(|line| format!("+{line}")));
    }
    lines
}

type Fail = (bool, Refusal);

fn stop(place: &str, reason: &str, next: &str) -> Fail {
    (false, Refusal::new(place, reason, next))
}

fn cancelled() -> Fail {
    stop("cancelled", "the run was cancelled", "ask again")
}

// The next steps of the lead after a run that ended.

/// After an answer or a failure that came twice, and after the last attempt.
const OWN: &str =
    "the files are put back; do the task yourself from the named failure and send it through patch";
/// Takes the place of `OWN` when the run has a draft of its edit.
const DRAFTED: &str = "the files are put back; take the draft from the field draft, correct the named failure and send it through patch";
/// After a failed check of the lead's own patch.
const CORRECT: &str =
    "the files are put back; correct the named failure and send the whole patch again";
const PAYMENT: &str =
    "do not run do again; tell the user that a call may have been paid and ask how to go on";
/// After a check that could not start, also before anything is written.
pub(crate) const UNSTARTED: &str =
    "nothing is wrong with the edit; install what the reason names and do not repeat before that";
/// After a restore that failed; it goes before any other advice.
const INSPECT: &str = "stop and look at each named file before any other step";

/// Counts one asked call in `spent` and refuses a failed one and one with an unknown payment,
/// after which `spent` stays unknown.
pub(crate) fn counted(
    spent: &mut Option<Calls>,
    reply: Result<Reply, String>,
) -> Result<Reply, Refusal> {
    if let Some(calls) = spent {
        calls.add(reply.as_ref().ok());
    }
    let reply = reply.map_err(|reason| Refusal::new("model", &reason, "check the model"))?;
    if reply.spent.is_none() {
        *spent = None;
        return Err(Refusal::new("payment", "the payment is unknown", PAYMENT));
    }
    Ok(reply)
}

/// The model lacks files: the request ends and the next one is told what to send.
fn missing(shown: &Prepared, names: &[String]) -> Fail {
    let sent = shown.order.iter().chain(names);
    let all: Vec<&str> = sent.map(String::as_str).collect();
    let reason = format!(
        "the model needs files that it was not shown: {}",
        names.join(", ")
    );
    let next = format!("run do again with --files {}", all.join(" "));
    stop("files", &reason, &next)
}

/// `delegate_within` for the default model outside Claude Code and its built-in window.
pub fn delegate(world: &mut dyn World, prepared: &Prepared, limits: Limits) -> Report {
    let paths: Vec<&str> = prepared
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    match choice(None, None, &paths) {
        Ok(chosen) => {
            let window = Window {
                tokens: zodchi_contract::window(chosen.provider, &chosen.model),
                source: "built-in".to_owned(),
            };
            delegate_within(world, prepared, limits, &chosen, &window)
        }
        Err(reason) => Report {
            route: Route::Delegated,
            failure: Some(Refusal::new("model", &reason, "check the model")),
            ..Report::default()
        },
    }
}

/// The junior model writes the edit and gets a correctable failure back. A text is sent only
/// when the whole conversation with it fits the window of the chosen model.
pub fn delegate_within(
    world: &mut dyn World,
    prepared: &Prepared,
    limits: Limits,
    chosen: &Choice,
    window: &Window,
) -> Report {
    let mut report = Report {
        route: Route::Delegated,
        ..Report::default()
    };
    let result = turns(world, prepared, limits, chosen, window, &mut report);
    report.failure = result.err().map(|(_, refusal)| refusal);
    // A draft fits only the files as they were before the run.
    if report.failure.is_none() || report.state == "partly restored" {
        report.draft = None;
    }
    report
}

/// The next step after a repeated answer or failure and after the last attempt.
fn own(report: &Report) -> &'static str {
    if matches!(report.draft, Some(Ok(_))) {
        DRAFTED
    } else {
        OWN
    }
}

fn turns(
    world: &mut dyn World,
    prepared: &Prepared,
    limits: Limits,
    chosen: &Choice,
    window: &Window,
    report: &mut Report,
) -> Result<(), Fail> {
    let (mut text, mut turn) = (prepared.text.clone(), 0_usize);
    // The estimate of all that the conversation holds: the sent texts and the answers.
    let first = sized_after(0, &text, &prepared.files, chosen, window);
    let mut held = first.map_err(|refusal| (false, refusal))?;
    // The last answer and why it failed.
    let mut previous: Option<(String, Refusal)> = None;
    loop {
        if world.cancelled() {
            return Err(cancelled());
        }
        // The checks belong to the attempt that is asked for now.
        report.checks.clear();
        report.failed = None;
        report.attempts = report.attempts.saturating_add(1);
        let asked = world.ask(&text);
        let reply = counted(&mut report.spent, asked).map_err(|refusal| (false, refusal))?;
        held = held.saturating_add(answered(&reply.text));
        if let Some((_, last)) = previous
            .as_ref()
            .filter(|(answer, _)| *answer == reply.text)
        {
            let reason = format!(
                "the same answer again; it failed at {}: {}",
                last.place, last.reason
            );
            return Err(stop("repeat", &reason, own(report)));
        }
        let failure = match attempt(world, prepared, &reply.text, report) {
            Ok(()) => return Ok(()),
            Err((true, failure)) => failure,
            Err(stopped) => return Err(stopped),
        };
        let same = previous
            .as_ref()
            .is_some_and(|(_, last)| last.place == failure.place && last.reason == failure.reason);
        if same {
            let next = own(report).to_owned();
            return Err((false, Refusal { next, ..failure }));
        }
        turn = turn.saturating_add(1);
        if turn >= limits.attempts {
            let next = format!("the attempts ran out: {}", own(report));
            return Err((false, Refusal { next, ..failure }));
        }
        text = format!(
            "It failed at {}: {}\n{}\nThe files are again as they were shown first; answer with the whole JSON.\n{LOOK}",
            failure.place, failure.reason, failure.next
        );
        held = sized_after(held, &text, &prepared.files, chosen, window)
            .map_err(|refusal| (false, refusal))?;
        if zodchi_request_env::secret(&text).is_some() {
            return Err(stop(
                "return",
                "a secret in the return",
                "remove the secret",
            ));
        }
        previous = Some((reply.text, failure));
    }
}

/// The lead's own patch, already placed in the files: no model call, one attempt.
pub fn patch(world: &mut dyn World, files: Vec<Changed>) -> Report {
    let mut report = Report::default();
    let result = checked(world, files, &mut report);
    report.failure = result.err().map(|(correctable, refusal)| {
        if !correctable {
            return refusal;
        }
        let next = CORRECT.to_owned();
        Refusal { next, ..refusal }
    });
    report
}

/// Applies, writes and checks one answer.
fn attempt(
    world: &mut dyn World,
    prepared: &Prepared,
    answer: &str,
    report: &mut Report,
) -> Result<(), Fail> {
    let files = match apply(prepared, answer) {
        Ok(files) => files,
        // The answer asks for files: nothing is written and the request ends.
        Err(Rejected::Files(names)) => return Err(missing(prepared, &names)),
        Err(Rejected::Blocked(refusal)) => return Err((false, refusal)),
        Err(Rejected::Wrong(refusal)) => return Err((true, refusal)),
    };
    // Kept until another answer is placed, whatever ends the run.
    report.draft = Some(draft(&files));
    checked(world, files, report)
}

/// Writes and checks the new texts; anything but a pass puts the files back.
fn checked(world: &mut dyn World, files: Vec<Changed>, report: &mut Report) -> Result<(), Fail> {
    if world.cancelled() {
        return Err(cancelled());
    }
    let result = match world.write(&files) {
        Ok(()) => verify(world, report).and_then(|()| {
            world
                .accept()
                .map_err(|reason| stop("accept", &reason, INSPECT))
        }),
        Err(reason) => Err(stop(
            "write",
            &reason,
            "check the named files and the undo folder before retrying",
        )),
    };
    let Err(failure) = result else {
        report.state = "changed";
        report.changed = files;
        return Ok(());
    };
    let Err(reason) = world.restore(&files) else {
        return Err(failure);
    };
    report.state = "partly restored";
    report.changed = world.residual().to_vec();
    let reason = format!("{reason}; after: {}", failure.1.reason);
    Err(stop("restore", &reason, INSPECT))
}

fn verify(world: &mut dyn World, report: &mut Report) -> Result<(), Fail> {
    let outcome = world.check(&mut report.checks);
    if let Outcome::Failed {
        name,
        finished: true,
        ..
    } = &outcome
    {
        report.failed = Some(name.clone());
    }
    if world.cancelled() {
        return Err(cancelled());
    }
    match outcome {
        Outcome::Passed if report.checks.is_empty() => Err(stop(
            "checks",
            "no check applies to the changed files",
            "review the profile with the user and add a check that covers these files before editing",
        )),
        Outcome::Passed => Ok(()),
        Outcome::Failed { name, output, finished: false } => Err(stop(
            &name, &output,
            "the check timed out; inspect the check before retrying, without repeating the model call",
        )),
        Outcome::Failed { name, output, finished: true } => {
            let next = "correct the edit so that this check passes";
            Err((true, Refusal::new(&name, &output, next)))
        }
        Outcome::Unstarted(reason) => Err(stop("check", &reason, UNSTARTED)),
    }
}
