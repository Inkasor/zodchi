//! Code package workflow.

#![allow(clippy::result_large_err)]

// Keep flow progress and local diagnostics out of the CLI's JSON stderr stream.
macro_rules! eprintln {
    ($($args:tt)*) => {
        if !zodchi_core::config::agent_requested() {
            ::std::eprintln!($($args)*);
        }
    };
}

mod automatic_branch;
mod branch_integration;
mod candidate;
mod code_package;
#[doc(hidden)]
pub use code_package::{checked_repair_answer, RecordedRepairAnswer};
#[cfg(feature = "repair-status-test-fixtures")]
pub use code_package::{checked_repair_answer_observed, status_fixtures};
mod integrate;
pub mod wave;
pub use wave::validate_wave;

pub use branch_integration::land_package::land_package;
pub use code_package::{
    resume, start, start_detached, Exit, CUT_EXIT, REVIEWER_GATEWAY_ROLE, VERSION, WORKFLOW,
    WRITER_GATEWAY_ROLE,
};

#[doc(hidden)]
pub use automatic_branch::apply;
pub use code_package::tests_first;
#[doc(hidden)]
pub use code_package::{
    check_fix_decision, choice_form, credits, dry_run, handle_reply, queue_remark,
    recorded_findings, review_round_action, shutdown_candidate, start_child,
    unknown_shutdown_files, CheckFixAction, CheckFixReply, PinnedClaim, ReplyHooks, ReplyInput,
    ReviewAction,
};
#[doc(hidden)]
pub use integrate::{integrate, land};
