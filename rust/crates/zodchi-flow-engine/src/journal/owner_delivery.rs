// Red scaffold for the frozen behavior tests. Remove scaffold-only allowances when implementing.
#![allow(unused, reason = "test-first interface before adapter implementation")]
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
};
use zodchi_core::util::{GatewayError, Result};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Host {
    ClaudeCode,
    Codex,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Owner {
    host: Host,
    conversation_id: String,
}

impl Owner {
    pub fn new(host: Host, conversation_id: &str) -> Result<Self> {
        unimplemented!()
    }

    pub fn host(&self) -> Host {
        unimplemented!()
    }

    pub fn conversation_id(&self) -> &str {
        unimplemented!()
    }
}

pub fn with_package_owner<T>(owner: &Owner, start: impl FnOnce() -> T) -> T {
    unimplemented!()
}

pub fn owner_start_pending() -> bool {
    unimplemented!()
}

pub(super) fn pin_for_create(run: &Value) -> Value {
    unimplemented!()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoticeKind {
    Question,
    Stop,
    Completion,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Notice {
    pub run_id: String,
    pub seq: u64,
    pub kind: NoticeKind,
    pub text: Option<String>,
}

pub fn read(home: &Path, run_id: &str, caller: &Owner) -> Result<Vec<Notice>> {
    unimplemented!()
}

pub fn resume_owned<T>(
    home: &Path,
    run_id: &str,
    caller: &Owner,
    enqueue: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    unimplemented!()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SendOutcome {
    Delivered,
    Unknown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LookupOutcome {
    Delivered,
    Absent,
    Unknown,
}

pub trait Transport {
    fn send(&mut self, owner: &Owner, notice: &Notice) -> SendOutcome;
    fn lookup(&mut self, owner: &Owner, notice: &Notice) -> LookupOutcome;
}

#[derive(Debug, Eq, PartialEq)]
pub struct DispatchReport {
    pub delivered: Vec<u64>,
    pub pending: Vec<u64>,
}

pub fn dispatch(
    home: &Path,
    run_id: &str,
    transport: &mut impl Transport,
) -> Result<DispatchReport> {
    unimplemented!()
}

pub struct Dispatcher {
    stop: mpsc::Sender<()>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Dispatcher {
    pub fn stop(mut self) -> thread::Result<()> {
        unimplemented!()
    }
}

impl Drop for Dispatcher {
    fn drop(&mut self) {}
}

pub fn start_dispatcher<T>(
    home: PathBuf,
    transport: T,
    on_error: impl FnMut(&str, &GatewayError) + Send + 'static,
) -> Result<Dispatcher>
where
    T: Transport + Send + 'static,
{
    unimplemented!()
}
