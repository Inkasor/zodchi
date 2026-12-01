use crate::branch_review::review_steps;
use serde_json::{json, Map, Value};
use zodchi_core::{job::LIMIT_PROMPT, util::Result};
use zodchi_flow_engine::models;

pub struct SplitInput<'a> {
    pub paths: &'a [String],
    pub receipt_bytes: &'a [usize],
    pub unsupported: &'a [String],
    pub largest: &'a str,
    pub measure: &'a dyn Fn(usize, usize) -> Result<usize>,
}
pub struct BudgetRefusal {
    pub reason: String,
    pub split: Value,
}
pub struct PreviewModels<'a> {
    pub table: std::result::Result<&'a Map<String, Value>, &'a str>,
    pub authors: &'a [String],
    pub architecture: bool,
    pub role_checks: &'a [std::result::Result<(), String>],
}
pub enum PreflightDecision {
    Launch,
    Refused {
        reason: String,
        split: Value,
    },
    NeedsRole(&'static str),
    Preview {
        models: Option<Map<String, Value>>,
        refusal: Option<String>,
        split: Option<Value>,
    },
}
enum ModelError {
    Reason(String),
    NeedsRole(&'static str),
}

pub fn branch_review_budget(
    needed: usize,
    split: Option<SplitInput<'_>>,
) -> Result<Option<BudgetRefusal>> {
    if needed <= LIMIT_PROMPT {
        return Ok(None);
    }
    let input = split.expect("split facts required above the prompt limit");
    let largest = input.largest;
    if !input.unsupported.is_empty() {
        return Ok(Some(BudgetRefusal { split: json!([]), reason: format!("Review material needs {needed} bytes with its reserve (gateway limit {LIMIT_PROMPT} bytes). Largest contributions are {largest}. No split can use args.exclude for these paths: {}. Use a smaller committed range or remove optional context.", input.unsupported.join(", ")) }));
    }
    let n = input.paths.len();
    let mut remaining_receipts = vec![0usize; n + 1];
    for index in (0..n).rev() {
        remaining_receipts[index] =
            remaining_receipts[index + 1].saturating_add(input.receipt_bytes[index]);
    }
    let mut best: Vec<Option<(usize, usize, usize, usize)>> = vec![None; n + 1];
    best[n] = Some((0, 0, n, 0));
    for start in (0..n).rev() {
        for end in start + 1..=n {
            let size = (input.measure)(start, end)?;
            // Oversized single files remain actionable when no all-fitting partition
            // exists. Prefer fewer such files, then fewer parts, then the longest
            // first part, matching the previous greedy choice on ties.
            if size <= LIMIT_PROMPT || end == start + 1 {
                let (oversized, count, _, _) = best[end].unwrap();
                let candidate = (
                    oversized + if size > LIMIT_PROMPT { 1 } else { 0 },
                    count + 1,
                    end,
                    size,
                );
                if best[start].is_none_or(|current| {
                    (candidate.0, candidate.1, std::cmp::Reverse(candidate.2))
                        < (current.0, current.1, std::cmp::Reverse(current.2))
                }) {
                    best[start] = Some(candidate);
                }
            }
            if size.saturating_sub(remaining_receipts[end]) > LIMIT_PROMPT {
                break;
            }
        }
    }
    let mut parts = Vec::new();
    let mut oversized = Vec::new();
    let mut start = 0;
    while start < n {
        let (_, _, end, chosen_size) = best[start].unwrap();
        let paths: Vec<_> = input.paths[start..end].to_vec();
        if chosen_size > LIMIT_PROMPT {
            oversized.extend(paths.iter().cloned());
        }
        parts.push(
                    json!({"sizeBytes": chosen_size, "files": paths, "oversized": chosen_size > LIMIT_PROMPT}),
                );
        start = end;
    }
    let extra = if oversized.is_empty() {
        String::new()
    } else {
        format!(
            " A single file exceeds the limit with its required material: {}.",
            oversized.join(", ")
        )
    };
    let proposal = format!(
        " Proposed split: {} part(s) in path order.{extra}",
        parts.len()
    );
    Ok(Some(BudgetRefusal { split: json!(parts), reason: format!("Review material needs {needed} bytes with its reserve (gateway limit {LIMIT_PROMPT} bytes). Largest contributions are {largest}.{proposal} Use a smaller committed range or remove optional context. Use args.exclude only for paths you explicitly want covered by blob receipts and separate verification evidence.") }))
}

pub fn branch_review_preflight(
    budget: Option<&BudgetRefusal>,
    preview: Option<PreviewModels<'_>>,
) -> PreflightDecision {
    let Some(preview) = preview else {
        return match budget {
            Some(b) => PreflightDecision::Refused {
                reason: b.reason.clone(),
                split: b.split.clone(),
            },
            None => PreflightDecision::Launch,
        };
    };
    let result = match preview.table {
        Ok(table) => preview_models(
            table,
            preview.authors,
            preview.architecture,
            preview.role_checks,
        ),
        Err(reason) => Err(ModelError::Reason(reason.to_string())),
    };
    let (models, model_reason) = match result {
        Ok(models) => (Some(models), None),
        Err(ModelError::Reason(reason)) => (None, Some(reason)),
        Err(ModelError::NeedsRole(role)) => return PreflightDecision::NeedsRole(role),
    };
    let reasons: Vec<_> = budget
        .map(|b| b.reason.clone())
        .into_iter()
        .chain(model_reason)
        .collect();
    PreflightDecision::Preview {
        models,
        refusal: if reasons.is_empty() {
            None
        } else {
            Some(reasons.join(" "))
        },
        split: budget.map(|b| b.split.clone()),
    }
}
// Preview the same ordered candidates without asking either provider for availability.
fn preview_models(
    table: &Map<String, Value>,
    authors: &[String],
    architecture: bool,
    role_checks: &[std::result::Result<(), String>],
) -> std::result::Result<Map<String, Value>, ModelError> {
    let mut checks = role_checks.iter();
    let mut pair = Map::new();
    let mut earlier: Vec<(&str, Vec<String>)> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut unconfirmed: Vec<String> = Vec::new();
    for review in review_steps(architecture) {
        let role = review.model_role;
        let candidates = models::candidates(table, role).map_err(|reason| {
            ModelError::Reason(
                format!("{reason} {}", unconfirmed.join(" "))
                    .trim_end()
                    .to_string(),
            )
        })?;
        let source = table["@sources"][role]
            .as_str()
            .unwrap_or("the provided role table");
        if candidates.is_empty() {
            return Err(ModelError::Reason(format!("No candidate for {role}. {source} supplies an empty candidates list. Configure args.models.{role}.candidates. {}", unconfirmed.join(" ")).trim_end().to_string()));
        }
        let first = skipped.len();
        let mut chosen = None;
        let mut possible = Vec::new();
        for pick in candidates {
            let reason = if !matches!(pick.provider.as_str(), "codex" | "claude") {
                Some(
                    "not a Codex or Claude candidate: provider must be codex or claude".to_string(),
                )
            } else if pick.model.is_empty() {
                Some("candidate is missing a model name".to_string())
            } else if authors.contains(&pick.name())
                || earlier
                    .iter()
                    .any(|(_, names)| names.iter().all(|name| name == &pick.name()))
            {
                Some("requires a model distinct from the authors and earlier reviewers".to_string())
            } else if let Err(error) = checks
                .next()
                .ok_or(ModelError::NeedsRole(review.gateway_role))?
            {
                Some(error.clone())
            } else if pick.provider == "claude" && table[models::CLAUDE_ENTRY]["enabled"] != true {
                Some("Claude is not an executor of this run: not enabled (\"claude\": true in flow.json in the Zodchi home)".to_string())
            } else if pick.provider == "claude"
                && !(pick.model.len() <= 64
                    && pick.model.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && pick
                        .model
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c)))
            {
                Some(
                    "a Claude candidate needs a plain model name (letters, digits, . - _)"
                        .to_string(),
                )
            } else {
                None
            };
            if let Some(reason) = reason {
                if chosen.is_none() {
                    skipped.push(format!(
                        "{role} {}: {reason} (role source: {source})",
                        pick.name()
                    ));
                }
            } else {
                let name = pick.name();
                let conditional = earlier
                    .iter()
                    .find(|(_, names)| names.contains(&name))
                    .map(|(earlier_role, _)| format!("{role} is conditional: {name} conflicts with the unconfirmed {earlier_role} candidate {name}; the live launch decides."));
                possible.push(name);
                if chosen.is_none() {
                    chosen = Some((pick, conditional));
                }
            }
        }
        let (pick, conditional) = chosen.ok_or_else(|| ModelError::Reason(format!("No available candidate for {role}. {}. For a different candidate, configure args.models.{role}.candidates. {}", skipped[first..].join("; "), unconfirmed.join(" ")).trim_end().to_string()))?;
        let mut value = pick.to_json();
        // Both providers require an availability check at launch, including the local Codex
        // account check. Preview deliberately makes no provider request.
        let note = format!("{role} is unconfirmed; the live launch confirms it.");
        value["confirmation"] = json!(note);
        if let Some(conditional) = conditional {
            value["conditional"] = json!(conditional);
        }
        unconfirmed.push(note);
        pair.insert(role.into(), value);
        earlier.push((role, possible));
    }
    pair.insert("skipped".into(), json!(skipped));
    Ok(pair)
}
