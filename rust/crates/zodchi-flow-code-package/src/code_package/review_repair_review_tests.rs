use std::{cell::Cell, fs, path::Path, path::PathBuf};

use serde_json::{json, Value};
use zodchi_flow_engine::{checks, models::Pick};

use super::super::super::{gateway, sha256_hex, Git, Result};
use super::{
    rr_review_record, verify_review_candidate, RrReviewAction, RrReviewAnswer, RrReviewKey,
    RrReviewLog, RrReviewPin, RrReviewRefusal, RrReviewState,
};

const RUN: &str = "rr-review-fixture";
const STEP: &str = "rr review 2.3";

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    journal: PathBuf,
    candidate: String,
    tree: String,
    blob: String,
    pick: Pick,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("test", "rr-review-record").unwrap();
        let repo = root.join("repo");
        let journal = root.join("journal");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(journal.join("requests")).unwrap();
        let git = Git::new(&repo);
        git.run(&["init", "-q", "-b", "main", "--template="])
            .unwrap();
        for (name, value) in [
            ("user.name", "Fixture"),
            ("user.email", "fixture@localhost"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", ".git/fixture-no-hooks"),
        ] {
            git.run(&["config", "--local", name, value]).unwrap();
        }
        fs::write(repo.join("code.txt"), "checked candidate\n").unwrap();
        git.run(&["add", "-f", "--", "code.txt"]).unwrap();
        git.run(&["commit", "-qm", "Checked candidate"]).unwrap();

        let candidate = git.rev("HEAD").unwrap();
        let tree = git.rev("HEAD^{tree}").unwrap();
        let blob = git.rev("HEAD:code.txt").unwrap();
        let pick = Pick::from_json(&json!({
            "provider": "codex", "model": "fixture-reviewer", "effort": "medium"
        }));
        Self {
            root,
            repo,
            journal,
            candidate,
            tree,
            blob,
            pick,
        }
    }

    fn key(&self) -> RrReviewKey<'_> {
        RrReviewKey {
            round: 2,
            gap_cycle: 3,
            candidate: &self.candidate,
            tree: &self.tree,
            pick: &self.pick,
        }
    }

    fn answer(&self) -> Value {
        json!({
            "verdict": "changes_requested",
            "summary": "Fix the checked candidate",
            "findings": [
                {
                    "id": "F1", "severity": "important", "location": "code.txt:1",
                    "problem": "Wrong text", "consequence": "Wrong result",
                    "fix": "Correct the text", "blocker": null
                },
                {
                    "id": "F2", "severity": "nit", "location": "code.txt:1",
                    "problem": "Wording", "consequence": "Less clear",
                    "fix": "Consider clearer wording", "blocker": null
                }
            ],
            "notVerified": ["No manual verification"],
            "gaps": [],
            "repair": {
                "kind": "proposed",
                "patch": {
                    "status": "done", "summary": "Correct the text",
                    "changes": [{
                        "op": "modify", "path": "code.txt", "from": null,
                        "baseBlob": self.blob, "content": "corrected café\r\nsecond line  \n",
                        "edits": null
                    }],
                    "unverified": [], "questions": []
                },
                "fileFindings": [{"path": "code.txt", "mustFixIds": ["F1"]}]
            }
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

// A private, reloadable test journal, not a second implementation of Journal's file format.
struct ScriptLog<'a> {
    git: &'a Git,
    dir: &'a Path,
    rows: Vec<Value>,
    reads: Cell<usize>,
    writes: usize,
    proofs: usize,
}

impl<'a> ScriptLog<'a> {
    fn open(git: &'a Git, dir: &'a Path) -> Self {
        let file = dir.join("rows.json");
        let rows = if file.exists() {
            serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
        } else {
            Vec::new()
        };
        Self {
            git,
            dir,
            rows,
            reads: Cell::new(0),
            writes: 0,
            proofs: 0,
        }
    }

    fn persist(&self) {
        fs::write(
            self.dir.join("rows.json"),
            serde_json::to_vec(&self.rows).unwrap(),
        )
        .unwrap();
    }
}

impl RrReviewLog for ScriptLog<'_> {
    fn events(&self) -> &[Value] {
        &self.rows
    }

    fn read_request(&self, path: &str) -> Option<Value> {
        self.reads.set(self.reads.get() + 1);
        serde_json::from_slice(&fs::read(self.dir.join(path)).ok()?).ok()
    }

    fn write_request(&mut self, path: &str, body: &Value) -> Result<()> {
        self.writes += 1;
        fs::write(self.dir.join(path), serde_json::to_vec(body).unwrap()).unwrap();
        Ok(())
    }

    fn append(&mut self, mut row: Value) -> Result<u64> {
        let seq = u64::try_from(self.rows.len()).unwrap() + 1;
        row["seq"] = json!(seq);
        self.rows.push(row);
        self.persist();
        Ok(seq)
    }

    fn verify_candidate(&mut self, candidate: &str, tree: &str) -> Result<()> {
        self.proofs += 1;
        verify_review_candidate(self.git, candidate, tree)
    }
}

fn body() -> Value {
    json!({"prompt": "Screened request with café.\n\nOwner update.", "keepThread": false})
}

fn offered<'a>(pin: &'a RrReviewPin, answer: &'a Value) -> RrReviewAnswer<'a> {
    RrReviewAnswer {
        key: &pin.key,
        pin_seq: pin.seq,
        request_digest: &pin.request_digest,
        answer,
    }
}

#[test]
fn pin_survives_a_cut_and_complete_replays_exact_answer_without_request_or_git() {
    let f = Fixture::new();
    let git = Git::new(&f.repo);
    let key = f.key();
    let request = body();
    let digest = sha256_hex(request.to_string());
    let gateway_key = gateway::base_key(RUN, STEP, 1);
    let file = format!("requests/rr-review-2-3-{digest}.json");
    {
        let mut log = ScriptLog::open(&git, &f.journal);
        assert!(matches!(
            rr_review_record(&mut log, RUN, &key, RrReviewAction::Inspect).unwrap(),
            RrReviewState::Fresh
        ));
        assert!(matches!(
            rr_review_record(&mut log, RUN, &key, RrReviewAction::Pin(&request)).unwrap(),
            RrReviewState::Pending(_)
        ));
        assert_eq!((log.proofs, log.writes, log.rows.len()), (1, 1, 1));
        assert_eq!(
            log.rows[0],
            json!({
                "kind": "rr review pin", "step": STEP, "round": 2, "attempt": 1, "seq": 1,
                "input": {
                    "gapCycle": 3, "candidate": f.candidate, "tree": f.tree,
                    "pick": f.pick.to_json(), "key": gateway_key,
                    "requestDigest": digest, "request": file
                }
            })
        );
    }

    fs::write(f.repo.join("code.txt"), "different local bytes\n").unwrap();
    let answer = f.answer();
    {
        let mut log = ScriptLog::open(&git, &f.journal);
        let changed_request = json!({"prompt": "Do not substitute this"});
        let RrReviewState::Pending(pin) =
            rr_review_record(&mut log, RUN, &key, RrReviewAction::Pin(&changed_request)).unwrap()
        else {
            panic!("expected the saved pin");
        };
        assert_eq!(pin.seq, 1);
        assert_eq!(pin.key, gateway_key);
        assert_eq!(pin.request_digest, digest);
        assert_eq!(pin.request, request);
        assert_eq!((log.proofs, log.writes, log.rows.len()), (0, 0, 1));

        let wrong_source = RrReviewAnswer {
            pin_seq: 9,
            ..offered(&pin, &answer)
        };
        assert!(matches!(
            rr_review_record(&mut log, RUN, &key, RrReviewAction::Save(wrong_source)).unwrap(),
            RrReviewState::Refused(RrReviewRefusal::WrongAnswerSource)
        ));
        let invalid = json!({"verdict": "approved"});
        assert!(matches!(
            rr_review_record(
                &mut log,
                RUN,
                &key,
                RrReviewAction::Save(offered(&pin, &invalid))
            )
            .unwrap(),
            RrReviewState::Refused(RrReviewRefusal::InvalidNewAnswer)
        ));
        assert_eq!(log.rows.len(), 1);

        assert!(matches!(
            rr_review_record(
                &mut log,
                RUN,
                &key,
                RrReviewAction::Save(offered(&pin, &answer))
            )
            .unwrap(),
            RrReviewState::Complete(_)
        ));
        assert_eq!(
            log.rows[1],
            json!({
                "kind": "rr review answer", "step": STEP, "round": 2, "attempt": 1, "seq": 2,
                "pinSeq": 1, "key": gateway_key, "requestDigest": digest,
                "answerDigest": sha256_hex(answer.to_string()), "result": answer
            })
        );
    }

    fs::remove_file(f.journal.join(file)).unwrap();
    let mut log = ScriptLog::open(&git, &f.journal);
    let before = log.rows.clone();
    let RrReviewState::Complete(saved) =
        rr_review_record(&mut log, RUN, &key, RrReviewAction::Inspect).unwrap()
    else {
        panic!("expected the recorded answer");
    };
    assert_eq!((saved.seq, saved.pin_seq), (2, 1));
    assert_eq!(saved.key, gateway_key);
    assert_eq!(saved.request_digest, digest);
    assert_eq!(saved.answer_digest, sha256_hex(answer.to_string()));
    assert_eq!(saved.answer, answer);
    for value in [&answer, &json!({"different": true})] {
        let action = RrReviewAction::Save(RrReviewAnswer {
            key: &saved.key,
            pin_seq: saved.pin_seq,
            request_digest: &saved.request_digest,
            answer: value,
        });
        let outcome = rr_review_record(&mut log, RUN, &key, action).unwrap();
        if value == &answer {
            assert!(matches!(outcome, RrReviewState::Complete(_)));
        } else {
            assert!(matches!(
                outcome,
                RrReviewState::Refused(RrReviewRefusal::AnswerConflict)
            ));
        }
    }
    assert_eq!((log.reads.get(), log.proofs, log.writes), (0, 0, 0));
    assert_eq!(log.rows, before);
    assert_eq!(
        fs::read_to_string(f.repo.join("code.txt")).unwrap(),
        "different local bytes\n"
    );
}

#[test]
fn fresh_pin_requires_git_proof_and_pending_pin_requires_its_exact_artifact() {
    let f = Fixture::new();
    let git = Git::new(&f.repo);
    let mut log = ScriptLog::open(&git, &f.journal);
    let request = body();
    let wrong_tree = RrReviewKey {
        tree: &f.candidate,
        ..f.key()
    };
    assert!(rr_review_record(&mut log, RUN, &wrong_tree, RrReviewAction::Pin(&request)).is_err());
    assert_eq!((log.proofs, log.writes, log.rows.len()), (1, 0, 0));

    let key = f.key();
    rr_review_record(&mut log, RUN, &key, RrReviewAction::Pin(&request)).unwrap();
    let different_model = Pick::from_json(&json!({
        "provider": "codex", "model": "another-reviewer", "effort": "medium"
    }));
    let wrong_pick = RrReviewKey {
        pick: &different_model,
        ..f.key()
    };
    for wrong in [wrong_tree, wrong_pick] {
        assert!(matches!(
            rr_review_record(&mut log, RUN, &wrong, RrReviewAction::Inspect).unwrap(),
            RrReviewState::Refused(RrReviewRefusal::PinMismatch)
        ));
    }
    assert_eq!(log.reads.get(), 0);

    let file = log.rows[0]["input"]["request"].as_str().unwrap();
    fs::write(
        f.journal.join(file),
        serde_json::to_vec(&json!({"prompt": "changed artifact"})).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        rr_review_record(&mut log, RUN, &key, RrReviewAction::Pin(&request)).unwrap(),
        RrReviewState::Refused(RrReviewRefusal::InvalidRequestArtifact)
    ));
    assert_eq!((log.proofs, log.writes, log.rows.len()), (2, 1, 1));
}

#[test]
fn unbound_duplicate_and_invalid_saved_records_never_become_fresh() {
    let f = Fixture::new();
    let git = Git::new(&f.repo);
    let key = f.key();
    let request = body();
    let mut log = ScriptLog::open(&git, &f.journal);
    let orphan = json!({"kind": "submitted", "step": STEP, "attempt": 1, "seq": 1});
    log.rows.push(orphan);
    assert!(matches!(
        rr_review_record(&mut log, RUN, &key, RrReviewAction::Pin(&request)).unwrap(),
        RrReviewState::Refused(RrReviewRefusal::UnboundHistory)
    ));
    assert_eq!((log.proofs, log.writes, log.rows.len()), (0, 0, 1));

    log.rows.clear();
    let RrReviewState::Pending(pin) =
        rr_review_record(&mut log, RUN, &key, RrReviewAction::Pin(&request)).unwrap()
    else {
        panic!("expected a pin");
    };
    let pin_row = log.rows[0].clone();
    log.append(pin_row.clone()).unwrap();
    assert!(matches!(
        rr_review_record(&mut log, RUN, &key, RrReviewAction::Inspect).unwrap(),
        RrReviewState::Refused(RrReviewRefusal::InvalidPin)
    ));

    log.rows = vec![pin_row];
    let answer = f.answer();
    rr_review_record(
        &mut log,
        RUN,
        &key,
        RrReviewAction::Save(offered(&pin, &answer)),
    )
    .unwrap();
    let invalid = json!({"summary": "truncated"});
    log.rows[1]["answerDigest"] = json!(sha256_hex(invalid.to_string()));
    log.rows[1]["result"] = invalid;
    log.persist();
    let mut reopened = ScriptLog::open(&git, &f.journal);
    assert!(matches!(
        rr_review_record(&mut reopened, RUN, &key, RrReviewAction::Inspect).unwrap(),
        RrReviewState::Refused(RrReviewRefusal::InvalidSavedAnswer)
    ));
    assert_eq!(
        (reopened.reads.get(), reopened.proofs, reopened.writes),
        (0, 0, 0)
    );
    assert_eq!(reopened.rows, log.rows);
}
