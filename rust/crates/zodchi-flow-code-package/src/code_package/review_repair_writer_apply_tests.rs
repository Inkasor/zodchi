use super::super::review_repair_checks::rr_checks_step;
use super::super::review_repair_effects::{rr_read_reviewer_intent, RrInput};
use super::super::review_repair_writer::rr_record_writer_binding;
use super::*;
use std::collections::BTreeMap;
use std::fs;

struct Fixture {
    root: PathBuf,
    git: Git,
    journal: Journal,
    plan: patch::Plan,
    owns_calls: usize,
    deny_at: Option<usize>,
}

struct Input {
    parent: String,
    tree: String,
    claimed: BTreeMap<String, bool>,
    source: RrReceiptId,
}

impl Input {
    fn source(&self) -> RrWriterSource<'_> {
        RrWriterSource::Fallback {
            round: 1,
            input: RrInput {
                parent: &self.parent,
                tree: &self.tree,
                repo_norm: "fixture-repo",
                claimed: &self.claimed,
                source_step: "decision",
                source_seq: self.source.seq,
            },
            source: &self.source,
        }
    }
}

impl RrWriterApplyPort for Fixture {
    fn parts(&mut self) -> (&Git, &mut Journal) {
        (&self.git, &mut self.journal)
    }

    fn owns(&mut self, _: &RrWriterBinding<'_>, _: &[String]) -> Result<()> {
        self.owns_calls += 1;
        if self.deny_at == Some(self.owns_calls) {
            return fail("fixture ownership cut");
        }
        Ok(())
    }

    fn plan(&mut self, _: &RrWriterBinding<'_>) -> Result<patch::Plan> {
        Ok(self.plan.clone())
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn append_done(journal: &mut Journal, step: &str, result: &Value) -> RrReceiptId {
    journal
        .append(json!({
            "kind": "done", "step": step, "round": 1, "attempt": 1, "result": result
        }))
        .unwrap();
    RrReceiptId {
        seq: journal.events().last().unwrap()["seq"].as_u64().unwrap(),
        digest: sha256_hex(result.to_string()),
    }
}

fn additions(git: &Git, paths: &[&str]) -> patch::Plan {
    let blob = git.blob_of(b"new").unwrap();
    patch::Plan {
        writes: paths
            .iter()
            .map(|p| (p.to_string(), Some(b"new".to_vec())))
            .collect(),
        before: paths.iter().map(|p| (p.to_string(), None)).collect(),
        after: paths
            .iter()
            .map(|p| (p.to_string(), Some(blob.clone())))
            .collect(),
        exec: Vec::new(),
        modes: BTreeMap::new(),
    }
}

fn fixture(name: &str) -> (Fixture, Input) {
    let root = std::env::temp_dir().join(format!(
        "zodchi-rr-writer-apply-{}-{name}",
        std::process::id()
    ));
    fs::create_dir(&root).unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    let git = Git::new(&repo);
    git.run(&["init", "-q"]).unwrap();
    git.run(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@localhost",
        "-c",
        "commit.gpgsign=false",
        "commit",
        "--allow-empty",
        "--no-verify",
        "-m",
        "baseline",
    ])
    .unwrap();
    let mut journal = Journal::create(&root.join("home"), name, &json!({})).unwrap();
    let source = append_done(&mut journal, "decision", &json!({"choice": "writer"}));
    let input = Input {
        parent: git.rev("HEAD").unwrap(),
        tree: git.rev("HEAD^{tree}").unwrap(),
        claimed: ["left.txt", "right.txt", "fix.txt"]
            .into_iter()
            .map(|path| (path.to_string(), false))
            .collect(),
        source,
    };
    let plan = additions(&git, &["left.txt", "right.txt"]);
    let fixture = Fixture {
        root,
        git,
        journal,
        plan,
        owns_calls: 0,
        deny_at: None,
    };
    (fixture, input)
}

fn bind<'a>(
    fixture: &mut Fixture,
    source: RrWriterSource<'a>,
) -> (RrWriterBinding<'a>, RrWriterReceipt) {
    let binding = rr_writer_binding(&fixture.journal, source).unwrap();
    rr_record_writer_binding(&mut fixture.journal, &binding).unwrap();
    append_done(
        &mut fixture.journal,
        &binding.step,
        &json!({"status": "more", "questions": []}),
    );
    let turn = format!("{} continue 1", binding.step);
    let result = json!({"status": "done", "summary": "collected from the continuation"});
    append_done(&mut fixture.journal, &turn, &result);
    let receipt = rr_writer_receipt(&fixture.journal, &binding, &turn, 1, &result).unwrap();
    (binding, receipt)
}

fn save_only(fixture: &mut Fixture, binding: &RrWriterBinding<'_>, writer: &RrWriterReceipt) {
    fixture.deny_at = Some(fixture.owns_calls + 2);
    let error = rr_apply_writer_effect(fixture, binding, Some(writer))
        .err()
        .unwrap();
    assert_eq!(error.0, "fixture ownership cut");
    fixture.deny_at = None;
    let (step, paths) = fixture.journal.unknown_file_step().unwrap();
    assert_eq!(step, binding.apply_step);
    assert_eq!(paths, json!(fixture.plan.after.keys().collect::<Vec<_>>()));
    assert!(fixture.journal.last("done", step, 1).is_none());
}

#[test]
fn fallback_replays_historical_proof_without_reading_the_live_files() {
    let (mut fixture, input) = fixture("fallback");
    let (binding, writer) = bind(&mut fixture, input.source());
    let applied = rr_apply_writer_effect(&mut fixture, &binding, Some(&writer)).unwrap();
    let episode = fallback_applied(&binding, applied);
    assert!(episode.episode.kind == RrApplyKind::WriterFallback);
    assert_eq!(episode.episode.source_step, writer.step);
    assert_eq!(episode.episode.source_seq, writer.id.seq);
    assert_eq!(episode.episode.before_tree, input.tree);
    assert_ne!(episode.tree, input.tree);
    assert!(fixture.journal.unknown_file_step().is_none());

    fs::write(fixture.git.root.join("left.txt"), b"later work").unwrap();
    let calls = fixture.owns_calls;
    let count = fixture.journal.events().len();
    let replayed = rr_apply_writer_effect(&mut fixture, &binding, None).unwrap();
    assert_eq!(replayed.tree, episode.tree);
    assert_eq!(replayed.done, episode.episode.apply);
    assert_eq!(fixture.owns_calls, calls);
    assert_eq!(fixture.journal.events().len(), count);
    assert_eq!(
        fs::read(fixture.git.root.join("left.txt")).unwrap(),
        b"later work"
    );
}

#[test]
fn pending_fallback_accepts_a_whole_postimage_but_not_as_a_reviewer_intent() {
    let (mut fixture, input) = fixture("postimage");
    let (binding, writer) = bind(&mut fixture, input.source());
    save_only(&mut fixture, &binding, &writer);
    let intent = fixture
        .journal
        .last("intent", &binding.apply_step, 1)
        .unwrap();
    assert!(rr_read_reviewer_intent(&fixture.journal, &binding.apply_step, intent).is_err());
    for path in fixture.plan.writes.keys() {
        fs::write(fixture.git.root.join(path), b"new").unwrap();
    }
    let result = rr_apply_writer_effect(&mut fixture, &binding, None).unwrap();
    assert_ne!(result.tree, input.tree);
    assert!(fixture.journal.unknown_file_step().is_none());
}

#[test]
fn pending_fallback_rejects_a_mixed_checkout_and_reserves_generic_recovery() {
    let (mut fixture, input) = fixture("mixed");
    let (binding, writer) = bind(&mut fixture, input.source());
    save_only(&mut fixture, &binding, &writer);
    fs::write(fixture.git.root.join("left.txt"), b"new").unwrap();
    let count = fixture.journal.events().len();

    assert!(matches!(
        classify_rr_writer_apply(&fixture.git, &fixture.journal, None),
        RrWriterApplyState::Reserved
    ));
    assert!(rr_apply_writer_effect(&mut fixture, &binding, None).is_err());
    assert_eq!(fixture.journal.events().len(), count);
    assert!(!fixture.git.root.join("right.txt").exists());
    assert!(fixture.journal.unknown_file_step().is_some());
}

#[test]
fn missing_artifact_does_not_replan_or_write() {
    let (mut fixture, input) = fixture("missing-plan");
    let (binding, writer) = bind(&mut fixture, input.source());
    save_only(&mut fixture, &binding, &writer);
    let file = format!("plans/{}.json", gateway::slug(&binding.apply_step));
    fs::remove_file(fixture.journal.file(&file)).unwrap();
    let calls = fixture.owns_calls;

    assert!(rr_apply_writer_effect(&mut fixture, &binding, None).is_err());
    assert_eq!(fixture.owns_calls, calls);
    assert!(!fixture.git.root.join("left.txt").exists());
    assert!(fixture.journal.unknown_file_step().is_some());
}

#[test]
fn fix_resumes_from_its_failed_tree_without_using_the_parent_tree_as_preimage() {
    let (mut fixture, input) = fixture("fix-preimage");
    let (binding, writer) = bind(&mut fixture, input.source());
    let applied = rr_apply_writer_effect(&mut fixture, &binding, Some(&writer)).unwrap();
    let episode = fallback_applied(&binding, applied);
    assert_ne!(episode.tree, input.tree);
    let failed = append_done(
        &mut fixture.journal,
        &rr_checks_step(1, 0),
        &json!({"ok": false, "tree": episode.tree, "evidence": [{"exitCode": 1}]}),
    );
    fixture.plan = additions(&fixture.git, &["fix.txt"]);
    let (fix, receipt) = bind(
        &mut fixture,
        RrWriterSource::Fix {
            episode: &episode.episode,
            number: 1,
            failed_tree: &episode.tree,
            failed: &failed,
        },
    );
    assert_eq!(fix.apply_step, "rr apply fix 1.1");
    save_only(&mut fixture, &fix, &receipt);

    let fixed = rr_apply_writer_effect(&mut fixture, &fix, None).unwrap();
    assert!(fixed.done.seq > failed.seq);
    assert_ne!(fixed.tree, episode.tree);
    assert_eq!(fs::read(fixture.git.root.join("fix.txt")).unwrap(), b"new");
    assert_eq!(fs::read(fixture.git.root.join("left.txt")).unwrap(), b"new");
    assert!(fixture.journal.unknown_file_step().is_none());
}

#[path = "review_repair_writer_4w_tests.rs"]
mod frozen_4w;
