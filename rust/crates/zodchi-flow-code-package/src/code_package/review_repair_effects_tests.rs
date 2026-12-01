use super::{
    review_repair_effects::{
        rr_apply_effect, rr_apply_step, rr_path_facts, RrApplyLog, RrApplySaved, RrInput, RR_APPLY,
    },
    review_repair_plan::{PathFact, PlannedWrite, RepairPlan},
    GatewayError, Git, Result,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, UNIX_EPOCH},
};
use zodchi_flow_engine::claims;

struct Fixture {
    root: PathBuf,
    git: Git,
    parent: String,
    tree: String,
    repo_norm: String,
    claimed: BTreeMap<String, bool>,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "zodchi-rr-effects-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let git = Git::new(&root);
        git.run(&["init", "-q", "-b", "main", "--template="])
            .unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        fs::write(root.join("code.txt"), b"base\n").unwrap();
        fs::write(root.join("sibling.txt"), b"base\n").unwrap();
        fs::write(root.join("binary.dat"), b"a\0b").unwrap();
        git.run(&["add", "--", "code.txt", "sibling.txt", "binary.dat"])
            .unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "Fixture",
        ])
        .unwrap();
        let parent = git.rev("HEAD").unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let repo_norm = claims::norm(root.to_str().unwrap()).unwrap();
        let claimed = ["code.txt", "new.txt", "sibling.txt"]
            .into_iter()
            .map(|path| (path.to_owned(), false))
            .collect();
        Self {
            root,
            git,
            parent,
            tree,
            repo_norm,
            claimed,
        }
    }

    fn input(&self) -> RrInput<'_> {
        RrInput {
            parent: &self.parent,
            tree: &self.tree,
            repo_norm: &self.repo_norm,
            claimed: &self.claimed,
            source_step: "rr decide 2.0",
            source_seq: 17,
        }
    }

    fn plan(&self) -> RepairPlan {
        RepairPlan {
            summary: "Repair F1".into(),
            writes: vec![
                PlannedWrite {
                    path: "code.txt".into(),
                    before: Some(self.git.rev("HEAD:code.txt").unwrap()),
                    content: b"repaired\n".to_vec(),
                    must_fix_ids: vec!["F1".into()],
                },
                PlannedWrite {
                    path: "new.txt".into(),
                    before: None,
                    content: b"new\n".to_vec(),
                    must_fix_ids: vec!["F1".into()],
                },
            ],
        }
    }

    fn apply(&self, plan: &RepairPlan, log: &mut Script) -> Result<Value> {
        rr_apply_effect(&self.git, 2, &self.input(), plan, log)
    }

    fn assert_untouched(&self) {
        assert_eq!(fs::read(self.root.join("code.txt")).unwrap(), b"base\n");
        assert!(!self.root.join("new.txt").exists());
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[derive(Default)]
struct Script {
    intent: Option<Value>,
    done: Option<Value>,
    cut_after_intent: bool,
    cut_before_done: bool,
    intents_written: usize,
    receipts_written: usize,
}

impl RrApplyLog for Script {
    fn load(&self) -> Result<RrApplySaved> {
        Ok(RrApplySaved {
            intent: self.intent.clone(),
            done: self.done.clone(),
        })
    }

    fn owns(&mut self) -> Result<()> {
        Ok(())
    }

    fn save_intent(&mut self, intent: Value) -> Result<()> {
        assert!(self.intent.is_none());
        self.intents_written += 1;
        self.intent = Some(intent);
        if self.cut_after_intent {
            return Err(GatewayError("cut after intent".into()));
        }
        Ok(())
    }

    fn save_done(&mut self, done: Value) -> Result<()> {
        assert!(self.intent.is_some());
        assert!(self.done.is_none());
        if self.cut_before_done {
            return Err(GatewayError("cut before done".into()));
        }
        self.receipts_written += 1;
        self.done = Some(done);
        Ok(())
    }
}

#[test]
fn facts_are_from_the_pinned_tree_even_when_the_checkout_differs() {
    let f = Fixture::new();
    let mut claimed = f.claimed.clone();
    claimed.insert("binary.dat".into(), false);
    claimed.insert("code.txt/child".into(), false);
    fs::write(f.root.join("code.txt"), b"local edit\n").unwrap();
    fs::write(f.root.join("new.txt"), b"local creation\n").unwrap();

    let facts = rr_path_facts(&f.git, &f.tree, &claimed).unwrap();
    assert_eq!(facts.len(), claimed.len());
    let expected = f.git.rev("HEAD:code.txt").unwrap();
    assert!(matches!(
        &facts["code.txt"],
        PathFact::Regular { blob, is_text: true } if blob == &expected
    ));
    assert!(matches!(
        &facts["binary.dat"],
        PathFact::Regular { is_text: false, .. }
    ));
    assert!(matches!(&facts["new.txt"], PathFact::Absent));
    assert!(matches!(&facts["code.txt/child"], PathFact::NotRegular));
}

#[test]
fn saved_admission_applies_once_and_done_replays_without_rewriting() {
    let f = Fixture::new();
    let plan = f.plan();
    let mut log = Script::default();

    assert_eq!(RR_APPLY, "rr apply");
    assert_eq!(rr_apply_step(2), "rr apply 2");
    let done = f.apply(&plan, &mut log).unwrap();
    assert_eq!(done["paths"], json!(["code.txt", "new.txt"]));
    assert_eq!(done["claimAdded"], json!([]));
    assert_eq!(done["source"]["seq"], 17);
    let intent = log.intent.as_ref().unwrap();
    assert_eq!(intent["data"]["parent"], f.parent);
    assert_eq!(intent["data"]["tree"], f.tree);
    assert_eq!(intent["data"]["source"]["step"], "rr decide 2.0");
    assert_eq!(done["intentDigest"], intent["digest"]);
    assert_eq!(fs::read(f.root.join("code.txt")).unwrap(), b"repaired\n");
    assert_eq!(fs::read(f.root.join("new.txt")).unwrap(), b"new\n");

    fs::write(f.root.join("code.txt"), b"later fix\n").unwrap();
    assert_eq!(f.apply(&plan, &mut log).unwrap(), done);
    assert_eq!(fs::read(f.root.join("code.txt")).unwrap(), b"later fix\n");
    assert_eq!((log.intents_written, log.receipts_written), (1, 1));

    let other_answer = RrInput {
        source_seq: 18,
        ..f.input()
    };
    assert!(rr_apply_effect(&f.git, 2, &other_answer, &plan, &mut log).is_err());
}

#[test]
fn cut_after_intent_resumes_from_exact_preimages() {
    let f = Fixture::new();
    let plan = f.plan();
    let mut log = Script {
        cut_after_intent: true,
        ..Script::default()
    };

    assert!(f.apply(&plan, &mut log).is_err());
    f.assert_untouched();
    assert!(log.intent.is_some());
    assert!(log.done.is_none());

    log.cut_after_intent = false;
    f.apply(&plan, &mut log).unwrap();
    assert_eq!(fs::read(f.root.join("code.txt")).unwrap(), b"repaired\n");
    assert_eq!(fs::read(f.root.join("new.txt")).unwrap(), b"new\n");
    assert_eq!((log.intents_written, log.receipts_written), (1, 1));
}

#[test]
fn cut_after_write_recovers_the_receipt_without_replacing_postimages() {
    let f = Fixture::new();
    let plan = f.plan();
    let mut log = Script {
        cut_before_done: true,
        ..Script::default()
    };

    assert!(f.apply(&plan, &mut log).is_err());
    assert_eq!(fs::read(f.root.join("code.txt")).unwrap(), b"repaired\n");
    assert_eq!(fs::read(f.root.join("new.txt")).unwrap(), b"new\n");
    assert!(log.done.is_none());

    let path = f.root.join("code.txt");
    fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(
            fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_500_000_000)),
        )
        .unwrap();
    let marker = fs::metadata(&path).unwrap().modified().unwrap();

    log.cut_before_done = false;
    f.apply(&plan, &mut log).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), marker);
    assert_eq!((log.intents_written, log.receipts_written), (1, 1));
}

#[test]
fn a_live_alias_outside_the_claim_spellings_stops_postimage_recovery() {
    let mut f = Fixture::new();
    f.claimed.insert("docs/b.txt".into(), false);
    let plan = f.plan();
    let mut log = Script {
        cut_before_done: true,
        ..Script::default()
    };

    assert_eq!(f.apply(&plan, &mut log).unwrap_err().0, "cut before done");
    let directory = f.root.join("Docs");
    fs::create_dir(&directory).unwrap();
    let owner = directory.join("b.txt");
    fs::write(&owner, b"owner file\n").unwrap();
    log.cut_before_done = false;

    match fs::symlink_metadata(f.root.join("docs")) {
        Ok(_) => {
            let err = f.apply(&plan, &mut log).unwrap_err();
            assert_eq!(err.0, "aliased worktree spelling");
            assert!(log.done.is_none());
            assert_eq!((log.intents_written, log.receipts_written), (1, 0));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            f.apply(&plan, &mut log).unwrap();
            assert_eq!((log.intents_written, log.receipts_written), (1, 1));
        }
        Err(err) => panic!("cannot inspect the alternate directory spelling: {err}"),
    }

    assert_eq!(fs::read(f.root.join("code.txt")).unwrap(), b"repaired\n");
    assert_eq!(fs::read(f.root.join("new.txt")).unwrap(), b"new\n");
    assert_eq!(fs::read(owner).unwrap(), b"owner file\n");
}

#[test]
fn mixed_postimage_and_preimage_stop_without_finishing_the_patch() {
    let f = Fixture::new();
    let plan = f.plan();
    let mut log = Script {
        cut_after_intent: true,
        ..Script::default()
    };
    assert!(f.apply(&plan, &mut log).is_err());

    fs::write(f.root.join("code.txt"), b"repaired\n").unwrap();
    log.cut_after_intent = false;
    assert!(f.apply(&plan, &mut log).is_err());
    assert_eq!(fs::read(f.root.join("code.txt")).unwrap(), b"repaired\n");
    assert!(!f.root.join("new.txt").exists());
    assert_eq!((log.intents_written, log.receipts_written), (1, 0));
}

#[test]
fn a_missing_saved_plan_is_not_rebuilt_from_the_admission() {
    let f = Fixture::new();
    let plan = f.plan();
    let mut log = Script {
        cut_after_intent: true,
        ..Script::default()
    };
    assert!(f.apply(&plan, &mut log).is_err());
    log.intent.as_mut().unwrap()["data"]["plan"] = Value::Null;

    log.cut_after_intent = false;
    assert!(f.apply(&plan, &mut log).is_err());
    f.assert_untouched();
    assert_eq!((log.intents_written, log.receipts_written), (1, 0));
}

#[test]
fn a_local_edit_to_another_claimed_path_stops_before_intent() {
    let f = Fixture::new();
    let plan = f.plan();
    fs::write(f.root.join("sibling.txt"), b"owner edit\n").unwrap();
    let mut log = Script::default();

    assert!(f.apply(&plan, &mut log).is_err());
    f.assert_untouched();
    assert_eq!(
        fs::read(f.root.join("sibling.txt")).unwrap(),
        b"owner edit\n"
    );
    assert!(log.intent.is_none());
}

#[test]
fn a_protected_creation_refuses_the_whole_batch() {
    let mut f = Fixture::new();
    let plan = f.plan();
    *f.claimed.get_mut("new.txt").unwrap() = true;
    let mut log = Script::default();

    assert!(f.apply(&plan, &mut log).is_err());
    f.assert_untouched();
    assert!(log.intent.is_none());
}

#[cfg(unix)]
#[test]
fn a_link_inserted_after_intent_is_refused_even_with_matching_bytes() {
    let f = Fixture::new();
    let plan = f.plan();
    let mut log = Script {
        cut_after_intent: true,
        ..Script::default()
    };
    assert!(f.apply(&plan, &mut log).is_err());

    let target = f.root.join("code.txt");
    fs::remove_file(&target).unwrap();
    std::os::unix::fs::symlink(f.root.join("sibling.txt"), &target).unwrap();
    log.cut_after_intent = false;
    assert!(f.apply(&plan, &mut log).is_err());
    assert!(fs::symlink_metadata(&target).unwrap().is_symlink());
    assert_eq!(fs::read(f.root.join("sibling.txt")).unwrap(), b"base\n");
    assert!(!f.root.join("new.txt").exists());
    assert!(log.done.is_none());
}
