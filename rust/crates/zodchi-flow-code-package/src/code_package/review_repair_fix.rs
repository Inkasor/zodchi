use super::super::{
    review_repair_checks::{rr_checks_step, RrCheckKey},
    review_repair_pin::{rr_pin, RrPinKey, RrPinKind},
    review_repair_replies::{rr_fix_grant, rr_fix_wait},
    review_repair_writer::{rr_writer_binding, rr_writer_gate, RrWriterGate, RrWriterSource},
    *,
};
use super::{RrEpisodeId, RrReceiptId};

pub(super) struct RrFixInput<'a> {
    pub(super) episode: &'a RrEpisodeId,
    pub(super) key: &'a RrCheckKey<'a>,
    pub(super) failed: &'a RrReceiptId,
    pub(super) result: &'a Value,
    pub(super) previous: Option<&'a Value>,
    pub(super) wave: bool,
    pub(super) budgeted: bool,
}

pub(super) struct RrFixAllowance {
    limit: u32,
    grant_seq: u64,
}

impl RrFixAllowance {
    pub(super) fn new(configured: u32) -> Self {
        Self {
            limit: configured.min(3),
            grant_seq: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RrFixStop {
    Wait,
    Wave,
    NoProgress,
}

pub(super) enum RrFixAction {
    Apply {
        allowance: RrFixAllowance,
        direction: Option<String>,
        recorded: bool,
    },
    MeasureProgress,
    Stop(RrFixStop),
}

fn progress_body(input: &RrFixInput<'_>, no_progress: bool) -> Value {
    json!({ "kind": "rr fix progress", "step": rr_checks_step(input.key.round, input.key.fixes_used),
        "round": input.key.round, "attempt": 1,
        "apply": { "seq": input.key.apply_seq, "digest": input.key.apply_digest },
        "fix": input.key.last_fix.map(|(seq, digest)| json!({ "seq": seq, "digest": digest })),
        "check": { "seq": input.failed.seq, "digest": input.failed.digest },
        "noProgress": no_progress })
}

pub(super) fn classify_rr_fix(
    journal: &Journal,
    input: &RrFixInput<'_>,
    allowance: &RrFixAllowance,
) -> Result<RrFixAction> {
    let key = input.key;
    let step = rr_checks_step(key.round, key.fixes_used);
    let grant = rr_fix_grant(journal, key, input.failed)?;
    let done = journal.all("done", &step, 1);
    if done.len() != 1
        || done[0]["result"] != *input.result
        || input.result["evidence"].as_array().is_none_or(|rows| {
            rows.is_empty() || rows.iter().any(|row| row["exitCode"].as_i64().is_none())
        })
    {
        return fail("Invalid repair failure evidence.");
    }
    let wait = journal.events().iter().find(|row| {
        row["kind"] == "waiting"
            && row["reason"] == "rr fix limit"
            && row["step"] == step
            && row["attempt"] == 1
    });
    if key.fixes_used < 3 && wait.is_some() && (input.wave || key.fixes_used != allowance.limit) {
        return fail("Unexpected repair allowance wait.");
    }
    let mut limit = allowance.limit;
    let mut grant_seq = allowance.grant_seq;
    let mut direction = None;
    if let Some(grant) = grant {
        if key.fixes_used >= 3 || input.wave || key.fixes_used != limit {
            return fail("Unexpected repair allowance grant.");
        }
        limit = key.fixes_used.saturating_add(grant.turns).min(3);
        grant_seq = journal.all("rr fix grant", &step, 1)[0]["seq"]
            .as_u64()
            .unwrap_or(0);
        direction = grant.direction;
    }
    let mut bound_seq = None;
    let mut recorded = false;
    if key.fixes_used < 3 {
        let binding = rr_writer_binding(
            journal,
            RrWriterSource::Fix {
                episode: input.episode,
                number: key.fixes_used + 1,
                failed_tree: key.tree,
                failed: input.failed,
            },
        )?;
        let gate = rr_writer_gate(journal, &binding)?;
        if gate != RrWriterGate::Fresh {
            bound_seq = journal
                .all("rr writer bound", &binding.step, 1)
                .first()
                .and_then(|row| row["seq"].as_u64());
            if bound_seq.is_none_or(|seq| key.fixes_used >= limit || seq <= grant_seq) {
                return fail("Unauthorized repair writer binding.");
            }
        }
        recorded = gate == RrWriterGate::RecordedApply;
    }
    let retain_step = format!("rr retain failed {}.{}", key.round, key.fixes_used);
    let retention: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| {
            row["step"] == retain_step && (row["kind"] == "intent" || row["kind"] == "done")
        })
        .collect();
    let compare = input.budgeted
        && key.fixes_used > 0
        && key.fixes_used < 3
        && input
            .previous
            .is_some_and(|previous| previous["tree"] == input.result["tree"]);
    let progress: Vec<_> = journal
        .events()
        .iter()
        .filter(|row| {
            row["kind"] == "rr fix progress"
                && (row["step"] == step || row["check"]["seq"] == input.failed.seq)
        })
        .collect();
    if progress.len() > 1 || (!compare && !progress.is_empty()) {
        return fail("Unexpected repair progress evidence.");
    }
    if compare {
        if let Some(row) = progress.first() {
            let no_progress = row["noProgress"]
                .as_bool()
                .ok_or_else(|| GatewayError("Invalid repair progress evidence.".into()))?;
            let mut body = (*row).clone();
            if let Some(object) = body.as_object_mut() {
                object.remove("seq");
                object.remove("at");
            }
            let seq = row["seq"].as_u64().unwrap_or(0);
            if body != progress_body(input, no_progress)
                || seq <= input.failed.seq
                || wait.is_some_and(|w| seq >= w["seq"].as_u64().unwrap_or(0))
                || bound_seq.is_some_and(|bound| seq >= bound)
                || retention
                    .iter()
                    .any(|event| seq >= event["seq"].as_u64().unwrap_or(0))
            {
                return fail("Invalid repair progress ordering.");
            }
            if no_progress {
                if wait.is_some() || bound_seq.is_some() {
                    return fail("Unexpected repair activity after no progress.");
                }
                return Ok(RrFixAction::Stop(RrFixStop::NoProgress));
            }
        } else if wait.is_some() || bound_seq.is_some() || !retention.is_empty() {
            return fail("Missing repair progress evidence.");
        } else {
            return Ok(RrFixAction::MeasureProgress);
        }
    }
    if key.fixes_used >= limit || key.fixes_used >= 3 {
        return Ok(RrFixAction::Stop(if input.wave {
            RrFixStop::Wave
        } else {
            RrFixStop::Wait
        }));
    }
    Ok(RrFixAction::Apply {
        allowance: RrFixAllowance { limit, grant_seq },
        direction,
        recorded,
    })
}

pub(super) fn rr_save_fix_progress(
    journal: &mut Journal,
    input: &RrFixInput<'_>,
    no_progress: bool,
) -> Result<()> {
    journal.append(progress_body(input, no_progress))
}

pub(super) fn rr_retain_failed(
    project: &Git,
    stage: &Git,
    journal: &mut Journal,
    input: &RrFixInput<'_>,
    stop: RrFixStop,
    message: &str,
) -> Result<Value> {
    let pin = rr_pin(
        project,
        stage,
        journal,
        &RrPinKey {
            kind: RrPinKind::Failed,
            round: input.key.round,
            fixes_used: input.key.fixes_used,
            parent: input.key.parent,
            tree: input.key.tree,
            check_seq: input.failed.seq,
            check_digest: &input.failed.digest,
        },
        message,
    )?;
    if stop == RrFixStop::Wait {
        rr_fix_wait(journal, input.key, input.failed)?;
    }
    Ok(pin)
}

#[cfg(test)]
#[path = "review_repair_fix_tests.rs"]
mod tests;
