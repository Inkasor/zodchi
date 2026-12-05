//! Checked confirmation request of a repair (reviewer repairs, slice 4F.1).

use super::{object_type, RrCommitted};
use crate::code_package::review_repair_episode::RrReceiptId;
use crate::code_package::review_request::review_repair_request::review_repair_prepare::{
    ConfirmBlob, ConfirmMaterial, ConfirmSource, Preparation,
};
#[cfg(test)]
use crate::code_package::review_request::review_repair_request::review_repair_prepare::{
    ConfirmPrompt, ScreenPolicy,
};
use crate::code_package::*;

pub(in crate::code_package) struct RrConfirmInputs<'a> {
    pub(in crate::code_package) defects: &'a Value,
    pub(in crate::code_package) repair_summary: &'a str,
    pub(in crate::code_package) sibling_paths: &'a [String],
    pub(in crate::code_package) sibling_blobs: &'a [ConfirmBlob<'a>],
    pub(in crate::code_package) diff_sources: &'a [ConfirmSource<'a>],
    pub(in crate::code_package) owner_context: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::code_package) struct RrConfirmBinding {
    pub(in crate::code_package) step: String,
    pub(in crate::code_package) round: u32,
    pub(in crate::code_package) before_tree: String,
    pub(in crate::code_package) checked_tree: String,
    pub(in crate::code_package) commit: String,
    pub(in crate::code_package) check: RrReceiptId,
    pub(in crate::code_package) publication: RrReceiptId,
    pub(in crate::code_package) diff_digest: String,
}

pub(in crate::code_package) struct RrPreparedConfirmation {
    pub(in crate::code_package) binding: RrConfirmBinding,
    pub(in crate::code_package) preparation: Preparation,
}

fn rr_prepare_confirmation_effect(
    git: &Git,
    journal: &Journal,
    committed: &RrCommitted,
    inputs: &RrConfirmInputs<'_>,
    prepare: impl FnOnce(&str, u32, &ConfirmMaterial<'_>) -> Result<Preparation>,
) -> Result<RrPreparedConfirmation> {
    let basis = &committed.confirmation;
    if git.root != basis.destination {
        return fail("Repair confirmation does not match the commit destination.");
    }
    if journal.dir != basis.journal_dir {
        return fail("Repair confirmation does not match the commit journal.");
    }
    if committed.commit != basis.commit
        || committed.tree != basis.checked_tree
        || sha256_hex(committed.receipt.to_string()) != basis.publication.digest
    {
        return fail("Repair confirmation commit receipt differs.");
    }
    object_type(git, &basis.before_tree, "tree")?;
    let diff = if basis.before_tree == basis.checked_tree {
        Vec::new()
    } else {
        object_type(git, &basis.checked_tree, "tree")?;
        let output = git
            .output(
                &[
                    "--no-replace-objects",
                    "diff",
                    "--no-color",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--no-renames",
                    "--no-relative",
                    "--text",
                    "--full-index",
                    "--diff-algorithm=myers",
                    "--no-indent-heuristic",
                    "--unified=3",
                    "--inter-hunk-context=0",
                    "--src-prefix=a/",
                    "--dst-prefix=b/",
                    "--output-indicator-new=+",
                    "--output-indicator-old=-",
                    "--output-indicator-context= ",
                    "--ignore-submodules=none",
                    "--submodule=short",
                    &basis.before_tree,
                    &basis.checked_tree,
                    "--",
                ],
                &[],
                None,
            )
            .map_err(|_| GatewayError("Cannot read the effective repair diff.".into()))?;
        if !output.status.success() || !output.stderr.is_empty() || output.stdout.is_empty() {
            return fail("Cannot read the effective repair diff.");
        }
        output.stdout
    };
    let binding = RrConfirmBinding {
        step: format!("rr confirm {}", basis.round),
        round: basis.round,
        before_tree: basis.before_tree.clone(),
        checked_tree: basis.checked_tree.clone(),
        commit: basis.commit.clone(),
        check: basis.check.clone(),
        publication: basis.publication.clone(),
        diff_digest: sha256_hex(&diff),
    };
    let material = ConfirmMaterial {
        before_tree: &basis.before_tree,
        checked_tree: &basis.checked_tree,
        diff: &diff,
        defects: inputs.defects,
        repair_summary: inputs.repair_summary,
        checks: &basis.checks,
        sibling_paths: inputs.sibling_paths,
        sibling_blobs: inputs.sibling_blobs,
        diff_sources: inputs.diff_sources,
        diff_allowed_lines: &[],
        owner_context: inputs.owner_context,
    };
    let preparation = prepare(&binding.step, binding.round, &material)?;
    Ok(RrPreparedConfirmation {
        binding,
        preparation,
    })
}

impl Run {
    pub(in crate::code_package) fn rr_prepare_checked_confirmation(
        &self,
        committed: &RrCommitted,
        inputs: &RrConfirmInputs<'_>,
    ) -> Result<RrPreparedConfirmation> {
        let git = if self.args.isolated {
            self.project
                .as_ref()
                .ok_or_else(|| GatewayError("Missing isolated destination.".into()))?
        } else {
            &self.git
        };
        rr_prepare_confirmation_effect(
            git,
            &self.journal,
            committed,
            inputs,
            |step, round, material| self.prepare_repair_confirmation(step, round, material),
        )
    }
}

#[path = "review_repair_confirm_exec.rs"]
pub(in crate::code_package) mod exec;

#[cfg(test)]
#[path = "review_repair_confirm_tests.rs"]
mod tests;
