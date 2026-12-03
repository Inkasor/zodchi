mod binding;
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
    _lease: std::fs::File,
    initialized: bool,
}

impl Endpoint {
    pub(super) fn open(binding: &LiveBinding) -> Result<Self> {
        let lease = binding.lease()?;
        Ok(Self {
            binding: binding.clone(),
            _lease: lease,
            initialized: false,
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
        if self.initialized {
            delivery::poll(&self.binding, |frame, notice| {
                delivery::mark_possible(&self.binding, notice)?;
                output(frame)
            })?;
        }
        Ok(())
    }
}
