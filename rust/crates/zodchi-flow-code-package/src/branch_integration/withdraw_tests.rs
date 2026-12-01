use super::{common_dir, runner::new_batch, withdraw::decide_withdrawal, Queue};
use crate::{
    automatic_branch::Scope,
    integrate::{integrate_request, parse, Request},
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc,
    thread,
    time::Duration,
};
use zodchi_core::util::{sha256_hex, Result};
use zodchi_flow_engine::{
    boundary::{CUT_EXIT, WORKFLOW},
    checks,
    git::Git,
    journal::{new_run_id, Journal},
};

const TARGET: &str = "refs/heads/main";
const REASON: &str = "Keep this lab run out of the release";
const AT: &str = "2026-01-01T00:00:00Z";
const BASE: &str = "1111111111111111111111111111111111111111";
const GREEN: &str = "2222222222222222222222222222222222222222";
const ORIGINAL: &str = "top\n1\n2\n3\n4\n5\n6\n7\nbottom\n";
const SCENARIO: &str = "ZODCHI_WITHDRAW_DRAIN_SCENARIO";
const CUT_ROOT: &str = "ZODCHI_WITHDRAW_CUT_ROOT";

fn entry(id: &str) -> Value {
    json!({
        "runId": id, "base": BASE, "commit": GREEN, "tree": BASE,
        "candidateRef": format!("refs/zodchi/candidates/{id}/1"),
    })
}

fn state(ids: &[&str]) -> Value {
    let entries: Vec<_> = ids.iter().map(|&id| entry(id)).collect();
    json!({"version": 1, "gitCommonDir": "fixture", "target": TARGET, "entries": entries})
}

fn with_prefix() -> Value {
    let mut queue = state(&["prefix", "head", "lab", "tail"]);
    queue["batch"] = new_batch(BASE);
    queue["batch"]["integrated"] = json!([{"entry": entry("prefix"), "commit": GREEN}]);
    queue
}

#[test]
fn parses_only_the_withdraw_form() {
    let args = ["--withdraw", "lab", "--onto", TARGET, "--reason", REASON].map(String::from);
    assert!(matches!(
        parse(&args).unwrap(),
        Request::Withdraw {
            id: "lab",
            target: TARGET,
            reason: REASON
        }
    ));
    assert!(parse(&args[..4]).is_err());
    let mut extra = args.to_vec();
    extra.push("--check".into());
    extra.push("build".into());
    assert!(parse(&extra).is_err());
    let bad_id = ["--withdraw", "../lab", "--onto", TARGET, "--reason", REASON].map(String::from);
    assert!(parse(&bad_id).is_err());
}

#[test]
fn settled_holds_belong_only_to_the_head() {
    for status in ["red", "blocked"] {
        let mut before = with_prefix();
        if status == "red" {
            before["batch"]["hold"] = json!({"status": status, "reason": "Checks failed"});
            // This is a structural fixture. The command separately verifies the
            // Git objects and the pinned check evidence for a settled red head.
            before["batch"]["pending"] = json!({
                "entry": entry("head"), "parent": GREEN, "receipt": {"ok": false},
            });
        } else {
            before["batch"]["hold"] = json!({
                "status": status, "reason": "Conflict", "entry": entry("head"), "parent": GREEN,
            });
        }

        for (id, index, held_head) in [("head", 1, true), ("lab", 2, false)] {
            let (after, record) = decide_withdrawal(&before, id, REASON, AT).unwrap();
            let after = after.unwrap();
            let mut expected = before.clone();
            expected["entries"].as_array_mut().unwrap().remove(index);
            let record_expected = json!({
                "action": "withdraw", "reason": REASON, "at": AT, "position": index + 1,
                "entry": entry(id),
                "parent": if held_head { json!(GREEN) } else { Value::Null },
                "hold": if held_head { before["batch"]["hold"].clone() } else { Value::Null },
                "pending": if held_head { before["batch"]["pending"].clone() } else { Value::Null },
                "replacement": null,
            });
            if held_head {
                expected["batch"]["hold"] = Value::Null;
                expected["batch"]["pending"] = Value::Null;
            }
            expected["ownerDecisions"] = json!([record_expected]);
            assert_eq!(record, record_expected);
            assert_eq!(after, expected);
            assert_eq!(
                decide_withdrawal(&after, id, REASON, "later").unwrap(),
                (None, record)
            );
            assert!(decide_withdrawal(&after, id, "Different reason", AT).is_err());
        }
    }
}

#[test]
fn refuses_unsettled_or_nonwithdrawable_entries() {
    let queue = with_prefix();
    let err = decide_withdrawal(&queue, "prefix", REASON, AT).unwrap_err();
    assert!(err.0.contains("zodchi flow land"), "{}", err.0);
    assert!(decide_withdrawal(&queue, "missing", REASON, AT).is_err());
    assert!(decide_withdrawal(&queue, "lab", " \t", AT).is_err());

    for (pending, hold) in [
        (json!({"receipt": null}), Value::Null),
        (json!({"receipt": {"ok": true}}), Value::Null),
        (json!({"receipt": {"ok": false}}), Value::Null),
        (
            json!({"receipt": null}),
            json!({"status": "blocked", "reason": "Unknown outcome"}),
        ),
        (
            Value::Null,
            json!({"status": "blocked", "entry": entry("tail"), "parent": GREEN}),
        ),
    ] {
        let mut unsettled = queue.clone();
        unsettled["batch"]["pending"] = pending;
        unsettled["batch"]["hold"] = hold;
        assert!(decide_withdrawal(&unsettled, "lab", REASON, AT).is_err());
    }
    let mut landing = queue.clone();
    landing["landIntent"] = json!({"commit": GREEN});
    assert!(decide_withdrawal(&landing, "lab", REASON, AT).is_err());

    let mut terminal = state(&[]);
    terminal["ownerDecisions"] = json!([{
        "action": "skip", "reason": REASON, "entry": entry("skipped"),
    }]);
    terminal["landed"] = json!([{
        "batch": {"integrated": [{"entry": entry("published"), "commit": GREEN}]},
    }]);
    assert!(decide_withdrawal(&terminal, "skipped", REASON, AT).is_err());
    assert!(decide_withdrawal(&terminal, "published", REASON, AT).is_err());
}

#[test]
fn withdrawing_the_only_held_entry_clears_the_empty_epoch() {
    let mut queue = state(&["head"]);
    queue["batch"] = new_batch(BASE);
    let hold = json!({
        "status": "blocked", "reason": "Conflict", "entry": entry("head"), "parent": BASE,
    });
    queue["batch"]["hold"] = hold.clone();
    let (after, record) = decide_withdrawal(&queue, "head", REASON, AT).unwrap();
    let after = after.unwrap();
    assert_eq!(after["entries"], json!([]));
    assert!(after["batch"].is_null());
    assert_eq!(record["hold"], hold);
    assert_eq!(after["ownerDecisions"], json!([record]));
}

struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Self {
        Self(checks::temp_dir("branch-withdraw", tag).unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        checks::remove(&self.0);
    }
}

struct Fixture {
    root: Temp,
    git: Git,
    base: String,
}

impl Fixture {
    fn new() -> Self {
        let root = Temp::new("repo");
        let repo = root.0.join("repo");
        fs::create_dir_all(repo.join(".zodchi")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "--quiet", "--initial-branch=main"])
            .unwrap();
        fs::write(
            repo.join(".zodchi/verify.json"),
            json!({
                "checks": ["echo package"], "verify": ["echo integration"],
                "full": {"run": "local", "commands": ["echo full"]},
            })
            .to_string(),
        )
        .unwrap();
        let (base, _) = Self::commit(&git, ORIGINAL, None);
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

    fn home(&self) -> &Path {
        &self.root.0
    }

    fn enqueue(&self, id: &str, contents: &str) -> Value {
        let (commit, tree) = Self::commit(&self.git, contents, Some(&self.base));
        let reference = format!("refs/zodchi/candidates/{id}/1");
        self.git.run(&["update-ref", &reference, &commit]).unwrap();
        let brief = "Change code.txt.\n";
        let mut journal = Journal::create(
            self.home(),
            id,
            &json!({
                "runId": id, "workflow": WORKFLOW, "repo": self.git.root,
                "branch": TARGET, "base": self.base,
                "inputs": {
                    "briefSha256": sha256_hex(brief),
                    "args": {
                        "label": id, "brief": "brief.md", "isolated": true,
                        "files": ["code.txt"], "checkTimeoutMin": 0.2,
                    },
                },
            }),
        )
        .unwrap();
        journal.write_text("brief.md", brief).unwrap();
        journal
            .write_value(
                "result.json",
                &json!({
                    "runId": id, "approved": true, "verdict": "approved",
                    "candidate": {"ref": reference, "commit": commit, "tree": tree, "round": 1},
                }),
            )
            .unwrap();
        journal
            .append(json!({"kind": "finished", "verdict": "approved"}))
            .unwrap();
        drop(journal);
        request(&self.git, self.home(), &["--enqueue", id, "--onto", TARGET]).unwrap()
    }

    fn status(&self) -> Value {
        request(&self.git, self.home(), &["--queue-status", TARGET]).unwrap()
    }

    fn drain(&self) -> Value {
        request(&self.git, self.home(), &["--drain", TARGET]).unwrap()
    }

    fn admission(&self) -> Value {
        let scope = Scope::new(self.home(), &self.git, TARGET).unwrap();
        let _lock = scope.lock().unwrap();
        let (pin, peers) = scope.decide(&self.git, &new_run_id()).unwrap();
        assert!(peers.is_empty());
        pin
    }
}

fn request(git: &Git, home: &Path, words: &[&str]) -> Result<Value> {
    let args: Vec<_> = words.iter().copied().map(String::from).collect();
    integrate_request(git, home, parse(&args)?)
}

fn withdraw(git: &Git, home: &Path, id: &str) -> Result<Value> {
    request(
        git,
        home,
        &["--withdraw", id, "--onto", TARGET, "--reason", REASON],
    )
}

fn same_test_child() -> Command {
    let mut child = Command::new(std::env::current_exe().unwrap());
    let current = thread::current();
    child.args(["--exact", current.name().unwrap(), "--nocapture"]);
    child
}

#[test]
fn withdraws_behind_the_head_recovers_the_lost_reply_and_drains_the_rest() {
    if let Some(root) = std::env::var_os(CUT_ROOT).map(PathBuf::from) {
        withdraw(&Git::new(&root.join("repo")), &root, "lab").unwrap();
        panic!("Expected the owner-decision cut after the save");
    }
    if std::env::var_os(SCENARIO).is_none() {
        let slot = Temp::new("slot");
        let output = same_test_child()
            .env(SCENARIO, "1")
            .env("ZODCHI_CHECK_SLOT_DIR", &slot.0)
            .env_remove("ZODCHI_FLOW_CUT")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let f = Fixture::new();
    let prefix = f.enqueue("prefix", &ORIGINAL.replace("top", "TOP"));
    let head = f.enqueue("head", &ORIGINAL.replace("4", "four"));
    let lab = f.enqueue("lab", &ORIGINAL.replace("top", "LAB"));
    let tail = f.enqueue("tail", &ORIGINAL.replace("bottom", "BOTTOM"));
    let green = f.drain();
    assert_eq!(green["status"], "green");
    let before = f.status();
    let reference = before["queue"]["batch"]["reference"].as_str().unwrap();
    let private_tip = f.git.rev(reference).unwrap();
    let candidate = lab["entry"]["candidateRef"].as_str().unwrap();
    let candidate_tip = f.git.rev(candidate).unwrap();

    let common = common_dir(&f.git).unwrap();
    let queue = Queue::new(f.home(), &common, TARGET).unwrap();
    let home = f.home();
    let busy = thread::scope(|scope| {
        let lock = queue.lock().unwrap();
        let (send, receive) = mpsc::channel();
        let worker = scope.spawn(move || {
            send.send(withdraw(&Git::new(&home.join("repo")), home, "lab"))
                .unwrap();
        });
        let reply = receive.recv_timeout(Duration::from_secs(10));
        drop(lock);
        worker.join().unwrap();
        reply.expect("withdraw waited for the busy queue lock")
    });
    assert!(busy.unwrap_err().0.contains("busy"));
    assert_eq!(f.status(), before);

    let output = same_test_child()
        .env(CUT_ROOT, f.home())
        .env("ZODCHI_FLOW_CUT", "branch integration owner decision")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(CUT_EXIT),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let after = f.status();
    let record = &after["queue"]["ownerDecisions"][0];
    assert_eq!(record["position"], 3);
    assert_eq!(record["entry"], lab["entry"]);
    assert_eq!(record["action"], "withdraw");
    assert_eq!(record["reason"], REASON);
    assert!(record["at"].as_str().is_some_and(|at| !at.is_empty()));
    assert_eq!(after["queue"]["ownerDecisions"], json!([record]));
    assert_eq!(after["status"], "queued");
    assert_eq!(
        after["queue"]["entries"],
        json!([prefix["entry"], head["entry"], tail["entry"]])
    );
    assert_eq!(after["queue"]["batch"], before["queue"]["batch"]);
    assert_eq!(f.git.rev(TARGET).unwrap(), f.base);
    assert_eq!(f.git.rev(reference).unwrap(), private_tip);
    assert_eq!(f.git.rev(candidate).unwrap(), candidate_tip);

    let reply = withdraw(&f.git, f.home(), "lab").unwrap();
    assert_eq!(
        reply,
        json!({"status": "decision recorded", "target": TARGET, "ownerDecision": record})
    );
    assert_eq!(f.status(), after);
    assert!(request(&f.git, f.home(), &["--enqueue", "lab", "--onto", TARGET]).is_err());
    assert_eq!(
        f.drain()["queue"]["batch"]["integrated"][1]["entry"]["runId"],
        "head"
    );
    let final_green = f.drain();
    assert_eq!(
        final_green["queue"]["batch"]["integrated"][2]["entry"]["runId"],
        "tail"
    );
    let final_tip = final_green["tip"].as_str().unwrap();
    let contents = f.git.show(final_tip, "code.txt").unwrap().unwrap();
    assert_eq!(
        String::from_utf8(contents).unwrap(),
        ORIGINAL
            .replace("top", "TOP")
            .replace("4", "four")
            .replace("bottom", "BOTTOM")
    );
    assert_eq!(withdraw(&f.git, f.home(), "lab").unwrap(), reply);
    assert_eq!(f.status(), final_green);
    assert_eq!(f.git.rev(TARGET).unwrap(), f.base);
    assert_eq!(f.git.rev(candidate).unwrap(), candidate_tip);
}

#[test]
fn withdrawing_the_last_entry_makes_the_next_branch_admission_solo() {
    let f = Fixture::new();
    f.enqueue("lab", &ORIGINAL.replace("top", "LAB"));
    let grouped = f.admission();
    assert_eq!(grouped["mode"], "grouped");
    assert_eq!(
        grouped["reason"],
        "the branch has an unlanded integration queue"
    );

    let before = f.status();
    assert!(withdraw(&f.git, f.home(), "missing").is_err());
    let other = "refs/heads/other";
    f.git.run(&["update-ref", other, &f.base]).unwrap();
    let wrong_target = request(
        &f.git,
        f.home(),
        &["--withdraw", "lab", "--onto", other, "--reason", REASON],
    )
    .unwrap_err();
    assert!(wrong_target.0.contains("different target branch"));

    let clone = f.home().join("clone");
    Git::new(f.home())
        .run(&[
            "clone",
            "--quiet",
            "--no-local",
            f.git.root.to_str().unwrap(),
            clone.to_str().unwrap(),
        ])
        .unwrap();
    let wrong_repo = withdraw(&Git::new(&clone), f.home(), "lab").unwrap_err();
    assert!(wrong_repo.0.contains("different repository"));
    assert_eq!(f.status(), before);

    let decision = withdraw(&f.git, f.home(), "lab").unwrap();
    let after = f.status();
    assert_eq!(after["status"], "empty");
    assert_eq!(after["queue"]["entries"], json!([]));
    assert!(after["queue"]["batch"].is_null());
    assert_eq!(
        after["queue"]["ownerDecisions"],
        json!([decision["ownerDecision"]])
    );
    let solo = f.admission();
    assert_eq!(solo["mode"], "solo");
    assert_eq!(
        solo["reason"],
        "no live package or unlanded queue targets this branch"
    );
    assert_eq!(f.git.rev(TARGET).unwrap(), f.base);
}
