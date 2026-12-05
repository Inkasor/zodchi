use super::super::{rr_commit_effect, RrCommitInput, RrCommitPort};
use super::{rr_inspect_retention, rr_retain_failed, RrRetention, RrRetentionInput};
use crate::code_package::{
    review_repair_checks::{rr_checks_step, rr_commit_step},
    review_repair_effects::rr_apply_step,
    review_repair_episode::{rr_test_checked, RrApplied, RrApplyKind, RrEpisodeId, RrReceiptId},
    run_loop::{rr_finish_repair_shutdown, RrCloseInput},
};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use zodchi_core::util::{sha256_hex, Result};
use zodchi_flow_engine::{
    boundary::Exit,
    claims,
    git::Git,
    journal::{self, Journal, SHUTDOWN_REQUEST},
};

const ID: &str = "rr-close-fixture";
const ROUND: u32 = 2;
const BRANCH: &str = "refs/heads/main";
const FILE: &str = "file.txt";
const MESSAGE: &str = "Fixture: round 2\n\nVerified: none\n";

fn init(root: &std::path::Path) -> Git {
    fs::create_dir(root).unwrap();
    let git = Git::new(root);
    git.run(&["init", "--quiet", "--object-format=sha1", "--template="])
        .unwrap();
    git.run(&["symbolic-ref", "HEAD", BRANCH]).unwrap();
    git.run(&["config", "user.name", "Fixture"]).unwrap();
    git.run(&["config", "user.email", "fixture@localhost"])
        .unwrap();
    git.run(&["config", "core.autocrlf", "false"]).unwrap();
    git
}

fn tree(git: &Git, bytes: &[u8]) -> String {
    let blob = git
        .run_env(&["hash-object", "-w", "--stdin"], &[], Some(bytes))
        .unwrap();
    let entry = format!("100644 blob {}\t{FILE}\n", blob.trim());
    git.run_env(&["mktree"], &[], Some(entry.as_bytes()))
        .unwrap()
        .trim()
        .to_string()
}

fn root_commit(git: &Git, tree: &str) -> String {
    let raw = format!(
        "tree {tree}\nauthor Fixture <fixture@localhost> 1 +0000\n\
         committer Fixture <fixture@localhost> 1 +0000\n\nBase\n"
    );
    git.run_env(
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        &[],
        Some(raw.as_bytes()),
    )
    .unwrap()
    .trim()
    .to_string()
}

fn append(journal: &mut Journal, row: Value) -> u64 {
    journal.append(row).unwrap();
    journal.events().last().unwrap()["seq"].as_u64().unwrap()
}

fn done(journal: &mut Journal, step: &str, result: &Value) -> RrReceiptId {
    RrReceiptId {
        seq: append(
            journal,
            json!({
                "kind": "done", "step": step, "round": ROUND, "attempt": 1,
                "result": result,
            }),
        ),
        digest: sha256_hex(result.to_string()),
    }
}

struct Fixture {
    root: PathBuf,
    stage: Git,
    project: Option<Git>,
    journal: Journal,
    run: Value,
    parent: String,
    before: String,
    after: String,
    claimed: [String; 1],
}

impl Fixture {
    fn new(isolated: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "zodchi-rr-close-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&root).unwrap();
        let stage = init(&root.join("stage"));
        let project = isolated.then(|| init(&root.join("project")));
        let before = tree(&stage, b"before\n");
        let parent = root_commit(&stage, &before);
        for git in std::iter::once(&stage).chain(project.iter()) {
            assert_eq!(tree(git, b"before\n"), before);
            assert_eq!(root_commit(git, &before), parent);
            git.run(&["update-ref", "--create-reflog", BRANCH, &parent])
                .unwrap();
            git.run(&["read-tree", &parent]).unwrap();
            fs::write(git.root.join(FILE), b"before\n").unwrap();
        }
        let after = tree(&stage, b"checked\n");
        fs::write(stage.root.join(FILE), b"checked\n").unwrap();
        let run = json!({
            "workflow": "code-package", "version": "1", "base": parent,
            "repo": project.as_ref().unwrap_or(&stage).root, "branch": BRANCH,
            "inputs": {"args": {"label": "fixture", "isolated": isolated}},
        });
        let journal = Journal::create(&root.join("home"), ID, &run).unwrap();
        journal
            .write_value(
                "fixture-claim.json",
                &json!({"runId": ID, "status": "open"}),
            )
            .unwrap();
        fs::create_dir(journal.file("tmp")).unwrap();
        fs::write(journal.file("tmp").join("recovery.txt"), b"keep\n").unwrap();
        Self {
            root,
            stage,
            project,
            journal,
            run,
            parent,
            before,
            after,
            claimed: [FILE.into()],
        }
    }

    fn destination(&self) -> &Git {
        self.project.as_ref().unwrap_or(&self.stage)
    }

    fn bind(&mut self, unchanged: bool) -> RrApplied {
        let source = done(&mut self.journal, "decision", &json!({}));
        let apply_step = rr_apply_step(ROUND);
        let intent = RrReceiptId {
            seq: append(
                &mut self.journal,
                json!({"kind": "intent", "step": apply_step, "round": ROUND, "attempt": 1}),
            ),
            digest: sha256_hex("fixture apply intent"),
        };
        let apply = done(
            &mut self.journal,
            &apply_step,
            &json!({"tree": self.before}),
        );
        let candidate = if unchanged {
            fs::write(self.stage.root.join(FILE), b"before\n").unwrap();
            &self.before
        } else {
            &self.after
        };
        let step = rr_checks_step(ROUND, 0);
        let binding = json!({
            "step": step, "round": ROUND, "fixesUsed": 0, "parent": self.parent,
            "tree": candidate, "apply": {"seq": apply.seq, "digest": apply.digest},
            "fix": null,
        });
        append(
            &mut self.journal,
            json!({
                "kind": "rr check bound", "step": step, "round": ROUND, "attempt": 1,
                "digest": sha256_hex(binding.to_string()), "binding": binding,
            }),
        );
        RrApplied {
            episode: RrEpisodeId {
                kind: RrApplyKind::Reviewer,
                round: ROUND,
                parent: self.parent.clone(),
                before_tree: self.before.clone(),
                repo_norm: claims::norm(self.run["repo"].as_str().unwrap()).unwrap(),
                claimed: [(FILE.into(), false)].into(),
                source_step: "decision".into(),
                source_seq: source.seq,
                intent,
                apply,
            },
            tree: candidate.clone(),
        }
    }

    fn started(&mut self, applied: &RrApplied) {
        self.journal
            .append(json!({
                "kind": "intent", "effect": "run checks", "step": rr_checks_step(ROUND, 0),
                "round": ROUND, "attempt": 1, "tree": applied.tree,
                "digest": sha256_hex(applied.tree.as_bytes()),
            }))
            .unwrap();
    }

    fn failed(&mut self, applied: &RrApplied) {
        self.started(applied);
        done(
            &mut self.journal,
            &rr_checks_step(ROUND, 0),
            &json!({
                "ok": false, "tree": applied.tree, "checkout": "scripted-checkout",
                "evidence": [{"source": "args.checks", "exitCode": 7, "log": "args-checks-1.log"}],
            }),
        );
    }

    fn publish(&mut self, applied: &RrApplied) -> Value {
        let step = rr_checks_step(ROUND, 0);
        let result = json!({"ok": true, "tree": applied.tree, "evidence": []});
        let receipt = done(&mut self.journal, &step, &result);
        let checked = rr_test_checked(applied, step, receipt, result).unwrap();
        let head = self.parent.clone();
        let claimed = self.claimed.clone();
        let input = RrCommitInput {
            round: ROUND,
            head: &head,
            branch: BRANCH,
            repo_norm: &applied.episode.repo_norm,
            claimed: &claimed,
            exec: &[],
            isolated: self.project.is_some(),
            message: MESSAGE,
        };
        rr_commit_effect(self, &input, &checked).unwrap().receipt
    }

    fn inspect(&self, applied: &RrApplied) -> RrRetention {
        rr_inspect_retention(
            &self.journal,
            &RrRetentionInput {
                stage: &self.stage,
                project: self.project.as_ref(),
                branch: BRANCH,
                claimed: &self.claimed,
                exec: &[],
                applied,
                fixes_used: 0,
                last_fix: None,
            },
        )
    }

    fn retain(&mut self, applied: &RrApplied) -> Result<Value> {
        rr_retain_failed(
            &mut self.journal,
            &RrRetentionInput {
                stage: &self.stage,
                project: self.project.as_ref(),
                branch: BRANCH,
                claimed: &self.claimed,
                exec: &[],
                applied,
                fixes_used: 0,
                last_fix: None,
            },
            MESSAGE,
        )
    }

    fn request(&self, cancel: bool) -> Value {
        let request = if cancel {
            json!({"kind": "cancel requested", "at": "2026-01-01T00:00:00Z",
                   "reason": "Owner stopped", "pid": 42})
        } else {
            json!({"kind": "close requested", "at": "2026-01-01T00:00:00Z",
                   "reason": "Owner stopped", "cancel": false})
        };
        self.journal
            .write_value(SHUTDOWN_REQUEST, &request)
            .unwrap();
        request
    }

    fn close(
        &mut self,
        applied: &RrApplied,
        request: &Value,
        release: impl FnOnce(&Journal) -> Result<()>,
    ) -> Exit {
        let stored = self.journal.read_value("result.json");
        let claim_path = self.journal.file("fixture-claim.json");
        rr_finish_repair_shutdown(
            &mut self.journal,
            &RrCloseInput {
                run: &self.run,
                id: ID,
                claim_path: Some(&claim_path),
                request,
                stored: stored.as_ref(),
                target: Some(RrRetentionInput {
                    stage: &self.stage,
                    project: self.project.as_ref(),
                    branch: BRANCH,
                    claimed: &self.claimed,
                    exec: &[],
                    applied,
                    fixes_used: 0,
                    last_fix: None,
                }),
            },
            release,
        )
        .unwrap()
        .expect("repair shutdown must not fall through to legacy")
    }

    fn snapshot(&self) -> Vec<Option<Vec<u8>>> {
        let mut bytes: Vec<_> = [
            self.journal.file("events.jsonl"),
            self.journal.file("fixture-claim.json"),
            self.journal.file(SHUTDOWN_REQUEST),
            self.journal.file("result.json"),
            self.journal.file("tmp").join("recovery.txt"),
        ]
        .iter()
        .map(|path| match fs::read(path) {
            Ok(data) => Some(data),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => panic!("{error}"),
        })
        .collect();
        for git in std::iter::once(&self.stage).chain(self.project.iter()) {
            let dot = git.root.join(".git");
            for path in [
                dot.join("index"),
                git.root.join(FILE),
                dot.join("logs").join("refs").join("heads").join("main"),
            ] {
                bytes.push(Some(fs::read(path).unwrap()));
            }
            bytes.push(Some(
                git.run(&[
                    "for-each-ref",
                    "--format=%(refname) %(objectname) %(symref)",
                ])
                .unwrap()
                .into_bytes(),
            ));
        }
        bytes
    }

    fn remove_completion(&mut self, step: &str) {
        let (last, prefix) = self.journal.events().split_last().unwrap();
        assert_eq!(last["kind"], "done");
        assert_eq!(last["step"], step);
        let rows: Vec<_> = prefix.iter().map(Value::to_string).collect();
        self.journal
            .write_text("events.jsonl", &(rows.join("\n") + "\n"))
            .unwrap();
        self.journal.load_for_shutdown().unwrap();
    }

    fn count(&self, kind: &str) -> usize {
        self.journal
            .events()
            .iter()
            .filter(|event| event["kind"] == kind)
            .count()
    }
}

impl RrCommitPort for Fixture {
    fn parts(&mut self) -> (&Git, Option<&Git>, &mut Journal) {
        (&self.stage, self.project.as_ref(), &mut self.journal)
    }

    fn owns(&mut self, _: &str) -> Result<()> {
        assert_eq!(self.stage.branch().unwrap().as_deref(), Some(BRANCH));
        Ok(())
    }

    fn index_paths(&self, parent: &str, made: &str) -> Result<Vec<String>> {
        if self.stage.exists_at(parent, FILE)? || self.stage.exists_at(made, FILE)? {
            Ok(vec![FILE.into()])
        } else {
            Ok(vec![])
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn no_release(_: &Journal) -> Result<()> {
    panic!("shutdown must leave the claim alone")
}

fn release(journal: &Journal) -> Result<()> {
    assert!(journal.events().iter().any(|row| row["kind"] == "closed"));
    assert!(!journal.events().iter().any(|row| row["kind"] == "finished"));
    journal.write_value(
        "fixture-claim.json",
        &json!({"runId": ID, "status": "closed"}),
    )?;
    Ok(())
}

fn assert_hold(exit: &Exit, detail: &str) {
    assert_eq!(exit.code, 2);
    assert_eq!(exit.result["status"], "stopped");
    assert_eq!(exit.result["verdict"], "blocked");
    assert_eq!(exit.result["approved"], false);
    assert_eq!(exit.result["infra"], detail);
    assert!(exit.result.get("claimLeftOpen").is_some());
}

#[test]
fn failed_retention_uses_the_exact_check_and_never_moves_a_branch() {
    for isolated in [false, true] {
        let mut f = Fixture::new(isolated);
        let _lock = f.journal.lock().unwrap();
        let applied = f.bind(false);
        f.failed(&applied);
        let request = f.request(false);
        let before = f.snapshot();
        assert!(matches!(
            f.inspect(&applied),
            RrRetention::MissingPublication
        ));
        let exit = f.close(&applied, &request, no_release);
        assert_hold(&exit, "Repair retention publication is missing.");
        assert_eq!(f.snapshot(), before);

        let pin = f.retain(&applied).unwrap();
        let reference = format!("refs/zodchi/rr/failed/{ID}/{ROUND}/0");
        assert_eq!(pin["ref"], reference);
        assert_eq!(pin["tree"], applied.tree);
        assert_eq!(pin["parent"], f.parent);
        assert_eq!(
            f.destination()
                .rev(&format!("{reference}^{{tree}}"))
                .unwrap(),
            applied.tree
        );
        for git in std::iter::once(&f.stage).chain(f.project.iter()) {
            assert_eq!(git.rev(BRANCH).unwrap(), f.parent);
        }
        let after = f.snapshot();
        assert_eq!(f.retain(&applied).unwrap(), pin);
        assert!(matches!(f.inspect(&applied), RrRetention::Complete(_)));
        assert_eq!(f.snapshot(), after);
        assert_eq!(after[5], before[5]);
        assert_eq!(after[6], before[6]);
        assert_eq!(after[7], before[7]);

        let exit = f.close(&applied, &request, release);
        assert_eq!(exit.code, 0);
        assert_eq!(exit.result["verdict"], "closed");
        assert_eq!(exit.result["approved"], false);
        assert_eq!(exit.result["candidate"], pin);
        assert_eq!(exit.result["reviewRepairShutdown"]["kind"], "failed");
        assert_eq!(
            exit.result["reviewRepairShutdown"]["checks"]["evidence"][0]["exitCode"],
            7
        );
        assert!(journal::finished_event(f.journal.events(), Some(&exit.result)).is_some());
    }
}

#[test]
fn checked_close_is_not_approval_and_replays_without_releasing_twice() {
    for isolated in [false, true] {
        for unchanged in [false, true] {
            let mut f = Fixture::new(isolated);
            let _lock = f.journal.lock().unwrap();
            let applied = f.bind(unchanged);
            let receipt = f.publish(&applied);
            let before = f.snapshot();
            assert!(matches!(f.inspect(&applied), RrRetention::Complete(_)));
            assert_eq!(f.snapshot(), before);
            assert_eq!(receipt["unchanged"], unchanged);
            if unchanged {
                assert!(receipt["ref"].is_null());
                assert_eq!(receipt["commit"], f.parent);
            } else if isolated {
                assert_eq!(f.destination().rev(BRANCH).unwrap(), f.parent);
                assert_eq!(
                    receipt["ref"],
                    format!("refs/zodchi/rr/isolated/{ID}/{ROUND}")
                );
            } else {
                assert_eq!(f.stage.rev(BRANCH).unwrap(), receipt["commit"]);
            }

            let request = f.request(isolated);
            let closed = f.close(&applied, &request, release);
            assert_eq!(closed.code, if isolated { 2 } else { 0 });
            assert_eq!(closed.result["candidate"], receipt);
            assert_eq!(closed.result["reviewRepairShutdown"]["kind"], "checked");
            assert_eq!(closed.result["verdict"], "closed");
            assert_eq!(closed.result["approved"], false);
            assert!(closed.result.get("confirmation").is_none());
            assert!(closed.result.get("claimLeftOpen").is_none());
            assert_eq!(f.count("closed"), 1);
            assert_eq!(f.count("cancel requested"), usize::from(isolated));
            assert_eq!(f.count("finished"), 1);
            let before = f.snapshot();
            assert_eq!(
                f.close(&applied, &request, no_release).result,
                closed.result
            );
            assert_eq!(f.snapshot(), before);
        }
    }
}

#[test]
fn witnessed_publication_without_completion_still_holds_in_both_modes() {
    for isolated in [false, true] {
        let mut f = Fixture::new(isolated);
        let _lock = f.journal.lock().unwrap();
        let applied = f.bind(false);
        let receipt = f.publish(&applied);
        f.remove_completion(&rr_commit_step(ROUND));
        let request = f.request(isolated);
        let before = f.snapshot();
        assert!(matches!(f.inspect(&applied), RrRetention::Published));
        let exit = f.close(&applied, &request, no_release);
        assert_hold(&exit, "Repair retention publication is not settled.");
        assert_eq!(exit.result["reviewRepairShutdown"]["retention"], "proved");
        let reference = receipt["ref"].as_str().unwrap();
        assert_eq!(f.destination().rev(reference).unwrap(), receipt["commit"]);
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn a_started_check_and_a_bare_failed_receipt_are_not_retention() {
    let mut f = Fixture::new(false);
    let _lock = f.journal.lock().unwrap();
    let applied = f.bind(false);
    let request = f.request(false);
    let before = f.snapshot();
    assert_hold(
        &f.close(&applied, &request, no_release),
        "Repair checks have not started.",
    );
    assert_eq!(f.snapshot(), before);

    f.started(&applied);
    let before = f.snapshot();
    assert_hold(
        &f.close(&applied, &request, no_release),
        "Repair checks have no completed receipt.",
    );
    assert_eq!(f.snapshot(), before);

    let mut bare = Fixture::new(true);
    let _bare_lock = bare.journal.lock().unwrap();
    let applied = bare.bind(false);
    let (last, prefix) = bare.journal.events().split_last().unwrap();
    assert_eq!(last["kind"], "rr check bound");
    let rows: Vec<_> = prefix.iter().map(Value::to_string).collect();
    bare.journal
        .write_text("events.jsonl", &(rows.join("\n") + "\n"))
        .unwrap();
    bare.journal.load_for_shutdown().unwrap();
    done(
        &mut bare.journal,
        &rr_checks_step(ROUND, 0),
        &json!({"ok": false, "tree": applied.tree, "evidence": [{"exitCode": 7}]}),
    );
    let request = bare.request(true);
    let before = bare.snapshot();
    assert_hold(
        &bare.close(&applied, &request, no_release),
        "Invalid repair check record order.",
    );
    assert_eq!(bare.snapshot(), before);
}

#[test]
fn closed_cut_is_rechecked_and_preserves_file_model_and_prior_evidence() {
    for isolated in [false, true] {
        let mut f = Fixture::new(isolated);
        let _lock = f.journal.lock().unwrap();
        let applied = f.bind(false);
        let receipt = f.publish(&applied);
        let request = f.request(isolated);
        let held = f.close(&applied, &request, |_| {
            zodchi_core::util::fail("scripted release interruption")
        });
        assert_hold(&held, "Repair shutdown claim release did not settle.");
        assert_eq!(f.count("closed"), 1);
        assert_eq!(f.count("finished"), 0);

        let closed = f.journal.last_event().unwrap()["result"].clone();
        let old = json!({"candidate": receipt, "openFindings": [{"id": "F1"}]});
        f.journal.write_value("result.json", &old).unwrap();
        f.journal
            .append(json!({
                "kind": "intent", "effect": "apply patch", "step": "apply rr fix 2.1",
                "round": ROUND, "attempt": 1, "paths": [FILE],
            }))
            .unwrap();
        f.journal
            .append(json!({
                "kind": "intent", "effect": "gateway job", "step": "rr fix 2.1",
                "round": ROUND, "attempt": 1,
            }))
            .unwrap();
        f.journal.load_for_shutdown().unwrap();

        let before = f.snapshot();
        let exit = f.close(&applied, &request, no_release);
        assert_hold(&exit, "Repair shutdown has unresolved effects.");
        assert_eq!(exit.result["unknownOutcome"], "apply rr fix 2.1");
        assert_eq!(exit.result["unknownOutcomeFiles"], json!([FILE]));
        assert_eq!(exit.result["unknownModelOutcome"], "rr fix 2.1");
        assert_eq!(exit.result["previousResult"], old);
        assert_eq!(exit.result["closedResult"], closed);
        assert_eq!(f.close(&applied, &request, no_release).result, exit.result);
        assert_eq!(f.snapshot(), before);
    }
}

#[test]
fn a_proved_closed_cut_can_finish_but_a_lost_isolated_pin_cannot() {
    for lose_ref in [false, true] {
        let mut f = Fixture::new(true);
        let _lock = f.journal.lock().unwrap();
        let applied = f.bind(false);
        let receipt = f.publish(&applied);
        let request = f.request(true);
        let exit = f.close(&applied, &request, |_| {
            zodchi_core::util::fail("scripted release interruption")
        });
        assert_hold(&exit, "Repair shutdown claim release did not settle.");
        f.journal.load_for_shutdown().unwrap();
        if lose_ref {
            f.destination()
                .run(&["update-ref", "-d", receipt["ref"].as_str().unwrap()])
                .unwrap();
            let before = f.snapshot();
            assert_hold(
                &f.close(&applied, &request, no_release),
                "Completed repair pin differs.",
            );
            assert_eq!(f.snapshot(), before);
        } else {
            let closed = f.journal.last_event().unwrap()["result"].clone();
            let exit = f.close(&applied, &request, release);
            assert_eq!(exit.code, 2);
            assert_eq!(exit.result, closed);
            assert_eq!(f.count("cancel requested"), 1);
            assert_eq!(f.count("closed"), 1);
            assert_eq!(f.count("finished"), 1);
        }
    }
}
