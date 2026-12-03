use super::*;

impl CommandExit {
    pub(super) fn observed_evidence(
        &self,
        cmd: &str,
        source: &str,
        log: &Path,
        timed_out: bool,
    ) -> Value {
        let mut result = self.evidence(cmd, source, log);
        if timed_out {
            result["runnerOutcome"] = json!("timeout");
        }
        result
    }

    pub(super) fn evidence(&self, cmd: &str, source: &str, log: &Path) -> Value {
        let mut result = json!({ "command": cmd, "source": source, "exitCode": self.code, "log": log.display().to_string(),
            "ms": self.ms, "note": self.note });
        if let Some(excerpt) = &self.excerpt {
            result["safeExcerpt"] = json!(excerpt);
        }
        result
    }
}

/// Reports only a settled deadline observation made by the runner.
pub fn command_timed_out(item: &Value) -> bool {
    item["runnerOutcome"] == "timeout" && item.get("exitCode") == Some(&Value::Null)
}

/// Interpret the runner's receipt, including older receipts that record failures in the note.
pub fn command_failure(item: &Value) -> &'static str {
    match item["exitCode"].as_i64() {
        // Windows STATUS_DLL_INIT_FAILED can be stored as either signed or unsigned.
        Some(-1073741502 | 3221225794) => return "shell_start",
        Some(code) if code != 0 => return "command_exit",
        _ => {}
    }
    match item["note"]
        .as_str()
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
    {
        "the log could not be created" | "the log could not be opened twice" => "log_setup",
        note if note.starts_with("bash could not start (")
            || note.starts_with("Cannot create the check process job:")
            || note.starts_with("Cannot open the check gate:")
            || note == "The check gate has no input pipe." =>
        {
            "process_start"
        }
        note if note.starts_with("stopped at its time limit") => "timeout",
        note if note.starts_with("waiting for it failed:") => "process_wait",
        _ => "unknown",
    }
}

/// A stable label for a command in the evidence, such as "args.verify #1".
pub fn name(evidence: &[Value], i: usize) -> String {
    let source = evidence[i]["source"].as_str().unwrap_or("?");
    if source == PRE_REVIEW_SOURCE {
        return evidence[i]["checkId"].as_str().unwrap_or("?").to_owned();
    }
    let n = evidence[..=i]
        .iter()
        .filter(|e| e["source"].as_str() == Some(source))
        .count();
    format!("{source} #{n}")
}

pub fn passed(evidence: &[Value]) -> bool {
    evidence.iter().all(|e| e["exitCode"] == json!(0))
}

pub fn result(evidence: &[Value]) -> Result<Value> {
    Ok(json!({ "ok": passed(evidence), "evidence": evidence }))
}
