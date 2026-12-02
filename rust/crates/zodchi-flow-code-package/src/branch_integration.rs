//! Admission and durable FIFO storage for local branch integration.

mod land;
pub(crate) mod land_package;
mod recovery;
mod runner;
mod withdraw;
#[cfg(test)]
mod withdraw_tests;
pub(crate) use land::land;
pub(crate) use recovery::resolve_head;
pub(crate) use runner::{drain, PRIVATE_PREFIX};
pub(crate) use withdraw::withdraw;

use crate::candidate::{approved_candidate, latest};
use serde_json::{json, Value};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    path::{Path, PathBuf},
};
use zodchi_core::util::{fail, read_stored, sha256_hex, write_json_atomic, GatewayError, Result};
use zodchi_flow_engine::{
    git::Git,
    journal::{finished_event, Journal},
    package_source::Source,
};

fn common_dir(git: &Git) -> Result<PathBuf> {
    let output = git.run(&["rev-parse", "--git-common-dir"])?;
    let common = Path::new(output.trim_end_matches(['\r', '\n']));
    if common.is_absolute() {
        Ok(fs::canonicalize(common)?)
    } else {
        Ok(fs::canonicalize(fs::canonicalize(&git.root)?.join(common))?)
    }
}

fn target_tip(git: &Git, target: &str) -> Result<String> {
    if !target.starts_with("refs/heads/") || git.run(&["check-ref-format", target]).is_err() {
        return fail("The queue target must be a valid full local branch ref under refs/heads/.");
    }
    direct_commit(git, target)?.ok_or_else(|| {
        GatewayError(format!(
            "{target} must be an existing direct local branch pointing to a commit."
        ))
    })
}

fn direct_commit(git: &Git, reference: &str) -> Result<Option<String>> {
    if git.test(&["symbolic-ref", "--quiet", "--no-recurse", reference])? {
        return fail(format!("{reference} must be a direct ref."));
    }
    let refs = git.run(&[
        "--no-replace-objects",
        "for-each-ref",
        "--format=%(refname)%09%(objecttype)%09%(symref)%09%(objectname)",
        "--",
        reference,
    ])?;
    let prefix = format!("{reference}\t");
    match refs.lines().find_map(|line| line.strip_prefix(&prefix)) {
        Some(fields) => fields
            .strip_prefix("commit\t\t")
            .map(str::to_owned)
            .map(Some)
            .ok_or_else(|| GatewayError(format!("{reference} must point directly to a commit."))),
        None => Ok(None),
    }
}

pub(crate) fn enqueue(git: &Git, home: &Path, id: &str, target: &str) -> Result<Value> {
    target_tip(git, target)?;
    let common = common_dir(git)?;
    let (journal, repo) = candidate_run(home, id, &common, target)?;
    let queue = Queue::new(home, &common, target)?;
    // Serialize admission before taking the run lock so concurrent retries can wait
    // for each other and validate the same receipt before returning its position.
    let locked = queue.lock()?;
    let _run_lock = journal.lock()?;
    let (entry, tip) = approved_entry(git, home, id, target, &journal, &repo)?;
    let state = queue.read()?;
    if let Some(reason) = runner::base_drift(&state, &tip) {
        // The branch may already have moved while publication was interrupted.
        if state["landIntent"]["commit"] != tip {
            return fail(reason);
        }
    }
    locked.append(entry)
}

fn candidate_run(home: &Path, id: &str, common: &Path, target: &str) -> Result<(Journal, PathBuf)> {
    let (journal, run) = Journal::open(home, id)?;
    let repo = run["repo"]
        .as_str()
        .map(Path::new)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| GatewayError(format!("Run {id} has no absolute repository path.")))?;
    if common_dir(&Git::new(repo))?.as_path() != common {
        return fail("Candidate belongs to a different repository.");
    }
    if run["branch"] != target {
        return fail("Candidate belongs to a different target branch.");
    }
    Ok((journal, repo.to_path_buf()))
}

fn approved_entry(
    git: &Git,
    home: &Path,
    id: &str,
    target: &str,
    journal: &Journal,
    repo: &Path,
) -> Result<(Value, String)> {
    let events = journal.snapshot()?;
    let mut source = Source::load(home, repo, id)?;
    if source.run["branch"] != target {
        return fail("Candidate belongs to a different target branch.");
    }
    if finished_event(&events, Some(&source.result)).is_none() {
        return fail(format!(
            "Run {id} has no finished result with a closed claim."
        ));
    }
    source.args.allow_owner_check_changes(&events);
    let approved = approved_candidate(&source, git, id)?;
    let candidate_ref = &source.result["candidate"]["ref"];
    if latest(git, id)?.is_none_or(|retained| {
        retained["ref"] != *candidate_ref || retained["commit"] != approved.commit
    }) {
        return fail("The retained candidate has been replaced since approval.");
    }
    let tip = target_tip(git, target)?;
    if !git.test(&[
        "--no-replace-objects",
        "merge-base",
        "--is-ancestor",
        &approved.base,
        &tip,
    ])? {
        return fail("The approved base is no longer an ancestor of the target branch.");
    }
    let entry = json!({
        "runId": id,
        "base": approved.base,
        "commit": approved.commit,
        "tree": approved.tree,
        "candidateRef": candidate_ref,
    });
    Ok((entry, tip))
}

pub(crate) fn status(git: &Git, home: &Path, target: &str) -> Result<Value> {
    let tip = target_tip(git, target)?;
    let queue = Queue::new(home, &common_dir(git)?, target)?.read()?;
    Ok(runner::report(&queue, &tip))
}

struct Queue<'a> {
    dir: PathBuf,
    common: &'a str,
    target: &'a str,
}

impl<'a> Queue<'a> {
    fn new(home: &Path, common: &'a Path, target: &'a str) -> Result<Self> {
        let common = common
            .to_str()
            .ok_or_else(|| GatewayError("The common Git directory is not a UTF-8 path.".into()))?;
        let key = sha256_hex(json!([common, target]).to_string());
        Ok(Self {
            dir: home.join("branch-integrations").join(key),
            common,
            target,
        })
    }

    fn lock(&self) -> Result<LockedQueue<'_, 'a>> {
        fs::create_dir_all(&self.dir)?;
        // Keep the lock file in place. The OS releases the lock on process exit,
        // and every caller opens the same file even while state.json is replaced.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(self.dir.join("lock"))?;
        self.lock_file(file)
    }

    fn lock_existing(&self) -> Result<LockedQueue<'_, 'a>> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.dir.join("lock"));
        match file {
            Ok(file) => self.lock_file(file),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                fail("This branch has no queue to recover.")
            }
            Err(error) => Err(error.into()),
        }
    }

    fn try_lock_existing(&self) -> Result<LockedQueue<'_, 'a>> {
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .open(self.dir.join("lock"))
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return fail("This branch has no queue to recover.");
            }
            Err(error) => return Err(error.into()),
        };
        match file.try_lock() {
            Ok(()) => Ok(LockedQueue {
                queue: self,
                _lock: file,
            }),
            Err(TryLockError::WouldBlock) => fail("The branch integration queue is busy."),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    fn lock_file(&self, file: File) -> Result<LockedQueue<'_, 'a>> {
        file.lock()?;
        Ok(LockedQueue {
            queue: self,
            _lock: file,
        })
    }

    fn read(&self) -> Result<Value> {
        let file = self.dir.join("state.json");
        if !file.try_exists()? {
            return Ok(json!({
                "version": 1, "gitCommonDir": self.common, "target": self.target, "entries": [],
            }));
        }
        let state = read_stored(&file).ok_or_else(|| {
            GatewayError(format!(
                "Cannot read branch integration queue {}.",
                file.display()
            ))
        })?;
        if state["version"] != 1
            || state["gitCommonDir"] != self.common
            || state["target"] != self.target
            || !state["entries"].is_array()
            || state
                .get("ownerDecisions")
                .is_some_and(|decisions| !decisions.is_array())
            || state
                .get("landed")
                .is_some_and(|receipts| !receipts.is_array())
        {
            return fail(format!(
                "Invalid branch integration queue {}.",
                file.display()
            ));
        }
        Ok(state)
    }
}

fn recorded_decision<'a>(state: &'a Value, id: &str) -> Option<&'a Value> {
    // Published admissions and owner resolutions are both terminal for a run.
    state["ownerDecisions"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(
            state["landed"]
                .as_array()
                .into_iter()
                .flatten()
                .flat_map(|receipt| {
                    receipt["batch"]["integrated"]
                        .as_array()
                        .into_iter()
                        .flatten()
                }),
        )
        .find(|decision| decision["entry"]["runId"] == id)
}

struct LockedQueue<'queue, 'scope> {
    queue: &'queue Queue<'scope>,
    _lock: File,
}

impl LockedQueue<'_, '_> {
    fn append(&self, entry: Value) -> Result<Value> {
        let mut state = self.queue.read()?;
        if entry["runId"]
            .as_str()
            .is_some_and(|id| recorded_decision(&state, id).is_some())
        {
            return fail("This run already landed or an owner decision removed it from the queue.");
        }
        let entries = state["entries"]
            .as_array_mut()
            .expect("validated queue entries");
        let (position, already_queued) = if let Some((index, previous)) = entries
            .iter()
            .enumerate()
            .find(|(_, previous)| previous["runId"] == entry["runId"])
        {
            if previous != &entry {
                return fail("This run is already queued with a different approval.");
            }
            (index + 1, true)
        } else {
            entries.push(entry.clone());
            let position = entries.len();
            self.save(&state)?;
            (position, false)
        };
        Ok(json!({
            "status": "queued", "target": self.queue.target, "position": position,
            "alreadyQueued": already_queued, "entry": entry,
        }))
    }

    fn save(&self, state: &Value) -> Result<()> {
        write_json_atomic(&self.queue.dir.join("state.json"), state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrate::{parse, Request};
    use std::{sync::Barrier, thread};
    use zodchi_flow_engine::{boundary::WORKFLOW, checks};

    const TARGET: &str = "refs/heads/main";

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            Self(checks::temp_dir("branch-integration", "queue").unwrap())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            checks::remove(&self.0);
        }
    }

    fn entry(id: &str) -> Value {
        json!({
            "runId": id, "base": "base", "commit": "approved", "tree": "tree",
            "candidateRef": format!("refs/zodchi/candidates/{id}/1"),
        })
    }

    #[test]
    fn parses_enqueue_and_queue_status() {
        let args = ["--enqueue", "run", "--onto", TARGET].map(String::from);
        assert!(matches!(
            parse(&args).unwrap(),
            Request::Enqueue {
                id: "run",
                target: TARGET
            }
        ));
        let args = ["--queue-status", TARGET].map(String::from);
        assert!(matches!(
            parse(&args).unwrap(),
            Request::QueueStatus { target: TARGET }
        ));
        let args = ["--enqueue", "run", "--onto", TARGET, "--check", "build"].map(String::from);
        assert!(parse(&args).is_err());
    }

    #[test]
    fn reopening_preserves_order_and_rejects_different_approvals() {
        let home = Fixture::new();
        let common = home.0.join("repo.git");
        let queue = Queue::new(&home.0, &common, TARGET).unwrap();
        let first = entry("first");
        let second = entry("second");
        {
            let locked = queue.lock().unwrap();
            assert_eq!(locked.append(first.clone()).unwrap()["position"], 1);
            let mut state = queue.read().unwrap();
            state["batch"] = json!({ "status": "green", "landed": false });
            write_json_atomic(&queue.dir.join("state.json"), &state).unwrap();
            assert_eq!(locked.append(second.clone()).unwrap()["position"], 2);
        }

        let reopened = Queue::new(&home.0, &common, TARGET).unwrap();
        let before = reopened.read().unwrap();
        assert_eq!(before["entries"], json!([first, second]));
        assert_eq!(
            before["batch"],
            json!({ "status": "green", "landed": false })
        );
        let locked = reopened.lock().unwrap();
        let retry = locked.append(first.clone()).unwrap();
        assert_eq!(retry["alreadyQueued"], true);
        assert_eq!(retry["position"], 1);
        for field in ["base", "commit", "tree", "candidateRef"] {
            let mut changed = first.clone();
            changed[field] = json!("replacement");
            assert!(locked.append(changed).is_err());
        }
        assert_eq!(reopened.read().unwrap(), before);
    }

    #[test]
    fn concurrent_appends_keep_unique_positions() {
        let home = Fixture::new();
        let common = home.0.join("repo.git");
        let queue = Queue::new(&home.0, &common, TARGET).unwrap();
        let start = Barrier::new(8);
        let receipts = thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let (queue, start) = (&queue, &start);
                    scope.spawn(move || {
                        let job = entry(&format!("run-{}", i % 4));
                        start.wait();
                        queue.lock().unwrap().append(job).unwrap()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let state = queue.read().unwrap();
        let entries = state["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(
            receipts
                .iter()
                .filter(|receipt| receipt["alreadyQueued"] == false)
                .count(),
            4
        );
        for receipt in receipts {
            let position = receipt["position"].as_u64().unwrap() as usize;
            assert_eq!(entries[position - 1], receipt["entry"]);
        }
    }

    #[test]
    fn admission_binds_the_finished_package_to_its_local_branch_and_latest_candidate() {
        let home = Fixture::new();
        let repo = home.0.join("project");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--initial-branch=main"])
            .unwrap();
        let commit_tree = |tree: &str, parent: Option<&str>| {
            let mut args = vec![
                "-c",
                "user.name=Flow",
                "-c",
                "user.email=flow@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                tree,
                "-m",
                "fixture",
            ];
            if let Some(parent) = parent {
                args.extend(["-p", parent]);
            }
            git.run(&args).unwrap().trim().to_owned()
        };
        let empty_tree = git.run(&["write-tree"]).unwrap();
        let base = commit_tree(empty_tree.trim(), None);
        git.run(&["update-ref", TARGET, &base]).unwrap();
        let other = "refs/heads/other";
        git.run(&["update-ref", other, &base]).unwrap();
        fs::write(repo.join("code.txt"), "candidate\n").unwrap();
        git.run(&["add", "--", "code.txt"]).unwrap();
        let tree = git.run(&["write-tree"]).unwrap().trim().to_owned();
        let commit = commit_tree(&tree, Some(&base));
        let reference = "refs/zodchi/candidates/package/1";
        git.run(&["update-ref", reference, &commit]).unwrap();
        let brief = "Change code.txt.\n";
        let mut journal = Journal::create(&home.0, "package", &json!({
            "runId": "package", "workflow": WORKFLOW, "repo": repo, "branch": TARGET, "base": base,
            "inputs": {
                "briefSha256": sha256_hex(brief),
                "args": { "label": "package", "brief": "brief.md", "isolated": true, "files": ["code.txt"] },
            },
        })).unwrap();
        journal.write_text("brief.md", brief).unwrap();
        journal
            .write_value(
                "result.json",
                &json!({
                    "runId": "package", "approved": true, "verdict": "approved",
                    "candidate": { "ref": reference, "commit": commit, "tree": tree, "round": 1 },
                }),
            )
            .unwrap();
        journal
            .append(json!({ "kind": "finished", "verdict": "approved" }))
            .unwrap();

        assert!(enqueue(&git, &home.0, "package", other).is_err());
        assert!(enqueue(&git, &home.0, "package", "refs/heads/main^{commit}").is_err());
        assert_eq!(status(&git, &home.0, other).unwrap()["status"], "empty");
        let queued = enqueue(&git, &home.0, "package", TARGET).unwrap();
        assert_eq!(queued["entry"]["commit"], commit);
        assert_eq!(queued["entry"]["base"], base);
        assert_eq!(git.rev(TARGET).unwrap(), base);
        let before = status(&git, &home.0, TARGET).unwrap();

        let linked = home.0.join("linked");
        git.run(&[
            "worktree",
            "add",
            "--detach",
            linked.to_str().unwrap(),
            &base,
        ])
        .unwrap();
        let linked_git = Git::new(&linked);
        assert_eq!(status(&linked_git, &home.0, TARGET).unwrap(), before);
        assert_eq!(
            enqueue(&linked_git, &home.0, "package", TARGET).unwrap()["alreadyQueued"],
            true
        );

        let clone = home.0.join("clone");
        Git::new(&home.0)
            .run(&[
                "clone",
                "--quiet",
                "--no-local",
                repo.to_str().unwrap(),
                clone.to_str().unwrap(),
            ])
            .unwrap();
        let clone_git = Git::new(&clone);
        assert!(enqueue(&clone_git, &home.0, "package", TARGET).is_err());
        assert_eq!(
            status(&clone_git, &home.0, TARGET).unwrap()["status"],
            "empty"
        );

        git.run(&["update-ref", "refs/zodchi/candidates/package/2", &commit])
            .unwrap();
        assert!(enqueue(&git, &home.0, "package", TARGET).is_err());
        assert_eq!(status(&git, &home.0, TARGET).unwrap(), before);
    }
}
