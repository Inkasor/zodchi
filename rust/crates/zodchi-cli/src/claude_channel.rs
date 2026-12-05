pub(crate) mod binding;
#[cfg(test)]
mod delivery;
mod operations;
mod protocol;
mod stdio;

use serde_json::Value;
#[cfg(test)]
use std::io;
use std::path::Path;
use zodchi_core::util::Result;

pub(super) use binding::LiveBinding;
pub(super) use stdio::run;

pub(super) trait NativePackage {
    fn start(&mut self, args: &Value) -> Result<Value>;
    fn resume(&mut self, id: &str) -> Result<Value>;
}

pub(super) fn provision_original(home: &Path, conversation: &str) -> Result<LiveBinding> {
    binding::provision_original(home, conversation)
}

pub(super) struct Endpoint {
    binding: LiveBinding,
    _lease: Option<std::fs::File>,
    initialized: bool,
    tools_only: bool,
}

impl Endpoint {
    pub(crate) fn open_tools_only(binding: &LiveBinding) -> zodchi_core::util::Result<Self> {
        let mut endpoint = Self::open(binding)?;
        endpoint.tools_only = true;
        Ok(endpoint)
    }
    pub(super) fn open(binding: &LiveBinding) -> Result<Self> {
        let lease = binding.lease()?;
        Ok(Self {
            binding: binding.clone(),
            _lease: Some(lease),
            initialized: false,
            tools_only: false,
        })
    }

    pub(super) fn receive(
        &mut self,
        request: Value,
        native: &mut impl NativePackage,
    ) -> Option<Value> {
        protocol::receive(self, request, native)
    }

    #[cfg(test)]
    pub(super) fn poll(&mut self, mut output: impl FnMut(&Value) -> io::Result<()>) -> Result<()> {
        if self.initialized && !self.tools_only {
            delivery::poll(&self.binding, |frame, notice| {
                delivery::mark_possible(&self.binding, notice)?;
                output(frame)
            })?;
        }
        Ok(())
    }
}
