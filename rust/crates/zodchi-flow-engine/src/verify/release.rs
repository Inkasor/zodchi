//! The release gate runs a committed policy against an exact commit. A caller
//! can select the commit to check and can name a run when consuming its evidence.
use super::levels::{oid, GithubPolicy, Policy, ReleasePolicy};
use super::{finish, new_run, repository, Plan, ProjectSettings, NAME, STEP, VERSION};
use crate::checks::{self, CheckBatch, CheckOutcome, CommandEnvironment, ProjectPaths};
use crate::git::Git;
use crate::journal::{self, Journal};
use crate::{input_common, Exit};
use serde_json::{json, Value};
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;
use zodchi_core::{
    config::Config,
    util::{fail, GatewayError, Result},
};

#[path = "release_ci.rs"]
mod ci;

const TRUSTED_REF: &str = "refs/remotes/origin/HEAD";
const SOURCE: &str = "project.levels.release";
const CI_OBSERVED: &str = "release CI observed";

/// A release commit and the policy admitted from the repository's trusted ref.
/// Keep this target pinned while a release sequence consumes its evidence.
pub struct Target {
    git: Git,
    commit: String,
    tree: String,
    policy_commit: String,
    policy_blob: String,
    policy: ReleasePolicy,
    config: Value,
}

/// Passing release evidence. Obtain it through `Target::require_receipt`.
#[derive(Debug)]
pub struct Receipt {
    pub run_id: String,
    pub commit: String,
    pub tree: String,
    pub policy_commit: String,
    pub policy_blob: String,
    pub outcomes: Vec<CommandOutcome>,
    // Only this module can construct a receipt. JSON is the report projection.
    plan: Value,
    ci_evidence: Option<Value>,
}

#[derive(Debug)]
pub struct CommandOutcome {
    pub command: String,
    pub exit_code: i32,
    pub ms: u64,
    pub log: String,
    pub note: String,
}

impl CommandOutcome {
    fn from_event(row: &Value) -> Option<Self> {
        Some(Self {
            command: row["command"].as_str()?.to_owned(),
            exit_code: row["exitCode"].as_i64()?.try_into().ok()?,
            ms: row["ms"].as_u64()?,
            log: row["log"].as_str()?.to_owned(),
            note: row["note"].as_str()?.to_owned(),
        })
    }

    fn to_json(&self) -> Value {
        json!({ "command": self.command, "source": SOURCE, "exitCode": self.exit_code,
            "log": self.log, "ms": self.ms, "note": self.note })
    }
}

impl Receipt {
    pub fn to_json(&self) -> Value {
        let mut report = json!({ "version": self.plan["version"], "runId": self.run_id, "commit": self.commit, "tree": self.tree,
            "releasePlan": self.plan, "outcomes": self.outcomes.iter().map(CommandOutcome::to_json).collect::<Vec<_>>() });
        if let Some(evidence) = &self.ci_evidence {
            report["ciEvidence"] = evidence.clone();
        }
        report
    }
}

fn resolve(git: &Git, reference: &str, kind: &str) -> Result<String> {
    let id = git.run(&[
        "--no-replace-objects",
        "rev-parse",
        "--verify",
        "--quiet",
        "--end-of-options",
        &format!("{reference}^{{{kind}}}"),
    ])?;
    let id = id.trim();
    if !oid(id) {
        return fail(format!("Cannot resolve {reference:?} to a Git {kind} ID."));
    }
    Ok(id.to_owned())
}

impl Target {
    pub fn resolve(reference: &str, repo: Option<&Path>) -> Result<Self> {
        let git = repository(repo)?;
        let trust = resolve(&git, TRUSTED_REF, "commit").map_err(|_| {
            GatewayError(format!(
                "Release verification requires the locally available trusted commit {TRUSTED_REF}."
            ))
        })?;
        let commit = resolve(&git, reference, "commit")?;
        Self::pinned(git, commit, trust)
    }

    fn pinned(git: Git, commit: String, policy_commit: String) -> Result<Self> {
        if !oid(&commit)
            || !oid(&policy_commit)
            || resolve(&git, &commit, "commit")? != commit
            || resolve(&git, &policy_commit, "commit")? != policy_commit
        {
            return fail("Release verification requires pinned commit IDs.");
        }
        let tree = resolve(&git, &commit, "tree")?;
        let (policy_blob, policy, config) = Policy::for_release(&git, &policy_commit)?;
        Ok(Self {
            git,
            commit,
            tree,
            policy_commit,
            policy_blob,
            policy,
            config,
        })
    }

    fn plan(&self) -> Value {
        let mut plan = self.policy.to_json();
        plan["version"] = json!(if matches!(&self.policy, ReleasePolicy::Ci(Some(_))) {
            2
        } else {
            1
        });
        plan["policyCommit"] = json!(self.policy_commit);
        plan["policyBlob"] = json!(self.policy_blob);
        plan
    }

    fn matches(&self, run: &Value, id: &str) -> bool {
        run["workflow"] == NAME
            && run["version"] == VERSION
            && run["runId"] == id
            && run["commit"] == self.commit
            && run["tree"] == self.tree
            && run["releasePlan"] == self.plan()
    }

    /// Require an engine-owned, completed receipt for this pinned target.
    /// The run ID locates evidence in Flow's journal store, where it is checked
    /// against the committed policy and the durable verification records.
    pub fn require_receipt(&self, home: &Path, id: &str) -> Result<Receipt> {
        let (journal, run) = Journal::open(home, id)?;
        if !self.matches(&run, id)
            || fs::canonicalize(pinned_string(&run, "repo")?)? != fs::canonicalize(&self.git.root)?
        {
            return fail(format!(
                "Run {id} does not match the release checkout, commit, tree and policy."
            ));
        }
        let events = journal.snapshot()?;
        let result = journal.read_value("result.json").unwrap_or(Value::Null);
        if !journal::finished_event(&events, Some(&result))
            .is_some_and(|e| e["step"] == STEP && e["verdict"] == "passed")
        {
            return fail(format!(
                "Run {id} has no completed passing release receipt."
            ));
        }
        self.validate_result(id, &events, &result)
    }

    fn validate_result(&self, id: &str, events: &[Value], result: &Value) -> Result<Receipt> {
        let missing = || GatewayError(format!("Run {id} has no valid passing release receipt."));
        let receipt = self.receipt(id, events).ok_or_else(missing)?;
        let report = receipt.to_json();
        if result["releaseReceipt"] != report
            || result["verdict"] != "passed"
            || result["runId"] != id
            || result["commit"] != self.commit
            || result["tree"] != self.tree
            || result["releasePlan"] != self.plan()
            || result["commands"] != report["outcomes"]
            || result.get("ciEvidence") != report.get("ciEvidence")
        {
            return Err(missing());
        }
        Ok(receipt)
    }

    fn receipt(&self, id: &str, events: &[Value]) -> Option<Receipt> {
        let (outcomes, ci_evidence) = match &self.policy {
            ReleasePolicy::Local { commands } => (self.command_outcomes(commands, events)?, None),
            ReleasePolicy::Ci(Some(policy)) => {
                let event = events
                    .iter()
                    .rfind(|e| e["step"] == STEP && e["kind"] == CI_OBSERVED)?;
                let evidence = &event["evidence"];
                if event["commit"] != self.commit
                    || event["tree"] != self.tree
                    || event["releasePlan"] != self.plan()
                    || event["reason"] != Value::Null
                    || event["latestRun"] != evidence["run"]
                {
                    return None;
                }
                ci::validate(policy, &self.commit, &self.tree, evidence).ok()?;
                (Vec::new(), Some(evidence.clone()))
            }
            ReleasePolicy::Ci(None) => return None,
        };
        Some(Receipt {
            run_id: id.into(),
            commit: self.commit.clone(),
            tree: self.tree.clone(),
            policy_commit: self.policy_commit.clone(),
            policy_blob: self.policy_blob.clone(),
            outcomes,
            plan: self.plan(),
            ci_evidence,
        })
    }

    fn command_outcomes(
        &self,
        commands: &[String],
        events: &[Value],
    ) -> Option<Vec<CommandOutcome>> {
        let last_rerun = events
            .iter()
            .rposition(|e| e["kind"] == "rerun" && e["step"] == STEP);
        let current = &events[last_rerun.map_or(0, |i| i + 1)..];
        let intent = current
            .iter()
            .find(|e| e["kind"] == "intent" && e["step"] == STEP)?;
        if intent["head"] != self.commit || intent["tree"] != self.tree {
            return None;
        }
        let mut checks = current.iter().filter(|e| {
            e["step"] == STEP
                && e["attempt"] == intent["attempt"]
                && matches!(e["kind"].as_str(), Some("check started" | "check ended"))
        });
        let mut outcomes = Vec::new();
        for (index, command) in commands.iter().enumerate() {
            let (start, end) = (checks.next()?, checks.next()?);
            let row = &end["result"];
            let outcome = CommandOutcome::from_event(row)?;
            if start["kind"] != "check started"
                || end["kind"] != "check ended"
                || start["pid"].as_u64().is_none()
                || start["pid"] != end["pid"]
                || [start, end]
                    .iter()
                    .any(|e| e["tree"] != self.tree || e["commandIndex"] != index + 1)
                || &outcome.command != command
                || outcome.exit_code != 0
                || outcome.to_json() != *row
            {
                return None;
            }
            outcomes.push(outcome);
        }
        if checks.next().is_some() {
            return None;
        }
        Some(outcomes)
    }
}

pub fn prepare(reference: &str, repo: Option<&Path>) -> Result<(String, Journal)> {
    let target = Target::resolve(reference, repo)?;
    let cfg = Config::new(Some(&target.git.root))?;
    let home = std::path::absolute(&cfg.home)?;
    let flows = journal::flows_dir(&home);
    fs::create_dir_all(&flows)?;
    // Serialize discovery and creation. The normal run lock covers execution.
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(flows.join(".release-verify.lock"))?;
    lock.lock()?;
    let repo = fs::canonicalize(&target.git.root)?;
    for entry in fs::read_dir(&flows)? {
        let entry = entry?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        let Ok((journal, run)) = Journal::open(&home, &id) else {
            continue;
        };
        if !target.matches(&run, &id)
            || run["repo"]
                .as_str()
                .and_then(|p| fs::canonicalize(p).ok())
                .as_ref()
                != Some(&repo)
        {
            continue;
        }
        // A new explicit invocation can try again after a known red result
        // or an operator closure. Interrupted attempts keep their run ID.
        if let Some(result) = journal.read_value("result.json") {
            if matches!(result["verdict"].as_str(), Some("failed" | "closed"))
                && journal::finished_event(&journal.snapshot()?, Some(&result))
                    .is_some_and(|event| event["verdict"] == result["verdict"])
            {
                continue;
            }
        }
        return Ok((id, journal));
    }
    new_run(
        &home,
        &target.git,
        &target.commit,
        &target.tree,
        json!({
            "releasePlan": target.plan(), "inputs": { "args": {} },
        }),
    )
}

fn pinned_string<'a>(object: &'a Value, field: &str) -> Result<&'a str> {
    object[field]
        .as_str()
        .ok_or_else(|| GatewayError(format!("The release run has no pinned {field}.")))
}

pub(super) fn resume(
    cfg: &Config,
    home: &Path,
    journal: &mut Journal,
    run: &Value,
    id: &str,
    given: Option<&Value>,
    retry: Option<&str>,
) -> Result<Exit> {
    if given.is_some() {
        return fail("Release verification accepts no --args overrides.");
    }
    let git = Git::new(Path::new(pinned_string(run, "repo")?));
    let target = Target::pinned(
        git,
        pinned_string(run, "commit")?.to_owned(),
        pinned_string(&run["releasePlan"], "policyCommit")?.to_owned(),
    )?;
    if !target.matches(run, id) {
        return fail(format!("Run {id} has an inconsistent pinned release plan."));
    }
    if let Some(result) = journal.read_value("result.json") {
        if retry.is_some() {
            return fail(format!(
                "Run {id} has finished. Start a new release verification to retry a failed result."
            ));
        }
        if result["verdict"] == "passed" {
            target.validate_result(id, journal.events(), &result)?;
        }
        return finish(journal, result, true);
    }

    let mut result = json!({ "runId": id, "workflow": NAME, "version": VERSION,
        "journal": journal.dir, "commit": target.commit, "tree": target.tree,
        "releasePlan": target.plan(), "commands": [] });
    let commands = match &target.policy {
        ReleasePolicy::Local { commands } => commands,
        ReleasePolicy::Ci(Some(policy)) => {
            if retry.is_some() {
                return fail("Resume a CI release run without --rerun. Flow reads the current provider attempt.");
            }
            return resume_github(
                &target,
                policy,
                journal,
                id,
                result,
                &mut ci::Github(&target.git.root),
            );
        }
        ReleasePolicy::Ci(None) => {
            if retry.is_some() {
                return fail("This release run has no pinned CI provider. Commit the GitHub policy and start a new release verification.");
            }
            return stop(journal, result, "waiting-ci", "This release run has no pinned CI provider. Commit levels.release.github to the trusted branch, update origin/HEAD and start a new release verification.");
        }
    };
    if let Some(step) = retry {
        if step != STEP
            || !journal
                .last_event()
                .is_some_and(|e| e["kind"] == "stop" && e["step"] == step)
        {
            return fail("--rerun verify requires a stopped release verification.");
        }
        journal.append(json!({ "kind": "rerun", "step": STEP }))?;
    }

    let attempt = journal.attempt(STEP);
    let paths = ProjectPaths::new(home, &target.git)?;
    let plan = local_check_plan(
        &target.git,
        &target.commit,
        &paths,
        &target.config,
        commands,
    )?;
    let checked = run_local_checks(
        journal,
        home,
        &target.git,
        &target.commit,
        &target.tree,
        &paths,
        &plan,
        attempt,
    );
    let mut places = input_common::places(cfg, &[json!({ "root": target.git.root })]);
    let scrubber = input_common::Scrubber::new(cfg)?;
    let evidence = || {
        journal
            .all("check ended", STEP, attempt)
            .into_iter()
            .filter_map(|e| e.get("result").cloned())
            .collect::<Vec<_>>()
    };
    match checked {
        Ok((CheckOutcome::Finished { evidence, .. }, _))
            if evidence.len() == commands.len()
                && evidence.iter().all(|row| row["exitCode"].is_i64()) =>
        {
            result["commands"] = json!(evidence);
            if checks::passed(&evidence) {
                let receipt = target.receipt(id, journal.events()).ok_or_else(|| {
                    GatewayError("Release command records are incomplete or inconsistent.".into())
                })?;
                result["verdict"] = json!("passed");
                result["releaseReceipt"] = receipt.to_json();
            } else {
                result["verdict"] = json!("failed");
            }
            finish(journal, result, false)
        }
        outcome => {
            result["commands"] = json!(evidence());
            super::extend_check_places(
                &mut places,
                &paths,
                outcome.as_ref().ok().and_then(|(_, used)| used.as_ref()),
            );
            let why = match outcome {
                Ok((CheckOutcome::Unknown(why), _)) | Err(GatewayError(why)) => why,
                Ok((CheckOutcome::Finished { .. }, _)) => "A release command has no known exit code. Inspect the journal and command logs before explicitly retrying.".into(),
            };
            stop(journal, result, "stopped", &scrubber.text(&why, &places))
        }
    }
}

pub(crate) fn local_check_plan(
    git: &Git,
    commit: &str,
    paths: &ProjectPaths,
    config: &Value,
    commands: &[String],
) -> Result<Plan> {
    let mut plan = Plan::from_commands(Vec::new(), commands.to_vec(), Vec::new());
    plan.project = ProjectSettings::from_json(config)?;
    plan.check_env_template = Some(plan.project.env.clone());
    super::policy::expand_check_environment(&mut plan.project.env, &paths.cache)?;
    plan.project.select_tools(
        config,
        std::env::consts::OS,
        commands.iter().map(String::as_str),
        |env| super::rust_host(git, commit, paths, env),
    );
    Ok(plan)
}

pub(crate) fn local_check_batch<'a>(
    git: &'a Git,
    commit: &'a str,
    tree: &'a str,
    logs: &'a Path,
    plan: &'a Plan,
    attempt: u32,
) -> CheckBatch<'a> {
    CheckBatch {
        step: STEP,
        round: 1,
        attempt,
        tree,
        head: Some(commit),
        logs,
        limit: Duration::from_secs(3600),
        environment: CommandEnvironment {
            repo: Some(&git.root),
            extra: Some(&plan.project.env),
        },
        checks: (SOURCE, &plan.checks),
        verify: ("verify", &[]),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_local_checks(
    journal: &mut Journal,
    home: &Path,
    git: &Git,
    commit: &str,
    tree: &str,
    paths: &ProjectPaths,
    plan: &Plan,
    attempt: u32,
) -> Result<(CheckOutcome, Option<[PathBuf; 2]>)> {
    checks::preflight()?;
    checks::preflight_tools(&plan.project.tools)?;
    let logs = journal.file(&format!("logs/release-{attempt}"));
    let batch = local_check_batch(git, commit, tree, &logs, plan, attempt);
    batch.run_admitted(
        home,
        journal,
        paths,
        &plan.project.cache,
        Some(plan),
        (&[], &[]),
        &[],
        |staging| {
            let snapshot = git.init_snapshot(staging)?;
            snapshot.run(&[
                "--no-replace-objects",
                "-c",
                "core.hooksPath=/dev/null",
                "checkout",
                "--detach",
                "--quiet",
                "--no-recurse-submodules",
                commit,
            ])?;
            if resolve(&snapshot, "HEAD", "commit")? != commit {
                return fail("The release verification checkout does not match the pinned commit.");
            }
            Ok(())
        },
    )
}

fn resume_github(
    target: &Target,
    policy: &GithubPolicy,
    journal: &mut Journal,
    id: &str,
    mut result: Value,
    api: &mut impl ci::Api,
) -> Result<Exit> {
    let plan = target.plan();
    let previous = journal.events().iter().rfind(|event| {
        event["kind"] == CI_OBSERVED
            && event["step"] == STEP
            && event["releasePlan"] == plan
            && event["commit"] == target.commit
            && event["tree"] == target.tree
    });
    let latest = previous
        .and_then(|event| event.get("latestRun"))
        .filter(|run| ci::order(run).is_some());
    let observation = ci::observe(api, policy, &target.commit, &target.tree, latest);
    let inspected = &observation.evidence["run"];
    let latest = match latest {
        Some(run) if ci::regressed(inspected, run) => run,
        _ => inspected,
    };
    if !previous.is_some_and(|event| {
        event["evidence"] == observation.evidence
            && event["reason"] == json!(observation.reason)
            && event["latestRun"] == *latest
    }) {
        journal.append(
            json!({ "kind": CI_OBSERVED, "step": STEP, "releasePlan": plan,
            "commit": target.commit, "tree": target.tree, "latestRun": latest,
            "evidence": observation.evidence, "reason": observation.reason }),
        )?;
    }
    result["ciEvidence"] = observation.evidence;
    if let Some(reason) = observation.reason {
        return stop(
            journal,
            result,
            "waiting-ci",
            &format!("{reason} Resume with zodchi flow verify --resume {id}."),
        );
    }
    let receipt = target.receipt(id, journal.events()).ok_or_else(|| {
        GatewayError("GitHub release evidence records are incomplete or inconsistent.".into())
    })?;
    result["verdict"] = json!("passed");
    result["releaseReceipt"] = receipt.to_json();
    finish(journal, result, false)
}

fn stop(journal: &mut Journal, mut result: Value, verdict: &str, reason: &str) -> Result<Exit> {
    result["verdict"] = json!(verdict);
    result["stoppedAt"] = json!(STEP);
    result["infra"] = json!(reason);
    if !journal
        .last_event()
        .is_some_and(|e| e["kind"] == "stop" && e["step"] == STEP && e["what"] == reason)
    {
        journal
            .append(json!({ "kind": "stop", "step": STEP, "stoppedAt": STEP, "what": reason }))?;
    }
    Ok(Exit { result, code: 2 })
}
