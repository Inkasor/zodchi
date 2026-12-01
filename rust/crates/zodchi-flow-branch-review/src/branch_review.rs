//! Branch review pins the committed trees and authors, then runs independent reviews through the shared journal.

use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io::Read};
use zodchi_core::{
    config::Config,
    job::{self, compose_prompt, LIMIT_PROMPT},
    role::{load_role, Overrides},
    util::{fail, iso, sha256_hex, GatewayError, Result},
};
use zodchi_flow_engine::{
    args,
    boundary::{Launch, WORKFLOW as CODE_PACKAGE},
    catalog::ProjectGate,
    checks, executor, gateway,
    git::Git,
    input_common,
    journal::{self, Journal},
    models::{self, Pick},
    package_source::Source,
    patch, review_contract, review_source,
    verify::{self, ProjectSettings},
    Exit,
};

pub const NAME: &str = "branch-review";
const VERSION: &str = "2";
const VERSION_ONE_DIGEST: &str = "637c33df2680a4cc321421dd523d45430dc8a5a01246ee25fea9451553f395a1";
const DIFF_ARGS: &[&str] = &["diff", "--no-color", "--no-ext-diff", "--no-textconv", "--src-prefix=a/", "--dst-prefix=b/"];
const VERIFY_STEP: &str = "verify";
const PRIVACY_STEP: &str = "review privacy";
const MAX_ROUNDS: u64 = 3;
const PROMPT_RESERVE: usize = 1024;
const START_COMMAND: &str = "zodchi flow branch-review --args <file.json>";
const PREVIEW_COMMAND: &str = "zodchi flow branch-review --args <file.json> --dry-run";
struct ReviewStep {
    name: &'static str,
    model_role: &'static str,
    gateway_role: &'static str,
    instruction: &'static str,
}

const REVIEWS: [ReviewStep; 2] = [
    ReviewStep {
        name: "review",
        model_role: "reviewer",
        gateway_role: "code-review",
        instruction: "Review the exact committed change. Check behavior and whether the change meets the brief and the repository's review criteria.",
    },
    ReviewStep {
        name: "architecture",
        model_role: "architect",
        gateway_role: "architecture-review",
        instruction: "Review changes to contracts, storage, dependencies and authority. Limit the review to the committed change and its consequences.",
    },
];

fn review_steps(architecture: bool) -> &'static [ReviewStep] {
    &REVIEWS[..if architecture { 2 } else { 1 }]
}

fn review_prompt(review: &ReviewStep, version: &str, id: &str, material: &str) -> String {
    format!(
        "Step: {} ({NAME} v{version}, run {id})\n\n{}\n\n{material}",
        review.name, review.instruction
    )
}

// An approved line can be sent to a reviewer, but it must not be echoed into
// public status or event records, even as a JSON object key.
fn scrub_review(value: &mut Value, scrubber: &input_common::Scrubber, places: &[(String, &str)], lines: &[String]) {
    fn clean(text: &str, scrubber: &input_common::Scrubber, places: &[(String, &str)], lines: &[String]) -> String {
        // Treat reviewer prose as untrusted output, not as source code: a
        // credential-shaped fragment must be withheld even without a diff hunk.
        let (screened, _) = review_source::screen_with_locations(text, &[], scrubber, places);
        let mut text = scrubber.text(&screened, places);
        for line in lines {
            for spelling in [line.as_str(), line.trim_end_matches('\r'), line.trim()] {
                if !spelling.is_empty() { text = text.replace(spelling, "[withheld line]"); }
            }
        }
        text
    }
    match value {
        Value::String(text) => *text = clean(text, scrubber, places, lines),
        Value::Array(items) => for item in items { scrub_review(item, scrubber, places, lines); },
        Value::Object(fields) => {
            let original = std::mem::take(fields);
            for (key, mut item) in original {
                scrub_review(&mut item, scrubber, places, lines);
                fields.insert(clean(&key, scrubber, places, lines), item);
            }
        }
        _ => {}
    }
}

fn review_models(
    table: &Map<String, Value>,
    claude: &mut models::ClaudeGate,
    authors: &[String],
    architecture: bool,
    mut check: impl FnMut(&ReviewStep, &Pick) -> std::result::Result<(), String>,
) -> Result<Map<String, Value>> {
    let mut pair = Map::new();
    let mut used = authors.to_vec();
    let mut skipped = Vec::new();
    for review in review_steps(architecture) {
        let pick = claude
            .one_shot(table, review.model_role, None, &mut skipped, |pick| {
                if used.contains(&pick.name()) {
                    return Err(
                        "requires a model distinct from the authors and earlier reviewers".into(),
                    );
                }
                check(review, pick)
            })
            .map_err(GatewayError)?;
        used.push(pick.name());
        pair.insert(review.model_role.into(), pick.to_json());
    }
    pair.insert("skipped".into(), json!(skipped));
    Ok(pair)
}

// Preview the same ordered candidates without asking either provider for availability.
fn preview_models(
    table: &Map<String, Value>,
    authors: &[String],
    architecture: bool,
    cfg: &Config,
) -> Result<Map<String, Value>> {
    let mut pair = Map::new();
    let mut earlier: Vec<(&str, Vec<String>)> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    let mut unconfirmed: Vec<String> = Vec::new();
    for review in review_steps(architecture) {
        let role = review.model_role;
        let candidates = models::candidates(table, role).map_err(|reason| {
            GatewayError(
                format!("{reason} {}", unconfirmed.join(" "))
                    .trim_end()
                    .to_string(),
            )
        })?;
        let source = table["@sources"][role]
            .as_str()
            .unwrap_or("the provided role table");
        if candidates.is_empty() {
            return fail(format!("No candidate for {role}. {source} supplies an empty candidates list. Configure args.models.{role}.candidates. {}", unconfirmed.join(" ")).trim_end());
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
            } else if let Err(error) = load_role(cfg, review.gateway_role, &Overrides::default()) {
                Some(error.0)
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
        let (pick, conditional) = chosen.ok_or_else(|| GatewayError(format!("No available candidate for {role}. {}. For a different candidate, configure args.models.{role}.candidates. {}", skipped[first..].join("; "), unconfirmed.join(" ")).trim_end().to_string()))?;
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

fn refused(why: String) -> Exit {
    Exit {
        code: 2,
        result: json!({ "workflow": NAME, "approved": false, "refused": why }),
    }
}

fn text_list(value: &Value, name: &str) -> Result<Vec<String>> {
    let values = match value {
        Value::String(text) => return Ok(vec![text.to_string()]),
        Value::Array(items) => items,
        _ => return fail(format!("args.{name} is a string or an array of strings.")),
    };
    values
        .iter()
        .map(|value| {
            value.as_str().map(String::from).ok_or_else(|| {
                GatewayError(format!("args.{name} contains an entry that is not text."))
            })
        })
        .collect()
}

fn review_diff(
    git: &Git,
    base: &str,
    head: &str,
    excluded: &[String],
    raw: bool,
) -> Result<String> {
    let mut args = DIFF_ARGS.to_vec();
    args.push("--no-renames");
    if raw {
        args.extend(["--raw", "-z"]);
    }
    if excluded.is_empty() {
        args.extend([base, head, "--"]);
        return git.run(&args);
    }
    let pathspecs: Vec<_> = excluded
        .iter()
        .map(|path| format!(":(exclude,literal){path}"))
        .collect();
    args.extend([base, head, "--"]);
    args.extend(pathspecs.iter().map(String::as_str));
    git.run_env(&args, &[("GIT_LITERAL_PATHSPECS", "0".into())], None)
}

fn diff_files(raw: &str) -> Vec<review_source::File<'_>> {
    let mut fields = raw.split_terminator('\0');
    let mut files = Vec::new();
    while let (Some(header), Some(path)) = (fields.next(), fields.next()) {
        let header: Vec<_> = header.split_ascii_whitespace().collect();
        let [before, after, _, _, status] = header.as_slice() else {
            return Vec::new();
        };
        let paired = status.starts_with(['R', 'C']);
        let path = if paired {
            let Some(destination) = fields.next() else {
                return Vec::new();
            };
            destination
        } else {
            path
        };
        let regular = !paired
            && matches!(*before, ":000000" | ":100644" | ":100755")
            && matches!(*after, "000000" | "100644" | "100755");
        files.push(review_source::File { path, regular });
    }
    files
}

fn blob_receipt(git: &Git, commit: &str, file: &str) -> Result<Value> {
    let Some((mode, kind, blob)) = git.entry_at(commit, file)? else {
        return Ok(Value::Null);
    };
    if kind != "blob" || !mode.starts_with("100") {
        return fail(format!(
            "args.exclude can only summarize regular files. {file} has mode {mode}."
        ));
    }
    let bytes = git
        .run(&["cat-file", "-s", &blob])?
        .trim()
        .parse::<u64>()
        .map_err(|_| GatewayError(format!("Git did not report the size of {file}.")))?;
    Ok(json!({ "blob": blob, "bytes": bytes, "mode": mode }))
}

fn fork_words(git: &Git, base: &str, public: bool) -> Result<Vec<String>> {
    if public || !git.is_fork()? {
        return Ok(Vec::new());
    }
    const PATH: &str = ".zodchi/allowed-words.txt";
    let Some((mode, _, _)) = git.entry_at(base, PATH)? else {
        return Ok(Vec::new());
    };
    if !mode.starts_with("100") {
        return fail("The fork allow-list in the review base must be a regular file.");
    }
    let bytes = git.show(base, PATH)?.unwrap_or_default();
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| GatewayError("The fork allow-list must be UTF-8.".into()))?;
    Ok(input_common::private_words(
        text.trim_start_matches('\u{feff}'),
    ))
}

fn coordinator_receipt(path: &str, head: &str, tree: &str) -> Result<Value> {
    let file = Path::new(path);
    if !file.is_absolute() || !fs::symlink_metadata(file)?.file_type().is_file() {
        return fail("args.verificationFile needs an absolute path to a regular JSON receipt.");
    }
    let mut bytes = Vec::new();
    let limit = LIMIT_PROMPT / 3;
    fs::File::open(file)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return fail(format!(
            "The coordinator's verification receipt exceeds {limit} bytes."
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| GatewayError("The verification receipt must be UTF-8 JSON.".into()))?;
    let data: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|error| GatewayError(format!("Invalid verification receipt JSON: {error}")))?;
    if data["tree"] != tree || data.get("head").is_some_and(|value| value != head) {
        return fail("The coordinator's verification receipt must match the exact candidate tree and any supplied head.");
    }
    let rows = data["commands"]
        .as_array()
        .filter(|rows| !rows.is_empty())
        .ok_or_else(|| {
            GatewayError("The verification receipt needs a nonempty commands array.".into())
        })?;
    let mut commands = Vec::with_capacity(rows.len());
    for row in rows {
        let command = row["command"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| {
                GatewayError("A verification receipt command needs nonempty command text.".into())
            })?;
        if row["exitCode"].as_i64() != Some(0)
            || row.get("output").is_some_and(|value| !value.is_string())
        {
            return fail("The coordinator's receipt needs exitCode 0 for every command and optional text output.");
        }
        commands.push(json!({ "command": command, "exitCode": 0, "output": row["output"] }));
    }
    Ok(
        json!({ "provenance": "coordinator", "head": head, "tree": tree,
        "receiptSha256": sha256_hex(bytes), "commands": commands }),
    )
}

fn verification_run_evidence(
    home: &Path,
    repo: &Path,
    id: &str,
    head: &str,
    tree: &str,
) -> Result<Value> {
    // Use the same evidence gates as a real start. Journal state is only used to explain a refusal.
    let verify_command = || {
        let repo = repo.to_string_lossy();
        let repo = if cfg!(windows) {
            repo.replace('\'', "''")
        } else {
            repo.replace('\'', "'\\''")
        };
        format!("Run `zodchi flow verify {head} --repo '{repo}'` and set args.verificationRun to its passing run ID.")
    };
    let (journal, run) = Journal::open(home, id).map_err(|error| GatewayError(format!(
        "args.verificationRun {id:?} is unavailable (status unavailable, run tree unknown, target tree {tree}). {} {}", error.0, verify_command()
    )))?;
    let evidence = if run["workflow"] == verify::NAME {
        verify::run_evidence(&journal, &run, id, repo, tree)
    } else {
        Source::load(home, repo, id).map(|source| source.evidence(tree))
    };
    let cause = match evidence {
        Ok(Some(evidence)) => return Ok(evidence),
        Ok(None) => String::new(),
        Err(error) => format!(" {}", error.0),
    };

    let active = journal.active();
    let worker_receipt = journal.read_value("worker-result.json");
    let result = journal.read_value("result.json").unwrap_or(Value::Null);
    let snapshot = journal.snapshot();
    let status = match &snapshot {
        Ok(events) => journal::status_outcome(
            journal::last_state_event(events).unwrap_or(&Value::Null),
            journal::finished_event(events, Some(&result)).is_some(),
            active,
            worker_receipt.is_some(),
        ),
        Err(_) => "unreadable",
    };
    let run_tree = run["tree"]
        .as_str()
        .or_else(|| {
            result["rounds"]
                .as_array()?
                .iter()
                .rev()
                .find_map(|round| round["checks"]["tree"].as_str())
        })
        .or_else(|| {
            snapshot
                .as_ref()
                .ok()?
                .iter()
                .rev()
                .filter(|event| event["kind"] == "intent" && event["effect"] == "run checks")
                .find_map(|event| event["tree"].as_str())
        });
    let same_repo = run["repo"]
        .as_str()
        .filter(|path| Path::new(path).is_absolute())
        .and_then(|path| fs::canonicalize(path).ok())
        .zip(fs::canonicalize(repo).ok())
        .is_some_and(|(run, target)| run == target);
    let (cause, next) = if status == "running"
        && run["runId"] == id
        && run_tree == Some(tree)
        && same_repo
        && (run["workflow"] == verify::NAME && run.get("releasePlan").is_none()
            || run["workflow"] == CODE_PACKAGE)
    {
        (
            String::new(),
            format!("Run `zodchi flow wait {id}` and retry with its passing evidence."),
        )
    } else {
        (cause, verify_command())
    };
    let run_tree = run_tree.unwrap_or("unknown");
    let verdict = result["verdict"]
        .as_str()
        .map(|verdict| format!(", verdict {verdict}"))
        .unwrap_or_default();
    fail(format!("args.verificationRun {id} has no passing checks for tree {tree} (status {status}{verdict}, run tree {run_tree}, target tree {tree}).{cause} {next}"))
}

struct ReviewHistory {
    previous: Option<String>,
    round: u64,
    limit: u64,
    reviews: Vec<Value>,
}

fn review_history(raw: &Value, cfg: &Config, repo: &Path, base: &str) -> Result<ReviewHistory> {
    let declared = raw
        .get("rounds")
        .map(|value| {
            value
                .as_u64()
                .filter(|count| (1..=MAX_ROUNDS).contains(count))
                .ok_or_else(|| {
                    GatewayError(format!(
                        "args.rounds must be a whole number from 1 to {MAX_ROUNDS}."
                    ))
                })
        })
        .transpose()?;
    let Some(previous) = raw.get("previousReview") else {
        return Ok(ReviewHistory {
            previous: None,
            round: 1,
            limit: declared.unwrap_or(MAX_ROUNDS),
            reviews: Vec::new(),
        });
    };
    let id = previous
        .as_str()
        .filter(|id| journal::is_run_id(id))
        .ok_or_else(|| GatewayError("args.previousReview needs a branch-review run ID.".into()))?;
    let (journal, run) = Journal::open(&cfg.home, id)?;
    let prior_repo = run["repo"]
        .as_str()
        .and_then(|path| fs::canonicalize(path).ok());
    if run["workflow"] != NAME
        || run["base"] != base
        || prior_repo.as_deref() != Some(fs::canonicalize(repo)?.as_path())
        || run["sourceRun"].as_str() != raw["sourceRun"].as_str()
    {
        return fail("args.previousReview needs a branch-review of the same repository, base and source package.");
    }
    let result = journal
        .read_value("result.json")
        .filter(|_| {
            journal
                .snapshot()
                .is_ok_and(|events| events.iter().any(|event| event["kind"] == "finished"))
        })
        .ok_or_else(|| GatewayError("args.previousReview must name a finished review.".into()))?;
    let limit = run["reviewLimit"].as_u64().unwrap_or(MAX_ROUNDS);
    let round = run["reviewRound"].as_u64().unwrap_or(1) + 1;
    if declared.is_some_and(|count| count != limit) {
        return fail("The review chain keeps the rounds limit of its first run.");
    }
    if round > limit {
        return fail(format!(
            "The review chain reached its limit of {limit} round(s)."
        ));
    }
    let mut reviews = run["reviewHistory"].as_array().cloned().unwrap_or_default();
    reviews.push(
        json!({ "runId": id, "head": result["head"], "verdict": result["verdict"],
        "review": result["review"], "architecture": result["architecture"] }),
    );
    Ok(ReviewHistory {
        previous: Some(id.to_string()),
        round,
        limit,
        reviews,
    })
}

fn verify_candidate(
    journal: &mut Journal,
    run: &Value,
    cfg: &Config,
    available: usize,
) -> Result<Value> {
    let step = VERIFY_STEP;
    let attempt = journal.attempt(step);
    if let Some(done) = journal.last("done", step, attempt) {
        return Ok(done["result"].clone());
    }
    let head = run["head"]
        .as_str()
        .ok_or_else(|| GatewayError("The review has no pinned head.".into()))?;
    let tree = run["tree"]
        .as_str()
        .ok_or_else(|| GatewayError("The review has no pinned tree.".into()))?;
    let git = Git::new(
        cfg.root
            .as_deref()
            .ok_or_else(|| GatewayError("The review has no repository.".into()))?,
    );
    let plan = &run["localVerification"];
    let fast = args::commands(plan.get("checks"), "checks").map_err(GatewayError)?;
    let verify = args::commands(plan.get("verify"), "verify").map_err(GatewayError)?;
    let project = ProjectSettings::from_json(plan)?;
    let paths = checks::ProjectPaths::new(&cfg.home, &git)?;
    let mut slot = checks::CheckSlot::acquire(&cfg.home, journal, step, attempt)?;
    checks::reap_unended(journal)?;
    let logs = journal.file(&format!("logs/verify-{attempt}"));
    let batch = checks::CheckBatch {
        step,
        round: 1,
        attempt,
        tree,
        head: Some(head),
        logs: &logs,
        limit: Duration::from_secs(3600),
        environment: checks::CommandEnvironment {
            repo: Some(&git.root),
            extra: Some(&project.env),
        },
        checks: ("args.checks", &fast),
        verify: ("args.verify", &verify),
    };
    let outcome = batch.run(&mut slot, journal, &paths, &project.cache, |staging| {
        let snapshot = git.init_snapshot(staging)?;
        snapshot.run(&[
            "reset",
            "--hard",
            "--quiet",
            "--no-recurse-submodules",
            head,
        ])?;
        Ok(())
    })?;
    let (checkout, evidence) = match outcome {
        checks::CheckOutcome::Finished { checkout, evidence } => (checkout, evidence),
        checks::CheckOutcome::Unknown(why) => {
            return fail(format!(
                "{why}. Inspect the attempt before explicitly rerunning verify."
            ))
        }
    };
    let mut places = vec![
        (
            checkout.to_string_lossy().into_owned(),
            "<verification-checkout>",
        ),
        (git.root.to_string_lossy().into_owned(), "<repo>"),
        (cfg.home.to_string_lossy().into_owned(), "<zodchi-home>"),
    ];
    places.extend(paths.private_places());
    let allowed: Vec<_> = run["reviewPolicy"]["forkWords"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(String::from)
        .collect();
    let scrubber = input_common::Scrubber::new(cfg)?.allow_words(&allowed);
    let budget = available.min(32 * 1024) / 6 / evidence.len().max(1);
    let commands: Vec<_> = evidence
        .iter()
        .map(|item| {
            let log = Path::new(item["log"].as_str().unwrap_or(""));
            let output = checks::review_output(log, budget, |raw| scrubber.text(raw, &places));
            let mut command = json!({
                "command": item["command"], "source": item["source"], "exitCode": item["exitCode"],
                "note": item["note"], "output": output,
            });
            scrubber.value(&mut command, &places);
            command
        })
        .collect();
    let result = json!({ "ok": checks::passed(&evidence), "head": head, "tree": tree, "evidence": evidence, "commands": commands });
    journal
        .append(json!({ "kind": "done", "step": step, "attempt": attempt, "result": result }))?;
    Ok(result)
}

pub fn project_handoff(run: &Value, result: &Value, handoff: &mut Value) {
    handoff["head"] = run["head"].clone();
    handoff["screening"] = run["screening"].clone();
    for key in [
        "previousReview",
        "reviewRound",
        "reviewLimit",
        "verificationReceipt",
    ] {
        if let Some(value) = run.get(key).filter(|value| !value.is_null()) {
            handoff[key] = value.clone();
        }
    }
    handoff["review"] = json!({ "verdict": result["review"]["verdict"],
        "openFindings": result["blocking"].as_array().map(Vec::len) });
}

pub fn start(raw: &Value, launch: Option<Launch>, require_workflow: ProjectGate) -> Result<Exit> {
    match prepare(raw, require_workflow, false) {
        Ok(Prepared::Refused(exit)) => Ok(exit),
        Ok(Prepared::Run(id, journal)) => match launch {
            Some(launch) => launch(&journal, &id),
            None => resume(&id, None, None),
        },
        Ok(Prepared::Preview(_)) => unreachable!("start requested a run"),
        Err(error) => Ok(refused(error.0)),
    }
}

pub fn dry_run(raw: &Value, require_workflow: ProjectGate) -> Result<Exit> {
    let mut exit = match Git::with_preview(|| prepare(raw, require_workflow, true)) {
        Ok(Prepared::Refused(exit)) => exit,
        Ok(Prepared::Preview(exit)) => exit,
        Ok(Prepared::Run(_, _)) => unreachable!("dry-run requested a preview"),
        Err(error) => refused(error.0),
    };
    exit.result["dryRun"] = json!(true);
    if exit.result.get("ready").is_none() {
        exit.result["ready"] = json!(false);
    }
    Ok(exit)
}

enum Prepared {
    Run(String, Journal),
    Preview(Exit),
    Refused(Exit),
}

fn prepare(raw: &Value, require_workflow: ProjectGate, dry_run: bool) -> Result<Prepared> {
    let Some(fields) = raw.as_object() else {
        return fail("branch-review needs a JSON object for its arguments.");
    };
    if let Some(key) = fields.keys().find(|key| {
        ![
            "repo",
            "base",
            "head",
            "author",
            "sourceRun",
            "verificationRun",
            "verificationFile",
            "previousReview",
            "rounds",
            "checks",
            "verify",
            "label",
            "tmp",
            "brief",
            "context",
            "exclude",
            "publicRepo",
            "architecture",
            "models",
        ]
        .contains(&key.as_str())
    }) {
        if key == "previousRun" {
            return fail("Unknown branch-review argument: previousRun. Use args.previousReview for the preceding branch-review, or args.sourceRun for a code package.");
        }
        return fail(format!("Unknown branch-review argument: {key}"));
    }
    let label = raw["label"]
        .as_str()
        .filter(|text| zodchi_core::util::is_key(text) && text.len() <= 40)
        .ok_or_else(|| GatewayError("branch-review needs a short args.label.".into()))?;
    let repo = raw["repo"]
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| {
            GatewayError(
                "branch-review needs the absolute path to the Git checkout in args.repo.".into(),
            )
        })?;
    let architecture = match raw.get("architecture") {
        None => false,
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return fail("args.architecture is true or false."),
    };
    let public = match raw.get("publicRepo") {
        None => false,
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return fail("args.publicRepo is true or false."),
    };
    let overrides = match raw.get("models") {
        None => serde_json::Map::new(),
        Some(Value::Object(roles)) => roles.clone(),
        Some(_) => return fail("args.models is an object of role settings."),
    };
    let git = Git::new(&repo);
    let top = git.run(&["rev-parse", "--show-toplevel"])?;
    if fs::canonicalize(top.trim())? != fs::canonicalize(&repo)? {
        return fail("args.repo must be the top directory of the Git checkout.");
    }
    let cfg = Config::new(Some(&repo))?;
    let server = executor::flow_server(&cfg);
    let read_text = |key: &str| -> Result<Option<&str>> {
        raw.get(key)
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| GatewayError(format!("args.{key} must be nonempty text.")))
            })
            .transpose()
    };
    let source = read_text("sourceRun")?
        .map(|id| Source::load(&cfg.home, &repo, id))
        .transpose()?;
    if source.is_some() && (raw.get("base").is_some() || raw.get("head").is_none()) {
        return fail(
            "Use args.head with args.sourceRun. The source package supplies the comparison base.",
        );
    }
    let base_ref = match &source {
        Some(source) => source.base()?,
        None => read_text("base")?.ok_or_else(|| {
            GatewayError("branch-review needs args.base or args.sourceRun.".into())
        })?,
    };
    let resolve = |name: &str| {
        git.rev(&format!("{name}^{{commit}}"))
            .map_err(|_| GatewayError(format!("Cannot resolve {name} to a commit.")))
    };
    let base = resolve(base_ref)?;
    let head = resolve(read_text("head")?.unwrap_or("HEAD"))?;
    let mut history = review_history(raw, &cfg, &repo, &base)?;
    if source.is_some() && !git.test(&["merge-base", "--is-ancestor", &base, &head])? {
        return fail("The candidate does not descend from the source package base.");
    }
    let tree = git.rev(&format!("{head}^{{tree}}"))?;
    require_workflow(&git, &head, NAME)?;
    if server.is_none() {
        job::ensure_ignored(&cfg)?;
    }
    let changed = git.changes(&base, &head)?;
    let files: Vec<String> = changed.iter().map(|(_, file)| file.clone()).collect();
    if files.is_empty() {
        return fail("There are no committed file changes to review in that range.");
    }
    let mut authors = raw
        .get("author")
        .map(|v| text_list(v, "author"))
        .transpose()?
        .unwrap_or_default();
    if let Some(source) = &source {
        source.check_range(&git, &head, &files)?;
        for writer in source.writers()? {
            if !authors.contains(&writer) {
                authors.push(writer);
            }
        }
    }
    if authors.is_empty()
        || authors.iter().any(|author| {
            author
                .split_once('/')
                .is_none_or(|(provider, model)| provider.is_empty() || model.trim().is_empty())
        })
    {
        return fail("args.author names each author as provider/model.");
    }
    let checks = args::commands(raw.get("checks"), "checks").map_err(GatewayError)?;
    let verify = args::commands(raw.get("verify"), "verify").map_err(GatewayError)?;
    let local_verification = if !checks.is_empty() || !verify.is_empty() {
        let paths = checks::ProjectPaths::new(&cfg.home, &git)?;
        // An unresolved target keeps the conservative Windows tool list and skips the rustc
        // host probe. The preview validates the committed settings without launching a toolchain.
        let unresolved_target = dry_run.then(|| "--target".to_string());
        let commands = checks.iter().chain(&verify).chain(&unresolved_target);
        let project = ProjectSettings::load(&git, &base, &head, &paths, commands)?;
        if !dry_run {
            checks::preflight()?;
            checks::preflight_tools(&project.tools)?;
        }
        let mut plan = project.to_json();
        plan["checks"] = json!(checks);
        plan["verify"] = json!(verify);
        Some(plan)
    } else {
        None
    };
    let verification_run = read_text("verificationRun")?;
    let verification_file = read_text("verificationFile")?;
    if [
        local_verification.is_some(),
        verification_run.is_some(),
        verification_file.is_some(),
    ]
    .into_iter()
    .filter(|chosen| *chosen)
    .count()
        > 1
    {
        return fail("Choose args.verificationRun, args.verificationFile or local verification commands for this review.");
    }
    let verification = if let Some(file) = verification_file {
        Some(coordinator_receipt(file, &head, &tree)?)
    } else {
        match verification_run {
            Some(id) => Some(verification_run_evidence(
                &cfg.home, &repo, id, &head, &tree,
            )?),
            None if local_verification.is_none() => source.as_ref().and_then(|s| s.evidence(&tree)),
            None => None,
        }
    };
    let mut excluded = raw
        .get("exclude")
        .map(|value| text_list(value, "exclude"))
        .transpose()?
        .unwrap_or_default();
    excluded.sort();
    excluded.dedup();
    let context = raw
        .get("context")
        .map(|value| text_list(value, "context"))
        .transpose()?
        .unwrap_or_default();
    if let Some(file) = context.iter().find(|file| excluded.contains(file)) {
        return fail(format!(
            "{file} appears in both args.context and args.exclude. Choose how to include it."
        ));
    }
    let mut excluded_diff = Vec::new();
    for file in &excluded {
        let Some((change, _)) = changed
            .iter()
            .find(|(_, path)| path == file)
            .filter(|_| patch::plain(file))
        else {
            return fail(format!(
                "args.exclude must name a changed Git path. {file} is outside that list."
            ));
        };
        excluded_diff.push(json!({
            "path": file, "change": change,
            "before": blob_receipt(&git, &base, file)?,
            "after": blob_receipt(&git, &head, file)?,
        }));
    }
    let diff = review_diff(&git, &base, &head, &excluded, false)?;
    let paths = review_diff(&git, &base, &head, &excluded, true)?;
    let places = [
        (repo.to_string_lossy().into_owned(), "<repo>"),
        (cfg.home.to_string_lossy().into_owned(), "<zodchi-home>"),
    ];
    let allowed = fork_words(&git, &base, public)?;
    let scrubber = input_common::Scrubber::new(&cfg)?.allow_words(&allowed);
    let clean = |bytes: &[u8]| {
        scrubber
            .text(&String::from_utf8_lossy(bytes), &places)
            .into_bytes()
    };
    let (screened, omissions) =
        review_source::screen(&diff, &diff_files(&paths), &scrubber, &places);
    let diff_entries = diff_files(&paths);
    let added = review_source::added_candidate_lines(&diff, &diff_entries, &paths)
        .ok_or_else(|| GatewayError("Cannot align review diff for privacy screening.".into()))?;
    let (_, locations) = review_source::screen_with_locations(&diff, &diff_entries, &scrubber, &places);
    let privacy_gate = locations.iter().any(|location| match (location.file, location.file_line) {
        (Some(file), Some(review_source::FileLine::Candidate(line))) => added.contains(&(file, line)),
        _ => false,
    });
    let screened_diff = screened.clone();
    let withheld = omissions.len();
    let screening = json!({ "diffLines": diff.lines().count(), "diffLinesWithheld": withheld,
        "withheld": omissions, "forkAllowlistApplied": !allowed.is_empty() });
    let mut attachments = vec![("candidate.diff".to_string(), screened.into_bytes())];
    if !excluded_diff.is_empty() {
        let mut visible = json!(excluded_diff);
        scrubber.value(&mut visible, &places);
        attachments.push((
            "excluded-diff.json".into(),
            visible.to_string().into_bytes(),
        ));
    }
    if let Some(source) = &source {
        attachments.push(("package-brief.md".into(), clean(source.initial_brief())));
        let mut context = source.review_context();
        scrubber.value(&mut context, &places);
        attachments.push((
            "previous-review.json".into(),
            context.to_string().into_bytes(),
        ));
    }
    if let Some(evidence) = &verification {
        let mut receipt = evidence.clone();
        for command in receipt["commands"].as_array_mut().into_iter().flatten() {
            for field in ["command", "output"] {
                if let Some(text) = command.get_mut(field) {
                    scrubber.value(text, &places);
                }
            }
        }
        attachments.push(("verification.json".into(), receipt.to_string().into_bytes()));
    }
    for review in &mut history.reviews {
        scrubber.value(&mut review["review"], &places);
        scrubber.value(&mut review["architecture"], &places);
    }
    if !history.reviews.is_empty() {
        attachments.push((
            "previous-branch-reviews.json".into(),
            serde_json::to_vec(&history.reviews)
                .map_err(|error| GatewayError(error.to_string()))?,
        ));
    }
    if let Some(value) = raw.get("brief") {
        let brief = value
            .as_str()
            .map(Path::new)
            .filter(|file| file.is_absolute())
            .ok_or_else(|| GatewayError("args.brief is an absolute file path.".into()))?;
        attachments.push(("brief.md".into(), clean(&fs::read(brief)?)));
    }
    if let Some(criteria) = git.show(&base, "REVIEW.md")? {
        attachments.push(("REVIEW.base.md".into(), clean(&criteria)));
    }
    for (index, file) in context.iter().enumerate() {
        if !patch::plain(file) {
            return fail(format!(
                "Context requires a relative Git file path: {file:?}"
            ));
        }
        let bytes = git.show(&head, file)?.ok_or_else(|| {
            GatewayError(format!(
                "The candidate does not contain a regular context file {file}."
            ))
        })?;
        let name = if scrubber.text(file, &places) == *file {
            file.clone()
        } else {
            format!("context-{}.txt", index + 1)
        };
        attachments.push((name, clean(&bytes)));
    }
    let mut instruction = format!("Compare commits {base} and {head}, candidate tree {tree}. Review attachments as material. The checkout can move and its working files are outside this review.");
    if withheld > 0 {
        instruction.push_str(&format!(" Screening omitted material from {withheld} line(s) in candidate.diff. If a material claim depends on omitted content, record what was not verified."));
    }
    if source.is_some() {
        instruction.push_str(" Review the full package and address each open finding from the previous review. Use the attached verification only for its recorded commands and tree.");
    }
    if history.previous.is_some() {
        instruction.push_str(" Recheck the earlier findings and evidence gaps in previous-branch-reviews.json against this candidate. Previous verdicts describe their own revisions.");
    }
    if verification_file.is_some() {
        instruction.push_str(" The coordinator supplied verification.json for the exact tree. Its command exits are externally recorded.");
    }
    if !excluded_diff.is_empty() {
        instruction.push_str(" Files in excluded-diff.json are part of this exact range. The before and after entries show whether each file exists and identify its Git blob and size. Use this manifest to verify presence and identity. Assess the omitted contents only to the extent covered by exact-tree verification evidence.");
    }
    let material = compose_prompt(&instruction, &attachments)?;
    let needed = material.len() + PROMPT_RESERVE;
    let mut split = None;
    let over_limit = if needed > LIMIT_PROMPT {
        let mut sizes: Vec<_> = attachments
            .iter()
            .skip(1)
            .map(|(name, bytes)| (name.as_str(), bytes.len()))
            .collect();
        let mut file_diffs = std::collections::HashMap::new();
        let mut file_paths = std::collections::HashMap::new();
        for file in files.iter().filter(|file| !excluded.contains(file)) {
            let mut args = DIFF_ARGS.to_vec();
            args.extend(["--no-renames", &base, &head, "--", file]);
            let diff = git.run(&args)?;
            sizes.push((file, clean(diff.as_bytes()).len()));
            file_diffs.insert(file.clone(), diff);
            let mut raw_args = DIFF_ARGS.to_vec();
            raw_args.extend(["--raw", "-z", "--no-renames", &base, &head, "--", file]);
            file_paths.insert(file.clone(), git.run(&raw_args)?);
        }
        sizes.sort_by_key(|(_, bytes)| std::cmp::Reverse(*bytes));
        let largest = sizes
            .iter()
            .take(3)
            .map(|(name, bytes)| format!("{} ({bytes} bytes)", scrubber.text(name, &places)))
            .collect::<Vec<_>>()
            .join(", ");
        // Reuse the per-file diffs above when measuring successive parts. The complement is
        // represented by the same blob receipts used by a subsequent args.exclude run.
        let mut included: Vec<_> = files
            .iter()
            .filter(|file| !excluded.contains(file))
            .cloned()
            .collect();
        included.sort();
        let n = included.len();
        let mut all_receipts = Vec::new();
        let mut unsupported = Vec::new();
        for (change, file) in &changed {
            let receipts = blob_receipt(&git, &base, file)
                .and_then(|before| blob_receipt(&git, &head, file).map(|after| (before, after)));
            match receipts {
                Ok((before, after)) if patch::plain(file) => all_receipts
                    .push(json!({"path": file, "change": change,
                    "before": before, "after": after})),
                _ => unsupported.push(scrubber.text(file, &places)),
            }
        }
        all_receipts.sort_by(|a, b| a["path"].as_str().cmp(&b["path"].as_str()));
        for file in &included {
            if n > 1 && context.contains(file) {
                unsupported.push(scrubber.text(file, &places));
            }
        }
        if !unsupported.is_empty() {
            split = Some(json!([]));
            Some(format!("Review material needs {needed} bytes with its reserve (gateway limit {LIMIT_PROMPT} bytes). Largest contributions are {largest}. No split can use args.exclude for these paths: {}. Use a smaller committed range or remove optional context.", unsupported.join(", ")))
        } else {
            // A longer part can shrink by replacing receipts with diffs. Bound that
            // possible saving by the serialized, scrubbed receipts still to its right
            // (including a comma per receipt), and stop only when it cannot fit even
            // after all of them disappear. The whole original diff is already known to
            // exceed the limit, including the special no-exclusions/rename case.
            // There are at most n*(n+1)/2 exact measurements and O(n) retained
            // choices. Each measurement still screens/composes its material and scans
            // O(n) paths and receipts (expected hash-set cost), so the worst case is
            // O(n^2 * (material + n)), plus the one-time receipt sort. If receipts
            // dominate, pruning may not reduce the quadratic measurement count.
            let receipt_bytes: std::collections::HashMap<_, _> = all_receipts
                .iter()
                .map(|receipt| {
                    let path = receipt["path"].as_str().unwrap();
                    let mut visible = receipt.clone();
                    scrubber.value(&mut visible, &places);
                    (path, visible.to_string().len() + 1)
                })
                .collect();
            let mut remaining_receipts = vec![0usize; n + 1];
            for index in (0..n).rev() {
                remaining_receipts[index] = remaining_receipts[index + 1]
                    .saturating_add(receipt_bytes[included[index].as_str()]);
            }
            let mut best: Vec<Option<(usize, usize, usize, usize)>> = vec![None; n + 1];
            best[n] = Some((0, 0, n, 0));
            for start in (0..n).rev() {
                for end in start + 1..=n {
                    let part_files: std::collections::HashSet<_> =
                        included[start..end].iter().collect();
                    let omit: Vec<_> = files
                        .iter()
                        .filter(|file| !part_files.contains(file))
                        .cloned()
                        .collect();
                    let part_diff: String = if omit.is_empty() {
                        diff.clone()
                    } else {
                        included[start..end]
                            .iter()
                            .map(|file| file_diffs[file].as_str())
                            .collect()
                    };
                    let part_raw: String = if omit.is_empty() {
                        paths.clone()
                    } else {
                        included[start..end]
                            .iter()
                            .map(|file| file_paths[file].as_str())
                            .collect()
                    };
                    let part_paths = diff_files(&part_raw);
                    let (part_screened, part_omissions) = review_source::screen(
                        &part_diff,
                        &part_paths,
                        &scrubber,
                        &places,
                    );
                    let mut part_instruction = instruction.clone();
                    if withheld > 0 {
                        let old = format!(" Screening omitted material from {withheld} line(s) in candidate.diff. If a material claim depends on omitted content, record what was not verified.");
                        let new = if part_omissions.is_empty() {
                            String::new()
                        } else {
                            format!(" Screening omitted material from {} line(s) in candidate.diff. If a material claim depends on omitted content, record what was not verified.", part_omissions.len())
                        };
                        part_instruction = part_instruction.replace(&old, &new);
                    } else if !part_omissions.is_empty() {
                        part_instruction.push_str(&format!(" Screening omitted material from {} line(s) in candidate.diff. If a material claim depends on omitted content, record what was not verified.", part_omissions.len()));
                    }
                    let mut part_attachments = Vec::with_capacity(attachments.len() + 1);
                    part_attachments.push((attachments[0].0.clone(), part_screened.into_bytes()));
                    part_attachments.extend_from_slice(&attachments[1..]);
                    if !omit.is_empty() {
                        let omitted: std::collections::HashSet<_> =
                            omit.iter().map(String::as_str).collect();
                        let receipts: Vec<_> = all_receipts
                            .iter()
                            .filter(|receipt| {
                                receipt["path"]
                                    .as_str()
                                    .is_some_and(|path| omitted.contains(path))
                            })
                            .cloned()
                            .collect();
                        let mut visible = json!(receipts);
                        scrubber.value(&mut visible, &places);
                        let receipt = (
                            "excluded-diff.json".to_string(),
                            visible.to_string().into_bytes(),
                        );
                        if excluded_diff.is_empty() {
                            part_attachments.insert(1, receipt);
                            part_instruction.push_str(" Files in excluded-diff.json are part of this exact range. The before and after entries show whether each file exists and identify its Git blob and size. Use this manifest to verify presence and identity. Assess the omitted contents only to the extent covered by exact-tree verification evidence.");
                        } else {
                            part_attachments[1] = receipt;
                        }
                    }
                    let size = compose_prompt(&part_instruction, &part_attachments)?.len()
                        + PROMPT_RESERVE;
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
                        if best[start].map_or(true, |current| {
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
                let paths: Vec<_> = included[start..end]
                    .iter()
                    .map(|path| scrubber.text(path, &places))
                    .collect();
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
            split = Some(json!(parts));
            Some(format!("Review material needs {needed} bytes with its reserve (gateway limit {LIMIT_PROMPT} bytes). Largest contributions are {largest}.{proposal} Use a smaller committed range or remove optional context. Use args.exclude only for paths you explicitly want covered by blob receipts and separate verification evidence."))
        }
    } else {
        None
    };
    if dry_run {
        let model_result = models::table(&cfg, &repo, &overrides)
            .map_err(GatewayError)
            .and_then(|table| preview_models(&table, &authors, architecture, &cfg));
        let model_error = model_result.as_ref().err().map(|error| error.0.clone());
        let ready = over_limit.is_none() && model_error.is_none();
        let public_path = |path: &String| scrubber.text(path, &places);
        let included: Vec<_> = files
            .iter()
            .filter(|file| !excluded.contains(file))
            .map(public_path)
            .collect();
        let approved_files: Vec<_> = source
            .as_ref()
            .map_or(&files, |source| &source.files)
            .iter()
            .map(public_path)
            .collect();
        let mut excluded_info = json!(excluded_diff);
        for entry in excluded_info.as_array_mut().into_iter().flatten() {
            scrubber.value(&mut entry["path"], &places);
        }
        let mut screen_info = screening.clone();
        for entry in screen_info["withheld"].as_array_mut().into_iter().flatten() {
            scrubber.value(&mut entry["file"], &places);
        }
        let binding = if local_verification.is_some() {
            json!({"kind": "local", "status": "planned", "tree": tree, "targetTree": tree,
                "checks": checks.len(), "verify": verify.len()})
        } else if let Some(evidence) = &verification {
            let kind = if verification_file.is_some() {
                "verificationFile"
            } else if verification_run.is_some() {
                "verificationRun"
            } else {
                "sourceRun"
            };
            json!({"kind": kind, "status": if verification_file.is_some() { "recorded" } else { "finished" },
                "tree": evidence["tree"], "targetTree": tree, "runId": evidence["runId"],
                "receiptSha256": evidence["receiptSha256"], "commands": evidence["commands"].as_array().map(Vec::len)})
        } else {
            json!({"kind": "none", "targetTree": tree})
        };
        // Run IDs have fixed-width components. Use the same width without creating a journal.
        let id = journal::new_run_id();
        let prompt_bytes: Map<String, Value> = review_steps(architecture)
            .iter()
            .map(|review| {
                (
                    review.name.to_string(),
                    json!(review_prompt(review, VERSION, &id, &material).len()),
                )
            })
            .collect();
        let mut result = json!({
            "workflow": NAME, "ready": ready, "base": base, "head": head, "tree": tree,
            "inputSource": if source.is_some() { "sourceRun" } else { "committed range" },
            "sourceRun": source.as_ref().map(|s| &s.id), "previousReview": history.previous,
            "reviewRound": history.round, "reviewLimit": history.limit,
            "includedPaths": included, "excludedPaths": excluded.iter().map(public_path).collect::<Vec<_>>(),
            "excludedDiff": excluded_info, "contextPaths": context.iter().map(public_path).collect::<Vec<_>>(),
            "coverage": { "changedFiles": files.len(), "diffFiles": included.len(), "blobOnlyFiles": excluded.len() },
            "screening": screen_info, "verification": binding,
            "prompt": { "materialBytes": material.len(), "bytesByStep": prompt_bytes, "reserveBytes": PROMPT_RESERVE,
                "requiredBytesWithReserve": needed, "limitBytes": LIMIT_PROMPT, "pendingLocalVerification": local_verification.is_some() },
            "reviewScope": { "approvedFiles": approved_files, "candidateWrites": false, "publicRepo": public,
                "roles": review_steps(architecture).iter().map(|step| step.gateway_role).collect::<Vec<_>>() },
            "nextCommand": if ready { START_COMMAND } else { PREVIEW_COMMAND },
        });
        if let Ok(pair) = model_result {
            result["models"] = json!(pair);
        }
        if let Some(parts) = &split {
            result["split"] = parts.clone();
        }
        let reasons: Vec<_> = over_limit.into_iter().chain(model_error).collect();
        let code = if !reasons.is_empty() {
            result["approved"] = json!(false);
            result["refused"] = json!(reasons.join(" "));
            2
        } else {
            0
        };
        return Ok(Prepared::Preview(Exit { code, result }));
    }
    if let Some(reason) = over_limit {
        let mut exit = refused(reason);
        exit.result["split"] = split.unwrap_or(Value::Null);
        return Ok(Prepared::Refused(exit));
    }
    let table = models::table(&cfg, &repo, &overrides).map_err(GatewayError)?;
    let mut claude = models::ClaudeGate::of(&table);
    let local_codex = models::local_codex(&cfg, "The local Codex gateway is not configured.");
    let server = server.map(|url| executor::server::Server::new(cfg.clone(), url));
    let pair = review_models(
        &table,
        &mut claude,
        &authors,
        architecture,
        |review, pick| {
            if pick.provider == "codex" {
                if let Some(server) = &server {
                    return server
                        .preflight(&[review.gateway_role])
                        .map_err(|error| error.0);
                }
                local_codex()?;
            }
            load_role(&cfg, review.gateway_role, &Overrides::default()).map_err(|error| error.0)?;
            Ok(())
        },
    )?;
    let id = journal::new_run_id();
    let marker = "<attachment path=\"candidate.diff\">\n";
    let diff_start = material.find(marker).ok_or_else(|| GatewayError("Missing review diff attachment.".into()))? + marker.len();
    let diff_end = diff_start + screened_diff.trim_end().len();
    if material.get(diff_start..diff_end) != Some(screened_diff.trim_end()) {
        return fail("Cannot locate the screened review diff.");
    }
    let run = json!({
        "runId": id, "workflow": NAME, "version": VERSION, "release": env!("CARGO_PKG_VERSION"), "createdAt": iso(),
        "label": label, "repo": repo, "base": base, "head": head, "files": files, "architecture": architecture,
        "pair": pair, "authors": authors, "tree": tree, "sourceRun": source.as_ref().map(|s| &s.id),
        "verificationRun": verification.as_ref().and_then(|v| v["runId"].as_str()), "excludedDiff": excluded_diff,
        "localVerification": local_verification,
        "verificationReceipt": verification.as_ref().filter(|v| v["provenance"] == "coordinator").map(|v| json!({
            "provenance": "coordinator", "tree": v["tree"], "sha256": v["receiptSha256"],
        })),
        "previousReview": history.previous, "reviewRound": history.round, "reviewLimit": history.limit,
        "reviewHistory": history.reviews,
        "reviewPolicy": { "forkWords": allowed }, "screening": screening,
        "privacyGate": privacy_gate, "materialDiffStart": diff_start, "materialDiffEnd": diff_end,
        "inputs": { "args": raw, "materialSha256": sha256_hex(&material) },
    });
    let journal = Journal::create(&cfg.home, &id, &run)?;
    journal.write_text("material.md", &material)?;
    Ok(Prepared::Run(id, journal))
}

pub fn resume(id: &str, given: Option<&Value>, retry: Option<&str>) -> Result<Exit> {
    let (mut journal, run) = Journal::open(&Config::new(None)?.home, id)?;
    let version = run["version"].as_str().unwrap_or("");
    if run["workflow"] != NAME
        || !matches!(version, "1" | VERSION)
        || given.is_some_and(|value| value != &run["inputs"]["args"])
    {
        return fail(format!(
            "Run {id} does not match this branch-review command."
        ));
    }
    let _lock = journal.lock()?;
    journal.load()?;
    if let Some(result) = journal.read_value("result.json") {
        if retry.is_some() {
            return fail("This review has finished.");
        }
        if result["stoppedAt"] == "privacy screening" && !journal.events().iter().any(|event| event["kind"] == "stop" && event["step"] == PRIVACY_STEP) {
            journal.append(json!({"kind": "stop", "step": PRIVACY_STEP, "stoppedAt": "privacy screening", "what": "Owner stopped the review."}))?;
        } else if result["stoppedAt"] != "privacy screening" && !journal
            .events()
            .iter()
            .any(|event| event["kind"] == "finished")
        {
            journal.append(json!({ "kind": "finished", "step": "result" }))?;
        }
        return Ok(exit(result));
    }
    if let Some(step) = retry {
        if !journal
            .last_event()
            .is_some_and(|event| event["kind"] == "stop" && event["step"] == step)
        {
            return fail("Retry must name the stopped step.");
        }
        journal.append(json!({ "kind": "rerun", "step": step }))?;
    }
    if version == "1" {
        journal.verify_legacy_workflow(&run, VERSION_ONE_DIGEST)?;
    }
    let mut material = journal.read_verified("material.md", &run["inputs"]["materialSha256"])?;
    let cfg = Config::new(run["repo"].as_str().map(Path::new))?;
    let schema: Value =
        serde_json::from_str(review_contract::REVIEW_SCHEMA).expect("review schema");
    let mut result = json!({
        "runId": id, "workflow": NAME, "version": version, "label": run["label"], "base": run["base"],
        "head": run["head"], "files": run["files"], "models": run["pair"], "journal": journal.dir,
    });
    for name in [
        "sourceRun",
        "verificationRun",
        "verificationReceipt",
        "tree",
        "excludedDiff",
        "screening",
        "previousReview",
        "reviewRound",
        "reviewLimit",
    ] {
        if let Some(value) = run.get(name).filter(|v| !v.is_null()) {
            result[name] = value.clone();
        }
    }
    let mut approved_lines = Vec::new();
    if run["privacyGate"] == true {
        let repo = run["repo"].as_str().map(Path::new).ok_or_else(|| GatewayError("Missing review repository.".into()))?;
        let git = Git::new(repo);
        let words: Vec<String> = run["reviewPolicy"]["forkWords"].as_array().into_iter().flatten()
            .filter_map(Value::as_str).map(String::from).collect();
        let scrubber = input_common::Scrubber::new(&cfg)?.allow_words(&words);
        let places = [(repo.to_string_lossy().into_owned(), "<repo>"), (cfg.home.to_string_lossy().into_owned(), "<zodchi-home>")];
        let mut allowed = Vec::new();
        let mut stop = false;
        for event in journal.events().iter().filter(|event| event["answerType"] == PRIVACY_STEP && event["head"] == run["head"]) {
            if event["ownerAnswer"] == "stop" { stop = true; }
            if event["ownerAnswer"] == "allow" {
                allowed.extend(event["lines"].as_array().into_iter().flatten().cloned());
            }
        }
        let (visible, receipts, lines) = review_source::branch_privacy(&git, &run, id, &scrubber, &places, &allowed)?;
        if allowed.iter().any(|entry| !receipts.contains(entry)) {
            return fail("A saved privacy allowance no longer matches the reviewed head.");
        }
        let remaining: Vec<Value> = receipts.iter().filter(|entry| !allowed.contains(entry)).cloned().collect();
        if stop {
            result["privacyLocations"] = json!(receipts);
            result["stoppedAt"] = json!("privacy screening");
            result["approved"] = json!(false);
            journal.write_value("result.json", &result)?;
            journal.append(json!({"kind": "stop", "step": PRIVACY_STEP, "stoppedAt": "privacy screening", "what": "Owner stopped the review."}))?;
            return Ok(exit(result));
        }
        if !remaining.is_empty() {
            let descriptions: Vec<String> = remaining.iter().map(|line| format!("{}:{} ({}) digest {}", line["file"].as_str().unwrap_or_default(), line["line"], line["reason"].as_str().unwrap_or_default(), line["digest"].as_str().unwrap_or_default())).collect();
            let question = format!("The reviewed commits add withheld lines:\n{}\nAllow one or more listed lines, or stop. Copy each displayed location and digest exactly; file paths may be screened. Unnamed lines remain unresolved.", descriptions.join("\n"));
            if !journal.last_event().is_some_and(|event| event["kind"] == "waiting" && event["step"] == PRIVACY_STEP && event["lines"] == json!(remaining)) {
                journal.append(json!({"kind": "waiting", "step": PRIVACY_STEP, "reason": "review privacy choice", "question": question, "lines": remaining}))?;
            }
            result["status"] = json!("waiting");
            result["question"] = json!(question);
            return Ok(Exit { code: 2, result });
        }
        approved_lines = lines;
        let start = run["materialDiffStart"].as_u64().ok_or_else(|| GatewayError("Missing review diff offset.".into()))? as usize;
        let end = run["materialDiffEnd"].as_u64().ok_or_else(|| GatewayError("Missing review diff offset.".into()))? as usize;
        if material.get(start..end).is_none() { return fail("Invalid review diff offsets."); }
        material.replace_range(start..end, visible.trim_end());
        let withheld = run["screening"]["diffLinesWithheld"].as_u64().unwrap_or(0) as usize;
        let old_notice = format!(" Screening omitted material from {withheld} line(s) in candidate.diff. If a material claim depends on omitted content, record what was not verified.");
        let still_withheld = withheld.saturating_sub(allowed.len());
        let new_notice = if still_withheld == 0 { String::new() } else {
            format!(" Screening omitted material from {still_withheld} line(s) in candidate.diff. If a material claim depends on omitted content, record what was not verified.")
        };
        material = material.replacen(&old_notice, &new_notice, 1);
        result["privacyAllowances"] = json!(allowed);
        if material.len() + PROMPT_RESERVE > LIMIT_PROMPT { return fail("The allowed review material exceeds the gateway limit."); }
    }
    if run["localVerification"].is_object() {
        let available = LIMIT_PROMPT.saturating_sub(material.len() + PROMPT_RESERVE);
        let verification = match verify_candidate(&mut journal, &run, &cfg, available) {
            Ok(verification) => verification,
            Err(error) => {
                return stopped(
                    &mut journal,
                    result,
                    VERIFY_STEP,
                    "infrastructure at verify",
                    &error.0,
                )
            }
        };
        result["verification"] = verification.clone();
        if verification["ok"] != true {
            return stopped(
                &mut journal,
                result,
                VERIFY_STEP,
                "checks failed at verify",
                "Verification commands did not pass on the pinned candidate tree.",
            );
        }
        let receipt = json!({
            "head": verification["head"], "tree": verification["tree"], "ok": true,
            "commands": verification["commands"],
        });
        material = compose_prompt(
            &material,
            &[("verification.json".into(), receipt.to_string().into_bytes())],
        )?;
    }
    let mut reviews = serde_json::Map::new();
    for review in review_steps(run["architecture"] == true) {
        let ReviewStep {
            name: step,
            model_role,
            gateway_role,
            ..
        } = *review;
        if run["pair"][model_role].is_null() {
            return fail(format!("The journal has no model for {model_role}."));
        }
        let pick = Pick::from_json(&run["pair"][model_role]);
        let call = gateway::Call {
            id,
            step,
            round: 1,
            role: gateway_role,
            pick: &pick,
            schema: &schema,
            writer_workspace: None,
            prompt: review_prompt(review, version, id, &material),
        };
        let output_scrubber = input_common::Scrubber::new(&cfg)?;
        let output_places = [(cfg.home.to_string_lossy().into_owned(), "<zodchi-home>")];
        match gateway::ask_normalizing(&mut journal, &cfg, call, |data| {
            if run["privacyGate"] == true {
                scrub_review(data, &output_scrubber, &output_places, &approved_lines);
            }
            review_contract::check_review(data)
        }) {
            Ok(data) => {
                reviews.insert(step.into(), data);
            }
            Err(error) => {
                let (at, reason) = match error {
                    gateway::CallError::Stop { at, reason } => (at, reason),
                    gateway::CallError::Context { .. } => (
                        format!("context too large at {step}"),
                        "The review material and owner remarks exceed the gateway limit.".into(),
                    ),
                };
                let mut reason = json!(reason);
                if run["privacyGate"] == true {
                    scrub_review(&mut reason, &output_scrubber, &output_places, &approved_lines);
                }
                return stopped(&mut journal, result, step, &at, reason.as_str().unwrap_or("Review failed."));
            }
        }
    }
    let blocking: Vec<_> = reviews
        .values()
        .flat_map(review_contract::blocking_findings)
        .collect();
    let approved = blocking.is_empty()
        && reviews
            .values()
            .all(|review| review["verdict"] == "approved");
    let verdict = if approved {
        "approved"
    } else if reviews
        .values()
        .any(|review| review["verdict"] == "blocked")
    {
        "blocked"
    } else {
        "changes_requested"
    };
    result["approved"] = json!(approved);
    result["verdict"] = json!(verdict);
    result["blocking"] = json!(blocking);
    result["review"] = reviews.remove("review").expect("required review");
    result["architecture"] = reviews.remove("architecture").unwrap_or(Value::Null);
    journal.write_value("result.json", &result)?;
    journal.append(json!({ "kind": "finished", "step": "result" }))?;
    Ok(exit(result))
}

fn stopped(
    journal: &mut Journal,
    mut result: Value,
    step: &str,
    at: &str,
    reason: &str,
) -> Result<Exit> {
    journal.append(json!({ "kind": "stop", "step": step, "stoppedAt": at, "what": reason }))?;
    result["stoppedAt"] = json!(at);
    result["infra"] = json!(reason);
    result["approved"] = json!(false);
    Ok(exit(result))
}

fn exit(result: Value) -> Exit {
    Exit {
        code: if result["approved"] == true { 0 } else { 2 },
        result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_review_picks_are_independent_by_provider_and_model() {
        let (mut table, mut claude) = models::test_one_shot_gate(&["reviewer", "architect"], true);
        table.get_mut("architect").unwrap()["candidates"][1]["model"] = json!("opus");
        let pair = review_models(
            &table,
            &mut claude,
            &["codex/author".into()],
            true,
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(pair["reviewer"]["provider"], "claude");
        assert_eq!(pair["reviewer"]["account"], "claude-0123456789abcdef");
        assert_eq!(
            pair["architect"],
            json!({"provider":"codex","model":"opus","effort":"medium"})
        );
        assert!(pair["skipped"][0]
            .as_str()
            .unwrap()
            .contains("architect claude/opus: requires a model distinct"));

        let pair = review_models(
            &table,
            &mut claude,
            &["claude/opus".into()],
            false,
            |_, _| Ok(()),
        )
        .unwrap();
        assert_eq!(pair["reviewer"]["provider"], "codex");
        assert!(pair["skipped"][0]
            .as_str()
            .unwrap()
            .contains("reviewer claude/opus: requires a model distinct"));
    }
}
