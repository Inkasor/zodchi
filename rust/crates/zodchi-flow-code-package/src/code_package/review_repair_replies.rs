use super::review_repair_checks::{rr_apply_fix_step, rr_checks_step, validate_result, RrCheckKey};
use super::review_repair_effects::rr_apply_step;
use super::review_repair_episode::RrReceiptId;
use super::review_repair_writer::rr_scope_reply;
use super::*;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecordedRepairAnswer {
    FixGrant,
    ScopeApproval,
}

pub fn checked_repair_answer(
    records: &[Value],
    selected: Option<&Value>,
) -> Option<RecordedRepairAnswer> {
    checked_answer(records, selected, |_| {})
}

#[cfg(feature = "repair-status-test-fixtures")]
pub fn checked_repair_answer_observed(
    records: &[Value],
    selected: Option<&Value>,
    on_row: impl FnMut(&'static str),
) -> Option<RecordedRepairAnswer> {
    checked_answer(records, selected, on_row)
}

fn checked_answer(
    records: &[Value],
    selected: Option<&Value>,
    mut on_row: impl FnMut(&'static str),
) -> Option<RecordedRepairAnswer> {
    let selected = selected?;
    let is_state = |event: &Value| match event["kind"].as_str() {
        Some(
            "owner clarification"
            | "cleanup"
            | "cancel requested"
            | "remarks attached"
            | "writer thread"
            | "writer thread deletion"
            | "writer tool denied",
        ) => false,
        Some("scope allowed") => event["awaitingReply"] != true,
        Some("finished") => event["verdict"] != "closed",
        _ => true,
    };
    let index = records.iter().rposition(|row| {
        on_row("candidate");
        is_state(row)
    })?;
    let answer = &records[index];
    on_row("candidate");
    if answer != selected {
        return None;
    }
    let kind = answer["kind"].as_str()?;
    if !matches!(kind, "rr fix grant" | "rr writer scope approved") {
        return None;
    }
    let preceding = &records[..index];
    let wait = preceding
        .iter()
        .rev()
        .inspect(|_| on_row("candidate"))
        .find(|event| is_state(event))?;
    on_row("candidate");
    if wait["kind"] != "waiting" || answer["waitingSeq"] != wait["seq"] {
        return None;
    }
    if kind == "rr fix grant" {
        let mut visit = || on_row("fix proof");
        let (key, failed) = key_from_wait_records(preceding, wait, &mut visit).ok()?;
        fix_grant_records(&records[..=index], &key, &failed, &mut visit)
            .ok()
            .flatten()?;
        Some(RecordedRepairAnswer::FixGrant)
    } else {
        super::review_repair_writer::checked_scope_answer(
            &records[..=index],
            wait,
            answer,
            &mut || on_row("scope proof"),
        )
        .then_some(RecordedRepairAnswer::ScopeApproval)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RrFixGrant {
    pub(super) turns: u32,
    pub(super) direction: Option<String>,
}

fn valid_hex(value: &str, lengths: &[usize]) -> bool {
    lengths.contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn checkpoint(journal: &Journal, key: &RrCheckKey<'_>, failed: &RrReceiptId) -> Result<String> {
    checkpoint_records(journal.events(), key, failed, &mut || {})
}

fn attempt(records: &[Value], step: &str, visit: &mut dyn FnMut()) -> u32 {
    1 + records
        .iter()
        .inspect(|_| visit())
        .filter(|row| row["kind"] == "rerun" && row["step"] == step)
        .count() as u32
}

fn checkpoint_records(
    records: &[Value],
    key: &RrCheckKey<'_>,
    failed: &RrReceiptId,
    visit: &mut dyn FnMut(),
) -> Result<String> {
    let step = rr_checks_step(key.round, key.fixes_used);
    if key.round == 0
        || key.fixes_used > 3
        || key.apply_seq == 0
        || (key.fixes_used == 0) != key.last_fix.is_none()
        || !valid_hex(key.parent, &[40, 64])
        || !valid_hex(key.tree, &[40, 64])
        || !valid_hex(key.apply_digest, &[64])
        || !valid_hex(&failed.digest, &[64])
        || key
            .last_fix
            .is_some_and(|(_, digest)| !valid_hex(digest, &[64]))
        || attempt(records, &step, visit) != 1
    {
        return fail("Invalid repair checkpoint identity.");
    }
    let mut source = |name: &str, seq: u64, digest: &str| -> Result<()> {
        let rows: Vec<_> = records
            .iter()
            .inspect(|_| visit())
            .filter(|row| row["kind"] == "done" && row["step"] == name)
            .collect();
        if !rows.is_empty() {
            visit();
        }
        if attempt(records, name, visit) != 1
            || rows.len() != 1
            || rows[0]["round"] != key.round
            || rows[0]["attempt"] != 1
            || rows[0]["seq"] != seq
            || sha256_hex(rows[0]["result"].to_string()) != digest
        {
            return fail("Invalid repair source receipt.");
        }
        Ok(())
    };
    source(&rr_apply_step(key.round), key.apply_seq, key.apply_digest)?;
    let prior = if let Some((seq, digest)) = key.last_fix {
        if seq <= key.apply_seq {
            return fail("Invalid repair source ordering.");
        }
        source(&rr_apply_fix_step(key.round, key.fixes_used), seq, digest)?;
        seq
    } else {
        key.apply_seq
    };
    let binding = json!({ "step": step, "round": key.round, "fixesUsed": key.fixes_used,
        "parent": key.parent, "tree": key.tree,
        "apply": { "seq": key.apply_seq, "digest": key.apply_digest },
        "fix": key.last_fix.map(|(seq, digest)| json!({ "seq": seq, "digest": digest })) });
    let digest = sha256_hex(binding.to_string());
    let rows: Vec<_> = records
        .iter()
        .inspect(|_| visit())
        .filter(|row| {
            row["step"] == step
                && matches!(
                    row["kind"].as_str(),
                    Some("rr check bound" | "intent" | "done")
                )
        })
        .collect();
    let bound: Vec<_> = rows
        .iter()
        .inspect(|_| visit())
        .filter(|row| row["kind"] == "rr check bound")
        .collect();
    let intent: Vec<_> = rows
        .iter()
        .inspect(|_| visit())
        .filter(|row| row["kind"] == "intent")
        .collect();
    let done: Vec<_> = rows
        .iter()
        .inspect(|_| visit())
        .filter(|row| row["kind"] == "done")
        .collect();
    for _ in bound.iter().chain(&intent).chain(&done) {
        visit();
    }
    if bound.len() != 1
        || intent.len() != 1
        || done.len() != 1
        || rows
            .iter()
            .inspect(|_| visit())
            .any(|row| row["round"] != key.round || row["attempt"] != 1)
        || bound[0]["binding"] != binding
        || bound[0]["digest"] != digest
        || intent[0]["effect"] != "run checks"
        || intent[0]["tree"] != key.tree
        || intent[0]["digest"] != sha256_hex(key.tree)
    {
        return fail("Invalid repair check records.");
    }
    let b = bound[0]["seq"].as_u64().unwrap_or(0);
    let i = intent[0]["seq"].as_u64().unwrap_or(0);
    let d = done[0]["seq"].as_u64().unwrap_or(0);
    let result = &done[0]["result"];
    if prior >= b
        || b >= i
        || i >= d
        || d != failed.seq
        || sha256_hex(result.to_string()) != failed.digest
        || result["ok"] != false
        || result.get("refused").is_some()
        || result["evidence"].as_array().is_none_or(Vec::is_empty)
    {
        return fail("Invalid failed repair check.");
    }
    validate_result(result, key.tree, true)?;
    Ok(digest)
}

fn wait_body(round: u32, used: u32, failed: &RrReceiptId, digest: &str) -> Value {
    let question = if used == 3 {
        "All three fixes were used. Close or redefine the package."
    } else {
        "The repair allowance is exhausted. Grant additional fixes or close the package."
    };
    json!({ "kind": "waiting", "reason": "rr fix limit", "step": rr_checks_step(round, used),
        "round": round, "attempt": 1, "fixesUsed": used, "bindingDigest": digest,
        "check": { "seq": failed.seq, "digest": failed.digest }, "question": question })
}

fn bare(row: &Value) -> Value {
    let mut value = row.clone();
    if let Some(object) = value.as_object_mut() {
        object.remove("seq");
        object.remove("at");
    }
    value
}

fn exact_wait(row: &Value, body: &Value, check_seq: u64) -> bool {
    row["seq"].as_u64().is_some_and(|seq| seq > check_seq) && bare(row) == *body
}

fn saved_wait<'a>(
    journal: &'a Journal,
    key: &RrCheckKey<'_>,
    failed: &RrReceiptId,
    digest: &str,
) -> Result<Option<&'a Value>> {
    saved_wait_records(journal.events(), key, failed, digest, &mut || {})
}

fn saved_wait_records<'a>(
    records: &'a [Value],
    key: &RrCheckKey<'_>,
    failed: &RrReceiptId,
    digest: &str,
    visit: &mut dyn FnMut(),
) -> Result<Option<&'a Value>> {
    let body = wait_body(key.round, key.fixes_used, failed, digest);
    let rows: Vec<_> = records
        .iter()
        .inspect(|_| visit())
        .filter(|row| {
            row["kind"] == "waiting"
                && (row["check"]["seq"] == failed.seq
                    || (row["reason"] == "rr fix limit"
                        && (row["step"] == body["step"] || row["bindingDigest"] == digest)))
        })
        .collect();
    if !rows.is_empty() {
        visit();
    }
    if rows.len() > 1
        || rows
            .first()
            .is_some_and(|row| !exact_wait(row, &body, failed.seq))
    {
        return fail("Invalid repair fix wait.");
    }
    Ok(rows.first().copied())
}

pub(super) fn rr_fix_wait(
    journal: &mut Journal,
    key: &RrCheckKey<'_>,
    failed: &RrReceiptId,
) -> Result<Value> {
    let digest = checkpoint(journal, key, failed)?;
    if let Some(wait) = saved_wait(journal, key, failed, &digest)? {
        let wait = wait.clone();
        rr_fix_grant(journal, key, failed)?;
        return Ok(wait);
    }
    rr_fix_grant(journal, key, failed)?;
    journal.append(wait_body(key.round, key.fixes_used, failed, &digest))?;
    Ok(journal.events().last().expect("appended wait").clone())
}

pub(super) fn rr_fix_grant(
    journal: &Journal,
    key: &RrCheckKey<'_>,
    failed: &RrReceiptId,
) -> Result<Option<RrFixGrant>> {
    fix_grant_records(journal.events(), key, failed, &mut || {})
}

fn fix_grant_records(
    records: &[Value],
    key: &RrCheckKey<'_>,
    failed: &RrReceiptId,
    visit: &mut dyn FnMut(),
) -> Result<Option<RrFixGrant>> {
    let digest = checkpoint_records(records, key, failed, visit)?;
    let wait = saved_wait_records(records, key, failed, &digest, visit)?;
    let rows: Vec<_> = records
        .iter()
        .inspect(|_| visit())
        .filter(|row| {
            row["kind"] == "rr fix grant"
                && (row["step"] == rr_checks_step(key.round, key.fixes_used)
                    || row["check"]["seq"] == failed.seq
                    || row["bindingDigest"] == digest
                    || wait.is_some_and(|wait| row["waitingSeq"] == wait["seq"]))
        })
        .collect();
    if rows.len() > 1 || (!rows.is_empty() && wait.is_none()) {
        return fail("Invalid repair fix grants.");
    }
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    visit();
    visit();
    let wait = wait.expect("checked wait");
    let turns = row["turns"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    let direction = match row.get("fixDirection") {
        None => None,
        Some(value) => Some(
            value
                .as_str()
                .filter(|s| {
                    !s.trim().is_empty()
                        && *s == s.trim()
                        && !s.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
                })
                .ok_or_else(|| GatewayError("Invalid repair direction.".into()))?
                .to_string(),
        ),
    };
    let grant = RrFixGrant { turns, direction };
    let expected = grant_body(wait, &grant);
    if !allowance(Some(key.fixes_used)).permits(turns)
        || row["seq"].as_u64().unwrap_or(0) <= wait["seq"].as_u64().unwrap_or(0)
        || bare(row) != expected
    {
        return fail("Invalid repair fix grant.");
    }
    Ok(Some(grant))
}

fn rr_parse_fix(raw: &str, max: u32, max_chars: usize, max_bytes: usize) -> Result<RrFixGrant> {
    if raw.len() > max_bytes || raw.chars().count() > max_chars || raw.contains('\0') {
        return fail("Invalid repair answer size or content.");
    }
    let mut lines = raw.lines();
    let number = lines
        .next()
        .and_then(|line| line.strip_prefix("fix "))
        .unwrap_or("");
    let turns = number.parse::<u32>().unwrap_or(0);
    if turns == 0 || turns > max || turns.to_string() != number {
        return fail("Invalid repair fix count.");
    }
    let direction = match lines.next() {
        None => None,
        Some(line) => Some(
            line.strip_prefix("direction: ")
                .filter(|s| !s.contains('\r'))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| GatewayError("Invalid repair direction.".into()))?
                .to_string(),
        ),
    };
    if lines.next().is_some() {
        return fail("Unexpected repair answer line.");
    }
    Ok(RrFixGrant { turns, direction })
}

fn grant_body(wait: &Value, grant: &RrFixGrant) -> Value {
    let mut row = json!({ "kind": "rr fix grant", "step": wait["step"], "round": wait["round"],
        "attempt": 1, "waitingSeq": wait["seq"], "fixesUsed": wait["fixesUsed"],
        "bindingDigest": wait["bindingDigest"], "check": wait["check"], "turns": grant.turns });
    if let Some(direction) = &grant.direction {
        row["fixDirection"] = json!(direction);
    }
    row
}

fn key_from_wait<'a>(
    journal: &'a Journal,
    waiting: &Value,
) -> Result<(RrCheckKey<'a>, RrReceiptId)> {
    key_from_wait_records(journal.events(), waiting, &mut || {})
}

fn key_from_wait_records<'a>(
    records: &'a [Value],
    waiting: &Value,
    visit: &mut dyn FnMut(),
) -> Result<(RrCheckKey<'a>, RrReceiptId)> {
    let rows: Vec<_> = records
        .iter()
        .inspect(|_| visit())
        .filter(|row| row["kind"] == "rr check bound" && row["step"] == waiting["step"])
        .collect();
    if rows.len() != 1 {
        return fail("Missing repair check binding.");
    }
    visit();
    let b = &rows[0]["binding"];
    let number = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
    let text = |v: &'a Value| {
        v.as_str()
            .ok_or_else(|| GatewayError("Invalid repair check binding.".into()))
    };
    let fix = if b["fix"].is_null() {
        None
    } else {
        Some((
            b["fix"]["seq"].as_u64().unwrap_or(0),
            text(&b["fix"]["digest"])?,
        ))
    };
    let key = RrCheckKey {
        round: number(&b["round"]).unwrap_or(0),
        fixes_used: number(&b["fixesUsed"]).unwrap_or(u32::MAX),
        parent: text(&b["parent"])?,
        tree: text(&b["tree"])?,
        apply_seq: b["apply"]["seq"].as_u64().unwrap_or(0),
        apply_digest: text(&b["apply"]["digest"])?,
        last_fix: fix,
    };
    let failed = RrReceiptId {
        seq: waiting["check"]["seq"].as_u64().unwrap_or(0),
        digest: waiting["check"]["digest"]
            .as_str()
            .unwrap_or("")
            .to_string(),
    };
    Ok((key, failed))
}

fn rr_fix_reply(journal: &Journal, waiting: &Value, grant: &RrFixGrant) -> Result<Value> {
    if journal.last_event() != Some(waiting) {
        return fail("Repair wait is no longer current.");
    }
    let (key, failed) = key_from_wait(journal, waiting)?;
    if rr_fix_grant(journal, &key, &failed)?.is_some()
        || !allowance(Some(key.fixes_used)).permits(grant.turns)
        || grant.direction.as_ref().is_some_and(|s| {
            s.trim().is_empty()
                || *s != s.trim()
                || s.chars().any(|c| matches!(c, '\0' | '\r' | '\n'))
        })
        || saved_wait(journal, &key, &failed, &checkpoint(journal, &key, &failed)?)?
            != Some(waiting)
    {
        return fail("Invalid repair fix reply.");
    }
    Ok(grant_body(waiting, grant))
}

enum RrReplyAction<'a> {
    Fix(&'a str),
    Scope(&'a str),
}

pub(super) fn rr_is_reply_stop(waiting: &Value) -> bool {
    matches!(
        waiting["reason"].as_str(),
        Some("rr fix limit" | "rr writer scope" | "rr apply refusal")
    )
}

#[derive(Clone, Copy)]
enum ReplyStop {
    Grant { max: u32 },
    Exhausted,
    Unusable(&'static str),
    Scope,
    ApplyRefusal,
}

fn fixes_used(waiting: &Value) -> Option<u32> {
    waiting["fixesUsed"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
}

fn allowance(used: Option<u32>) -> ReplyStop {
    match used.and_then(|used| 3_u32.checked_sub(used)) {
        Some(0) => ReplyStop::Exhausted,
        Some(max) => ReplyStop::Grant { max },
        None => ReplyStop::Unusable("The saved fix count is invalid."),
    }
}

fn classify_fix_wait(waiting: &Value) -> ReplyStop {
    let Some(used @ 0..=3) = fixes_used(waiting) else {
        return ReplyStop::Unusable("The saved fix count is invalid.");
    };
    let round = waiting["round"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    if round == 0 {
        return ReplyStop::Unusable("The saved repair round is invalid.");
    }
    let seq = waiting["check"]["seq"].as_u64().unwrap_or(0);
    let check = waiting["check"]["digest"].as_str().unwrap_or("");
    let binding = waiting["bindingDigest"].as_str().unwrap_or("");
    if seq == 0 || !valid_hex(check, &[64]) || !valid_hex(binding, &[64]) {
        return ReplyStop::Unusable("The saved checkpoint reference is invalid.");
    }
    let failed = RrReceiptId {
        seq,
        digest: check.into(),
    };
    let body = wait_body(round, used, &failed, binding);
    if !exact_wait(waiting, &body, seq) {
        return ReplyStop::Unusable("The saved wait differs from the expected checkpoint wait.");
    }
    allowance(Some(used))
}

fn saved_reply_stop(waiting: &Value) -> Option<ReplyStop> {
    match waiting["reason"].as_str()? {
        "rr fix limit" => Some(classify_fix_wait(waiting)),
        "rr writer scope" => Some(ReplyStop::Scope),
        "rr apply refusal" => Some(ReplyStop::ApplyRefusal),
        _ => None,
    }
}

impl ReplyStop {
    fn permits(self, turns: u32) -> bool {
        matches!(self, Self::Grant { max } if (1..=max).contains(&turns))
    }

    fn guidance(self, id: &str) -> String {
        let close = format!("zodchi flow close {id} --reason <text>");
        let redefine = |reason| {
            format!("{reason} Use {close} and define a new package if the repair should change.")
        };
        match self {
            Self::Grant { max } => format!("Use zodchi flow reply {id} --file <answer.txt> with fix N from 1 to {max} and an optional direction: <one sentence> line."),
            Self::Exhausted => redefine("All three fixes were used."),
            Self::Unusable(reason) => redefine(reason),
            Self::Scope => format!("Use zodchi flow reply {id} --allow-files <file.json> with exactly the listed paths."),
            Self::ApplyRefusal => format!("Resolve the refusal before running {}. An answer is not a retry. Use {close} to close the run.", owner_io::resume_command(id)),
        }
    }

    fn action<'a>(
        self,
        id: &str,
        file: Option<&'a str>,
        allow_files: Option<&'a str>,
        other_flags: bool,
    ) -> Result<RrReplyAction<'a>> {
        match (self, file, allow_files, other_flags) {
            (Self::Grant { .. }, Some(file), None, false) => Ok(RrReplyAction::Fix(file)),
            (Self::Scope, None, Some(file), false) => Ok(RrReplyAction::Scope(file)),
            _ => Err(GatewayError(self.guidance(id))),
        }
    }
}

// Flag selection can be exercised with just the reason and count.
#[cfg(test)]
fn rr_reply_action<'a>(
    id: &str,
    waiting: &Value,
    file: Option<&'a str>,
    allow_files: Option<&'a str>,
    other_flags: bool,
) -> Result<RrReplyAction<'a>> {
    let stop = if waiting["reason"] == "rr fix limit" {
        allowance(fixes_used(waiting))
    } else {
        saved_reply_stop(waiting).ok_or_else(|| GatewayError("Unknown repair stop.".into()))?
    };
    stop.action(id, file, allow_files, other_flags)
}

pub(super) fn rr_answer_form(
    id: &str,
    waiting: &Value,
    max_chars: usize,
    max_bytes: usize,
) -> Option<Value> {
    let stop = saved_reply_stop(waiting)?;
    let close = json!(["zodchi", "flow", "close", id, "--reason", "<text>"]);
    let form = match stop {
        ReplyStop::Grant { max } => {
            json!({ "kind": "rr fix limit", "command": format!("zodchi flow reply {id} --file <answer.txt>"),
                "options": ["fix"], "maxAdditional": max,
                "template": format!("Choose fix N from 1 to {max}.\nfix 1\ndirection: <one sentence>\nThe direction line is optional. The file is limited to {max_chars} Unicode characters and {max_bytes} bytes."),
                "maxChars": max_chars, "maxBytes": max_bytes, "closeCommand": close })
        }
        ReplyStop::Scope => {
            json!({ "kind": "rr writer scope", "command": format!("zodchi flow reply {id} --allow-files <file.json>"),
            "options": ["--allow-files"], "paths": waiting["scope"], "template": worktree::scope_template(&waiting["scope"]),
            "instruction": "Provide exactly the listed paths.", "closeCommand": close })
        }
        ReplyStop::ApplyRefusal => {
            json!({ "kind": "rr apply refusal", "command": owner_io::resume_command(id), "options": [],
            "instruction": "Resolve the refusal before running this command. An answer is not a retry.", "closeCommand": close })
        }
        ReplyStop::Exhausted | ReplyStop::Unusable(_) => {
            json!({ "kind": "rr fix limit", "options": [], "instruction": stop.guidance(id), "closeCommand": close })
        }
    };
    Some(form)
}

pub(super) fn rr_handle_reply(
    journal: &mut Journal,
    reply: &ReplyInput<'_>,
    input: &ReplyHooks,
    context: &[&str],
    waiting: &Value,
) -> Result<Exit> {
    let stop =
        saved_reply_stop(waiting).ok_or_else(|| GatewayError("Unknown repair stop.".into()))?;
    let refusal = || GatewayError(stop.guidance(reply.id));
    let action = stop.action(
        reply.id,
        reply.file,
        reply.allow_files,
        !context.is_empty() || reply.answered.is_some() || reply.no_new_decisions,
    )?;
    let (grant, files) = match (stop, action) {
        (ReplyStop::Grant { max }, RrReplyAction::Fix(file)) => {
            let raw = (input.read_input)(file, false).map_err(|_| refusal())?;
            let mut grant =
                rr_parse_fix(&raw, max, input.max_chars, input.max_bytes).map_err(|_| refusal())?;
            if let Some(direction) = &grant.direction {
                let scrubber = super::owner_io::owner_scrubber(reply.config, reply.run)?;
                grant.direction = Some(
                    scrubber.text(direction, &(input.private_places)(reply.config, reply.run)),
                );
            }
            (Some(grant), None)
        }
        (ReplyStop::Scope, RrReplyAction::Scope(file)) => {
            let files =
                worktree::scope_paths(reply.run, &Value::Null, file).map_err(|_| refusal())?;
            let submitted = files.as_array().ok_or_else(refusal)?;
            let saved = waiting["scope"].as_array().ok_or_else(refusal)?;
            let a: BTreeSet<_> = submitted.iter().filter_map(Value::as_str).collect();
            let b: BTreeSet<_> = saved.iter().filter_map(Value::as_str).collect();
            if a.len() != submitted.len() || b.len() != saved.len() || a != b {
                return Err(refusal());
            }
            (None, Some(waiting["scope"].clone()))
        }
        _ => return Err(refusal()),
    };
    journal.load()?;
    if journal.last_event() != Some(waiting) {
        return fail("Repair wait is no longer current.");
    }
    let receipt = if let Some(grant) = grant {
        rr_fix_reply(journal, waiting, &grant)?
    } else {
        rr_scope_reply(journal, waiting, files.as_ref().expect("scope files"))?
    };
    journal.append(receipt)?;
    let mut result = json!({ "runId": reply.id, "status": "ready", "step": waiting["step"], "answeredQuestions": [1] });
    if let Some(files) = files {
        result["allowFiles"] = files;
    }
    Ok(Exit { code: 0, result })
}

#[test]
fn malformed_fix_wait_gives_the_same_close_instruction_on_a_live_reply() {
    let id = "invalid-fix-wait";
    let dir = checks::temp_dir(id, "reply").unwrap();
    let run = json!({});
    let mut journal = Journal::create(&dir, id, &run).unwrap();
    let config = Config {
        root: None,
        jobs_dir: None,
        home: dir.clone(),
        roles_dir: dir.clone(),
        codex_bin: PathBuf::new(),
        accounts: Vec::new(),
        max_parallel_jobs: 1,
        standalone: true,
    };
    let reply = ReplyInput {
        id,
        config: &config,
        run: &run,
        file: Some("answer.txt"),
        allow_files: None,
        answered: None,
        no_new_decisions: false,
    };
    let hooks = ReplyHooks {
        check_reply_open: |_, _| Ok(()),
        no_scope_wait: |_| unreachable!(),
        read_input: |_, _| panic!("An invalid wait must be refused before reading the file."),
        private_places: |_, _| unreachable!(),
        record_answer: |_, _, _, _| unreachable!(),
        max_chars: 100,
        max_bytes: 200,
    };
    journal.append(json!({ "kind": "done" })).unwrap();
    let failed = RrReceiptId {
        seq: 1,
        digest: "a".repeat(64),
    };
    let mut wrong_step = wait_body(1, 2, &failed, &"b".repeat(64));
    let mut no_question = wrong_step.clone();
    no_question.as_object_mut().unwrap().remove("question");
    wrong_step["step"] = json!(rr_checks_step(1, 1));
    for row in [no_question, wrong_step] {
        journal.append(row).unwrap();
        let waiting = journal.events().last().unwrap().clone();
        let form = rr_answer_form(id, &waiting, 100, 200).unwrap();
        let error = rr_handle_reply(&mut journal, &reply, &hooks, &[], &waiting)
            .err()
            .expect("invalid wait accepted");
        assert_eq!(form["options"], json!([]));
        assert!(form.get("command").is_none());
        assert_eq!(form["instruction"], error.0);
        assert!(error
            .0
            .contains("zodchi flow close invalid-fix-wait --reason <text>"));
        assert!(!error.0.contains("--file"));
        assert_eq!(journal.events().last(), Some(&waiting));
    }
    checks::remove(&dir);
}

#[cfg(any(test, feature = "repair-status-test-fixtures"))]
#[path = "review_repair_status_fixtures.rs"]
pub mod status_fixtures;

#[cfg(test)]
#[path = "review_repair_replies_tests.rs"]
mod tests;
