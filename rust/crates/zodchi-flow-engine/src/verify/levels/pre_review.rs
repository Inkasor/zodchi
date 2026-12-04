use super::{invalid, object, Area, Policy};
use crate::{checks::TimedCheck, journal::Journal};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};

pub const NAMED_LOOP_SOURCE: &str = "project.levels.namedChecks";

pub struct NamedLoopSelection {
    pub event: Value,
    pub checks: Vec<TimedCheck>,
}

pub fn select_named_loop(
    policy: &Policy,
    step: &str,
    round: u32,
    integration: &Value,
) -> Result<Option<NamedLoopSelection>> {
    let paths = integration["changedPaths"]
        .as_array()
        .ok_or_else(|| invalid("namedChecks", "missing changed paths"))?
        .iter()
        .map(|path| {
            path.as_str()
                .ok_or_else(|| invalid("namedChecks", "invalid changed path"))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut checks = policy.resolve_named(super::NamedPhase::Loop, &paths)?;
    if let Some(affected) = integration.get("affectedPackages") {
        checks.retain_mut(|check| {
            let (commands, _) =
                Policy::narrow_cargo_commands(std::slice::from_ref(&check.cmd), affected);
            if let Some(command) = commands.into_iter().next() {
                check.cmd = command;
                true
            } else {
                false
            }
        });
    }
    if integration["draftMode"] == "narrow-v1" {
        checks.retain(|check| Policy::draft_command(&check.cmd, integration, true));
    }
    if checks.is_empty() {
        return Ok(None);
    }
    let event = json!({
        "kind": "named loop plan", "phase": "loop", "step": step, "round": round,
        "tree": integration["tree"], "policyBlob": policy.blob,
        "integrationDigest": sha256_hex(integration.to_string()),
        "checkIds": checks.iter().map(|check| &check.id).collect::<Vec<_>>(),
    });
    Ok(Some(NamedLoopSelection { event, checks }))
}

pub fn named_loop_pin_needed(
    events: &[Value],
    step: &str,
    expected: Option<&Value>,
    allow_append: bool,
) -> Result<bool> {
    let child = format!("{step} named loop");
    let pins: Vec<_> = events
        .iter()
        .filter(|event| event["step"] == step && event["kind"] == "named loop plan")
        .collect();
    let effects: Vec<_> = events
        .iter()
        .filter(|event| {
            (event["step"] == step || event["step"] == child)
                && (event["effect"] == "run checks"
                    || matches!(
                        event["kind"].as_str(),
                        Some("check started" | "check ended" | "done" | "named loop receipt")
                    ))
        })
        .collect();
    if pins.len() > 1
        || events
            .iter()
            .any(|event| event["step"] == child && event["kind"] == "named loop plan")
        || (expected.is_none()
            && (!pins.is_empty() || effects.iter().any(|event| event["step"] == child)))
    {
        return fail("The saved named loop plan is inconsistent.");
    }
    let Some(expected) = expected else {
        return Ok(false);
    };
    let Some(pin) = pins.first() else {
        if !effects.is_empty() || !allow_append {
            return fail("The saved named loop plan is missing.");
        }
        return Ok(true);
    };
    let seq = pin["seq"].as_u64().unwrap_or(0);
    if seq == 0
        || expected.as_object().is_none_or(|fields| {
            fields
                .iter()
                .any(|(field, value)| pin.get(field) != Some(value))
        })
        || pin.as_object().is_none_or(|fields| {
            fields
                .keys()
                .any(|field| field != "seq" && field != "at" && expected.get(field).is_none())
        })
        || effects
            .iter()
            .any(|event| event["seq"].as_u64().is_none_or(|n| n <= seq))
    {
        return fail("The saved named loop plan is inconsistent.");
    }
    Ok(false)
}

pub fn named_loop_receipt<R: std::io::BufRead>(
    raw: &Value,
    open_log: impl FnOnce() -> std::io::Result<R>,
) -> Result<Value> {
    let mut result = raw.clone();
    result["source"] = json!(NAMED_LOOP_SOURCE);
    let mut words = raw["command"].as_str().unwrap_or("").split_whitespace();
    if raw["exitCode"] != 0
        || !matches!(words.next(), Some("cargo" | "cargo.exe"))
        || words.next() != Some("test")
    {
        return Ok(result);
    }
    let mut reader =
        open_log().map_err(|_| GatewayError("Cannot read named Cargo check evidence.".into()))?;
    let mut line = Vec::new();
    let mut scan = CargoEvidence::default();
    let mut overflow = false;
    loop {
        let buffer = reader
            .fill_buf()
            .map_err(|_| GatewayError("Cannot read named Cargo check evidence.".into()))?;
        if buffer.is_empty() {
            break;
        }
        let length = buffer
            .iter()
            .position(|b| *b == b'\n')
            .map_or(buffer.len(), |i| i + 1);
        if line.len() + length <= 8192 {
            line.extend_from_slice(&buffer[..length]);
        } else {
            let remaining = 8192usize.saturating_sub(line.len());
            line.extend_from_slice(&buffer[..remaining]);
            overflow = true;
        }
        let ended = buffer[length - 1] == b'\n';
        reader.consume(length);
        if !ended {
            continue;
        }
        scan.line(&line, overflow);
        line.clear();
        overflow = false;
    }
    if !line.is_empty() || overflow {
        scan.line(&line, overflow);
    }
    let note = if scan.invalid || scan.pending.is_some() || scan.complete == 0 {
        Some("Named Cargo check has no complete libtest evidence.")
    } else if scan.zero {
        Some("Named Cargo check ran zero passing tests in a suite.")
    } else {
        None
    };
    if let Some(note) = note {
        result["exitCode"] = json!(1);
        result["processExitCode"] = json!(0);
        result["note"] = json!(note);
    }
    Ok(result)
}

#[derive(Default)]
struct CargoEvidence {
    pending: Option<usize>,
    complete: usize,
    zero: bool,
    invalid: bool,
}

impl CargoEvidence {
    fn line(&mut self, line: &[u8], overflow: bool) {
        let text = String::from_utf8_lossy(line);
        let text = text.trim_end_matches(['\r', '\n']);
        if let Some(rest) = text.strip_prefix("running ") {
            let count = (!overflow)
                .then_some(rest)
                .and_then(|rest| {
                    rest.strip_suffix(" tests")
                        .or_else(|| rest.strip_suffix(" test"))
                })
                .and_then(|number| number.parse::<usize>().ok());
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let suffix = &rest[digits..];
            if overflow
                && digits > 0
                && (" test".starts_with(suffix) || " tests".starts_with(suffix))
            {
                self.invalid = true;
            } else if let Some(count) = count {
                if self.pending.is_some() {
                    self.invalid = true;
                }
                self.pending = Some(count);
            }
        } else if let Some(rest) = text.strip_prefix("test result: ") {
            let counts = if overflow { None } else { cargo_summary(rest) };
            if let (Some((passed, failed, total)), Some(advertised)) = (counts, self.pending) {
                if failed != 0 || total != advertised {
                    self.invalid = true;
                }
                self.pending = None;
                self.complete += 1;
                self.zero |= passed == 0;
            } else {
                self.invalid = true;
            }
        }
    }
}

fn cargo_summary(text: &str) -> Option<(usize, usize, usize)> {
    let mut fields = text.strip_prefix("ok. ")?.split("; ");
    let number =
        |field: Option<&str>, suffix: &str| field?.strip_suffix(suffix)?.parse::<usize>().ok();
    let passed = number(fields.next(), " passed")?;
    let failed = number(fields.next(), " failed")?;
    let ignored = number(fields.next(), " ignored")?;
    let measured = number(fields.next(), " measured")?;
    number(fields.next(), " filtered out")?;
    if fields
        .next()
        .is_some_and(|field| !field.starts_with("finished in "))
        || fields.next().is_some()
    {
        return None;
    }
    let total = passed
        .checked_add(failed)?
        .checked_add(ignored)?
        .checked_add(measured)?;
    Some((passed, failed, total))
}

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
    pub skipped: Vec<Value>,
    pub matched_areas: Vec<String>,
    pub areas_without_checks: Vec<String>,
}

pub fn select_pre_review(touched_paths: &[&str], policy: &Policy) -> Option<PreReviewSelection> {
    let config = policy.pre_review.as_ref()?;
    let mut result = PreReviewSelection {
        checks: config.always.clone(),
        skipped: vec![],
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

pub fn select_package_pre_review(
    policy: &Policy,
    package_plan: &Value,
) -> Result<Option<PreReviewSelection>> {
    let Some(config) = policy.pre_review.as_ref() else {
        return Ok(None);
    };
    let areas = package_plan["packageAreas"]
        .as_array()
        .ok_or_else(|| invalid("preReview", "missing package areas"))?;
    let mut result = PreReviewSelection {
        checks: config.always.clone(),
        skipped: vec![],
        matched_areas: vec![],
        areas_without_checks: vec![],
    };
    for area in areas {
        let key = area
            .as_str()
            .ok_or_else(|| invalid("preReview", "invalid package area"))?;
        result.matched_areas.push(key.into());
        match config.areas.get(key) {
            Some(checks) if !checks.is_empty() => result.checks.extend(checks.iter().cloned()),
            _ => result.areas_without_checks.push(key.into()),
        }
    }
    if package_plan.get("affectedPackages").is_some() {
        let affected = &package_plan["affectedPackages"];
        let mut skipped_checks = Vec::new();
        result.checks.retain_mut(|check| {
            let (commands, skipped) =
                Policy::narrow_cargo_commands(std::slice::from_ref(&check.cmd), affected);
            skipped_checks.extend(skipped);
            if let Some(command) = commands.into_iter().next() {
                check.cmd = command;
                true
            } else {
                false
            }
        });
        result.skipped.extend(skipped_checks);
    } else if package_plan["fallback"] != true {
        let mut packages = BTreeSet::new();
        if let Some(cargo) = package_plan["cargo"].as_array() {
            packages.extend(cargo.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        for check in &result.checks {
            let words: Vec<_> = check.cmd.split_whitespace().collect();
            if words.first() == Some(&"cargo") {
                let mut args = words.iter().copied().take_while(|word| *word != "--");
                while let Some(word) = args.next() {
                    let package = if word == "-p" || word == "--package" {
                        args.next()
                    } else {
                        word.strip_prefix("--package=").or_else(|| {
                            word.strip_prefix("-p")
                                .map(|value| value.strip_prefix('=').unwrap_or(value))
                        })
                    };
                    if let Some(package) = package.filter(|package| !package.is_empty()) {
                        packages.insert(package.to_owned());
                    }
                }
            }
        }
        const CLIPPY: &str = "cargo clippy --locked --manifest-path rust/Cargo.toml --workspace --all-targets -- -D warnings";
        result.checks.retain_mut(|check| {
            if check.id != "rust.clippy" || check.cmd != CLIPPY {
                return true;
            }
            if packages.is_empty() {
                return false;
            }
            let args = packages
                .iter()
                .map(|p| format!("-p {p}"))
                .collect::<Vec<_>>()
                .join(" ");
            check.cmd = check.cmd.replace("--workspace", &args);
            true
        });
    }
    if package_plan["draftMode"] == "narrow-v1" {
        result
            .checks
            .retain(|check| Policy::draft_command(&check.cmd, package_plan, false));
    }
    Ok(Some(result))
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
    let selected = if integration["version"] == 2 {
        select_package_pre_review(policy, integration)?.expect("configured preReview")
    } else {
        select_pre_review(&paths, policy).expect("configured preReview")
    };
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
