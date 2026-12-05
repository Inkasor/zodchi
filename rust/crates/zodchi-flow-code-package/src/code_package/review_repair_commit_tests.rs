use super::{rr_commit_effect, RrCommitInput, RrCommitPort, RrCommitted};
use crate::code_package::review_repair_checks::{rr_checks_step, rr_commit_step};
use crate::code_package::review_repair_effects::rr_apply_step;
use crate::code_package::review_repair_episode::{
    rr_test_checked, RrApplied, RrApplyKind, RrChecked, RrEpisodeId, RrReceiptId,
};
use serde_json::{json, Value};
use std::{fmt::Write as _, fs, path::PathBuf};
use zodchi_core::util::{sha256_hex, Result};
use zodchi_flow_engine::{git::Git, journal::Journal};

const ID: &str = "rr-commit-test";
const ROUND: u32 = 2;
const BRANCH: &str = "refs/heads/main";
const FILE: &str = "file.txt";
const MESSAGE: &str = "Fixture: round 2\n\nVerified: none\n";
const BEFORE: &[u8] = b"before\n";
const AFTER: &[u8] = b"checked\n";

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

fn commit(git: &Git, tree: &str, parents: &[&str], message: &str) -> String {
    let mut raw = format!("tree {tree}\n");
    for parent in parents {
        writeln!(&mut raw, "parent {parent}").unwrap();
    }
    raw.push_str("author Commit Test <fixture@localhost> 1 +0000\n");
    raw.push_str("committer Commit Test <fixture@localhost> 1 +0000\n\n");
    raw.push_str(message);
    git.run_env(
        &["hash-object", "-t", "commit", "-w", "--stdin"],
        &[],
        Some(raw.as_bytes()),
    )
    .unwrap()
    .trim()
    .to_string()
}

struct Fixture {
    root: PathBuf,
    git: Git,
    project: Option<Git>,
    journal: Journal,
    parent: String,
    before: String,
    after: String,
}

impl Fixture {
    fn new(isolated: bool) -> Self {
        let root = std::env::temp_dir().join(format!(
            "zodchi-rr-commit-{}-{:016x}",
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
            git.run(&["config", "user.name", "Commit Test"]).unwrap();
            git.run(&["config", "user.email", "fixture@localhost"])
                .unwrap();
            git.run(&["config", "core.autocrlf", "false"]).unwrap();
            git.run(&["symbolic-ref", "HEAD", BRANCH]).unwrap();
            git
        };
        let git = init("stage");
        let project = isolated.then(|| init("project"));
        let before = tree(&git, BEFORE);
        let parent = commit(&git, &before, &[], "Base\n");
        for repo in std::iter::once(&git).chain(project.iter()) {
            assert_eq!(tree(repo, BEFORE), before);
            assert_eq!(commit(repo, &before, &[], "Base\n"), parent);
            repo.run(&["update-ref", BRANCH, &parent]).unwrap();
            repo.run(&["read-tree", &parent]).unwrap();
            fs::write(repo.root.join(FILE), BEFORE).unwrap();
        }
        let after = tree(&git, AFTER);
        fs::write(git.root.join(FILE), AFTER).unwrap();
        let journal = Journal::create(&root.join("home"), ID, &json!({})).unwrap();
        Self {
            root,
            git,
            project,
            journal,
            parent,
            before,
            after,
        }
    }

    fn append(&mut self, event: Value) -> u64 {
        self.journal.append(event).unwrap();
        self.journal.events().last().unwrap()["seq"]
            .as_u64()
            .unwrap()
    }

    fn checked(&mut self, tree: &str) -> RrChecked {
        let source_seq = self.append(json!({
            "kind": "done", "step": "decision", "round": ROUND, "attempt": 1, "result": {},
        }));
        let intent = RrReceiptId {
            seq: self.append(json!({
                "kind": "intent", "step": rr_apply_step(ROUND), "round": ROUND, "attempt": 1,
            })),
            digest: sha256_hex("fixture apply intent"),
        };
        let applied = json!({ "tree": self.before });
        let apply = RrReceiptId {
            seq: self.append(json!({
                "kind": "done", "step": rr_apply_step(ROUND), "round": ROUND, "attempt": 1,
                "result": applied,
            })),
            digest: sha256_hex(applied.to_string()),
        };
        let step = rr_checks_step(ROUND, 0);
        let binding = json!({
            "step": step, "round": ROUND, "fixesUsed": 0, "parent": self.parent, "tree": tree,
            "apply": { "seq": apply.seq, "digest": apply.digest }, "fix": null,
        });
        self.append(json!({
            "kind": "rr check bound", "step": step, "round": ROUND, "attempt": 1,
            "digest": sha256_hex(binding.to_string()), "binding": binding,
        }));
        let result = json!({ "ok": true, "tree": tree, "evidence": [] });
        let check = RrReceiptId {
            seq: self.append(json!({
                "kind": "done", "step": step, "round": ROUND, "attempt": 1, "result": result,
            })),
            digest: sha256_hex(result.to_string()),
        };
        let applied = RrApplied {
            episode: RrEpisodeId {
                kind: RrApplyKind::Reviewer,
                round: ROUND,
                parent: self.parent.clone(),
                before_tree: self.before.clone(),
                repo_norm: "fixture".into(),
                claimed: [(FILE.into(), false)].into(),
                source_step: "decision".into(),
                source_seq,
                intent,
                apply,
            },
            tree: tree.to_string(),
        };
        rr_test_checked(&applied, step, check, result).unwrap()
    }

    fn passing(&mut self) -> RrChecked {
        let after = self.after.clone();
        self.checked(&after)
    }

    fn publish(&mut self, checked: &RrChecked) -> Result<RrCommitted> {
        let head = self.parent.clone();
        let paths = [FILE.to_string()];
        let input = RrCommitInput {
            round: ROUND,
            head: &head,
            branch: BRANCH,
            repo_norm: "fixture",
            claimed: &paths,
            exec: &[],
            isolated: self.project.is_some(),
            message: MESSAGE,
        };
        rr_commit_effect(self, &input, checked)
    }

    fn pending(&mut self, checked: &RrChecked, made: &str) -> String {
        let proof = checked.proof();
        let e = &proof.episode;
        let root = fs::canonicalize(&self.git.root).unwrap();
        let binding = json!({
            "root": root.to_str().unwrap(), "mode": "branch", "branch": BRANCH, "ref": BRANCH,
            "old": e.parent, "commit": made, "tree": proof.tree, "message": MESSAGE,
            "paths": [FILE], "exec": [],
            "episode": {
                "kind": "reviewer", "round": e.round, "parent": e.parent, "beforeTree": e.before_tree,
                "repoNorm": e.repo_norm, "claimed": e.claimed,
                "source": { "step": e.source_step, "seq": e.source_seq },
                "intent": { "seq": e.intent.seq, "digest": e.intent.digest },
                "apply": { "seq": e.apply.seq, "digest": e.apply.digest },
            },
            "check": {
                "step": proof.check_step, "attempt": proof.check_attempt,
                "seq": proof.check.seq, "digest": proof.check.digest, "fix": null,
                "fixesUsed": proof.fixes_used,
            },
        });
        let digest = sha256_hex(binding.to_string());
        let seq = self.append(json!({
            "kind": "intent", "effect": "rr commit", "step": rr_commit_step(ROUND),
            "round": ROUND, "attempt": 1, "digest": digest, "binding": binding,
        }));
        self.append(json!({
            "kind": "index planned", "step": rr_commit_step(ROUND), "round": ROUND, "attempt": 1,
            "intentSeq": seq, "intentDigest": digest, "paths": [FILE],
        }));
        format!("zodchi rr {ID} {seq} {digest}")
    }

    fn made(&self) -> String {
        commit(&self.git, &self.after, &[&self.parent], MESSAGE)
    }

    fn move_ref(&self, made: &str, marker: &str) {
        self.git
            .run(&[
                "update-ref",
                "--create-reflog",
                "--no-deref",
                "-m",
                marker,
                BRANCH,
                made,
                &self.parent,
            ])
            .unwrap();
    }

    fn index(&self) -> Vec<u8> {
        fs::read(self.git.root.join(".git").join("index")).unwrap()
    }

    fn stage_later(&self) {
        fs::write(self.git.root.join(FILE), b"later staging\n").unwrap();
        self.git.run(&["add", "--", FILE]).unwrap();
    }
}

impl RrCommitPort for Fixture {
    fn parts(&mut self) -> (&Git, Option<&Git>, &mut Journal) {
        (&self.git, self.project.as_ref(), &mut self.journal)
    }

    fn owns(&mut self, _step: &str) -> Result<()> {
        assert_eq!(self.git.branch().unwrap().as_deref(), Some(BRANCH));
        Ok(())
    }

    fn index_paths(&self, parent: &str, made: &str) -> Result<Vec<String>> {
        let mut paths = Vec::new();
        if self.git.exists_at(parent, FILE)? || self.git.exists_at(made, FILE)? {
            paths.push(FILE.to_string());
        }
        Ok(paths)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn before_intent_an_unreferenced_object_is_not_publication() {
    let mut f = Fixture::new(false);
    let checked = f.passing();
    let _orphan = f.made();
    f.journal.load_for_shutdown().unwrap();
    assert_eq!(f.git.rev(BRANCH).unwrap(), f.parent);

    let result = f.publish(&checked).unwrap();
    let step = rr_commit_step(ROUND);
    let intent = f.journal.last("intent", &step, 1).unwrap();
    assert_eq!(intent["binding"]["commit"], result.commit);
    assert_eq!(intent["binding"]["check"]["seq"], checked.proof().check.seq);
    assert_eq!(intent["digest"], sha256_hex(intent["binding"].to_string()));
    assert_eq!(f.git.rev(BRANCH).unwrap(), result.commit);
    assert_eq!(result.tree, f.after);
    assert_eq!(
        f.git.rev(&format!("{}^{{tree}}", result.commit)).unwrap(),
        f.after
    );
    assert_eq!(
        f.git.rev(&format!("{}^1", result.commit)).unwrap(),
        f.parent
    );
    assert!(f.git.rev(&format!("{}^2", result.commit)).is_err());
    assert_eq!(
        f.journal.last("done", &step, 1).unwrap()["result"],
        result.receipt
    );
}

#[test]
fn recorded_object_is_reused_before_the_ref_move() {
    let mut f = Fixture::new(false);
    let checked = f.passing();
    let made = f.made();
    f.pending(&checked, &made);
    f.journal.load_for_shutdown().unwrap();
    let step = rr_commit_step(ROUND);
    assert_eq!(f.git.rev(BRANCH).unwrap(), f.parent);
    assert_eq!(
        f.journal.unknown_file_step(),
        Some((step.as_str(), json!([FILE])))
    );

    let result = f.publish(&checked).unwrap();
    assert_eq!(result.commit, made);
    assert_eq!(f.git.rev(BRANCH).unwrap(), made);
    assert_eq!(f.git.run(&["write-tree"]).unwrap().trim(), f.after);
    assert_eq!(f.journal.all("intent", &step, 1).len(), 1);
    assert_eq!(f.journal.all("index planned", &step, 1).len(), 1);
    assert!(f.journal.unknown_file_step().is_none());
}

#[test]
fn recorded_ref_move_is_settled_once() {
    let mut f = Fixture::new(false);
    let checked = f.passing();
    let made = f.made();
    let marker = f.pending(&checked, &made);
    f.git.reset_index_paths(&made, &[FILE.into()]).unwrap();
    f.move_ref(&made, &marker);
    f.journal.load_for_shutdown().unwrap();

    let result = f.publish(&checked).unwrap();
    assert_eq!(result.commit, made);
    f.journal.load_for_shutdown().unwrap();
    let count = f.journal.events().len();
    assert_eq!(f.publish(&checked).unwrap().receipt, result.receipt);
    assert_eq!(f.journal.events().len(), count);
    assert_eq!(f.journal.all("done", &rr_commit_step(ROUND), 1).len(), 1);
}

#[test]
fn moved_tip_without_the_recorded_transition_is_not_adopted() {
    let mut f = Fixture::new(false);
    let checked = f.passing();
    let made = f.made();
    f.pending(&checked, &made);
    f.move_ref(&made, "foreign update");
    let count = f.journal.events().len();
    let index = f.index();

    assert!(f.publish(&checked).is_err());
    assert_eq!(f.journal.events().len(), count);
    assert_eq!(f.git.rev(BRANCH).unwrap(), made);
    assert_eq!(f.index(), index);
}

#[test]
fn recorded_transition_to_a_merge_is_not_publication() {
    let mut f = Fixture::new(false);
    let checked = f.passing();
    let other = commit(&f.git, &f.before, &[], "Other base\n");
    let merge = commit(&f.git, &f.after, &[&f.parent, &other], MESSAGE);
    let marker = f.pending(&checked, &merge);
    f.move_ref(&merge, &marker);
    let count = f.journal.events().len();

    assert!(f.publish(&checked).is_err());
    assert_eq!(f.journal.events().len(), count);
    assert_eq!(f.git.rev(BRANCH).unwrap(), merge);
}

#[test]
fn a_passing_token_for_another_candidate_is_refused() {
    let mut f = Fixture::new(false);
    let checked = f.passing();
    fs::write(f.git.root.join(FILE), b"not the checked candidate\n").unwrap();
    let index = f.index();
    let count = f.journal.events().len();

    assert!(f.publish(&checked).is_err());
    assert_eq!(f.journal.events().len(), count);
    assert_eq!(f.git.rev(BRANCH).unwrap(), f.parent);
    assert_eq!(f.index(), index);
}

#[test]
fn neither_public_token_edits_nor_duplicate_terminal_receipts_are_admitted() {
    let mut f = Fixture::new(false);
    let mut checked = f.passing();
    let count = f.journal.events().len();
    checked.fixes_used = 1;
    assert!(f.publish(&checked).is_err());
    assert_eq!(f.journal.events().len(), count);

    checked.fixes_used = 0;
    f.append(json!({
        "kind": "done", "step": rr_checks_step(ROUND, 0), "round": ROUND, "attempt": 1,
        "result": checked.checks,
    }));
    assert!(f.publish(&checked).is_err());
    assert_eq!(f.journal.events().len(), count + 1);
    assert_eq!(f.git.rev(BRANCH).unwrap(), f.parent);
}

#[test]
fn checked_noop_in_either_mode_has_no_ref_or_index_transition() {
    for isolated in [false, true] {
        let mut f = Fixture::new(isolated);
        let before = f.before.clone();
        let checked = f.checked(&before);
        f.stage_later();
        fs::write(f.git.root.join(FILE), BEFORE).unwrap();
        let index = f.index();
        let log = f.git.root.join(".git").join("logs").join(BRANCH);
        let old_log = fs::read(&log).unwrap();

        let result = f.publish(&checked).unwrap();
        assert_eq!(result.commit, f.parent);
        assert_eq!(result.tree, f.before);
        assert_eq!(result.receipt["unchanged"], true);
        assert_eq!(f.git.rev(BRANCH).unwrap(), f.parent);
        assert_eq!(fs::read(log).unwrap(), old_log);
        assert_eq!(f.index(), index);
        assert!(f.journal.unknown_file_step().is_none());
        assert!(f.journal.last("intent", "rr pin isolated 2", 1).is_none());
        if let Some(project) = &f.project {
            assert!(project
                .rev("refs/zodchi/rr/isolated/rr-commit-test/2")
                .is_err());
        }
    }
}

#[test]
fn staging_after_the_ref_move_survives_settlement_and_replay() {
    let mut f = Fixture::new(false);
    let checked = f.passing();
    let made = f.made();
    let marker = f.pending(&checked, &made);
    f.git.reset_index_paths(&made, &[FILE.into()]).unwrap();
    f.move_ref(&made, &marker);
    f.stage_later();
    let index = f.index();
    f.journal.load_for_shutdown().unwrap();

    assert_eq!(f.publish(&checked).unwrap().commit, made);
    assert_eq!(f.index(), index);
    assert!(f.journal.unknown_file_step().is_none());
    assert_eq!(f.publish(&checked).unwrap().commit, made);
    assert_eq!(f.index(), index);
}

#[test]
fn isolated_commit_uses_the_rr_pin_and_leaves_both_indexes_and_branches_alone() {
    let mut f = Fixture::new(true);
    let checked = f.passing();
    let index = f.index();
    let project_index = f.project.as_ref().unwrap().root.join(".git").join("index");
    let project_before = fs::read(&project_index).unwrap();

    let result = f.publish(&checked).unwrap();
    let project = f.project.as_ref().unwrap();
    let reference = "refs/zodchi/rr/isolated/rr-commit-test/2";
    assert_eq!(result.receipt["ref"], reference);
    assert_eq!(project.rev(reference).unwrap(), result.commit);
    assert_eq!(project.rev(BRANCH).unwrap(), f.parent);
    assert_eq!(f.git.rev(BRANCH).unwrap(), f.parent);
    assert!(f.git.rev(reference).is_err());
    assert_eq!(
        project.rev(&format!("{}^{{tree}}", result.commit)).unwrap(),
        f.after
    );
    assert_eq!(f.index(), index);
    assert_eq!(fs::read(project_index).unwrap(), project_before);
    assert!(f.journal.last("done", "rr pin isolated 2", 1).is_some());
}
