use super::super::*;
use super::{additions, append_done, bind, fixture, Fixture, Input};
use crate::code_package::review_repair_checks::rr_checks_step;
use crate::code_package::review_repair_writer::rr_scope_reply;
use crate::code_package::worktree::rr_claim_transition;
#[cfg(unix)]
use crate::code_package::worktree::rr_replay_exec;
use std::{collections::BTreeMap, fs};

const LABEL: &str = "fixture-package";
const RUN: &str = "fixture-run";

struct Audited {
    fixture: Fixture,
    claims_dir: PathBuf,
    stop: Option<RrWriterApplyCut>,
    plans: usize,
    replacements: usize,
    replacement_budget: usize,
    growth_writes: usize,
}

impl Audited {
    fn new(fixture: Fixture, input: &Input, replacement_budget: usize) -> Self {
        let claims_dir = fixture.root.join("claims");
        let keys: Vec<_> = input.claimed.keys().cloned().collect();
        assert!(claims::open(
            &claims_dir,
            LABEL,
            RUN,
            &keys,
            "fixture brief",
            &input.parent,
        )
        .unwrap()
        .is_empty());
        Self {
            fixture,
            claims_dir,
            stop: None,
            plans: 0,
            replacements: 0,
            replacement_budget,
            growth_writes: 0,
        }
    }

    fn held(&self, path: &str) -> bool {
        claims::holds(&self.claims_dir, LABEL, RUN, &[path.to_string()])
    }

    fn receipts(&self, binding: &RrWriterBinding<'_>, kind: &str) -> usize {
        self.fixture
            .journal
            .events()
            .iter()
            .filter(|row| row["step"] == binding.apply_step && row["kind"] == kind)
            .count()
    }
}

fn charge(count: &mut usize, budget: usize, operation: &str, rows: usize) {
    *count += 1;
    assert!(
        *count <= budget,
        "{operation}: rows={rows}, actual={}, budget={budget}",
        *count
    );
}

impl RrWriterApplyPort for Audited {
    fn parts(&mut self) -> (&Git, &mut Journal) {
        self.fixture.parts()
    }

    fn owns(&mut self, binding: &RrWriterBinding<'_>, paths: &[String]) -> Result<()> {
        self.fixture.owns(binding, paths)
    }

    fn plan(&mut self, binding: &RrWriterBinding<'_>) -> Result<patch::Plan> {
        charge(&mut self.plans, 1, "plan", self.fixture.plan.after.len());
        self.fixture.plan(binding)
    }

    fn claim_membership(
        &mut self,
        binding: &RrWriterBinding<'_>,
        added: &[String],
        action: claims::ExactClaimAction,
    ) -> Result<bool> {
        let original: Vec<_> = binding.claimed.keys().cloned().collect();
        let changed = rr_claim_transition(&self.claims_dir, LABEL, RUN, &original, added, action)?;
        if changed {
            charge(&mut self.growth_writes, 1, "claim write", added.len());
        }
        Ok(changed)
    }

    fn replace(&mut self, plan: &patch::Plan) -> Result<()> {
        charge(
            &mut self.replacements,
            self.replacement_budget,
            "replace checkout",
            plan.after.len(),
        );
        replace_files(&self.fixture.git, plan)
    }

    fn checkpoint(&mut self, phase: RrWriterApplyCut, _: &str) -> Result<()> {
        if self.stop == Some(phase) {
            self.stop = None;
            return fail("fixture apply cut");
        }
        Ok(())
    }
}

fn stage(fixture: &Fixture, path: &str, bytes: &[u8]) {
    fs::write(fixture.git.root.join(path), bytes).unwrap();
    fixture.git.run(&["add", "--", path]).unwrap();
}

fn pin(fixture: &Fixture, input: &mut Input) {
    fixture
        .git
        .run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "--no-verify",
            "-m",
            "tracked baseline",
        ])
        .unwrap();
    input.parent = fixture.git.rev("HEAD").unwrap();
    input.tree = fixture.git.rev("HEAD^{tree}").unwrap();
}

fn images(fixture: &Fixture, input: &Input, changes: &[(&str, Option<&[u8]>)]) -> patch::Plan {
    let mut plan = patch::Plan {
        writes: BTreeMap::new(),
        before: BTreeMap::new(),
        after: BTreeMap::new(),
        exec: Vec::new(),
        modes: BTreeMap::new(),
    };
    for &(path, image) in changes {
        let entry = tree_entry(&fixture.git, &input.tree, path).unwrap();
        #[cfg(unix)]
        if entry.is_some() {
            use std::os::unix::fs::PermissionsExt;

            let mode = fs::metadata(fixture.git.root.join(path))
                .unwrap()
                .permissions()
                .mode();
            plan.modes.insert(path.to_string(), mode);
        }
        plan.before
            .insert(path.to_string(), entry.map(|(_, _, id)| id));
        plan.after.insert(
            path.to_string(),
            image.map(|bytes| fixture.git.blob_of(bytes).unwrap()),
        );
        plan.writes
            .insert(path.to_string(), image.map(<[u8]>::to_vec));
    }
    plan
}

fn rename_fixture(name: &str) -> (Fixture, Input) {
    let (mut fixture, mut input) = fixture(name);
    stage(&fixture, "delete.txt", b"delete me");
    stage(&fixture, "from.txt", b"move me");
    stage(&fixture, "local.txt", b"baseline");
    pin(&fixture, &mut input);
    input.claimed = ["delete.txt", "from.txt", "to.txt"]
        .into_iter()
        .map(|path| (path.to_string(), false))
        .collect();
    fixture.plan = images(
        &fixture,
        &input,
        &[
            ("delete.txt", None),
            ("from.txt", None),
            ("to.txt", Some(b"move me")),
        ],
    );
    (fixture, input)
}

fn error(result: Result<RrWriterApplied>) -> String {
    result.err().expect("expected apply to stop").0
}

#[test]
fn delete_and_rename_complete_from_the_postimage_without_replacement_on_resume() {
    let (fixture, input) = rename_fixture("4w-rename-postimage");
    stage(&fixture, "local.txt", b"staged local work");
    fs::write(fixture.git.root.join("local.txt"), b"unstaged local work").unwrap();
    let index = fixture.git.run(&["ls-files", "--stage"]).unwrap();
    let mut port = Audited::new(fixture, &input, 1);
    let (binding, receipt) = bind(&mut port.fixture, input.source());
    port.stop = Some(RrWriterApplyCut::Postimage);
    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, Some(&receipt))),
        "fixture apply cut"
    );
    assert_eq!(port.replacements, 1);
    assert_eq!(port.receipts(&binding, "intent"), 1);
    assert_eq!(port.receipts(&binding, "done"), 0);
    let repo = port.fixture.git.root.clone();
    assert!(!repo.join("delete.txt").exists());
    assert!(!repo.join("from.txt").exists());
    assert_eq!(fs::read(repo.join("to.txt")).unwrap(), b"move me");

    let applied = rr_apply_writer_effect(&mut port, &binding, None).unwrap();
    assert_eq!(
        applied.result["paths"],
        json!(["delete.txt", "from.txt", "to.txt"])
    );
    assert_eq!(
        applied.writer_source(),
        (receipt.step.as_str(), receipt.id.seq)
    );
    assert!(receipt.id.seq < applied.intent().seq);
    assert!(applied.intent().seq < applied.done.seq);
    for path in ["delete.txt", "from.txt"] {
        assert!(tree_entry(&port.fixture.git, &applied.tree, path)
            .unwrap()
            .is_none());
    }
    let moved = tree_entry(&port.fixture.git, &input.tree, "from.txt").unwrap();
    assert_eq!(
        tree_entry(&port.fixture.git, &applied.tree, "to.txt").unwrap(),
        moved
    );
    assert_eq!(
        tree_entry(&port.fixture.git, &applied.tree, "local.txt").unwrap(),
        tree_entry(&port.fixture.git, &input.tree, "local.txt").unwrap()
    );

    fs::write(repo.join("to.txt"), b"later work").unwrap();
    let rows = port.fixture.journal.events().len();
    for _ in 0..2 {
        let replay = rr_apply_writer_effect(&mut port, &binding, None).unwrap();
        assert_eq!(replay.intent(), applied.intent());
        assert_eq!(replay.done, applied.done);
        assert_eq!(replay.tree, applied.tree);
    }
    assert_eq!(port.fixture.journal.events().len(), rows);
    assert_eq!(port.receipts(&binding, "done"), 1);
    assert_eq!(port.plans, 1);
    assert_eq!(port.replacements, 1);
    assert_eq!(fs::read(repo.join("to.txt")).unwrap(), b"later work");
    assert_eq!(
        fs::read(repo.join("local.txt")).unwrap(),
        b"unstaged local work"
    );
    assert_eq!(
        port.fixture.git.run(&["ls-files", "--stage"]).unwrap(),
        index
    );
    assert_eq!(port.fixture.git.rev("HEAD").unwrap(), input.parent);
}

#[test]
fn a_copied_destination_does_not_authorize_finishing_half_a_rename() {
    let (fixture, input) = rename_fixture("4w-rename-mixed");
    let mut port = Audited::new(fixture, &input, 0);
    let (binding, receipt) = bind(&mut port.fixture, input.source());
    port.stop = Some(RrWriterApplyCut::Intent);
    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, Some(&receipt))),
        "fixture apply cut"
    );
    let repo = port.fixture.git.root.clone();
    fs::write(repo.join("to.txt"), b"move me").unwrap();
    let rows = port.fixture.journal.events().len();
    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, None)),
        "Apply state is mixed or changed."
    );
    assert_eq!(port.fixture.journal.events().len(), rows);
    assert_eq!(port.receipts(&binding, "intent"), 1);
    assert_eq!(port.receipts(&binding, "done"), 0);
    assert_eq!(port.replacements, 0);
    assert_eq!(fs::read(repo.join("from.txt")).unwrap(), b"move me");
    assert_eq!(fs::read(repo.join("delete.txt")).unwrap(), b"delete me");
    assert_eq!(fs::read(repo.join("to.txt")).unwrap(), b"move me");
}

#[cfg(unix)]
#[test]
fn mode_only_intent_recovers_in_both_directions_with_the_same_blobs() {
    use std::os::unix::fs::PermissionsExt;

    let (mut fixture, mut input) = fixture("4w-mode-only");
    fixture
        .git
        .run(&["config", "core.filemode", "true"])
        .unwrap();
    for (path, mode) in [("down.txt", 0o755), ("up.txt", 0o644)] {
        let file = fixture.git.root.join(path);
        fs::write(&file, b"same bytes").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        fixture.git.run(&["add", "--", path]).unwrap();
    }
    pin(&fixture, &mut input);
    input.claimed = BTreeMap::from([("down.txt".into(), false), ("up.txt".into(), false)]);
    fixture.plan = images(
        &fixture,
        &input,
        &[
            ("down.txt", Some(b"same bytes")),
            ("up.txt", Some(b"same bytes")),
        ],
    );
    fixture.plan.exec = vec!["up.txt".into()];
    let mut port = Audited::new(fixture, &input, 1);
    let (binding, receipt) = bind(&mut port.fixture, input.source());
    port.stop = Some(RrWriterApplyCut::Intent);
    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, Some(&receipt))),
        "fixture apply cut"
    );
    assert_eq!(port.replacements, 0);
    assert_eq!(port.receipts(&binding, "done"), 0);

    let applied = rr_apply_writer_effect(&mut port, &binding, None).unwrap();
    for (path, before_mode, after_mode) in [
        ("down.txt", "100755", "100644"),
        ("up.txt", "100644", "100755"),
    ] {
        let git = &port.fixture.git;
        let before = tree_entry(git, &input.tree, path).unwrap().unwrap();
        let after = tree_entry(git, &applied.tree, path).unwrap().unwrap();
        assert_eq!(before.0, before_mode);
        assert_eq!(after.0, after_mode);
        assert_eq!(before.2, after.2);
        let file = git.root.join(path);
        let bits = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(bits & 0o100 != 0, after_mode == "100755");
        assert_eq!(fs::read(file).unwrap(), b"same bytes");
    }
    assert_eq!(applied.result["exec"], json!(["up.txt"]));
    let mut exec = vec!["down.txt".into(), "untouched.txt".into()];
    let paths = strings(&applied.result["paths"]);
    let post_exec = strings(&applied.result["exec"]);
    for _ in 0..2 {
        rr_replay_exec(&mut exec, &paths, &post_exec);
        assert_eq!(exec, ["untouched.txt", "up.txt"]);
    }
    assert_eq!(port.plans, 1);
    assert_eq!(port.replacements, 1);
    assert_eq!(port.receipts(&binding, "done"), 1);
}

fn growth_fixture(name: &str) -> (Fixture, Input) {
    let (mut fixture, input) = fixture(name);
    fixture.plan = additions(&fixture.git, &["extra.txt", "left.txt"]);
    (fixture, input)
}

fn scope_wait(
    journal: &mut Journal,
    binding: &RrWriterBinding<'_>,
    writer: &RrWriterReceipt,
) -> Value {
    journal
        .append(json!({
            "kind": "waiting", "reason": "rr writer scope", "step": binding.apply_step,
            "round": binding.round, "attempt": 1, "writerStep": binding.step,
            "turn": writer.step, "writerAttempt": writer.attempt,
            "bindingDigest": binding.digest, "scope": ["extra.txt"],
        }))
        .unwrap();
    journal.last_event().unwrap().clone()
}

fn approve(journal: &mut Journal, binding: &RrWriterBinding<'_>, writer: &RrWriterReceipt) {
    let wait = scope_wait(journal, binding, writer);
    let reply = rr_scope_reply(journal, &wait, &json!(["extra.txt"])).unwrap();
    journal.append(reply).unwrap();
}

#[test]
fn approved_growth_resumes_on_each_side_of_the_real_claim_write() {
    for (name, cut, already_extended) in [
        ("4w-growth-before", RrWriterApplyCut::Intent, false),
        ("4w-growth-after", RrWriterApplyCut::ClaimExtended, true),
    ] {
        let (fixture, input) = growth_fixture(name);
        let mut port = Audited::new(fixture, &input, 1);
        let (binding, receipt) = bind(&mut port.fixture, input.source());
        approve(&mut port.fixture.journal, &binding, &receipt);
        port.stop = Some(cut);
        assert_eq!(
            error(rr_apply_writer_effect(&mut port, &binding, Some(&receipt))),
            "fixture apply cut"
        );
        assert_eq!(port.receipts(&binding, "intent"), 1);
        assert_eq!(port.receipts(&binding, "done"), 0);
        assert_eq!(port.held("extra.txt"), already_extended);
        assert!(!port.fixture.git.root.join("extra.txt").exists());
        assert!(!port.fixture.git.root.join("left.txt").exists());
        assert_eq!(port.replacements, 0);

        let applied = rr_apply_writer_effect(&mut port, &binding, None).unwrap();
        assert_eq!(applied.result["claimAdded"], json!(["extra.txt"]));
        assert_eq!(
            applied.writer_source(),
            (receipt.step.as_str(), receipt.id.seq)
        );
        let replay = rr_apply_writer_effect(&mut port, &binding, None).unwrap();
        assert_eq!(replay.done, applied.done);
        assert_eq!(port.receipts(&binding, "intent"), 1);
        assert_eq!(port.receipts(&binding, "done"), 1);
        assert_eq!(port.plans, 1);
        assert_eq!(port.replacements, 1);
        assert_eq!(port.growth_writes, 1);
        assert!(port.held("extra.txt"));
        assert_eq!(
            fs::read(port.fixture.git.root.join("extra.txt")).unwrap(),
            b"new"
        );

        let episode = fallback_applied(&binding, applied);
        assert_eq!(episode.episode.claimed.get("extra.txt"), Some(&false));
        let failed = append_done(
            &mut port.fixture.journal,
            &rr_checks_step(1, 0),
            &json!({"ok": false, "tree": episode.tree, "evidence": [{"exitCode": 1}]}),
        );
        let fix = rr_writer_binding(
            &port.fixture.journal,
            RrWriterSource::Fix {
                episode: &episode.episode,
                number: 1,
                failed_tree: &episode.tree,
                failed: &failed,
            },
        )
        .unwrap();
        assert_eq!(fix.claimed.get("extra.txt"), Some(&false));
        assert_eq!(fix.tree, episode.tree);
    }
}

#[test]
fn legacy_or_wrong_binding_approval_cannot_grow_the_claim() {
    let (fixture, input) = growth_fixture("4w-growth-unapproved");
    let mut port = Audited::new(fixture, &input, 0);
    let (binding, receipt) = bind(&mut port.fixture, input.source());
    port.fixture
        .journal
        .append(json!({
            "kind": "scope approved", "step": "apply write", "round": 1,
            "attempt": 1, "files": ["extra.txt"],
        }))
        .unwrap();
    let wait = scope_wait(&mut port.fixture.journal, &binding, &receipt);
    assert_eq!(
        rr_scope_reply(&port.fixture.journal, &wait, &json!(["left.txt"]))
            .unwrap_err()
            .0,
        "Repair scope wait differs."
    );
    let mut wrong = rr_scope_reply(&port.fixture.journal, &wait, &json!(["extra.txt"])).unwrap();
    wrong["bindingDigest"] = json!("another binding");
    port.fixture.journal.append(wrong).unwrap();

    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, Some(&receipt))),
        "Repair writer scope is not approved."
    );
    assert_eq!(port.receipts(&binding, "intent"), 0);
    assert_eq!(port.growth_writes, 0);
    assert!(!port.held("extra.txt"));
    assert!(!port.fixture.git.root.join("extra.txt").exists());
    assert!(!port.fixture.git.root.join("left.txt").exists());
}

#[test]
fn exact_grown_membership_without_a_saved_intent_is_not_recovery() {
    let (fixture, input) = growth_fixture("4w-growth-unsaved");
    let mut port = Audited::new(fixture, &input, 0);
    let (binding, receipt) = bind(&mut port.fixture, input.source());
    approve(&mut port.fixture.journal, &binding, &receipt);
    assert!(
        claims::extend(&port.claims_dir, LABEL, RUN, &["extra.txt".into()])
            .unwrap()
            .is_empty()
    );

    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, Some(&receipt))),
        "Repair writer claim membership differs."
    );
    assert!(port.held("extra.txt"));
    assert_eq!(port.growth_writes, 0);
    assert_eq!(port.receipts(&binding, "intent"), 0);
    assert!(!port.fixture.git.root.join("extra.txt").exists());
    assert!(!port.fixture.git.root.join("left.txt").exists());
}

#[test]
fn a_foreign_claim_acquired_after_intent_prevents_checkout_writes() {
    let (fixture, input) = growth_fixture("4w-growth-conflict");
    let mut port = Audited::new(fixture, &input, 0);
    let (binding, receipt) = bind(&mut port.fixture, input.source());
    approve(&mut port.fixture.journal, &binding, &receipt);
    port.stop = Some(RrWriterApplyCut::Intent);
    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, Some(&receipt))),
        "fixture apply cut"
    );
    let keys = ["extra.txt".into()];
    assert!(claims::open(
        &port.claims_dir,
        "other-package",
        "other-run",
        &keys,
        "other brief",
        &input.parent,
    )
    .unwrap()
    .is_empty());

    assert_eq!(
        error(rr_apply_writer_effect(&mut port, &binding, None)),
        "Repair writer claim conflicts."
    );
    assert_eq!(port.receipts(&binding, "intent"), 1);
    assert_eq!(port.receipts(&binding, "done"), 0);
    assert_eq!(port.growth_writes, 0);
    assert!(port.held("left.txt"));
    assert!(!port.held("extra.txt"));
    assert!(claims::holds(
        &port.claims_dir,
        "other-package",
        "other-run",
        &keys
    ));
    assert!(!port.fixture.git.root.join("extra.txt").exists());
    assert!(!port.fixture.git.root.join("left.txt").exists());
}
