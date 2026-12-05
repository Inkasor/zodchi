//! Immutable input from a finished code package in the same checkout.

use crate::{args, boundary::WORKFLOW, claims, gateway, git::Git, journal::Journal, patch};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs, path::Path};
use zodchi_core::util::{fail, sha256_hex, GatewayError, Result};

pub struct Source {
    pub id: String,
    pub run: Value,
    pub result: Value,
    pub brief: Vec<u8>,
    pub args: args::Args,
    pub files: Vec<String>,
    journal_review: Option<Value>,
}

// Recover the last current review and its corresponding commit receipt. Review
// numbers can differ from package rounds when a candidate is reviewed again.
fn journal_review(
    events: &[Value],
    isolated: bool,
    mut pinned: impl FnMut(u64, Option<u64>, &str) -> Option<String>,
) -> Option<Value> {
    let (index, review) = events.iter().enumerate().rev().find(|(_, event)| {
        let Some(step) = event["step"].as_str() else {
            return false;
        };
        let Some(number) = step.strip_prefix("review ") else {
            return false;
        };
        let attempt = 1 + events
            .iter()
            .filter(|e| e["kind"] == "rerun" && e["step"] == step)
            .count() as u64;
        number.parse::<u64>().is_ok_and(|n| n > 0)
            && event["kind"] == "done"
            && event["attempt"].as_u64() == Some(attempt)
            && event["result"]["verdict"].is_string()
            && event["round"].as_u64().is_some_and(|n| n > 0)
    })?;
    let round = review["round"].as_u64()?;
    let receipt = events[..index].iter().rev().find(|event| {
        let Some(step) = event["step"].as_str() else {
            return false;
        };
        let ordinary = step == format!("commit {round}");
        let privacy = step
            .strip_prefix(&format!("privacy {round}."))
            .and_then(|s| s.strip_suffix(" commit"))
            .is_some_and(|s| s.parse::<u64>().is_ok_and(|n| n > 0));
        let attempt = 1 + events[..index]
            .iter()
            .filter(|e| e["kind"] == "rerun" && e["step"] == step)
            .count() as u64;
        event["kind"] == "done"
            && (ordinary || privacy)
            && event["round"].as_u64() == Some(round)
            && event["attempt"].as_u64() == Some(attempt)
    });
    let commit = receipt.and_then(|receipt| {
        if isolated {
            let step = receipt["step"].as_str()?;
            let cycle = step
                .strip_prefix(&format!("privacy {round}."))
                .and_then(|s| s.strip_suffix(" commit"))
                .and_then(|s| s.parse::<u64>().ok());
            pinned(round, cycle, receipt["result"]["tree"].as_str()?)
        } else {
            receipt["result"]["commit"]
                .as_str()
                .or_else(|| receipt["result"]["parent"].as_str())
                .map(str::to_owned)
        }
    });
    let mut recovered = json!({"n": round, "commit": {"commit": commit}, "review": {"verdict": review["result"]["verdict"]}});
    // A close receipt may have captured a later, superseded review attempt.
    // In that case use the ledger belonging to this review, never that receipt.
    let later_review = events[index + 1..].iter().position(|event| {
        event["kind"] == "done"
            && event["step"].as_str().is_some_and(|step| {
                step.strip_prefix("review ")
                    .is_some_and(|n| n.parse::<u64>().is_ok())
            })
    });
    if let Some(offset) = later_review {
        let ledger = events[index + 1..index + 1 + offset]
            .iter()
            .rev()
            .find(|event| event["kind"] == "findings ledger" && event["step"] == review["step"]);
        let findings: Vec<String> = ledger
            .into_iter()
            .flat_map(|event| event["findings"].as_array().into_iter().flatten())
            .filter(|entry| {
                entry["deferred"] != true
                    && entry["history"]
                        .as_array()
                        .and_then(|history| history.last())
                        .is_some_and(|item| item["state"] != "closed")
            })
            .map(|entry| {
                let severity = match entry["severity"]
                    .as_str()
                    .unwrap_or("")
                    .to_lowercase()
                    .as_str()
                {
                    "nit" | "should_fix" | "note" | "minor" => "nit",
                    "pre-existing" => "pre-existing",
                    _ => "important",
                };
                let finding = &entry["finding"];
                format!(
                    "{} {severity} {}: {}",
                    finding["id"].as_str().unwrap_or("F?"),
                    finding["location"].as_str().unwrap_or(""),
                    finding["problem"].as_str().unwrap_or("")
                )
            })
            .collect();
        recovered["safeFindings"] = json!(findings);
    }
    Some(recovered)
}

impl Source {
    pub fn load(home: &Path, repo: &Path, id: &str) -> Result<Self> {
        let (journal, run) = Journal::open(home, id)?;
        if run["workflow"] != WORKFLOW || run["runId"] != id {
            return fail(format!("Run {id} is not a code package."));
        }
        let same_repo = run["repo"]
            .as_str()
            .filter(|p| Path::new(p).is_absolute())
            .and_then(|p| fs::canonicalize(p).ok());
        if same_repo.as_deref() != Some(fs::canonicalize(repo)?.as_path()) {
            return fail(format!("Run {id} belongs to a different checkout."));
        }
        let events = journal.snapshot()?;
        if !events.iter().any(|event| event["kind"] == "finished") {
            return fail(format!(
                "Run {id} has not finished. Resume it before using its result."
            ));
        }
        let result = journal
            .read_value("result.json")
            .filter(|r| r["runId"] == id)
            .ok_or_else(|| GatewayError(format!("Run {id} has no readable final result.")))?;
        let brief = journal
            .read_verified("brief.md", &run["inputs"]["briefSha256"])?
            .into_bytes();
        let mut raw = run["inputs"]["args"].clone();
        raw["repo"] = run["repo"].clone();
        let args = args::parse(&raw).map_err(GatewayError)?;
        let mut files = args.files.clone();
        if let Some(added) = result["claimAdded"].as_array() {
            for v in added {
                let p = v.as_str().filter(|p| patch::plain(p)).ok_or_else(|| {
                    GatewayError(format!("Run {id} has an invalid claimed path."))
                })?;
                if !files.contains(&p.to_string()) {
                    files.push(p.to_string());
                }
            }
        }
        let journal_review = if result["verdict"] == "closed" {
            let git = Git::new(repo);
            journal_review(&events, args.isolated, |round, cycle, tree| {
                let suffix = cycle
                    .map(|n| format!("privacy-{round}-{n}/"))
                    .unwrap_or_default();
                let commit = git
                    .rev(&format!("refs/zodchi/candidates/{id}/{suffix}{round}"))
                    .ok()?;
                (git.rev(&format!("{commit}^{{tree}}")).ok()?.trim() == tree).then_some(commit)
            })
        } else {
            None
        };
        Ok(Self {
            id: id.into(),
            run,
            result,
            brief,
            args,
            files,
            journal_review,
        })
    }

    pub fn base(&self) -> Result<&str> {
        self.run["base"]
            .as_str()
            .ok_or_else(|| GatewayError(format!("Run {} has no base.", self.id)))
    }

    pub fn writer(&self) -> Result<String> {
        let pick = &self.run["pair"][self.args.writer_role()];
        let provider = pick["provider"].as_str();
        let model = pick["model"].as_str();
        match (provider, model) {
            (Some(provider), Some(model)) => Ok(format!("{provider}/{model}")),
            _ => fail(format!("Run {} has no recorded writer.", self.id)),
        }
    }

    pub fn initial_brief(&self) -> &[u8] {
        self.run["history"]["originalBrief"]
            .as_str()
            .map(str::as_bytes)
            .unwrap_or(&self.brief)
    }

    pub fn writers(&self) -> Result<Vec<String>> {
        let mut authors: Vec<_> = self.run["priorWriters"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect();
        let writer = self.writer()?;
        if !authors.contains(&writer) {
            authors.push(writer);
        }
        Ok(authors)
    }

    pub fn check_range(&self, git: &Git, head: &str, files: &[String]) -> Result<()> {
        let fold = |p: &str| claims::fold(&self.args.repo_norm, p);
        let allowed: Vec<_> = self.files.iter().map(|p| fold(p)).collect();
        for path in files {
            if !allowed.contains(&fold(path)) {
                return fail(format!("{path} is outside the approved files of run {}. Review a range containing only that package.", self.id));
            }
        }
        // A successor can keep an already-authorized test change from its seed. Compare against that seed
        // too, so deleting a test introduced by the previous run is detected even when it disappears from
        // the cumulative diff against the original base.
        let seed = self.run["seed"].as_str().unwrap_or(self.base()?);
        for (status, path) in git.changes(seed, head)? {
            if (status != "A" || args::is_project_configuration(&path))
                && args::is_protected(&self.args, &path)
                && !self.args.allow_check_changes.contains(&path.to_lowercase())
            {
                return fail(format!(
                    "{path} is protected by the verification plan of run {}.",
                    self.id
                ));
            }
        }
        Ok(())
    }

    pub fn seed(&self, git: &Git, base: &str, branch: &str, files: &[String]) -> Result<String> {
        if !self.args.isolated || self.base()? != base || self.run["branch"] != branch {
            return fail(format!(
                "Run {} must have a retained candidate on this target branch and base.",
                self.id
            ));
        }
        let candidate = &self.result["candidate"];
        let reference = candidate["ref"]
            .as_str()
            .filter(|r| r.starts_with(&format!("refs/zodchi/candidates/{}/", self.id)))
            .ok_or_else(|| GatewayError(format!("Run {} has no retained candidate.", self.id)))?;
        let commit = git.rev(reference)?;
        let tree = git.rev(&format!("{commit}^{{tree}}"))?;
        if candidate["commit"] != commit || candidate["tree"] != tree {
            return fail(format!(
                "The retained candidate for run {} has changed.",
                self.id
            ));
        }
        for (_, path) in git.changes(base, &commit)? {
            if patch::claimed_as(files, &path).is_none() {
                return fail(format!(
                    "Claim {path} to carry forward all changes from run {}.",
                    self.id
                ));
            }
        }
        Ok(commit)
    }

    pub fn review_context(&self) -> Value {
        let result_last = self.result["rounds"]
            .as_array()
            .and_then(|rounds| rounds.iter().rev().find(|r| r["review"].is_object()));
        let last = result_last.or(self.journal_review.as_ref());
        let findings = if last.is_some() {
            self.journal_review
                .as_ref()
                .filter(|_| result_last.is_none())
                .and_then(|review| review.get("safeFindings"))
                .unwrap_or(&self.result["openFindings"])
        } else {
            &self.run["history"]["openFindings"]
        };
        let failed: Vec<_> = self.result["verification"]["evidence"].as_array().into_iter().flatten()
            .filter(|e| e["exitCode"] != 0).map(|e| json!({ "command": e["command"], "source": e["source"], "exitCode": e["exitCode"] })).collect();
        json!({
            "sourceRun": self.id, "base": self.run["base"], "approvedFiles": self.files,
            "reviewedCommit": last.map(|r| &r["commit"]["commit"]), "round": last.map(|r| &r["n"]),
            "reviewVerdict": last.map(|r| &r["review"]["verdict"]),
            "previousVerdict": self.result["verdict"], "previousStop": self.result["stoppedAt"], "openFindings": findings, "failedChecks": failed,
        })
    }

    /// Evidence is reusable only for the checked tree, and is still attributed to its original run.
    pub fn evidence(&self, tree: &str) -> Option<Value> {
        let checked = self.result["rounds"].as_array()?.iter().rev().find(|r| {
            let checks = &r["checks"];
            checks["tree"] == tree
                && checks["ok"] == true
                && checks["evidence"].as_array().is_some_and(|items| {
                    !items.is_empty() && items.iter().all(|e| e["exitCode"] == 0)
                })
        })?;
        let commands: Vec<_> = checked["checks"]["evidence"]
            .as_array()?
            .iter()
            .map(|e| {
                json!({
                    "command": e["command"], "source": e["source"], "exitCode": e["exitCode"],
                })
            })
            .collect();
        Some(json!({ "tree": tree, "runId": self.id, "round": checked["n"], "commands": commands }))
    }
}

#[cfg(test)]
#[path = "package_source_protected_contract.rs"]
mod protected_contract;
struct ProtectedApplyProof<'a> {
    path: &'a str,
    intent: &'a Value,
}
fn protected_apply_proofs<'a>(
    rows: impl IntoIterator<Item = &'a Value>,
) -> Vec<ProtectedApplyProof<'a>> {
    let mut active: BTreeMap<&str, (&Value, bool, Option<&Value>)> = BTreeMap::new();
    let mut proofs = BTreeMap::new();
    for row in rows {
        let Some(step) = row["step"].as_str() else {
            continue;
        };
        match row["kind"].as_str() {
            Some("waiting") => {
                active.remove(step);
                if row["reason"] == "protected change" && row["scope"].is_array() {
                    active.insert(step, (row, false, None));
                }
            }
            Some("rerun" | "protected dropped") => {
                active.remove(step);
            }
            Some("scope allowed") => {
                if let Some((wait, approved, _)) = active.get_mut(step) {
                    *approved = row["attempt"] == wait["attempt"]
                        && row["round"].as_u64() == Some(crate::journal::scope_round(wait))
                        && row["awaitingReply"] == false
                        && row["files"] == wait["scope"]
                        && row["allowCheckChanges"] == wait["scope"];
                }
            }
            Some("intent") if row["effect"] == "apply patch" => {
                if let Some((wait, approved, intent)) = active.get_mut(step) {
                    if *approved
                        && row["attempt"] == wait["attempt"]
                        && row["round"] == wait["round"]
                        && intent.is_none()
                    {
                        *intent = Some(row);
                    } else {
                        *approved = false;
                    }
                }
            }
            Some("done") => {
                if let Some((wait, approved, Some(intent))) = active.remove(step) {
                    if approved
                        && row["attempt"] == wait["attempt"]
                        && row["round"] == wait["round"]
                        && row["result"].get("refused").is_none()
                    {
                        for path in wait["scope"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                        {
                            let contains = |value: &Value| {
                                value.as_array().is_some_and(|items| {
                                    items.iter().any(|item| item.as_str() == Some(path))
                                })
                            };
                            if contains(&intent["paths"]) && contains(&row["result"]["paths"]) {
                                proofs.insert(path, ProtectedApplyProof { path, intent });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    proofs.into_values().collect()
}

pub struct RetainedProtectedEdit {
    pub path: String,
    pub mode: Option<String>,
    pub after: Option<String>,
}

pub struct RetainedProtectedEdits {
    pub edits: Vec<RetainedProtectedEdit>,
    pub omitted: usize,
}

impl Source {
    pub fn retained_owner_protected_edits(
        &self,
        home: &Path,
        git: &Git,
        retained_seed: &str,
    ) -> Result<RetainedProtectedEdits> {
        let (journal, run) = Journal::open(home, &self.id)?;
        if run != self.run
            || journal.read_value("result.json").as_ref() != Some(&self.result)
            || self.result["candidate"]["commit"] != retained_seed
        {
            return fail("Source evidence is inconsistent.");
        }
        let events = journal.snapshot()?;
        if !events.iter().any(|event| event["kind"] == "finished") {
            return fail("Source evidence is inconsistent.");
        }
        let proofs = protected_apply_proofs(&events);
        let mut plans = BTreeMap::new();
        let mut edits = Vec::new();
        let mut omitted = 0;
        let mut used = 0;
        for proof in proofs {
            if edits.len() >= 8 {
                omitted += 1;
                continue;
            }
            let step = proof.intent["step"].as_str().unwrap_or("");
            let file = format!("plans/{}.json", gateway::slug(step));
            let saved = journal.read_value(&file);
            if saved
                .as_ref()
                .is_none_or(|v| proof.intent["digest"] != sha256_hex(v.to_string()))
            {
                omitted += 1;
                continue;
            }
            let plan = plans.entry(file.clone()).or_insert_with(|| {
                saved
                    .as_ref()
                    .and_then(|v| patch::Plan::from_object_json(git, v).ok().flatten())
            });
            let Some(plan) = plan else {
                omitted += 1;
                continue;
            };
            if proof.intent["plan"] != file
                || !plan.after.contains_key(proof.path)
                || !plan.writes.contains_key(proof.path)
            {
                omitted += 1;
                continue;
            }
            let entry = git.entry_at(retained_seed, proof.path)?;
            let base = git.entry_at(self.base()?, proof.path)?;
            let start = git.entry_at(
                self.run["seed"].as_str().unwrap_or(self.base()?),
                proof.path,
            )?;
            if entry == base || entry == start {
                continue;
            }
            let expected = &plan.writes[proof.path];
            if expected
                .as_ref()
                .is_some_and(|bytes| bytes.len() > 16384usize.saturating_sub(used))
            {
                omitted += 1;
                continue;
            }
            let expected_blob = match expected {
                Some(bytes) => Some(git.blob_of(bytes)?),
                None => None,
            };
            if plan.after.get(proof.path) != Some(&expected_blob) {
                omitted += 1;
                continue;
            }
            let (mode, after) = match (entry, expected) {
                (None, None) => (None, None),
                (Some((mode, kind, oid)), Some(bytes))
                    if kind == "blob"
                        && (mode == "100644" || mode == "100755")
                        && (mode == "100755") == plan.exec.contains(&proof.path.to_string()) =>
                {
                    let size = git
                        .run(&["cat-file", "-s", &oid])?
                        .trim()
                        .parse::<usize>()
                        .unwrap_or(usize::MAX);
                    if size > 16384usize.saturating_sub(used) {
                        omitted += 1;
                        continue;
                    }
                    let Some(actual) = git.show(retained_seed, proof.path)? else {
                        omitted += 1;
                        continue;
                    };
                    if actual != *bytes || actual.contains(&0) {
                        omitted += 1;
                        continue;
                    }
                    let Ok(text) = String::from_utf8(actual) else {
                        omitted += 1;
                        continue;
                    };
                    used += text.len();
                    (Some(mode), Some(text))
                }
                _ => {
                    continue;
                }
            };
            edits.push(RetainedProtectedEdit {
                path: proof.path.to_string(),
                mode,
                after,
            });
        }
        Ok(RetainedProtectedEdits { edits, omitted })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protected_write_proof_matches_normalized_approval_round() {
        let mut events = vec![
            json!({"kind": "waiting", "step": "apply write", "writerStep": "write", "attempt": 1, "round": 0,
                "reason": "protected change", "scope": ["guard.txt"], "seq": 6}),
            json!({"kind": "scope allowed", "step": "apply write", "attempt": 1, "round": 1,
                "awaitingReply": false, "files": ["guard.txt"], "allowCheckChanges": ["guard.txt"], "seq": 7}),
            json!({"kind": "intent", "step": "apply write", "attempt": 1, "round": 0,
                "effect": "apply patch", "plan": "plans/apply-write.json", "paths": ["guard.txt", "preallowed.txt"], "seq": 8}),
            json!({"kind": "done", "step": "apply write", "attempt": 1, "round": 0,
                "result": {"paths": ["guard.txt", "preallowed.txt"], "claimAdded": ["guard.txt", "preallowed.txt"], "exec": []}, "seq": 9}),
        ];
        assert_eq!(protected_apply_proofs(&events).len(), 1);
        events[1]["round"] = json!(2);
        assert!(protected_apply_proofs(&events).is_empty());
        events[1]["round"] = json!(1);
        events[2]["round"] = json!(1);
        assert!(protected_apply_proofs(&events).is_empty());
    }

    fn source(result: Value, events: &[Value]) -> Source {
        let repo = std::env::current_dir().unwrap();
        let args = args::parse(&json!({
            "label": "fixture", "repo": repo, "brief": "brief.md", "files": ["code.txt"],
        }))
        .unwrap();
        Source {
            id: "fixture-run".into(),
            run: json!({"base": "base", "history": {"openFindings": ["older finding"]}}),
            result,
            brief: vec![],
            args,
            files: vec!["code.txt".into()],
            journal_review: journal_review(events, true, |round, cycle, tree| {
                assert_eq!((round, cycle, tree), (2, Some(1), "reviewed tree"));
                Some("reviewed commit".into())
            }),
        }
    }

    #[test]
    fn closed_context_uses_the_current_journal_review_and_result_findings() {
        let events = vec![
            json!({"kind":"done", "step":"commit 2", "round":2, "attempt":1,
                "result":{"tree":"old tree"}}),
            json!({"kind":"done", "step":"privacy 2.1 commit", "round":2, "attempt":1,
                "result":{"tree":"reviewed tree"}}),
            json!({"kind":"done", "step":"review 3", "round":2, "attempt":1,
                "result":{"verdict":"approved"}}),
            json!({"kind":"rerun", "step":"review 3"}),
            json!({"kind":"done", "step":"review 3", "round":2, "attempt":2,
                "result":{"verdict":"changes_requested"}}),
            json!({"kind":"done", "step":"commit 3", "round":3, "attempt":1,
                "result":{"tree":"later tree"}}),
        ];
        let source = source(
            json!({"verdict":"closed", "openFindings":["current finding"],
            "verification":{"evidence":[{"command":"check", "source":"checks", "exitCode":1}]}}),
            &events,
        );
        let context = source.review_context();
        assert_eq!(context["openFindings"], json!(["current finding"]));
        assert_eq!(context["reviewedCommit"], "reviewed commit");
        assert_eq!(context["round"], 2);
        assert_eq!(context["reviewVerdict"], "changes_requested");
        assert_eq!(
            context["failedChecks"],
            json!([{"command":"check", "source":"checks", "exitCode":1}])
        );
    }

    #[test]
    fn no_current_review_keeps_history_and_finished_results_keep_their_rounds() {
        let events = vec![
            json!({"kind":"done", "step":"review 1", "round":1, "attempt":1,
                "result":{"verdict":"changes_requested"}}),
            json!({"kind":"rerun", "step":"review 1"}),
        ];
        let closed = source(
            json!({"verdict":"closed", "openFindings":["discarded"]}),
            &events,
        );
        let context = closed.review_context();
        assert_eq!(context["openFindings"], json!(["older finding"]));
        assert!(context["reviewedCommit"].is_null() && context["round"].is_null());
        let finished = source(
            json!({"verdict":"changes_requested", "openFindings":["finished finding"],
            "rounds":[{"n":1, "commit":{"commit":"finished commit"}, "review":{"verdict":"blocked"}}]}),
            &[],
        );
        let context = finished.review_context();
        assert_eq!(context["openFindings"], json!(["finished finding"]));
        assert_eq!(context["reviewedCommit"], "finished commit");
        assert_eq!(context["round"], 1);
        assert_eq!(context["reviewVerdict"], "blocked");
    }

    #[test]
    fn later_superseded_attempt_cannot_supply_open_findings() {
        let events = vec![
            json!({"kind":"done", "step":"privacy 2.1 commit", "round":2, "attempt":1,
                "result":{"tree":"reviewed tree"}}),
            json!({"kind":"done", "step":"review 2", "round":2, "attempt":1,
                "result":{"verdict":"changes_requested"}}),
            json!({"kind":"findings ledger", "step":"review 2", "findings":[
                {"severity":"important", "finding":{"id":"F2", "location":"code.txt:1", "problem":"Still open"},
                 "history":[{"state":"open"}]},
                {"severity":"important", "finding":{"id":"F3"}, "history":[{"state":"closed"}]},
                {"severity":"important", "deferred":true, "finding":{"id":"F4"}, "history":[{"state":"open"}]}
            ]}),
            json!({"kind":"done", "step":"review 3", "round":3, "attempt":1,
                "result":{"verdict":"changes_requested"}}),
            json!({"kind":"rerun", "step":"review 3"}),
        ];
        let source = source(
            json!({"verdict":"closed", "openFindings":["superseded finding"]}),
            &events,
        );
        let context = source.review_context();
        assert_eq!(
            context["openFindings"],
            json!(["F2 important code.txt:1: Still open"])
        );
        assert_eq!(context["round"], 2);
    }
}
