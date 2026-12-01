//! A model step records its exact request before submission, then reattaches to its recorded job by key.

use crate::{
    agent,
    boundary::{REVIEWER_GATEWAY_ROLE, WRITER_GATEWAY_ROLE},
    budget::Budget,
    checks,
    executor::{self, Executor},
    input_common,
    journal::Journal,
    models::Pick,
    verify::WriterSettings,
    writer_guard,
};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use zodchi_core::{
    appserver::{SAFETY_BLOCKED, SAFETY_MESSAGE},
    config::Config,
    job::LIMIT_PROMPT,
    util::{is_key, sha256_hex, GatewayError, Result},
};

/// Pin the identity before the private writer workspace can be reclaimed.
#[allow(clippy::too_many_arguments)]
fn remember_writer_thread(
    journal: &mut Journal,
    cfg: &Config,
    step: &str,
    round: u32,
    attempt: u32,
    key: &str,
    job: &Value,
    dir: &Path,
) -> Result<()> {
    let Some(thread_id) = job["threadId"].as_str().filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    if job["keepThread"] != true
        || journal
            .events()
            .iter()
            .any(|event| event["kind"] == "writer thread" && event["jobKey"] == key)
    {
        return Ok(());
    }
    let writer_step = journal
        .events()
        .iter()
        .rev()
        .find(|event| {
            event["kind"] == "writer turn started"
                && event["step"] == step
                && event["attempt"] == attempt
                && event["round"] == round
        })
        .and_then(|event| event["writerStep"].as_str())
        .unwrap_or(step)
        .to_owned();
    journal.append(json!({
        "kind": "writer thread", "step": step, "writerStep": writer_step,
        "round": round, "attempt": attempt, "jobKey": key, "threadId": thread_id,
        "account": job["account"], "codexHome": job["threadCodexHome"],
        "codexBin": cfg.codex_bin, "jobDir": dir,
    }))
}

/// Recover identities from interrupted jobs before their workspace is removed.
pub fn recover_writer_threads(journal: &mut Journal, cfg: &Config) -> Result<()> {
    let events = journal.events().to_vec();
    for intent in events.iter().filter(|event| {
        event["kind"] == "intent"
            && event["role"] == agent::ROLE
            && event["executor"] == "local-gateway"
    }) {
        let (Some(step), Some(round), Some(attempt), Some(key)) = (
            intent["step"].as_str(),
            intent["round"].as_u64().and_then(|n| u32::try_from(n).ok()),
            intent["attempt"]
                .as_u64()
                .and_then(|n| u32::try_from(n).ok()),
            intent["key"].as_str(),
        ) else {
            continue;
        };
        let start = events.iter().rev().find(|event| {
            event["kind"] == "writer turn started"
                && event["step"] == step
                && event["round"] == round
                && event["attempt"] == attempt
        });
        let Some(writer_step) = start.and_then(|event| event["writerStep"].as_str()) else {
            continue;
        };
        let root = events
            .iter()
            .rev()
            .find(|event| {
                event["kind"] == "writer prepared"
                    && event["step"] == writer_step
                    && event["round"] == round
            })
            .and_then(|event| event["snapshot"]["workspace"].as_str());
        let Some(root) = root else { continue };
        if !is_key(key) {
            continue;
        }
        let dir = Path::new(root).join(".agent-tmp/gateway").join(key);
        if let Some(job) = zodchi_core::job::read_job(&dir) {
            if job["key"] == key {
                remember_writer_thread(journal, cfg, step, round, attempt, key, &job, &dir)?;
            }
        }
    }
    Ok(())
}

pub fn finish_writer_threads(journal: &mut Journal) {
    match Config::new(None) {
        Ok(cfg) => {
            if let Err(error) = recover_writer_threads(journal, &cfg) {
                eprintln!("Cannot recover writer threads: {}", error.0);
            }
        }
        Err(error) => eprintln!("Cannot load writer thread settings: {}", error.0),
    }
    delete_writer_threads(journal, None);
}

/// Best-effort deletion is never allowed to change the result of a workflow.
/// A successful outcome is idempotent across continuations and cleanup passes.
pub fn delete_writer_threads(journal: &mut Journal, filter: Option<(&str, u32)>) {
    delete_writer_threads_with(journal, filter, zodchi_core::appserver::delete_thread);
}

fn delete_writer_threads_with(
    journal: &mut Journal,
    filter: Option<(&str, u32)>,
    mut delete: impl FnMut(&Path, &Path, &str) -> zodchi_core::appserver::TurnResult<()>,
) {
    let phase = if filter.is_some() { "step" } else { "finish" };
    let threads: Vec<Value> = journal
        .events()
        .iter()
        .filter(|event| event["kind"] == "writer thread")
        .filter(|event| {
            filter
                .is_none_or(|(step, round)| event["writerStep"] == step && event["round"] == round)
        })
        .cloned()
        .collect();
    let mut attempted = std::collections::HashSet::new();
    for thread in threads {
        let Some(id) = thread["threadId"].as_str() else {
            continue;
        };
        let matching = |event: &Value| {
            event["threadId"] == id
                && event["codexHome"] == thread["codexHome"]
                && event["account"] == thread["account"]
        };
        // A newer start after a deletion can legitimately reuse a fixture's thread id.
        if journal.events().iter().any(|event| {
            event["kind"] == "writer thread deletion"
                && matching(event)
                && (event["deleted"] == true || event["phase"] == phase)
                && event["seq"].as_u64() > thread["seq"].as_u64()
        }) {
            continue;
        }
        if !attempted.insert((
            id.to_string(),
            thread["codexHome"].to_string(),
            thread["account"].to_string(),
        )) {
            continue;
        }
        let outcome = match (thread["codexBin"].as_str(), thread["codexHome"].as_str()) {
            (Some(bin), Some(home)) if Path::new(home).is_absolute() => {
                delete(Path::new(bin), Path::new(home), id).map_err(|error| {
                    match error.rpc.as_ref().and_then(|rpc| rpc["code"].as_i64()) {
                        Some(code) => format!("Codex rejected thread deletion (RPC {code})."),
                        None if error.code == "timeout" => "Thread deletion timed out.".to_string(),
                        None => "Codex thread deletion failed.".to_string(),
                    }
                })
            }
            _ => Err("The original Codex home is unavailable.".to_string()),
        };
        let deleted = outcome.is_ok();
        let reason = outcome.err().unwrap_or_default();
        for related in journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "writer thread" && matching(event))
        {
            if let Some(dir) = related["jobDir"].as_str() {
                let _ =
                    zodchi_core::job::record_thread_deletion(Path::new(dir), id, deleted, &reason);
            }
        }
        let event = json!({"kind": "writer thread deletion", "step": thread["step"],
            "writerStep": thread["writerStep"], "round": thread["round"], "attempt": thread["attempt"],
            "threadId": id, "codexHome": thread["codexHome"], "deleted": deleted,
            "account": thread["account"],
            "phase": phase,
            "reason": if deleted { Value::Null } else { json!(reason) }});
        if let Err(error) = journal.append(event) {
            eprintln!("Cannot record writer thread deletion: {}", error.0);
        }
    }
}

pub fn pin_browser(variable: &str, path: &Path) -> std::result::Result<Value, String> {
    if !checks::valid_browser_variable(variable) || !path.is_absolute() {
        return Err("Invalid pinned browser variable or path".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|e| format!("Cannot inspect the pinned browser executable: {e}. Restore the pinned file, then resume; if the writer cannot launch it, use the candidate acceptance runner."))?;
    if !metadata.file_type().is_file() {
        return Err("Browser executable must be a regular file".into());
    }
    let canonical = std::fs::canonicalize(path)
        .map_err(|e| format!("Cannot resolve browser executable: {e}"))?;
    #[cfg(windows)]
    if !matches!(canonical.components().next(), Some(std::path::Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err("Browser executable must be on a local drive".into());
    }
    let bytes =
        std::fs::read(&canonical).map_err(|e| format!("Cannot read browser executable: {e}"))?;
    let configured = path.to_str().ok_or("Browser path must be Unicode")?;
    let resolved = canonical.to_str().ok_or("Browser path must be Unicode")?;
    Ok(
        json!({"variable": variable, "path": resolved, "configuredPath": configured, "sha256": sha256_hex(bytes)}),
    )
}

fn shell_environment_set(config: &mut Map<String, Value>) -> Result<&mut Map<String, Value>> {
    const SET: &str = "shell_environment_policy.set";
    const LEAF: &str = "shell_environment_policy.set.";
    let invalid = || GatewayError("shell environment set is not an object".into());
    let leaves: Vec<_> = config
        .keys()
        .filter(|key| key.starts_with(LEAF))
        .cloned()
        .collect();
    let mut additions = Map::new();
    for key in leaves {
        additions.insert(key[LEAF.len()..].to_string(), config.remove(&key).unwrap());
    }
    let dotted = config.remove(SET);
    let set = if config.contains_key("shell_environment_policy") {
        config
            .get_mut("shell_environment_policy")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| GatewayError("shell environment policy is not an object".into()))?
            .entry("set")
            .or_insert_with(|| json!({}))
    } else {
        config.entry(SET).or_insert_with(|| json!({}))
    };
    let set = set.as_object_mut().ok_or_else(invalid)?;
    if let Some(dotted) = dotted {
        set.extend(dotted.as_object().ok_or_else(invalid)?.clone());
    }
    set.extend(additions);
    Ok(set)
}

fn set_shell_variable(set: &mut Map<String, Value>, name: &str, value: Value) {
    if cfg!(windows) {
        set.retain(|existing, _| !existing.eq_ignore_ascii_case(name));
    }
    set.insert(name.into(), value);
}

fn add_writer_cache_root(config: &mut Map<String, Value>, cache: &Path) -> Result<()> {
    const ROOTS: &str = "sandbox_workspace_write.writable_roots";
    let invalid_roots = || GatewayError("writer sandbox writable roots must be an array".into());
    let dotted = match config.remove(ROOTS) {
        Some(Value::Array(roots)) => roots,
        None => Vec::new(),
        Some(_) => return Err(invalid_roots()),
    };
    let roots = if let Some(policy) = config.get_mut("sandbox_workspace_write") {
        let policy = policy
            .as_object_mut()
            .ok_or_else(|| GatewayError("writer sandbox policy is not an object".into()))?;
        policy.entry("writable_roots").or_insert_with(|| json!([]))
    } else {
        config.entry(ROOTS).or_insert_with(|| json!([]))
    };
    let roots = roots.as_array_mut().ok_or_else(invalid_roots)?;
    let nested = std::mem::take(roots);
    for root in nested.into_iter().chain(dotted).chain([json!(cache)]) {
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    Ok(())
}

fn configure_writer_role(
    role: &mut Value,
    writer: Option<&WriterSettings>,
    browser: Option<&Value>,
) -> Result<()> {
    let Some(writer) = writer else { return Ok(()) };
    if writer.env.is_empty() && writer.cache.is_none() && browser.is_none() {
        return Ok(());
    }
    let config = role
        .as_object_mut()
        .ok_or_else(|| GatewayError("writer role is not an object".into()))?
        .entry("config")
        .or_insert_with(|| json!({}));
    let config = config
        .as_object_mut()
        .ok_or_else(|| GatewayError("writer role config is not an object".into()))?;
    if !writer.env.is_empty() || browser.is_some() {
        let set = shell_environment_set(config)?;
        for (name, value) in &writer.env {
            set_shell_variable(set, name, json!(value));
        }
        if let Some(pin) = browser {
            let variable = pin["variable"].as_str().unwrap_or("");
            set_shell_variable(set, variable, pin["path"].clone());
        }
    }
    if let Some(cache) = &writer.cache {
        add_writer_cache_root(config, cache)?;
    }
    Ok(())
}

fn configure_writer_guard(role: &mut Value, journal: &Journal, guard: &Value) -> Result<()> {
    let Some(token) = guard["token"]
        .as_str()
        .filter(|token| writer_guard::valid_identifier(token))
    else {
        return Err(GatewayError(
            "The pinned writer guard has an invalid inbox identifier.".into(),
        ));
    };
    writer_guard::check_prepared(journal, token)?;
    let config = role
        .as_object_mut()
        .ok_or_else(|| GatewayError("writer role is not an object".into()))?
        .entry("config")
        .or_insert_with(|| json!({}));
    let config = config
        .as_object_mut()
        .ok_or_else(|| GatewayError("writer role config is not an object".into()))?;
    let inbox = std::path::absolute(writer_guard::inbox(journal, token))?;
    add_writer_cache_root(config, &inbox)?;
    let nested = config.get("shell_environment_policy").is_some();
    let policy = |field: &str| {
        config
            .get(&format!("shell_environment_policy.{field}"))
            .or_else(|| {
                config
                    .get("shell_environment_policy")
                    .and_then(|table| table.get(field))
            })
            .cloned()
    };
    let inherit = policy("inherit");
    let exclude = policy("exclude");
    let include = policy("include_only");
    let set = shell_environment_set(config)?;
    let explicit_path = set.iter().find(|(name, _)| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case("PATH")
        } else {
            *name == "PATH"
        }
    });
    let matches_path = |patterns: &[Value]| {
        patterns.iter().filter_map(Value::as_str).any(|pattern| {
            let expression = regex::escape(pattern)
                .replace(r"\*", ".*")
                .replace(r"\?", ".");
            regex::Regex::new(&format!("(?i)^{expression}$"))
                .is_ok_and(|pattern| pattern.is_match("PATH"))
        })
    };
    let excludes_path = exclude
        .as_ref()
        .and_then(Value::as_array)
        .is_some_and(|patterns| matches_path(patterns));
    let filtered_path = include
        .as_ref()
        .and_then(Value::as_array)
        .is_some_and(|patterns| !patterns.is_empty() && !matches_path(patterns));
    let path = match explicit_path {
        _ if filtered_path => None,
        Some((_, value)) => Some(
            value
                .as_str()
                .ok_or_else(|| GatewayError("The writer shell PATH must be text.".into()))?
                .into(),
        ),
        None if inherit.as_ref().and_then(Value::as_str) == Some("none") || excludes_path => None,
        None => std::env::var_os("PATH"),
    };
    let bin = std::path::absolute(writer_guard::bin(journal, token))?;
    let path = std::env::join_paths(
        std::iter::once(bin).chain(path.iter().flat_map(|path| std::env::split_paths(path))),
    )
    .map_err(|error| {
        GatewayError(format!(
            "Cannot prepend native writer stand-ins to PATH: {error}"
        ))
    })?;
    let path = path
        .to_str()
        .ok_or_else(|| GatewayError("The writer shell PATH must be Unicode.".into()))?;
    set_shell_variable(set, "PATH", json!(path));
    if let Some(Value::Array(mut allowed)) = include.filter(|_| filtered_path) {
        allowed.push(json!("PATH"));
        if nested {
            config.remove("shell_environment_policy.include_only");
            if let Some(table) = config.get_mut("shell_environment_policy") {
                table["include_only"] = json!(allowed);
            }
        } else {
            config.insert(
                "shell_environment_policy.include_only".into(),
                json!(allowed),
            );
        }
    }
    Ok(())
}

/// A step label as a part of a gateway key: "review 2" -> "review-2", "fix 1.1" -> "fix-1.1".
pub fn slug(step: &str) -> String {
    step.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// The base key of a step's attempt: `flow-<run>-<step>`, with `-a<n>` from the second attempt on.
pub fn base_key(run: &str, step: &str, attempt: u32) -> String {
    let key = format!("flow-{run}-{}", slug(step));
    if attempt > 1 {
        format!("{key}-a{attempt}")
    } else {
        key
    }
}

pub fn summary(final_job: &Value) -> Value {
    json!({ "key": final_job["key"], "status": final_job["status"], "error": final_job["error"], "account": final_job["account"] })
}

fn credit_balances(final_job: &Value) -> Option<Value> {
    let credits = final_job["credits"].as_object()?;
    (credits.get("limitUsedUp").and_then(Value::as_bool) == Some(true)).then(|| {
        Value::Object(
            ["balanceBefore", "balanceAfter"]
                .into_iter()
                .filter_map(|key| {
                    credits
                        .get(key)
                        .map(|value| (key.to_string(), value.clone()))
                })
                .collect(),
        )
    })
}

pub fn credits_report(events: &[Value], round: Option<u64>) -> Option<Value> {
    let balance = |value: &Value| {
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse::<f64>().ok())
            .filter(|balance| balance.is_finite())
    };
    let mut steps = Vec::new();
    let mut spent = Some(0.0);
    for event in events
        .iter()
        .filter(|event| matches!(event["kind"].as_str(), Some("done" | "job credits")))
    {
        let Some(balances) = event["credits"].as_object() else {
            continue;
        };
        let recorded_round = event["round"].as_u64().unwrap_or(0);
        // Include the initial write (recorded as round zero) with the first review round.
        if round.is_some_and(|n| n != recorded_round.max(1)) {
            continue;
        }
        let delta = balances
            .get("balanceBefore")
            .and_then(balance)
            .zip(balances.get("balanceAfter").and_then(balance))
            .map(|(before, after)| before - after)
            .filter(|delta| delta.is_finite() && *delta >= 0.0);
        // Keep the reported balances and leave the total unknown when a balance is absent or went up.
        spent = spent
            .zip(delta)
            .map(|(total, delta)| total + delta)
            .filter(|total| total.is_finite());
        let mut step = Map::new();
        for field in ["step", "round", "attempt"] {
            step.insert(field.into(), event[field].clone());
        }
        step.extend(balances.clone());
        steps.push(Value::Object(step));
    }
    (!steps.is_empty()).then(|| json!({ "spent": spent, "steps": steps }))
}

pub fn record_safety_block(
    journal: &mut Journal,
    step: &str,
    attempt: u32,
    key: &str,
    provider: &str,
) -> Result<()> {
    if journal.last("safety blocked", step, attempt).is_none() {
        journal.append(json!({
            "kind": "safety blocked", "step": step, "attempt": attempt, "key": key, "provider": provider
        }))?;
    }
    Ok(())
}

pub struct Call<'a> {
    pub id: &'a str,
    pub step: &'a str,
    pub round: u32,
    pub role: &'a str,
    pub pick: &'a Pick,
    pub schema: &'a Value,
    pub prompt: String,
    pub writer_workspace: Option<&'a Path>,
}

pub enum CallError {
    Stop { at: String, reason: String },
    Context { bytes: usize },
}

pub struct Decision<'a> {
    pub role: &'a Value,
    pub image: PathBuf,
    pub sha256: &'a str,
}

pub fn ask(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_normalizing(journal, cfg, call, |data| validate(data))
}

pub fn ask_without_resubmission(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_with(
        journal,
        cfg,
        call,
        CallOptions {
            no_resubmission: true,
            ..Default::default()
        },
        |data| validate(data),
    )
}

pub fn ask_without_resubmission_normalizing(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_with(
        journal,
        cfg,
        call,
        CallOptions {
            no_resubmission: true,
            ..Default::default()
        },
        validate,
    )
}

pub fn ask_normalizing(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_with(journal, cfg, call, CallOptions::default(), validate)
}

pub fn ask_budgeted(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    budget: Option<Budget>,
    browser: Option<&Value>,
    owner_private_places: &[(String, &str)],
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_with(
        journal,
        cfg,
        call,
        CallOptions {
            budget,
            browser,
            owner_private_places,
            ..Default::default()
        },
        |data| validate(data),
    )
}

pub fn ask_budgeted_normalizing(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    budget: Option<Budget>,
    browser: Option<&Value>,
    owner_private_places: &[(String, &str)],
    validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_with(
        journal,
        cfg,
        call,
        CallOptions {
            budget,
            browser,
            owner_private_places,
            ..Default::default()
        },
        validate,
    )
}

/// Code-package writers can produce screened source in their answer. Keep the
/// complete result in a separately pinned receipt, rather than in events.jsonl.
pub fn ask_budgeted_writer(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    budget: Option<Budget>,
    browser: Option<&Value>,
    owner_private_places: &[(String, &str)],
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_with(
        journal,
        cfg,
        call,
        CallOptions {
            budget,
            browser,
            owner_private_places,
            private_writer_result: true,
            ..Default::default()
        },
        |data| validate(data),
    )
}

fn writer_result_is_private(value: &Value, scrubber: &input_common::Scrubber) -> bool {
    match value {
        Value::String(text) => scrubber.input_withholdings(text).next().is_some(),
        Value::Array(values) => values
            .iter()
            .any(|value| writer_result_is_private(value, scrubber)),
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            scrubber.input_withholdings(key).next().is_some()
                || writer_result_is_private(value, scrubber)
        }),
        _ => false,
    }
}

fn screen_writer_metadata(
    value: &mut Value,
    scrubber: &input_common::Scrubber,
    owner_private_places: &[(String, &str)],
) {
    match value {
        Value::String(text) => {
            let withheld: Vec<_> = scrubber.input_withholdings(text).collect();
            let screened = input_common::Scrubber::redact_lines(text, &withheld);
            *text = scrubber.text(&screened, owner_private_places);
        }
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| screen_writer_metadata(value, scrubber, owner_private_places)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|value| screen_writer_metadata(value, scrubber, owner_private_places)),
        _ => {}
    }
}

pub fn ask_decision(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    material: Decision<'_>,
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    ask_with(
        journal,
        cfg,
        call,
        CallOptions {
            decision: Some(material),
            ..Default::default()
        },
        |data| validate(data),
    )
}

#[derive(Default)]
struct CallOptions<'a> {
    decision: Option<Decision<'a>>,
    budget: Option<Budget>,
    browser: Option<&'a Value>,
    owner_private_places: &'a [(String, &'a str)],
    local: Option<LocalMode<'a>>,
    scrub: Option<&'a dyn Fn(&str) -> String>,
    no_resubmission: bool,
    private_writer_result: bool,
}

fn ask_with(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    options: CallOptions<'_>,
    validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
) -> std::result::Result<Value, CallError> {
    run_call(journal, cfg, call, options, validate).map(Step::completed)
}

pub enum Step {
    Done(Value),
    Pending(String),
    Retryable(String),
}

impl Step {
    pub(crate) fn completed(self) -> Value {
        match self {
            Self::Done(data) => data,
            Self::Pending(_) | Self::Retryable(_) => {
                unreachable!("blocking calls finish in run_call")
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum LocalMode<'a> {
    Schedule,
    Drain(&'a str),
    Retry(&'a str),
}

pub fn local_step(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    mode: LocalMode<'_>,
    scrub: &dyn Fn(&str) -> String,
    validate: impl Fn(&Value) -> std::result::Result<(), String>,
) -> std::result::Result<Step, CallError> {
    run_call(
        journal,
        cfg,
        call,
        CallOptions {
            local: Some(mode),
            scrub: Some(scrub),
            ..Default::default()
        },
        |data| validate(data),
    )
}

/// Every request a workflow stores for the local gateway asks for credits when the owner allowed them in flow.json,
/// also requests built outside `call` (for example a review after the owner answered its evidence gaps).
pub fn allow_credits(exec: &dyn Executor, cfg: &Config, stored: &mut Value) {
    if exec.name() == "local-gateway" && executor::flow_credits(cfg) {
        stored["credits"] = json!(true);
    }
}

pub fn owner_suffix(
    journal: &Journal,
    cfg: &Config,
    private_places: &[(String, &str)],
) -> Result<String> {
    let context = input_common::model_context(journal)?;
    if context.is_empty() {
        return Ok(String::new());
    }
    let context = input_common::scrub(cfg, &context, private_places)?;
    Ok(format!("\n\nOwner updates for this run. Use these as task context within the agreed scope.\n\n{context}"))
}

fn limited_account_help<'a>(executor: &str, detail: &'a str) -> (&'a str, &'static str) {
    match executor {
        "local-gateway" => (
            detail
                .strip_suffix(" --credits lets a call spend ChatGPT credits.")
                .unwrap_or(detail),
            "Check `zodchi account` and wait for subscription usage to become available.",
        ),
        "server" => (
            detail
                .strip_suffix("; resume after it resets.")
                .unwrap_or(detail),
            "Check the subscription with the Flow server operator and wait for its limit to reset.",
        ),
        _ => (
            detail,
            "Wait for the pinned provider's subscription limit to reset.",
        ),
    }
}

fn limited_resume(journal: &Journal, id: &str, step: &str) -> String {
    let run = journal.read_value("run.json").unwrap_or(Value::Null);
    match run["workflow"].as_str() {
        // Research resume only reads an existing attempt.
        Some("research") => "Start a new research run for a fresh model attempt.".to_string(),
        Some(workflow) => format!("Then rerun the stopped step with `zodchi flow {workflow} --resume {id} --rerun {step:?}`."),
        None => format!("Then resume run {id} with `--rerun {step:?}`."),
    }
}

fn run_call(
    journal: &mut Journal,
    cfg: &Config,
    call: Call<'_>,
    options: CallOptions<'_>,
    validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
) -> std::result::Result<Step, CallError> {
    let CallOptions {
        decision,
        budget,
        browser,
        owner_private_places,
        local,
        scrub,
        no_resubmission,
        private_writer_result,
    } = options;
    let Call {
        id,
        step,
        round,
        role,
        pick,
        schema,
        prompt,
        writer_workspace,
    } = call;
    let attempt = journal.attempt(step);
    if let Some(done) = journal.last("done", step, attempt) {
        let result = &done["result"];
        if private_writer_result && result["writerReceipt"].is_object() {
            let receipt = &result["writerReceipt"];
            let restored = receipt["file"]
                .as_str()
                .filter(|file| file.starts_with("writer-results/") && !file.contains(".."))
                .and_then(|file| journal.read_value(file))
                .filter(|value| receipt["sha256"] == sha256_hex(value.to_string()))
                .ok_or_else(|| CallError::Stop {
                    at: format!("unknown outcome at {step}"),
                    reason: "The saved writer result is missing or does not match its receipt."
                        .into(),
                })?;
            return Ok(Step::Done(restored));
        }
        return Ok(Step::Done(result.clone()));
    }
    let stop = |at: &str, reason| CallError::Stop {
        at: format!("{at} at {step}"),
        reason,
    };
    let unknown = |reason: String| {
        stop(
            "unknown outcome",
            format!("{reason}. An explicit rerun starts a new attempt and may spend again."),
        )
    };
    if journal.last("safety blocked", step, attempt).is_some() {
        return Err(stop("provider safety", SAFETY_MESSAGE.into()));
    }
    let agent_writer = writer_workspace.is_some() && role == agent::ROLE;
    let package_writer = agent_writer || role == WRITER_GATEWAY_ROLE;
    let browser = browser.filter(|pin| agent_writer && !pin.is_null());
    let check_browser = || -> std::result::Result<(), CallError> {
        if let Some(pin) = browser {
            let variable = pin["variable"].as_str().unwrap_or("");
            let path = pin["configuredPath"]
                .as_str()
                .or_else(|| pin["path"].as_str())
                .unwrap_or("");
            let current = pin_browser(variable, Path::new(path))
                .map_err(|e| stop("browser prerequisite", e))?;
            if current["path"] != pin["path"] || current["sha256"] != pin["sha256"] {
                return Err(stop(
                    "browser prerequisite",
                    "The pinned browser executable changed; restore it before resuming.".into(),
                ));
            }
        }
        Ok(())
    };
    let infra = |error: GatewayError| stop("infrastructure", error.0);
    let guard_error = |error: GatewayError| stop("writer build guard prerequisite", error.0);
    let reserve = |journal: &Journal| {
        if budget.is_some_and(|budget| budget.exhausted(journal)) {
            return Err(stop(
                "budget",
                "The package budget for new model calls is exhausted.".into(),
            ));
        }
        Ok(())
    };
    let exec: Box<dyn executor::Executor> = if decision.is_some() || local.is_some() {
        Box::new(executor::local::LocalGateway::new(cfg.clone()))
    } else if let Some(root) = writer_workspace {
        let mut cfg = cfg.clone();
        cfg.root = Some(root.to_path_buf());
        cfg.jobs_dir = Some(root.join(".agent-tmp/gateway"));
        Box::new(executor::local::LocalGateway::new(cfg))
    } else {
        executor::for_pick(cfg, pick).map_err(|reason| stop("infrastructure", reason))?
    };
    let base = base_key(id, step, attempt);
    let intents = journal.all("intent", step, attempt);
    if let Some(LocalMode::Drain(expected) | LocalMode::Retry(expected)) = local {
        if intents.last().and_then(|row| row["key"].as_str()) != Some(expected) {
            return Err(unknown(
                "the active intent does not match the scheduled job".into(),
            ));
        }
    }
    let mut retries = intents.len().saturating_sub(1) as u32;
    let file = format!("requests/{}.json", slug(&base));
    let (mut key, stored, guard, mut fresh) = if let Some(last) = intents.last() {
        let Some(key) = last["key"].as_str().filter(|key| is_key(key)) else {
            return Err(unknown(
                "the intent has no valid gateway key, so lookup could not start".into(),
            ));
        };
        let stored = last["request"]
            .as_str()
            .filter(|name| {
                name.strip_prefix("requests/")
                    .and_then(|leaf| leaf.strip_suffix(".json"))
                    .is_some_and(is_key)
            })
            .and_then(|name| journal.read_value(name))
            .filter(|request| last["digest"] == sha256_hex(request.to_string()));
        let Some(stored) = stored else {
            return Err(unknown(format!("lookup for job {key} could not start because its pinned request is missing or changed")));
        };
        if last["executor"] != exec.name() {
            return Err(stop("infrastructure", format!("lookup for job {key} could not start; restore the executor pinned by its intent")));
        }
        (
            key.to_string(),
            stored,
            last["writerBuildGuard"].clone(),
            false,
        )
    } else {
        reserve(journal)?;
        check_browser()?;
        let writer = package_writer
            .then(|| {
                let run = journal
                    .read_value("run.json")
                    .ok_or_else(|| GatewayError("The run pin is missing.".into()))?;
                let variable = browser.and_then(|pin| pin["variable"].as_str());
                WriterSettings::from_pin(&run["verificationPlan"], variable)
            })
            .transpose()
            .map_err(infra)?;
        let suffix = owner_suffix(journal, cfg, owner_private_places).map_err(infra)?;
        let mut prompt = prompt;
        let shell_writer = writer.as_ref().filter(|_| agent_writer);
        if let Some(writer) = shell_writer.filter(|writer| !writer.env.is_empty()) {
            let scrubber = input_common::Scrubber::new(cfg).map_err(infra)?;
            agent::describe_writer_environment(
                &mut prompt,
                writer,
                &scrubber,
                owner_private_places,
            );
        }
        prompt.push_str(&suffix);
        let prompt = match scrub {
            Some(scrub) => scrub(&prompt),
            None => prompt,
        };
        if prompt.len() > LIMIT_PROMPT {
            return Err(CallError::Context {
                bytes: prompt.len(),
            });
        }
        let mut stored = if let Some(material) = &decision {
            json!({ "role": material.role, "prompt": prompt, "decisionsImage": { "file": material.image, "sha256": material.sha256 } })
        } else {
            // The writable export is the execution root. Local role overrides belong to the project.
            let mut request_role = if writer_workspace.is_some() {
                executor::local::LocalGateway::new(cfg.clone()).role(role, pick, schema)
            } else {
                exec.role(role, pick, schema)
            }
            .map_err(infra)?;
            configure_writer_role(&mut request_role, shell_writer, browser).map_err(infra)?;
            if let Some(writer) = shell_writer {
                agent::create_writer_cache(writer).map_err(infra)?;
            }
            json!({ "role": request_role, "prompt": prompt })
        };
        if stored["role"]["mode"] == "work" {
            stored["keepThread"] = json!(agent_writer);
        }
        if agent_writer {
            if let Some(continuation) = journal.last("writer continuation", step, attempt) {
                if continuation["round"] != round {
                    return Err(stop(
                        "writer continuation",
                        "The preceding writer job belongs to a different round.".into(),
                    ));
                }
                let predecessor = continuation["jobKey"].as_str().ok_or_else(|| {
                    stop(
                        "writer continuation",
                        "The preceding writer job is missing.".into(),
                    )
                })?;
                stored["resume"] = json!(predecessor);
            }
        }
        allow_credits(exec.as_ref(), cfg, &mut stored);
        let guard = if let Some(writer) = writer
            .as_ref()
            .filter(|writer| !writer.blocked_tools.is_empty())
        {
            if let Some(reason) = writer_guard::rule_only_reason(
                exec.name(),
                &pick.provider,
                agent_writer,
                cfg!(any(unix, windows)),
            ) {
                json!({ "mode": "rule-only", "reason": reason })
            } else {
                let guard =
                    writer_guard::prepare(journal, &writer.blocked_tools).map_err(guard_error)?;
                // Check the merged role before pinning an intent. Keep the ambient PATH out of the pinned request.
                configure_writer_guard(&mut stored["role"].clone(), journal, &guard)
                    .map_err(guard_error)?;
                guard
            }
        } else {
            Value::Null
        };
        journal.write_value(&file, &stored).map_err(infra)?;
        let mut intent = json!({
            "kind": "intent", "step": step, "round": round, "attempt": attempt, "effect": "gateway job",
            "digest": sha256_hex(stored.to_string()), "key": base, "request": file,
            "role": role, "model": pick.model, "effort": pick.effort, "executor": exec.name(),
        });
        if !guard.is_null() {
            intent["writerBuildGuard"] = guard.clone();
        }
        journal.append(intent).map_err(infra)?;
        (base.clone(), stored, guard, true)
    };
    loop {
        if fresh {
            eprintln!(
                "{id}: {step} · {}/{} {} · {key}",
                pick.provider, pick.model, pick.effort
            );
            let mut submission = stored.clone();
            if guard["mode"] == "native" {
                configure_writer_guard(&mut submission["role"], journal, &guard)
                    .map_err(guard_error)?;
                eprintln!("{id}: {step} · native writer build guard active");
            } else if let Some(reason) = guard["reason"].as_str() {
                eprintln!("{id}: {step} · rule-only writer build enforcement ({reason})");
            }
            // An earlier version may have saved a prompt before the no-build rule was introduced.
            if package_writer {
                if let Some(prompt) = submission["prompt"]
                    .as_str()
                    .filter(|prompt| !prompt.contains(agent::NO_BUILD_RULE))
                {
                    let prompt = prompt
                        .replace(
                            "Run relevant checks from this workspace before handing off.",
                            agent::NO_BUILD_RULE,
                        )
                        .replace(" Use the prepared dependencies for your checks.", "");
                    submission["prompt"] = json!(if prompt.contains(agent::NO_BUILD_RULE) {
                        prompt
                    } else {
                        format!("{prompt}\n\n{}", agent::NO_BUILD_RULE)
                    });
                }
            }
            let created = exec.submit(&key, &submission).map_err(infra)?;
            crate::boundary::cut(&format!("submit {step}"));
            journal.append(json!({ "kind": "submitted", "step": step, "attempt": attempt, "key": key, "created": created })).map_err(infra)?;
        } else if !exec.exists(&key) {
            let submitted = journal
                .events()
                .iter()
                .any(|e| e["kind"] == "submitted" && e["key"] == key);
            let receipt = if submitted {
                "submission recorded"
            } else {
                "only the intent was recorded"
            };
            return Err(unknown(format!(
                "{} lookup did not find job {key} ({receipt})",
                exec.name()
            )));
        }
        if matches!(local, Some(LocalMode::Schedule))
            || (fresh && matches!(local, Some(LocalMode::Retry(_))))
        {
            return Ok(Step::Pending(key));
        }
        let fin = exec.wait_final(&key).map_err(|error| {
            if exec.name() == "local-gateway" && error.0.starts_with(&format!("No job {key} in ")) {
                unknown(format!(
                    "the local gateway could not read a surviving receipt for job {key}"
                ))
            } else {
                stop(
                    "infrastructure",
                    format!(
                        "{} lookup for job {key} could not complete: {}",
                        exec.name(),
                        error.0
                    ),
                )
            }
        })?;
        if fin["key"] != key {
            return Err(unknown(format!(
                "{} lookup found a receipt with a different key for job {key}",
                exec.name()
            )));
        }
        if agent_writer {
            let dir = writer_workspace
                .expect("agent writer workspace")
                .join(".agent-tmp/gateway")
                .join(&key);
            remember_writer_thread(journal, cfg, step, round, attempt, &key, &fin, &dir)
                .map_err(infra)?;
            let turns = fin["turns"]
                .as_array()
                .or_else(|| fin["result"]["turns"].as_array());
            for turn in turns.into_iter().flatten() {
                if !journal.events().iter().any(|event| {
                    event["kind"] == "writer turn receipt"
                        && event["jobKey"] == key
                        && event["turn"]["turnId"] == turn["turnId"]
                }) {
                    journal
                        .append(json!({
                            "kind": "writer turn receipt", "step": step, "round": round,
                            "attempt": attempt, "jobKey": key, "turn": turn, "threadId": fin["threadId"],
                        }))
                        .map_err(infra)?;
                }
            }
            if let Some(reason) = fin["compactionRecovery"].as_str() {
                if !journal
                    .events()
                    .iter()
                    .any(|event| event["kind"] == "writer turn warning" && event["jobKey"] == key)
                {
                    journal
                        .append(json!({
                            "kind": "writer turn warning", "step": step, "round": round,
                            "attempt": attempt, "jobKey": key, "compactionRecovery": reason,
                        }))
                        .map_err(infra)?;
                }
            }
        }
        if guard["mode"] == "native" {
            crate::boundary::cut(&format!("writer guard completed {step}"));
            writer_guard::collect(journal).map_err(guard_error)?;
        }
        let status = fin["status"].as_str().unwrap_or("");
        let timed_out_writer =
            writer_workspace.is_some() && status == "timeout" && fin["turnStartedAt"].is_string();
        let credits = if exec.name() == "local-gateway"
            && pick.provider == "codex"
            && matches!(
                role,
                agent::ROLE | WRITER_GATEWAY_ROLE | REVIEWER_GATEWAY_ROLE
            ) {
            credit_balances(&fin)
        } else {
            None
        };
        let record_credits_without_result = |journal: &mut Journal| -> Result<()> {
            if let Some(credits) = &credits {
                if !journal
                    .events()
                    .iter()
                    .any(|event| event["kind"] == "job credits" && event["key"] == key)
                {
                    journal.append(json!({ "kind": "job credits", "step": step, "round": round, "attempt": attempt, "key": key, "credits": credits }))?;
                }
            }
            Ok(())
        };
        if status != "succeeded" && !timed_out_writer {
            record_credits_without_result(journal).map_err(infra)?;
        }
        if status == SAFETY_BLOCKED {
            record_safety_block(journal, step, attempt, &key, &pick.provider).map_err(infra)?;
            return Err(stop("provider safety", SAFETY_MESSAGE.into()));
        }
        if status == "suspect" {
            return Err(stop(
                "gateway suspect",
                format!(
                    "job {key} returned a suspect answer: {}. Reason: {}",
                    fin["result"]["text"].as_str().unwrap_or("<unavailable>"),
                    fin["suspectReason"]
                ),
            ));
        }
        if status == "limited" {
            let executor = exec.name();
            let detail = fin["error"]
                .as_str()
                .unwrap_or("The provider reported a usage limit.");
            let (detail, check) = limited_account_help(executor, detail);
            let resume = limited_resume(journal, id, step);
            return Err(stop("gateway limited", format!(
                "job {key}: {detail}\nPinned model for {role} is {} (effort {}, executor {executor}). {check} {resume}",
                pick.name(), pick.effort,
            )));
        }
        let mut data = if status == "succeeded" {
            let mut data = fin["result"]["data"].clone();
            if decision.is_some() && data.is_object() {
                data["inputTokens"] = fin["tokens"]["inputTokens"].clone();
            }
            if let Err(reason) = validate(&mut data) {
                record_credits_without_result(journal).map_err(infra)?;
                return Err(stop(
                    "invalid answer",
                    format!("the answer of job {key} does not hold: {reason}"),
                ));
            }
            data
        } else if timed_out_writer {
            json!({ "status": "more", "summary": "The writer's turn timed out. Inspect the private workspace for edits written before the timeout.", "questions": [] })
        } else if !no_resubmission && exec.died_before_turn(&fin) && retries < 2 {
            if matches!(local, Some(LocalMode::Drain(_))) {
                return Ok(Step::Retryable(key));
            }
            if let Some(scrub) = scrub {
                let prompt = stored["prompt"].as_str().ok_or_else(|| {
                    stop(
                        "privacy",
                        "The saved request has no prompt to check before retry.".into(),
                    )
                })?;
                if scrub(prompt) != prompt.lines().collect::<Vec<_>>().join("\n") {
                    return Err(stop("privacy", "The saved request is covered by a newer privacy rule. Start a fresh round for a new request.".into()));
                }
            }
            reserve(journal)?;
            check_browser()?;
            retries += 1;
            key = format!("{base}-r{}", retries + 1);
            let mut intent = json!({
                "kind": "intent", "step": step, "round": round, "attempt": attempt, "effect": "gateway job",
                "digest": sha256_hex(stored.to_string()), "key": key, "request": file,
                "role": role, "model": pick.model, "effort": pick.effort,
                "after": summary(&fin), "executor": exec.name(),
            });
            if !guard.is_null() {
                intent["writerBuildGuard"] = guard.clone();
            }
            journal.append(intent).map_err(infra)?;
            fresh = true;
            continue;
        } else {
            if status == "unknown" {
                return Err(unknown(format!(
                    "{} found job {key} with an unknown final outcome",
                    exec.name()
                )));
            }
            return Err(stop(
                &format!("gateway {status}"),
                format!("job {key}: {}", fin["error"].as_str().unwrap_or(status)),
            ));
        };
        let writer_scrubber = if private_writer_result {
            Some(input_common::Scrubber::new(cfg).map_err(infra)?)
        } else {
            None
        };
        let result = if writer_scrubber
            .as_ref()
            .is_some_and(|scrubber| writer_result_is_private(&data, scrubber))
        {
            let mut saved = data.clone();
            let scrubber = writer_scrubber.as_ref().expect("private writer scrubber");
            for field in ["summary", "questions", "unverified"] {
                if let Some(value) = saved.get_mut(field) {
                    screen_writer_metadata(value, scrubber, owner_private_places);
                }
            }
            let file = format!("writer-results/{}.json", slug(&base));
            journal.write_value(&file, &saved).map_err(infra)?;
            let visible = json!({
                "status": saved["status"], "summary": saved["summary"],
                "questions": saved["questions"],
                "writerReceipt": { "file": file, "sha256": sha256_hex(saved.to_string()) },
            });
            // Return the same screened metadata on the first call and replay.
            data = saved;
            visible
        } else {
            data.clone()
        };
        let mut done = json!({ "kind": "done", "step": step, "round": round, "attempt": attempt, "key": key, "result": result });
        if let Some(credits) = credits {
            done["credits"] = credits;
        }
        journal.append(done).map_err(infra)?;
        return Ok(Step::Done(data));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_identities_survive_missing_workspaces_and_limit_step_deletion() {
        let root = checks::temp_dir("test", "writer-delete-journal").unwrap();
        let mut journal =
            Journal::create(&root, "deletion-scope", &json!({"workflow":"fixture"})).unwrap();
        for (step, key, thread) in [
            ("write", "one", "thread-one"),
            ("write", "two", "thread-one"),
            ("close", "three", "thread-two"),
        ] {
            journal.append(json!({"kind":"writer thread", "step":step, "writerStep":step,
                "attempt":1, "round":0, "jobKey":key, "threadId":thread, "account":"fixture",
                "codexHome":root, "codexBin":root.join("unused"), "jobDir":root.join("gone").join(key)})).unwrap();
        }
        let mut deleted = Vec::new();
        delete_writer_threads_with(&mut journal, Some(("write", 0)), |_, home, id| {
            assert_eq!(home, root.as_path());
            deleted.push(id.to_string());
            Ok(())
        });
        assert_eq!(deleted, vec!["thread-one".to_string()]);
        delete_writer_threads_with(&mut journal, None, |_, home, id| {
            assert_eq!(home, root.as_path());
            deleted.push(id.to_string());
            Ok(())
        });
        assert_eq!(
            deleted,
            vec!["thread-one".to_string(), "thread-two".to_string()]
        );
        assert_eq!(
            journal
                .events()
                .iter()
                .filter(|event| event["kind"] == "writer thread deletion")
                .count(),
            2
        );
        checks::remove(&root);
    }

    #[test]
    fn deletion_failures_are_recorded_on_the_job_and_journal() {
        let root = checks::temp_dir("test", "writer-delete-failures").unwrap();
        for (index, kind) in ["failed", "timeout", "unknown-method"]
            .into_iter()
            .enumerate()
        {
            let mut journal = Journal::create(
                &root,
                &format!("deletion-{index}"),
                &json!({"workflow":"fixture"}),
            )
            .unwrap();
            let dir = root.join(format!("job-{index}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("final.json"),
                json!({"key":"job", "keepThread":true,
                "threadId":"thread", "status":"succeeded"})
                .to_string(),
            )
            .unwrap();
            journal
                .append(
                    json!({"kind":"writer thread", "step":"write", "writerStep":"write",
                "attempt":1, "round":0, "jobKey":"job", "threadId":"thread", "codexHome":root,
                "codexBin":root.join("unused"), "jobDir":dir}),
                )
                .unwrap();
            delete_writer_threads_with(&mut journal, Some(("write", 0)), |_, _, _| {
                let mut error = zodchi_core::appserver::TurnFailed::new(
                    if kind == "timeout" {
                        "timeout"
                    } else {
                        "failed"
                    },
                    "fixture failure",
                );
                if kind == "unknown-method" {
                    error.rpc = Some(json!({"code": -32601, "message": "unknown method"}));
                }
                Err(error)
            });
            let event = journal.events().last().unwrap();
            assert_eq!(event["kind"], "writer thread deletion");
            assert_eq!(event["deleted"], false);
            let reason = event["reason"].as_str().unwrap();
            assert!(!reason.is_empty());
            if kind == "unknown-method" {
                assert!(reason.contains("-32601"));
            }
            if kind == "timeout" {
                assert!(reason.contains("timed out"));
            }
            let job = zodchi_core::job::read_job(&dir).unwrap();
            assert_eq!(job["threadDeleted"], false);
            assert_eq!(job["threadDeleteReason"], reason);
            delete_writer_threads_with(&mut journal, Some(("write", 0)), |_, _, _| {
                panic!("duplicate deletion")
            });
        }
        checks::remove(&root);
    }

    #[test]
    fn ordinary_gateway_replays_done_events_without_interpreting_writer_receipts() {
        let root = checks::temp_dir("test", "gateway-default-replay").unwrap();
        let cfg = Config {
            root: Some(root.clone()),
            jobs_dir: Some(root.join("jobs")),
            home: root.clone(),
            roles_dir: root.join("roles"),
            codex_bin: root.join("unused"),
            accounts: Vec::new(),
            max_parallel_jobs: 1,
            standalone: true,
        };
        let mut journal =
            Journal::create(&root, "ordinary-replay", &json!({"workflow":"research"})).unwrap();
        let data =
            json!({"answer":"ordinary result", "writerReceipt":{"file":"not-a-private-receipt"}});
        journal
            .append(json!({"kind":"done", "step":"write", "attempt":1, "round":0, "result":data}))
            .unwrap();
        let pick = Pick {
            provider: "codex".into(),
            model: "fixture".into(),
            effort: "low".into(),
            account: String::new(),
        };
        let schema = Value::Null;
        let call = || Call {
            id: "ordinary-replay",
            step: "write",
            round: 0,
            role: WRITER_GATEWAY_ROLE,
            pick: &pick,
            schema: &schema,
            prompt: String::new(),
            writer_workspace: None,
        };
        let before = journal.events().to_vec();
        let replay = match ask_budgeted(&mut journal, &cfg, call(), None, None, &[], |_| Ok(())) {
            Ok(value) => value,
            Err(_) => panic!("default gateway did not replay its existing result"),
        };
        assert_eq!(replay, data);
        assert_eq!(journal.events(), before.as_slice());

        let legacy = json!({"status":"done", "summary":"legacy writer result", "changes":[]});
        let mut old =
            Journal::create(&root, "legacy-writer", &json!({"workflow":"code-package"})).unwrap();
        old.append(json!({"kind":"done", "step":"write", "attempt":1, "round":0, "result":legacy}))
            .unwrap();
        let legacy_call = Call {
            id: "legacy-writer",
            ..call()
        };
        let replay =
            match ask_budgeted_writer(&mut old, &cfg, legacy_call, None, None, &[], |_| Ok(())) {
                Ok(value) => value,
                Err(_) => panic!("writer gateway did not replay a legacy result"),
            };
        assert_eq!(replay, legacy);
        checks::remove(&root);
    }

    #[test]
    fn writer_metadata_keeps_question_structure_and_screens_whole_blocks() {
        let scrubber = input_common::Scrubber::with_private_words("");
        let begin = ["-----BEGIN ", "PRIVATE", " KEY-----"].concat();
        let end = ["-----END ", "PRIVATE", " KEY-----"].concat();
        let inner = "fixture material inside the block";
        let mut questions = json!([{
            "id": "choice", "text": format!("{begin}\n{inner}\n{end}"),
            "options": ["first", "second"]
        }]);
        screen_writer_metadata(&mut questions, &scrubber, &[]);
        assert_eq!(questions[0]["id"], "choice");
        assert_eq!(questions[0]["options"], json!(["first", "second"]));
        let text = questions[0]["text"].as_str().unwrap();
        assert!(!text.contains(&begin));
        assert!(!text.contains(inner));
        assert!(!text.contains(&end));
    }

    #[test]
    fn writer_config_merges_the_environment_and_appends_only_the_writer_cache() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR"));
        let cache = home.join("flow-cache/repo/writer");
        let existing = home.join("existing");
        let mut role = json!({ "mode": "work", "config": {
            "model_context_window": 272000,
            "shell_environment_policy.set": { "EXISTING": "kept", "CARGO_BUILD_JOBS": "2" },
            "shell_environment_policy.set.OTHER": "also kept",
            "sandbox_workspace_write.writable_roots": [existing],
        }});
        let settings = WriterSettings {
            env: [
                ("CARGO_BUILD_JOBS".into(), "4".into()),
                ("APP_TEST_CHROME".into(), "other".into()),
            ]
            .into(),
            cache: Some(cache.clone()),
            ..WriterSettings::default()
        };
        let pin = json!({ "variable": "APP_TEST_CHROME", "path": "pinned-browser" });

        for _ in 0..2 {
            configure_writer_role(&mut role, Some(&settings), Some(&pin)).unwrap();
        }
        assert_eq!(
            role["config"]["shell_environment_policy.set"],
            json!({
                "EXISTING": "kept", "CARGO_BUILD_JOBS": "4", "OTHER": "also kept", "APP_TEST_CHROME": "pinned-browser",
            })
        );
        assert_eq!(
            role["config"]["sandbox_workspace_write.writable_roots"],
            json!([existing, cache])
        );
        assert_eq!(role["config"]["model_context_window"], 272000);
    }

    #[test]
    fn writer_cache_root_preserves_a_nested_sandbox_policy() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR"));
        let existing = home.join("existing");
        let cache = home.join("flow-cache/repo/writer");
        let mut role = json!({ "config": { "sandbox_workspace_write": {
            "writable_roots": [existing], "network_access": false,
        }}});
        let settings = WriterSettings {
            env: [("CARGO_BUILD_JOBS".into(), "4".into())].into(),
            ..WriterSettings::default()
        };
        configure_writer_role(&mut role, Some(&settings), None).unwrap();
        assert_eq!(
            role["config"]["sandbox_workspace_write"]["writable_roots"],
            json!([existing])
        );

        let settings = WriterSettings {
            cache: Some(cache.clone()),
            ..settings
        };
        configure_writer_role(&mut role, Some(&settings), None).unwrap();
        assert_eq!(
            role["config"]["sandbox_workspace_write"],
            json!({
                "writable_roots": [existing, cache], "network_access": false,
            })
        );
        assert!(role["config"]
            .get("sandbox_workspace_write.writable_roots")
            .is_none());
    }

    #[test]
    fn writer_cache_root_merges_nested_and_dotted_roots() {
        let home = Path::new(env!("CARGO_MANIFEST_DIR"));
        let nested = home.join("nested");
        let dotted = home.join("dotted");
        let cache = home.join("flow-cache/repo/writer");
        let mut role = json!({ "config": {
            "sandbox_workspace_write": {
                "writable_roots": [nested], "network_access": false,
            },
            "sandbox_workspace_write.writable_roots": [dotted, nested],
        }});
        let settings = WriterSettings {
            cache: Some(cache.clone()),
            ..WriterSettings::default()
        };

        for _ in 0..2 {
            configure_writer_role(&mut role, Some(&settings), None).unwrap();
        }
        assert_eq!(
            role["config"],
            json!({ "sandbox_workspace_write": {
                "writable_roots": [nested, dotted, cache], "network_access": false,
            }})
        );
    }
}
