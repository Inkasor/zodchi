use super::{checks, handle_reply, journal, Config, Exit, Journal, ReplyHooks, ReplyInput, Result};
use crate::code_package::review_repair_checks::rr_checks_step;
use serde_json::{json, Value};
use std::{fs, path::PathBuf};
use zodchi_core::util::fail;

const MAX_CHARS: usize = 100;
const MAX_BYTES: usize = 300;
const CLOSING: &str = "This run is being closed. Finish closing it before working on it.";

struct Fixture {
    config: Config,
    id: String,
}

impl Fixture {
    fn new(pinned_repair: bool) -> Self {
        let id = journal::new_run_id();
        let home = checks::temp_dir(&id, "owner-repair-boundary").unwrap();
        let mut run = json!({"workflow": "code-package", "version": "1", "inputs": {"args": {}}});
        if pinned_repair {
            run["inputs"]["args"]["reviewRepair"] = json!(true);
        }
        Journal::create(&home, &id, &run).unwrap();
        Self {
            config: Config {
                root: None,
                jobs_dir: None,
                roles_dir: home.clone(),
                codex_bin: PathBuf::new(),
                accounts: Vec::new(),
                max_parallel_jobs: 1,
                standalone: true,
                home,
            },
            id,
        }
    }

    fn open(&self) -> (Journal, Value) {
        Journal::open(&self.config.home, &self.id).unwrap()
    }

    fn append(&self, event: Value) {
        let (mut journal, _) = self.open();
        let _lock = journal.lock().unwrap();
        journal.load().unwrap();
        journal.append(event).unwrap();
    }

    fn event_bytes(&self) -> Vec<u8> {
        fs::read(self.open().0.file("events.jsonl")).unwrap()
    }

    fn reply(
        &self,
        context: &[&str],
        standard: impl FnOnce(&mut Journal, &str, Option<Value>) -> Result<Exit>,
    ) -> Result<Exit> {
        let (mut journal, run) = self.open();
        let _lock = journal.lock().unwrap();
        let reply = ReplyInput {
            id: &self.id,
            config: &self.config,
            run: &run,
            file: Some("must-not-read.txt"),
            allow_files: None,
            answered: None,
            no_new_decisions: false,
        };
        let hooks = ReplyHooks {
            check_reply_open: |journal, id| {
                if journal.file("result.json").is_file() {
                    return fail(format!("Run {id} has already recorded its result."));
                }
                Ok(())
            },
            no_scope_wait: |_| panic!("repair reply entered the legacy scope path"),
            read_input: |_, _| panic!("reply admission read the answer file"),
            private_places: |_, _| panic!("reply admission tried to scrub an answer"),
            record_answer: |_, _, _, _| panic!("reply admission tried to record an answer"),
            max_chars: MAX_CHARS,
            max_bytes: MAX_BYTES,
        };
        if context.is_empty() {
            handle_reply(&mut journal, reply, &hooks, standard)
        } else {
            reply.handle_with_context(&mut journal, &hooks, context)
        }
    }

    fn refusal(&self, context: &[&str]) -> String {
        diagnostic(self.reply(context, |_, _, _| {
            panic!("repair reply reached the standard reply callback")
        }))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        checks::remove(&self.config.home);
    }
}

fn diagnostic(result: Result<Exit>) -> String {
    match result {
        Ok(_) => panic!("expected a refusal"),
        Err(error) => error.0,
    }
}

#[test]
fn repair_stop_unknown_wait_and_progress_do_not_route_to_standard_reply() {
    for (row, message) in [
        (
            json!({"kind": "stop", "step": "checks 1", "checkStep": rr_checks_step(1, 0)}),
            "is stopped at a repair step and is not accepting an owner answer.",
        ),
        (
            json!({"kind": "waiting", "step": "write", "writerStep": "rr future writer",
                "reason": "writer question", "question": "Which path?"}),
            "is waiting at an unsupported repair boundary and is not accepting an owner answer.",
        ),
        (
            json!({"kind": "intent", "step": "rr future apply", "attempt": 1}),
            "has no current repair owner question.",
        ),
    ] {
        let fixture = Fixture::new(false);
        fixture.append(row);
        // A complete administrative row does not supersede the selected state.
        fixture.append(json!({"kind": "remarks attached", "remarkIds": []}));
        let before = fixture.event_bytes();
        let expected = format!("Run {} {message}", fixture.id);
        assert_eq!(fixture.refusal(&[]), expected);
        assert_eq!(fixture.refusal(&["notes.txt"]), expected);
        assert_eq!(fixture.event_bytes(), before);
    }
}

#[test]
fn repair_namespace_receipt_is_not_an_answer_target() {
    let fixture = Fixture::new(false);
    let step = rr_checks_step(1, 0);
    fixture.append(json!({"kind": "waiting", "step": step, "reason": "rr fix limit"}));
    // Deliberately incomplete: namespace evidence fences replies but proves no grant.
    fixture.append(json!({"kind": "rr fix grant", "waitingSeq": 1}));
    let before = fixture.event_bytes();
    assert_eq!(
        fixture.refusal(&[]),
        format!("Run {} has no current repair owner question.", fixture.id)
    );
    assert_eq!(fixture.event_bytes(), before);
}

#[test]
fn known_repair_waits_keep_their_existing_typed_refusals() {
    let fixture = Fixture::new(false);
    let id = &fixture.id;
    fixture.append(json!({"kind": "waiting", "step": "rr future apply",
        "reason": "rr apply refusal"}));
    let before = fixture.event_bytes();
    assert_eq!(
        fixture.refusal(&[]),
        format!(
            "Resolve the refusal before running zodchi flow code-package --resume {id} --detach. An answer is not a retry. Use zodchi flow close {id} --reason <text> to close the run."
        )
    );
    assert_eq!(fixture.event_bytes(), before);

    // Seq 1 supplies only the position cited by the wait. The close-only branch
    // validates the wait's shape and refuses before looking up checkpoint proof.
    let fixture = Fixture::new(false);
    let id = &fixture.id;
    fixture.append(json!({"kind": "done"}));
    fixture.append(json!({
        "kind": "waiting", "reason": "rr fix limit", "step": rr_checks_step(1, 3),
        "round": 1, "attempt": 1, "fixesUsed": 3, "bindingDigest": "b".repeat(64),
        "check": {"seq": 1, "digest": "a".repeat(64)},
        "question": "All three fixes were used. Close or redefine the package."
    }));
    let before = fixture.event_bytes();
    assert_eq!(
        fixture.refusal(&[]),
        format!(
            "All three fixes were used. Use zodchi flow close {id} --reason <text> and define a new package if the repair should change."
        )
    );
    assert_eq!(fixture.event_bytes(), before);
}

#[test]
fn pending_shutdown_fences_repair_replies_before_loading_or_reading() {
    for (pinned, historical_repair, target) in [
        (
            false,
            false,
            json!({"kind": "waiting", "step": "rr future writer",
                "reason": "rr writer scope", "scope": ["extra.txt"]}),
        ),
        (false, true, json!({"kind": "stop", "step": "write"})),
        (
            true,
            false,
            json!({"kind": "waiting", "step": "write", "question": "Which path?"}),
        ),
    ] {
        let fixture = Fixture::new(pinned);
        if historical_repair {
            fixture.append(json!({"kind": "rr fix grant"}));
        }
        fixture.append(target);
        let (journal, _) = fixture.open();
        // Admission tests presence, not the shutdown protocol's payload.
        journal
            .write_value(journal::SHUTDOWN_REQUEST, &json!({}))
            .unwrap();
        let mut before = fixture.event_bytes();
        before.extend_from_slice(b"{\"torn\":");
        journal.write_bytes("events.jsonl", &before).unwrap();

        assert_eq!(fixture.refusal(&[]), CLOSING);
        assert_eq!(fixture.refusal(&["notes.txt"]), CLOSING);
        assert_eq!(fixture.event_bytes(), before);
    }
}

#[test]
fn recorded_result_precedes_repair_shutdown_and_target_diagnostics() {
    let fixture = Fixture::new(false);
    fixture.append(json!({"kind": "stop", "step": "rr future apply"}));
    let (journal, _) = fixture.open();
    journal.write_value("result.json", &json!({})).unwrap();
    journal
        .write_value(journal::SHUTDOWN_REQUEST, &json!({}))
        .unwrap();
    let before = fixture.event_bytes();
    assert_eq!(
        fixture.refusal(&[]),
        format!("Run {} has already recorded its result.", fixture.id)
    );
    assert_eq!(fixture.event_bytes(), before);
}

#[test]
fn later_unmarked_legacy_question_keeps_its_route() {
    for historical_repair in [false, true] {
        let fixture = Fixture::new(false);
        if historical_repair {
            fixture.append(json!({"kind": "rr fix grant"}));
        }
        fixture.append(json!({"kind": "waiting", "step": "write",
            "reason": "writer question", "question": "Which path?"}));
        let before = fixture.event_bytes();
        let result = fixture.reply(&[], |journal, file, approval| {
            assert_eq!(journal.last_event().unwrap()["step"], "write");
            assert_eq!(file, "must-not-read.txt");
            assert!(approval.is_none());
            fail("legacy callback reached")
        });
        assert_eq!(diagnostic(result), "legacy callback reached");
        assert_eq!(fixture.event_bytes(), before);
    }
}
