#![allow(
    dead_code,
    reason = "frozen native ingress interface before implementation"
)]
// Red scaffold: rust/crates/zodchi-flow/src/codex_origin.rs
use std::{io, path::Path, process::Command, time::Duration};
use zodchi_core::{process::Ran, util::Result};
use zodchi_flow_engine::journal::owner_delivery::DispatchReport;

#[derive(Clone, Copy)]
pub(super) struct HostInput<'a> {
    pub(super) thread_id: &'a str,
    pub(super) profile: &'a Path,
    pub(super) client: &'a Path,
    pub(super) cwd: &'a Path,
}

#[derive(Clone, Copy)]
pub(super) enum Proof {
    Hints,
    OptIn,
    Attested,
}

pub(super) fn start<T>(
    _input: HostInput<'_>,
    _proof: Proof,
    native_start: impl FnOnce() -> Result<T>,
) -> Result<T> {
    native_start()
}

pub(super) fn pin_launch(_home: &Path, _id: &str) -> Result<bool> {
    Ok(false)
}

pub(super) fn authorize_resume(
    _home: &Path,
    _id: &str,
    _input: HostInput<'_>,
    _proof: Proof,
) -> Result<()> {
    Ok(())
}

pub(super) fn tick(
    _home: &Path,
    _id: &str,
    _run: impl FnMut(Command, &[u8], &Path, Duration) -> io::Result<Ran>,
    _read: impl FnMut(&Path, &Path, &str) -> Option<Vec<String>>,
) -> Result<Option<DispatchReport>> {
    Ok(None)
}
