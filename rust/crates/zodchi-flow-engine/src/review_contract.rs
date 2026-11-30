//! Review contract for workflows that use the shared review format.

use serde_json::Value;

pub const REVIEW_SCHEMA: &str = include_str!("../flows/shared-review.schema.json");

/// A review answer by the schema: a verdict and findings with their fields.
pub fn check_review(v: &Value) -> std::result::Result<(), String> {
    if !v.is_object() {
        return Err("The review answer must be a JSON object.".into());
    }
    if !["approved", "changes_requested", "blocked"].contains(&v["verdict"].as_str().unwrap_or(""))
    {
        return Err("verdict must be approved, changes_requested or blocked.".into());
    }
    let Some(list) = v["findings"].as_array() else {
        return Err("findings must be an array.".into());
    };
    for (index, finding) in list.iter().enumerate() {
        let index = index + 1;
        if !finding.is_object() {
            return Err(format!("findings[{index}] must be an object."));
        }
        for field in ["id", "severity", "location", "problem"] {
            if !finding[field].is_string() {
                return Err(format!("findings[{index}].{field} must be text."));
            }
        }
    }
    Ok(())
}

pub fn blocking_findings(review: &Value) -> impl Iterator<Item = &Value> {
    review["findings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|finding| !matches!(finding["severity"].as_str(), Some("nit" | "pre-existing")))
}
