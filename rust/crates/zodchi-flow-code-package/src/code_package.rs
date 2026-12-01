//! `code-package` v1 as a state machine. The engine alone decides every transition: gate, claim, write, apply,
//! cheap checks, verify, commit, review, close, and the stop rules. Models only propose a patch or judge a change.
//!
//! Every effect goes through the journal: a run that was cut is resumed by running the machine again from the start,
//! and each step either comes back from the journal (a recorded result or receipt), is reconciled (an interrupted
//! apply against its expected before/after blobs, an interrupted commit against the branch tip, a submitted model
//! call by polling its key), or runs. An outcome that none of them can settle stops the run with
//! `stoppedAt: "unknown outcome at <step>"` and keeps the claim.

use crate::{automatic_branch, candidate};
use engine::{
    agent,
    answer_form::{AnswerForm, Choice, Field, FieldType},
    args::{self, is_protected, Args},
    boundary::{cut, Launch},
    catalog::ProjectGate,
    checks, claims, executor, gateway,
    git::Git,
    input_common::{args_digest, args_match, Scrubber, Withholding},
    journal::{self, application_status, candidate_workspace, Journal},
    models::{self, Pick},
    package_source,
    patch::{self, Patch, Refusal},
    review_contract::check_review,
    review_source::{self, FileLine},
    verify,
};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use zodchi_core::config::Config;
use zodchi_core::job::{compose_prompt, LIMIT_PROMPT};
use zodchi_core::role::load_role;
use zodchi_core::role::Overrides;
use zodchi_core::util::{fail, iso, now_ms, parse_iso_ms, sha256_hex, GatewayError, Result};
use zodchi_flow_engine as engine;

pub use engine::boundary::{Exit, CUT_EXIT, REVIEWER_GATEWAY_ROLE, WORKFLOW, WRITER_GATEWAY_ROLE};
pub const VERSION: &str = "1";

const RULES: &str = include_str!("../flows/code-package/v1/rules.md");
const AGENT_RULES: &str = include_str!("../flows/code-package/v1/agent-rules.md");
const CHECK_RULES: &str = include_str!("../flows/code-package/v1/check-rules.md");
const WRITE: &str = include_str!("../flows/code-package/v1/write.md");
const FIX: &str = include_str!("../flows/code-package/v1/fix.md");
const EXPERT_FIX: &str = include_str!("../flows/code-package/v1/expert-fix.md");
const PRIVACY_REVISION: &str = "Step: {{step}} (code-package v1, run {{run}})\n\n{{failures}}\n\nFiles you may change, with blob IDs. The attachments contain placeholders for withheld lines. Use full replacement content for any file containing placeholders; preserve each unselected placeholder exactly once.\n{{files}}\n\n{{rules}}";
const CLOSE: &str = include_str!("../flows/code-package/v1/close.md");
const REVIEW: &str = include_str!("../flows/code-package/v1/review.md");
const PATCH_SCHEMA_V1: &str = include_str!("../flows/code-package/v1/patch.schema.json");
const PATCH_SCHEMA_V2: &str = include_str!("../flows/code-package/v2/patch.schema.json");
pub(crate) const REVIEW_SCHEMA: &str = include_str!("../flows/code-package/v1/review.schema.json");
const WAVE_INTEGRATION: &str = "wave-integration";
const WAVE_WRITER_RULE: &str =
    "The lead builds and runs end-to-end verification after wave integration.";
const WRITER_NO_PROGRESS: &str = "writer no progress";
const WRITER_LIMIT: &str = "writer continuation limit";
const CHECK_FIX_LIMIT: &str = "check fix limit";
const PRIVACY_GATE: &str = "candidate privacy choice";
const WRITER_PROGRESS_REPLIES: [&str; 2] = ["continue", "rerun"];
const MAX_STALLED_TURNS: u64 = 2;
const SCOPE_MAX_BYTES: usize = 32_768;

fn exit_of(result: Value) -> Exit {
    let code = if result["approved"] == json!(true) {
        0
    } else {
        2
    };
    Exit { result, code }
}

// Include clean tracked files as well as dirty and claimed paths. A recreated
// workspace can have a different Git baseline even when its dirty list is empty.
fn continuation_snapshot(root: &Path, allowed: &[String]) -> Result<Value> {
    let tracked = Git::new(root).run(&["ls-files", "-z"])?;
    let mut paths = allowed.to_vec();
    paths.extend(
        tracked
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(String::from),
    );
    agent::workspace_snapshot(root, &paths)
}

// A newly included path that still does not exist is not a filesystem change.
fn continuation_snapshot_changes(
    before: &Map<String, Value>,
    after: &Map<String, Value>,
) -> Vec<String> {
    let missing = Value::String("missing".into());
    let mut changed: Vec<_> = before
        .keys()
        .chain(after.keys())
        .filter(|path| {
            before.get(*path).unwrap_or(&missing) != after.get(*path).unwrap_or(&missing)
        })
        .cloned()
        .collect();
    changed.sort();
    changed.dedup();
    changed
}

fn writer_effort_label(actual: Option<&str>, selected: Option<&str>) -> String {
    match (actual, selected) {
        (Some(actual), _) => format!("actual {actual}"),
        (None, Some(selected)) => format!("{selected} (selected, not verified actual)"),
        (None, None) => "unavailable".into(),
    }
}

/// Accept only jobs belonging to prepared writer workspaces, after every job is terminal.
fn accept_writer_jobs(
    cfg: &Config,
    journal: &Journal,
    events: &[Value],
    filter: Option<(&str, u32)>,
) -> Result<()> {
    let mut jobs: Vec<(Config, String)> = Vec::new();
    for prepared in events
        .iter()
        .filter(|event| event["kind"] == "writer prepared")
    {
        let Some(step) = prepared["step"].as_str() else {
            continue;
        };
        let Some(round) = prepared["round"].as_u64() else {
            continue;
        };
        if filter.is_some_and(|(wanted, n)| wanted != step || u64::from(n) != round) {
            continue;
        }
        let Some(root) = prepared["snapshot"]["workspace"].as_str() else {
            return fail("The writer workspace location is missing; acceptance cannot be settled.");
        };
        let mut local = cfg.clone();
        local.root = Some(PathBuf::from(root));
        local.jobs_dir = Some(Path::new(root).join(".agent-tmp/gateway"));
        for start in events.iter().filter(|event| {
            event["kind"] == "writer turn started"
                && event["writerStep"] == step
                && event["round"].as_u64() == Some(round)
        }) {
            for intent in events.iter().filter(|event| {
                event["kind"] == "intent"
                    && event["step"] == start["step"]
                    && event["attempt"] == start["attempt"]
                    && event["round"].as_u64() == Some(round)
                    && event["role"] == agent::ROLE
            }) {
                let key = intent["key"]
                    .as_str()
                    .ok_or_else(|| GatewayError("Writer intent has no job key.".into()))?;
                let dir = zodchi_core::job::job_dir(&local, key)?;
                let receipt = format!("writer-acceptance-{key}.json");
                if journal.file(&receipt).try_exists()? {
                    if journal
                        .read_value(&receipt)
                        .is_some_and(|value| value["jobKey"] == key && value["accepted"] == true)
                    {
                        continue;
                    }
                    return fail(format!("Writer acceptance record for {key} is invalid."));
                }
                // A rejected submission can leave an intent but no job to accept.
                // A recorded submission without a surviving job remains unknown.
                if !dir.join("job.json").exists()
                    && !dir.join("final.json").exists()
                    && !events
                        .iter()
                        .any(|event| event["kind"] == "submitted" && event["key"] == key)
                {
                    continue;
                }
                let job = zodchi_core::job::job(&local, key)?;
                if !zodchi_core::job::is_terminal(job["status"].as_str().unwrap_or("")) {
                    return fail(format!(
                        "Writer job {key} is still active; acceptance must wait."
                    ));
                }
                if !jobs.iter().any(|(_, existing)| existing == key) {
                    jobs.push((local.clone(), key.to_string()));
                }
            }
        }
    }
    for (local, key) in jobs {
        zodchi_core::job::accept(&local, &key)?;
        // A separate durable journal receipt does not change the run's state or the sequence
        // of a control command holding its own Journal instance while closing the claim.
        journal.write_value(
            &format!("writer-acceptance-{key}.json"),
            &json!({ "jobKey": key, "accepted": true }),
        )?;
    }
    Ok(())
}

pub fn credits(
    run: &Value,
    events: &[Value],
    result: &mut Value,
    max_chars: usize,
    max_bytes: usize,
) {
    if let Some(credits) = gateway::credits_report(events, None) {
        result["credits"] = credits;
    }
    let receipts: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "writer turn receipt")
        .cloned()
        .collect();
    if !receipts.is_empty() {
        result["writerTurns"] = json!(receipts);
    }
    let warnings: Vec<_> = events
        .iter()
        .filter(|event| event["kind"] == "writer turn warning")
        .cloned()
        .collect();
    if !warnings.is_empty() {
        result["writerTurnWarnings"] = json!(warnings);
    }
    if events
        .iter()
        .any(|event| event["kind"] == "findings ledger")
    {
        result["findings"] = json!(findings_ledger(events));
    }
    if result["status"] == "waiting" {
        if let Some(waiting) = journal::last_state_event(events) {
            let id = result["runId"]
                .as_str()
                .expect("status has a run ID")
                .to_owned();
            if waiting["reason"] == CHECK_FIX_LIMIT && waiting["fixesGranted"].is_null() {
                let wait_index = events
                    .iter()
                    .position(|event| std::ptr::eq(event, waiting))
                    .unwrap_or(events.len());
                if let Some(done) = events[..wait_index].iter().rev().find(|event| {
                    event["kind"] == "done"
                        && event["step"] == waiting["step"]
                        && waiting["attempt"]
                            .as_u64()
                            .is_none_or(|attempt| event["attempt"].as_u64().unwrap_or(1) == attempt)
                }) {
                    let evidence = done["result"]["evidence"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default();
                    let failures: Vec<_> = evidence
                        .iter()
                        .enumerate()
                        .filter(|(_, e)| e["exitCode"] != 0)
                        .map(|(i, e)| {
                            format!(
                                "{} exit {}",
                                checks::name(&evidence, i),
                                if e["exitCode"].is_null() {
                                    "none".into()
                                } else {
                                    e["exitCode"].to_string()
                                }
                            )
                        })
                        .collect();
                    let used = waiting["fixesUsed"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(u64::from(u32::MAX)) as u32;
                    let instruction = match check_fix_decision(used, used, 0, false, waiting["expertUsed"] == true, None).0 {
                        CheckFixAction::WaitForFix { max: 1 } => "Reply fix 1 for an additional fix, optionally followed by direction: <one sentence>, or close the run.".to_string(),
                        CheckFixAction::WaitForFix { max } => format!("Reply fix 1 to fix {max} for additional fixes, optionally followed by direction: <one sentence>, or close the run."),
                        CheckFixAction::WaitForExpert => {
                            let proposal = Config::new(run["repo"].as_str().map(Path::new)).map_err(|error| error.0)
                                .and_then(|config| expert_pick(&config, run, None));
                            let note = match proposal {
                                Ok(pick) => format!("Proposed expert: hardWriter {} {} {}.", pick.provider, pick.model, pick.effort),
                                Err(why) => format!("No proposed hardWriter model is available: {why}. Specify model in the answer."),
                            };
                            format!("{note} Reply expert for one expert fix, optionally followed by model: <provider model effort> and direction: <one sentence>, or close the run.")
                        },
                        _ => "The expert fix also failed. Close or redefine the package.".to_string(),
                    };
                    result["question"] = json!(format!(
                        "Checks are still failing after {used} {}: {}. {instruction}",
                        if used == 1 { "fix" } else { "fixes" },
                        failures.join("; ")
                    ));
                }
            }
            if let Some(form) = answer_form(&id, run, waiting, max_chars, max_bytes) {
                result["answerForm"] = form;
            }
        }
    }
}

pub struct PinnedClaim<'a> {
    pub dir: PathBuf,
    label: &'a str,
}

impl<'a> PinnedClaim<'a> {
    /// Resolve the claim from the journal even if the checkout or brief is gone.
    pub fn for_shutdown(run: &'a Value, id: &str) -> Result<Option<Self>> {
        if run["workflow"] != WORKFLOW {
            return Ok(None);
        }
        // The stored label names an existing claim. Check filename safety without
        // imposing the length limit for new runs.
        let label = run["inputs"]["args"]["label"]
            .as_str()
            .or_else(|| run["label"].as_str())
            .filter(|label| {
                !label.is_empty()
                    && label
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            })
            .ok_or_else(|| {
                GatewayError(format!(
                    "Run {id} has no valid package label in its run.json."
                ))
            })?;
        let repo = run["repo"]
            .as_str()
            .filter(|repo| Path::new(repo).is_absolute())
            .ok_or_else(|| {
                GatewayError(format!(
                    "Run {id} has no absolute repository in its run.json."
                ))
            })?;
        let dir = claims::claims_dir(&claims::norm(repo)?);
        Ok(Some(Self { dir, label }))
    }

    pub fn close(&self, id: &str) -> Result<()> {
        let cfg = Config::new(None)?;
        let (journal, _) = Journal::open(&cfg.home, id)?;
        accept_writer_jobs(&cfg, &journal, &journal.snapshot()?, None)?;
        if self.dir.try_exists()? {
            claims::close(&self.dir, self.label, id, "closed")?;
        }
        Ok(())
    }
}

/// Waiting foreground runs have no result file. The journal has their latest review and its evidence gaps.
pub fn recorded_findings(events: &[Value]) -> Option<Vec<String>> {
    let (index, review) = events.iter().enumerate().rfind(|(_, event)| {
        event["kind"] == "done"
            && event["step"]
                .as_str()
                .is_some_and(|step| step.starts_with("review "))
            && event["result"]["findings"].is_array()
    })?;
    let findings = review["result"]["findings"].as_array()?;
    if !findings.is_empty() || review["result"]["verdict"] != "blocked" {
        return Some(
            findings
                .iter()
                .map(|finding| {
                    finding_text(
                        finding,
                        severity(finding["severity"].as_str().unwrap_or("")),
                    )
                })
                .collect(),
        );
    }
    let gaps = events[index + 1..].iter().find(|event| {
        event["kind"] == "gaps"
            && event["step"] == review["step"]
            && event["attempt"] == review["attempt"]
    });
    Some(
        gaps.into_iter()
            .flat_map(|event| event["gaps"].as_array().into_iter().flatten())
            .filter(|gap| gap["state"] == "finding")
            .map(|gap| {
                gap_finding_text(
                    gap["id"].as_str().unwrap_or(""),
                    gap["what"].as_str().unwrap_or(""),
                    gap["why"].as_str().unwrap_or(""),
                )
            })
            .collect(),
    )
}

// Each ledger event is a complete snapshot. This makes replay independent of review files, which
// are attachments rather than journal receipts, and lets a cut between reviews resume exactly.
fn findings_ledger(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .rev()
        .find(|event| event["kind"] == "findings ledger")
        .and_then(|event| event["findings"].as_array())
        .cloned()
        .unwrap_or_default()
}

// Include nearby locations because the first affected line can sit just outside the fix.
const FINDING_HUNK_DISTANCE: u64 = 3;

// A zero-context Git diff reports new-side ranges; a deletion-only hunk is at its start.
fn changed_line_in_diff(diff: &str, line: u64) -> bool {
    diff.lines()
        .filter_map(|text| {
            let hunk = text.strip_prefix("@@ ")?;
            let new_range = hunk.split_ascii_whitespace().nth(1)?.strip_prefix('+')?;
            let (start, count) = match new_range.split_once(',') {
                Some((start, count)) => (start.parse::<u64>().ok()?, count.parse::<u64>().ok()?),
                None => (new_range.parse::<u64>().ok()?, 1),
            };
            Some((start, count))
        })
        .any(|(start, count)| {
            let end = start.saturating_add(count.saturating_sub(1));
            line >= start.saturating_sub(FINDING_HUNK_DISTANCE)
                && line <= end.saturating_add(FINDING_HUNK_DISTANCE)
        })
}

fn finding_location(location: &str) -> Option<(&str, Option<u64>)> {
    let location = location.trim();
    let (path, line) = match location.split_once(':') {
        Some((path, suffix)) => {
            let digits = suffix
                .split(|ch: char| !ch.is_ascii_digit())
                .next()
                .unwrap_or("");
            (path, digits.parse::<u64>().ok().filter(|line| *line > 0))
        }
        None => (location, None),
    };
    (!path.is_empty()).then_some((path, line))
}

// `changed` identifies a location in the latest fix, not the cumulative package diff. A finding
// once deferred stays deferred: repeating it in a later review must not turn it into a blocker.
fn advance_findings_ledger(
    previous: &[Value],
    round: u32,
    findings: &[Value],
    changed: impl Fn(&str) -> bool,
) -> Vec<Value> {
    let mut ledger = previous.to_vec();
    for entry in &mut ledger {
        let id = entry["id"].as_str().unwrap_or("");
        let current = findings
            .iter()
            .find(|finding| finding["id"].as_str() == Some(id));
        let state = if current.is_some() { "open" } else { "closed" };
        if let Some(finding) = current {
            entry["finding"] = finding.clone();
            entry["severity"] = finding["severity"].clone();
        }
        if let Some(history) = entry["history"].as_array_mut() {
            history.push(json!({ "round": round, "state": state }));
        }
    }
    for finding in findings {
        let id = finding["id"].as_str().unwrap_or("");
        if ledger.iter().any(|entry| entry["id"].as_str() == Some(id)) {
            continue;
        }
        let blocker = finding["blocker"]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.trim().is_empty());
        let deferred =
            round > 1 && !blocker && !changed(finding["location"].as_str().unwrap_or(""));
        ledger.push(json!({
            "id": id, "firstRound": round, "severity": finding["severity"],
            "finding": finding, "deferred": deferred,
            "history": [{ "round": round, "state": "new" }],
        }));
    }
    ledger
}

const REVIEW_GAPS: &str = "review gaps";
const NOT_CONVERGING: &str = "not-converging";
const REVIEW_ROUND_LIMIT: &str = "review round limit";
const EXPERT_ROLE: &str = "hardWriter";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFixAction {
    RunWriter,
    Stop,
    WaitForFix { max: u32 },
    WaitForExpert,
    WaitForClose,
}

#[derive(Debug, PartialEq, Eq)]
pub enum CheckFixReply {
    Grant {
        turns: u32,
        direction: Option<String>,
    },
    Expert {
        model: Option<String>,
        direction: Option<String>,
    },
}

fn check_fix_choices(action: CheckFixAction) -> Vec<Choice> {
    let (name, argument) = match action {
        CheckFixAction::WaitForFix { max } => ("fix", Some((1, max))),
        CheckFixAction::WaitForExpert => ("expert", None),
        _ => return vec![],
    };
    let field = |name: &str, description: &str| Field {
        name: name.into(),
        description: description.into(),
        kind: FieldType::Text,
        required: false,
        repeated: false,
    };
    let mut fields = Vec::new();
    if name == "expert" {
        fields.push(field("model", "provider model effort"));
    }
    fields.push(field("direction", "one sentence"));
    vec![Choice {
        name: name.into(),
        description: format!("Choose {name}"),
        argument,
        fields,
    }]
}

pub fn check_fix_decision(
    used: u32,
    configured: u32,
    granted: u32,
    wave: bool,
    expert_used: bool,
    reply: Option<&str>,
) -> (
    CheckFixAction,
    Option<std::result::Result<CheckFixReply, String>>,
) {
    use CheckFixAction::*;
    let action = if !expert_used && used < 3.min(configured.saturating_add(granted)) {
        RunWriter
    } else if wave {
        Stop
    } else if expert_used {
        WaitForClose
    } else if used < 3 {
        WaitForFix { max: 3 - used }
    } else {
        WaitForExpert
    };
    let parsed = reply.map(|raw| {
        match action {
            Stop => return Err("Wave packages stop without an owner fix question.".into()),
            RunWriter => return Err("The writer still has authorized fixes.".into()),
            WaitForClose => {
                return Err("The expert fix was used; close or redefine the package.".into())
            }
            WaitForFix { .. }
                if raw
                    .split_whitespace()
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case("expert")) =>
            {
                return Err(
                    "The expert fix is available only after three writer fixes have failed.".into(),
                )
            }
            WaitForExpert
                if raw
                    .split_whitespace()
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case("fix")) =>
            {
                return Err("The three writer fixes for this check episode have been used.".into())
            }
            _ => {}
        }
        let form = AnswerForm {
            choices: check_fix_choices(action),
            command: vec![],
            flags: vec![],
            close_command: None,
        };
        let text = if raw.trim().eq_ignore_ascii_case("expert") {
            raw.trim()
        } else {
            raw
        };
        let answer = form
            .parse(text.as_bytes(), usize::MAX, usize::MAX)
            .map_err(|e| match action {
                WaitForFix { max } => format!("Use fix <1..{max}>: {}", e.0),
                _ => format!("Use expert: {}", e.0),
            })?;
        let get = |name: &str| {
            answer
                .fields
                .get(name)
                .and_then(|v| v.first())
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        Ok(if answer.choice == "fix" {
            CheckFixReply::Grant {
                turns: answer.argument.expect("fix argument"),
                direction: get("direction"),
            }
        } else {
            CheckFixReply::Expert {
                model: get("model"),
                direction: get("direction"),
            }
        })
    });
    (action, parsed)
}

fn round_limit_options(expert_used: bool, isolated: bool) -> Vec<&'static str> {
    let mut options = Vec::new();
    if !expert_used {
        options.push("expert");
    }
    if isolated {
        options.push("accept");
    }
    options
}

#[derive(Debug, PartialEq)]
pub enum ReviewAction<'a> {
    Wait {
        expert_used: bool,
    },
    Expert {
        role: &'static str,
        answer: &'a Value,
    },
    Accept,
    Approve,
    Stop(&'static str),
    CloseFindings,
}

/// `assessed` includes the findings ledger and any resolved gap decisions. An
/// open gap waits in the review step, before this decision can be reached.
pub fn review_round_action<'a>(
    round: u32,
    limit: u32,
    word: &str,
    assessed: &'static str,
    events: &'a [Value],
) -> (&'static str, ReviewAction<'a>) {
    let expert_used = round > limit;
    let verdict = match (expert_used, assessed, word) {
        (true, "approved", "changes_requested") => "changes_requested",
        (true, "approved", "blocked") => "blocked",
        _ => assessed,
    };
    let action = if round >= limit
        && (verdict == "changes_requested" || (expert_used && word == "blocked"))
    {
        // Admission happened at reply time. Replay the pinned model and direction,
        // without consulting the current model table or revalidating an old receipt.
        match events.iter().rfind(|event| {
            event["kind"] == "rerun"
                && event["answerType"] == REVIEW_ROUND_LIMIT
                && event["round"] == round
        }) {
            Some(answer) if answer["ownerAnswer"] == "accept" => ReviewAction::Accept,
            Some(answer) => ReviewAction::Expert {
                role: EXPERT_ROLE,
                answer,
            },
            None => ReviewAction::Wait { expert_used },
        }
    } else {
        match verdict {
            "approved" => ReviewAction::Approve,
            "blocked" if word == "blocked" => ReviewAction::Stop("review verdict blocked"),
            "blocked" => ReviewAction::Stop("review verdict changes_requested without findings"),
            _ => ReviewAction::CloseFindings,
        }
    };
    (verdict, action)
}

// Resolve the expert against the reviewer already pinned for this run. This is
// the same candidate gate used at launch, including provider preflight.
fn expert_pick(
    cfg: &Config,
    run: &Value,
    requested: Option<&str>,
) -> std::result::Result<Pick, String> {
    let args = args::parse(&run["inputs"]["args"])?;
    let mut table = models::table(cfg, Path::new(&args.repo), &args.models)?;
    let reviewer = &run["pair"][models::REVIEWER_ROLE];
    table.insert(
        models::REVIEWER_ROLE.into(),
        json!({ "candidates": [reviewer] }),
    );
    if let Some(requested) = requested {
        let parts: Vec<_> = requested.split_whitespace().collect();
        if parts.len() != 3 {
            return Err("model needs <provider> <model> <effort>".into());
        }
        if reviewer["provider"] == parts[0] && reviewer["model"] == parts[1] {
            return Err("the expert model is the same model as the reviewer".into());
        }
        table.insert(
            EXPERT_ROLE.into(),
            json!({ "candidates": [{
            "provider": parts[0], "model": parts[1], "effort": parts[2]
        }] }),
        );
    }
    let codex = if executor::flow_server(cfg).is_some() {
        Ok(())
    } else {
        models::local_codex_usable(cfg)
    };
    models::resolve(&table, &codex, EXPERT_ROLE, args.agent, &[]).map(|(writer, _, _)| writer)
}

fn open_important(ledger: &[Value]) -> Vec<Value> {
    ledger
        .iter()
        .filter(|entry| {
            entry["deferred"] != true
                && severity(entry["severity"].as_str().unwrap_or("")) == "important"
                && entry["history"]
                    .as_array()
                    .and_then(|history| history.last())
                    .is_some_and(|item| item["state"] != "closed")
        })
        .cloned()
        .collect()
}

fn not_converging(events: &[Value], round: u32) -> bool {
    if round < 3 {
        return false;
    }
    let counts: Option<Vec<usize>> = (round - 2..=round)
        .map(|n| {
            events
                .iter()
                .rev()
                .find(|event| {
                    event["kind"] == "findings ledger"
                        && event["round"] == n
                        && event["assessed"] != false
                })
                .and_then(|event| event["findings"].as_array())
                .map(|ledger| open_important(ledger).len())
        })
        .collect();
    counts.is_some_and(|counts| counts[2] > 0 && counts[1] >= counts[0] && counts[2] >= counts[1])
}

fn continued_before_round(events: &[Value], round: u32) -> bool {
    events
        .iter()
        .rev()
        .find_map(|event| {
            if event["kind"] != "rerun" {
                return None;
            }
            let decision_round = event["step"]
                .as_str()?
                .strip_prefix("not-converging ")?
                .parse::<u32>()
                .ok()?;
            (decision_round < round).then_some(event["ownerAnswer"] == "continue")
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GapOption {
    Accept,
    Attach,
    ReviewAgain,
}

impl GapOption {
    const ALL: [Self; 3] = [Self::Accept, Self::Attach, Self::ReviewAgain];

    fn label(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Attach => "attach context or verification",
            Self::ReviewAgain => "review again",
        }
    }

    fn parse(label: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|option| option.label() == label)
    }
}

fn gap_ids(gaps: &[Value]) -> impl Iterator<Item = &str> {
    gaps.iter()
        .map(|gap| gap["id"].as_str().expect("waiting review gap has an id"))
}

fn gap_template(gaps: &[Value]) -> String {
    gap_ids(gaps)
        .map(|id| {
            format!(
                "{id}: {}\n<one or more lines of explanation>",
                GapOption::Accept.label()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn scope_template(paths: &Value) -> String {
    serde_json::to_string_pretty(paths).expect("JSON paths can be formatted")
}

fn is_apply_refusal(waiting: &Value) -> bool {
    waiting["step"]
        .as_str()
        .is_some_and(|step| step.starts_with("apply "))
        && matches!(
            waiting["reason"].as_str(),
            Some("claim conflict" | "patch refused" | "stale patch" | "patch outside the claim")
        )
}

fn resume_command(id: &str) -> String {
    format!("zodchi flow {WORKFLOW} --resume {id} --detach")
}

fn check_fix_snapshot(
    run: &Value,
    waiting: &Value,
    reply: Option<&str>,
) -> (
    CheckFixAction,
    Option<std::result::Result<CheckFixReply, String>>,
) {
    let used = waiting["fixesUsed"]
        .as_u64()
        .unwrap_or(0)
        .min(u64::from(u32::MAX)) as u32;
    let args = args::parse(&run["inputs"]["args"]).ok();
    let configured = args.as_ref().map_or(used, |args| args.fixes);
    let granted = waiting["fixesGranted"]
        .as_u64()
        .map(|v| v.min(u64::from(u32::MAX)) as u32)
        .unwrap_or_else(|| used.saturating_sub(configured));
    let wave = args.as_ref().is_some_and(|args| args.wave);
    check_fix_decision(
        used,
        configured,
        granted,
        wave,
        waiting["expertUsed"] == true,
        reply,
    )
}

pub fn choice_form(id: &str, run: &Value, waiting: &Value) -> Option<AnswerForm> {
    if waiting["reason"] == CHECK_FIX_LIMIT {
        let action = check_fix_snapshot(run, waiting, None).0;
        return Some(AnswerForm {
            choices: check_fix_choices(action),
            command: vec![
                "zodchi".into(),
                "flow".into(),
                "reply".into(),
                id.into(),
                "--file".into(),
                "<answer.txt>".into(),
            ],
            flags: vec![],
            close_command: Some(vec![
                "zodchi".into(),
                "flow".into(),
                "close".into(),
                id.into(),
                "--reason".into(),
                "<text>".into(),
            ]),
        });
    }
    if waiting["reason"] == PRIVACY_GATE {
        return Some(AnswerForm {
            choices: ["allow", "revise"]
                .into_iter()
                .map(|name| Choice {
                    name: name.into(),
                    description: if name == "allow" {
                        "Allow the named exact lines for this candidate and run".into()
                    } else {
                        "Ask the writer to revise the named locations".into()
                    },
                    argument: None,
                    fields: vec![Field {
                        name: "line".into(),
                        description: if name == "allow" {
                            "file:line:digest"
                        } else {
                            "file:line"
                        }
                        .into(),
                        kind: FieldType::Text,
                        required: true,
                        repeated: true,
                    }],
                })
                .collect(),
            command: vec![
                "zodchi".into(),
                "flow".into(),
                "reply".into(),
                id.into(),
                "--file".into(),
                "<answer.txt>".into(),
            ],
            flags: vec![],
            close_command: Some(vec![
                "zodchi".into(),
                "flow".into(),
                "close".into(),
                id.into(),
                "--reason".into(),
                "<text>".into(),
            ]),
        });
    }
    let options: Vec<&str> = if waiting["reason"] == WRITER_LIMIT {
        vec!["continue"]
    } else {
        word_reply_options(run, waiting)?
    };
    let direction = matches!(
        waiting["reason"].as_str(),
        Some(WRITER_LIMIT | WRITER_NO_PROGRESS)
    );
    Some(AnswerForm {
        choices: options
            .into_iter()
            .map(|name| Choice {
                name: name.into(),
                description: format!("Choose {name}"),
                argument: if waiting["reason"] == WRITER_LIMIT {
                    Some((1, 32))
                } else {
                    None
                },
                fields: if waiting["reason"] == REVIEW_ROUND_LIMIT && name == "expert" {
                    vec![
                        Field {
                            name: "model".into(),
                            description: "provider model effort".into(),
                            kind: FieldType::Text,
                            required: false,
                            repeated: false,
                        },
                        Field {
                            name: "direction".into(),
                            description: "one sentence".into(),
                            kind: FieldType::Text,
                            required: false,
                            repeated: false,
                        },
                    ]
                } else if direction {
                    vec![Field {
                        name: "direction".into(),
                        description: "one sentence".into(),
                        kind: FieldType::Text,
                        required: false,
                        repeated: false,
                    }]
                } else {
                    vec![]
                },
            })
            .collect(),
        command: vec![
            "zodchi".into(),
            "flow".into(),
            "reply".into(),
            id.into(),
            "--file".into(),
            "<answer.txt>".into(),
        ],
        flags: vec!["--allow-files <file.json> (optional scope approval)".into()],
        close_command: Some(vec![
            "zodchi".into(),
            "flow".into(),
            "close".into(),
            id.into(),
            "--reason".into(),
            "<text>".into(),
        ]),
    })
}

fn answer_form(
    id: &str,
    run: &Value,
    waiting: &Value,
    max_chars: usize,
    max_bytes: usize,
) -> Option<Value> {
    if is_apply_refusal(waiting) {
        return Some(json!({
            "kind": "resolve-and-resume", "command": resume_command(id),
            "instruction": waiting["next"].as_str().unwrap_or("Resolve the patch refusal before resuming, or close the run."),
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"],
        }));
    }
    let text_command = format!("zodchi flow reply {id} --file <answer.txt>");
    if waiting["reason"] == REVIEW_GAPS {
        let gaps = waiting["gaps"].as_array()?;
        return Some(json!({
            "kind": "review-gaps", "command": text_command,
            "gapIds": gap_ids(gaps).collect::<Vec<_>>(), "options": GapOption::ALL.map(GapOption::label),
            "template": format!("For every gap, write <gap id>: <option>, followed by optional explanation lines. Options: {}.\n{}\nAnswer file: at most {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings.", GapOption::ALL.map(GapOption::label).join(", "), gap_template(gaps)),
            "flags": ["--allow-files <file.json> (optional scope approval)"],
            "maxChars": max_chars, "maxBytes": max_bytes,
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"],
        }));
    }
    if waiting["scope"].is_array() {
        let mut form = json!({
            "kind": "allow-files", "command": format!("zodchi flow reply {id} --allow-files <file.json>"),
            "options": ["--allow-files", "--file"], "paths": waiting["scope"],
            "template": scope_template(&waiting["scope"]), "textCommand": text_command,
            "instruction": format!("The --allow-files argument names a JSON file containing exactly the listed distinct relative paths (at most {SCOPE_MAX_BYTES} bytes). An answer supplied with --file does not approve those paths. The answer file is limited to {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings."),
            "maxChars": max_chars, "maxBytes": max_bytes,
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"],
        });
        if waiting["reason"] == "protected change" {
            form["textTemplate"] = json!("drop");
            form["instruction"] = json!(format!("Choose either --allow-files with a JSON file containing exactly the listed distinct relative paths (at most {SCOPE_MAX_BYTES} bytes), or --file with the single word drop to discard the protected changes. The answer file is limited to {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings."));
        }
        return Some(form);
    }
    if let Some(form) = choice_form(id, run, waiting) {
        let options: Vec<_> = form
            .choices
            .iter()
            .map(|choice| choice.name.clone())
            .collect();
        let mut rendered = form.render(max_chars, max_bytes);
        rendered["options"] = json!(options);
        if waiting["reason"] == CHECK_FIX_LIMIT && waiting["expertUsed"] == true {
            rendered["template"] =
                json!("The expert fix also failed. Close or redefine the package.");
            if let Some(object) = rendered.as_object_mut() {
                object.remove("command");
                object.remove("commandArgs");
            }
        }
        return Some(rendered);
    }
    if waiting["reason"] == "budget" {
        return Some(
            json!({ "kind": "budget", "command": format!("zodchi flow budget {id} --add-calls <n> or --add-minutes <n>"),
            "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"] }),
        );
    }
    waiting["question"].as_str()?;
    Some(json!({ "kind": "text", "command": text_command,
        "template": format!("Write the owner's answer in the file. At most {max_chars} Unicode characters and {max_bytes} bytes, including whitespace and line endings."),
        "flags": ["--allow-files <file.json> (optional scope approval)"],
        "maxChars": max_chars, "maxBytes": max_bytes,
        "closeCommand": ["zodchi", "flow", "close", id, "--reason", "<text>"] }))
}

fn word_reply_options(run: &Value, waiting: &Value) -> Option<Vec<&'static str>> {
    let isolated = run["inputs"]["args"]["isolated"] == true;
    match waiting["reason"].as_str()? {
        NOT_CONVERGING if isolated => Some(vec!["accept", "continue", "close"]),
        NOT_CONVERGING => Some(vec!["continue", "close"]),
        REVIEW_ROUND_LIMIT => Some(round_limit_options(waiting["expertUsed"] == true, isolated)),
        WRITER_NO_PROGRESS => Some(WRITER_PROGRESS_REPLIES.to_vec()),
        _ => None,
    }
}

fn reply_word(text: &str) -> String {
    text.trim().to_ascii_lowercase()
}

fn invalid_gap_reply(gaps: &[Value], error: GatewayError) -> GatewayError {
    let options = GapOption::ALL.map(GapOption::label).join(", ");
    let choices = gap_ids(gaps)
        .map(|id| format!("{id}: {options}"))
        .collect::<Vec<_>>()
        .join("\n");
    // The CLI recognizes the `Reply needs` prefix as a wrong call in agent mode.
    GatewayError(format!(
        "Reply needs a decision for every open review gap. {}\n\nOpen gaps and accepted options:\n{choices}\n\nAnswer file template:\n{}",
        error.0, gap_template(gaps),
    ))
}

struct GapDecision {
    id: String,
    option: GapOption,
    material: String,
}

impl GapDecision {
    fn to_json(&self) -> Value {
        json!({ "id": self.id, "option": self.option.label(), "material": self.material })
    }

    fn from_json(decision: &Value) -> Option<Self> {
        Some(Self {
            id: decision["id"].as_str()?.to_string(),
            option: GapOption::parse(decision["option"].as_str()?)?,
            material: decision["material"].as_str()?.to_string(),
        })
    }
}

fn gap_decisions(text: &str, gaps: &[Value]) -> Result<Vec<GapDecision>> {
    let mut decisions: Vec<GapDecision> = Vec::new();
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let number = index + 1;
        let header = line.split_once(':').filter(|(id, _)| is_gap_id(id.trim()));
        if let Some((id, option)) = header {
            let id = id.trim();
            if !gap_ids(gaps).any(|open| open == id) {
                return fail(format!("Line {number}: Unknown review gap {id}."));
            }
            if decisions.iter().any(|decision| decision.id == id) {
                return fail(format!("Line {number}: Repeated review gap {id}."));
            }
            let option = GapOption::parse(option.trim()).ok_or_else(|| {
                GatewayError(format!(
                    "Line {number}: Unrecognized option for review gap {id}."
                ))
            })?;
            decisions.push(GapDecision {
                id: id.to_string(),
                option,
                material: String::new(),
            });
        } else if let Some(decision) = decisions.last_mut() {
            decision.material.push_str(line);
            decision.material.push('\n');
        } else if !line.trim().is_empty() {
            return fail(format!(
                "Line {number}: Start the reply with a line of the form <gap id>: <option>."
            ));
        }
    }
    for id in gap_ids(gaps) {
        if !decisions.iter().any(|decision| decision.id == id) {
            return fail(format!("Missing decision for review gap {id}."));
        }
    }
    Ok(decisions)
}

fn is_gap_id(id: &str) -> bool {
    id.strip_prefix('g')
        .and_then(|rest| rest.split_once('-'))
        .is_some_and(|(review, index)| {
            [review, index]
                .into_iter()
                .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        })
}

pub fn queue_remark(journal: &Journal, name: &str, text: &str, result: &mut Value) -> Result<bool> {
    let live = journal.active();
    let events = journal.snapshot()?;
    let last = journal::last_state_event(&events).unwrap_or(&Value::Null);
    let awaiting_model = last["kind"] == "submitted"
        || (last["kind"] == "intent" && last["effect"] == "gateway job");
    result["step"] = json!("next model step");
    if live || awaiting_model {
        result["afterStep"] = last["step"].clone();
        journal.write_value(
            &format!("{}/{name}.json", journal::PENDING_REMARKS),
            &json!({
                "text": text, "afterStep": last["step"],
            }),
        )?;
        return Ok(true);
    }
    Ok(false)
}

pub struct ReplyInput<'a> {
    pub id: &'a str,
    pub config: &'a Config,
    pub run: &'a Value,
    pub file: Option<&'a str>,
    pub allow_files: Option<&'a str>,
    pub answered: Option<&'a str>,
    pub no_new_decisions: bool,
}

/// Shared owner-input operations supplied by the facade.
pub struct ReplyHooks {
    pub check_reply_open: fn(&Journal, &str) -> Result<()>,
    pub no_scope_wait: fn(&str) -> GatewayError,
    pub read_input: fn(&str, bool) -> Result<String>,
    pub private_places: fn(&Config, &Value) -> [(String, &'static str); 2],
    pub record_answer: fn(&mut Journal, &str, Value, Option<Value>) -> Result<Exit>,
    pub max_chars: usize,
    pub max_bytes: usize,
}

pub fn handle_reply(
    journal: &mut Journal,
    reply: ReplyInput<'_>,
    input: &ReplyHooks,
    record_standard_reply: impl FnOnce(&mut Journal, &str, Option<Value>) -> Result<Exit>,
) -> Result<Exit> {
    let ReplyInput {
        id, config, run, ..
    } = reply;
    let events = journal.snapshot()?;
    let wait = journal::last_state_event(&events).filter(|event| event["kind"] == "waiting");
    let gap_wait = wait.filter(|event| event["reason"] == REVIEW_GAPS);
    let word_options = wait.and_then(|event| word_reply_options(run, event));
    let protected_wait = wait.filter(|event| event["reason"] == "protected change");
    (input.check_reply_open)(journal, id)?;
    if let Some(waiting) = wait.filter(|event| is_apply_refusal(event)) {
        let reason = waiting["reason"]
            .as_str()
            .expect("apply refusal has a reason");
        if let Some(next) = waiting["next"].as_str() {
            return fail(format!("Reply needs an owner question. {next}"));
        }
        return fail(format!(
            "Reply needs an owner question. Resolve the {reason}, then run {} or close the run.",
            resume_command(id)
        ));
    }
    if let Some(waiting) = wait.filter(|event| event["reason"] == PRIVACY_GATE) {
        if reply.allow_files.is_some() || reply.answered.is_some() || reply.no_new_decisions {
            return fail("Privacy choices use only --file; path approval is a separate decision.");
        }
        let file = reply
            .file
            .ok_or_else(|| GatewayError("Reply needs --file <answer.txt>.".into()))?;
        let raw = (input.read_input)(file, false)?;
        let form = choice_form(id, run, waiting).expect("privacy choice form");
        let parsed = form
            .parse(raw.as_bytes(), input.max_chars, input.max_bytes)
            .map_err(|error| {
                GatewayError(format!("Reply needs a valid privacy choice. {}", error.0))
            })?;
        let offered = waiting["lines"]
            .as_array()
            .ok_or_else(|| GatewayError("The privacy question has no line receipts.".into()))?;
        let mut selected = Vec::new();
        let mut seen = HashSet::new();
        for value in &parsed.fields["line"] {
            let value = value
                .as_str()
                .ok_or_else(|| GatewayError("Invalid line entry.".into()))?;
            let entry = offered
                .iter()
                .find(|entry| {
                    let location = format!(
                        "{}:{}",
                        entry["file"].as_str().unwrap_or(""),
                        entry["line"].as_u64().unwrap_or(0)
                    );
                    let expected = if parsed.choice == "allow" {
                        format!("{location}:{}", entry["digest"].as_str().unwrap_or(""))
                    } else {
                        location
                    };
                    value == expected
                })
                .ok_or_else(|| GatewayError("Reply names an unknown line or digest.".into()))?;
            if !seen.insert(value.to_string()) {
                return fail("Reply repeats a line.");
            }
            selected.push(entry.clone());
        }
        let event = json!({
            "kind": "rerun", "step": waiting["step"], "ownerAnswer": parsed.choice,
            "answerType": PRIVACY_GATE, "questionSeq": waiting["seq"],
            "candidate": waiting["candidate"], "tree": waiting["tree"],
            "round": waiting["round"], "lines": selected,
        });
        journal.load()?;
        let mut result = (input.record_answer)(journal, id, event, None)?;
        result.result["answeredQuestions"] = json!([1]);
        return Ok(result);
    }
    if wait.is_some_and(|event| event["reason"] == CHECK_FIX_LIMIT && event["expertUsed"] == true)
        && reply.file.is_none()
    {
        return fail(
            "Reply needs an answer. The expert fix was used; close or redefine the package.",
        );
    }
    let scope = reply
        .allow_files
        .map(|scope| -> Result<_> {
            let wait = wait.ok_or_else(|| (input.no_scope_wait)(id))?;
            Ok((wait, scope_paths(run, wait, scope)?))
        })
        .transpose()?;
    let approval =
        |journal: &Journal| scope.map(|(wait, files)| scope_approval(journal, wait, files));
    let Some(file) = reply.file else {
        journal.load()?;
        let mut approval = approval(journal).expect("reply has an answer or a scope file");
        let awaiting_reply = !wait.is_some_and(|event| event["scope"].is_array());
        approval["kind"] = json!("scope allowed");
        approval["awaitingReply"] = json!(awaiting_reply);
        let mut result = json!({
            "runId": id, "status": if awaiting_reply { "waiting" } else { "ready" },
            "step": approval["step"], "allowFiles": approval["files"],
        });
        if let Some(waiting) = gap_wait {
            let gaps = waiting["gaps"].as_array().expect("waiting review gaps");
            result["remainingGaps"] = json!(gap_ids(gaps).collect::<Vec<_>>());
        } else if !awaiting_reply {
            result["answeredQuestions"] = json!([1]);
        } else if word_options.is_some()
            || wait.is_some_and(|event| event["questionCount"].as_u64() == Some(1))
        {
            result["remainingQuestions"] = json!([1]);
        } else if let Some(question) = wait.and_then(|event| event["question"].as_str()) {
            result["remainingQuestion"] = json!(question);
        }
        journal.append(approval)?;
        return Ok(Exit { result, code: 0 });
    };
    if let Some(waiting) = protected_wait {
        if reply.answered.is_some() || reply.no_new_decisions || reply.allow_files.is_some() {
            return fail("Reply needs either drop in the answer file or --allow-files with the proposed paths.");
        }
        let answer = (input.read_input)(file, false)?.trim().to_ascii_lowercase();
        if answer != "drop" {
            return fail("Reply needs drop in the answer file. You can also approve the proposed paths with --allow-files or close the run.");
        }
        journal.load()?;
        journal.append(json!({
            "kind": "protected dropped", "step": waiting["step"], "round": waiting["round"],
            "paths": waiting["scope"],
        }))?;
        return Ok(Exit {
            result: json!({"runId": id, "status": "ready", "step": waiting["step"], "answeredQuestions": [1]}),
            code: 0,
        });
    }
    if let Some(waiting) = wait.filter(|event| event["reason"] == CHECK_FIX_LIMIT) {
        if reply.answered.is_some() || reply.no_new_decisions {
            return fail("Reply needs a check-fix answer.");
        }
        let raw = (input.read_input)(file, false)?;
        if raw.len() > input.max_bytes
            || raw.chars().count() > input.max_chars
            || raw.contains('\0')
        {
            return fail("Reply needs an answer within the input limits and without NUL.");
        }
        let parsed = check_fix_snapshot(run, waiting, Some(&raw))
            .1
            .expect("supplied reply")
            .map_err(|why| GatewayError(format!("Reply needs {why}")))?;
        let mut event = json!({ "step": waiting["step"], "round": waiting["round"],
            "privacyCycle": waiting["privacyCycle"], "fixesUsed": waiting["fixesUsed"], "questionSeq": waiting["seq"] });
        let (direction, field) = match parsed {
            CheckFixReply::Grant { turns, direction } => {
                event["kind"] = json!("writer grant");
                event["grantType"] = json!("check fixes");
                event["ownerAnswer"] = json!("fix");
                event["turns"] = json!(turns);
                (direction, "fixDirection")
            }
            CheckFixReply::Expert { model, direction } => {
                let pick = if model.is_none() && waiting["expertModel"].is_object() {
                    Ok(Pick::from_json(&waiting["expertModel"]))
                } else {
                    expert_pick(config, run, model.as_deref())
                }
                .map_err(|why| {
                    GatewayError(format!("Reply needs an available expert model: {why}"))
                })?;
                event["kind"] = json!("rerun");
                event["answerType"] = json!(CHECK_FIX_LIMIT);
                event["ownerAnswer"] = json!("expert");
                event["expertModel"] = pick.to_json();
                (direction, "expertDirection")
            }
        };
        if let Some(direction) = direction {
            let scrubber = Scrubber::new(config)?;
            event[field] = json!(scrubber.text(&direction, &(input.private_places)(config, run)));
        }
        journal.load()?;
        let approval = approval(journal);
        let mut exit = (input.record_answer)(journal, id, event, approval)?;
        exit.result["answeredQuestions"] = json!([1]);
        return Ok(exit);
    }
    if let Some(waiting) = wait.filter(|waiting| choice_form(id, run, waiting).is_some()) {
        if reply.answered.is_some() || reply.no_new_decisions {
            return fail("--answered and --no-new-decisions apply only to design-brief.");
        }
        let raw = (input.read_input)(file, false)?;
        let form = choice_form(id, run, waiting).expect("choice form");
        // Old word-only replies accepted surrounding whitespace. Keep that form
        // while validating the complete file limits before trimming it.
        let legacy_word = form.choices.iter().any(|choice| {
            choice.argument.is_none() && choice.name.eq_ignore_ascii_case(raw.trim())
        });
        if raw.len() > input.max_bytes
            || raw.chars().count() > input.max_chars
            || raw.contains('\0')
        {
            return fail("Reply needs an answer within the input limits and without NUL.");
        }
        let parsed = form
            .parse(
                if legacy_word { raw.trim() } else { &raw }.as_bytes(),
                input.max_chars,
                input.max_bytes,
            )
            .map_err(|error| {
                if waiting["reason"] == REVIEW_ROUND_LIMIT {
                    let rendered = form.render(input.max_chars, input.max_bytes);
                    GatewayError(format!(
                        "Reply needs a valid answer. {}\n\n{}",
                        error.0,
                        rendered["template"].as_str().unwrap_or("")
                    ))
                } else {
                    GatewayError(format!("Reply needs a valid answer. {}", error.0))
                }
            })?;
        let mut event = json!({ "kind": if waiting["reason"] == WRITER_LIMIT { "writer grant" } else { "rerun" }, "step": waiting["step"], "writerStep": waiting["writerStep"], "ownerAnswer": parsed.choice, "turns": parsed.argument });
        if waiting["reason"] == REVIEW_ROUND_LIMIT {
            event["answerType"] = json!(REVIEW_ROUND_LIMIT);
            event["round"] = waiting["round"].clone();
            if parsed.choice == "expert" {
                let requested = parsed
                    .fields
                    .get("model")
                    .and_then(|v| v.first())
                    .and_then(Value::as_str);
                let pick = if requested.is_none() && waiting["expertModel"].is_object() {
                    Ok(Pick::from_json(&waiting["expertModel"]))
                } else {
                    expert_pick(config, run, requested)
                }
                .map_err(|why| {
                    GatewayError(format!(
                        "Reply needs an available expert model: {why}\n\n{}",
                        form.render(input.max_chars, input.max_bytes)["template"]
                            .as_str()
                            .unwrap_or("")
                    ))
                })?;
                event["expertModel"] = pick.to_json();
            }
        }
        if let Some(direction) = parsed
            .fields
            .get("direction")
            .and_then(|values| values.first())
            .and_then(Value::as_str)
        {
            let scrubber = Scrubber::new(config)?;
            let field = if waiting["reason"] == REVIEW_ROUND_LIMIT {
                "expertDirection"
            } else {
                "writerDirection"
            };
            event[field] = json!(scrubber.text(direction, &(input.private_places)(config, run)));
        }
        if waiting["reason"] == NOT_CONVERGING {
            event["attempt"] = waiting["attempt"].clone();
        }
        journal.load()?;
        let approval = approval(journal);
        let mut exit = (input.record_answer)(journal, id, event, approval)?;
        exit.result["answeredQuestions"] = json!([1]);
        return Ok(exit);
    }
    if let Some(waiting) = gap_wait {
        // Validate the entire gap reply before appending or repairing the journal.
        if reply.answered.is_some() || reply.no_new_decisions {
            return fail("--answered and --no-new-decisions apply only to design-brief.");
        }
        let gaps = waiting["gaps"].as_array().expect("waiting review gaps");
        let answer = (input.read_input)(file, false)?;
        let mut decisions =
            gap_decisions(&answer, gaps).map_err(|error| invalid_gap_reply(gaps, error))?;
        let scrubber = Scrubber::new(config)?;
        let places = (input.private_places)(config, run);
        for decision in &mut decisions {
            decision.material = scrubber.text(decision.material.trim_end_matches('\n'), &places);
        }
        let step = &waiting["step"];
        journal.load()?;
        let event = json!({
            "kind": "rerun", "step": step, "attempt": waiting["attempt"],
            "ownerAnswer": decisions.iter().map(GapDecision::to_json).collect::<Vec<_>>(),
        });
        let approval = approval(journal);
        let mut result = (input.record_answer)(journal, id, event, approval)?;
        result.result["answeredGaps"] = json!(decisions
            .iter()
            .map(|decision| &decision.id)
            .collect::<Vec<_>>());
        cut("review gap reply");
        return Ok(result);
    }
    journal.load()?;
    let approval = approval(journal);
    record_standard_reply(journal, file, approval)
}

fn scope_paths(run: &Value, wait: &Value, file: &str) -> Result<Value> {
    let mut raw = String::new();
    std::fs::File::open(file)?
        .take(SCOPE_MAX_BYTES as u64 + 1)
        .read_to_string(&mut raw)?;
    let mut keys = HashSet::new();
    let fold = |path: &str| claims::fold(run["repo"].as_str().unwrap_or(""), path);
    let names: Vec<String> = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
        .ok().filter(|names: &Vec<String>| raw.len() <= SCOPE_MAX_BYTES && !names.is_empty()
            && names.iter().all(|path| patch::plain(path) && keys.insert(fold(path))))
        .ok_or_else(|| GatewayError("Reply needs a scope decision file containing a JSON array of distinct relative file paths.".into()))?;
    if let Some(pending) = wait["scope"].as_array() {
        if names.len() != pending.len()
            || pending
                .iter()
                .any(|path| path.as_str().is_none_or(|path| !keys.contains(&fold(path))))
        {
            return fail(format!(
                "Reply needs approval for precisely these paths:\n{}",
                scope_template(&wait["scope"])
            ));
        }
        Ok(wait["scope"].clone())
    } else {
        Ok(json!(names))
    }
}

fn scope_approval(journal: &Journal, wait: &Value, files: Value) -> Value {
    let step = wait["step"].as_str().unwrap_or("");
    json!({
        "step": step, "attempt": wait["attempt"].as_u64().unwrap_or_else(|| u64::from(journal.attempt(step))),
        "round": journal::scope_round(wait), "files": files, "allowCheckChanges": files,
    })
}

pub fn unknown_shutdown_files<'a>(journal: &'a Journal, run: &Value) -> Option<(&'a str, Value)> {
    if run["inputs"]["args"]["isolated"] != true {
        journal.unknown_file_step()
    } else {
        None
    }
}

pub fn shutdown_candidate(run: &Value, id: &str) -> Option<Value> {
    let repo = run["repo"].as_str()?;
    let project = Git::new(Path::new(repo));
    let normal = candidate::latest(&project, id).ok().flatten();
    // Waiting snapshots have their own refs so a later fix can still pin the
    // reviewed tree under the ordinary round ref. Prefer that ordinary ref
    // once it exists for the same round.
    let prefix = format!("refs/zodchi/candidates/{id}/check-fixes/");
    let Ok(refs) = project.run(&["for-each-ref", "--format=%(refname)", &prefix]) else {
        return normal;
    };
    let waiting = refs
        .lines()
        .filter_map(|reference| {
            let (round, fixes) = reference.strip_prefix(&prefix)?.split_once('/')?;
            Some((
                round.parse::<u32>().ok()?,
                fixes.parse::<u32>().ok()?,
                reference,
            ))
        })
        .max_by_key(|(round, fixes, _)| (*round, *fixes));
    if let Some((round, _, reference)) = waiting {
        if normal
            .as_ref()
            .and_then(|value| value["round"].as_u64())
            .unwrap_or(0)
            < u64::from(round)
        {
            let commit = project.rev(reference).ok()?;
            let tree = project.rev(&format!("{commit}^{{tree}}")).ok()?;
            return Some(
                json!({ "commit": commit, "tree": tree, "ref": reference, "round": round }),
            );
        }
    }
    normal
}

/// A saved result provides the verdict after the claim can be closed. Keep it for a later resume if closure fails.
fn finish_result(journal: &mut Journal, args: &Args, id: &str, mut result: Value) -> Result<Exit> {
    let finished = journal
        .events()
        .iter()
        .any(|entry| entry["kind"] == json!("finished"));
    if finished && result.get("claimLeftOpen").is_none() {
        if let Some(application) = application_status(journal.events()) {
            result["application"] = application;
        }
        return Ok(exit_of(result));
    }
    if let Some(closing) = journal
        .events()
        .iter()
        .rev()
        .find(|entry| entry["kind"] == json!("closing"))
    {
        if closing["close"] == json!(true) {
            let dir = claims::claims_dir(&args.repo_norm);
            let path = claims::file(&dir, &args.label);
            let status = closing["status"].as_str().unwrap_or("stopped");
            let failure = match claims::close(&dir, &args.label, id, status) {
                Ok(true) => None,
                Ok(false) => Some(format!("claim {} belongs to another run", path.display())),
                Err(error) => Some(error.0),
            };
            if let Some(why) = failure {
                result["approved"] = json!(false);
                result["verdict"] = json!("blocked");
                result["stoppedAt"] = json!("infrastructure at close claim");
                result["infra"] = json!(why);
                result["claimLeftOpen"] = json!(path.display().to_string());
                result["next"] =
                    json!("Resolve the claim error, then resume this run to finish closing it.");
                return Ok(exit_of(result));
            }
        }
    }
    if result
        .as_object_mut()
        .and_then(|out| out.remove("claimLeftOpen"))
        .is_some()
    {
        journal.write_value("result.json", &result)?;
    }
    if !finished {
        journal.append(json!({ "kind": "finished", "verdict": result["verdict"], "stoppedAt": result["stoppedAt"] }))?;
    }
    gateway::finish_writer_threads(journal);
    Ok(exit_of(result))
}

fn add_refusal(result: &mut Map<String, Value>, mode: Option<&str>, why: String) {
    if let Some(mode) = mode {
        result.insert("mode".into(), json!(mode));
    } else {
        result.remove("mode");
    }
    result.insert("refused".into(), json!(why));
}

fn refused(label: &str, mode: Option<&str>, why: String) -> Exit {
    let mut result = json!({ "label": label, "workflow": WORKFLOW, "version": VERSION, "rounds": [], "openFindings": [], "verifiedBy": "none" });
    add_refusal(result.as_object_mut().expect("refusal object"), mode, why);
    exit_of(result)
}

fn claim_keys(files: &[String]) -> Vec<String> {
    files.iter().map(|file| file.to_lowercase()).collect()
}

fn claim_refusal(dir: &Path, conflicts: &[String]) -> String {
    format!("Open packages claim the same files: {}. Finish them, or close a stale one (status \"closed\" in {}).", conflicts.join("; "), dir.display())
}

fn render(template: &str, vars: &[(&str, String)]) -> String {
    let mut out = template.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("{{{{{k}}}}}"), v);
    }
    out
}

/// Severity of a finding: important blocks; nit and pre-existing do not. Older words are mapped; anything else is
/// read as important, so an unreadable finding never approves a change.
fn severity(word: &str) -> &'static str {
    match word.to_lowercase().as_str() {
        "important" | "blocking" => "important",
        "nit" | "should_fix" | "note" | "minor" => "nit",
        "pre-existing" => "pre-existing",
        _ => "important",
    }
}

fn finding_text(finding: &Value, severity: &str) -> String {
    let id = finding["id"].as_str().unwrap_or("F?");
    let location = finding["location"].as_str().unwrap_or("");
    let problem = finding["problem"].as_str().unwrap_or("");
    format!("{id} {severity} {location}: {problem}")
}

fn gap_finding_text(id: &str, what: &str, why: &str) -> String {
    format!("{id} important evidence gap: {what}\n  {why}")
}

fn schema(text: &str) -> Value {
    serde_json::from_str(text).expect("the schemas of this version are JSON")
}

/// Named text attachments of a request: (name, bytes).
type Attachments = Vec<(String, Vec<u8>)>;

/// Why the machine stopped early; the result already says it.
struct Halt;
type Step<T> = std::result::Result<T, Halt>;

struct GapEvidence {
    what: String,
    why: String,
    writer_closeable: bool,
}

fn review_gap_evidence(review: &Value) -> std::result::Result<Vec<GapEvidence>, String> {
    let Some(gaps) = review.get("gaps") else {
        return Ok(Vec::new());
    };
    let gaps = gaps.as_array().ok_or("gaps is a list")?;
    gaps.iter()
        .map(|gap| {
            let (Some(what), Some(why), Some(writer_closeable)) = (
                gap["what"].as_str(),
                gap["why"].as_str(),
                gap["writerCloseable"].as_bool(),
            ) else {
                return Err("a gap needs what and why text and a writerCloseable boolean".into());
            };
            if gap.as_object().is_none_or(|fields| fields.len() != 3) {
                return Err("a gap has unexpected fields".into());
            }
            Ok(GapEvidence {
                what: what.into(),
                why: why.into(),
                writer_closeable,
            })
        })
        .collect()
}

fn check_package_review(review: &Value) -> std::result::Result<(), String> {
    check_review(review)?;
    review_gap_evidence(review).map(|_| ())
}

fn package_review_schema(reviewer: &Pick) -> Value {
    let mut schema = schema(REVIEW_SCHEMA);
    if reviewer.provider == "claude" {
        // The text executor validates locally before handing the answer to the package decoder.
        // Only the structured output request needs every property to be required.
        schema["required"]
            .as_array_mut()
            .expect("review schema required fields")
            .retain(|field| field != "gaps");
        schema["properties"]["findings"]["items"]["required"]
            .as_array_mut()
            .expect("finding required fields")
            .retain(|field| field != "blocker");
    }
    schema
}

// Match an open gap across reviews by its "what", ignoring case and runs of whitespace.
fn gap_identity(what: &str) -> String {
    what.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GapState {
    Open,
    Finding,
    Accepted,
    ContextAttached,
    ReviewAgain,
    Superseded,
}

struct ReviewGap {
    id: String,
    evidence: GapEvidence,
    state: GapState,
}

impl ReviewGap {
    fn to_json(&self) -> Value {
        let state = match self.state {
            GapState::Open => "open",
            GapState::Finding => "finding",
            GapState::Accepted => "accepted",
            GapState::ContextAttached => "context attached",
            GapState::ReviewAgain => "review again",
            GapState::Superseded => "superseded",
        };
        json!({
            "id": self.id, "what": self.evidence.what, "why": self.evidence.why,
            "writerCloseable": self.evidence.writer_closeable, "state": state,
        })
    }
}

struct GapReply {
    seq: u64,
    decisions: Vec<GapDecision>,
}

struct ReviewRound<'a> {
    n: u32,
    candidate: &'a str,
    summary: &'a str,
    unverified: &'a [String],
    verification: &'a Value,
    checks: &'a Value,
    commit: &'a Value,
}

enum ScreenedPrompt {
    Prompt(String),
    Withheld(Vec<String>),
}

struct RoundVerdict {
    review: Value,
    findings: Vec<String>,
    important: Vec<String>,
    verdict: &'static str,
}

struct Run {
    id: String,
    args: Args,
    cfg: Config,
    git: Git,
    project: Option<Git>,
    journal: Journal,
    base: String,
    seed: String,
    history: Value,
    branch: String,
    brief: String,
    allowed_input_digests: HashSet<String>,
    review_md: Option<String>,
    patch_schema: &'static str,
    verify_plan: verify::Plan,
    levels: Option<verify::levels::Policy>,
    check_paths: checks::ProjectPaths,
    browser: Value,
    writer: Pick,
    reviewer: Pick,
    review_number: u32,
    gaps: Vec<ReviewGap>,
    claims_dir: PathBuf,
    claimed: Vec<String>,
    head: String,
    out: Map<String, Value>,
    keep_claim: bool,
    claim_status: &'static str,
    questions: Vec<String>,
    changed: Vec<String>,
    /// Written paths that are executable (from the applied plans): the candidate tree keeps their mode.
    exec: Vec<String>,
    step: String,
}

// ------------------------------------------------------------------------------------------------- start, resume

fn input_lines_with_bytes<'a>(
    scrubber: &'a Scrubber,
    text: &'a str,
    bytes: &'a [u8],
) -> impl Iterator<Item = (usize, &'a [u8], Withholding)> + 'a {
    // Screen decoded text, but hash the exact bytes of the line, excluding LF or CRLF.
    let mut lines = bytes.split_inclusive(|&b| b == b'\n').enumerate();
    scrubber
        .input_withholdings(text)
        .map(move |(number, reason)| {
            let (_, original) = lines
                .find(|(index, _)| *index + 1 == number)
                .expect("decoded text preserves line boundaries");
            let content = original
                .strip_suffix(b"\r\n")
                .or_else(|| original.strip_suffix(b"\n"))
                .unwrap_or(original);
            (number, content, reason)
        })
}

fn withheld_input_lines(
    scrubber: &Scrubber,
    bytes: &[u8],
    allowed: &HashSet<String>,
) -> Vec<(usize, Withholding)> {
    input_lines_with_bytes(scrubber, &String::from_utf8_lossy(bytes), bytes)
        .filter_map(|(line, content, reason)| {
            let exempt = reason.allows_input_exception()
                && !allowed.is_empty()
                && allowed.contains(&sha256_hex(content));
            (!exempt).then_some((line, reason))
        })
        .collect()
}

fn input_locations<'a>(
    name: &'a str,
    suffix: &'a str,
    lines: Vec<(usize, Withholding)>,
) -> impl Iterator<Item = String> + 'a {
    lines
        .into_iter()
        .map(move |(line, reason)| format!("{name}:{line}{suffix} ({})", reason.reason()))
}

fn privacy_line_digest(run: &str, candidate: &str, bytes: &[u8]) -> String {
    sha256_hex(
        json!([
            "code-package privacy line v1",
            run,
            candidate,
            sha256_hex(bytes)
        ])
        .to_string(),
    )
}

// Keep the displayed reason in one place so a future rule identifier can replace it.
fn privacy_line_description(line: &Value) -> String {
    format!(
        "{}:{} ({}) digest {}",
        line["file"].as_str().unwrap_or(""),
        line["line"].as_u64().unwrap_or(0),
        line["reason"].as_str().unwrap_or(""),
        line["digest"].as_str().unwrap_or("")
    )
}

fn privacy_placeholder(run: &str, file: &str, line: usize, bytes: &[u8]) -> String {
    let key = sha256_hex(json!([run, file, line, sha256_hex(bytes)]).to_string());
    format!("[withheld line {line} {key}]")
}

fn privacy_preview(
    run: &str,
    file: &str,
    bytes: &[u8],
    withheld: &[(usize, Withholding)],
) -> Result<Vec<u8>> {
    let mut preview = Vec::new();
    for (index, original) in bytes.split_inclusive(|byte| *byte == b'\n').enumerate() {
        let number = index + 1;
        if withheld.iter().any(|(line, _)| *line == number) {
            let content = original
                .strip_suffix(b"\r\n")
                .or_else(|| original.strip_suffix(b"\n"))
                .unwrap_or(original);
            let marker = privacy_placeholder(run, file, number, content);
            if bytes
                .windows(marker.len())
                .any(|window| window == marker.as_bytes())
            {
                return fail("A privacy preview marker collides with file content.");
            }
            preview.extend_from_slice(marker.as_bytes());
            preview.extend_from_slice(&original[content.len()..]);
        } else {
            preview.extend_from_slice(original);
        }
    }
    Ok(preview)
}

pub(crate) fn pin_input_allowances(
    git: &Git,
    base: &str,
    repo: &str,
    value: &Value,
    scrubber: &Scrubber,
) -> Result<Vec<Value>> {
    let entries = value.as_array().ok_or_else(|| {
        GatewayError("args.allowInputLines must be an array of path:line strings.".into())
    })?;
    let mut receipts = Vec::with_capacity(entries.len());
    let mut errors = Vec::new();
    let mut named_files = Vec::new();
    let mut passed_line = false;
    for (index, entry) in entries.iter().enumerate() {
        if let Some(raw) = entry.as_str() {
            let candidate = raw.rsplit_once(':').map_or(raw, |(path, _)| path);
            if let Ok(path) = args::rel(repo, candidate) {
                if scrubber.input_withholdings(&path).next().is_none()
                    && !named_files.contains(&path)
                {
                    named_files.push(path);
                }
            }
        }
        let result = (|| -> Result<Value> {
            let at = format!("args.allowInputLines entry {}", index + 1);
            let invalid = || {
                GatewayError(format!(
                    "{at} must name a repository file and positive line number as path:line."
                ))
            };
            let (path, line) = entry
                .as_str()
                .and_then(|s| s.rsplit_once(':'))
                .ok_or_else(invalid)?;
            let path = args::rel(repo, path).map_err(|_| invalid())?;
            let path_withheld = scrubber.input_withholdings(&path).next().is_some();
            let line = line
                .parse::<usize>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(invalid)?;
            if path_withheld {
                return fail(format!("{at} names a file whose path would be withheld."));
            }
            let bytes = git
                .show(base, &path)?
                .filter(|bytes| !bytes.contains(&0))
                .ok_or_else(|| {
                    GatewayError(format!(
                        "{at} does not name a regular text file in the base commit."
                    ))
                })?;
            let text = String::from_utf8_lossy(&bytes);
            if text.lines().nth(line - 1).is_none() {
                return fail(format!("{at} is outside the file in the base commit."));
            }
            let Some((_, content, reason)) = input_lines_with_bytes(scrubber, &text, &bytes)
                .find(|(number, _, _)| *number == line)
            else {
                passed_line = true;
                return fail(format!("{at} names a line the input gate would pass."));
            };
            if !reason.allows_input_exception() {
                return fail(format!(
                    "{at} names a private word or private-key block. These lines cannot be allowed."
                ));
            }
            Ok(json!({ "path": path, "line": line, "sha256": sha256_hex(content) }))
        })();
        match result {
            Ok(receipt) => receipts.push(receipt),
            Err(error) => errors.push(error.0),
        }
    }
    if !errors.is_empty() {
        if passed_line {
            let mut locations = Vec::new();
            for path in named_files {
                if let Some(bytes) = git.show(base, &path)?.filter(|bytes| !bytes.contains(&0)) {
                    locations.extend(input_locations(
                        &path,
                        "",
                        withheld_input_lines(scrubber, &bytes, &HashSet::new()),
                    ));
                }
            }
            if !locations.is_empty() {
                errors.push(format!(
                    "Lines the input gate would refuse now: {}.",
                    locations.join(", ")
                ));
            }
        }
        return fail(errors.join(" "));
    }
    Ok(receipts)
}

pub(crate) fn input_allowance_digests(receipts: &[Value]) -> Result<HashSet<String>> {
    receipts
        .iter()
        .map(|receipt| {
            receipt["sha256"]
                .as_str()
                .filter(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .map(String::from)
                .ok_or_else(|| {
                    GatewayError("The journal has an invalid input line allowance digest.".into())
                })
        })
        .collect()
}

pub(crate) fn input_omissions(
    git: &Git,
    base: &str,
    files: &[String],
    brief: &str,
    scrubber: &Scrubber,
    allowed: &HashSet<String>,
) -> Result<Vec<String>> {
    let mut omissions: Vec<_> = input_locations(
        "the brief",
        "",
        withheld_input_lines(scrubber, brief.as_bytes(), allowed),
    )
    .collect();
    for (index, file) in files.iter().enumerate() {
        let private_name = scrubber.input_withholdings(file).next();
        let display = if let Some((_, reason)) = private_name {
            let entry = format!("args.files entry {}", index + 1);
            omissions.push(format!("{entry} (file name, {})", reason.reason()));
            entry
        } else {
            file.clone()
        };
        // NUL-containing blobs cannot be sent as text attachments.
        if let Some(bytes) = git.show(base, file)?.filter(|bytes| !bytes.contains(&0)) {
            omissions.extend(input_locations(
                &display,
                "",
                withheld_input_lines(scrubber, &bytes, allowed),
            ));
        }
    }
    Ok(omissions)
}

pub(crate) fn input_refusal(omissions: &[String]) -> String {
    format!(
        "Package inputs contain lines that would be withheld: {}. Rewrite the brief, remove the marked files from the claim, or list the lines in allowInputLines after checking they are not secrets.",
        omissions.join(", "),
    )
}

/// Screen read-only material outside the package inputs with the outbound rules.
fn screen_attachment(scrubber: &Scrubber, bytes: Vec<u8>, places: &[(String, &str)]) -> Vec<u8> {
    // Keep the existing handling of binary files and preserve line endings in unchanged text.
    if bytes.contains(&0) {
        return bytes;
    }
    let text = String::from_utf8_lossy(&bytes);
    let screened = scrubber.text(&text, places);
    if text.lines().eq(screened.split('\n')) {
        bytes
    } else {
        screened.into_bytes()
    }
}

/// The gate has already checked this input. Keep the original text and line endings around path substitutions.
fn input_attachment(text: &str, places: &[(String, &str)]) -> Vec<u8> {
    checks::screen_paths(text.split('\n'), places).into_bytes()
}

/// The checks are named by source and number in the prompt, since a command may contain private material.
fn check_rules(args: &Args, plan: &verify::Plan) -> String {
    let list = |v: &[String]| {
        v.iter()
            .map(|x| format!("{x:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut cmds: Vec<String> = (1..=plan.checks.len())
        .map(|i| format!("{} #{i}", plan.check_source))
        .collect();
    cmds.extend((1..=plan.verify.len()).map(|i| format!("{} #{i} (verify)", plan.verify_source)));
    render(
        CHECK_RULES,
        &[
            (
                "protect",
                if args.protect.is_empty() {
                    String::new()
                } else {
                    format!(", or under {}", list(&args.protect))
                },
            ),
            (
                "allowed",
                if args.allow_check_changes.is_empty() {
                    String::new()
                } else {
                    format!(
                        ", except {}, which the lead allowed",
                        list(&args.allow_check_changes_display)
                    )
                },
            ),
            (
                "checks",
                if cmds.is_empty() {
                    "none are given, so nothing is verified by running".into()
                } else {
                    format!("{} (the brief may say what they are; the engine does not pass their command lines)", cmds.join(", "))
                },
            ),
        ],
    )
}

fn expert_rules(args: &Args) -> String {
    let mut rule = format!("\n\n{}", agent::NO_BUILD_RULE);
    if args.wave {
        rule.push(' ');
        rule.push_str(WAVE_WRITER_RULE);
    }
    RULES.replace("{{waveRules}}", &rule)
}

fn agent_rules(wave: bool) -> String {
    if wave {
        AGENT_RULES.replace(
            agent::NO_BUILD_RULE,
            &format!("{} {WAVE_WRITER_RULE}", agent::NO_BUILD_RULE),
        )
    } else {
        AGENT_RULES.to_owned()
    }
}

fn expert_preamble(
    template: &str,
    step: &str,
    id: &str,
    files: String,
    rules: &str,
    checks: &str,
    vars: Vec<(&str, String)>,
) -> String {
    let rules = format!("{rules}\n{checks}");
    let mut all = vec![
        ("step", step.to_string()),
        ("run", id.to_string()),
        ("files", files),
        ("rules", rules),
    ];
    all.extend(vars);
    render(template, &all)
}

fn agent_boundary(files: &[String]) -> String {
    files
        .iter()
        .map(|p| format!("- {p}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn writer_turn_budget(pinned: bool, remaining: u32) -> String {
    if pinned {
        "This step has a pinned budget and no continuation turn limit.".to_string()
    } else {
        match remaining {
            0 => "This is the last allowed turn; no continuation turn follows.".to_string(),
            1 => "1 continuation turn remains after this one.".to_string(),
            count => format!("{count} continuation turns remain after this one."),
        }
    }
}

fn agent_preamble(
    turn: &str,
    id: &str,
    boundary: &str,
    notes: &str,
    browser: &Value,
    args: &Args,
    plan: &verify::Plan,
) -> String {
    let checks = check_rules(args, plan);
    let rules = agent_rules(args.wave);
    let mut text = format!("Step: {turn} (code-package v1, run {id})\n\n{rules}\nAllowed files:\n{boundary}\n\n{checks}\n\n{notes}");
    if !plan.setup.is_empty() {
        text.push_str("\n\nThe engine completed the configured setup in this workspace.");
    }
    if let Some(variable) = browser["variable"].as_str() {
        text.push_str(&format!("\n\nThe pinned browser executable is available in the shell variable {variable}. Project tests choose headless mode."));
    }
    text
}

fn writer_file_line(path: &str, blob: Option<&str>, note: &str) -> String {
    match blob {
        Some(blob) => format!("- {path}  blob {blob}{note}"),
        None => format!("- {path}  none (it does not exist)"),
    }
}

fn writer_worktree_path(git: &Git, head: &str, path: &str) -> Result<PathBuf> {
    // On a checkout with core.symlinks=false, the file can look regular but actually hold a link's target.
    if !patch::no_links(&git.root, path) {
        return fail(format!(
            "{path}: a link or reparse point lies on its way, so it is not read"
        ));
    }
    if git.tracked_link(head, path)? {
        return fail(format!("{path}: Git keeps it as a link, so it is not read"));
    }
    Ok(git.root.join(path))
}

fn expert_file_sizes(
    git: &Git,
    seed: &str,
    args: &Args,
    attachments: &mut Vec<Value>,
) -> Result<String> {
    let mut lines = Vec::new();
    for path in &args.files {
        let file = if args.isolated {
            // The future private checkout does not exist during preview. Read source sizes from its pinned tree.
            let entry = git
                .entry_at(seed, path)?
                .filter(|(mode, kind, _)| mode.starts_with("100") && kind == "blob");
            if let Some((_, _, blob)) = entry {
                let size = git
                    .run(&["cat-file", "-s", &blob])?
                    .trim()
                    .parse::<u64>()
                    .map_err(|_| {
                        GatewayError(format!("Git could not report the size of {path}."))
                    })?;
                Some(size)
            } else {
                None
            }
        } else {
            // A file the writer cannot read has no attachment to size.
            writer_worktree_path(git, seed, path)
                .ok()
                .and_then(|path| path.metadata().ok())
                .filter(std::fs::Metadata::is_file)
                .map(|file| file.len())
        };
        if let Some(bytes) = file {
            // Each blob ID in the manifest has the same byte length as the seed commit ID.
            lines.push(writer_file_line(path, Some(seed), ""));
            attachments.push(json!({ "path": path, "bytes": bytes }));
        } else {
            lines.push(writer_file_line(path, None, ""));
        }
    }
    Ok(lines.join("\n"))
}

#[allow(clippy::too_many_arguments)]
fn preview_writer_prompt(
    args: &Args,
    plan: &verify::Plan,
    id: &str,
    browser: &Value,
    git: &Git,
    seed: &str,
    brief: &str,
    history: &Value,
    places: &[(String, &str)],
) -> Result<Value> {
    let mut attachments =
        vec![json!({ "path": "brief", "bytes": input_attachment(brief, places).len() })];
    if history.is_object() {
        attachments
            .push(json!({ "path": "previous-package.json", "bytes": history.to_string().len() }));
    }
    let checks = check_rules(args, plan);
    let (preamble, files, rules) = if args.agent {
        let files = agent_boundary(&args.files);
        let mut text = agent_preamble("write", id, &files, "", browser, args, plan);
        text.push_str("\n\n");
        text.push_str(&writer_turn_budget(
            args.budget().is_some(),
            args.continuations,
        ));
        (text, files.len(), agent_rules(args.wave).len())
    } else {
        let files = expert_file_sizes(git, seed, args, &mut attachments)?;
        let size = files.len();
        let rules = expert_rules(args);
        (
            expert_preamble(WRITE, "write", id, files, &rules, &checks, vec![]),
            size,
            rules.len(),
        )
    };
    let instructions = preamble.len().saturating_sub(files + rules + checks.len());
    Ok(json!({
        "sections": [
            { "name": "instructions", "bytes": instructions },
            { "name": "files", "bytes": files },
            { "name": "rules", "bytes": rules },
            { "name": "checkRules", "bytes": checks.len() },
        ],
        "attachments": attachments,
    }))
}

/// Separate the origin displayed in the preview from the endpoint used for its read-only preflight.
/// Keep a reverse proxy's path prefix on the endpoint, and discard URL components it does not use.
fn preview_server(url: &str) -> Option<(String, String)> {
    let (scheme, rest) = url.split_once("://")?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let (authority, suffix) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    if authority
        .bytes()
        .any(|byte| !byte.is_ascii_graphic() || matches!(byte, b'\\' | b'\'' | b'"'))
    {
        return None;
    }
    let host = match authority.split_once('@') {
        Some((_, host)) if !host.contains('@') => host,
        Some(_) => return None,
        None => authority,
    };
    if host.is_empty() {
        return None;
    }
    let path = suffix.split(['?', '#']).next().unwrap_or("");
    let origin = format!("{scheme}://{host}");
    Some((format!("{origin}{path}"), origin))
}

fn preview_pick(pick: &Pick, origin: Option<&str>) -> Value {
    let route = match (pick.provider.as_str(), origin) {
        ("claude", _) => "claude cli".into(),
        (_, Some(origin)) => format!("company server {origin}"),
        _ => "local codex gateway".into(),
    };
    json!({ "provider": pick.provider, "model": pick.model, "effort": pick.effort, "route": route })
}

fn private_places(
    cfg: &Config,
    args: &Args,
    journal: &Path,
    check_paths: &checks::ProjectPaths,
    browser: &Value,
) -> Vec<(String, &'static str)> {
    let mut v = vec![
        (std::env::temp_dir().display().to_string(), "<tmp>"),
        (journal.display().to_string(), "<journal>"),
        (cfg.home.display().to_string(), "<zodchi-home>"),
        (args.repo_norm.clone(), "<repo>"),
    ];
    v.extend(check_paths.private_places());
    for key in ["configuredPath", "path"] {
        if let Some(path) = browser[key].as_str().filter(|s| !s.is_empty()) {
            v.push((path.to_string(), "<browser>"));
        }
    }
    for k in ["HOME", "USERPROFILE"] {
        if let Some(h) = std::env::var_os(k).filter(|h| !h.is_empty()) {
            v.push((h.to_string_lossy().into_owned(), "~"));
        }
    }
    v
}

fn review_context(git: &Git, commit: &str, files: &[String]) -> Result<Vec<(String, String)>> {
    let mut context = Vec::with_capacity(files.len());
    let mut size = 0;
    let limit = LIMIT_PROMPT / 2;
    for file in files {
        let (_, _, blob) = git
            .entry_at(commit, file)?
            .filter(|(mode, kind, _)| mode.starts_with("100") && kind == "blob")
            .ok_or_else(|| {
                GatewayError(format!(
                    "The review context file {file} is not a regular file in {commit}."
                ))
            })?;
        let length = git
            .run(&["cat-file", "-s", &blob])?
            .trim()
            .parse::<usize>()
            .map_err(|_| GatewayError(format!("Git could not report the size of {file}.")))?;
        if length > limit - size {
            return fail(format!("The review context exceeds {limit} bytes at {file}. Supply smaller regular text sources."));
        }
        size += length;
        let bytes = git.show(commit, file)?.ok_or_else(|| {
            GatewayError(format!(
                "The review context file {file} is no longer readable in {commit}."
            ))
        })?;
        let text = String::from_utf8(bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
            .ok_or_else(|| {
                GatewayError(format!("The review context file {file} is not UTF-8 text."))
            })?;
        context.push((file.clone(), text));
    }
    Ok(context)
}

/// Starts a new run from its arguments: the gate, then the journal, the claim and the machine.
pub fn start(raw: &Value, require_workflow: ProjectGate) -> Result<Exit> {
    start_run(raw, StartMode::Foreground, require_workflow)
}

pub fn start_detached(raw: &Value, launch: Launch, require_workflow: ProjectGate) -> Result<Exit> {
    start_run(raw, StartMode::Detached(launch), require_workflow)
}

pub fn dry_run(raw: &Value, require_workflow: ProjectGate) -> Result<Exit> {
    Git::with_preview(|| start_run(raw, StartMode::DryRun, require_workflow))
}

pub fn start_child(raw: &Value, id: &str, require_workflow: ProjectGate) -> Result<Exit> {
    start_run(raw, StartMode::Child(id), require_workflow)
}

#[derive(Clone, Copy)]
pub(crate) enum StartMode<'a> {
    Foreground,
    Detached(Launch),
    Child(&'a str),
    DryRun,
}

pub(crate) fn start_run(
    raw: &Value,
    mode: StartMode<'_>,
    require_workflow: ProjectGate,
) -> Result<Exit> {
    let dry_run = matches!(mode, StartMode::DryRun);
    let label = raw["label"].as_str().unwrap_or("").to_string();
    // Resolve this gate-specific field against Git before journaling the normal execution args.
    let mut package_args = raw.clone();
    let allowances = package_args
        .as_object_mut()
        .and_then(|args| args.remove("allowInputLines"));
    let mut args = match args::parse(&package_args) {
        Ok(a) => a,
        Err(why) => return Ok(refused(&label, None, why)),
    };
    let repo = PathBuf::from(&args.repo);
    let git = Git::new(&repo);
    let Ok(brief) = std::fs::read_to_string(&args.brief) else {
        return Ok(refused(
            &label,
            Some(args.mode()),
            format!("Cannot read the brief {}", args.brief),
        ));
    };
    let top_raw = git.run(&["rev-parse", "--show-toplevel"]).ok();
    let top = top_raw.as_deref().and_then(|t| claims::norm(t.trim()).ok());
    // The same folder can have two spellings: a short 8.3 name on Windows (RUNNER~1), a linked /var on macOS
    // (/private/var). Compare the canonical paths when the spelled ones differ.
    let same_canonical = top_raw.as_deref().is_some_and(|t| {
        match (
            std::fs::canonicalize(t.trim()),
            std::fs::canonicalize(&repo),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    });
    if !same_canonical
        && top.as_deref().map(|t| claims::fold(&args.repo_norm, t))
            != Some(claims::fold(&args.repo_norm, &args.repo_norm))
    {
        return Ok(refused(&label, Some(args.mode()), format!("{} is not the top folder of a Git work tree: code-package reads the protected checks and REVIEW.md from the base commit.", args.repo)));
    }
    let base = match &args.base {
        Some(base) => match git.rev(&format!("{base}^{{commit}}")) {
            Ok(base) => base,
            Err(_) => {
                return Ok(refused(
                    &label,
                    Some(args.mode()),
                    format!("args.base {base} is not a commit of {}.", args.repo),
                ))
            }
        },
        None => match git.rev("HEAD^{commit}") {
            Ok(base) => base,
            Err(_) => {
                return Ok(refused(
                    &label,
                    Some(args.mode()),
                    format!(
                        "{} has no commit yet: commit the current state first.",
                        args.repo
                    ),
                ))
            }
        },
    };
    if let Err(error) = require_workflow(&git, &base, WORKFLOW) {
        return Ok(refused(&label, Some(args.mode()), error.0));
    }
    let Some(branch) = git.branch()? else {
        return Ok(refused(
            &label,
            Some(args.mode()),
            "HEAD is detached: check out the branch the package commits on.".into(),
        ));
    };
    let cfg = Config::new(Some(&repo))?;
    let scrubber = match Scrubber::new(&cfg) {
        Ok(scrubber) => scrubber,
        Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
    };
    let allowances = allowances
        .as_ref()
        .map(|value| pin_input_allowances(&git, &base, &args.repo_norm, value, &scrubber))
        .transpose()?;
    let allowed_input_digests = input_allowance_digests(allowances.as_deref().unwrap_or_default())?;
    let omissions = match input_omissions(
        &git,
        &base,
        &args.files,
        &brief,
        &scrubber,
        &allowed_input_digests,
    ) {
        Ok(omissions) => omissions,
        Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
    };
    if !omissions.is_empty() {
        return Ok(refused(
            &label,
            Some(args.mode()),
            input_refusal(&omissions),
        ));
    }
    let (seed, history, prior_writers) = match args.source_run.as_deref() {
        Some(source_id) => {
            let load = || -> Result<_> {
                let source = package_source::Source::load(&cfg.home, &repo, source_id)?;
                let seed = source.seed(&git, &base, &branch, &args.files)?;
                let mut context = source.review_context();
                context["originalBrief"] = json!(String::from_utf8_lossy(source.initial_brief()));
                scrubber.value(
                    &mut context,
                    &[
                        (args.repo_norm.clone(), "<repo>"),
                        (cfg.home.display().to_string(), "<zodchi-home>"),
                    ],
                );
                Ok((seed, context, source.writers()?))
            };
            match load() {
                Ok(source) => source,
                Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
            }
        }
        None => (base.clone(), Value::Null, vec![]),
    };
    if let Err(error) = review_context(&git, &seed, &args.review_context) {
        return Ok(refused(&label, Some(args.mode()), error.0));
    }
    // check-ignore takes path names, and refuses the literal pathspec mode the engine's other calls run in.
    match git.output(&["check-ignore", "-q", "--", ".agent-tmp/gateway/"], &[("GIT_LITERAL_PATHSPECS", "0".into())], None)?.status.code() {
        Some(0) => {}
        Some(1) => return Ok(refused(&label, Some(args.mode()), format!("{} does not ignore .agent-tmp/, so the gateway would refuse this package's calls. Add \".agent-tmp/\" to its .gitignore and commit it first.", args.repo))),
        _ => return Ok(refused(&label, Some(args.mode()), "Git could not check the ignore rules of the repository.".into())),
    }
    let dirty = git.dirty()?;
    let overlap: Vec<String> = dirty
        .iter()
        .filter(|d| {
            args.files
                .iter()
                .any(|f| f.to_lowercase() == d.to_lowercase())
        })
        .cloned()
        .collect();
    if !overlap.is_empty() {
        return Ok(refused(
            &label,
            Some(args.mode()),
            format!(
                "Uncommitted changes in package files: {}. Commit or stash them first.",
                overlap.join(", ")
            ),
        ));
    }
    // A claim names files, each by itself: a folder would take in whatever lies under it.
    for f in &args.files {
        let folder = std::fs::symlink_metadata(repo.join(f)).is_ok_and(|m| m.is_dir())
            || git
                .entry_at(&base, f)?
                .is_some_and(|(_, kind, _)| kind == "tree");
        if folder {
            return Ok(refused(&label, Some(args.mode()), format!("args.files names files only; {f} is a folder. List the files of the package one by one.")));
        }
    }
    let review_md = git
        .show(&base, "REVIEW.md")?
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    // With a flow server the Codex steps run there: the local Codex sign-in and roles are not needed for them, and
    // the server's roles and sign-in are asked below, before the claim.
    let server = executor::flow_server(&cfg);
    if args.agent && server.is_some() {
        return Ok(refused(&label, Some(args.mode()), "Agent mode needs the local Codex gateway for its writable workspace. This installation has a Flow server configured.".into()));
    }
    let table = match models::table(&cfg, &repo, &args.models) {
        Ok(t) => t,
        Err(why) => return Ok(refused(&label, Some(args.mode()), why)),
    };
    let codex = match &server {
        None => models::local_codex_usable(&cfg),
        Some(_) => Ok(()),
    };
    let (writer, reviewer, skipped) = match models::resolve_pair(
        &table,
        &codex,
        args.writer_role(),
        args.agent,
        &prior_writers,
        dry_run,
    ) {
        Ok(p) => p,
        Err(models::ResolveError::Unavailable(why)) => {
            return Ok(refused(&label, Some(args.mode()), why))
        }
        Err(models::ResolveError::PreflightRequired(why)) => {
            return Ok(Exit {
                code: 1,
                ..refused(&label, Some(args.mode()), why)
            })
        }
    };
    let writer_gateway_role = if args.agent {
        agent::ROLE
    } else {
        WRITER_GATEWAY_ROLE
    };
    let on_server = |p: &Pick| server.is_some() && p.provider == "codex";
    if !(on_server(&writer) && on_server(&reviewer)) {
        for name in [writer_gateway_role, REVIEWER_GATEWAY_ROLE] {
            let role = load_role(&cfg, name, &Overrides::default()).and_then(|role| {
                if name == agent::ROLE {
                    agent::check_writer_role(&role)
                } else {
                    Ok(())
                }
            });
            if let Err(e) = role {
                return Ok(refused(
                    &label,
                    Some(args.mode()),
                    format!("The gateway role {name} is unavailable for this package: {e}"),
                ));
            }
        }
    }
    let mut preview_origin = None;
    if let Some(url) = server
        .as_ref()
        .filter(|_| on_server(&writer) || on_server(&reviewer))
    {
        let url = if dry_run {
            let Some((endpoint, origin)) = preview_server(url) else {
                return Ok(refused(&label, Some(args.mode()), "The flow server named in flow.json (\"server\") needs an HTTP or HTTPS origin.".into()));
            };
            preview_origin = Some(origin);
            endpoint
        } else {
            url.clone()
        };
        let server = executor::server::Server::new(cfg.clone(), url.clone());
        if let Err(error) = server.preflight(&[WRITER_GATEWAY_ROLE, REVIEWER_GATEWAY_ROLE]) {
            let why = match &preview_origin {
                Some(origin) => error.0.replace(url.trim_end_matches('/'), origin),
                None => error.0,
            };
            return Ok(refused(&label, Some(args.mode()), why));
        }
    }
    let executors = if server.is_some() {
        "codex via server"
    } else {
        "codex only"
    };
    let id = match mode {
        StartMode::Child(id) => id.to_string(),
        _ => journal::new_run_id(),
    };
    let browser = match &args.browser {
        Some((variable, path)) => match gateway::pin_browser(variable, Path::new(path)) {
            Ok(pin) => pin,
            Err(why) => return Ok(refused(&label, Some(args.mode()), why)),
        },
        None => Value::Null,
    };
    let screening = json!({ "brief": "screened", "files": "screened", "agentWorkspace": args.agent.then_some("not screened") });
    let is_child = matches!(mode, StartMode::Child(_));
    let explicit = if dry_run {
        None
    } else {
        automatic_branch::explicit(&cfg.home, &args, &base, is_child)?
    };
    let scope = (!dry_run && explicit.is_none())
        .then(|| automatic_branch::Scope::new(&cfg.home, &git, &branch))
        .transpose()?;
    let admission_lock = scope
        .as_ref()
        .map(automatic_branch::Scope::lock)
        .transpose()?;
    let (admission, peers) = match &scope {
        Some(scope) => scope.decide(&git, &id)?,
        None => (explicit.unwrap_or(Value::Null), vec![]),
    };
    let grouped = admission["mode"] == "grouped";
    if grouped {
        // The pin carries effective args for readers of the immutable candidate.
        // The digest below preserves the identity of the original caller input.
        package_args["wave"] = json!(true);
        package_args["isolated"] = json!(true);
        let effective = package_args.as_object_mut().expect("parsed package args");
        for field in ["setup", "checks", "verify"] {
            effective.remove(field);
        }
        args = args::parse(&package_args).map_err(GatewayError)?;
    }
    let check_paths = checks::ProjectPaths::new(&cfg.home, &git)?;
    let (levels, mut verify_plan) =
        match verify::levels::Policy::admit(&git, &base, &seed, &args, &check_paths).and_then(
            |admitted| match admitted {
                Some((policy, plan)) => Ok((Some(policy), plan)),
                None if grouped && !git.exists_at(&base, verify::CONFIG)? => {
                    Ok((None, verify::Plan::legacy(&args)))
                }
                None => {
                    let trust = if grouped { &base } else { &seed };
                    verify::Plan::load(&git, trust, &args, &check_paths).map(|plan| (None, plan))
                }
            },
        ) {
            Ok(plan) => plan,
            Err(error) => return Ok(refused(&label, Some(args.mode()), error.0)),
        };
    if grouped {
        verify_plan.setup.clear();
    }
    if args.wave {
        verify_plan.verify.clear();
        verify_plan.full_local.clear();
        verify_plan.full_in_ci = false;
    }
    if !verify_plan.setup.is_empty()
        || !verify_plan.checks.is_empty()
        || !verify_plan.verify.is_empty()
        || !verify_plan.full_local.is_empty()
    {
        if let Err(error) = checks::preflight() {
            return Ok(refused(&label, Some(args.mode()), error.0));
        }
    }
    if let Err(error) = checks::preflight_tools(&verify_plan.project().tools) {
        return Ok(refused(&label, Some(args.mode()), error.0));
    }
    // A preview leaves the shared gate before creating the journal, launching a worker, or claiming the files.
    if dry_run {
        let dir = claims::claims_dir(&args.repo_norm);
        let conflicts = claims::preview_conflicts(&dir, &label, &id, &claim_keys(&args.files));
        if !conflicts.is_empty() {
            let mut exit = refused(&label, Some(args.mode()), claim_refusal(&dir, &conflicts));
            exit.result["conflicts"] = json!(conflicts);
            return Ok(exit);
        }
        let places = private_places(
            &cfg,
            &args,
            &journal::flows_dir(&cfg.home).join(&id),
            &check_paths,
            &browser,
        );
        let prompt = preview_writer_prompt(
            &args,
            &verify_plan,
            &id,
            &browser,
            &git,
            &seed,
            &brief,
            &history,
            &places,
        )?;
        return Ok(Exit {
            code: 0,
            result: json!({
                "dryRun": true, "label": args.label, "repo": args.repo, "branch": branch, "base": base,
                "files": args.files, "protected": args.protected_paths(), "allowCheckChanges": args.allow_check_changes_display,
                "models": {
                    (args.writer_role()): preview_pick(&writer, preview_origin.as_deref()),
                    "reviewer": preview_pick(&reviewer, preview_origin.as_deref()),
                },
                "prompt": prompt, "screening": screening, "checks": verify_plan.checks, "verify": verify_plan.verify,
                "budget": { "rounds": args.rounds, "fixes": args.fixes, "continuations": args.continuations },
            }),
        });
    }
    let mut inputs = json!({ "args": package_args, "brief": args.brief, "briefSha256": sha256_hex(&brief), "reviewMd": review_md.is_some() });
    if let Some(receipts) = allowances {
        inputs["allowInputLines"] = json!(receipts);
    }
    if inputs.get("allowInputLines").is_some() || grouped {
        inputs["argsSha256"] = json!(args_digest(raw));
    }
    let mut run = json!({
        "runId": id, "workflow": WORKFLOW, "version": VERSION, "mode": args.mode(), "patchSchema": 2,
        "release": env!("CARGO_PKG_VERSION"), "createdAt": iso(),
        "repo": args.repo, "base": base, "branch": branch, "isolated": args.isolated,
        "seed": seed, "history": history, "priorWriters": prior_writers,
        "screening": screening,
        "branchAdmission": admission,
        "inputs": inputs,
        "pair": { (args.writer_role()): writer.to_json(), "reviewer": reviewer.to_json(), "skipped": skipped },
        "verificationMode": if levels.is_some() { verify::levels::MODE } else { "legacy" },
        "verificationPlan": verify_plan.to_json(), "reviewContext": args.review_context, "browser": browser,
        "policy": { "rounds": args.rounds, "fixes": args.fixes, "protected": args::BUILTIN_PROTECTED,
            "protect": args.protect, "allowCheckChanges": args.allow_check_changes, "extendClaim": args.extend_claim,
            "checkTimeoutMin": args.check_timeout_min, "continuations": args.continuations,
            "executors": executors, "checksEnvironment": "exported candidate tree, reduced environment" },
    });
    if let Some(policy) = levels {
        run["verificationPolicy"] = policy.pin();
    }
    let mut journal = Journal::create(&cfg.home, &id, &run)?;
    if is_child {
        cut("code-package context");
    }
    journal.write_text("brief.md", &brief)?;
    if let Some(text) = &review_md {
        journal.write_text("REVIEW.base.md", text)?;
    }
    if is_child {
        journal.write_text("initialized", "1\n")?;
    }
    if let Some(scope) = &scope {
        scope.record_overlap(peers)?;
    }
    eprintln!(
        "zodchi flow: package {id} admission is {} ({})",
        admission["mode"].as_str().unwrap_or_default(),
        admission["reason"].as_str().unwrap_or_default()
    );
    if let StartMode::Detached(launch) = mode {
        let mut exit = launch(&journal, &id)?;
        exit.result["branchAdmission"] = admission;
        return Ok(exit);
    }
    let lock = journal.lock()?;
    drop(admission_lock);
    journal.load()?;
    if let Some(result) = journal.read_value("result.json") {
        return Ok(exit_of(result));
    }
    let home = cfg.home.clone();
    let machine = Run::new(id.clone(), args, cfg, git, journal, &run, brief, review_md)?;
    let exit = machine.machine();
    drop(lock);
    automatic_branch::finish(&home, &run, &id, exit?)
}

fn restore_child_context(journal: &Journal, run: &Value, git: &Git, id: &str) -> Result<()> {
    let inputs = &run["inputs"];
    let brief_path = inputs["brief"]
        .as_str()
        .ok_or_else(|| GatewayError(format!("Run {id} has no brief path in its run.json.")))?;
    let brief_problem = || {
        format!("The brief of run {id} ({brief_path}) has changed or gone missing since the run started")
    };
    let brief = std::fs::read_to_string(brief_path)
        .map_err(|error| GatewayError(format!("{} ({error}).", brief_problem())))?;
    if inputs["briefSha256"] != sha256_hex(&brief) {
        return fail(format!("{}.", brief_problem()));
    }
    let review_md = if inputs["reviewMd"] == json!(true) {
        let base = run["base"]
            .as_str()
            .filter(|base| !base.is_empty())
            .ok_or_else(|| {
                GatewayError(format!(
                    "Run {id} has no base commit for REVIEW.md in its run.json."
                ))
            })?;
        let cannot_read = |reason: &str| {
            GatewayError(format!(
                "The base REVIEW.md of run {id} in commit {base} ({}) cannot be read ({reason}).",
                git.root.display(),
            ))
        };
        let bytes = git
            .show(base, "REVIEW.md")
            .map_err(|error| cannot_read(&error.0))?
            .ok_or_else(|| cannot_read("no regular REVIEW.md in the commit"))?;
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else {
        None
    };

    journal.write_text("brief.md", &brief)?;
    if let Some(text) = &review_md {
        journal.write_text("REVIEW.base.md", text)?;
    }
    journal.write_text("initialized", "1\n")?;
    Ok(())
}

/// Resumes a run from its journal. `args`, when given, must be the arguments the run started with; `rerun` names the
/// step the run stopped at, to run it again under a new key.
pub fn resume(id: &str, given: Option<&Value>, rerun: Option<&str>) -> Result<Exit> {
    let home = Config::new(None).map(|c| c.home)?;
    let (mut journal, run) = Journal::open(&home, id)?;
    if run["workflow"] != json!(WORKFLOW) || run["version"] != json!(VERSION) {
        return Err(GatewayError(format!(
            "Run {id} is {} v{}; this engine runs {WORKFLOW} v{VERSION}.",
            run["workflow"], run["version"]
        )));
    }
    let raw = run["inputs"]["args"].clone();
    if let Some(g) = given {
        if !args_match(&run["inputs"], g) {
            return Err(GatewayError(format!("The args differ from those run {id} started with; resume without --args, or start a new run.")));
        }
    }
    let lock = journal.lock()?;
    journal.load()?;
    // The repository is the one the run pinned (an absolute path), whatever folder the resume is started from.
    let mut pinned = raw.clone();
    let Some(repo) = run["repo"]
        .as_str()
        .filter(|r| std::path::Path::new(r).is_absolute())
    else {
        return Err(GatewayError(format!(
            "Run {id} has no absolute repository in its run.json."
        )));
    };
    pinned["repo"] = json!(repo);
    let args = args::parse(&pinned).map_err(GatewayError)?;
    if let Some(done) = journal.read_value("result.json") {
        if rerun.is_some() {
            return Err(GatewayError(format!(
                "Run {id} has finished; there is nothing to run again."
            )));
        }
        let exit = finish_result(&mut journal, &args, id, done);
        drop(lock);
        return automatic_branch::finish(&home, &run, id, exit?);
    }
    if let Some(step) = rerun {
        let last = journal.last_event().cloned().unwrap_or(Value::Null);
        if last["kind"] != json!("stop") || last["step"] != json!(step) {
            return Err(GatewayError(format!(
                "--rerun names the step the run stopped at ({}); {step:?} is not it.",
                last["step"]
                    .as_str()
                    .unwrap_or("none: the run did not stop at a step")
            )));
        }
        if journal.events().iter().any(|event| {
            event["kind"] == "intent"
                && event["step"] == step
                && event["expertAnswerSeq"].is_number()
        }) {
            return Err(GatewayError(format!("An expert request already exists for {step}; resume without --rerun to reconcile it.")));
        }
        journal.append(json!({ "kind": "rerun", "step": step }))?;
    }
    let repo = PathBuf::from(&args.repo);
    let cfg = Config::new(Some(&repo))?;
    let git = Git::new(&repo);
    let brief_file = journal.file("brief.md");
    let missing = |path: &Path| {
        std::fs::symlink_metadata(path)
            .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    };
    // A child can be cut after the journal was created, before it wrote its context.
    if journal.events().is_empty() && missing(&brief_file) && missing(&journal.file("initialized"))
    {
        restore_child_context(&journal, &run, &git, id)?;
    }
    let brief = std::fs::read_to_string(&brief_file).map_err(|e| {
        GatewayError(format!(
            "The brief of run {id} ({}) cannot be read: {e}",
            brief_file.display()
        ))
    })?;
    let review_md = if run["inputs"]["reviewMd"] == json!(true) {
        let file = journal.file("REVIEW.base.md");
        Some(std::fs::read_to_string(&file).map_err(|e| GatewayError(format!("The base REVIEW.md of run {id} ({}) cannot be read: {e}; the review would lose the owner's criteria.", file.display())))?)
    } else {
        None
    };
    let r = Run::new(
        id.to_string(),
        args,
        cfg,
        git,
        journal,
        &run,
        brief,
        review_md,
    )?;
    let exit = r.machine();
    drop(lock);
    automatic_branch::finish(&home, &run, id, exit?)
}

// ------------------------------------------------------------------------------------------------- the machine

impl Run {
    #[allow(clippy::too_many_arguments)]
    fn new(
        id: String,
        mut args: Args,
        cfg: Config,
        git: Git,
        journal: Journal,
        run: &Value,
        brief: String,
        review_md: Option<String>,
    ) -> Result<Run> {
        args.allow_owner_check_changes(journal.events());
        let base = run["base"].as_str().unwrap_or("").to_string();
        let seed = run["seed"].as_str().unwrap_or(&base).to_string();
        let history = run["history"].clone();
        let writer = Pick::from_json(&run["pair"][args.writer_role()]);
        let reviewer = Pick::from_json(&run["pair"]["reviewer"]);
        let mut out = Map::new();
        out.insert("label".into(), json!(args.label));
        out.insert("mode".into(), json!(args.mode()));
        out.insert("workflow".into(), json!(WORKFLOW));
        out.insert("version".into(), json!(VERSION));
        out.insert("runId".into(), json!(id));
        out.insert("journal".into(), json!(journal.dir.display().to_string()));
        out.insert("base".into(), json!(base));
        if let Some(screening) = run.get("screening") {
            out.insert("screening".into(), screening.clone());
        }
        if let Some(admission) = run.get("branchAdmission") {
            out.insert("branchAdmission".into(), admission.clone());
        }
        if let Some(source) = &args.source_run {
            out.insert("sourceRun".into(), json!(source));
            out.insert("seed".into(), json!(seed));
        }
        out.insert("models".into(), json!({ (args.writer_role()): writer.to_json(), models::REVIEWER_ROLE: reviewer.to_json() }));
        out.insert("skipped".into(), run["pair"]["skipped"].clone());
        out.insert("rounds".into(), json!([]));
        out.insert("openFindings".into(), json!([]));
        out.insert("verifiedBy".into(), json!("none"));
        let check_paths = checks::ProjectPaths::new(&cfg.home, &git)?;
        let (levels, verify_plan) =
            match verify::levels::Policy::from_run(&git, &base, &seed, run, &args, &check_paths)? {
                Some((policy, plan)) => (Some(policy), plan),
                None => (None, verify::Plan::from_run(run, &args)?),
            };
        let (git, project, branch) = if args.isolated {
            let stage = candidate_workspace(&cfg.home, &id);
            out.insert("workspace".into(), json!(stage));
            out.insert("targetBranch".into(), run["branch"].clone());
            (Git::new(&stage), Some(git), candidate::BRANCH.to_string())
        } else {
            (git, None, run["branch"].as_str().unwrap_or("").to_string())
        };
        let allowed_input_digests = match run["inputs"].get("allowInputLines") {
            Some(value) => input_allowance_digests(value.as_array().ok_or_else(|| {
                GatewayError("The journal has invalid input line allowances.".into())
            })?)?,
            None => HashSet::new(),
        };
        Ok(Run {
            claims_dir: claims::claims_dir(&args.repo_norm),
            claimed: args.files.clone(),
            head: seed.clone(),
            branch,
            patch_schema: if run["patchSchema"] == json!(2) {
                PATCH_SCHEMA_V2
            } else {
                PATCH_SCHEMA_V1
            },
            verify_plan,
            levels,
            check_paths,
            allowed_input_digests,
            browser: run["browser"].clone(),
            id,
            args,
            cfg,
            git,
            project,
            journal,
            base,
            seed,
            history,
            brief,
            review_md,
            writer,
            reviewer,
            out,
            review_number: 0,
            gaps: vec![],
            keep_claim: false,
            claim_status: "stopped",
            questions: vec![],
            changed: vec![],
            exec: vec![],
            step: "gate".into(),
        })
    }

    fn machine(mut self) -> Result<Exit> {
        self.step = "claim".into();
        let conflicts = match self.claim() {
            Ok(c) => c,
            Err(e) => {
                self.halt_infra("claim", "infrastructure at claim".to_string(), e.0);
                return Ok(exit_of(Value::Object(self.out)));
            }
        };
        if !conflicts.is_empty() {
            self.out.insert("conflicts".into(), json!(conflicts));
            add_refusal(
                &mut self.out,
                Some(self.args.mode()),
                claim_refusal(&self.claims_dir, &conflicts),
            );
            return self.finish(false);
        }
        if let Some(project) = &self.project {
            let prepared = if !self.git.root.exists()
                && self
                    .journal
                    .events()
                    .iter()
                    .any(|e| e["effect"] == "apply patch")
            {
                fail("The private checkout is missing. Recover it before continuing this run.")
            } else {
                candidate::prepare(project, &self.git, &self.seed)
            };
            if self.infra("private checkout", prepared).is_err() {
                return self.finish(false);
            }
        }
        // A halt has written its reason into the result already.
        let _ = self.body();
        let keep = self.keep_claim;
        self.finish(!keep)
    }

    /// Writes the result and then closes the claim (unless the run stops to be resumed). The result and the intent to
    /// close are in the journal before the claim changes, so a resume after a cut there returns the result and closes
    /// the claim, instead of reading its own closed claim as a conflict.
    fn finish(mut self, close: bool) -> Result<Exit> {
        if !self.keep_claim {
            accept_writer_jobs(&self.cfg, &self.journal, self.journal.events(), None)?;
        }
        let receipts: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "writer turn receipt")
            .cloned()
            .collect();
        if !receipts.is_empty() {
            self.out.insert("writerTurns".into(), json!(receipts));
        }
        let warnings: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "writer turn warning")
            .cloned()
            .collect();
        if !warnings.is_empty() {
            self.out
                .insert("writerTurnWarnings".into(), json!(warnings));
        }
        if let Some(budget) = self.args.budget() {
            self.out
                .insert("budget".into(), budget.report(self.journal.events()));
        }
        let events = self.journal.events();
        if let Some(saved) = journal::saved_write(events) {
            self.out.insert("savedWrite".into(), saved.clone());
        }
        if let Some(credits) = gateway::credits_report(events, None) {
            self.out.insert("credits".into(), credits);
            if let Some(Value::Array(rounds)) = self.out.get_mut("rounds") {
                for round in rounds {
                    if let Some(credits) = round["n"]
                        .as_u64()
                        .and_then(|n| gateway::credits_report(events, Some(n)))
                    {
                        round["credits"] = credits;
                    }
                }
            }
        }
        let open = self.out["openFindings"]
            .as_array()
            .map(|a| a.len())
            .unwrap_or(0);
        if open > 0 && !self.out.contains_key("next") {
            self.out.insert("next".into(), json!(format!("The last review left {open} finding(s) open (openFindings): close them with the writer, or decide on them.")));
        }
        if self.keep_claim {
            return Ok(exit_of(Value::Object(self.out)));
        }
        self.pin_replacement_writers()?;
        // The intent first: a cut before the saved result runs the machine again from the journal with the claim
        // still open; a cut after it finds both.
        let result = Value::Object(self.out);
        self.journal
            .append(json!({ "kind": "closing", "close": close, "status": self.claim_status }))?;
        self.journal.write_value("result.json", &result)?;
        cut("result");
        finish_result(&mut self.journal, &self.args, &self.id, result)
    }

    fn pin_replacement_writers(&self) -> Result<()> {
        if !self.args.agent {
            return Ok(());
        }
        let replacements: HashSet<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "intent" && event["role"] == agent::ROLE)
            .filter_map(|event| {
                event["model"]
                    .as_str()
                    .filter(|model| *model != self.writer.model.as_str())
            })
            .collect();
        if replacements.is_empty() {
            return Ok(());
        }
        // A successor must keep its reviewer independent of everyone who could have edited its seed.
        // Preserve the pinned pair for replay and include the other authors in the existing provenance list.
        let mut run = self
            .journal
            .read_value("run.json")
            .ok_or_else(|| GatewayError("The run pin is missing.".into()))?;
        let mut authors = strings(&run["priorWriters"]);
        let mut replacements: Vec<_> = replacements.into_iter().collect();
        replacements.sort_unstable();
        for model in replacements {
            let name = format!("codex/{model}");
            if !authors.contains(&name) {
                authors.push(name);
            }
        }
        run["priorWriters"] = json!(authors);
        self.journal.write_value("run.json", &run)?;
        Ok(())
    }

    fn claim(&mut self) -> Result<Vec<String>> {
        let keys = claim_keys(&self.claimed);
        if let Some(done) = self.done("claim") {
            let conflicts = strings(&done["conflicts"]);
            if conflicts.is_empty()
                && !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys)
            {
                return Ok(vec![format!("{}: the claim is no longer the open claim of run {} (it was closed or taken over meanwhile)", self.args.label, self.id)]);
            }
            return Ok(conflicts);
        }
        let conflicts = claims::open(
            &self.claims_dir,
            &self.args.label,
            &self.id,
            &keys,
            &self.args.brief,
            &self.base,
        )?;
        self.record_done("claim", 0, json!({ "conflicts": conflicts, "file": claims::file(&self.claims_dir, &self.args.label).display().to_string() }))?;
        Ok(conflicts)
    }

    fn body(&mut self) -> Step<()> {
        if self.args.fixes > 3
            && !self
                .journal
                .events()
                .iter()
                .any(|event| event["kind"] == "check fix limit clamped")
        {
            let recorded = self.journal.append(json!({ "kind": "check fix limit clamped", "configuredFixes": self.args.fixes, "effectiveFixes": 3 }));
            self.infra("check fix limit", recorded)?;
        }
        let write = WRITE.to_string();
        let patch = self.writer_turn("write", 0, &write, vec![], vec![], None)?;
        self.out.insert("write".into(), json!({
            "done": patch.status == "done", "summary": patch.summary, "changed": [], "unverified": patch.unverified, "questions": patch.questions,
        }));
        if patch.status != "done" {
            return self.stop_blocked("write", 0, &patch);
        }
        self.apply_step("apply write", 0, &patch)?;
        self.set_changed();
        let mut summary = patch.summary.clone();
        let mut unverified = patch.unverified.clone();
        for n in 1..=self.args.rounds.saturating_add(1) {
            let mut privacy_cycle = 0;
            let (checks, verification, receipt, reviewed) = loop {
                let checks = self.checked(n, privacy_cycle)?;
                if let Some(integration) = checks.get("integration") {
                    self.out
                        .insert("integrationVerification".into(), integration.clone());
                }
                let evidence: Vec<Value> =
                    checks["evidence"].as_array().cloned().unwrap_or_default();
                if checks["ok"] != json!(true) {
                    if let (Some(project), Some(tree)) = (&self.project, checks["tree"].as_str()) {
                        let pin = candidate::pin(
                            project,
                            &self.git,
                            &self.id,
                            n,
                            &self.base,
                            tree,
                            &self.args.label,
                        );
                        let retained = self.infra("pin candidate", pin)?;
                        self.out.insert("candidate".into(), retained);
                    }
                    let first = evidence
                        .iter()
                        .find(|e| e["exitCode"] != json!(0))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let verification = json!({ "verifiedBy": "none", "evidence": evidence, "note": format!("not verified by running: the checks of round {n} failed"), "stamp": "Verified: none" });
                    self.push_round(json!({ "n": n, "checks": checks }));
                    self.out.insert("verifiedBy".into(), json!("none"));
                    self.out.insert("verification".into(), verification);
                    let failed = format!(
                        "{} exit {}",
                        first["source"].as_str().unwrap_or("?"),
                        if first["exitCode"].is_null() {
                            "none".to_string()
                        } else {
                            first["exitCode"].to_string()
                        }
                    );
                    self.out.insert(
                        "stoppedAt".into(),
                        json!(if checks["noProgress"] == true {
                            format!("checks (same failure on unchanged candidate: {failed})")
                        } else {
                            format!("checks ({failed})")
                        }),
                    );
                    let repository = self.project.as_ref().unwrap_or(&self.git);
                    let recovery = if let Some(reference) = self
                        .out
                        .get("candidate")
                        .and_then(|candidate| candidate["ref"].as_str())
                    {
                        format!("It is retained at ref {reference}.")
                    } else {
                        "This tree is unreferenced; recover it promptly with git commit-tree before garbage collection.".to_string()
                    };
                    self.out.insert("next".into(), json!(format!("The checks failed after the change and the writer's fixes ({}): see the logs in verification.evidence. Nothing of round {n} was committed. The last checked candidate is tree {} in the object store of repository {}. {recovery} Or decide that the check is flaky (args.allowCheckChanges).", failed, checks["tree"].as_str().unwrap_or("unknown"), repository.root.display())));
                    return Err(Halt);
                }
                let verification = verification(&checks, &self.verify_plan, self.args.wave);
                self.out
                    .insert("verifiedBy".into(), verification["verifiedBy"].clone());
                self.out.insert("verification".into(), verification.clone());
                let mut receipt = self.commit(
                    n,
                    privacy_cycle,
                    &checks,
                    verification["stamp"].as_str().unwrap_or("Verified: none"),
                )?;
                let reviewed = if let Some(project) = &self.project {
                    let tree = checks["tree"].as_str().expect("checked tree");
                    let pin_id = if privacy_cycle == 0 {
                        self.id.clone()
                    } else {
                        format!("{}/privacy-{n}-{privacy_cycle}", self.id)
                    };
                    let pin = candidate::pin(
                        project,
                        &self.git,
                        &pin_id,
                        n,
                        &self.base,
                        tree,
                        &self.args.label,
                    );
                    let pinned = self.infra("pin candidate", pin)?;
                    let commit = pinned["commit"]
                        .as_str()
                        .expect("pinned commit")
                        .to_string();
                    receipt = json!({ "commit": commit, "tree": tree, "parent": self.base, "staging": receipt });
                    self.out.insert("candidate".into(), pinned);
                    commit
                } else {
                    self.head.clone()
                };
                let tree = checks["tree"].as_str().expect("checked tree");
                match self.privacy_choice(n, privacy_cycle, &reviewed, tree)? {
                    None => break (checks, verification, receipt, reviewed),
                    Some(lines) => {
                        let step = format!("privacy revise {n}.{privacy_cycle}");
                        let locations = lines
                            .iter()
                            .map(|line| {
                                format!(
                                    "{}:{}",
                                    line["file"].as_str().unwrap_or(""),
                                    line["line"].as_u64().unwrap_or(0)
                                )
                            })
                            .collect::<Vec<_>>()
                            .join("\n");
                        let instruction = format!("The owner requested a correction at these candidate locations. Remove or replace the withheld lines; do not ask to see them. Preserve all other withheld lines.\n{locations}");
                        let mut fix = self.writer_turn(
                            &step,
                            n,
                            PRIVACY_REVISION,
                            vec![("failures", instruction)],
                            vec![],
                            Some(tree),
                        )?;
                        if fix.status != "done" {
                            return self.stop_blocked(&step, n, &fix);
                        }
                        let restored =
                            self.restore_privacy_placeholders(&reviewed, &lines, &mut fix);
                        self.infra(&step, restored)?;
                        self.apply_step(&format!("apply {step}"), n, &fix)?;
                        self.set_changed();
                        privacy_cycle = privacy_cycle.saturating_add(1);
                    }
                }
            };
            let RoundVerdict {
                review,
                findings,
                important,
                mut verdict,
            } = self.review_round(&ReviewRound {
                n,
                candidate: &reviewed,
                summary: &summary,
                unverified: &unverified,
                verification: &verification,
                checks: &checks,
                commit: &receipt,
            })?;
            let word = review["verdict"].as_str().unwrap_or("");
            let mut accepted_open = false;
            if self.gaps.iter().all(|gap| gap.state != GapState::Open)
                && (word != "blocked" || self.gaps.iter().all(|gap| gap.state != GapState::Finding))
                && verdict == "changes_requested"
                && n < self.args.rounds
                && (continued_before_round(self.journal.events(), n)
                    || (word != "blocked" && not_converging(self.journal.events(), n)))
            {
                match self.convergence_reply(n)?.as_str() {
                    "accept" => {
                        verdict = "approved";
                        accepted_open = true;
                        self.out.insert("verdict".into(), json!("approved"));
                        self.out.insert("ownerDecision".into(), json!("accept"));
                    }
                    "close" => {
                        self.out.insert("ownerDecision".into(), json!("close"));
                        self.out.insert("stoppedAt".into(), json!(NOT_CONVERGING));
                        return Err(Halt);
                    }
                    _ => {}
                }
            }
            let (effective, action) =
                review_round_action(n, self.args.rounds, word, verdict, self.journal.events());
            if effective != verdict {
                self.out.insert("verdict".into(), json!(effective));
                if let Some(round) = self
                    .out
                    .get_mut("rounds")
                    .and_then(Value::as_array_mut)
                    .and_then(|rounds| rounds.last_mut())
                {
                    round["verdict"] = json!(effective);
                }
            }
            let mut expert_answer = None;
            let approved = match action {
                ReviewAction::Wait { expert_used } => {
                    return self.wait_round_limit(n, &review, expert_used);
                }
                ReviewAction::Accept => {
                    accepted_open = true;
                    self.out.insert("verdict".into(), json!("approved"));
                    self.out.insert("ownerDecision".into(), json!("accept"));
                    self.out.insert(
                        "acceptedFindings".into(),
                        json!(open_important(&findings_ledger(self.journal.events()))),
                    );
                    true
                }
                ReviewAction::Expert { role, answer } => {
                    expert_answer = Some((role, answer.clone()));
                    false
                }
                ReviewAction::Approve => true,
                ReviewAction::CloseFindings => false,
                ReviewAction::Stop(reason) => {
                    self.out.insert("stoppedAt".into(), json!(reason));
                    self.out.insert("question".into(), json!(format!("The reviewer could not approve or name what to change ({word}): {} See {}.", review["summary"].as_str().unwrap_or(""), review["reviewFile"].as_str().unwrap_or(""))));
                    return Err(Halt);
                }
            };
            if approved {
                if self.verify_plan.full_in_ci {
                    self.out
                        .insert("fullVerification".into(), json!({ "status": "pending_ci" }));
                }
                if !self.verify_plan.full_local.is_empty() {
                    let tree = checks["tree"].as_str().expect("checked tree");
                    let full = self.run_checks("verify full", n, Some(tree))?;
                    let passed = full["ok"] == json!(true);
                    self.out.insert("fullVerification".into(), json!({ "status": if passed { "passed" } else { "failed" }, "evidence": full["evidence"], "tree": tree }));
                    if !passed {
                        self.out.insert("verdict".into(), json!("blocked"));
                        self.out.insert("stoppedAt".into(), json!("verify full"));
                        self.out.insert("next".into(), json!("Review the full verification evidence. The checked commit remains local."));
                        return Err(Halt);
                    }
                }
                self.out.insert("approved".into(), json!(true));
                self.claim_status = "done";
                let mut deferred: Vec<Value> = findings_ledger(self.journal.events())
                    .iter()
                    .filter(|entry| {
                        entry["deferred"] == true
                            && entry["history"].as_array().and_then(|h| h.last())
                                .is_some_and(|h| h["state"] != "closed")
                    })
                    .map(|entry| json!({
                        "id": entry["id"], "severity": entry["severity"], "firstRound": entry["firstRound"],
                        "finding": finding_text(&entry["finding"], severity(entry["severity"].as_str().unwrap_or(""))),
                    }))
                    .collect();
                if !deferred.is_empty() {
                    let scrubber = Scrubber::new(&self.cfg);
                    let scrubber = self.infra("review findings", scrubber)?;
                    let places = self.private_places();
                    for entry in &mut deferred {
                        scrubber.value(entry, &places);
                    }
                    self.out.insert("deferredFindings".into(), json!(deferred));
                }
                if accepted_open {
                    self.out.insert("next".into(), json!("The owner accepted the isolated candidate with its open important findings."));
                } else if !findings.is_empty() {
                    self.out.insert("next".into(), json!(format!("Approved with {} open finding(s) in openFindings (none is important): read them and decide, or close them in a new package.", findings.len())));
                }
                if self.out.contains_key("deferredFindings") {
                    let follow_up = "Deferred findings were not fixed by this run; start a new package for them or obtain the owner's acceptance.";
                    let next = self
                        .out
                        .get("next")
                        .and_then(Value::as_str)
                        .map(|next| format!("{next} {follow_up}"))
                        .unwrap_or_else(|| follow_up.to_string());
                    self.out.insert("next".into(), json!(next));
                }
                if self.args.isolated
                    && self
                        .out
                        .get("branchAdmission")
                        .is_none_or(|pin| pin["mode"] != "grouped")
                {
                    self.out.insert("application".into(), json!({ "status": "pending", "command": format!("zodchi flow apply {}", self.id) }));
                }
                return Ok(());
            }
            let step = if expert_answer.is_some() {
                "expert round".to_string()
            } else {
                format!("close {n}")
            };
            let review_number = self.review_number;
            let mut vars = vec![
                ("round", review_number.to_string()),
                (
                    "findings",
                    important
                        .iter()
                        .map(|f| format!("- {f}"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
            ];
            let review_file =
                std::fs::read(review["reviewFile"].as_str().unwrap_or("")).unwrap_or_default();
            let mut attachments = vec![(format!("review-{review_number}.json"), review_file)];
            let original_writer = self.writer.clone();
            if let Some((role, answer)) = &expert_answer {
                let pick = Pick::from_json(&answer["expertModel"]);
                self.out.insert(
                    "expertRound".into(),
                    json!({ "used": true, "role": role, "model": pick.to_json() }),
                );
                self.writer = pick;
                let open = open_important(&findings_ledger(self.journal.events()));
                let mut context =
                    format!("Open important findings and their history: {}", json!(open));
                if let Some(direction) = answer["expertDirection"].as_str() {
                    context.push_str(&format!("\nOwner direction: {direction}"));
                }
                if let Some((_, findings)) = vars.iter_mut().find(|(key, _)| *key == "findings") {
                    findings.push_str("\n\n");
                    findings.push_str(&context);
                }
                let scrubber = Scrubber::new(&self.cfg);
                let scrubber = self.infra(&step, scrubber)?;
                let material = self.review_material(&reviewed, &scrubber, &self.private_places());
                let (diff, _, mut omissions, choices) = self.infra(&step, material)?;
                omissions.extend(choices.iter().map(privacy_line_description));
                if !omissions.is_empty() {
                    return self.stop_screening(
                        &step,
                        "The candidate diff contains material that would be withheld",
                        &omissions,
                    );
                }
                attachments.push(("change.diff".into(), diff.into_bytes()));
            }
            let fix_result = self.writer_turn(&step, n, CLOSE, vars, attachments, None);
            self.writer = original_writer;
            let fix = fix_result?;
            if expert_answer.is_some() {
                let mut writers = vec![self.out["expertRound"]["model"].clone()];
                for resumed in self.journal.events().iter().filter(|event| {
                    event["kind"] == "writer resumed" && event["writerStep"] == step
                }) {
                    if !writers.contains(&resumed["writer"]) {
                        writers.push(resumed["writer"].clone());
                    }
                }
                if writers.len() > 1 {
                    self.out.get_mut("expertRound").expect("expert round")["model"] =
                        writers.last().expect("expert writer").clone();
                    self.out.get_mut("expertRound").expect("expert round")["models"] =
                        json!(writers);
                }
            }
            if fix.status != "done" {
                return self.stop_blocked(&step, n, &fix);
            }
            self.apply_step(&format!("apply {step}"), n, &fix)?;
            self.set_changed();
            summary = format!("{summary} | round {n} fixes: {}", fix.summary);
            if !fix.unverified.is_empty() {
                unverified = fix.unverified.clone();
            }
            if let Some(w) = self.out.get_mut("write") {
                w["summary"] = json!(summary);
                w["unverified"] = json!(unverified);
            }
        }
        Ok(())
    }

    fn wait_round_limit(&mut self, round: u32, review: &Value, used: bool) -> Step<()> {
        let step = format!(
            "stop rule: {} review rounds without approval",
            self.args.rounds
        );
        let open = open_important(&findings_ledger(self.journal.events()));
        let prior = self
            .journal
            .events()
            .iter()
            .rev()
            .find(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == REVIEW_ROUND_LIMIT
                    && event["round"] == round
            })
            .cloned();
        let (model, model_note) = if used {
            (Value::Null, "The expert round was used.".to_string())
        } else if let Some(waiting) = &prior {
            (
                waiting["expertModel"].clone(),
                waiting["modelNote"].as_str().unwrap_or("").to_string(),
            )
        } else {
            let run = self.journal.read_value("run.json").unwrap_or(Value::Null);
            match expert_pick(&self.cfg, &run, None) {
                Ok(pick) => (pick.to_json(), format!("Proposed expert: hardWriter {} {} {}.", pick.provider, pick.model, pick.effort)),
                Err(why) => (Value::Null, format!("No proposed hardWriter model is available: {why}. Specify model in the answer.")),
            }
        };
        let mut choices = String::new();
        for option in round_limit_options(used, self.args.isolated) {
            choices.push_str(option);
            choices.push_str(if option == "accept" { " or " } else { ", " });
        }
        choices.push_str("the close command");
        let question = if used {
            let raw = self
                .journal
                .read_value(&format!("reviews/review-{}.json", self.review_number))
                .unwrap_or(Value::Null);
            format!("After {} ordinary rounds, {model_note} Expert review verdict: {}. Summary: {}. Not verified: {}. Open important findings and history: {}. Choose {choices}.", self.args.rounds, review["verdict"].as_str().unwrap_or(""), review["summary"].as_str().unwrap_or(""), raw["notVerified"], json!(open))
        } else {
            format!("After {} review rounds, open important findings and history: {}. {model_note} Choose {choices}.", self.args.rounds, json!(open))
        };
        if !self.journal.last_event().is_some_and(|event| {
            event["kind"] == "waiting"
                && event["reason"] == REVIEW_ROUND_LIMIT
                && event["round"] == round
        }) {
            let attempt = self.attempt(&step);
            let record = self.journal.append(json!({ "kind": "waiting", "step": step, "round": round,
                "attempt": attempt, "reason": REVIEW_ROUND_LIMIT, "question": question,
                "findings": open, "expertUsed": used, "expertModel": model, "modelNote": model_note }));
            self.infra(&step, record)?;
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out
            .insert("stoppedAt".into(), json!(REVIEW_ROUND_LIMIT));
        self.out.insert("question".into(), json!(question));
        self.out.insert(
            "next".into(),
            json!(format!(
                "Use zodchi flow reply {} --file <text>, then resume, or close the run.",
                self.id
            )),
        );
        self.keep_claim = true;
        Err(Halt)
    }

    fn convergence_reply(&mut self, round: u32) -> Step<String> {
        let step = format!("{NOT_CONVERGING} {round}");
        if let Some(answer) = self
            .journal
            .events()
            .iter()
            .rev()
            .find(|event| event["kind"] == "rerun" && event["step"] == step)
            .and_then(|event| event["ownerAnswer"].as_str())
            .map(String::from)
        {
            return Ok(answer);
        }
        let open = open_important(&findings_ledger(self.journal.events()));
        let question = format!("Open important findings and history: {}. Reply with accept (isolated candidate only), continue (one more round), or close.", json!(open));
        if !self
            .journal
            .last_event()
            .is_some_and(|event| event["kind"] == "waiting" && event["step"] == step)
        {
            let attempt = self.attempt(&step);
            let record =
                self.journal
                    .append(json!({ "kind": "waiting", "step": step, "round": round,
                "attempt": attempt, "reason": NOT_CONVERGING, "question": question,
                "findings": open, "options": ["accept", "continue", "close"] }));
            self.infra(&step, record)?;
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("stoppedAt".into(), json!(NOT_CONVERGING));
        self.out.insert("question".into(), json!(question));
        self.out.insert(
            "next".into(),
            json!(format!(
                "Use zodchi flow reply {} --file <text>, then resume.",
                self.id
            )),
        );
        self.keep_claim = true;
        Err(Halt)
    }

    fn stop_blocked<T>(&mut self, step: &str, round: u32, patch: &Patch) -> Step<T> {
        self.out.insert(
            "stoppedAt".into(),
            json!(if step == "write" {
                "write".to_string()
            } else {
                step.split(' ').next().unwrap_or(step).to_string()
            }),
        );
        let q = if patch.questions.is_empty() {
            patch.summary.clone()
        } else {
            patch.questions.join(" | ")
        };
        self.out.insert("question".into(), json!(q));
        if self.args.agent {
            let checks = self
                .journal
                .events()
                .iter()
                .filter(|event| {
                    event["kind"] == "done"
                        && event["step"] == self.step
                        && event["attempt"].as_u64() == Some(u64::from(self.attempt(&self.step)))
                })
                .flat_map(|event| event["result"]["checks"].as_array().into_iter().flatten())
                .filter(|check| check["exitCode"].as_i64().is_some_and(|code| code != 0));
            for check in checks {
                let result = check["result"].as_str().unwrap_or("");
                let hint = if result.contains("ERR_MODULE_NOT_FOUND") {
                    Some("A recorded writer check reported ERR_MODULE_NOT_FOUND. Install the project's Node dependencies using its configured setup, then reply to the blocked writer before resuming, or use the candidate acceptance runner.")
                } else if result.lines().any(|line| {
                    line.split_once("browserType.launch:")
                        .is_some_and(|(_, diagnostic)| {
                            diagnostic
                                .trim_start()
                                .starts_with("Executable doesn't exist at ")
                        })
                }) {
                    Some("A recorded writer check reports a missing browser executable. Restore the configured executable, then reply to the blocked writer before resuming, or use the candidate acceptance runner.")
                } else {
                    None
                };
                if let Some(hint) = hint {
                    self.out.insert("prerequisiteHint".into(), json!(hint));
                    break;
                }
            }
        }
        self.out.insert("status".into(), json!("waiting"));
        self.keep_claim = true;
        let waiting_step = if self.args.agent {
            self.step.clone()
        } else {
            step.to_string()
        };
        let step = waiting_step.as_str();
        let attempt = self.attempt(step);
        if self.journal.last("waiting", step, attempt).is_none() {
            let event = self.journal.append(json!({
                "kind": "waiting", "step": step, "round": round, "attempt": attempt,
                "question": q, "questionCount": patch.questions.len(),
            }));
            self.infra(step, event)?;
        }
        Err(Halt)
    }

    fn scope_decision<T>(
        &mut self,
        step: &str,
        writer_step: &str,
        round: u32,
        paths: &[String],
    ) -> Step<T> {
        if let Some(path) = paths.iter().find(|path| !patch::plain(path)) {
            return self.wait_apply_refusal(
                step,
                round,
                "patch refused",
                &format!("{path:?} is not a plain path relative to the repository."),
                None,
            );
        }
        let protected = self.out.contains_key("protectedChanged");
        let question = if protected {
            format!("Accept the protected changes to exactly these paths: {}? Reply drop to discard those edits.", paths.join(", "))
        } else {
            format!(
                "Accept the saved changes to exactly these additional paths: {}?",
                paths.join(", ")
            )
        };
        let next = format!(
            "To accept, use zodchi flow reply {} --allow-files <file.json> with exactly the proposed paths, then resume. To change the patch, close this run and start a new package.",
            self.id
        );
        if protected {
            self.out.insert("protectedChanged".into(), json!(paths));
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("protected checks changed at {step}")),
            );
        } else {
            self.out.insert("outsideClaim".into(), json!(paths));
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("patch outside the claim at {step}")),
            );
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("question".into(), json!(question));
        self.out.insert("next".into(), json!(next));
        self.keep_claim = true;
        let attempt = self.attempt(step);
        let already_waiting = self.journal.last_event().is_some_and(|event| {
            event["kind"] == "waiting" && event["step"] == step && event["scope"] == json!(paths)
        });
        if !already_waiting {
            let event = self.journal.append(json!({
                "kind": "waiting", "step": step, "writerStep": writer_step, "round": round, "attempt": attempt,
                "question": question, "next": next, "scope": paths, "reason": if protected { "protected change" } else { "scope" },
            }));
            self.infra(step, event)?;
        }
        Err(Halt)
    }

    /// A refusal is not an apply receipt: retain the writer result and retry planning on resume.
    fn wait_apply_refusal<T>(
        &mut self,
        step: &str,
        round: u32,
        reason: &str,
        detail: &str,
        claim: Option<(Vec<String>, Vec<String>)>,
    ) -> Step<T> {
        let question = format!("{detail} Nothing of this patch was applied.");
        let resume = resume_command(&self.id);
        let next = if claim.is_some() {
            format!("Wait for the other package to release the claim, then run {resume}.")
        } else if reason == "stale patch" {
            format!("Resolve the stale patch by restoring the expected checkout state, then run {resume} to retry the saved patch. To change the patch, close this run and start a new package.")
        } else {
            "To change the patch, close this run and start a new package.".to_string()
        };
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("{reason} at {step}: {detail}")),
        );
        self.out.insert("question".into(), json!(question));
        self.out.insert("next".into(), json!(next));
        self.keep_claim = true;
        let attempt = self.attempt(step);
        let mut waiting = json!({ "kind": "waiting", "step": step, "round": round,
            "attempt": attempt, "reason": reason, "question": question, "next": next });
        if let Some((conflicts, owners)) = claim {
            waiting["conflicts"] = json!(conflicts);
            self.out
                .insert("conflicts".into(), waiting["conflicts"].clone());
            if !owners.is_empty() {
                waiting["owningRuns"] = json!(owners);
                self.out
                    .insert("owningRuns".into(), waiting["owningRuns"].clone());
            }
        }
        if !self.journal.last_event().is_some_and(|event| {
            waiting
                .as_object()
                .expect("waiting event")
                .iter()
                .all(|(key, value)| event.get(key) == Some(value))
        }) {
            let recorded = self.journal.append(waiting);
            self.infra(step, recorded)?;
        }
        Err(Halt)
    }

    fn wait_for_claim<T>(
        &mut self,
        step: &str,
        round: u32,
        conflicts: Vec<String>,
        owners: Vec<String>,
    ) -> Step<T> {
        let detail = format!("Open packages claim these files: {}.", conflicts.join("; "));
        self.wait_apply_refusal(
            step,
            round,
            "claim conflict",
            &detail,
            Some((conflicts, owners)),
        )
    }

    fn record_saved_write(
        &mut self,
        turn: &str,
        round: u32,
        mut handle: Value,
        workspace_digest: Option<String>,
    ) -> Step<()> {
        let attempt = self.attempt(turn);
        if self.journal.last("writer saved", turn, attempt).is_some() {
            return Ok(());
        }
        let receipt = self
            .journal
            .last("done", turn, attempt)
            .expect("saved write has a writer result");
        handle["runId"] = json!(self.id);
        handle["step"] = json!(turn);
        handle["attempt"] = json!(attempt);
        handle["round"] = json!(round);
        handle["resultSeq"] = receipt["seq"].clone();
        let recorded = self.journal.append(json!({
            "kind": "writer saved", "step": turn, "round": round, "attempt": attempt,
            "savedWrite": handle, "workspaceDigest": workspace_digest,
        }));
        self.infra(turn, recorded)
    }

    fn approved_paths(&self, round: u32) -> Vec<String> {
        let mut seen = HashSet::new();
        journal::scope_approvals(self.journal.events())
            .filter(|approval| journal::scope_round(approval) == u64::from(round.max(1)))
            .flat_map(|approval| strings(&approval["files"]))
            .filter(|path| seen.insert(claims::fold(&self.args.repo_norm, path)))
            .collect()
    }

    fn scope_allows(&self, approval: &[String], path: &str) -> bool {
        let key = claims::fold(&self.args.repo_norm, path);
        approval
            .iter()
            .any(|p| claims::fold(&self.args.repo_norm, p) == key)
    }

    fn writer_files(&self, round: u32) -> Vec<String> {
        let mut allowed = self.claimed.clone();
        for path in self.approved_paths(round) {
            if patch::claimed_as(&allowed, &path).is_none() {
                allowed.push(path);
            }
        }
        allowed
    }

    fn push_round(&mut self, round: Value) {
        if let Some(Value::Array(list)) = self.out.get_mut("rounds") {
            if let Some(last) = list.last_mut() {
                if last["n"] == round["n"] {
                    *last = round;
                    return;
                }
            }
            list.push(round);
        }
    }

    fn set_changed(&mut self) {
        let root = if self.args.isolated {
            self.git.root.to_string_lossy()
        } else {
            self.args.repo_norm.as_str().into()
        };
        let abs: Vec<String> = self.changed.iter().map(|p| format!("{root}/{p}")).collect();
        if let Some(w) = self.out.get_mut("write") {
            w["changed"] = json!(abs);
        }
        if !self.questions.is_empty() {
            self.out.insert("questions".into(), json!(self.questions));
        }
    }

    // --------------------------------------------------------------------------------------------- journal helpers

    fn attempt(&self, step: &str) -> u32 {
        let answers = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "rerun"
                    && event["answerType"] == CHECK_FIX_LIMIT
                    && event["step"] == step
            })
            .count() as u32;
        self.journal.attempt(step).saturating_sub(answers)
    }

    fn done(&self, step: &str) -> Option<Value> {
        self.journal
            .last("done", step, self.attempt(step))
            .map(|e| e["result"].clone())
    }

    fn record_done(&mut self, step: &str, round: u32, result: Value) -> Result<()> {
        let attempt = self.attempt(step);
        self.journal.append(json!({ "kind": "done", "step": step, "round": round, "attempt": attempt, "result": result }))
    }

    fn record_intent(
        &mut self,
        step: &str,
        round: u32,
        effect: &str,
        digest: &str,
        extra: Value,
    ) -> Result<()> {
        let attempt = self.attempt(step);
        let mut e = json!({ "kind": "intent", "step": step, "round": round, "attempt": attempt, "effect": effect, "digest": digest });
        if let (Some(m), Some(x)) = (e.as_object_mut(), extra.as_object()) {
            for (k, v) in x {
                m.insert(k.clone(), v.clone());
            }
        }
        self.journal.append(e)
    }

    /// A stop the run can be resumed from: the claim stays open; `next` says how to go on.
    fn halt_infra(&mut self, step: &str, stopped_at: String, what: String) {
        self.keep_claim = true;
        let attempt = self.attempt(step);
        let _ = self.journal.append(json!({ "kind": "stop", "step": step, "attempt": attempt, "stoppedAt": stopped_at, "what": what }));
        let claim = claims::file(&self.claims_dir, &self.args.label);
        let next = if stopped_at.starts_with("unknown outcome") {
            format!("Neither the journal, Git nor the gateway can settle whether {step} took effect ({what}). Look at it; when you are sure, run it again under a new key: zodchi flow code-package --resume {} --rerun \"{step}\". The claim {} stays open meanwhile.", self.id, claim.display())
        } else {
            format!("Fix the cause, then resume: zodchi flow code-package --resume {} (it polls what was submitted), or with --rerun \"{step}\" to run that step again under a new key. The claim {} stays open meanwhile.", self.id, claim.display())
        };
        self.out.insert("stoppedAt".into(), json!(stopped_at));
        self.out.insert("infra".into(), json!(what));
        self.out.insert("next".into(), json!(next));
    }

    /// Turns an error of a step into a resumable stop.
    fn infra<T>(&mut self, step: &str, r: Result<T>) -> Step<T> {
        r.map_err(|e| {
            self.halt_infra(step, format!("infrastructure at {step}"), e.0);
            Halt
        })
    }

    fn stop_screening<T>(
        &mut self,
        step: &str,
        description: &str,
        locations: &[String],
    ) -> Step<T> {
        self.out.insert("verdict".into(), json!("blocked"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("privacy screening at {step}")),
        );
        self.out.insert(
            "question".into(),
            json!(format!(
                "{description}: {}. Can you remove the marked material and start a new package?",
                locations.join(", "),
            )),
        );
        Err(Halt)
    }

    /// Resolve only additions made after this package's seed. Base and other
    /// screening failures retain their existing stop behavior.
    fn privacy_choice(
        &mut self,
        n: u32,
        cycle: u32,
        candidate: &str,
        tree: &str,
    ) -> Step<Option<Vec<Value>>> {
        let step = format!("privacy {n}.{cycle}");
        self.step = step.clone();
        let scrubber = Scrubber::new(&self.cfg);
        let scrubber = self.infra(&step, scrubber)?;
        let material = self.review_material(candidate, &scrubber, &self.private_places());
        let (_, _, locations, choices) = self.infra(&step, material)?;
        if !locations.is_empty() {
            // Leave the existing review stop and its base-input policy unchanged.
            return Ok(None);
        }
        if choices.is_empty()
            && !self.journal.events().iter().any(|event| {
                event["answerType"] == PRIVACY_GATE
                    && event["candidate"] == candidate
                    && event["tree"] == tree
            })
        {
            return Ok(None);
        }
        let revise = self
            .journal
            .events()
            .iter()
            .find(|event| {
                event["kind"] == "rerun"
                    && event["answerType"] == PRIVACY_GATE
                    && event["step"] == step
                    && event["candidate"] == candidate
                    && event["tree"] == tree
                    && event["ownerAnswer"] == "revise"
            })
            .cloned();
        let apply_step = format!("apply privacy revise {n}.{cycle}");
        let apply_started = self.done(&apply_step).is_some()
            || self
                .journal
                .last("intent", &apply_step, self.attempt(&apply_step))
                .is_some();
        // Once review has started, this resolved gate belongs to an earlier
        // candidate. Later fixes may legitimately have changed the work tree.
        let review_step = format!("review {}", self.review_number + 1);
        let review_started = self.journal.events().iter().any(|event| {
            event["step"] == review_step
                && event["round"] == n
                && (event["kind"] == "intent" || event["kind"] == "done")
        });
        if !apply_started && !(review_started && choices.is_empty() && revise.is_none()) {
            let tip = self.git.rev(&self.branch);
            let tip = self.infra(&step, tip)?;
            let current = self.git.candidate_tree(
                &self.head,
                &self.claimed,
                &self.exec,
                &self.journal.file("tmp"),
            );
            let current = self.infra(&step, current)?;
            if tip != self.head || current != tree {
                self.halt_infra(&step, format!("candidate changed at {step}"), "The checked candidate or work tree changed after screening; restore it before resuming.".into());
                return Err(Halt);
            }
        }
        if let Some(answer) = revise {
            let selected = answer["lines"].as_array().cloned().unwrap_or_default();
            let question = self
                .journal
                .events()
                .iter()
                .find(|event| event["seq"] == answer["questionSeq"]);
            if selected.is_empty()
                || !question.is_some_and(|event| {
                    event["kind"] == "waiting"
                        && event["reason"] == PRIVACY_GATE
                        && event["candidate"] == candidate
                        && event["tree"] == tree
                        && event["lines"].as_array().is_some_and(|offered| {
                            selected.iter().all(|line| offered.contains(line))
                        })
                })
                || selected.iter().any(|line| !choices.contains(line))
            {
                return self.infra(
                    &step,
                    fail("The saved privacy revision does not match the checked candidate."),
                );
            }
            return Ok(Some(selected));
        }
        if choices.is_empty() {
            return Ok(None);
        }
        let question = format!("The checked candidate for round {n} contains withheld writer lines:\n{}\nChoose allow or revise for one or more listed lines. Unnamed lines remain withheld; repeat for the rest.", choices.iter().map(privacy_line_description).collect::<Vec<_>>().join("\n"));
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("privacy screening at {step}")),
        );
        self.out.insert("question".into(), json!(question));
        self.out.insert("next".into(), json!(format!("Use zodchi flow reply {} --file <answer.txt>, then resume; path approval is separate.", self.id)));
        self.keep_claim = true;
        let already_waiting =
            journal::last_state_event(self.journal.events()).is_some_and(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == PRIVACY_GATE
                    && event["step"] == step
                    && event["candidate"] == candidate
                    && event["tree"] == tree
                    && event["lines"] == json!(choices)
            });
        if !already_waiting {
            let saved = self
                .journal
                .append(json!({"kind": "waiting", "step": step, "round": n,
                "reason": PRIVACY_GATE, "candidate": candidate, "tree": tree,
                "question": question, "lines": choices, "questionCount": 1}));
            self.infra(&step, saved)?;
        }
        Err(Halt)
    }

    // --------------------------------------------------------------------------------------------- model calls

    fn attach_remarks(
        &mut self,
        step: &str,
        round: u32,
        role: &str,
        prompt: &mut String,
    ) -> Result<()> {
        let attempt = self.attempt(step);
        if ["intent", "done", "safety blocked"]
            .iter()
            .any(|kind| self.journal.last(kind, step, attempt).is_some())
        {
            return Ok(());
        }
        let pending = self
            .journal
            .pending_remarks_for_role(self.journal.events(), Some(role))?;
        if pending.is_empty() {
            return Ok(());
        }
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        prompt.push_str(
            "\n\nOwner remarks for this step. Use them as context within the agreed scope.",
        );
        for remark in &pending {
            prompt.push_str("\n\nOwner remark:\n");
            prompt.push_str(&scrubber.text(&remark.text, &places));
        }
        let ids = json!(pending.iter().map(|remark| &remark.id).collect::<Vec<_>>());
        if !self
            .journal
            .last("remarks attached", step, attempt)
            .is_some_and(|event| event["remarkIds"] == ids)
        {
            self.journal.append(json!({ "kind": "remarks attached", "step": step, "round": round, "attempt": attempt, "remarkIds": ids }))?;
        }
        Ok(())
    }

    fn withheld_brief(&self, scrubber: &Scrubber) -> Vec<String> {
        let withheld =
            withheld_input_lines(scrubber, self.brief.as_bytes(), &self.allowed_input_digests);
        input_locations("the brief", "", withheld).collect()
    }

    /// The claimed paths and current blob IDs, editable attachments, and any omissions that block sending them.
    fn files_view(
        &self,
        scrubber: &Scrubber,
        failed_tree: Option<&str>,
        files: &[String],
    ) -> Result<(String, Attachments, Vec<String>)> {
        let mut lines = Vec::new();
        let mut attached = Vec::new();
        let mut omissions = Vec::new();
        for (index, p) in files.iter().enumerate() {
            if let Some((_, reason)) = scrubber.input_withholdings(p).next() {
                omissions.push(format!(
                    "claimed file #{} (file name, {})",
                    index + 1,
                    reason.reason()
                ));
                continue;
            }
            match std::fs::read(writer_worktree_path(&self.git, &self.head, p)?) {
                Ok(bytes) => {
                    let withheld = if bytes.contains(&0) {
                        Vec::new()
                    } else {
                        withheld_input_lines(scrubber, &bytes, &self.allowed_input_digests)
                    };
                    let blob = self.git.blob_of(&bytes)?;
                    let (bytes, note) = if withheld.is_empty() {
                        (bytes, "")
                    } else {
                        // A fix can use a screened preview of the exact file whose check failed.
                        let matches_failed_tree = match failed_tree {
                            Some(tree) => {
                                self.git.entry_at(tree, p)?.is_some_and(|(mode, kind, id)| {
                                    mode.starts_with("100") && kind == "blob" && id == blob
                                })
                            }
                            None => false,
                        };
                        if !matches_failed_tree {
                            omissions.extend(input_locations(p, "", withheld));
                            continue;
                        }
                        let preview = if self.step.starts_with("privacy revise ") {
                            privacy_preview(&self.id, p, &bytes, &withheld)?
                        } else {
                            Scrubber::redact_lines(&String::from_utf8_lossy(&bytes), &withheld)
                                .into_bytes()
                        };
                        (preview, " (screened preview. Use only visible text in exact old fragments. \
                            Give complete replacement content to remove or replace withheld lines.)")
                    };
                    lines.push(writer_file_line(p, Some(&blob), note));
                    attached.push((p.clone(), bytes));
                }
                Err(_) => lines.push(writer_file_line(p, None, "")),
            }
        }
        Ok((lines.join("\n"), attached, omissions))
    }

    /// The private folders a check's output may name, each with the word a model sees instead.
    fn private_places(&self) -> Vec<(String, &'static str)> {
        private_places(
            &self.cfg,
            &self.args,
            &self.journal.dir,
            &self.check_paths,
            &self.browser,
        )
    }

    /// One writer turn: the prompt from its template, the brief, the claimed files and `extra` attachments; the
    /// answer is a patch by this version's schema.
    fn writer_turn(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
    ) -> Step<Patch> {
        self.writer_turn_inner(step, round, template, vars, extra, failed_tree, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn writer_turn_inner(
        &mut self,
        step: &str,
        round: u32,
        template: &str,
        vars: Vec<(&str, String)>,
        mut extra: Vec<(String, Vec<u8>)>,
        failed_tree: Option<&str>,
        expert: Option<&Value>,
    ) -> Step<Patch> {
        self.step = step.to_string();
        if matches!(step, "write" | "expert round") && self.history.is_object() {
            extra.push((
                "previous-package.json".into(),
                self.history.to_string().into_bytes(),
            ));
        }
        if self.args.agent && expert.is_none() && !step.starts_with("privacy revise ") {
            return self.agent_turn(step, round, vars, extra);
        }
        // A recorded answer or request is replayed or polled before anything is read from the live work tree.
        let attempt = self.attempt(step);
        let recorded =
            self.done(step).is_some() || !self.journal.all("intent", step, attempt).is_empty();
        let built = if recorded {
            Ok(ScreenedPrompt::Prompt(String::new()))
        } else {
            (|| -> Result<ScreenedPrompt> {
                let scrubber = Scrubber::new(&self.cfg)?;
                let places = self.private_places();
                let (files, attached, mut omissions) =
                    self.files_view(&scrubber, failed_tree, &self.writer_files(round))?;
                omissions.extend(self.withheld_brief(&scrubber));
                if !omissions.is_empty() {
                    return Ok(ScreenedPrompt::Withheld(omissions));
                }
                let mut check_text = check_rules(&self.args, &self.verify_plan);
                if expert.is_some() {
                    check_text = check_text.replace("the brief may say what they are; the engine does not pass their command lines", "screened command descriptions may appear in the failure history");
                }
                let text = expert_preamble(
                    template,
                    step,
                    &self.id,
                    files,
                    &expert_rules(&self.args),
                    &check_text,
                    vars,
                );
                let brief = input_attachment(&self.brief, &places);
                let mut attachments = vec![("brief".to_string(), brief)];
                attachments.extend(extra);
                attachments.extend(attached);
                compose_prompt(&text, &attachments).map(ScreenedPrompt::Prompt)
            })()
        };
        let prompt = match built {
            Ok(ScreenedPrompt::Prompt(prompt)) => prompt,
            Ok(ScreenedPrompt::Withheld(locations)) => {
                return self.stop_screening(
                    step,
                    "The brief or claimed working files contain material that would be withheld",
                    &locations,
                );
            }
            Err(e) => {
                // A binary claimed file cannot be shown to the expert.
                self.out
                    .insert("stoppedAt".into(), json!(format!("context at {step}: {e}")));
                return Err(Halt);
            }
        };
        let writer = self.writer.clone();
        let data = if let Some(answer) = expert {
            let pick = Pick::from_json(&answer["expertModel"]);
            let seq = answer["seq"].as_u64().unwrap_or(0);
            let result = self.call_check_expert(step, round, &pick, prompt, seq, |v| {
                patch::parse(v).map(|_| ())
            });
            self.call_result(step, round, result)?
        } else {
            self.ask(
                step,
                round,
                WRITER_GATEWAY_ROLE,
                &writer,
                &schema(self.patch_schema),
                prompt,
                None,
                |v| patch::parse(v).map(|_| ()),
            )?
        };
        let p = patch::parse(&data).expect("validated");
        if p.status == "done" && !p.changes.is_empty() {
            let mut paths = Vec::new();
            let mut baseline = Map::new();
            for change in &p.changes {
                for path in std::iter::once(&change.path)
                    .chain(change.from.iter())
                    .filter(|path| patch::plain(path))
                {
                    if !paths.contains(path) {
                        paths.push(path.clone());
                    }
                }
                let original = change.from.as_ref().unwrap_or(&change.path);
                if patch::plain(original) {
                    baseline.insert(original.clone(), json!(change.base_blob));
                }
            }
            self.record_saved_write(
                step,
                round,
                json!({ "paths": paths, "baselineBlobs": baseline }),
                None,
            )?;
        }
        for q in &p.questions {
            if !self.questions.contains(q) {
                self.questions.push(q.clone());
            }
        }
        if !self.questions.is_empty() {
            self.out.insert("questions".into(), json!(self.questions));
        }
        Ok(p)
    }

    fn writer_snapshot(&mut self, step: &str, round: u32) -> Step<Value> {
        if let Some(saved) = self.journal.last("writer prepared", step, 1) {
            return Ok(saved["snapshot"].clone());
        }
        self.owns(step)?;
        let setup_step = format!("setup {step}");
        let has_setup = !self.verify_plan.setup.is_empty();
        if has_setup {
            if let Some(failure) = self.done(&setup_step) {
                return self.stop_writer_setup(&setup_step, failure);
            }
        }
        let id = format!("{}-{:08x}", gateway::slug(step), rand::random::<u32>());
        let workspace = self.cfg.home.join("flow-writers").join(&self.id).join(id);
        let scratch = self.journal.file("tmp");
        let prepared = agent::prepare(
            &self.git,
            &workspace,
            &self.head,
            &self.claimed,
            &self.exec,
            &scratch,
        );
        let prepared = self.infra(step, prepared)?;
        let mut event = json!({ "kind": "writer prepared", "step": step, "round": round, "attempt": 1, "snapshot": prepared });
        if has_setup {
            // One receipt admits both the snapshot and the setup. A continuation only reuses a prepared workspace.
            event["setup"] =
                self.run_writer_setup(&setup_step, round, &workspace, &prepared["tree"])?;
        }
        let recorded = self.journal.append(event);
        self.infra(step, recorded)?;
        Ok(prepared)
    }

    fn run_writer_setup(
        &mut self,
        step: &str,
        round: u32,
        workspace: &Path,
        tree: &Value,
    ) -> Step<Value> {
        let git = Git::new(workspace);
        let baseline = self.infra(step, git.rev("HEAD"))?;
        let attempt = self.attempt(step);
        let slot = checks::CheckSlot::acquire_for(
            &self.cfg.home,
            &mut self.journal,
            step,
            attempt,
            &self.check_paths,
        );
        let mut slot = self.infra(step, slot)?;
        self.reap_checks(step)?;
        let env_cache = self
            .check_paths
            .create_env_cache(&self.verify_plan.project().env);
        self.infra(step, env_cache)?;
        let writer_cache = agent::create_writer_cache(self.verify_plan.writer());
        self.infra(step, writer_cache)?;
        let start = self
            .journal
            .events()
            .iter()
            .filter(|e| e["kind"] == "intent" && e["step"] == step)
            .count()
            + 1;
        let logs = self
            .journal
            .file(&format!("logs/{}-{start}", gateway::slug(step)));
        let intended = self.record_intent(
            step,
            round,
            "run writer setup",
            &sha256_hex(tree.to_string()),
            json!({ "tree": tree, "workspace": workspace, "logs": logs }),
        );
        self.infra(step, intended)?;
        let limit = Duration::from_secs_f64(self.args.check_timeout_min * 60.0);
        let journal = &mut self.journal;
        let mut on =
            |phase, pid, job: Option<&str>| slot.record(journal, step, attempt, phase, pid, job);
        let setup_env = self.verify_plan.setup_environment();
        let environment = checks::CommandEnvironment {
            repo: None,
            extra: Some(&setup_env),
        };
        let (evidence, recorded) = checks::run_commands(
            &self.verify_plan.setup,
            self.verify_plan.setup_source,
            workspace,
            &logs,
            limit,
            &environment,
            true,
            &mut on,
        );
        if !recorded {
            return self.infra(
                step,
                fail(
                    "The journal could not record the start or the end of a writer setup command.",
                ),
            );
        }
        let workspace_clean = || -> Result<()> {
            if git.rev("HEAD")? != baseline {
                return fail("Writer setup moved the workspace HEAD.");
            }
            let paths = git.dirty()?;
            if !paths.is_empty() {
                return fail(format!("Writer setup must leave tracked files unchanged and write generated files to ignored paths. Git reports {} changed or unignored path(s), including {}.",
                    paths.len(), paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ")));
            }
            Ok(())
        };
        let why = if let Some((i, failed)) = evidence
            .iter()
            .enumerate()
            .find(|(_, e)| e["exitCode"] != 0)
        {
            let exit = failed["exitCode"]
                .as_i64()
                .map(|code| format!("exit {code}"))
                .unwrap_or_else(|| {
                    failed["note"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .unwrap_or("no exit status")
                        .to_string()
                });
            Some(format!(
                "{} failed ({exit}). See {}.",
                checks::name(&evidence, i),
                failed["log"].as_str().unwrap_or("the setup log")
            ))
        } else {
            workspace_clean().err().map(|error| error.0)
        };
        let result = json!({ "ok": why.is_none(), "step": step, "attempt": attempt, "evidence": evidence, "why": why });
        if why.is_some() {
            let saved = self.record_done(step, round, result.clone());
            self.infra(step, saved)?;
            return self.stop_writer_setup(step, result);
        }
        Ok(result)
    }

    fn stop_writer_setup(&mut self, step: &str, failure: Value) -> Step<Value> {
        let why = failure["why"]
            .as_str()
            .unwrap_or("See the writer setup evidence.")
            .to_string();
        self.halt_infra(step, format!("writer setup failed ({step})"), why);
        self.out.insert("setupFailure".into(), failure);
        self.out.insert("next".into(), json!(format!("Fix the environment, then run zodchi flow code-package --resume {} --rerun \"{step}\". Start a new run to change its pinned commands.", self.id)));
        Err(Halt)
    }

    fn wait_for_writer_progress<T>(
        &mut self,
        turn: &str,
        round: u32,
        note: Option<&str>,
    ) -> Step<T> {
        let options = ["continue", "close", "rerun"];
        let mut question = format!(
            "The writer made no progress in two consecutive turns at {turn}. Choose continue to reset the counter, \
             close to close the run, or rerun to use another writer from the role table."
        );
        if let Some(note) = note {
            question.push_str(&format!(" {note}"));
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("{WRITER_NO_PROGRESS} at {turn}")),
        );
        self.out.insert("question".into(), json!(question));
        self.out.insert("options".into(), json!(options));
        self.out.insert("next".into(), json!(format!(
            "For continue or rerun, put that word in a file and use zodchi flow reply {} --file <text>, then resume. \
             To close, use zodchi flow close {} --reason <text>.", self.id, self.id,
        )));
        self.keep_claim = true;
        let attempt = self.attempt(turn);
        if !self
            .journal
            .last("waiting", turn, attempt)
            .is_some_and(|event| event["reason"] == WRITER_NO_PROGRESS)
        {
            let recorded = self.journal.append(json!({
                "kind": "waiting", "step": turn, "round": round, "attempt": attempt, "reason": WRITER_NO_PROGRESS,
                "noProgress": MAX_STALLED_TURNS, "question": question, "options": options, "note": note,
            }));
            self.infra(turn, recorded)?;
        }
        Err(Halt)
    }

    fn resume_stalled_writer(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        writer: &mut Pick,
    ) -> Step<()> {
        let resumed = self
            .journal
            .events()
            .iter()
            .rfind(|event| event["kind"] == "writer resumed" && event["step"] == turn);
        let resumed_seq = if let Some(event) = resumed {
            *writer = Pick::from_json(&event["writer"]);
            event["seq"].as_u64().unwrap_or(0)
        } else {
            0
        };
        let Some(waiting) = self.journal.events().iter().rfind(|event| {
            event["kind"] == "waiting"
                && event["step"] == turn
                && event["reason"] == WRITER_NO_PROGRESS
                && event["seq"].as_u64().unwrap_or(0) > resumed_seq
        }) else {
            return Ok(());
        };
        let waiting_seq = waiting["seq"].as_u64().unwrap_or(0);
        let answer = self
            .journal
            .events()
            .iter()
            .rfind(|event| {
                event["kind"] == "rerun"
                    && event["step"] == turn
                    && event["seq"].as_u64().unwrap_or(0) > waiting_seq
            })
            .and_then(|event| event["ownerAnswer"].as_str())
            .map(reply_word);
        let choice = match answer.as_deref() {
            Some("continue") => "continue",
            Some("rerun") => {
                match self.replacement_writer(step, writer) {
                    Ok(next) => *writer = next,
                    Err(why) => return self.wait_for_writer_progress(turn, round, Some(&why)),
                }
                "rerun"
            }
            Some(_) => {
                return self.wait_for_writer_progress(
                    turn,
                    round,
                    Some("Reply with continue or rerun, or close the run with flow close."),
                )
            }
            None => {
                let note = waiting["note"].as_str().map(String::from);
                return self.wait_for_writer_progress(turn, round, note.as_deref());
            }
        };
        let attempt = self.attempt(turn);
        let recorded = self.journal.append(json!({
            "kind": "writer resumed", "step": turn, "writerStep": step, "round": round, "attempt": attempt,
            "choice": choice, "writer": writer.to_json(), "noProgress": 0,
        }));
        self.infra(turn, recorded)
    }

    fn replacement_writer(&self, step: &str, current: &Pick) -> std::result::Result<Pick, String> {
        let table = models::table(&self.cfg, Path::new(&self.args.repo), &self.args.models)?;
        let role = if step == "expert round" {
            "hardWriter"
        } else {
            self.args.writer_role()
        };
        models::candidates(&table, role)?
            .into_iter()
            .find(|pick| {
                pick.provider == "codex"
                    && !pick.model.is_empty()
                    && pick.model != current.model
                    && (pick.provider != self.reviewer.provider
                        || pick.model != self.reviewer.model)
            })
            .ok_or_else(|| {
                "The role table has no other local Codex writer distinct from the reviewer.".into()
            })
    }

    fn record_writer_start(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        root: &Path,
        allowed: &[String],
    ) -> Step<()> {
        let captured = agent::workspace_snapshot(root, allowed);
        let snapshot = self.infra(turn, captured)?;
        let attempt = self.attempt(turn);
        // A stop before scheduling a job can leave a start receipt. Refresh it only if its bytes changed.
        if !self
            .journal
            .last("writer turn started", turn, attempt)
            .is_some_and(|event| event["snapshot"] == snapshot)
        {
            let mut event = json!({
                "kind": "writer turn started", "step": turn, "writerStep": step, "round": round, "attempt": attempt,
                "snapshot": snapshot,
            });
            if self.last_writer_answer(turn).is_some_and(|done| {
                done["result"]["status"] != "more"
                    || done["result"]["questions"]
                        .as_array()
                        .is_some_and(|questions| !questions.is_empty())
            }) {
                event["noProgress"] = json!(0);
            }
            let recorded = self.journal.append(event);
            self.infra(turn, recorded)?;
        }
        Ok(())
    }

    fn last_writer_answer(&self, turn: &str) -> Option<&Value> {
        self.journal
            .events()
            .iter()
            .rfind(|event| event["kind"] == "done" && event["step"] == turn)
    }

    /// `writer progress` carries the end-of-turn snapshots for open answers; `writer turn ended` carries them for a completed proposal.
    fn writer_progress(
        &mut self,
        step: &str,
        turn: &str,
        round: u32,
        root: &Path,
        allowed: &[String],
        continuation: bool,
    ) -> Step<u64> {
        let attempt = self.attempt(turn);
        let kind = if self
            .journal
            .last("done", turn, attempt)
            .is_some_and(|done| {
                done["result"]["status"] == "done"
                    && done["result"]["questions"]
                        .as_array()
                        .is_some_and(Vec::is_empty)
            }) {
            "writer turn ended"
        } else {
            "writer progress"
        };
        if let Some(event) = self.journal.last(kind, turn, attempt) {
            return Ok(event["noProgress"].as_u64().unwrap_or(0));
        }
        // An earlier engine may have submitted a turn without its starting snapshot. Its work is still replayable.
        if self
            .journal
            .last("writer turn started", turn, attempt)
            .is_none()
        {
            return Ok(0);
        }
        let captured = agent::workspace_snapshot(root, allowed);
        let snapshot = self.infra(turn, captured)?;
        let captured_ready = continuation_snapshot(root, allowed);
        let ready_snapshot = self.infra(turn, captured_ready)?;
        let captured_source = continuation_snapshot(&self.git.root, allowed);
        let source_snapshot = self.infra(turn, captured_source)?;
        let prior: Vec<_> = self
            .journal
            .events()
            .iter()
            .filter(|event| event["writerStep"] == step)
            .collect();
        let start = self
            .journal
            .last("writer turn started", turn, attempt)
            .expect("writer start");
        let changed = start["snapshot"] != snapshot;
        let no_progress = if !continuation || changed {
            0
        } else {
            1 + prior
                .iter()
                .rev()
                .find_map(|event| event["noProgress"].as_u64())
                .unwrap_or(0)
        };
        let recorded = self.journal.append(json!({
            "kind": kind, "step": turn, "writerStep": step, "round": round, "attempt": attempt,
            "snapshot": snapshot, "readySnapshot": ready_snapshot, "sourceSnapshot": source_snapshot, "noProgress": no_progress, "changed": changed,
        }));
        self.infra(turn, recorded)?;
        Ok(no_progress)
    }

    fn agent_turn(
        &mut self,
        step: &str,
        round: u32,
        vars: Vec<(&str, String)>,
        extra: Vec<(String, Vec<u8>)>,
    ) -> Step<Patch> {
        let apply_step = format!("apply {step}");
        // A recorded plan is already validated. Reconcile it without collecting
        // changes against a checkout that the interrupted apply may have updated.
        let planned = self.done(&apply_step).is_some()
            || self
                .journal
                .last("intent", &apply_step, self.attempt(&apply_step))
                .is_some();
        let snapshot = self.writer_snapshot(step, round)?;
        let root = if planned {
            PathBuf::new()
        } else {
            let root = agent::workspace(&snapshot);
            self.infra(step, root)?
        };
        let mut writer = self.writer.clone();
        let output_schema = schema(agent::SCHEMA);
        let allowed = self.writer_files(round);
        let boundary = agent_boundary(&allowed);
        let notes = vars
            .into_iter()
            .map(|(_, note)| note)
            .collect::<Vec<_>>()
            .join("\n\n");
        let mut previous_summary: Option<String> = None;
        let grants = self
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "writer grant" && event["writerStep"] == step)
            .filter_map(|event| event["turns"].as_u64())
            .fold(0u32, |total, turns| total.saturating_add(turns as u32));
        let continuations = if self.args.budget().is_some() {
            u32::MAX
        } else {
            self.args.continuations.saturating_add(grants)
        };
        let mut n = 0u32;
        let mut used = 0u32;
        loop {
            let turn = if n == 0 {
                step.to_string()
            } else {
                format!("{step} continue {n}")
            };
            if !planned {
                self.resume_stalled_writer(step, &turn, round, &mut writer)?;
            }
            let attempt = self.attempt(&turn);
            let prompt = if self.done(&turn).is_some()
                || !self.journal.all("intent", &turn, attempt).is_empty()
            {
                String::new()
            } else {
                let same_turn = attempt > 1 && self.last_writer_answer(&turn).is_some();
                let turn_budget = if self.args.budget().is_some() {
                    writer_turn_budget(true, 0)
                } else {
                    // Attempts already recorded for this continuation will be counted by
                    // the limit check below when this turn finishes or is replayed.
                    let previous_attempts = if n > 0 {
                        self.journal
                            .events()
                            .iter()
                            .filter(|event| {
                                event["kind"] == "writer progress"
                                    && event["step"] == turn
                                    && self.journal.events().iter().any(|done| {
                                        done["kind"] == "done"
                                            && done["step"] == turn
                                            && done["attempt"] == event["attempt"]
                                            && done["result"]["status"] == "more"
                                            && done["result"]["questions"]
                                                .as_array()
                                                .is_some_and(Vec::is_empty)
                                    })
                            })
                            .count() as u32
                    } else {
                        0
                    };
                    let consumed = used
                        .saturating_add(previous_attempts)
                        .saturating_add(if n > 0 { 1 } else { 0 });
                    writer_turn_budget(false, continuations.saturating_sub(consumed))
                };
                let continuation_prompt = if n > 0 || same_turn {
                    let previous = if same_turn {
                        turn.clone()
                    } else if n == 1 {
                        step.to_string()
                    } else {
                        format!("{step} continue {}", n - 1)
                    };
                    let prior = self
                        .journal
                        .events()
                        .iter()
                        .rev()
                        .find(|event| {
                            event["kind"] == "done"
                                && event["step"] == previous
                                && event["round"] == round
                        })
                        .cloned();
                    let prior = self.infra(&turn, prior.ok_or_else(|| GatewayError(
                        "The preceding writer answer is unavailable; cannot continue its conversation.".into(),
                    )))?;
                    if !same_turn
                        && (prior["result"]["status"] != "more"
                            || prior["result"]["questions"]
                                .as_array()
                                .is_none_or(|q| !q.is_empty()))
                    {
                        return self.infra(
                            &turn,
                            fail("The preceding writer answer is not eligible for continuation."),
                        );
                    }
                    let progress = self
                        .journal
                        .events()
                        .iter()
                        .rev()
                        .find(|event| {
                            (event["kind"] == "writer progress"
                                || event["kind"] == "writer turn ended")
                                && event["step"] == previous
                                && event["round"] == round
                                && event["attempt"] == prior["attempt"]
                        })
                        .cloned();
                    let progress = self.infra(&turn, progress.ok_or_else(|| GatewayError(
                        format!("The recorded end-of-turn workspace snapshot for {previous} is unavailable; cannot continue.")
                    )))?;
                    let captured = continuation_snapshot(&root, &allowed);
                    let current = self.infra(&turn, captured)?;
                    if progress["readySnapshot"].is_null() {
                        return self.infra(&turn, fail(format!("The recorded end-of-turn workspace snapshot for {previous} is unavailable; cannot continue.")));
                    }
                    let ready_matches =
                        match (current.as_object(), progress["readySnapshot"].as_object()) {
                            (Some(current), Some(ready)) => {
                                continuation_snapshot_changes(current, ready).is_empty()
                            }
                            _ => current == progress["readySnapshot"],
                        };
                    if !ready_matches {
                        return self.infra(&turn, fail("The writer workspace no longer matches the recorded end of the preceding turn; cannot continue."));
                    }
                    let source = continuation_snapshot(&self.git.root, &allowed);
                    let source = self.infra(&turn, source)?;
                    let before_source = self.infra(&turn, progress["sourceSnapshot"].as_object().cloned().ok_or_else(|| GatewayError(
                        "The preceding source snapshot is unavailable; cannot describe outside changes.".into(),
                    )))?;
                    let after_source = self.infra(
                        &turn,
                        source.as_object().cloned().ok_or_else(|| {
                            GatewayError("The current source snapshot is unavailable.".into())
                        }),
                    )?;
                    let outside = continuation_snapshot_changes(&before_source, &after_source);
                    let approval = self.approved_paths(round);
                    let mut scope = self.claimed.clone();
                    let dirty = self.infra(&turn, Git::new(&root).dirty())?;
                    scope.extend(
                        dirty
                            .into_iter()
                            .filter(|path| self.scope_allows(&approval, path)),
                    );
                    if !(same_turn && prior["result"]["status"] == "done") {
                        match Git::with_preview(|| {
                            agent::changes(&root, &self.git, &snapshot, &scope)
                        }) {
                            Ok(agent::Changes::Scoped(_)) => {}
                            Ok(agent::Changes::Outside(paths)) => {
                                return self.scope_decision(&apply_step, &turn, round, &paths);
                            }
                            Err(error) => return self.infra(&turn, Err(error)),
                        }
                    }
                    let key = self.infra(
                        &turn,
                        prior["key"].as_str().map(str::to_owned).ok_or_else(|| {
                            GatewayError(
                                "The preceding writer job key is unavailable; cannot continue."
                                    .into(),
                            )
                        }),
                    )?;
                    let mut job_cfg = self.cfg.clone();
                    job_cfg.root = Some(root.clone());
                    job_cfg.jobs_dir = Some(root.join(".agent-tmp/gateway"));
                    let job = self.infra(&turn, zodchi_core::job::job(&job_cfg, &key))?;
                    let job_status = job["status"].as_str().unwrap_or("");
                    if !matches!(job_status, "succeeded" | "suspect") {
                        if self
                            .journal
                            .last("writer conversation restarted", &turn, attempt)
                            .is_none()
                        {
                            let recorded = self.journal.append(json!({
                                "kind": "writer conversation restarted", "step": turn, "writerStep": step,
                                "round": round, "attempt": attempt, "jobKey": key, "reason": format!("preceding job status: {job_status}"),
                            }));
                            self.infra(&turn, recorded)?;
                        }
                        previous_summary = prior["result"]["summary"].as_str().map(str::to_owned);
                        None
                    } else {
                        if self
                            .journal
                            .last("writer continuation", &turn, attempt)
                            .is_none()
                        {
                            let recorded = self.journal.append(json!({
                                "kind": "writer continuation", "step": turn, "writerStep": step,
                                "round": round, "attempt": attempt, "jobKey": key,
                            }));
                            self.infra(&turn, recorded)?;
                        }
                        let scrubber = Scrubber::new(&self.cfg);
                        let scrubber = self.infra(&turn, scrubber)?;
                        let summary = prior["result"]["summary"]
                            .as_str()
                            .or(previous_summary.as_deref())
                            .unwrap_or("");
                        let prompt = format!(
                            "Step: {turn} (code-package v1, run {})\n\nContinue the assigned writer task in the same conversation. Workspace root: {}. Files changed outside the writer since the last turn: {}. Preserve completed work and report the remaining work.\n\n{turn_budget}\n\nPrevious summary: {}",
                            self.id, root.display(), scrubber.text(&if outside.is_empty() { "none".into() } else { outside.join(", ") }, &self.private_places()),
                            scrubber.text(summary, &self.private_places())
                        );
                        self.record_writer_start(step, &turn, round, &root, &allowed)?;
                        Some(prompt)
                    }
                } else {
                    None
                };
                if let Some(prompt) = continuation_prompt {
                    prompt
                } else {
                    if attempt > 1 {
                        if let Some(summary) = self
                            .last_writer_answer(&turn)
                            .and_then(|done| done["result"]["summary"].as_str())
                        {
                            previous_summary = Some(summary.to_string());
                        }
                    }
                    let mut preamble = agent_preamble(
                        &turn,
                        &self.id,
                        &boundary,
                        &notes,
                        &self.browser,
                        &self.args,
                        &self.verify_plan,
                    );
                    preamble.push_str("\n\n");
                    preamble.push_str(&turn_budget);
                    if n > 0 || attempt > 1 {
                        preamble.push_str("\n\nContinue the writer's work in this same private workspace. Inspect its current files and preserve edits that are already complete.");
                    }
                    let scrubber = Scrubber::new(&self.cfg);
                    let scrubber = self.infra(&turn, scrubber)?;
                    let places = self.private_places();
                    if let Some(summary) = &previous_summary {
                        preamble.push_str("\n\nPrevious writer summary (work status):\n");
                        preamble.push_str(&scrubber.text(summary, &places));
                    }
                    let omissions = self.withheld_brief(&scrubber);
                    if !omissions.is_empty() {
                        return self.stop_screening(
                            &turn,
                            "The brief contains material that would be withheld",
                            &omissions,
                        );
                    }
                    let brief = input_attachment(&self.brief, &places);
                    let mut attachments = vec![("brief".into(), brief)];
                    attachments.extend(extra.iter().cloned());
                    let prompt = compose_prompt(&preamble, &attachments);
                    let prompt = self.infra(&turn, prompt)?;
                    self.record_writer_start(step, &turn, round, &root, &allowed)?;
                    prompt
                }
            };
            let data = self.ask(
                &turn,
                round,
                agent::ROLE,
                &writer,
                &output_schema,
                prompt,
                Some(&root),
                agent::validate,
            )?;
            let questions: Vec<String> = data["questions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|q| {
                    let text = q["text"].as_str()?;
                    let options = strings(&q["options"]);
                    Some(if options.is_empty() {
                        text.to_string()
                    } else {
                        format!("{text}\n{}", options.join("\n"))
                    })
                })
                .collect();
            let summary = data["summary"].as_str().unwrap_or("").to_string();
            let status = data["status"].as_str().unwrap_or("");
            if !planned && (status != "more" || !questions.is_empty()) {
                self.writer_progress(step, &turn, round, &root, &allowed, false)?;
            }
            if status == "more" && questions.is_empty() {
                if !planned {
                    let stalled =
                        self.writer_progress(step, &turn, round, &root, &allowed, n > 0)?;
                    if self.args.budget().is_some() && n > 0 && stalled == 0 {
                        used = used.saturating_add(1);
                    }
                    if stalled >= MAX_STALLED_TURNS {
                        let mut efforts = Vec::new();
                        for progress in self.journal.events().iter().rev().filter(|event| {
                            event["kind"] == "writer progress"
                                && event["writerStep"] == step
                                && event["round"] == round
                        }) {
                            if progress["changed"] != false {
                                break;
                            }
                            let done = self.journal.events().iter().rev().find(|event| {
                                event["kind"] == "done"
                                    && event["step"] == progress["step"]
                                    && event["attempt"] == progress["attempt"]
                            });
                            let Some(done) = done else { continue };
                            if done["result"]["status"] != "more"
                                || done["result"]["questions"]
                                    .as_array()
                                    .is_none_or(|questions| !questions.is_empty())
                            {
                                break;
                            }
                            let key = &done["key"];
                            let actual = self
                                .journal
                                .events()
                                .iter()
                                .find(|event| {
                                    event["kind"] == "writer turn receipt"
                                        && event["jobKey"] == *key
                                })
                                .and_then(|event| event["turn"]["actualEffort"].as_str());
                            let selected = self
                                .journal
                                .events()
                                .iter()
                                .find(|event| event["kind"] == "intent" && event["key"] == *key)
                                .and_then(|event| event["effort"].as_str());
                            let effort = writer_effort_label(actual, selected);
                            efforts.push(format!(
                                "{}: {effort}",
                                key.as_str().unwrap_or("unknown job")
                            ));
                        }
                        efforts.reverse();
                        let note = format!(
                            "{summary} Effort by unchanged turn: {}.",
                            efforts.join(", ")
                        );
                        return self.wait_for_writer_progress(&turn, round, Some(&note));
                    }
                } else if self.args.budget().is_some() && n > 0 {
                    // Preserve the original budgeted replay accounting.
                    let progress = self.journal.last("writer progress", &turn, attempt);
                    if progress.is_none_or(|event| {
                        event["changed"]
                            .as_bool()
                            .unwrap_or_else(|| event["noProgress"].as_u64() == Some(0))
                    }) {
                        used = used.saturating_add(1);
                    }
                }
                if self.args.budget().is_none() && n > 0 {
                    // Each recorded attempt consumes a turn, even when it made no progress.
                    // Count receipts on replay so a rerun cannot restore spent turns.
                    let attempts = self
                        .journal
                        .events()
                        .iter()
                        .filter(|event| {
                            event["kind"] == "writer progress"
                                && event["step"] == turn
                                && self.journal.events().iter().any(|done| {
                                    done["kind"] == "done"
                                        && done["step"] == turn
                                        && done["attempt"] == event["attempt"]
                                        && done["result"]["status"] == "more"
                                        && done["result"]["questions"]
                                            .as_array()
                                            .is_some_and(Vec::is_empty)
                                })
                        })
                        .count()
                        .max(1);
                    used = used.saturating_add(attempts as u32);
                }
                if used < continuations {
                    previous_summary = Some(summary);
                    n = n.saturating_add(1);
                    continue;
                }
            }
            let mut changes = Vec::new();
            if status == "done" && questions.is_empty() && !planned {
                let before = self.infra(
                    &turn,
                    snapshot["before"].as_object().ok_or_else(|| {
                        GatewayError("The saved writer baseline is missing.".into())
                    }),
                )?;
                let baseline_paths: Vec<_> = before.keys().cloned().collect();
                let state = candidate::writer_state(&root, &baseline_paths);
                let (dirty, digest) = self.infra(&turn, state)?;
                if let Some(saved) = self.journal.last("writer saved", &turn, attempt) {
                    if saved["workspaceDigest"] != digest {
                        return self.wait_apply_refusal(
                            &apply_step,
                            round,
                            "patch refused",
                            "The retained writer workspace differs from the saved proposal.",
                            None,
                        );
                    }
                } else {
                    let baseline: Map<_, _> = before
                        .iter()
                        .map(|(path, entry)| (path.clone(), entry["original"].clone()))
                        .collect();
                    let workspace_seq = self
                        .journal
                        .last("writer prepared", step, 1)
                        .map(|event| event["seq"].clone())
                        .unwrap_or(Value::Null);
                    let paths: Vec<_> = dirty.iter().filter(|path| patch::plain(path)).collect();
                    self.record_saved_write(
                        &turn,
                        round,
                        json!({
                            "paths": paths, "baselineBlobs": baseline,
                            "workspaceSeq": workspace_seq, "baselineTree": snapshot["tree"],
                        }),
                        Some(digest),
                    )?;
                }
                let outside: Vec<_> = dirty
                    .iter()
                    .filter(|path| patch::claimed_as(&self.claimed, path).is_none())
                    .cloned()
                    .collect();
                let keys = claim_keys(&outside);
                let (conflicts, owners) =
                    candidate::foreign_claims(&self.claims_dir, &self.args.label, &self.id, &keys);
                if !conflicts.is_empty() {
                    return self.wait_for_claim(&apply_step, round, conflicts, owners);
                }
                let approval = self.approved_paths(round);
                let mut paths = self.claimed.clone();
                paths.extend(
                    outside
                        .into_iter()
                        .filter(|path| self.scope_allows(&approval, path)),
                );
                let observed =
                    Git::with_preview(|| agent::changes(&root, &self.git, &snapshot, &paths));
                match observed {
                    Ok(agent::Changes::Scoped(scoped)) => changes = scoped,
                    Ok(agent::Changes::Outside(paths)) => {
                        return self.scope_decision(&apply_step, &turn, round, &paths)
                    }
                    Err(error) => {
                        return self.wait_apply_refusal(
                            &apply_step,
                            round,
                            "patch refused",
                            &error.0,
                            None,
                        )
                    }
                }
            }
            if status == "more" && questions.is_empty() {
                let question = "The writer reached its continuation limit. Grant 1 to 32 additional turns or close the run.";
                self.out.insert("status".into(), json!("waiting"));
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("{WRITER_LIMIT} at {turn}")),
                );
                self.out.insert("question".into(), json!(question));
                self.keep_claim = true;
                if !self.journal.last_event().is_some_and(|event| {
                    event["kind"] == "waiting"
                        && event["reason"] == WRITER_LIMIT
                        && event["step"] == turn
                }) {
                    let recorded = self.journal.append(json!({ "kind": "waiting", "step": turn, "writerStep": step, "round": round, "attempt": attempt, "reason": WRITER_LIMIT, "question": question }));
                    self.infra(&turn, recorded)?;
                }
                return Err(Halt);
            }
            for question in &questions {
                if !self.questions.contains(question) {
                    self.questions.push(question.clone());
                }
            }
            if !self.questions.is_empty() {
                self.out.insert("questions".into(), json!(self.questions));
            }
            let done = status == "done" && questions.is_empty();
            let accepted = accept_writer_jobs(
                &self.cfg,
                &self.journal,
                self.journal.events(),
                Some((step, round)),
            );
            self.infra(&turn, accepted)?;
            if done {
                gateway::delete_writer_threads(&mut self.journal, Some((step, round)));
            }
            return Ok(Patch {
                status: if done { "done" } else { "blocked" }.into(),
                summary,
                changes,
                unverified: vec![],
                questions,
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ask(
        &mut self,
        step: &str,
        round: u32,
        role: &str,
        pick: &Pick,
        schema: &Value,
        mut prompt: String,
        writer_workspace: Option<&Path>,
        validate: impl Fn(&Value) -> std::result::Result<(), String>,
    ) -> Step<Value> {
        self.step = step.to_string();
        let attached = self.attach_remarks(step, round, role, &mut prompt);
        self.infra(step, attached)?;
        let call = gateway::Call {
            id: &self.id,
            step,
            round,
            role,
            pick,
            schema,
            prompt,
            writer_workspace,
        };
        let browser = if writer_workspace.is_some() {
            Some(&self.browser)
        } else {
            None
        };
        let owner_private_places: Vec<_> = ["configuredPath", "path"]
            .into_iter()
            .filter_map(|key| self.browser[key].as_str().filter(|path| !path.is_empty()))
            .map(|path| (path.to_string(), "<browser>"))
            .collect();
        let result = if role == WRITER_GATEWAY_ROLE || role == agent::ROLE {
            gateway::ask_budgeted_writer(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                browser,
                &owner_private_places,
                validate,
            )
        } else {
            gateway::ask_budgeted(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                browser,
                &owner_private_places,
                validate,
            )
        };
        self.call_result(step, round, result)
    }

    fn call_result(
        &mut self,
        step: &str,
        round: u32,
        result: std::result::Result<Value, gateway::CallError>,
    ) -> Step<Value> {
        match result {
            Ok(data) => Ok(data),
            Err(gateway::CallError::Stop { at, reason }) if at == format!("budget at {step}") => {
                self.keep_claim = true;
                self.out.insert("stoppedAt".into(), json!(at));
                self.out.insert("status".into(), json!("waiting"));
                self.out.insert("question".into(), json!(reason));
                self.out.insert("next".into(), json!(format!("Extend the budget with zodchi flow budget {} --add-calls <n> or --add-minutes <n>, then resume.", self.id)));
                if !self.journal.last_event().is_some_and(|e| {
                    e["kind"] == "waiting" && e["reason"] == "budget" && e["step"] == step
                }) {
                    let record = self.journal.append(json!({ "kind": "waiting", "step": step, "round": round, "reason": "budget", "question": reason }));
                    self.infra(step, record)?;
                }
                Err(Halt)
            }
            Err(gateway::CallError::Stop { at, reason })
                if at == format!("provider safety at {step}") =>
            {
                self.out.insert("verdict".into(), json!("blocked"));
                self.out.insert("stoppedAt".into(), json!(at));
                self.out.insert("reason".into(), json!(reason));
                Err(Halt)
            }
            Err(gateway::CallError::Stop { at, reason }) => {
                self.halt_infra(step, at, reason);
                Err(Halt)
            }
            Err(gateway::CallError::Context { bytes }) => {
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("context too large at {step}")),
                );
                self.out.insert("next".into(), json!(format!("The request of {step} is {} KB with its required attachments, over the gateway's {} KB: split the package or claim fewer files. Nothing was submitted.", bytes / 1024, LIMIT_PROMPT / 1024)));
                Err(Halt)
            }
        }
    }

    // --------------------------------------------------------------------------------------------- apply

    fn apply_step(&mut self, step: &str, round: u32, p: &Patch) -> Step<()> {
        self.step = step.to_string();
        if let Some(done) = self.done(step) {
            return self.replay_apply(step, &done);
        }
        let attempt = self.attempt(step);
        if let Some(intent) = self.journal.last("intent", step, attempt).cloned() {
            // The saved plan must be the one the intent names, whole: a lost plan is never read as an empty patch.
            let file = intent["plan"].as_str().unwrap_or("").to_string();
            let plan = self
                .journal
                .read_value(&file)
                .and_then(|v| patch::Plan::from_json(&v))
                .filter(|p| {
                    sha256_hex(p.to_json().to_string()) == intent["digest"].as_str().unwrap_or("")
                });
            let Some(plan) = plan else {
                self.halt_infra(step, format!("unknown outcome at {step}"), format!("the saved plan {file} of the interrupted apply is missing or does not match the digest of its intent"));
                return Err(Halt);
            };
            for k in strings(&intent["claimAdded"]) {
                if patch::claimed_as(&self.claimed, &k).is_none() {
                    self.claimed.push(k);
                }
            }
            self.owns(step)?;
            let state = patch::reconcile(&self.git, &plan);
            match self.infra(step, state)? {
                "applied" => {}
                "partial" => {
                    let r = patch::apply(&self.git.root, &plan);
                    self.infra(step, r)?;
                }
                _ => {
                    self.halt_infra(step, format!("unknown outcome at {step}"), "a file of the patch is neither as before nor as after it; somebody else changed it".into());
                    return Err(Halt);
                }
            }
            let result = json!({ "paths": plan.after.keys().collect::<Vec<_>>(), "claimAdded": intent["claimAdded"], "exec": plan.exec });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return self.replay_apply(step, &result);
        }
        self.owns(step)?;
        // Outside the claim: refused, or the claim is extended under its lock before anything is written.
        let outside = patch::outside(p, &self.claimed);
        let mut added = Vec::new();
        if let Some(folder) = outside
            .iter()
            .find(|o| plain_ok(o) && self.git.root.join(o.as_str()).is_dir())
        {
            return self.wait_apply_refusal(
                step,
                round,
                "patch refused",
                &format!("{folder} is a folder; a patch names files."),
                None,
            );
        }
        if !outside.is_empty()
            && p.changes
                .iter()
                .all(|c| plain_ok(&c.path) && c.from.as_deref().is_none_or(plain_ok))
        {
            let keys = claim_keys(&outside);
            let (conflicts, owners) =
                candidate::foreign_claims(&self.claims_dir, &self.args.label, &self.id, &keys);
            if !conflicts.is_empty() {
                return self.wait_for_claim(step, round, conflicts, owners);
            }
            let approval = self.approved_paths(round);
            if !self.args.extend_claim {
                let requested: Vec<_> = outside
                    .iter()
                    .filter(|path| !self.scope_allows(&approval, path))
                    .cloned()
                    .collect();
                if !requested.is_empty() {
                    return self.scope_decision(
                        step,
                        step.strip_prefix("apply ").unwrap_or(step),
                        round,
                        &requested,
                    );
                }
            }
            let dirty = Git::with_preview(|| self.git.dirty());
            if let Some(path) = self
                .infra(step, dirty)?
                .into_iter()
                .find(|path| patch::claimed_as(&outside, path).is_some())
            {
                return self.wait_apply_refusal(
                    step,
                    round,
                    "stale patch",
                    &format!("The new claim would overwrite local work at {path}."),
                    None,
                );
            }
            let ext = claims::extend(&self.claims_dir, &self.args.label, &self.id, &keys);
            let conflicts = self.infra(step, ext)?;
            if !conflicts.is_empty() {
                let (current, owners) =
                    candidate::foreign_claims(&self.claims_dir, &self.args.label, &self.id, &keys);
                let owners = if current == conflicts { owners } else { vec![] };
                return self.wait_for_claim(step, round, conflicts, owners);
            }
            self.claimed.extend(outside.iter().cloned());
            added = outside;
        }
        let dropped: Vec<String> = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "protected dropped"
                    && event["step"] == step
                    && event["round"] == round
            })
            .flat_map(|event| strings(&event["paths"]))
            .collect();
        let mut retained = p.clone();
        retained.changes.retain(|change| {
            !self.scope_allows(&dropped, &change.path)
                && change
                    .from
                    .as_deref()
                    .is_none_or(|path| !self.scope_allows(&dropped, path))
        });
        let planned = Git::with_preview(|| {
            patch::plan(&self.git, &self.args, &self.seed, &retained, &self.claimed)
        });
        let planned = self.infra(step, planned)?;
        let plan = match planned {
            Ok(plan) => plan,
            Err(Refusal::Protected(paths)) => {
                self.out.insert("protectedChanged".into(), json!(paths));
                return self.scope_decision(
                    step,
                    step.strip_prefix("apply ").unwrap_or(step),
                    round,
                    &paths,
                );
            }
            Err(refusal) => {
                let (reason, detail) = match refusal {
                    Refusal::Outside(paths) => ("patch outside the claim", paths.join(", ")),
                    Refusal::Protected(paths) => ("protected change", paths.join(", ")),
                    Refusal::BadPath(why) => ("patch refused", why),
                    Refusal::Stale(why) => ("stale patch", why),
                    Refusal::EditConflict(why) => ("patch refused", why),
                };
                return self.wait_apply_refusal(step, round, reason, &detail, None);
            }
        };
        let file = format!("plans/{}.json", gateway::slug(step));
        let w = self.journal.write_value(&file, &plan.to_json());
        self.infra(step, w)?;
        let digest = sha256_hex(plan.to_json().to_string());
        let r = self.record_intent(
            step,
            round,
            "apply patch",
            &digest,
            json!({
                "plan": file, "claimAdded": added, "paths": plan.after.keys().collect::<Vec<_>>(),
            }),
        );
        self.infra(step, r)?;
        let a = patch::apply(&self.git.root, &plan);
        self.infra(step, a)?;
        cut(step);
        let result = json!({ "paths": plan.after.keys().collect::<Vec<_>>(), "claimAdded": added, "exec": plan.exec });
        let r = self.record_done(step, round, result.clone());
        self.infra(step, r)?;
        self.replay_apply(step, &result)
    }

    /// Before a write into the work tree: the pinned branch is checked out, and the claim is still this run's open
    /// claim with every claimed file. A claim closed or taken over meanwhile stops the run; nothing is written.
    fn owns(&mut self, step: &str) -> Step<()> {
        let on = self.git.branch();
        let on = self.infra(step, on)?;
        if on.as_deref() != Some(self.branch.as_str()) {
            let what = format!(
                "the run writes on {}, but {} is checked out: check it out again",
                self.branch,
                on.unwrap_or_else(|| "a detached HEAD".into())
            );
            self.halt_infra(
                step,
                format!("{step} (the branch of the run is not checked out)"),
                what,
            );
            return Err(Halt);
        }
        let keys: Vec<String> = self.claimed.iter().map(|c| c.to_lowercase()).collect();
        if !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys) {
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("{step} (the claim is not open)")),
            );
            self.out.insert("next".into(), json!(format!("The claim {} is no longer the open claim of this run with all its files (closed or taken over meanwhile). Nothing of {step} was written.", claims::file(&self.claims_dir, &self.args.label).display())));
            return Err(Halt);
        }
        Ok(())
    }

    /// The effect of a recorded apply on the run: its paths and claim extension, or its refusal.
    fn replay_apply(&mut self, step: &str, done: &Value) -> Step<()> {
        for k in strings(&done["claimAdded"]) {
            if patch::claimed_as(&self.claimed, &k).is_none() {
                self.claimed.push(k.clone());
            }
            let mut list: Vec<String> = self.out.get("claimAdded").map(strings).unwrap_or_default();
            if !list.contains(&k) {
                list.push(k);
                self.out.insert("claimAdded".into(), json!(list));
            }
        }
        for p in strings(&done["exec"]) {
            if !self.exec.contains(&p) {
                self.exec.push(p);
            }
        }
        let kind = done["refused"].as_str().unwrap_or("");
        if kind.is_empty() {
            for p in strings(&done["paths"]) {
                if !self.changed.contains(&p) {
                    self.changed.push(p);
                }
            }
            return Ok(());
        }
        let nothing = "Nothing of this patch was applied";
        let patch_note = format!("the patch is in the journal {}", self.journal.dir.display());
        match kind {
            "outside" => {
                let paths = strings(&done["paths"]);
                self.out.insert("outsideClaim".into(), json!(paths));
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("patch outside the claim at {step}")),
                );
                self.out.insert("next".into(), json!(format!("The writer's patch names files outside the claim: {}. {nothing}; {patch_note}. Add them to args.files (or run with args.extendClaim true) and start a new run.", paths.join(", "))));
            }
            "conflict" => {
                let c = strings(&done["conflicts"]);
                self.out.insert("conflicts".into(), json!(c));
                self.out.insert("stoppedAt".into(), json!("claim conflict"));
                self.out.insert("next".into(), json!(format!("The patch needs files that another open package claims: {}. {nothing}; settle it with that package.", c.join("; "))));
            }
            "protected" => {
                let paths = strings(&done["paths"]);
                self.out.insert("protectedChanged".into(), json!(paths));
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("protected checks changed at {step}")),
                );
                self.out.insert("next".into(), json!(format!("The patch changes or deletes existing checks: {}. A change must not edit the checks that judge it, so the package stopped before review. {nothing}; {patch_note}. If the change is right, start again with args.allowCheckChanges listing those paths.", paths.join(", "))));
            }
            _ => {
                let why = done["why"].as_str().unwrap_or("");
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!(
                        "{} at {step}: {why}",
                        if kind == "stale" {
                            "stale patch"
                        } else {
                            "patch refused"
                        }
                    )),
                );
                self.out
                    .insert("next".into(), json!(format!("{nothing}; {patch_note}.")));
            }
        }
        Err(Halt)
    }

    // --------------------------------------------------------------------------------------------- checks

    fn check_fix_history(
        &self,
        history: &[(Option<String>, Value)],
        direction: Option<&str>,
    ) -> Result<String> {
        let scrubber = Scrubber::new(&self.cfg)?;
        let logs = self.journal.file("logs");
        let count: usize = history
            .iter()
            .map(|(_, result)| result["evidence"].as_array().map_or(0, Vec::len))
            .sum();
        let budget = (24 * 1024 / count.max(1)).min(4096);
        let mut lines = Vec::new();
        for (step, result) in history {
            let mut places = self.private_places();
            if let Some(checkout) = result["checkout"].as_str() {
                places.push((checkout.to_string(), "<candidate>"));
            }
            if let Some(step) = step {
                lines.push(step.clone());
                if let Some(summary) = self
                    .done(step)
                    .and_then(|done| done["summary"].as_str().map(str::to_owned))
                {
                    let summary = scrubber.text(&summary, &places);
                    lines.push(
                        summary
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(512)
                            .collect(),
                    );
                }
            } else {
                lines.push("Initial failed checks:".into());
            }
            let evidence = result["evidence"].as_array().cloned().unwrap_or_default();
            for (i, entry) in evidence
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry["exitCode"] != 0)
            {
                let command: String = scrubber
                    .text(entry["command"].as_str().unwrap_or(""), &places)
                    .chars()
                    .take(512)
                    .collect();
                let output = entry["log"]
                    .as_str()
                    .map(Path::new)
                    .filter(|path| path.starts_with(&logs))
                    .map(|path| {
                        checks::review_output(path, budget, |text| scrubber.text(text, &places))
                    })
                    .unwrap_or_else(|| "[log unavailable]".into());
                let exit = if entry["exitCode"].is_null() {
                    "none".into()
                } else {
                    entry["exitCode"].to_string()
                };
                lines.push(format!(
                    "{} exit {exit}\nCommand: {command}\n{output}",
                    checks::name(&evidence, i)
                ));
            }
        }
        if let Some(direction) = direction {
            lines.push(format!(
                "Owner direction: {}",
                scrubber.text(direction, &self.private_places())
            ));
        }
        Ok(lines.join("\n\n"))
    }

    /// The checks of round n, with the configured fixes and any additional owner grants.
    fn checked(&mut self, n: u32, privacy_cycle: u32) -> Step<Value> {
        let checks_step = if privacy_cycle == 0 {
            format!("checks {n}")
        } else {
            format!("privacy {n}.{privacy_cycle} checks")
        };
        let mut res = self.run_checks(&checks_step, n, None)?;
        let grants: Vec<Value> = self
            .journal
            .events()
            .iter()
            .filter(|event| {
                event["kind"] == "writer grant"
                    && event["grantType"] == "check fixes"
                    && event["round"] == n
                    && event["privacyCycle"].as_u64().unwrap_or(0) == u64::from(privacy_cycle)
            })
            .cloned()
            .collect();
        let mut history = vec![(None, res.clone())];
        let mut used = 0u32;
        let mut granted = 0u32;
        while res["ok"] != true {
            let checkpoint = if used == 0 {
                checks_step.clone()
            } else {
                format!("{checks_step}.{used}")
            };
            let wait = self.journal.events().iter().rev().find(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == CHECK_FIX_LIMIT
                    && event["step"] == checkpoint
                    && event["round"] == n
                    && event["privacyCycle"].as_u64().unwrap_or(0) == u64::from(privacy_cycle)
                    && event["fixesUsed"] == used
            });
            if wait.is_some_and(|event| event["fixesGranted"].is_null()) {
                granted = granted.max(used.saturating_sub(self.args.fixes));
            }
            let grant = grants.iter().find(|event| {
                event["step"] == checkpoint
                    && event["fixesUsed"] == used
                    && (event["questionSeq"].is_null()
                        || wait.is_some_and(|w| event["questionSeq"] == w["seq"]))
            });
            if let Some(grant) = grant {
                granted = granted.saturating_add(
                    grant["turns"]
                        .as_u64()
                        .unwrap_or(0)
                        .min(u64::from(u32::MAX)) as u32,
                );
            }
            let f = used.saturating_add(1);
            let check_name = format!("{checks_step}.{f}");
            let fix_name = if privacy_cycle == 0 {
                format!("fix {n}.{f}")
            } else {
                format!("privacy {n}.{privacy_cycle} fix {f}")
            };
            let completed = self.done(&check_name).is_some();
            let beyond_cap = check_fix_decision(used, u32::MAX, 0, false, false, None).0
                == CheckFixAction::WaitForExpert;
            if beyond_cap && completed && self.done(&fix_name).is_none() {
                self.keep_claim = true;
                self.out.insert(
                    "stoppedAt".into(),
                    json!(format!("legacy check fix recovery at {fix_name}")),
                );
                self.out.insert(
                    "next".into(),
                    json!("Settle the old attempt and close or redefine the package."),
                );
                return Err(Halt);
            }
            if beyond_cap && !completed {
                let begun = self.journal.events().iter().any(|event| {
                    (event["step"] == fix_name
                        || event["step"] == format!("apply {fix_name}")
                        || event["step"] == check_name)
                        && (event["kind"] == "intent"
                            || event["kind"] == "done"
                            || event["kind"] == "writer prepared"
                            || event["kind"] == "writer turn started")
                });
                if begun {
                    self.keep_claim = true;
                    self.out.insert(
                        "stoppedAt".into(),
                        json!(format!("legacy check fix recovery at {fix_name}")),
                    );
                    self.out.insert(
                        "next".into(),
                        json!("Settle the old attempt and close or redefine the package."),
                    );
                    return Err(Halt);
                }
            }
            if !completed
                && check_fix_decision(used, self.args.fixes, granted, self.args.wave, false, None).0
                    != CheckFixAction::RunWriter
            {
                break;
            }
            // The writer sees each failed command by its source and number, and the end of its log without the
            // private folders and without lines that may hold a credential; the raw logs stay in the journal.
            let evidence = res["evidence"].as_array().cloned().unwrap_or_default();
            let mut places = self.private_places();
            if let Some(export) = res["checkout"].as_str() {
                places.push((export.to_string(), "<tmp>"));
            }
            let failures: Vec<String> = evidence
                .iter()
                .enumerate()
                .filter(|(_, e)| e["exitCode"] != json!(0))
                .map(|(i, e)| {
                    format!(
                        "{} exit {}{}\n```\n{}\n```",
                        checks::name(&evidence, i),
                        if e["exitCode"].is_null() {
                            "none".into()
                        } else {
                            e["exitCode"].to_string()
                        },
                        e["note"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .map(|s| format!(" ({})", checks::sanitize(s, &places)))
                            .unwrap_or_default(),
                        checks::sanitize(
                            &checks::tail(e["log"].as_str().unwrap_or(""), 8 * 1024),
                            &places
                        )
                    )
                })
                .collect();
            let step = fix_name;
            let direction = grant
                .and_then(|event| event["fixDirection"].as_str())
                .map(|text| format!("Owner direction: {text}"));
            let mut failure_text = failures.join("\n\n");
            if let Some(direction) = direction {
                failure_text.push_str("\n\n");
                failure_text.push_str(&direction);
            }
            let fix = self.writer_turn(
                &step,
                n,
                FIX,
                vec![("failures", failure_text)],
                vec![],
                res["tree"].as_str(),
            )?;
            if fix.status != "done" {
                return self.stop_blocked(&step, n, &fix);
            }
            self.apply_step(&format!("apply {step}"), n, &fix)?;
            self.set_changed();
            let next = self.run_checks(&format!("{checks_step}.{f}"), n, None)?;
            history.push((Some(step.clone()), next.clone()));
            let failure_shape = |result: &Value| -> Vec<_> {
                let mut places = places.clone();
                if let Some(export) = result["checkout"].as_str() {
                    places.push((export.to_string(), "<tmp>"));
                }
                result["evidence"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|e| e["exitCode"] != 0)
                    .map(|e| {
                        (
                            e["command"].clone(),
                            e["exitCode"].clone(),
                            checks::sanitize(
                                &checks::tail(e["log"].as_str().unwrap_or(""), 8192),
                                &places,
                            ),
                        )
                    })
                    .collect()
            };
            if self.args.budget().is_some()
                && next["ok"] == false
                && next["tree"].is_string()
                && next["tree"] == res["tree"]
                && failure_shape(&next) == failure_shape(&res)
            {
                res = next;
                res["noProgress"] = json!(true);
                break;
            }
            res = next;
            if res["ok"] != true {
                used = f;
            }
        }
        let mut expert_used = false;
        let checkpoint = if used == 0 {
            checks_step.clone()
        } else {
            format!("{checks_step}.{used}")
        };
        if res["ok"] != true
            && res["noProgress"] != true
            && !self.args.wave
            && check_fix_decision(used, self.args.fixes, granted, false, false, None).0
                == CheckFixAction::WaitForExpert
        {
            let answer = self
                .journal
                .events()
                .iter()
                .rev()
                .find(|event| {
                    event["kind"] == "rerun"
                        && event["answerType"] == CHECK_FIX_LIMIT
                        && event["ownerAnswer"] == "expert"
                        && event["step"] == checkpoint
                        && event["round"] == n
                        && event["fixesUsed"] == used
                        && event["privacyCycle"].as_u64().unwrap_or(0) == u64::from(privacy_cycle)
                        && self.journal.events().iter().any(|wait| {
                            wait["kind"] == "waiting"
                                && wait["reason"] == CHECK_FIX_LIMIT
                                && wait["step"] == checkpoint
                                && wait["seq"] == event["questionSeq"]
                        })
                })
                .cloned();
            if let Some(answer) = answer {
                let expert_step = if privacy_cycle == 0 {
                    format!("expert fix {n}")
                } else {
                    format!("privacy {n}.{privacy_cycle} expert fix")
                };
                let recorded = self
                    .journal
                    .events()
                    .iter()
                    .any(|event| event["kind"] == "intent" && event["step"] == expert_step)
                    || self.done(&expert_step).is_some();
                let failure_text = if recorded {
                    String::new()
                } else {
                    let built =
                        self.check_fix_history(&history, answer["expertDirection"].as_str());
                    self.infra(&expert_step, built)?
                };
                let expert = self.writer_turn_inner(
                    &expert_step,
                    n,
                    EXPERT_FIX,
                    vec![("failures", failure_text)],
                    vec![],
                    res["tree"].as_str(),
                    Some(&answer),
                )?;
                if expert.status == "done" {
                    self.apply_step(&format!("apply {expert_step}"), n, &expert)?;
                    self.set_changed();
                }
                res = self.run_checks(&format!("{checks_step}.expert"), n, None)?;
                expert_used = true;
            }
        }
        if res["ok"] != true && res["noProgress"] != true && !self.args.wave {
            if let (Some(project), Some(tree)) = (&self.project, res["tree"].as_str()) {
                // A grant can change this tree in the same round; keep each
                // waiting snapshot separate from the final round ref.
                let waiting_id = if privacy_cycle == 0 {
                    format!("{}/check-fixes/{n}", self.id)
                } else {
                    format!("{}/privacy-{n}-{privacy_cycle}/check-fixes/{n}", self.id)
                };
                let pin = candidate::pin(
                    project,
                    &self.git,
                    &waiting_id,
                    used.saturating_add(u32::from(expert_used)),
                    &self.base,
                    tree,
                    &self.args.label,
                );
                let mut retained = self.infra("pin candidate", pin)?;
                retained["round"] = json!(n);
                self.out.insert("candidate".into(), retained);
            }
            let evidence = res["evidence"].as_array().cloned().unwrap_or_default();
            let failures: Vec<String> = evidence
                .iter()
                .enumerate()
                .filter(|(_, e)| e["exitCode"] != 0)
                .map(|(i, e)| {
                    format!(
                        "{} exit {}",
                        checks::name(&evidence, i),
                        if e["exitCode"].is_null() {
                            "none".to_string()
                        } else {
                            e["exitCode"].to_string()
                        }
                    )
                })
                .collect();
            let step = if expert_used {
                format!("{checks_step}.expert")
            } else if used == 0 {
                checks_step.clone()
            } else {
                format!("{checks_step}.{used}")
            };
            let fix_word = if used == 1 { "fix" } else { "fixes" };
            let action = check_fix_decision(
                used,
                self.args.fixes,
                granted,
                self.args.wave,
                expert_used,
                None,
            )
            .0;
            let prior = self
                .journal
                .events()
                .iter()
                .rev()
                .find(|event| {
                    event["kind"] == "waiting"
                        && event["reason"] == CHECK_FIX_LIMIT
                        && event["step"] == step
                        && event["fixesGranted"] == granted
                })
                .cloned();
            let (model, model_note) = if action == CheckFixAction::WaitForExpert {
                if let Some(waiting) = &prior {
                    (
                        waiting["expertModel"].clone(),
                        waiting["modelNote"].as_str().unwrap_or("").to_string(),
                    )
                } else {
                    let run = self.journal.read_value("run.json").unwrap_or(Value::Null);
                    match expert_pick(&self.cfg, &run, None) {
                        Ok(pick) => (pick.to_json(), format!("Proposed expert: hardWriter {} {} {}.", pick.provider, pick.model, pick.effort)),
                        Err(why) => (Value::Null, format!("No proposed hardWriter model is available: {why}. Specify model in the answer.")),
                    }
                }
            } else {
                (Value::Null, String::new())
            };
            let instruction = match action {
                CheckFixAction::WaitForFix { max: 1 } => "Reply fix 1 for an additional fix, optionally followed by direction: <one sentence>, or close the run.".to_string(),
                CheckFixAction::WaitForFix { max } => format!("Reply fix 1 to fix {max} for additional fixes, optionally followed by direction: <one sentence>, or close the run."),
                CheckFixAction::WaitForExpert => format!("{model_note} Reply expert for one expert fix, optionally followed by model: <provider model effort> and direction: <one sentence>, or close the run."),
                _ => "The expert fix also failed. Close or redefine the package.".to_string(),
            };
            let question = format!(
                "Checks are still failing after {used} {fix_word}: {}. {instruction}",
                failures.join("; ")
            );
            self.out.insert("status".into(), json!("waiting"));
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("{CHECK_FIX_LIMIT} at {step}")),
            );
            self.out.insert("question".into(), json!(question));
            self.keep_claim = true;
            if !self.journal.last_event().is_some_and(|event| {
                event["kind"] == "waiting"
                    && event["reason"] == CHECK_FIX_LIMIT
                    && event["step"] == step
                    && event["fixesGranted"] == granted
                    && event["expertUsed"] == expert_used
            }) {
                let model_note = if action == CheckFixAction::WaitForExpert {
                    json!(model_note)
                } else {
                    Value::Null
                };
                let recorded = self.journal.append(json!({ "kind": "waiting", "step": step, "round": n, "attempt": self.attempt(&step), "reason": CHECK_FIX_LIMIT, "fixesUsed": used, "fixesGranted": granted, "privacyCycle": privacy_cycle, "expertUsed": expert_used, "expertModel": model, "modelNote": model_note, "question": question }));
                self.infra(&step, recorded)?;
            }
            return Err(Halt);
        }
        Ok(res)
    }

    /// One run of the checks on the candidate tree: the parent commit with the claimed paths from the work tree,
    /// exported to the repository's shared check checkout. The cheap checks first, then verify once they pass.
    ///
    /// The candidate tree, whatever brought it into the work tree, must leave the protected checks of the base as they
    /// were (content, mode, existence), except those args.allowCheckChanges names; else the package stops before
    /// review. An interrupted attempt reuses its saved command results and continues in the same checkout when
    /// available. An uncertain result or a replaced checkout that pending commands need requires a new attempt.
    fn run_checks(&mut self, step: &str, round: u32, full_tree: Option<&str>) -> Step<Value> {
        self.step = step.to_string();
        if let Some(d) = self.done(step) {
            if self.levels.is_some() && d["refused"] != "protected" {
                let selected = self.integration_plan(step, round, d["tree"].as_str().unwrap_or(""));
                let (plan, _) = self.infra(step, selected)?;
                if d["integration"]["plan"] != plan {
                    return self.infra(
                        step,
                        fail("The completed checks do not match the saved integration plan."),
                    );
                }
            }
            return self.checks_result(step, d);
        }
        let scratch = self.journal.file("tmp");
        let tree = match full_tree {
            Some(tree) => tree.to_string(),
            None => {
                let tree = self
                    .git
                    .candidate_tree(&self.head, &self.claimed, &self.exec, &scratch);
                self.infra(step, tree)?
            }
        };
        let changed = self.git.changes(&self.seed, &tree);
        let changed = self.infra(step, changed)?;
        let protected: Vec<String> = changed
            .into_iter()
            .filter(|(status, p)| {
                (status != "A" || args::is_project_configuration(p))
                    && is_protected(&self.args, p)
                    && !self.args.allow_check_changes.contains(&p.to_lowercase())
            })
            .map(|(_, p)| p)
            .collect();
        if !protected.is_empty() {
            let result = json!({ "ok": false, "tree": tree, "evidence": [], "refused": "protected", "paths": protected });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return self.checks_result(step, result);
        }
        let full = full_tree.is_some();
        let integration = if self.levels.is_some() {
            let selected = self.integration_plan(step, round, &tree);
            Some(self.infra(step, selected)?)
        } else {
            None
        };
        let integration_checks = integration.as_ref().map(|(_, commands)| {
            if self.args.wave {
                &[][..]
            } else {
                commands.as_slice()
            }
        });
        let has_commands = if full {
            !self.verify_plan.full_local.is_empty()
        } else {
            let has_verify = match integration_checks {
                Some(commands) => !commands.is_empty(),
                None => !self.verify_plan.verify.is_empty(),
            };
            !self.verify_plan.checks.is_empty() || has_verify
        };
        if !has_commands {
            let result = json!({ "ok": true, "tree": tree, "evidence": [] });
            let r = self.record_done(step, round, result.clone());
            self.infra(step, r)?;
            return Ok(result);
        }
        let attempt = self.attempt(step);
        let slot = checks::CheckSlot::acquire_for(
            &self.cfg.home,
            &mut self.journal,
            step,
            attempt,
            &self.check_paths,
        );
        let mut slot = self.infra(step, slot)?;
        self.reap_checks(step)?;
        let prior_runs = self
            .journal
            .events()
            .iter()
            .filter(|e| {
                e["kind"] == "intent"
                    && e["step"] == step
                    && e["effect"] == "run checks"
                    && e["attempt"] != attempt
            })
            .count();
        let name = gateway::slug(step);
        let name = if prior_runs == 0 {
            name
        } else {
            format!("{name}-retry-{}", prior_runs + 1)
        };
        let logs = self.journal.file(&format!("logs/{name}"));
        let batch = checks::CheckBatch {
            step,
            round,
            attempt,
            tree: &tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs_f64(self.args.check_timeout_min * 60.0),
            environment: checks::CommandEnvironment {
                repo: Some(Path::new(&self.args.repo)),
                extra: Some(&self.verify_plan.project().env),
            },
            checks: if full {
                ("project.full", &self.verify_plan.full_local)
            } else {
                (self.verify_plan.check_source, &self.verify_plan.checks)
            },
            verify: match integration_checks {
                Some(commands) => (verify::levels::INTEGRATION_SOURCE, commands),
                None if full => (self.verify_plan.verify_source, &[]),
                None => (
                    self.verify_plan.verify_source,
                    self.verify_plan.verify.as_slice(),
                ),
            },
        };
        let run = batch.run(
            &mut slot,
            &mut self.journal,
            &self.check_paths,
            &self.verify_plan.project().cache,
            |staging| self.git.checkout_for_checks(&tree, staging),
        );
        let (checkout, evidence) = match self.infra(step, run)? {
            checks::CheckOutcome::Finished { checkout, evidence } => (checkout, evidence),
            checks::CheckOutcome::Unknown(why) => {
                self.halt_infra(step, format!("unknown outcome at {step}"), why);
                return Err(Halt);
            }
        };
        let mut result = json!({ "ok": checks::passed(&evidence), "tree": tree, "checkout": checkout, "evidence": evidence });
        if let Some((plan, commands)) = integration {
            let receipts: Vec<_> = evidence
                .iter()
                .filter(|entry| entry["source"] == verify::levels::INTEGRATION_SOURCE)
                .cloned()
                .collect();
            let status = if self.args.wave {
                "deferred"
            } else if receipts.is_empty() {
                "not_run"
            } else if receipts.len() == commands.len() && checks::passed(&receipts) {
                "passed"
            } else {
                "failed"
            };
            result["integration"] = json!({ "status": status, "plan": plan, "evidence": receipts });
        }
        let r = self.record_done(step, round, result.clone());
        self.infra(step, r)?;
        cut(step);
        Ok(result)
    }

    /// One immutable selection per checks step, including across attempts of that step.
    fn integration_plan(
        &mut self,
        step: &str,
        round: u32,
        tree: &str,
    ) -> Result<(Value, Vec<String>)> {
        let policy = self.levels.as_ref().expect("managed verification");
        let events = self.journal.events();
        let mut saved = events
            .iter()
            .filter(|event| event["step"] == step && event["kind"] == "integration plan");
        if let Some(event) = saved.next() {
            let plan = &event["plan"];
            if saved.next().is_some()
                || event["round"] != round
                || event["digest"] != sha256_hex(plan.to_string())
            {
                return fail(format!("The saved integration plan for {step} is inconsistent. Recover the original journal before resuming."));
            }
            return Ok((plan.clone(), policy.replay(tree, plan)?));
        }
        if events.iter().any(|event| {
            event["step"] == step && (event["effect"] == "run checks" || event["kind"] == "done")
        }) {
            return fail(format!("The saved integration plan for {step} is missing. Recover the original journal before resuming."));
        }
        let plan = policy.select(&self.git, tree)?;
        let commands = policy.replay(tree, &plan)?;
        self.journal.append(
            json!({ "kind": "integration plan", "step": step, "round": round,
            "digest": sha256_hex(plan.to_string()), "plan": plan }),
        )?;
        cut(&format!("integration plan {step}"));
        Ok((plan, commands))
    }

    /// A recorded run of the checks; one that found changed protected checks stops the package before review.
    fn checks_result(&mut self, step: &str, d: Value) -> Step<Value> {
        if d["refused"] != json!("protected") {
            return Ok(d);
        }
        let paths = strings(&d["paths"]);
        self.out.insert("protectedChanged".into(), json!(paths));
        self.out.insert(
            "stoppedAt".into(),
            json!(format!("protected checks changed at {step}")),
        );
        self.out.insert("next".into(), json!(format!("The candidate tree changes or deletes existing checks: {}. A change must not edit the checks that judge it, so the package stopped before the checks ran and before review; nothing was committed. Restore them in the work tree, or, if the change is right, start again with args.allowCheckChanges listing those paths.", paths.join(", "))));
        Err(Halt)
    }

    /// Stops every check command of this run that started and has no recorded end, whatever step or attempt started
    /// it (by pid and start time), before checks start again; each one settled gets its end recorded. One that cannot
    /// be stopped, or an end the journal cannot record, stops the run.
    fn reap_checks(&mut self, step: &str) -> Step<()> {
        let result = checks::reap_unended(&mut self.journal);
        self.infra(step, result)
    }

    // --------------------------------------------------------------------------------------------- commit

    /// Commits the checked tree on the branch, path-limited by construction (the parent's tree with the claimed
    /// paths only), after rechecking the branch, the claim and the work tree. Never pushes.
    fn commit(&mut self, n: u32, privacy_cycle: u32, checks: &Value, stamp: &str) -> Step<Value> {
        let step = if privacy_cycle == 0 {
            format!("commit {n}")
        } else {
            format!("privacy {n}.{privacy_cycle} commit")
        };
        self.step = step.clone();
        if let Some(done) = self.done(&step) {
            if let Some(c) = done["commit"].as_str() {
                self.head = c.to_string();
            }
            return Ok(done);
        }
        let attempt = self.attempt(&step);
        let tree = checks["tree"].as_str().unwrap_or("").to_string();
        let events = self.journal.events();
        let intent = events
            .iter()
            .rev()
            .find(|e| e["kind"] == "intent" && e["step"] == step)
            .cloned();
        let made = events
            .iter()
            .rev()
            .find(|e| e["kind"] == "made" && e["step"] == step)
            .and_then(|e| e["commit"].as_str())
            .map(String::from);
        let pending_index = events
            .iter()
            .rev()
            .find(|e| {
                e["step"] == step && (e["kind"] == "index planned" || e["kind"] == "index restored")
            })
            .filter(|e| e["kind"] == "index planned")
            .map(|e| strings(&e["paths"]));
        if let Some(intent) = &intent {
            let parent = intent["parent"].as_str().unwrap_or("");
            let tip = self.git.rev(&self.branch);
            let tip = self.infra(&step, tip)?;
            if made.as_deref() == Some(tip.as_str()) {
                return self.commit_receipt(&step, n, parent, &tip, &tree);
            }
            if let (Some(paths), Some(commit)) = (pending_index, &made) {
                let restored = self.restore_index(&step, n, parent, commit, &tip, &paths);
                self.infra(&step, restored)?;
            }
            if tip != parent {
                self.halt_infra(&step, format!("unknown outcome at {step}"), format!("the branch {} moved to {tip}, which is not the commit this run made for round {n} on {parent} ({})", self.branch, made.as_deref().unwrap_or("none was recorded")));
                return Err(Halt);
            }
        }
        // Recheck the base, the claim and the tree that was checked.
        let tip = self.git.rev(&self.branch);
        let tip = self.infra(&step, tip)?;
        let on = self.git.branch();
        let on = self.infra(&step, on)?;
        if tip != self.head || on.as_deref() != Some(self.branch.as_str()) {
            self.out
                .insert("stoppedAt".into(), json!("commit (the branch moved)"));
            self.out.insert("next".into(), json!(format!("{} is at {tip} (checked out: {}), not at {}: somebody else committed or switched branches during the run. Nothing of round {n} was committed; the work stays in the work tree.", self.branch, on.unwrap_or_else(|| "detached".into()), self.head)));
            return Err(Halt);
        }
        let keys: Vec<String> = self.claimed.iter().map(|c| c.to_lowercase()).collect();
        if !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys) {
            self.out
                .insert("stoppedAt".into(), json!("commit (the claim is not open)"));
            self.out.insert("next".into(), json!(format!("The claim {} is no longer the open claim of this run with all its files. Nothing of round {n} was committed.", claims::file(&self.claims_dir, &self.args.label).display())));
            return Err(Halt);
        }
        let scratch = self.journal.file("tmp");
        let now = self
            .git
            .candidate_tree(&self.head, &self.claimed, &self.exec, &scratch);
        let now = self.infra(&step, now)?;
        if now != tree {
            self.out.insert(
                "stoppedAt".into(),
                json!("commit (the work tree changed after the checks)"),
            );
            self.out.insert("next".into(), json!(format!("A claimed file changed in the work tree after the checks of round {n} ran: the checked tree {tree} is not the tree now ({now}). Nothing was committed.")));
            return Err(Halt);
        }
        let parent_tree = self.git.rev(&format!("{}^{{tree}}", self.head));
        let parent_tree = self.infra(&step, parent_tree)?;
        if parent_tree == tree {
            let receipt = json!({ "commit": null, "parent": self.head, "tree": tree, "note": "nothing to commit" });
            let r = self.record_done(&step, n, receipt.clone());
            self.infra(&step, r)?;
            return Ok(receipt);
        }
        let parent = self.head.clone();
        let message = format!("{}: round {n}\n\n{stamp}\n", self.args.label);
        if intent.is_none() {
            let r = self.record_intent(
                &step,
                n,
                "commit",
                &sha256_hex(format!("{parent}{tree}{message}")),
                json!({ "parent": parent, "tree": tree, "ref": self.branch, "message": message }),
            );
            self.infra(&step, r)?;
        }
        let commit = match made {
            Some(commit) => commit,
            None => {
                let made = self.git.run_env(
                    &["commit-tree", &tree, "-p", &parent, "-F", "-"],
                    &[],
                    Some(message.as_bytes()),
                );
                let commit = self.infra(&step, made)?.trim().to_string();
                let r = self.journal.append(json!({ "kind": "made", "step": step, "round": n, "attempt": attempt, "commit": commit }));
                self.infra(&step, r)?;
                commit
            }
        };
        // The index entries of the claimed paths follow the commit before the branch does, so that after the branch
        // moved the engine never has to touch the index again: an entry that differs from the commit then is
        // somebody's staging. Staged entries that are neither the parent's nor the commit's are somebody's work
        // already: nothing is published.
        let paths = self.index_paths(&parent, &commit);
        let paths = self.infra(&step, paths)?;
        let from_parent = self.git.staged_paths(&parent, &paths);
        let from_parent = self.infra(&step, from_parent)?;
        let from_commit = self.git.staged_paths(&commit, &paths);
        let from_commit = self.infra(&step, from_commit)?;
        let conflicts: Vec<_> = from_commit
            .iter()
            .filter(|p| from_parent.contains(p))
            .cloned()
            .collect();
        if !conflicts.is_empty() {
            let why = format!(
                "staged changes in {} are neither the parent's nor the round's commit",
                conflicts.join(", ")
            );
            self.halt_infra(&step, format!("{step} (staged work in claimed files)"), why);
            return Err(Halt);
        }
        // Only paths that differed from the candidate initially belong to our index transition. Remember them
        // before reset so an interrupted publication can still undo them without touching already-staged work.
        let r = self.journal.append(json!({ "kind": "index planned", "step": step, "round": n, "attempt": attempt, "paths": from_commit }));
        self.infra(&step, r)?;
        let changed = self.git.reset_index_paths(&commit, &from_commit);
        self.infra(&step, changed)?;
        cut(&format!("index {n}"));
        let moved = self.git.run(&[
            "update-ref",
            "-m",
            &format!("zodchi flow {}: round {n}", self.args.label),
            &self.branch,
            &commit,
            &parent,
        ]);
        if let Err(error) = moved {
            let tip = match self.git.rev(&self.branch) {
                Ok(tip) => tip,
                Err(read_error) => {
                    self.halt_infra(
                        &step,
                        format!("unknown outcome at {step}"),
                        format!(
                            "{}; could not verify the branch tip: {}",
                            error.0, read_error.0
                        ),
                    );
                    return Err(Halt);
                }
            };
            if tip == commit {
                return self.commit_receipt(&step, n, &parent, &commit, &tree);
            }
            let restored = self.restore_index(&step, n, &parent, &commit, &tip, &from_commit);
            let why = match restored {
                Ok(()) => error.0,
                Err(rollback) => format!(
                    "{}; restoring the run's index entries failed: {}",
                    error.0, rollback.0
                ),
            };
            let stop = if tip == parent {
                "infrastructure"
            } else {
                "unknown outcome"
            };
            self.halt_infra(&step, format!("{stop} at {step}"), why);
            return Err(Halt);
        }
        cut(&step);
        self.commit_receipt(&step, n, &parent, &commit, &tree)
    }

    /// Restore the run's index entries while keeping any staging and branch changes made by someone else.
    fn restore_index(
        &mut self,
        step: &str,
        round: u32,
        parent: &str,
        candidate: &str,
        tip: &str,
        paths: &[String],
    ) -> Result<()> {
        if !paths.is_empty() {
            if self.git.branch()?.as_deref() != Some(self.branch.as_str()) {
                return fail("the checked-out branch changed; its index was left in place");
            }
            let externally_staged = self.git.staged_paths(candidate, paths)?;
            let published_changes: Vec<_> = self
                .git
                .changes(parent, tip)?
                .into_iter()
                .map(|(_, path)| path)
                .collect();
            let ours: Vec<_> = paths
                .iter()
                .filter(|p| !externally_staged.contains(p) && !published_changes.contains(p))
                .cloned()
                .collect();
            self.git.reset_index_paths(parent, &ours)?;
        }
        self.journal.append(json!({ "kind": "index restored", "step": step, "round": round, "attempt": self.attempt(step) }))?;
        Ok(())
    }

    /// The claimed paths the parent or the commit holds: those whose index entries follow the round's commit.
    fn index_paths(&self, parent: &str, commit: &str) -> Result<Vec<String>> {
        let mut out = Vec::new();
        for p in &self.claimed {
            if self.git.exists_at(commit, p)? || self.git.exists_at(parent, p)? {
                out.push(p.clone());
            }
        }
        Ok(out)
    }

    /// After the branch moved to the round's commit: the receipt goes into the journal. The index is never touched
    /// here (its entries followed the commit before the branch moved); claimed entries that differ from the commit
    /// now are somebody's staging since, left as they are and named in the receipt. The claim, with every path it was
    /// extended by, must still be this run's.
    fn commit_receipt(
        &mut self,
        step: &str,
        n: u32,
        parent: &str,
        commit: &str,
        tree: &str,
    ) -> Step<Value> {
        let keys: Vec<String> = self.claimed.iter().map(|c| c.to_lowercase()).collect();
        if !claims::holds(&self.claims_dir, &self.args.label, &self.id, &keys) {
            self.out.insert(
                "stoppedAt".into(),
                json!(format!("{step} (the claim is not open)")),
            );
            self.out.insert("next".into(), json!(format!("The round's commit {commit} is on {}, but the claim {} is no longer the open claim of this run with all its files (closed, narrowed or taken over meanwhile). The index was left as it is; nothing was reviewed.", self.branch, claims::file(&self.claims_dir, &self.args.label).display())));
            return Err(Halt);
        }
        let on = self.git.branch();
        let on = self.infra(step, on)?;
        let mut left = Vec::new();
        if on.as_deref() == Some(self.branch.as_str()) {
            let paths = self.index_paths(parent, commit);
            let paths = self.infra(step, paths)?;
            let staged = self.git.staged_paths(commit, &paths);
            left = self.infra(step, staged)?;
        }
        let files = self
            .git
            .run(&["diff", "--name-only", "--no-renames", parent, commit]);
        let files: Vec<String> = self.infra(step, files)?.lines().map(String::from).collect();
        let mut receipt =
            json!({ "commit": commit, "parent": parent, "tree": tree, "files": files });
        if !left.is_empty() {
            receipt["indexLeft"] = json!(left);
            self.out.insert("indexLeft".into(), json!(format!("Staged entries of {} differ from the round's commit {commit} and were left as they are: they are somebody's staging (git diff --cached shows them).", left.join(", "))));
        }
        let r = self.record_done(step, n, receipt.clone());
        self.infra(step, r)?;
        self.head = commit.to_string();
        Ok(receipt)
    }

    // --------------------------------------------------------------------------------------------- review

    fn review_round(&mut self, round: &ReviewRound<'_>) -> Step<RoundVerdict> {
        let previous_writer_review = self.review_number;
        let mut reply = None;
        loop {
            self.review_number += 1;
            let step = format!("review {}", self.review_number);
            let (review, reported) =
                self.review(round, &step, previous_writer_review, reply.as_ref())?;
            let findings = strings(&review["findings"]);
            let raw = self
                .journal
                .read_value(&format!("reviews/review-{}.json", self.review_number))
                .ok_or_else(|| GatewayError("The recorded review is missing.".into()));
            let raw = self.infra(&step, raw)?;
            let saved = self
                .journal
                .events()
                .iter()
                .find(|event| event["kind"] == "findings ledger" && event["step"] == step)
                .cloned();
            let ledger = if let Some(event) = saved {
                event["findings"].as_array().cloned().unwrap_or_default()
            } else {
                let previous = findings_ledger(self.journal.events());
                let staging = if round.commit["staging"].is_object() {
                    &round.commit["staging"]
                } else {
                    round.commit
                };
                let parent = staging["parent"].as_str().unwrap_or("");
                let commit = staging["commit"].as_str().unwrap_or(parent);
                let mut changed = HashSet::new();
                for finding in raw["findings"].as_array().into_iter().flatten() {
                    if let Some((path, line)) =
                        finding_location(finding["location"].as_str().unwrap_or(""))
                    {
                        let diff = self.git.run(&[
                            "diff",
                            "--no-color",
                            "--no-ext-diff",
                            "--no-textconv",
                            "--no-renames",
                            "--unified=0",
                            "--inter-hunk-context=0",
                            parent,
                            commit,
                            "--",
                            path,
                        ]);
                        let diff = self.infra(&step, diff)?;
                        if line.map_or(!diff.is_empty(), |line| changed_line_in_diff(&diff, line)) {
                            changed.insert(finding["location"].as_str().unwrap_or("").to_string());
                        }
                    }
                }
                let ledger = if raw["verdict"] == "blocked" && findings.is_empty() {
                    previous
                } else {
                    advance_findings_ledger(
                        &previous,
                        round.n,
                        raw["findings"].as_array().map(Vec::as_slice).unwrap_or(&[]),
                        |location| changed.contains(location),
                    )
                };
                let assessed = !(raw["verdict"] == "blocked" && findings.is_empty());
                let record = self.journal.append(json!({ "kind": "findings ledger", "step": step, "round": round.n, "assessed": assessed, "findings": ledger }));
                self.infra(&step, record)?;
                ledger
            };
            self.out.insert("findings".into(), json!(ledger));
            let important: Vec<String> = ledger
                .iter()
                .filter(|entry| {
                    entry["deferred"] != true
                        && severity(entry["severity"].as_str().unwrap_or("")) == "important"
                        && entry["history"]
                            .as_array()
                            .and_then(|h| h.last())
                            .is_some_and(|h| h["state"] != "closed")
                })
                .map(|entry| finding_text(&entry["finding"], "important"))
                .collect();
            let word = review["verdict"].as_str().unwrap_or("");
            let blocked_on_gaps = word == "blocked" && findings.is_empty();
            let verdict =
                if word == "blocked" || (word == "changes_requested" && findings.is_empty()) {
                    "blocked"
                } else if !important.is_empty() {
                    "changes_requested"
                } else {
                    "approved"
                };
            let active_findings = ledger
                .iter()
                .filter(|entry| {
                    entry["deferred"] != true
                        && entry["history"]
                            .as_array()
                            .and_then(|h| h.last())
                            .is_some_and(|h| h["state"] != "closed")
                })
                .map(|entry| {
                    finding_text(
                        &entry["finding"],
                        severity(entry["severity"].as_str().unwrap_or("")),
                    )
                })
                .collect();
            let mut outcome = RoundVerdict {
                review,
                findings: active_findings,
                important,
                verdict,
            };
            let reported = blocked_on_gaps.then_some(reported);
            let writer_findings = self.track_gaps(round.n, &step, &outcome.review, reported)?;
            let mut waiting = false;
            if blocked_on_gaps {
                if !writer_findings.is_empty() {
                    outcome.findings = writer_findings.clone();
                    outcome.important = writer_findings;
                    outcome.verdict = "changes_requested";
                } else if self.gaps.iter().any(|gap| gap.state == GapState::Open) {
                    waiting = true;
                } else {
                    outcome.verdict = if outcome.important.is_empty() {
                        "approved"
                    } else {
                        "changes_requested"
                    };
                }
            }
            self.show_review_round(round, &outcome);
            if waiting {
                let answer = self.review_gap_reply(round.n, &step)?;
                if answer
                    .decisions
                    .iter()
                    .any(|decision| decision.option != GapOption::Accept)
                {
                    reply = Some(answer);
                    continue;
                }
                outcome.verdict = if outcome.important.is_empty() {
                    "approved"
                } else {
                    "changes_requested"
                };
                self.show_review_round(round, &outcome);
            }
            return Ok(outcome);
        }
    }

    fn show_review_round(&mut self, round: &ReviewRound<'_>, outcome: &RoundVerdict) {
        self.out
            .insert("openFindings".into(), json!(outcome.findings));
        self.out.insert("verdict".into(), json!(outcome.verdict));
        self.push_round(json!({
            "n": round.n, "checks": round.checks, "commit": round.commit, "review": outcome.review,
            "verification": round.verification, "verdict": outcome.verdict,
        }));
    }

    fn record_gaps(&mut self, step: &str, round: u32, attempt: u32, gaps: Vec<Value>) -> Step<()> {
        if !gaps.is_empty() && self.journal.last("gaps", step, attempt).is_none() {
            let record = self.journal.append(json!({
                "kind": "gaps", "step": step, "round": round, "attempt": attempt, "gaps": gaps,
            }));
            self.infra(step, record)?;
        }
        Ok(())
    }

    fn track_gaps(
        &mut self,
        round: u32,
        step: &str,
        review: &Value,
        reported: Option<Vec<GapEvidence>>,
    ) -> Step<Vec<String>> {
        let (mut accepted, mut previous): (Vec<_>, Vec<_>) = std::mem::take(&mut self.gaps)
            .into_iter()
            .partition(|gap| gap.state == GapState::Accepted);
        let mut current = Vec::new();
        if let Some(reported) = reported {
            if reported.is_empty() {
                current.push(ReviewGap {
                    id: format!("g{}-0", self.review_number),
                    evidence: GapEvidence {
                        what: review["summary"]
                            .as_str()
                            .unwrap_or("The reviewer could not establish enough evidence.")
                            .to_string(),
                        why: "The reviewer did not name a specific evidence gap.".into(),
                        writer_closeable: false,
                    },
                    state: GapState::Open,
                });
            }
            // An accepted gap stays waived. Match each remaining report to at most one unresolved gap,
            // including one sent to a writer or re-review that has yet to settle it.
            for (index, evidence) in reported.into_iter().enumerate() {
                let identity = gap_identity(&evidence.what);
                let id = match previous
                    .iter()
                    .position(|gap| gap_identity(&gap.evidence.what) == identity)
                {
                    Some(index) => previous.remove(index).id,
                    None if accepted
                        .iter()
                        .any(|gap| gap_identity(&gap.evidence.what) == identity) =>
                    {
                        continue
                    }
                    None => format!("g{}-{}", self.review_number, index + 1),
                };
                let state = if evidence.writer_closeable && round < self.args.rounds {
                    GapState::Finding
                } else {
                    GapState::Open
                };
                current.push(ReviewGap {
                    id,
                    evidence,
                    state,
                });
            }
        }
        for gap in &mut previous {
            gap.state = GapState::Superseded;
        }
        let writer_findings = current
            .iter()
            .filter(|gap| gap.state == GapState::Finding)
            .map(|gap| gap_finding_text(&gap.id, &gap.evidence.what, &gap.evidence.why))
            .collect();
        if !current.is_empty() || !previous.is_empty() {
            let snapshot = current
                .iter()
                .chain(&previous)
                .chain(&accepted)
                .map(ReviewGap::to_json)
                .collect();
            self.record_gaps(step, round, self.attempt(step), snapshot)?;
        }
        accepted.extend(current);
        self.gaps = accepted;
        Ok(writer_findings)
    }

    fn review_gap_reply(&mut self, round: u32, review_step: &str) -> Step<GapReply> {
        let step = format!("{REVIEW_GAPS} {}", self.review_number);
        let attempt = self.attempt(review_step);
        if let Some(event) = self.journal.last("rerun", &step, attempt) {
            let seq = event["seq"].as_u64().expect("journal sequence");
            let decisions = event["ownerAnswer"]
                .as_array()
                .and_then(|answers| {
                    answers
                        .iter()
                        .map(GapDecision::from_json)
                        .collect::<Option<Vec<_>>>()
                })
                .ok_or_else(|| GatewayError("The saved review gap reply is unreadable.".into()));
            let decisions = self.infra(&step, decisions)?;
            let mut changed = Vec::with_capacity(decisions.len());
            for decision in &decisions {
                let gap = self
                    .gaps
                    .iter_mut()
                    .find(|gap| gap.id == decision.id)
                    .expect("validated gap id");
                gap.state = match decision.option {
                    GapOption::Accept => GapState::Accepted,
                    GapOption::Attach => GapState::ContextAttached,
                    GapOption::ReviewAgain => GapState::ReviewAgain,
                };
                changed.push(gap.to_json());
            }
            self.record_gaps(&step, round, attempt, changed)?;
            return Ok(GapReply { seq, decisions });
        }
        let gaps: Vec<_> = self
            .gaps
            .iter()
            .filter(|gap| gap.state == GapState::Open)
            .collect();
        let items = gaps
            .iter()
            .map(|gap| {
                format!(
                    "- {}  {}\n  {}",
                    gap.id, gap.evidence.what, gap.evidence.why
                )
            })
            .collect::<Vec<_>>();
        let question = format!(
            "The reviewer needs a decision on each of these evidence gaps.\n{}\n\n\
             For each gap, use `<gap id>: accept`, `<gap id>: attach context or verification`, or `<gap id>: review again`. \
             Put any supporting material under that gap's line.", items.join("\n"),
        );
        let gaps: Vec<_> = gaps.into_iter().map(ReviewGap::to_json).collect();
        if !self.journal.last_event().is_some_and(|event| {
            event["kind"] == "waiting"
                && event["step"] == step
                && event["attempt"] == attempt
                && event["reason"] == REVIEW_GAPS
        }) {
            let record = self.journal.append(json!({
                "kind": "waiting", "step": step, "round": round, "attempt": attempt, "reason": REVIEW_GAPS,
                "question": question, "gaps": gaps, "options": GapOption::ALL.map(GapOption::label),
            }));
            self.infra(&step, record)?;
        }
        self.out.insert("status".into(), json!("waiting"));
        self.out.insert("stoppedAt".into(), json!(REVIEW_GAPS));
        self.out.insert("question".into(), json!(question));
        self.out.insert("openGaps".into(), json!(gaps));
        self.out.insert(
            "next".into(),
            json!(format!(
                "Use zodchi flow reply {} --file <text>, then resume.",
                self.id
            )),
        );
        self.keep_claim = true;
        Err(Halt)
    }

    /// The owner requested one new review of the same candidate. Save the reply's sequence on the
    /// gateway intent, reserve its budget once per attempt, and keep the same key across dispatch and recovery.
    /// An explicit rerun after a stop starts a new attempt with the same reply.
    fn call_gap_review(
        &mut self,
        step: &str,
        round: u32,
        pick: &Pick,
        mut prompt: String,
        reply_seq: u64,
        validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
    ) -> std::result::Result<Value, gateway::CallError> {
        let attempt = self.attempt(step);
        let schema = package_review_schema(pick);
        let stop = |at, reason| gateway::CallError::Stop {
            at: format!("{at} at {step}"),
            reason,
        };
        let infra = |error: GatewayError| stop("infrastructure", error.0);
        if self.done(step).is_none() && self.journal.last("safety blocked", step, attempt).is_none()
        {
            let intent = self.journal.last("intent", step, attempt);
            if intent.is_none()
                && self
                    .args
                    .budget()
                    .is_some_and(|budget| budget.exhausted(&self.journal))
            {
                return Err(stop(
                    "budget",
                    "The package budget for new model calls is exhausted.".into(),
                ));
            }
            let key = gateway::base_key(&self.id, step, attempt);
            let exec = executor::for_pick(&self.cfg, pick)
                .map_err(|reason| stop("infrastructure", reason))?;
            let dispatch = if let Some(intent) = intent {
                if intent["gapReplySeq"] != reply_seq || intent["key"] != key {
                    return Err(stop(
                        "unknown outcome",
                        format!("The saved review intent does not match gap reply {reply_seq}."),
                    ));
                }
                // The server executor has its own account-bound recovery for an intent with a missing key.
                // For a local executor, recover an absent key only inside the gateway's retention window
                // and before a submission receipt. A known job is always reattached below.
                const RECOVERY_WINDOW_MS: i128 = 6 * 86_400_000;
                let recent = intent["at"]
                    .as_str()
                    .and_then(parse_iso_ms)
                    .is_some_and(|at| now_ms() - at < RECOVERY_WINDOW_MS);
                let submitted = self.journal.last("submitted", step, attempt).is_some();
                if matches!(exec.name(), "local-gateway" | "claude")
                    && intent["executor"] == exec.name()
                    && recent
                    && !submitted
                    && !exec.exists(&key)
                {
                    let stored = intent["request"]
                        .as_str()
                        .and_then(|file| self.journal.read_value(file))
                        .filter(|stored| intent["digest"] == sha256_hex(stored.to_string()))
                        .ok_or_else(|| {
                            stop(
                                "unknown outcome",
                                format!("The saved request for {key} is missing or changed."),
                            )
                        })?;
                    Some(stored)
                } else {
                    None
                }
            } else {
                self.attach_remarks(step, round, REVIEWER_GATEWAY_ROLE, &mut prompt)
                    .map_err(infra)?;
                prompt.push_str(
                    &gateway::owner_suffix(&self.journal, &self.cfg, &self.private_places())
                        .map_err(infra)?,
                );
                if prompt.len() > LIMIT_PROMPT {
                    return Err(gateway::CallError::Context {
                        bytes: prompt.len(),
                    });
                }
                let role = exec
                    .role(REVIEWER_GATEWAY_ROLE, pick, &schema)
                    .map_err(infra)?;
                let mut stored = json!({ "role": role, "prompt": prompt });
                if stored["role"]["mode"] == "work" {
                    stored["keepThread"] = json!(false);
                }
                gateway::allow_credits(exec.as_ref(), &self.cfg, &mut stored);
                let file = format!("requests/{key}.json");
                self.journal.write_value(&file, &stored).map_err(infra)?;
                self.record_intent(step, round, "gateway job", &sha256_hex(stored.to_string()), json!({
                    "key": key, "request": file, "role": REVIEWER_GATEWAY_ROLE, "model": pick.model,
                    "effort": pick.effort, "executor": exec.name(), "gapReplySeq": reply_seq,
                })).map_err(infra)?;
                Some(stored)
            };
            if let Some(stored) = dispatch {
                cut(&format!("intent {step}"));
                eprintln!(
                    "{}: {step} · {}/{} {} · {key}",
                    self.id, pick.provider, pick.model, pick.effort
                );
                let created = exec.submit(&key, &stored).map_err(infra)?;
                cut(&format!("submit {step}"));
                self.journal.append(json!({
                    "kind": "submitted", "step": step, "attempt": attempt, "key": key, "created": created,
                })).map_err(infra)?;
            }
        }
        let call = gateway::Call {
            id: &self.id,
            step,
            round,
            role: REVIEWER_GATEWAY_ROLE,
            pick,
            schema: &schema,
            prompt: String::new(),
            writer_workspace: None,
        };
        gateway::ask_without_resubmission_normalizing(&mut self.journal, &self.cfg, call, validate)
    }

    fn call_check_expert(
        &mut self,
        step: &str,
        round: u32,
        pick: &Pick,
        mut prompt: String,
        reply_seq: u64,
        validate: impl Fn(&mut Value) -> std::result::Result<(), String>,
    ) -> std::result::Result<Value, gateway::CallError> {
        let attempt = self.attempt(step);
        if self.journal.events().iter().any(|event| {
            event["kind"] == "intent" && event["step"] == step && event["attempt"] != attempt
        }) {
            return Err(gateway::CallError::Stop { at: format!("unknown outcome at {step}"), reason: "An expert request already exists; reconcile its original attempt before closing or redefining the package.".into() });
        }
        let schema = schema(self.patch_schema);
        let stop = |at, reason| gateway::CallError::Stop {
            at: format!("{at} at {step}"),
            reason,
        };
        let infra = |error: GatewayError| stop("infrastructure", error.0);
        if self.done(step).is_none() && self.journal.last("safety blocked", step, attempt).is_none()
        {
            let intent = self.journal.last("intent", step, attempt);
            if intent.is_none()
                && self
                    .args
                    .budget()
                    .is_some_and(|budget| budget.exhausted(&self.journal))
            {
                return Err(stop(
                    "budget",
                    "The package budget for new model calls is exhausted.".into(),
                ));
            }
            let key = gateway::base_key(&self.id, step, attempt);
            let exec = executor::for_pick(&self.cfg, pick)
                .map_err(|reason| stop("infrastructure", reason))?;
            let dispatch = if let Some(intent) = intent {
                if intent["expertAnswerSeq"] != reply_seq || intent["key"] != key {
                    return Err(stop(
                        "unknown outcome",
                        format!("The saved expert intent does not match answer {reply_seq}."),
                    ));
                }
                // The server executor has its own account-bound recovery for an intent with a missing key.
                // For a local executor, recover an absent key only inside the gateway's retention window
                // and before a submission receipt. A known job is always reattached below.
                const RECOVERY_WINDOW_MS: i128 = 6 * 86_400_000;
                let recent = intent["at"]
                    .as_str()
                    .and_then(parse_iso_ms)
                    .is_some_and(|at| now_ms() - at < RECOVERY_WINDOW_MS);
                let submitted = self.journal.last("submitted", step, attempt).is_some();
                if matches!(exec.name(), "local-gateway" | "claude")
                    && intent["executor"] == exec.name()
                    && recent
                    && !submitted
                    && !exec.exists(&key)
                {
                    let stored = intent["request"]
                        .as_str()
                        .and_then(|file| self.journal.read_value(file))
                        .filter(|stored| intent["digest"] == sha256_hex(stored.to_string()))
                        .ok_or_else(|| {
                            stop(
                                "unknown outcome",
                                format!("The saved request for {key} is missing or changed."),
                            )
                        })?;
                    Some(stored)
                } else {
                    None
                }
            } else {
                self.attach_remarks(step, round, WRITER_GATEWAY_ROLE, &mut prompt)
                    .map_err(infra)?;
                prompt.push_str(
                    &gateway::owner_suffix(&self.journal, &self.cfg, &self.private_places())
                        .map_err(infra)?,
                );
                if prompt.len() > LIMIT_PROMPT {
                    return Err(gateway::CallError::Context {
                        bytes: prompt.len(),
                    });
                }
                let role = exec
                    .role(WRITER_GATEWAY_ROLE, pick, &schema)
                    .map_err(infra)?;
                let mut stored = json!({ "role": role, "prompt": prompt });
                if stored["role"]["mode"] == "work" {
                    stored["keepThread"] = json!(false);
                }
                gateway::allow_credits(exec.as_ref(), &self.cfg, &mut stored);
                let file = format!("requests/{key}.json");
                self.journal.write_value(&file, &stored).map_err(infra)?;
                self.record_intent(step, round, "gateway job", &sha256_hex(stored.to_string()), json!({
                    "key": key, "request": file, "role": WRITER_GATEWAY_ROLE, "model": pick.model,
                    "effort": pick.effort, "executor": exec.name(), "expertAnswerSeq": reply_seq,
                })).map_err(infra)?;
                Some(stored)
            };
            if let Some(stored) = dispatch {
                cut(&format!("intent {step}"));
                eprintln!(
                    "{}: {step} · {}/{} {} · {key}",
                    self.id, pick.provider, pick.model, pick.effort
                );
                let created = exec.submit(&key, &stored).map_err(infra)?;
                cut(&format!("submit {step}"));
                self.journal.append(json!({
                    "kind": "submitted", "step": step, "attempt": attempt, "key": key, "created": created,
                })).map_err(infra)?;
            }
        }
        let call = gateway::Call {
            id: &self.id,
            step,
            round,
            role: WRITER_GATEWAY_ROLE,
            pick,
            schema: &schema,
            prompt: String::new(),
            writer_workspace: None,
        };
        gateway::ask_without_resubmission_normalizing(&mut self.journal, &self.cfg, call, validate)
    }

    fn allowed_review_lines(&self, candidate: &str) -> Result<Vec<String>> {
        let mut approved = Vec::new();
        for event in self.journal.events().iter().filter(|event| {
            event["answerType"] == PRIVACY_GATE
                && event["ownerAnswer"] == "allow"
                && event["candidate"] == candidate
        }) {
            for entry in event["lines"].as_array().into_iter().flatten() {
                let file = entry["file"]
                    .as_str()
                    .ok_or_else(|| GatewayError("Invalid privacy receipt.".into()))?;
                let number = entry["line"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|n| *n > 0)
                    .ok_or_else(|| GatewayError("Invalid privacy receipt.".into()))?;
                let bytes = self
                    .git
                    .show(candidate, file)?
                    .ok_or_else(|| GatewayError("The allowed candidate line is missing.".into()))?;
                let original = bytes
                    .split_inclusive(|byte| *byte == b'\n')
                    .nth(number - 1)
                    .ok_or_else(|| GatewayError("The allowed candidate line is missing.".into()))?;
                let content = original
                    .strip_suffix(b"\r\n")
                    .or_else(|| original.strip_suffix(b"\n"))
                    .unwrap_or(original);
                if entry["digest"] != privacy_line_digest(&self.id, candidate, content) {
                    return fail("The allowed candidate line does not match its privacy receipt.");
                }
                approved.push(String::from_utf8_lossy(content).into_owned());
            }
        }
        Ok(approved)
    }

    fn review(
        &mut self,
        round: &ReviewRound<'_>,
        step: &str,
        previous_writer_review: u32,
        reply: Option<&GapReply>,
    ) -> Step<(Value, Vec<GapEvidence>)> {
        let n = self.review_number;
        self.step = step.to_string();
        let reviews = format!("reviews/review-{n}.json");
        let review_file = self.journal.file(&reviews).display().to_string();
        let attempt = self.attempt(step);
        let prompt = if self.done(step).is_some()
            || self.journal.last("intent", step, attempt).is_some()
        {
            String::new()
        } else {
            let built = self.review_prompt(round, step, previous_writer_review, reply);
            match self.infra(step, built)? {
                ScreenedPrompt::Prompt(prompt) => prompt,
                ScreenedPrompt::Withheld(locations) => {
                    self.push_round(json!({
                        "n": round.n, "checks": round.checks, "commit": round.commit,
                        "verification": round.verification, "verdict": "blocked",
                    }));
                    let commit = round.candidate;
                    let n = round.n;
                    let location = if self.args.isolated {
                        format!(
                            "is retained at {}",
                            self.out["candidate"]["ref"]
                                .as_str()
                                .expect("pinned candidate ref")
                        )
                    } else {
                        format!("is on {}", self.branch)
                    };
                    self.out.insert("next".into(), json!(format!(
                        "Commit {commit} for round {n} {location}. Inspect it locally and remove the marked material before starting a new package."
                    )));
                    let description = format!("The review material for round {n} at commit {commit} contains lines that would be withheld");
                    return self.stop_screening(step, &description, &locations);
                }
            }
        };
        let reviewer = self.reviewer.clone();
        // A completed answer is already normalized in the journal and replays as-is.
        let approved = if self.done(step).is_some() {
            Vec::new()
        } else {
            let approved = self.allowed_review_lines(round.candidate);
            self.infra(step, approved)?
        };
        let scrubber = if approved.is_empty() {
            None
        } else {
            let scrubber = Scrubber::new(&self.cfg);
            Some(self.infra(step, scrubber)?)
        };
        let places = self.private_places();
        let normalize = |data: &mut Value| {
            if let Some(scrubber) = &scrubber {
                review_source::scrub_review(data, scrubber, &places, &approved);
            }
            check_package_review(data)
        };
        let call_result = if let Some(reply) = reply {
            self.call_gap_review(step, round.n, &reviewer, prompt, reply.seq, normalize)
        } else {
            let mut prompt = prompt;
            let attached = self.attach_remarks(step, round.n, REVIEWER_GATEWAY_ROLE, &mut prompt);
            self.infra(step, attached)?;
            let schema = package_review_schema(&reviewer);
            let call = gateway::Call {
                id: &self.id,
                step,
                round: round.n,
                role: REVIEWER_GATEWAY_ROLE,
                pick: &reviewer,
                schema: &schema,
                prompt,
                writer_workspace: None,
            };
            let owner_private_places: Vec<_> = ["configuredPath", "path"]
                .into_iter()
                .filter_map(|key| self.browser[key].as_str().filter(|path| !path.is_empty()))
                .map(|path| (path.to_string(), "<browser>"))
                .collect();
            gateway::ask_budgeted_normalizing(
                &mut self.journal,
                &self.cfg,
                call,
                self.args.budget(),
                None,
                &owner_private_places,
                normalize,
            )
        };
        let call_result = call_result.map_err(|error| match error {
            gateway::CallError::Stop { at, reason } if scrubber.is_some() => {
                let mut reason = json!(reason);
                review_source::scrub_review(
                    &mut reason,
                    scrubber.as_ref().unwrap(),
                    &places,
                    &approved,
                );
                gateway::CallError::Stop {
                    at,
                    reason: reason.as_str().unwrap_or("Review failed.").to_string(),
                }
            }
            other => other,
        });
        let data = self.call_result(step, round.n, call_result)?;
        let w = self.journal.write_value(&reviews, &data);
        self.infra(step, w)?;
        let gaps = self.infra(step, review_gap_evidence(&data).map_err(GatewayError))?;
        // The severity comes from the structured field; the strings are only how the result and the prompts show them.
        let mut findings = Vec::new();
        let mut important = Vec::new();
        for f in data["findings"].as_array().cloned().unwrap_or_default() {
            let sev = severity(f["severity"].as_str().unwrap_or(""));
            let line = finding_text(&f, sev);
            if sev == "important" {
                important.push(line.clone());
            }
            findings.push(line);
        }
        Ok((
            json!({ "verdict": data["verdict"], "summary": data["summary"], "findings": findings, "important": important, "blocking": important.len(), "reviewFile": review_file }),
            gaps,
        ))
    }

    fn review_verification(
        &self,
        candidate: &str,
        verification: &Value,
        evidence: &[Value],
    ) -> Result<Vec<u8>> {
        let tree = self.git.rev(&format!("{candidate}^{{tree}}"))?;
        if verification["tree"].as_str() != Some(tree.as_str()) {
            return fail("The reviewed commit does not have the tree recorded by checks.");
        }
        let mut places = self.private_places();
        if let Some(checkout) = verification["checkout"].as_str() {
            places.push((checkout.to_string(), "<candidate>"));
        }
        let scrubber = Scrubber::new(&self.cfg)?;
        let logs = self.journal.file("logs");
        let output_budget = (24 * 1024 / evidence.len().max(1)).min(4096);
        let commands: Vec<Value> = evidence
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let command = scrubber.text(entry["command"].as_str().unwrap_or(""), &places);
                let mut chars = command.chars();
                let mut description: String = chars.by_ref().take(512).collect();
                if chars.next().is_some() {
                    description.push_str("...");
                }
                let output = entry["log"]
                    .as_str()
                    .map(Path::new)
                    .filter(|log| log.starts_with(&logs))
                    .map(|log| {
                        checks::review_output(log, output_budget, |raw| scrubber.text(raw, &places))
                    });
                json!({
                    "check": checks::name(evidence, i), "command": description,
                    "exitCode": entry["exitCode"], "ms": entry["ms"], "output": output,
                })
            })
            .collect();
        serde_json::to_vec_pretty(&json!({
            "commit": candidate, "tree": tree, "verifiedBy": verification["verifiedBy"], "commands": commands,
        })).map_err(|error| GatewayError(format!("Cannot encode the verification attachment: {error}")))
    }

    fn review_writer_checks(&self, previous_writer_review: u32) -> Result<Option<Vec<u8>>> {
        if !self.args.agent {
            return Ok(None);
        }
        let previous_review = format!("review {previous_writer_review}");
        let mut reported: Vec<_> = self
            .journal
            .events()
            .iter()
            .rev()
            .filter(|event| event["kind"] == "done")
            .take_while(|event| event["step"] != previous_review)
            .filter_map(|event| {
                let step = event["step"].as_str()?;
                let checks = event["result"]["checks"].as_array()?;
                (event["attempt"].as_u64() == Some(u64::from(self.attempt(step))))
                    .then_some((step, checks))
            })
            .flat_map(|(step, checks)| checks.iter().rev().map(move |check| (step, check)))
            .filter_map(|(step, check)| {
                Some((
                    step,
                    check["command"].as_str()?,
                    check["exitCode"].as_i64(),
                    check["result"].as_str()?,
                ))
            })
            .take(12)
            .collect();
        if reported.is_empty() {
            return Ok(None);
        }
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        reported.reverse();
        let checks: Vec<_> = reported
            .into_iter()
            .map(|(step, command, exit, result)| {
                let command: String = scrubber.text(command, &places).chars().take(400).collect();
                let result: String = scrubber.text(result, &places).chars().take(400).collect();
                json!({ "step": step, "command": command, "exitCode": exit, "result": result })
            })
            .collect();
        serde_json::to_vec_pretty(
            &json!({ "source": "writer report from the private workspace", "checks": checks }),
        )
        .map(Some)
        .map_err(|error| {
            GatewayError(format!(
                "Cannot encode the writer checks attachment: {error}"
            ))
        })
    }

    /// Put untouched hidden lines back after the writer edits a screened preview.
    /// A missing or duplicated unselected marker refuses the whole correction.
    fn restore_privacy_placeholders(
        &self,
        candidate: &str,
        selected: &[Value],
        patch: &mut Patch,
    ) -> Result<()> {
        let scrubber = Scrubber::new(&self.cfg)?;
        for change in &mut patch.changes {
            let file = change.from.as_deref().unwrap_or(&change.path);
            let Some(original) = self.git.show(candidate, file)? else {
                continue;
            };
            if original.contains(&0) {
                continue;
            }
            let withheld = withheld_input_lines(&scrubber, &original, &self.allowed_input_digests);
            if withheld.is_empty() {
                continue;
            }
            let is_selected = |number: usize| {
                selected.iter().any(|line| {
                    line["file"] == file && line["line"].as_u64() == Some(number as u64)
                })
            };
            if change.op == "delete" && withheld.iter().all(|(line, _)| is_selected(*line)) {
                continue;
            }
            if change.op != "modify" || change.edits.is_some() {
                return fail(
                    "A privacy correction must use full replacement content for a screened file.",
                );
            }
            let content = change.content.as_mut().ok_or_else(|| {
                GatewayError("A privacy correction is missing replacement content.".into())
            })?;
            let text = String::from_utf8_lossy(&original);
            for (number, bytes, reason) in input_lines_with_bytes(&scrubber, &text, &original) {
                if !withheld.iter().any(|(line, _)| *line == number) {
                    continue;
                }
                let marker = privacy_placeholder(&self.id, file, number, bytes);
                let positions: Vec<_> = content
                    .windows(marker.len())
                    .enumerate()
                    .filter_map(|(index, window)| (window == marker.as_bytes()).then_some(index))
                    .collect();
                if positions.len() > 1 || (positions.is_empty() && !is_selected(number)) {
                    return fail(
                        "A privacy correction changed or duplicated an unselected screened line.",
                    );
                }
                if let Some(position) = positions.first() {
                    content.splice(*position..*position + marker.len(), bytes.iter().copied());
                }
                let _ = reason;
            }
        }
        Ok(())
    }

    #[allow(clippy::type_complexity)]
    fn review_files(
        &self,
        candidate: &str,
        changed: &[review_source::File<'_>],
        added: &HashSet<(String, usize)>,
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<(Attachments, Vec<&str>, Vec<String>, Vec<Value>)> {
        let mut attachments = Vec::new();
        let mut binary = Vec::new();
        let mut omissions = Vec::new();
        let mut choices = Vec::new();
        for (index, file) in self.claimed.iter().enumerate() {
            if let Some((_, reason)) = scrubber.input_withholdings(file).next() {
                omissions.push(format!(
                    "claimed file #{} (file name, {})",
                    index + 1,
                    reason.reason()
                ));
                continue;
            }
            // The diff can include both deleted lines and unchanged context. Screen the whole blobs so
            // a hunk boundary cannot hide part of a credential and full candidate attachments are safe.
            if changed.iter().any(|entry| entry.path == file.as_str()) {
                if let Some(bytes) = self.git.show(&self.base, file)? {
                    if bytes.contains(&0) {
                        binary.push(file.as_str());
                    } else {
                        let withheld =
                            withheld_input_lines(scrubber, &bytes, &self.allowed_input_digests);
                        omissions.extend(input_locations(file, " in the base", withheld));
                    }
                }
            }
            if let Some(bytes) = self.git.show(candidate, file)? {
                if bytes.contains(&0) {
                    binary.push(file.as_str());
                } else {
                    let text = String::from_utf8_lossy(&bytes);
                    for (line, content, reason) in input_lines_with_bytes(scrubber, &text, &bytes) {
                        if reason.allows_input_exception()
                            && self.allowed_input_digests.contains(&sha256_hex(content))
                        {
                            continue;
                        }
                        let digest = privacy_line_digest(&self.id, candidate, content);
                        let allowed = self.journal.events().iter().any(|event| {
                            event["answerType"] == PRIVACY_GATE
                                && event["ownerAnswer"] == "allow"
                                && event["candidate"] == candidate
                                && event["lines"].as_array().is_some_and(|lines| {
                                    lines.iter().any(|entry| {
                                        entry["file"] == *file
                                            && entry["line"].as_u64() == Some(line as u64)
                                            && entry["digest"] == digest
                                    })
                                })
                        });
                        if allowed && added.contains(&(file.clone(), line)) {
                            continue;
                        }
                        if added.contains(&(file.clone(), line)) {
                            choices.push(json!({"file": file, "line": line, "reason": reason.reason(), "digest": digest}));
                        } else {
                            omissions.push(format!("{file}:{line} ({})", reason.reason()));
                        }
                    }
                    if patch::claimed_as(&self.args.review_context, file).is_none() {
                        attachments.push((
                            file.clone(),
                            input_attachment(&String::from_utf8_lossy(&bytes), places),
                        ));
                    }
                }
            }
        }
        Ok((attachments, binary, omissions, choices))
    }

    fn candidate_added_lines(&self, candidate: &str) -> Result<HashSet<(String, usize)>> {
        let alignment_error = "The candidate diff cannot be aligned for privacy screening.";
        let (diff, raw, stats) = review_source::read_review_diff(
            &self.git,
            &self.seed,
            candidate,
            &["--no-renames"],
            &self.claimed,
            &[],
            alignment_error,
        )?;
        let mut fields = raw.split_terminator('\0');
        let files: Vec<_> = std::iter::from_fn(|| {
            let mut header = fields.next()?.split_ascii_whitespace();
            let path = fields.next()?;
            let regular = matches!(header.next(), Some(":000000" | ":100644" | ":100755"))
                && matches!(header.next(), Some("000000" | "100644" | "100755"));
            Some(review_source::File { path, regular })
        })
        .collect();
        let added = review_source::added_candidate_lines(&diff, &files, &raw, &stats)
            .ok_or_else(|| GatewayError(alignment_error.into()))?;
        Ok(added
            .into_iter()
            .map(|(file, line)| (file.to_string(), line))
            .collect())
    }

    fn review_material(
        &self,
        candidate: &str,
        scrubber: &Scrubber,
        places: &[(String, &str)],
    ) -> Result<(String, Attachments, Vec<String>, Vec<Value>)> {
        let mut args = review_source::DIFF_ARGS.to_vec();
        args.extend(["--no-renames", &self.base, candidate, "--"]);
        args.extend(self.claimed.iter().map(String::as_str));
        let diff = self.git.run(&args)?;
        args.splice(1..1, ["--raw", "-z"]);
        let raw = self.git.run(&args)?;
        // --no-renames gives one path per raw record, in the same order as the patch.
        let mut fields = raw.split_terminator('\0');
        let files: Vec<_> = std::iter::from_fn(|| {
            let mut header = fields.next()?.split_ascii_whitespace();
            let path = fields.next()?;
            let regular = matches!(header.next(), Some(":000000" | ":100644" | ":100755"))
                && matches!(header.next(), Some("000000" | "100644" | "100755"));
            Some(review_source::File { path, regular })
        })
        .collect();
        let added = self.candidate_added_lines(candidate)?;
        let (attachments, binary, mut locations, choices) =
            self.review_files(candidate, &files, &added, scrubber, places)?;
        if !locations.is_empty() || !choices.is_empty() {
            return Ok((String::new(), attachments, locations, choices));
        }
        // Keep the outbound rule for any diff payload that did not come from a screened text blob.
        let needs_screening = |path| {
            binary.contains(&path)
                || !self.claimed.iter().any(|claimed| claimed.as_str() == path)
                || !files.iter().any(|file| file.path == path && file.regular)
        };
        if files.iter().any(|file| needs_screening(file.path)) {
            let (_, omissions) =
                review_source::screen_with_locations(&diff, &files, scrubber, places);
            let lines: Vec<_> = diff.lines().collect();
            locations.extend(
                omissions
                    .into_iter()
                    .filter(|omission| {
                        let Some(file) = omission.file else {
                            return true;
                        };
                        if !needs_screening(file) {
                            return false;
                        }
                        // These headers contain only paths, which have already passed the input gate.
                        omission.file_line.is_some()
                            || !self.claimed.iter().any(|p| p.as_str() == file)
                            || !["diff --git ", "--- ", "+++ ", "Binary files "]
                                .iter()
                                .any(|prefix| lines[omission.diff_line - 1].starts_with(prefix))
                    })
                    .map(|omission| {
                        let file = match omission.file {
                            Some(file) if scrubber.input_withholdings(file).next().is_none() => {
                                file
                            }
                            Some(_) => "claimed file",
                            None => "candidate diff",
                        };
                        let location = match omission.file_line {
                            Some(FileLine::Base(line)) => format!("{file}:{line} in the base"),
                            Some(FileLine::Candidate(line)) => format!("{file}:{line}"),
                            None => format!("{file} at diff line {}", omission.diff_line),
                        };
                        format!("{location} ({})", omission.reason)
                    }),
            );
        }
        let diff = checks::screen_paths(diff.split('\n'), places);
        Ok((diff, attachments, locations, choices))
    }

    fn review_prompt(
        &self,
        round: &ReviewRound<'_>,
        step: &str,
        previous_writer_review: u32,
        reply: Option<&GapReply>,
    ) -> Result<ScreenedPrompt> {
        let n = self.review_number;
        let ReviewRound {
            candidate,
            summary,
            unverified,
            verification,
            ..
        } = *round;
        let scrubber = Scrubber::new(&self.cfg)?;
        let places = self.private_places();
        let omissions = self.withheld_brief(&scrubber);
        if !omissions.is_empty() {
            return Ok(ScreenedPrompt::Withheld(omissions));
        }
        let (diff, files, mut omissions, choices) =
            self.review_material(candidate, &scrubber, &places)?;
        omissions.extend(choices.iter().map(privacy_line_description));
        if !omissions.is_empty() {
            return Ok(ScreenedPrompt::Withheld(omissions));
        }
        let evidence = verification["evidence"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let how = format!(
            "{}{}{}{}",
            verification["stamp"].as_str().unwrap_or(""),
            verification["note"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|s| format!(": {s}"))
                .unwrap_or_default(),
            if evidence.is_empty() {
                ""
            } else {
                ". Per-command results are attached as verification.json"
            },
            if self.verify_plan.full_local.is_empty() {
                ""
            } else {
                ". The configured Full verification will run on this candidate tree after an approving review"
            }
        );
        let history = if reply.is_some() {
            format!("This is review {n} of the same candidate. Read the previous review (review-{}.json) and the owner's gap decisions (owner-gap-reply.json). Reassess the open gaps using the evidence provided.", n - 1)
        } else if n > 1 {
            format!("This is review round {n}. The previous review is attached as review-{}.json; the writer closed its important findings (its words are in the summary above), and the package's commits sit on top of the base.", n - 1)
        } else {
            "This is the first review of the change; its commit sits on top of the base.".into()
        };
        let focus = if self.review_md.is_some() {
            "REVIEW.md as of the base commit is attached as REVIEW.base.md: apply it; it says what the owner wants flagged and what not."
        } else {
            "The base commit has no REVIEW.md: judge by the brief."
        };
        let summary = scrubber.text(summary, &places);
        let text = render(
            REVIEW,
            &[
                ("step", step.to_string()),
                ("run", self.id.clone()),
                ("base", self.base.clone()),
                ("summary", summary),
                (
                    "unverified",
                    if unverified.is_empty() {
                        "nothing named".into()
                    } else {
                        unverified.join("; ")
                    },
                ),
                ("verification", how),
                ("history", history),
                ("focus", focus.to_string()),
                (
                    "wave",
                    if self.args.wave {
                        "End-to-end verification runs at wave integration. Missing local end-to-end evidence alone is not an important finding.\n".into()
                    } else {
                        String::new()
                    },
                ),
            ],
        );
        let brief = input_attachment(&self.brief, &places);
        let mut required = vec![
            ("change.diff".to_string(), diff.into_bytes()),
            ("brief".to_string(), brief),
        ];
        let ledger = findings_ledger(self.journal.events());
        let used_ids: Vec<_> = ledger
            .iter()
            .filter_map(|entry| entry["id"].as_str())
            .collect();
        if !used_ids.is_empty() {
            required.push((
                "used-finding-ids.json".into(),
                screen_attachment(&scrubber, json!(used_ids).to_string().into_bytes(), &places),
            ));
        }
        let open: Vec<_> = ledger
            .into_iter()
            .filter(|entry| {
                entry["history"]
                    .as_array()
                    .and_then(|history| history.last())
                    .is_some_and(|item| item["state"] != "closed")
            })
            .collect();
        if !open.is_empty() {
            required.push((
                "open-findings.json".into(),
                screen_attachment(&scrubber, json!(open).to_string().into_bytes(), &places),
            ));
        }
        if self.history.is_object() {
            required.push((
                "previous-package.json".into(),
                self.history.to_string().into_bytes(),
            ));
            let changes = self.git.changes(&self.seed, candidate)?;
            let unchanged: Vec<_> = self
                .git
                .changes(&self.base, &self.seed)?
                .into_iter()
                .map(|(_, path)| path)
                .filter(|path| !changes.iter().any(|(_, changed)| changed == path))
                .collect();
            let delta = json!({ "seed": self.seed, "candidate": candidate,
                "changedSinceSeed": changes.iter().map(|(status, path)| json!({ "status": status, "path": path })).collect::<Vec<_>>(),
                "inheritedUnchanged": unchanged });
            required.push(("source-delta.json".into(), delta.to_string().into_bytes()));
        }
        if !evidence.is_empty() {
            required.push((
                "verification.json".into(),
                self.review_verification(candidate, verification, evidence)?,
            ));
        }
        if let Some(r) = &self.review_md {
            required.push((
                "REVIEW.base.md".into(),
                screen_attachment(&scrubber, r.as_bytes().to_vec(), &places),
            ));
        }
        if n > 1 {
            let prev = std::fs::read(self.journal.file(&format!("reviews/review-{}.json", n - 1)))
                .unwrap_or_default();
            required.push((format!("review-{}.json", n - 1), prev));
        }
        if let Some(reply) = reply {
            let decisions: Vec<_> = reply
                .decisions
                .iter()
                .map(|decision| {
                    let gap = self
                        .gaps
                        .iter()
                        .find(|gap| gap.id == decision.id)
                        .expect("validated gap id");
                    let mut detail = json!({
                        "id": gap.id,
                        "what": gap.evidence.what,
                        "why": gap.evidence.why,
                        "option": decision.option.label(),
                    });
                    if decision.option == GapOption::Attach {
                        detail["material"] = json!(scrubber.text(&decision.material, &places));
                    }
                    detail
                })
                .collect();
            required.push((
                "owner-gap-reply.json".into(),
                json!({ "decisions": decisions }).to_string().into_bytes(),
            ));
        }
        if !self.args.review_context.is_empty() {
            for (number, (file, text)) in
                review_context(&self.git, candidate, &self.args.review_context)?
                    .into_iter()
                    .enumerate()
            {
                if self.claimed.contains(&file) {
                    required.push((file, input_attachment(&text, &places)));
                    continue;
                }
                let label = if scrubber.text(&file, &places) == file {
                    file
                } else {
                    format!("context-{}.txt", number + 1)
                };
                required.push((label, scrubber.text(&text, &places).into_bytes()));
            }
        }
        // Drop the largest optional attachments first when the request is too large.
        let mut optional: Vec<(String, Vec<u8>)> = Vec::new();
        if let Some(checks) = self.review_writer_checks(previous_writer_review)? {
            optional.push(("writer-checks.json".into(), checks));
        }
        optional.extend(files);
        let mut dropped: Vec<String> = Vec::new();
        loop {
            let note = if dropped.is_empty() {
                String::new()
            } else {
                format!("\n\nNot attached for size: {}", dropped.join(", "))
            };
            let mut all = required.clone();
            all.extend(optional.iter().cloned());
            let prompt = compose_prompt(&format!("{text}{note}"), &all)?;
            if prompt.len() <= LIMIT_PROMPT || optional.is_empty() {
                return Ok(ScreenedPrompt::Prompt(prompt));
            }
            let largest = optional
                .iter()
                .enumerate()
                .max_by_key(|(_, (_, b))| b.len())
                .map(|(i, _)| i)
                .unwrap();
            dropped.push(optional.remove(largest).0);
        }
    }
}

fn plain_ok(p: &str) -> bool {
    !p.is_empty()
        && !p.contains("..")
        && !p.starts_with('/')
        && !p.contains('\\')
        && !p.contains(':')
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// What verified a round: the slowest source that ran and passed, from the real exit codes. The stamp names the
/// sources and exit codes only, never a command.
fn verification(checks: &Value, plan: &verify::Plan, wave: bool) -> Value {
    let evidence = checks["evidence"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let receipts = !evidence.is_empty() && evidence.iter().all(|e| e["exitCode"].is_i64());
    let mut sources: Vec<(String, Vec<i64>)> = Vec::new();
    if receipts {
        for e in evidence {
            let s = e["source"].as_str().unwrap_or("").to_string();
            let code = e["exitCode"].as_i64().unwrap_or(-1);
            match sources.iter_mut().find(|(x, _)| *x == s) {
                Some((_, codes)) => {
                    if !codes.contains(&code) {
                        codes.push(code);
                    }
                }
                None => sources.push((s, vec![code])),
            }
        }
    }
    let by = if !receipts {
        "none"
    } else {
        sources
            .iter()
            .rev()
            .find(|(s, _)| s.ends_with(".verify"))
            .or_else(|| sources.first())
            .map(|(s, _)| s.as_str())
            .unwrap_or("none")
    };
    let stamp = if by == "none" {
        "Verified: none".to_string()
    } else {
        format!(
            "Verified: {}",
            sources
                .iter()
                .map(|(s, c)| format!(
                    "{s} exit {}",
                    c.iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join("/")
                ))
                .collect::<Vec<_>>()
                .join("; ")
        )
    };
    let note = if wave {
        "End-to-end verification is deferred to wave integration."
    } else if by != "none" {
        ""
    } else if plan.verify.is_empty() && plan.checks.is_empty() {
        "not verified by running: no args.verify and no checks"
    } else {
        "not verified by running: a command has no exit code"
    };
    let by = if wave && checks.get("integration").is_none() {
        WAVE_INTEGRATION
    } else {
        by
    };
    json!({ "verifiedBy": by, "evidence": evidence, "note": note, "stamp": stamp, "tree": checks["tree"], "checkout": checks["checkout"] })
}

#[cfg(test)]
mod tests {
    use super::{
        advance_findings_ledger, changed_line_in_diff, continuation_snapshot_changes,
        finding_location, findings_ledger, not_converging, open_important, package_review_schema,
        preview_server, writer_effort_label, Pick,
    };
    use serde_json::{json, Value};
    use zodchi_core::claude::conforms;

    #[test]
    fn continuation_snapshots_only_ignore_absent_missing_paths() {
        let absent = json!({"same": "content"});
        let missing = json!({"same": "content", "new": "missing"});
        let first = json!({"same": "content", "new": "first"});
        let second = json!({"same": "content", "new": "second"});
        let also_first = json!({"same": "content", "new": "first"});
        let null = json!({"same": "content", "new": null});
        for (left, right, expected) in [
            (&absent, &missing, false),
            (&missing, &absent, false),
            (&first, &missing, true),
            (&missing, &first, true),
            (&first, &absent, true),
            (&absent, &first, true),
            (&first, &second, true),
            (&second, &first, true),
            (&first, &also_first, false),
            (&missing, &missing, false),
            (&null, &absent, true),
        ] {
            let changes = continuation_snapshot_changes(
                left.as_object().unwrap(),
                right.as_object().unwrap(),
            );
            assert_eq!(
                changes,
                if expected {
                    vec!["new".to_owned()]
                } else {
                    vec![]
                }
            );
        }
    }

    #[test]
    fn check_rules_display_allowed_path_spelling() {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let args = super::args::parse(&json!({
            "label": "paths", "brief": "brief.md", "repo": repo, "files": ["Cargo.toml"],
            "allowCheckChanges": ["test/MixedCase.test.mjs", "TEST/mixedcase.test.mjs"]
        }))
        .unwrap();
        let rules = super::check_rules(&args, &super::verify::Plan::legacy(&args));
        assert!(rules.contains("\"test/MixedCase.test.mjs\""));
        assert!(!rules.contains("test/mixedcase.test.mjs"));
    }

    #[test]
    fn writer_effort_distinguishes_measured_and_selected() {
        assert_eq!(
            writer_effort_label(Some("high"), Some("medium")),
            "actual high"
        );
        assert_eq!(
            writer_effort_label(None, Some("medium")),
            "medium (selected, not verified actual)"
        );
        assert_eq!(writer_effort_label(None, None), "unavailable");
    }

    #[test]
    fn ledger_tracks_open_closed_and_deferred_findings() {
        let finding =
            |id, location| json!({ "id": id, "severity": "important", "location": location });
        let first = advance_findings_ledger(&[], 1, &[finding("F1", "a:1")], |_| false);
        let second = advance_findings_ledger(
            &first,
            2,
            &[
                finding("F1", "a:1"),
                finding("F2", "b:2"),
                finding("F3", "a:3"),
                json!({ "id": "F4", "severity": "important", "location": "b:4", "blocker": { "reason": "boundary" } }),
            ],
            |location| location == "a:3",
        );
        assert_eq!(second[1]["deferred"], true);
        assert_eq!(second[2]["deferred"], false);
        assert_eq!(second[3]["deferred"], false);
        let third = advance_findings_ledger(&second, 3, &[finding("F2", "b:2")], |_| true);
        assert_eq!(third[0]["history"][2]["state"], "closed");
        assert_eq!(third[1]["history"][1]["state"], "open");
        assert_eq!(third[1]["deferred"], true);
        assert_eq!(
            findings_ledger(&[json!({ "kind": "findings ledger", "findings": third })]),
            third
        );
    }

    #[test]
    fn latest_fix_changed_lines_use_new_hunk_ranges() {
        let diff = "@@ -10,2 +10,3 @@\n@@ -30,2 +31,0 @@\n";
        for line in [7, 10, 12, 13, 14, 15, 28, 31, 34] {
            assert!(changed_line_in_diff(diff, line), "{line}");
        }
        for line in [6, 16, 27, 35] {
            assert!(!changed_line_in_diff(diff, line), "{line}");
        }
        assert_eq!(finding_location("src/a.rs:9"), Some(("src/a.rs", Some(9))));
        assert_eq!(
            finding_location("src/a.rs:9:2"),
            Some(("src/a.rs", Some(9)))
        );
        assert_eq!(
            finding_location("src/a.rs:13-14"),
            Some(("src/a.rs", Some(13)))
        );
        assert_eq!(
            finding_location("src/a.rs:20,"),
            Some(("src/a.rs", Some(20)))
        );
        assert_eq!(finding_location("src/a.rs:0"), Some(("src/a.rs", None)));
        assert_eq!(
            finding_location("src/a.rs:some_symbol"),
            Some(("src/a.rs", None))
        );
        assert_eq!(finding_location("src/a.rs"), Some(("src/a.rs", None)));
        assert_eq!(finding_location(""), None);

        let findings: Vec<_> = [
            "src/a.rs:13",
            "src/a.rs:14",
            "src/a.rs:15",
            "src/a.rs:16",
            "src/a.rs",
            "src/b.rs",
            "src/a.rs:13-14",
            "src/a.rs:20-25",
            "src/a.rs:20,",
        ]
        .iter()
        .enumerate()
        .map(|(n, location)| {
            json!({
                "id": format!("F{n}"), "severity": "important", "location": location,
            })
        })
        .collect();
        let ledger = advance_findings_ledger(&[], 2, &findings, |location| {
            finding_location(location).is_some_and(|(path, line)| {
                path == "src/a.rs" && line.is_none_or(|line| changed_line_in_diff(diff, line))
            })
        });
        for (entry, deferred) in ledger
            .iter()
            .zip([false, false, false, true, false, true, false, true, true])
        {
            assert_eq!(entry["deferred"], deferred);
        }
        assert_eq!(super::open_important(&ledger).len(), 5);
    }

    #[test]
    fn convergence_requires_two_consecutive_non_decreases() {
        let snapshot = |round, count| {
            json!({ "kind": "findings ledger", "round": round,
            "findings": (0..count).map(|id| json!({ "id": id, "severity": "important", "deferred": false,
                "history": [{ "round": round, "state": "open" }] })).collect::<Vec<_>>() })
        };
        assert!(not_converging(
            &[snapshot(1, 1), snapshot(2, 1), snapshot(3, 2)],
            3
        ));
        assert!(!not_converging(
            &[snapshot(1, 2), snapshot(2, 1), snapshot(3, 1)],
            3
        ));
        assert!(!not_converging(&[snapshot(1, 1), snapshot(2, 1)], 3));
        let mut gap = snapshot(3, 1);
        gap["assessed"] = json!(false);
        assert!(!not_converging(&[snapshot(1, 1), snapshot(2, 1), gap], 3));
    }

    #[test]
    fn repeated_finding_uses_latest_severity() {
        let first =
            advance_findings_ledger(&[], 1, &[json!({"id":"F1", "severity":"nit"})], |_| false);
        let raised = advance_findings_ledger(
            &first,
            2,
            &[json!({"id":"F1", "severity":"important"})],
            |_| false,
        );
        assert_eq!(open_important(&raised).len(), 1);
        let lowered =
            advance_findings_ledger(&raised, 3, &[json!({"id":"F1", "severity":"nit"})], |_| {
                false
            });
        assert!(open_important(&lowered).is_empty());
    }

    #[test]
    fn review_schema_requires_nullable_blocker_only_for_structured_output() {
        let pick = |provider: &str| Pick {
            provider: provider.into(),
            model: String::new(),
            effort: String::new(),
            account: String::new(),
        };
        let strict = package_review_schema(&pick("codex"));
        let text = package_review_schema(&pick("claude"));
        let mut answer = json!({"verdict":"changes_requested", "summary":"s", "findings":[{"id":"F1", "severity":"important", "location":"a:1", "problem":"p", "consequence":"c", "fix":"f"}], "notVerified":[], "gaps":[]});
        assert!(conforms(&answer, &strict, "answer").is_err());
        assert!(conforms(&answer, &text, "answer").is_ok());
        answer["findings"][0]["blocker"] = Value::Null;
        assert!(conforms(&answer, &strict, "answer").is_ok());
    }

    #[test]
    fn the_flow_schemas_are_checked() {
        let patch: Value =
            serde_json::from_str(include_str!("../flows/code-package/v1/patch.schema.json"))
                .unwrap();
        let ok = json!({ "status": "done", "summary": "s", "unverified": [], "questions": [],
            "changes": [{ "op": "modify", "path": "a", "from": null, "baseBlob": "b", "content": "c" }] });
        assert!(conforms(&ok, &patch, "answer").is_ok());
        let mut bad = ok.clone();
        bad["changes"][0]["op"] = json!("chmod");
        assert!(conforms(&bad, &patch, "answer")
            .unwrap_err()
            .contains("answer.changes[0].op"));
    }

    #[test]
    fn server_preview_routes() {
        let cases = [
            (
                "https://gw.example.org",
                "https://gw.example.org",
                "https://gw.example.org",
            ),
            (
                "https://gw.example.org/prefix/route",
                "https://gw.example.org/prefix/route",
                "https://gw.example.org",
            ),
            (
                "http://[::1]:8080/?a=1#b",
                "http://[::1]:8080/",
                "http://[::1]:8080",
            ),
            (
                concat!(
                    "https://fixture:pass",
                    "@",
                    "gw.example.org:8443/prefix?query#fragment"
                ),
                "https://gw.example.org:8443/prefix",
                "https://gw.example.org:8443",
            ),
            (
                "https://gw.example.org?query",
                "https://gw.example.org",
                "https://gw.example.org",
            ),
            (
                "https://gw.example.org#fragment",
                "https://gw.example.org",
                "https://gw.example.org",
            ),
        ];
        for (url, endpoint, origin) in cases {
            assert_eq!(preview_server(url), Some((endpoint.into(), origin.into())));
        }
        let user_info = format!("https://fixture:{}@/", "pass");
        let escaped_at = format!("https://bad\\{}example.org", "@");
        for url in [
            "",
            "ftp://gw.example.org",
            "https:///prefix",
            user_info.as_str(),
            escaped_at.as_str(),
        ] {
            assert_eq!(preview_server(url), None);
        }
    }
}
