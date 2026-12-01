//! Read-only GitHub Actions transport and provider response normalization.
use serde_json::{json, Value};
use std::{collections::BTreeSet, path::Path, time::Duration};
use zodchi_core::process;

pub(crate) type Answer<T> = Result<T, String>;

pub(crate) trait Api {
    fn get(&mut self, path: &str, query: &[(&str, &str)], paginate: bool) -> Answer<Value>;
}

pub(crate) struct Github<'a> {
    root: &'a Path,
    request_cap: Duration,
}

impl<'a> Github<'a> {
    pub(crate) fn new(root: &'a Path, request_cap: Duration) -> Self {
        Self { root, request_cap }
    }
}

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
        let output = process::run(command, &[], self.root, self.request_cap).map_err(|_| {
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
        // Never include raw provider output or stderr in a journal.
        serde_json::from_slice(&output.stdout)
            .map_err(|_| "GitHub CLI returned an unreadable API response.".into())
    }
}

pub(crate) fn pick(value: &Value, fields: &[&str]) -> Value {
    Value::Object(
        fields
            .iter()
            .map(|&field| (field.to_owned(), value[field].clone()))
            .collect(),
    )
}

pub(crate) fn positive(value: &Value) -> Option<u64> {
    value.as_u64().filter(|id| *id > 0)
}

/// Later runs supersede earlier ones; reruns supersede earlier attempts.
pub(crate) fn order(run: &Value) -> Option<(u64, u64)> {
    Some((
        positive(&run["run_number"])?,
        positive(&run["run_attempt"])?,
    ))
}

pub(crate) fn regressed(run: &Value, previous: &Value) -> bool {
    order(run) < order(previous)
        || (run["run_number"] == previous["run_number"] && run["id"] != previous["id"])
}

pub(crate) fn pages<'a>(response: &'a Value, field: &str) -> Answer<Vec<&'a Value>> {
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

pub(crate) enum LatestError {
    Pages(String),
    InvalidRun,
}

pub(crate) fn latest_run(
    response: &Value,
    matches: impl Fn(&Value) -> bool,
) -> Result<Option<&Value>, LatestError> {
    let mut newest = None::<&Value>;
    let mut numbers = BTreeSet::new();
    for run in pages(response, "workflow_runs").map_err(LatestError::Pages)? {
        let number = run["run_number"].as_u64();
        if !matches(run) || order(run).is_none() || !numbers.insert(number) {
            return Err(LatestError::InvalidRun);
        }
        if newest.is_none_or(|current| number > current["run_number"].as_u64()) {
            newest = Some(run);
        }
    }
    Ok(newest)
}

pub(crate) fn normalize_run(run: &Value) -> Value {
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
    summary
}

fn check_run_id(job: &Value, repository: &str) -> Option<u64> {
    let (actual, id) = job["check_run_url"]
        .as_str()?
        .strip_prefix("https://api.github.com/repos/")?
        .split_once("/check-runs/")?;
    if !actual.eq_ignore_ascii_case(repository) {
        return None;
    }
    id.parse::<u64>().ok().filter(|id| *id > 0)
}

pub(crate) fn normalize_job(job: &Value, repository: &str) -> Value {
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
    summary["checkRunId"] = json!(check_run_id(job, repository));
    summary["steps"] = json!(job["steps"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|step| pick(step, &["name", "number", "status", "conclusion"]))
        .collect::<Vec<_>>());
    summary
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_pages_require_consistent_totals_and_unique_ids() {
        let complete = json!([
            {"total_count": 2, "jobs": [{"id": 1}]},
            {"total_count": 2, "jobs": [{"id": 2}]}
        ]);
        assert_eq!(pages(&complete, "jobs").unwrap().len(), 2);
        for response in [
            json!([]),
            json!([{"total_count": 2, "jobs": [{"id": 1}]}]),
            json!([{"total_count": 2, "jobs": [{"id": 1}, {"id": 1}]}]),
            json!([{"total_count": 1, "jobs": [{"id": 1}]}, {"total_count": 2, "jobs": []}]),
        ] {
            assert!(pages(&response, "jobs").is_err());
        }
    }

    #[test]
    fn ordering_and_normalization_preserve_attempt_and_selected_fields() {
        let runs = json!([{"total_count": 2, "workflow_runs": [
            {"id": 1, "run_number": 3, "run_attempt": 9},
            {"id": 2, "run_number": 4, "run_attempt": 1}
        ]}]);
        let latest = latest_run(&runs, |_| true).ok().flatten().unwrap();
        assert_eq!(order(latest), Some((4, 1)));
        assert!(order(&json!({"run_number": 4, "run_attempt": 0})).is_none());
        assert!(regressed(&runs[0]["workflow_runs"][0], latest));
        assert!(regressed(
            &json!({"id": 3, "run_number": 4, "run_attempt": 2}),
            latest
        ));
        let job = normalize_job(
            &json!({
                "id": 5, "check_run_url": "https://api.github.com/repos/Org/Repo/check-runs/7",
                "steps": [{"name": "test", "number": 1, "status": "completed", "conclusion": "success", "extra": "hidden"}]
            }),
            "org/repo",
        );
        assert_eq!(job["checkRunId"], 7);
        assert!(job["steps"][0].get("extra").is_none());
        assert!(normalize_job(
            &json!({"check_run_url": "https://api.github.com/repos/other/repo/check-runs/7"}),
            "org/repo"
        )["checkRunId"]
            .is_null());
    }
}
