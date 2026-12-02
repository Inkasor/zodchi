use super::VERIFY_STEP;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use zodchi_core::{
    config::Config,
    util::{fail, GatewayError, Result},
};
use zodchi_flow_engine::{
    args, checks, git::Git, input_common, journal::Journal, verify::ProjectSettings,
};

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
    let plan = &run["localVerification"];
    let fast = args::commands(plan.get("checks"), "checks").map_err(GatewayError)?;
    let verify = args::commands(plan.get("verify"), "verify").map_err(GatewayError)?;
    let project = ProjectSettings::from_json(plan)?;
    let paths = checks::ProjectPaths::new(&cfg.home, &git)?;
    let mut slot = checks::CheckSlot::acquire_for(&cfg.home, journal, step, attempt, &paths)?;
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

#[cfg(test)]
#[path = "local_verification/admitted_tests.rs"]
mod admitted_tests;
