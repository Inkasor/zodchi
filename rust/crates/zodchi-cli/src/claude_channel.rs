#![allow(
    unused,
    reason = "frozen transport interface before first implementation"
)]
use serde_json::Value;
use std::{io, path::Path};
use zodchi_core::util::{fail, Result};
pub(super) struct LiveBinding;
pub(super) struct Endpoint {
    lease: Option<std::fs::File>,
}
pub(super) trait NativePackage {
    fn start(&mut self, args: &Value) -> Result<Value>;
    fn resume(&mut self, id: &str) -> Result<Value>;
}
pub(super) fn provision_original(_: &Path, _: &str) -> Result<LiveBinding> {
    fail("Channel unavailable")
}
impl Endpoint {
    pub(super) fn open(_: &LiveBinding) -> Result<Self> {
        fail("Channel unavailable")
    }
    pub(super) fn receive(&mut self, _: Value, _: &mut impl NativePackage) -> Option<Value> {
        None
    }
    pub(super) fn poll(&mut self, _: impl FnMut(&Value) -> io::Result<()>) -> Result<()> {
        fail("Channel unavailable")
    }
}
