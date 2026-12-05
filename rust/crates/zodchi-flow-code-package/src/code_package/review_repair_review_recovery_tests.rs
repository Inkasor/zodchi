use std::{cell::Cell, fs, path::PathBuf};

use serde_json::{json, Value};
use zodchi_flow_engine::{checks, gateway, git::Git, journal::Journal, models::Pick};

use super::super::super::super::{
    review_request::review_repair_request::review_repair_prepare::{
        prepare_review_transport, ConfirmBlob, ConfirmPrompt, EditablePreimage, RepairReviewInputs,
        RepairReviewMaterial, RepairScope, RrReviewPreparation,
    },
    Config, Result, LIMIT_PROMPT,
};
use super::super::{
    rr_review_record, JournalReviewLog, RrReviewAction, RrReviewKey, RrReviewPin, RrReviewRefusal,
    RrReviewState,
};
use super::{
    dispatch_review, rr_recover_review, FreshReviewPort, ReviewPort, RrReviewRecovery,
    RrReviewRecoveryRefusal, ValidateReview,
};

const RUN: &str = "fixture-review-recovery";
const STEP: &str = "rr review 2.3";
const ONLY: &str = "rr review-only 2.3";

struct Fixture {
    root: PathBuf,
    cfg: Config,
    git: Git,
    candidate: String,
    tree: String,
    blob: String,
    pick: Pick,
}

impl Fixture {
    fn new() -> Self {
        let root = checks::temp_dir("test", "rr-review-recovery").unwrap();
        let repo = root.join("repo");
        let home = root.join("home");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&home).unwrap();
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
        let cfg = Config {
            root: Some(root.clone()),
            jobs_dir: Some(root.join(".agent-tmp").join("gateway")),
            home,
            roles_dir: root.join("roles"),
            codex_bin: root.join("no-model-binary"),
            accounts: Vec::new(),
            max_parallel_jobs: 1,
            standalone: true,
        };
        let pick = Pick::from_json(&json!({
            "provider": "codex", "model": "fixture-reviewer", "effort": "medium"
        }));
        Self {
            root,
            cfg,
            git,
            candidate,
            tree,
            blob,
            pick,
        }
    }

    fn journal(&self) -> Journal {
        Journal::create(
            &self.cfg.home,
            RUN,
            &json!({"workflow": "code-package", "runId": RUN}),
        )
        .unwrap()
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

    fn pin(&self, journal: &mut Journal) -> RrReviewPin {
        let body =
            json!({"prompt": "Screened request with café.\n\nOwner update.", "keepThread": false});
        let RrReviewState::Pending(pin) = rr_review_record(
            &mut JournalReviewLog {
                journal,
                git: &self.git,
            },
            RUN,
            &self.key(),
            RrReviewAction::Pin(&body),
        )
        .unwrap() else {
            panic!("expected a new pin");
        };
        pin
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

    fn recover(&self, journal: &mut Journal) -> RrReviewRecovery {
        rr_recover_review(journal, &self.cfg, &self.git, RUN, &self.key()).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.root);
    }
}

fn intent(journal: &mut Journal, step: &str, pick: &Pick, pin: &RrReviewPin) -> Value {
    let file = format!("requests/{}.json", gateway::slug(&pin.key));
    journal.write_value(&file, &pin.request).unwrap();
    let row = json!({
        "kind": "intent", "effect": "gateway job", "executor": "local-gateway",
        "step": step, "round": 2, "attempt": 1, "key": pin.key, "pinSeq": pin.seq,
        "digest": pin.request_digest, "request": file,
        "role": "reviewer", "model": pick.model, "effort": pick.effort
    });
    journal.append(row.clone()).unwrap();
    row
}

#[test]
fn final_job_after_submission_cut_is_promoted_once_without_dispatch() {
    let f = Fixture::new();
    let job_key = gateway::base_key(RUN, STEP, 1);
    let jobs = f.cfg.jobs_dir.as_ref().unwrap();
    let dir = jobs.join(&job_key);
    let answer = f.answer();
    {
        let mut journal = f.journal();
        let _lock = journal.lock().unwrap();
        let pin = f.pin(&mut journal);
        assert_eq!(pin.key, job_key);
        intent(&mut journal, STEP, &f.pick, &pin);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("final.json"),
            json!({
                "key": job_key, "status": "succeeded",
                "finishedAt": "2000-01-01T00:00:00.000Z",
                "result": {"data": answer}
            })
            .to_string(),
        )
        .unwrap();
    }

    let (mut journal, _) = Journal::open(&f.cfg.home, RUN).unwrap();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    let before = journal.events().to_vec();
    assert_eq!(before.len(), 2);
    let RrReviewRecovery::Complete(saved) = f.recover(&mut journal) else {
        panic!("expected promotion from the surviving gateway job");
    };
    let rows = journal.events();
    assert_eq!(&rows[..2], before.as_slice());
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[2]["kind"], "done");
    assert_eq!(rows[2]["key"], job_key);
    assert_eq!(rows[2]["attempt"], 1);
    assert_eq!(rows[2]["result"], answer);
    assert_eq!(rows[3]["kind"], "rr review answer");
    assert_eq!(rows[3]["seq"], saved.seq);
    assert_eq!(rows[3]["pinSeq"], before[0]["seq"]);
    assert_eq!(rows[3]["requestDigest"], before[1]["digest"]);
    assert_eq!(saved.answer, answer);
    assert_eq!(fs::read_dir(jobs).unwrap().count(), 1);
}

#[test]
fn saved_gateway_done_promotes_without_the_job_and_complete_replays_without_artifacts() {
    let f = Fixture::new();
    let answer = f.answer();
    {
        let mut journal = f.journal();
        let _lock = journal.lock().unwrap();
        let pin = f.pin(&mut journal);
        let row = intent(&mut journal, STEP, &f.pick, &pin);
        journal
            .append(json!({
                "kind": "done", "step": STEP, "round": 2, "attempt": 1,
                "key": pin.key, "result": answer
            }))
            .unwrap();
        fs::remove_file(journal.file(row["request"].as_str().unwrap())).unwrap();
    }

    let (mut journal, _) = Journal::open(&f.cfg.home, RUN).unwrap();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    let before = journal.events().to_vec();
    let RrReviewRecovery::Complete(saved) = f.recover(&mut journal) else {
        panic!("expected promotion from the saved gateway result");
    };
    assert_eq!(saved.answer, answer);
    assert_eq!(&journal.events()[..3], before.as_slice());
    assert_eq!(journal.events().len(), 4);
    let after = journal.events().to_vec();
    fs::remove_file(journal.file(before[0]["input"]["request"].as_str().unwrap())).unwrap();
    // The fixture Git keeps a live reader inside the repository; Windows refuses to remove its directory.
    f.git.release_reader();
    fs::remove_dir_all(&f.git.root).unwrap();

    let RrReviewRecovery::Complete(replayed) = f.recover(&mut journal) else {
        panic!("expected replay without either request, the job, or the Git repository");
    };
    assert_eq!(replayed.seq, saved.seq);
    assert_eq!(replayed.answer_digest, saved.answer_digest);
    assert_eq!(replayed.answer, answer);
    assert_eq!(journal.events(), after.as_slice());
}

#[test]
fn absence_and_saved_safety_do_not_submit_or_promote() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let _lock = journal.lock().unwrap();
    assert!(matches!(f.recover(&mut journal), RrReviewRecovery::NoPin));
    assert!(journal.events().is_empty());

    let pin = f.pin(&mut journal);
    let before = journal.events().to_vec();
    assert!(matches!(
        f.recover(&mut journal),
        RrReviewRecovery::NoIntent
    ));
    assert_eq!(journal.events(), before.as_slice());

    intent(&mut journal, STEP, &f.pick, &pin);
    let before = journal.events().to_vec();
    assert!(matches!(
        f.recover(&mut journal),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::GatewayStopped { .. })
    ));
    assert_eq!(journal.events(), before.as_slice());
    assert!(!f.cfg.jobs_dir.as_ref().unwrap().exists());

    gateway::record_safety_block(&mut journal, STEP, 1, &pin.key, &f.pick.provider).unwrap();
    let before = journal.events().to_vec();
    assert!(matches!(
        f.recover(&mut journal),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::SafetyBlocked)
    ));
    assert_eq!(journal.events(), before.as_slice());
    assert!(!f.cfg.jobs_dir.as_ref().unwrap().exists());
}

#[test]
fn contradictory_or_invalid_gateway_records_never_promote() {
    for case in [
        "duplicate intent",
        "foreign done",
        "safety and done",
        "invalid answer",
    ] {
        let f = Fixture::new();
        let mut journal = f.journal();
        let _lock = journal.lock().unwrap();
        let pin = f.pin(&mut journal);
        let row = intent(&mut journal, STEP, &f.pick, &pin);
        if case == "duplicate intent" {
            journal.append(row).unwrap();
        } else {
            if case == "safety and done" {
                gateway::record_safety_block(&mut journal, STEP, 1, &pin.key, &f.pick.provider)
                    .unwrap();
            }
            let key = if case == "foreign done" {
                "other-job"
            } else {
                pin.key.as_str()
            };
            let answer = if case == "invalid answer" {
                json!({"verdict": "approved"})
            } else {
                f.answer()
            };
            journal
                .append(json!({
                    "kind": "done", "step": STEP, "round": 2, "attempt": 1,
                    "key": key, "result": answer
                }))
                .unwrap();
        }

        let before = journal.events().to_vec();
        let result = f.recover(&mut journal);
        if case == "invalid answer" {
            assert!(matches!(
                result,
                RrReviewRecovery::Refused(RrReviewRecoveryRefusal::Record(
                    RrReviewRefusal::InvalidNewAnswer
                ))
            ));
        } else {
            assert!(matches!(
                result,
                RrReviewRecovery::Refused(RrReviewRecoveryRefusal::InvalidJobHistory)
            ));
        }
        assert_eq!(journal.events(), before.as_slice(), "{case}");
    }
}

struct Script<'a> {
    fixture: &'a Fixture,
    journal: &'a mut Journal,
    editable: &'a [u8],
    withheld: bool,
    exhausted: bool,
    preparations: Cell<usize>,
    budget_checks: Cell<usize>,
    calls: usize,
    response: Option<Value>,
}

impl<'a> Script<'a> {
    fn new(fixture: &'a Fixture, journal: &'a mut Journal, editable: &'a [u8]) -> Self {
        Self {
            fixture,
            journal,
            editable,
            withheld: false,
            exhausted: false,
            preparations: Cell::new(0),
            budget_checks: Cell::new(0),
            calls: 0,
            response: Some(fixture.answer()),
        }
    }

    fn run(&mut self) -> RrReviewRecovery {
        let fixture = self.fixture;
        dispatch_review(self, RUN, &fixture.key()).unwrap()
    }
}

impl ReviewPort for Script<'_> {
    fn parts(&mut self) -> (&mut Journal, &Git, &Config) {
        (self.journal, &self.fixture.git, &self.fixture.cfg)
    }

    fn call(
        &mut self,
        call: gateway::Call<'_>,
        first: Option<&RrReviewPin>,
        validate: ValidateReview,
    ) -> std::result::Result<Value, gateway::CallError> {
        self.calls += 1;
        let pin = first.expect("scripted call must be a fresh submission");
        assert_eq!(call.role, "reviewer");
        assert_eq!(call.round, 2);
        assert!(call.writer_workspace.is_none());
        assert!(call.prompt.is_empty());
        assert_eq!(pin.key, gateway::base_key(RUN, call.step, 1));
        let row = self.journal.last_event().unwrap();
        assert_eq!(row["kind"], "rr review pin");
        assert_eq!(row["step"], call.step);
        assert_eq!(row["seq"], pin.seq);
        let file = row["input"]["request"].as_str().unwrap();
        assert_eq!(self.journal.read_value(file).as_ref(), Some(&pin.request));
        let prompt = pin.request["prompt"].as_str().unwrap();
        assert!(prompt.contains("Required review evidence"));
        assert!(prompt.contains("Bound owner remark"));
        assert_eq!(
            prompt.contains("editable-preimages.json"),
            call.step == STEP
        );

        intent(self.journal, call.step, call.pick, pin);
        let Some(answer) = self.response.take() else {
            return Err(gateway::CallError::Context {
                bytes: LIMIT_PROMPT + 1,
            });
        };
        validate(&answer).map_err(|reason| gateway::CallError::Stop {
            at: "scripted validation".into(),
            reason,
        })?;
        self.journal
            .append(json!({
                "kind": "done", "step": call.step, "round": call.round,
                "attempt": 1, "key": pin.key, "result": answer
            }))
            .unwrap();
        Ok(answer)
    }
}

impl FreshReviewPort for Script<'_> {
    fn prepare(
        &self,
        step: &str,
        only_step: &str,
        key: &RrReviewKey<'_>,
    ) -> Result<RrReviewPreparation> {
        self.preparations.set(self.preparations.get() + 1);
        let inputs = RepairReviewInputs {
            candidate: key.candidate,
            checked_tree: key.tree,
            scope: RepairScope::Initial { diff: b"" },
            diff_sources: &[],
            diff_allowed_lines: &[],
            evidence: &json!({"note": "Required review evidence"}),
            explicit_context: &[],
            automatic_context: &[],
            owner_context: "",
        };
        let material = RepairReviewMaterial {
            inputs: &inputs,
            brief: "Level: production",
            verification: &json!({"commit": key.candidate, "tree": key.tree}),
            editable: &[EditablePreimage::Blob {
                path: "code.txt",
                blob_id: &self.fixture.blob,
                body: ConfirmBlob {
                    bytes: self.editable,
                    allowed_lines: &[],
                },
            }],
        };
        let prompt = ConfirmPrompt {
            step,
            round: key.round,
            remarks: &["Bound owner remark"],
            owner_suffix: "",
            limit: LIMIT_PROMPT,
        };
        prepare_review_transport(&material, &prompt, only_step, |label, _, _| {
            if self.withheld && label == "editable body" {
                vec!["editable body: fixture withheld".into()]
            } else {
                Vec::new()
            }
        })
    }

    fn budget_exhausted(&self) -> bool {
        self.budget_checks.set(self.budget_checks.get() + 1);
        self.exhausted
    }
}

#[test]
fn budget_refusal_leaves_no_pin_and_fresh_full_submits_only_once() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let _lock = journal.lock().unwrap();
    let mut script = Script::new(&f, &mut journal, b"checked candidate\n");
    script.exhausted = true;
    let RrReviewRecovery::Refused(refusal @ RrReviewRecoveryRefusal::BudgetExhausted) =
        script.run()
    else {
        panic!("expected budget refusal");
    };
    assert_eq!(
        refusal.message(),
        "The package budget for new model calls is exhausted."
    );
    assert!(script.journal.events().is_empty());
    assert_eq!(script.calls, 0);

    script.exhausted = false;
    let RrReviewRecovery::Complete(saved) = script.run() else {
        panic!("expected complete primary review");
    };
    assert_eq!(saved.answer, f.answer());
    assert_eq!(script.calls, 1);
    assert_eq!(script.preparations.get(), 2);
    assert_eq!(script.budget_checks.get(), 2);
    assert_eq!(script.journal.events().len(), 4);
    let before = script.journal.events().to_vec();

    script.exhausted = true;
    let RrReviewRecovery::Complete(replayed) = script.run() else {
        panic!("expected replay regardless of remaining budget");
    };
    assert_eq!(replayed.seq, saved.seq);
    assert_eq!(script.journal.events(), before.as_slice());
    assert_eq!(script.calls, 1);
    assert_eq!(script.preparations.get(), 2);
    assert_eq!(script.budget_checks.get(), 2);
}

#[test]
fn screened_size_selects_only_review_and_the_saved_result_keeps_its_lane() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let _lock = journal.lock().unwrap();
    let large = vec![b'x'; LIMIT_PROMPT];
    let mut script = Script::new(&f, &mut journal, &large);
    script.withheld = true;
    assert!(matches!(
        script.run(),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::Withheld(_))
    ));
    assert!(script.journal.events().is_empty());
    assert_eq!(script.calls, 0);
    assert_eq!(script.budget_checks.get(), 0);

    script.withheld = false;
    let mut answer = f.answer();
    answer["repair"] = Value::Null;
    script.response = Some(answer.clone());
    let RrReviewRecovery::ReviewOnlyComplete(saved) = script.run() else {
        panic!("expected complete review-only result");
    };
    assert_eq!(saved.answer, answer);
    assert_eq!(script.calls, 1);
    assert_eq!(script.budget_checks.get(), 1);
    let rows = script.journal.events();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| row["step"] == ONLY));
    assert_eq!(rows[0]["input"]["primarySize"]["verdict"], "too_large");
    assert!(
        rows[0]["input"]["primarySize"]["bytes"].as_u64().unwrap()
            > u64::try_from(LIMIT_PROMPT).unwrap()
    );
    let before = rows.to_vec();
    for file in [&before[0]["input"]["request"], &before[1]["request"]] {
        fs::remove_file(script.journal.file(file.as_str().unwrap())).unwrap();
    }
    // The fixture Git keeps a live reader inside the repository; Windows refuses to remove its directory.
    f.git.release_reader();
    fs::remove_dir_all(&f.git.root).unwrap();

    let RrReviewRecovery::ReviewOnlyComplete(replayed) = script.run() else {
        panic!("expected replay of the same lane without artifacts or Git");
    };
    assert_eq!(replayed.seq, saved.seq);
    assert_eq!(replayed.answer, answer);
    assert_eq!(script.journal.events(), before.as_slice());
    assert_eq!(script.preparations.get(), 2);
    assert_eq!(script.calls, 1);
    assert_eq!(script.budget_checks.get(), 1);
}

#[test]
fn pin_only_context_and_mixed_history_never_try_another_lane() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let _lock = journal.lock().unwrap();
    let large = vec![b'x'; LIMIT_PROMPT];
    let mut script = Script::new(&f, &mut journal, &large);
    script.response = None;
    assert!(matches!(
        script.run(),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::UnexpectedGatewayContext { .. })
    ));
    assert_eq!(script.calls, 1);
    assert!(script
        .journal
        .events()
        .iter()
        .all(|row| row["step"] == ONLY));
    let before = script.journal.events().to_vec();
    assert!(matches!(
        f.recover(script.journal),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::GatewayStopped { .. })
    ));
    assert_eq!(script.journal.events(), before.as_slice());

    f.pin(script.journal);
    let before = script.journal.events().to_vec();
    assert!(matches!(
        script.run(),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::MixedLaneHistory)
    ));
    assert_eq!(script.journal.events(), before.as_slice());
    assert_eq!(script.preparations.get(), 1);
    assert_eq!(script.calls, 1);

    let other = Fixture::new();
    let mut journal = other.journal();
    let _lock = journal.lock().unwrap();
    other.pin(&mut journal);
    let before = journal.events().to_vec();
    let mut script = Script::new(&other, &mut journal, &large);
    assert!(matches!(script.run(), RrReviewRecovery::NoIntent));
    assert_eq!(script.preparations.get(), 0);
    assert_eq!(script.budget_checks.get(), 0);
    assert_eq!(script.calls, 0);
    assert_eq!(script.journal.events(), before.as_slice());
}

#[test]
fn review_only_rejects_a_proposal_even_when_the_primary_schema_accepts_it() {
    let f = Fixture::new();
    let mut journal = f.journal();
    let _lock = journal.lock().unwrap();
    let large = vec![b'x'; LIMIT_PROMPT];
    let mut script = Script::new(&f, &mut journal, &large);
    assert!(matches!(
        script.run(),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::GatewayStopped { .. })
    ));
    assert_eq!(script.calls, 1);
    assert_eq!(script.journal.events().len(), 2);
    assert!(script
        .journal
        .events()
        .iter()
        .all(|row| row["step"] == ONLY));
    let key = gateway::base_key(RUN, ONLY, 1);
    script
        .journal
        .append(json!({
            "kind": "done", "step": ONLY, "round": 2, "attempt": 1,
            "key": key, "result": f.answer()
        }))
        .unwrap();
    let before = script.journal.events().to_vec();
    assert!(matches!(
        f.recover(script.journal),
        RrReviewRecovery::Refused(RrReviewRecoveryRefusal::Record(
            RrReviewRefusal::InvalidNewAnswer
        ))
    ));
    assert_eq!(script.journal.events(), before.as_slice());
}
