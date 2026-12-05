use super::{rr_pin, RrPinKey, RrPinKind};
use crate::code_package::review_repair_checks::rr_checks_step;
use serde_json::{json, Value};
use std::{fmt::Write as _, fs, path::PathBuf};
use zodchi_core::util::{sha256_hex, Result};
use zodchi_flow_engine::{git::Git, journal::Journal};

const RUN_ID: &str = "rr-pin-test";
const ROUND: u32 = 2;
const MESSAGE: &str = "Repair pin";
const BEFORE: &[u8] = b"before\n";
const AFTER: &[u8] = b"after\n";

fn tree(git: &Git, bytes: &[u8]) -> String {
    let blob = git
        .run_env(&["hash-object", "-w", "--stdin"], &[], Some(bytes))
        .unwrap();
    let entry = format!("100644 blob {}\tfile.txt\n", blob.trim());
    git.run_env(&["mktree"], &[], Some(entry.as_bytes()))
        .unwrap()
        .trim()
        .to_string()
}

fn commit(git: &Git, tree: &str, parents: &[&str], message: &str) -> String {
    let mut raw = format!("tree {tree}\n");
    for parent in parents {
        writeln!(&mut raw, "parent {parent}").unwrap();
    }
    raw.push_str("author Pin Test <fixture@localhost> 1 +0000\n");
    raw.push_str("committer Pin Test <fixture@localhost> 1 +0000\n\n");
    writeln!(&mut raw, "{message}").unwrap();
    git.run_env(
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        &[],
        Some(raw.as_bytes()),
    )
    .unwrap()
    .trim()
    .to_string()
}

struct Case {
    kind: RrPinKind,
    fixes_used: u32,
    tree: String,
    check_seq: u64,
    check_digest: String,
}

impl Case {
    fn new(journal: &mut Journal, kind: RrPinKind, tree: &str) -> Self {
        let (fixes_used, result) = match kind {
            RrPinKind::Failed => (
                3,
                json!({ "ok": false, "tree": tree, "evidence": [{ "exitCode": 1 }] }),
            ),
            RrPinKind::Isolated => (1, json!({ "ok": true, "tree": tree, "evidence": [] })),
        };
        let check_digest = sha256_hex(result.to_string());
        journal
            .append(json!({
                "kind": "done", "step": rr_checks_step(ROUND, fixes_used),
                "round": ROUND, "attempt": 1, "result": result,
            }))
            .unwrap();
        let check_seq = journal.events().last().unwrap()["seq"].as_u64().unwrap();
        Self {
            kind,
            fixes_used,
            tree: tree.to_string(),
            check_seq,
            check_digest,
        }
    }

    fn step(&self) -> String {
        match self.kind {
            RrPinKind::Failed => format!("rr retain failed {ROUND}.{}", self.fixes_used),
            RrPinKind::Isolated => format!("rr pin isolated {ROUND}"),
        }
    }

    fn reference(&self) -> String {
        match self.kind {
            RrPinKind::Failed => {
                format!("refs/zodchi/rr/failed/{RUN_ID}/{ROUND}/{}", self.fixes_used)
            }
            RrPinKind::Isolated => format!("refs/zodchi/rr/isolated/{RUN_ID}/{ROUND}"),
        }
    }
}

struct Fixture {
    root: PathBuf,
    project: Git,
    stage: Git,
    journal: Journal,
    parent: String,
    before: String,
    after: String,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "zodchi-rr-pin-{}-{:016x}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&root).unwrap();
        let init = |name: &str| {
            let path = root.join(name);
            fs::create_dir(&path).unwrap();
            let git = Git::new(&path);
            git.run(&["init", "--quiet", "--object-format=sha1", "--template="])
                .unwrap();
            git.run(&["config", "user.name", "Pin Test"]).unwrap();
            git.run(&["config", "user.email", "fixture@localhost"])
                .unwrap();
            git.run(&["symbolic-ref", "HEAD", "refs/heads/main"])
                .unwrap();
            git
        };
        let project = init("project");
        let stage = init("stage");
        let before = tree(&project, BEFORE);
        let parent = commit(&project, &before, &[], "Base");
        assert_eq!(tree(&stage, BEFORE), before);
        assert_eq!(commit(&stage, &before, &[], "Base"), parent);
        for git in [&project, &stage] {
            git.run(&["update-ref", "refs/heads/main", &parent])
                .unwrap();
            git.run(&["read-tree", &parent]).unwrap();
            fs::write(git.root.join("file.txt"), b"dirty checkout\n").unwrap();
        }
        let after = tree(&stage, AFTER);
        let journal = Journal::create(&root.join("home"), RUN_ID, &json!({})).unwrap();
        Self {
            root,
            project,
            stage,
            journal,
            parent,
            before,
            after,
        }
    }

    fn case(&mut self, kind: RrPinKind) -> Case {
        Case::new(&mut self.journal, kind, &self.after)
    }

    fn pin(&mut self, case: &Case) -> Result<Value> {
        rr_pin(
            &self.project,
            &self.stage,
            &mut self.journal,
            &RrPinKey {
                kind: case.kind,
                round: ROUND,
                fixes_used: case.fixes_used,
                parent: &self.parent,
                tree: &case.tree,
                check_seq: case.check_seq,
                check_digest: &case.check_digest,
            },
            MESSAGE,
        )
    }

    fn seed(&self) -> String {
        assert_eq!(tree(&self.project, AFTER), self.after);
        commit(&self.project, &self.after, &[&self.parent], MESSAGE)
    }

    fn binding(&self, case: &Case, made: &str) -> Value {
        let root = fs::canonicalize(&self.project.root).unwrap();
        json!({
            "projectRoot": root.to_str().unwrap(), "ref": case.reference(), "old": null,
            "parent": self.parent, "tree": case.tree, "commit": made,
            "fixesUsed": case.fixes_used, "message": MESSAGE,
            "check": { "seq": case.check_seq, "digest": case.check_digest },
        })
    }

    fn intent(&mut self, case: &Case, made: &str) -> u64 {
        let binding = self.binding(case, made);
        self.journal
            .append(json!({
                "kind": "intent", "effect": "rr pin", "step": case.step(),
                "round": ROUND, "attempt": 1, "digest": sha256_hex(binding.to_string()),
                "binding": binding,
            }))
            .unwrap();
        self.journal.events().last().unwrap()["seq"]
            .as_u64()
            .unwrap()
    }

    fn receipt(&self, case: &Case, made: &str, seq: u64) -> Value {
        json!({
            "ref": case.reference(), "commit": made, "tree": case.tree,
            "parent": self.parent, "round": ROUND, "intentSeq": seq,
            "intentDigest": sha256_hex(self.binding(case, made).to_string()),
        })
    }

    fn set_ref(&self, case: &Case, made: &str) {
        self.project
            .run(&["update-ref", &case.reference(), made])
            .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn fresh_pins_import_exact_objects_into_separate_project_refs() {
    let mut f = Fixture::new();
    let failed = f.case(RrPinKind::Failed);
    let isolated = f.case(RrPinKind::Isolated);
    let project_index = f.project.root.join(".git").join("index");
    let stage_index = f.stage.root.join(".git").join("index");
    let project_before = fs::read(&project_index).unwrap();
    let stage_before = fs::read(&stage_index).unwrap();
    assert!(f.project.run(&["cat-file", "-t", &f.after]).is_err());

    for case in [&failed, &isolated] {
        let receipt = f.pin(case).unwrap();
        let made = receipt["commit"].as_str().unwrap();
        let intent = f.journal.last("intent", &case.step(), 1).unwrap();
        let binding = f.binding(case, made);
        assert_eq!(intent["binding"], binding);
        assert_eq!(intent["digest"], sha256_hex(binding.to_string()));
        assert_eq!(intent["effect"], "rr pin");
        let seq = intent["seq"].as_u64().unwrap();
        assert!(seq > case.check_seq);
        assert_eq!(receipt, f.receipt(case, made, seq));
        let done = f.journal.last("done", &case.step(), 1).unwrap();
        assert_eq!(done["result"], receipt);
        assert!(done["seq"].as_u64().unwrap() > seq);
        assert_eq!(f.project.rev(&case.reference()).unwrap(), made);
        assert_eq!(f.project.rev(&format!("{made}^{{tree}}")).unwrap(), f.after);
        assert_eq!(f.project.rev(&format!("{made}^1")).unwrap(), f.parent);
        assert!(f.project.rev(&format!("{made}^2")).is_err());
    }

    for git in [&f.project, &f.stage] {
        assert_eq!(git.rev("HEAD").unwrap(), f.parent);
        assert_eq!(
            fs::read(git.root.join("file.txt")).unwrap(),
            b"dirty checkout\n"
        );
        assert!(git
            .rev(&format!("refs/zodchi/candidates/{RUN_ID}/{ROUND}"))
            .is_err());
        assert!(!git.root.join(".git").join("FETCH_HEAD").exists());
    }
    assert!(f.stage.rev(&failed.reference()).is_err());
    assert!(f.stage.rev(&isolated.reference()).is_err());
    assert_eq!(fs::read(project_index).unwrap(), project_before);
    assert_eq!(fs::read(stage_index).unwrap(), stage_before);
}

#[test]
fn pending_intent_creates_the_ref_without_the_stage() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Failed);
    let made = f.seed();
    let seq = f.intent(&case, &made);
    let expected = f.receipt(&case, &made, seq);
    fs::remove_dir_all(&f.stage.root).unwrap();
    f.journal.load_for_shutdown().unwrap();
    assert!(f.project.rev(&case.reference()).is_err());

    assert_eq!(f.pin(&case).unwrap(), expected);
    assert_eq!(f.project.rev(&case.reference()).unwrap(), made);
    f.journal.load_for_shutdown().unwrap();
    assert_eq!(f.journal.all("intent", &case.step(), 1).len(), 1);
    assert_eq!(f.journal.all("done", &case.step(), 1).len(), 1);
}

#[test]
fn ref_moved_without_receipt_is_settled_once_then_replayed() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Isolated);
    let made = f.seed();
    let seq = f.intent(&case, &made);
    let expected = f.receipt(&case, &made, seq);
    f.set_ref(&case, &made);
    fs::remove_dir_all(&f.stage.root).unwrap();
    f.journal.load_for_shutdown().unwrap();

    assert_eq!(f.pin(&case).unwrap(), expected);
    f.journal.load_for_shutdown().unwrap();
    let count = f.journal.events().len();
    assert_eq!(f.pin(&case).unwrap(), expected);
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn unrecorded_ref_with_right_tree_and_parent_is_not_adopted() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Isolated);
    let made = f.seed();
    f.set_ref(&case, &made);
    let count = f.journal.events().len();

    assert!(f.pin(&case).is_err());
    assert_eq!(f.project.rev(&case.reference()).unwrap(), made);
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn pending_intent_does_not_replace_a_same_tree_lookalike() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Failed);
    let made = f.seed();
    f.intent(&case, &made);
    let foreign = commit(&f.project, &f.after, &[&f.parent], "Foreign");
    f.set_ref(&case, &foreign);
    let count = f.journal.events().len();

    assert!(f.pin(&case).is_err());
    assert_eq!(f.project.rev(&case.reference()).unwrap(), foreign);
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn pending_intent_rejects_a_merge_with_the_expected_first_parent() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Failed);
    assert_eq!(tree(&f.project, AFTER), f.after);
    let other = commit(&f.project, &f.before, &[], "Other base");
    let merge = commit(&f.project, &f.after, &[&f.parent, &other], MESSAGE);
    f.intent(&case, &merge);
    let count = f.journal.events().len();

    assert!(f.pin(&case).is_err());
    assert!(f.project.rev(&case.reference()).is_err());
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn pending_intent_does_not_follow_a_dangling_symbolic_ref() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Isolated);
    let made = f.seed();
    f.intent(&case, &made);
    let target = "refs/heads/unused";
    f.project
        .run(&["symbolic-ref", &case.reference(), target])
        .unwrap();
    let count = f.journal.events().len();

    assert!(f.pin(&case).is_err());
    let actual = f.project.run(&["symbolic-ref", &case.reference()]).unwrap();
    assert_eq!(actual.trim(), target);
    assert!(f.project.rev(target).is_err());
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn completed_pin_is_not_recreated_if_its_ref_disappears() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Failed);
    f.pin(&case).unwrap();
    f.project
        .run(&["update-ref", "-d", &case.reference()])
        .unwrap();
    f.journal.load_for_shutdown().unwrap();
    let count = f.journal.events().len();

    assert!(f.pin(&case).is_err());
    assert!(f.project.rev(&case.reference()).is_err());
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn an_orphan_receipt_cannot_authorize_publication() {
    let mut f = Fixture::new();
    let case = f.case(RrPinKind::Isolated);
    let made = f.seed();
    let receipt = f.receipt(&case, &made, case.check_seq + 1);
    f.journal
        .append(json!({
            "kind": "done", "step": case.step(), "round": ROUND,
            "attempt": 1, "result": receipt,
        }))
        .unwrap();
    let count = f.journal.events().len();

    assert!(f.pin(&case).is_err());
    assert!(f.project.rev(&case.reference()).is_err());
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn changed_check_digest_cannot_authorize_publication() {
    let mut f = Fixture::new();
    let mut case = f.case(RrPinKind::Isolated);
    case.check_digest = "0".repeat(64);
    let count = f.journal.events().len();

    assert!(f.pin(&case).is_err());
    assert!(f.project.rev(&case.reference()).is_err());
    assert_eq!(f.journal.events().len(), count);
}

#[test]
fn failed_parent_tree_can_be_retained_but_isolated_noop_cannot_pin() {
    let mut f = Fixture::new();
    let failed = Case::new(&mut f.journal, RrPinKind::Failed, &f.before);
    let isolated = Case::new(&mut f.journal, RrPinKind::Isolated, &f.before);

    assert_eq!(f.pin(&failed).unwrap()["commit"], f.parent.as_str());
    assert_eq!(f.project.rev(&failed.reference()).unwrap(), f.parent);
    let count = f.journal.events().len();
    assert!(f.pin(&isolated).is_err());
    assert!(f.project.rev(&isolated.reference()).is_err());
    assert_eq!(f.journal.events().len(), count);
}
