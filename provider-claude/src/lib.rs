#![forbid(unsafe_code)]
// The shared contract returns failures by value.
#![allow(clippy::result_large_err)]

mod find;
mod launch;
mod message;
mod response;
mod talk;

use std::io;
use zodchi_contract::{Failure, FailureKind as K, Spent};

pub use find::find;
pub use launch::{arguments, environment, session, subscription};
pub use talk::client;

const LINE_LIMIT: usize = 33_554_432;
const TOTAL_LIMIT: usize = 268_435_456;

pub trait Wire {
    fn send(&mut self, line: &[u8]) -> io::Result<()>;
    fn line(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>>;
}

impl Wire for zodchi_proc::Talk<'_> {
    fn send(&mut self, line: &[u8]) -> io::Result<()> {
        zodchi_proc::Talk::send(self, line)
    }

    fn line(&mut self, limit: usize) -> io::Result<Option<Vec<u8>>> {
        zodchi_proc::Talk::line(self, limit)
    }
}

fn failure(kind: K) -> Failure {
    let (reason, next) = match kind {
        K::Missing => (
            "The native Claude executable was not found.",
            "Install Claude Code or specify its absolute executable path.",
        ),
        K::Auth => (
            "Claude did not confirm the required subscription.",
            "Sign in to Claude Code with a Claude.ai subscription.",
        ),
        K::Limited => (
            "Claude rejected the request because of a usage limit.",
            "Check the subscription limits before requesting another turn.",
        ),
        K::Safety => (
            "Claude declined the request for safety reasons.",
            "Review the request and its safety constraints.",
        ),
        K::Unsupported => (
            "The request exceeds Claude limits or is incompatible with this conversation.",
            "Check the request size, options and conversation settings.",
        ),
        K::Timeout => (
            "The Claude operation exceeded its time limit.",
            "Check the connection and the configured time limit.",
        ),
        K::Cancelled => (
            "The Claude operation was cancelled.",
            "Start a new conversation when ready.",
        ),
        K::Interrupted => (
            "The Claude executable could not be accessed or started.",
            "Check the executable path, permissions and working directory.",
        ),
        K::Closed => (
            "The Claude conversation is closed.",
            "Check Claude Code before starting a new conversation.",
        ),
        K::Protocol => (
            "Claude returned invalid or oversized stream data.",
            "Check the Claude Code version and the requested output format.",
        ),
        K::Refused => (
            "Claude did not complete the requested turn.",
            "Review the request and the Claude Code configuration.",
        ),
        K::Image => (
            "Claude could not accept the image.",
            "Check the image format and size.",
        ),
    };
    Failure {
        kind,
        place: "claude".into(),
        reason: reason.into(),
        next: next.into(),
        spent: Spent::No,
        usage: None,
    }
}
