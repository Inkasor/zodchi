use super::VERIFY_STEP;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use zodchi_core::{
    config::Config,
    util::{fail, GatewayError, Result},
};
use zodchi_flow_engine::{
    checks::{self, CheckBatch, CheckOutcome, CommandEnvironment, ProjectPaths},
    git::Git,
    input_common,
    journal::Journal,
    verify::{self, Plan, ProjectSettings},
};

pub(super) fn prepare_pin(
    git: &Git,
    base: &str,
    head: &str,
    paths: &ProjectPaths,
    checks: &[String],
    verify: &[String],
    dry_run: bool,
) -> Result<Value> {
    let unresolved_target = dry_run.then(|| "--target".to_string());
    let commands = checks.iter().chain(verify).chain(&unresolved_target);
    let (project, template) =
        ProjectSettings::load_with_check_template(git, base, head, paths, commands)?;
    if !dry_run {
        checks::preflight()?;
        checks::preflight_tools(&project.tools)?;
    }
    let mut pin = project.to_json();
    pin["checks"] = json!(checks);
    pin["verify"] = json!(verify);
    pin["checkEnvTemplate"] = json!(template);
    Ok(pin)
}

pub(super) fn verify_candidate(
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
    let plan = Plan::from_branch_review_pin(&run["localVerification"])?;
    let paths = ProjectPaths::new(&cfg.home, &git)?;
    let logs = journal.file(&format!("logs/verify-{attempt}"));
    let batch = candidate_batch(&git, head, tree, &logs, &plan, attempt);
    let (outcome, used) = batch.run_admitted(
        &cfg.home,
        journal,
        &paths,
        &plan.project().cache,
        Some(&plan),
        (&[], &[]),
        &[],
        |staging| export_candidate(&git, head, staging),
    )?;
    let (checkout, evidence) = completed_checks(outcome)?;
    let places = verification_places(&checkout, &git.root, &cfg.home, &paths, used.as_ref());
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

fn candidate_batch<'a>(
    git: &'a Git,
    head: &'a str,
    tree: &'a str,
    logs: &'a Path,
    plan: &'a Plan,
    attempt: u32,
) -> CheckBatch<'a> {
    CheckBatch {
        step: VERIFY_STEP,
        round: 1,
        attempt,
        tree,
        head: Some(head),
        logs,
        limit: Duration::from_secs(3600),
        environment: CommandEnvironment {
            repo: Some(&git.root),
            extra: Some(&plan.project().env),
        },
        checks: ("args.checks", &plan.checks),
        verify: ("args.verify", &plan.verify),
    }
}

fn export_candidate(git: &Git, head: &str, staging: &Path) -> Result<()> {
    let snapshot = git.init_snapshot(staging)?;
    snapshot.run(&[
        "reset",
        "--hard",
        "--quiet",
        "--no-recurse-submodules",
        head,
    ])?;
    Ok(())
}

fn completed_checks(outcome: CheckOutcome) -> Result<(PathBuf, Vec<Value>)> {
    match outcome {
        CheckOutcome::Finished { checkout, evidence } => Ok((checkout, evidence)),
        CheckOutcome::Unknown(why) => fail(format!(
            "{why}. Inspect the attempt before explicitly rerunning verify."
        )),
    }
}

fn verification_places(
    checkout: &Path,
    repo: &Path,
    home: &Path,
    paths: &ProjectPaths,
    used: Option<&[PathBuf; 2]>,
) -> Vec<(String, &'static str)> {
    let mut places = vec![
        (
            checkout.to_string_lossy().into_owned(),
            "<verification-checkout>",
        ),
        (repo.to_string_lossy().into_owned(), "<repo>"),
        (home.to_string_lossy().into_owned(), "<zodchi-home>"),
    ];
    verify::extend_check_places(&mut places, paths, used);
    places
}

#[cfg(test)]
#[path = "local_verification/admitted_tests.rs"]
mod admitted_tests;
