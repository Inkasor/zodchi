//! Transport of a checked confirmation: pin the exact request, submit once, recover or replay the saved answer.

#[cfg(test)]
#[path = "rr_confirm_dispatch_tests.rs"]
pub(in crate::code_package) mod tests;
