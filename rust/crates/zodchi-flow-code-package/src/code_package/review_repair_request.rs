#![cfg_attr(not(test), allow(dead_code))]

#[path = "review_repair_prepare.rs"]
pub(crate) mod review_repair_prepare;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};
use zodchi_flow_engine::models::{ClaudeGate, Pick};
use zodchi_flow_engine::patch::{self, Patch};

use super::super::review_repair_plan::{
    Admission, FileFindings, PathFact, RepairOffer, ReviewVerdict, SizeVerdict,
};

pub(crate) fn resolve_repair_confirmer(
    table: &Map<String, Value>,
    repairer: &Pick,
    mut codex: impl FnMut() -> Result<(), String>,
) -> Result<(Pick, Vec<String>), String> {
    let mut gate = ClaudeGate::of(table);
    let mut skipped = Vec::new();
    let mut availability = None;
    let pick = gate.one_shot(table, "repairConfirmer", None, &mut skipped, |pick| {
        if pick.provider == repairer.provider && pick.model == repairer.model {
            return Err("the same model as the repairer".into());
        }
        if pick.model.trim().is_empty() || pick.effort.trim().is_empty() {
            return Err("model and effort must be nonblank".into());
        }
        if pick.provider == "codex" {
            return availability.get_or_insert_with(&mut codex).clone();
        }
        Ok(())
    })?;
    Ok((pick, skipped))
}

fn valid_pick(pick: &Pick) -> Result<(), String> {
    if pick.model.trim().is_empty() || pick.effort.trim().is_empty() {
        return Err("model and effort must be nonblank".into());
    }
    match pick.provider.as_str() {
        "codex" if pick.account.is_empty() => Ok(()),
        "claude" if !pick.account.trim().is_empty() => Ok(()),
        _ => Err("invalid provider or account".into()),
    }
}

fn stored_pick(value: &Value) -> Result<Pick, String> {
    let fields = value.as_object().ok_or("pick must be an object")?;
    for name in ["provider", "model", "effort"] {
        if !fields.get(name).is_some_and(Value::is_string) {
            return Err(format!("invalid {name}"));
        }
    }
    if fields.get("provider").and_then(Value::as_str) == Some("codex")
        && fields.contains_key("account")
    {
        return Err("codex account must be absent".into());
    }
    if fields.contains_key("account") && !fields["account"].is_string() {
        return Err("invalid account".into());
    }
    let pick = Pick::from_json(value);
    valid_pick(&pick)?;
    Ok(pick)
}

fn reviewer(run: &Value) -> Result<Pick, String> {
    if run.pointer("/inputs/args/reviewRepair") != Some(&Value::Bool(true)) {
        return Err("review repair is not enabled".into());
    }
    let pair = run
        .get("pair")
        .and_then(Value::as_object)
        .ok_or("invalid pair")?;
    stored_pick(pair.get("reviewer").ok_or("missing reviewer")?)
}

fn independent(reviewer: &Pick, confirmer: &Pick) -> Result<(), String> {
    if reviewer.provider == confirmer.provider && reviewer.model == confirmer.model {
        return Err("the same model as the repairer".into());
    }
    Ok(())
}

pub(crate) fn pinned_repair_confirmer(run: &Value) -> Result<Pick, String> {
    let reviewer = reviewer(run)?;
    if run
        .get("reviewRepairProtocolVersion")
        .and_then(Value::as_u64)
        != Some(1)
    {
        return Err("invalid repair protocol version".into());
    }
    let value = run
        .pointer("/pair/repairConfirmer")
        .ok_or("missing confirmer")?;
    let pick = stored_pick(value)?;
    if *value != pick.to_json() {
        return Err("noncanonical confirmer".into());
    }
    independent(&reviewer, &pick)?;
    Ok(pick)
}

pub(crate) fn pin_repair_confirmer(run: &mut Value, pick: &Pick) -> Result<(), String> {
    let reviewer = reviewer(run)?;
    valid_pick(pick)?;
    independent(&reviewer, pick)?;
    let pair = run["pair"].as_object().expect("validated pair");
    if pair.contains_key("repairConfirmer") || run.get("reviewRepairProtocolVersion").is_some() {
        if pinned_repair_confirmer(run)?.to_json() != pick.to_json() {
            return Err("confirmer differs from saved pin".into());
        }
        return Ok(());
    }
    run["pair"]["repairConfirmer"] = pick.to_json();
    run["reviewRepairProtocolVersion"] = json!(1);
    Ok(())
}

fn string() -> Value {
    json!({"type": "string"})
}

fn choice(values: &[&str]) -> Value {
    json!({"type": "string", "enum": values})
}

fn array(item: Value) -> Value {
    json!({"type": "array", "items": item})
}

fn nullable(item: Value) -> Value {
    json!({"anyOf": [item, {"type": "null"}]})
}

fn object(fields: &[(&str, Value)]) -> Value {
    let properties: serde_json::Map<String, Value> = fields
        .iter()
        .map(|(name, value)| ((*name).to_string(), value.clone()))
        .collect();
    let required: Vec<&str> = fields.iter().map(|(name, _)| *name).collect();
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

pub(crate) fn repair_review_schema() -> Value {
    let edit = object(&[("old", string()), ("new", string())]);
    let change = object(&[
        ("op", choice(&["create", "modify", "delete", "rename"])),
        ("path", string()),
        ("from", nullable(string())),
        ("baseBlob", nullable(string())),
        ("content", nullable(string())),
        ("edits", nullable(array(edit))),
    ]);
    let patch = object(&[
        ("status", choice(&["done", "blocked"])),
        ("summary", string()),
        ("changes", array(change)),
        ("unverified", array(string())),
        ("questions", array(string())),
    ]);
    let mapping = object(&[("path", string()), ("mustFixIds", array(string()))]);
    let offer = object(&[
        ("kind", choice(&["cannot_supply", "proposed"])),
        ("patch", nullable(patch)),
        ("fileFindings", array(mapping)),
    ]);
    let finding = object(&[
        ("id", string()),
        ("severity", choice(&["important", "nit"])),
        ("location", string()),
        ("problem", string()),
        ("consequence", string()),
        ("fix", string()),
        ("blocker", nullable(string())),
    ]);
    let gap = object(&[("id", string()), ("what", string()), ("why", string())]);
    object(&[
        (
            "verdict",
            choice(&["approved", "changes_requested", "blocked"]),
        ),
        ("summary", string()),
        ("findings", array(finding)),
        ("notVerified", array(string())),
        ("gaps", array(gap)),
        ("repair", nullable(offer)),
    ])
}

pub(crate) fn repair_confirmation_schema() -> Value {
    let disposition = object(&[
        ("id", string()),
        ("state", choice(&["resolved", "unresolved"])),
        ("evidence", string()),
    ]);
    let finding = object(&[
        ("id", string()),
        ("hunkId", string()),
        ("problem", string()),
        ("consequence", string()),
        ("fix", string()),
    ]);
    let hunk = object(&[("hunkId", string()), ("evidence", string())]);
    let sibling = object(&[("contextId", string()), ("evidence", string())]);
    object(&[
        ("verdict", choice(&["confirmed", "changes_requested"])),
        ("summary", string()),
        ("dispositions", array(disposition)),
        ("newMustFix", array(finding)),
        ("unaccountedHunks", array(hunk)),
        ("siblingCases", array(sibling)),
    ])
}

fn validate(value: &Value, schema: &Value) -> Result<(), String> {
    if let Some(options) = schema.get("anyOf").and_then(Value::as_array) {
        return if options.iter().any(|option| validate(value, option).is_ok()) {
            Ok(())
        } else {
            Err("invalid nullable value".into())
        };
    }
    match schema["type"].as_str() {
        Some("null") if value.is_null() => Ok(()),
        Some("string") if value.is_string() => {
            if schema
                .get("enum")
                .is_some_and(|items| !items.as_array().is_some_and(|items| items.contains(value)))
            {
                return Err("invalid enum value".into());
            }
            Ok(())
        }
        Some("array") => {
            let items = value.as_array().ok_or("expected array")?;
            for item in items {
                validate(item, &schema["items"])?;
            }
            Ok(())
        }
        Some("object") => {
            let fields = value.as_object().ok_or("expected object")?;
            let properties = schema["properties"].as_object().ok_or("invalid schema")?;
            if fields.len() != properties.len() {
                return Err("incorrect object fields".into());
            }
            for (name, field_schema) in properties {
                validate(fields.get(name).ok_or("missing field")?, field_schema)?;
            }
            Ok(())
        }
        _ => Err("invalid value type".into()),
    }
}

fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, String> {
    value[field]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("{field} must be nonblank"))
}

fn id(value: &str) -> bool {
    let mut bytes = value.bytes();
    value.len() <= 64
        && bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn rows<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value[field].as_array().expect("validated array")
}

pub(crate) struct RepairReview {
    answer: Value,
    must_fix_ids: Vec<String>,
    patch: Option<Patch>,
    mappings: Vec<FileFindings>,
}

impl RepairReview {
    pub(crate) fn answer(&self) -> &Value {
        &self.answer
    }

    pub(crate) fn admission<'a>(
        &'a self,
        repo_norm: &'a str,
        claimed: &'a BTreeMap<String, bool>,
        facts: &'a BTreeMap<String, PathFact>,
        screening_passed: bool,
        size: SizeVerdict,
    ) -> Admission<'a> {
        let verdict = match self.answer["verdict"].as_str().expect("validated verdict") {
            "approved" => ReviewVerdict::Approved,
            "blocked" => ReviewVerdict::Blocked,
            _ => ReviewVerdict::ChangesRequested,
        };
        let offer = if let Some(patch) = &self.patch {
            RepairOffer::Proposed {
                patch,
                file_findings: &self.mappings,
            }
        } else if self.answer["repair"].is_null() {
            RepairOffer::NotSupplied
        } else {
            RepairOffer::CannotSupply
        };
        Admission {
            verdict,
            open_evidence_gap: !rows(&self.answer, "gaps").is_empty(),
            screening_passed,
            must_fix_ids: &self.must_fix_ids,
            offer,
            repo_norm,
            claimed,
            facts,
            size,
        }
    }
}

pub(crate) fn parse_repair_review(answer: &Value) -> Result<RepairReview, String> {
    validate(answer, &repair_review_schema())?;
    text(answer, "summary")?;
    let mut gaps = BTreeSet::new();
    for gap in rows(answer, "gaps") {
        let gap_id = text(gap, "id")?;
        if !id(gap_id) || !gaps.insert(gap_id) {
            return Err("invalid or duplicate gap ID".into());
        }
        text(gap, "what")?;
        text(gap, "why")?;
    }
    let mut findings = BTreeSet::new();
    let mut must_fix_ids = Vec::new();
    for finding in rows(answer, "findings") {
        let finding_id = text(finding, "id")?;
        if !id(finding_id) || !findings.insert(finding_id) {
            return Err("invalid or duplicate finding ID".into());
        }
        for field in ["location", "problem", "consequence", "fix"] {
            text(finding, field)?;
        }
        if finding["blocker"]
            .as_str()
            .is_some_and(|blocker| !gaps.contains(blocker))
        {
            return Err("unknown gap ID".into());
        }
        if finding["severity"] == "important" {
            must_fix_ids.push(finding_id.to_string());
        }
    }
    let offer = &answer["repair"];
    let mut mappings = Vec::new();
    let mut patch = None;
    if !offer.is_null() {
        for mapping in rows(offer, "fileFindings") {
            mappings.push(FileFindings {
                path: mapping["path"]
                    .as_str()
                    .expect("validated path")
                    .to_string(),
                must_fix_ids: rows(mapping, "mustFixIds")
                    .iter()
                    .map(|v| v.as_str().expect("validated ID").to_string())
                    .collect(),
            });
        }
        if offer["kind"] == "cannot_supply" {
            if !offer["patch"].is_null() || !mappings.is_empty() {
                return Err("cannot_supply has no patch or mappings".into());
            }
        } else {
            if offer["patch"].is_null() {
                return Err("proposed requires a patch".into());
            }
            text(&offer["patch"], "summary")?;
            patch = Some(patch::parse(&offer["patch"])?);
        }
    }
    Ok(RepairReview {
        answer: answer.clone(),
        must_fix_ids,
        patch,
        mappings,
    })
}

pub(crate) struct ConfirmationScope<'a> {
    pub(crate) outstanding_ids: &'a [&'a str],
    pub(crate) known_finding_ids: &'a [&'a str],
    pub(crate) hunk_ids: &'a [&'a str],
    pub(crate) sibling_ids: &'a [&'a str],
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConfirmationVerdict {
    Confirmed,
    ChangesRequested,
}

pub(crate) struct Confirmation {
    answer: Value,
    pub(crate) verdict: ConfirmationVerdict,
    pub(crate) resolved_ids: Vec<String>,
    pub(crate) unresolved_ids: Vec<String>,
}

impl Confirmation {
    pub(crate) fn answer(&self) -> &Value {
        &self.answer
    }
}

pub(crate) fn parse_confirmation(
    answer: &Value,
    scope: &ConfirmationScope<'_>,
) -> Result<Confirmation, String> {
    validate(answer, &repair_confirmation_schema())?;
    text(answer, "summary")?;
    let mut seen = BTreeSet::new();
    let mut resolved_ids = Vec::new();
    let mut unresolved_ids = Vec::new();
    for disposition in rows(answer, "dispositions") {
        let finding_id = text(disposition, "id")?;
        if !scope.outstanding_ids.contains(&finding_id) || !seen.insert(finding_id) {
            return Err("unknown or duplicate disposition".into());
        }
        text(disposition, "evidence")?;
        if disposition["state"] == "resolved" {
            resolved_ids.push(finding_id.to_string());
        } else {
            unresolved_ids.push(finding_id.to_string());
        }
    }
    if seen.len() != scope.outstanding_ids.len() {
        return Err("missing disposition".into());
    }
    let mut new_ids = BTreeSet::new();
    let mut anchors = BTreeSet::new();
    for finding in rows(answer, "newMustFix") {
        let finding_id = text(finding, "id")?;
        let hunk = text(finding, "hunkId")?;
        if !id(finding_id)
            || scope.known_finding_ids.contains(&finding_id)
            || scope.outstanding_ids.contains(&finding_id)
            || !new_ids.insert(finding_id)
            || !scope.hunk_ids.contains(&hunk)
        {
            return Err("invalid new finding reference".into());
        }
        anchors.insert(hunk);
        for field in ["problem", "consequence", "fix"] {
            text(finding, field)?;
        }
    }
    let mut hunks = BTreeSet::new();
    for item in rows(answer, "unaccountedHunks") {
        let hunk = text(item, "hunkId")?;
        if !scope.hunk_ids.contains(&hunk) || !anchors.contains(hunk) || !hunks.insert(hunk) {
            return Err("invalid unaccounted hunk".into());
        }
        text(item, "evidence")?;
    }
    let mut siblings = BTreeSet::new();
    for item in rows(answer, "siblingCases") {
        let sibling = text(item, "contextId")?;
        if !scope.sibling_ids.contains(&sibling) || !siblings.insert(sibling) {
            return Err("invalid sibling reference".into());
        }
        text(item, "evidence")?;
    }
    let verdict = if answer["verdict"] == "confirmed" {
        if !unresolved_ids.is_empty() || !new_ids.is_empty() || !hunks.is_empty() {
            return Err("contradictory confirmation".into());
        }
        ConfirmationVerdict::Confirmed
    } else {
        if unresolved_ids.is_empty() && new_ids.is_empty() {
            return Err("changes requested without an obligation".into());
        }
        ConfirmationVerdict::ChangesRequested
    };
    Ok(Confirmation {
        answer: answer.clone(),
        verdict,
        resolved_ids,
        unresolved_ids,
    })
}
