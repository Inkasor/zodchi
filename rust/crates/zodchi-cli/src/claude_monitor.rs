#![allow(dead_code, reason = "red-stage native monitor ABI")]
use std::{io, path::Path};
use zodchi_core::util::{fail, Result};
use zodchi_flow::journal::owner_delivery::Owner;

pub(super) fn run(args: &[String]) -> Result<u8> {
    if !args.is_empty() {
        return fail("Usage: zodchi claude-monitor");
    }
    fail("Claude monitor is not implemented.")
}

pub(super) struct Monitor(std::path::PathBuf);

impl Monitor {
    pub(super) fn new(_home: &Path, _owner: Owner) -> Self {
        Self(_home.to_path_buf())
    }

    pub(super) fn tick(
        &mut self,
        _authorize: impl FnMut() -> bool,
        _write: impl FnMut(&[u8]) -> io::Result<()>,
    ) -> Result<()> {
        fail("Claude monitor delivery is not implemented.")
    }
}
