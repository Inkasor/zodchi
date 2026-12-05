//! Admission for standalone packages targeting the same local branch.

use crate::{branch_integration, candidate};
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
};
use zodchi_core::{
    config::Config,
    util::{fail, sha256_hex, write_json_atomic, GatewayError, Result},
};
use zodchi_flow_engine::{
    args::Args,
    boundary::{Exit, WORKFLOW},
    claims,
    git::Git,
    journal::{self, Journal},
};

pub(crate) struct Scope<'a> {
    home: &'a Path,
    target: &'a str,
    common: PathBuf,
    dir: PathBuf,
}

impl<'a> Scope<'a> {
    pub(crate) fn new(home: &'a Path, git: &Git, target: &'a str) -> Result<Self> {
        let common = common_dir(git)?;
        let key = sha256_hex(json!([common, target]).to_string());
        Ok(Self {
            home,
            target,
            common,
            dir: home.join("branch-admissions").join(key),
        })
    }

    pub(crate) fn lock(&self) -> Result<File> {
        claims::lock_admission(&self.dir)
    }

    /// Called under the admission lock, which the launcher keeps until the
    /// foreground run lock or detached worker receipt can witness liveness.
    pub(crate) fn decide(&self, git: &Git, id: &str) -> Result<(Value, Vec<String>)> {
        let peers = self.live_peers(id)?;
        let (mode, reason) = if !peers.is_empty() {
            ("grouped", "another live package targets this branch")
        } else if branch_integration::status(git, self.home, self.target)?["queue"]["entries"]
            .as_array()
            .is_some_and(|entries| !entries.is_empty())
        {
            ("grouped", "the branch has an unlanded integration queue")
        } else {
            (
                "solo",
                "no live package or unlanded queue targets this branch",
            )
        };
        Ok((
            json!({
                "mode": mode, "reason": reason, "target": self.target, "gitCommonDir": self.common,
            }),
            peers,
        ))
    }

    fn live_peers(&self, id: &str) -> Result<Vec<String>> {
        let dirs = match fs::read_dir(journal::flows_dir(self.home)) {
            Ok(dirs) => dirs,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(vec![]),
            Err(error) => return Err(error.into()),
        };
        let mut peers = Vec::new();
        for entry in dirs {
            let entry = entry?;
            let Some(peer) = entry
                .file_name()
                .into_string()
                .ok()
                .filter(|s| s != id && journal::is_run_id(s))
            else {
                continue;
            };
            let dir = entry.path();
            if !Journal::active_at(&dir) {
                continue;
            }
            let (journal, run) = match Journal::open(self.home, &peer) {
                Ok(opened) => opened,
                Err(_) if !Journal::active_at(&dir) => continue,
                Err(error) => return Err(error),
            };
            if run["workflow"] != WORKFLOW || run["branch"] != self.target {
                continue;
            }
            let pin = &run["branchAdmission"];
            let same_branch = if pin.is_null() {
                let Some(repo) = run["repo"].as_str().map(Path::new) else {
                    continue;
                };
                let old_args = &run["inputs"]["args"];
                if old_args["wave"] == true || journal.file("initialized").is_file() {
                    continue;
                }
                if common_dir(&Git::new(repo)).ok().as_ref() != Some(&self.common) {
                    continue;
                }
                !wave_launch(
                    self.home,
                    old_args["brief"].as_str().unwrap_or(""),
                    old_args["label"].as_str().unwrap_or(""),
                    &run["base"],
                )?
            } else {
                standalone(pin) && pin["gitCommonDir"] == json!(self.common)
            };
            if same_branch && !journal.finished(&journal.snapshot()?) && journal.active() {
                peers.push(peer);
            }
        }
        Ok(peers)
    }

    fn overlaps(&self) -> Result<BTreeSet<String>> {
        let path = self.dir.join("overlaps.json");
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|error| GatewayError(format!("Cannot read {}: {error}", path.display()))),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn record_overlap(&self, peers: Vec<String>) -> Result<()> {
        if peers.is_empty() {
            return Ok(());
        }
        // A peer keeps its original execution plan, but its eventual independent
        // approval belongs to the same queue even if this launcher exits first.
        let mut overlaps = self.overlaps()?;
        overlaps.retain(|id| {
            journal::flows_dir(self.home)
                .join(id)
                .join("run.json")
                .is_file()
        });
        overlaps.extend(peers);
        write_json_atomic(&self.dir.join("overlaps.json"), &json!(overlaps))
    }

    fn grouped(&self, pin: &Value, id: &str) -> Result<bool> {
        Ok(pin["mode"] == "grouped" || self.overlaps()?.contains(id))
    }
}

fn common_dir(git: &Git) -> Result<PathBuf> {
    let output = git.run(&["rev-parse", "--git-common-dir"])?;
    Ok(fs::canonicalize(
        git.root.join(output.trim_end_matches(['\r', '\n'])),
    )?)
}

fn standalone(pin: &Value) -> bool {
    matches!(pin["mode"].as_str(), Some("solo" | "grouped"))
}

/// Explicit waves launch through the same entry point. Their frozen brief path
/// and matching launch intent identify the owner before a package id exists.
fn wave_launch(home: &Path, brief: &str, label: &str, base: &Value) -> Result<bool> {
    let flows = journal::flows_dir(home);
    let brief = Path::new(brief);
    let Some(wave) = brief
        .parent()
        .and_then(Path::parent)
        .filter(|folder| folder.file_name().is_some_and(|name| name == "wave-inputs"))
        .and_then(Path::parent)
        .filter(|folder| folder.parent() == Some(flows.as_path()))
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .filter(|id| journal::is_run_id(id))
    else {
        return Ok(false);
    };
    let (journal, run) = Journal::open(home, wave)?;
    Ok(run["workflow"] == "wave"
        && journal.snapshot()?.iter().any(|event| {
            event["kind"] == "wave-launch-intent"
                && event["wave"] == wave
                && event["label"] == label
                && event["base"] == *base
        }))
}

pub(crate) fn explicit(home: &Path, args: &Args, base: &str, child: bool) -> Result<Option<Value>> {
    let (mode, reason) = if child {
        ("child", "the parent workflow owns this package")
    } else if args.wave || wave_launch(home, &args.brief, &args.label, &json!(base))? {
        ("wave", "the explicit wave owns this package")
    } else {
        return Ok(None);
    };
    Ok(Some(json!({ "mode": mode, "reason": reason })))
}

/// Reconcile an approval only after the state machine has released its run
/// lock. The queue acquires its own lock before taking the run lock to validate
/// and append the retained, settled approval.
pub(crate) fn finish(home: &Path, run: &Value, id: &str, mut exit: Exit) -> Result<Exit> {
    let pin = &run["branchAdmission"];
    if !standalone(pin)
        || exit.result["approved"] != true
        || !run["inputs"]["args"]["sourceRun"].is_null()
        || exit.result["ownerDecision"] == "accept"
        || exit.result["candidate"]["commit"].as_str().is_none()
        || exit.result["candidate"]["commit"] == run["base"]
    {
        return Ok(exit);
    }
    let queued = reconcile(home, run, id);
    match queued {
        Ok(Some(receipt)) => {
            exit.result["branchIntegration"] = receipt;
            exit.result
                .as_object_mut()
                .expect("package result")
                .remove("application");
        }
        Ok(None) => {}
        Err(error) => {
            exit.result["branchIntegration"] = json!({
                "status": "blocked", "reason": error.0,
                "next": format!("Resolve the queue admission issue and run zodchi flow resume {id}."),
            });
            exit.result
                .as_object_mut()
                .expect("package result")
                .remove("application");
        }
    }
    Ok(exit)
}

fn scope_for_run<'a>(home: &'a Path, git: &Git, run: &'a Value) -> Result<Scope<'a>> {
    let target = run["branch"]
        .as_str()
        .ok_or_else(|| GatewayError("The run has no pinned target branch.".into()))?;
    let scope = Scope::new(home, git, target)?;
    if run["branchAdmission"]["gitCommonDir"] != json!(scope.common) {
        return fail("The repository differs from the package's admitted Git directory.");
    }
    Ok(scope)
}

fn reconcile(home: &Path, run: &Value, id: &str) -> Result<Option<Value>> {
    let repo = run["repo"]
        .as_str()
        .ok_or_else(|| GatewayError("The run has no repository.".into()))?;
    let git = Git::new(Path::new(repo));
    let scope = scope_for_run(home, &git, run)?;
    let admission_lock = scope.lock()?;
    let (journal, _) = Journal::open(home, id)?;
    let Some(result) = journal.read_value("result.json") else {
        return Ok(None);
    };
    if let Some(receipt) = result.get("branchIntegration") {
        return Ok(Some(receipt.clone()));
    }
    if !scope.grouped(&run["branchAdmission"], id)? {
        return Ok(None);
    }
    // Group membership is durable. Let new starts proceed while insertion
    // waits for the queue's current integration check to settle.
    drop(admission_lock);
    let events = journal.snapshot()?;
    if result["approved"] != true
        || !journal.finished(&events)
        || journal::candidate_applied(&events).is_some()
    {
        return Ok(None);
    }
    let status = branch_integration::status(&git, home, scope.target)?;
    let queue = &status["queue"];
    let entry = json!({
        "runId": id, "base": run["base"], "commit": result["candidate"]["commit"],
        "tree": result["candidate"]["tree"], "candidateRef": result["candidate"]["ref"],
    });
    let removed = queue["ownerDecisions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|decision| decision["entry"] == entry);
    let existing = queue["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .find(|(_, known)| **known == entry);
    let receipt = if let Some(decision) = removed {
        json!({ "status": "removed", "target": scope.target, "ownerDecision": decision })
    } else if let Some((index, _)) = existing {
        // An earlier append may have succeeded even if the process that made
        // it never wrote its result receipt.
        json!({ "status": "queued", "target": scope.target, "position": index + 1,
            "alreadyQueued": true, "entry": entry })
    } else {
        branch_integration::enqueue(&git, home, id, scope.target)?
    };
    let _run_lock = journal.lock()?;
    let mut current = journal
        .read_value("result.json")
        .ok_or_else(|| GatewayError("The finished result has gone missing.".into()))?;
    if current["approved"] == true && current["candidate"] == result["candidate"] {
        current["branchIntegration"] = receipt.clone();
        current
            .as_object_mut()
            .expect("package result")
            .remove("application");
        journal.write_value("result.json", &current)?;
    }
    Ok(Some(receipt))
}

/// Serialize explicit apply with automatic queue admission. Grouped packages
/// need integration verification on their combined tree before landing.
pub fn apply(id: &str) -> Result<Exit> {
    let route = || -> Result<Exit> {
        let home = Config::new(None)?.home;
        let (_, run) = Journal::open(&home, id)?;
        if run.get("testsFirstReceipt").is_some() {
            return fail("tests-first: legacy apply does not accept a tests-first run");
        }
        let pin = &run["branchAdmission"];
        if !standalone(pin) {
            return candidate::apply(id);
        }
        let repo = run["repo"]
            .as_str()
            .ok_or_else(|| GatewayError("The run has no repository.".into()))?;
        let git = Git::new(Path::new(repo));
        let scope = scope_for_run(&home, &git, &run)?;
        let _admission = scope.lock()?;
        if scope.grouped(pin, id)? {
            return fail("This package belongs to branch integration. Use the branch queue to verify and land it.");
        }
        candidate::apply(id)
    };
    match route() {
        Ok(exit) => Ok(exit),
        Err(error) => Ok(Exit {
            code: 2,
            result: json!({ "runId": id, "status": "blocked", "reason": error.0 }),
        }),
    }
}
