use super::*;
use crate::code_package::review_repair_effects::rr_record_reviewer_intent;
use std::{collections::VecDeque, fs};

const ROUND: u32 = 2;
const PARENT: &str = "1111111111111111111111111111111111111111";
const BEFORE: &str = "2222222222222222222222222222222222222222";
const FIRST: &str = "3333333333333333333333333333333333333333";
const FIXED: &str = "4444444444444444444444444444444444444444";

struct Fixture {
    root: PathBuf,
    git: Git,
    journal: Journal,
    parent: String,
    before: String,
    after: String,
    extra: String,
    claimed: BTreeMap<String, bool>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("rr-episode-{:016x}", rand::random::<u64>()));
        fs::create_dir(&root).unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let journal = Journal::create(&root.join("home"), "rr-episode", &json!({})).unwrap();
        let mut fixture = Self {
            root,
            git: Git::new(&repo),
            journal,
            parent: String::new(),
            before: String::new(),
            after: String::new(),
            extra: String::new(),
            claimed: BTreeMap::from([("a.txt".into(), false), ("b.txt".into(), false)]),
        };
        let git = &fixture.git;
        git.run(&["init", "--quiet"]).unwrap();
        git.run(&["config", "user.name", "Repair Test"]).unwrap();
        git.run(&["config", "user.email", "repair@localhost"])
            .unwrap();
        git.run(&["config", "core.autocrlf", "false"]).unwrap();
        git.run(&["config", "commit.gpgsign", "false"]).unwrap();
        fs::write(repo.join("a.txt"), b"before\n").unwrap();
        fs::write(repo.join("b.txt"), b"keep\n").unwrap();
        git.run(&["add", "--", "a.txt", "b.txt"]).unwrap();
        fixture.before = git.run(&["write-tree"]).unwrap().trim().into();
        fixture.parent = git
            .run(&["commit-tree", &fixture.before, "-m", "before"])
            .unwrap()
            .trim()
            .into();
        fs::write(repo.join("a.txt"), b"after\n").unwrap();
        git.run(&["add", "--", "a.txt"]).unwrap();
        fixture.after = git.run(&["write-tree"]).unwrap().trim().into();
        fs::write(repo.join("b.txt"), b"unrelated\n").unwrap();
        git.run(&["add", "--", "b.txt"]).unwrap();
        fixture.extra = git.run(&["write-tree"]).unwrap().trim().into();
        fixture
    }

    fn input(&self) -> RrInput<'_> {
        RrInput {
            parent: &self.parent,
            tree: &self.before,
            repo_norm: "repo",
            claimed: &self.claimed,
            source_step: "repair decision",
            source_seq: 1,
        }
    }

    fn intent(&mut self, source_round: u32) -> Value {
        let plan_digest = sha256_hex("saved repair proposal");
        let source = json!({ "step": "repair decision", "seq": 1, "planDigest": plan_digest });
        self.journal
            .append(json!({
                "kind": "done", "step": "repair decision", "round": source_round, "attempt": 1,
                "result": { "planDigest": plan_digest },
            }))
            .unwrap();
        let mut plan = patch::Plan {
            writes: BTreeMap::from([("a.txt".into(), Some(b"after\n".to_vec()))]),
            before: BTreeMap::from([(
                "a.txt".into(),
                Some(self.git.blob_of(b"before\n").unwrap()),
            )]),
            after: BTreeMap::from([("a.txt".into(), Some(self.git.blob_of(b"after\n").unwrap()))]),
            exec: vec![],
            modes: BTreeMap::new(),
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(self.git.root.join("a.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777;
            plan.modes.insert("a.txt".into(), mode);
        }
        #[cfg(not(unix))]
        plan.modes.clear();

        let data = json!({
            "round": ROUND, "parent": self.parent, "tree": self.before, "repoNorm": "repo",
            "claimed": self.claimed, "source": source, "plan": plan.to_json(),
        });
        let digest = sha256_hex(data.to_string());
        rr_record_reviewer_intent(
            &mut self.journal,
            &rr_apply_step(ROUND),
            ROUND,
            1,
            json!({ "digest": digest, "data": data }),
        )
        .unwrap();
        json!({
            "paths": ["a.txt"], "exec": [], "claimAdded": [], "source": source,
            "tree": self.before, "intentDigest": digest,
        })
    }

    fn done(&mut self, receipt: &Value) {
        self.journal
            .append(json!({
                "kind": "done", "step": rr_apply_step(ROUND), "round": ROUND,
                "attempt": 1, "result": receipt,
            }))
            .unwrap();
    }
}

#[test]
fn production_intent_is_discoverable_and_requires_its_done() {
    let mut f = Fixture::new();
    let receipt = f.intent(ROUND);
    let (step, paths) = f.journal.unknown_file_step().unwrap();
    assert_eq!(step, rr_apply_step(ROUND));
    assert_eq!(paths, json!(["a.txt"]));
    assert!(rr_reviewer_applied(&f.git, &f.journal, ROUND, &f.input(), &f.after).is_err());

    f.done(&receipt);
    f.journal.load().unwrap();
    assert!(f.journal.unknown_file_step().is_none());
    let applied = rr_reviewer_applied(&f.git, &f.journal, ROUND, &f.input(), &f.after).unwrap();
    assert_eq!(applied.episode.kind, RrApplyKind::Reviewer);
    assert_eq!(applied.episode.before_tree, f.before);
    assert_eq!(applied.tree, f.after);
    assert_eq!(applied.episode.intent.seq, 2);
    assert_eq!(applied.episode.intent.digest, receipt["intentDigest"]);
    assert_eq!(applied.episode.apply, id(3, &receipt));
}

#[test]
fn completed_apply_without_its_saved_artifact_is_not_admitted() {
    let mut f = Fixture::new();
    let receipt = f.intent(ROUND);
    f.done(&receipt);
    let intent = f.journal.last("intent", &rr_apply_step(ROUND), 1).unwrap();
    fs::remove_file(f.journal.file(intent["plan"].as_str().unwrap())).unwrap();
    assert!(rr_reviewer_applied(&f.git, &f.journal, ROUND, &f.input(), &f.after).is_err());
}

#[test]
fn matching_plan_digest_from_another_round_is_not_admitted() {
    let mut f = Fixture::new();
    let receipt = f.intent(ROUND - 1);
    f.done(&receipt);
    assert!(rr_reviewer_applied(&f.git, &f.journal, ROUND, &f.input(), &f.after).is_err());
}

#[test]
fn postimage_must_include_the_repair_and_exclude_unrecorded_changes() {
    let mut f = Fixture::new();
    let receipt = f.intent(ROUND);
    f.done(&receipt);
    assert!(rr_reviewer_applied(&f.git, &f.journal, ROUND, &f.input(), &f.before).is_err());
    assert!(rr_reviewer_applied(&f.git, &f.journal, ROUND, &f.input(), &f.extra).is_err());
}

fn id(seq: u64, result: &Value) -> RrReceiptId {
    RrReceiptId {
        seq,
        digest: sha256_hex(result.to_string()),
    }
}

fn applied() -> RrApplied {
    RrApplied {
        episode: RrEpisodeId {
            kind: RrApplyKind::Reviewer,
            round: ROUND,
            parent: PARENT.into(),
            before_tree: BEFORE.into(),
            repo_norm: "repo".into(),
            claimed: BTreeMap::new(),
            source_step: "repair decision".into(),
            source_seq: 1,
            intent: id(2, &json!("intent")),
            apply: id(3, &json!("apply")),
        },
        tree: FIRST.into(),
    }
}

fn checkpoint(m: u32, seq: u64, tree: &str, ok: bool) -> RrCheckpoint {
    let result = json!({
        "tree": tree, "ok": ok, "evidence": [{ "exitCode": if ok { 0 } else { 1 } }],
    });
    RrCheckpoint {
        step: rr_checks_step(ROUND, m),
        attempt: 1,
        done: id(seq, &result),
        result,
    }
}

#[derive(Default)]
struct Script {
    checks: VecDeque<RrCheckResult<RrCheckpoint>>,
    fixes: VecDeque<RrFixed>,
    seen: Vec<String>,
    check_sources: Vec<(RrReceiptId, Option<RrReceiptId>)>,
}

impl RrEpisodePort for Script {
    fn check(&mut self, key: &RrCheckKey<'_>) -> RrCheckResult<RrCheckpoint> {
        self.seen.push(rr_checks_step(key.round, key.fixes_used));
        self.check_sources.push((
            RrReceiptId {
                seq: key.apply_seq,
                digest: key.apply_digest.into(),
            },
            key.last_fix.map(|(seq, digest)| RrReceiptId {
                seq,
                digest: digest.into(),
            }),
        ));
        self.checks.pop_front().expect("unexpected check")
    }

    fn next_fix(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        used: u32,
        history: &[(Option<String>, Value)],
    ) -> RrCheckResult<RrFixed> {
        assert_eq!(history.last().unwrap().1, failed.result);
        self.seen.push(rr_fix_step(episode.round, used + 1));
        Ok(self.fixes.pop_front().expect("unexpected fix"))
    }

    fn exhausted(
        &mut self,
        episode: &RrEpisodeId,
        failed: &RrCheckpoint,
        history: &[(Option<String>, Value)],
    ) -> RrCheckResult<()> {
        assert_eq!(failed.step, rr_checks_step(episode.round, 3));
        assert_eq!(history.len(), 4);
        self.seen.push("retain failed tree".into());
        Ok(())
    }
}

#[test]
fn replayed_fix_binds_the_next_check_and_is_counted_on_success() {
    let start = applied();
    let fixed = id(5, &json!("saved fix application"));
    let pass = checkpoint(1, 6, FIXED, true);
    let terminal = pass.done.clone();
    let result = pass.result.clone();
    let mut port = Script {
        checks: VecDeque::from([Ok(checkpoint(0, 4, FIRST, false)), Ok(pass)]),
        fixes: VecDeque::from([RrFixed {
            tree: FIXED.into(),
            done: fixed.clone(),
        }]),
        ..Script::default()
    };
    let checked = rr_checked_effect(&start, &mut port).unwrap();
    assert_eq!(port.seen, ["rr checks 2", "rr fix 2.1", "rr checks 2.1"]);
    assert_eq!(
        port.check_sources,
        [
            (start.episode.apply.clone(), None),
            (start.episode.apply, Some(fixed.clone())),
        ]
    );
    assert_eq!(checked.before_tree, BEFORE);
    assert_eq!(checked.fixes_used, 1);
    assert_eq!(checked.checks, result);
    assert_eq!(checked.proof().check_step, "rr checks 2.1");
    assert_eq!(checked.proof().check, terminal);
    assert_eq!(checked.proof().last_fix.as_ref(), Some(&fixed));
}

#[test]
fn unknown_check_outcome_never_requests_a_fix() {
    let mut port = Script {
        checks: VecDeque::from([Err(RrCheckError::Stopped)]),
        ..Script::default()
    };
    assert!(matches!(
        rr_checked_effect(&applied(), &mut port),
        Err(RrCheckError::Stopped)
    ));
    assert_eq!(port.seen, ["rr checks 2"]);
}

#[test]
fn passing_receipt_for_another_candidate_does_not_mint_a_token() {
    let mut port = Script {
        checks: VecDeque::from([Ok(checkpoint(0, 4, FIXED, true))]),
        ..Script::default()
    };
    assert!(matches!(
        rr_checked_effect(&applied(), &mut port),
        Err(RrCheckError::Evidence(_))
    ));
    assert_eq!(port.seen, ["rr checks 2"]);
}

#[test]
fn a_fix_apply_cannot_precede_the_failure_that_authorized_it() {
    let mut port = Script {
        checks: VecDeque::from([Ok(checkpoint(0, 5, FIRST, false))]),
        fixes: VecDeque::from([RrFixed {
            tree: FIXED.into(),
            done: id(4, &json!("earlier fix")),
        }]),
        ..Script::default()
    };
    assert!(matches!(
        rr_checked_effect(&applied(), &mut port),
        Err(RrCheckError::Evidence(_))
    ));
    assert_eq!(port.seen, ["rr checks 2", "rr fix 2.1"]);
}

#[test]
fn third_failed_fix_retains_the_tree_without_requesting_another_turn() {
    let mut port = Script {
        checks: (0..=3)
            .map(|m| Ok(checkpoint(m, 4 + 2 * u64::from(m), FIRST, false)))
            .collect(),
        fixes: (0..3)
            .map(|m| RrFixed {
                tree: FIRST.into(),
                done: id(5 + 2 * m, &json!(m)),
            })
            .collect(),
        ..Script::default()
    };
    assert!(matches!(
        rr_checked_effect(&applied(), &mut port),
        Err(RrCheckError::Stopped)
    ));
    assert_eq!(
        port.seen,
        [
            "rr checks 2",
            "rr fix 2.1",
            "rr checks 2.1",
            "rr fix 2.2",
            "rr checks 2.2",
            "rr fix 2.3",
            "rr checks 2.3",
            "retain failed tree",
        ]
    );
}
