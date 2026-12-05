use super::review_repair_inspect::RrPublication;
use super::{rr_inspect_saved_commit, RrSavedCommitInput};
use crate::code_package::review_repair_checks::{
    rr_apply_fix_step, rr_checks_step, rr_commit_step, rr_read_check_chain, RrCheckBinding,
    RrCheckChain, RrCheckReceipt,
};
use crate::code_package::review_repair_episode::{RrApplied, RrReceiptId};
use crate::code_package::review_repair_pin::{rr_inspect_pin, rr_pin, RrPinKey, RrPinKind};
use crate::code_package::review_repair_writer_apply::{rr_reserved_apply_step, RrWriterApplied};
use crate::code_package::worktree;
use serde_json::Value;
use zodchi_core::util::{GatewayError, Result};
use zodchi_flow_engine::{git::Git, journal::Journal};

pub(in crate::code_package) struct RrRetentionInput<'a> {
    pub(in crate::code_package) stage: &'a Git,
    pub(in crate::code_package) project: Option<&'a Git>,
    pub(in crate::code_package) branch: &'a str,
    pub(in crate::code_package) claimed: &'a [String],
    pub(in crate::code_package) exec: &'a [String],
    pub(in crate::code_package) applied: &'a RrApplied,
    pub(in crate::code_package) fixes_used: u32,
    pub(in crate::code_package) last_fix: Option<&'a RrWriterApplied>,
}

pub(in crate::code_package) enum RrRetentionKind {
    Failed,
    Checked,
}

pub(in crate::code_package) struct RrRetained {
    pub(in crate::code_package) kind: RrRetentionKind,
    pub(in crate::code_package) checks: Value,
    pub(in crate::code_package) check: RrReceiptId,
    pub(in crate::code_package) receipt: Value,
    pub(in crate::code_package) done: RrReceiptId,
}

pub(in crate::code_package) enum RrRetention {
    MissingCheck,
    BoundCheck,
    StartedCheck,
    MissingPublication,
    IntentOnly { index_planned: bool },
    Published,
    Complete(RrRetained),
    Conflict(GatewayError),
}

impl RrRetention {
    pub(in crate::code_package) fn refusal(&self) -> Option<&str> {
        match self {
            Self::MissingCheck => Some("Repair check binding is missing."),
            Self::BoundCheck => Some("Repair checks have not started."),
            Self::StartedCheck => Some("Repair checks have no completed receipt."),
            Self::MissingPublication => Some("Repair retention publication is missing."),
            Self::IntentOnly {
                index_planned: false,
            } => Some("Repair retention publication is not witnessed."),
            Self::IntentOnly {
                index_planned: true,
            } => Some("Repair publication has an unresolved index plan."),
            Self::Published => Some("Repair retention publication is not settled."),
            Self::Complete(_) => None,
            Self::Conflict(error) => Some(&error.0),
        }
    }
}

fn conflict(message: &str) -> RrRetention {
    RrRetention::Conflict(GatewayError(message.into()))
}

fn matches_binding(binding: &RrCheckBinding, input: &RrRetentionInput<'_>) -> bool {
    let tree = input.last_fix.map_or(&input.applied.tree, |fix| &fix.tree);
    binding.apply == input.applied.episode.apply
        && binding.last_fix.as_ref() == input.last_fix.map(|fix| &fix.done)
        && binding.tree == *tree
}

#[allow(clippy::result_large_err)]
fn checkpoint<'a>(
    journal: &'a Journal,
    input: &RrRetentionInput<'_>,
) -> std::result::Result<RrCheckReceipt<'a>, RrRetention> {
    let episode = &input.applied.episode;
    if episode.round == 0
        || input.fixes_used > 3
        || (input.fixes_used == 0) != input.last_fix.is_none()
        || input.last_fix.is_some_and(|fix| {
            fix.intent().seq <= episode.apply.seq
                || fix.done.seq <= fix.intent().seq
                || !journal.events().iter().any(|row| {
                    row["seq"] == fix.intent().seq
                        && row["kind"] == "intent"
                        && row["step"] == rr_apply_fix_step(episode.round, input.fixes_used)
                        && row["round"] == episode.round
                        && row["attempt"] == 1
                })
        })
    {
        return Err(conflict(
            "Repair checkpoint does not match its apply proof.",
        ));
    }
    let selected_step = rr_checks_step(episode.round, input.fixes_used);
    let selected_seq = input.last_fix.map_or(episode.apply.seq, |fix| fix.done.seq);
    if journal.events().iter().any(|row| {
        let step = row["step"].as_str().unwrap_or("");
        let kind = row["kind"].as_str().unwrap_or("");
        let seq = row["seq"].as_u64().unwrap_or(0);
        seq > selected_seq
            && ((rr_reserved_apply_step(step) && matches!(kind, "intent" | "done"))
                || (step.starts_with("rr checks ")
                    && step != selected_step
                    && matches!(kind, "rr check bound" | "intent" | "done"))
                || (kind == "intent" && row["effect"] == "apply patch"))
    }) {
        return Err(conflict(
            "A competing repair effect supersedes the retention target.",
        ));
    }
    match rr_read_check_chain(
        input.stage,
        journal,
        episode.round,
        input.fixes_used,
        &episode.parent,
    ) {
        RrCheckChain::Missing => Err(RrRetention::MissingCheck),
        RrCheckChain::Bound(binding) => {
            if matches_binding(&binding, input) {
                Err(RrRetention::BoundCheck)
            } else {
                Err(conflict(
                    "Repair checkpoint does not match its apply proof.",
                ))
            }
        }
        RrCheckChain::Started { binding, .. } => {
            if matches_binding(&binding, input) {
                Err(RrRetention::StartedCheck)
            } else {
                Err(conflict(
                    "Repair checkpoint does not match its apply proof.",
                ))
            }
        }
        RrCheckChain::Complete(receipt) => {
            if !matches_binding(receipt.binding(), input) {
                return Err(conflict(
                    "Repair checkpoint does not match its apply proof.",
                ));
            }
            if !receipt.result()["refused"].is_null()
                || (receipt.result()["ok"] == true && receipt.result().get("refused").is_some())
            {
                return Err(conflict(
                    "Refused repair checks cannot establish retention.",
                ));
            }
            Ok(receipt)
        }
        RrCheckChain::Conflict(error) => Err(RrRetention::Conflict(error)),
    }
}

fn pin_key<'a>(check: &'a RrCheckReceipt<'_>) -> RrPinKey<'a> {
    RrPinKey {
        kind: RrPinKind::Failed,
        round: check.binding().round,
        fixes_used: check.binding().fixes_used,
        parent: &check.binding().parent,
        tree: &check.binding().tree,
        check_seq: check.done().seq,
        check_digest: &check.done().digest,
    }
}

fn publication_conflict(
    journal: &Journal,
    input: &RrRetentionInput<'_>,
    check: &RrCheckReceipt<'_>,
) -> bool {
    let episode = &input.applied.episode;
    let step = rr_commit_step(episode.round);
    let pin_step = format!("rr pin isolated {}", episode.round);
    let passing = check.result()["ok"] == true;
    let nested_pin = input.project.is_some() && check.binding().tree != episode.before_tree;
    journal.events().iter().any(|row| {
        if row["seq"].as_u64().unwrap_or(0) <= episode.apply.seq {
            return false;
        }
        let name = row["step"].as_str().unwrap_or("");
        let kind = row["kind"].as_str().unwrap_or("");
        let selected = passing && row["round"] == episode.round && row["attempt"] == 1;
        if kind == "index planned" {
            return !(selected && name == step);
        }
        if !matches!(kind, "intent" | "done")
            || selected && (name == step || nested_pin && name == pin_step)
        {
            return false;
        }
        name.starts_with("rr commit ")
            || name.starts_with("commit ")
            || name.starts_with("rr pin isolated ")
            || (kind == "intent"
                && (row["effect"] == "commit"
                    || row["effect"] == "rr commit"
                    || row["effect"] == "rr pin" && !name.starts_with("rr retain failed ")))
    })
}

pub(in crate::code_package) fn rr_inspect_retention(
    journal: &Journal,
    input: &RrRetentionInput<'_>,
) -> RrRetention {
    let check = match checkpoint(journal, input) {
        Ok(check) => check,
        Err(state) => return state,
    };
    let failed = check.result()["ok"] == false;
    if publication_conflict(journal, input, &check) {
        return conflict("A competing repair effect supersedes the retention target.");
    }
    let publication = if failed {
        rr_inspect_pin(
            input.project.unwrap_or(input.stage),
            journal,
            &pin_key(&check),
            None,
        )
    } else {
        rr_inspect_saved_commit(
            input.stage,
            input.project,
            journal,
            &RrSavedCommitInput {
                branch: input.branch,
                episode: &input.applied.episode,
                claimed: input.claimed,
                exec: input.exec,
                isolated: input.project.is_some(),
            },
            &check,
            worktree::rr_saved_index_paths,
        )
    };
    match publication {
        RrPublication::Missing => RrRetention::MissingPublication,
        RrPublication::IntentOnly { index_planned, .. } => {
            RrRetention::IntentOnly { index_planned }
        }
        RrPublication::Published(_) => RrRetention::Published,
        RrPublication::Complete { publication, done } => RrRetention::Complete(RrRetained {
            kind: if failed {
                RrRetentionKind::Failed
            } else {
                RrRetentionKind::Checked
            },
            checks: check.result().clone(),
            check: check.done().clone(),
            receipt: publication.receipt,
            done,
        }),
        RrPublication::Conflict(error) => RrRetention::Conflict(error),
    }
}

pub(in crate::code_package) fn rr_retain_failed(
    journal: &mut Journal,
    input: &RrRetentionInput<'_>,
    message: &str,
) -> Result<Value> {
    let check = checkpoint(journal, input).map_err(|state| {
        GatewayError(
            state
                .refusal()
                .unwrap_or("Repair retention is unavailable.")
                .into(),
        )
    })?;
    if check.result()["ok"] != false {
        return Err(GatewayError(
            "Failed retention requires a failed check.".into(),
        ));
    }
    if publication_conflict(journal, input, &check) {
        return Err(GatewayError(
            "A competing repair effect supersedes the retention target.".into(),
        ));
    }
    let binding = check.binding();
    let parent = binding.parent.clone();
    let tree = binding.tree.clone();
    let check_id = check.done().clone();
    let key = RrPinKey {
        kind: RrPinKind::Failed,
        round: binding.round,
        fixes_used: binding.fixes_used,
        parent: &parent,
        tree: &tree,
        check_seq: check_id.seq,
        check_digest: &check_id.digest,
    };
    rr_pin(
        input.project.unwrap_or(input.stage),
        input.stage,
        journal,
        &key,
        message,
    )
}

#[cfg(test)]
#[path = "rr_close_retention_tests.rs"]
mod tests;
