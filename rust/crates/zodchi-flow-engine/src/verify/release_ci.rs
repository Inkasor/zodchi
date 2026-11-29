//! Read-only GitHub Actions evidence for a pinned release target.
use super::super::levels::GithubPolicy;
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, time::Duration};
use zodchi_core::process;

type Answer<T> = Result<T, String>;

pub(super) trait Api {
    fn get(&mut self, path: &str, query: &[(&str, &str)], paginate: bool) -> Answer<Value>;
}

pub(super) struct Github<'a>(pub &'a Path);

impl Api for Github<'_> {
    fn get(&mut self, path: &str, query: &[(&str, &str)], paginate: bool) -> Answer<Value> {
        let mut command = process::command_without_window("gh");
        command
            .args([
                "api",
                "--hostname",
                "github.com",
                "--method",
                "GET",
                "--header",
                "Accept: application/vnd.github+json",
                "--header",
                "X-GitHub-Api-Version: 2022-11-28",
                path,
            ])
            .env("GH_PROMPT_DISABLED", "1")
            .env_remove("GH_DEBUG");
        if paginate {
            command.args(["--paginate", "--slurp"]);
        }
        for (key, value) in query {
            command.args(["-f", &format!("{key}={value}")]);
        }
        let output = process::run(command, &[], self.0, Duration::from_secs(45)).map_err(|_| {
            "Cannot start the GitHub CLI (gh). Check that it is on PATH.".to_owned()
        })?;
        if output.timed_out {
            return Err("The read-only GitHub request timed out.".into());
        }
        if output.code != Some(0) {
            return Err(format!(
                "GitHub CLI returned {:?}. Check GitHub access, API rate limits and support for gh api --slurp.",
                output.code
            ));
        }
        // Provider output can contain private repository information. Keep only
        // selected evidence fields and never include raw stderr in the journal.
        serde_json::from_slice(&output.stdout)
            .map_err(|_| "GitHub CLI returned an unreadable API response.".into())
    }
}

pub(super) struct Observation {
    pub evidence: Value,
    pub reason: Option<String>,
}

fn pick(value: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .map(|&field| (field.to_owned(), value[field].clone()))
            .collect(),
    )
}

fn positive(value: &Value) -> Option<u64> {
    value.as_u64().filter(|id| *id > 0)
}

/// A later workflow run supersedes earlier runs. An Actions rerun increments the
/// attempt within that run and supersedes all evidence from earlier attempts.
pub(super) fn order(run: &Value) -> Option<(u64, u64)> {
    Some((
        positive(&run["run_number"])?,
        positive(&run["run_attempt"])?,
    ))
}

fn repository_matches(repo: &Value, policy: &GithubPolicy) -> bool {
    repo["id"] == policy.repository_id
        && repo["full_name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(&policy.repository))
}

fn run_matches(run: &Value, policy: &GithubPolicy, sha: &str) -> bool {
    positive(&run["id"]).is_some()
        && order(run).is_some()
        && repository_matches(&run["repository"], policy)
        && repository_matches(&run["head_repository"], policy)
        && run["workflow_id"] == policy.workflow_id
        && run["path"].as_str().is_some_and(|path| {
            path == policy.workflow_path
                || path
                    .strip_prefix(&policy.workflow_path)
                    .and_then(|suffix| suffix.strip_prefix('@'))
                    .is_some_and(|reference| {
                        reference == policy.branch
                            || reference.strip_prefix("refs/heads/") == Some(policy.branch.as_str())
                    })
        })
        && run["event"] == "push"
        && run["head_branch"] == policy.branch
        && run["head_sha"] == sha
}

fn pages<'a>(response: &'a Value, field: &str) -> Answer<Vec<&'a Value>> {
    let pages = response
        .as_array()
        .filter(|pages| !pages.is_empty())
        .ok_or_else(|| "GitHub returned no list pages.".to_owned())?;
    let total = pages[0]["total_count"].as_u64();
    let mut entries = Vec::new();
    let mut ids = BTreeSet::new();
    for page in pages {
        let rows = page[field]
            .as_array()
            .filter(|_| page["total_count"].as_u64() == total)
            .ok_or_else(|| format!("GitHub returned an inconsistent {field} listing."))?;
        for row in rows {
            if !positive(&row["id"]).is_some_and(|id| ids.insert(id)) {
                return Err(format!(
                    "GitHub returned a missing or duplicate ID in {field}."
                ));
            }
            entries.push(row);
        }
    }
    if total != Some(entries.len() as u64) {
        return Err(format!("GitHub returned an incomplete {field} listing."));
    }
    Ok(entries)
}

fn latest(api: &mut impl Api, policy: &GithubPolicy, sha: &str) -> Answer<Value> {
    let path = format!(
        "repos/{}/actions/workflows/{}/runs",
        policy.repository, policy.workflow_id
    );
    let response = api.get(
        &path,
        &[
            ("head_sha", sha),
            ("branch", &policy.branch),
            ("event", "push"),
            ("per_page", "100"),
        ],
        true,
    )?;
    let mut newest = None::<&Value>;
    let mut numbers = BTreeSet::new();
    for run in pages(&response, "workflow_runs")? {
        let number = run["run_number"].as_u64();
        if !run_matches(run, policy, sha) || !numbers.insert(number) {
            return Err("GitHub returned a run outside the pinned repository, workflow, push branch or commit, or a duplicate run number.".into());
        }
        if newest.is_none_or(|current| number > current["run_number"].as_u64()) {
            newest = Some(run);
        }
    }
    let run = newest.ok_or_else(|| {
        format!(
            "No run of {} for this exact commit on push to {}.",
            policy.workflow_path, policy.branch
        )
    })?;
    let mut summary = pick(
        run,
        &[
            "id",
            "run_number",
            "run_attempt",
            "workflow_id",
            "path",
            "event",
            "head_branch",
            "head_sha",
            "status",
            "conclusion",
        ],
    );
    for field in ["repository", "head_repository"] {
        summary[field] = pick(&run[field], &["id", "full_name"]);
    }
    Ok(summary)
}

fn check_run_id(job: &Value, policy: &GithubPolicy) -> Option<u64> {
    let (repository, id) = job["check_run_url"]
        .as_str()?
        .strip_prefix("https://api.github.com/repos/")?
        .split_once("/check-runs/")?;
    if !repository.eq_ignore_ascii_case(&policy.repository) {
        return None;
    }
    id.parse::<u64>().ok().filter(|id| *id > 0)
}

fn jobs(api: &mut impl Api, policy: &GithubPolicy, run: &Value) -> Answer<Value> {
    let path = format!(
        "repos/{}/actions/runs/{}/attempts/{}/jobs",
        policy.repository, run["id"], run["run_attempt"]
    );
    let response = api.get(&path, &[("per_page", "100")], true)?;
    let mut jobs = Vec::new();
    for job in pages(&response, "jobs")? {
        let Some(check) = policy.checks.iter().find(|check| job["name"] == check.name) else {
            continue;
        };
        let mut summary = pick(
            job,
            &[
                "id",
                "run_id",
                "run_attempt",
                "head_sha",
                "name",
                "status",
                "conclusion",
                "labels",
            ],
        );
        summary["checkRunId"] = json!(check_run_id(job, policy));
        summary["steps"] = json!(
            job["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|step| check.steps.iter().any(|name| step["name"] == *name))
                .map(|step| pick(step, &["name", "number", "status", "conclusion"]))
                .collect::<Vec<_>>()
        );
        jobs.push(summary);
    }
    // Pages may return jobs in different orders while preserving their identity.
    jobs.sort_by_key(|job| job["id"].as_u64());
    Ok(json!(jobs))
}

fn successful(row: &Value) -> bool {
    row["status"] == "completed" && row["conclusion"] == "success"
}

/// Used both for the fresh observation and when reconstructing an existing receipt.
pub(super) fn validate(
    policy: &GithubPolicy,
    sha: &str,
    tree: &str,
    evidence: &Value,
) -> Answer<()> {
    let run = &evidence["run"];
    if !run_matches(run, policy, sha) || !successful(run) {
        return Err(
            "The exact GitHub workflow attempt has no completed successful conclusion.".into(),
        );
    }
    if evidence["commit"]["sha"] != sha || evidence["commit"]["tree"]["sha"] != tree {
        return Err("GitHub did not confirm the exact release commit and tree.".into());
    }
    let jobs = evidence["jobs"]
        .as_array()
        .ok_or("GitHub returned no jobs for the inspected attempt.")?;
    let mut job_ids = BTreeSet::new();
    let mut check_ids = BTreeSet::new();
    for check in &policy.checks {
        let mut matching = jobs.iter().filter(|job| job["name"] == check.name);
        let job = matching
            .next()
            .ok_or_else(|| format!("Required GitHub job {:?} is missing.", check.name))?;
        if matching.next().is_some()
            || !positive(&job["id"]).is_some_and(|id| job_ids.insert(id))
            || !positive(&job["checkRunId"]).is_some_and(|id| check_ids.insert(id))
            || job["run_id"] != run["id"]
            || job["run_attempt"] != run["run_attempt"]
            || job["head_sha"] != sha
            || !successful(job)
            || !job["labels"].as_array().is_some_and(|labels| {
                labels.iter().any(|label| {
                    label
                        .as_str()
                        .is_some_and(|label| label.eq_ignore_ascii_case(&check.runner_label))
                })
            })
        {
            return Err(format!(
                "Required GitHub job {:?} has no unique successful {} result in this attempt.",
                check.name, check.os
            ));
        }
        let mut step_numbers = BTreeSet::new();
        for name in &check.steps {
            let mut matching = job["steps"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|step| step["name"] == *name);
            if !matching.next().is_some_and(|step| {
                successful(step)
                    && positive(&step["number"]).is_some_and(|number| step_numbers.insert(number))
            }) || matching.next().is_some()
            {
                return Err(format!(
                    "Required step {name:?} in GitHub job {:?} did not complete successfully.",
                    check.name
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn regressed(run: &Value, previous: &Value) -> bool {
    order(run) < order(previous)
        || (run["run_number"] == previous["run_number"] && run["id"] != previous["id"])
}

fn inspect(
    api: &mut impl Api,
    policy: &GithubPolicy,
    sha: &str,
    tree: &str,
    previous: Option<&Value>,
    evidence: &mut Value,
) -> Answer<()> {
    let run = latest(api, policy, sha)?;
    evidence["run"] = run.clone();
    if previous.is_some_and(|previous| regressed(&run, previous)) {
        return Err("GitHub returned an older or inconsistent run or attempt. Wait for GitHub to refresh its listing.".into());
    }
    if run["status"] != "completed" {
        return Err("The newest GitHub workflow attempt has yet to complete.".into());
    }
    evidence["jobs"] = jobs(api, policy, &run)?;
    if !successful(&run) {
        return Err("The newest GitHub attempt completed without success. Inspect the run and rerun all jobs after fixing the failure.".into());
    }
    let path = format!("repos/{}/git/commits/{sha}", policy.repository);
    let commit = api.get(&path, &[], false)?;
    evidence["commit"] = json!({ "sha": commit["sha"], "tree": pick(&commit["tree"], &["sha"]) });
    let current = latest(api, policy, sha)?;
    if current != run {
        if !regressed(&current, &run) {
            evidence["run"] = current;
            evidence
                .as_object_mut()
                .expect("CI evidence object")
                .remove("jobs");
        }
        return Err("The GitHub run changed while evidence was being read. Resume to inspect the current attempt.".into());
    }
    validate(policy, sha, tree, evidence)
}

pub(super) fn observe(
    api: &mut impl Api,
    policy: &GithubPolicy,
    sha: &str,
    tree: &str,
    previous: Option<&Value>,
) -> Observation {
    let mut evidence = json!({});
    let reason = inspect(api, policy, sha, tree, previous, &mut evidence).err();
    Observation { evidence, reason }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify::levels::{CiCheck, ReleasePolicy};
    use crate::verify::release::{CI_OBSERVED, Target, resume_github};
    use crate::{
        git::Git,
        journal::{self, Journal},
    };
    use std::{fs, path::PathBuf};

    const SHA: &str = "1111111111111111111111111111111111111111";
    const TREE: &str = "2222222222222222222222222222222222222222";
    const OTHER: &str = "3333333333333333333333333333333333333333";
    const REPO: &str = "example/project";

    fn policy() -> GithubPolicy {
        GithubPolicy {
            repository: REPO.into(),
            repository_id: 5,
            workflow_id: 7,
            workflow_path: ".github/workflows/release.yml".into(),
            branch: "main".into(),
            checks: [
                ("windows", "windows-latest"),
                ("linux", "ubuntu-latest"),
                ("macos", "macos-latest"),
            ]
            .into_iter()
            .map(|(os, label)| CiCheck {
                name: format!("test {os}"),
                os: os.into(),
                runner_label: label.into(),
                steps: vec!["Full tests".into()],
            })
            .collect(),
        }
    }

    struct Fake {
        runs: Vec<Value>,
        jobs: Vec<Value>,
        commit: Value,
        next_run: Option<Value>,
        listed: bool,
    }

    impl Fake {
        fn ready(attempt: u64) -> Self {
            let policy = policy();
            let run = json!({
                "id": 12, "workflow_id": 7, "path": ".github/workflows/release.yml@refs/heads/main",
                "run_number": 4, "run_attempt": attempt, "event": "push", "head_branch": "main",
                "repository": { "id": 5, "full_name": REPO },
                "head_repository": { "id": 5, "full_name": REPO },
                "head_sha": SHA, "status": "completed", "conclusion": "success",
            });
            let jobs = policy.checks.iter().enumerate().map(|(index, check)| json!({
                "id": 51 + index, "run_id": 12, "run_attempt": attempt, "head_sha": SHA,
                "check_run_url": format!("https://api.github.com/repos/{REPO}/check-runs/{}", 80 + index),
                "name": check.name, "status": "completed", "conclusion": "success", "labels": [check.runner_label],
                "steps": [{ "name": "Full tests", "number": 2, "status": "completed", "conclusion": "success" }],
            })).collect();
            Self {
                runs: vec![run],
                jobs,
                commit: json!({ "sha": SHA, "tree": { "sha": TREE } }),
                next_run: None,
                listed: false,
            }
        }

        fn observe(&mut self, previous: Option<&Value>) -> Observation {
            observe(self, &policy(), SHA, TREE, previous)
        }
    }

    impl Api for Fake {
        fn get(&mut self, path: &str, query: &[(&str, &str)], paginate: bool) -> Answer<Value> {
            if path == format!("repos/{REPO}/actions/workflows/7/runs") {
                assert!(paginate);
                assert_eq!(
                    query,
                    &[
                        ("head_sha", SHA),
                        ("branch", "main"),
                        ("event", "push"),
                        ("per_page", "100")
                    ]
                );
                if self.listed {
                    if let Some(run) = &self.next_run {
                        return Ok(json!([{ "total_count": 1, "workflow_runs": [run] }]));
                    }
                }
                self.listed = true;
                return Ok(json!([{ "total_count": self.runs.len(), "workflow_runs": self.runs }]));
            }
            if path
                == format!(
                    "repos/{REPO}/actions/runs/12/attempts/{}/jobs",
                    self.runs[0]["run_attempt"]
                )
            {
                assert!(paginate);
                assert_eq!(query, &[("per_page", "100")]);
                return Ok(json!([{ "total_count": self.jobs.len(), "jobs": self.jobs }]));
            }
            assert_eq!(path, format!("repos/{REPO}/git/commits/{SHA}"));
            assert!(query.is_empty() && !paginate);
            Ok(self.commit.clone())
        }
    }

    #[test]
    fn rejects_wrong_run_and_incomplete_or_skipped_checks() {
        for (path, value) in [
            ("/head_sha", json!(OTHER)),
            ("/event", json!("pull_request")),
            ("/head_branch", json!("feature")),
            ("/repository/id", json!(6)),
            ("/head_repository/full_name", json!("example/fork")),
            ("/workflow_id", json!(8)),
            ("/path", json!(".github/workflows/other.yml")),
            ("/run_attempt", json!(null)),
            ("/conclusion", json!("cancelled")),
            ("/conclusion", json!("neutral")),
            ("/conclusion", json!(null)),
        ] {
            let mut fake = Fake::ready(1);
            *fake.runs[0].pointer_mut(path).unwrap() = value;
            assert!(fake.observe(None).reason.is_some(), "{path}");
        }
        for (path, value) in [
            ("/run_attempt", json!(1)),
            ("/run_id", json!(11)),
            ("/head_sha", json!(OTHER)),
            ("/conclusion", json!("skipped")),
            ("/labels", json!(["ubuntu-latest"])),
            ("/steps/0/conclusion", json!("skipped")),
            ("/steps/0/name", json!("Smoke test only")),
            (
                "/check_run_url",
                json!("https://api.github.com/repos/example/fork/check-runs/80"),
            ),
        ] {
            let mut fake = Fake::ready(2);
            *fake.jobs[0].pointer_mut(path).unwrap() = value;
            assert!(fake.observe(None).reason.is_some(), "{path}");
        }
        let mut missing = Fake::ready(1);
        missing.jobs.pop();
        assert!(missing.observe(None).reason.unwrap().contains("test macos"));
        let mut missing = Fake::ready(1);
        missing.runs.clear();
        assert!(missing.observe(None).reason.unwrap().contains("No run"));
        let mut duplicate = Fake::ready(1);
        let mut job = duplicate.jobs[0].clone();
        job["id"] = json!(100);
        duplicate.jobs.push(job);
        assert!(duplicate.observe(None).reason.is_some());
        let mut mismatch = Fake::ready(1);
        mismatch.commit["tree"]["sha"] = json!(OTHER);
        assert!(
            mismatch
                .observe(None)
                .reason
                .unwrap()
                .contains("commit and tree")
        );
    }

    #[test]
    fn superseding_attempt_or_run_keeps_older_green_evidence_from_passing() {
        let mut race = Fake::ready(1);
        race.next_run = Some(Fake::ready(2).runs.remove(0));
        let observed = race.observe(None);
        assert!(observed.reason.unwrap().contains("changed"));
        assert_eq!(observed.evidence["run"]["run_attempt"], 2);
        assert!(
            Fake::ready(1)
                .observe(Some(&observed.evidence["run"]))
                .reason
                .unwrap()
                .contains("older")
        );

        let mut queued = Fake::ready(1);
        let mut newer = queued.runs[0].clone();
        newer["id"] = json!(13);
        newer["run_number"] = json!(5);
        newer["status"] = json!("queued");
        newer["conclusion"] = Value::Null;
        queued.runs.push(newer);
        let observed = queued.observe(None);
        assert!(observed.reason.unwrap().contains("yet to complete"));
        assert_eq!(observed.evidence["run"]["id"], 13);
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn waiting_resume_records_provider_evidence_and_validates_receipt() {
        let id = journal::new_run_id();
        let home = Scratch(std::env::temp_dir().join(format!("zrv-ci-{id}")));
        let target = Target {
            git: Git::new(&home.0),
            commit: SHA.into(),
            tree: TREE.into(),
            policy_commit: OTHER.into(),
            policy_blob: "fixture-policy-blob".into(),
            policy: ReleasePolicy::Ci(Some(policy())),
            config: json!({}),
        };
        let ReleasePolicy::Ci(Some(policy)) = &target.policy else {
            unreachable!()
        };
        let run = json!({ "workflow": super::super::NAME, "version": super::super::VERSION,
            "runId": id, "repo": home.0, "commit": SHA, "tree": TREE, "releasePlan": target.plan() });
        let mut journal = Journal::create(&home.0, &id, &run).unwrap();
        let result = json!({ "runId": id, "commit": SHA, "tree": TREE,
            "releasePlan": target.plan(), "commands": [] });
        let mut red = Fake::ready(2);
        red.runs[0]["conclusion"] = json!("failure");
        red.jobs[0]["conclusion"] = json!("failure");
        let first =
            resume_github(&target, policy, &mut journal, &id, result.clone(), &mut red).unwrap();
        assert_eq!(first.code, 2);
        assert_eq!(first.result["verdict"], "waiting-ci");
        assert_eq!(
            first.result["ciEvidence"]["jobs"][0]["conclusion"],
            "failure"
        );
        assert!(target.require_receipt(&home.0, &id).is_err());
        let (mut journal, _) = Journal::open(&home.0, &id).unwrap();
        let _lock = journal.lock().unwrap();
        journal.load().unwrap();
        let unchanged = journal.events().len();
        resume_github(&target, policy, &mut journal, &id, result.clone(), &mut red).unwrap();
        assert_eq!(journal.events().len(), unchanged);

        let stale = resume_github(
            &target,
            policy,
            &mut journal,
            &id,
            result.clone(),
            &mut Fake::ready(1),
        )
        .unwrap();
        assert_eq!(stale.code, 2);
        assert!(stale.result["infra"].as_str().unwrap().contains("older"));
        let passed = resume_github(
            &target,
            policy,
            &mut journal,
            &id,
            result,
            &mut Fake::ready(3),
        )
        .unwrap();
        assert_eq!(passed.code, 0);
        let receipt = target.require_receipt(&home.0, &id).unwrap();
        assert_eq!(receipt.to_json(), passed.result["releaseReceipt"]);
        assert_eq!(receipt.to_json()["version"], 2);
        assert_eq!(receipt.to_json()["releasePlan"]["policyCommit"], OTHER);
        assert_eq!(receipt.to_json()["ciEvidence"]["run"]["run_attempt"], 3);
        assert_eq!(receipt.to_json()["ciEvidence"]["jobs"][0]["checkRunId"], 80);
        assert!(receipt.outcomes.is_empty());
        assert_eq!(
            journal
                .events()
                .iter()
                .filter(|e| e["kind"] == CI_OBSERVED)
                .count(),
            3
        );

        let mut forged = passed.result;
        forged["ciEvidence"]["run"]["run_attempt"] = json!(1);
        forged["releaseReceipt"]["ciEvidence"] = forged["ciEvidence"].clone();
        journal.write_value("result.json", &forged).unwrap();
        assert!(target.require_receipt(&home.0, &id).is_err());
    }
}
