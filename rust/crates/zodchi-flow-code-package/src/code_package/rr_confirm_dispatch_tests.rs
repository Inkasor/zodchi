use std::{cell::Cell, fs, path::PathBuf};

use serde_json::{json, Value};
use zodchi_flow_engine::{checks, gateway, git::Git, journal::Journal, models::Pick};

use crate::code_package::{
    review_repair_checks::rr_checks_step,
    review_repair_episode::RrReceiptId,
    review_request::review_repair_request::{
        pin_repair_confirmer, repair_confirmation_schema,
        review_repair_prepare::{prepare_confirmation, ConfirmMaterial, ConfirmPrompt},
    },
    Config, Result, LIMIT_PROMPT,
};

use super::super::{RrConfirmBinding, RrPreparedConfirmation};
use super::{
    call_confirmation_gateway, dispatch_confirmation, RrConfirmOp, RrConfirmPort, RrConfirmRefusal,
    RrConfirmResult, RrRawConfirmation,
};

pub(in crate::code_package) const RUN: &str = "fixture-confirm-dispatch";
pub(in crate::code_package) const ROUND: u32 = 2;
pub(in crate::code_package) const STEP: &str = "rr confirm 2";
const DIFF: &[u8] =
    b"diff --git a/code.txt b/code.txt\n--- a/code.txt\n+++ b/code.txt\n@@ -1 +1 @@\n-old\n+new\n";

pub(in crate::code_package) fn answer() -> Value {
    json!({
        "verdict": "confirmed",
        "summary": "The checked repair preserves the boundary.",
        "dispositions": [{"id": "F1", "state": "resolved", "evidence": "Checked the boundary."}],
        "newMustFix": [],
        "unaccountedHunks": [],
        "siblingCases": []
    })
}

pub(in crate::code_package) fn defects() -> Value {
    json!([{"id": "F1", "problem": "Preserve the boundary."}])
}

pub(in crate::code_package) fn baseline() -> Value {
    json!({
        "F1": {"kind": "must_fix", "state": "open", "finding": defects()[0], "history": []}
    })
}

pub(in crate::code_package) fn digest(value: &Value) -> String {
    zodchi_core::util::sha256_hex(value.to_string())
}

pub(in crate::code_package) struct Fixture {
    root: PathBuf,
    cfg: Config,
    git: Git,
    parent: String,
    before: String,
    tree: String,
    commit: String,
    pick: Pick,
}

impl Fixture {
    pub(in crate::code_package) fn new() -> Self {
        let root = checks::temp_dir("test", "rr-confirm-dispatch").unwrap();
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
        let commit_file = |text: &str| {
            fs::write(repo.join("code.txt"), text).unwrap();
            git.run(&["add", "-f", "--", "code.txt"]).unwrap();
            git.run(&["commit", "-qm", "Checked candidate"]).unwrap();
            (git.rev("HEAD").unwrap(), git.rev("HEAD^{tree}").unwrap())
        };
        let (parent, before) = commit_file("old\n");
        let (commit, tree) = commit_file("new\n");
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
            "provider": "codex", "model": "fixture-confirmer", "effort": "high"
        }));
        Self {
            root,
            cfg,
            git,
            parent,
            before,
            tree,
            commit,
            pick,
        }
    }

    pub(in crate::code_package) fn journal(&self) -> Journal {
        let mut run = json!({
            "workflow": "code-package", "runId": RUN,
            "inputs": {"args": {"reviewRepair": true}},
            "pair": {"reviewer": {
                "provider": "codex", "model": "fixture-reviewer", "effort": "medium"
            }}
        });
        pin_repair_confirmer(&mut run, &self.pick).unwrap();
        let mut journal = Journal::create(&self.cfg.home, RUN, &run).unwrap();
        let _lock = journal.lock().unwrap();
        let step = rr_checks_step(ROUND, 0);
        let result = json!({"ok": true, "tree": self.tree, "evidence": []});
        journal
            .append(json!({
                "kind": "done", "step": step, "round": ROUND, "attempt": 1, "result": result
            }))
            .unwrap();
        let check = journal.last_event().unwrap()["seq"].as_u64().unwrap();
        let binding = json!({
            "root": self.git.root, "mode": "branch", "branch": "refs/heads/main",
            "ref": "refs/heads/main", "old": self.parent, "commit": self.commit,
            "tree": self.tree, "message": "Checked candidate", "paths": ["code.txt"], "exec": [],
            "episode": {
                "kind": "reviewer", "round": ROUND, "parent": self.parent,
                "beforeTree": self.before, "repoNorm": "fixture", "claimed": {"code.txt": false},
                "source": {"step": "rr decide 2.1", "seq": 1},
                "intent": {"seq": 2, "digest": digest(&json!("apply intent"))},
                "apply": {"seq": 3, "digest": digest(&json!("apply result"))}
            },
            "check": {
                "step": step, "attempt": 1, "seq": check, "digest": digest(&result),
                "fix": null, "fixesUsed": 0
            }
        });
        journal
            .append(json!({
                "kind": "intent", "effect": "rr commit", "step": "rr commit 2",
                "round": ROUND, "attempt": 1, "binding": binding, "digest": digest(&binding)
            }))
            .unwrap();
        let intent = journal.last_event().unwrap()["seq"].as_u64().unwrap();
        journal
            .append(json!({
                "kind": "done", "step": "rr commit 2", "round": ROUND, "attempt": 1,
                "result": {
                    "ref": "refs/heads/main", "commit": self.commit, "parent": self.parent,
                    "tree": self.tree, "unchanged": false, "intentSeq": intent,
                    "intentDigest": digest(&binding)
                }
            }))
            .unwrap();
        journal
    }

    fn release_repo(&self) {
        self.git.release_reader();
        fs::remove_dir_all(&self.git.root).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.git.release_reader();
        checks::remove(&self.root);
    }
}

fn receipt(row: &Value) -> RrReceiptId {
    RrReceiptId {
        seq: row["seq"].as_u64().unwrap(),
        digest: digest(&row["result"]),
    }
}

fn request_file(journal: &Journal, value: &Value) -> PathBuf {
    let leaf = value.as_str().unwrap().strip_prefix("requests/").unwrap();
    assert!(!leaf.contains('/'));
    journal.dir.join("requests").join(leaf)
}

fn raw(result: RrConfirmResult) -> RrRawConfirmation {
    let RrConfirmResult::Raw(raw) = result else {
        panic!("expected a durable raw confirmation");
    };
    raw
}

fn refuse(result: RrConfirmResult, text: &str) {
    let RrConfirmResult::Refused(reason) = result else {
        panic!("expected refusal: {text}");
    };
    assert_eq!(reason.message(), text);
}

enum Reply {
    Done(Value),
    PinOnly,
    IntentOnly,
    ReturnOnly,
    RealLookup,
}

pub(in crate::code_package) struct Script<'a> {
    fixture: &'a Fixture,
    pub(in crate::code_package) journal: &'a mut Journal,
    reply: Reply,
    withheld: bool,
    oversized: bool,
    exhausted: bool,
    preparations: Cell<usize>,
    budget_checks: Cell<usize>,
    submits: usize,
    lookups: usize,
    pub(in crate::code_package) work_budget: Option<usize>,
    history_visits: Cell<usize>,
    ledger_visits: Cell<usize>,
    disposition_visits: Cell<usize>,
    finding_visits: Cell<usize>,
}

impl<'a> Script<'a> {
    pub(in crate::code_package) fn new(
        fixture: &'a Fixture,
        journal: &'a mut Journal,
        answer: Value,
    ) -> Self {
        Self {
            fixture,
            journal,
            reply: Reply::Done(answer),
            withheld: false,
            oversized: false,
            exhausted: false,
            preparations: Cell::new(0),
            budget_checks: Cell::new(0),
            submits: 0,
            lookups: 0,
            work_budget: None,
            history_visits: Cell::new(0),
            ledger_visits: Cell::new(0),
            disposition_visits: Cell::new(0),
            finding_visits: Cell::new(0),
        }
    }

    fn dispatch(&mut self, fresh: bool) -> RrConfirmResult {
        dispatch_confirmation(self, RUN, ROUND, &baseline(), fresh.then_some(&defects())).unwrap()
    }
}

impl RrConfirmPort for Script<'_> {
    fn journal(&mut self) -> &mut Journal {
        self.journal
    }

    fn prepare(&self, defects: &Value) -> Result<RrPreparedConfirmation> {
        self.preparations.set(self.preparations.get() + 1);
        let f = self.fixture;
        let check = self
            .journal
            .last("done", &rr_checks_step(ROUND, 0), 1)
            .unwrap();
        let publication = self.journal.last("done", "rr commit 2", 1).unwrap();
        let summary = if self.oversized {
            "x".repeat(LIMIT_PROMPT)
        } else {
            "Correct the boundary.".into()
        };
        let preparation = prepare_confirmation(
            &ConfirmMaterial {
                before_tree: &f.before,
                checked_tree: &f.tree,
                diff: DIFF,
                defects,
                repair_summary: &summary,
                checks: &check["result"],
                sibling_paths: &[],
                sibling_blobs: &[],
                diff_sources: &[],
                diff_allowed_lines: &[],
                owner_context: "",
            },
            &ConfirmPrompt {
                step: STEP,
                round: ROUND,
                remarks: &["Bound owner remark"],
                owner_suffix: "",
                limit: LIMIT_PROMPT,
            },
            |label, _, _| {
                if self.withheld && label == "diff" {
                    vec!["diff: fixture withheld".into()]
                } else {
                    Vec::new()
                }
            },
        )?;
        Ok(RrPreparedConfirmation {
            binding: RrConfirmBinding {
                step: STEP.into(),
                round: ROUND,
                before_tree: f.before.clone(),
                checked_tree: f.tree.clone(),
                commit: f.commit.clone(),
                check: receipt(check),
                publication: receipt(publication),
                diff_digest: zodchi_core::util::sha256_hex(DIFF),
            },
            preparation,
        })
    }

    fn budget_exhausted(&self) -> bool {
        self.budget_checks.set(self.budget_checks.get() + 1);
        self.exhausted
    }

    fn gateway(
        &mut self,
        call: gateway::Call<'_>,
        first: Option<gateway::exact::ExactRequest<'_>>,
    ) -> std::result::Result<(), gateway::CallError> {
        assert_eq!(call.id, RUN);
        assert_eq!(call.step, STEP);
        assert_eq!(call.role, "repairConfirmer");
        assert_eq!(call.round, ROUND);
        assert_eq!(call.pick.to_json(), self.fixture.pick.to_json());
        assert_eq!(call.schema, &repair_confirmation_schema());
        assert!(call.prompt.is_empty());
        assert!(call.writer_workspace.is_none());
        let Some(first) = first else {
            self.lookups += 1;
            assert!(matches!(self.reply, Reply::RealLookup));
            return call_confirmation_gateway(self.journal, &self.fixture.cfg, call, None);
        };
        self.submits += 1;
        let row = self.journal.last_event().unwrap();
        assert_eq!(row["kind"], "rr confirm pin");
        assert_eq!(row["seq"], first.pin_seq);
        assert_eq!(row["inputDigest"], digest(&row["input"]));
        assert_eq!(row["input"]["key"], first.key);
        assert_eq!(row["input"]["requestDigest"], first.digest);
        assert_eq!(row["input"]["scope"]["outstandingIds"], json!(["F1"]));
        assert_eq!(row["input"]["scope"]["hunkIds"], json!(["H1"]));
        assert_eq!(row["input"]["scope"]["siblingIds"], json!([]));
        assert_eq!(row["input"]["binding"]["checkedTree"], self.fixture.tree);
        assert_eq!(first.key, gateway::base_key(RUN, STEP, 1));
        assert_eq!(first.digest, digest(first.body));
        let file = row["input"]["request"].as_str().unwrap();
        assert_eq!(self.journal.read_value(file).as_ref(), Some(first.body));
        let prompt = first.body["prompt"].as_str().unwrap();
        for text in [
            "-old",
            "+new",
            "F1",
            "Bound owner remark",
            "verification.json",
        ] {
            assert!(prompt.contains(text), "{text}: {prompt}");
        }

        let stopped = || gateway::CallError::Stop {
            at: "scripted cut".into(),
            reason: "no further receipt".into(),
        };
        if matches!(self.reply, Reply::PinOnly) {
            return Err(stopped());
        }
        let file = format!("requests/{}.json", gateway::slug(first.key));
        self.journal.write_value(&file, first.body).unwrap();
        self.journal
            .append(json!({
                "kind": "intent", "step": STEP, "round": ROUND, "attempt": 1,
                "effect": "gateway job", "key": first.key, "request": file,
                "pinSeq": first.pin_seq, "digest": first.digest,
                "role": call.role, "model": call.pick.model, "effort": call.pick.effort,
                "executor": "local-gateway"
            }))
            .unwrap();
        match &self.reply {
            Reply::Done(answer) => {
                self.journal
                    .append(json!({
                        "kind": "done", "step": STEP, "round": ROUND, "attempt": 1,
                        "key": first.key, "result": answer
                    }))
                    .unwrap();
                Ok(())
            }
            Reply::IntentOnly => Err(stopped()),
            Reply::ReturnOnly => Ok(()),
            Reply::PinOnly | Reply::RealLookup => panic!("not a scripted submission"),
        }
    }

    fn observe(&self, op: RrConfirmOp) {
        let Some(budget) = self.work_budget else {
            return;
        };
        let (counter, limit) = match op {
            RrConfirmOp::HistoryRow => (&self.history_visits, budget),
            RrConfirmOp::LedgerEntry => (&self.ledger_visits, budget),
            RrConfirmOp::Disposition => (&self.disposition_visits, 1),
            RrConfirmOp::NewFinding => (&self.finding_visits, 0),
        };
        let actual = counter.get() + 1;
        counter.set(actual);
        assert!(
            actual <= limit,
            "{op:?}: journal rows {}, actual {actual}, budget {limit}",
            self.journal.events().len()
        );
    }
}

#[test]
fn fresh_submission_saves_raw_once_and_replays_without_requests_or_git() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    {
        let _lock = journal.lock().unwrap();
        let mut script = Script::new(&fixture, &mut journal, Value::Null);
        let saved = raw(script.dispatch(true));
        assert_eq!(saved.answer, Value::Null);
        assert_eq!(script.submits, 1);
        assert_eq!(script.preparations.get(), 1);
        assert_eq!(script.budget_checks.get(), 1);
        let rows = script.journal.events();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[3]["kind"], "rr confirm pin");
        assert_eq!(rows[4]["kind"], "intent");
        assert_eq!(rows[5]["kind"], "done");
        assert_eq!(rows[5]["seq"], saved.seq);
        fs::remove_file(request_file(script.journal, &rows[3]["input"]["request"])).unwrap();
        fs::remove_file(request_file(script.journal, &rows[4]["request"])).unwrap();
    }
    fixture.release_repo();

    let (mut journal, _) = Journal::open(&fixture.cfg.home, RUN).unwrap();
    let _lock = journal.lock().unwrap();
    journal.load().unwrap();
    let before = journal.events().to_vec();
    let mut script = Script::new(&fixture, &mut journal, answer());
    script.exhausted = true;
    assert_eq!(raw(script.dispatch(true)).seq, before[5]["seq"]);
    assert_eq!(script.journal.events(), before.as_slice());
    assert_eq!(script.preparations.get(), 0);
    assert_eq!(script.budget_checks.get(), 0);
    assert_eq!(script.submits + script.lookups, 0);
}

#[test]
fn withheld_oversized_and_budget_refusals_do_not_pin_or_call() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    let before = journal.events().to_vec();
    let mut script = Script::new(&fixture, &mut journal, answer());
    script.oversized = true;
    script.withheld = true;
    let RrConfirmResult::Refused(reason @ RrConfirmRefusal::Withheld(_)) = script.dispatch(true)
    else {
        panic!("screening must win over size");
    };
    assert_eq!(
        reason.message(),
        "Repair confirmation evidence was withheld by screening."
    );
    script.withheld = false;
    let RrConfirmResult::Refused(reason @ RrConfirmRefusal::TooLarge { bytes }) =
        script.dispatch(true)
    else {
        panic!("expected a screened size refusal");
    };
    assert!(bytes > LIMIT_PROMPT);
    assert_eq!(
        reason.message(),
        "The screened repair confirmation request is too large."
    );
    assert_eq!(script.budget_checks.get(), 0);
    script.oversized = false;
    script.exhausted = true;
    refuse(
        script.dispatch(true),
        "The package budget for new model calls is exhausted.",
    );
    assert_eq!(script.journal.events(), before.as_slice());
    assert_eq!(script.preparations.get(), 3);
    assert_eq!(script.budget_checks.get(), 1);
    assert_eq!(script.submits + script.lookups, 0);
}

#[test]
fn pin_without_intent_never_reopens_the_fresh_submission_path() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    let mut script = Script::new(&fixture, &mut journal, answer());
    refuse(script.dispatch(false), "Repair confirmation has no pin.");
    script.reply = Reply::PinOnly;
    refuse(
        script.dispatch(true),
        "Repair confirmation is pinned but has no gateway intent.",
    );
    let before = script.journal.events().to_vec();
    script.reply = Reply::Done(answer());
    refuse(
        script.dispatch(true),
        "Repair confirmation is pinned but has no gateway intent.",
    );
    assert_eq!(script.journal.events(), before.as_slice());
    assert_eq!(script.preparations.get(), 1);
    assert_eq!(script.submits, 1);
    assert_eq!(script.lookups, 0);
}

#[test]
fn cut_after_intent_reattaches_only_the_pinned_job() {
    let fixture = Fixture::new();
    let mut journal = fixture.journal();
    let _lock = journal.lock().unwrap();
    let mut script = Script::new(&fixture, &mut journal, answer());
    script.reply = Reply::IntentOnly;
    refuse(
        script.dispatch(true),
        "Repair confirmation gateway outcome is unavailable.",
    );
    let before = script.journal.events().to_vec();

    script.reply = Reply::RealLookup;
    script.exhausted = true;
    refuse(
        script.dispatch(true),
        "Repair confirmation gateway outcome is unavailable.",
    );
    assert_eq!(script.journal.events(), before.as_slice());
    let jobs = fixture.cfg.jobs_dir.as_ref().unwrap();
    assert!(!jobs.exists());

    let key = gateway::base_key(RUN, STEP, 1);
    let dir = jobs.join(&key);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("final.json"),
        json!({
            "key": key, "status": "succeeded",
            "finishedAt": "2000-01-01T00:00:00.000Z",
            "result": {"data": answer()}
        })
        .to_string(),
    )
    .unwrap();

    assert_eq!(raw(script.dispatch(true)).answer, answer());
    assert_eq!(&script.journal.events()[..5], before.as_slice());
    assert_eq!(script.journal.events().len(), 6);
    assert_eq!(script.submits, 1);
    assert_eq!(script.lookups, 2);
    assert_eq!(script.preparations.get(), 1);
    assert_eq!(script.budget_checks.get(), 1);
    assert_eq!(fs::read_dir(jobs).unwrap().count(), 1);
}

#[test]
fn neither_in_memory_success_nor_foreign_or_contradictory_receipts_supply_raw_answer() {
    for case in ["foreign done", "safety then done", "duplicate intent"] {
        let fixture = Fixture::new();
        let mut journal = fixture.journal();
        let _lock = journal.lock().unwrap();
        let mut script = Script::new(&fixture, &mut journal, answer());
        script.reply = Reply::ReturnOnly;
        refuse(
            script.dispatch(true),
            "Repair confirmation gateway outcome is unavailable.",
        );
        let key = gateway::base_key(RUN, STEP, 1);
        if case == "duplicate intent" {
            let mut duplicate = script.journal.last_event().unwrap().clone();
            duplicate.as_object_mut().unwrap().remove("seq");
            script.journal.append(duplicate).unwrap();
        } else {
            if case == "safety then done" {
                gateway::record_safety_block(script.journal, STEP, 1, &key, &fixture.pick.provider)
                    .unwrap();
                refuse(
                    script.dispatch(true),
                    "The repair confirmation job is blocked by provider safety.",
                );
            }
            let key = if case == "foreign done" {
                "foreign-job"
            } else {
                &key
            };
            script
                .journal
                .append(json!({
                    "kind": "done", "step": STEP, "round": ROUND, "attempt": 1,
                    "key": key, "result": answer()
                }))
                .unwrap();
        }
        let before = script.journal.events().to_vec();
        refuse(
            script.dispatch(true),
            "Invalid repair confirmation gateway history.",
        );
        assert_eq!(script.journal.events(), before.as_slice(), "{case}");
        assert_eq!(script.submits, 1, "{case}");
        assert_eq!(script.lookups, 0, "{case}");
    }
}
