use super::*;

pub(crate) fn status(run: &Value, events: &[Value], out: &mut Value) {
    status_details(run, events, out);
    out["releaseSummary"] = operator_summary(run, events.iter());
}

pub(crate) fn status_with_journal(
    journal: &Journal,
    run: &Value,
    events: &[Value],
    out: &mut Value,
) {
    status(run, events, out);
    add_linux_attachment_to_status(journal, out);
}

pub(super) fn status_details(run: &Value, events: &[Value], out: &mut Value) {
    for key in ["repository", "releaseVersion", "head", "base"] {
        out[key] = run[key].clone();
    }
    out["receipts"] = json!(events
        .iter()
        .filter(|row| row["kind"] == "receipt")
        .filter_map(|row| Some((row["step"].as_str()?, &row["evidence"])))
        .collect::<BTreeMap<_, _>>());
    out["pendingEffects"] = json!(events
        .iter()
        .filter(|row| row["kind"] == "effect")
        .filter(|row| !events
            .iter()
            .any(|done| done["kind"] == "receipt" && done["step"] == row["step"]))
        .map(|row| &row["step"])
        .collect::<Vec<_>>());
    if let Some(next) = journal::last_state_event(events)
        .filter(|e| e["kind"] == "stop")
        .and_then(|e| e.get("evidence"))
    {
        out["neededEvidence"] = next.clone();
    }
}

const LINUX_ATTACHMENT_FILE: &str = "release-linux-receipt.json";
const NO_INTEGRATION: &str = "No exact integrated commit is recorded.";
const BAD_LINUX: &str =
    "Linux receipt must be a passing local release receipt for the integrated commit and tree.";
const UNREADABLE: &str = "The saved Linux receipt cannot be read.";

fn claim(state: &str, reason: &str) -> Value {
    json!({ "state": state, "commit": null, "reason": reason })
}

fn valid_sha(value: &Value) -> bool {
    value.as_str().is_some_and(sha)
}

fn nonempty(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn same_repository(left: &Value, right: &Value) -> bool {
    left.as_str()
        .zip(right.as_str())
        .is_some_and(|(left, right)| left.eq_ignore_ascii_case(right))
}

pub(super) fn binary_name(platform: &str) -> String {
    let ext = if platform == "win32-x64" { ".exe" } else { "" };
    format!("zodchi-{platform}{ext}")
}

pub(super) fn operator_summary<'a>(run: &Value, events: impl Iterator<Item = &'a Value>) -> Value {
    let mut receipts = BTreeMap::new();
    let mut merge_rows = BTreeMap::new();
    for row in events {
        if let (Some(kind), Some(step)) = (row["kind"].as_str(), row["step"].as_str()) {
            if kind == "receipt" {
                receipts.insert(step, &row["evidence"]);
            } else if step == MERGE
                && row["attempt"] == 1
                && matches!(kind, "intent" | "effect" | "observed")
            {
                merge_rows.insert(kind, &row["evidence"]);
            }
        }
    }
    let plan = &run["inputs"]["args"]["releasePlan"];
    let review = match receipts.get(REVIEW) {
        None => claim("missing", "No exact review receipt."),
        Some(r)
            if valid_sha(&run["head"])
                && r["head"] == run["head"]
                && r["review"]["commit"] == run["head"]
                && positive(&r["number"]).is_some()
                && positive(&r["review"]["id"]).is_some()
                && r["review"]["state"] == "APPROVED"
                && nonempty(&r["review"]["submittedAt"])
                && nonempty(&plan["reviewer"])
                && r["review"]["reviewer"] == plan["reviewer"] =>
        {
            json!({
                "state": "passed", "commit": run["head"], "reviewId": r["review"]["id"], "pullRequest": r["number"]
            })
        }
        Some(_) => claim("mismatch", "Review receipt does not match the pinned head."),
    };
    let integration = match receipts.get(MERGE) {
        None => claim("missing", "No completed squash receipt."),
        Some(r) => {
            let expected = json!({ "number": r["number"], "head": run["head"], "parent": r["parent"], "tree": r["tree"] });
            if valid_sha(&run["head"])
                && valid_sha(&run["base"])
                && valid_sha(&r["commit"])
                && valid_sha(&r["tree"])
                && r["commit"] != run["head"]
                && r["commit"] != run["base"]
                && r["parent"] == run["base"]
                && positive(&r["number"]).is_some()
                && merge_rows.get("intent").is_some_and(|v| **v == expected)
                && merge_rows.get("effect").is_some_and(|v| **v == expected)
                && merge_rows
                    .get("observed")
                    .is_none_or(|v| v["commit"] == r["commit"])
            {
                json!({ "state": "passed", "commit": r["commit"], "tree": r["tree"], "pullRequest": r["number"] })
            } else {
                claim(
                    "mismatch",
                    "Squash receipt does not match the pinned integration.",
                )
            }
        }
    };
    let (windows, linux, installed) = if integration["state"] != "passed" {
        (
            claim("missing", NO_INTEGRATION),
            claim("missing", NO_INTEGRATION),
            claim("missing", NO_INTEGRATION),
        )
    } else {
        (
            windows_claim(run, plan, receipts.get(VERIFY).copied(), &integration),
            claim("missing", "No Linux receipt is attached."),
            installed_claim(run, plan, &receipts, &integration),
        )
    };
    json!({ "review": review, "integration": integration, "windows": windows, "linux": linux, "installedArtifact": installed })
}

fn windows_claim(run: &Value, plan: &Value, receipt: Option<&Value>, integration: &Value) -> Value {
    let missing = || claim("missing", "No Windows suite receipt.");
    let mismatch = || {
        claim(
            "mismatch",
            "Windows suite receipt does not match the integrated commit.",
        )
    };
    let Some(r) = receipt else { return missing() };
    let v = &r["verification"];
    if v["releasePlan"]["run"] == "local" {
        return missing();
    }
    let policy = &v["releasePlan"];
    let gh = &policy["github"];
    let Some(checks) = gh["checks"].as_array() else {
        return mismatch();
    };
    let checks: Vec<_> = checks.iter().filter(|c| c["os"] == "windows").collect();
    if checks.is_empty() {
        return missing();
    }
    if v["version"] != 2 || policy["run"] != "ci" {
        return mismatch();
    }
    let mut check_names = BTreeSet::new();
    if checks.iter().any(|check| {
        check["name"]
            .as_str()
            .is_none_or(|name| name.is_empty() || !check_names.insert(name))
    }) {
        return mismatch();
    }
    let ci = &v["ciEvidence"];
    let remote = &r["remoteCi"];
    let ci_run = &ci["run"];
    let branch = plan["mainRef"]
        .as_str()
        .and_then(|s| s.strip_prefix("refs/heads/"));
    let Some(branch) = branch else {
        return mismatch();
    };
    let Some(jobs) = ci["jobs"].as_array() else {
        return mismatch();
    };
    let mut by_name = BTreeMap::new();
    for job in jobs {
        let Some(name) = job["name"].as_str() else {
            return mismatch();
        };
        if by_name.insert(name, job).is_some() {
            return mismatch();
        }
    }
    let valid = v["commit"] == integration["commit"]
        && v["tree"] == integration["tree"]
        && policy["version"] == 2
        && policy["policyCommit"] == run["base"]
        && valid_sha(&policy["policyBlob"])
        && same_repository(&gh["repository"], &run["repository"])
        && gh["branch"] == branch
        && positive(&gh["repositoryId"]).is_some()
        && positive(&gh["workflowId"]).is_some()
        && gh["workflowId"] == plan["finalCiWorkflow"]
        && nonempty(&gh["workflowPath"])
        && ci["commit"]["sha"] == integration["commit"]
        && ci["commit"]["tree"]["sha"] == integration["tree"]
        && ci_run["head_sha"] == integration["commit"]
        && ci_run["event"] == "push"
        && ci_run["head_branch"] == branch
        && ci_run["status"] == "completed"
        && ci_run["conclusion"] == "success"
        && ci_run["workflow_id"] == gh["workflowId"]
        && ci_run["path"] == gh["workflowPath"]
        && ci_run["repository"]["id"] == gh["repositoryId"]
        && ci_run["head_repository"]["id"] == gh["repositoryId"]
        && same_repository(&ci_run["repository"]["full_name"], &gh["repository"])
        && same_repository(&ci_run["head_repository"]["full_name"], &gh["repository"])
        && positive(&ci_run["id"]).is_some()
        && positive(&ci_run["run_number"]).is_some()
        && positive(&ci_run["run_attempt"]).is_some()
        && same_repository(&remote["repository"], &gh["repository"])
        && remote["repositoryId"] == gh["repositoryId"]
        && remote["workflowId"] == gh["workflowId"]
        && remote["runId"] == ci_run["id"]
        && remote["runNumber"] == ci_run["run_number"]
        && remote["attempt"] == ci_run["run_attempt"]
        && remote["head"] == integration["commit"]
        && remote["event"] == "push"
        && remote["branch"] == branch
        && remote["pullRequest"].is_null()
        && remote["conclusion"] == "success"
        && checks
            .iter()
            .all(|check| windows_job(check, &by_name, ci_run, integration));
    if valid {
        json!({ "state": "passed", "commit": integration["commit"], "runId": ci_run["id"], "attempt": ci_run["run_attempt"] })
    } else {
        mismatch()
    }
}

fn windows_job(
    check: &Value,
    jobs: &BTreeMap<&str, &Value>,
    run: &Value,
    integration: &Value,
) -> bool {
    let Some(name) = check["name"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(job) = jobs.get(name) else {
        return false;
    };
    let Some(label) = check["runnerLabel"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(labels) = job["labels"].as_array() else {
        return false;
    };
    let Some(required) = check["steps"].as_array() else {
        return false;
    };
    let Some(steps) = job["steps"].as_array() else {
        return false;
    };
    let mut by_name = BTreeMap::new();
    for step in steps {
        let Some(name) = step["name"].as_str() else {
            return false;
        };
        if by_name.insert(name, step).is_some() {
            return false;
        }
    }
    job["run_id"] == run["id"]
        && job["run_attempt"] == run["run_attempt"]
        && job["head_sha"] == integration["commit"]
        && job["status"] == "completed"
        && job["conclusion"] == "success"
        && labels.iter().any(|v| v == label)
        && required.iter().all(|name| {
            name.as_str()
                .filter(|s| !s.is_empty())
                .and_then(|s| by_name.get(s))
                .is_some_and(|step| {
                    step["status"] == "completed" && step["conclusion"] == "success"
                })
        })
}

fn installed_claim(
    run: &Value,
    plan: &Value,
    receipts: &BTreeMap<&str, &Value>,
    integration: &Value,
) -> Value {
    let Some(install) = receipts.get(INSTALL) else {
        return claim("missing", "No installed artifact receipt.");
    };
    let mismatch = || {
        claim(
            "mismatch",
            "Installed artifact receipt does not match the integrated release.",
        )
    };
    let (Some(tag), Some(release)) = (receipts.get(TAG), receipts.get(RELEASE)) else {
        return mismatch();
    };
    let Some(version) = run["releaseVersion"].as_str().filter(|s| !s.is_empty()) else {
        return mismatch();
    };
    let Some(platform) = plan["platform"].as_str().filter(|s| !s.is_empty()) else {
        return mismatch();
    };
    let asset_name = binary_name(platform);
    let asset = &release["assets"][&asset_name];
    let digest = install["sha256"].as_str().unwrap_or("");
    let tag_name = format!("v{version}");
    if install["version"] == version
        && install["reportedVersion"] == format!("zodchi {version}")
        && hex(digest, 64)
        && asset["sha256"] == digest
        && positive(&asset["id"]).is_some()
        && positive(&asset["size"]).is_some()
        && tag["tag"] == tag_name
        && valid_sha(&tag["object"])
        && tag["commit"] == integration["commit"]
        && release["tag"] == tag_name
        && release["tagObject"] == tag["object"]
        && release["commit"] == integration["commit"]
        && release["workflow"]["head"] == integration["commit"]
        && release["workflow"]["repository"] == run["repository"]
        && release["workflow"]["event"] == "push"
        && release["workflow"]["branch"] == tag_name
        && release["workflow"]["conclusion"] == "success"
        && release["workflow"]["pullRequest"].is_null()
        && positive(&release["workflow"]["workflowId"]).is_some()
        && positive(&release["workflow"]["runId"]).is_some()
        && positive(&release["workflow"]["runNumber"]).is_some()
        && positive(&release["workflow"]["attempt"]).is_some()
        && install
            .get("commit")
            .is_none_or(|v| *v == integration["commit"])
    {
        json!({ "state": "passed", "commit": integration["commit"], "version": version, "asset": asset_name, "sha256": digest })
    } else {
        mismatch()
    }
}

pub(super) fn linux_claim(receipt: &Value, integration: &Value) -> Option<Value> {
    let plan = &receipt["releasePlan"];
    let run_id = receipt["runId"]
        .as_str()
        .filter(|id| journal::is_run_id(id))?;
    let outcomes = receipt["outcomes"]
        .as_array()
        .filter(|rows| !rows.is_empty())?;
    if integration["state"] != "passed"
        || receipt["version"] != 1
        || plan["version"] != 1
        || plan["run"] != "local"
        || !valid_sha(&plan["policyCommit"])
        || !valid_sha(&plan["policyBlob"])
        || receipt["commit"] != integration["commit"]
        || receipt["tree"] != integration["tree"]
        || !outcomes.iter().all(|o| {
            nonempty(&o["command"])
                && nonempty(&o["log"])
                && o["source"] == "project.levels.release"
                && o["exitCode"] == 0
                && o["ms"].as_u64().is_some()
                && o["note"].is_string()
        })
    {
        return None;
    }
    Some(
        json!({ "state": "passed", "commit": receipt["commit"], "runId": run_id, "source": "manual" }),
    )
}

pub(super) fn read_linux_attachment(journal: &Journal) -> Result<Option<Value>> {
    if !journal
        .file(LINUX_ATTACHMENT_FILE)
        .try_exists()
        .map_err(|_| GatewayError(UNREADABLE.into()))?
    {
        return Ok(None);
    }
    journal
        .read_value(LINUX_ATTACHMENT_FILE)
        .map(Some)
        .ok_or_else(|| GatewayError(UNREADABLE.into()))
}

pub(super) fn attach_linux(journal: &Journal, run: &Value, receipt: &Value) -> Result<Exit> {
    let _lock = journal.lock()?;
    let events = journal.snapshot()?;
    let summary = operator_summary(run, events.iter());
    let integration = &summary["integration"];
    require(integration["state"] == "passed", NO_INTEGRATION)?;
    require(linux_claim(receipt, integration).is_some(), BAD_LINUX)?;
    match read_linux_attachment(journal)? {
        Some(saved) => require(
            saved == *receipt,
            "A different Linux receipt is already attached.",
        )?,
        None => {
            journal.write_value(LINUX_ATTACHMENT_FILE, receipt)?;
        }
    }
    Ok(Exit {
        code: 0,
        result: json!({ "status": "attached", "commit": receipt["commit"], "verificationRunId": receipt["runId"] }),
    })
}

pub(crate) fn add_linux_attachment_to_status(journal: &Journal, out: &mut Value) {
    let Some(summary) = out.get_mut("releaseSummary") else {
        return;
    };
    if summary["integration"]["state"] != "passed" {
        return;
    }
    summary["linux"] = match read_linux_attachment(journal) {
        Ok(None) => claim("missing", "No Linux receipt is attached."),
        Ok(Some(receipt)) => linux_claim(&receipt, &summary["integration"])
            .unwrap_or_else(|| claim("mismatch", BAD_LINUX)),
        Err(_) => claim("mismatch", UNREADABLE),
    };
}
