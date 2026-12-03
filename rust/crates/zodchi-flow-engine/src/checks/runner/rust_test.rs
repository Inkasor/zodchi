use serde_json::{json, Value};
use std::io::{self, Read};

#[derive(Default)]
struct Counts {
    suites: u64,
    executed: u64,
    ignored: u64,
    filtered_out: u64,
}

pub(super) fn inspect<R: Read>(row: &mut Value, open: impl FnOnce() -> io::Result<R>) {
    if row["exitCode"] != 0 || !row["command"].as_str().is_some_and(supported) {
        return;
    }
    const LIMIT: u64 = 16 * 1024 * 1024;
    let counts = open().ok().and_then(|reader| {
        let mut bytes = Vec::new();
        reader.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() as u64 > LIMIT {
            return None;
        }
        summarize(&bytes)
    });
    match counts {
        Some(counts) if counts.executed > 0 => return,
        Some(counts) => {
            row["note"] = json!("Cargo test ran zero tests.");
            row["rustTests"] = json!({"status": "zero", "suites": counts.suites,
                "executed": 0, "ignored": counts.ignored, "filteredOut": counts.filtered_out});
        }
        None => {
            row["note"] = json!("Cargo test has no complete libtest evidence.");
            row["rustTests"] = json!({"status": "unavailable"});
        }
    }
    row["exitCode"] = json!(1);
    row["processExitCode"] = json!(0);
}

fn supported(command: &str) -> bool {
    if command.len() > 8192
        || !command
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:=+,% -\t".contains(&b))
    {
        return false;
    }
    let mut words = command.split([' ', '\t']).filter(|w| !w.is_empty());
    if words.next() != Some("cargo") {
        return false;
    }
    let mut next = words.next();
    if next.is_some_and(|w| w.starts_with('+') && w.len() > 1) {
        next = words.next();
    }
    if next != Some("test") {
        return false;
    }
    for word in words.by_ref() {
        if word == "--" {
            break;
        }
        if matches!(
            word,
            "--no-run" | "--help" | "-h" | "--version" | "-V" | "--unit-graph"
        ) || short_help_or_version(word)
        {
            return false;
        }
    }
    while let Some(word) = words.next() {
        if matches!(word, "--skip" | "--logfile") {
            words.next();
            continue;
        }
        if word == "--" {
            break; // Libtest treats all remaining words as name filters.
        }
        if matches!(
            word,
            "--list"
                | "--help"
                | "-h"
                | "--format"
                | "--color"
                | "--show-output"
                | "--nocapture"
                | "--no-capture"
        ) || word.starts_with("--format=")
            || word.starts_with("--color=")
            || libtest_short_help(word)
        {
            return false;
        }
    }
    true
}

fn short_help_or_version(word: &str) -> bool {
    let Some(flags) = word.strip_prefix('-').filter(|s| !s.starts_with('-')) else {
        return false;
    };
    for flag in flags.bytes() {
        match flag {
            b'h' | b'V' => return true,
            // These switches take the rest of the word as their value.
            b'p' | b'j' | b'F' | b'Z' => return false,
            b'q' | b'v' | b'r' => {}
            _ => return false,
        }
    }
    false
}

fn libtest_short_help(word: &str) -> bool {
    let Some(flags) = word.strip_prefix('-').filter(|s| !s.starts_with('-')) else {
        return false;
    };
    for flag in flags.bytes() {
        match flag {
            b'h' => return true,
            b'q' => {}
            _ => return false,
        }
    }
    false
}

fn summarize(bytes: &[u8]) -> Option<Counts> {
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        return None;
    }
    let mut total = Counts::default();
    let mut pending = Vec::new();
    for line in bytes
        .strip_suffix(b"\n")
        .unwrap_or(bytes)
        .split(|&b| b == b'\n')
    {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.starts_with(b"running ") {
            pending.push(run_count(line)?);
        } else if line.starts_with(b"test result:") {
            let n = pending.pop()?;
            let counts = result_counts(line)?;
            if n != counts.executed.checked_add(counts.ignored)? {
                return None;
            }
            if pending.is_empty() {
                total.suites = total.suites.checked_add(1)?;
                total.executed = total.executed.checked_add(counts.executed)?;
                total.ignored = total.ignored.checked_add(counts.ignored)?;
                total.filtered_out = total.filtered_out.checked_add(counts.filtered_out)?;
            }
        }
    }
    if !pending.is_empty() || total.suites == 0 {
        None
    } else {
        Some(total)
    }
}

fn run_count(line: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(line).ok()?.strip_prefix("running ")?;
    let number = text
        .strip_suffix(" tests")
        .or_else(|| text.strip_suffix(" test"))?;
    decimal(number)
}

fn decimal(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn result_counts(line: &[u8]) -> Option<Counts> {
    let text = std::str::from_utf8(line)
        .ok()?
        .strip_prefix("test result: ok. ")?;
    let mut parts = text.split("; ");
    let mut field = |label: &str| decimal(parts.next()?.strip_suffix(label)?);
    let passed = field(" passed")?;
    let failed = field(" failed")?;
    let ignored = field(" ignored")?;
    let measured = field(" measured")?;
    let filtered_out = field(" filtered out")?;
    if failed != 0 {
        return None;
    }
    if let Some(suffix) = parts.next() {
        let duration = suffix.strip_prefix("finished in ")?.strip_suffix('s')?;
        let mut pieces = duration.split('.');
        if pieces.next().and_then(decimal).is_none()
            || pieces.next().is_some_and(|part| decimal(part).is_none())
            || pieces.next().is_some()
        {
            return None;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    Some(Counts {
        suites: 1,
        executed: passed.checked_add(measured)?,
        ignored,
        filtered_out,
    })
}

#[cfg(test)]
mod tests;
