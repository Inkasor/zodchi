use super::review_repair_effects::RrInput;
use super::review_repair_episode::RrReceiptId;
use super::review_repair_writer::{
    rr_record_writer_binding, rr_scope_reply, rr_writer_binding, RrWriterSource,
};
use super::*;
use std::collections::BTreeMap;
use std::fs;

struct Fixture {
    root: PathBuf,
    run: Run,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("auto-scope", "writer-result").unwrap();
        let repo = root.join("repo");
        fs::create_dir_all(repo.join("one").join("src")).unwrap();
        fs::create_dir_all(repo.join("one").join("tests")).unwrap();
        fs::create_dir_all(repo.join("two").join("src")).unwrap();
        for crate_name in ["one", "two"] {
            fs::write(repo.join(crate_name).join("Cargo.toml"), "[package]\n").unwrap();
            fs::write(
                repo.join(crate_name).join("src").join("lib.rs"),
                "pub fn original() {}\n",
            )
            .unwrap();
        }
        fs::write(
            repo.join("one").join("tests").join("existing.rs"),
            "// existing check\n",
        )
        .unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q", "--template="]).unwrap();
        git.run(&["add", "-f", "."]).unwrap();
        git.run(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ])
        .unwrap();
        let base = git.rev("HEAD").unwrap();
        let cfg = Config {
            root: Some(root.clone()),
            jobs_dir: Some(root.join("jobs")),
            home: root.join("home"),
            roles_dir: root.join("roles"),
            codex_bin: root.join("unused"),
            accounts: Vec::new(),
            max_parallel_jobs: 1,
            standalone: true,
        };
        let args = args::parse(&json!({
            "label": "scope-fixture", "repo": repo, "brief": "brief.md",
            "files": ["one/src/lib.rs"], "checks": ["echo fixture"]
        }))
        .unwrap();
        let saved = json!({"base": base, "seed": base});
        let journal = Journal::create(&cfg.home, "scope-run", &saved).unwrap();
        let scrubber = Scrubber::new(&cfg).unwrap();
        let mut run = Run::new(
            "scope-run".into(),
            args,
            cfg,
            git,
            journal,
            &saved,
            String::new(),
            None,
            scrubber,
        )
        .unwrap();
        run.claims_dir = root.join("claims");
        assert!(claims::open(
            &run.claims_dir,
            &run.args.label,
            &run.id,
            &["one/src/lib.rs".into()],
            "brief",
            &base
        )
        .unwrap()
        .is_empty());
        Self { root, run }
    }

    fn request(&mut self, path: &str, kind: &str, step: &str) -> bool {
        let result = json!({
            "status": "more", "summary": "additional file needed", "questions": [],
            "scopeRequest": [{"path": path, "kind": kind, "reason": "needed for the change"}]
        });
        let repo = self.run.git.root.clone();
        matches!(
            self.run
                .handle_writer_scope_result(step, "write", 1, &repo, &result, None),
            Ok(true)
        )
    }

    fn assert_question(&self, path: &str, reason: &str) {
        let question = self.run.out["question"].as_str().unwrap();
        assert!(question.contains(path), "{question}");
        assert!(question.contains(reason), "{question}");
        assert!(self
            .run
            .journal
            .events()
            .iter()
            .any(|event| event["kind"] == "waiting"));
        assert!(!self
            .run
            .journal
            .events()
            .iter()
            .any(|event| event["kind"] == "scope auto-approved"));
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

#[test]
fn writer_request_approves_and_claims_same_crate_file() {
    let mut fixture = Fixture::new();
    let path = "one/src/new.rs";
    assert!(fixture.request(path, "module-declaration", "apply write"));
    assert!(fixture
        .run
        .journal
        .events()
        .iter()
        .any(|event| event["kind"] == "scope auto-approved" && event["path"] == path));
    assert!(claims::holds(
        &fixture.run.claims_dir,
        &fixture.run.args.label,
        &fixture.run.id,
        &[path.into()]
    ));
    assert!(fixture.run.claimed.iter().any(|item| item == path));
    assert!(!fixture.run.out.contains_key("question"));
}

#[test]
fn writer_request_non_protected_test_in_same_crate_is_eligible() {
    let mut fixture = Fixture::new();
    let path = "one/src/feature_tests.rs";
    assert!(fixture.request(path, "sibling-test", "apply write"));
    assert!(fixture.run.claimed.iter().any(|item| item == path));
    assert!(!fixture.run.out.contains_key("question"));
}

#[test]
fn writer_request_conflicting_claim_goes_to_owner() {
    let mut fixture = Fixture::new();
    let path = "one/src/new.rs";
    assert!(claims::open(
        &fixture.run.claims_dir,
        "other-package",
        "other-run",
        &[path.into()],
        "brief",
        "base"
    )
    .unwrap()
    .is_empty());
    assert!(!fixture.request(path, "caller", "apply write"));
    fixture.assert_question(path, "other-run");
}

#[test]
fn writer_request_outside_area_or_other_kind_goes_to_owner() {
    for (path, kind, reason) in [
        ("two/src/new.rs", "caller", "outside the same Cargo crate"),
        ("one/src/new.rs", "other", "kind is not eligible"),
    ] {
        let mut fixture = Fixture::new();
        assert!(!fixture.request(path, kind, "apply write"));
        fixture.assert_question(path, reason);
    }
}

#[test]
fn writer_request_protected_test_goes_to_owner() {
    let mut fixture = Fixture::new();
    let path = "one/tests/existing.rs";
    assert!(!fixture.request(path, "test-registration", "apply write"));
    fixture.assert_question(path, "protected test or check file");
}

#[test]
fn writer_request_respects_cumulative_line_limit_boundary() {
    for count in [1000, 1001] {
        let mut fixture = Fixture::new();
        fs::write(
            fixture
                .run
                .git
                .root
                .join("one")
                .join("src")
                .join("changes.rs"),
            "changed\n".repeat(count),
        )
        .unwrap();
        let path = "one/src/new.rs";
        if count == 1000 {
            assert!(fixture.request(path, "caller", "apply write"));
            assert!(fixture
                .run
                .journal
                .events()
                .iter()
                .any(|event| event["kind"] == "scope auto-approved" && event["path"] == path));
        } else {
            assert!(!fixture.request(path, "caller", "apply write"));
            fixture.assert_question(path, "1000-line limit");
        }
    }
}

#[test]
fn same_round_approval_is_reused_by_another_step() {
    let mut fixture = Fixture::new();
    let path = "one/src/new.rs";
    assert!(fixture.request(path, "caller", "first"));
    assert!(fixture.request(path, "other", "second"));
    assert!(!fixture.run.out.contains_key("question"));
    assert_eq!(
        fixture
            .run
            .journal
            .events()
            .iter()
            .filter(|event| event["kind"] == "scope auto-approved" && event["path"] == path)
            .count(),
        1
    );
}

#[test]
fn repair_writer_request_waits_for_bound_reply_and_replays() {
    let mut fixture = Fixture::new();
    let result = json!({"status": "more", "questions": [], "scopeRequest": [
        {"path": "one/src/new.rs", "kind": "caller", "reason": "needed"}
    ]});
    let source_result = json!({"choice": "writer fallback"});
    fixture.run.journal.append(json!({"kind": "done", "step": "repair decision", "round": 1, "attempt": 1, "result": source_result})).unwrap();
    let source = RrReceiptId {
        seq: fixture
            .run
            .journal
            .last("done", "repair decision", 1)
            .unwrap()["seq"]
            .as_u64()
            .unwrap(),
        digest: sha256_hex(source_result.to_string()),
    };
    let claimed = BTreeMap::from([("one/src/lib.rs".to_string(), false)]);
    let parent = fixture.run.seed.clone();
    let tree = parent.clone();
    let binding = rr_writer_binding(
        &fixture.run.journal,
        RrWriterSource::Fallback {
            round: 1,
            input: RrInput {
                parent: &parent,
                tree: &tree,
                repo_norm: "repo",
                claimed: &claimed,
                source_step: "repair decision",
                source_seq: source.seq,
            },
            source: &source,
        },
    )
    .unwrap();
    rr_record_writer_binding(&mut fixture.run.journal, &binding).unwrap();
    fixture.run.journal.append(json!({"kind": "done", "step": binding.step, "round": 1, "attempt": 1, "result": result})).unwrap();
    let repo = fixture.run.git.root.clone();
    assert!(fixture
        .run
        .handle_writer_scope_result(
            &binding.apply_step,
            &binding.step,
            1,
            &repo,
            &result,
            Some(&binding)
        )
        .is_err());
    fixture.assert_question("one/src/new.rs", "additional paths");
    let wait = fixture
        .run
        .journal
        .last("waiting", &binding.apply_step, 1)
        .unwrap()
        .clone();
    assert_eq!(wait["reason"], "rr writer scope");
    let receipt = rr_scope_reply(&fixture.run.journal, &wait, &json!(["one/src/new.rs"])).unwrap();
    fixture.run.journal.append(receipt).unwrap();
    assert!(matches!(
        fixture.run.handle_writer_scope_result(
            &binding.apply_step,
            &binding.step,
            1,
            &repo,
            &result,
            Some(&binding)
        ),
        Ok(true)
    ));
}

#[test]
fn repair_scope_approval_does_not_grant_an_extra_continuation() {
    let mut fixture = Fixture::new();
    fixture.run.args.continuations = 1;
    let source_result = json!({"choice": "writer fallback"});
    fixture.run.journal.append(json!({"kind": "done", "step": "repair decision", "round": 1, "attempt": 1, "result": source_result})).unwrap();
    let source = RrReceiptId {
        seq: fixture
            .run
            .journal
            .last("done", "repair decision", 1)
            .unwrap()["seq"]
            .as_u64()
            .unwrap(),
        digest: sha256_hex(source_result.to_string()),
    };
    let claimed = BTreeMap::from([("one/src/lib.rs".to_string(), false)]);
    let parent = fixture.run.seed.clone();
    let tree = fixture.run.git.rev("HEAD^{tree}").unwrap();
    let binding = rr_writer_binding(
        &fixture.run.journal,
        RrWriterSource::Fallback {
            round: 1,
            input: RrInput {
                parent: &parent,
                tree: &tree,
                repo_norm: "repo",
                claimed: &claimed,
                source_step: "repair decision",
                source_seq: source.seq,
            },
            source: &source,
        },
    )
    .unwrap();
    rr_record_writer_binding(&mut fixture.run.journal, &binding).unwrap();
    let repo = fixture.run.git.root.clone();
    fixture
        .run
        .journal
        .append(
            json!({"kind": "writer prepared", "step": binding.step, "round": 1, "attempt": 1,
        "snapshot": {"tree": tree, "workspace": repo, "before": {}}}),
        )
        .unwrap();
    let initial = json!({"status": "more", "summary": "continue", "questions": []});
    let result = json!({"status": "more", "summary": "additional file needed", "questions": [], "scopeRequest": [
        {"path": "one/src/new.rs", "kind": "caller", "reason": "needed"}
    ]});
    let turn = format!("{} continue 1", binding.step);
    for (step, data) in [(&binding.step, &initial), (&turn, &result)] {
        fixture
            .run
            .journal
            .append(json!({"kind": "done", "step": step, "round": 1, "attempt": 1, "result": data}))
            .unwrap();
        fixture
            .run
            .journal
            .append(
                json!({"kind": "writer progress", "step": step, "writerStep": binding.step,
            "round": 1, "attempt": 1, "noProgress": 0, "changed": true}),
            )
            .unwrap();
    }
    assert!(fixture
        .run
        .handle_writer_scope_result(
            &binding.apply_step,
            &turn,
            1,
            &repo,
            &result,
            Some(&binding)
        )
        .is_err());
    let wait = fixture
        .run
        .journal
        .last("waiting", &binding.apply_step, 1)
        .unwrap()
        .clone();
    let receipt = rr_scope_reply(&fixture.run.journal, &wait, &json!(["one/src/new.rs"])).unwrap();
    fixture.run.journal.append(receipt).unwrap();

    assert!(fixture
        .run
        .agent_turn_inner(&binding.step, 1, vec![], vec![], Some(&binding))
        .is_err());
    assert_eq!(
        fixture.run.out["stoppedAt"],
        json!(format!("{WRITER_LIMIT} at {turn}"))
    );
    assert!(fixture
        .run
        .journal
        .events()
        .iter()
        .any(|event| event["kind"] == "waiting"
            && event["reason"] == WRITER_LIMIT
            && event["step"] == turn));
    let next = format!("{} continue 2", binding.step);
    assert!(!fixture
        .run
        .journal
        .events()
        .iter()
        .any(|event| event["step"] == next
            && matches!(
                event["kind"].as_str(),
                Some("intent" | "submitted" | "done")
            )));
}
