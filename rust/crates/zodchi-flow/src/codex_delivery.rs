// Red scaffold for the frozen behavior tests. Remove scaffold-only allowances when implementing.
#![allow(unused, reason = "test-first interface before adapter implementation")]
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
    Err("delivery unavailable")
}

pub(crate) fn deliver(
    delivery: &Delivery,
    ledger: &mut impl Ledger,
    run: impl FnOnce(Command, &[u8], &Path, Duration) -> io::Result<Ran>,
) -> Result<State, &'static str> {
    Err("delivery unavailable")
}

pub(crate) fn observe(
    delivery: &Delivery,
    state: State,
    evidence: Evidence<'_>,
) -> Result<State, &'static str> {
    Err("delivery unavailable")
}
#[cfg(test)]
pub(crate) mod acceptance;
#[cfg(test)]
mod tests;
