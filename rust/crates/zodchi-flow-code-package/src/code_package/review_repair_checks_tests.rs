use super::{
    review_repair_checks::{
        rr_apply_fix_step, rr_check_effect, rr_checks_step, rr_commit_step, rr_fix_step,
        RrCheckError, RrCheckKey, RrCheckLog, RrCheckMode, RrCheckResult, RrCheckSaved,
        RR_APPLY_FIX, RR_CHECKS, RR_COMMIT, RR_FIX,
    },
    sha256_hex, GatewayError, Git, Result,
};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Fixture {
    root: PathBuf,
    git: Git,
    parent: String,
    tree: String,
    apply_digest: String,
    claimed: Vec<String>,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "zodchi-rr-checks-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("scratch")).unwrap();
        let git = Git::new(&root);
        git.run(&["init", "-q", "-b", "main", "--template="])
            .unwrap();
        git.run(&["config", "--local", "core.autocrlf", "false"])
            .unwrap();
        fs::write(root.join("code.txt"), b"base\n").unwrap();
        git.run(&["add", "--", "code.txt"]).unwrap();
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
        let mut fixture = Self {
            root,
            git,
            parent,
            tree: String::new(),
            apply_digest: sha256_hex("applied"),
            claimed: vec!["code.txt".into()],
        };
        fixture.write(b"repaired\n");
        fixture.tree = fixture.candidate(&fixture.parent).unwrap();
        fixture
    }

    fn write(&self, bytes: &[u8]) {
        fs::write(self.root.join("code.txt"), bytes).unwrap();
    }

    fn candidate(&self, parent: &str) -> Result<String> {
        self.git
            .candidate_tree(parent, &self.claimed, &[], &self.root.join("scratch"))
    }

    fn key(&self) -> RrCheckKey<'_> {
        RrCheckKey {
            round: 2,
            fixes_used: 0,
            parent: &self.parent,
            tree: &self.tree,
            apply_seq: 17,
            apply_digest: &self.apply_digest,
            last_fix: None,
        }
    }

    fn receipt(&self, ok: bool) -> Value {
        let exit = if ok { 0 } else { 7 };
        json!({
            "ok": ok,
            "tree": self.tree,
            "checkout": "scripted-checkout",
            "evidence": [{"source": "args.checks", "exitCode": exit}]
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Script<'a> {
    fixture: &'a Fixture,
    saved: RrCheckSaved,
    bind_cut: bool,
    bound_writes: usize,
    verified: usize,
    calls: Vec<(RrCheckMode, String)>,
    finished: Option<Value>,
}

impl<'a> Script<'a> {
    fn new(fixture: &'a Fixture) -> Self {
        Self {
            fixture,
            saved: RrCheckSaved::default(),
            bind_cut: false,
            bound_writes: 0,
            verified: 0,
            calls: Vec::new(),
            finished: None,
        }
    }
}

impl RrCheckLog for Script<'_> {
    fn load(&self) -> Result<RrCheckSaved> {
        Ok(self.saved.clone())
    }

    fn save_binding(&mut self, binding: Value) -> Result<()> {
        assert!(self.saved.binding.is_none());
        self.saved.binding = Some(binding);
        self.bound_writes += 1;
        if self.bind_cut {
            return Err(GatewayError("cut after binding".into()));
        }
        Ok(())
    }

    fn verify_candidate(&mut self, parent: &str, tree: &str) -> RrCheckResult<()> {
        self.verified += 1;
        if self.fixture.git.rev("HEAD")? != parent || self.fixture.candidate(parent)? != tree {
            return Err(GatewayError("candidate changed".into()).into());
        }
        Ok(())
    }

    fn execute(&mut self, tree: &str, mode: RrCheckMode) -> RrCheckResult<Value> {
        assert!(self.saved.binding.is_some());
        self.calls.push((mode, tree.to_owned()));
        match mode {
            RrCheckMode::Start => {
                assert!(!self.saved.started);
                self.saved.started = true;
            }
            RrCheckMode::Resume => {
                assert!(self.saved.started);
                assert!(self.saved.done.is_none());
            }
            RrCheckMode::Replay => return Ok(self.saved.done.clone().unwrap()),
        }
        let Some(done) = self.finished.take() else {
            return Err(RrCheckError::Stopped);
        };
        self.saved.done = Some(done.clone());
        Ok(done)
    }
}

#[test]
fn checkpoint_names_are_distinct_from_legacy_names() {
    assert_eq!(RR_CHECKS, "rr checks");
    assert_eq!(RR_FIX, "rr fix");
    assert_eq!(RR_APPLY_FIX, "rr apply fix");
    assert_eq!(RR_COMMIT, "rr commit");
    assert_eq!(rr_checks_step(2, 0), "rr checks 2");
    assert_eq!(rr_checks_step(2, 1), "rr checks 2.1");
    assert_eq!(rr_checks_step(2, 3), "rr checks 2.3");
    assert_eq!(rr_fix_step(2, 1), "rr fix 2.1");
    assert_eq!(rr_apply_fix_step(2, 1), "rr apply fix 2.1");
    assert_eq!(rr_commit_step(2), "rr commit 2");
}

#[test]
fn a_candidate_drift_stops_before_binding_but_done_replays_historically() {
    let f = Fixture::new();
    let mut log = Script::new(&f);
    f.write(b"owner edit\n");
    assert!(rr_check_effect(&f.key(), &mut log).is_err());
    assert!(log.saved.binding.is_none());
    assert!(log.calls.is_empty());

    f.write(b"repaired\n");
    log.finished = Some(f.receipt(true));
    let done = rr_check_effect(&f.key(), &mut log).unwrap();
    assert_eq!(done, f.receipt(true));
    assert_eq!(log.saved.binding.as_ref().unwrap()["tree"], f.tree);
    assert_eq!(log.saved.binding.as_ref().unwrap()["apply"]["seq"], 17);

    f.write(b"later fix\n");
    assert_eq!(rr_check_effect(&f.key(), &mut log).unwrap(), done);
    assert_eq!(log.verified, 2);
    assert_eq!(log.bound_writes, 1);
    assert_eq!(
        log.calls,
        [
            (RrCheckMode::Start, f.tree.clone()),
            (RrCheckMode::Replay, f.tree.clone()),
        ]
    );
}

#[test]
fn a_cut_after_binding_cannot_rebind_the_checkpoint_to_another_episode() {
    let f = Fixture::new();
    let mut log = Script::new(&f);
    log.bind_cut = true;
    assert!(rr_check_effect(&f.key(), &mut log).is_err());
    assert!(log.saved.binding.is_some());
    assert!(log.calls.is_empty());

    log.bind_cut = false;
    let other = RrCheckKey {
        apply_seq: 18,
        ..f.key()
    };
    assert!(rr_check_effect(&other, &mut log).is_err());
    assert!(log.calls.is_empty());

    log.finished = Some(f.receipt(true));
    assert_eq!(
        rr_check_effect(&f.key(), &mut log).unwrap(),
        f.receipt(true)
    );
    assert_eq!(log.bound_writes, 1);
    assert_eq!(log.calls, [(RrCheckMode::Start, f.tree.clone())]);
}

#[test]
fn an_uncertain_batch_is_resumed_not_restarted_or_reported_as_failed() {
    let f = Fixture::new();
    let mut log = Script::new(&f);
    assert!(matches!(
        rr_check_effect(&f.key(), &mut log),
        Err(RrCheckError::Stopped)
    ));
    assert!(log.saved.started);
    assert!(log.saved.done.is_none());

    assert!(matches!(
        rr_check_effect(&f.key(), &mut log),
        Err(RrCheckError::Stopped)
    ));
    assert!(log.saved.done.is_none());

    log.finished = Some(f.receipt(false));
    assert_eq!(
        rr_check_effect(&f.key(), &mut log).unwrap(),
        f.receipt(false)
    );
    assert_eq!(log.bound_writes, 1);
    assert_eq!(
        log.calls,
        [
            (RrCheckMode::Start, f.tree.clone()),
            (RrCheckMode::Resume, f.tree.clone()),
            (RrCheckMode::Resume, f.tree.clone()),
        ]
    );
}

#[test]
fn runner_records_without_a_binding_do_not_authorize_execution_or_replay() {
    let f = Fixture::new();
    let mut log = Script::new(&f);
    log.saved.started = true;
    assert!(rr_check_effect(&f.key(), &mut log).is_err());

    log.saved.done = Some(f.receipt(true));
    assert!(rr_check_effect(&f.key(), &mut log).is_err());
    assert_eq!(log.bound_writes, 0);
    assert_eq!(log.verified, 0);
    assert!(log.calls.is_empty());
}

#[test]
fn post_fix_check_is_bound_to_the_exact_fix_application() {
    let f = Fixture::new();
    let mut log = Script::new(&f);
    let no_fix = RrCheckKey {
        fixes_used: 1,
        ..f.key()
    };
    assert!(rr_check_effect(&no_fix, &mut log).is_err());
    let over_cap = RrCheckKey {
        fixes_used: 4,
        last_fix: Some((23, &f.apply_digest)),
        ..f.key()
    };
    assert!(rr_check_effect(&over_cap, &mut log).is_err());
    assert!(log.saved.binding.is_none());

    let fixed = RrCheckKey {
        fixes_used: 1,
        last_fix: Some((23, &f.apply_digest)),
        ..f.key()
    };
    log.finished = Some(f.receipt(true));
    assert_eq!(rr_check_effect(&fixed, &mut log).unwrap(), f.receipt(true));
    let binding = log.saved.binding.as_ref().unwrap();
    assert_eq!(binding["step"], "rr checks 2.1");
    assert_eq!(binding["fix"]["seq"], 23);

    let another_fix = RrCheckKey {
        last_fix: Some((24, &f.apply_digest)),
        ..fixed
    };
    assert!(rr_check_effect(&another_fix, &mut log).is_err());
    assert_eq!(log.calls, [(RrCheckMode::Start, f.tree.clone())]);
}

#[test]
fn a_completed_receipt_must_match_the_tree_and_its_verdict() {
    let f = Fixture::new();
    let mut log = Script::new(&f);
    log.finished = Some(f.receipt(true));
    rr_check_effect(&f.key(), &mut log).unwrap();

    log.saved.done.as_mut().unwrap()["tree"] = json!(f.git.rev("HEAD^{tree}").unwrap());
    assert!(rr_check_effect(&f.key(), &mut log).is_err());

    let mut inconsistent = f.receipt(false);
    inconsistent["ok"] = json!(true);
    log.saved.done = Some(inconsistent);
    assert!(rr_check_effect(&f.key(), &mut log).is_err());
    assert_eq!(log.calls, [(RrCheckMode::Start, f.tree.clone())]);
}
