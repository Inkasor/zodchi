#![allow(dead_code)]

#[path = "../support/harness.rs"]
mod harness;
use harness::fixture_binaries;

#[path = "../approved_package_batch_landing.rs"]
mod approved_package_batch_landing;
#[path = "../approved_package_landing.rs"]
mod approved_package_landing;
#[path = "../automatic_branch.rs"]
mod automatic_branch;
#[path = "../branch_review_preflight.rs"]
mod branch_review_preflight;
#[path = "../candidate_formatter.rs"]
mod candidate_formatter;
#[path = "../catalog_help.rs"]
mod catalog_help;
#[path = "../characterization.rs"]
mod characterization;
#[path = "../check_timeout_owner.rs"]
mod check_timeout_owner;
#[path = "../child_adapter.rs"]
mod child_adapter;
#[path = "../closed_source_findings.rs"]
mod closed_source_findings;
#[path = "../configuration_diagnostics.rs"]
mod configuration_diagnostics;
#[path = "../core.rs"]
mod core;
#[path = "../dependency_graph.rs"]
mod dependency_graph;
#[path = "../design_brief_revise.rs"]
mod design_brief_revise;
#[path = "../fix_limit_owner.rs"]
mod fix_limit_owner;
#[path = "../frozen_review_context.rs"]
mod frozen_review_context;
#[path = "../guards.rs"]
mod guards;
#[path = "../inherited_protected_context.rs"]
mod inherited_protected_context;
#[path = "../model_answer_contract.rs"]
mod model_answer_contract;
#[path = "../named_loop_checks.rs"]
mod named_loop_checks;
#[path = "../named_review_gap.rs"]
mod named_review_gap;
#[path = "../operator_recovery.rs"]
mod operator_recovery;
#[path = "../owner_answer_contract.rs"]
mod owner_answer_contract;
#[path = "../owner_scope_prompt.rs"]
mod owner_scope_prompt;
#[path = "../owner_writer_answers.rs"]
mod owner_writer_answers;
#[path = "../pending_gateway_retention.rs"]
mod pending_gateway_retention;
#[path = "../pre_review.rs"]
mod pre_review;
#[path = "../project_level_launch.rs"]
mod project_level_launch;
#[path = "../public_paths.rs"]
mod public_paths;
#[path = "../release_gate.rs"]
mod release_gate;
#[path = "../release_sequence.rs"]
mod release_sequence;
#[path = "../repo_audit.rs"]
mod repo_audit;
#[path = "../repo_private_words.rs"]
mod repo_private_words;
#[path = "../research_privacy.rs"]
mod research_privacy;
#[path = "../review_deferral.rs"]
mod review_deferral;
#[path = "../review_gap_context.rs"]
mod review_gap_context;
#[path = "../review_gap_files.rs"]
mod review_gap_files;
#[path = "../review_screening_gate.rs"]
mod review_screening_gate;
#[path = "../round_limit_owner.rs"]
mod round_limit_owner;
#[path = "../round_limit_project_level.rs"]
mod round_limit_project_level;
#[path = "../rust_test_check_gate.rs"]
mod rust_test_check_gate;
#[path = "../saved_write_recovery.rs"]
mod saved_write_recovery;
#[path = "../scenario_retention.rs"]
mod scenario_retention;
#[path = "../screening_owner_gate.rs"]
mod screening_owner_gate;
#[path = "../screening_rule_fixtures.rs"]
mod screening_rule_fixtures;
#[path = "../starting_checks.rs"]
mod starting_checks;
#[path = "../stopped_command_evidence.rs"]
mod stopped_command_evidence;
#[path = "../template_git_maintenance.rs"]
mod template_git_maintenance;
#[path = "../tests_first_replay.rs"]
mod tests_first_replay;
#[path = "../writer_draft_checks.rs"]
mod writer_draft_checks;
#[path = "../writer_turns.rs"]
mod writer_turns;
