//! Landing an approved package on a separately pinned branch.

mod batch;

use crate::candidate::{approved_candidate, ApprovedCandidate};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use zodchi_core::{
    config::Config,
    util::{fail, sha256_hex, GatewayError, Result},
};
use zodchi_flow_engine::{
    boundary::{cut, Exit},
    checks::{self, CheckBatch, CheckOutcome, CommandEnvironment, ProjectPaths, TimedCheck},
    git::Git,
    journal::{self, finished_event, Journal},
    package_source::Source,
    verify::{self, levels},
};

const POLICY: &str = ".zodchi/verify.json";
const USAGE: &str =
    "Usage: zodchi flow land-package <run-id> --onto <branch-ref> --expect <full-oid>";
const SOURCE: &str = "land-package: source not approved";
const MANIFEST: &str = "land-package: unsupported source manifest";
const PROVENANCE: &str = "land-package: missing provenance";
const TARGET: &str = "land-package: target changed";
const UNSAFE: &str = "land-package: unsafe target worktree";
const DRIFT: &str = "land-package: policy drift";
const CHECKS: &str = "land-package: checks not green";
const UNRESOLVED: &str = "land-package: publication unresolved";
const INTERRUPTED: &str = concat!(
    "land-package: an earlier landing of this run was interrupted while updating ",
    "the target worktree. Restore the worktree to the expected commit and run the command again."
);

struct Request<'a> {
    id: &'a str,
    branch: &'a str,
    expect: &'a str,
}

fn parse(args: &[String]) -> Result<Request<'_>> {
    let [id, onto, branch, expect_flag, expect] = args else {
        return fail(USAGE);
    };
    if onto != "--onto"
        || expect_flag != "--expect"
        || !journal::is_run_id(id)
        || !valid_target_syntax(branch, expect)
    {
        return fail(USAGE);
    }
    Ok(Request { id, branch, expect })
}

pub fn land_package(args: &[String]) -> Result<Exit> {
    if args.first().is_some_and(|arg| arg == "--batch") {
        return batch::execute(&args[1..]);
    }
    let result = (|| {
        let request = parse(args)?;
        let (git, home) = landing_context(request.branch, request.expect, USAGE)?;
        run(&git, &home, request)
    })();
    Ok(match result {
        Ok(value) => Exit {
            code: if value["status"] == "blocked" { 2 } else { 0 },
            result: value,
        },
        Err(error) => Exit {
            code: 2,
            result: json!({"status": "blocked", "reason": error.0}),
        },
    })
}

fn valid_target_syntax(branch: &str, expect: &str) -> bool {
    branch
        .strip_prefix("refs/heads/")
        .is_some_and(|suffix| !suffix.is_empty())
        && super::runner::oid(expect)
        && !expect.bytes().all(|byte| byte == b'0')
}

fn valid_ref_format(git: &Git, branch: &str) -> bool {
    git.run(&["check-ref-format", branch]).is_ok()
}

fn landing_context(branch: &str, expect: &str, usage: &str) -> Result<(Git, PathBuf)> {
    let cwd = std::env::current_dir()?;
    let probe = Git::new(&cwd);
    if !valid_ref_format(&probe, branch) {
        return fail(usage);
    }
    let root = probe.run(&["rev-parse", "--show-toplevel"])?;
    let git = Git::new(Path::new(root.trim_end_matches(['\r', '\n'])));
    let format = git.run(&["rev-parse", "--show-object-format"])?;
    let width = match format.trim() {
        "sha1" => 40,
        "sha256" => 64,
        _ => return fail(usage),
    };
    if expect.len() != width {
        return fail(usage);
    }
    let home = Config::new(None)?.home;
    Ok((git, home))
}

fn valid_manifest(run: &Value) -> bool {
    fn has_receipt_field(value: &Value) -> bool {
        match value {
            Value::Object(map) => map.iter().any(|(key, value)| {
                key.to_ascii_lowercase().contains("receipt") || has_receipt_field(value)
            }),
            Value::Array(items) => items.iter().any(has_receipt_field),
            _ => false,
        }
    }
    const FIELDS: &[&str] = &[
        "runId",
        "workflow",
        "version",
        "mode",
        "patchSchema",
        "release",
        "createdAt",
        "repo",
        "base",
        "automaticReviewContextVersion",
        "reviewGapContextVersion",
        "automaticReviewContext",
        "branch",
        "isolated",
        "seed",
        "history",
        "priorWriters",
        "screening",
        "branchAdmission",
        "inputs",
        "pair",
        "verificationMode",
        "verificationPlan",
        "reviewContext",
        "browser",
        "policy",
        "verificationPolicy",
        "buildCommit",
    ];
    const INPUTS: &[&str] = &[
        "args",
        "brief",
        "briefSha256",
        "reviewMd",
        "allowInputLines",
        "argsSha256",
    ];
    const POLICY_FIELDS: &[&str] = &[
        "rounds",
        "fixes",
        "protected",
        "protect",
        "allowCheckChanges",
        "extendClaim",
        "checkTimeoutMin",
        "continuations",
        "executors",
        "checksEnvironment",
    ];
    run["version"] == crate::VERSION
        && run["patchSchema"] == 2
        && !has_receipt_field(run)
        && run
            .as_object()
            .is_some_and(|map| map.keys().all(|key| FIELDS.contains(&key.as_str())))
        && run["inputs"]
            .as_object()
            .is_some_and(|map| map.keys().all(|key| INPUTS.contains(&key.as_str())))
        && run["policy"]
            .as_object()
            .is_some_and(|map| map.keys().all(|key| POLICY_FIELDS.contains(&key.as_str())))
}

fn load_source(
    home: &Path,
    git: &Git,
    request: &Request<'_>,
    journal: &Journal,
    run: &Value,
) -> Result<(Source, ApprovedCandidate)> {
    let result = journal
        .read_value("result.json")
        .ok_or_else(|| GatewayError(SOURCE.into()))?;
    if result["runId"] != request.id
        || result["approved"] != true
        || result["verdict"] != "approved"
        || finished_event(journal.events(), Some(&result))
            .is_none_or(|event| event["verdict"] != "approved")
    {
        return fail(SOURCE);
    }
    if !valid_manifest(run) {
        return fail(MANIFEST);
    }
    if run["base"].as_str().is_none() {
        return fail(PROVENANCE);
    }
    let repo = run["repo"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| GatewayError(PROVENANCE.into()))?;
    if super::common_dir(&Git::new(repo)).map_err(|_| GatewayError(PROVENANCE.into()))?
        != super::common_dir(git).map_err(|_| GatewayError(PROVENANCE.into()))?
    {
        return fail(PROVENANCE);
    }
    let mut raw = run["inputs"]["args"].clone();
    if !raw.is_object() {
        return fail(MANIFEST);
    }
    raw["repo"] = run["repo"].clone();
    zodchi_flow_engine::args::parse(&raw).map_err(|_| GatewayError(MANIFEST.into()))?;
    let mut source =
        Source::load(home, repo, request.id).map_err(|_| GatewayError(SOURCE.into()))?;
    if finished_event(journal.events(), Some(&source.result))
        .is_none_or(|event| event["verdict"] != "approved")
        || source.result["approved"] != true
        || !source.args.isolated
        || source.run["isolated"] != true
        || source.result["verdict"] != "approved"
        || source.result["ownerDecision"] == "accept"
    {
        return fail(SOURCE);
    }
    source.args.allow_owner_check_changes(journal.events());
    for value in [
        &run["base"],
        &source.result["candidate"]["commit"],
        &source.result["candidate"]["tree"],
    ] {
        if value
            .as_str()
            .is_none_or(|oid| oid.len() != request.expect.len() || !super::runner::oid(oid))
        {
            return fail(PROVENANCE);
        }
    }
    let base = run["base"]
        .as_str()
        .ok_or_else(|| GatewayError(PROVENANCE.into()))?;
    let commit = source.result["candidate"]["commit"]
        .as_str()
        .ok_or_else(|| GatewayError(PROVENANCE.into()))?;
    for oid in [base, commit] {
        if object(git, &format!("{oid}^{{commit}}")).map_err(|_| GatewayError(PROVENANCE.into()))?
            != oid
        {
            return fail(PROVENANCE);
        }
    }
    let base_policy = policy_entry(git, base).map_err(|_| GatewayError(DRIFT.into()))?;
    let candidate_policy = policy_entry(git, commit).map_err(|_| GatewayError(DRIFT.into()))?;
    if base_policy != candidate_policy {
        return fail(DRIFT);
    }
    let candidate = approved_candidate(&source, git, request.id)
        .map_err(|_| GatewayError(PROVENANCE.into()))?;
    let review = source.review_context();
    let round = review["round"]
        .as_u64()
        .ok_or_else(|| GatewayError(SOURCE.into()))?;
    let recorded = source.result["rounds"]
        .as_array()
        .and_then(|rows| rows.iter().rev().find(|row| row["review"].is_object()))
        .ok_or_else(|| GatewayError(SOURCE.into()))?;
    let review_index = journal.events().iter().rposition(|event| {
        event["kind"] == "done"
            && event["step"]
                .as_str()
                .and_then(|step| step.strip_prefix("review "))
                .is_some_and(|number| number.parse::<u64>().is_ok_and(|number| number > 0))
    });
    let review_step = review_index.map(|index| &journal.events()[index]);
    let commit_receipt = review_index.and_then(|index| {
        journal.events()[..index].iter().rev().find(|event| {
            event["kind"] == "done"
                && event["round"] == round
                && event["step"].as_str().is_some_and(|step| {
                    step == format!("commit {round}")
                        || (step.starts_with(&format!("privacy {round}."))
                            && step.ends_with(" commit"))
                })
        })
    });
    let current_attempt = review_step
        .and_then(|event| event["step"].as_str())
        .map(|step| journal.attempt(step));
    let reviewed_ref = commit_receipt.and_then(|event| {
        let step = event["step"].as_str()?;
        let suffix = if step == format!("commit {round}") {
            String::new()
        } else {
            let cycle = step
                .strip_prefix(&format!("privacy {round}."))?
                .strip_suffix(" commit")?
                .parse::<u64>()
                .ok()
                .filter(|cycle| *cycle > 0)?;
            format!("privacy-{round}-{cycle}/")
        };
        Some(format!(
            "refs/zodchi/candidates/{}/{suffix}{round}",
            request.id
        ))
    });
    if review["reviewedCommit"] != candidate.commit
        || recorded["n"] != round
        || recorded["verdict"] != "approved"
        || recorded["commit"]["tree"] != candidate.tree
        || review_step.is_none_or(|event| {
            event["round"] != round || event["result"]["verdict"] != review["reviewVerdict"]
        })
        || review_step.and_then(|event| event["attempt"].as_u64()) != current_attempt.map(u64::from)
        || commit_receipt.is_none_or(|event| {
            event["result"]["tree"] != candidate.tree
                || event["step"].as_str().is_none_or(|step| {
                    event["attempt"].as_u64() != Some(u64::from(journal.attempt(step)))
                })
        })
        || reviewed_ref.as_deref().is_none_or(|reference| {
            source.result["candidate"]["ref"] != reference
                || super::direct_commit(git, reference)
                    .ok()
                    .flatten()
                    .as_deref()
                    != Some(candidate.commit.as_str())
        })
    {
        return fail(SOURCE);
    }
    let paths = ProjectPaths::new(home, &Git::new(repo))?;
    let seed = run["seed"].as_str().unwrap_or(&candidate.base);
    let _ = levels::Policy::from_run(git, &candidate.base, seed, run, &source.args, &paths)
        .map_err(|_| GatewayError(DRIFT.into()))?;
    Ok((source, candidate))
}

struct LandingPlan {
    policy: levels::Policy,
    settings: verify::Plan,
    selection: Value,
    commands: Vec<String>,
    full: Vec<TimedCheck>,
    land: Vec<TimedCheck>,
    timeout: f64,
}

fn timed_pin(checks: &[TimedCheck]) -> Value {
    json!(checks
        .iter()
        .map(|check| json!({"id": check.id, "command": check.cmd, "timeoutSec": check.timeout_sec}))
        .collect::<Vec<_>>())
}

impl LandingPlan {
    fn load(
        git: &Git,
        paths: &ProjectPaths,
        source: &Source,
        expect: &str,
        tree: &str,
    ) -> Result<Self> {
        let mut args = source.args.clone();
        args.setup.clear();
        args.checks.clear();
        args.verify.clear();
        args.verify_names.clear();
        let (policy, settings) = levels::Policy::admit(git, expect, expect, &args, paths)
            .map_err(|_| GatewayError(DRIFT.into()))?
            .ok_or_else(|| GatewayError("land-package: target policy requires levels".into()))?;
        let selection = policy
            .select(git, tree)
            .map_err(|_| GatewayError(DRIFT.into()))?;
        let commands = policy
            .replay(tree, &selection)
            .map_err(|_| GatewayError(DRIFT.into()))?;
        let changed = selection["changedPaths"]
            .as_array()
            .ok_or_else(|| GatewayError(DRIFT.into()))?
            .iter()
            .map(|value| value.as_str().ok_or_else(|| GatewayError(DRIFT.into())))
            .collect::<Result<Vec<_>>>()?;
        let (full, land) = policy
            .landing_timed_checks(&changed)
            .map_err(|_| GatewayError(DRIFT.into()))?;
        Ok(Self {
            policy,
            settings,
            selection,
            commands,
            full,
            land,
            timeout: args.check_timeout_min,
        })
    }

    fn pin(&self) -> Value {
        json!({"policy": self.policy.pin(), "settings": self.settings.to_json(), "selection": self.selection,
        "package": self.settings.checks, "full": timed_pin(&self.full), "integration": self.commands,
        "land": timed_pin(&self.land), "timeoutMinutes": self.timeout,
        "batchOrder": [
            {"group": "package", "source": self.settings.check_source},
            {"group": "full", "source": checks::PRE_REVIEW_SOURCE},
            {"group": "land", "source": checks::PRE_REVIEW_SOURCE},
            {"group": "integration", "source": levels::INTEGRATION_SOURCE}
        ]})
    }

    fn run(
        &self,
        git: &Git,
        home: &Path,
        journal: &mut Journal,
        paths: &ProjectPaths,
        step: &str,
        tree: &str,
    ) -> Result<Vec<Value>> {
        checks::preflight()?;
        checks::preflight_tools(&self.settings.project().tools)?;
        let selected = self
            .full
            .iter()
            .chain(&self.land)
            .cloned()
            .collect::<Vec<_>>();
        let logs = journal.file(&format!("logs/{step}"));
        let batch = CheckBatch {
            step,
            round: 1,
            attempt: 1,
            tree,
            head: None,
            logs: &logs,
            limit: Duration::from_secs_f64(self.timeout * 60.0),
            environment: CommandEnvironment {
                repo: Some(&git.root),
                extra: Some(&self.settings.project().env),
            },
            checks: (self.settings.check_source, &self.settings.checks),
            verify: (levels::INTEGRATION_SOURCE, &self.commands),
        };
        let (outcome, _) = batch.run_admitted(
            home,
            journal,
            paths,
            &self.settings.project().cache,
            Some(&self.settings),
            (&[], &[]),
            &selected,
            |dir| git.checkout_for_checks(tree, dir),
        )?;
        let CheckOutcome::Finished { evidence, .. } = outcome else {
            return fail(CHECKS);
        };
        let expected = self.settings.checks.len() + selected.len() + self.commands.len();
        if evidence.len() != expected || !checks::passed(&evidence) {
            return fail(CHECKS);
        }
        Ok(evidence)
    }
}

fn receipt_matches(plan: &LandingPlan, tree: &str, receipt: &Value) -> bool {
    let Some(evidence) = receipt["evidence"].as_array() else {
        return false;
    };
    if receipt["ok"] != true || receipt["tree"] != tree || !checks::passed(evidence) {
        return false;
    }
    let mut expected: Vec<(String, &str, Option<&TimedCheck>)> = plan
        .settings
        .checks
        .iter()
        .map(|command| (command.clone(), plan.settings.check_source, None))
        .collect();
    expected.extend(
        plan.full
            .iter()
            .chain(&plan.land)
            .map(|check| (check.cmd.clone(), checks::PRE_REVIEW_SOURCE, Some(check))),
    );
    expected.extend(
        plan.commands
            .iter()
            .map(|command| (command.clone(), levels::INTEGRATION_SOURCE, None)),
    );
    evidence.len() == expected.len()
        && evidence
            .iter()
            .zip(expected)
            .all(|(row, (command, source, timed))| {
                row["command"] == command
                    && row["source"] == source
                    && row["exitCode"] == 0
                    && timed.is_none_or(|check| {
                        row["checkId"] == check.id && row["timeoutSec"] == check.timeout_sec
                    })
            })
}

fn receipt_recorded(journal: &Journal, step: &str, tree: &str, receipt: &Value) -> bool {
    let Some(evidence) = receipt["evidence"].as_array() else {
        return false;
    };
    let events: Vec<_> = journal
        .events()
        .iter()
        .filter(|event| {
            event["step"] == step
                && event["attempt"] == 1
                && matches!(
                    event["kind"].as_str(),
                    Some("check started" | "check ended")
                )
        })
        .collect();
    let green_seq = journal
        .events()
        .iter()
        .rev()
        .find(|event| {
            event["kind"] == "package landing green"
                && event["step"] == step
                && event["attempt"] == 1
                && event["receipt"] == *receipt
        })
        .and_then(|event| event["seq"].as_u64());
    events.len() == evidence.len() * 2
        && green_seq.is_none_or(|seq| {
            events
                .iter()
                .all(|event| event["seq"].as_u64().is_some_and(|at| at < seq))
        })
        && events
            .as_chunks::<2>()
            .0
            .iter()
            .zip(evidence)
            .enumerate()
            .all(|(index, (pair, row))| {
                pair[0]["kind"] == "check started"
                    && pair[1]["kind"] == "check ended"
                    && pair[0]["tree"] == tree
                    && pair[1]["tree"] == tree
                    && pair[0]["commandIndex"] == index + 1
                    && pair[1]["commandIndex"] == index + 1
                    && pair[0]["pid"].as_u64().is_some()
                    && pair[0]["pid"] == pair[1]["pid"]
                    && pair[1]["result"] == *row
            })
}

fn receipt_matches_pin(pin: &Value, tree: &str, receipt: &Value) -> bool {
    let Some(evidence) = receipt["evidence"].as_array() else {
        return false;
    };
    if receipt["ok"] != true || receipt["tree"] != tree || !checks::passed(evidence) {
        return false;
    }
    let Some(package) = pin["package"].as_array() else {
        return false;
    };
    let Some(full) = pin["full"].as_array() else {
        return false;
    };
    let Some(land) = pin["land"].as_array() else {
        return false;
    };
    let Some(integration) = pin["integration"].as_array() else {
        return false;
    };
    let Some(source) = pin["settings"]["checkSource"].as_str() else {
        return false;
    };
    if source != "project.levels.package" || package.is_empty() {
        return false;
    }
    if evidence.len() != package.len() + full.len() + land.len() + integration.len() {
        return false;
    }
    let mut rows = evidence.iter();
    for command in package {
        let Some(row) = rows.next() else {
            return false;
        };
        if !command.is_string()
            || row["command"] != *command
            || row["source"] != source
            || row["exitCode"] != 0
        {
            return false;
        }
    }
    for check in full.iter().chain(land) {
        let Some(row) = rows.next() else {
            return false;
        };
        if !check["id"].is_string()
            || !check["command"].is_string()
            || check["timeoutSec"].as_u64().is_none()
            || row["command"] != check["command"]
            || row["source"] != checks::PRE_REVIEW_SOURCE
            || row["checkId"] != check["id"]
            || row["timeoutSec"] != check["timeoutSec"]
            || row["exitCode"] != 0
        {
            return false;
        }
    }
    for command in integration {
        let Some(row) = rows.next() else {
            return false;
        };
        if !command.is_string()
            || row["command"] != *command
            || row["source"] != levels::INTEGRATION_SOURCE
            || row["exitCode"] != 0
        {
            return false;
        }
    }
    true
}

fn placement_value(placement: &publish::Placement) -> Value {
    match placement {
        publish::Placement::UncheckedOut => json!({"kind": "unchecked"}),
        publish::Placement::CheckedOut(path) => json!({"kind": "checked-out", "path": path}),
    }
}

fn staged_digest(staged: &Value) -> String {
    let mut pinned = staged.clone();
    if let Some(fields) = pinned.as_object_mut() {
        fields.remove("seq");
        fields.remove("at");
    }
    sha256_hex(pinned.to_string())
}

fn retention_ref(staged: &Value) -> Result<&str> {
    let reference = staged["retentionRef"]
        .as_str()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let suffix = reference
        .strip_prefix("refs/zodchi/land-package/")
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    if suffix.len() != 32
        || !suffix
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return fail(UNRESOLVED);
    }
    Ok(reference)
}

fn verify_retention(git: &Git, staged: &Value, commit: &str) -> Result<()> {
    if super::direct_commit(git, retention_ref(staged)?)?.as_deref() != Some(commit) {
        return fail(UNRESOLVED);
    }
    Ok(())
}

fn retain(git: &Git, journal: &mut Journal, staged: &Value, commit: &str) -> Result<()> {
    let reference = retention_ref(staged)?;
    let recorded = journal.events().iter().any(|event| {
        event["kind"] == "package landing retained"
            && event["reference"] == reference
            && event["commit"] == commit
    });
    match super::direct_commit(git, reference)? {
        Some(existing) if existing == commit => {}
        None if !recorded => {
            let absent = "0".repeat(commit.len());
            let transaction = format!("option no-deref\nupdate {reference} {commit} {absent}\n");
            git.run_env(
                &["update-ref", "--stdin"],
                &[],
                Some(transaction.as_bytes()),
            )?;
        }
        _ => return fail(UNRESOLVED),
    }
    verify_retention(git, staged, commit)?;
    if !recorded {
        journal.append(
            json!({"kind": "package landing retained", "reference": reference, "commit": commit}),
        )?;
    }
    Ok(())
}

fn placement_from(value: &Value) -> Result<publish::Placement> {
    match value["kind"].as_str() {
        Some("unchecked") if value.as_object().is_some_and(|row| row.len() == 1) => {
            Ok(publish::Placement::UncheckedOut)
        }
        Some("checked-out") if value.as_object().is_some_and(|row| row.len() == 2) => {
            let path = value["path"]
                .as_str()
                .map(Path::new)
                .filter(|path| path.is_absolute())
                .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
            Ok(publish::Placement::CheckedOut(path.to_path_buf()))
        }
        _ => fail(UNRESOLVED),
    }
}

fn completion(
    journal: &mut Journal,
    request: &Request<'_>,
    commit: &str,
    tree: &str,
) -> Result<Value> {
    let result = json!({"status": "landed", "message": "land-package: published", "runId": request.id,
        "branch": request.branch, "base": request.expect, "commit": commit, "tree": tree});
    if !journal
        .events()
        .iter()
        .any(|event| event["kind"] == "package landing published" && event["result"] == result)
    {
        journal.append(json!({"kind": "package landing published", "result": result}))?;
    }
    Ok(result)
}

fn finish_publication(
    git: &Git,
    journal: &mut Journal,
    request: &Request<'_>,
    intent: &Value,
    commit: &str,
    tree: &str,
) -> Result<Value> {
    let placement = placement_from(&intent["placement"])?;
    let action = intent["action"]
        .as_str()
        .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
    let hooks = journal.file("landing/hooks");
    let publication = publish::Publication {
        branch: request.branch,
        expect: request.expect,
        commit,
        action,
        placement: &placement,
        hooks: &hooks,
    };
    let state =
        publish::reconcile(git, &publication).map_err(|_| GatewayError(UNRESOLVED.into()))?;
    let state = if state == publish::PublicationState::RetrySameIntent {
        publish::publish(git, &publication).map_err(|_| GatewayError(UNRESOLVED.into()))?
    } else {
        state
    };
    match state {
        publish::PublicationState::AtStaged => {
            cut("package landing effect");
            completion(journal, request, commit, tree)
        }
        publish::PublicationState::DirtyWorktree { paths, remaining } => Ok(
            json!({"status": "blocked", "reason": INTERRUPTED, "detail": {"paths": paths, "remaining": remaining}}),
        ),
        _ => fail(UNRESOLVED),
    }
}

fn run(git: &Git, home: &Path, request: Request<'_>) -> Result<Value> {
    let common = super::common_dir(git)?;
    let queue = super::Queue::new(home, &common, request.branch)?;
    let _queue_lock = queue.lock()?;
    let (mut journal, _) =
        Journal::open(home, request.id).map_err(|_| GatewayError(SOURCE.into()))?;
    let _run_lock = journal.lock()?;
    let events = std::fs::read(journal.file("events.jsonl"))?;
    if !events.is_empty() && !events.ends_with(b"\n") {
        return fail(UNRESOLVED);
    }
    journal.load_for_shutdown()?;
    let identity = json!({"runId": request.id, "gitCommonDir": common, "branch": request.branch, "expect": request.expect});
    let prior = journal
        .events()
        .iter()
        .rev()
        .find(|event| event["kind"] == "package landing staged" && event["identity"] == identity)
        .cloned();
    let mut prior_intent = None;
    for (index, event) in journal.events().iter().enumerate() {
        if event["kind"] != "package landing publish intent" {
            continue;
        }
        if event["identity"] == identity {
            prior_intent = Some(event.clone());
        } else if !journal.events()[index + 1..].iter().any(|later| {
            later["kind"] == "package landing published"
                && later["result"]["runId"] == event["identity"]["runId"]
                && later["result"]["branch"] == event["identity"]["branch"]
                && later["result"]["base"] == event["identity"]["expect"]
                && later["result"]["commit"] == event["commit"]
        }) {
            return fail(UNRESOLVED);
        }
    }
    if prior.is_none() && prior_intent.is_some() {
        return fail(UNRESOLVED);
    }
    if let (Some(staged), Some(intent)) = (prior.as_ref(), prior_intent.as_ref()) {
        let commit = intent["commit"]
            .as_str()
            .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
        if super::runner::oid(commit) && commit.len() == request.expect.len() {
            let live = super::direct_commit(git, request.branch)
                .map_err(|_| GatewayError(UNRESOLVED.into()))?;
            if live.as_deref() != Some(commit) && live.as_deref() != Some(request.expect) {
                return fail(UNRESOLVED);
            }
            let tree = intent["tree"]
                .as_str()
                .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
            let step = intent["step"]
                .as_str()
                .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
            let intent_pos = journal
                .events()
                .iter()
                .rposition(|event| event == intent)
                .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
            let green = journal.events()[..intent_pos]
                .iter()
                .rev()
                .find(|event| {
                    event["kind"] == "package landing green"
                        && event["step"] == step
                        && event["attempt"] == 1
                })
                .ok_or_else(|| GatewayError(UNRESOLVED.into()))?;
            let receipt = &green["receipt"];
            if staged["commit"] != commit
                || staged["tree"] != tree
                || staged["step"] != step
                || staged["attempt"] != 1
                || journal.attempt(step) != 1
                || staged["placement"] != intent["placement"]
                || intent["stagedDigest"] != staged_digest(staged)
                || staged["seq"]
                    .as_u64()
                    .zip(green["seq"].as_u64())
                    .is_none_or(|(staged, green)| staged >= green)
                || !super::runner::oid(tree)
                || tree.len() != request.expect.len()
                || intent["greenDigest"] != sha256_hex(receipt.to_string())
                || !receipt_matches_pin(&staged["plan"], tree, receipt)
                || !receipt_recorded(&journal, step, tree, receipt)
            {
                return fail(UNRESOLVED);
            }
            if live.as_deref() == Some(commit) {
                return completion(&mut journal, &request, commit, tree);
            }
            verify_retention(git, staged, commit)?;
            return finish_publication(git, &mut journal, &request, intent, commit, tree);
        }
        return fail(UNRESOLVED);
    }
    if !git
        .run(&["for-each-ref", "--format=%(refname)", "refs/replace/"])?
        .is_empty()
    {
        return fail(DRIFT);
    }
    let (_, run) = Journal::open(home, request.id).map_err(|_| GatewayError(SOURCE.into()))?;
    let (source, candidate) = load_source(home, git, &request, &journal, &run)?;
    let paths = ProjectPaths::new(home, &Git::new(Path::new(&source.args.repo)))?;
    let fresh = prior.is_none();
    let staged = if let Some(staged) = prior {
        staged
    } else {
        if super::direct_commit(git, request.branch)
            .ok()
            .flatten()
            .as_deref()
            != Some(request.expect)
        {
            return fail(TARGET);
        }
        let placement = publish::inspect(git, request.branch, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        publish::fresh_clean(&placement, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        // Admit target policy before writing any staged objects.
        let target_tree = object(git, &format!("{}^{{tree}}", request.expect))
            .map_err(|_| GatewayError(TARGET.into()))?;
        LandingPlan::load(git, &paths, &source, request.expect, &target_tree)?;
        std::fs::create_dir_all(journal.file("landing"))?;
        let (commit, tree) = stage(
            git,
            &candidate.base,
            &candidate.commit,
            &candidate.tree,
            request.expect,
            &journal.file("landing"),
        )?
        .ok_or_else(|| GatewayError("land-package: staging conflict".into()))?;
        let plan = LandingPlan::load(git, &paths, &source, request.expect, &tree)?;
        let red_parent = if ancestor(git, &candidate.base, request.expect)? {
            None
        } else {
            parents(git, &candidate.base)?.into_iter().next()
        };
        let row = json!({"kind": "package landing staged", "identity": identity,
            "sourceBase": candidate.base, "sourceCommit": candidate.commit, "sourceTree": candidate.tree,
            "redParent": red_parent,
            "commit": commit, "tree": tree, "plan": plan.pin(), "placement": placement_value(&placement), "checkRepo": source.args.repo,
            "retentionRef": format!("refs/zodchi/land-package/{:032x}", rand::random::<u128>()),
            "step": format!("land-package-check-{:032x}", rand::random::<u128>()), "attempt": 1});
        journal.append(row.clone())?;
        row
    };
    let field = |name: &str| {
        staged[name]
            .as_str()
            .ok_or_else(|| GatewayError(UNRESOLVED.into()))
    };
    let commit = field("commit")?;
    let tree = field("tree")?;
    let step = field("step")?;
    if commit.len() != request.expect.len()
        || tree.len() != request.expect.len()
        || !super::runner::oid(commit)
        || !super::runner::oid(tree)
    {
        return fail(UNRESOLVED);
    }
    let rebuilt = stage(
        git,
        &candidate.base,
        &candidate.commit,
        &candidate.tree,
        request.expect,
        &journal.file("landing"),
    )?
    .ok_or_else(|| GatewayError("land-package: staging conflict".into()))?;
    if rebuilt != (commit.to_owned(), tree.to_owned()) {
        return fail(UNRESOLVED);
    }
    retain(git, &mut journal, &staged, commit)?;
    if fresh {
        cut("package landing staged");
    }
    let red_parent = if ancestor(git, &candidate.base, request.expect)? {
        None
    } else {
        parents(git, &candidate.base)?.into_iter().next()
    };
    if staged["sourceBase"] != candidate.base
        || staged["sourceCommit"] != candidate.commit
        || staged["sourceTree"] != candidate.tree
        || staged["checkRepo"] != source.args.repo
        || staged["attempt"] != 1
        || journal.attempt(step) != 1
        || staged["redParent"] != json!(red_parent)
        || !step
            .strip_prefix("land-package-check-")
            .is_some_and(|suffix| {
                suffix.len() == 32
                    && suffix
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            })
        || [
            commit,
            tree,
            candidate.base.as_str(),
            candidate.commit.as_str(),
            candidate.tree.as_str(),
        ]
        .iter()
        .any(|oid| oid.len() != request.expect.len() || !super::runner::oid(oid))
        || object(git, &format!("{commit}^{{tree}}"))? != tree
        || (commit != request.expect && parents(git, commit)?.as_slice() != [request.expect])
    {
        return fail(UNRESOLVED);
    }
    let plan = LandingPlan::load(git, &paths, &source, request.expect, tree)?;
    if staged["plan"] != plan.pin() {
        return fail(DRIFT);
    }
    let green = journal
        .events()
        .iter()
        .rev()
        .find(|event| {
            event["kind"] == "package landing green"
                && event["step"] == step
                && event["attempt"] == 1
        })
        .cloned();
    let receipt = if let Some(green) = green {
        let receipt = green["receipt"].clone();
        if !receipt_matches(&plan, tree, &receipt)
            || !receipt_recorded(&journal, step, tree, &receipt)
        {
            return fail(CHECKS);
        }
        receipt
    } else {
        if prior_intent.is_some() {
            return fail(UNRESOLVED);
        }
        if super::direct_commit(git, request.branch)
            .ok()
            .flatten()
            .as_deref()
            != Some(request.expect)
        {
            return fail(TARGET);
        }
        let placement = publish::inspect(git, request.branch, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        if placement_value(&placement) != staged["placement"] {
            return fail(UNSAFE);
        }
        publish::fresh_clean_for(&placement, request.expect, commit)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        let check_git = Git::new(Path::new(&source.args.repo));
        let evidence = plan
            .run(&check_git, home, &mut journal, &paths, step, tree)
            .map_err(|_| GatewayError(CHECKS.into()))?;
        let receipt = json!({"ok": true, "tree": tree, "evidence": evidence});
        if !receipt_matches(&plan, tree, &receipt)
            || !receipt_recorded(&journal, step, tree, &receipt)
        {
            return fail(CHECKS);
        }
        journal.append(json!({"kind": "package landing green", "step": step, "attempt": 1, "receipt": receipt}))?;
        cut("package landing green");
        receipt
    };
    let digest = sha256_hex(receipt.to_string());
    let intent = if let Some(intent) = prior_intent {
        if intent["commit"] != commit
            || intent["tree"] != tree
            || intent["greenDigest"] != digest
            || intent["step"] != step
        {
            return fail(UNRESOLVED);
        }
        intent
    } else {
        verify_retention(git, &staged, commit)?;
        let (_, latest_run) = Journal::open(home, request.id)?;
        let (latest_source, latest) = load_source(home, git, &request, &journal, &latest_run)?;
        if latest.commit != candidate.commit
            || latest.tree != candidate.tree
            || latest.base != candidate.base
        {
            return fail(PROVENANCE);
        }
        if LandingPlan::load(git, &paths, &latest_source, request.expect, tree)?.pin() != plan.pin()
        {
            return fail(DRIFT);
        }
        if super::direct_commit(git, request.branch)
            .ok()
            .flatten()
            .as_deref()
            != Some(request.expect)
        {
            return fail(TARGET);
        }
        let placement = publish::inspect(git, request.branch, request.expect)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        if placement_value(&placement) != staged["placement"] {
            return fail(UNSAFE);
        }
        publish::fresh_clean_for(&placement, request.expect, commit)
            .map_err(|_| GatewayError(UNSAFE.into()))?;
        let row = json!({"kind": "package landing publish intent", "identity": identity, "commit": commit, "tree": tree,
            "step": step, "greenDigest": digest, "placement": placement_value(&placement),
            "stagedDigest": staged_digest(&staged),
            "action": format!("zodchi: land package {:032x}", rand::random::<u128>())});
        journal.append(row.clone())?;
        cut("package landing publish intent");
        row
    };
    finish_publication(git, &mut journal, &request, &intent, commit, tree)
}

fn object(git: &Git, expression: &str) -> Result<String> {
    Ok(git
        .run(&[
            "--no-replace-objects",
            "rev-parse",
            "--verify",
            "--end-of-options",
            expression,
        ])?
        .trim()
        .to_owned())
}

fn policy_entry(git: &Git, tree: &str) -> Result<Option<(String, String, String)>> {
    let output = git.run(&["--no-replace-objects", "ls-tree", "-z", tree, "--", POLICY])?;
    if output.is_empty() {
        return Ok(None);
    }
    let entry = output
        .strip_suffix('\0')
        .ok_or_else(|| GatewayError(DRIFT.into()))?;
    let (meta, path) = entry
        .split_once('\t')
        .ok_or_else(|| GatewayError(DRIFT.into()))?;
    let fields: Vec<_> = meta.split(' ').collect();
    if path != POLICY
        || fields.len() != 3
        || fields[1] != "blob"
        || !matches!(fields[0], "100644" | "100755")
        || !super::runner::oid(fields[2])
    {
        return fail(DRIFT);
    }
    Ok(Some((
        fields[0].to_owned(),
        fields[1].to_owned(),
        fields[2].to_owned(),
    )))
}

fn parents(git: &Git, commit: &str) -> Result<Vec<String>> {
    let line = git.run(&[
        "--no-replace-objects",
        "rev-list",
        "--parents",
        "-n",
        "1",
        commit,
    ])?;
    let mut fields = line.split_whitespace();
    if fields.next() != Some(commit) {
        return fail("Invalid commit provenance.");
    }
    Ok(fields.map(str::to_owned).collect())
}

fn ancestor(git: &Git, base: &str, tip: &str) -> Result<bool> {
    git.test(&[
        "--no-replace-objects",
        "merge-base",
        "--is-ancestor",
        base,
        tip,
    ])
}

fn wrapper(git: &Git, tree: &str, parent: &str) -> Result<String> {
    wrapper_with_message(git, tree, parent, "Package landing staging\n")
}

fn wrapper_with_message(git: &Git, tree: &str, parent: &str, message: &str) -> Result<String> {
    let body = format!(
        "tree {tree}\nparent {parent}\nauthor Zodchi <flow@localhost> 0 +0000\ncommitter Zodchi <flow@localhost> 0 +0000\n\n{message}"
    );
    Ok(git
        .run_env(
            &["hash-object", "-t", "commit", "-w", "--stdin"],
            &[],
            Some(body.as_bytes()),
        )?
        .trim()
        .to_owned())
}

fn merge(git: &Git, base: &str, ours: &str, theirs: &str) -> Result<Option<String>> {
    let base_arg = format!("--merge-base={base}");
    let output = git.output(
        &[
            "--no-replace-objects",
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &base_arg,
            ours,
            theirs,
        ],
        &[],
        None,
    )?;
    match output.status.code() {
        Some(1) => Ok(None),
        Some(0) => {
            let tree = std::str::from_utf8(&output.stdout).unwrap_or("").trim();
            if !super::runner::oid(tree) || object(git, &format!("{tree}^{{tree}}"))? != tree {
                return fail("Invalid merged tree.");
            }
            Ok(Some(tree.to_owned()))
        }
        _ => fail("Cannot merge staged trees."),
    }
}

fn red_tree(git: &Git, base: &str, parent: &str, scratch: &Path) -> Result<String> {
    let entry = policy_entry(git, parent)?;
    let index = scratch.join(format!("{:x}", rand::random::<u64>()));
    let env = [("GIT_INDEX_FILE", index.clone().into_os_string())];
    let zero = "0".repeat(base.len());
    let row = match entry {
        Some((mode, _, blob)) => format!("{mode} {blob}\t{POLICY}\0"),
        None => format!("0 {zero}\t{POLICY}\0"),
    };
    let result = git
        .run_env(&["--no-replace-objects", "read-tree", base], &env, None)
        .and_then(|_| {
            git.run_env(
                &["update-index", "-z", "--index-info"],
                &env,
                Some(row.as_bytes()),
            )
        })
        .and_then(|_| git.run_env(&["write-tree"], &env, None));
    let _ = std::fs::remove_file(index);
    let tree = result?.trim().to_owned();
    if policy_entry(git, &tree)? != policy_entry(git, parent)? {
        return fail("Cannot preserve policy entry.");
    }
    Ok(tree)
}

fn stage(
    git: &Git,
    base: &str,
    candidate: &str,
    candidate_tree: &str,
    target: &str,
    scratch: &Path,
) -> Result<Option<(String, String)>> {
    if object(git, &format!("{candidate}^{{tree}}"))? != candidate_tree
        || (candidate != base && parents(git, candidate)?.as_slice() != [base])
    {
        return fail(PROVENANCE);
    }
    if policy_entry(git, base)? != policy_entry(git, candidate)? {
        return fail(DRIFT);
    }
    let mut current = target.to_owned();
    if !ancestor(git, base, target)? {
        let parent = parents(git, base)?;
        if parent.len() != 1 || !ancestor(git, &parent[0], target)? {
            return fail(PROVENANCE);
        }
        let red =
            red_tree(git, base, &parent[0], scratch).map_err(|_| GatewayError(DRIFT.into()))?;
        let red_commit = wrapper(git, &red, &parent[0])?;
        let Some(tree) = merge(git, &parent[0], &current, &red_commit)? else {
            return Ok(None);
        };
        current = wrapper(git, &tree, &current)?;
    }
    let tree = if candidate == base {
        object(git, &format!("{current}^{{tree}}"))?
    } else {
        let Some(tree) = merge(git, base, &current, candidate)? else {
            return Ok(None);
        };
        tree
    };
    if policy_entry(git, &tree)? != policy_entry(git, target)? {
        return fail(DRIFT);
    }
    let target_tree = object(git, &format!("{target}^{{tree}}"))?;
    let commit = if tree == target_tree {
        target.to_owned()
    } else {
        wrapper(git, &tree, target)?
    };
    Ok(Some((commit, tree)))
}

mod publish {
    use super::super::direct_commit;
    use std::{
        collections::BTreeSet,
        fs,
        path::{Path, PathBuf},
    };
    use zodchi_core::util::{fail, write_atomic, GatewayError, Result};
    use zodchi_flow_engine::git::Git;

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum Placement {
        UncheckedOut,
        CheckedOut(PathBuf),
    }

    pub(super) struct Publication<'a> {
        pub(super) branch: &'a str,
        pub(super) expect: &'a str,
        pub(super) commit: &'a str,
        pub(super) action: &'a str,
        pub(super) placement: &'a Placement,
        pub(super) hooks: &'a Path,
    }

    #[derive(Debug, PartialEq, Eq)]
    pub(super) enum PublicationState {
        AtStaged,
        RetrySameIntent,
        DirtyWorktree {
            paths: Vec<String>,
            remaining: usize,
        },
        Unresolved,
    }

    pub(super) fn inspect(git: &Git, branch: &str, expect: &str) -> Result<Placement> {
        let output = git.output(&["worktree", "list", "--porcelain", "-z"], &[], None)?;
        if !output.status.success() || !output.stdout.ends_with(b"\0\0") {
            return fail("Cannot inspect worktree placement.");
        }
        let mut found = None;
        for record in output
            .stdout
            .split(|byte| *byte == 0)
            .collect::<Vec<_>>()
            .split(|s| s.is_empty())
        {
            if record.is_empty() {
                continue;
            }
            let fields = record
                .iter()
                .map(|s| std::str::from_utf8(s))
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|_| GatewayError("Invalid worktree list encoding.".into()))?;
            let path = fields
                .first()
                .and_then(|field| field.strip_prefix("worktree "))
                .ok_or_else(|| GatewayError("Invalid worktree list.".into()))?;
            if !Path::new(path).is_absolute() {
                return fail("Invalid worktree path.");
            }
            if fields.len() == 2 && fields[1] == "bare" {
                continue;
            }
            let heads: Vec<_> = fields
                .iter()
                .filter_map(|field| field.strip_prefix("HEAD "))
                .collect();
            let branches: Vec<_> = fields
                .iter()
                .filter_map(|field| field.strip_prefix("branch "))
                .collect();
            let detached = fields.iter().filter(|field| **field == "detached").count();
            if heads.len() != 1
                || branches.len() > 1
                || heads[0].len() != expect.len()
                || !super::super::runner::oid(heads[0])
                || branches
                    .iter()
                    .any(|reference| !reference.starts_with("refs/heads/"))
                || detached > 1
                || (branches.is_empty() && detached != 1)
                || (!branches.is_empty() && detached != 0)
                || fields.iter().skip(1).any(|field| {
                    !field.starts_with("HEAD ")
                        && !field.starts_with("branch ")
                        && *field != "detached"
                        && *field != "locked"
                        && !field.starts_with("locked ")
                        && *field != "prunable"
                        && !field.starts_with("prunable ")
                })
            {
                return fail("Ambiguous worktree list.");
            }
            if detached == 1 {
                let checkout = Git::new(Path::new(path));
                let dir = checkout.run(&["rev-parse", "--absolute-git-dir"])?;
                let dir = Path::new(dir.trim_end_matches(['\r', '\n']));
                for name in ["rebase-apply", "rebase-merge", "BISECT_START"] {
                    if dir.join(name).try_exists()? {
                        let owner_file = if name == "BISECT_START" {
                            dir.join(name)
                        } else {
                            dir.join(name).join("head-name")
                        };
                        // BISECT_START and rebase head-name can hold a commit ID or a name.
                        // A short name can itself look like a full ref. Refuse on a read
                        // error or if either spelling identifies the target branch.
                        let owner = std::fs::read_to_string(owner_file)
                            .map_err(|_| GatewayError("Unknown operation branch.".into()))?;
                        let owner = owner.trim_end_matches(['\r', '\n']);
                        if owner == branch || branch.strip_prefix("refs/heads/") == Some(owner) {
                            return fail("Detached worktree has an operation in progress.");
                        }
                    }
                }
            }
            if branches.first().copied() == Some(branch) {
                if found.is_some()
                    || heads[0] != expect
                    || fields.iter().any(|field| {
                        *field == "bare"
                            || field.starts_with("prunable")
                            || field.starts_with("locked")
                    })
                {
                    return fail("Ambiguous target worktree.");
                }
                let path = fs::canonicalize(path)?;
                let checkout = Git::new(&path);
                let root = checkout.run(&["rev-parse", "--show-toplevel"])?;
                if fs::canonicalize(root.trim_end_matches(['\r', '\n']))? != path
                    || super::super::common_dir(&checkout)? != super::super::common_dir(git)?
                    || checkout
                        .run(&["symbolic-ref", "--quiet", "--no-recurse", "HEAD"])?
                        .trim()
                        != branch
                    || direct_commit(&checkout, branch)?.as_deref() != Some(expect)
                {
                    return fail("Target worktree identity changed.");
                }
                found = Some(path);
            }
        }
        Ok(found.map_or(Placement::UncheckedOut, Placement::CheckedOut))
    }

    fn dirty(git: &Git) -> Result<Vec<String>> {
        let output = git.output(
            &[
                "--no-replace-objects",
                "-c",
                "core.fsmonitor=false",
                "status",
                "--porcelain=v1",
                "-z",
                "--no-renames",
                "-uall",
                "--ignore-submodules=none",
            ],
            &[
                ("GIT_OPTIONAL_LOCKS", "0".into()),
                ("GIT_NO_LAZY_FETCH", "1".into()),
            ],
            None,
        )?;
        if !output.status.success()
            || (!output.stdout.is_empty() && !output.stdout.ends_with(b"\0"))
        {
            return fail("Cannot inspect worktree status.");
        }
        let mut paths = BTreeSet::new();
        for entry in output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|entry| !entry.is_empty())
        {
            if entry.len() < 4 || entry[2] != b' ' {
                return fail("Invalid worktree status.");
            }
            paths.insert(
                std::str::from_utf8(&entry[3..])
                    .map_err(|_| GatewayError("Invalid worktree path.".into()))?
                    .to_owned(),
            );
        }
        Ok(paths.into_iter().collect())
    }

    fn safe(git: &Git, expect: &str, commit: &str) -> Result<()> {
        let dir = git.run(&["rev-parse", "--absolute-git-dir"])?;
        let dir = std::path::Path::new(dir.trim_end_matches(['\r', '\n']));
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
            "BISECT_START",
            "index.lock",
        ] {
            if dir.join(name).try_exists()? {
                return fail("An operation is in progress.");
            }
        }
        let sparse = git.output(&["config", "--bool", "core.sparseCheckout"], &[], None)?;
        if sparse.status.success() {
            if sparse.stdout != b"false\n" {
                return fail("Sparse checkout is unsupported.");
            }
        } else if sparse.status.code() != Some(1) {
            return fail("Cannot inspect sparse checkout configuration.");
        }
        let flags = git.run_env(
            &["ls-files", "-v", "-z"],
            &[("GIT_OPTIONAL_LOCKS", "0".into())],
            None,
        )?;
        if flags
            .split('\0')
            .filter(|line| !line.is_empty())
            .any(|line| !line.starts_with("H "))
        {
            return fail("Unsupported index flags.");
        }
        let read = |args: &[&str]| -> Result<String> {
            let output = git.output(args, &[("GIT_OPTIONAL_LOCKS", "0".into())], None)?;
            if !output.status.success()
                || (!output.stdout.is_empty() && !output.stdout.ends_with(b"\0"))
            {
                return fail("Cannot inspect worktree paths.");
            }
            String::from_utf8(output.stdout)
                .map_err(|_| GatewayError("Invalid worktree path.".into()))
        };
        let changed = read(&[
            "--no-replace-objects",
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            expect,
            commit,
            "--",
        ])?;
        let ignored = read(&[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
        ])?;
        if ignored
            .split('\0')
            .filter(|p| !p.is_empty())
            .any(|ignored| {
                changed.split('\0').filter(|p| !p.is_empty()).any(|path| {
                    ignored == path
                        || ignored.starts_with(&format!("{path}/"))
                        || path.starts_with(&format!("{ignored}/"))
                })
            })
        {
            return fail("Ignored files obstruct the update.");
        }
        Ok(())
    }

    pub(super) fn fresh_clean(placement: &Placement, expect: &str) -> Result<()> {
        fresh_clean_for(placement, expect, expect)
    }

    pub(super) fn fresh_clean_for(placement: &Placement, expect: &str, commit: &str) -> Result<()> {
        if let Placement::CheckedOut(path) = placement {
            let git = Git::new(path);
            if !dirty(&git)?.is_empty() {
                return fail("Target worktree is dirty.");
            }
            safe(&git, expect, commit)?;
        }
        Ok(())
    }

    pub(super) fn reconcile(git: &Git, intent: &Publication<'_>) -> Result<PublicationState> {
        let live = direct_commit(git, intent.branch)?;
        if live.as_deref() == Some(intent.commit) {
            return Ok(PublicationState::AtStaged);
        }
        if live.as_deref() != Some(intent.expect)
            || inspect(git, intent.branch, intent.expect).ok().as_ref() != Some(intent.placement)
        {
            return Ok(PublicationState::Unresolved);
        }
        if let Placement::CheckedOut(path) = intent.placement {
            let checkout = Git::new(path);
            let paths = match dirty(&checkout) {
                Ok(paths) => paths,
                Err(_) => return Ok(PublicationState::Unresolved),
            };
            if !paths.is_empty() {
                let remaining = paths.len().saturating_sub(20);
                return Ok(PublicationState::DirtyWorktree {
                    paths: paths.into_iter().take(20).collect(),
                    remaining,
                });
            }
            if safe(&checkout, intent.expect, intent.commit).is_err() {
                return Ok(PublicationState::Unresolved);
            }
        }
        Ok(PublicationState::RetrySameIntent)
    }

    pub(super) fn publish(git: &Git, intent: &Publication<'_>) -> Result<PublicationState> {
        let state = reconcile(git, intent)?;
        if state != PublicationState::RetrySameIntent {
            return Ok(state);
        }
        if !git.test(&[
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            intent.expect,
            intent.commit,
        ])? {
            return Ok(PublicationState::Unresolved);
        }
        match intent.placement {
            Placement::UncheckedOut => {
                if inspect(git, intent.branch, intent.expect)? != Placement::UncheckedOut {
                    return Ok(PublicationState::Unresolved);
                }
                let transaction = format!(
                    "option no-deref\nupdate {} {} {}\n",
                    intent.branch, intent.commit, intent.expect
                );
                git.run_env(
                    &[
                        "--no-replace-objects",
                        "update-ref",
                        "-m",
                        intent.action,
                        "--stdin",
                    ],
                    &[],
                    Some(transaction.as_bytes()),
                )?;
            }
            Placement::CheckedOut(path) => {
                let checkout = Git::new(path);
                write_guard(intent.hooks)?;
                let state = reconcile(git, intent)?;
                if state != PublicationState::RetrySameIntent {
                    return Ok(state);
                }
                checkout.run_env(
                    &[
                        "--no-replace-objects",
                        "-c",
                        "core.logAllRefUpdates=true",
                        "-c",
                        "maintenance.auto=false",
                        "--config-env=core.hooksPath=ZODCHI_LAND_HOOKS",
                        "merge",
                        "--ff-only",
                        "--no-edit",
                        "--no-squash",
                        "--no-autostash",
                        "--no-overwrite-ignore",
                        intent.commit,
                    ],
                    &[
                        ("GIT_REFLOG_ACTION", intent.action.into()),
                        ("GIT_NO_LAZY_FETCH", "1".into()),
                        ("ZODCHI_LAND_HOOKS", intent.hooks.as_os_str().into()),
                        ("ZODCHI_LAND_TARGET", intent.branch.into()),
                        ("ZODCHI_LAND_BASE", intent.expect.into()),
                        ("ZODCHI_LAND_COMMIT", intent.commit.into()),
                    ],
                    None,
                )?;
            }
        }
        if direct_commit(git, intent.branch)?.as_deref() == Some(intent.commit) {
            Ok(PublicationState::AtStaged)
        } else {
            Ok(PublicationState::Unresolved)
        }
    }

    fn write_guard(dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let hook = dir.join("reference-transaction");
        let script = br#"#!/bin/sh
test "$1" = prepared || exit 0
while read -r old new ref; do
    case "$ref" in
        ORIG_HEAD) test "$new" = "$ZODCHI_LAND_BASE" || exit 1 ;;
        AUTO_MERGE) case "$new" in *[!0]*) exit 1 ;; esac ;;
        HEAD|"$ZODCHI_LAND_TARGET")
            test "$new" = "$ZODCHI_LAND_COMMIT" || exit 1
            if test "$old" != "$ZODCHI_LAND_BASE"; then
                case "$old" in *[!0]*) exit 1 ;; esac
            fi
            test "$(git symbolic-ref --quiet --no-recurse HEAD)" = "$ZODCHI_LAND_TARGET" || exit 1
            test "$(git --no-replace-objects rev-parse --verify --end-of-options "$ref")" = "$ZODCHI_LAND_BASE" || exit 1 ;;
        *) exit 1 ;;
    esac
done
"#;
        if fs::read(&hook).ok().as_deref() != Some(script.as_slice()) {
            write_atomic(&hook, script)?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(hook, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}
