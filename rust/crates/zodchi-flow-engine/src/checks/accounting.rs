use super::*;
use std::cell::RefCell;

thread_local! {
    static MEASUREMENT: RefCell<Option<Value>> = const { RefCell::new(None) };
}

pub(super) fn reset() {
    MEASUREMENT.with(|row| *row.borrow_mut() = None);
}

#[cfg(windows)]
pub(super) fn set_measurement(cpu: u64, written: u64, operations: u64, read: u64) {
    MEASUREMENT.with(|row| {
        *row.borrow_mut() = Some(json!({
            "cpuMs": cpu, "writeBytes": written, "writeOps": operations, "readBytes": read
        }))
    });
}

#[cfg(windows)]
pub(super) fn set_unavailable(reason: String) {
    MEASUREMENT.with(|row| *row.borrow_mut() = Some(unavailable(&reason)));
}

fn unavailable(reason: &str) -> Value {
    json!({ "cpuMs": "unavailable", "writeBytes": "unavailable", "writeOps": "unavailable",
        "readBytes": "unavailable", "reason": reason })
}

pub(super) fn take() -> Value {
    MEASUREMENT
        .with(|row| row.borrow_mut().take())
        .unwrap_or_else(|| {
            unavailable(if cfg!(windows) {
                "job accounting was not collected"
            } else {
                "job accounting is only available on Windows"
            })
        })
}

pub(super) fn command(
    journal: &mut Journal,
    step: &str,
    attempt: u32,
    index: usize,
    mut row: Value,
) -> Result<()> {
    row["kind"] = json!("accounting");
    row["action"] = json!("command");
    row["step"] = json!(step);
    row["attempt"] = json!(attempt);
    row["commandIndex"] = json!(index);
    journal.append(row)?;
    Ok(())
}

pub(super) fn round(
    journal: &mut Journal,
    step: &str,
    attempt: u32,
    evidence: &[Value],
) -> Result<()> {
    round_with_prefix(journal, step, attempt, evidence, &[])
}

pub(super) fn round_with_prefix(
    journal: &mut Journal,
    step: &str,
    attempt: u32,
    evidence: &[Value],
    prefixes: &[String],
) -> Result<()> {
    if journal.events().iter().any(|row| {
        row["kind"] == "accounting"
            && row["action"] == "round"
            && row["step"] == step
            && row["attempt"] == attempt
    }) {
        return Ok(());
    }
    let mut cpu = 0u64;
    let mut written = 0u64;
    let mut largest: Option<Value> = None;
    let mut complete = true;
    let mut indices = std::collections::BTreeSet::new();
    let mut prefix_indices = std::collections::BTreeSet::new();
    for prefix in prefixes
        .iter()
        .filter(|prefix| prefix.as_str() != step && prefix_indices.insert(prefix.as_str()))
    {
        let ended = journal.events().iter().find(|row| {
            row["kind"] == "check ended"
                && row["step"] == prefix.as_str()
                && row["attempt"] == attempt
                && row["commandIndex"] == 1
        });
        let measurement = journal.events().iter().find(|row| {
            row["kind"] == "accounting"
                && row["action"] == "command"
                && row["step"] == prefix.as_str()
                && row["attempt"] == attempt
                && row["commandIndex"] == 1
        });
        if let Some((ended, (c, w))) = ended
            .zip(measurement.and_then(|row| row["cpuMs"].as_u64().zip(row["writeBytes"].as_u64())))
        {
            cpu = cpu.saturating_add(c);
            written = written.saturating_add(w);
            if largest
                .as_ref()
                .and_then(|value| value["writeBytes"].as_u64())
                .is_none_or(|max| w > max)
            {
                largest = Some(
                    json!({ "step": prefix, "commandIndex": 1, "command": ended["result"]["command"], "writeBytes": w }),
                );
            }
        } else {
            complete = false;
        }
    }
    for ended in journal.events().iter().filter(|row| {
        row["kind"] == "check ended"
            && row["step"] == step
            && row["attempt"] == attempt
            && row["result"].is_object()
    }) {
        let Some(index) = ended["commandIndex"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
        else {
            complete = false;
            continue;
        };
        if !indices.insert(index) {
            complete = false;
            continue;
        }
        let Some(result) = index.checked_sub(1).and_then(|i| evidence.get(i)) else {
            complete = false;
            continue;
        };
        let row = journal.events().iter().find(|row| {
            row["kind"] == "accounting"
                && row["action"] == "command"
                && row["step"] == step
                && row["attempt"] == attempt
                && row["commandIndex"] == index
        });
        if let Some((c, w)) =
            row.and_then(|row| row["cpuMs"].as_u64().zip(row["writeBytes"].as_u64()))
        {
            cpu = cpu.saturating_add(c);
            written = written.saturating_add(w);
            if largest
                .as_ref()
                .and_then(|value| value["writeBytes"].as_u64())
                .is_none_or(|max| w > max)
            {
                largest = Some(
                    json!({ "step": step, "commandIndex": index, "command": result["command"], "writeBytes": w }),
                );
            }
        } else {
            complete = false;
        }
    }
    complete &=
        indices.len() == evidence.len() && (!indices.is_empty() || !prefix_indices.is_empty());
    let mut row =
        json!({ "kind": "accounting", "action": "round", "step": step, "attempt": attempt });
    if complete {
        row["cpuMs"] = json!(cpu);
        row["writeBytes"] = json!(written);
        row["largest"] = json!(largest);
    } else {
        row["cpuMs"] = json!("unavailable");
        row["writeBytes"] = json!("unavailable");
        row["largest"] = json!("unavailable");
        row["reason"] = json!("one or more command measurements are unavailable");
    }
    journal.append(row)?;
    Ok(())
}
