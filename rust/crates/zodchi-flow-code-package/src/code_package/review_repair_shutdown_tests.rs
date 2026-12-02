use super::{rr_shutdown_gate, RrShutdownGate};
use crate::code_package::review_repair_checks::rr_checks_step;
use crate::code_package::review_repair_pin::{rr_pin, RrPinKey, RrPinKind};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};
use zodchi_core::util::sha256_hex;
use zodchi_flow_engine::{
    boundary::Exit,
    git::Git,
    journal::{new_run_id, Journal, SHUTDOWN_REQUEST},
};

const CLAIM: &str = "fixture-claim.json";

struct Fixture {
    root: PathBuf,
    id: String,
    git: Git,
    base: String,
    run: Value,
    journal: Journal,
}

impl Fixture {
    fn new(isolated: bool) -> Self {
        let id = new_run_id();
        let root = std::env::temp_dir().join(format!("zodchi-rr-shutdown-{id}"));
        fs::create_dir(&root).unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q", "-b", "main"]).unwrap();
        git.run(&["config", "user.name", "Fixture"]).unwrap();
        git.run(&["config", "user.email", "fixture@localhost"])
            .unwrap();
        git.run(&["config", "core.autocrlf", "false"]).unwrap();
        fs::write(repo.join("code.txt"), b"base\n").unwrap();
        git.run(&["add", "-f", "--", "code.txt"]).unwrap();
        git.run(&["commit", "-qm", "Fixture base", "--no-gpg-sign"])
            .unwrap();
        let base = git.rev("HEAD").unwrap();
        let run = json!({
            "workflow": "code-package", "version": "1", "repo": repo,
            "branch": "refs/heads/main", "base": base,
            "inputs": { "args": { "label": "fixture", "isolated": isolated } },
        });
        let journal = Journal::create(&root.join("home"), &id, &run).unwrap();
        {
            let _lock = journal.lock().unwrap();
            journal
                .write_value(CLAIM, &json!({"runId": id, "status": "open"}))
                .unwrap();
            journal
                .write_text("tmp/recovery.txt", "Keep this recovery data.\n")
                .unwrap();
        }
        Self {
            root,
            id,
            git,
            base,
            run,
            journal,
        }
    }

    fn request(&self, cancel: bool) {
        let request = if cancel {
            json!({
                "kind": "cancel requested", "at": "2026-01-01T00:00:00Z",
                "reason": "Owner stopped", "pid": 42,
            })
        } else {
            json!({
                "kind": "close requested", "at": "2026-01-01T00:00:00Z",
                "reason": "Owner stopped", "cancel": false,
            })
        };
        self.journal
            .write_value(SHUTDOWN_REQUEST, &request)
            .unwrap();
    }

    fn recovery_bytes(&self) -> Vec<Vec<u8>> {
        [
            self.journal.file("events.jsonl"),
            self.journal.file(SHUTDOWN_REQUEST),
            self.journal.file(CLAIM),
            self.journal.file("tmp/recovery.txt"),
            self.git.root.join(".git/index"),
            self.git.root.join("code.txt"),
        ]
        .into_iter()
        .map(|path| fs::read(path).unwrap())
        .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn held(journal: &Journal, run: &Value, id: &str, claim_path: Option<&Path>) -> Exit {
    let request = journal.read_value(SHUTDOWN_REQUEST).unwrap();
    let prior = journal.read_value("result.json");
    let RrShutdownGate::Hold(exit) =
        rr_shutdown_gate(journal, run, id, claim_path, &request, prior.as_ref())
    else {
        panic!("repair evidence fell through to legacy shutdown");
    };
    assert_eq!(exit.code, 2);
    assert_eq!(exit.result["runId"], id);
    assert_eq!(exit.result["workflow"], "code-package");
    assert_eq!(exit.result["version"], "1");
    assert_eq!(exit.result["status"], "stopped");
    assert_eq!(exit.result["verdict"], "blocked");
    assert_eq!(exit.result["approved"], false);
    assert_eq!(exit.result["reason"], "Owner stopped");
    assert_eq!(exit.result["stoppedAt"], "review repair shutdown");
    assert_eq!(
        exit.result["next"],
        "Keep the claim and recovery files in place until durable retention is proved."
    );
    assert_eq!(exit.result["reviewRepairShutdown"]["retention"], "unproved");
    assert_eq!(
        exit.result.get("claimLeftOpen"),
        Some(&json!(claim_path.map(|path| path.display().to_string())))
    );
    assert!(exit.result.get("candidate").is_none());
    exit
}

#[test]
fn legacy_admission_does_not_convert_ordinary_uncertainty_into_a_repair_hold() {
    let mut f = Fixture::new(false);
    let _lock = f.journal.lock().unwrap();
    f.request(false);
    f.journal
        .append(json!({
            "kind": "intent", "effect": "apply patch", "step": "apply write",
            "attempt": 1, "round": 0, "paths": ["code.txt"],
        }))
        .unwrap();
    let request = f.journal.read_value(SHUTDOWN_REQUEST).unwrap();
    let before = f.recovery_bytes();
    for option in [
        None,
        Some(Value::Null),
        Some(json!(false)),
        Some(json!("true")),
    ] {
        let mut run = f.run.clone();
        if let Some(option) = option {
            run["inputs"]["args"]["reviewRepair"] = option;
        }
        assert!(matches!(
            rr_shutdown_gate(&f.journal, &run, &f.id, None, &request, None),
            RrShutdownGate::Legacy
        ));
    }

    let mut run = f.run.clone();
    run["inputs"]["args"]["reviewRepair"] = json!(true);
    let exit = held(&f.journal, &run, &f.id, None);
    assert!(exit.result["reviewRepairShutdown"]["recordedStep"].is_null());
    assert_eq!(exit.result["unknownOutcome"], "apply write");

    run["workflow"] = json!("research");
    assert!(matches!(
        rr_shutdown_gate(&f.journal, &run, &f.id, None, &request, None),
        RrShutdownGate::Legacy
    ));
    assert_eq!(f.recovery_bytes(), before);
}

#[test]
fn interrupted_apply_reports_files_in_both_modes_without_recovery_writes() {
    for (isolated, apply) in [(false, "rr apply 1"), (true, "apply rr fix 1.1")] {
        let mut f = Fixture::new(isolated);
        let _lock = f.journal.lock().unwrap();
        f.request(isolated);
        f.journal
            .append(json!({
                "kind": "intent", "effect": "apply patch", "step": apply,
                "round": 1, "attempt": 1, "paths": ["code.txt"],
            }))
            .unwrap();
        fs::write(f.git.root.join("code.txt"), b"only in the worktree\n").unwrap();
        f.journal
            .append(json!({
                "kind": "intent", "effect": "gateway job", "step": "rr fix 1.1",
                "round": 1, "attempt": 1,
            }))
            .unwrap();
        let before = f.recovery_bytes();
        let exit = held(&f.journal, &f.run, &f.id, Some(&f.journal.file(CLAIM)));
        assert_eq!(exit.result["unknownOutcome"], apply);
        assert_eq!(exit.result["unknownOutcomeFiles"], json!(["code.txt"]));
        assert_eq!(exit.result["unknownModelOutcome"], "rr fix 1.1");
        assert_eq!(
            exit.result["reviewRepairShutdown"]["recordedStep"],
            "rr fix 1.1"
        );
        assert_eq!(f.recovery_bytes(), before);
        assert_eq!(f.git.rev("HEAD").unwrap(), f.base);
        assert!(!f.journal.file("result.json").exists());
    }
}

#[test]
fn a_close_cut_does_not_turn_a_saved_closed_row_into_permission() {
    let mut f = Fixture::new(true);
    {
        let _lock = f.journal.lock().unwrap();
        let step = rr_checks_step(1, 0);
        let tree = f.git.rev("HEAD^{tree}").unwrap();
        f.journal
            .append(json!({
                "kind": "intent", "effect": "run checks", "step": step,
                "round": 1, "attempt": 1, "tree": tree,
                "digest": sha256_hex(tree.as_bytes()),
            }))
            .unwrap();
        f.request(false);
        let prior = json!({
            "verdict": "closed", "candidate": {"tree": tree}, "openFindings": [{"id": "F1"}],
        });
        f.journal
            .append(json!({"kind": "closed", "step": "checks", "result": prior}))
            .unwrap();
        f.journal.write_value("result.json", &prior).unwrap();
    }

    let (mut reopened, run) = Journal::open(&f.root.join("home"), &f.id).unwrap();
    let _lock = reopened.lock().unwrap();
    reopened.load_for_shutdown().unwrap();
    let before = f.recovery_bytes();
    let prior = fs::read(reopened.file("result.json")).unwrap();
    let path = reopened.file(CLAIM);
    let first = held(&reopened, &run, &f.id, Some(&path));
    let second = held(&reopened, &run, &f.id, Some(&path));
    assert_eq!(first.result, second.result);
    assert_eq!(
        first.result["reviewRepairShutdown"]["recordedStep"],
        rr_checks_step(1, 0)
    );
    assert_eq!(
        first.result["previousResult"],
        reopened.read_value("result.json").unwrap()
    );
    assert_eq!(fs::read(reopened.file("result.json")).unwrap(), prior);
    assert_eq!(f.recovery_bytes(), before);
    assert!(!reopened.finished(reopened.events()));
}

#[test]
fn exact_refs_at_the_publication_cut_are_left_in_place() {
    for (kind, fixes_used) in [(RrPinKind::Failed, 3), (RrPinKind::Isolated, 0)] {
        let mut f = Fixture::new(true);
        let _lock = f.journal.lock().unwrap();
        fs::write(f.git.root.join("code.txt"), b"candidate\n").unwrap();
        f.git.run(&["add", "--", "code.txt"]).unwrap();
        let tree = f.git.run(&["write-tree"]).unwrap().trim().to_string();
        let step = rr_checks_step(1, fixes_used);
        let ok = kind == RrPinKind::Isolated;
        let evidence = if ok {
            json!([])
        } else {
            json!([{"source": "args.verify", "exitCode": 1, "log": "args-verify-1.log"}])
        };
        let result = json!({"ok": ok, "tree": tree, "evidence": evidence});
        f.journal
            .append(json!({
                "kind": "done", "step": step, "round": 1, "attempt": 1, "result": result,
            }))
            .unwrap();
        let check_seq = f.journal.events().last().unwrap()["seq"].as_u64().unwrap();
        let key = RrPinKey {
            kind,
            round: 1,
            fixes_used,
            parent: &f.base,
            tree: &tree,
            check_seq,
            check_digest: &sha256_hex(result.to_string()),
        };
        let pin = rr_pin(&f.git, &f.git, &mut f.journal, &key, "Fixture pin\n").unwrap();
        let (last, prefix) = f.journal.events().split_last().unwrap();
        assert_eq!(last["kind"], "done");
        assert_eq!(last["result"], pin);
        let pin_step = last["step"].clone();
        let prefix = prefix.iter().map(Value::to_string).collect::<Vec<_>>();
        f.journal
            .write_text("events.jsonl", &(prefix.join("\n") + "\n"))
            .unwrap();
        f.journal.load_for_shutdown().unwrap();
        f.request(false);
        let before = f.recovery_bytes();
        let reference = pin["ref"].as_str().unwrap();
        let commit = f.git.rev(reference).unwrap();
        assert_eq!(pin["commit"], commit);
        let exit = held(&f.journal, &f.run, &f.id, Some(&f.journal.file(CLAIM)));
        assert_eq!(
            exit.result["reviewRepairShutdown"]["recordedStep"],
            pin_step
        );
        assert_eq!(f.git.rev(reference).unwrap(), commit);
        assert_eq!(f.git.rev(&format!("{reference}^{{tree}}")).unwrap(), tree);
        assert_eq!(f.git.rev("HEAD").unwrap(), f.base);
        assert_eq!(f.recovery_bytes(), before);
        assert!(!f.journal.file("result.json").exists());
    }
}
