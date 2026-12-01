use super::{invalid, object, Area, Policy};
use crate::{checks::TimedCheck, journal::Journal};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use zodchi_core::util::{fail, Result};

#[derive(Debug)]
pub(super) struct PreReview {
    always: Vec<TimedCheck>,
    areas: BTreeMap<String, Vec<TimedCheck>>,
}

impl PreReview {
    pub(super) fn parse(value: &Value, areas: &[Area]) -> Result<Self> {
        object(value, "preReview", &["always", "areas"])?;
        let mut keys = BTreeSet::new();
        for area in areas {
            if !keys.insert(area.paths[0].as_str()) {
                return Err(invalid("preReview", "duplicate first area path"));
            }
        }
        let mut ids = BTreeSet::new();
        let mut rows = |value: &Value| -> Result<Vec<TimedCheck>> {
            value
                .as_array()
                .ok_or_else(|| invalid("preReview", "expected an array"))?
                .iter()
                .map(|row| {
                    object(row, "preReview", &["id", "cmd", "timeoutSec"])?;
                    let id = row["id"]
                        .as_str()
                        .filter(|s| {
                            s.len() <= 64
                                && s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                                && s.bytes().all(|b| {
                                    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
                                })
                        })
                        .ok_or_else(|| invalid("preReview", "invalid id"))?;
                    if !ids.insert(id.to_owned()) {
                        return Err(invalid("preReview", "duplicate id"));
                    }
                    let cmd = row["cmd"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                        .ok_or_else(|| invalid("preReview", "invalid command"))?;
                    let timeout_sec = row["timeoutSec"]
                        .as_u64()
                        .filter(|n| (1..=600).contains(n))
                        .ok_or_else(|| invalid("preReview", "invalid timeout"))?;
                    Ok(TimedCheck {
                        id: id.into(),
                        cmd: cmd.into(),
                        timeout_sec,
                    })
                })
                .collect()
        };
        let always = value
            .get("always")
            .map(&mut rows)
            .transpose()?
            .unwrap_or_default();
        let mut selected = BTreeMap::new();
        if let Some(map) = value.get("areas") {
            for (key, list) in map
                .as_object()
                .ok_or_else(|| invalid("preReview", "areas must be an object"))?
            {
                if !keys.contains(key.as_str()) {
                    return Err(invalid("preReview", "unknown area"));
                }
                selected.insert(key.clone(), rows(list)?);
            }
        }
        Ok(Self {
            always,
            areas: selected,
        })
    }
}

pub struct PreReviewSelection {
    pub checks: Vec<TimedCheck>,
    pub matched_areas: Vec<String>,
    pub areas_without_checks: Vec<String>,
}

pub fn select_pre_review(touched_paths: &[&str], policy: &Policy) -> Option<PreReviewSelection> {
    let config = policy.pre_review.as_ref()?;
    let mut result = PreReviewSelection {
        checks: config.always.clone(),
        matched_areas: vec![],
        areas_without_checks: vec![],
    };
    for area in &policy.areas {
        if touched_paths.iter().any(|path| area.matches(path)) {
            let key = &area.paths[0];
            result.matched_areas.push(key.clone());
            match config.areas.get(key) {
                Some(checks) if !checks.is_empty() => result.checks.extend(checks.iter().cloned()),
                _ => result.areas_without_checks.push(key.clone()),
            }
        }
    }
    Some(result)
}

pub fn pin_pre_review(
    journal: &mut Journal,
    policy: &Policy,
    step: &str,
    round: u32,
    integration: &Value,
) -> Result<Option<PreReviewSelection>> {
    if policy.pre_review.is_none() {
        return Ok(None);
    }
    let paths = integration["changedPaths"]
        .as_array()
        .ok_or_else(|| invalid("preReview", "missing changed paths"))?
        .iter()
        .map(|p| {
            p.as_str()
                .ok_or_else(|| invalid("preReview", "invalid changed path"))
        })
        .collect::<Result<Vec<_>>>()?;
    let selected = select_pre_review(&paths, policy).expect("configured preReview");
    let expected = json!({ "kind": "pre-review plan", "phase": "preReview", "step": step, "round": round, "tree": integration["tree"], "policyBlob": policy.blob, "checkIds": selected.checks.iter().map(|c| &c.id).collect::<Vec<_>>(), "matchedAreas": selected.matched_areas, "areasWithoutChecks": selected.areas_without_checks });
    let mut saved = journal
        .events()
        .iter()
        .filter(|e| e["step"] == step && e["kind"] == "pre-review plan");
    if let Some(event) = saved.next() {
        if saved.next().is_some()
            || journal.events().iter().any(|earlier| {
                earlier["step"] == step
                    && (earlier["effect"] == "run checks"
                        || earlier["kind"] == "check started"
                        || earlier["kind"] == "check ended"
                        || earlier["kind"] == "done")
                    && earlier["seq"].as_u64().unwrap_or(0) < event["seq"].as_u64().unwrap_or(0)
            })
            || expected
                .as_object()
                .unwrap()
                .iter()
                .any(|(k, v)| event.get(k) != Some(v))
        {
            return fail("The saved pre-review plan is inconsistent.");
        }
    } else {
        if journal.events().iter().any(|e| {
            e["step"] == step
                && (e["effect"] == "run checks"
                    || e["kind"] == "check started"
                    || e["kind"] == "check ended"
                    || e["kind"] == "done")
        }) {
            return fail("The saved pre-review plan is missing.");
        }
        journal.append(expected)?;
    }
    Ok(Some(selected))
}
