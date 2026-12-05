use super::super::{rr_commit_effect, RrCommitInput, RrCommitPort, RrCommitted};
use super::{
    rr_prepare_confirmation_effect, ConfirmMaterial, ConfirmPrompt, Preparation, RrConfirmInputs,
    RrPreparedConfirmation, ScreenPolicy,
};
use crate::code_package::review_repair_checks::rr_checks_step;
use crate::code_package::review_repair_effects::rr_apply_step;
use crate::code_package::review_repair_episode::{
    rr_test_checked, RrApplied, RrApplyKind, RrEpisodeId, RrReceiptId,
};
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use zodchi_core::util::{sha256_hex, Result};
use zodchi_flow_engine::{git::Git, journal::Journal};

const ROUND: u32 = 2;
const BRANCH: &str = "refs/heads/main";
const FILE: &str = "file.txt";
const BEFORE: &[u8] = b"before-repair\n";
const CHECKED: &[u8] = b"reviewer-change\nchecked-fix\n";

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

fn commit(git: &Git, tree: &str) -> String {
    let raw = format!(
        "tree {tree}\nauthor Fixture <fixture@localhost> 1 +0000\n\
         committer Fixture <fixture@localhost> 1 +0000\n\nFixture\n"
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

struct Fixture {
    root: PathBuf,
    stage: Git,
    project: Git,
    journal: Journal,
    parent: String,
    before: String,
    checked: String,
}

impl Fixture {
    fn new(after: &[u8]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "zodchi-rr-confirm-{}-{:016x}",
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
            git.run(&["config", "user.name", "Fixture"]).unwrap();
            git.run(&["config", "user.email", "fixture@localhost"])
                .unwrap();
            git.run(&["config", "core.autocrlf", "false"]).unwrap();
            git.run(&["symbolic-ref", "HEAD", BRANCH]).unwrap();
            git
        };
        let stage = init("stage");
        let project = init("project");
        let before = tree(&stage, BEFORE);
        let parent = commit(&stage, &before);
        assert_eq!(tree(&project, BEFORE), before);
        assert_eq!(commit(&project, &before), parent);
        for git in [&stage, &project] {
            git.run(&["update-ref", BRANCH, &parent]).unwrap();
            git.run(&["read-tree", &parent]).unwrap();
            fs::write(git.root.join(FILE), BEFORE).unwrap();
        }
        let checked = tree(&stage, after);
        fs::write(stage.root.join(FILE), after).unwrap();
        let journal =
            Journal::create(&root.join("home"), "rr-confirm-fixture", &json!({})).unwrap();
        Self {
            root,
            stage,
            project,
            journal,
            parent,
            before,
            checked,
        }
    }

    fn append(&mut self, event: Value) -> u64 {
        self.journal.append(event).unwrap();
        self.journal.events().last().unwrap()["seq"]
            .as_u64()
            .unwrap()
    }

    fn publish(&mut self) -> RrCommitted {
        let source_seq = self.append(json!({
            "kind": "done", "step": "rr decide 2.1", "round": ROUND, "attempt": 1,
            "result": {},
        }));
        let apply_step = rr_apply_step(ROUND);
        let intent = RrReceiptId {
            seq: self.append(json!({
                "kind": "intent", "step": apply_step, "round": ROUND, "attempt": 1,
            })),
            digest: sha256_hex("fixture apply intent"),
        };
        let applied = json!({ "tree": self.checked });
        let apply = RrReceiptId {
            seq: self.append(json!({
                "kind": "done", "step": apply_step, "round": ROUND, "attempt": 1,
                "result": applied,
            })),
            digest: sha256_hex(applied.to_string()),
        };
        let step = rr_checks_step(ROUND, 0);
        let binding = json!({
            "step": step, "round": ROUND, "fixesUsed": 0, "parent": self.parent,
            "tree": self.checked, "apply": { "seq": apply.seq, "digest": apply.digest },
            "fix": null,
        });
        self.append(json!({
            "kind": "rr check bound", "step": step, "round": ROUND, "attempt": 1,
            "digest": sha256_hex(binding.to_string()), "binding": binding,
        }));
        let result = json!({ "ok": true, "tree": self.checked, "evidence": [] });
        let check = RrReceiptId {
            seq: self.append(json!({
                "kind": "done", "step": step, "round": ROUND, "attempt": 1,
                "result": result,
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
                source_step: "rr decide 2.1".into(),
                source_seq,
                intent,
                apply,
            },
            tree: self.checked.clone(),
        };
        let checked = rr_test_checked(&applied, step, check, result).unwrap();
        let paths = [FILE.to_string()];
        let input = RrCommitInput {
            round: ROUND,
            head: &applied.episode.parent,
            branch: BRANCH,
            repo_norm: "fixture",
            claimed: &paths,
            exec: &[],
            isolated: true,
            message: "Fixture: round 2\n\nVerified: none\n",
        };
        rr_commit_effect(self, &input, &checked).unwrap()
    }

    fn prepare(
        &self,
        committed: &RrCommitted,
        limit: usize,
        screen: impl FnMut(&str, &[u8], ScreenPolicy<'_>) -> Vec<String>,
    ) -> RrPreparedConfirmation {
        rr_prepare_confirmation_effect(
            &self.project,
            &self.journal,
            committed,
            &inputs(&defects()),
            |step, round, material| prepare(step, round, material, limit, screen),
        )
        .unwrap()
    }
}

impl RrCommitPort for Fixture {
    fn parts(&mut self) -> (&Git, Option<&Git>, &mut Journal) {
        (&self.stage, Some(&self.project), &mut self.journal)
    }

    fn owns(&mut self, _step: &str) -> Result<()> {
        assert_eq!(self.stage.branch().unwrap().as_deref(), Some(BRANCH));
        Ok(())
    }

    fn index_paths(&self, _parent: &str, _made: &str) -> Result<Vec<String>> {
        panic!("an isolated commit must not plan a branch-index update")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn defects() -> Value {
    json!([{ "id": "F1", "problem": "The repair must preserve the boundary." }])
}

fn inputs(defects: &Value) -> RrConfirmInputs<'_> {
    RrConfirmInputs {
        defects,
        repair_summary: "Correct the boundary.",
        sibling_paths: &[],
        sibling_blobs: &[],
        diff_sources: &[],
        owner_context: "",
    }
}

fn prepare(
    step: &str,
    round: u32,
    material: &ConfirmMaterial<'_>,
    limit: usize,
    screen: impl FnMut(&str, &[u8], ScreenPolicy<'_>) -> Vec<String>,
) -> Result<Preparation> {
    crate::code_package::review_request::review_repair_request::review_repair_prepare::prepare_confirmation(
        material,
        &ConfirmPrompt {
            step,
            round,
            remarks: &[],
            owner_suffix: "",
            limit,
        },
        screen,
    )
}

#[test]
fn isolated_request_keeps_the_explicit_checked_pair_after_head_and_checkout_drift() {
    let mut f = Fixture::new(CHECKED);
    let committed = f.publish();
    let other_tree = tree(&f.project, b"new-branch-tip\n");
    let other = commit(&f.project, &other_tree);
    f.project.run(&["update-ref", BRANCH, &other]).unwrap();
    fs::write(f.stage.root.join(FILE), b"later-dirty-checkout\n").unwrap();
    let rows = f.journal.events().to_vec();
    let check = f
        .journal
        .last("done", &rr_checks_step(ROUND, 0), 1)
        .unwrap();
    let published = f.journal.last("done", "rr commit 2", 1).unwrap();
    let mut diff = Vec::new();

    let prepared = f.prepare(&committed, usize::MAX, |label, bytes, policy| {
        if label == "diff" {
            assert!(matches!(policy, ScreenPolicy::Diff(lines) if lines.is_empty()));
            diff.extend_from_slice(bytes);
        }
        Vec::new()
    });

    assert_eq!(prepared.binding.step, "rr confirm 2");
    assert_eq!(prepared.binding.round, ROUND);
    assert_eq!(prepared.binding.before_tree, f.before);
    assert_eq!(prepared.binding.checked_tree, f.checked);
    assert_eq!(prepared.binding.commit, committed.commit);
    assert_eq!(prepared.binding.check.seq, check["seq"].as_u64().unwrap());
    assert_eq!(
        prepared.binding.check.digest,
        sha256_hex(check["result"].to_string())
    );
    assert_eq!(
        prepared.binding.publication.seq,
        published["seq"].as_u64().unwrap()
    );
    assert_eq!(
        prepared.binding.publication.digest,
        sha256_hex(published["result"].to_string())
    );
    assert_eq!(prepared.binding.diff_digest, sha256_hex(&diff));
    let Preparation::Ready(request) = prepared.preparation else {
        panic!("the screened checked diff should fit");
    };
    assert_eq!(request.hunk_ids(), ["H1"]);
    let prompt = request.body()["prompt"].as_str().unwrap();
    for text in [
        "-before-repair",
        "+reviewer-change",
        "+checked-fix",
        "F1",
        "verification.json",
        f.before.as_str(),
        f.checked.as_str(),
    ] {
        assert!(prompt.contains(text), "{text}: {prompt}");
    }
    assert!(!prompt.contains("new-branch-tip"));
    assert!(!prompt.contains("later-dirty-checkout"));
    assert_eq!(f.journal.events(), rows.as_slice());
    assert_eq!(f.project.rev(BRANCH).unwrap(), other);
    assert_eq!(
        fs::read(f.stage.root.join(FILE)).unwrap(),
        b"later-dirty-checkout\n"
    );
}

#[test]
fn oversized_and_withheld_requests_keep_the_same_unconfirmed_candidate() {
    let mut f = Fixture::new(CHECKED);
    let committed = f.publish();
    let rows = f.journal.events().to_vec();

    let oversized = f.prepare(&committed, 1, |_, _, _| Vec::new());
    assert!(matches!(
        oversized.preparation,
        Preparation::TooLarge { bytes, .. } if bytes > 1
    ));
    let withheld = f.prepare(&committed, 1, |label, _, _| {
        if label == "diff" {
            vec!["diff: fixture withholding".into()]
        } else {
            Vec::new()
        }
    });
    assert!(matches!(
        withheld.preparation,
        Preparation::Withheld(ref reasons) if reasons == &["diff: fixture withholding"]
    ));
    assert_eq!(oversized.binding, withheld.binding);
    assert_eq!(withheld.binding.commit, committed.commit);
    let reference = committed.receipt["ref"].as_str().unwrap();
    assert_eq!(f.project.rev(reference).unwrap(), committed.commit);
    assert_eq!(f.journal.events(), rows.as_slice());
}

#[test]
fn unchanged_candidate_has_an_empty_diff_but_still_carries_the_defect() {
    let mut f = Fixture::new(BEFORE);
    let committed = f.publish();
    assert_eq!(committed.receipt["unchanged"], true);
    assert!(committed.receipt["ref"].is_null());
    let prepared = f.prepare(&committed, usize::MAX, |_, _, _| Vec::new());
    assert_eq!(prepared.binding.before_tree, prepared.binding.checked_tree);
    assert_eq!(prepared.binding.commit, f.parent);
    assert_eq!(prepared.binding.diff_digest, sha256_hex(b""));
    let Preparation::Ready(request) = prepared.preparation else {
        panic!("an unchanged candidate still needs a disposition");
    };
    assert!(request.hunk_ids().is_empty());
    assert!(request.body()["prompt"].as_str().unwrap().contains("F1"));
}

#[test]
fn a_wrong_destination_or_modified_public_receipt_is_not_prepared() {
    let mut f = Fixture::new(CHECKED);
    let mut committed = f.publish();
    let rows = f.journal.events().to_vec();

    let wrong_destination = rr_prepare_confirmation_effect(
        &f.stage,
        &f.journal,
        &committed,
        &inputs(&defects()),
        |_, _, _| panic!("the isolated stage is not the commit destination"),
    );
    assert_eq!(
        wrong_destination.err().unwrap().0,
        "Repair confirmation does not match the commit destination."
    );

    committed.receipt["tree"] = json!(f.before);
    let modified = rr_prepare_confirmation_effect(
        &f.project,
        &f.journal,
        &committed,
        &inputs(&defects()),
        |_, _, _| panic!("a modified commit receipt must not be prepared"),
    );
    assert_eq!(
        modified.err().unwrap().0,
        "Repair confirmation commit receipt differs."
    );
    assert_eq!(f.journal.events(), rows.as_slice());
}
