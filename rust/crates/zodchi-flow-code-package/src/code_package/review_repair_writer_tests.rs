use super::*;
use std::{collections::BTreeMap, fs};

const ROUND: u32 = 2;
const PARENT: &str = "1111111111111111111111111111111111111111";
const TREE: &str = "2222222222222222222222222222222222222222";

struct Fixture {
    root: PathBuf,
    journal: Journal,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("rr-writer-{:016x}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        let journal = Journal::create(&root.join("home"), "rr-writer", &json!({})).unwrap();
        Self { root, journal }
    }

    fn done(&mut self, step: &str, result: &Value) -> RrReceiptId {
        self.journal
            .append(json!({
                "kind": "done", "step": step, "round": ROUND, "attempt": 1,
                "result": result,
            }))
            .unwrap();
        RrReceiptId {
            seq: self.journal.last("done", step, 1).unwrap()["seq"]
                .as_u64()
                .unwrap(),
            digest: sha256_hex(result.to_string()),
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn fallback<'a>(
    journal: &Journal,
    source: &'a RrReceiptId,
    claimed: &'a BTreeMap<String, bool>,
    tree: &'a str,
) -> RrWriterBinding<'a> {
    rr_writer_binding(
        journal,
        RrWriterSource::Fallback {
            round: ROUND,
            input: RrInput {
                parent: PARENT,
                tree,
                repo_norm: "repo",
                claimed,
                source_step: "repair decision",
                source_seq: source.seq,
            },
            source,
        },
    )
    .unwrap()
}

#[test]
fn fix_uses_its_failed_check_and_explicit_apply_identity() {
    let mut f = Fixture::new();
    let apply = f.done("rr apply 2", &json!({"tree": PARENT}));
    let failed = f.done(
        "rr checks 2",
        &json!({"tree": TREE, "ok": false, "evidence": [{"exitCode": 1}]}),
    );
    let episode = RrEpisodeId {
        kind: crate::code_package::review_repair_episode::RrApplyKind::Reviewer,
        round: ROUND,
        parent: PARENT.into(),
        before_tree: PARENT.into(),
        repo_norm: "repo".into(),
        claimed: BTreeMap::from([("a.txt".into(), false)]),
        source_step: "repair decision".into(),
        source_seq: 1,
        intent: apply.clone(),
        apply,
    };
    let binding = rr_writer_binding(
        &f.journal,
        RrWriterSource::Fix {
            episode: &episode,
            number: 1,
            failed_tree: TREE,
            failed: &failed,
        },
    )
    .unwrap();
    assert_eq!(binding.step, "rr fix 2.1");
    assert_eq!(binding.apply_step, "rr apply fix 2.1");
    assert_eq!(binding.tree, TREE);
    assert!(rr_writer_binding(
        &f.journal,
        RrWriterSource::Fix {
            episode: &episode,
            number: 1,
            failed_tree: PARENT,
            failed: &failed,
        },
    )
    .is_err());
}

#[test]
fn candidate_must_still_be_the_pin_not_the_parent_tree() {
    let f = Fixture::new();
    let repo = f.root.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = Git::new(&repo);
    git.run(&["init", "--quiet"]).unwrap();
    git.run(&["config", "user.name", "Repair Fixture"]).unwrap();
    git.run(&["config", "user.email", "fixture@localhost"])
        .unwrap();
    git.run(&["config", "core.autocrlf", "false"]).unwrap();
    fs::write(repo.join("a.txt"), b"parent\n").unwrap();
    git.run(&["add", "--", "a.txt"]).unwrap();
    let parent_tree = git.rev("HEAD^{tree}");
    assert!(parent_tree.is_err());
    let tree = git.run(&["write-tree"]).unwrap();
    let parent = git
        .run(&["commit-tree", tree.trim(), "-m", "parent"])
        .unwrap();
    let parent = parent.trim();
    git.run(&["update-ref", "HEAD", parent]).unwrap();

    let paths = ["a.txt".to_string()];
    let scratch = f.journal.file("tmp");
    fs::create_dir_all(&scratch).unwrap();
    fs::write(repo.join("a.txt"), b"failed candidate\n").unwrap();
    let failed = git.candidate_tree(parent, &paths, &[], &scratch).unwrap();
    assert_ne!(failed, tree.trim());
    rr_verify_writer_baseline(&git, parent, &failed, &paths, &[], &scratch).unwrap();
    assert!(rr_verify_writer_snapshot(&failed, &json!({"tree": tree.trim()})).is_err());

    fs::write(repo.join("a.txt"), b"later local work\n").unwrap();
    assert!(rr_verify_writer_baseline(&git, parent, &failed, &paths, &[], &scratch).is_err());
}

#[test]
fn fallback_hands_off_only_at_the_explicit_apply_step() {
    let mut f = Fixture::new();
    let source = f.done("repair decision", &json!({"choice": "writer fallback"}));
    let claimed = BTreeMap::new();
    let binding = fallback(&f.journal, &source, &claimed, TREE);
    assert_eq!(binding.step, "rr writer fallback 2");
    assert_eq!(binding.apply_step, "rr apply 2");
    assert_eq!(
        rr_writer_gate(&f.journal, &binding).unwrap(),
        RrWriterGate::Fresh
    );
    rr_record_writer_binding(&mut f.journal, &binding).unwrap();

    for (step, expected) in [
        ("apply rr writer fallback 2", RrWriterGate::Bound),
        ("rr apply 2", RrWriterGate::RecordedApply),
    ] {
        f.journal
            .append(json!({
                "kind": "intent", "effect": "apply patch", "step": step,
                "round": ROUND, "attempt": 1,
            }))
            .unwrap();
        assert_eq!(rr_writer_gate(&f.journal, &binding).unwrap(), expected);
    }
    let changed = fallback(&f.journal, &source, &claimed, PARENT);
    assert!(rr_writer_gate(&f.journal, &changed).is_err());
}

#[test]
fn fallback_does_not_start_over_an_existing_apply() {
    let mut f = Fixture::new();
    let source = f.done("repair decision", &json!({"choice": "writer fallback"}));
    f.done("rr apply 2", &json!({"tree": TREE}));
    let claimed = BTreeMap::new();
    let binding = fallback(&f.journal, &source, &claimed, TREE);
    assert!(rr_writer_gate(&f.journal, &binding).is_err());
}

#[test]
fn scope_requires_the_exact_bound_wait_not_a_round_approval() {
    let mut f = Fixture::new();
    let source = f.done("repair decision", &json!({"choice": "writer fallback"}));
    let claimed = BTreeMap::new();
    let binding = fallback(&f.journal, &source, &claimed, TREE);
    rr_record_writer_binding(&mut f.journal, &binding).unwrap();
    f.journal
        .append(json!({
            "kind": "scope approved", "step": "apply write", "round": ROUND,
            "attempt": 1, "files": ["legacy.txt"],
        }))
        .unwrap();
    f.journal
        .append(json!({
            "kind": "waiting", "reason": "rr writer scope", "step": binding.apply_step,
            "round": ROUND, "attempt": 1, "writerStep": binding.step, "turn": binding.step,
            "writerAttempt": 1, "bindingDigest": binding.digest, "scope": ["extra.txt"],
        }))
        .unwrap();
    let wait = f.journal.last("waiting", &binding.apply_step, 1).unwrap()["seq"].clone();
    let approval = |digest: &str| {
        json!({
            "kind": "rr writer scope approved", "step": binding.apply_step, "round": ROUND,
            "attempt": 1, "bindingDigest": digest, "waitingSeq": wait, "files": ["extra.txt"],
        })
    };
    f.journal.append(approval("another binding")).unwrap();
    assert!(rr_writer_approved(&f.journal, &binding).unwrap().is_empty());

    f.journal.append(approval(&binding.digest)).unwrap();
    assert_eq!(
        rr_writer_approved(&f.journal, &binding).unwrap(),
        ["extra.txt"]
    );
}

#[test]
fn terminal_continuation_returns_its_raw_receipt_not_the_base_answer() {
    let mut f = Fixture::new();
    let source = f.done("repair decision", &json!({"choice": "writer fallback"}));
    let claimed = BTreeMap::new();
    let binding = fallback(&f.journal, &source, &claimed, TREE);
    rr_record_writer_binding(&mut f.journal, &binding).unwrap();
    let more = json!({"status": "more", "summary": "open", "questions": []});
    let result = json!({"status": "done", "summary": "collected from workspace", "questions": []});
    let turn = format!("{} continue 1", binding.step);
    f.done(&binding.step, &more);
    let terminal = f.done(&turn, &result);

    assert!(rr_writer_receipt(&f.journal, &binding, &binding.step, 1, &more).is_err());
    assert!(rr_writer_receipt(&f.journal, &binding, &turn, 1, &more).is_err());
    let receipt = rr_writer_receipt(&f.journal, &binding, &turn, 1, &result).unwrap();
    assert_eq!(receipt.step, turn);
    assert_eq!(receipt.attempt, 1);
    assert_eq!(receipt.id, terminal);
    assert_eq!(receipt.result, result);
    assert_eq!(receipt.binding_digest, binding.digest);
}
