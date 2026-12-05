use super::*;

pub(super) struct PacketInput<'a> {
    pub(super) result: &'a Value,
    pub(super) logs_root: &'a Path,
    pub(super) places: &'a [(String, &'a str)],
    pub(super) round: u32,
    pub(super) privacy_cycle: u32,
    pub(super) fix_number: u32,
    pub(super) plan_digest: &'a str,
    pub(super) planned_checks: usize,
    pub(super) direction: Option<&'a str>,
}

fn valid_hex(value: &str, sizes: &[usize]) -> bool {
    sizes.contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn label(value: &str) -> bool {
    let (base, number) = value
        .split_once(" #")
        .map_or((value, None), |(base, number)| (base, Some(number)));
    value.len() <= 128
        && !base.is_empty()
        && base.as_bytes()[0].is_ascii_alphanumeric()
        && base
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && number.is_none_or(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn failed(row: &Value) -> bool {
    row["exitCode"].as_f64() != Some(0.0)
}

fn diagnostics(text: &str) -> Vec<Value> {
    let mut found = Vec::new();
    for line in text.lines() {
        if let Some(name) = line
            .strip_prefix("test ")
            .and_then(|s| s.strip_suffix(" ... FAILED"))
        {
            if name.len() <= 256
                && !name.is_empty()
                && name.split("::").all(|part| {
                    !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
            {
                found.push(json!({ "test": name }));
            }
        } else if let Some(location) = line.trim_start().strip_prefix("--> ") {
            let mut parts = location.rsplitn(3, ':');
            if let (Some(column), Some(line), Some(path)) =
                (parts.next(), parts.next(), parts.next())
            {
                let path = path.replace('\\', "/");
                let valid_path = path.len() <= 512
                    && path.split('/').all(|part| {
                        !part.is_empty()
                            && part != "."
                            && part != ".."
                            && part.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
                            })
                    });
                let line = line.parse::<u64>().ok().filter(|line| *line > 0);
                let column = column.parse::<u64>().ok().filter(|column| *column > 0);
                if let (true, Some(line), Some(column)) = (valid_path, line, column) {
                    found.push(json!({ "path": path, "line": line, "column": column }));
                }
            }
        }
    }
    found
}

pub(super) fn build_packet(
    input: PacketInput<'_>,
    clean: impl Fn(&str) -> String,
) -> Result<String> {
    let tree = input.result["tree"].as_str().unwrap_or("");
    let evidence = input.result["evidence"]
        .as_array()
        .ok_or_else(|| GatewayError("Invalid check evidence.".into()))?;
    if !valid_hex(tree, &[40, 64])
        || !valid_hex(input.plan_digest, &[64])
        || input.planned_checks < evidence.len()
    {
        return fail("Invalid failure packet metadata.");
    }
    let screen = |text: &str| checks::sanitize(&clean(text), input.places);
    let mut direction = input.direction.map(&screen);
    if let Some(text) = &mut direction {
        while serde_json::to_string(text.as_str())
            .map_err(|_| GatewayError("Cannot serialize failure packet.".into()))?
            .len()
            > 1024
        {
            text.pop();
        }
    }
    let mut rows = Vec::new();
    let mut row_counts = Vec::new();
    let mut omitted_failure = 0usize;
    let mut omitted_diagnostic = 0usize;
    let mut unavailable = 0usize;
    let mut clipped = 0usize;
    for (i, entry) in evidence.iter().enumerate().filter(|(_, e)| failed(e)) {
        if rows.len() == 6 {
            omitted_failure += 1;
            continue;
        }
        let check_id = screen(&checks::name(evidence, i));
        let source = screen(entry["source"].as_str().unwrap_or(""));
        if !label(&check_id) || !label(&source) {
            return fail("Invalid check label.");
        }
        let mut selected = Vec::new();
        let mut row_omitted = 0usize;
        let read = entry["log"].as_str().and_then(|path| {
            checks::CheckBatch::read_failure_log(input.logs_root, Path::new(path), |raw| {
                let screened = screen(raw);
                if raw.ends_with('\n') {
                    screened
                } else {
                    screened
                        .rsplit_once('\n')
                        .map_or(String::new(), |(head, _)| head.to_string())
                }
            })
        });
        let unavailable_log = read.is_none();
        let clipped_log = read.as_ref().is_some_and(|(_, was_clipped)| *was_clipped);
        if let Some((text, was_clipped)) = read {
            clipped += usize::from(was_clipped);
            for diagnostic in diagnostics(&text) {
                selected.push(diagnostic);
                if serde_json::to_vec(&selected)
                    .map_err(|_| GatewayError("Cannot serialize failure packet.".into()))?
                    .len()
                    > 3 * 1024
                {
                    selected.pop();
                    omitted_diagnostic += 1;
                    row_omitted += 1;
                }
            }
        } else {
            unavailable += 1;
        }
        let exit = entry["exitCode"]
            .as_i64()
            .map(|number| json!(number))
            .or_else(|| entry["exitCode"].as_u64().map(|number| json!(number)));
        rows.push(json!({
            "checkId": check_id, "source": source,
            "exitCode": exit, "runnerStatus": checks::command_failure(entry),
            "elapsedMs": entry["ms"].as_u64(), "class": "not evaluated", "reason": "not evaluated",
            "replayStatus": "not evaluated", "baselineStatus": "not evaluated", "diagnostics": selected
        }));
        row_counts.push((unavailable_log, clipped_log, row_omitted));
    }
    loop {
        let packet = json!({
            "schemaVersion": 1, "candidateTree": tree, "round": input.round,
            "privacyCycle": input.privacy_cycle, "fixNumber": input.fix_number,
            "planDigest": input.plan_digest, "ownerDirection": direction,
            "skippedCheckCount": input.planned_checks - evidence.len(),
            "omittedFailureCount": omitted_failure, "omittedDiagnosticCount": omitted_diagnostic,
            "unavailableLogCount": unavailable, "clippedLogCount": clipped, "failures": rows
        });
        let serialized = serde_json::to_string(&packet)
            .map_err(|_| GatewayError("Cannot serialize failure packet.".into()))?;
        if serialized.len() <= 24 * 1024 {
            return Ok(serialized);
        }
        if let Some(index) = rows
            .iter()
            .rposition(|row| !row["diagnostics"].as_array().unwrap().is_empty())
        {
            rows[index]["diagnostics"].as_array_mut().unwrap().pop();
            omitted_diagnostic += 1;
            row_counts[index].2 += 1;
        } else if rows.pop().is_some() {
            omitted_failure += 1;
            let (was_unavailable, was_clipped, discarded) = row_counts.pop().unwrap();
            unavailable -= usize::from(was_unavailable);
            clipped -= usize::from(was_clipped);
            omitted_diagnostic -= discarded;
        } else {
            return fail("Failure packet exceeds its size limit.");
        }
    }
}

pub(super) fn failure_shape<'a>(
    input: &'a Value,
    logs_root: &Path,
    places: &[(String, &str)],
    clean: impl Fn(&str) -> String,
) -> Option<Vec<(&'a Value, &'a Value, String)>> {
    input["evidence"]
        .as_array()?
        .iter()
        .filter(|row| failed(row))
        .map(|row| {
            let command = row.get("command")?;
            command.as_str()?;
            let exit = row.get("exitCode")?;
            let (text, clipped) = checks::CheckBatch::read_failure_log(
                logs_root,
                Path::new(row["log"].as_str()?),
                |raw| checks::sanitize(&clean(raw), places),
            )?;
            if clipped {
                return None;
            }
            let mut start = text.len().saturating_sub(8 * 1024);
            while !text.is_char_boundary(start) {
                start += 1;
            }
            Some((command, exit, text[start..].to_string()))
        })
        .collect()
}

#[cfg(test)]
#[path = "check_failure_tests.rs"]
mod tests;
