use super::*;

pub(in crate::code_package) fn owner_receipts(
    events: &[Value],
    before: Option<u64>,
) -> Result<Vec<(String, String)>> {
    let mut receipts = Vec::new();
    let mut seen = HashSet::new();
    for event in events {
        if event["kind"] != "rerun" {
            continue;
        }
        let Some(step) = event["step"]
            .as_str()
            .and_then(|step| step.strip_prefix("review gaps "))
        else {
            continue;
        };
        let Some(value) = event.get("ownerReviewContext") else {
            continue;
        };
        let number = step
            .parse::<u64>()
            .map_err(|_| GatewayError("Invalid owner review context receipt.".into()))?;
        if before.is_some_and(|limit| number >= limit) {
            continue;
        }
        for item in value
            .as_array()
            .ok_or_else(|| GatewayError("Invalid owner review context receipt.".into()))?
        {
            let path = item["path"]
                .as_str()
                .filter(|p| valid_context_path(p))
                .ok_or_else(|| GatewayError("Invalid owner review context receipt.".into()))?;
            let blob = item["blob"]
                .as_str()
                .ok_or_else(|| GatewayError("Invalid owner review context receipt.".into()))?;
            if !seen.insert(path.to_string()) {
                return fail("Invalid owner review context receipt.");
            }
            receipts.push((path.to_string(), blob.to_string()));
        }
    }
    Ok(receipts)
}

pub(in crate::code_package) fn load_owner_context(
    git: &Git,
    receipts: &[(String, String)],
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> Result<Vec<(String, String)>> {
    let mut total = 0usize;
    let mut result = Vec::new();
    for (path, blob) in receipts {
        let size = blob_size(git, blob)?;
        total = total
            .checked_add(size)
            .filter(|n| *n <= LIMIT_PROMPT / 2)
            .ok_or_else(|| GatewayError("Invalid owner review context reservation.".into()))?;
        let text = blob_text(git, blob, size)?;
        if !safe_context(path, &text, scrubber, places) {
            return fail("Owner review context failed screening.");
        }
        result.push((path.clone(), text));
    }
    Ok(result)
}

pub(in crate::code_package) fn admit_owner_review_context(
    waiting: &Value,
    run: &Value,
    events: &[Value],
    paths: &[&str],
    scrubber: &Scrubber,
    places: &[(String, &str)],
) -> Result<Value> {
    super::review_rounds::admit_candidate_context(
        waiting, run, events, paths, scrubber, places, false,
    )
    .map_err(super::review_rounds::CandidateContextError::owner_error)
}
