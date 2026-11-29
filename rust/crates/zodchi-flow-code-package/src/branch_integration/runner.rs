//! Consume one admission at a time while the branch queue lock is held.

use super::{common_dir, direct_commit, target_tip, LockedQueue, Queue};
use crate::integrate::{field, TreeChecks};
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use zodchi_core::util::{fail, GatewayError, Result};
use zodchi_flow_engine::{
    args,
    boundary::cut,
    checks::{self, CheckOutcome, ProjectPaths},
    git::Git,
    journal::Journal,
    verify::{self, levels},
};

const PRIVATE_PREFIX: &str = "refs/zodchi/branch-integration/";

pub(super) fn report(state: &Value, target_tip: &str) -> Value {
    let batch = &state["batch"];
    let status = if let Some(reason) = target_drift(state, target_tip) {
        return json!({ "status": "blocked", "reason": reason, "queue": state });
    } else if let Some(status) = batch["hold"]["status"].as_str() {
        return json!({ "status": status, "reason": batch["hold"]["reason"], "queue": state });
    } else if !batch["pending"].is_null() {
        "pending"
    } else if state["entries"].as_array().is_some_and(Vec::is_empty) {
        "empty"
    } else if batch["integrated"]
        .as_array()
        .zip(state["entries"].as_array())
        .is_some_and(|(done, entries)| done.len() == entries.len())
    {
        let tip = batch["integrated"]
            .as_array()
            .and_then(|done| done.last())
            .map(|last| &last["commit"]);
        return json!({ "status": "green", "tip": tip, "queue": state });
    } else {
        "queued"
    };
    json!({ "status": status, "queue": state })
}

pub(super) fn target_drift(state: &Value, tip: &str) -> Option<String> {
    let base = state["batch"]["base"].as_str()?;
    (base != tip).then(|| {
        format!(
            "Target {} moved from {base} to {tip}; the branch queue is held.",
            state["target"].as_str().unwrap_or_default(),
        )
    })
}

pub(crate) fn drain(git: &Git, home: &Path, target: &str) -> Result<Value> {
    let common = common_dir(git)?;
    target_tip(git, target)?;
    let queue = Queue::new(home, &common, target)?;
    let locked = queue.lock()?;
    let tip = target_tip(git, target)?;
    let mut state = queue.read()?;
    if target_drift(&state, &tip).is_some() {
        return Ok(report(&state, &tip));
    }
    if state["entries"].as_array().is_some_and(Vec::is_empty) && state["batch"].is_null() {
        return Ok(report(&state, &tip));
    }
    if state["batch"].is_null() {
        state["batch"] = json!({
            "base": tip,
            "reference": format!("{PRIVATE_PREFIX}{:032x}", rand::random::<u128>()),
            "integrated": [], "pending": null, "hold": null,
        });
    }
    let batch = &state["batch"];
    let base = field(batch, "base")?.to_owned();
    let reference = field(batch, "reference")?.to_owned();
    if !reference
        .strip_prefix(PRIVATE_PREFIX)
        .is_some_and(|suffix| hex(suffix, 32))
        || !oid(&base)
    {
        return fail("Invalid branch integration epoch.");
    }
    let done = batch["integrated"]
        .as_array()
        .ok_or_else(|| GatewayError("Invalid branch integration history.".into()))?;
    let entries = state["entries"]
        .as_array()
        .expect("validated queue entries");
    if done.len() > entries.len()
        || !done
            .iter()
            .zip(entries)
            .all(|(intent, entry)| intent["entry"] == *entry)
    {
        return fail("Branch integration history does not match the admitted FIFO.");
    }
    let expected = done
        .last()
        .map(|last| field(last, "commit"))
        .transpose()?
        .map(str::to_owned);
    let parent = expected.as_deref().unwrap_or(&base);
    let live = direct_commit(git, &reference)?;
    let pending = &batch["pending"];
    let already_moved = live.is_some()
        && pending["receipt"]["ok"] == true
        && live.as_deref() == pending["commit"].as_str();
    if live != expected && !already_moved {
        return fail("The private integration ref differs from the recorded green tip.");
    }
    if !batch["hold"].is_null() {
        return Ok(report(&state, &tip));
    }
    let Some(entry) = entries.get(done.len()).cloned() else {
        if !pending.is_null() {
            return fail("The pending integration has no matching queue entry.");
        }
        return Ok(report(&state, &tip));
    };

    if pending.is_null() {
        let Some(tree) = merge_tree(git, parent, &entry)? else {
            state["batch"]["hold"] = json!({
                "status": "blocked", "reason": "The candidate conflicts with the current queue tip.",
                "entry": entry, "parent": parent,
            });
            locked.save(&state)?;
            return Ok(report(&state, &tip));
        };
        let candidate = field(&entry, "commit")?;
        let candidate_base = field(&entry, "base")?;
        let commit = if parent == candidate_base {
            candidate.to_owned()
        } else if candidate == candidate_base {
            parent.to_owned()
        } else {
            git.copy_commit(
                candidate,
                candidate_base,
                field(&entry, "tree")?,
                parent,
                &tree,
            )?
        };
        let (_, run) = Journal::open(home, field(&entry, "runId")?)?;
        let paths = ProjectPaths::new(home, git)?;
        let plan = QueueChecks::load(git, &paths, &run, &base, &tree)?;
        state["batch"]["pending"] = json!({
            "entry": entry, "parent": parent, "commit": commit, "tree": tree,
            "step": format!("branch-integration-check-{:032x}", rand::random::<u128>()),
            "plan": plan.pin(), "receipt": null,
        });
        locked.save(&state)?;
        cut("branch integration intent");
    }

    consume(
        git,
        home,
        &locked,
        &mut state,
        &entry,
        expected.as_deref(),
        live.as_deref(),
    )
}

fn consume(
    git: &Git,
    home: &Path,
    locked: &LockedQueue<'_, '_>,
    state: &mut Value,
    entry: &Value,
    expected: Option<&str>,
    live: Option<&str>,
) -> Result<Value> {
    let batch = &state["batch"];
    let base = field(batch, "base")?.to_owned();
    let parent = expected.unwrap_or(&base);
    let reference = field(batch, "reference")?.to_owned();
    let target = locked.queue.target;
    let mut pending = batch["pending"].clone();
    let tree = field(&pending, "tree")?.to_owned();
    let commit = field(&pending, "commit")?.to_owned();
    let step = field(&pending, "step")?;
    if pending["entry"] != *entry
        || pending["parent"] != parent
        || !step
            .strip_prefix("branch-integration-check-")
            .is_some_and(|suffix| hex(suffix, 32))
        || !oid(&commit)
        || !oid(&tree)
        || !oid(parent)
        || object_id(git, &format!("{commit}^{{tree}}"))? != tree
        || (commit != parent && object_id(git, &format!("{commit}^1"))? != parent)
    {
        return fail(
            "The pending integration does not match the admitted entry, tree and green parent.",
        );
    }
    let tip = target_tip(git, target)?;
    if tip != base {
        return Ok(report(state, &tip));
    }
    if pending["receipt"].is_null() {
        let (mut journal, run) = Journal::open(home, field(entry, "runId")?)?;
        let _run_lock = journal.lock()?;
        journal.load()?;
        let paths = ProjectPaths::new(home, git)?;
        let plan = QueueChecks::load(git, &paths, &run, &base, &tree)?;
        if pending["plan"] != plan.pin() {
            return fail("The pinned branch integration check plan no longer matches the trusted target policy.");
        }
        let checks = TreeChecks {
            paths: &paths,
            plan: &plan.settings,
            commands: (plan.source, &plan.commands),
            limit: Duration::from_secs_f64(plan.timeout * 60.0),
        };
        // Keep the same step and attempt across cuts. CheckBatch replays durable
        // results and refuses a start without a matching result.
        let (checkout, evidence) = match checks.run(home, git, &mut journal, step, &tree, 1)? {
            CheckOutcome::Finished { checkout, evidence } => (checkout, evidence),
            CheckOutcome::Unknown(why) => {
                state["batch"]["hold"] = json!({
                    "status": "blocked", "reason": format!("Integration check outcome is unknown: {why}"),
                });
                locked.save(state)?;
                return Ok(report(state, &tip));
            }
        };
        pending["receipt"] = json!({
            "ok": checks::passed(&evidence), "tree": tree, "checkout": checkout, "evidence": evidence,
        });
        state["batch"]["pending"] = pending.clone();
        locked.save(state)?;
        cut("branch integration receipt");
    }

    if !receipt_matches(&pending, &tree) {
        return fail("The integration receipt does not match the pinned checks and exact tree.");
    }
    let tip = target_tip(git, target)?;
    if tip != base {
        return Ok(report(state, &tip));
    }
    if pending["receipt"]["ok"] != true {
        state["batch"]["hold"] = json!({
            "status": "red", "reason": "Integration checks failed.",
        });
        locked.save(state)?;
        return Ok(report(state, &tip));
    }

    // Verify the settled public target in the same transaction as the private
    // CAS, including when reconciling a cut after the private ref already moved.
    let absent = "0".repeat(base.len());
    let action = if live == Some(commit.as_str()) {
        format!("verify {reference} {commit}")
    } else {
        let old = expected.unwrap_or(&absent);
        format!("update {reference} {commit} {old}")
    };
    let transaction =
        format!("option no-deref\nverify {target} {base}\noption no-deref\n{action}\n");
    git.run_env(
        &["update-ref", "-m", "zodchi: check branch queue", "--stdin"],
        &[],
        Some(transaction.as_bytes()),
    )?;
    cut("branch integration ref");
    state["batch"]["integrated"]
        .as_array_mut()
        .expect("validated history")
        .push(pending);
    state["batch"]["pending"] = Value::Null;
    locked.save(state)?;
    Ok(json!({ "status": "green", "tip": commit, "queue": state }))
}

fn hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn oid(value: &str) -> bool {
    hex(value, 40) || hex(value, 64)
}

fn object_id(git: &Git, expression: &str) -> Result<String> {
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

fn merge_tree(git: &Git, parent: &str, entry: &Value) -> Result<Option<String>> {
    let base = field(entry, "base")?;
    let commit = field(entry, "commit")?;
    let tree = field(entry, "tree")?;
    if ![parent, base, commit, tree].into_iter().all(oid)
        || object_id(git, &format!("{commit}^{{tree}}"))? != tree
        || (commit != base && object_id(git, &format!("{commit}^1"))? != base)
        || !git.test(&[
            "--no-replace-objects",
            "merge-base",
            "--is-ancestor",
            base,
            parent,
        ])?
    {
        return fail("The admitted candidate objects do not match the recorded tree and base.");
    }
    if parent == base {
        return Ok(Some(tree.to_owned()));
    }
    let merge_base = format!("--merge-base={base}");
    let output = git.output(
        &[
            "--no-replace-objects",
            "merge-tree",
            "--write-tree",
            "--no-messages",
            &merge_base,
            parent,
            commit,
        ],
        &[],
        None,
    )?;
    match output.status.code() {
        Some(0) => {
            let merged = String::from_utf8_lossy(&output.stdout);
            let merged = merged.trim();
            if !oid(merged) || object_id(git, &format!("{merged}^{{tree}}"))? != merged {
                return fail("Git did not return an exact merged tree.");
            }
            Ok(Some(merged.to_owned()))
        }
        Some(1) => Ok(None),
        _ => fail(format!(
            "Git could not merge the admitted candidate: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

struct QueueChecks {
    settings: verify::Plan,
    selection: Value,
    source: &'static str,
    commands: Vec<String>,
    timeout: f64,
}

impl QueueChecks {
    fn load(git: &Git, paths: &ProjectPaths, run: &Value, base: &str, tree: &str) -> Result<Self> {
        let mut raw = run["inputs"]["args"].clone();
        raw["repo"] = run["repo"].clone();
        let mut args = args::parse(&raw).map_err(GatewayError)?;
        // The settled target chooses integration commands for the entire epoch.
        // Package verification overrides apply only to that package's own run.
        args.setup.clear();
        args.checks.clear();
        args.verify.clear();
        let (settings, selection, source, commands) = if let Some((policy, settings)) =
            levels::Policy::admit(git, base, base, &args, paths)?
        {
            let selection = policy.select(git, tree)?;
            let commands = policy.replay(tree, &selection)?;
            (settings, selection, levels::INTEGRATION_SOURCE, commands)
        } else {
            let settings = verify::Plan::load(git, base, &args, paths)?;
            let source = settings.check_source;
            let commands = settings.checks.clone();
            (settings, Value::Null, source, commands)
        };
        if commands.is_empty() {
            return fail("No trusted integration checks are configured on the target.");
        }
        Ok(Self {
            settings,
            selection,
            source,
            commands,
            timeout: args.check_timeout_min,
        })
    }

    fn pin(&self) -> Value {
        json!({
            "settings": self.settings.to_json(), "selection": self.selection, "source": self.source,
            "commands": self.commands, "timeoutMinutes": self.timeout,
        })
    }
}

fn receipt_matches(intent: &Value, tree: &str) -> bool {
    let receipt = &intent["receipt"];
    let plan = &intent["plan"];
    let Some((evidence, commands)) = receipt["evidence"]
        .as_array()
        .zip(plan["commands"].as_array())
    else {
        return false;
    };
    receipt["tree"] == tree
        && !commands.is_empty()
        && evidence.len() == commands.len()
        && plan["source"].is_string()
        && evidence.iter().zip(commands).all(|(result, command)| {
            result["command"] == *command
                && result["source"] == plan["source"]
                && result.get("exitCode").is_some()
        })
        && receipt["ok"] == checks::passed(evidence)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrate::{integrate_request, parse};
    use std::{fs, path::PathBuf};
    use zodchi_core::util::sha256_hex;
    use zodchi_flow_engine::boundary::WORKFLOW;

    const TARGET: &str = "refs/heads/main";

    // Exercise real locking inside a disposable slot even under an outer flow verify.
    fn ran_in_child() -> bool {
        let current = std::thread::current();
        let test = current.name().expect("named Rust test");
        const CHILD: &str = "ZODCHI_BRANCH_DRAIN_TEST";
        if std::env::var(CHILD).as_deref() == Ok(test) {
            return false;
        }
        let slot = checks::temp_dir("branch-integration", "fixture-slot").unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, test)
            .env("ZODCHI_CHECK_SLOT_DIR", &slot)
            .output();
        checks::remove(&slot);
        let output = result.unwrap();
        assert!(output.status.success(), "{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        true
    }
    const ORIGINAL: &str = "top\n1\n2\n3\n4\n5\n6\n7\nbottom\n";

    struct Fixture {
        root: PathBuf,
        git: Git,
        base: String,
    }

    impl Fixture {
        fn new(command: &str) -> Self {
            let root = checks::temp_dir("branch-integration", "drain").unwrap();
            let repo = root.join("repo");
            fs::create_dir_all(repo.join(".zodchi")).unwrap();
            let git = Git::new(&repo);
            git.run(&["init", "--quiet", "--initial-branch=main"])
                .unwrap();
            fs::write(repo.join(".zodchi/verify.json"), json!({
                "levels": {
                    "version": 1, "package": ["exit 98"],
                    "integration": {
                        "areas": [{
                            "paths": ["code.txt"], "cargo": [], "e2e": ["fixture-area"],
                            "commands": [command],
                        }],
                        "fallback": { "cargo": [], "e2e": ["fixture-fallback"], "commands": ["exit 99"] },
                    },
                    "release": { "run": "ci" },
                },
            }).to_string()).unwrap();
            let base = Self::commit(&git, ORIGINAL, None).0;
            git.run(&["update-ref", TARGET, &base]).unwrap();
            Self { root, git, base }
        }

        fn commit(git: &Git, contents: &str, parent: Option<&str>) -> (String, String) {
            fs::write(git.root.join("code.txt"), contents).unwrap();
            git.run(&["add", "--", ".zodchi/verify.json", "code.txt"])
                .unwrap();
            let tree = git.run(&["write-tree"]).unwrap().trim().to_owned();
            let mut args = vec![
                "-c",
                "user.name=Flow",
                "-c",
                "user.email=flow@localhost",
                "-c",
                "commit.gpgsign=false",
                "commit-tree",
                &tree,
                "-m",
                "fixture",
            ];
            if let Some(parent) = parent {
                args.extend(["-p", parent]);
            }
            (git.run(&args).unwrap().trim().to_owned(), tree)
        }

        fn enqueue(&self, id: &str, contents: &str) -> Value {
            let (commit, tree) = Self::commit(&self.git, contents, Some(&self.base));
            let reference = format!("refs/zodchi/candidates/{id}/1");
            self.git.run(&["update-ref", &reference, &commit]).unwrap();
            let brief = "Change code.txt.\n";
            let mut journal = Journal::create(
                &self.root,
                id,
                &json!({
                    "runId": id, "workflow": WORKFLOW, "repo": self.git.root, "branch": TARGET,
                    "base": self.base, "inputs": { "briefSha256": sha256_hex(brief), "args": {
                        "label": id, "brief": "brief.md", "isolated": true, "files": ["code.txt"],
                        "checkTimeoutMin": 0.2,
                    }},
                }),
            )
            .unwrap();
            journal.write_text("brief.md", brief).unwrap();
            journal.write_value("result.json", &json!({
                "runId": id, "approved": true, "verdict": "approved",
                "candidate": { "ref": reference, "commit": commit, "tree": tree, "round": 1 },
            })).unwrap();
            journal
                .append(json!({ "kind": "finished", "verdict": "approved" }))
                .unwrap();
            super::super::enqueue(&self.git, &self.root, id, TARGET).unwrap()
        }

        fn drain(&self) -> Value {
            let input = ["--drain", TARGET].map(String::from);
            integrate_request(
                &Git::new(&self.git.root),
                &self.root,
                parse(&input).unwrap(),
            )
            .unwrap()
        }

        fn events(&self, id: &str) -> Vec<Value> {
            Journal::open(&self.root, id).unwrap().0.snapshot().unwrap()
        }

        fn starts(&self, id: &str) -> usize {
            self.events(id)
                .iter()
                .filter(|event| event["kind"] == "check started")
                .count()
        }

        fn save(&self, state: &Value) {
            let common = common_dir(&self.git).unwrap();
            let queue = Queue::new(&self.root, &common, TARGET).unwrap();
            queue.lock().unwrap().save(state).unwrap();
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            checks::remove(&self.root);
        }
    }

    #[test]
    fn drains_independent_hunks_in_order_and_appends_to_the_same_epoch() {
        if ran_in_child() {
            return;
        }
        let f = Fixture::new("grep -q '^TOP' code.txt && ! grep -q '^FAIL' code.txt");
        assert_eq!(f.drain()["status"], "empty");
        f.enqueue("first", &ORIGINAL.replace("top", "TOP"));
        let first = f.drain();
        assert_eq!(first["status"], "green");
        assert_eq!(f.drain(), first);
        assert_eq!(
            f.enqueue("second", &ORIGINAL.replace("bottom", "BOTTOM"))["position"],
            2
        );
        let working_policy = f.git.root.join(".zodchi/verify.json");
        fs::write(&working_policy, "working-tree edit").unwrap();
        let second = f.drain();
        assert_eq!(second["status"], "green");
        let batch = &second["queue"]["batch"];
        assert_eq!(batch["reference"], first["queue"]["batch"]["reference"]);
        assert_eq!(batch["base"], f.base);
        let reference = batch["reference"].as_str().unwrap();
        let green = direct_commit(&f.git, reference).unwrap().unwrap();
        let merged = f.git.show(&green, "code.txt").unwrap().unwrap();
        assert_eq!(
            String::from_utf8(merged).unwrap(),
            ORIGINAL.replace("top", "TOP").replace("bottom", "BOTTOM")
        );
        assert_eq!(
            batch["integrated"][1]["receipt"]["tree"],
            f.git.rev(&format!("{green}^{{tree}}")).unwrap()
        );
        assert_eq!(
            batch["integrated"][1]["plan"]["selection"]["e2e"],
            json!(["fixture-area"])
        );
        assert_eq!(
            batch["integrated"][1]["receipt"]["evidence"][0]["source"],
            levels::INTEGRATION_SOURCE
        );
        assert_eq!(f.git.rev(TARGET).unwrap(), f.base);
        assert_eq!(
            fs::read_to_string(working_policy).unwrap(),
            "working-tree edit"
        );
        assert_eq!(f.drain(), second);
        assert_eq!((f.starts("first"), f.starts("second")), (1, 1));
    }

    #[test]
    fn red_holds_the_queue_without_advancing_the_last_green_tip() {
        if ran_in_child() {
            return;
        }
        let f = Fixture::new("! grep -q '^FAIL' code.txt");
        f.enqueue("green", &ORIGINAL.replace("top", "TOP"));
        f.enqueue("red", &ORIGINAL.replace("bottom", "FAIL"));
        f.enqueue("later", &ORIGINAL.replace("7", "seven"));
        let green = f.drain();
        let reference = green["queue"]["batch"]["reference"].as_str().unwrap();
        let before = f.git.rev(reference).unwrap();
        let red = f.drain();
        assert_eq!(red["status"], "red");
        assert_eq!(red["queue"]["batch"]["pending"]["receipt"]["ok"], false);
        assert_eq!(f.drain(), red);
        assert_eq!(f.git.rev(reference).unwrap(), before);
        assert_eq!(f.git.rev(TARGET).unwrap(), f.base);
        assert_eq!((f.starts("red"), f.starts("later")), (1, 0));
    }

    #[test]
    fn a_real_merge_conflict_holds_before_running_any_check() {
        if ran_in_child() {
            return;
        }
        let f = Fixture::new("true");
        f.enqueue("first", &ORIGINAL.replace("top", "TOP"));
        f.enqueue("conflict", &ORIGINAL.replace("top", "different"));
        let green = f.drain();
        let conflict = f.drain();
        assert_eq!(conflict["status"], "blocked");
        assert!(conflict["reason"].as_str().unwrap().contains("conflicts"));
        assert_eq!(f.drain(), conflict);
        assert_eq!(f.starts("conflict"), 0);
        let reference = green["queue"]["batch"]["reference"].as_str().unwrap();
        assert_eq!(
            f.git.rev(reference).unwrap(),
            green["tip"].as_str().unwrap()
        );
    }

    #[test]
    fn restart_recovers_check_results_and_an_already_moved_ref() {
        if ran_in_child() {
            return;
        }
        let f = Fixture::new("grep -q '^TOP' code.txt");
        f.enqueue("first", &ORIGINAL.replace("top", "TOP"));
        let green = f.drain();
        let mut state = green["queue"].clone();
        let reference = state["batch"]["reference"].as_str().unwrap().to_owned();
        let intent = state["batch"]["integrated"]
            .as_array_mut()
            .unwrap()
            .pop()
            .unwrap();
        let commit = intent["commit"].as_str().unwrap();

        // Cut after the last command receipt and before the aggregate receipt.
        f.git
            .run(&["update-ref", "-d", &reference, commit])
            .unwrap();
        state["batch"]["pending"] = intent.clone();
        state["batch"]["pending"]["receipt"] = Value::Null;
        f.save(&state);
        let recovered = f.drain();
        assert_eq!(recovered["status"], "green");
        assert_eq!(f.git.rev(&reference).unwrap(), commit);

        // Cut after CAS and before the queue records the completed entry.
        state["batch"]["pending"] = intent;
        f.save(&state);
        assert_eq!(f.drain(), green);
        assert_eq!(f.starts("first"), 1);
    }

    #[test]
    fn restart_holds_an_unmatched_check_start_without_running_it_again() {
        if ran_in_child() {
            return;
        }
        let f = Fixture::new("true");
        f.enqueue("first", &ORIGINAL.replace("top", "TOP"));
        let green = f.drain();
        let mut state = green["queue"].clone();
        let reference = state["batch"]["reference"].as_str().unwrap().to_owned();
        let mut intent = state["batch"]["integrated"]
            .as_array_mut()
            .unwrap()
            .pop()
            .unwrap();
        f.git
            .run(&[
                "update-ref",
                "-d",
                &reference,
                intent["commit"].as_str().unwrap(),
            ])
            .unwrap();
        // Reproduce a command with a durable start and only a process-reaped
        // record. There is no command result for this step.
        let step = "branch-integration-check-00000000000000000000000000000000";
        intent["step"] = json!(step);
        intent["receipt"] = Value::Null;
        let (mut journal, _) = Journal::open(&f.root, "first").unwrap();
        let lock = journal.lock().unwrap();
        journal.load().unwrap();
        journal
            .append(json!({
                "kind": "check started", "step": step, "attempt": 1, "tree": intent["tree"],
                "commandIndex": 1, "pid": 7,
            }))
            .unwrap();
        journal
            .append(json!({
                "kind": "check ended", "step": step, "attempt": 1, "pid": 7, "reaped": "absent",
            }))
            .unwrap();
        drop(lock);
        state["batch"]["pending"] = intent;
        f.save(&state);
        let held = f.drain();
        assert_eq!(held["status"], "blocked");
        assert!(held["reason"]
            .as_str()
            .unwrap()
            .contains("outcome is unknown"));
        assert_eq!(f.drain(), held);
        assert_eq!(f.starts("first"), 2);
        assert_eq!(direct_commit(&f.git, &reference).unwrap(), None);
    }

    #[test]
    fn target_drift_holds_an_unlanded_epoch_and_its_remaining_entries() {
        if ran_in_child() {
            return;
        }
        let f = Fixture::new("true");
        f.enqueue("first", &ORIGINAL.replace("top", "TOP"));
        f.enqueue("later", &ORIGINAL.replace("bottom", "BOTTOM"));
        let green = f.drain();
        let external = Fixture::commit(&f.git, &ORIGINAL.replace("1", "one"), Some(&f.base)).0;
        f.git
            .run(&["update-ref", TARGET, &external, &f.base])
            .unwrap();
        let held = f.drain();
        assert_eq!(held["status"], "blocked");
        assert_eq!(held["queue"], green["queue"]);
        let reference = green["queue"]["batch"]["reference"].as_str().unwrap();
        assert_eq!(
            f.git.rev(reference).unwrap(),
            green["tip"].as_str().unwrap()
        );
        assert_eq!(f.git.rev(TARGET).unwrap(), external);
        assert_eq!(f.starts("later"), 0);
    }
}
