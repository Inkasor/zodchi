use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use zodchi_core::process::Ran;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Stage,
    Question,
    Stopped,
    Finished,
}

#[derive(Clone, Copy)]
pub(crate) struct Notice<'a> {
    pub(crate) run_id: &'a str,
    pub(crate) seq: u64,
    pub(crate) kind: Kind,
    pub(crate) reason: &'a str,
    pub(crate) stage: &'a str,
    pub(crate) question: Option<&'a str>,
}

/// Supplied by the originating Desktop host after it verifies the routing context.
pub(crate) struct VerifiedOrigin<'a> {
    pub(crate) authority: &'a str,
    pub(crate) thread_id: Option<&'a str>,
    pub(crate) client: &'a Path,
    pub(crate) cwd: &'a Path,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Key {
    pub(crate) run_id: String,
    pub(crate) seq: u64,
    pub(crate) kind: Kind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Delivery {
    pub(crate) key: Key,
    pub(crate) authority: String,
    pub(crate) thread_id: String,
    pub(crate) client: PathBuf,
    pub(crate) cwd: PathBuf,
    pub(crate) message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Reserved,
    QueueAccepted,
    Ambiguous,
    NotStarted,
    Consumed,
}

pub(crate) enum Claim {
    Fresh,
    Existing(State),
}

/// The dispatcher persists claims before returning `Fresh` and compares the complete
/// delivery on replay. Attempt receipts must preserve any newer consumption evidence.
pub(crate) trait Ledger {
    fn claim(&mut self, delivery: &Delivery) -> Result<Claim, &'static str>;

    fn record_attempt(&mut self, delivery: &Delivery, state: State) -> Result<State, &'static str>;
}

#[derive(Clone, Copy)]
pub(crate) struct Evidence<'a> {
    pub(crate) authority: &'a str,
    pub(crate) thread_id: &'a str,
    pub(crate) user_inputs: &'a [&'a str],
}

pub(crate) fn prepare(
    origin: Option<VerifiedOrigin<'_>>,
    notice: Notice<'_>,
) -> Result<Delivery, &'static str> {
    let origin = origin.ok_or("Codex Desktop origin is not verified")?;
    let thread_id = origin
        .thread_id
        .ok_or("Codex Desktop origin has no thread ID")?;
    if thread_id.len() != 36
        || !thread_id.bytes().enumerate().all(|(i, c)| {
            if [8, 13, 18, 23].contains(&i) {
                c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
            }
        })
    {
        return Err("Codex Desktop thread ID is not a canonical UUID");
    }
    if origin.authority.trim().is_empty()
        || !origin.client.is_absolute()
        || !origin.cwd.is_absolute()
    {
        return Err("Codex Desktop route is not pinned");
    }
    if notice.kind == Kind::Question && notice.question.is_none_or(|q| q.trim().is_empty()) {
        return Err("Codex delivery question is missing");
    }
    let kind = match notice.kind {
        Kind::Stage => "stage",
        Kind::Question => "question",
        Kind::Stopped => "stopped",
        Kind::Finished => "finished",
    };
    let json = |value: &str| serde_json::to_string(value).expect("string serialization");
    let question = notice
        .question
        .map(json)
        .unwrap_or_else(|| "null".to_owned());
    let message = format!(
        "Zodchi Flow delivery v1 {{\"runId\":{},\"seq\":{},\"kind\":{},\"reason\":{},\"stage\":{},\"question\":{}}}",
        json(notice.run_id), notice.seq, json(kind), json(notice.reason), json(notice.stage), question
    );
    Ok(Delivery {
        key: Key {
            run_id: notice.run_id.to_owned(),
            seq: notice.seq,
            kind: notice.kind,
        },
        authority: origin.authority.to_owned(),
        thread_id: thread_id.to_owned(),
        client: origin.client.to_owned(),
        cwd: origin.cwd.to_owned(),
        message,
    })
}

/// The dispatcher supplies `zodchi_core::process::run` for the native queue launch.
pub(crate) fn deliver(
    delivery: &Delivery,
    ledger: &mut impl Ledger,
    run: impl FnOnce(Command, &[u8], &Path, Duration) -> io::Result<Ran>,
) -> Result<State, &'static str> {
    match ledger.claim(delivery)? {
        Claim::Existing(State::Reserved) => return Ok(State::Ambiguous),
        Claim::Existing(state) => return Ok(state),
        Claim::Fresh => {}
    }
    let mut command = zodchi_core::process::command_without_window(&delivery.client);
    command.args([
        "queue",
        "--thread",
        &delivery.thread_id,
        "--message",
        &delivery.message,
    ]);
    let state = match run(command, &[], &delivery.cwd, Duration::from_secs(5)) {
        Err(_) => State::NotStarted,
        Ok(result) if result.timed_out => State::Ambiguous,
        Ok(result) if result.code == Some(0) => State::QueueAccepted,
        Ok(_) => State::Ambiguous,
    };
    Ok(ledger
        .record_attempt(delivery, state)
        .unwrap_or(State::Ambiguous))
}

pub(crate) fn observe(
    delivery: &Delivery,
    state: State,
    evidence: Evidence<'_>,
) -> Result<State, &'static str> {
    if evidence.authority != delivery.authority || evidence.thread_id != delivery.thread_id {
        return Err("Codex delivery evidence is for a different origin");
    }
    let count = evidence
        .user_inputs
        .iter()
        .filter(|input| **input == delivery.message)
        .count();
    if count > 1 {
        return Err("Codex delivery has duplicate user inputs");
    }
    Ok(match (state, count) {
        (State::Reserved | State::QueueAccepted | State::Ambiguous, 1) => State::Consumed,
        (State::Reserved, _) => State::Ambiguous,
        _ => state,
    })
}
#[cfg(test)]
pub(crate) mod acceptance;
#[cfg(test)]
mod tests;
